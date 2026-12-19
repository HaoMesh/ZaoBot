/* F-06c 访问页签 v2：TLS / 两步验证 / 会话 / IP 白名单。
 *
 * 骨架对照 v1 `crates/server/web-tests/page-security-access.test.js`；接口全部用假实现。
 * TOTP 的恢复码与自锁 400 都只作用于假 api，不连真实账号。 */

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns } from '@/lib/runs'
import {
  ALLOW_CIDRS_KEY,
  ALLOW_EMPTY_HINT,
  ALLOW_LOOPBACK_HINT,
  ALLOW_PROXY_HINT,
  TLS_FILES_CMD,
  TLS_FINGERPRINT_HINT,
  TLS_SELFSIGNED_CMD,
  allowListValueFromItems,
  formatDateTime,
  isAnyTotpCode,
  normalizeAllowList,
  normalizeCode,
  otherSessionCount,
  recoveryDownloadHref,
  relativeTime,
  sessionRows,
  tlsInfo,
  truncateUserAgent,
  validateAllowList,
} from '@/lib/access'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { SettingsPage } from '@/pages/settings'

/* ---------------- 夹具 ---------------- */

const PASSWORD = 'Admin-12345'

const SETUP = {
  secret: 'JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP',
  uri: 'otpauth://totp/ZaoBot:admin?secret=JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP&issuer=ZaoBot&digits=6&period=30',
}

const RECOVERY = [
  'ABCD234567', 'EFGH234567', 'JKLM234567', 'NPQR234567', 'STUV234567',
  'WXYZ234567', 'ABCDE23456', 'FGHJK23456', 'LMNPQ23456', 'RSTUV23456',
]

const SESSIONS = {
  items: [
    {
      id: 'sess_current',
      created_at: 1795092711,
      last_seen_at: 1795093000,
      ip: '203.0.113.7',
      user_agent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/145.0 Safari/537.36',
      current: true,
    },
    {
      id: 'sess_other',
      created_at: 1795000000,
      last_seen_at: 1795010000,
      ip: '10.1.2.3',
      user_agent: 'Mozilla/5.0 (X11; Linux x86_64) Firefox/148.0',
      current: false,
    },
  ],
}

const SETTINGS = {
  items: [
    {
      key: 'access.allow_cidrs',
      value: '10.0.0.0/8, 192.168.1.0/24',
    },
    { key: 'agent.max_steps', value: '8' },
  ],
}

