/* F-09 设置页 v2：账户 / API / 面板 / 备份 / 系统。
 * 模型与 Bot 设置已迁到 Bot 页的设置页签，旧设置地址会重定向过去；
 * 这里同时覆盖两段的保存行为（经 AgentPage 挂载）与设置页的重定向。
 * 接口全部用假实现；改密走 services.changePassword 的假实现，不碰真实账号。 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { ROUTES } from '@/lib/routes'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { SettingsPage } from './index'
import { AgentPage } from '@/pages/agent'
import { resetAgentStore } from '@/lib/agent/store'

/* ---------------- 夹具 ---------------- */

const XSS = '<img src=x onerror=alert(1)>'

function setting(overrides: Record<string, unknown>): Record<string, unknown> {
  return {
    kind: 'int',
    min: null,
    max: null,
    value: '',
    default: '',
    is_default: true,
    ...overrides,
  }
}

const SETTINGS = [
  setting({ key: 'agent.max_steps', section: 'Bot', label: '最多步数', help: '一次提问最多调用几轮工具。调大能处理更复杂的排查，也更费 token', unit: '步', kind: 'int', min: 3, max: 20, value: '6', default: '6' }),
  setting({ key: 'agent.max_tool_result_chars', section: 'Bot', label: '工具结果上限', help: '单次工具结果交给模型的最大长度，超出部分截断', unit: '字符', kind: 'int', min: 2000, max: 32000, value: '8000', default: '8000' }),
  setting({ key: 'agent.max_history_messages', section: 'Bot', label: '历史消息条数', help: '每次请求带多少条历史消息', unit: '条', kind: 'int', min: 10, max: 100, value: '40', default: '40' }),
  setting({ key: 'agent.provider_fallback', section: 'Bot', label: '模型 fallback', help: '主模型遇到可重试错误并重试耗尽后，按模型列表顺序尝试其他 provider；只对网络、429、5xx 生效', unit: '', kind: 'bool', value: 'true', default: 'true' }),
  setting({ key: 'agent.retention_days', section: 'Bot', label: '保留天数', help: 'Bot 对话记录保留天数。删除后不可恢复', unit: '天', kind: 'int', min: 7, max: 3650, value: '90', default: '90' }),
  setting({ key: 'metrics.retention_days', section: '监控', label: '保留天数', help: '监控数据保留天数。30 秒一个点，每天约 290 KB', unit: '天', kind: 'int', min: 1, max: 90, value: '7', default: '7' }),
  setting({ key: 'audit.retention_days', section: '审计', label: '保留天数', help: '审计日志保留天数。到期的记录会被删除，无法恢复', unit: '天', kind: 'int', min: 30, max: 3650, value: '365', default: '365' }),
  setting({ key: 'runs.retention_days', section: '执行记录', label: '保留天数', help: '剧本执行记录与报告保留天数', unit: '天', kind: 'int', min: 7, max: 3650, value: '180', default: '180' }),
  setting({ key: 'session.idle_hours', section: '访问', label: '会话空闲超时', help: '超过这段时间没有操作会自动退出；0 表示关闭空闲超时。绝对上限仍是 7 天', unit: '小时', kind: 'int', min: 0, max: 168, value: '12', default: '12' }),
  setting({ key: 'overview.shortcuts', section: '总览', label: '快捷入口', help: 'JSON 数组，最多 12 项，每项 {path,label}；请通过总览页编辑', unit: '', kind: 'text', max_len: 4096, value: '[{"path":"/containers","label":"容器"}]', default: '' }),
]

const MAIN = {
  id: 'p_true',
  name: '主模型',
  protocol: 'openai',
  base_url: 'https://api.example.com/v1',
  model: 'm-1',
  temperature: 0.2,
  supports_tools: true,
  is_default: true,
  has_key: true,
  key_hint: '****abcd',
  key_error: null,
}

const RELAY = {
  ...MAIN,
  id: 'p_false',
  name: '中转站',
  supports_tools: false,
  is_default: false,
  key_hint: '****wxyz',
  api_key: 'sk-live-should-never-render',
}

const UNPROBED = {
  ...MAIN,
  id: 'p_null',
  name: '未探测',
  supports_tools: null,
  is_default: false,
  has_key: false,
  key_hint: null,
}

const PROVIDERS = [MAIN, RELAY, UNPROBED]

const PRESETS = [
  { label: 'DeepSeek', protocol: 'openai', base_url: 'https://api.deepseek.com/v1', model: 'deepseek-chat' },
  { label: 'Anthropic', protocol: 'anthropic', base_url: 'https://api.anthropic.com/v1', model: '' },
]

