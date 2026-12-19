/* 合并后的日志与告警页：告警规则 / 事件、编辑器、测试删除与安全。
 *
 * 全部接口用假实现。夹具里的 webhook 地址带 token，用来证明界面只渲染
 * target_hint，不把明文 URL 带进 DOM、属性或 toast。 */

import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import type { AlertEvent, AlertRule } from '@/lib/alerts'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { LogsPage } from './index'
import { conditionText, isCertMetric, isEventMetric, normalizeAlertsTab, normalizeMetric } from '@/lib/alerts'

/* ---------------- 夹具 ---------------- */

const NOW = Math.floor(Date.now() / 1000)
const SECRET_URL = 'https://hooks.example.com/services/T000/B000?token=super-secret-token'

const RULE_CPU: AlertRule = {
  id: 'a_cpu000000001',
  name: 'CPU 使用率',
  metric: 'cpu',
  op: 'gt',
  threshold: 80,
  duration_min: 10,
  aggregate: 'avg',
  channel: 'webhook',
  enabled: true,
  state: 'ok',
  pending_since: null,
  firing_since: null,
  last_notified_at: NOW - 180,
  last_resolved_at: null,
  target_hint: 'https://hooks.example.com/****',
  /* 夹具故意多带一个明文字段：界面必须忽略它。 */
  target: SECRET_URL,
}

const RULE_MEM: AlertRule = {
  ...RULE_CPU,
  id: 'a_mem000000002',
  name: '内存偏高',
  metric: 'mem',
  threshold: 90,
  duration_min: 5,
  state: 'pending',
  pending_since: NOW - 120,
  last_notified_at: null,
  target: null,
  target_hint: 'https://hooks.example.com:8443/****',
}

const RULE_DISK: AlertRule = {
  ...RULE_CPU,
  id: 'a_disk000000003',
  name: '磁盘使用率',
  metric: 'disk',
  threshold: 90,
  duration_min: 5,
  state: 'firing',
  firing_since: NOW - 600,
  last_notified_at: NOW - 7200,
  target: null,
  target_hint: 'https://hooks.example.com/****',
}

const RULE_LOAD: AlertRule = {
  ...RULE_CPU,
  id: 'a_load000000004',
  name: '负载偏高',
  metric: 'load',
  threshold: 1,
  duration_min: 15,
  aggregate: 'all',
  enabled: false,
  state: 'firing',
  firing_since: NOW - 900,
  last_notified_at: NOW - 90000,
  target: null,
  target_hint: 'http://10.0.0.9:8080/****',
}

const RULE_LOGIN: AlertRule = {
  ...RULE_CPU,
  id: 'a_login00000005',
  name: '登录失败爆发',
  metric: 'login_failed',
  threshold: 5,
  duration_min: 10,
  state: 'ok',
  pending_since: null,
  firing_since: null,
  last_notified_at: null,
  target: null,
  target_hint: 'https://hooks.example.com/****',
}

const RULE_CERT: AlertRule = {
  ...RULE_CPU,
  id: 'a_cert000000006',
  name: '证书到期',
  metric: 'cert_days_left',
  op: 'lt',
  threshold: 14,
  duration_min: 60,
  state: 'ok',
  pending_since: null,
  firing_since: null,
  last_notified_at: null,
  target: null,
  target_hint: 'https://hooks.example.com/****',
}

const RULE_DISK_HEALTH: AlertRule = {
  ...RULE_CPU,
  id: 'a_dhealth000007',
  name: '磁盘健康',
  metric: 'disk_health',
  op: 'gt',
  threshold: 0,
  duration_min: 30,
  state: 'ok',
  pending_since: null,
  firing_since: null,
  last_notified_at: null,
  target: null,
  target_hint: 'https://hooks.example.com/****',
}

const RULE_DISK_TEMP: AlertRule = {
  ...RULE_CPU,
  id: 'a_dtemp00000008',
  name: '磁盘温度',
  metric: 'disk_temp',
  op: 'gt',
  threshold: 55,
  duration_min: 15,
  aggregate: 'all',
  state: 'ok',
  pending_since: null,
  firing_since: null,
  last_notified_at: null,
  target: null,
  target_hint: 'https://hooks.example.com/****',
}

const RULE_SSH_FAILED: AlertRule = {
  ...RULE_CPU,
  id: 'a_sshfail000009',
  name: 'SSH 爆破',
  metric: 'ssh_login_failed',
  threshold: 20,
  duration_min: 5,
  state: 'ok',
  pending_since: null,
  firing_since: null,
  last_notified_at: null,
  target: null,
  target_hint: 'https://hooks.example.com/****',
}

const RULE_SSH_SUCCESS: AlertRule = {
  ...RULE_CPU,
  id: 'a_sshok00000010',
  name: 'SSH 登录成功',
  metric: 'ssh_login_success',
  threshold: 1,
  duration_min: 30,
  state: 'ok',
  pending_since: null,
  firing_since: null,
  last_notified_at: null,
  target: null,
  target_hint: 'https://hooks.example.com/****',
}

const RULES = [RULE_CPU, RULE_MEM, RULE_DISK, RULE_LOAD, RULE_LOGIN]

const EVENTS: AlertEvent[] = [
  {
    id: 1,
    ts: NOW - 30,
    rule_id: RULE_DISK.id,
    rule_name: '磁盘使用率',
    kind: 'firing',
    value: 93.2,
    detail: 'HTTP 500: upstream timeout（响应片段）',
  },
  {
    id: 2,
    ts: NOW - 300,
    rule_id: RULE_CPU.id,
    rule_name: 'CPU 使用率',
    kind: 'resolved',
    value: 12.34,
    detail: null,
  },
  {
    id: 3,
    ts: NOW - 900,
    rule_id: RULE_LOAD.id,
    rule_name: '负载偏高',
    kind: 'disabled',
    value: null,
    detail: '规则已停用，此前告警未恢复',
  },
  {
    id: 4,
    ts: NOW - 3600,
    rule_id: RULE_CPU.id,
    rule_name: 'CPU 使用率',
    kind: 'error',
    value: null,
    detail: '连接失败（目标不可达或被拒绝）\n{"error":"nope"}',
  },
]

