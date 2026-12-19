/* 设置 → 设备（ZAO-03A）：创建一次性配对码、配对记录、批准/拒绝、
 * 已配对设备与撤销、轮询可见性、错误映射、空态、375 与 XSS。
 * 全部走假浏览器 API；不依赖真实后端，也不触碰真实剪贴板。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, networkError, type Api } from '@/lib/api'
import { formatTimestamp } from '@/lib/env'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { DevicesSection } from './devices-section'

/* ---------------- 夹具 ---------------- */

const NOW = 1_760_000_000
const EXPIRES = NOW + 600
const CODE = 'ABCD-EFGH-1234'
const XSS = '<img src=x onerror=alert(1)>'

const PAIRING_PENDING = {
  pairing_id: 'pair_pending',
  name: '家里手机',
  status: 'pending',
  created_at: NOW,
  expires_at: EXPIRES,
  device_name: null,
  platform: null,
}
const PAIRING_CLAIMED = {
  pairing_id: 'pair_claimed',
  name: '办公 Mac',
  status: 'claimed',
  created_at: NOW,
  expires_at: EXPIRES,
  device_name: 'MacBook Pro',
  platform: 'desktop',
}
const PAIRING_APPROVED = {
  ...PAIRING_CLAIMED,
  pairing_id: 'pair_approved',
  name: '已批准记录',
  status: 'approved',
  device_name: null,
  platform: null,
  approved_at: NOW + 10,
}
const PAIRING_CONSUMED = {
  ...PAIRING_CLAIMED,
  pairing_id: 'pair_consumed',
  name: '已完成记录',
  status: 'consumed',
  device_name: null,
  platform: null,
  consumed_at: NOW + 20,
}
const PAIRING_REJECTED = {
  ...PAIRING_CLAIMED,
  pairing_id: 'pair_rejected',
  name: '已拒绝记录',
  status: 'rejected',
  device_name: null,
  platform: null,
}
const PAIRING_EXPIRED = {
  ...PAIRING_CLAIMED,
  pairing_id: 'pair_expired',
  name: '已过期记录',
  status: 'expired',
  device_name: null,
  platform: null,
}
const ALL_PAIRINGS = [
  PAIRING_PENDING,
  PAIRING_CLAIMED,
  PAIRING_APPROVED,
  PAIRING_CONSUMED,
  PAIRING_REJECTED,
  PAIRING_EXPIRED,
]

const DEVICE_ACTIVE = {
  id: 'dev_active',
  name: '工作站',
  platform: 'desktop',
  client_version: '1.0.0',
  scopes: ['bot.chat'],
  status: 'active',
  created_at: NOW,
  approved_at: NOW + 30,
  last_seen_at: NOW + 60,
  revoked_at: null,
  revoke_reason: null,
}
const DEVICE_REVOKED = {
  id: 'dev_revoked',
  name: '旧手机',
  platform: 'mobile',
  client_version: '0.9.5',
  scopes: ['bot.chat'],
  status: 'revoked',
  created_at: NOW - 1000,
  approved_at: NOW - 900,
  last_seen_at: NOW - 500,
  revoked_at: NOW - 100,
  revoke_reason: 'user_revoked',
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

interface Call {
  method: string
  path: string
  body?: Record<string, unknown>
  options?: Record<string, unknown>
}
type Handler = (call: Call) => unknown

function makeApi(handlers: Record<string, Handler>) {
  const calls: Call[] = []
  async function invoke(call: Call): Promise<unknown> {
    const handler = handlers[call.method + ' ' + call.path]
    if (!handler) {
      throw new ApiError({
        kind: 'http',
        status: 404,
        message: '没有处理 ' + call.method + ' ' + call.path,
      })
    }
    return handler(call)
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
    del: (path: string, body?: Record<string, unknown>, options?: Record<string, unknown>) => {
      const call: Call = { method: 'DELETE', path, body, options }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /v1/device/pairings': () => ({ items: [] }),
    'GET /v1/devices': () => ({ items: [] }),
  }
}

function setup(
  overrides: Record<string, Handler> = {},
  user: Record<string, unknown> = { id: 1, username: 'admin' },
) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  env.services = {
    status: 'authed',
    api: fake.api,
    user,
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 }, mutations: { retry: 0 } },
  })
  function LocationProbe() {
    const location = useLocation()
    return <div data-testid="location">{location.pathname + location.search}</div>
  }
  const view = render(
    <QueryClientProvider client={client}>
      <MemoryRouter initialEntries={['/settings?tab=devices']}>
        <LocationProbe />
        <DevicesSection />
      </MemoryRouter>
    </QueryClientProvider>,
  )
  return { ...fake, ...view, client }
}

