/* 路由错误边界（D1）：chunk 失败/重试、原始错误不上屏、导航保留；
 * 以及 App 级 404、401 → 会话过期、document.title。 */

import { Suspense, type JSX } from 'react'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter } from 'react-router'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetAgentStore } from '@/lib/agent/store'

vi.mock('@/pages/sites', () => ({ SitesPage: () => <div>网站页面已加载</div> }))

import { RouteBoundary, isChunkLoadError, retryableLazy } from './route-boundary'
import { NotFoundPage } from '@/pages/not-found'
import { App } from '@/App'

function stubFetch(handler: (url: string, init?: RequestInit) => Response | Promise<Response>) {
  globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) =>
    handler(String(input), init),
  ) as unknown as typeof fetch
}

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })
}

beforeEach(() => {
  resetAgentStore()
  window.localStorage.setItem('dock.open', 'closed')
  window.history.replaceState(null, '', '/')
})

afterEach(() => {
  resetAgentStore()
  window.history.replaceState(null, '', '/')
  vi.restoreAllMocks()
})

describe('RouteBoundary · chunk 失败与重试', () => {
  it('首次 import 失败显示固定中文错误、原始错误不上屏；重试重新 import 后恢复', async () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {})
    const load = vi
      .fn<() => Promise<{ default: () => JSX.Element }>>()
      .mockRejectedValueOnce(new Error('temporary network failure'))
      .mockResolvedValueOnce({ default: () => <div>页面回来了</div> })
    const Lazy = retryableLazy(load)

    render(
      <RouteBoundary>
        <Suspense fallback={<div>加载中</div>}>
          <Lazy />
        </Suspense>
      </RouteBoundary>,
    )

    expect(await screen.findByText('页面加载失败')).toBeInTheDocument()
    expect(screen.getByText(/网络中断或面板刚刚更新/)).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('temporary network failure')
    expect(load).toHaveBeenCalledTimes(1)

    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('页面回来了')).toBeInTheDocument()
    expect(load).toHaveBeenCalledTimes(2)
    expect(errorSpy).toHaveBeenCalled()
  })

  it('chunk 404/旧哈希：显示整页刷新而不是重试同一个 URL；原生错误不上屏', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => {})
    const load = vi.fn<() => Promise<{ default: () => JSX.Element }>>().mockRejectedValue(
      new TypeError('Importing a module script failed.'),
    )
    const Lazy = retryableLazy(load)
    render(
      <RouteBoundary autoReload={false}>
        <Suspense fallback={<div>加载中</div>}>
          <Lazy />
        </Suspense>
      </RouteBoundary>,
    )
    await screen.findByText('页面加载失败')
    expect(screen.getByText(/面板可能刚更新或网络短暂中断/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '重试' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: '整页刷新' })).toBeInTheDocument()
    expect(load).toHaveBeenCalledTimes(1)
    expect(document.body.textContent).not.toContain('Importing a module script failed')
  })

  it('isChunkLoadError 识别常见动态 import / chunk 失败文案', () => {
    expect(isChunkLoadError(new TypeError('Failed to fetch dynamically imported module: /x.js'))).toBe(true)
    expect(isChunkLoadError(new Error('Loading chunk 12 failed.'))).toBe(true)
    expect(isChunkLoadError(new Error('render exploded'))).toBe(false)
  })

  it('页面渲染抛错时只替换边界内内容，边界外的导航仍在', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => {})
    function Boom(): JSX.Element {
      throw new Error('render exploded')
    }
    render(
      <div>
        <nav>主导航仍在</nav>
        <RouteBoundary>
          <Boom />
        </RouteBoundary>
      </div>,
    )
    expect(await screen.findByText('页面加载失败')).toBeInTheDocument()
    expect(screen.getByText('主导航仍在')).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('render exploded')
  })
})

describe('路由页面 · 404 与标题', () => {
  it('未知地址渲染 404 页，带回到概览的链接', () => {
    render(
      <MemoryRouter>
        <NotFoundPage />
      </MemoryRouter>,
    )
    expect(screen.getByText('页面不存在')).toBeInTheDocument()
    expect(screen.getByText('地址没有对应的页面')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: '回到概览' })).toHaveAttribute('href', '/')
  })

  it('App：已登录未知地址显示 404，标题「页面不存在 · ZaoBot」', async () => {
    stubFetch((url) => {
      if (url === '/api/auth/me') return json({ user: { id: 1, username: 'admin', must_change_password: false } })
      if (url === '/api/system/info') return json({ hostname: 'zaobot-1', zaobot_version: '0.11.0', arch: 'x86_64' })
      return json({ error: '未预期请求：' + url }, 404)
    })
    window.history.replaceState(null, '', '/nope/nope')
    render(<App />)

    expect((await screen.findAllByText('页面不存在')).length).toBeGreaterThan(0)
    expect(document.title).toBe('页面不存在 · ZaoBot')
  })

  it('App：标题跟随路由；页面 chunk 到达后渲染内容', async () => {
    stubFetch((url) => {
      if (url === '/api/auth/me') return json({ user: { id: 1, username: 'admin', must_change_password: false } })
      if (url === '/api/system/info') return json({ hostname: 'zaobot-1', zaobot_version: '0.11.0', arch: 'x86_64' })
      return json({ error: '未预期请求：' + url }, 500)
    })
    window.history.replaceState(null, '', '/sites')
    render(<App />)

    expect(await screen.findByText('网站页面已加载')).toBeInTheDocument()
    await waitFor(() => expect(document.title).toBe('网站 · ZaoBot'))
    expect(screen.getByRole('navigation', { name: '主导航' })).toBeInTheDocument()
  })

  it('App：登录页标题是「登录 · ZaoBot」', async () => {
    stubFetch((url) => {
      if (url === '/api/auth/me') return json({ error: '未登录' }, 401)
      if (url === '/api/health') return json({ version: '0.11.0' })
      return json({ error: '未预期请求：' + url }, 404)
    })
    window.history.replaceState(null, '', '/sites')
    render(<App />)

    expect(await screen.findByRole('button', { name: '登录' })).toBeInTheDocument()
    await waitFor(() => expect(document.title).toBe('登录 · ZaoBot'))
  })

  it('App：已登录状态下任意请求 401 → 登录页 + 会话已过期', async () => {
    stubFetch((url) => {
      if (url === '/api/auth/me') return json({ user: { id: 1, username: 'admin', must_change_password: false } })
      if (url === '/api/system/info') return json({ error: '未登录或会话已过期', hint: '重新登录' }, 401)
      if (url === '/api/health') return json({ version: '0.11.0' })
      return json({ error: '未预期请求：' + url }, 404)
    })
    window.history.replaceState(null, '', '/sites')
    render(<App />)

    expect(await screen.findByText('会话已过期，请重新登录')).toBeInTheDocument()
    await waitFor(() => expect(document.title).toBe('登录 · ZaoBot'))
  })
})