const PROBE = {
  reachable: true,
  supports_tools: true,
  supports_stream: true,
  latency_ms: 312,
  model_echo: 'fake-1',
  note: '工作正常',
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function updatedItems(valueKey: string, value: string): Array<Record<string, unknown>> {
  return SETTINGS.map((item) => (
    item.key === valueKey ? { ...item, value, is_default: false } : item
  ))
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST' | 'PUT' | 'DELETE'
  path: string
  body?: Record<string, unknown>
  options?: Record<string, unknown>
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
    get: (path: string, options?: Record<string, unknown>) => {
      const call: Call = { method: 'GET', path, options }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, body?: Record<string, unknown>, options?: Record<string, unknown>) => {
      const call: Call = { method: 'POST', path, body, options }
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
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /settings': () => ({ items: clone(SETTINGS) }),
    'GET /providers': () => ({ items: clone(PROVIDERS) }),
    'GET /providers/presets': () => ({ presets: clone(PRESETS) }),
    'PUT /settings': (call) => {
      const values = (call.body?.values ?? {}) as Record<string, string>
      const items = clone(SETTINGS).map((item) => {
        const key = String(item.key)
        if (values[key] === undefined) return item
        return { ...item, value: values[key], is_default: values[key] === item.default }
      })
      return { items }
    },
    'POST /providers': (call) => ({
      item: { ...MAIN, id: 'p_new', name: call.body?.name || 'm', model: call.body?.model || 'm' },
    }),
    'PUT /providers/p_true': () => ({ item: clone(MAIN) }),
    'POST /providers/p_true/probe': () => clone(PROBE),
    'POST /providers/p_false/default': () => ({ ok: true }),
    'DELETE /providers/p_false': () => ({ ok: true }),
  }
}

function setup(
  overrides: Record<string, Handler> = {},
  user: Record<string, unknown> = { username: 'admin' },
  status: 'authed' | 'anon' = 'authed',
) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  const changePassword = vi.fn(async () => {
    env.toast.success('密码已修改，其他设备已下线')
  })
  env.services = {
    status,
    api: fake.api,
    user,
    changePassword,
  }
  resetAgentStore()
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 }, mutations: { retry: 0 } },
  })
  function LocationProbe() {
    const location = useLocation()
    return <div data-testid="location">{location.pathname + location.search}</div>
  }
  function renderPage(initial = '/settings') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <LocationProbe />
          <Routes>
            <Route path="/settings" element={<SettingsPage />} />
            <Route path="/settings/:section" element={<SettingsPage />} />
            <Route path="/bot" element={<AgentPage />} />
            <Route path="*" element={<div />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, changePassword, renderPage }
}

