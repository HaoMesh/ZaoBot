/* F-06c SSH 与防爆破页签 v2：纯函数 / 状态 / 差集 / 三条拒绝 / 两套 jail。
 *
 * 骨架对照 v1 `crates/server/web-tests/page-security-ssh.test.js`；接口全部用假实现，
 * 写操作只对假 api 发请求（dryThenRun 会先发 dry_run，再发真实执行）。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns } from '@/lib/runs'
import {
  ALLOWED_SOURCES_MAX,
  F2B_DEFAULTS,
  F2B_JAILS,
  SSH_LOGINS_POLL_MS,
  SSH_SESSIONS_POLL_MS,
  allowedSourceAddError,
  allowedSourceError,
  allowedSourcesConfirmBody,
  allowedSourcesList,
  allowedSourcesParam,
  authStateText,
  banList,
  f2bBanConfirmBody,
  f2bBanIpError,
  f2bConfirmBody,
  f2bCountText,
  f2bFormValues,
  f2bHealthText,
  f2bJailHealth,
  f2bNumber,
  f2bParamText,
  f2bSourceText,
  fail2banInstalled,
  fail2banRunning,
  hardenBaseline,
  hardenChangeText,
  hardenChanges,
  hardenParams,
  jailEnabled,
  keyType,
  lastKeyLocked,
  noRootKeys,
  portConfirmText,
  pubkeyError,
  rootLoginText,
  sshHostPrivate,
  sshLoginBannable,
  sshLoginKind,
  sshPortError,
  sshSessionBannable,
  sshSessionBanned,
  truncateKey,
  trustedConfirmBody,
  trustedIpError,
  trustedIpList,
  validateF2bForm,
} from '@/lib/ssh'
import type { SecurityReport } from '@/lib/security'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
  reauth: { ask: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { SecurityPage } from './index'

/* ---------------- 夹具 ---------------- */

const KEY_ONE = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleKeyBlobOne admin@workstation'
const KEY_TWO = 'ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBExampleTwo deploy@ci'
const KEY_ADD = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAddedKeyExample user@new'
const KEY_ALICE = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAliceKeyBlobExample alice@laptop'

const USERS = {
  items: [
    { name: 'root', uid: 0, gid: 0, home: '/root' },
    { name: 'alice', uid: 1000, gid: 1000, home: '/home/alice' },
  ],
}

const ALICE_KEYS = { user: 'alice', keys: [KEY_ALICE] }

const SSH = {
  item: {
    service: 'sshd',
    port: 22,
    permit_root_login: 'prohibit-password',
    password_authentication: 'yes',
    pubkey_authentication: 'yes',
    config_file: '/etc/ssh/sshd_config',
    dropin_used: true,
    keys: [KEY_ONE, KEY_TWO],
    source: 'sshd -T',
  },
}

const LOCKED = {
  item: {
    ...SSH.item,
    service: 'ssh',
    port: 2222,
    permit_root_login: 'no',
    password_authentication: 'no',
    dropin_used: false,
    keys: [KEY_ONE],
    source: 'config',
  },
}

const EMPTY_KEYS = { item: { ...SSH.item, keys: [] } }

const SSH_ALLOWED = {
  item: {
    ...SSH.item,
    allowed_sources: ['203.0.113.0/24', '2001:db8::1'],
  },
}

const F2B = {
  installed: true,
  running: true,
  jails: {
    sshd: { enabled: true, maxretry: 5, findtime: 10, bantime: 120 },
    waf: { enabled: true, maxretry: 20, findtime: 5, bantime: 60 },
  },
  banned: {
    sshd: ['203.0.113.7', '198.51.100.23'],
    waf: ['203.0.113.9'],
  },
}

const F2B_MISSING = {
  installed: false,
  running: false,
  jails: { sshd: null, waf: null },
  banned: { sshd: [], waf: [] },
}

const SESSIONS = {
  available: true,
  note: null,
  sessions: [
    { user: 'root', tty: 'pts/0', login_at: '2026-12-04 23:12', idle: '.', pid: 1234, host: '192.168.5.10' },
    { user: 'admin', tty: 'pts/1', login_at: '2026-12-05 08:40', idle: '00:12', pid: 4321, host: 'host.example' },
    { user: 'deploy', tty: 'tty1', login_at: '2026-12-04 09:00', idle: '3:05', pid: 987, host: null },
    { user: 'ops', tty: 'pts/2', login_at: '2026-12-05 09:15', idle: '00:03', pid: 5555, host: '198.51.100.42' },
  ],
}

/* 最近登录事件：成功 / 公网失败 / 无 method（IPv6 来源，验证方括号）/ 私网失败。 */
const LOGINS = {
  available: true,
  note: null,
  events: [
    { at: '2026-12-05T02:07:45+0800', kind: 'success', user: 'root', ip: '192.168.5.10', port: 52344, method: 'publickey' },
    { at: '2026-12-05T01:55:02+0800', kind: 'failed', user: 'admin', ip: '203.0.113.66', port: 40122, method: 'password' },
    { at: '2026-12-04T23:10:00+0800', kind: 'failed', user: 'deploy', ip: '2001:db8::7', port: 2222, method: null },
    { at: '2026-12-04T22:58:00+0800', kind: 'failed', user: 'ops', ip: '192.168.5.20', port: 51022, method: 'password' },
  ],
}

const SECURITY: SecurityReport = {
  counts: { high: 0, medium: 0, low: 0, info: 0 },
  findings: [],
  facts: {
    ssh: {
      sources: ['/etc/ssh/sshd_config', '/etc/ssh/sshd_config.d/50-cloud-init.conf'],
      permit_root_login: 'yes',
      password_auth: 'yes',
      pubkey_auth: null,
      permit_empty: 'no',
      ports: ['22'],
      effective: {
        permit_root_login: 'prohibit-password',
        password_auth: 'yes',
        pubkey_auth: 'yes',
        permit_empty: 'no',
        ports: ['22'],
      },
      trails: ['permit_root_login = prohibit-password（来自 /etc/ssh/sshd_config.d/50-cloud-init.conf:2）'],
    },
  },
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
    raw: (path: string) => {
      const call: Call = { method: 'RAW', path }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function runOf(id: string, status: string, dry: boolean, report: unknown[] = [{ name: '步骤', status: 'ok' }]) {
  return { id: 'run_' + id, playbook_id: id, playbook_name: id, status, dry_run: dry, report }
}

function staged(
  id: string,
  options: { dryFail?: boolean; runFail?: boolean; step?: string; error?: string } = {},
) {
  return (call: Call) => {
    const dry = Boolean(call.body && call.body.dry_run)
    if (dry) {
      return {
        run: runOf(id, options.dryFail ? 'failed' : 'dry_run', true,
          options.dryFail ? [{ name: options.step || '预演', status: 'failed', error: options.error || '预演失败' }] : []),
      }
    }
    return {
      run: runOf(id, options.runFail ? 'failed' : 'ok', false,
        options.runFail ? [{ name: options.step || '执行', status: 'failed', error: options.error || '执行失败' }] : []),
    }
  }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /ssh/status': () => clone(SSH),
    'GET /ssh/users': () => clone(USERS),
    'GET /ssh/keys': (call) => {
      if (call.query?.user === 'alice') return clone(ALICE_KEYS)
      return { user: call.query?.user == null ? null : String(call.query.user), keys: [] }
    },
    'GET /ssh/sessions': () => clone(SESSIONS),
    'GET /ssh/logins': () => clone(LOGINS),
    'GET /security': () => clone(SECURITY),
    'GET /services/sshd.service': () => ({
      item: { unit: 'sshd.service', load_state: 'loaded', active_state: 'active', sub_state: 'running' },
    }),
    'GET /services/ssh.service': () => ({
      item: { unit: 'ssh.service', load_state: 'loaded', active_state: 'active', sub_state: 'running' },
    }),
    'GET /fail2ban': () => clone(F2B),
    'POST /playbooks/ssh_port_set/run': staged('ssh_port_set'),
    'POST /playbooks/ssh_harden/run': staged('ssh_harden'),
    'POST /playbooks/ssh_key_add/run': staged('ssh_key_add'),
    'POST /playbooks/ssh_key_remove/run': staged('ssh_key_remove'),
    'POST /playbooks/ssh_session_terminate/run': staged('ssh_session_terminate'),
    'POST /playbooks/fail2ban_enable/run': staged('fail2ban_enable'),
    'POST /playbooks/fail2ban_disable/run': staged('fail2ban_disable'),
    'POST /playbooks/fail2ban_ban/run': staged('fail2ban_ban'),
    'POST /playbooks/fail2ban_unban/run': staged('fail2ban_unban'),
    'POST /playbooks/fail2ban_trusted/run': staged('fail2ban_trusted'),
  }
}

function LocationProbe() {
  const location = useLocation()
  return <div data-testid="location">{location.pathname + location.search}</div>
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  env.services = {
    status: 'authed',
    api: fake.api,
    runs: createRuns({ api: fake.api, reauth: env.reauth }),
    reauth: env.reauth,
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 }, mutations: { retry: false } },
  })
  function renderPage(initial = '/security/ssh') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/security" element={<SecurityPage />} />
            <Route path="/security/:section" element={<SecurityPage />} />
            <Route path="/logs" element={<div data-testid="logs-page">日志页</div>} />
          </Routes>
          <LocationProbe />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage }
}

function runCalls(calls: Call[], id?: string) {
  return calls.filter((call) => call.method === 'POST'
    && call.path.startsWith('/playbooks/')
    && (!id || call.path === '/playbooks/' + id + '/run'))
}

function getCalls(calls: Call[], path: string) {
  return calls.filter((call) => call.method === 'GET' && call.path === path)
}

function setVisibility(value: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => value })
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
  env.reauth.ask.mockReset()
  setVisibility('visible')
})

afterEach(() => {
  vi.useRealTimers()
  setVisibility('visible')
})

async function mountSsh(overrides: Record<string, Handler> = {}) {
  const fake = setup(overrides)
  fake.renderPage()
  await screen.findByText('SSH 服务')
  return fake
}

function statusCard() {
  return screen.getByText('SSH 服务').closest('[data-slot="card"]') as HTMLElement
}

function jailCard(label: string) {
  return screen.getAllByText(label)[0].closest('[data-slot="card"]') as HTMLElement
}

function trustedCard() {
  return screen.getByText('信任 IP').closest('[data-slot="card"]') as HTMLElement
}

function allowedSourcesCard() {
  return screen.getByText('来源 IP 白名单').closest('[data-slot="card"]') as HTMLElement
}

async function openPort(user = userEvent.setup()) {
  await user.click(screen.getByRole('button', { name: '修改端口…' }))
  return screen.getByRole('dialog')
}

async function openHarden(user = userEvent.setup()) {
  await user.click(screen.getByRole('button', { name: '加固设置…' }))
  return screen.getByRole('dialog')
}

async function openSection(name: string, user = userEvent.setup()) {
  await user.click(screen.getByRole('tab', { name }))
  return user
}

/** 打开「系统账号管理」，等用户列表回来后再按需切换目标用户。 */
async function openKeysTab(userName = 'root') {
  const user = userEvent.setup()
  await openSection('系统账号管理', user)
  const select = (await screen.findByLabelText('公钥目标用户')) as HTMLSelectElement
  await screen.findByRole('option', { name: 'alice（1000）' })
  if (userName !== 'root') await user.selectOptions(select, userName)
  return { user, select }
}

function confirmDialogWith(text: string) {
  const dialogs = screen.getAllByRole('dialog')
  return dialogs.find((dialog) => dialog.textContent?.includes(text)) as HTMLElement
}

/* ============================================================
 * 纯函数
 * ============================================================ */