const SETTINGS_EMPTY = {
  items: [{ key: 'access.allow_cidrs', value: '' }],
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST' | 'PUT' | 'DELETE' | 'RAW'
  path: string
  body?: Record<string, unknown>
  query?: Record<string, unknown>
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
    get: (path: string, options: { query?: Record<string, unknown> } = {}) => {
      const call: Call = { method: 'GET', path, query: options.query }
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
    raw: (path: string) => {
      const call: Call = { method: 'RAW', path }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /auth/totp/status': () => ({ enabled: false, recovery_left: 0 }),
    'GET /auth/sessions': () => clone(SESSIONS),
    'GET /settings': () => clone(SETTINGS),
    'POST /auth/totp/setup': () => clone(SETUP),
    'POST /auth/totp/enable': () => ({ ok: true, recovery_codes: clone(RECOVERY) }),
    'POST /auth/totp/disable': () => ({ ok: true }),
    'DELETE /auth/sessions/sess_other': () => ({ ok: true }),
    'DELETE /auth/sessions': () => ({ ok: true, revoked: 3 }),
    'PUT /settings': () => clone(SETTINGS),
  }
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  env.services = { status: 'authed', api: fake.api, runs: createRuns({ api: fake.api }) }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage(initial = '/settings?tab=security') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/settings" element={<SettingsPage />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage }
}

function callsTo(calls: Call[], method: Call['method'], path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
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

afterEach(() => {
  vi.useRealTimers()
  try {
    delete (navigator as { clipboard?: unknown }).clipboard
  } catch {
    /* ignore */
  }
})

async function mountAccess(overrides: Record<string, Handler> = {}) {
  const fake = setup(overrides)
  fake.renderPage()
  await screen.findByText('两步验证')
  await screen.findByText('IP 白名单')
  await screen.findByText('TLS')
  return fake
}

async function openSetup(user = userEvent.setup(), expectedSecret = SETUP.secret) {
  await user.click(screen.getByRole('button', { name: '启用两步验证…' }))
  const dialog = await screen.findByRole('dialog')
  fireEvent.change(document.getElementById('totp-setup-password') as HTMLInputElement, {
    target: { value: PASSWORD },
  })
  await user.click(within(dialog).getByRole('button', { name: '下一步' }))
  await within(dialog).findByText(expectedSecret)
  return dialog
}

async function enableTotp(user = userEvent.setup()) {
  const dialog = await openSetup(user)
  const input = document.getElementById('totp-setup-code') as HTMLInputElement
  fireEvent.change(input, { target: { value: '123456' } })
  await user.click(within(dialog).getByRole('button', { name: '启用' }))
  await within(dialog).findByText('保存恢复码')
  return dialog
}

function fillAllowPassword(value = PASSWORD) {
  fireEvent.change(document.getElementById('access-allow-password') as HTMLInputElement, {
    target: { value },
  })
}

/* ============================================================
 * 纯函数
 * ============================================================ */

describe('访问纯函数', () => {
  it('TLS 只看页面协议，HTTP 不等于已启用', () => {
    const insecure = tlsInfo('http:')
    expect(insecure.secure).toBe(false)
    expect(insecure.label).toBe('未启用（http）')
    expect(insecure.protocol).toBe('http:')
    const secure = tlsInfo('https:')
    expect(secure.label).toBe('已启用')
    expect(secure.tone).toBe('ok')
    expect(tlsInfo('').label).toBe('未启用（http）')
  })

  it('白名单归一化与 CIDR 校验', () => {
    expect(normalizeAllowList(' 10.0.0.0/8\n192.168.0.0/16, 1.2.3.4 ')).toBe('10.0.0.0/8, 192.168.0.0/16, 1.2.3.4')
    expect(normalizeAllowList('')).toBe('')
    expect(normalizeAllowList(null)).toBe('')
    expect(validateAllowList('10.0.0.0/8 192.168.0.0/16')).toEqual({
      normalized: '10.0.0.0/8, 192.168.0.0/16',
      error: null,
    })
    expect(validateAllowList('10.0.0.0/33').error).toContain('0–32')
    expect(validateAllowList('2001:db8::/129').error).toContain('0–128')
    expect(validateAllowList('not-an-ip').error).toContain('第 1 项')
    expect(allowListValueFromItems(SETTINGS.items)).toBe('10.0.0.0/8, 192.168.1.0/24')
    expect(allowListValueFromItems([{ key: ALLOW_CIDRS_KEY, value: '' }])).toBe('')
    expect(allowListValueFromItems(null)).toBe('')
  })

  it('TOTP 验证码与恢复码格式', () => {
    expect(isAnyTotpCode('123456')).toBe(true)
    expect(isAnyTotpCode('123 456')).toBe(true)
    expect(isAnyTotpCode('ABCD234567')).toBe(true)
    expect(isAnyTotpCode('abcd-2345-67')).toBe(true)
    expect(isAnyTotpCode('12345')).toBe(false)
    expect(isAnyTotpCode('ABCD23456')).toBe(false)
    expect(isAnyTotpCode('ABCD023456')).toBe(false)
    expect(isAnyTotpCode('ABCD123456')).toBe(false)
    expect(normalizeCode(' abcd-2345 67 ')).toBe('ABCD234567')
    const href = recoveryDownloadHref(RECOVERY)
    expect(href.startsWith('data:text/plain;charset=utf-8,')).toBe(true)
    const decoded = decodeURIComponent(href.slice('data:text/plain;charset=utf-8,'.length))
    for (const code of RECOVERY) expect(decoded).toContain(code)
    expect(decoded.endsWith('\n')).toBe(true)
  })

  it('会话行归一、UA 截断与计数', () => {
    const rows = sessionRows(SESSIONS.items)
    expect(rows).toHaveLength(2)
    expect(rows[0].current).toBe(true)
    expect(rows[0].key).toBe('sess_current')
    expect(rows[1].current).toBe(false)
    expect(sessionRows([{ id: 'a' }])[0].ip).toBe('')
    expect(sessionRows(null)).toEqual([])
    expect(otherSessionCount(SESSIONS.items)).toBe(1)
    const long = 'x'.repeat(80)
    expect(truncateUserAgent(long)).toHaveLength(48)
    expect(truncateUserAgent(long).endsWith('…')).toBe(true)
    expect(formatDateTime(1795092711)).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    expect(formatDateTime(undefined)).toBe('—')
    expect(relativeTime(1000, 1000 + 30)).toBe('刚刚')
    expect(relativeTime(1000, 1000 + 3600)).toBe('1 小时前')
  })
})

/* ============================================================
 * TLS 与直达
 * ============================================================ */

describe('访问 TLS 与直达', () => {
  it('设置 → 安全直达，不扫主机体检；三个读取各一次', async () => {
    const fake = await mountAccess()
    expect(screen.getByRole('tab', { name: '安全' })).toHaveAttribute('aria-selected', 'true')
    expect(callsTo(fake.calls, 'GET', '/security')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/auth/totp/status')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/auth/sessions')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/settings')).toHaveLength(1)
  })

  it('HTTP 显示未启用与当前协议，不提供开关', async () => {
    await mountAccess()
    expect(screen.getByText('未启用（http）')).toBeInTheDocument()
    expect(screen.getByText('http:')).toBeInTheDocument()
    const text = document.body.textContent || ''
    expect(text).toContain('这里只展示状态，不提供开关')
    expect(text).toContain(TLS_FINGERPRINT_HINT)
  })

  it('自签与上传证书的命令都出现且可复制', async () => {
    const written: string[] = []
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async (text: string) => { written.push(text) } },
    })
    await mountAccess()
    expect(screen.getByText(TLS_SELFSIGNED_CMD)).toBeInTheDocument()
    expect(screen.getByText(TLS_FILES_CMD)).toBeInTheDocument()
    const buttons = screen.getAllByRole('button', { name: '复制命令' })
    expect(buttons).toHaveLength(2)
    fireEvent.click(buttons[0])
    fireEvent.click(buttons[1])
    await waitFor(() => expect(written).toEqual([TLS_SELFSIGNED_CMD, TLS_FILES_CMD]))
  })
})

