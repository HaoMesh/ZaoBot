/* 系统服务页（M22-02）：列表、搜索、筛选、空态、非 systemd note、
 * 详情抽屉与 journal、六个受控动作（可用性/禁用原因/确认/密码/confirm_unit）、
 * 「所有 POST 只到 /playbooks/{id}/run」以及 375 版式。 */

import type { ReactNode } from 'react'
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, useLocation, useNavigate } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns } from '@/lib/runs'

const env = vi.hoisted(() => ({
  services: null as unknown,
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { ServicesPage } from './index'

type Call = { method: 'GET' | 'POST' | 'PUT' | 'DELETE'; path: string; query?: Record<string, unknown>; body?: unknown }
type Handler = (call: Call) => unknown

const ALL = [
  { unit: 'nginx.service', load: 'loaded', active: 'active', sub: 'running', description: 'A high performance web server' },
  { unit: 'ssh.service', load: 'loaded', active: 'active', sub: 'running', description: 'OpenBSD Secure Shell server', protected: true, protected_reason: 'SSH 是远程入口，面板拒绝对其启停' },
  { unit: 'bad.service', load: 'loaded', active: 'failed', sub: 'failed', description: 'Something broke' },
]

const FAILED = ALL[2]

const DETAIL = {
  item: {
    unit: 'nginx.service',
    exists: true,
    load_state: 'loaded',
    active_state: 'active',
    sub_state: 'running',
    unit_file_state: 'enabled',
    main_pid: 4211,
    exec_main_status: 0,
    active_since: 'Wed 2026-11-18 09:12:03 CST',
    description: 'A high performance web server',
    fragment_path: '/lib/systemd/system/nginx.service',
    protected: false,
  },
}

const SSH_DETAIL = {
  item: {
    unit: 'ssh.service',
    exists: true,
    load_state: 'loaded',
    active_state: 'active',
    sub_state: 'running',
    unit_file_state: 'enabled',
    main_pid: 900,
    description: 'OpenBSD Secure Shell server',
    protected: true,
    protected_reason: 'SSH 是远程入口，面板拒绝对其启停',
  },
}

const STOPPED_DETAIL = {
  item: {
    unit: 'nginx.service',
    exists: true,
    load_state: 'loaded',
    active_state: 'inactive',
    sub_state: 'dead',
    unit_file_state: 'disabled',
    main_pid: 0,
    description: 'A high performance web server',
    protected: false,
  },
}

const LOGS = {
  source: 'journal',
  unit: 'nginx.service',
  line_count: 2,
  text: '2026-11-18T10:00:00+0800 host nginx[1]: started\n2026-11-18T10:00:02+0800 host nginx[1]: listening on 80',
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function makeApi(handlers: Record<string, Handler>) {
  const calls: Call[] = []
  function invoke(call: Call) {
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
  const record = (method: Call['method'], path: string, query?: Record<string, unknown>, body?: unknown) => {
    const call: Call = { method, path, query, body }
    calls.push(call)
    return invoke(call)
  }
  const api = {
    get: (path: string, options: { query?: Record<string, unknown> } = {}) => record('GET', path, options.query),
    post: (path: string, body?: unknown) => record('POST', path, undefined, body),
    put: (path: string, body?: unknown) => record('PUT', path, undefined, body),
    del: (path: string, body?: unknown) => record('DELETE', path, undefined, body),
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /services': (call) => {
      const state = call.query?.state
      const items = state === 'failed' ? [FAILED] : state === 'running' ? ALL.slice(0, 2) : ALL
      return { items: clone(items), returned: items.length }
    },
    'GET /services/nginx.service': () => clone(DETAIL),
    'GET /services/nginx.service/logs': () => clone(LOGS),
    'GET /processes': () => ({
      total_processes: 1,
      returned: 1,
      total_memory_bytes: 1024,
      items: [{ pid: 42, name: 'worker', cpu_percent: 1, mem_percent: 1, rss_bytes: 1024, actions_available: [] }],
    }),
    'POST /playbooks/service_start/run': playbookReply(),
    'POST /playbooks/service_stop/run': playbookReply(),
    'POST /playbooks/service_restart/run': playbookReply(),
    'POST /playbooks/service_reload/run': playbookReply(),
    'POST /playbooks/service_enable/run': playbookReply(),
    'POST /playbooks/service_disable/run': playbookReply(),
  }
}

/** 预演/执行共用的剧本响应。dry 失败时真实执行不会发生。 */
function playbookReply({ dryStatus = 'dry_run', runStatus = 'ok' }: { dryStatus?: string; runStatus?: string } = {}): Handler {
  return (call) => {
    const body = (call.body ?? {}) as { dry_run?: boolean }
    const dry = Boolean(body.dry_run)
    return {
      run: {
        id: dry ? 'r_dry' : 'r_run',
        playbook_id: 'service_stop',
        playbook_name: '停止服务',
        status: dry ? dryStatus : runStatus,
        dry_run: dry,
        report: [],
        started_at: 1,
        finished_at: 2,
      },
    }
  }
}

function setup(overrides: Record<string, Handler> = {}, initialEntry = '/services') {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  const runs = createRuns({ api: fake.api })
  env.services = {
    status: 'authed',
    api: fake.api,
    runs,
    reauth: { ask: async () => null },
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage(extra?: ReactNode) {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initialEntry]}>
          <ServicesPage />
          {extra}
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage }
}

function callsTo(calls: Call[], method: Call['method'], path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

async function openDrawer(unit = 'nginx.service') {
  const user = userEvent.setup()
  const fake = setup()
  fake.renderPage()
  await screen.findByText(unit)
  await user.click(screen.getByRole('button', { name: '查看 ' + unit }))
  const drawer = await screen.findByRole('dialog', { name: new RegExp(unit) })
  return { user, fake, drawer }
}

async function openAction(user: ReturnType<typeof userEvent.setup>, drawer: HTMLElement, label: string, unit = 'nginx.service') {
  await user.click(within(drawer).getByRole('button', { name: label + ' ' + unit }))
  return screen.findByRole('dialog', { name: new RegExp('^' + label) })
}

async function confirmDialog(label: string) {
  return screen.findByRole('dialog', { name: new RegExp('^确认' + label) })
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
  env.services = null
})

afterEach(() => {
  vi.useRealTimers()
})

describe('服务列表', () => {
  it('渲染单位名、描述与状态，默认请求全部 200 条，并标出受保护单元', async () => {
    const fake = setup()
    fake.renderPage()

    expect(await screen.findByText('nginx.service')).toBeInTheDocument()
    expect(screen.getByText('ssh.service')).toBeInTheDocument()
    expect(screen.getByText('Web 服务器与反向代理，网站页依赖它')).toBeInTheDocument()
    expect(screen.getByText('系统服务')).toBeInTheDocument()
    expect(screen.queryByText('系统服务（原始描述见详情）')).toBeNull()
    const list = screen.getByRole('table', { name: '服务列表' })
    for (const title of ['单位', '用途', '状态', '子状态', '操作']) {
      expect(within(list).getByRole('columnheader', { name: title })).toBeInTheDocument()
    }
    expect(within(list).getAllByText('运行中')).toHaveLength(2)
    expect(within(list).getByText('失败')).toBeInTheDocument()
    expect(within(list).getByText('受保护')).toBeInTheDocument()
    expect(within(list).getByText('受保护')).toHaveAttribute('title', 'SSH 是远程入口，面板拒绝对其启停')

    const call = callsTo(fake.calls, 'GET', '/services')[0]
    expect(call.query).toEqual({ state: 'all', limit: 200 })
  })

  it('搜索按单位名与描述过滤', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await screen.findByText('nginx.service')

    await user.type(screen.getByLabelText('搜索服务'), 'secure shell')
    expect(screen.getByText('ssh.service')).toBeInTheDocument()
    expect(screen.queryByText('nginx.service')).toBeNull()
    expect(screen.getByText(/当前显示 1 个/)).toBeInTheDocument()
  })

  it('状态筛选会带 state=running 重新请求，并只显示运行中的服务', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await screen.findByText('nginx.service')

    await user.selectOptions(screen.getByLabelText('状态筛选'), 'running')
    await waitFor(() => {
      expect(callsTo(fake.calls, 'GET', '/services').some((call) => call.query?.state === 'running')).toBe(true)
    })
    expect(screen.getByText('nginx.service')).toBeInTheDocument()
    expect(screen.getByText('ssh.service')).toBeInTheDocument()
    expect(screen.queryByText('bad.service')).toBeNull()
  })

  it('空结果显示空态（不是错误）', async () => {
    const fake = setup({ 'GET /services': () => ({ items: [], returned: 0 }) })
    fake.renderPage()
    expect(await screen.findByText('没有可显示的服务')).toBeInTheDocument()
    expect(screen.queryByText('服务列表加载失败')).toBeNull()
  })

  it('非 systemd：展示后端 note，不把「读不到」写成 0 个服务', async () => {
    const note = '这台机器没有运行 systemd（容器里常见），systemctl 无法提供单元状态'
    const fake = setup({ 'GET /services': () => ({ items: [], returned: 0, note }) })
    fake.renderPage()

    expect(await screen.findByText(note)).toBeInTheDocument()
    expect(screen.getByText('服务列表附注')).toBeInTheDocument()
    expect(screen.queryByText('没有可显示的服务')).toBeNull()
    expect(screen.getByText('列表为空，原因见上方附注。')).toBeInTheDocument()
  })

  it('描述里的 HTML 按文本渲染（XSS 入口为零）', async () => {
    const payload = '<img src=x onerror=alert(1)>'
    const fake = setup({
      'GET /services': () => ({
        items: [{ unit: 'evil.service', active: 'active', sub: 'running', description: payload }],
        returned: 1,
      }),
    })
    fake.renderPage()
    expect(await screen.findByText('系统服务')).toBeInTheDocument()
    expect(screen.queryByText(/原始描述见详情/)).toBeNull()
    expect(document.body.textContent).not.toContain(payload)
    expect(document.querySelector('img')).toBeNull()
  })

  it('列表与筛选只发 GET；受控动作不在这里发生', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await screen.findByText('nginx.service')

    await user.type(screen.getByLabelText('搜索服务'), 'nginx')
    await user.selectOptions(screen.getByLabelText('状态筛选'), 'failed')
    await user.selectOptions(screen.getByLabelText('状态筛选'), 'all')
    await user.click(screen.getByRole('button', { name: '刷新服务列表' }))

    expect(fake.calls.length).toBeGreaterThan(0)
    expect(fake.calls.every((call) => call.method === 'GET')).toBe(true)
  })

  it('>50 条分页：第 2 页看到第 51 个；搜索变化回第 1 页；页脚合并刷新说明', async () => {
    const MANY = Array.from({ length: 120 }, (_, index) => ({
      unit: 'svc-' + String(index + 1).padStart(3, '0') + '.service',
      load: 'loaded',
      active: 'active',
      sub: 'running',
      description: '批量服务 ' + (index + 1),
    }))
    const fake = setup({
      'GET /services': () => ({ items: clone(MANY), returned: MANY.length }),
    })
    fake.renderPage()

    expect(await screen.findByText('svc-001.service')).toBeInTheDocument()
    expect(screen.getByText('第 1 / 3 页 · 共 120 条')).toBeInTheDocument()
    expect(screen.queryByText('svc-051.service')).toBeNull()

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '下一页' }))
    expect(await screen.findByText('svc-051.service')).toBeInTheDocument()
    expect(screen.getByText('第 2 / 3 页 · 共 120 条')).toBeInTheDocument()

    const pager = screen.getByText('第 2 / 3 页 · 共 120 条').closest('[data-slot="list-pager"]') as HTMLElement
    expect(within(pager).getByText(/每 30 秒自动刷新/)).toBeInTheDocument()
    expect(document.querySelectorAll('[data-slot="list-pager"]')).toHaveLength(1)
    expect(pager.className).toContain('flex-wrap')
    expect(screen.getByRole('button', { name: '上一页' }).className).toContain('max-[959px]:size-10')

    await user.type(screen.getByLabelText('搜索服务'), 's')
    expect(await screen.findByText('第 1 / 3 页 · 共 120 条')).toBeInTheDocument()
    expect(screen.getByText('svc-001.service')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '上一页' })).toBeDisabled()
  })
})