const SYSTEM = { hostname: 'demo', cpu_count: 4, zaobot_version: '1.0.0', arch: 'x86_64' }

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

/* ---------------- 假 API ---------------- */

type Method = 'GET' | 'POST' | 'PUT' | 'DELETE'
interface Call {
  method: Method
  path: string
  body?: Record<string, unknown>
  query?: Record<string, unknown>
}
type Handler = (call: Call) => unknown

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
    del: (path: string) => {
      const call: Call = { method: 'DELETE', path }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /audit': () => ({ items: [], total: 0 }),
    'GET /audit/actions': () => ({ actions: [] }),
    'GET /settings': () => ({ items: [] }),
    'GET /alerts/rules': () => ({ items: clone(RULES) }),
    'GET /alerts/events': () => ({ items: clone(EVENTS) }),
    'GET /system/info': () => clone(SYSTEM),
    'POST /alerts/rules/a_disk000000003/test': () => ({ ok: true }),
    'POST /alerts/rules/a_cpu000000001/test': () => ({ ok: true }),
    'DELETE /alerts/rules/a_disk000000003': () => ({ ok: true }),
    'POST /alerts/rules': (call) => ({ item: { ...clone(RULE_CPU), ...(call.body || {}) } }),
    'PUT /alerts/rules/a_cpu000000001': (call) => ({ item: { ...clone(RULE_CPU), ...(call.body || {}) } }),
  }
}

function LocationProbe() {
  const location = useLocation()
  return <div data-testid="location">{location.pathname + location.search}</div>
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  env.services = { status: 'authed', api: fake.api }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 60_000, staleTime: 0 } },
  })
  function renderPage(initial = '/logs?tab=alerts-rules') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/logs" element={<LogsPage />} />
          </Routes>
          <LocationProbe />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage }
}

function callsTo(calls: Call[], method: Method, path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

async function mountRules(overrides: Record<string, Handler> = {}) {
  const fake = setup(overrides)
  fake.renderPage()
  await screen.findByRole('table', { name: '告警规则' })
  return fake
}

async function mountEvents(overrides: Record<string, Handler> = {}) {
  const fake = setup(overrides)
  fake.renderPage('/logs?tab=alerts-events')
  await screen.findByRole('table', { name: '最近发送记录' })
  return fake
}

function ruleTable() {
  return screen.getByRole('table', { name: '告警规则' })
}

function ruleRow(name: string) {
  return within(ruleTable()).getByText(name).closest('tr') as HTMLElement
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
  env.toast.success.mockClear()
  env.toast.error.mockClear()
})

/* ============================================================
 * 路由与页签
 * ============================================================ */

describe('路由与页签', () => {
  it('默认打开规则页签，只请求规则', async () => {
    const fake = await mountRules()
    expect(screen.getByRole('heading', { level: 1, name: '日志与告警' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '告警规则' })).toHaveAttribute('aria-selected', 'true')
    expect(callsTo(fake.calls, 'GET', '/alerts/rules')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/alerts/events')).toHaveLength(0)
  })

  it('页签用全站新版 line 样式，页头带新建入口', async () => {
    await mountRules()
    const list = screen.getByRole('tablist', { name: '日志与告警页签' })
    expect(list).toHaveAttribute('data-variant', 'line')
    expect(list.className).toContain('border-b')
    expect(screen.getByRole('button', { name: '新建规则' })).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('tab', { name: '告警事件' }))
    expect(await screen.findByRole('heading', { level: 2, name: '最近发送' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '新建规则' })).toBeNull()
  })

  it('告警事件页签直达发送记录，规则与 system/info 都不请求', async () => {
    const fake = await mountEvents()
    expect(screen.getByRole('tab', { name: '告警事件' })).toHaveAttribute('aria-selected', 'true')
    expect(callsTo(fake.calls, 'GET', '/alerts/events')[0]?.query).toEqual({ limit: 50 })
    expect(callsTo(fake.calls, 'GET', '/alerts/rules')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/system/info')).toHaveLength(0)
  })

  it('非法页签回操作日志，不请求告警接口', async () => {
    const fake = setup()
    fake.renderPage('/logs?tab=nope')
    expect(await screen.findByRole('form', { name: '审计筛选' })).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/alerts/rules')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/alerts/events')).toHaveLength(0)
  })

  it('七个顶层页签同时存在，告警内容按需懒加载', async () => {
    const fake = await mountRules()
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent)).toEqual([
      '操作日志', '登录日志', '运行日志', '应用日志', '计划任务日志', '告警规则', '告警事件',
    ])
    expect(callsTo(fake.calls, 'GET', '/alerts/rules')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/alerts/events')).toHaveLength(0)
  })

  it('切换页签只拉对应接口，切回规则复用缓存', async () => {
    const fake = await mountRules()
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: '告警事件' }))
    expect(await screen.findByRole('table', { name: '最近发送记录' })).toBeInTheDocument()
    expect(screen.getByTestId('location')).toHaveTextContent('/logs?tab=alerts-events')
    expect(callsTo(fake.calls, 'GET', '/alerts/events')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/alerts/rules')).toHaveLength(1)

    await user.click(screen.getByRole('tab', { name: '告警规则' }))
    expect(await screen.findByRole('table', { name: '告警规则' })).toBeInTheDocument()
    expect(screen.getByTestId('location')).toHaveTextContent('/logs?tab=alerts-rules')
    expect(callsTo(fake.calls, 'GET', '/alerts/rules')).toHaveLength(1)
  })

  it('页签单行横向滚动、表格 960 以下内部滚动', async () => {
    await mountRules()
    const list = screen.getByRole('tablist', { name: '日志与告警页签' })
    expect(list.className).toContain('overflow-x-auto')
    expect(list.className).toContain('min-h-[40px]')
    for (const tab of screen.getAllByRole('tab')) {
      expect(tab.className).toContain('whitespace-nowrap')
      expect(tab.className).toContain('flex-none')
    }
    expect(ruleTable().className).toContain('max-[959px]:min-w-[760px]')
    const container = ruleTable().closest('[data-slot="table-container"]') as HTMLElement
    expect(container.className).toContain('overflow-x-auto')
  })
})

