/* 设置 → API：列表、创建（再认证/作用域/有效期）、一次性明文、复制与撤销。
 * 网络全部用假 API；剪贴板按需替换，不在 jsdom 里访问真实剪贴板。 */

import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { formatTimestamp } from '@/lib/env'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { ApiSection } from './api-section'
import { SettingsPage } from './index'

const PASSWORD = 'current-password'
const KEY = 'zb_abcd1234_' + 'a'.repeat(64)
const ACTIVE_EXPIRES = 4_000_000_000
const PAST = 1_700_000_000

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
      return Promise.reject(
        new ApiError({ kind: 'http', status: 404, message: '没有处理 ' + call.method + ' ' + call.path }),
      )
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

function item(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: 'k1',
    name: 'CI Bot',
    prefix: 'abcd1234',
    scopes: ['read'],
    created_at: PAST,
    created_by: 'admin',
    last_used_at: null,
    last_used_ip: null,
    expires_at: null,
    revoked_at: null,
    ...overrides,
  }
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ 'GET /api-keys': () => ({ items: [] }), ...overrides })
  const ask = vi.fn(async (): Promise<string | null> => PASSWORD)
  env.services = {
    status: 'authed',
    api: fake.api,
    user: { username: 'admin' },
    reauth: { ask },
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 }, mutations: { retry: 0 } },
  })
  const view = render(
    <QueryClientProvider client={client}>
      <ApiSection />
    </QueryClientProvider>,
  )
  return { ...fake, ask, ...view }
}

function callsTo(calls: Call[], method: Call['method'], path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

const originalClipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard')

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
  if (originalClipboard) Object.defineProperty(navigator, 'clipboard', originalClipboard)
  else Reflect.deleteProperty(navigator, 'clipboard')
})

describe('API Key 列表', () => {
  it('显示名称/前缀/作用域/创建/最近使用/有效期/状态；已撤销行变淡，只有有效 Key 能撤销', async () => {
    const fake = setup({
      'GET /api-keys': () => ({
        items: [
          item({
            id: 'k_active',
            name: 'CI Bot',
            prefix: 'abcd1234',
            scopes: ['read', 'backups', 'propose'],
            last_used_at: PAST + 100,
            last_used_ip: '10.0.0.5',
            expires_at: ACTIVE_EXPIRES,
          }),
          item({
            id: 'k_never',
            name: 'MCP',
            prefix: 'ef567890',
            scopes: ['backups'],
            expires_at: null,
          }),
          item({
            id: 'k_expired',
            name: '旧 Key',
            prefix: 'deadbeef',
            expires_at: PAST,
          }),
          item({
            id: 'k_revoked',
            name: '已撤 Key',
            prefix: 'cafebabe',
            revoked_at: PAST,
          }),
        ],
      }),
    })
    await screen.findByText('CI Bot')
    expect(callsTo(fake.calls, 'GET', '/api-keys')).toHaveLength(1)

    expect(screen.getByText(/共 4 把，2 把有效/)).toBeInTheDocument()
    expect(screen.getByText('zb_abcd1234…')).toBeInTheDocument()
    expect(screen.getByText('zb_ef567890…')).toBeInTheDocument()
    expect(screen.getAllByText('读取')).toHaveLength(3)
    expect(screen.getAllByText('备份')).toHaveLength(2)
    expect(screen.getAllByText('提议')).toHaveLength(1)
    expect(screen.getByText(formatTimestamp(PAST + 100) + ' · 10.0.0.5')).toBeInTheDocument()
    expect(screen.getAllByText('从未使用')).toHaveLength(3)
    expect(screen.getByText(formatTimestamp(ACTIVE_EXPIRES) + ' 到期')).toBeInTheDocument()
    expect(screen.getAllByText('永不过期')).toHaveLength(2)
    expect(screen.getByText('已过期 · ' + formatTimestamp(PAST))).toBeInTheDocument()
    expect(screen.getAllByText('有效')).toHaveLength(2)
    expect(screen.getByText('已过期')).toBeInTheDocument()
    expect(screen.getByText('已撤销')).toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: '撤销' })).toHaveLength(2)
    expect(screen.getByText('已撤 Key').closest('tr')?.className).toContain('opacity-60')
  })

  it('空列表给创建入口', async () => {
    setup()
    expect(await screen.findByText('还没有 API Key')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '创建第一把 Key' })).toBeInTheDocument()
    expect(screen.getByText('服务端只保存整把 Key 的 SHA-256 哈希；列表、审计与日志都不会返回明文或哈希。'))
      .toBeInTheDocument()
  })
})