function callsTo(calls: Call[], method: string, path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

function rowOf(name: string): HTMLElement {
  return screen.getByText(name).closest('tr') as HTMLElement
}

async function flush() {
  await act(async () => {
    await Promise.resolve()
    await Promise.resolve()
  })
}

function setVisibility(value: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', {
    configurable: true,
    get: () => value,
  })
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
  setVisibility('visible')
})

afterEach(() => {
  vi.useRealTimers()
  setVisibility('visible')
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1024 })
})

/* ============================================================
 * 创建设备配对
 * ============================================================ */

describe('新建设备配对', () => {
  it('配对码只显示一次；关闭即清空，不进入 toast / URL / localStorage', async () => {
    let posted: Record<string, unknown> | null = null
    const fake = setup({
      'POST /v1/device/pairings': (call) => {
        posted = call.body ?? null
        return {
          item: { pairing_id: 'pair_new', code: CODE, expires_at: EXPIRES, poll_after_seconds: 3 },
        }
      },
    })
    await screen.findByText('还没有已配对设备')
    expect(callsTo(fake.calls, 'GET', '/v1/devices')).toHaveLength(1)

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '新建设备配对' }))
    let dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('设备名称'), '办公 Mac')
    await user.click(within(dialog).getByRole('button', { name: '创建配对码' }))

    await within(dialog).findByTestId('device-pairing-code')
    expect(posted).toEqual({ name: '办公 Mac' })
    expect(within(dialog).getByTestId('device-pairing-code')).toHaveTextContent(CODE)
    expect(within(dialog).getByText('有效至 ' + formatTimestamp(EXPIRES) + '。')).toBeInTheDocument()
    expect(within(dialog).getByText(/在 ZAO 客户端选择「添加设备」/)).toBeInTheDocument()
    expect(screen.getByTestId('location').textContent).toBe('/settings?tab=devices')
    for (const call of [...env.toast.success.mock.calls, ...env.toast.error.mock.calls]) {
      expect(JSON.stringify(call)).not.toContain(CODE)
    }
    expect(window.localStorage.length).toBe(0)
    expect(JSON.stringify(window.localStorage)).not.toContain(CODE)

    await user.click(within(dialog).getByRole('button', { name: '我已保存，关闭' }))
    await waitFor(() => expect(screen.queryByTestId('device-pairing-code')).toBeNull())

    await user.click(screen.getByRole('button', { name: '新建设备配对' }))
    dialog = await screen.findByRole('dialog')
    expect(within(dialog).queryByTestId('device-pairing-code')).toBeNull()
    expect(within(dialog).getByLabelText('设备名称')).toHaveValue('')
  })

  it('名称为空或超长时就地报错，不发请求', async () => {
    const fake = setup()
    await screen.findByText('还没有已配对设备')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '新建设备配对' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('设备名称'), '   ')
    await user.click(within(dialog).getByRole('button', { name: '创建配对码' }))
    expect(within(dialog).getByText('请填写设备名称。')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/v1/device/pairings')).toHaveLength(0)

    await user.clear(within(dialog).getByLabelText('设备名称'))
    fireEvent.change(within(dialog).getByLabelText('设备名称'), { target: { value: 'x'.repeat(81) } })
    await user.click(within(dialog).getByRole('button', { name: '创建配对码' }))
    expect(within(dialog).getByText('设备名称最多 80 个字符。')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/v1/device/pairings')).toHaveLength(0)
  })

  it('创建失败显示安全文案，弹窗保留可重试', async () => {
    const fake = setup({
      'POST /v1/device/pairings': () => {
        throw new ApiError({ kind: 'http', status: 429, code: 'pairing_rate_limited', message: 'raw rate' })
      },
    })
    await screen.findByText('还没有已配对设备')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '新建设备配对' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('设备名称'), '办公 Mac')
    await user.click(within(dialog).getByRole('button', { name: '创建配对码' }))
    await within(dialog).findByText('操作过于频繁，请稍后再试。')
    expect(within(dialog).queryByText(/raw rate/)).toBeNull()
    expect(callsTo(fake.calls, 'POST', '/v1/device/pairings')).toHaveLength(1)
  })
})

/* ============================================================
 * 配对记录
 * ============================================================ */