describe('SSH 纯函数', () => {
  it('端口：22 与 1024–65535 通过，系统端口与越界被挡住', () => {
    expect(sshPortError('22')).toBeNull()
    expect(sshPortError('1024')).toBeNull()
    expect(sshPortError('65535')).toBeNull()
    expect(sshPortError('23')).toMatch(/22 或 1024–65535/)
    expect(sshPortError('1023')).toMatch(/22 或 1024–65535/)
    expect(sshPortError('65536')).toMatch(/22 或 1024–65535/)
    expect(sshPortError('')).toMatch(/请输入端口/)
    expect(sshPortError('22.5')).toMatch(/整数/)
  })

  it('公钥指纹：前 12 与后 12 字符，短行原样', () => {
    expect(truncateKey('ssh-rsa AAAA')).toBe('ssh-rsa AAAA')
    expect(truncateKey(KEY_ONE)).toBe(KEY_ONE.slice(0, 12) + '…' + KEY_ONE.slice(-12))
    expect(truncateKey('  ' + KEY_ONE + '  ')).toBe(KEY_ONE.slice(0, 12) + '…' + KEY_ONE.slice(-12))
    expect(keyType(KEY_ONE)).toBe('ssh-ed25519')
    expect(keyType(KEY_TWO)).toBe('ecdsa-sha2-nistp256')
  })

  it('公钥校验：四类前缀放行，明显错误挡住', () => {
    expect(pubkeyError('ssh-ed25519 AAAA user@host')).toBeNull()
    expect(pubkeyError('ssh-rsa AAAA user@host')).toBeNull()
    expect(pubkeyError('ecdsa-sha2-nistp256 AAAA user@host')).toBeNull()
    expect(pubkeyError('sk-ssh-ed25519@openssh.com AAAA user@host')).toBeNull()
    expect(pubkeyError('')).toMatch(/粘贴/)
    expect(pubkeyError('not-a-key')).toMatch(/必须以/)
    expect(pubkeyError('ssh-rsa AAA\nssh-rsa BBB')).toMatch(/一行/)
    expect(pubkeyError('ssh-rsa AAA\u0001')).toMatch(/控制字符/)
    expect(pubkeyError('ssh-rsa ' + 'A'.repeat(5000))).toMatch(/太长/)
  })

  it('root / 密码 / 公钥的三种组合文案', () => {
    expect(rootLoginText('yes')).toBe('允许')
    expect(rootLoginText('no')).toBe('禁止')
    expect(rootLoginText('prohibit-password')).toBe('prohibit-password')
    expect(rootLoginText('without-password')).toBe('prohibit-password')
    expect(rootLoginText('unset')).toBe('未设置')
    expect(authStateText('yes')).toBe('已开启')
    expect(authStateText('no')).toBe('已关闭')
    expect(authStateText('unset')).toBe('未设置')
  })

  it('加固基线：生效值原样，unset 按 OpenSSH 默认值', () => {
    expect(hardenBaseline(SSH.item)).toEqual({
      permit_root_login: 'prohibit-password',
      password_authentication: 'yes',
      pubkey_authentication: 'yes',
    })
    expect(hardenBaseline({
      permit_root_login: 'unset',
      password_authentication: 'unset',
      pubkey_authentication: 'unset',
    })).toEqual({
      permit_root_login: 'prohibit-password',
      password_authentication: 'yes',
      pubkey_authentication: 'yes',
    })
  })

  it('加固差集：只留下与基线不同的项，并生成参数与确认文案', () => {
    const baseline = hardenBaseline(SSH.item)
    const changes = hardenChanges(baseline, {
      ...baseline,
      password_authentication: 'no',
      pubkey_authentication: 'no',
    })
    expect(changes.map((item) => item.key)).toEqual(['password_authentication', 'pubkey_authentication'])
    expect(hardenParams(changes)).toEqual({ password_authentication: 'no', pubkey_authentication: 'no' })
    expect(hardenChangeText(changes)).toBe('密码登录：yes → no；公钥登录：yes → no')
    expect(hardenChanges(baseline, { ...baseline })).toEqual([])
  })

  it('锁死判断：无公钥、最后一把公钥且密码关闭', () => {
    expect(noRootKeys({ keys: [] })).toBe(true)
    expect(noRootKeys({ keys: ['ssh-ed25519 AAAA'] })).toBe(false)
    expect(lastKeyLocked(LOCKED.item)).toBe(true)
    expect(lastKeyLocked(SSH.item)).toBe(false)
    expect(lastKeyLocked({ keys: ['ssh-ed25519 AAAA'], password_authentication: 'yes' })).toBe(false)
  })

  it('fail2ban：数值解析、默认表单与两套 jail 参数', () => {
    expect(f2bNumber(5)).toBe(5)
    expect(f2bNumber('10m')).toBe(10)
    expect(f2bNumber('2h')).toBe(120)
    expect(f2bNumber('nope')).toBeNull()
    expect(f2bParamText(5, '次')).toBe('5 次')
    expect(f2bParamText('10m', '分钟')).toBe('10 分钟')
    expect(f2bParamText(null, '分钟')).toBe('—')
    expect(f2bFormValues(null, 'sshd')).toEqual({ maxretry: '5', findtime: '10', bantime: '120' })
    expect(f2bFormValues(null, 'waf')).toEqual({ maxretry: '20', findtime: '5', bantime: '60' })
    expect(F2B_JAILS.map((jail) => jail.key)).toEqual(['sshd', 'waf'])
    expect(F2B_DEFAULTS).toEqual({ maxretry: 5, findtime: 10, bantime: 120 })
  })

  it('fail2ban：参数范围 1–100 / 1–1440 / 1–525600', () => {
    const ok = validateF2bForm({ maxretry: '5', findtime: '10', bantime: '120' })
    expect(ok.params).toEqual({ maxretry: 5, findtime: 10, bantime: 120 })
    expect(validateF2bForm({ maxretry: '0', findtime: '10', bantime: '120' }).errors.maxretry).toMatch(/1–100/)
    expect(validateF2bForm({ maxretry: '5', findtime: '1441', bantime: '120' }).errors.findtime).toMatch(/1–1440/)
    expect(validateF2bForm({ maxretry: '5', findtime: '10', bantime: '525601' }).errors.bantime).toMatch(/1–525600/)
    expect(validateF2bForm({}).params).toBeNull()
    expect(Object.keys(validateF2bForm({}).errors)).toHaveLength(3)
  })

  it('fail2ban：状态判定与两套封禁列表', () => {
    expect(fail2banInstalled(F2B)).toBe(true)
    expect(fail2banRunning(F2B)).toBe(true)
    expect(jailEnabled(F2B, 'sshd')).toBe(true)
    expect(jailEnabled(F2B, 'waf')).toBe(true)
    expect(banList(F2B, 'sshd')).toEqual(['203.0.113.7', '198.51.100.23'])
    expect(banList(F2B, 'waf')).toEqual(['203.0.113.9'])
    expect(banList({ banned: { sshd: [{ ip: '192.0.2.9' }] } }, 'sshd')).toEqual(['192.0.2.9'])
    expect(fail2banInstalled(F2B_MISSING)).toBe(false)
    expect(banList(F2B_MISSING, 'sshd')).toEqual([])
    expect(f2bConfirmBody({ maxretry: 5, findtime: 10, bantime: 120 }, 'enable', 'sshd')).toContain('zaobot-sshd')
    expect(portConfirmText(2222)).toContain('reload sshd')
    expect(f2bBanIpError('203.0.113.9')).toBeNull()
    expect(f2bBanIpError('2001:db8::1')).toBeNull()
    expect(f2bBanIpError('10.0.0.0/8')).toMatch(/CIDR/)
    expect(f2bBanIpError('999.1.1.1')).toMatch(/IPv4/)
  })

  it('fail2ban：健康判定四态', () => {
    expect(f2bJailHealth(null)).toBe('off')
    expect(f2bJailHealth(undefined)).toBe('off')
    expect(f2bJailHealth({ enabled: false, healthy: true })).toBe('off')
    expect(f2bJailHealth({ enabled: true, healthy: true })).toBe('ok')
    expect(f2bJailHealth({ enabled: true, healthy: false })).toBe('unhealthy')
    expect(f2bJailHealth({ enabled: true, healthy: null })).toBe('unknown')
    expect(f2bJailHealth({ enabled: true })).toBe('unknown')
  })

  it('fail2ban：健康说明文案', () => {
    expect(f2bHealthText({ enabled: true, healthy: false, health_detail: 'journal 匹配不到任何日志' }))
      .toBe('journal 匹配不到任何日志')
    expect(f2bHealthText({ enabled: true, healthy: null, health_detail: '读取运行时状态失败' }))
      .toBe('读取运行时状态失败')
    expect(f2bHealthText({ enabled: true, healthy: null }))
      .toBe('无法确认防爆破是否生效：读取 fail2ban 运行时状态失败')
    expect(f2bHealthText({ enabled: true, healthy: false })).toBe('')
    expect(f2bHealthText({ enabled: true, healthy: true })).toBe('')
    expect(f2bHealthText(null)).toBe('')
  })

  it('fail2ban：日志来源与计数文案', () => {
    expect(f2bSourceText({ backend: 'systemd' })).toBe('读取 systemd journal')
    expect(f2bSourceText({ backend: 'SystemD' })).toBe('读取 systemd journal')
    expect(f2bSourceText({ backend: 'auto', effective_logpath: '/var/log/auth.log' }))
      .toBe('读取文件 /var/log/auth.log')
    expect(f2bSourceText({ effective_journalmatch: '_SYSTEMD_UNIT=sshd.service' }))
      .toBe('读取 systemd journal')
    expect(f2bSourceText({ backend: 'auto' })).toBe('日志来源未知')
    expect(f2bSourceText(null)).toBe('日志来源未知')
    expect(f2bCountText(12345)).toBe('12,345')
    expect(f2bCountText(0)).toBe('0')
    expect(f2bCountText(null)).toBe('—')
    expect(f2bCountText(undefined)).toBe('—')
    expect(f2bCountText(Number.NaN)).toBe('—')
    expect(f2bCountText(Number.POSITIVE_INFINITY)).toBe('—')
  })

  it('sshHostPrivate：IPv4/IPv6 私网、映射地址与主机名', () => {
    for (const host of [
      '10.0.0.1', '10.255.255.255', '172.16.0.1', '172.31.255.254', '192.168.1.1',
      '127.0.0.1', '169.254.10.1', '100.64.0.1', '100.127.255.255', '0.0.0.0',
    ]) {
      expect(sshHostPrivate(host)).toBe(true)
    }
    for (const host of [
      '172.15.255.255', '172.32.0.1', '192.169.0.1', '100.63.255.255',
      '100.128.0.1', '203.0.113.9', '8.8.8.8',
    ]) {
      expect(sshHostPrivate(host)).toBe(false)
    }
    expect(sshHostPrivate('::1')).toBe(true)
    expect(sshHostPrivate('::')).toBe(true)
    expect(sshHostPrivate('fc00::1')).toBe(true)
    expect(sshHostPrivate('fd12:3456::1')).toBe(true)
    expect(sshHostPrivate('fe80::1')).toBe(true)
    expect(sshHostPrivate('febf::1')).toBe(true)
    expect(sshHostPrivate('fec0::1')).toBe(false)
    expect(sshHostPrivate('2001:db8::1')).toBe(false)
    expect(sshHostPrivate('::ffff:192.168.1.1')).toBe(true)
    expect(sshHostPrivate('::ffff:10.0.0.1')).toBe(true)
    expect(sshHostPrivate('::ffff:203.0.113.9')).toBe(false)
    expect(sshHostPrivate('::ffff:7f00:1')).toBe(true)
    expect(sshHostPrivate('host.example')).toBe(false)
    expect(sshHostPrivate('fc00')).toBe(false)
    expect(sshHostPrivate('')).toBe(false)
    expect(sshHostPrivate(null)).toBe(false)
    expect(sshHostPrivate(undefined)).toBe(false)
  })
})

/* ============================================================
 * 状态与配置/生效值
 * ============================================================ */

describe('SSH 状态', () => {
  it('状态卡显示服务、端口、来源、drop-in 与三种登录', async () => {
    await mountSsh()
    const card = statusCard()
    expect(card.textContent).toContain('sshd')
    expect(card.textContent).toContain('22')
    expect(card.textContent).toContain('sshd -T')
    expect(card.textContent).toContain('/etc/ssh/sshd_config')
    expect(card.textContent).toContain('drop-in')
    expect(card.textContent).toContain('prohibit-password')
    expect(card.textContent).toContain('已开启')
  })

  it('配置值 vs 生效值两列与「默认」标记', async () => {
    await mountSsh()
    const table = await screen.findByRole('table', { name: 'SSH 配置与生效值' })
    expect(within(table).getByText('配置')).toBeInTheDocument()
    expect(within(table).getByText('生效')).toBeInTheDocument()
    expect(within(table).getByText('PermitRootLogin')).toBeInTheDocument()
    expect(within(table).getByText('prohibit-password')).toBeInTheDocument()
    expect(within(table).getByTitle('配置里没有这一条，这个值是 OpenSSH 的默认值')).toBeInTheDocument()
    expect(within(table).getByText('配置来源')).toBeInTheDocument()
    expect(table.textContent).toContain('2 个（主配置 + 1 个 include）')
  })

  it('SSH 状态 500 时如实展示原文与提示，可重试', async () => {
    let attempts = 0
    const fake = setup({
      'GET /ssh/status': () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError({ kind: 'http', status: 500, message: '读不到 /root/.ssh/authorized_keys', hint: 'Permission denied' })
        }
        return clone(SSH)
      },
    })
    fake.renderPage()
    expect(await screen.findByText('读取 SSH 状态失败')).toBeInTheDocument()
    expect(screen.getByText('读不到 /root/.ssh/authorized_keys（Permission denied）')).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('SSH 服务')).toBeInTheDocument()
  })

  it('配置事实读取失败只警告，不挡住状态卡', async () => {
    await mountSsh({
      'GET /security': () => {
        throw new ApiError({ kind: 'http', status: 500, message: '扫描失败' })
      },
    })
    expect(await screen.findByText('SSH 配置与生效值读取失败')).toBeInTheDocument()
    expect(statusCard().textContent).toContain('sshd')
  })

  it('keys_error 非空时显示警告，状态卡其余内容照常显示', async () => {
    const payload = clone(SSH)
    Object.assign(payload.item, { keys: [], keys_error: '读取 /root/.ssh/authorized_keys 被拒绝：Permission denied' })
    await mountSsh({ 'GET /ssh/status': () => payload })
    const card = statusCard()
    expect(within(card).getByText('无法读取 authorized_keys')).toBeInTheDocument()
    expect(card.textContent).toContain('Permission denied')
    expect(card.textContent).toContain('公钥列表为空')
    expect(card.textContent).toContain('sshd')
    expect(card.textContent).toContain('prohibit-password')
  })

  it('手动刷新重新取状态与配置事实', async () => {
    const fake = await mountSsh()
    const before = getCalls(fake.calls, '/ssh/status').length
    await userEvent.setup().click(within(statusCard()).getByRole('button', { name: '刷新' }))
    await waitFor(() => expect(getCalls(fake.calls, '/ssh/status').length).toBe(before + 1))
  })
})

/* ============================================================
 * 版式与子页签
 * ============================================================ */