describe('服务与进程合并页', () => {
  function LocationProbe() {
    return <span data-testid="location-search">{useLocation().search}</span>
  }

  it('默认服务页签：统一页名，只请求服务列表', async () => {
    const fake = setup()
    fake.renderPage()

    expect(screen.getByRole('heading', { name: '服务与进程' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '服务' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('tab', { name: '进程' })).toHaveAttribute('aria-selected', 'false')
    expect(await screen.findByRole('table', { name: '服务列表' })).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/services')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/processes')).toHaveLength(0)
  })

  it('?tab=processes：直接激活进程页签，不请求服务列表', async () => {
    const fake = setup({}, '/services?tab=processes&state=failed')
    fake.renderPage()

    expect(screen.getByRole('heading', { name: '服务与进程' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '进程' })).toHaveAttribute('aria-selected', 'true')
    expect(await screen.findByRole('table', { name: '进程列表' })).toBeInTheDocument()
    expect(screen.queryByRole('table', { name: '服务列表' })).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/processes')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/services')).toHaveLength(0)
  })

  it('切换页签同步 URL 且保留服务筛选，未激活页签不请求', async () => {
    const user = userEvent.setup()
    const fake = setup({}, '/services?state=failed')
    fake.renderPage(<LocationProbe />)
    await screen.findByRole('table', { name: '服务列表' })
    expect(screen.getByTestId('location-search')).toHaveTextContent('?state=failed')

    await user.click(screen.getByRole('tab', { name: '进程' }))
    expect(await screen.findByRole('table', { name: '进程列表' })).toBeInTheDocument()
    expect(screen.getByTestId('location-search')).toHaveTextContent('?state=failed&tab=processes')
    expect(callsTo(fake.calls, 'GET', '/services')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/processes')).toHaveLength(1)

    await user.click(screen.getByRole('tab', { name: '服务' }))
    expect(await screen.findByRole('table', { name: '服务列表' })).toBeInTheDocument()
    expect(screen.getByLabelText('状态筛选')).toHaveValue('failed')
    expect(screen.getByTestId('location-search')).toHaveTextContent('?state=failed')
  })

  it('非法 tab 回落服务页签', async () => {
    const fake = setup({}, '/services?tab=unknown')
    fake.renderPage()
    expect(screen.getByRole('tab', { name: '服务' })).toHaveAttribute('aria-selected', 'true')
    expect(await screen.findByRole('table', { name: '服务列表' })).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/processes')).toHaveLength(0)
  })
})