describe('配对记录', () => {
  it('展示六种状态、设备名与平台；批准 claimed、拒绝 pending', async () => {
    const fake = setup({
      'GET /v1/device/pairings': () => ({ items: clone(ALL_PAIRINGS) }),
      'POST /v1/device/pairings/pair_claimed/approve': () => ({
        item: { pairing_id: 'pair_claimed', device_id: 'dev_new', status: 'approved' },
      }),
      'POST /v1/device/pairings/pair_pending/reject': () => ({
        item: { pairing_id: 'pair_pending', status: 'rejected' },
      }),
    })
    await screen.findByText('办公 Mac')
    for (const label of ['等待客户端', '待批准', '已批准', '已完成', '已拒绝', '已过期']) {
      expect(screen.getByText(label)).toBeInTheDocument()
    }
    expect(screen.getByText('MacBook Pro')).toBeInTheDocument()
    expect(screen.getByText('桌面端')).toBeInTheDocument()
    expect(within(rowOf('办公 Mac')).getByText('批准')).toBeInTheDocument()
    expect(within(rowOf('办公 Mac')).getByText('拒绝')).toBeInTheDocument()
    expect(within(rowOf('家里手机')).queryByText('批准')).toBeNull()
    expect(within(rowOf('家里手机')).getByText('拒绝')).toBeInTheDocument()

    const user = userEvent.setup()
    await user.click(within(rowOf('办公 Mac')).getByRole('button', { name: '批准' }))
    await waitFor(() => {
      expect(callsTo(fake.calls, 'POST', '/v1/device/pairings/pair_claimed/approve')).toHaveLength(1)
    })
    await waitFor(() => {
      expect(env.toast.success).toHaveBeenCalledWith(
        '已批准配对「MacBook Pro」，请回到客户端完成连接',
      )
    })
    expect(callsTo(fake.calls, 'GET', '/v1/devices').length).toBeGreaterThan(1)

    await user.click(within(rowOf('家里手机')).getByRole('button', { name: '拒绝' }))
    await waitFor(() => {
      expect(callsTo(fake.calls, 'POST', '/v1/device/pairings/pair_pending/reject')).toHaveLength(1)
    })
    await waitFor(() => {
      expect(env.toast.success).toHaveBeenCalledWith('已拒绝配对「家里手机」')
    })

    const terminal = rowOf('已完成记录')
    expect(within(terminal).queryByRole('button')).toBeNull()
  })

  it('批准失败按稳定 code 显示安全文案；限流亦然', async () => {
    const fake = setup({
      'GET /v1/device/pairings': () => ({ items: [clone(PAIRING_CLAIMED), clone(PAIRING_PENDING)] }),
      'POST /v1/device/pairings/pair_claimed/approve': () => {
        throw new ApiError({ kind: 'http', status: 400, code: 'pairing_invalid', message: 'raw pairing' })
      },
      'POST /v1/device/pairings/pair_pending/reject': () => {
        throw new ApiError({ kind: 'http', status: 429, code: 'pairing_rate_limited', message: 'raw rate' })
      },
    })
    await screen.findByText('办公 Mac')
    const user = userEvent.setup()
    await user.click(within(rowOf('办公 Mac')).getByRole('button', { name: '批准' }))
    await screen.findByText(
      '配对已失效：可能已过期、已被处理或不存在。请刷新后重试，或重新创建配对码。',
    )
    expect(screen.queryByText(/raw pairing/)).toBeNull()

    await user.click(within(rowOf('家里手机')).getByRole('button', { name: '拒绝' }))
    await screen.findByText('操作过于频繁，请稍后再试。')
    expect(screen.queryByText(/raw rate/)).toBeNull()
    expect(callsTo(fake.calls, 'POST', '/v1/device/pairings/pair_claimed/approve')).toHaveLength(1)
  })
})

/* ============================================================
 * 已配对设备
 * ============================================================ */

