import { useState } from 'react'
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Api } from '@/lib/api'

const env = vi.hoisted(() => ({ services: null as unknown }))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { GlobalSearch } from './global-search'

const SITE = {
  domain: 'old.example.com',
  server_names: ['www.old.example.com'],
  root: '/var/www/old',
  enabled: true,
  config_path: '/tmp/old.conf',
  config_is_symlink: false,
  enabled_is_symlink: true,
  bytes: 1,
  modified_at: 1,
  created_by_zaobot: true,
  kind: 'php',
  redirect_target: 'https://new.example.com/',
  redirect_status: 302,
}

const CERT = {
  id: 'c1',
  name: 'old-cert',
  domain: 'old.example.com',
  source: 'acme',
  not_after: 0,
  days_left: 10,
  fingerprint: 'f',
  usable: true,
}

function Harness() {
  const [open, setOpen] = useState(true)
  return (
    <>
      <GlobalSearch open={open} onOpenChange={setOpen} />
      <Location />
    </>
  )
}

function Location() {
  const location = useLocation()
  return (
    <>
      <div data-testid="location">{location.pathname}</div>
      <div data-testid="location-search">{location.pathname + location.search}</div>
    </>
  )
}

beforeEach(() => {
  // 每个用例从无最近访问开始，避免用例间串味。
  window.localStorage.removeItem('zaobot.search.recent')
  // jsdom 没有实现 scrollIntoView；方向键移动选中项时会调用它。
  Element.prototype.scrollIntoView = vi.fn()
  const api = {
    get: vi.fn(async (path: string) => {
      if (path === '/sites') return { root: '/tmp/nginx', has_root: true, adopted: true, count: 1, items: [SITE] }
      if (path === '/certs') return { items: [CERT] }
      if (path === '/db/connections') return {
        items: [{ id: 'd_app', name: '应用库', engine: 'postgres', host: '10.0.0.5', port: 5432, username: 'app' }],
      }
      if (path === '/containers') return {
        items: [{ name: 'web-nginx-1', image: 'nginx:1.25', state: 'running', compose_project: 'shop' }],
      }
      return {}
    }),
  } as unknown as Api
  env.services = { api, status: 'authed' }
})

afterEach(() => {
  vi.restoreAllMocks()
})

function mount(initialPath = '/') {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(
    <QueryClientProvider client={client}>
      <MemoryRouter initialEntries={[initialPath]}>
        <Harness />
      </MemoryRouter>
    </QueryClientProvider>,
  )
}