/* ============================================================
 * 规则列表
 * ============================================================ */

describe('规则列表', () => {
  it('三种运行态 + 已停用；停用优先于 firing', async () => {
    await mountRules()
    expect(within(ruleRow('CPU 使用率')).getByText('正常')).toBeInTheDocument()
    expect(within(ruleRow('内存偏高')).getByText('待确认')).toBeInTheDocument()
    expect(within(ruleRow('磁盘使用率')).getByText('告警中')).toBeInTheDocument()
    expect(within(ruleRow('负载偏高')).getByText('已停用')).toBeInTheDocument()
    expect(within(ruleRow('负载偏高')).queryByText('告警中')).toBeNull()
  })

  it('CPU / 内存 / 磁盘条件文案与阈值、时长一致', async () => {
    await mountRules()
    expect(within(ruleRow('CPU 使用率')).getByText('CPU 平均 > 80% 持续 10 分钟')).toBeInTheDocument()
    expect(within(ruleRow('内存偏高')).getByText('内存平均 > 90% 持续 5 分钟')).toBeInTheDocument()
    expect(within(ruleRow('磁盘使用率')).getByText('磁盘平均 > 90% 持续 5 分钟')).toBeInTheDocument()
  })

  it('负载条件用倍数 + N 核小字（核数来自 /system/info）', async () => {
    await mountRules()
    expect(
      within(ruleRow('负载偏高')).getByText('负载每个采样点 > 1.0 倍 持续 15 分钟'),
    ).toBeInTheDocument()
    expect(await within(ruleRow('负载偏高')).findByText('4 核 × 1.0 = load1 4.0')).toBeInTheDocument()
  })

  it('拿不到 cpu_count 时小字只说「1.0 = 单核满载」', async () => {
    await mountRules({ 'GET /system/info': () => ({}) })
    expect(await within(ruleRow('负载偏高')).findByText('1.0 = 单核满载')).toBeInTheDocument()
  })

  it('事件指标显示滚动窗口与次数单位，旧指标文案不变', async () => {
    await mountRules()
    expect(
      within(ruleRow('登录失败爆发')).getByText('登录失败 近 10 分钟 > 5 次'),
    ).toBeInTheDocument()
    expect(within(ruleRow('CPU 使用率')).getByText('CPU 平均 > 80% 持续 10 分钟')).toBeInTheDocument()
    expect(within(ruleRow('内存偏高')).getByText('内存平均 > 90% 持续 5 分钟')).toBeInTheDocument()
  })

  it('SSH 登录失败/成功按事件窗口显示「近 N 分钟 > X 次」', async () => {
    await mountRules({
      'GET /alerts/rules': () => ({
        items: [...clone(RULES), clone(RULE_SSH_FAILED), clone(RULE_SSH_SUCCESS)],
      }),
    })
    expect(
      within(ruleRow('SSH 爆破')).getByText('SSH 登录失败 近 5 分钟 > 20 次'),
    ).toBeInTheDocument()
    expect(
      within(ruleRow('SSH 登录成功')).getByText('SSH 登录成功 近 30 分钟 > 1 次'),
    ).toBeInTheDocument()
    expect(
      within(ruleRow('登录失败爆发')).getByText('登录失败 近 10 分钟 > 5 次'),
    ).toBeInTheDocument()
  })

  it('证书指标显示天数与「低于阈值」语义', async () => {
    await mountRules({
      'GET /alerts/rules': () => ({ items: [...clone(RULES), clone(RULE_CERT)] }),
    })
    expect(
      within(ruleRow('证书到期')).getByText('证书剩余天数 < 14 天 持续 60 分钟'),
    ).toBeInTheDocument()
    expect(within(ruleRow('CPU 使用率')).getByText('CPU 平均 > 80% 持续 10 分钟')).toBeInTheDocument()
  })

  it('磁盘健康/温度条件文案：失败盘、°C 与比较符', async () => {
    const healthOne = { ...clone(RULE_DISK_HEALTH), id: 'a_dhealth000009', name: '磁盘健康阈值1', threshold: 1 }
    await mountRules({
      'GET /alerts/rules': () => ({
        items: [...clone(RULES), clone(RULE_DISK_HEALTH), clone(RULE_DISK_TEMP), healthOne],
      }),
    })
    expect(
      within(ruleRow('磁盘健康')).getByText('磁盘健康存在失败磁盘 持续 30 分钟'),
    ).toBeInTheDocument()
    expect(
      within(ruleRow('磁盘健康阈值1')).getByText('磁盘健康 > 1 持续 30 分钟'),
    ).toBeInTheDocument()
    expect(
      within(ruleRow('磁盘温度')).getByText('磁盘温度每个采样点 > 55°C 持续 15 分钟'),
    ).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('磁盘温度每个采样点 > 55%')
  })

  it('通道只显示 Webhook 与 target_hint，掩码外不出现完整 URL', async () => {
    const fake = await mountRules()
    const row = ruleRow('CPU 使用率')
    expect(within(row).getByText('Webhook')).toBeInTheDocument()
    expect(within(row).getByText('https://hooks.example.com/****')).toBeInTheDocument()

    const html = document.documentElement.outerHTML
    expect(html).not.toContain('super-secret-token')
    expect(html).not.toContain('/services/T000')
    for (const element of Array.from(document.querySelectorAll('*'))) {
      for (const attribute of Array.from(element.attributes)) {
        expect(attribute.value).not.toContain('super-secret-token')
      }
    }
    expect(JSON.stringify(env.toast.success.mock.calls)).not.toContain('super-secret-token')
    expect(JSON.stringify(env.toast.error.mock.calls)).not.toContain('super-secret-token')
    expect(callsTo(fake.calls, 'GET', '/alerts/rules')).toHaveLength(1)
  })

  it('最近通知用相对时间，title 是绝对时间；没有则破折号', async () => {
    await mountRules()
    const recent = within(ruleRow('CPU 使用率')).getByText('3 分钟前')
    expect(recent.getAttribute('title')).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    expect(within(ruleRow('内存偏高')).getByText('—')).toBeInTheDocument()
  })

  it('规则卡片头显示条数与评估说明', async () => {
    await mountRules()
    expect(screen.getByRole('heading', { level: 2, name: '规则' })).toBeInTheDocument()
    expect(screen.getByText('共 5 条')).toBeInTheDocument()
    expect(
      screen.getByText('状态来自每 60 秒的评估器；编辑配置不会重置运行状态。'),
    ).toBeInTheDocument()
  })

  it('空列表给出可行动的空态', async () => {
    await mountRules({ 'GET /alerts/rules': () => ({ items: [] }) })
    expect(screen.getByText('还没有告警规则')).toBeInTheDocument()
    expect(
      screen.getByText('新建一条，超过阈值持续设定时长才会发送通知。'),
    ).toBeInTheDocument()
    expect(screen.getByText('共 0 条')).toBeInTheDocument()
  })

  it('空态内联「新建规则」直接打开编辑器', async () => {
    await mountRules({ 'GET /alerts/rules': () => ({ items: [] }) })
    const empty = screen.getByText('还没有告警规则').closest('[data-slot="empty"]') as HTMLElement
    expect(empty).not.toBeNull()
    const user = userEvent.setup()
    await user.click(within(empty).getByRole('button', { name: '新建规则' }))
    const dialog = await screen.findByRole('dialog', { name: '新建规则' })
    expect(within(dialog).getByLabelText('名称')).toBeInTheDocument()
  })
})