function securityWithPanel(success: number, failures: number): SecurityReport {
  return {
    ...clone(SECURITY),
    facts: {
      ...clone(SECURITY.facts || {}),
      zaobot: { login_success: success, login_failures: failures },
    },
  }
}

describe('SSH 版式与子页签', () => {
  it('顶部服务卡：服务、运行状态、端口与登录统计；无统计写破折号', async () => {
    await mountSsh()
    const card = statusCard()
    expect(within(card).getByText('服务状态')).toBeInTheDocument()
    expect(await within(card).findByText('运行中')).toBeInTheDocument()
    expect(within(card).getByText('登录成功')).toBeInTheDocument()
    expect(within(card).getByText('登录失败')).toBeInTheDocument()
    expect(within(card).getAllByText('—').length).toBeGreaterThan(0)
  })

  it('系统服务接口返回 inactive 时显示未运行', async () => {
    await mountSsh({
      'GET /services/sshd.service': () => ({
        item: { unit: 'sshd.service', load_state: 'loaded', active_state: 'inactive', sub_state: 'dead' },
      }),
    })
    expect(await within(statusCard()).findByText('未运行')).toBeInTheDocument()
  })

  it('有安全报告时显示登录成功与失败次数', async () => {
    await mountSsh({ 'GET /security': () => securityWithPanel(4, 7) })
    const card = statusCard()
    const success = within(card).getByText('登录成功').parentElement as HTMLElement
    const failures = within(card).getByText('登录失败').parentElement as HTMLElement
    expect(success.textContent).toContain('4')
    expect(failures.textContent).toContain('7')
  })

  it('子页签：基础设置、系统账号管理、登录日志', async () => {
    await mountSsh()
    expect(screen.getByRole('tab', { name: '基础设置' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('tab', { name: '系统账号管理' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '登录日志' })).toBeInTheDocument()
    expect(screen.getByRole('switch', { name: '密码登录当前状态' })).toBeChecked()
    expect(screen.getByRole('switch', { name: '公钥登录当前状态' })).toBeChecked()
    expect(screen.getAllByText('prohibit-password').length).toBeGreaterThan(0)
    expect(screen.getByRole('button', { name: '修改端口…' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '加固设置…' })).toBeInTheDocument()
  })

  it('登录日志子页签不伪造日志表，跳到日志页', async () => {
    await mountSsh({ 'GET /security': () => securityWithPanel(2, 3) })
    await openSection('登录日志')
    expect(screen.queryByRole('table')).toBeNull()
    expect(screen.getByText('最近 24 小时登录成功')).toBeInTheDocument()
    expect(screen.getByText('最近 24 小时登录失败')).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '去日志页查看' }))
    expect(screen.getByTestId('location')).toHaveTextContent('/logs?tab=login')
  })
})

/* ============================================================
 * 公钥表与三条拒绝
 * ============================================================ */

describe('SSH 公钥与锁死防护', () => {
  it('公钥表：序号、类型、截断与 title 原文', async () => {
    await mountSsh()
    await openSection('系统账号管理')
    const table = screen.getByRole('table', { name: 'root 的 authorized_keys' })
    const rows = within(table).getAllByRole('row').slice(1)
    expect(rows).toHaveLength(2)
    expect(rows[0].textContent).toContain('1')
    expect(rows[0].textContent).toContain('ssh-ed25519')
    expect(rows[0].textContent).toContain(KEY_ONE.slice(0, 12) + '…' + KEY_ONE.slice(-12))
    expect(rows[0].textContent).not.toContain(KEY_ONE)
    expect(within(rows[0]).getByTitle(KEY_ONE)).toBeInTheDocument()
  })

  it('外部字符串只当文本', async () => {
    const payload = clone(SSH)
    payload.item.keys = ['ssh-ed25519 <img src=x onerror=alert(1)>']
    await mountSsh({ 'GET /ssh/status': () => payload })
    await openSection('系统账号管理')
    expect(document.querySelector('img')).toBeNull()
    expect(screen.getByTitle('ssh-ed25519 <img src=x onerror=alert(1)>')).toBeInTheDocument()
  })

  it('密码关且没有公钥时，加固关闭密码登录被前端阻止', async () => {
    const fake = await mountSsh({ 'GET /ssh/status': () => clone(EMPTY_KEYS) })
    const dialog = await openHarden()
    const select = document.getElementById('harden-password_authentication') as HTMLSelectElement
    fireEvent.change(select, { target: { value: 'no' } })
    await userEvent.setup().click(within(dialog).getByRole('button', { name: '应用' }))
    expect(await within(dialog).findByText(/还没有公钥/)).toBeInTheDocument()
    expect(screen.queryByText('加固 SSH')).toBeNull()
    expect(runCalls(fake.calls)).toHaveLength(0)
  })

  it('删除最后一把公钥且密码关闭时前端阻止', async () => {
    const fake = await mountSsh({ 'GET /ssh/status': () => clone(LOCKED) })
    await openSection('系统账号管理')
    const table = screen.getByRole('table', { name: 'root 的 authorized_keys' })
    await userEvent.setup().click(within(table).getByRole('button', { name: '删除' }))
    expect(await screen.findByText('不能删除最后一把公钥')).toBeInTheDocument()
    expect(screen.getByText(/删掉这把公钥后将无法再登录 root/)).toBeInTheDocument()
    expect(screen.queryByText('删除第 1 把公钥')).toBeNull()
    expect(runCalls(fake.calls)).toHaveLength(0)
  })

  it('密码开启时最后一把仍可删除，确认要求输入序号', async () => {
    const payload = clone(LOCKED)
    payload.item.password_authentication = 'yes'
    const fake = await mountSsh({ 'GET /ssh/status': () => payload })
    await openSection('系统账号管理')
    const table = screen.getByRole('table', { name: 'root 的 authorized_keys' })
    await userEvent.setup().click(within(table).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('将删除 authorized_keys 的第 1 行')
    const confirm = within(dialog).getByRole('button', { name: '删除' }) as HTMLButtonElement
    expect(confirm.disabled).toBe(true)
    const input = within(dialog).getByRole('textbox') as HTMLInputElement
    await userEvent.setup().type(input, '1')
    expect(confirm.disabled).toBe(false)
    await userEvent.setup().click(confirm)
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_key_remove')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'ssh_key_remove').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { index: '1' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { index: '1' } })
    expect(env.toast.success).toHaveBeenCalledWith('公钥已删除')
  })

  it('添加公钥：非法前缀、空内容不发确认；合法公钥参数是整行原文', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    await openSection('系统账号管理', user)
    await user.click(screen.getByRole('button', { name: '添加公钥…' }))
    let dialog = screen.getByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '添加' }))
    expect(within(dialog).getByText('粘贴一整行公钥')).toBeInTheDocument()
    const textarea = within(dialog).getByRole('textbox')
    await user.type(textarea, 'not-a-key user@host')
    await user.click(within(dialog).getByRole('button', { name: '添加' }))
    expect(within(dialog).getByText(/公钥必须以/)).toBeInTheDocument()
    expect(runCalls(fake.calls)).toHaveLength(0)

    await user.clear(textarea)
    await user.type(textarea, KEY_ADD)
    await user.click(within(dialog).getByRole('button', { name: '添加' }))
    dialog = confirmDialogWith('追加到 root 的 authorized_keys')
    expect(dialog.textContent).toContain(truncateKey(KEY_ADD))
    expect(dialog.textContent).not.toContain(KEY_ADD)
    await user.click(within(dialog).getByRole('button', { name: '添加' }))
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_key_add')).toHaveLength(2))
    expect(runCalls(fake.calls, 'ssh_key_add')[1].body).toMatchObject({ params: { pubkey: KEY_ADD } })
  }, 15000)
})

/* ============================================================
 * 多用户公钥（C17-03）
 * ============================================================ */