/* ============================================================
 * 两步验证
 * ============================================================ */

describe('两步验证', () => {
  it('未启用状态显示说明与启用按钮', async () => {
    await mountAccess()
    expect(screen.getByText('未启用')).toBeInTheDocument()
    expect(screen.getByText(/只用密码登录/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '启用两步验证…' })).toBeInTheDocument()
  })

  it('点启用先要求当前密码；空密码就地报错且不发 setup', async () => {
    const fake = await mountAccess()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用两步验证…' }))
    const dialog = await screen.findByRole('dialog')
    const input = document.getElementById('totp-setup-password') as HTMLInputElement
    expect(input.type).toBe('password')
    expect(input.getAttribute('autocomplete')).toBe('off')
    await user.click(within(dialog).getByRole('button', { name: '下一步' }))
    expect(await within(dialog).findByText('请输入当前密码')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/auth/totp/setup')).toHaveLength(0)
  })

  it('正确密码调用 setup 后显示二维码 / 密钥 / URI，焦点在验证码框', async () => {
    const fake = await mountAccess()
    const dialog = await openSetup()
    const call = callsTo(fake.calls, 'POST', '/auth/totp/setup')[0]
    expect(call.body).toEqual({ password: PASSWORD })
    expect(within(dialog).getByRole('img', { name: '两步验证二维码' })).toBeInTheDocument()
    expect(dialog.textContent).toContain(SETUP.secret)
    expect(dialog.textContent).toContain(SETUP.uri)
    expect(dialog.textContent).toContain('手动输入')
    expect(document.activeElement?.id).toBe('totp-setup-code')
  })

  it('启用码格式不对时就地报错，不发 enable', async () => {
    const fake = await mountAccess()
    const user = userEvent.setup()
    const dialog = await openSetup(user)
    fireEvent.change(document.getElementById('totp-setup-code') as HTMLInputElement, { target: { value: 'abc' } })
    await user.click(within(dialog).getByRole('button', { name: '启用' }))
    expect(within(dialog).getByText('请输入 6 位验证码')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/auth/totp/enable')).toHaveLength(0)
  })

  it('启用成功显示 10 个恢复码，提交密码 + 6 位码且 auth:false，密码随即清空', async () => {
    let enabled = false
    const fake = await mountAccess({
      'GET /auth/totp/status': () => ({ enabled, recovery_left: enabled ? 10 : 0 }),
      'POST /auth/totp/enable': () => {
        enabled = true
        return { ok: true, recovery_codes: clone(RECOVERY) }
      },
    })
    const dialog = await enableTotp()
    const call = callsTo(fake.calls, 'POST', '/auth/totp/enable')[0]
    expect(call.body).toEqual({ password: PASSWORD, code: '123456' })
    expect(call.options).toMatchObject({ auth: false })
    expect(dialog.querySelectorAll('ol li')).toHaveLength(10)
    expect(dialog.textContent).toContain('ABCD234567')
    expect(dialog.textContent).toContain('RSTUV23456')
    expect(dialog.textContent).not.toContain(PASSWORD)
  })

  it('恢复码未勾选不能关闭，Esc 也关不掉；勾选后关闭且恢复码从界面消失', async () => {
    let enabled = false
    await mountAccess({
      'GET /auth/totp/status': () => ({ enabled, recovery_left: enabled ? 10 : 0 }),
      'POST /auth/totp/enable': () => {
        enabled = true
        return { ok: true, recovery_codes: clone(RECOVERY) }
      },
    })
    const user = userEvent.setup()
    const dialog = await enableTotp(user)
    const close = within(dialog).getByRole('button', { name: '我已保存，关闭' }) as HTMLButtonElement
    expect(close.disabled).toBe(true)
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('checkbox'))
    expect(close.disabled).toBe(false)
    await user.click(close)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(document.body.textContent).not.toContain('ABCD234567')
  })

  it('恢复码可复制与下载，下载内容含全部 10 个码', async () => {
    const written: string[] = []
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async (text: string) => { written.push(text) } },
    })
    await mountAccess()
    const dialog = await enableTotp()
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async (text: string) => { written.push(text) } },
    })
    const link = within(dialog).getByRole('link', { name: /下载 .txt/ })
    expect(link).toHaveAttribute('href', recoveryDownloadHref(RECOVERY))
    expect(link).toHaveAttribute('download', 'zaobot-recovery-codes.txt')
    const decoded = decodeURIComponent((link.getAttribute('href') || '').slice('data:text/plain;charset=utf-8,'.length))
    for (const code of RECOVERY) expect(decoded).toContain(code)
    fireEvent.click(within(dialog).getByRole('button', { name: '复制全部' }))
    await waitFor(() => expect(written).toHaveLength(1))
    expect(written[0]).toContain(RECOVERY[0])
  })

  it('启用失败显示后端原文，对话框不关闭', async () => {
    const fake = await mountAccess({
      'POST /auth/totp/enable': () => {
        throw new ApiError({ kind: 'http', status: 401, message: '验证码不正确', hint: '连续失败 5 次会锁定 5 分钟' })
      },
    })
    const user = userEvent.setup()
    const dialog = await openSetup(user)
    fireEvent.change(document.getElementById('totp-setup-code') as HTMLInputElement, { target: { value: '000000' } })
    await user.click(within(dialog).getByRole('button', { name: '启用' }))
    expect(await within(dialog).findByText('验证码不正确（连续失败 5 次会锁定 5 分钟）')).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/auth/totp/enable')[0].options).toMatchObject({ auth: false })
  })

  it('setup 失败显示原因，对话框保留在密码步', async () => {
    await mountAccess({
      'POST /auth/totp/setup': () => {
        throw new ApiError({ kind: 'http', status: 400, message: '当前密码不正确' })
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用两步验证…' }))
    const dialog = await screen.findByRole('dialog')
    fireEvent.change(document.getElementById('totp-setup-password') as HTMLInputElement, {
      target: { value: 'wrong' },
    })
    await user.click(within(dialog).getByRole('button', { name: '下一步' }))
    expect(await within(dialog).findByText('当前密码不正确')).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    expect(document.getElementById('totp-setup-password')).toBeInTheDocument()
  })

  it('setup 阶段可取消；重复 setup 覆盖未启用密钥', async () => {
    let count = 0
    const fake = await mountAccess({
      'POST /auth/totp/setup': () => {
        count += 1
        return { secret: 'SECRET' + count, uri: 'otpauth://totp/ZaoBot:admin?secret=SECRET' + count }
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用两步验证…' }))
    let dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(callsTo(fake.calls, 'POST', '/auth/totp/setup')).toHaveLength(0)

    dialog = await openSetup(user, 'SECRET1')
    await within(dialog).findByText('SECRET1')
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    dialog = await openSetup(user, 'SECRET2')
    await within(dialog).findByText('SECRET2')
    expect(callsTo(fake.calls, 'POST', '/auth/totp/setup')).toHaveLength(2)
  })

  it('已启用显示恢复码剩余数与关闭入口', async () => {
    await mountAccess({ 'GET /auth/totp/status': () => ({ enabled: true, recovery_left: 7 }) })
    expect(await screen.findByText('已启用')).toBeInTheDocument()
    expect(screen.getByText('剩余恢复码')).toBeInTheDocument()
    expect(screen.getByText('7')).toBeInTheDocument()
    expect(screen.getByText(/清空全部恢复码/)).toBeInTheDocument()
    expect(screen.getByText(/修改密码会踢掉所有会话/)).toBeInTheDocument()
  })

  it('关闭对话框要求密码与验证码，提交时去分隔符且 auth:false', async () => {
    const fake = await mountAccess({ 'GET /auth/totp/status': () => ({ enabled: true, recovery_left: 7 }) })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '关闭两步验证…' }))
    const dialog = await screen.findByRole('dialog')
    expect(document.activeElement?.id).toBe('totp-disable-password')
    fireEvent.change(document.getElementById('totp-disable-password') as HTMLInputElement, { target: { value: 'Admin-12345' } })
    fireEvent.change(document.getElementById('totp-disable-code') as HTMLInputElement, { target: { value: '123 456' } })
    await user.click(within(dialog).getByRole('button', { name: '关闭两步验证' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/auth/totp/disable')).toHaveLength(1))
    const call = callsTo(fake.calls, 'POST', '/auth/totp/disable')[0]
    expect(call.body).toEqual({ password: 'Admin-12345', code: '123456' })
    expect(call.options).toMatchObject({ auth: false })
  })

  it('关闭也接受 10 位恢复码', async () => {
    const fake = await mountAccess({ 'GET /auth/totp/status': () => ({ enabled: true, recovery_left: 7 }) })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '关闭两步验证…' }))
    fireEvent.change(document.getElementById('totp-disable-password') as HTMLInputElement, { target: { value: 'Admin-12345' } })
    fireEvent.change(document.getElementById('totp-disable-code') as HTMLInputElement, { target: { value: 'abcd-2345-67' } })
    fireEvent.keyDown(document.getElementById('totp-disable-code') as HTMLInputElement, { key: 'Enter' })
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/auth/totp/disable')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/auth/totp/disable')[0].body).toEqual({
      password: 'Admin-12345',
      code: 'ABCD234567',
    })
  })

  it('关闭失败显示后端原文且对话框保留', async () => {
    await mountAccess({
      'GET /auth/totp/status': () => ({ enabled: true, recovery_left: 7 }),
      'POST /auth/totp/disable': () => {
        throw new ApiError({ kind: 'http', status: 401, message: '密码或验证码不正确', hint: '连续失败 5 次会锁定 5 分钟' })
      },
    })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '关闭两步验证…' }))
    const dialog = await screen.findByRole('dialog')
    fireEvent.change(document.getElementById('totp-disable-password') as HTMLInputElement, { target: { value: 'wrong' } })
    fireEvent.change(document.getElementById('totp-disable-code') as HTMLInputElement, { target: { value: '000000' } })
    await user.click(within(dialog).getByRole('button', { name: '关闭两步验证' }))
    expect(await within(dialog).findByText('密码或验证码不正确（连续失败 5 次会锁定 5 分钟）')).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
  })

  it('关闭成功后回到未启用并 toast', async () => {
    let enabled = true
    await mountAccess({
      'GET /auth/totp/status': () => ({ enabled, recovery_left: enabled ? 7 : 0 }),
      'POST /auth/totp/disable': () => {
        enabled = false
        return { ok: true }
      },
    })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '关闭两步验证…' }))
    fireEvent.change(document.getElementById('totp-disable-password') as HTMLInputElement, { target: { value: 'Admin-12345' } })
    fireEvent.change(document.getElementById('totp-disable-code') as HTMLInputElement, { target: { value: '123456' } })
    await user.click(screen.getByRole('button', { name: '关闭两步验证' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(await screen.findByText('未启用')).toBeInTheDocument()
    expect(env.toast.success).toHaveBeenCalledWith('两步验证已关闭')
  })
})