describe('服务页深链（?state=）', () => {
  function LocationProbe() {
    const location = useLocation()
    return <span data-testid="location-search">{location.search}</span>
  }

  function JumpFailureLink() {
    const navigate = useNavigate()
    return (
      <button type="button" onClick={() => navigate('/services?state=failed')}>
        从总览跳转失败
      </button>
    )
  }

  it('?state=failed：筛选框为失败、请求带 failed，只显示失败项', async () => {
    const fake = setup({}, '/services?state=failed')
    fake.renderPage()

    expect(await screen.findByText('bad.service')).toBeInTheDocument()
    expect(screen.getByLabelText('状态筛选')).toHaveValue('failed')
    expect(screen.queryByText('nginx.service')).toBeNull()
    expect(screen.queryByText('ssh.service')).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/services')[0].query).toEqual({ state: 'failed', limit: 200 })
  })

  it('切换筛选同步 URL（replace），搜索词不写入 URL', async () => {
    const user = userEvent.setup()
    const fake = setup({}, '/services?state=all')
    fake.renderPage(<LocationProbe />)
    await screen.findByText('nginx.service')
    expect(screen.getByTestId('location-search').textContent).toBe('?state=all')

    await user.selectOptions(screen.getByLabelText('状态筛选'), 'failed')
    await waitFor(() => expect(screen.getByTestId('location-search').textContent).toBe('?state=failed'))
    await waitFor(() => expect(screen.queryByText('nginx.service')).toBeNull())
    expect(
      callsTo(fake.calls, 'GET', '/services').some((call) => call.query?.state === 'failed'),
    ).toBe(true)

    await user.type(screen.getByLabelText('搜索服务'), 'bad')
    expect(screen.getByTestId('location-search').textContent).toBe('?state=failed')
  })

  it('URL 的 state 变化时同步筛选（总览再次点击深链）', async () => {
    const user = userEvent.setup()
    const fake = setup({}, '/services?state=all')
    fake.renderPage(<JumpFailureLink />)
    await screen.findByText('nginx.service')
    expect(screen.getByLabelText('状态筛选')).toHaveValue('all')

    await user.click(screen.getByRole('button', { name: '从总览跳转失败' }))
    await waitFor(() => expect(screen.getByLabelText('状态筛选')).toHaveValue('failed'))
    expect(screen.queryByText('nginx.service')).toBeNull()
    expect(await screen.findByText('bad.service')).toBeInTheDocument()
  })

  it('非法 state=xx 回落全部', async () => {
    const fake = setup({}, '/services?state=xx')
    fake.renderPage(<LocationProbe />)

    expect(await screen.findByText('nginx.service')).toBeInTheDocument()
    expect(screen.getByLabelText('状态筛选')).toHaveValue('all')
    expect(screen.getByText('bad.service')).toBeInTheDocument()
    expect(screen.getByTestId('location-search').textContent).toBe('?state=xx')
    expect(callsTo(fake.calls, 'GET', '/services')[0].query).toEqual({ state: 'all', limit: 200 })
  })

  it('390：页面、列表卡与表格可收缩，无页面级横向溢出', async () => {
    const fake = setup({}, '/services?state=failed')
    const { container } = fake.renderPage()
    await screen.findByText('bad.service')

    const page = container.firstElementChild as HTMLElement
    expect(page.className).toContain('min-w-0')
    const table = screen.getByRole('table', { name: '服务列表' })
    expect(table.className).toContain('min-w-0')
    expect(table.className).toContain('[table-layout:fixed]')
    expect(table.className).not.toContain('min-w-[')
    const card = table.closest('[data-slot="card"]') as HTMLElement
    expect(card.className).toContain('overflow-hidden')
    const toolbar = document.querySelector('[data-slot="list-toolbar-row"]') as HTMLElement
    expect(toolbar.className).toContain('flex-wrap')
    const search = screen.getByLabelText('搜索服务').closest('div') as HTMLElement
    expect(search.className).toContain('w-full')
    expect(search.className).not.toContain('min-w-[240px]')
  })
})