describe('SSH 多用户公钥', () => {
  it('默认 root：选择器列出 root 与 alice，只显示 root 公钥且不请求 keys', async () => {
    const fake = await mountSsh()
    const { select } = await openKeysTab()
    expect(select.value).toBe('root')
    expect(Array.from(select.options).map((option) => option.textContent)).toEqual([
      'root',
      'alice（1000）',
    ])
    expect(screen.getByText('root 公钥')).toBeInTheDocument()
    expect(screen.getByRole('table', { name: 'root 的 authorized_keys' })).toBeInTheDocument()
    expect(getCalls(fake.calls, '/ssh/keys')).toHaveLength(0)
  })

  it('切到 alice：请求 /ssh/keys?user=alice 并显示 alice 的公钥与文案', async () => {
    const fake = await mountSsh()
    const { select } = await openKeysTab('alice')
    await waitFor(() => expect(
      getCalls(fake.calls, '/ssh/keys').some((call) => call.query?.user === 'alice'),
    ).toBe(true))
    const table = await screen.findByRole('table', { name: 'alice 的 authorized_keys' })
    expect(within(table).getByTitle(KEY_ALICE)).toBeInTheDocument()
    expect(screen.getByText('alice 公钥')).toBeInTheDocument()
    expect(select.value).toBe('alice')
    expect(screen.queryByRole('table', { name: 'root 的 authorized_keys' })).toBeNull()
  })

  it('alice 添加公钥：对话框与确认框写 alice，dry/run body 带 user', async () => {
    const fake = await mountSsh()
    const { user } = await openKeysTab('alice')
    await screen.findByRole('table', { name: 'alice 的 authorized_keys' })
    await user.click(screen.getByRole('button', { name: '添加公钥…' }))
    const dialog = screen.getByRole('dialog')
    expect(dialog.textContent).toContain('向 alice 添加公钥')
    await user.type(within(dialog).getByRole('textbox'), KEY_ADD)
    await user.click(within(dialog).getByRole('button', { name: '添加' }))
    const confirm = confirmDialogWith('追加到 alice 的 authorized_keys')
    expect(confirm.textContent).toContain('向 alice 添加公钥')
    await user.click(within(confirm).getByRole('button', { name: '添加' }))
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_key_add')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'ssh_key_add').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { pubkey: KEY_ADD, user: 'alice' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { pubkey: KEY_ADD, user: 'alice' } })
    expect(env.toast.success).toHaveBeenCalledWith('公钥已添加')
    await waitFor(() => expect(
      getCalls(fake.calls, '/ssh/keys').filter((call) => call.query?.user === 'alice').length,
    ).toBeGreaterThanOrEqual(2))
  })

  it('alice 删除第 1 把公钥：确认框含 alice，dry/run body 带 index 与 user', async () => {
    const fake = await mountSsh()
    const { user } = await openKeysTab('alice')
    const table = await screen.findByRole('table', { name: 'alice 的 authorized_keys' })
    await user.click(within(table).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('删除 alice 的第 1 把公钥')
    expect(dialog.textContent).toContain('alice 的 authorized_keys')
    const input = within(dialog).getByRole('textbox') as HTMLInputElement
    await user.type(input, '1')
    await user.click(within(dialog).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_key_remove')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'ssh_key_remove').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { index: '1', user: 'alice' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { index: '1', user: 'alice' } })
    expect(env.toast.success).toHaveBeenCalledWith('公钥已删除')
  })

  it('alice 公钥读取失败显示错误与重试，切回 root 恢复', async () => {
    const fake = await mountSsh({
      'GET /ssh/keys': () => {
        throw new ApiError({
          kind: 'http',
          status: 500,
          message: '读不到 alice 的 authorized_keys',
          hint: 'Permission denied',
        })
      },
    })
    const { user, select } = await openKeysTab('alice')
    expect(await screen.findByText(/读取 alice 公钥失败/)).toBeInTheDocument()
    expect(screen.getByText(/读不到 alice 的 authorized_keys（Permission denied）/)).toBeInTheDocument()
    expect(screen.queryByRole('table', { name: 'alice 的 authorized_keys' })).toBeNull()
    expect(screen.queryByText('alice 还没有公钥。')).toBeNull()

    const before = getCalls(fake.calls, '/ssh/keys').length
    await user.click(screen.getByRole('button', { name: '重试' }))
    await waitFor(() => expect(getCalls(fake.calls, '/ssh/keys').length).toBe(before + 1))

    await user.selectOptions(select, 'root')
    expect(await screen.findByRole('table', { name: 'root 的 authorized_keys' })).toBeInTheDocument()
    expect(screen.queryByText(/读取 alice 公钥失败/)).toBeNull()
  })

  it('非 root 不套用 root 的最后一把锁死：密码已关时仍可进入 alice 删除确认', async () => {
    await mountSsh({ 'GET /ssh/status': () => clone(LOCKED) })
    const { user } = await openKeysTab('alice')
    const table = await screen.findByRole('table', { name: 'alice 的 authorized_keys' })
    await user.click(within(table).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('删除 alice 的第 1 把公钥')
    expect(screen.queryByText('不能删除最后一把公钥')).toBeNull()
  })
})

/* ============================================================
 * 改端口
 * ============================================================ */

describe('SSH 改端口', () => {
  it('23 在前端被拦，不发确认也不发请求', async () => {
    const fake = await mountSsh()
    const dialog = await openPort()
    fireEvent.change(within(dialog).getByRole('spinbutton'), { target: { value: '23' } })
    await userEvent.setup().click(within(dialog).getByRole('button', { name: '修改' }))
    expect(await within(dialog).findByText('端口只能是 22 或 1024–65535')).toBeInTheDocument()
    expect(runCalls(fake.calls)).toHaveLength(0)
  })

  it('1024 通过：确认文案、dry→run 参数正确，成功后刷新', async () => {
    const fake = await mountSsh()
    const before = getCalls(fake.calls, '/ssh/status').length
    const user = userEvent.setup()
    const dialog = await openPort(user)
    fireEvent.change(within(dialog).getByRole('spinbutton'), { target: { value: '1024' } })
    await user.click(within(dialog).getByRole('button', { name: '修改' }))
    const confirm = confirmDialogWith('新端口 1024 会先加入防火墙放行')
    expect(confirm.textContent).toContain('旧端口规则不自动删除')
    await user.click(within(confirm).getByRole('button', { name: '修改端口' }))
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_port_set')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'ssh_port_set').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { port: '1024' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { port: '1024' } })
    expect(env.toast.success).toHaveBeenCalledWith('SSH 端口已改为 1024')
    await waitFor(() => expect(getCalls(fake.calls, '/ssh/status').length).toBe(before + 1))
  })

  it('确认取消后留在对话框，不发请求', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const dialog = await openPort(user)
    fireEvent.change(within(dialog).getByRole('spinbutton'), { target: { value: '2222' } })
    await user.click(within(dialog).getByRole('button', { name: '修改' }))
    const confirm = confirmDialogWith('新端口 2222 会先加入防火墙放行')
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    expect(screen.getByRole('dialog').textContent).toContain('新端口会先加入防火墙放行')
    expect(runCalls(fake.calls)).toHaveLength(0)
  })

  it('执行失败显示 failureText、打开报告并留在框内', async () => {
    const fake = await mountSsh({
      'POST /playbooks/ssh_port_set/run': staged('ssh_port_set', {
        runFail: true,
        step: '切换端口',
        error: 'ss -ltn 没有看到 2222',
      }),
    })
    const user = userEvent.setup()
    const dialog = await openPort(user)
    fireEvent.change(within(dialog).getByRole('spinbutton'), { target: { value: '2222' } })
    await user.click(within(dialog).getByRole('button', { name: '修改' }))
    await user.click(within(confirmDialogWith('新端口 2222')).getByRole('button', { name: '修改端口' }))
    expect(await within(dialog).findByText('切换端口：ss -ltn 没有看到 2222')).toBeInTheDocument()
    expect(env.toast.error).toHaveBeenCalledWith('修改端口失败：切换端口：ss -ltn 没有看到 2222')
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    expect(runCalls(fake.calls, 'ssh_port_set')).toHaveLength(2)
  })

  it('预演失败不执行真实动作', async () => {
    const fake = await mountSsh({
      'POST /playbooks/ssh_port_set/run': staged('ssh_port_set', {
        dryFail: true,
        step: '预演防火墙放行',
        error: 'ufw 不可用',
      }),
    })
    const user = userEvent.setup()
    const dialog = await openPort(user)
    fireEvent.change(within(dialog).getByRole('spinbutton'), { target: { value: '2222' } })
    await user.click(within(dialog).getByRole('button', { name: '修改' }))
    await user.click(within(confirmDialogWith('新端口 2222')).getByRole('button', { name: '修改端口' }))
    expect(await within(dialog).findByText('预演防火墙放行：ufw 不可用')).toBeInTheDocument()
    const calls = runCalls(fake.calls, 'ssh_port_set')
    expect(calls).toHaveLength(1)
    expect(calls[0].body).toMatchObject({ dry_run: true })
  })
})

/* ============================================================
 * 加固
 * ============================================================ */

describe('SSH 加固', () => {
  it('三个 select 初始值来自生效值，只提交变化项', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const dialog = await openHarden(user)
    const selects = Array.from(dialog.querySelectorAll('select')) as HTMLSelectElement[]
    expect(selects.map((select) => select.value)).toEqual(['prohibit-password', 'yes', 'yes'])
    fireEvent.change(selects[1], { target: { value: 'no' } })
    await user.click(within(dialog).getByRole('button', { name: '应用' }))
    const confirm = confirmDialogWith('将修改：')
    expect(confirm.textContent).toContain('密码登录：yes → no')
    expect(confirm.textContent).not.toContain('公钥登录')
    await user.click(within(confirm).getByRole('button', { name: '应用' }))
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_harden')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'ssh_harden').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { password_authentication: 'no' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { password_authentication: 'no' } })
    expect(env.toast.success).toHaveBeenCalledWith('SSH 加固已应用')
  })

  it('没有任何变化时不发确认、不发请求', async () => {
    const fake = await mountSsh()
    const dialog = await openHarden()
    await userEvent.setup().click(within(dialog).getByRole('button', { name: '应用' }))
    expect(await within(dialog).findByText('没有需要提交的变化。')).toBeInTheDocument()
    expect(screen.queryByText('将修改：')).toBeNull()
    expect(runCalls(fake.calls)).toHaveLength(0)
  })

  it('锁定状态只改 root 登录时，不重复提交仍是 no 的密码项', async () => {
    const fake = await mountSsh({ 'GET /ssh/status': () => clone(LOCKED) })
    const user = userEvent.setup()
    const dialog = await openHarden(user)
    const selects = Array.from(dialog.querySelectorAll('select')) as HTMLSelectElement[]
    expect(selects.map((select) => select.value)).toEqual(['no', 'no', 'yes'])
    fireEvent.change(selects[0], { target: { value: 'yes' } })
    await user.click(within(dialog).getByRole('button', { name: '应用' }))
    const confirm = confirmDialogWith('root 登录：no → yes')
    await user.click(within(confirm).getByRole('button', { name: '应用' }))
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_harden')).toHaveLength(2))
    expect(runCalls(fake.calls, 'ssh_harden')[1].body).toMatchObject({
      params: { permit_root_login: 'yes' },
    })
  })
})

/* ============================================================
 * 来源 IP 白名单（ssh_harden 的 allowed_sources）
 * ============================================================ */

describe('SSH 来源 IP 白名单', () => {
  it('allowedSourceError：IPv4 / IPv6 / CIDR 放行，空值、主机名与越界前缀被挡住', () => {
    expect(ALLOWED_SOURCES_MAX).toBe(50)
    for (const value of [
      '203.0.113.9', '10.0.0.0/8', '0.0.0.0/0',
      '2001:db8::1', '2001:db8::/32', '::1', '::/0',
    ]) {
      expect(allowedSourceError(value)).toBeNull()
    }
    expect(allowedSourceError('')).toMatch(/请输入/)
    expect(allowedSourceError('   ')).toMatch(/请输入/)
    expect(allowedSourceError('host.example')).toMatch(/不是合法的 IP 或 CIDR/)
    expect(allowedSourceError('999.1.1.1')).toMatch(/IPv4/)
    expect(allowedSourceError('10.0.0.0/33')).toMatch(/0–32/)
    expect(allowedSourceError('2001:db8::/129')).toMatch(/0–128/)
    expect(allowedSourceError('10.0.0.0/8, 192.168.1.0/24')).toMatch(/一次只能/)
    expect(allowedSourceError('10.0.0.0/abc')).toMatch(/整数/)
  })

  it('allowedSourceAddError：格式、重复（忽略大小写）与 50 条上限', () => {
    expect(allowedSourceAddError([], '203.0.113.9')).toBeNull()
    expect(allowedSourceAddError(['203.0.113.9'], '203.0.113.9')).toMatch(/已经在来源白名单里/)
    expect(allowedSourceAddError(['2001:DB8::1'], ' 2001:db8::1 ')).toMatch(/已经在来源白名单里/)
    expect(allowedSourceAddError([], 'host.example')).toMatch(/不是合法的 IP 或 CIDR/)
    const full = Array.from({ length: 50 }, (_, index) => '10.0.' + index + '.0/24')
    expect(allowedSourceAddError(full, '203.0.113.9')).toMatch(/最多 50 条/)
    expect(allowedSourceAddError(full.slice(0, 49), '203.0.113.9')).toBeNull()
  })

  it('allowedSourcesList：去空白、过滤空串，缺失/异常形状按空列表', () => {
    expect(allowedSourcesList({ allowed_sources: [' 203.0.113.0/24 ', '', '2001:db8::1'] }))
      .toEqual(['203.0.113.0/24', '2001:db8::1'])
    expect(allowedSourcesList({})).toEqual([])
    expect(allowedSourcesList(null)).toEqual([])
    expect(allowedSourcesList(undefined)).toEqual([])
    expect(allowedSourcesList({ allowed_sources: '203.0.113.9' as unknown as string[] })).toEqual([])
  })

  it('allowedSourcesParam：非空换行连接，空列表发 none 哨兵（空串在后端表示不改）', () => {
    expect(allowedSourcesParam(['10.0.0.0/8', '2001:db8::1'])).toBe('10.0.0.0/8\n2001:db8::1')
    expect(allowedSourcesParam([])).toBe('none')
    expect(allowedSourcesParam(['  ', ''])).toBe('none')
  })

  it('allowedSourcesConfirmBody：限制与清空语义，强调不是 fail2ban 信任 IP 与自动回滚', () => {
    const clearing = allowedSourcesConfirmBody([])
    expect(clearing).toContain('移除')
    expect(clearing).toContain('不再按来源地址限制')
    expect(clearing).toContain('fail2ban')

    const text = allowedSourcesConfirmBody(['10.0.0.0/8', '2001:db8::1'])
    expect(text).toContain('只允许以下来源登录 SSH')
    expect(text).toContain('10.0.0.0/8')
    expect(text).toContain('2001:db8::1')
    expect(text).toContain('不是 fail2ban 的信任 IP')
    expect(text).toContain('自动恢复原配置')
  })

  it('列表渲染：当前 CIDR 徽标、数量、保存按钮与完整警告文案', async () => {
    await mountSsh({ 'GET /ssh/status': () => clone(SSH_ALLOWED) })
    const card = allowedSourcesCard()
    expect(within(card).getByText('203.0.113.0/24')).toBeInTheDocument()
    expect(within(card).getByText('2001:db8::1')).toBeInTheDocument()
    expect(card.textContent).toContain('2 个')
    expect(within(card).getByRole('button', { name: '保存白名单' })).toBeInTheDocument()
    expect(within(card).getByRole('button', { name: '移除 203.0.113.0/24' })).toBeInTheDocument()
    expect(within(card).getByText(/不在名单中的来源会被 sshd 拒绝/)).toBeInTheDocument()
    expect(within(card).getByText(/不是 fail2ban 的信任 IP/)).toBeInTheDocument()
    expect(within(card).getByText(/会自动恢复原配置（默认 600 秒）/)).toBeInTheDocument()
    expect(within(card).getByText(/AllowUsers \/ AllowGroups/)).toBeInTheDocument()
    expect(within(card).getByText(/最多 50 条/)).toBeInTheDocument()
  })

  it('没有 allowed_sources 时给空态文案', async () => {
    await mountSsh()
    expect(within(allowedSourcesCard()).getByText(/当前没有来源限制/)).toBeInTheDocument()
  })

  it('添加/移除：非法、重复被拦截，合法条目成为徽标，全程不发剧本请求', async () => {
    const fake = await mountSsh({ 'GET /ssh/status': () => clone(SSH_ALLOWED) })
    const user = userEvent.setup()
    const card = allowedSourcesCard()
    const input = within(card).getByLabelText('添加来源 IP 或 CIDR') as HTMLInputElement

    await user.type(input, 'host.example')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    expect(within(card).getByText('不是合法的 IP 或 CIDR')).toBeInTheDocument()
    expect(input.value).toBe('host.example')

    await user.clear(input)
    await user.type(input, '203.0.113.0/24')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    expect(within(card).getByText('这个地址已经在来源白名单里')).toBeInTheDocument()

    await user.clear(input)
    await user.type(input, '10.0.0.0/8')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    expect(within(card).getByText('10.0.0.0/8')).toBeInTheDocument()
    expect(input.value).toBe('')

    await user.click(within(card).getByRole('button', { name: '移除 203.0.113.0/24' }))
    expect(within(card).queryByText('203.0.113.0/24')).toBeNull()
    expect(card.textContent).toContain('2 个')
    expect(runCalls(fake.calls)).toHaveLength(0)
  })

  it('保存：确认后只按换行提交 allowed_sources，成功后刷新 SSH 状态', async () => {
    const fake = await mountSsh({ 'GET /ssh/status': () => clone(SSH_ALLOWED) })
    const user = userEvent.setup()
    const card = allowedSourcesCard()
    const before = getCalls(fake.calls, '/ssh/status').length

    await user.click(within(card).getByRole('button', { name: '移除 203.0.113.0/24' }))
    await user.type(within(card).getByLabelText('添加来源 IP 或 CIDR'), '198.51.100.0/24')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    await user.click(within(card).getByRole('button', { name: '保存白名单' }))

    const confirm = confirmDialogWith('保存 SSH 来源白名单')
    expect(confirm.textContent).toContain('2001:db8::1')
    expect(confirm.textContent).toContain('198.51.100.0/24')
    expect(confirm.textContent).toContain('不是 fail2ban 的信任 IP')
    expect(confirm.textContent).toContain('自动恢复原配置')
    await user.click(within(confirm).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runCalls(fake.calls, 'ssh_harden')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'ssh_harden').map((call) => call.body)
    expect(bodies[0]).toMatchObject({
      dry_run: true,
      params: { allowed_sources: '2001:db8::1\n198.51.100.0/24' },
    })
    expect(bodies[1]).toMatchObject({
      dry_run: false,
      params: { allowed_sources: '2001:db8::1\n198.51.100.0/24' },
    })
    expect(Object.keys(bodies[0]?.params || {})).toEqual(['allowed_sources'])
    expect(Object.keys(bodies[1]?.params || {})).toEqual(['allowed_sources'])
    expect(env.toast.success).toHaveBeenCalledWith('来源白名单已保存')
    await waitFor(() => expect(getCalls(fake.calls, '/ssh/status').length).toBeGreaterThan(before))
  })

  it('清空列表保存：allowed_sources 发 none 哨兵（不是空串），确认文案说明移除限制', async () => {
    const fake = await mountSsh({ 'GET /ssh/status': () => clone(SSH_ALLOWED) })
    const user = userEvent.setup()
    const card = allowedSourcesCard()
    await user.click(within(card).getByRole('button', { name: '移除 203.0.113.0/24' }))
    await user.click(within(card).getByRole('button', { name: '移除 2001:db8::1' }))
    expect(within(card).getByText(/当前没有来源限制/)).toBeInTheDocument()

    await user.click(within(card).getByRole('button', { name: '保存白名单' }))
    const confirm = confirmDialogWith('保存 SSH 来源白名单')
    expect(confirm.textContent).toContain('移除')
    expect(confirm.textContent).toContain('不再按来源地址限制')
    await user.click(within(confirm).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runCalls(fake.calls, 'ssh_harden')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'ssh_harden').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { allowed_sources: 'none' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { allowed_sources: 'none' } })
    expect(Object.keys(bodies[0]?.params || {})).toEqual(['allowed_sources'])
    expect(Object.keys(bodies[1]?.params || {})).toEqual(['allowed_sources'])
  })

  it('主机自带 AllowUsers 的后端冲突错误显示在卡片里，草稿保留', async () => {
    const conflict = '主机 sshd 配置里已有面板之外的 AllowUsers（deploy），拒绝启用来源白名单'
    const fake = await mountSsh({
      'GET /ssh/status': () => clone(SSH_ALLOWED),
      'POST /playbooks/ssh_harden/run': staged('ssh_harden', {
        dryFail: true,
        step: '检查 SSH 配置',
        error: conflict,
      }),
    })
    const user = userEvent.setup()
    const card = allowedSourcesCard()
    await user.type(within(card).getByLabelText('添加来源 IP 或 CIDR'), '10.0.0.0/8')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    await user.click(within(card).getByRole('button', { name: '保存白名单' }))
    await user.click(within(confirmDialogWith('保存 SSH 来源白名单')).getByRole('button', { name: '保存' }))

    expect(await screen.findByText('保存来源白名单失败')).toBeInTheDocument()
    expect(await screen.findByText('检查 SSH 配置：' + conflict)).toBeInTheDocument()
    expect(env.toast.error).toHaveBeenCalledWith('保存来源白名单失败：检查 SSH 配置：' + conflict)
    expect(runCalls(fake.calls, 'ssh_harden')).toHaveLength(1)
    expect(within(allowedSourcesCard()).getByText('10.0.0.0/8')).toBeInTheDocument()
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
  })

  it('保存需要当前密码：真实执行 400 reauth_required 后带密码重试，预演不带密码', async () => {
    let real = 0
    const fake = await mountSsh({
      'GET /ssh/status': () => clone(SSH_ALLOWED),
      'POST /playbooks/ssh_harden/run': (call) => {
        if (call.body && call.body.dry_run) {
          return { run: runOf('ssh_harden', 'dry_run', true, []) }
        }
        real += 1
        if (real === 1) {
          throw new ApiError({
            kind: 'http',
            status: 400,
            message: '需要当前密码',
            code: 'reauth_required',
          })
        }
        return { run: runOf('ssh_harden', 'ok', false, []) }
      },
    })
    env.reauth.ask.mockResolvedValueOnce('pw-secret-123')
    const user = userEvent.setup()
    const card = allowedSourcesCard()
    await user.click(within(card).getByRole('button', { name: '保存白名单' }))
    await user.click(within(confirmDialogWith('保存 SSH 来源白名单')).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(env.reauth.ask).toHaveBeenCalledTimes(1))
    expect(env.reauth.ask).toHaveBeenCalledWith(expect.objectContaining({ title: '需要当前密码' }))
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_harden')).toHaveLength(3))
    const bodies = runCalls(fake.calls, 'ssh_harden').map((call) => call.body)
    expect(bodies[0]).toMatchObject({
      dry_run: true,
      params: { allowed_sources: '203.0.113.0/24\n2001:db8::1' },
    })
    expect(bodies[0]?.password).toBeUndefined()
    expect(bodies[1]).toMatchObject({
      dry_run: false,
      params: { allowed_sources: '203.0.113.0/24\n2001:db8::1' },
    })
    expect(bodies[1]?.password).toBeUndefined()
    expect(bodies[2]).toMatchObject({
      dry_run: false,
      password: 'pw-secret-123',
      params: { allowed_sources: '203.0.113.0/24\n2001:db8::1' },
    })
    expect(env.toast.success).toHaveBeenCalledWith('来源白名单已保存')
  })
})