function callsTo(calls: Call[], method: Call['method'], path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

async function mountModels(
  overrides: Record<string, Handler> = {},
  readyText: string | RegExp = '主模型',
) {
  const fake = setup(overrides)
  fake.renderPage('/bot?tab=settings')
  await screen.findAllByText(readyText)
  return fake
}

async function mountPanel(overrides: Record<string, Handler> = {}) {
  const fake = setup(overrides)
  fake.renderPage('/settings?tab=zaobot')
  await screen.findByText('监控')
  return fake
}

async function mountAgent(overrides: Record<string, Handler> = {}) {
  const fake = setup(overrides)
  fake.renderPage('/bot?tab=settings')
  await screen.findByText('Bot 预算')
  return fake
}

function deferred() {
  let resolve!: (value: unknown) => void
  let reject!: (error: unknown) => void
  const promise = new Promise((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

async function openMenu(index = 0, user = userEvent.setup()) {
  await user.click(screen.getAllByRole('button', { name: '更多操作' })[index])
  return user
}

async function chooseMenu(index: number, name: string) {
  const user = await openMenu(index)
  await user.click(await screen.findByRole('menuitem', { name }))
  return user
}

function fieldInput(key: string): HTMLInputElement {
  const field = document.querySelector('[data-key="' + key + '"]') as HTMLElement | null
  if (!field) throw new Error('找不到字段 ' + key)
  const input = field.querySelector('input') as HTMLInputElement | null
  if (!input) throw new Error('字段没有输入框 ' + key)
  return input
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
  vi.useRealTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

/* ============================================================
 * 页签与三态
 * ============================================================ */

describe('设置页签', () => {
  it('默认落在账户；共七档；不请求接口', async () => {
    const fake = setup()
    fake.renderPage('/settings')
    await screen.findByText('admin')
    const tabs = within(screen.getByRole('tablist', { name: '设置分段' }))
      .getAllByRole('tab')
      .map((tab) => tab.textContent)
    expect(tabs).toEqual(['账户', '设备', 'API', '面板', '安全', '备份', '系统'])
    for (const name of ['账户', '设备', 'API', '面板', '安全', '备份', '系统']) {
      expect(screen.getByRole('tab', { name })).toBeInTheDocument()
    }
    expect(screen.getByRole('tab', { name: '账户' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.queryByRole('tab', { name: '成员' })).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/providers')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/settings')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/api-keys')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/v1/device/pairings')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/v1/devices')).toHaveLength(0)
  })

  it('页头说明跟随分段，页签使用全站 line 样式', async () => {
    const fake = setup()
    fake.renderPage('/settings?tab=account')
    await screen.findByText('admin')
    expect(screen.getByRole('heading', { level: 1, name: '设置' })).toBeInTheDocument()
    expect(
      screen.getByText('当前用户与密码；登录会话、两步验证与 IP 白名单在「安全」设置'),
    ).toBeInTheDocument()
    const list = screen.getByRole('tablist', { name: '设置分段' })
    expect(list).toHaveAttribute('data-variant', 'line')
    expect(list.className).toContain('border-b')

    await userEvent.setup().click(screen.getByRole('tab', { name: '面板' }))
    await screen.findByText('监控')
    expect(
      screen.getByText('保留期、会话空闲超时与总览快捷入口；保存需要当前密码'),
    ).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '面板' })).toHaveAttribute('aria-selected', 'true')
  })

  it('点面板后写 tab 并只请求 /settings', async () => {
    const fake = setup()
    fake.renderPage('/settings')
    await screen.findByText('admin')
    await userEvent.setup().click(screen.getByRole('tab', { name: '面板' }))
    await screen.findByText('监控')
    expect(screen.getByRole('tab', { name: '面板' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByTestId('location').textContent).toBe('/settings?tab=zaobot')
    expect(callsTo(fake.calls, 'GET', '/settings')).toHaveLength(1)
  })

  it('安全页签直达：TLS、会话与白名单在此，不扫主机体检', async () => {
    const fake = setup()
    fake.renderPage('/settings?tab=security')
    await screen.findByText('TLS')
    expect(screen.getByRole('tab', { name: '安全' })).toHaveAttribute('aria-selected', 'true')
    expect(callsTo(fake.calls, 'GET', '/security')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/auth/totp/status')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/auth/sessions')).toHaveLength(1)
  })

  it('API 页签直达：显示 Key 管理说明并只请求 /api-keys', async () => {
    const fake = setup({ 'GET /api-keys': () => ({ items: [] }) })
    fake.renderPage('/settings?tab=api')
    await screen.findByText('还没有 API Key')
    expect(screen.getByRole('tab', { name: 'API' })).toHaveAttribute('aria-selected', 'true')
    expect(
      screen.getByText('公开 API 的 Key、作用域与有效期；明文只显示一次，创建与撤销都记审计'),
    ).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/api-keys')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/providers')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/settings')).toHaveLength(0)
  })

  it('设备页签对所有登录账号可见；直达只请求 v1 设备接口', async () => {
    const fake = setup(
      {
        'GET /v1/device/pairings': () => ({ items: [] }),
        'GET /v1/devices': () => ({ items: [] }),
      },
      { username: 'alice' },
    )
    fake.renderPage('/settings?tab=devices')
    await screen.findByText('还没有已配对设备')
    expect(screen.getByRole('tab', { name: '设备' })).toHaveAttribute('aria-selected', 'true')
    expect(
      screen.getByText('ZAO 客户端设备：创建一次性配对码、批准或拒绝配对、撤销设备访问'),
    ).toBeInTheDocument()
    expect(screen.getByText('还没有配对记录')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/v1/device/pairings')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/v1/devices')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/settings')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/api-keys')).toHaveLength(0)
  })

  it('未登录不渲染设置页签，也不请求设备接口', async () => {
    const fake = setup({}, { username: '' }, 'anon')
    fake.renderPage('/settings?tab=devices')
    expect(screen.queryByRole('tablist', { name: '设置分段' })).toBeNull()
    expect(screen.queryByText('还没有已配对设备')).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/v1/device/pairings')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/v1/devices')).toHaveLength(0)
  })

  it('非法 ?tab 落回账户；/settings/account 路由也能直达账户', async () => {
    const fake = setup()
    fake.renderPage('/settings?tab=nope')
    await screen.findByText('admin')
    expect(screen.getByRole('tab', { name: '账户' })).toHaveAttribute('aria-selected', 'true')
    cleanup()
    fake.renderPage('/settings/account')
    expect(screen.getAllByText('当前用户').length).toBeGreaterThan(0)
    expect(screen.getByRole('tab', { name: '账户' })).toHaveAttribute('aria-selected', 'true')
  })

  it('路由表里环境与设置都已就绪', () => {
    expect(ROUTES.find((route) => route.path === '/env')).toBeDefined()
    expect(ROUTES.find((route) => route.path === '/settings')).toBeDefined()
  })
})

/* ============================================================
 * 账户
 * ============================================================ */

