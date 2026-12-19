import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { makeFakeAgentApi, type FakeHandler } from '@/test/agent-fixtures'
import type { Computer } from '@/lib/agent/computers'

const env = vi.hoisted(() => ({ services: null as unknown }))

const rfbMock = vi.hoisted(() => {
  class MockRFB extends EventTarget {
    static instances: MockRFB[] = []

    target: HTMLElement
    url: string
    options: unknown
    disconnectCalls = 0

    constructor(target: HTMLElement, url: string, options?: unknown) {
      super()
      this.target = target
      this.url = url
      this.options = options
      MockRFB.instances.push(this)
    }

    disconnect() {
      this.disconnectCalls += 1
    }

    emit(type: string, detail?: unknown) {
      this.dispatchEvent(new CustomEvent(type, { detail }))
    }
  }
  return { MockRFB }
})

vi.mock('@novnc/novnc/lib/rfb.js', () => ({ default: rfbMock.MockRFB }))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { ComputerViewer } from './computer-viewer'

const password = 'vnc-secret'

const runningComputer: Computer = {
  id: 'pc_main',
  name: '主云电脑',
  bot_id: null,
  session_id: null,
  runtime: 'process',
  status: 'running',
  display: ':121',
  mcp_port: 8801,
  vnc_port: 6081,
  connector_id: null,
  allowed_hosts: '',
  memory_mb: null,
  cpus: null,
  last_started_at: null,
  last_active_at: null,
  last_error: null,
  created_at: 1,
  updated_at: 1,
}

const stoppedComputer: Computer = {
  ...runningComputer,
  status: 'stopped',
}

function setup(computer: Computer, options: { passwordError?: Error; computerError?: Error } = {}) {
  const handlers: Record<string, FakeHandler | unknown> = {
    ['/computers/' + computer.id]: () => {
      if (options.computerError) throw options.computerError
      return { item: { ...computer } }
    },
    ['/computers/' + computer.id + '/viewer-password']: () => {
      if (options.passwordError) throw options.passwordError
      return { password }
    },
  }
  const fake = makeFakeAgentApi({ handlers })
  env.services = { status: 'authed', api: fake.api, runs: {} }
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  const wrap = (node: React.ReactNode) => (
    <QueryClientProvider client={client}>{node}</QueryClientProvider>
  )
  return { fake, wrap }
}

beforeAll(() => {
  if (!('ResizeObserver' in globalThis)) Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })
  if (!HTMLElement.prototype.hasPointerCapture) Object.defineProperty(HTMLElement.prototype, 'hasPointerCapture', { configurable: true, value: () => false })
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
  Object.defineProperty(window, 'matchMedia', { configurable: true, value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) })
})