describe('已配对设备', () => {
  it('显示名称/平台/版本/scope/状态/最后使用/批准与撤销时间；撤销需确认', async () => {
    const fake = setup({
      'GET /v1/devices': () => ({ items: clone([DEVICE_ACTIVE, DEVICE_REVOKED]) }),
      'DELETE /v1/devices/dev_active': () => ({ ok: true }),
    })
    await screen.findByText('工作站')

    const active = rowOf('工作站')
    expect(within(active).getByText('桌面端')).toBeInTheDocument()
    expect(within(active).getByText('1.0.0')).toBeInTheDocument()
    expect(within(active).getByText('bot.chat')).toBeInTheDocument()
    expect(within(active).getByText('已配对')).toBeInTheDocument()
    expect(within(active).getByText(formatTimestamp(DEVICE_ACTIVE.last_seen_at))).toBeInTheDocument()
    expect(within(active).getByText('批准 ' + formatTimestamp(DEVICE_ACTIVE.approved_at))).toBeInTheDocument()

    const revoked = rowOf('旧手机')
    expect(within(revoked).getByText('移动端')).toBeInTheDocument()
    expect(within(revoked).getAllByText('已撤销').length).toBeGreaterThan(0)
    expect(within(revoked).getByText('撤销 ' + formatTimestamp(DEVICE_REVOKED.revoked_at))).toBeInTheDocument()
    expect(within(revoked).queryByRole('button')).toBeNull()

    const user = userEvent.setup()
    await user.click(within(active).getByRole('button', { name: '撤销' }))
    let dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '撤销设备「工作站」？' })).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    expect(callsTo(fake.calls, 'DELETE', '/v1/devices/dev_active')).toHaveLength(0)

    const before = callsTo(fake.calls, 'GET', '/v1/devices').length
    await user.click(within(rowOf('工作站')).getByRole('button', { name: '撤销' }))
    dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '撤销设备' }))
    await waitFor(() => {
      expect(callsTo(fake.calls, 'DELETE', '/v1/devices/dev_active')).toHaveLength(1)
    })
    expect(env.toast.success).toHaveBeenCalledWith('已撤销设备「工作站」')
    await waitFor(() => {
      expect(callsTo(fake.calls, 'GET', '/v1/devices').length).toBeGreaterThan(before)
    })
  })

  it('撤销失败显示 not_found 安全文案，不泄露服务端原文', async () => {
    setup({
      'GET /v1/devices': () => ({ items: [clone(DEVICE_ACTIVE)] }),
      'DELETE /v1/devices/dev_active': () => {
        throw new ApiError({ kind: 'http', status: 404, code: 'not_found', message: 'raw db row' })
      },
    })
    await screen.findByText('工作站')
    const user = userEvent.setup()
    await user.click(within(rowOf('工作站')).getByRole('button', { name: '撤销' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '撤销设备' }))
    await screen.findByText('设备或配对不存在，可能已被移除。')
    expect(screen.queryByText(/raw db row/)).toBeNull()
  })
})

/* ============================================================
 * 空态、错误与 375
 * ============================================================ */

describe('空态与错误', () => {
  it('两张列表为空时显示空态，并从空态打开创建弹窗', async () => {
    const fake = setup()
    await screen.findByText('还没有已配对设备')
    expect(screen.getByText('还没有配对记录')).toBeInTheDocument()
    expect(screen.getByText(/共 0 台已配对设备；0 条配对记录/)).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/v1/device/pairings')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/v1/devices')).toHaveLength(1)

    const user = userEvent.setup()
    await user.click(screen.getAllByRole('button', { name: '创建配对码' })[0])
    expect(await screen.findByRole('dialog')).toBeInTheDocument()
  })

  it('初始读取失败显示安全错误，重试后恢复', async () => {
    let pairingAttempts = 0
    let deviceAttempts = 0
    setup({
      'GET /v1/device/pairings': () => {
        pairingAttempts += 1
        if (pairingAttempts === 1) {
          throw new ApiError({ kind: 'http', status: 500, message: 'raw pairing panic' })
        }
        return { items: [] }
      },
      'GET /v1/devices': () => {
        deviceAttempts += 1
        if (deviceAttempts === 1) throw networkError({ retries: 2 })
        return { items: [] }
      },
    })
    await screen.findByText('读取配对记录失败')
    await screen.findByText('读取设备列表失败')
    expect(screen.getAllByText('服务器暂时无法处理，请稍后重试。').length).toBeGreaterThan(0)
    expect(screen.getAllByText(/网络连接中断（已重试 2 次）/).length).toBeGreaterThan(0)
    expect(screen.queryByText(/raw pairing panic/)).toBeNull()

    const user = userEvent.setup()
    const pairingAlert = screen.getByText('读取配对记录失败').closest('[role="alert"]') as HTMLElement
    await user.click(within(pairingAlert).getByRole('button', { name: '重试' }))
    await screen.findByText('还没有配对记录')

    const deviceAlert = screen.getByText('读取设备列表失败').closest('[role="alert"]') as HTMLElement
    await user.click(within(deviceAlert).getByRole('button', { name: '重试' }))
    await screen.findByText('还没有已配对设备')
    expect(pairingAttempts).toBe(2)
    expect(deviceAttempts).toBe(2)
  })

  it('375：表格在自身容器内滚动，创建弹窗不超出视口', async () => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 375 })
    setup({
      'GET /v1/device/pairings': () => ({ items: [clone(PAIRING_CLAIMED)] }),
      'GET /v1/devices': () => ({ items: [clone(DEVICE_ACTIVE)] }),
    })
    await screen.findByText('工作站')
    await screen.findByText('办公 Mac')

    expect(screen.getByTestId('devices-list').className).toContain('min-w-0')
    expect(screen.getByTestId('pairings-list').className).toContain('min-w-0')
    const containers = document.querySelectorAll('[data-slot="table-container"]')
    expect(containers).toHaveLength(2)
    for (const container of Array.from(containers)) {
      expect(container.className).toContain('overflow-x-auto')
    }

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '新建设备配对' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.className).toContain('max-h-[85dvh]')
    expect(dialog.className).toContain('overflow-y-auto')
    expect(dialog.className).not.toMatch(/\bw-\[\d+px\]/)
  })

  it('服务端返回的设备名与配对名按文本渲染，不执行 HTML', async () => {
    setup({
      'GET /v1/device/pairings': () => ({ items: [clone({ ...PAIRING_CLAIMED, name: XSS, device_name: XSS })] }),
      'GET /v1/devices': () => ({ items: [clone({ ...DEVICE_ACTIVE, name: XSS })] }),
    })
    await waitFor(() => expect(screen.getAllByText(XSS).length).toBeGreaterThanOrEqual(2))
    expect(document.querySelectorAll('img')).toHaveLength(0)
  })
})

