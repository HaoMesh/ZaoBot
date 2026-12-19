/* 统一日志中心（/logs）测试：页签懒加载、应用列表、tail、下载、清空与取消。
 *
 * 接口全部用假实现；密码框与确认框走真实组件，密码由 mock 的 reauth.ask 提供。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns } from '@/lib/runs'
import {
  APP_LOG_GROUPS,
  JOURNAL_ALL_SOURCE,
  LOG_PAGE_TABS,
  appLogConfirmText,
  defaultAppLogId,
  filterAppLogs,
  groupAppLogs,
  logSourceGroup,
  logSourceLevelCapable,
  normalizeLogPageTab,
  type AppLogItem,
  type LogSource,
} from '@/lib/logs'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

const ask = vi.hoisted(() => vi.fn())

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { LogsPage } from './index'

/* ---------------- 夹具 ---------------- */

const SOURCES: { items: LogSource[] } = {
  items: [
    { id: 'zaobot-audit', name: '面板审计', kind: 'db', available: true },
    { id: 'zaobot-login', name: '登录记录', kind: 'db', available: true },
    { id: 'journal-zaobot', name: '面板服务日志', kind: 'journal', available: true },
    { id: 'journal-cron', name: '计划任务服务日志', kind: 'journal', available: true },
    { id: 'journal-ssh', name: 'SSH 服务日志', kind: 'journal', available: true },
    { id: 'journal-fail2ban', name: 'fail2ban 服务日志', kind: 'journal', available: false, note: 'systemd 单元不存在' },
    { id: 'nginx-access:example.com', name: '站点访问日志 · example.com', kind: 'file', available: true },
  ],
}

const APP_ITEMS: AppLogItem[] = [
  {
    id: 'app-docker:web',
    name: 'web',
    kind: 'docker',
    state: 'running',
    description: 'nginx:latest',
    available: true,
    clearable: true,
  },
  {
    id: 'app-docker:db',
    name: 'db',
    kind: 'docker',
    state: 'exited',
    description: 'postgres:16',
    available: true,
    clearable: true,
  },
  {
    id: 'app-unit:nginx.service',
    name: 'nginx',
    kind: 'systemd',
    state: 'active',
    description: 'A high performance web server',
    available: true,
    clearable: false,
    note: 'journald 不支持按单元删除；请使用“清理系统日志”',
  },
  {
    id: 'app-unit:cron.service',
    name: 'cron',
    kind: 'systemd',
    state: 'inactive',
    description: 'Regular background program processing daemon',
    available: false,
    clearable: false,
    note: '单元未运行',
  },
]

const APP_LOGS = {
  items: APP_ITEMS,
  docker: { installed: true, reason: null },
  note: null,
}

const LINES = ['line one', 'line two', '    spaces kept']

const AUDIT_ITEMS = [
  { id: 1, ts: 1_700_000_000, username: 'admin', ip: '10.0.0.1', action: 'login', detail: '登录成功' },
]

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST' | 'PUT' | 'DELETE' | 'RAW'
  path: string
  body?: Record<string, unknown>
  query?: Record<string, unknown>
}
type Handler = (call: Call) => unknown