/* ============================================================
 * 会话
 * ============================================================ */

describe('会话', () => {
  it('列表显示当前标记与两台会话；当前会话的退出按钮禁用', async () => {
    await mountAccess()
    const table = await screen.findByRole('table', { name: '登录会话' })
    const rows = within(table).getAllByRole('row').slice(1)
    expect(rows).toHaveLength(2)
    expect(rows[0].textContent).toContain('当前')
    expect(rows[0].textContent).toContain('203.0.113.7')
    expect(rows[1].textContent).toContain('其他')
    expect(rows[1].textContent).toContain('10.1.2.3')
    const buttons = within(table).getAllByRole('button', { name: '退出' })
    expect((buttons[0] as HTMLButtonElement).disabled).toBe(true)
    expect(buttons[0]).toHaveAttribute('title', '当前会话不能从这里退出；请在其他设备上操作。')
    expect((buttons[1] as HTMLButtonElement).disabled).toBe(false)
  })

  it('单删先确认，确认后 DELETE 对应 id；取消不发请求', async () => {
    const fake = await mountAccess()
    const table = await screen.findByRole('table', { name: '登录会话' })
    const buttons = within(table).getAllByRole('button', { name: '退出' })
    const user = userEvent.setup()
    await user.click(buttons[1])
    const confirm = await screen.findByRole('dialog')
    expect(confirm.textContent).toContain('10.1.2.3')
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    expect(callsTo(fake.calls, 'DELETE', '/auth/sessions/sess_other')).toHaveLength(0)
    await user.click(buttons[1])
    const again = await screen.findByRole('dialog')
    await user.click(within(again).getByRole('button', { name: '退出' }))
    await waitFor(() => expect(callsTo(fake.calls, 'DELETE', '/auth/sessions/sess_other')).toHaveLength(1))
    expect(env.toast.success).toHaveBeenCalledWith('会话已退出')
  })

  it('踢全部先确认，toast 显示 revoked 数，当前会话保留', async () => {
    const fake = await mountAccess()
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '退出其他所有会话' }))
    const confirm = await screen.findByRole('dialog')
    expect(confirm.textContent).toContain('1 个会话')
    expect(confirm.textContent).toContain('当前浏览器保持登录')
    await user.click(within(confirm).getByRole('button', { name: '全部退出' }))
    await waitFor(() => expect(callsTo(fake.calls, 'DELETE', '/auth/sessions')).toHaveLength(1))
    expect(env.toast.success).toHaveBeenCalledWith('已退出 3 个其他会话')
  })

  it('空态显示没有活跃会话', async () => {
    await mountAccess({ 'GET /auth/sessions': () => ({ items: [] }) })
    const table = await screen.findByRole('table', { name: '登录会话' })
    expect(table.textContent).toContain('没有活跃会话')
    expect(within(table).queryAllByRole('button', { name: '退出' })).toHaveLength(0)
  })

  it('读取失败显示错误与重试', async () => {
    await mountAccess({
      'GET /auth/sessions': () => {
        throw new ApiError({ kind: 'http', status: 500, message: '读取会话失败' })
      },
    })
    const alert = await screen.findByRole('alert')
    expect(alert.textContent).toContain('读取会话失败')
    expect(screen.getByRole('button', { name: '重试' })).toBeInTheDocument()
  })

  it('长 UA 截断但 title 保留原文', async () => {
    await mountAccess()
    const table = await screen.findByRole('table', { name: '登录会话' })
    const cells = within(table).getAllByTitle(SESSIONS.items[0].user_agent)
    expect(cells.length).toBeGreaterThan(0)
    expect(cells[0].textContent).toMatch(/…$/)
  })
})