describe('服务详情抽屉与受控动作按钮', () => {
  it('点击行打开详情：七个字段 + journal 原文 + 六个动作按钮', async () => {
    const { user, fake, drawer } = await openDrawer()

    expect(await within(drawer).findByText('/lib/systemd/system/nginx.service')).toBeInTheDocument()
    for (const label of ['Load', 'Active', 'Sub', 'UnitFileState', 'MainPID', 'ActiveSince', 'FragmentPath']) {
      expect(within(drawer).getByText(label)).toBeInTheDocument()
    }
    expect(within(drawer).getByText('4211')).toBeInTheDocument()
    expect(within(drawer).getByText('Wed 2026-11-18 09:12:03 CST')).toBeInTheDocument()

    const group = within(drawer).getByRole('group', { name: '服务受控动作' })
    for (const label of ['启动', '停止', '重启', '重载', '设置开机自启', '取消开机自启']) {
      expect(within(group).getByRole('button', { name: label + ' nginx.service' })).toBeInTheDocument()
    }

    const pre = (await within(drawer).findByText(/listening on 80/)).closest('pre')
    expect(pre?.textContent).toContain('started')
    expect(pre?.className).toContain('whitespace-pre-wrap')

    expect(callsTo(fake.calls, 'GET', '/services/nginx.service')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/services/nginx.service/logs')[0].query).toEqual({ lines: 200 })
    expect(fake.calls.some((call) => call.method !== 'GET')).toBe(false)
    void user
  })

  it('状态不适用时禁用并给出原因', async () => {
    const { drawer } = await openDrawer()
    const group = within(drawer).getByRole('group', { name: '服务受控动作' })

    expect(within(group).getByRole('button', { name: '启动 nginx.service' })).toBeDisabled()
    expect(within(group).getByRole('button', { name: '启动 nginx.service' })).toHaveAttribute('title', '服务已在运行')
    expect(within(group).getByRole('button', { name: '停止 nginx.service' })).toBeEnabled()
    expect(within(group).getByRole('button', { name: '重启 nginx.service' })).toBeEnabled()
    expect(within(group).getByRole('button', { name: '重载 nginx.service' })).toBeEnabled()
    expect(within(group).getByRole('button', { name: '设置开机自启 nginx.service' })).toBeDisabled()
    expect(within(group).getByRole('button', { name: '设置开机自启 nginx.service' })).toHaveAttribute('title', '已设置开机自启')
    expect(within(group).getByRole('button', { name: '取消开机自启 nginx.service' })).toBeEnabled()
  })

  it('受保护单元：六个按钮全部禁用并显示后端原因', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /services/ssh.service': () => clone(SSH_DETAIL),
      'GET /services/ssh.service/logs': () => ({ source: 'journal', unit: 'ssh.service', line_count: 0, text: '' }),
    })
    fake.renderPage()
    await screen.findByText('ssh.service')
    await user.click(screen.getByRole('button', { name: '查看 ssh.service' }))
    const drawer = await screen.findByRole('dialog', { name: /ssh\.service/ })

    expect(await within(drawer).findByText('该服务受保护')).toBeInTheDocument()
    expect(within(drawer).getByText('SSH 是远程入口，面板拒绝对其启停')).toBeInTheDocument()
    const group = within(drawer).getByRole('group', { name: '服务受控动作' })
    for (const label of ['启动', '停止', '重启', '重载', '设置开机自启', '取消开机自启']) {
      expect(within(group).getByRole('button', { name: label + ' ssh.service' })).toBeDisabled()
    }
  })

  it('非 systemd / 单元不存在：按钮禁用并给出原因', async () => {
    const note = '这台机器没有运行 systemd（容器里常见），systemctl 无法提供单元状态'
    const user = userEvent.setup()
    const fake = setup({
      'GET /services/nginx.service': () => ({ item: null, note }),
      'GET /services/nginx.service/logs': () => ({ source: 'journal', line_count: 0, text: '', note }),
    })
    fake.renderPage()
    await screen.findByText('nginx.service')
    await user.click(screen.getByRole('button', { name: '查看 nginx.service' }))
    const drawer = await screen.findByRole('dialog', { name: /nginx\.service/ })

    const group = within(drawer).getByRole('group', { name: '服务受控动作' })
    const stop = within(group).getByRole('button', { name: '停止 nginx.service' })
    expect(stop).toBeDisabled()
    expect(stop).toHaveAttribute('title', '这台机器没有可用的 systemd 服务状态（见上方附注）')
  })
})