/* ============================================================
 * 测试 / 删除
 * ============================================================ */

describe('测试与删除', () => {
  it('测试成功：调 test、toast、刷新列表', async () => {
    const fake = await mountRules()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '测试规则 磁盘使用率' }))
    await waitFor(() =>
      expect(callsTo(fake.calls, 'POST', '/alerts/rules/a_disk000000003/test')).toHaveLength(1),
    )
    expect(env.toast.success).toHaveBeenCalledWith('测试通知已发送')
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/alerts/rules').length).toBeGreaterThanOrEqual(2))
  })

  it('测试失败：错误文本进 toast，按钮恢复', async () => {
    const fake = await mountRules({
      'POST /alerts/rules/a_disk000000003/test': () => {
        throw new ApiError({ kind: 'http', status: 400, message: '发送失败：连接失败（目标不可达或被拒绝）' })
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '测试规则 磁盘使用率' }))
    await waitFor(() =>
      expect(env.toast.error).toHaveBeenCalledWith(
        '测试通知发送失败：发送失败：连接失败（目标不可达或被拒绝）',
      ),
    )
    expect(screen.getByRole('button', { name: '测试规则 磁盘使用率' })).toBeEnabled()
    expect(callsTo(fake.calls, 'POST', '/alerts/rules/a_disk000000003/test')).toHaveLength(1)
  })

  it('删除确认写明「规则已停用」通知；取消不发请求', async () => {
    const fake = await mountRules()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '删除规则 磁盘使用率' }))
    const confirm = await screen.findByRole('dialog', { name: '删除规则「磁盘使用率」' })
    expect(within(confirm).getByText(/如果它正在告警，会发一条『规则已停用』通知/)).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '删除规则「磁盘使用率」' })).toBeNull())
    expect(callsTo(fake.calls, 'DELETE', '/alerts/rules/a_disk000000003')).toHaveLength(0)
  })

  it('删除确认后调 DELETE 并刷新', async () => {
    const fake = await mountRules()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '删除规则 磁盘使用率' }))
    const confirm = await screen.findByRole('dialog', { name: '删除规则「磁盘使用率」' })
    await user.click(within(confirm).getByRole('button', { name: '删除规则' }))
    await waitFor(() =>
      expect(callsTo(fake.calls, 'DELETE', '/alerts/rules/a_disk000000003')).toHaveLength(1),
    )
    expect(env.toast.success).toHaveBeenCalledWith('规则已删除')
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/alerts/rules').length).toBeGreaterThanOrEqual(2))
  })
})

/* ============================================================
 * 编辑器
 * ============================================================ */

async function openCreate() {
  const user = userEvent.setup()
  await user.click(screen.getByRole('button', { name: '新建规则' }))
  const dialog = await screen.findByRole('dialog', { name: '新建规则' })
  return { user, dialog }
}

async function openEdit(name: string) {
  const user = userEvent.setup()
  await user.click(screen.getByRole('button', { name: '编辑规则 ' + name }))
  const dialog = await screen.findByRole('dialog', { name: '编辑规则' })
  return { user, dialog }
}