function makeApi(handlers: Record<string, Handler>) {
  const calls: Call[] = []
  function invoke(call: Call): Promise<unknown> {
    const handler = handlers[call.method + ' ' + call.path]
    if (!handler) {
      return Promise.reject(new ApiError({ kind: 'http', status: 404, message: '没有处理 ' + call.method + ' ' + call.path }))
    }
    try {
      return Promise.resolve(handler(call))
    } catch (error) {
      return Promise.reject(error)
    }
  }
  const api = {
    get: (path: string, options: { query?: Record<string, unknown> } = {}) => {
      const call: Call = { method: 'GET', path, query: options.query }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, body?: Record<string, unknown>) => {
      const call: Call = { method: 'POST', path, body }
      calls.push(call)
      return invoke(call)
    },
    put: (path: string, body?: Record<string, unknown>) => {
      const call: Call = { method: 'PUT', path, body }
      calls.push(call)
      return invoke(call)
    },
    del: (path: string, body?: Record<string, unknown>) => {
      const call: Call = { method: 'DELETE', path, body }
      calls.push(call)
      return invoke(call)
    },
    raw: (path: string, options: { query?: Record<string, unknown> } = {}) => {
      const call: Call = { method: 'RAW', path, query: options.query }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /audit': () => ({ items: AUDIT_ITEMS, total: AUDIT_ITEMS.length }),
    'GET /audit/actions': () => ({ actions: ['login'] }),
    'GET /settings': () => ({ items: [] }),
    'GET /alerts/rules': () => ({ items: [] }),
    'GET /alerts/events': () => ({ items: [] }),
    'GET /logs/sources': () => clone(SOURCES),
    'GET /logs/apps': () => clone(APP_LOGS),
    'GET /logs/tail': (call) => ({
      source: call.query?.source,
      lines: LINES,
      truncated: false,
      available: true,
    }),
    'RAW /logs/download': () => ({ text: async () => LINES.join('\n') }),
    'POST /logs/clear': () => ({ ok: true, cleared_bytes: 123 }),
  }
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  env.services = {
    status: 'authed',
    api: fake.api,
    runs: createRuns({ api: fake.api }),
    reauth: { ask },
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage(initial = '/logs') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/logs" element={<LogsPage />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage }
}

function sourceCalls(calls: Call[]) {
  return calls.filter((call) => call.method === 'GET' && call.path === '/logs/sources')
}

function appCalls(calls: Call[]) {
  return calls.filter((call) => call.method === 'GET' && call.path === '/logs/apps')
}

function tailCalls(calls: Call[]) {
  return calls.filter((call) => call.method === 'GET' && call.path === '/logs/tail')
}

function clearCalls(calls: Call[]) {
  return calls.filter((call) => call.method === 'POST' && call.path === '/logs/clear')
}

function lastTail(calls: Call[]) {
  return tailCalls(calls).at(-1)?.query || {}
}

function appButton(id: string) {
  return document.querySelector('button[data-app-id="' + id + '"]') as HTMLButtonElement
}

async function switchTab(name: string) {
  const tab = screen.getByRole('tab', { name })
  fireEvent.mouseDown(tab)
  await userEvent.setup().click(tab)
  await waitFor(() => expect(tab).toHaveAttribute('aria-selected', 'true'))
}

async function mountApp(overrides: Record<string, Handler> = {}) {
  const fake = setup(overrides)
  fake.renderPage('/logs?tab=app')
  await screen.findByRole('region', { name: '应用日志视图' })
  await waitFor(() => expect(tailCalls(fake.calls).length).toBeGreaterThan(0))
  return fake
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
  if (!HTMLElement.prototype.scrollIntoView) HTMLElement.prototype.scrollIntoView = vi.fn()
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
})

beforeEach(() => {
  ask.mockReset()
  ask.mockResolvedValue('secret')
  env.toast.success.mockClear()
  env.toast.error.mockClear()
})

afterEach(() => {
  vi.useRealTimers()
})

/* ============================================================
 * 纯函数
 * ============================================================ */

describe('日志中心纯函数', () => {
  it('页签只接受已知值，默认操作日志', () => {
    expect(LOG_PAGE_TABS.map((tab) => tab.id)).toEqual(['operation', 'login', 'runtime', 'app', 'cron'])
    expect(normalizeLogPageTab('app')).toBe('app')
    expect(normalizeLogPageTab('登录')).toBe('operation')
    expect(normalizeLogPageTab(null)).toBe('operation')
  })

  it('应用按 Docker / 系统服务分组，默认选第一个可用项', () => {
    const groups = groupAppLogs(APP_ITEMS)
    expect(groups.map((group) => group.id)).toEqual(APP_LOG_GROUPS.map((group) => group.id))
    expect(groups[0].items.map((item) => item.name)).toEqual(['web', 'db'])
    expect(groups[1].items.map((item) => item.name)).toEqual(['nginx', 'cron'])
    expect(defaultAppLogId(APP_ITEMS)).toBe('app-docker:web')
    expect(defaultAppLogId(APP_ITEMS.filter((item) => item.id !== 'app-docker:web'))).toBe('app-docker:db')
    expect(defaultAppLogId([{ id: 'a', available: false }])).toBeNull()
  })

  it('搜索匹配名称与描述，不区分大小写', () => {
    expect(filterAppLogs(APP_ITEMS, 'NGINX').map((item) => item.id)).toEqual(['app-docker:web', 'app-unit:nginx.service'])
    expect(filterAppLogs(APP_ITEMS, 'postgres').map((item) => item.id)).toEqual(['app-docker:db'])
    expect(filterAppLogs(APP_ITEMS, '  ')).toHaveLength(APP_ITEMS.length)
  })

  it('app 前缀归入系统服务组；级别能力 unit 有、docker 无', () => {
    expect(logSourceGroup({ id: 'app-unit:nginx.service' })).toBe('service')
    expect(logSourceGroup({ id: 'app-docker:web' })).toBe('service')
    expect(logSourceLevelCapable({ id: 'app-unit:nginx.service' })).toBe(true)
    expect(logSourceLevelCapable({ id: 'app-docker:web' })).toBe(false)
    expect(logSourceLevelCapable({ id: 'journal-cron' })).toBe(true)
    expect(appLogConfirmText({ id: 'app-docker:web', name: 'web' })).toBe('web')
    expect(appLogConfirmText({ id: 'app-docker:web' })).toBe('web')
  })
})

/* ============================================================
 * 页签与懒加载
 * ============================================================ */

describe('日志页签', () => {
  it('默认在操作日志；登录 / 运行 / 计划任务 / 应用只在激活后请求各自来源', async () => {
    const fake = setup()
    fake.renderPage()
    expect(await screen.findByRole('form', { name: '审计筛选' })).toBeInTheDocument()
    expect(sourceCalls(fake.calls)).toHaveLength(0)
    expect(appCalls(fake.calls)).toHaveLength(0)
    expect(screen.getByRole('heading', { level: 1, name: '日志与告警' })).toBeInTheDocument()
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent)).toEqual([
      '操作日志', '登录日志', '运行日志', '应用日志', '计划任务日志', '告警规则', '告警事件',
    ])
    expect(screen.getByRole('tab', { name: '操作日志' })).toHaveAttribute('aria-selected', 'true')

    await switchTab('登录日志')
    await waitFor(() => expect(sourceCalls(fake.calls)).toHaveLength(1))
    await waitFor(() => expect(lastTail(fake.calls).source).toBe('zaobot-login'))
    expect(appCalls(fake.calls)).toHaveLength(0)

    await switchTab('运行日志')
    await waitFor(() => expect(lastTail(fake.calls).source).toBe('zaobot-audit'))

    await switchTab('计划任务日志')
    await waitFor(() => expect(lastTail(fake.calls).source).toBe('journal-cron'))

    await switchTab('应用日志')
    await screen.findByRole('region', { name: '应用日志视图' })
    await waitFor(() => expect(appCalls(fake.calls)).toHaveLength(1))
    await waitFor(() => expect(lastTail(fake.calls).source).toBe('app-docker:web'))
  })

  it('七个顶层页签按需挂载；告警只请求当前规则或事件', async () => {
    const fake = setup()
    fake.renderPage()
    expect(await screen.findByRole('form', { name: '审计筛选' })).toBeInTheDocument()
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent)).toEqual([
      '操作日志', '登录日志', '运行日志', '应用日志', '计划任务日志', '告警规则', '告警事件',
    ])
    expect(fake.calls.filter((call) => call.path.startsWith('/alerts/'))).toHaveLength(0)

    await switchTab('告警规则')
    expect(await screen.findByRole('table', { name: '告警规则' })).toBeInTheDocument()
    expect(fake.calls.filter((call) => call.path === '/alerts/rules')).toHaveLength(1)
    expect(fake.calls.filter((call) => call.path === '/alerts/events')).toHaveLength(0)

    await switchTab('告警事件')
    expect(await screen.findByRole('table', { name: '最近发送记录' })).toBeInTheDocument()
    expect(fake.calls.filter((call) => call.path === '/alerts/events')).toHaveLength(1)

    await switchTab('操作日志')
    expect(await screen.findByRole('form', { name: '审计筛选' })).toBeInTheDocument()
    expect(screen.queryByRole('table', { name: '最近发送记录' })).toBeNull()
    expect(screen.queryByRole('table', { name: '告警规则' })).toBeNull()
  })

  it('地址里的未知页签落回操作日志', async () => {
    const fake = setup()
    fake.renderPage('/logs?tab=bogus')
    expect(await screen.findByRole('form', { name: '审计筛选' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '操作日志' })).toHaveAttribute('aria-selected', 'true')
  })
})

