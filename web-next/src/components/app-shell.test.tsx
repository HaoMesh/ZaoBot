/* 外壳（D1）：用户菜单/主题、退出、must-change Banner、唯一改密框与五条校验、
 * dock 默认挂载、快捷键说明入口、侧栏主机/版本。 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'

const env = vi.hoisted(() => ({
  services: null as unknown,
  system: null as unknown,
  store: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/queries', () => ({ useSystemInfo: () => env.system }))
vi.mock('@/lib/agent/store', () => ({ useAgentStore: () => env.store }))
vi.mock('@/components/agent/agent-dock', () => ({ AgentDock: () => <div data-testid="agent-dock" /> }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { Shell } from './app-shell'
import { ThemeProvider } from '@/lib/theme'

interface ShellOptions {
  user?: { username: string; mustChangePassword: boolean } | null
  system?: { data?: unknown; isError?: boolean }
  path?: string
}

function setup(options: ShellOptions = {}) {
  const services = {
    status: 'authed',
    user: options.user === undefined ? { username: 'admin', mustChangePassword: false } : options.user,
    expired: false,
    error: null,
    api: {},
    runs: {},
    login: vi.fn(),
    loginTotp: vi.fn(),
    logout: vi.fn(() => Promise.resolve()),
    changePassword: vi.fn(() => Promise.resolve()),
    boot: vi.fn(),
  }
  env.services = services
  env.system = options.system ?? { data: { hostname: 'zaobot-1', zaobot_version: '0.11.0', arch: 'x86_64' }, isError: false }
  env.store = { setPage: vi.fn(), toggle: vi.fn(), setOpen: vi.fn() }

  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const tree = (path: string) => (
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[path]}>
          <Shell>
            <div>页面内容</div>
          </Shell>
        </MemoryRouter>
      </QueryClientProvider>
    </ThemeProvider>
  )
  const view = render(tree(options.path ?? '/'))
  return { services, view, rerender: (path = options.path ?? '/') => view.rerender(tree(path)) }
}

async function openUserMenu(name = 'admin') {
  const user = userEvent.setup()
  await user.click(screen.getByRole('button', { name: new RegExp(name) }))
  await screen.findByRole('menu')
  return user
}

function menuItem(name: string): HTMLElement {
  return screen.getByRole('menuitem', { name })
}

beforeAll(() => {
  class ResizeObserverMock {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  if (!('ResizeObserver' in globalThis)) {
    Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: ResizeObserverMock })
  }
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
})

beforeEach(() => {
  env.toast.success.mockClear()
  env.toast.error.mockClear()
})

afterEach(() => {
  env.services = null
})

function openPasswordDialog(user: ReturnType<typeof userEvent.setup>) {
  return user.click(screen.getByRole('menuitem', { name: '修改密码' }))
}

describe('外壳 · 用户菜单与主题', () => {
  it('用户菜单：修改密码、主题三档、退出登录都在，当前主题打勾', async () => {
    window.localStorage.setItem('zaobot.theme', 'dark')
    setup()
    await openUserMenu()

    expect(screen.getByRole('menuitem', { name: '修改密码' })).toBeInTheDocument()
    expect(screen.getByRole('menuitem', { name: '浅色' })).toBeInTheDocument()
    expect(screen.getByRole('menuitem', { name: '深色' })).toBeInTheDocument()
    expect(screen.getByRole('menuitem', { name: '跟随系统' })).toBeInTheDocument()
    expect(screen.getByRole('menuitem', { name: '退出登录' })).toBeInTheDocument()
    expect(menuItem('深色').querySelector('svg')).not.toBeNull()
    expect(menuItem('浅色').querySelector('svg')).toBeNull()
  })

  it('切主题后 storage 写了、html.dark 变了、勾跟着走', async () => {
    window.localStorage.setItem('zaobot.theme', 'dark')
    setup()
    const user = await openUserMenu()
    await user.click(screen.getByRole('menuitem', { name: '浅色' }))

    await waitFor(() => expect(window.localStorage.getItem('zaobot.theme')).toBe('light'))
    await waitFor(() => expect(document.documentElement).not.toHaveClass('dark'))

    await user.click(screen.getByRole('button', { name: /admin/ }))
    await screen.findByRole('menu')
    expect(menuItem('浅色').querySelector('svg')).not.toBeNull()
    expect(menuItem('深色').querySelector('svg')).toBeNull()
  })

  it('用户菜单：退出登录调用 services.logout', async () => {
    const { services } = setup()
    const user = await openUserMenu()
    await user.click(screen.getByRole('menuitem', { name: '退出登录' }))
    expect(services.logout).toHaveBeenCalledTimes(1)
  })

  it('初始密码：mustChangePassword 为真时 Banner 在，点按钮打开唯一改密框；标志清零后 Banner 消失', async () => {
    const { services, rerender } = setup({ user: { username: 'admin', mustChangePassword: true } })
    expect(screen.getByText('当前仍是初始密码')).toBeInTheDocument()
    expect(screen.getByText('它出现在安装日志里，可能已经被别人看到。')).toBeInTheDocument()

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '修改密码' }))
    expect(await screen.findByRole('dialog')).toHaveTextContent('修改密码')
    expect(document.querySelectorAll('#cpd-current')).toHaveLength(1)

    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())

    services.user = { username: 'admin', mustChangePassword: false }
    rerender()
    expect(screen.queryByText('当前仍是初始密码')).toBeNull()
  })

  it('改密入口唯一：菜单与 Banner 都打开同一个对话框，DOM 里不会出现两份 cpd-*', async () => {
    setup({ user: { username: 'admin', mustChangePassword: true } })
    const user = userEvent.setup()

    await user.click(screen.getByRole('button', { name: '修改密码' }))
    await screen.findByRole('dialog')
    expect(document.querySelectorAll('[id^="cpd-"]')).toHaveLength(3)
    expect(document.querySelectorAll('#cpd-current')).toHaveLength(1)
    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())

    await openUserMenu()
    await openPasswordDialog(user)
    await screen.findByRole('dialog')
    expect(document.querySelectorAll('#cpd-current')).toHaveLength(1)
  })
})

describe('外壳 · 改密对话框', () => {
  async function openDialog() {
    setup()
    const user = await openUserMenu()
    await openPasswordDialog(user)
    const dialog = await screen.findByRole('dialog')
    return { user, dialog, submit: within(dialog).getByRole('button', { name: '修改密码' }) }
  }

  it('五条前端校验各一条，且都不发请求', async () => {
    const { user, dialog, submit } = await openDialog()
    const current = within(dialog).getByLabelText('当前密码')
    const next = within(dialog).getByLabelText('新密码')
    const confirm = within(dialog).getByLabelText('确认新密码')
    const services = env.services as { changePassword: ReturnType<typeof vi.fn> }

    await user.click(submit)
    expect(within(dialog).getByRole('alert')).toHaveTextContent('请输入当前密码')

    await user.type(current, 'old-pass')
    await user.type(next, 'short')
    await user.click(submit)
    expect(within(dialog).getByRole('alert')).toHaveTextContent('密码至少 8 位')

    await user.clear(next)
    await user.type(next, 'a'.repeat(129))
    await user.click(submit)
    expect(within(dialog).getByRole('alert')).toHaveTextContent('密码不能超过 128 位')

    await user.clear(next)
    await user.type(next, ' pass123')
    await user.click(submit)
    expect(within(dialog).getByRole('alert')).toHaveTextContent('密码首尾不能有空格')

    await user.clear(next)
    await user.clear(current)
    await user.type(current, 'same-pass-1')
    await user.type(next, 'same-pass-1')
    await user.click(submit)
    expect(within(dialog).getByRole('alert')).toHaveTextContent('新密码不能与当前密码相同')

    await user.clear(next)
    await user.type(next, 'new-pass-1')
    await user.type(confirm, 'new-pass-2')
    await user.click(submit)
    expect(within(dialog).getByRole('alert')).toHaveTextContent('两次输入的新密码不一致')
    expect(services.changePassword).not.toHaveBeenCalled()
  })

  it('成功后对话框关闭；后端 400 的文案留在表单里，对话框不关', async () => {
    const { user, dialog, submit } = await openDialog()
    const services = env.services as { changePassword: ReturnType<typeof vi.fn> }

    await user.type(within(dialog).getByLabelText('当前密码'), 'old-pass')
    await user.type(within(dialog).getByLabelText('新密码'), 'new-pass-1')
    await user.type(within(dialog).getByLabelText('确认新密码'), 'new-pass-1')
    await user.click(submit)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(services.changePassword).toHaveBeenCalledWith('old-pass', 'new-pass-1')

    services.changePassword.mockRejectedValueOnce(
      new ApiError({ kind: 'http', status: 400, message: '新密码太弱', hint: '至少 8 位' }),
    )
    await openUserMenu('admin').then((next) => openPasswordDialog(next))
    const second = await screen.findByRole('dialog')
    await user.type(within(second).getByLabelText('当前密码'), 'old-pass')
    await user.type(within(second).getByLabelText('新密码'), 'new-pass-1')
    await user.type(within(second).getByLabelText('确认新密码'), 'new-pass-1')
    await user.click(within(second).getByRole('button', { name: '修改密码' }))
    expect(await within(second).findByRole('alert')).toHaveTextContent('新密码太弱（至少 8 位）')
    expect(screen.getByRole('dialog')).toBeInTheDocument()
  })
})

describe('外壳 · dock 与导航', () => {
  it('DOCK_READY 时 Bot 栏挂在非 Bot 页；/agent 页不渲染 dock', async () => {
    setup({ path: '/' })
    expect(screen.getByTestId('agent-dock')).toBeInTheDocument()
    screen.getByRole('button', { name: 'Bot 栏' })

    fireEvent.click(screen.getByRole('button', { name: 'Bot 栏' }))
    expect((env.store as { toggle: ReturnType<typeof vi.fn> }).toggle).toHaveBeenCalledTimes(1)

    cleanup()
    setup({ path: '/bot' })
    expect(screen.queryByTestId('agent-dock')).toBeNull()
  })

  it('? 打开快捷键说明，g 组合键列在表里', async () => {
    setup()
    fireEvent.keyDown(document, { key: '?' })
    const dialog = await screen.findByRole('dialog')
    expect(dialog).toHaveTextContent('快捷键')
    expect(within(dialog).getByText('网站')).toBeInTheDocument()
    expect(within(dialog).getByText('打开 / 收起 Bot 栏')).toBeInTheDocument()
  })

  it('导航：项是带 href 的链接，当前项（含子路由）有 aria-current', () => {
    setup({ path: '/' })
    const overview = screen.getByRole('link', { name: '总览' })
    expect(overview).toHaveAttribute('href', '/')
    expect(overview).toHaveAttribute('aria-current', 'page')
    expect(screen.getByRole('link', { name: '网站' })).not.toHaveAttribute('aria-current')

    cleanup()
    setup({ path: '/sites/example.com' })
    const sites = screen.getByRole('link', { name: '网站' })
    expect(sites).toHaveAttribute('href', '/sites')
    expect(sites).toHaveAttribute('aria-current', 'page')
    expect(screen.getByRole('link', { name: '总览' })).not.toHaveAttribute('aria-current')
  })

  it('导航：Bot 组紧接值班，定时任务只在 Bot 组出现', () => {
    setup({ path: '/' })
    const nav = screen.getByRole('navigation', { name: '主导航' })
    expect(within(nav).getByText('值班')).toBeInTheDocument()
    expect(within(nav).getByText('Bot')).toBeInTheDocument()
    expect(within(nav).getByRole('link', { name: '对话' })).toHaveAttribute('href', '/bot')
    expect(within(nav).queryByRole('link', { name: '助理' })).toBeNull()
    expect(within(nav).getByRole('link', { name: '应用' })).toHaveAttribute('href', '/assistants/apps')
    expect(within(nav).queryByRole('link', { name: '预设' })).toBeNull()
    expect(within(nav).queryByRole('link', { name: '技能' })).toBeNull()
    expect(within(nav).queryByRole('link', { name: '连接器（MCP）' })).toBeNull()
    expect(within(nav).getByRole('link', { name: '知识库' })).toHaveAttribute('href', '/assistants/knowledge')
    expect(within(nav).getAllByRole('link', { name: '定时任务' })).toHaveLength(1)
    expect(within(nav).getByRole('link', { name: '定时任务' })).toHaveAttribute('href', '/timers')
    const botSection = within(nav).getByText('Bot').closest('section')!
    expect(within(botSection).getAllByRole('link', { name: '记忆' })).toHaveLength(1)
    expect(within(botSection).getByRole('link', { name: '记忆' })).toHaveAttribute('href', '/bot?tab=memory')
    expect(within(botSection).getByRole('link', { name: '能做什么' })).toHaveAttribute('href', '/bot?tab=abilities')
    expect(within(botSection).getByRole('link', { name: '例行任务' })).toHaveAttribute('href', '/bot?tab=routines')
    expect(within(botSection).getByRole('link', { name: '设置' })).toHaveAttribute('href', '/bot?tab=settings')
    expect(within(nav).queryByRole('link', { name: 'Bot' })).toBeNull()
  })

  it('导航高亮：/agent?tab=memory 只点亮记忆，面包屑显示 Bot › 记忆', () => {
    setup({ path: '/bot?tab=memory' })
    const nav = screen.getByRole('navigation', { name: '主导航' })
    expect(within(nav).getByRole('link', { name: '记忆' })).toHaveAttribute('aria-current', 'page')
    expect(within(nav).getByRole('link', { name: '对话' })).not.toHaveAttribute('aria-current')
    const crumbs = screen.getByRole('navigation', { name: '面包屑' })
    expect(within(crumbs).getByText('Bot')).toBeInTheDocument()
    expect(within(crumbs).getByText('记忆')).toBeInTheDocument()
  })

  it('导航高亮：/assistants/apps?tab=connectors 下面包屑与高亮都是应用', () => {
    setup({ path: '/assistants/apps?tab=connectors' })
    const nav = screen.getByRole('navigation', { name: '主导航' })
    expect(within(nav).getByRole('link', { name: '应用' })).toHaveAttribute('aria-current', 'page')
    const crumbs = screen.getByRole('navigation', { name: '面包屑' })
    expect(within(crumbs).getByText('Bot')).toBeInTheDocument()
    expect(within(crumbs).getByText('应用')).toBeInTheDocument()
  })

  it('侧栏显示主机名与版本；/system/info 失败时显示破折号', () => {
    setup({ system: { data: { hostname: 'node-7', zaobot_version: '1.2.3', arch: 'aarch64' }, isError: false } })
    expect(screen.getByTitle('node-7')).toBeInTheDocument()
    expect(screen.getByTitle('v1.2.3 · aarch64')).toBeInTheDocument()

    cleanup()
    setup({ system: { isError: true } })
    expect(screen.getAllByTitle('—').length).toBeGreaterThanOrEqual(2)
  })

  it('切页时把基础路由标签写入 Bot 上下文', async () => {
    setup({ path: '/' })
    expect((env.store as { setPage: ReturnType<typeof vi.fn> }).setPage).toHaveBeenCalledWith('总览')

    cleanup()
    setup({ path: '/sites' })
    await waitFor(() =>
      expect((env.store as { setPage: ReturnType<typeof vi.fn> }).setPage).toHaveBeenCalledWith('网站'),
    )
  })
})