describe('规则编辑器', () => {
  it('新建：阈值不预填、持续默认 10、op 默认 gt、测试禁用且给 title', async () => {
    await mountRules()
    const { dialog } = await openCreate()
    expect(within(dialog).getByLabelText('名称')).toHaveValue('')
    expect(within(dialog).getByLabelText('阈值')).toHaveValue(null)
    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '80')
    expect(within(dialog).getByLabelText('持续（分钟）')).toHaveValue(10)
    expect(within(dialog).getByLabelText('指标')).toHaveValue('cpu')
    expect(within(dialog).getByLabelText('比较')).toHaveValue('gt')
    expect(within(dialog).getByLabelText('聚合')).toHaveValue('avg')
    expect(within(dialog).getByText('Webhook')).toBeInTheDocument()
    expect(within(dialog).getByText(/新规则默认启用/)).toBeInTheDocument()
    const testButton = within(dialog).getByRole('button', { name: '发送测试通知' })
    expect(testButton).toBeDisabled()
    expect(testButton).toHaveAttribute('title', '先保存规则，才能发送测试通知')
  })

  it('切换指标改变单位与占位提示', async () => {
    await mountRules()
    const { user, dialog } = await openCreate()
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'mem')
    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '90')
    expect(within(dialog).getByText('%', { selector: 'span' })).toBeInTheDocument()
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'disk')
    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '90')
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'load')
    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '1.0')
    expect(within(dialog).getByText('倍', { selector: 'span' })).toBeInTheDocument()
    expect(within(dialog).getByText(/1\.0 = 单核满载/)).toBeInTheDocument()
  })

  it('事件指标给出次数单位、窗口说明与建议阈值；非整数阈值拦在本地', async () => {
    const fake = await mountRules()
    const { user, dialog } = await openCreate()
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'login_failed')
    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '5')
    expect(within(dialog).getByText('次', { selector: 'span' })).toBeInTheDocument()
    expect(within(dialog).getByText(/login_failed 审计条数/)).toBeInTheDocument()
    expect(within(dialog).getByText(/建议阈值 5 次/)).toBeInTheDocument()
    expect(within(dialog).getByText(/事件指标每轮只有一个窗口计数/)).toBeInTheDocument()

    await user.type(within(dialog).getByLabelText('名称'), '登录失败爆发')
    await user.type(within(dialog).getByLabelText('阈值'), '5.5')
    await user.type(within(dialog).getByLabelText('地址'), 'https://hooks.example.com/x')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(
      await within(dialog).findByText('事件阈值必须是 0 到 1000000 的整数（单位：次）'),
    ).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(0)
  })

  it('SSH 登录指标给出次数单位、journal 说明与建议阈值', async () => {
    await mountRules()
    const { user, dialog } = await openCreate()
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'ssh_login_failed')
    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '5')
    expect(within(dialog).getByText('次', { selector: 'span' })).toBeInTheDocument()
    expect(within(dialog).getByText(/窗口内 sshd journal 的 Failed 行数/)).toBeInTheDocument()
    expect(within(dialog).getByText(/journal 不可用按 0/)).toBeInTheDocument()
    expect(within(dialog).getByText(/建议阈值 5 次/)).toBeInTheDocument()
    expect(within(dialog).getByText(/事件指标每轮只有一个窗口计数/)).toBeInTheDocument()

    await user.selectOptions(within(dialog).getByLabelText('指标'), 'ssh_login_success')
    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '1')
    expect(within(dialog).getByText(/窗口内 sshd journal 的 Accepted 行数/)).toBeInTheDocument()
    expect(within(dialog).getByText(/建议阈值 1 次/)).toBeInTheDocument()
    expect(within(dialog).getByText(/事件指标每轮只有一个窗口计数/)).toBeInTheDocument()
  })

  it('证书指标：天数单位、库范围说明、建议阈值与建议比较符', async () => {
    const fake = await mountRules()
    const { user, dialog } = await openCreate()
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'cert_days_left')
    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '14')
    expect(within(dialog).getByText('天', { selector: 'span' })).toBeInTheDocument()
    expect(within(dialog).getByText(/只覆盖证书库、不含面板 TLS 证书/)).toBeInTheDocument()
    expect(within(dialog).getByText(/无可用证书时无数据、不告警/)).toBeInTheDocument()
    expect(within(dialog).getByText(/建议阈值 14 天/)).toBeInTheDocument()
    expect(within(dialog).getByLabelText('比较')).toHaveValue('lt')
    expect(within(dialog).getByText(/证书指标每轮只有一个剩余天数/)).toBeInTheDocument()

    await user.type(within(dialog).getByLabelText('名称'), '证书到期')
    await user.type(within(dialog).getByLabelText('阈值'), '14.5')
    await user.type(within(dialog).getByLabelText('地址'), 'https://hooks.example.com/x')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(
      await within(dialog).findByText('证书阈值必须是 0 到 36500 的整数（单位：天）'),
    ).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(0)
  })

  it('磁盘健康：空单位、0 占位、SMART 范围说明、建议 0 与建议比较符', async () => {
    await mountRules()
    const { user, dialog } = await openCreate()
    // 先选证书（lt），再选磁盘健康，验证 suggestedOp 把方向带回 gt。
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'cert_days_left')
    expect(within(dialog).getByLabelText('比较')).toHaveValue('lt')
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'disk_health')

    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '0')
    expect(within(dialog).getByText(/0=全部通过；>0=存在失败磁盘/)).toBeInTheDocument()
    expect(within(dialog).getByText(/只统计可读 SMART 的盘；unknown\/缺工具不告警/)).toBeInTheDocument()
    expect(within(dialog).getByText(/建议阈值 0（不会预填）/)).toBeInTheDocument()
    expect(within(dialog).getByLabelText('比较')).toHaveValue('gt')
    expect(within(dialog).getByText(/健康\/温度按 15 分钟快照评估/)).toBeInTheDocument()
    expect(within(dialog).getByText(/持续 N 分钟需多轮快照满足/)).toBeInTheDocument()
    expect(within(dialog).getByText(/磁盘指标每轮只有一个快照值/)).toBeInTheDocument()
    expect(within(dialog).queryByText('%', { selector: 'span' })).toBeNull()
  })

  it('磁盘温度：°C 单位、55 占位、HDD/NVMe 说明与建议值', async () => {
    await mountRules()
    const { user, dialog } = await openCreate()
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'cert_days_left')
    expect(within(dialog).getByLabelText('比较')).toHaveValue('lt')
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'disk_temp')

    expect(within(dialog).getByLabelText('阈值')).toHaveAttribute('placeholder', '55')
    expect(within(dialog).getByText('°C', { selector: 'span' })).toBeInTheDocument()
    expect(within(dialog).getByText(/取所有可读盘的最高温度/)).toBeInTheDocument()
    expect(within(dialog).getByText(/HDD 55°C、NVMe 70°C 是保守起点/)).toBeInTheDocument()
    expect(within(dialog).getByText(/建议阈值 55°C（不会预填）/)).toBeInTheDocument()
    expect(within(dialog).getByLabelText('比较')).toHaveValue('gt')
    expect(within(dialog).getByText(/健康\/温度按 15 分钟快照评估/)).toBeInTheDocument()
    expect(within(dialog).queryByText('%', { selector: 'span' })).toBeNull()
  })

  it('磁盘健康/温度阈值边界拦在本地', async () => {
    const fake = await mountRules()
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText('名称'), '磁盘告警')
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'disk_health')
    await user.type(within(dialog).getByLabelText('阈值'), '1.5')
    await user.type(within(dialog).getByLabelText('地址'), 'https://hooks.example.com/x')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(
      await within(dialog).findByText('磁盘健康阈值必须在 0 到 1 之间（0 表示只看是否存在失败）'),
    ).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(0)

    await user.selectOptions(within(dialog).getByLabelText('指标'), 'disk_temp')
    await user.clear(within(dialog).getByLabelText('阈值'))
    await user.type(within(dialog).getByLabelText('阈值'), '121')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(
      await within(dialog).findByText('磁盘温度阈值必须大于 0 且不超过 120（单位：°C）'),
    ).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(0)

    await user.clear(within(dialog).getByLabelText('阈值'))
    await user.type(within(dialog).getByLabelText('阈值'), '0')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(
      await within(dialog).findByText('磁盘温度阈值必须大于 0 且不超过 120（单位：°C）'),
    ).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(0)
  })

  it('390：对话框宽度受限、表单单列且无固定最小宽', async () => {
    await mountRules()
    const { dialog } = await openCreate()
    expect(dialog.className).toContain('max-w-[calc(100%-2rem)]')
    expect(dialog.className).toContain('max-h-[90vh]')
    expect(dialog.className).toContain('overflow-y-auto')
    expect(dialog.className).not.toContain('min-w-[')

    const grid = within(dialog).getByLabelText('指标').closest('.grid') as HTMLElement
    expect(grid.className).toContain('sm:grid-cols-2')
    for (const element of Array.from(dialog.querySelectorAll('[class]'))) {
      expect(element.getAttribute('class') ?? '').not.toContain('min-w-[')
    }
  })

  it('op 显示 > / <，提交写 gt / lt', async () => {
    const fake = await mountRules()
    const { user, dialog } = await openCreate()
    const op = within(dialog).getByLabelText('比较')
    expect(within(op).getByRole('option', { name: '>' })).toBeInTheDocument()
    expect(within(op).getByRole('option', { name: '<' })).toBeInTheDocument()
    await user.type(within(dialog).getByLabelText('名称'), '磁盘 85')
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'disk')
    await user.selectOptions(op, 'lt')
    await user.type(within(dialog).getByLabelText('阈值'), '85')
    await user.type(within(dialog).getByLabelText('地址'), 'https://hooks.example.com/x')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')[0].body?.op).toBe('lt')
  })

  it('空阈值 / 百分比越界 / 持续越界 / 负载 0 都拦在本地', async () => {
    const fake = await mountRules()
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText('名称'), 'CPU 高')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('阈值不能为空')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(0)

    await user.type(within(dialog).getByLabelText('阈值'), '101')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('百分比阈值必须在 0 到 100 之间')).toBeInTheDocument()

    await user.clear(within(dialog).getByLabelText('阈值'))
    await user.type(within(dialog).getByLabelText('阈值'), '80')
    await user.clear(within(dialog).getByLabelText('持续（分钟）'))
    await user.type(within(dialog).getByLabelText('持续（分钟）'), '0')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('持续时间必须是 1 到 1440 分钟的整数')).toBeInTheDocument()

    await user.selectOptions(within(dialog).getByLabelText('指标'), 'load')
    await user.clear(within(dialog).getByLabelText('阈值'))
    await user.type(within(dialog).getByLabelText('阈值'), '0')
    await user.type(within(dialog).getByLabelText('地址'), 'https://hooks.example.com/x')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('负载阈值必须大于 0（1.0 = 单核满载）')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(0)
  })

  it('名称为空与非法地址都不能保存', async () => {
    await mountRules()
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText('阈值'), '80')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('名称不能为空')).toBeInTheDocument()
    expect(await within(dialog).findByText('webhook 地址不能为空')).toBeInTheDocument()

    await user.type(within(dialog).getByLabelText('名称'), 'x')
    await user.type(within(dialog).getByLabelText('地址'), 'ftp://example.com/x')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('webhook 地址必须以 http:// 或 https:// 开头')).toBeInTheDocument()
  })

  it('新建 SSH 登录失败规则：按事件指标提交整数阈值', async () => {
    const fake = await mountRules()
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText('名称'), 'SSH 爆破')
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'ssh_login_failed')
    await user.type(within(dialog).getByLabelText('阈值'), '20')
    await user.clear(within(dialog).getByLabelText('持续（分钟）'))
    await user.type(within(dialog).getByLabelText('持续（分钟）'), '5')
    await user.type(within(dialog).getByLabelText('地址'), 'https://hooks.example.com/ssh')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')[0].body).toEqual({
      name: 'SSH 爆破',
      metric: 'ssh_login_failed',
      op: 'gt',
      threshold: 20,
      duration_min: 5,
      aggregate: 'avg',
      channel: 'webhook',
      target: 'https://hooks.example.com/ssh',
    })
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('规则已创建'))
  })

  it('保存请求体字段齐全，成功后关闭并刷新', async () => {
    const fake = await mountRules()
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText('名称'), '磁盘 85')
    await user.selectOptions(within(dialog).getByLabelText('指标'), 'disk')
    await user.type(within(dialog).getByLabelText('阈值'), '85.5')
    await user.clear(within(dialog).getByLabelText('持续（分钟）'))
    await user.type(within(dialog).getByLabelText('持续（分钟）'), '30')
    await user.selectOptions(within(dialog).getByLabelText('聚合'), 'all')
    await user.type(within(dialog).getByLabelText('地址'), 'https://hooks.example.com/abc?token=t1')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')[0].body).toEqual({
      name: '磁盘 85',
      metric: 'disk',
      op: 'gt',
      threshold: 85.5,
      duration_min: 30,
      aggregate: 'all',
      channel: 'webhook',
      target: 'https://hooks.example.com/abc?token=t1',
    })
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '新建规则' })).toBeNull())
    expect(env.toast.success).toHaveBeenCalledWith('规则已创建')
    expect(callsTo(fake.calls, 'GET', '/alerts/rules').length).toBeGreaterThanOrEqual(2)
  })

  it('保存响应带 warn：框内黄色提示，不阻止保存并刷新', async () => {
    const fake = await mountRules({
      'POST /alerts/rules': () => ({ item: clone(RULE_CPU), warn: '目标看起来是内网地址' }),
    })
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText('名称'), '内网 hook')
    await user.type(within(dialog).getByLabelText('阈值'), '80')
    await user.type(within(dialog).getByLabelText('地址'), 'http://10.0.0.7/hook')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    expect(await within(dialog).findByText('规则已保存，但地址看起来是内网地址')).toBeInTheDocument()
    expect(within(dialog).getByText(/确认你信任这个地址/)).toBeInTheDocument()
    expect(screen.getByRole('dialog', { name: '新建规则' })).toBeInTheDocument()
    expect(env.toast.success).toHaveBeenCalledWith('规则已创建')
    expect(callsTo(fake.calls, 'GET', '/alerts/rules').length).toBeGreaterThanOrEqual(2)
  })

  it('保存响应带 warn：点「关闭」真正关闭对话框，不重复保存', async () => {
    const fake = await mountRules({
      'POST /alerts/rules': () => ({ item: clone(RULE_CPU), warn: '目标看起来是内网地址' }),
    })
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText('名称'), '内网 hook')
    await user.type(within(dialog).getByLabelText('阈值'), '80')
    await user.type(within(dialog).getByLabelText('地址'), 'http://10.0.0.7/hook')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await within(dialog).findByText('规则已保存，但地址看起来是内网地址')
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(1)
    await user.click(within(dialog).getByRole('button', { name: '关闭' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '新建规则' })).toBeNull())
    expect(callsTo(fake.calls, 'POST', '/alerts/rules')).toHaveLength(1)
    expect(screen.getByRole('button', { name: '新建规则' })).toBeEnabled()
  })

  it('编辑：字段回填、地址留空、只显示 target_hint、测试可用', async () => {
    const fake = await mountRules()
    const { user, dialog } = await openEdit('CPU 使用率')
    expect(within(dialog).getByLabelText('名称')).toHaveValue('CPU 使用率')
    expect(within(dialog).getByLabelText('阈值')).toHaveValue(80)
    expect(within(dialog).getByLabelText('持续（分钟）')).toHaveValue(10)
    expect(within(dialog).getByLabelText('地址')).toHaveValue('')
    expect(within(dialog).getByText(/当前地址：https:\/\/hooks\.example\.com\/\*\*\*\*/)).toBeInTheDocument()
    expect(document.documentElement.outerHTML).not.toContain('super-secret-token')

    const testButton = within(dialog).getByRole('button', { name: '发送测试通知' })
    expect(testButton).toBeEnabled()
    await user.click(testButton)
    await waitFor(() =>
      expect(callsTo(fake.calls, 'POST', '/alerts/rules/a_cpu000000001/test')).toHaveLength(1),
    )
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('测试通知已发送'))
  })

  it('编辑保存：target 留空原样提交空串，按 PUT 更新', async () => {
    const fake = await mountRules()
    const { user, dialog } = await openEdit('CPU 使用率')
    await user.clear(within(dialog).getByLabelText('名称'))
    await user.type(within(dialog).getByLabelText('名称'), 'CPU 80 改')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() =>
      expect(callsTo(fake.calls, 'PUT', '/alerts/rules/a_cpu000000001')).toHaveLength(1),
    )
    const body = callsTo(fake.calls, 'PUT', '/alerts/rules/a_cpu000000001')[0].body
    expect(body?.name).toBe('CPU 80 改')
    expect(body?.target).toBe('')
    expect(body?.op).toBe('gt')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '编辑规则' })).toBeNull())
    expect(env.toast.success).toHaveBeenCalledWith('规则已更新')
  })

  it('编辑 SSH 登录成功规则：按事件指标提交整数阈值，URL 留空沿用', async () => {
    const fake = await mountRules({
      'GET /alerts/rules': () => ({ items: [...clone(RULES), clone(RULE_SSH_SUCCESS)] }),
      'PUT /alerts/rules/a_sshok00000010': (call) => ({
        item: { ...clone(RULE_SSH_SUCCESS), ...(call.body || {}) },
      }),
    })
    const { user, dialog } = await openEdit('SSH 登录成功')
    expect(within(dialog).getByLabelText('阈值')).toHaveValue(1)
    expect(within(dialog).getByLabelText('地址')).toHaveValue('')
    await user.clear(within(dialog).getByLabelText('阈值'))
    await user.type(within(dialog).getByLabelText('阈值'), '3')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() =>
      expect(callsTo(fake.calls, 'PUT', '/alerts/rules/a_sshok00000010')).toHaveLength(1),
    )
    expect(callsTo(fake.calls, 'PUT', '/alerts/rules/a_sshok00000010')[0].body).toMatchObject({
      name: 'SSH 登录成功',
      metric: 'ssh_login_success',
      op: 'gt',
      threshold: 3,
      duration_min: 30,
      aggregate: 'avg',
      channel: 'webhook',
      target: '',
    })
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('规则已更新'))
  })

  it('编辑测试失败：错误留在框内', async () => {
    await mountRules({
      'POST /alerts/rules/a_cpu000000001/test': () => {
        throw new ApiError({ kind: 'http', status: 400, message: '发送失败：连接超时' })
      },
    })
    const { user, dialog } = await openEdit('CPU 使用率')
    await user.click(within(dialog).getByRole('button', { name: '发送测试通知' }))
    expect(await within(dialog).findByText('操作失败')).toBeInTheDocument()
    expect(within(dialog).getByText('测试通知发送失败：发送失败：连接超时')).toBeInTheDocument()
  })
})