/* ============================================================
 * IP 白名单
 * ============================================================ */

describe('IP 白名单', () => {
  it('读取 access.allow_cidrs 的值，固定说明三条都在，密码框是 password 且不记忆', async () => {
    await mountAccess()
    const textarea = (await screen.findByLabelText('允许的来源')) as HTMLTextAreaElement
    expect(textarea.value).toBe('10.0.0.0/8, 192.168.1.0/24')
    const password = screen.getByLabelText('当前密码') as HTMLInputElement
    expect(password.type).toBe('password')
    expect(password.getAttribute('autocomplete')).toBe('off')
    const text = document.body.textContent || ''
    expect(text).toContain(ALLOW_LOOPBACK_HINT)
    expect(text).toContain(ALLOW_EMPTY_HINT)
    expect(text).toContain(ALLOW_PROXY_HINT)
  })

  it('设置读取失败时不显示空名单，保存禁用并可重试', async () => {
    let attempts = 0
    await mountAccess({
      'GET /settings': () => {
        attempts += 1
        if (attempts === 1) throw new ApiError({ kind: 'http', status: 500, message: '读取设置失败' })
        return clone(SETTINGS)
      },
    })
    expect((await screen.findByRole('alert')).textContent).toContain('读取设置失败')
    const save = screen.getByRole('button', { name: '保存' })
    expect((save as HTMLButtonElement).disabled).toBe(true)
    expect((screen.getByLabelText('允许的来源') as HTMLTextAreaElement).disabled).toBe(true)
    expect((screen.getByLabelText('当前密码') as HTMLInputElement).disabled).toBe(true)
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    await waitFor(() => expect((screen.getByLabelText('允许的来源') as HTMLTextAreaElement).value).toBe('10.0.0.0/8, 192.168.1.0/24'))
    expect((screen.getByRole('button', { name: '保存' }) as HTMLButtonElement).disabled).toBe(false)
  })

  it('保存提交该键与当前密码，值已归一，成功后就地提示并清空密码', async () => {
    const fake = await mountAccess()
    const user = userEvent.setup()
    const textarea = screen.getByLabelText('允许的来源')
    const password = screen.getByLabelText('当前密码') as HTMLInputElement
    fireEvent.change(textarea, { target: { value: '172.16.0.0/12\n10.2.0.0/16' } })
    fillAllowPassword()
    await user.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/settings')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/settings')[0].body).toEqual({
      values: { [ALLOW_CIDRS_KEY]: '172.16.0.0/12, 10.2.0.0/16' },
      password: PASSWORD,
    })
    await waitFor(() => expect((textarea as HTMLTextAreaElement).value).toBe('172.16.0.0/12, 10.2.0.0/16'))
    expect(await screen.findByText('白名单已保存')).toBeInTheDocument()
    expect(env.toast.success).toHaveBeenCalledWith('IP 白名单已保存')
    await waitFor(() => expect(password.value).toBe(''))
  })

  it('留空保存提交空串（不限制）', async () => {
    const fake = await mountAccess({ 'GET /settings': () => clone(SETTINGS_EMPTY) })
    fillAllowPassword()
    fireEvent.change(screen.getByLabelText('允许的来源'), { target: { value: '10.0.0.0/8' } })
    fireEvent.change(screen.getByLabelText('允许的来源'), { target: { value: ' ' } })
    await userEvent.setup().click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/settings')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/settings')[0].body).toEqual({
      values: { [ALLOW_CIDRS_KEY]: '' },
      password: PASSWORD,
    })
  })

  it('空密码在前端拦截，不发请求', async () => {
    const fake = await mountAccess()
    fireEvent.change(screen.getByLabelText('允许的来源'), { target: { value: '10.0.0.0/8' } })
    await userEvent.setup().click(screen.getByRole('button', { name: '保存' }))
    expect(await screen.findByText('请输入当前密码')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'PUT', '/settings')).toHaveLength(0)
  })

  it('当前密码错误：400 显示在密码框旁，白名单输入保留', async () => {
    const fake = await mountAccess({
      'PUT /settings': () => {
        throw new ApiError({
          kind: 'http',
          status: 400,
          message: '当前密码不正确',
          hint: '请重新输入当前密码',
          body: { error: '当前密码不正确', code: 'reauth_failed' },
        })
      },
    })
    const textarea = screen.getByLabelText('允许的来源') as HTMLTextAreaElement
    fireEvent.change(textarea, { target: { value: '10.0.0.0/8' } })
    fillAllowPassword('wrong-password')
    await userEvent.setup().click(screen.getByRole('button', { name: '保存' }))
    expect(await screen.findByText('当前密码不正确（请重新输入当前密码）')).toBeInTheDocument()
    expect(textarea.value).toBe('10.0.0.0/8')
    expect((screen.getByLabelText('当前密码') as HTMLInputElement).value).toBe('wrong-password')
    expect(callsTo(fake.calls, 'PUT', '/settings')).toHaveLength(1)
  })

  it('自锁 400 的后端原文显示在输入框旁边，输入保留', async () => {
    const locked = '保存后你会立刻失去访问（当前来源 203.0.113.7 不在名单里），请先把自己的地址加进去'
    const fake = await mountAccess({
      'PUT /settings': () => {
        throw new ApiError({ kind: 'http', status: 400, message: locked })
      },
    })
    const textarea = screen.getByLabelText('允许的来源') as HTMLTextAreaElement
    fireEvent.change(textarea, { target: { value: '10.0.0.0/8, 127.0.0.1/32' } })
    fillAllowPassword()
    await userEvent.setup().click(screen.getByRole('button', { name: '保存' }))
    expect(await screen.findByText(locked)).toBeInTheDocument()
    expect(textarea.value).toBe('10.0.0.0/8, 127.0.0.1/32')
    expect(callsTo(fake.calls, 'PUT', '/settings')).toHaveLength(1)
  })

  it('明显错误的 CIDR 在前端拦截，不发请求', async () => {
    const fake = await mountAccess()
    fillAllowPassword()
    fireEvent.change(screen.getByLabelText('允许的来源'), { target: { value: '10.0.0.0/33' } })
    await userEvent.setup().click(screen.getByRole('button', { name: '保存' }))
    expect(await screen.findByText(/第 1 项「10.0.0.0\/33」/)).toBeInTheDocument()
    expect(callsTo(fake.calls, 'PUT', '/settings')).toHaveLength(0)
  })
})