/* ============================================================
 * 轮询
 * ============================================================ */

describe('配对状态轮询', () => {
  it('页面可见且存在 pending/claimed 时按 5 秒轮询；卸载后停止', async () => {
    vi.useFakeTimers()
    let gets = 0
    const fake = setup({
      'GET /v1/device/pairings': () => {
        gets += 1
        return { items: [clone(PAIRING_CLAIMED)] }
      },
    })
    await flush()
    expect(gets).toBe(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000)
    })
    expect(gets).toBe(2)

    fake.unmount()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20000)
    })
    expect(gets).toBe(2)
  })

  it('只有终态记录时不轮询', async () => {
    vi.useFakeTimers()
    let gets = 0
    setup({
      'GET /v1/device/pairings': () => {
        gets += 1
        return { items: [clone(PAIRING_CONSUMED), clone(PAIRING_REJECTED)] }
      },
    })
    await flush()
    expect(gets).toBe(1)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20000)
    })
    expect(gets).toBe(1)
  })

  it('页面隐藏时停止；重新可见立即补拉并继续轮询', async () => {
    vi.useFakeTimers()
    setVisibility('hidden')
    let gets = 0
    setup({
      'GET /v1/device/pairings': () => {
        gets += 1
        return { items: [clone(PAIRING_PENDING)] }
      },
    })
    await flush()
    expect(gets).toBe(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(12000)
    })
    expect(gets).toBe(1)

    await act(async () => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(gets).toBe(2)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000)
    })
    expect(gets).toBe(3)
  })
})

/* ============================================================
 * 账号隔离
 * ============================================================ */

describe('账号隔离', () => {
  it('切换账号后按新账号的键重新请求，不沿用旧清单', async () => {
    let current = 'alice'
    const fake = setup(
      {
        'GET /v1/devices': () => ({
          items: [clone({ ...DEVICE_ACTIVE, id: 'dev_' + current, name: '设备 ' + current })],
        }),
      },
      { id: 2, username: 'alice' },
    )
    await screen.findByText('设备 alice')
    const before = callsTo(fake.calls, 'GET', '/v1/devices').length

    current = 'bob'
    const services = env.services as { user: Record<string, unknown> }
    services.user = { id: 3, username: 'bob' }
    fake.rerender(
      <QueryClientProvider client={fake.client}>
        <MemoryRouter initialEntries={['/settings?tab=devices']}>
          <DevicesSection />
        </MemoryRouter>
      </QueryClientProvider>,
    )
    await screen.findByText('设备 bob')
    expect(screen.queryByText('设备 alice')).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/v1/devices').length).toBeGreaterThan(before)
  })
})