/* ============================================================
 * 最近发送
 * ============================================================ */

describe('最近发送', () => {
  it('四种类型 Tag 与值/规则/时间', async () => {
    await mountEvents()
    const table = screen.getByRole('table', { name: '最近发送记录' })
    expect(within(table).getByText('触发')).toBeInTheDocument()
    expect(within(table).getByText('恢复')).toBeInTheDocument()
    expect(within(table).getByText('停用')).toBeInTheDocument()
    expect(within(table).getByText('错误')).toBeInTheDocument()
    expect(within(table).getByText('93.20')).toBeInTheDocument()
    expect(within(table).getByText('12.34')).toBeInTheDocument()
    expect(within(table).getByText('刚刚')).toBeInTheDocument()
  })

  it('未知 kind 原样显示为 neutral', async () => {
    await mountEvents({
      'GET /alerts/events': () => ({
        items: [{ id: 9, ts: NOW - 10, rule_id: 'a_x', rule_name: 'x', kind: 'probe', value: 1, detail: null }],
      }),
    })
    const table = screen.getByRole('table', { name: '最近发送记录' })
    expect(within(table).getByText('probe')).toBeInTheDocument()
  })

  it('事件计数按整数显示，系统指标仍保留两位小数', async () => {
    await mountEvents({
      'GET /alerts/events': () => ({
        items: [
          { id: 11, ts: NOW - 10, rule_id: 'a_l', rule_name: '登录失败爆发', kind: 'firing', value: 5, detail: null },
          { id: 12, ts: NOW - 20, rule_id: 'a_c', rule_name: 'CPU 使用率', kind: 'firing', value: 93.2, detail: null },
          { id: 13, ts: NOW - 30, rule_id: 'a_cert', rule_name: '证书到期', kind: 'firing', value: -1, detail: null },
        ],
      }),
    })
    const table = screen.getByRole('table', { name: '最近发送记录' })
    expect(within(table).getByText('5')).toBeInTheDocument()
    expect(within(table).getByText('93.20')).toBeInTheDocument()
    expect(within(table).getByText('-1')).toBeInTheDocument()
  })

  it('详情单行截断，点击展开后保留换行，再点收起', async () => {
    await mountEvents()
    const table = screen.getByRole('table', { name: '最近发送记录' })
    const errorDetail = within(table).getByText(/连接失败（目标不可达或被拒绝）/)
    const button = errorDetail.closest('button') as HTMLButtonElement
    expect(button.getAttribute('aria-expanded')).toBe('false')
    expect(button.className).toContain('truncate')
    await userEvent.setup().click(button)
    expect(button.getAttribute('aria-expanded')).toBe('true')
    expect(button.className).toContain('whitespace-pre-wrap')
    await userEvent.setup().click(button)
    expect(button.getAttribute('aria-expanded')).toBe('false')
  })

  it('发送记录卡片头显示条数与保留说明', async () => {
    await mountEvents()
    expect(screen.getByRole('heading', { level: 2, name: '最近发送' })).toBeInTheDocument()
    expect(screen.getByText('共 4 条')).toBeInTheDocument()
    expect(
      screen.getByText('最近 50 条；保留 90 天。触发、恢复、停用与发送失败都记录在这里。'),
    ).toBeInTheDocument()
  })

  it('空列表显示「还没有发送记录」', async () => {
    await mountEvents({ 'GET /alerts/events': () => ({ items: [] }) })
    expect(screen.getByText('还没有发送记录')).toBeInTheDocument()
    expect(screen.getByText('触发、恢复、停用与发送失败都会记录在这里。')).toBeInTheDocument()
    expect(screen.getByText('共 0 条')).toBeInTheDocument()
  })
})