/* ============================================================
 * 防爆破
 * ============================================================ */

describe('防爆破', () => {
  it('未安装时给两条安装命令，不提供操作按钮', async () => {
    await mountSsh({ 'GET /fail2ban': () => clone(F2B_MISSING) })
    expect(await screen.findByText('这台机器没有安装 fail2ban')).toBeInTheDocument()
    expect(screen.getByText(/apt install fail2ban/)).toBeInTheDocument()
    expect(screen.getByText(/dnf install epel-release fail2ban/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '启用…' })).toBeNull()
    expect(screen.queryByLabelText('封禁列表')).toBeNull()
  })

  it('两套 jail 的状态、参数与封禁列表', async () => {
    await mountSsh()
    const text = document.body.textContent || ''
    expect(text).toContain('SSH 防爆破')
    expect(text).toContain('WAF 自动封禁')
    expect(text).toContain('zaobot-sshd')
    expect(text).toContain('zaobot-waf')
    expect(text).toContain('5 次')
    expect(text).toContain('10 分钟')
    expect(text).toContain('120 分钟')
    expect(text).toContain('20 次')
    expect(text).toContain('5 分钟')
    expect(text).toContain('60 分钟')
    expect(text).toContain('203.0.113.7')
    expect(text).toContain('203.0.113.9')
    expect(screen.getAllByLabelText('封禁列表')).toHaveLength(2)
  })

  it('健康 jail：运行中、jail 已启用、生效中三个徽标齐全，没有 Alert', async () => {
    const payload = clone(F2B)
    Object.assign(payload.jails.sshd, {
      healthy: true,
      backend: 'systemd',
      effective_journalmatch: '_SYSTEMD_UNIT=ssh.service + _SYSTEMD_UNIT=sshd.service',
      total_failed: 3,
    })
    Object.assign(payload.jails.waf, { healthy: true })
    await mountSsh({ 'GET /fail2ban': () => payload })
    const card = jailCard('SSH 防爆破')
    expect(within(card).getByText('运行中')).toBeInTheDocument()
    expect(within(card).getByText('jail 已启用')).toBeInTheDocument()
    expect(within(card).getByText('生效中')).toBeInTheDocument()
    expect(within(card).queryByRole('alert')).toBeNull()
  })

  it('不健康 jail：未生效徽标与 destructive Alert，重新应用打开调整参数对话框', async () => {
    const detail = 'zaobot-sshd 的 journalmatch 匹配不到任何日志'
    const payload = clone(F2B)
    Object.assign(payload.jails.sshd, {
      healthy: false,
      health_detail: detail,
      effective_journalmatch: '_SYSTEMD_UNIT=sshd.service',
      total_failed: 0,
    })
    Object.assign(payload.jails.waf, { healthy: true })
    const fake = await mountSsh({ 'GET /fail2ban': () => payload })
    const card = jailCard('SSH 防爆破')
    expect(within(card).getByText('未生效')).toBeInTheDocument()
    const alert = within(card).getByRole('alert')
    expect(alert.className).toContain('text-destructive')
    expect(within(alert).getByText('防爆破未生效')).toBeInTheDocument()
    expect(within(alert).getByText(detail)).toBeInTheDocument()
    await userEvent.setup().click(within(alert).getByRole('button', { name: '重新应用' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('调整防爆破参数')
    expect(dialog.textContent).toContain('zaobot-sshd')
    expect(runCalls(fake.calls)).toHaveLength(0)
  })

  it('状态未知：状态未知徽标与 warning Alert，不带动作按钮', async () => {
    const payload = clone(F2B)
    Object.assign(payload.jails.sshd, { healthy: null })
    Object.assign(payload.jails.waf, { healthy: true })
    await mountSsh({ 'GET /fail2ban': () => payload })
    const card = jailCard('SSH 防爆破')
    expect(within(card).getByText('状态未知')).toBeInTheDocument()
    const alert = within(card).getByRole('alert')
    expect(alert.className).toContain('bg-warn-soft')
    expect(within(alert).getByText('无法确认防爆破是否生效')).toBeInTheDocument()
    expect(within(alert).getByText('无法确认防爆破是否生效：读取 fail2ban 运行时状态失败')).toBeInTheDocument()
    expect(within(alert).queryByRole('button')).toBeNull()
  })

  it('日志来源行显示 journal、完整 title 与累计失败千分位', async () => {
    const match = '_SYSTEMD_UNIT=ssh.service + _SYSTEMD_UNIT=sshd.service + _COMM=sshd + _COMM=sshd-session'
    const payload = clone(F2B)
    Object.assign(payload.jails.sshd, {
      healthy: true,
      backend: 'systemd',
      effective_journalmatch: match,
      total_failed: 12345,
    })
    Object.assign(payload.jails.waf, { healthy: true })
    await mountSsh({ 'GET /fail2ban': () => payload })
    const card = jailCard('SSH 防爆破')
    const source = within(card).getByText('读取 systemd journal')
    expect(source).toHaveAttribute('title', match)
    expect(within(card).getByText('12,345')).toBeInTheDocument()
  })

  it('旧响应只有旧字段：不报错，状态未知并提示无法确认', async () => {
    await mountSsh()
    const card = jailCard('SSH 防爆破')
    expect(within(card).getByText('状态未知')).toBeInTheDocument()
    const alert = within(card).getByRole('alert')
    expect(within(alert).getByText('无法确认防爆破是否生效')).toBeInTheDocument()
    expect(within(card).getByText('日志来源未知')).toBeInTheDocument()
    expect(within(card).getByText('—')).toBeInTheDocument()
  })

  it('jail 未启用时启用对话框默认值来自该 jail（sshd 5/10/120）', async () => {
    const payload = clone(F2B)
    payload.jails.sshd.enabled = false
    await mountSsh({ 'GET /fail2ban': () => payload })
    await userEvent.setup().click(screen.getByRole('button', { name: '启用…' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('zaobot-sshd')
    const inputs = Array.from(dialog.querySelectorAll('input[type="number"]')) as HTMLInputElement[]
    expect(inputs.map((input) => input.value)).toEqual(['5', '10', '120'])
    expect(document.activeElement).toBe(inputs[0])
  })

  it('启用参数越界在前端拦截，不发确认', async () => {
    const payload = clone(F2B)
    payload.jails.sshd.enabled = false
    const fake = await mountSsh({ 'GET /fail2ban': () => payload })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用…' }))
    const dialog = screen.getByRole('dialog')
    const inputs = Array.from(dialog.querySelectorAll('input[type="number"]')) as HTMLInputElement[]
    fireEvent.change(inputs[0], { target: { value: '0' } })
    await user.click(within(dialog).getByRole('button', { name: '启用' }))
    expect(within(dialog).getByText('最大失败次数必须在 1–100 之间')).toBeInTheDocument()
    fireEvent.change(inputs[0], { target: { value: '5' } })
    fireEvent.change(inputs[1], { target: { value: '1441' } })
    await user.click(within(dialog).getByRole('button', { name: '启用' }))
    expect(within(dialog).getByText('统计窗口必须在 1–1440 之间')).toBeInTheDocument()
    expect(runCalls(fake.calls)).toHaveLength(0)
  })

  it('启用 sshd jail：确认与 fail2ban_enable 参数', async () => {
    const payload = clone(F2B)
    payload.jails.sshd.enabled = false
    const fake = await mountSsh({ 'GET /fail2ban': () => payload })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用…' }))
    const dialog = screen.getByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '启用' }))
    const confirm = confirmDialogWith('开启防爆破')
    expect(confirm.textContent).toContain('最大失败次数 5 次')
    expect(confirm.textContent).toContain('封禁时长 120 分钟')
    await user.click(within(confirm).getByRole('button', { name: '启用' }))
    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_enable')).toHaveLength(2))
    expect(runCalls(fake.calls, 'fail2ban_enable')[1].body).toMatchObject({
      params: { jail: 'sshd', maxretry: '5', findtime: '10', bantime: '120' },
    })
    expect(env.toast.success).toHaveBeenCalledWith('SSH 防爆破已启用')
  })

  it('调整参数预填当前值，只改一项也提交完整参数', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const cards = screen.getAllByText('SSH 防爆破')[0].closest('[data-slot="card"]') as HTMLElement
    await user.click(within(cards).getByRole('button', { name: '调整参数…' }))
    const dialog = screen.getByRole('dialog')
    const inputs = Array.from(dialog.querySelectorAll('input[type="number"]')) as HTMLInputElement[]
    expect(inputs.map((input) => input.value)).toEqual(['5', '10', '120'])
    fireEvent.change(inputs[1], { target: { value: '20' } })
    await user.click(within(dialog).getByRole('button', { name: '应用' }))
    const confirm = confirmDialogWith('调整为')
    await user.click(within(confirm).getByRole('button', { name: '应用' }))
    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_enable')).toHaveLength(2))
    expect(runCalls(fake.calls, 'fail2ban_enable')[1].body).toMatchObject({
      params: { jail: 'sshd', maxretry: '5', findtime: '20', bantime: '120' },
    })
    expect(env.toast.success).toHaveBeenCalledWith('防爆破参数已更新')
  })

  it('停用走确认，参数只有 jail', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const cards = screen.getAllByText('WAF 自动封禁')[0].closest('[data-slot="card"]') as HTMLElement
    await user.click(within(cards).getByRole('button', { name: '停用' }))
    const confirm = confirmDialogWith('停用 zaobot-waf')
    expect(confirm.textContent).toContain('其他 jail 不受影响')
    expect(confirm.textContent).toContain('WAF 拦截不再自动封禁 IP')
    await user.click(within(confirm).getByRole('button', { name: '停用' }))
    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_disable')).toHaveLength(2))
    expect(runCalls(fake.calls, 'fail2ban_disable')[1].body).toMatchObject({ params: { jail: 'waf' } })
    expect(env.toast.success).toHaveBeenCalledWith('WAF 自动封禁已停用')
  })

  it('解封走 fail2ban_unban，参数带 jail 与 IP', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    await user.click(screen.getAllByRole('button', { name: '解封' })[0])
    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_unban')).toHaveLength(2))
    expect(runCalls(fake.calls, 'fail2ban_unban')[1].body).toMatchObject({
      params: { jail: 'sshd', ip: '203.0.113.7' },
    })
    expect(env.toast.success).toHaveBeenCalledWith('已解封 203.0.113.7')
  })

  it('手动封禁先校验 IP，确认后走 fail2ban_ban', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const input = document.getElementById('f2b-ban-waf') as HTMLInputElement
    fireEvent.change(input, { target: { value: '10.0.0.0/8' } })
    await user.click(within(input.closest('form') as HTMLElement).getByRole('button', { name: '封禁' }))
    expect(await screen.findByText('只接受单个 IP，不接受 CIDR')).toBeInTheDocument()
    expect(runCalls(fake.calls)).toHaveLength(0)
    fireEvent.change(input, { target: { value: '198.51.100.99' } })
    await user.click(within(input.closest('form') as HTMLElement).getByRole('button', { name: '封禁' }))
    const confirm = confirmDialogWith('将把 198.51.100.99 加入 zaobot-waf')
    await user.click(within(confirm).getByRole('button', { name: '封禁' }))
    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_ban')).toHaveLength(2))
    expect(runCalls(fake.calls, 'fail2ban_ban')[1].body).toMatchObject({
      params: { jail: 'waf', ip: '198.51.100.99' },
    })
    expect(env.toast.success).toHaveBeenCalledWith('已封禁 198.51.100.99')
  })

  it('封禁列表为空给空态', async () => {
    const payload = clone(F2B)
    payload.banned.sshd = []
    await mountSsh({ 'GET /fail2ban': () => payload })
    expect(screen.getAllByText('当前没有封禁的 IP')).toHaveLength(1)
  })

  it('15 秒可见轮询只重取封禁列表，隐藏时停、恢复补一次', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage()
    for (let index = 0; index < 120 && getCalls(fake.calls, '/fail2ban').length < 2; index += 1) await flush(1)
    expect(getCalls(fake.calls, '/fail2ban')).toHaveLength(2)
    await flush(15000)
    expect(getCalls(fake.calls, '/fail2ban')).toHaveLength(3)
    await act(async () => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(15000)
    })
    expect(getCalls(fake.calls, '/fail2ban')).toHaveLength(3)
    await act(async () => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(getCalls(fake.calls, '/fail2ban')).toHaveLength(4)
  })

  it('轮询更新封禁列表，但状态卡上的参数不跟着变', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    let calls = 0
    const fake = setup({
      'GET /fail2ban': () => {
        calls += 1
        const payload = clone(F2B)
        if (calls > 2) {
          payload.jails.sshd.maxretry = 9
          payload.banned.sshd = ['192.0.2.44']
        }
        return payload
      },
    })
    fake.renderPage()
    for (let index = 0; index < 120; index += 1) {
      await flush(1)
      if (getCalls(fake.calls, '/fail2ban').length >= 2 && screen.queryByText('5 次')) break
    }
    expect(screen.getByText('5 次')).toBeInTheDocument()
    await flush(15000)
    for (let index = 0; index < 120 && !screen.queryByText('192.0.2.44'); index += 1) await flush(1)
    expect(screen.getByText('192.0.2.44')).toBeInTheDocument()
    expect(screen.getByText('5 次')).toBeInTheDocument()
    expect(screen.queryByText('9 次')).toBeNull()
  })

  it('/fail2ban 读取失败显示 Banner，重试恢复', async () => {
    let attempts = 0
    await mountSsh({
      'GET /fail2ban': () => {
        attempts += 1
        if (attempts <= 2) {
          throw new ApiError({ kind: 'http', status: 503, message: 'fail2ban-client 不可用', hint: '未安装或不在 PATH' })
        }
        return clone(F2B)
      },
    })
    expect(await screen.findByText('读取防爆破状态失败')).toBeInTheDocument()
    expect(screen.getByText('fail2ban-client 不可用（未安装或不在 PATH）')).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('zaobot-sshd')).toBeInTheDocument()
  })

  it('解封失败：toast、错误 Banner，列表保留', async () => {
    const fake = await mountSsh({
      'POST /playbooks/fail2ban_unban/run': staged('fail2ban_unban', {
        runFail: true,
        step: '解封 IP',
        error: 'no such jail',
      }),
    })
    await userEvent.setup().click(screen.getAllByRole('button', { name: '解封' })[0])
    await waitFor(() => expect(env.toast.error).toHaveBeenCalled())
    expect(await screen.findByText('解封 IP：no such jail')).toBeInTheDocument()
    /* 会话卡也会显示同一个来源 IP，这里限定在封禁列表里断言「列表保留」。 */
    expect(within(screen.getAllByLabelText('封禁列表')[0]).getByText('203.0.113.7')).toBeInTheDocument()
    expect(runCalls(fake.calls, 'fail2ban_unban')).toHaveLength(2)
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
  })
})