/* ============================================================
 * 应用列表与 tail
 * ============================================================ */

describe('应用日志列表', () => {
  it('按 Docker / 系统服务分组并显示状态、描述；搜索按名称或描述过滤', async () => {
    await mountApp()
    expect(screen.getAllByRole('heading', { level: 2 }).map((node) => node.textContent)).toEqual([
      'Docker 容器',
      '系统服务',
    ])
    expect(appButton('app-docker:web')).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByText('Docker 容器')).toBeInTheDocument()
    expect(screen.getAllByText('web').length).toBeGreaterThan(0)
    expect(screen.getByText('nginx:latest')).toBeInTheDocument()
    expect(screen.getByText('A high performance web server')).toBeInTheDocument()
    expect(screen.getAllByText('running').length).toBeGreaterThan(0)

    const search = screen.getByLabelText('搜索应用') as HTMLInputElement
    fireEvent.change(search, { target: { value: 'postgres' } })
    await waitFor(() => expect(appButton('app-docker:web')).toBeNull())
    expect(appButton('app-docker:db')).toBeInTheDocument()

    fireEvent.change(search, { target: { value: 'nginx' } })
    await waitFor(() => expect(appButton('app-unit:nginx.service')).toBeInTheDocument())
    expect(appButton('app-docker:web')).toBeInTheDocument()
    expect(appButton('app-docker:db')).toBeNull()
  })

  it('默认选第一个可用应用；点击其他应用重取 tail，不可用项点不动', async () => {
    const fake = await mountApp()
    expect(lastTail(fake.calls).source).toBe('app-docker:web')
    const before = tailCalls(fake.calls).length

    await userEvent.setup().click(appButton('app-docker:db'))
    await waitFor(() => expect(tailCalls(fake.calls).length).toBe(before + 1))
    expect(lastTail(fake.calls).source).toBe('app-docker:db')
    expect(appButton('app-docker:db')).toHaveAttribute('aria-pressed', 'true')

    const after = tailCalls(fake.calls).length
    await userEvent.setup().click(appButton('app-unit:cron.service'))
    await act(async () => { await Promise.resolve() })
    expect(tailCalls(fake.calls).length).toBe(after)
    expect(appButton('app-unit:cron.service')).toHaveAttribute('aria-disabled', 'true')
  })

  it('移动端下拉按分组列出应用并可切换', async () => {
    const fake = await mountApp()
    const picker = document.getElementById('app-logs-source-mobile') as HTMLSelectElement
    expect(picker).toBeInTheDocument()
    expect(picker.value).toBe('app-docker:web')
    expect(picker.querySelectorAll('optgroup')).toHaveLength(2)
    expect(Array.from(picker.options).filter((option) => option.disabled)).toHaveLength(1)

    const before = tailCalls(fake.calls).length
    fireEvent.change(picker, { target: { value: 'app-unit:nginx.service' } })
    await waitFor(() => expect(tailCalls(fake.calls).length).toBe(before + 1))
    expect(lastTail(fake.calls).source).toBe('app-unit:nginx.service')
  })

  it('Docker 未安装时给提示且不列出容器', async () => {
    const fake = setup({
      'GET /logs/apps': () => ({
        items: APP_ITEMS,
        docker: { installed: false, reason: '没有找到 docker 命令' },
        note: null,
      }),
    })
    fake.renderPage('/logs?tab=app')
    expect(await screen.findByText('Docker 未安装')).toBeInTheDocument()
    expect(screen.getByText('没有找到 docker 命令')).toBeInTheDocument()
    expect(appButton('app-docker:web')).toBeNull()
    expect(appButton('app-unit:nginx.service')).toBeInTheDocument()
    await waitFor(() => expect(lastTail(fake.calls).source).toBe('app-unit:nginx.service'))
  })

  it('Docker 客户端存在但 daemon 不可用时也显示原因', async () => {
    const fake = setup({
      'GET /logs/apps': () => ({
        items: APP_ITEMS.filter((item) => item.kind !== 'docker'),
        docker: { installed: true, reason: '无法连接 Docker daemon：permission denied' },
        note: null,
      }),
    })
    fake.renderPage('/logs?tab=app')
    expect(await screen.findByText('Docker 不可用')).toBeInTheDocument()
    expect(screen.getByText('无法连接 Docker daemon：permission denied')).toBeInTheDocument()
    await waitFor(() => expect(lastTail(fake.calls).source).toBe('app-unit:nginx.service'))
  })

  it('日志行是 pre 文本节点，标签字样不会变成元素', async () => {
    const evil = ['</pre><b>injected</b>', '<script>bad()</script>']
    await mountApp({ 'GET /logs/tail': () => ({ lines: evil, truncated: false, available: true }) })
    await waitFor(() => expect(screen.getByLabelText('日志内容：web').textContent).toBe(evil.join('\n')))
    const pre = screen.getByLabelText('日志内容：web')
    expect(pre.querySelector('b, script')).toBeNull()
    expect(Array.from(pre.childNodes).every((node) => node.nodeType === 3)).toBe(true)
  })

  it('来源不可读时显示如实空态而不是空行', async () => {
    await mountApp({
      'GET /logs/tail': () => ({ source: 'app-docker:web', lines: [], truncated: false, available: false }),
    })
    expect(await screen.findByText('这个来源现在还读不到内容')).toBeInTheDocument()
    expect(screen.getByText('服务没有运行，或日志文件还没有生成。')).toBeInTheDocument()
  })
})