describe('创建 API Key', () => {
  it('创建前必须再认证；取消密码框不发 POST、不显示明文', async () => {
    const fake = setup()
    fake.ask.mockResolvedValueOnce(null)
    const user = userEvent.setup()
    await screen.findByText('还没有 API Key')
    await user.click(screen.getByRole('button', { name: '创建 API Key' }))
    const dialog = await screen.findByRole('dialog')

    const name = within(dialog).getByLabelText('名称')
    await user.type(name, 'CI Bot')
    expect(within(dialog).getByRole('checkbox', { name: 'read' })).toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: 'backups' })).not.toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: 'propose' })).not.toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: 'execute' })).not.toBeChecked()
    expect((within(dialog).getByLabelText('有效期') as HTMLSelectElement).value).toBe('90')

    await user.click(within(dialog).getByRole('button', { name: '创建 Key' }))
    await waitFor(() => expect(fake.ask).toHaveBeenCalledTimes(1))
    expect(fake.ask).toHaveBeenCalledWith(expect.objectContaining({ title: '创建 API Key？' }))
    expect(callsTo(fake.calls, 'POST', '/api-keys')).toHaveLength(0)
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    expect(screen.queryByTestId('api-key-plaintext')).toBeNull()
  })

  it('一个作用域都不选时提交按钮禁用；选中后恢复', async () => {
    setup()
    const user = userEvent.setup()
    await screen.findByText('还没有 API Key')
    await user.click(screen.getByRole('button', { name: '创建 API Key' }))
    const dialog = await screen.findByRole('dialog')

    await user.click(within(dialog).getByRole('checkbox', { name: 'read' }))
    expect(within(dialog).getByRole('checkbox', { name: 'read' })).not.toBeChecked()
    expect(within(dialog).getByRole('button', { name: '创建 Key' })).toBeDisabled()

    await user.click(within(dialog).getByRole('checkbox', { name: 'backups' }))
    expect(within(dialog).getByRole('button', { name: '创建 Key' })).not.toBeDisabled()
  })

  it('propose 作用域：说明只能提议、不能执行；请求体带上选中的作用域', async () => {
    let posted: Record<string, unknown> | null = null
    const created = item({ id: 'k_prop', name: 'MCP Bot', scopes: ['read', 'propose'] })
    const fake = setup({
      'POST /api-keys': (call) => {
        posted = call.body ?? null
        return { item: created, key: KEY }
      },
    })
    const user = userEvent.setup()
    await screen.findByText('还没有 API Key')
    await user.click(screen.getByRole('button', { name: '创建 API Key' }))
    const dialog = await screen.findByRole('dialog')

    expect(within(dialog).getByText('提议剧本（只能创建提案，不能执行/批准/拒绝）')).toBeInTheDocument()
    expect(within(dialog).getByRole('checkbox', { name: 'propose' })).not.toBeChecked()
    expect(within(dialog).getByText(/propose 只能创建待人工批准的提案/)).toBeInTheDocument()

    await user.type(within(dialog).getByLabelText('名称'), 'MCP Bot')
    await user.click(within(dialog).getByRole('checkbox', { name: 'propose' }))
    await user.click(within(dialog).getByRole('button', { name: '创建 Key' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/api-keys')).toHaveLength(1))
    expect(posted).toEqual({
      name: 'MCP Bot',
      scopes: ['read', 'propose'],
      expires_in_days: 90,
      password: PASSWORD,
    })
    expect(env.toast.success).toHaveBeenCalledWith('已创建 API Key「MCP Bot」')
  })

  it('execute 作用域：说明只执行低风险剧本；请求体带 execute', async () => {
    let posted: Record<string, unknown> | null = null
    const created = item({ id: 'k_exec', name: 'Runner', scopes: ['execute'] })
    const fake = setup({
      'POST /api-keys': (call) => {
        posted = call.body ?? null
        return { item: created, key: KEY }
      },
    })
    const user = userEvent.setup()
    await screen.findByText('还没有 API Key')
    await user.click(screen.getByRole('button', { name: '创建 API Key' }))
    const dialog = await screen.findByRole('dialog')

    expect(
      within(dialog).getByText('执行低风险剧本（非危险、无敏感参数、无需再认证）'),
    ).toBeInTheDocument()
    expect(within(dialog).getByText(/execute 额外允许通过\s*MCP 执行低风险剧本/)).toBeInTheDocument()
    expect(within(dialog).getByRole('checkbox', { name: 'execute' })).not.toBeChecked()

    await user.type(within(dialog).getByLabelText('名称'), 'Runner')
    await user.click(within(dialog).getByRole('checkbox', { name: 'execute' }))
    await user.click(within(dialog).getByRole('button', { name: '创建 Key' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/api-keys')).toHaveLength(1))
    expect(posted).toEqual({
      name: 'Runner',
      scopes: ['read', 'execute'],
      expires_in_days: 90,
      password: PASSWORD,
    })
  })

  it('创建成功：请求体正确，明文只显示一次，可复制，关闭后从 DOM 清除并刷新列表', async () => {
    let items: Array<Record<string, unknown>> = []
    let posted: Record<string, unknown> | null = null
    const created = item({
      id: 'k_new',
      name: 'CI Bot',
      scopes: ['read', 'backups'],
      expires_at: ACTIVE_EXPIRES,
    })
    const fake = setup({
      'GET /api-keys': () => ({ items }),
      'POST /api-keys': (call) => {
        posted = call.body ?? null
        items = [created]
        return { item: created, key: KEY }
      },
    })
    const user = userEvent.setup()
    await screen.findByText('还没有 API Key')
    await user.click(screen.getByRole('button', { name: '创建 API Key' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('名称'), '  CI Bot  ')
    await user.click(within(dialog).getByRole('checkbox', { name: 'backups' }))
    await user.click(within(dialog).getByRole('button', { name: '创建 Key' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/api-keys')).toHaveLength(1))
    expect(posted).toEqual({
      name: 'CI Bot',
      scopes: ['read', 'backups'],
      expires_in_days: 90,
      password: PASSWORD,
    })

    const keyDialog = await screen.findByRole('dialog', { name: 'API Key「CI Bot」已创建' })
    expect(within(keyDialog).getByTestId('api-key-plaintext')).toHaveTextContent(KEY)
    expect(within(keyDialog).getByText('关闭后无法再次查看')).toBeInTheDocument()
    expect(within(keyDialog).getByText(/不要把 Key 放进 URL/)).toBeInTheDocument()
    expect(env.toast.success.mock.calls.flat().join(' ')).not.toContain(KEY)

    const writeText = vi.fn(async () => {})
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
    await user.click(within(keyDialog).getByRole('button', { name: '复制 Key' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(KEY))
    expect(within(keyDialog).getByRole('button', { name: '已复制' })).toBeInTheDocument()

    await user.click(within(keyDialog).getByRole('button', { name: '我已保存，关闭' }))
    await waitFor(() => expect(screen.queryByTestId('api-key-plaintext')).toBeNull())
    expect(document.body.textContent).not.toContain(KEY)
    await screen.findByText('CI Bot')
    expect(callsTo(fake.calls, 'GET', '/api-keys').length).toBeGreaterThanOrEqual(2)
  })

  it('复制失败给出提示，但明文仍然显示', async () => {
    const created = item({ id: 'k_new', name: 'CI Bot' })
    setup({
      'POST /api-keys': () => ({ item: created, key: KEY }),
    })
    const user = userEvent.setup()
    await screen.findByText('还没有 API Key')
    await user.click(screen.getByRole('button', { name: '创建 API Key' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('名称'), 'CI Bot')
    await user.click(within(dialog).getByRole('button', { name: '创建 Key' }))
    const keyDialog = await screen.findByRole('dialog', { name: 'API Key「CI Bot」已创建' })

    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: vi.fn(async () => { throw new Error('denied') }) },
    })
    await user.click(within(keyDialog).getByRole('button', { name: '复制 Key' }))
    expect(await within(keyDialog).findByText('复制失败，请手动选择上面的 Key 复制。')).toBeInTheDocument()
    expect(within(keyDialog).getByTestId('api-key-plaintext')).toHaveTextContent(KEY)
  })

  it('后端错误就地显示，对话框不关、列表不刷新', async () => {
    const fake = setup({
      'POST /api-keys': () => {
        throw new ApiError({
          kind: 'http',
          status: 400,
          message: '当前密码不正确',
          hint: '请重新输入',
          code: 'reauth_failed',
        })
      },
    })
    const user = userEvent.setup()
    await screen.findByText('还没有 API Key')
    await user.click(screen.getByRole('button', { name: '创建 API Key' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('名称'), 'CI Bot')
    await user.click(within(dialog).getByRole('button', { name: '创建 Key' }))

    expect(await within(dialog).findByText('当前密码不正确（请重新输入）')).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    expect(screen.queryByTestId('api-key-plaintext')).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/api-keys')).toHaveLength(1)
  })
})

describe('撤销 API Key', () => {
  it('取消确认不发 DELETE；确认后 DELETE 并刷新列表', async () => {
    let items = [item({ id: 'k_active', name: 'CI Bot', expires_at: ACTIVE_EXPIRES })]
    const fake = setup({
      'GET /api-keys': () => ({ items }),
      'DELETE /api-keys/k_active': () => {
        items = [{ ...items[0], revoked_at: PAST }]
        return { ok: true }
      },
    })
    const user = userEvent.setup()
    await screen.findByText('CI Bot')

    await user.click(screen.getByRole('button', { name: '撤销' }))
    let confirm = await screen.findByRole('dialog', { name: '撤销 API Key「CI Bot」？' })
    expect(within(confirm).getByText('zb_abcd1234…')).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(callsTo(fake.calls, 'DELETE', '/api-keys/k_active')).toHaveLength(0)

    await user.click(screen.getByRole('button', { name: '撤销' }))
    confirm = await screen.findByRole('dialog', { name: '撤销 API Key「CI Bot」？' })
    await user.click(within(confirm).getByRole('button', { name: '撤销 Key' }))

    await waitFor(() => expect(callsTo(fake.calls, 'DELETE', '/api-keys/k_active')).toHaveLength(1))
    expect(callsTo(fake.calls, 'DELETE', '/api-keys/k_active')[0].body).toBeUndefined()
    await waitFor(() => expect(screen.getByText('已撤销')).toBeInTheDocument())
    expect(screen.queryByRole('button', { name: '撤销' })).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/api-keys').length).toBeGreaterThanOrEqual(2)
    expect(env.toast.success).toHaveBeenCalledWith('已撤销 API Key「CI Bot」')
  })

  it('撤销失败显示服务端原文，Key 保持有效', async () => {
    setup({
      'GET /api-keys': () => ({ items: [item({ id: 'k_active', name: 'CI Bot' })] }),
      'DELETE /api-keys/k_active': () => {
        throw new ApiError({ kind: 'http', status: 404, message: 'API Key 不存在或已撤销' })
      },
    })
    const user = userEvent.setup()
    await screen.findByText('CI Bot')
    await user.click(screen.getByRole('button', { name: '撤销' }))
    const confirm = await screen.findByRole('dialog', { name: '撤销 API Key「CI Bot」？' })
    await user.click(within(confirm).getByRole('button', { name: '撤销 Key' }))

    expect(await screen.findByText('API Key 不存在或已撤销')).toBeInTheDocument()
    expect(screen.getByText('操作失败')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '撤销' })).toBeInTheDocument()
  })
})

describe('页签惰性', () => {
  it('未激活 API 页签时不请求 /api-keys', async () => {
    const fake = makeApi({
      'GET /providers': () => ({ items: [] }),
      'GET /providers/presets': () => ({ presets: [] }),
      'GET /api-keys': () => ({ items: [] }),
    })
    env.services = {
      status: 'authed',
      api: fake.api,
      user: { username: 'admin' },
      reauth: { ask: vi.fn(async () => PASSWORD) },
    }
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 }, mutations: { retry: 0 } },
    })
    render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={['/settings']}>
          <Routes>
            <Route path="/settings" element={<SettingsPage />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
    await screen.findByText('当前用户')
    expect(callsTo(fake.calls, 'GET', '/api-keys')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/providers')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/settings')).toHaveLength(0)
  })
})