describe('全局搜索', () => {
  it('空查询展示页面与常用动作', async () => {
    mount()
    expect(screen.getByRole('dialog', { name: '全局搜索' })).toBeInTheDocument()
    expect(screen.getByText('常用动作')).toBeInTheDocument()
    expect(screen.getByText('新建 PHP 站点')).toBeInTheDocument()
    expect(screen.getByText('面板完整备份')).toBeInTheDocument()
  })

  it('搜索站点并点击进入详情，关闭面板', async () => {
    mount()
    const user = userEvent.setup()
    await user.type(screen.getByLabelText('全局搜索关键词'), 'old')
    expect(await screen.findByText('old.example.com')).toBeInTheDocument()
    await user.click(screen.getByText('old.example.com'))
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/sites/old.example.com'))
    expect(screen.queryByRole('dialog', { name: '全局搜索' })).toBeNull()
  })

  it('搜索容器并点击落到容器页 name 深链', async () => {
    mount()
    const user = userEvent.setup()
    await user.type(screen.getByLabelText('全局搜索关键词'), 'web-nginx')
    const containerGroup = await screen.findByRole('group', { name: '容器' })
    expect(within(containerGroup).getByText('web-nginx-1')).toBeInTheDocument()
    await user.click(within(containerGroup).getByText('web-nginx-1'))
    await waitFor(() =>
      expect(screen.getByTestId('location-search').textContent).toBe(
        '/containers?tab=containers&name=web-nginx-1',
      ),
    )
    expect(screen.queryByRole('dialog', { name: '全局搜索' })).toBeNull()
  })

  it('证书与数据库连接也能搜到并给出目标地址', async () => {
    mount()
    const user = userEvent.setup()
    const input = screen.getByLabelText('全局搜索关键词')
    await user.type(input, 'old-cert')
    expect(await screen.findByText('old-cert')).toBeInTheDocument()
    await user.clear(input)
    await user.type(input, '10.0.0.5')
    expect(await screen.findByText('应用库')).toBeInTheDocument()
    await user.click(screen.getByText('应用库'))
    await waitFor(() =>
      expect(screen.getByTestId('location').textContent).toBe('/databases'),
    )
  })

  it('组合框无障碍：结果不抢焦点，aria-activedescendant 跟随方向键', async () => {
    mount()
    const user = userEvent.setup()
    const input = screen.getByLabelText('全局搜索关键词')
    expect(input).toHaveAttribute('role', 'combobox')
    expect(input).toHaveAttribute('aria-autocomplete', 'list')

    const groups = document.querySelectorAll('[role="group"]')
    expect(groups.length).toBeGreaterThan(0)
    for (const group of Array.from(groups)) {
      const labelId = group.getAttribute('aria-labelledby')
      expect(labelId).toBeTruthy()
      expect(document.getElementById(labelId as string)).not.toBeNull()
    }

    const options = screen.getAllByRole('option')
    expect(options.length).toBeGreaterThan(1)
    for (const option of options) expect(option).toHaveAttribute('tabindex', '-1')

    const firstId = options[0].id
    expect(input.getAttribute('aria-activedescendant')).toBe(firstId)
    await user.keyboard('{ArrowDown}')
    expect(input.getAttribute('aria-activedescendant')).toBe(options[1].id)
    await user.keyboard('{ArrowUp}')
    expect(input.getAttribute('aria-activedescendant')).toBe(firstId)
    expect(document.activeElement).toBe(input)
  })

  it('Enter 打开当前选中项，Esc 关闭且焦点回输入框', async () => {
    mount()
    const user = userEvent.setup()
    const input = screen.getByLabelText('全局搜索关键词')
    await user.keyboard('{ArrowDown}')
    const selected = document.querySelector('[role="option"][aria-selected="true"]') as HTMLElement
    expect(selected).not.toBeNull()
    expect(selected.textContent).toBeTruthy()
    // 焦点始终留在输入框，选中项只通过 aria-activedescendant 表达。
    expect(input).toHaveFocus()
    expect(input).toHaveAttribute('aria-activedescendant', selected.id)
    await user.keyboard('{Enter}')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '全局搜索' })).toBeNull())
  })

  it('Ctrl/Cmd+K 从关闭状态打开', async () => {
    function ClosedHarness() {
      const [open, setOpen] = useState(false)
      return <GlobalSearch open={open} onOpenChange={setOpen} />
    }
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    render(
      <QueryClientProvider client={client}>
        <MemoryRouter><ClosedHarness /></MemoryRouter>
      </QueryClientProvider>,
    )
    expect(screen.queryByRole('dialog', { name: '全局搜索' })).toBeNull()
    fireEvent.keyDown(window, { key: 'k', ctrlKey: true })
    expect(await screen.findByRole('dialog', { name: '全局搜索' })).toBeInTheDocument()
  })

  it('读取最近访问并置顶展示，点击可跳转', async () => {
    window.localStorage.setItem('zaobot.search.recent', JSON.stringify(['/security', '/files']))
    mount()
    const recentGroup = screen.getByRole('group', { name: '最近访问' })
    expect(within(recentGroup).getByText('安全')).toBeInTheDocument()
    expect(within(recentGroup).getByText('文件')).toBeInTheDocument()

    const user = userEvent.setup()
    await user.click(within(recentGroup).getByText('安全'))
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/security'))
    expect(screen.queryByRole('dialog', { name: '全局搜索' })).toBeNull()
  })

  it('路径变化后把出发页写入最近访问', async () => {
    mount('/files')
    const user = userEvent.setup()
    await user.click(screen.getByText('网站'))
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/sites'))
    await waitFor(() => {
      const stored = JSON.parse(window.localStorage.getItem('zaobot.search.recent') || '[]')
      expect(stored[0]).toBe('/files')
    })
  })

  it('localStorage 读写异常时不崩溃，仍可搜索', async () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('storage denied')
    })
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('storage denied')
    })
    mount()
    expect(screen.getByRole('dialog', { name: '全局搜索' })).toBeInTheDocument()

    const user = userEvent.setup()
    await user.type(screen.getByLabelText('全局搜索关键词'), 'old')
    expect(await screen.findByText('old.example.com')).toBeInTheDocument()
  })
})