/* ============================================================
 * fail2ban 信任 IP
 * ============================================================ */

describe('fail2ban 信任 IP', () => {
  function f2bWithTrusted(ips: string[] = ['203.0.113.50', '10.0.0.0/8']) {
    return { ...clone(F2B), trusted_ips: ips }
  }

  it('trustedIpError：IPv4 / IPv6 / CIDR 放行，空值、多值与越界前缀被挡住', () => {
    for (const value of [
      '203.0.113.9', '10.0.0.0/8', '0.0.0.0/0',
      '2001:db8::1', '2001:db8::/32', '::1', '::/0',
    ]) {
      expect(trustedIpError(value)).toBeNull()
    }
    expect(trustedIpError('')).toMatch(/请输入/)
    expect(trustedIpError('   ')).toMatch(/请输入/)
    expect(trustedIpError('host.example')).toMatch(/不是合法的 IP 或 CIDR/)
    expect(trustedIpError('999.1.1.1')).toMatch(/IPv4/)
    expect(trustedIpError('10.0.0.0/33')).toMatch(/0–32/)
    expect(trustedIpError('2001:db8::/129')).toMatch(/0–128/)
    expect(trustedIpError('10.0.0.0/8, 192.168.1.0/24')).toMatch(/一次只能/)
    expect(trustedIpError('10.0.0.0/abc')).toMatch(/整数/)
    expect(trustedIpError('10.0.0.0/8/24')).toMatch(/只能有一个/)
    expect(trustedIpList({ trusted_ips: [' 203.0.113.9 ', '', '10.0.0.0/8'] }))
      .toEqual(['203.0.113.9', '10.0.0.0/8'])
    expect(trustedIpList({})).toEqual([])
    expect(trustedIpList(null)).toEqual([])
    expect(trustedConfirmBody([])).toContain('清空')
    expect(trustedConfirmBody(['10.0.0.0/8'])).toContain('10.0.0.0/8')
    expect(trustedConfirmBody(['10.0.0.0/8'])).toContain('不是 SSH 访问白名单')
  })

  it('列表渲染：徽标、数量、保存按钮与「只豁免 fail2ban、不授权访问」说明', async () => {
    await mountSsh({ 'GET /fail2ban': () => f2bWithTrusted() })
    const card = trustedCard()
    expect(within(card).getByText('203.0.113.50')).toBeInTheDocument()
    expect(within(card).getByText('10.0.0.0/8')).toBeInTheDocument()
    expect(card.textContent).toContain('2 个')
    expect(within(card).getByRole('button', { name: '保存信任 IP' })).toBeInTheDocument()
    expect(within(card).getByRole('button', { name: '移除 203.0.113.50' })).toBeInTheDocument()
    expect(within(card).getByText(/只会豁免 fail2ban 封禁/)).toBeInTheDocument()
    expect(within(card).getByText(/不是 SSH 访问白名单/)).toBeInTheDocument()
    expect(within(card).getByText(/不授予任何访问权限/)).toBeInTheDocument()
    expect(within(card).getByText(/不合并主机上的其他 ignoreip/)).toBeInTheDocument()
  })

  it('空列表给空态；未安装 fail2ban 时不显示该卡片', async () => {
    await mountSsh({ 'GET /fail2ban': () => f2bWithTrusted([]) })
    expect(within(trustedCard()).getByText(/当前没有信任 IP/)).toBeInTheDocument()
  })

  it('未安装 fail2ban 时不显示信任 IP 卡片', async () => {
    await mountSsh({ 'GET /fail2ban': () => clone(F2B_MISSING) })
    expect(screen.queryByText('信任 IP')).toBeNull()
  })

  it('添加/移除：非法、多值、重复被拦截，合法条目成为徽标，不发剧本请求', async () => {
    const fake = await mountSsh({ 'GET /fail2ban': () => f2bWithTrusted(['203.0.113.50']) })
    const user = userEvent.setup()
    const card = trustedCard()
    const input = within(card).getByLabelText('添加 IP 或 CIDR') as HTMLInputElement

    await user.type(input, 'host.example')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    expect(within(card).getByText('不是合法的 IP 或 CIDR')).toBeInTheDocument()
    expect(input.value).toBe('host.example')

    await user.clear(input)
    await user.type(input, '10.0.0.0/8, 192.168.1.0/24')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    expect(within(card).getByText('一次只能添加一个 IP 或 CIDR')).toBeInTheDocument()

    await user.clear(input)
    await user.type(input, '10.0.0.0/8')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    expect(within(card).getByText('10.0.0.0/8')).toBeInTheDocument()
    expect(input.value).toBe('')

    await user.type(input, '10.0.0.0/8')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    expect(within(card).getByText('这个地址已经在信任列表里')).toBeInTheDocument()

    await user.click(within(card).getByRole('button', { name: '移除 203.0.113.50' }))
    expect(within(card).queryByText('203.0.113.50')).toBeNull()
    expect(runCalls(fake.calls)).toHaveLength(0)
  })

  it('保存：确认后整份按换行分隔提交，成功后刷新两个 fail2ban 查询', async () => {
    const fake = await mountSsh({ 'GET /fail2ban': () => f2bWithTrusted(['203.0.113.50', '10.0.0.0/8']) })
    const user = userEvent.setup()
    const card = trustedCard()
    const before = getCalls(fake.calls, '/fail2ban').length

    await user.click(within(card).getByRole('button', { name: '移除 10.0.0.0/8' }))
    await user.type(within(card).getByLabelText('添加 IP 或 CIDR'), '2001:db8::1')
    await user.click(within(card).getByRole('button', { name: '添加' }))
    await user.click(within(card).getByRole('button', { name: '保存信任 IP' }))

    const confirm = confirmDialogWith('保存 fail2ban 信任 IP')
    expect(confirm.textContent).toContain('2001:db8::1')
    expect(confirm.textContent).toContain('不是 SSH 访问白名单')
    await user.click(within(confirm).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_trusted')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'fail2ban_trusted').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { ips: '203.0.113.50\n2001:db8::1' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { ips: '203.0.113.50\n2001:db8::1' } })
    expect(env.toast.success).toHaveBeenCalledWith('信任 IP 已保存')
    await waitFor(() => expect(getCalls(fake.calls, '/fail2ban').length).toBeGreaterThanOrEqual(before + 2))
  })

  it('清空列表保存：ips 传空字符串，确认文案明确说明会清空', async () => {
    const fake = await mountSsh({ 'GET /fail2ban': () => f2bWithTrusted(['203.0.113.50']) })
    const user = userEvent.setup()
    const card = trustedCard()
    await user.click(within(card).getByRole('button', { name: '移除 203.0.113.50' }))
    expect(within(card).getByText(/当前没有信任 IP/)).toBeInTheDocument()

    await user.click(within(card).getByRole('button', { name: '保存信任 IP' }))
    const confirm = confirmDialogWith('保存 fail2ban 信任 IP')
    expect(confirm.textContent).toContain('清空')
    await user.click(within(confirm).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_trusted')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'fail2ban_trusted').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { ips: '' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { ips: '' } })
  })

  it('保存需要当前密码：真实执行 400 reauth_required 后弹密码框，带密码重试；预演不带密码', async () => {
    let real = 0
    const fake = await mountSsh({
      'GET /fail2ban': () => f2bWithTrusted(['203.0.113.50']),
      'POST /playbooks/fail2ban_trusted/run': (call) => {
        if (call.body && call.body.dry_run) {
          return { run: runOf('fail2ban_trusted', 'dry_run', true, []) }
        }
        real += 1
        if (real === 1) {
          throw new ApiError({
            kind: 'http',
            status: 400,
            message: '需要当前密码',
            code: 'reauth_required',
          })
        }
        return { run: runOf('fail2ban_trusted', 'ok', false, []) }
      },
    })
    env.reauth.ask.mockResolvedValueOnce('pw-secret-123')
    const user = userEvent.setup()
    const card = trustedCard()
    await user.click(within(card).getByRole('button', { name: '保存信任 IP' }))
    await user.click(within(confirmDialogWith('保存 fail2ban 信任 IP')).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(env.reauth.ask).toHaveBeenCalledTimes(1))
    expect(env.reauth.ask).toHaveBeenCalledWith(expect.objectContaining({ title: '需要当前密码' }))
    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_trusted')).toHaveLength(3))
    const bodies = runCalls(fake.calls, 'fail2ban_trusted').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { ips: '203.0.113.50' } })
    expect(bodies[0]?.password).toBeUndefined()
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { ips: '203.0.113.50' } })
    expect(bodies[1]?.password).toBeUndefined()
    expect(bodies[2]).toMatchObject({
      dry_run: false,
      password: 'pw-secret-123',
      params: { ips: '203.0.113.50' },
    })
    expect(env.toast.success).toHaveBeenCalledWith('信任 IP 已保存')
  })

  it('密码框取消：不发真实执行，错误 Banner 说明已取消', async () => {
    let real = 0
    await mountSsh({
      'GET /fail2ban': () => f2bWithTrusted(['203.0.113.50']),
      'POST /playbooks/fail2ban_trusted/run': (call) => {
        if (call.body && call.body.dry_run) {
          return { run: runOf('fail2ban_trusted', 'dry_run', true, []) }
        }
        real += 1
        throw new ApiError({
          kind: 'http',
          status: 400,
          message: '需要当前密码',
          code: 'reauth_required',
        })
      },
    })
    env.reauth.ask.mockResolvedValueOnce(null)
    const user = userEvent.setup()
    const card = trustedCard()
    await user.click(within(card).getByRole('button', { name: '保存信任 IP' }))
    await user.click(within(confirmDialogWith('保存 fail2ban 信任 IP')).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(env.reauth.ask).toHaveBeenCalledTimes(1))
    expect(await screen.findByText('保存信任 IP 失败')).toBeInTheDocument()
    expect(screen.getByText(/已取消：需要当前密码/)).toBeInTheDocument()
    expect(real).toBe(1)
    expect(env.toast.success).not.toHaveBeenCalled()
    expect(within(trustedCard()).getByText('203.0.113.50')).toBeInTheDocument()
  })
})