beforeEach(() => {
  rfbMock.MockRFB.instances = []
  vi.clearAllMocks()
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

describe('computer viewer', () => {
  it('用原生 RFB 连接同源 WebSocket，密码只放进 credentials', async () => {
    const { wrap } = setup(runningComputer)
    render(wrap(<ComputerViewer id="pc_main" onClose={() => {}} />))

    await waitFor(() => expect(rfbMock.MockRFB.instances).toHaveLength(1))
    const rfb = rfbMock.MockRFB.instances[0]
    expect(rfb.url).toBe(
      `ws://${window.location.host}/api/computers/pc_main/vnc/websockify`,
    )
    expect(rfb.options).toEqual({
      credentials: { password },
      scaleViewport: true,
      resizeSession: true,
      viewOnly: false,
    })
    expect(screen.queryByTestId('computer-viewer-mode')).toBeNull()
    expect(screen.getByTestId('computer-viewer-screen').className).toContain('h-full')
    expect(screen.getByTestId('computer-viewer-screen').className).toContain('w-full')
    expect(screen.getByText('主云电脑')).toBeInTheDocument()
    expect(rfb.url).not.toContain(password)
  })

  it('连接成功后显示已连接，卸载时主动断开', async () => {
    const { wrap } = setup(runningComputer)
    const { unmount } = render(wrap(<ComputerViewer id="pc_main" onClose={() => {}} />))
    await waitFor(() => expect(rfbMock.MockRFB.instances).toHaveLength(1))
    const rfb = rfbMock.MockRFB.instances[0]

    act(() => rfb.emit('connect'))
    expect(await screen.findByText('已连接')).toBeInTheDocument()

    unmount()
    expect(rfb.disconnectCalls).toBe(1)
    expect(rfbMock.MockRFB.instances).toHaveLength(1)
    expect(document.body.querySelector('[data-testid="computer-viewer"]')).toBeNull()
  })

  it('电脑未运行时不读取密码、不建立 RFB，并显示安全文案', async () => {
    const { fake, wrap } = setup(stoppedComputer)
    render(wrap(<ComputerViewer id="pc_main" onClose={() => {}} />))

    expect(
      await screen.findByText('云电脑当前未运行，请先启动后再打开查看器。'),
    ).toBeInTheDocument()
    expect(rfbMock.MockRFB.instances).toHaveLength(0)
    expect(
      fake.calls.some((call) => call.path.endsWith('/viewer-password')),
    ).toBe(false)
  })

  it('密码读取失败显示安全文案，不回显后端细节', async () => {
    const { wrap } = setup(runningComputer, {
      passwordError: new ApiError({
        kind: 'http',
        status: 500,
        code: 'internal',
        message: 'raw upstream 127.0.0.1:6080 secret',
      }),
    })
    render(wrap(<ComputerViewer id="pc_main" onClose={() => {}} />))

    expect(
      await screen.findByText('查看器暂时不可用，请确认云电脑运行正常后重试。'),
    ).toBeInTheDocument()
    expect(screen.queryByText(/127\.0\.0\.1/)).toBeNull()
    expect(screen.queryByText(/secret/)).toBeNull()
    expect(rfbMock.MockRFB.instances).toHaveLength(0)
  })

  it('断开后显示重试，重试会重建 RFB', async () => {
    const user = userEvent.setup()
    const { wrap } = setup(runningComputer)
    render(wrap(<ComputerViewer id="pc_main" onClose={() => {}} />))
    await waitFor(() => expect(rfbMock.MockRFB.instances).toHaveLength(1))
    const first = rfbMock.MockRFB.instances[0]

    act(() => first.emit('connect'))
    await screen.findByText('已连接')
    act(() => first.emit('disconnect', { clean: false }))

    expect(await screen.findByText('查看器连接中断，请重试。')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '重试连接' }))

    await waitFor(() => expect(rfbMock.MockRFB.instances).toHaveLength(2))
    expect(first.disconnectCalls).toBeGreaterThanOrEqual(1)
    expect(rfbMock.MockRFB.instances[1].options).toEqual({
      credentials: { password },
      scaleViewport: true,
      resizeSession: true,
      viewOnly: false,
    })
  })

  it('关闭按钮调用 onClose', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()
    const { wrap } = setup(runningComputer)
    render(wrap(<ComputerViewer id="pc_main" onClose={onClose} />))
    await waitFor(() => expect(rfbMock.MockRFB.instances).toHaveLength(1))
    act(() => rfbMock.MockRFB.instances[0].emit('connect'))

    await user.click(await screen.findByRole('button', { name: '关闭查看器' }))
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('375px 下是覆盖层，结构可换行且不依赖固定宽度', async () => {
    const originalWidth = window.innerWidth
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 375 })
    try {
      const { wrap } = setup(runningComputer)
      const { container } = render(wrap(<ComputerViewer id="pc_main" onClose={() => {}} />))
      const overlay = await screen.findByRole('dialog', { name: /云电脑 主云电脑 的查看器/ })
      // portal 到 document.body：不在原渲染容器里，不受祖先 transform 影响。
      expect(document.body.querySelector('[data-testid="computer-viewer"]')).toBe(overlay)
      expect(overlay.parentElement).toBe(document.body)
      expect(container.querySelector('[data-testid="computer-viewer"]')).toBeNull()
      expect(overlay.className).toContain('fixed')
      expect(overlay.className).toContain('inset-0')
      expect(overlay.className).toContain('min-w-0')
      expect(overlay.className).not.toMatch(/w-\[\d{3,}px\]/)
      expect(screen.getByRole('button', { name: '全屏' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: '断开查看器' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: '关闭查看器' })).toBeInTheDocument()
    } finally {
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: originalWidth })
    }
  })

  it('读取云电脑失败（不存在）时不读取密码也不建立 RFB', async () => {
    const { fake, wrap } = setup(runningComputer, {
      computerError: new ApiError({
        kind: 'http',
        status: 404,
        code: 'computer_not_found',
        message: 'gone',
      }),
    })
    render(wrap(<ComputerViewer id="pc_main" onClose={() => {}} />))

    expect(await screen.findByText('云电脑不存在或已被删除。')).toBeInTheDocument()
    expect(rfbMock.MockRFB.instances).toHaveLength(0)
    expect(
      fake.calls.some((call) => call.path.endsWith('/viewer-password')),
    ).toBe(false)
  })
})