/* ============================================================
 * 下载
 * ============================================================ */

describe('应用日志下载', () => {
  it('下载链接编码来源 id，切应用后跟着变', async () => {
    await mountApp()
    expect(screen.getByRole('link', { name: /下载/ })).toHaveAttribute(
      'href',
      '/api/logs/download?source=app-docker%3Aweb',
    )
    expect(screen.getByRole('link', { name: /下载/ })).toHaveAttribute('download', 'app-docker_web.log')

    await userEvent.setup().click(appButton('app-docker:db'))
    await waitFor(() => {
      expect(screen.getByRole('link', { name: /下载/ })).toHaveAttribute(
        'href',
        '/api/logs/download?source=app-docker%3Adb',
      )
    })
    expect(screen.getByRole('link', { name: /下载/ })).toHaveAttribute('download', 'app-docker_db.log')
  })

  it('点击下载失败时用 toast 说明原因', async () => {
    await mountApp({
      'RAW /logs/download': () => {
        throw new ApiError({ kind: 'http', status: 404, message: '容器日志不存在', hint: '容器可能已被删除' })
      },
    })
    await userEvent.setup().click(screen.getByRole('link', { name: /下载/ }))
    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith(
      '下载失败：容器日志不存在（容器可能已被删除）',
    ))
  })
})