/* ============================================================
 * 登录会话（只读）
 * ============================================================ */

describe('SSH 登录会话', () => {
  async function sessionRows() {
    const list = await screen.findByLabelText('SSH 登录会话')
    return within(list).getAllByRole('listitem')
  }

  it('sshSessionBanned：host 命中/不命中/空 host/空列表', () => {
    expect(sshSessionBanned({ host: '203.0.113.7' }, ['203.0.113.7', '198.51.100.23'])).toBe(true)
    expect(sshSessionBanned({ host: '192.0.2.5' }, ['203.0.113.7'])).toBe(false)
    expect(sshSessionBanned({ host: null }, ['203.0.113.7'])).toBe(false)
    expect(sshSessionBanned({ host: '' }, ['203.0.113.7'])).toBe(false)
    expect(sshSessionBanned({ host: '203.0.113.7' }, [])).toBe(false)
    expect(sshSessionBanned(null, ['203.0.113.7'])).toBe(false)
  })

  it('轮询间隔为 15 秒', () => {
    expect(SSH_SESSIONS_POLL_MS).toBe(15000)
  })

  it('列出会话的用户/终端/来源/登录/空闲/PID，host 为空显示「本地」', async () => {
    await mountSsh()
    const rows = await sessionRows()
    expect(rows).toHaveLength(4)
    expect(rows[0].textContent).toContain('root')
    expect(rows[0].textContent).toContain('pts/0')
    expect(rows[0].textContent).toContain('192.168.5.10')
    expect(rows[0].textContent).toContain('2026-12-04 23:12')
    expect(rows[0].textContent).toContain('.')
    expect(rows[0].textContent).toContain('1234')
    expect(rows[1].textContent).toContain('admin')
    expect(rows[1].textContent).toContain('host.example')
    expect(rows[2].textContent).toContain('本地')
    expect(rows[2].textContent).toContain('tty1')
    expect(rows[3].textContent).toContain('ops')
    expect(rows[3].textContent).toContain('198.51.100.42')
    expect(rows[3].textContent).toContain('5555')
  })

  it('只有命中 zaobot-sshd 封禁列表的来源打「已封禁」', async () => {
    const payload = clone(F2B)
    payload.banned.sshd = ['192.168.5.10', '198.51.100.23']
    await mountSsh({ 'GET /fail2ban': () => payload })
    const rows = await sessionRows()
    expect(within(rows[0]).getByText('已封禁')).toBeInTheDocument()
    expect(rows[1].textContent).not.toContain('已封禁')
    expect(rows[2].textContent).not.toContain('已封禁')
    expect(screen.getAllByText('已封禁')).toHaveLength(1)
  })

  it('sshSessionBannable：公网未封禁才可封禁，私网/非法来源一律 false', () => {
    expect(sshSessionBannable({ host: '198.51.100.42' }, ['203.0.113.7'])).toBe(true)
    expect(sshSessionBannable({ host: ' 198.51.100.42 ' }, [])).toBe(true)
    expect(sshSessionBannable({ host: '198.51.100.42' }, ['198.51.100.42'])).toBe(false)
    expect(sshSessionBannable({ host: '192.168.5.10' }, [])).toBe(false)
    expect(sshSessionBannable({ host: '127.0.0.1' }, [])).toBe(false)
    expect(sshSessionBannable({ host: '::1' }, [])).toBe(false)
    expect(sshSessionBannable({ host: 'host.example' }, [])).toBe(false)
    expect(sshSessionBannable({ host: '10.0.0.0/8' }, [])).toBe(false)
    expect(sshSessionBannable({ host: null }, [])).toBe(false)
    expect(sshSessionBannable({ host: '   ' }, [])).toBe(false)
    expect(sshSessionBannable(null, [])).toBe(false)
    expect(sshSessionBannable(undefined, [])).toBe(false)
  })

  it('只有公网合法 IP 且未封禁的会话行有「封禁来源」按钮', async () => {
    await mountSsh()
    const rows = await sessionRows()
    expect(within(rows[0]).queryByRole('button', { name: '封禁来源' })).toBeNull()
    expect(within(rows[1]).queryByRole('button', { name: '封禁来源' })).toBeNull()
    expect(within(rows[2]).queryByRole('button', { name: '封禁来源' })).toBeNull()
    expect(within(rows[3]).getByRole('button', { name: '封禁来源' })).toBeInTheDocument()
  })

  it('私网会话行显示「私网」徽标、不出按钮；公网行没有徽标', async () => {
    await mountSsh()
    const rows = await sessionRows()
    expect(within(rows[0]).getByText('私网'))
      .toHaveAttribute('title', '私网/回环 IP 默认在 fail2ban ignoreip 中，不会一键封禁')
    expect(within(rows[0]).queryByRole('button', { name: '封禁来源' })).toBeNull()
    expect(within(rows[3]).queryByText('私网')).toBeNull()
    expect(within(rows[3]).getByRole('button', { name: '封禁来源' })).toBeInTheDocument()
  })

  it('已封禁来源的会话显示「已封禁」徽标，不出按钮；私网徽标让位', async () => {
    const payload = clone(F2B)
    payload.banned.sshd = ['192.168.5.10']
    await mountSsh({ 'GET /fail2ban': () => payload })
    const rows = await sessionRows()
    expect(within(rows[0]).getByText('已封禁')).toBeInTheDocument()
    expect(within(rows[0]).queryByText('私网')).toBeNull()
    expect(within(rows[0]).queryByRole('button', { name: '封禁来源' })).toBeNull()
    expect(within(rows[1]).queryByRole('button', { name: '封禁来源' })).toBeNull()
  })

  it('封禁会话来源：确认文案含 IP 与 zaobot-sshd，确认后走 fail2ban_ban', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const rows = await sessionRows()
    await user.click(within(rows[3]).getByRole('button', { name: '封禁来源' }))
    const confirm = confirmDialogWith('封禁 198.51.100.42')
    expect(confirm.textContent).toContain('198.51.100.42')
    expect(confirm.textContent).toContain('zaobot-sshd')
    expect(confirm.textContent).toContain(f2bBanConfirmBody('sshd', '198.51.100.42'))
    await user.click(within(confirm).getByRole('button', { name: '封禁' }))
    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_ban')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'fail2ban_ban').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { jail: 'sshd', ip: '198.51.100.42' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { jail: 'sshd', ip: '198.51.100.42' } })
    expect(env.toast.success).toHaveBeenCalledWith('已封禁 198.51.100.42')
  })

  it('取消封禁会话来源后不发请求', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const rows = await sessionRows()
    await user.click(within(rows[3]).getByRole('button', { name: '封禁来源' }))
    const confirm = confirmDialogWith('封禁 198.51.100.42')
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryAllByRole('dialog')).toHaveLength(0))
    expect(runCalls(fake.calls, 'fail2ban_ban')).toHaveLength(0)
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('封禁会话来源失败：toast.error、错误 Alert，会话列表保留', async () => {
    const fake = await mountSsh({
      'POST /playbooks/fail2ban_ban/run': staged('fail2ban_ban', {
        runFail: true,
        step: '封禁 IP',
        error: 'no such jail',
      }),
    })
    const user = userEvent.setup()
    const rows = await sessionRows()
    await user.click(within(rows[3]).getByRole('button', { name: '封禁来源' }))
    await user.click(within(confirmDialogWith('封禁 198.51.100.42')).getByRole('button', { name: '封禁' }))
    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith('封禁失败：封禁 IP：no such jail'))
    expect(await screen.findByText('封禁失败')).toBeInTheDocument()
    expect(await screen.findByText('封禁 IP：no such jail')).toBeInTheDocument()
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    expect(within(screen.getByLabelText('SSH 登录会话')).getAllByRole('listitem', { hidden: true })).toHaveLength(4)
    expect(runCalls(fake.calls, 'fail2ban_ban')).toHaveLength(2)
  })

  it('available=false 时显示 note，不渲染会话列表', async () => {
    await mountSsh({
      'GET /ssh/sessions': () => ({ available: false, note: 'who 命令不存在', sessions: [] }),
    })
    expect(await screen.findByText('who 命令不存在')).toBeInTheDocument()
    expect(screen.queryByLabelText('SSH 登录会话')).toBeNull()
    expect(screen.queryByText('没有检测到登录会话。')).toBeNull()
  })

  it('没有会话时给空态', async () => {
    await mountSsh({
      'GET /ssh/sessions': () => ({ available: true, note: null, sessions: [] }),
    })
    expect(await screen.findByText('没有检测到登录会话。')).toBeInTheDocument()
    expect(screen.queryByLabelText('SSH 登录会话')).toBeNull()
  })

  it('刷新按钮再次请求 /ssh/sessions', async () => {
    const fake = await mountSsh()
    await sessionRows()
    const before = getCalls(fake.calls, '/ssh/sessions').length
    const refresh = screen.getByRole('button', { name: '刷新登录会话' })
    await waitFor(() => expect(refresh).toBeEnabled())
    await userEvent.setup().click(refresh)
    await waitFor(() => expect(getCalls(fake.calls, '/ssh/sessions').length).toBe(before + 1))
  })
})

/* ============================================================
 * 终止会话（C34-02）
 * ============================================================ */