describe('账户段', () => {
  it('显示用户名与 v1 说明，修改密码走同一份对话框并成功提示', async () => {
    const fake = setup()
    fake.renderPage('/settings?tab=account')
    await screen.findByText('admin')
    expect(screen.getByText('修改后所有设备的登录状态都会失效。')).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '修改密码' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText('至少 8 位，不能以空格开头或结尾。')).toBeInTheDocument()
    const inputs = dialog.querySelectorAll('input[type="password"]')
    expect(inputs).toHaveLength(3)
    await user.type(inputs[0], 'Smoke-Test-12345')
    await user.type(inputs[1], 'New-Password-123')
    await user.type(inputs[2], 'New-Password-123')
    await user.click(within(dialog).getByRole('button', { name: '修改密码' }))
    await waitFor(() => expect(fake.changePassword).toHaveBeenCalledWith('Smoke-Test-12345', 'New-Password-123'))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(env.toast.success).toHaveBeenCalledWith('密码已修改，其他设备已下线')
  })

  it('两次新密码不一致时停在对话框，不发请求', async () => {
    const fake = setup()
    fake.renderPage('/settings?tab=account')
    await screen.findByText('admin')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '修改密码' }))
    const dialog = await screen.findByRole('dialog')
    const inputs = dialog.querySelectorAll('input[type="password"]')
    await user.type(inputs[0], 'old-password')
    await user.type(inputs[1], 'New-Password-123')
    await user.type(inputs[2], 'New-Password-124')
    await user.click(within(dialog).getByRole('button', { name: '修改密码' }))
    expect(within(dialog).getByText('两次输入的新密码不一致')).toBeInTheDocument()
    expect(fake.changePassword).not.toHaveBeenCalled()
  })
})

/* ============================================================
 * 模型
 * ============================================================ */