describe('受控动作对话框', () => {
  it('取消零写：打开动作后取消，不产生任何 POST', async () => {
    const { user, fake, drawer } = await openDrawer()
    const dialog = await openAction(user, drawer, '停止')

    expect(within(dialog).getByText('systemctl stop nginx.service')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /^停止/ })).toBeNull())
    expect(fake.calls.some((call) => call.method === 'POST')).toBe(false)
  })

  it('执行前弹 danger 确认；缺密码不发真实请求；带密码后只 POST 到 /playbooks/*/run', async () => {
    const { user, fake, drawer } = await openDrawer()
    const dialog = await openAction(user, drawer, '停止')

    await user.click(within(dialog).getByRole('button', { name: '执行' }))
    const confirm = await confirmDialog('停止')
    expect(within(confirm).getByText(/执行会真的改动这台机器/)).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '确认停止' }))

    expect(await within(dialog).findByText('请输入当前密码')).toBeInTheDocument()
    expect(fake.calls.some((call) => call.method === 'POST')).toBe(false)

    await user.type(within(dialog).getByLabelText('当前密码'), 'SENTINEL-PW')
    await user.click(within(dialog).getByRole('button', { name: '执行' }))
    const confirm2 = await confirmDialog('停止')
    await user.click(within(confirm2).getByRole('button', { name: '确认停止' }))

    await waitFor(() => expect(screen.queryByRole('dialog', { name: /^停止/ })).toBeNull())
    const posts = fake.calls.filter((call) => call.method === 'POST')
    expect(posts).toHaveLength(2)
    expect(posts[0].path).toBe('/playbooks/service_stop/run')
    expect(posts[1].path).toBe('/playbooks/service_stop/run')
    expect(posts[0].body).toEqual({ params: { unit: 'nginx.service' }, dry_run: true })
    expect(posts[1].body).toEqual({ params: { unit: 'nginx.service' }, dry_run: false, password: 'SENTINEL-PW' })

    // 写入只走 /playbooks/*/run；绝不出现 /services/* 写请求。
    expect(posts.every((call) => call.path.startsWith('/playbooks/'))).toBe(true)
    expect(posts.some((call) => call.path.includes('/services/'))).toBe(false)
  })

  it('预演失败不触发真实执行', async () => {
    const { user, fake, drawer } = await openDrawerWith({
      'POST /playbooks/service_stop/run': playbookReply({ dryStatus: 'failed' }),
    })
    const dialog = await openAction(user, drawer, '停止')
    await user.click(within(dialog).getByRole('button', { name: '预演' }))
    expect(await within(dialog).findByText(/预演没有通过，未改动系统/)).toBeInTheDocument()
    expect(fake.calls.filter((call) => call.method === 'POST')).toHaveLength(1)
  })

  it('enable/disable 必须再次输入完整 unit 名；confirm_unit 进入请求参数', async () => {
    const { user, fake, drawer } = await openDrawerWith({
      'GET /services/nginx.service': () => clone(STOPPED_DETAIL),
      'POST /playbooks/service_enable/run': playbookReply(),
    })
    const dialog = await openAction(user, drawer, '设置开机自启')

    const input = within(dialog).getByLabelText('再次输入完整服务名')
    await user.type(input, 'nginx')
    await user.click(within(dialog).getByRole('button', { name: '执行' }))
    expect(await within(dialog).findByText(/请再次输入完整服务名/)).toBeInTheDocument()
    expect(fake.calls.some((call) => call.method === 'POST')).toBe(false)

    await user.clear(input)
    await user.type(input, 'nginx.service')
    await user.type(within(dialog).getByLabelText('当前密码'), 'SENTINEL-PW')
    await user.click(within(dialog).getByRole('button', { name: '执行' }))
    const confirm = await confirmDialog('设置开机自启')
    await user.click(within(confirm).getByRole('button', { name: '确认设置开机自启' }))

    await waitFor(() => expect(screen.queryByRole('dialog', { name: /^设置开机自启/ })).toBeNull())
    const posts = fake.calls.filter((call) => call.method === 'POST')
    expect(posts).toHaveLength(2)
    for (const post of posts) {
      expect(post.path).toBe('/playbooks/service_enable/run')
      expect((post.body as { params: Record<string, string> }).params).toEqual({
        unit: 'nginx.service',
        confirm_unit: 'nginx.service',
      })
    }
    expect((posts[1].body as { password?: string }).password).toBe('SENTINEL-PW')
  })

  it('忙碌态：预演未结束时按钮显示「预演中…」并禁用', async () => {
    let release!: (value: unknown) => void
    const pending = new Promise((resolve) => { release = resolve })
    const { user, drawer } = await openDrawerWith({
      'POST /playbooks/service_stop/run': () => pending,
    })
    const dialog = await openAction(user, drawer, '停止')

    fireEvent.click(within(dialog).getByRole('button', { name: '预演' }))
    expect(await within(dialog).findByText('预演中…')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '执行' })).toBeDisabled()

    release(playbookReply()({ method: 'POST', path: '/playbooks/service_stop/run', body: { dry_run: true } }))
    await waitFor(() => expect(within(dialog).getByRole('button', { name: '预演' })).toBeEnabled())
    void user
  })
})