describe('SSH 终止会话', () => {
  async function sessionRows() {
    const list = await screen.findByLabelText('SSH 登录会话')
    return within(list).getAllByRole('listitem')
  }

  it('只有 tty 非空的会话行出现「踢出」', async () => {
    const payload = clone(SESSIONS) as {
      available: boolean
      note: null
      sessions: Array<Record<string, unknown>>
    }
    payload.sessions[1].tty = null
    payload.sessions[2].tty = '   '
    await mountSsh({ 'GET /ssh/sessions': () => payload })
    const rows = await sessionRows()
    expect(within(rows[0]).getByRole('button', { name: '踢出' })).toBeInTheDocument()
    expect(within(rows[1]).queryByRole('button', { name: '踢出' })).toBeNull()
    expect(within(rows[2]).queryByRole('button', { name: '踢出' })).toBeNull()
    expect(within(rows[3]).getByRole('button', { name: '踢出' })).toBeInTheDocument()
  })

  it('确认框写明用户/终端/来源与不会封禁，取消不发请求', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const rows = await sessionRows()
    await user.click(within(rows[0]).getByRole('button', { name: '踢出' }))
    const confirm = confirmDialogWith('终止会话 pts/0')
    expect(confirm.textContent).toContain('用户 root')
    expect(confirm.textContent).toContain('终端 pts/0')
    expect(confirm.textContent).toContain('来源：192.168.5.10')
    expect(confirm.textContent).toContain('该会话中的进程会立即结束')
    expect(confirm.textContent).toContain('如果你正通过这个会话操作面板，连接会断开')
    expect(confirm.textContent).toContain('不会封禁来源 IP')
    expect(confirm.textContent).toContain('封禁是另一个按钮')
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryAllByRole('dialog')).toHaveLength(0))
    expect(runCalls(fake.calls, 'ssh_session_terminate')).toHaveLength(0)
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('确认后 dry→run 只带 tty，成功 toast 并刷新 ssh 查询', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const rows = await sessionRows()
    const before = getCalls(fake.calls, '/ssh/sessions').length
    await user.click(within(rows[0]).getByRole('button', { name: '踢出' }))
    await user.click(within(confirmDialogWith('终止会话 pts/0')).getByRole('button', { name: '终止会话' }))
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_session_terminate')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'ssh_session_terminate').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ params: { tty: 'pts/0' }, dry_run: true })
    expect(bodies[1]).toMatchObject({ params: { tty: 'pts/0' }, dry_run: false })
    expect(Object.keys(bodies[0]?.params || {})).toEqual(['tty'])
    expect(env.toast.success).toHaveBeenCalledWith('已终止会话 pts/0')
    await waitFor(() => expect(getCalls(fake.calls, '/ssh/sessions').length).toBeGreaterThan(before))
  })

  it('执行失败显示错误 Alert 与运行报告，按钮恢复可用', async () => {
    const fake = await mountSsh({
      'POST /playbooks/ssh_session_terminate/run': staged('ssh_session_terminate', {
        runFail: true,
        step: '终止会话',
        error: 'pkill：Operation not permitted',
      }),
    })
    const user = userEvent.setup()
    const rows = await sessionRows()
    await user.click(within(rows[0]).getByRole('button', { name: '踢出' }))
    await user.click(within(confirmDialogWith('终止会话 pts/0')).getByRole('button', { name: '终止会话' }))
    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith(
      '终止会话失败：终止会话：pkill：Operation not permitted',
    ))
    const alert = (await screen.findByText('终止会话失败')).closest('[role="alert"]') as HTMLElement
    expect(within(alert).getByText('终止会话：pkill：Operation not permitted')).toBeInTheDocument()
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    await waitFor(() => {
      const current = within(screen.getByLabelText('SSH 登录会话'))
        .getAllByRole('listitem', { hidden: true })
      expect(within(current[0]).getByRole('button', { name: '踢出', hidden: true })).toBeEnabled()
    })
    expect(screen.queryByText('终止中…')).toBeNull()
    expect(runCalls(fake.calls, 'ssh_session_terminate')).toHaveLength(2)
  })

  it('忙碌时禁用所有会话按钮，点击其他行不产生第二次请求', async () => {
    let release!: () => void
    const gate = new Promise<void>((resolve) => { release = resolve })
    const fake = await mountSsh({
      'POST /playbooks/ssh_session_terminate/run': async (call) => {
        await gate
        return staged('ssh_session_terminate')(call)
      },
    })
    const user = userEvent.setup()
    await user.click(within((await sessionRows())[0]).getByRole('button', { name: '踢出' }))
    await user.click(within(confirmDialogWith('终止会话 pts/0')).getByRole('button', { name: '终止会话' }))
    await waitFor(() => expect(runCalls(fake.calls, 'ssh_session_terminate')).toHaveLength(1))

    const list = screen.getByLabelText('SSH 登录会话')
    await waitFor(() => expect(within(list).getByRole('button', { name: '终止中…' })).toBeDisabled())
    for (const button of within(list).getAllByRole('button')) expect(button).toBeDisabled()
    const otherRows = within(list).getAllByRole('listitem')
    await user.click(within(otherRows[3]).getByRole('button', { name: '踢出' }))
    expect(runCalls(fake.calls, 'ssh_session_terminate')).toHaveLength(1)

    release()
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已终止会话 pts/0'))
    await waitFor(() => expect(within(screen.getByLabelText('SSH 登录会话')).queryByText('终止中…')).toBeNull())
  })

  it('会话行 flex-wrap，踢出按钮为 danger/sm，与封禁来源同处行内', async () => {
    await mountSsh()
    const rows = await sessionRows()
    expect(rows[3].className).toContain('flex-wrap')
    const kick = within(rows[3]).getByRole('button', { name: '踢出' })
    const ban = within(rows[3]).getByRole('button', { name: '封禁来源' })
    expect(kick.parentElement).toBe(rows[3])
    expect(ban.parentElement).toBe(rows[3])
    expect(kick).toHaveAttribute('data-variant', 'danger')
    expect(kick).toHaveAttribute('data-size', 'sm')
  })
})

/* ============================================================
 * 最近登录事件（只读）
 * ============================================================ */

describe('SSH 最近登录事件', () => {
  async function loginRows() {
    const list = await screen.findByLabelText('SSH 登录事件')
    return within(list).getAllByRole('listitem')
  }

  it('kind 归类只认 success/failed，其它按 unknown；轮询间隔 30 秒', () => {
    expect(sshLoginKind({ kind: 'success' })).toBe('success')
    expect(sshLoginKind({ kind: 'failed' })).toBe('failed')
    expect(sshLoginKind({ kind: 'maybe' })).toBe('unknown')
    expect(sshLoginKind({})).toBe('unknown')
    expect(sshLoginKind(null)).toBe('unknown')
    expect(sshLoginKind(undefined)).toBe('unknown')
    expect(SSH_LOGINS_POLL_MS).toBe(30000)
  })

  it('sshLoginBannable：失败且公网来源非空、未在封禁列表才可封禁', () => {
    expect(sshLoginBannable({ kind: 'failed', ip: '203.0.113.66' }, [])).toBe(true)
    expect(sshLoginBannable({ kind: 'failed', ip: ' 203.0.113.66 ' }, ['198.51.100.23'])).toBe(true)
    expect(sshLoginBannable({ kind: 'failed', ip: '2001:db8::7' }, [])).toBe(true)
    expect(sshLoginBannable({ kind: 'failed', ip: '203.0.113.7' }, ['203.0.113.7'])).toBe(false)
    expect(sshLoginBannable({ kind: 'failed', ip: ' 203.0.113.7 ' }, ['203.0.113.7'])).toBe(false)
    expect(sshLoginBannable({ kind: 'failed', ip: '192.168.5.20' }, [])).toBe(false)
    expect(sshLoginBannable({ kind: 'failed', ip: '127.0.0.1' }, [])).toBe(false)
    expect(sshLoginBannable({ kind: 'failed', ip: '::1' }, [])).toBe(false)
    expect(sshLoginBannable({ kind: 'success', ip: '203.0.113.66' }, [])).toBe(false)
    expect(sshLoginBannable({ kind: 'maybe', ip: '203.0.113.66' }, [])).toBe(false)
    expect(sshLoginBannable({ kind: 'failed', ip: '   ' }, [])).toBe(false)
    expect(sshLoginBannable({ kind: 'failed' }, [])).toBe(false)
    expect(sshLoginBannable(null, [])).toBe(false)
  })

  it('列出最近登录：时间、成功/失败徽标、用户、来源与端口、方法', async () => {
    await mountSsh()
    const rows = await loginRows()
    expect(rows).toHaveLength(4)

    expect(rows[0].textContent).toContain('2026-12-05 02:07:45')
    expect(within(rows[0]).getByText('成功')).toBeInTheDocument()
    expect(rows[0].textContent).toContain('root')
    expect(rows[0].textContent).toContain('192.168.5.10:52344')
    expect(rows[0].textContent).toContain('publickey')

    expect(within(rows[1]).getByText('失败')).toBeInTheDocument()
    expect(rows[1].textContent).toContain('admin')
    expect(rows[1].textContent).toContain('203.0.113.66:40122')
    expect(rows[1].textContent).toContain('password')

    expect(within(rows[2]).getByText('失败')).toBeInTheDocument()
    expect(rows[2].textContent).toContain('deploy')
    expect(rows[2].textContent).toContain('[2001:db8::7]:2222')
    expect(within(rows[2]).getAllByText('—')).toHaveLength(1)

    expect(within(rows[3]).getByText('失败')).toBeInTheDocument()
    expect(rows[3].textContent).toContain('ops')
    expect(rows[3].textContent).toContain('192.168.5.20:51022')
    expect(rows[3].textContent).toContain('password')
  })

  it('available=false 时显示 note，不渲染事件列表', async () => {
    await mountSsh({
      'GET /ssh/logins': () => ({ available: false, note: 'journalctl 不可用', events: [] }),
    })
    expect(await screen.findByText('journalctl 不可用')).toBeInTheDocument()
    expect(screen.queryByLabelText('SSH 登录事件')).toBeNull()
    expect(screen.queryByText('没有读取到 SSH 登录事件。')).toBeNull()
  })

  it('没有登录事件时给空态', async () => {
    await mountSsh({
      'GET /ssh/logins': () => ({ available: true, note: null, events: [] }),
    })
    expect(await screen.findByText('没有读取到 SSH 登录事件。')).toBeInTheDocument()
    expect(screen.queryByLabelText('SSH 登录事件')).toBeNull()
  })

  it('刷新按钮再次请求 /ssh/logins', async () => {
    const fake = await mountSsh()
    await loginRows()
    const before = getCalls(fake.calls, '/ssh/logins').length
    const refresh = screen.getByRole('button', { name: '刷新登录事件' })
    await waitFor(() => expect(refresh).toBeEnabled())
    await userEvent.setup().click(refresh)
    await waitFor(() => expect(getCalls(fake.calls, '/ssh/logins').length).toBe(before + 1))
  })

  it('失败事件行有「封禁来源」按钮，成功行与私网行没有', async () => {
    await mountSsh()
    const rows = await loginRows()
    expect(within(rows[0]).queryByRole('button', { name: '封禁来源' })).toBeNull()
    expect(within(rows[1]).getByRole('button', { name: '封禁来源' })).toBeInTheDocument()
    expect(within(rows[2]).getByRole('button', { name: '封禁来源' })).toBeInTheDocument()
    expect(within(rows[3]).queryByRole('button', { name: '封禁来源' })).toBeNull()
    /* 会话卡里公网来源也会出按钮，这里限定在登录事件列表内计数。 */
    expect(within(screen.getByLabelText('SSH 登录事件')).getAllByRole('button', { name: '封禁来源' })).toHaveLength(2)
  })

  it('私网失败登录显示「私网」徽标、不出按钮；公网失败行没有徽标', async () => {
    await mountSsh()
    const rows = await loginRows()
    expect(within(rows[0]).queryByText('私网')).toBeNull()
    expect(within(rows[1]).queryByText('私网')).toBeNull()
    expect(within(rows[1]).getByRole('button', { name: '封禁来源' })).toBeInTheDocument()
    expect(within(rows[3]).getByText('私网'))
      .toHaveAttribute('title', '私网/回环 IP 默认在 fail2ban ignoreip 中，不会一键封禁')
    expect(within(rows[3]).queryByRole('button', { name: '封禁来源' })).toBeNull()
  })

  it('已封禁 IP 的失败行显示「已封禁」徽标、不渲染按钮', async () => {
    const payload = clone(LOGINS)
    payload.events[1].ip = '203.0.113.7'
    await mountSsh({ 'GET /ssh/logins': () => payload })
    const rows = await loginRows()
    expect(within(rows[1]).getByText('已封禁')).toBeInTheDocument()
    expect(within(rows[1]).queryByRole('button', { name: '封禁来源' })).toBeNull()
    expect(within(rows[2]).getByRole('button', { name: '封禁来源' })).toBeInTheDocument()
  })

  it('封禁来源：确认文案含 IP 与 zaobot-sshd，确认后走 fail2ban_ban', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const rows = await loginRows()
    await user.click(within(rows[1]).getByRole('button', { name: '封禁来源' }))
    const confirm = confirmDialogWith('封禁 203.0.113.66')
    expect(confirm.textContent).toContain(f2bBanConfirmBody('sshd', '203.0.113.66'))
    expect(confirm.textContent).toContain('zaobot-sshd')
    await user.click(within(confirm).getByRole('button', { name: '封禁' }))
    await waitFor(() => expect(runCalls(fake.calls, 'fail2ban_ban')).toHaveLength(2))
    const bodies = runCalls(fake.calls, 'fail2ban_ban').map((call) => call.body)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { jail: 'sshd', ip: '203.0.113.66' } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { jail: 'sshd', ip: '203.0.113.66' } })
    expect(env.toast.success).toHaveBeenCalledWith('已封禁 203.0.113.66')
  })

  it('取消封禁确认后不发请求', async () => {
    const fake = await mountSsh()
    const user = userEvent.setup()
    const rows = await loginRows()
    await user.click(within(rows[1]).getByRole('button', { name: '封禁来源' }))
    const confirm = confirmDialogWith('封禁 203.0.113.66')
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryAllByRole('dialog')).toHaveLength(0))
    expect(runCalls(fake.calls, 'fail2ban_ban')).toHaveLength(0)
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('封禁失败：toast.error、错误 Alert，登录列表保留', async () => {
    const fake = await mountSsh({
      'POST /playbooks/fail2ban_ban/run': staged('fail2ban_ban', {
        runFail: true,
        step: '封禁 IP',
        error: 'no such jail',
      }),
    })
    const user = userEvent.setup()
    const rows = await loginRows()
    await user.click(within(rows[1]).getByRole('button', { name: '封禁来源' }))
    await user.click(within(confirmDialogWith('封禁 203.0.113.66')).getByRole('button', { name: '封禁' }))
    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith('封禁失败：封禁 IP：no such jail'))
    expect(await screen.findByText('封禁失败')).toBeInTheDocument()
    expect(await screen.findByText('封禁 IP：no such jail')).toBeInTheDocument()
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    expect(within(screen.getByLabelText('SSH 登录事件')).getAllByRole('listitem', { hidden: true })).toHaveLength(4)
    expect(runCalls(fake.calls, 'fail2ban_ban')).toHaveLength(2)
  })
})