describe('模型段', () => {
  it('三行列表、默认标记、协议、工具调用三态；Key 永不回显', async () => {
    await mountModels()
    expect(screen.getByText('主模型')).toBeInTheDocument()
    expect(screen.getByText('中转站')).toBeInTheDocument()
    expect(screen.getByText('未探测')).toBeInTheDocument()
    expect(screen.getAllByText('默认').length).toBeGreaterThanOrEqual(1)
    expect(screen.getAllByText('openai 兼容').length).toBe(3)
    expect(screen.getByText('工具调用 ✓')).toBeInTheDocument()
    expect(screen.getByText('不支持工具')).toBeInTheDocument()
    expect(screen.getByText('未填 Key')).toBeInTheDocument()
    expect(screen.getByText('Key ****abcd')).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('sk-live-should-never-render')
    expect(document.body.textContent).not.toContain('sk-')
  })

  it('Key 解密失败显示原因', async () => {
    await mountModels({
      'GET /providers': () => ({ items: [{ ...MAIN, key_error: 'cipher: bad tag', key_hint: null }] }),
    })
    expect(screen.getByText('Key 无法解密：cipher: bad tag')).toBeInTheDocument()
  })

  it('空列表：提到六个预置名，提供新增入口', async () => {
    await mountModels({ 'GET /providers': () => ({ items: [] }) }, '还没有模型。')
    expect(screen.getAllByText('还没有模型。').length).toBeGreaterThan(0)
    const text = document.body.textContent || ''
    for (const name of ['DeepSeek', '通义', 'Kimi', '智谱', 'OpenAI', 'Anthropic']) {
      expect(text).toContain(name)
    }
    expect(screen.getAllByRole('button', { name: /新增模型/ }).length).toBeGreaterThanOrEqual(1)
  })

  it('加载骨架与失败重试', async () => {
    let attempts = 0
    const pending = deferred()
    const fake = setup({
      'GET /providers': () => {
        attempts += 1
        if (attempts === 1) return pending.promise
        return { items: clone(PROVIDERS) }
      },
    })
    fake.renderPage('/bot?tab=settings')
    await waitFor(() => expect(document.querySelector('[data-slot="skeleton"]')).not.toBeNull())
    pending.reject(new ApiError({ kind: 'http', status: 500, message: '列表炸了', hint: '稍后再试' }))
    await screen.findAllByText('模型列表加载失败')
    expect(screen.getAllByText(/稍后再试/).length).toBeGreaterThan(0)
    const alert = screen.getAllByText('模型列表加载失败')[0].closest('[role="alert"]') as HTMLElement
    await userEvent.setup().click(within(alert).getByRole('button', { name: '重试' }))
    await screen.findByText('主模型')
    expect(attempts).toBe(2)
  })

  it('预置填四个字段且不覆盖已有名称；新增提交体恰好七字段', async () => {
    let posted: Record<string, unknown> | null = null
    const fake = await mountModels({
      'POST /providers': (call) => {
        posted = call.body ?? null
        return { item: { ...MAIN, id: 'p_new' } }
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新增模型/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(document.getElementById('provider-name') as HTMLElement, '我的名字')
    const preset = document.getElementById('provider-preset') as HTMLSelectElement
    await user.selectOptions(preset, 'DeepSeek')
    expect((document.getElementById('provider-name') as HTMLInputElement).value).toBe('我的名字')
    expect((document.getElementById('provider-base') as HTMLInputElement).value).toBe('https://api.deepseek.com/v1')
    expect((document.getElementById('provider-model') as HTMLInputElement).value).toBe('deepseek-chat')
    await user.selectOptions(document.getElementById('provider-protocol') as HTMLSelectElement, 'anthropic')
    await user.type(document.getElementById('provider-key') as HTMLElement, 'sk-secret')
    await user.clear(document.getElementById('provider-temperature') as HTMLElement)
    await user.type(document.getElementById('provider-temperature') as HTMLElement, '0.7')
    await user.click(screen.getByRole('checkbox', { name: '设为默认' }))
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(posted).not.toBeNull())
    expect(posted).toEqual({
      name: '我的名字',
      protocol: 'anthropic',
      base_url: 'https://api.deepseek.com/v1',
      api_key: 'sk-secret',
      model: 'deepseek-chat',
      temperature: 0.7,
      is_default: true,
    })
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(env.toast.success).toHaveBeenCalledWith('已添加，建议点一次「探测」确认支持工具调用')
    expect(callsTo(fake.calls, 'GET', '/providers').length).toBeGreaterThan(1)
  })

  it('temperature 空值送 0.2；缺 base_url 就地报错不发请求', async () => {
    let posted: Record<string, unknown> | null = null
    const fake = await mountModels({
      'POST /providers': (call) => {
        posted = call.body ?? null
        return { item: { ...MAIN, id: 'p_new' } }
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新增模型/ }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(within(dialog).getByText('请填写 base_url')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/providers')).toHaveLength(0)

    await user.type(document.getElementById('provider-base') as HTMLElement, 'https://example.com/v1')
    await user.type(document.getElementById('provider-model') as HTMLElement, 'm')
    await user.clear(document.getElementById('provider-temperature') as HTMLElement)
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(posted).not.toBeNull())
    const body = posted as unknown as Record<string, unknown>
    expect(body.temperature).toBe(0.2)
  })

  it('保存失败：error（hint）显示在对话框里，对话框不关', async () => {
    await mountModels({
      'POST /providers': () => {
        throw new ApiError({ kind: 'http', status: 400, message: 'base_url 不合法', hint: '必须是 http(s)' })
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新增模型/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(document.getElementById('provider-base') as HTMLElement, 'x')
    await user.type(document.getElementById('provider-model') as HTMLElement, 'm')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await within(dialog).findByText('base_url 不合法（必须是 http(s)）')
    expect(screen.getByRole('dialog')).toBeInTheDocument()
  })

  it('编辑：Key 占位符含 hint，提交 api_key 为空串', async () => {
    let put: Record<string, unknown> | null = null
    await mountModels({
      'PUT /providers/p_true': (call) => {
        put = call.body ?? null
        return { item: clone(MAIN) }
      },
    })
    const user = await chooseMenu(0, '编辑')
    const dialog = await screen.findByRole('dialog')
    expect((document.getElementById('provider-key') as HTMLInputElement).placeholder)
      .toBe('留空表示不改（现有 ****abcd）')
    expect((document.getElementById('provider-name') as HTMLInputElement).value).toBe('主模型')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(put).not.toBeNull())
    const sent = put as unknown as Record<string, unknown>
    expect(sent.api_key).toBe('')
    expect(sent.name).toBe('主模型')
    expect(sent.is_default).toBe(true)
    expect(env.toast.success).toHaveBeenCalledWith('已保存')
  })

  it('预置接口 500 时对话框仍可手填', async () => {
    await mountModels({
      'GET /providers/presets': () => {
        throw new ApiError({ kind: 'http', status: 500, message: '预置挂了' })
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新增模型/ }))
    await screen.findByRole('dialog')
    const preset = document.getElementById('provider-preset') as HTMLSelectElement
    await waitFor(() => expect(preset.options).toHaveLength(1))
    await user.type(document.getElementById('provider-base') as HTMLElement, 'https://example.com/v1')
    await user.type(document.getElementById('provider-model') as HTMLElement, 'm')
    expect((document.getElementById('provider-base') as HTMLInputElement).value).toBe('https://example.com/v1')
  })

  it('探测：长组请求、进行中文案、延迟/工具/模型回显与列表重取', async () => {
    const pending = deferred()
    let gets = 0
    const fake = await mountModels({
      'GET /providers': () => {
        gets += 1
        return { items: gets === 1 ? clone(PROVIDERS) : clone([{ ...MAIN }, RELAY, UNPROBED]) }
      },
      'POST /providers/p_true/probe': () => pending.promise,
    })
    await chooseMenu(0, '探测')
    expect(screen.getByText('正在探测（带一个 dummy tool 发一次真实请求）…')).toBeInTheDocument()
    await act(async () => { pending.resolve(clone(PROBE)) })
    await screen.findByText('连通 · 312ms · 支持工具调用 — 工作正常')
    expect(screen.getByText('模型 fake-1 · 流式 ✓')).toBeInTheDocument()
    const call = fake.calls.find((item) => item.path === '/providers/p_true/probe')
    expect(call?.options).toEqual({ timeoutMs: 0 })
    expect(callsTo(fake.calls, 'GET', '/providers').length).toBeGreaterThan(1)
  })

  it('探测失败：显示错误且不重取列表', async () => {
    const fake = await mountModels({
      'POST /providers/p_true/probe': () => {
        throw new ApiError({ kind: 'http', status: 400, message: '探测失败：连接被拒绝' })
      },
    })
    const before = callsTo(fake.calls, 'GET', '/providers').length
    await chooseMenu(0, '探测')
    await screen.findByText('探测失败：连接被拒绝')
    expect(callsTo(fake.calls, 'GET', '/providers')).toHaveLength(before)
  })

  it('设默认：POST 路径、toast 与重取；失败时 toast 原文', async () => {
    const fake = await mountModels()
    const before = callsTo(fake.calls, 'GET', '/providers').length
    await chooseMenu(1, '设为默认')
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/providers/p_false/default')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/providers/p_false/default')[0].options).toBeUndefined()
    expect(env.toast.success).toHaveBeenCalledWith('已把「中转站」设为默认')
    expect(callsTo(fake.calls, 'GET', '/providers').length).toBeGreaterThan(before)
  })

  it('删除：取消不发 DELETE；确认后 DELETE 并 toast', async () => {
    const fake = await mountModels()
    const user = await openMenu(1)
    await user.click(await screen.findByRole('menuitem', { name: '删除' }))
    let dialog = await screen.findByRole('dialog')
    expect(within(dialog).getAllByText('删除「中转站」？').length).toBeGreaterThan(0)
    expect(within(dialog).getByText('已加密存储的 API Key 会一起消失。')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    expect(callsTo(fake.calls, 'DELETE', '/providers/p_false')).toHaveLength(0)

    await chooseMenu(1, '删除')
    dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(callsTo(fake.calls, 'DELETE', '/providers/p_false')).toHaveLength(1))
    expect(env.toast.success).toHaveBeenCalledWith('已删除')
  })

  it('删除 provider 被 Bot 引用时显示可操作错误', async () => {
    const fake = await mountModels({
      'DELETE /providers/p_false': () => {
        throw new ApiError({ kind: 'http', status: 409, code: 'provider_in_use', message: 'raw provider conflict' })
      },
    })
    const user = userEvent.setup()
    await chooseMenu(1, '删除')
    await screen.findByRole('dialog')
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith('该模型仍被 Bot 使用，请先在 Bot 管理中清除固定模型选择'))
    expect(env.toast.error).not.toHaveBeenCalledWith(expect.stringContaining('raw provider conflict'))
    expect(env.toast.success).not.toHaveBeenCalled()
    expect(callsTo(fake.calls, 'GET', '/providers')).toHaveLength(1)
  })

  it('删除 provider 的其他错误保持原文', async () => {
    const other = await mountModels({
      'DELETE /providers/p_false': () => {
        throw new ApiError({ kind: 'http', status: 500, message: '其他删除错误' })
      },
    })
    const otherUser = userEvent.setup()
    await chooseMenu(1, '删除')
    await screen.findByRole('dialog')
    await otherUser.click(within(screen.getByRole('dialog')).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith('其他删除错误'))
    expect(callsTo(other.calls, 'DELETE', '/providers/p_false')).toHaveLength(1)
  })

  it('XSS：provider 名称、base_url 与 key_error 都按文本渲染', async () => {
    await mountModels({
      'GET /providers': () => ({
        items: [{ ...MAIN, name: XSS, base_url: XSS, key_error: XSS, key_hint: null }],
      }),
    }, XSS)
    expect(document.querySelectorAll('img')).toHaveLength(0)
    expect(screen.getAllByText(XSS).length).toBeGreaterThan(0)
  })
})

/* ============================================================
 * 面板
 * ============================================================ */

describe('面板段', () => {
  it('五组非 Bot 设置；Bot 字段不在这一档', async () => {
    const fake = await mountPanel()
    for (const group of ['监控', '审计', '执行记录', '访问', '总览']) {
      expect(screen.getByText(group)).toBeInTheDocument()
    }
    expect(document.querySelector('[data-key="agent.max_steps"]')).toBeNull()
    expect(document.querySelector('[data-key="metrics.retention_days"]')).not.toBeNull()
    expect(callsTo(fake.calls, 'GET', '/settings')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/providers')).toHaveLength(0)
    const save = screen.getByRole('button', { name: /保存/ })
    expect(save).toBeDisabled()
    expect(save).toHaveAttribute('title', '没有改动')
  })

  it('int 带 min/max/unit/范围；bool/choice/text 用各自控件', async () => {
    const extra = [
      setting({ key: 'ui.compact_rows', section: '界面', label: '紧凑行', kind: 'bool', value: 'false', default: 'false' }),
      setting({ key: 'runs.default_mode', section: '执行记录', label: '默认执行方式', kind: 'choice', options: ['dry', 'real'], value: 'dry', default: 'dry' }),
      setting({ key: 'audit.export_note', section: '审计', label: '导出备注', kind: 'text', max_len: 20, value: '', default: '' }),
      SETTINGS[5],
    ]
    await mountPanel({ 'GET /settings': () => ({ items: clone(extra) }) })
    const input = fieldInput('metrics.retention_days')
    expect(input.getAttribute('min')).toBe('1')
    expect(input.getAttribute('max')).toBe('90')
    expect(input.value).toBe('7')
    expect(document.querySelector('[data-key="metrics.retention_days"]')?.textContent).toContain('保留天数（天）')
    expect(document.querySelector('[data-key="metrics.retention_days"]')?.textContent).toContain('范围 1 到 90')
    expect(screen.getByRole('switch', { name: '紧凑行' })).toBeInTheDocument()
    const select = document.querySelector('[data-key="runs.default_mode"] select') as HTMLSelectElement
    expect(select.value).toBe('dry')
    expect(Array.from(select.options).map((option) => option.value)).toEqual(['dry', 'real'])
    expect(fieldInput('audit.export_note').getAttribute('maxlength')).toBe('20')
  })

  it('只提交改过的键，成功后用返回体替换并 toast', async () => {
    let put: Record<string, unknown> | null = null
    await mountPanel({
      'PUT /settings': (call) => {
        put = call.body ?? null
        return { items: updatedItems('metrics.retention_days', '14') }
      },
    })
    const user = userEvent.setup()
    await user.clear(fieldInput('metrics.retention_days'))
    await user.type(fieldInput('metrics.retention_days'), '14')
    await user.click(screen.getByRole('button', { name: /保存/ }))
    await waitFor(() => expect(put).not.toBeNull())
    expect(put).toEqual({ values: { 'metrics.retention_days': '14' } })
    await waitFor(() => expect(fieldInput('metrics.retention_days').value).toBe('14'))
    expect(env.toast.success).toHaveBeenCalledWith('已保存')
    expect(screen.getByRole('button', { name: /保存/ })).toBeDisabled()
    const field = document.querySelector('[data-key="metrics.retention_days"]') as HTMLElement
    expect(field.querySelector('[data-slot="badge"]')).toBeNull()
  })

  it('前端校验：越界与空值不发请求，错误停在字段上', async () => {
    const fake = await mountPanel()
    const user = userEvent.setup()
    await user.clear(fieldInput('metrics.retention_days'))
    await user.type(fieldInput('metrics.retention_days'), '91')
    await user.click(screen.getByRole('button', { name: /保存/ }))
    expect(screen.getByText('要在 1 到 90 之间')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'PUT', '/settings')).toHaveLength(0)

    await user.clear(fieldInput('metrics.retention_days'))
    await user.click(screen.getByRole('button', { name: /保存/ }))
    expect(screen.getByText('请输入整数')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'PUT', '/settings')).toHaveLength(0)
  })

  it('后端 400 原文可见，草稿保留、保存可重试', async () => {
    let attempts = 0
    const message = '`metrics.retention_days` 要在 1 到 90 之间，收到 50'
    await mountPanel({
      'PUT /settings': () => {
        attempts += 1
        if (attempts === 1) throw new ApiError({ kind: 'http', status: 400, message })
        return { items: updatedItems('metrics.retention_days', '14') }
      },
    })
    const user = userEvent.setup()
    await user.clear(fieldInput('metrics.retention_days'))
    await user.type(fieldInput('metrics.retention_days'), '14')
    await user.click(screen.getByRole('button', { name: /保存/ }))
    await screen.findByText(message)
    expect(fieldInput('metrics.retention_days').value).toBe('14')
    expect(screen.getByRole('button', { name: /保存/ })).not.toBeDisabled()
    await user.click(screen.getByRole('button', { name: /保存/ }))
    await waitFor(() => expect(attempts).toBe(2))
  })

  it('保存中控件禁用、按钮保持 loading，连点不重复提交', async () => {
    const pending = deferred()
    let puts = 0
    await mountPanel({
      'PUT /settings': () => {
        puts += 1
        return pending.promise
      },
    })
    const user = userEvent.setup()
    await user.clear(fieldInput('metrics.retention_days'))
    await user.type(fieldInput('metrics.retention_days'), '14')
    await user.click(screen.getByRole('button', { name: /保存/ }))
    expect(puts).toBe(1)
    expect(fieldInput('metrics.retention_days')).toBeDisabled()
    expect(screen.getByRole('button', { name: /保存中/ })).toBeDisabled()
    await user.click(screen.getByRole('button', { name: /保存中/ }))
    expect(puts).toBe(1)
    await act(async () => { pending.resolve({ items: updatedItems('metrics.retention_days', '14') }) })
    await waitFor(() => expect(screen.getByRole('button', { name: /保存/ })).toBeDisabled())
  })

  it('读取失败就地重试；空设置给空状态', async () => {
    let attempts = 0
    const fake = setup({
      'GET /settings': () => {
        attempts += 1
        if (attempts === 1) throw new ApiError({ kind: 'http', status: 500, message: '设置读取失败', hint: '稍后再试' })
        return { items: clone(SETTINGS) }
      },
    })
    fake.renderPage('/settings?tab=zaobot')
    await screen.findByText('设置读取失败')
    expect(screen.getByText(/稍后再试/)).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    await screen.findByText('监控')

    cleanup()
    const empty = setup({ 'GET /settings': () => ({ items: [] }) })
    empty.renderPage('/settings?tab=zaobot')
    await screen.findByText('没有可配置的设置。')
  })
})

/* ============================================================
 * Bot
 * ============================================================ */

describe('Bot 段', () => {
  it('只显示 Bot 五项与「下一次对话生效」，保存成功文案', async () => {
    const fake = await mountAgent()
    expect(document.querySelectorAll('[data-key]')).toHaveLength(5)
    expect(screen.getByText('最多步数（步）')).toBeInTheDocument()
    expect(screen.getByText('工具结果上限（字符）')).toBeInTheDocument()
    expect(screen.getByText('历史消息条数（条）')).toBeInTheDocument()
    expect(screen.getByText('模型 fallback')).toBeInTheDocument()
    expect(screen.getByText('保留天数（天）')).toBeInTheDocument()
    expect(screen.getByText('这几项从下一次对话生效，正在进行的对话不受影响。')).toBeInTheDocument()
    expect(document.querySelector('[data-key="metrics.retention_days"]')).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/settings')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/providers')).toHaveLength(1)

    const user = userEvent.setup()
    await user.clear(fieldInput('agent.max_steps'))
    await user.type(fieldInput('agent.max_steps'), '10')
    await user.click(screen.getByRole('button', { name: /保存/ }))
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已保存，下一次对话生效'))
    expect(fieldInput('agent.max_steps').value).toBe('10')
  })

  it('越界不发请求，错误停在字段上', async () => {
    const fake = await mountAgent()
    const user = userEvent.setup()
    await user.clear(fieldInput('agent.max_steps'))
    await user.type(fieldInput('agent.max_steps'), '50')
    await user.click(screen.getByRole('button', { name: /保存/ }))
    expect(screen.getByText('要在 3 到 20 之间')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'PUT', '/settings')).toHaveLength(0)
  })

  it('默认模型下拉当前值 = is_default，切换调 default 并重取', async () => {
    const fake = await mountAgent()
    const select = document.getElementById('agent-default-model') as HTMLSelectElement
    expect(select.value).toBe('p_true')
    const user = userEvent.setup()
    await user.selectOptions(select, 'p_false')
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/providers/p_false/default')).toHaveLength(1))
    expect(env.toast.success).toHaveBeenCalledWith('已把「中转站」设为默认')
    expect(callsTo(fake.calls, 'GET', '/providers').length).toBeGreaterThan(1)
  })

  it('设置默认失败：toast 原文，选择保持旧默认', async () => {
    await mountAgent({
      'POST /providers/p_false/default': () => {
        throw new ApiError({ kind: 'http', status: 500, message: '设置失败' })
      },
    })
    const select = document.getElementById('agent-default-model') as HTMLSelectElement
    await userEvent.setup().selectOptions(select, 'p_false')
    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith('设置失败'))
    expect((document.getElementById('agent-default-model') as HTMLSelectElement).value).toBe('p_true')
  })

  it('没有 provider：给「去配置模型」，点了滚到本页模型账号块', async () => {
    const scrollIntoView = vi.spyOn(HTMLElement.prototype, 'scrollIntoView')
    await mountAgent({ 'GET /providers': () => ({ items: [] }) })
    await screen.findAllByText('还没有模型。')
    const button = screen.getByRole('button', { name: '去配置模型' })
    await userEvent.setup().click(button)
    expect(scrollIntoView).toHaveBeenCalled()
    expect(screen.getByTestId('location').textContent).toBe('/bot?tab=settings')
    scrollIntoView.mockRestore()
  })

  it('settings 失败与 providers 失败各自重试', async () => {
    let settingAttempts = 0
    let providerAttempts = 0
    const fake = setup({
      'GET /settings': () => {
        settingAttempts += 1
        if (settingAttempts === 1) throw new ApiError({ kind: 'http', status: 500, message: '设置读取失败' })
        return { items: clone(SETTINGS) }
      },
      'GET /providers': () => {
        providerAttempts += 1
        if (providerAttempts === 1) throw new ApiError({ kind: 'http', status: 500, message: '模型列表炸了' })
        return { items: clone(PROVIDERS) }
      },
    })
    fake.renderPage('/bot?tab=settings')
    await screen.findAllByText('设置读取失败')
    await screen.findAllByText('模型列表炸了')
    const settingsAlert = screen.getAllByText('设置读取失败')[0].closest('[role="alert"]') as HTMLElement
    await userEvent.setup().click(within(settingsAlert).getByRole('button', { name: '重试' }))
    await screen.findByText('Bot 预算')
    const providersAlert = screen.getAllByText('模型列表炸了')[0].closest('[role="alert"]') as HTMLElement
    await userEvent.setup().click(within(providersAlert).getByRole('button', { name: '重试' }))
    await waitFor(() => expect(providerAttempts).toBe(2))
    expect((await screen.findAllByText('主模型 · m-1')).length).toBeGreaterThan(0)
    expect((document.getElementById('agent-default-model') as HTMLSelectElement).value).toBe('p_true')
    expect(settingAttempts).toBe(2)
    expect(providerAttempts).toBe(2)
  })
})