async function openDrawerWith(overrides: Record<string, Handler>) {
  const user = userEvent.setup()
  const fake = setup(overrides)
  fake.renderPage()
  await screen.findByText('nginx.service')
  await user.click(screen.getByRole('button', { name: '查看 nginx.service' }))
  const drawer = await screen.findByRole('dialog', { name: /nginx\.service/ })
  return { user, fake, drawer }
}

describe('只读边界与 375 版式', () => {
  it('桌面操作列只留 icon 查看按钮，aria-label 与 title 保留完整 unit', async () => {
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '服务列表' })
    const header = within(list).getByRole('columnheader', { name: '操作' })
    expect(header.className).toContain('w-[48px]')

    const button = within(list).getByRole('button', { name: '查看 nginx.service' })
    expect(button).toHaveAttribute('data-size', 'icon-sm')
    expect(button.textContent).toBe('')
    expect(button).toHaveAttribute('title', '查看 nginx.service')
  })

  it('375：服务卡片压成三行（单位+状态 / 用途 / 子状态+受保护+查看），无横向滚动', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('nginx.service')
    const list = screen.getByRole('table', { name: '服务列表' })
    const row = screen.getByText('nginx.service').closest('tr') as HTMLElement

    expect(row.className).toContain('max-[959px]:grid')
    expect(row.className).toContain('max-[959px]:rounded-lg')

    expect(screen.getByText('nginx.service').closest('td')?.className)
      .toContain('max-[959px]:row-start-1')
    expect(screen.getByText('nginx.service').closest('td')?.className)
      .toContain('max-[959px]:col-start-1')

    const statusCell = within(row).getByText('运行中').closest('td')
    expect(statusCell?.className).toContain('max-[959px]:col-start-2')
    expect(statusCell?.className).toContain('max-[959px]:row-start-1')

    const purposeCell = within(row).getByText('Web 服务器与反向代理，网站页依赖它').closest('td')
    expect(purposeCell?.className).toContain('max-[959px]:col-span-2')
    expect(purposeCell?.className).toContain('max-[959px]:row-start-2')

    const subCell = within(row).getByText('running').closest('td')
    expect(subCell?.className).toContain('max-[959px]:row-start-3')

    const actionCell = within(row).getByRole('button', { name: '查看 nginx.service' }).closest('td')
    expect(actionCell?.className).toContain('max-[959px]:col-start-2')
    expect(actionCell?.className).toContain('max-[959px]:row-start-3')

    expect(list.className).not.toContain('min-w-[')
  })

  it('动作对话框在 375 下使用视口宽度、命令可换行，动作按钮两列', async () => {
    const { user, drawer } = await openDrawer()
    const group = within(drawer).getByRole('group', { name: '服务受控动作' })
    expect(group.className).toContain('grid-cols-2')

    const dialog = await openAction(user, drawer, '停止')
    expect(dialog.className).toContain('w-[calc(100vw-2rem)]')
    const command = within(dialog).getByText('systemctl stop nginx.service')
    expect(command.className).toContain('break-all')
  })

  it('整页没有 /services/* 写请求；受控动作只出现在 /playbooks/*/run', async () => {
    const { user, fake, drawer } = await openDrawer()
    const dialog = await openAction(user, drawer, '停止')
    await user.type(within(dialog).getByLabelText('当前密码'), 'SENTINEL-PW')
    await user.click(within(dialog).getByRole('button', { name: '执行' }))
    const confirm = await confirmDialog('停止')
    await user.click(within(confirm).getByRole('button', { name: '确认停止' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /^停止/ })).toBeNull())

    for (const call of fake.calls) {
      if (call.method === 'POST' || call.method === 'PUT' || call.method === 'DELETE') {
        expect(call.path.startsWith('/playbooks/')).toBe(true)
        expect(call.path.includes('/services')).toBe(false)
      }
    }
  })
})