/* ============================================================
 * 清空
 * ============================================================ */

describe('清空容器日志', () => {
  it('确认容器名 + 当前密码后 POST，成功刷新 tail', async () => {
    const fake = await mountApp()
    const before = tailCalls(fake.calls).length

    await userEvent.setup().click(screen.getByRole('button', { name: '清空' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '清空容器日志' })).toBeInTheDocument()
    const input = within(dialog).getByLabelText('输入确认')
    const submit = within(dialog).getByRole('button', { name: '继续' })
    expect(submit).toBeDisabled()
    await userEvent.setup().type(input, 'web')
    expect(submit).not.toBeDisabled()
    await userEvent.setup().click(submit)

    await waitFor(() => expect(clearCalls(fake.calls)).toHaveLength(1))
    expect(clearCalls(fake.calls)[0].body).toEqual({
      source: 'app-docker:web',
      confirm: 'web',
      password: 'secret',
    })
    expect(ask).toHaveBeenCalledWith(expect.objectContaining({ title: '需要当前密码' }))
    expect(env.toast.success).toHaveBeenCalledWith('容器日志已清空（123 字节）')
    await waitFor(() => expect(tailCalls(fake.calls).length).toBe(before + 1))
  })

  it('取消密码框时不发 POST', async () => {
    ask.mockResolvedValue(null)
    const fake = await mountApp()

    await userEvent.setup().click(screen.getByRole('button', { name: '清空' }))
    const dialog = await screen.findByRole('dialog')
    await userEvent.setup().type(within(dialog).getByLabelText('输入确认'), 'web')
    await userEvent.setup().click(within(dialog).getByRole('button', { name: '继续' }))

    await waitFor(() => expect(ask).toHaveBeenCalled())
    await act(async () => { await Promise.resolve() })
    expect(clearCalls(fake.calls)).toHaveLength(0)
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('后端拒绝时用 toast 显示原因，不假装成功', async () => {
    const fake = await mountApp({
      'POST /logs/clear': () => {
        throw new ApiError({ kind: 'http', status: 400, message: '当前密码不正确' })
      },
    })

    await userEvent.setup().click(screen.getByRole('button', { name: '清空' }))
    const dialog = await screen.findByRole('dialog')
    await userEvent.setup().type(within(dialog).getByLabelText('输入确认'), 'web')
    await userEvent.setup().click(within(dialog).getByRole('button', { name: '继续' }))

    await waitFor(() => expect(clearCalls(fake.calls)).toHaveLength(1))
    expect(env.toast.error).toHaveBeenCalledWith('清空日志失败：当前密码不正确')
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('系统服务不显示清空按钮，只显示 note', async () => {
    const fake = await mountApp()
    await userEvent.setup().click(appButton('app-unit:nginx.service'))
    await waitFor(() => expect(lastTail(fake.calls).source).toBe('app-unit:nginx.service'))
    expect(screen.queryByRole('button', { name: '清空' })).toBeNull()
    expect(screen.getByText('journald 不支持按单元删除；请使用“清理系统日志”')).toBeInTheDocument()
  })
})

describe('清理系统日志（journal-all）', () => {
  it('确认文字 + 当前密码后 POST keep_days=7', async () => {
    const fake = await mountApp()
    await userEvent.setup().click(screen.getByRole('button', { name: '清理系统日志' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '清理系统日志' })).toBeInTheDocument()
    expect(within(dialog).getByText(/只保留最近 7 天/)).toBeInTheDocument()
    const submit = within(dialog).getByRole('button', { name: '继续' })
    expect(submit).toBeDisabled()
    await userEvent.setup().type(within(dialog).getByLabelText('输入确认'), '清理系统日志')
    await userEvent.setup().click(submit)

    await waitFor(() => expect(clearCalls(fake.calls)).toHaveLength(1))
    expect(clearCalls(fake.calls)[0].body).toEqual({
      source: JOURNAL_ALL_SOURCE,
      confirm: JOURNAL_ALL_SOURCE,
      password: 'secret',
      keep_days: 7,
    })
    expect(env.toast.success).toHaveBeenCalledWith('系统日志已清理，只保留最近 7 天')
  })
})