/* ============================================================
 * 路由表 / 纯函数
 * ============================================================ */

describe('路由与纯函数', () => {
  it('路由元数据中 /logs 在保障组', async () => {
    const { ROUTES } = await import('@/lib/routes')
    expect(ROUTES.find((item) => item.path === '/logs')).toMatchObject({ group: 'guard' })
  })

  it('normalizeAlertsTab：events 合法，其余回 rules', () => {
    expect(normalizeAlertsTab('events')).toBe('events')
    expect(normalizeAlertsTab('rules')).toBe('rules')
    expect(normalizeAlertsTab('nope')).toBe('rules')
    expect(normalizeAlertsTab(null)).toBe('rules')
  })

  it('新指标可归一化并识别为事件指标；旧指标不受影响', () => {
    for (const metric of [
      'login_failed',
      'login_new_ip',
      'ssh_login_failed',
      'ssh_login_success',
      'waf_block',
      'security_change',
    ]) {
      expect(normalizeMetric(metric)).toBe(metric)
      expect(isEventMetric(metric)).toBe(true)
    }
    for (const metric of ['cpu', 'mem', 'disk', 'load']) {
      expect(normalizeMetric(metric)).toBe(metric)
      expect(isEventMetric(metric)).toBe(false)
    }
    expect(normalizeMetric('swap')).toBe('cpu')
    expect(normalizeMetric('ssh_login')).toBe('cpu')
  })

  it('事件条件文案用「近 N 分钟」与「次」，不显示聚合词', () => {
    expect(conditionText(RULE_LOGIN)).toBe('登录失败 近 10 分钟 > 5 次')
    expect(conditionText(RULE_SSH_FAILED)).toBe('SSH 登录失败 近 5 分钟 > 20 次')
    expect(conditionText(RULE_SSH_SUCCESS)).toBe('SSH 登录成功 近 30 分钟 > 1 次')
  })

  it('证书指标可归一化，不是事件指标；条件用天且不显示聚合词', () => {
    expect(normalizeMetric('cert_days_left')).toBe('cert_days_left')
    expect(isEventMetric('cert_days_left')).toBe(false)
    expect(isCertMetric('cert_days_left')).toBe(true)
    expect(isCertMetric('cpu')).toBe(false)
    expect(conditionText(RULE_CERT)).toBe('证书剩余天数 < 14 天 持续 60 分钟')
  })

  it('空态与安全文案：页面任何地方都不出现夹具的完整 URL', async () => {
    await mountRules()
    expect(document.body.textContent).not.toContain('super-secret-token')
    expect(document.body.textContent).not.toContain('/services/T000')
    expect(env.toast.success).not.toHaveBeenCalled()
    expect(env.toast.error).not.toHaveBeenCalled()
  })
})