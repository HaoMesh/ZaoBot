/* F-06a 安全中心 v2：外壳 / 体检 / 系统防火墙。
 *
 * 骨架对照 v1 web-tests/page-security*.test.js；接口全部用假实现，不连机器。
 * 防火墙写操作只对假 api 发请求，从不执行真实命令。 */

import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns } from '@/lib/runs'
import {
  DOCKER_HINT,
  firewallDockerOrder,
  firewallDockerOrderBad,
  firewallDockerOrderText,
  firewallDockerPorts,
  firewallDockerUserText,
  firewallNftablesText,
  normalizeSecurityTab,
  pendingCountdown,
  pendingCountdownText,
  pendingForwardText,
  pendingRevertFailed,
  pendingTriggerText,
  type FirewallDockerPort,
  type FirewallDockerUser,
  type FirewallItem,
  type FirewallPendingItem,
  type SecurityReport,
} from '@/lib/security'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { SecurityPage } from './index'

/* ---------------- 夹具（形状与 crates/server/web-tests/fixtures 一致） ---------------- */

const FINDING_HIGH = {
  id: 'ssh-root-password',
  severity: 'high',
  title: 'root 可以用密码登录 SSH',
  detail: 'PermitRootLogin = yes，PasswordAuthentication = yes',
  advice: '编辑 /etc/ssh/sshd_config.d/50-cloud-init.conf，把 PermitRootLogin 改成 prohibit-password',
  evidence: ['/etc/ssh/sshd_config.d/50-cloud-init.conf:2  PermitRootLogin yes'],
}

const FINDING_DB = {
  id: 'db-perm',
  severity: 'medium',
  title: '数据库文件权限过宽',
  detail: '/var/lib/zaobot/zaobot.db 的权限是 0644，比 0600 宽。',
  advice: 'chmod 600 /var/lib/zaobot/zaobot.db',
  evidence: ['/var/lib/zaobot/zaobot.db 权限为 0644（应为 0600）'],
}

const FINDING_FIREWALL = {
  id: 'no-firewall',
  severity: 'medium',
  title: '没有生效的主机防火墙',
  detail: 'ufw / firewalld / nftables / iptables 都没有默认拒绝入站。',
  advice: 'apt install ufw && ufw default deny incoming && ufw enable',
  evidence: ['ufw status: inactive', 'iptables -S: -P INPUT ACCEPT'],
}

const FINDING_PANEL = {
  id: 'zaobot-public-bind',
  severity: 'medium',
  title: '面板监听在公网地址',
  detail: 'bind = 0.0.0.0，端口 20000。',
  advice: '把 bind 改回 127.0.0.1，用 SSH 隧道访问。',
  evidence: ['bind = 0.0.0.0', 'port = 20000'],
}

const FACTS = {
  ssh: {
    sources: [
      '/etc/ssh/sshd_config',
      '/etc/ssh/sshd_config.d/50-cloud-init.conf',
      '/etc/ssh/sshd_config.d/99-zaobot.conf',
    ],
    permit_root_login: 'yes',
    password_auth: 'yes',
    pubkey_auth: 'yes',
    permit_empty: 'no',
    ports: ['22'],
    effective: {
      permit_root_login: 'yes',
      password_auth: 'yes',
      pubkey_auth: 'yes',
      permit_empty: 'no',
      ports: ['22'],
    },
    trails: [
      'permit_root_login = yes（来自 /etc/ssh/sshd_config.d/50-cloud-init.conf:2）',
      'passwordauthentication = yes（整个文件没有该指令，按 OpenSSH 默认值处理）',
    ],
  },
  ports: [
    { local: '0.0.0.0:20000', addr: '0.0.0.0', port: 20000, process: 'zaobot', exposed: true },
    { local: '172.31.3.200:20011', addr: '172.31.3.200', port: 20011, process: 'zaobot', exposed: false },
    { local: '[::]:36001', addr: '::', port: 36001, process: 'sshd', exposed: true },
  ],
  firewall: { kind: 'ufw', enabled: true, summary: 'ufw 已启用，默认拒绝入站，3 条规则', detail: '...' },
  zaobot: {
    bind: '0.0.0.0',
    port: 20000,
    key_mode: '0600',
    db_mode: '0644',
    login_failures: 3,
    login_success: 2,
    must_change_password: false,
    users: 1,
  },
}

const SCANNED_AT = Math.floor(Date.now() / 1000) - 180

const SECURITY: SecurityReport = {
  scanned_at: SCANNED_AT,
  counts: { high: 1, medium: 3, low: 0, info: 0 },
  findings: [FINDING_HIGH, FINDING_DB, FINDING_FIREWALL, FINDING_PANEL],
  facts: FACTS as SecurityReport['facts'],
}

const SECURITY_CLEAN: SecurityReport = {
  ...SECURITY,
  scanned_at: SCANNED_AT + 60,
  counts: { high: 0, medium: 0, low: 0, info: 0 },
  findings: [],
}

const STATUS: FirewallItem = {
  manager: 'ufw',
  active: true,
  running: true,
  ssh_port: 22,
  zaobot_port: 20090,
  rules: [
    { to: '22/tcp', action: 'allow', from: 'Anywhere' },
    { to: '8080/tcp', action: 'allow', from: '10.0.0.0/8' },
    { to: '23/tcp', action: 'deny', from: 'Anywhere' },
  ],
}

const EMPTY_STATUS: FirewallItem = {
  manager: null,
  active: false,
  running: false,
  ssh_port: 22,
  zaobot_port: 20090,
  rules: [],
}

const PENDING_ITEM: FirewallPendingItem = {
  id: 'fw-revert-1',
  unit: 'zaobot-firewall-revert-1.timer',
  manager: 'ufw',
  trigger: 'firewall_deny',
  forward: { action: 'firewall_rule', operation: 'deny', port: 2222, protocol: 'tcp', from: null },
  inverse: { action: 'firewall_rule', operation: 'allow', port: 2222, protocol: 'tcp', from: null },
  created_at: 1764800000,
  deadline_at: 1764800060,
  attempts: 0,
  remaining_secs: 42,
  timer_active: true,
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function securityWith(patch: Partial<SecurityReport>): SecurityReport {
  return { ...clone(SECURITY), ...patch, counts: patch.counts || clone(SECURITY.counts), facts: { ...clone(FACTS), ...(patch.facts || {}) } as SecurityReport['facts'] }
}

function sshWith(patch: Record<string, unknown>): SecurityReport {
  return securityWith({ facts: { ...clone(FACTS), ssh: { ...clone(FACTS.ssh), ...patch } } as SecurityReport['facts'] })
}

function portWith(ports: unknown[]): SecurityReport {
  return securityWith({ facts: { ...clone(FACTS), ports } as SecurityReport['facts'] })
}

function firewallWith(firewall: Record<string, unknown>): SecurityReport {
  return securityWith({ facts: { ...clone(FACTS), firewall } as SecurityReport['facts'] })
}

function statusWith(patch: Partial<FirewallItem>): FirewallItem {
  return { ...clone(STATUS), ...patch }
}

/* ---------------- 假 API ---------------- */

interface Call { method: 'GET' | 'POST' | 'PUT'; path: string; body?: Record<string, unknown>; query?: Record<string, unknown>; timeoutMs?: number }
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
    get: (path: string, options: { query?: Record<string, unknown>; timeoutMs?: number } = {}) => {
      const call: Call = { method: 'GET', path, query: options.query, timeoutMs: options.timeoutMs }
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
  }
  return { api: api as unknown as Api, calls }
}

function okRun(id: string, status = 'ok', report: unknown[] = [], dryRun = false) {
  return { id: 'run_' + id, playbook_id: id, playbook_name: id, status, dry_run: dryRun, report }
}

function failedStep(name = '写入规则', error = 'ufw: not permitted') {
  return [{ id: 'step', name, status: 'failed', error }]
}

function staged(id: string, options: { dryFail?: boolean; runFail?: boolean; step?: string; error?: string } = {}) {
  return (call: Call) => {
    const dry = Boolean(call.body && call.body.dry_run)
    if (dry) {
      return { run: okRun(id, options.dryFail ? 'failed' : 'dry_run', options.dryFail ? failedStep(options.step, options.error) : [], true) }
    }
    return { run: okRun(id, options.runFail ? 'failed' : 'ok', options.runFail ? failedStep(options.step, options.error) : []) }
  }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /security': () => clone(SECURITY),
    'GET /firewall': () => ({ item: clone(STATUS) }),
    'GET /firewall/pending': () => ({ items: [] }),
    'POST /firewall/recheck': () => ({ item: clone(STATUS) }),
    'POST /playbooks/firewall_allow/run': staged('firewall_allow'),
    'POST /playbooks/firewall_deny/run': staged('firewall_deny'),
    'POST /playbooks/firewall_delete/run': staged('firewall_delete'),
    'POST /playbooks/firewall_enable/run': staged('firewall_enable'),
    'POST /playbooks/firewall_disable/run': staged('firewall_disable'),
    'POST /playbooks/firewall_revert_confirm/run': staged('firewall_revert_confirm'),
    'POST /playbooks/firewall_revert_now/run': staged('firewall_revert_now'),
  }
}

function LocationProbe() {
  const location = useLocation()
  return <div data-testid="location">{location.pathname + location.search}</div>
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  const reauth = { ask: vi.fn(async () => 'firewall-current-pw' as string | null) }
  const services = { status: 'authed', api: fake.api, runs: createRuns({ api: fake.api, reauth }), reauth }
  env.services = services
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage(initial = '/security') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/security" element={<SecurityPage />} />
            <Route path="/security/firewall" element={<SecurityPage />} />
            <Route path="/security/waf" element={<SecurityPage />} />
            <Route path="/security/ssh" element={<SecurityPage />} />
            <Route path="/security/audit" element={<SecurityPage />} />
            <Route path="/security/:section" element={<SecurityPage />} />
            <Route path="/settings" element={<div data-testid="settings-page">设置页</div>} />
            <Route path="/logs" element={<div data-testid="logs-page">日志页</div>} />
          </Routes>
          <LocationProbe />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage, reauth }
}

function callsTo(calls: Call[], method: 'GET' | 'POST', path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

function runBodies(calls: Call[], id: string) {
  return callsTo(calls, 'POST', '/playbooks/' + id + '/run').map((call) => call.body || {})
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
  setVisibility('visible')
})

afterEach(() => {
  vi.useRealTimers()
  setVisibility('visible')
})

/* ============================================================
 * 外壳
 * ============================================================ */

describe('外壳', () => {
  it('四个页签按安全能力排列，缺省防火墙', async () => {
    const fake = setup()
    fake.renderPage()
    const tabs = await screen.findAllByRole('tab')
    expect(tabs.map((tab) => tab.textContent)).toEqual([
      '防火墙', 'WAF', 'SSH管理', '检测',
    ])
    expect(screen.getByRole('tab', { name: '防火墙' })).toHaveAttribute('aria-selected', 'true')
    expect(await screen.findByRole('heading', { level: 1, name: '安全' })).toBeInTheDocument()
    expect(screen.getByText('管理 ufw 或 firewalld 的规则；启用前会保留 SSH 与面板端口')).toBeInTheDocument()
    expect(await screen.findByRole('button', { name: '添加端口规则' })).toBeInTheDocument()
  })

  it('深链接 /security/firewall 直达，体检不发请求', async () => {
    const fake = setup()
    fake.renderPage('/security/firewall')
    expect(await screen.findByRole('button', { name: '添加端口规则' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '防火墙' })).toHaveAttribute('aria-selected', 'true')
    expect(callsTo(fake.calls, 'GET', '/security')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(1)
  })

  it('非法 tab 回落系统防火墙', async () => {
    const fake = setup()
    fake.renderPage('/security?tab=nope')
    expect(await screen.findByRole('tab', { name: '防火墙' })).toHaveAttribute('aria-selected', 'true')
    expect(await screen.findByRole('button', { name: '添加端口规则' })).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/security')).toHaveLength(0)
  })


  it('normalizeSecurityTab：只接受已注册页签，其余回缺省', () => {
    expect(normalizeSecurityTab('audit')).toBe('audit')
    expect(normalizeSecurityTab('firewall')).toBe('firewall')
    expect(normalizeSecurityTab('nope')).toBe('firewall')
    expect(normalizeSecurityTab(null)).toBe('firewall')
  })

  it('点页签写入 /security/<section> clean URL，切回安全检测复用已加载报告', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByRole('button', { name: '添加端口规则' })
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: '检测' }))
    expect(await screen.findByRole('list', { name: '发现计数' })).toBeInTheDocument()
    expect(screen.getByTestId('location')).toHaveTextContent('/security/audit')
    await user.click(screen.getByRole('tab', { name: '防火墙' }))
    expect(await screen.findByRole('button', { name: '添加端口规则' })).toBeInTheDocument()
    expect(screen.getByTestId('location')).toHaveTextContent('/security/firewall')
    await user.click(screen.getByRole('tab', { name: '检测' }))
    expect(await screen.findByRole('list', { name: '发现计数' })).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/security')).toHaveLength(1)
  })

  it('方向键在页签间移动并激活', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByRole('button', { name: '添加端口规则' })
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: '检测' }))
    await user.keyboard('{ArrowLeft}')
    await waitFor(() => expect(screen.getByRole('tab', { name: 'SSH管理' })).toHaveAttribute('aria-selected', 'true'))
    expect(screen.getByTestId('location')).toHaveTextContent('/security/ssh')
  })

  it('页签窄屏单行可滚动（复用 F-03 的写法）', async () => {
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('tablist')
    expect(list.className).toContain('overflow-x-auto')
    expect(list.className).toContain('max-[959px]:min-h-[40px]')
    for (const tab of screen.getAllByRole('tab')) {
      expect(tab.className).toContain('whitespace-nowrap')
      expect(tab.className).toContain('flex-none')
    }
  })

  it('SSH 直达内容，不再给旧版链接', async () => {
    const fake = setup({
      'GET /ssh/status': () => ({
        item: {
          service: 'sshd', port: 22, permit_root_login: 'prohibit-password',
          password_authentication: 'yes', pubkey_authentication: 'yes',
          config_file: '/etc/ssh/sshd_config', dropin_used: false, keys: [], source: 'sshd -T',
        },
      }),
      'GET /services/sshd.service': () => ({
        item: { unit: 'sshd.service', load_state: 'loaded', active_state: 'active', sub_state: 'running' },
      }),
      'GET /fail2ban': () => ({ installed: false, running: false, jails: { sshd: null, waf: null }, banned: { sshd: [], waf: [] } }),
      'GET /auth/totp/status': () => ({ enabled: false, recovery_left: 0 }),
      'GET /auth/sessions': () => ({ items: [] }),
      'GET /settings': () => ({ items: [{ key: 'access.allow_cidrs', value: '' }] }),
    })
    fake.renderPage('/security/ssh')
    expect(await screen.findByText('SSH 服务')).toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: '服务器安全' })).toBeNull()
    expect(document.querySelector('a[href^="/legacy"]')).toBeNull()
    expect(screen.queryByText(/旧版/)).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(0)
  })
})

/* ============================================================
 * 体检
 * ============================================================ */

async function mountAudit(report: SecurityReport = SECURITY) {
  const fake = setup({ 'GET /security': () => clone(report) })
  fake.renderPage('/security/audit')
  await screen.findByRole('list', { name: '发现计数' })
  return fake
}

function countItems() {
  return within(screen.getByRole('list', { name: '发现计数' })).getAllByRole('listitem').map((item) => item.textContent)
}

describe('体检', () => {
  it('长读不限时：/security 带 timeoutMs 0，防火墙短查询不带', async () => {
    const fake = await mountAudit()
    expect(callsTo(fake.calls, 'GET', '/security')[0].timeoutMs).toBe(0)

    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: '防火墙' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(1))
    expect(callsTo(fake.calls, 'GET', '/firewall')[0].timeoutMs).toBeUndefined()
  })

  it('计数带四个等级都显示，数字来自后端 counts', async () => {
    await mountAudit()
    expect(countItems()).toEqual(['高危1', '中危3', '低危0', '提示0'])
  })

  it('计数不从 findings 反推；缺失键按 0', async () => {
    await mountAudit(securityWith({ counts: { high: 9 } }))
    expect(countItems()).toEqual(['高危9', '中危0', '低危0', '提示0'])
    expect(screen.queryAllByText('root 可以用密码登录 SSH')).toHaveLength(1)
  })

  it('说明文案逐字保留', async () => {
    await mountAudit()
    expect(screen.getByText('只列真的降低攻击难度的项。改 SSH 端口、隐藏版本号这类「看起来专业」的建议不在这里——它们挡不住有备而来的攻击者。')).toBeInTheDocument()
  })

  it('发现顺序与后端一致，等级标签跟随严重程度', async () => {
    await mountAudit()
    const titles = [
      'root 可以用密码登录 SSH',
      '数据库文件权限过宽',
      '没有生效的主机防火墙',
      '面板监听在公网地址',
    ]
    const nodes = titles.map((title) => screen.getByText(title))
    const order = [...nodes].sort((a, b) => (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1))
    expect(order.map((node) => node.textContent)).toEqual(titles)
    const cards = nodes.map((node) => node.closest('[data-slot="card"]') as HTMLElement)
    expect(within(cards[0]).getByText('高危')).toBeInTheDocument()
    expect(within(cards[1]).getByText('中危')).toBeInTheDocument()
  })

  it('未知 severity 按提示处理', async () => {
    await mountAudit(securityWith({
      counts: { high: 0, medium: 0, low: 0, info: 1 },
      findings: [{ ...FINDING_HIGH, id: 'odd', severity: 'critical', title: '未知等级' }],
    }))
    const card = screen.getByText('未知等级').closest('[data-slot="card"]') as HTMLElement
    expect(within(card).getByText('提示')).toBeInTheDocument()
  })

  it('detail、处置与依据折叠块都在；依据写出行数且默认收起', async () => {
    await mountAudit()
    const card = screen.getByText('root 可以用密码登录 SSH').closest('[data-slot="card"]') as HTMLElement
    expect(within(card).getByText('PermitRootLogin = yes，PasswordAuthentication = yes')).toBeInTheDocument()
    expect(within(card).getByText('处置')).toBeInTheDocument()
    const fold = card.querySelector('[data-slot="collapsible"]') as HTMLElement
    expect(fold.getAttribute('data-state')).toBe('closed')
    expect(within(fold).getByText('依据（1 行）')).toBeInTheDocument()
    expect(fold.textContent).toContain('50-cloud-init.conf:2')
    const second = screen.getByText('没有生效的主机防火墙').closest('[data-slot="card"]') as HTMLElement
    expect(within(second).getByText('依据（2 行）')).toBeInTheDocument()
  })

  it('无发现时文案逐字显示，四个 0 仍在', async () => {
    await mountAudit(SECURITY_CLEAN)
    expect(screen.getByRole('heading', { name: '没有发现高危或中危问题。' })).toBeInTheDocument()
    expect(screen.getByText('SSH、监听端口、防火墙、面板自身都查过了，没有需要动手的项。下面的事实区仍然值得看一眼——它是上面这个结论的依据，不是装饰。')).toBeInTheDocument()
    expect(countItems()).toEqual(['高危0', '中危0', '低危0', '提示0'])
  })

  it('扫描时间显示相对时间', async () => {
    await mountAudit()
    expect(screen.getByText(/扫描于/)).toBeInTheDocument()
    expect(screen.getByText(/^\d+ 分钟前$/)).toBeInTheDocument()
  })

  it('事实抽屉开合，四块事实都在', async () => {
    await mountAudit()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /事实…/ }))
    const drawer = await screen.findByRole('dialog', { name: '事实' })
    for (const text of ['SSH', '监听端口', '防火墙', '面板自身']) {
      expect(within(drawer).getAllByText(text).length).toBeGreaterThan(0)
    }
    await user.click(within(drawer).getByRole('button', { name: '关闭' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '事实' })).toBeNull())
  })

  it('SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确', async () => {
    await mountAudit(sshWith({
      password_auth: null,
      effective: { ...clone(FACTS.ssh.effective), password_auth: 'yes' },
    }))
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /事实…/ }))
    const drawer = await screen.findByRole('dialog', { name: '事实' })
    const row = within(drawer).getByText('PasswordAuthentication').closest('tr') as HTMLElement
    expect(within(row).getByText('—')).toHaveAttribute('title', '配置里没有读到这条指令，实际生效值见右边那列（按 OpenSSH 默认值算）')
    const badge = within(row).getByText('默认')
    expect(badge).toHaveAttribute('title', '配置里没有这一条，这个值是 OpenSSH 的默认值')
    expect(within(drawer).getByText('3 个（主配置 + 2 个 include）').getAttribute('title')).toContain('50-cloud-init.conf')
    expect(within(drawer).getAllByText('22')).toHaveLength(2)
  })

  it('监听端口事实：暴露与仅该地址', async () => {
    await mountAudit()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /事实…/ }))
    const drawer = await screen.findByRole('dialog', { name: '事实' })
    expect(within(drawer).getAllByText('暴露')).toHaveLength(3)
    expect(within(drawer).getByText('仅该地址')).toBeInTheDocument()
    await user.click(within(drawer).getByRole('button', { name: '关闭' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '事实' })).toBeNull())
  })

  it('监听端口事实：空表给出说明', async () => {
    await mountAudit(portWith([]))
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /事实…/ }))
    const drawer = await screen.findByRole('dialog', { name: '事实' })
    expect(within(drawer).getByText('没有读到监听端口。非 root 运行时常常连进程名都拿不到。')).toBeInTheDocument()
  })

  it('防火墙与面板事实：summary 原样、六项值都在', async () => {
    await mountAudit()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /事实…/ }))
    const drawer = await screen.findByRole('dialog', { name: '事实' })
    expect(within(drawer).getByText('ufw 已启用，默认拒绝入站，3 条规则')).toBeInTheDocument()
    expect(within(drawer).getByText('已启用')).toBeInTheDocument()
    for (const text of ['监听', '0.0.0.0:20000', '主密钥权限', '0600', '数据库权限', '0644', '近 24 小时登录成功 / 登录失败', '2 / 3', '管理员数', '仍是初始密码']) {
      expect(within(drawer).getAllByText(text).length).toBeGreaterThan(0)
    }
  })

  it('防火墙 summary 缺失时按 enabled 兜底', async () => {
    await mountAudit(firewallWith({ kind: 'none', enabled: false, summary: '' }))
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /事实…/ }))
    const drawer = await screen.findByRole('dialog', { name: '事实' })
    expect(within(drawer).getByText('未检测到防火墙')).toBeInTheDocument()
    expect(within(drawer).getByText('未启用')).toBeInTheDocument()
  })

  it('重新扫描带 refresh=1，期间旧数据保留', async () => {
    let release: ((value: unknown) => void) | null = null
    let securityCalls = 0
    const fake = setup({
      'GET /security': (call) => {
        securityCalls += 1
        if (securityCalls === 1) return clone(SECURITY)
        if (call.query && call.query.refresh) return new Promise((resolve) => { release = resolve })
        return clone(SECURITY)
      },
    })
    fake.renderPage('/security/audit')
    await screen.findByRole('list', { name: '发现计数' })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /重新扫描/ }))
    expect(screen.getByText('root 可以用密码登录 SSH')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /扫描中…/ })).toBeDisabled()
    await waitFor(() => expect(release).not.toBeNull())
    await act(async () => { release!(clone(SECURITY_CLEAN)) })
    await waitFor(() => expect(countItems()).toEqual(['高危0', '中危0', '低危0', '提示0']))
    expect(fake.calls.filter((call) => call.method === 'GET' && call.path === '/security').at(-1)?.query).toEqual({ refresh: 1 })
    expect(fake.calls.filter((call) => call.method === 'GET' && call.path === '/security').at(-1)?.timeoutMs).toBe(0)
  })

  it('重新扫描失败：warn Banner + 旧报告保留 + hint 展示', async () => {
    let securityCalls = 0
    const fake = setup({
      'GET /security': () => {
        securityCalls += 1
        if (securityCalls === 1) return clone(SECURITY)
        throw new ApiError({ kind: 'http', status: 500, message: '扫描失败', hint: 'ss 不在 PATH' })
      },
    })
    fake.renderPage('/security/audit')
    await screen.findByRole('list', { name: '发现计数' })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /重新扫描/ }))
    expect(await screen.findByText('扫描失败')).toBeInTheDocument()
    expect(screen.getByText('ss 不在 PATH')).toBeInTheDocument()
    expect(screen.getByText('扫描失败时保留上一次的报告。')).toBeInTheDocument()
    expect(screen.getByText('root 可以用密码登录 SSH')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /重新扫描/ })).toBeEnabled()
  })

  it('首屏失败显示错误与 hint，重试后恢复', async () => {
    let attempts = 0
    const fake = setup({
      'GET /security': () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError({ kind: 'http', status: 500, message: '安全扫描失败', hint: '需要 root 才能读到进程名' })
        }
        return clone(SECURITY)
      },
    })
    fake.renderPage('/security/audit')
    expect(await screen.findByText('安全扫描失败')).toBeInTheDocument()
    expect(screen.getByText('需要 root 才能读到进程名')).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByRole('list', { name: '发现计数' })).toBeInTheDocument()
    expect(screen.getByText('root 可以用密码登录 SSH')).toBeInTheDocument()
  })

  it('首屏加载显示扫描副标题与骨架', async () => {
    const fake = setup({ 'GET /security': () => new Promise(() => {}) })
    fake.renderPage('/security/audit')
    expect(await screen.findByText('正在扫描这台机器…')).toBeInTheDocument()
    expect(document.querySelectorAll('[data-slot="skeleton"]').length).toBeGreaterThan(0)
  })

  it('外部字符串只当文本渲染', async () => {
    await mountAudit(securityWith({
      counts: { high: 1, medium: 0, low: 0, info: 0 },
      findings: [{
        ...FINDING_HIGH,
        title: '<img src=x onerror=alert(1)>',
        detail: '<script>alert(1)</script>',
        advice: '<b>粗体</b>',
        evidence: ['<script>alert(2)</script>'],
      }],
    }))
    expect(document.querySelector('img[src="x"]')).toBeNull()
    expect(document.querySelector('script')).toBeNull()
    expect(screen.getByText('<img src=x onerror=alert(1)>')).toBeInTheDocument()
    expect(screen.getByText('<script>alert(1)</script>')).toBeInTheDocument()
    expect(screen.getByText('<b>粗体</b>')).toBeInTheDocument()
  })

  it('守卫：页面与 lib 源码不含评分词、满分形态、百分比算式', () => {
    const here = path.dirname(fileURLToPath(import.meta.url))
    const files: string[] = [path.resolve(here, '../../lib/security.ts')]
    const walk = (dir: string) => {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, entry.name)
        if (entry.isDirectory()) walk(full)
        else if (/\.(tsx?|css)$/.test(entry.name) && !/\.test\./.test(entry.name)) files.push(full)
      }
    }
    walk(here)
    const WORD = /评分|得分|打分|总分|综合分|安全等级|安全评分|分数|健康度|\bscore\b|\brating\b/i
    const IDENT = /\b\w*(score|rating)\w*\b/i
    const FULL_FORM = /\d+\s*\/\s*100/
    const NUMBER_FEN = /\d+\s*分(?!钟)/
    const FORMULA = /\*\s*100|toFixed/
    for (const file of files) {
      const text = fs.readFileSync(file, 'utf8')
      expect(WORD.test(text), file).toBe(false)
      expect(IDENT.test(text), file).toBe(false)
      expect(FULL_FORM.test(text), file).toBe(false)
      expect(NUMBER_FEN.test(text), file).toBe(false)
      expect(FORMULA.test(text), file).toBe(false)
      expect(/<progress\b|role\s*=\s*["']?progressbar/i.test(text), file).toBe(false)
    }
  })

  it('守卫：渲染结果不含评分词、百分号与 progress 结构', async () => {
    await mountAudit()
    const text = document.body.textContent || ''
    expect(text).not.toMatch(/评分|得分|打分|总分|综合分|安全等级|健康度/)
    expect(text).not.toMatch(/\d+\s*\/\s*100/)
    expect(text).not.toContain('%')
    expect(document.querySelector('progress')).toBeNull()
    expect(document.querySelector('[role="progressbar"]')).toBeNull()
    expect(document.querySelector('.meter')).toBeNull()
  })
})

/* ============================================================
 * 系统防火墙
 * ============================================================ */

async function mountFirewall(overrides: Record<string, Handler> = {}) {
  const fake = setup(overrides)
  fake.renderPage('/security/firewall')
  await screen.findByRole('button', { name: '添加端口规则' })
  return fake
}

function ruleTable() {
  return screen.getByRole('table', { name: '系统防火墙规则' })
}

function ruleRow(port: string) {
  return within(ruleTable()).getByText(port, { selector: 'td .mono' }).closest('tr') as HTMLElement
}

describe('系统防火墙 · 状态', () => {
  it('状态卡显示管理器、运行状态、SSH 与面板端口', async () => {
    await mountFirewall()
    const card = screen.getByText('系统防火墙', { selector: '[data-slot="card-title"]' }).closest('[data-slot="card"]') as HTMLElement
    expect(within(card).getByText('管理器')).toBeInTheDocument()
    expect(within(card).getByText('ufw')).toBeInTheDocument()
    expect(within(card).getByText('运行中')).toBeInTheDocument()
    expect(within(card).getByText('22/tcp')).toBeInTheDocument()
    expect(within(card).getByText('20090/tcp')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '停用防火墙' })).toBeInTheDocument()
  })

  it('统计只从现有规则汇总：总数、允许、拒绝、受保护', async () => {
    await mountFirewall()
    expect(screen.getByRole('group', { name: '端口规则数：3' })).toBeInTheDocument()
    expect(screen.getByRole('group', { name: '允许数：2' })).toBeInTheDocument()
    expect(screen.getByRole('group', { name: '拒绝数：1' })).toBeInTheDocument()
    expect(screen.getByRole('group', { name: '受保护规则数：1' })).toBeInTheDocument()
  })

  it('未安装：只有空态与刷新', async () => {
    const fake = setup({ 'GET /firewall': () => ({ item: clone(EMPTY_STATUS) }) })
    fake.renderPage('/security/firewall')
    expect(await screen.findByText('系统里没有可管理的防火墙（ufw / firewalld）')).toBeInTheDocument()
    expect(screen.queryByRole('table')).toBeNull()
    expect(screen.queryByRole('button', { name: '添加端口规则' })).toBeNull()
    expect(screen.queryByRole('group', { name: /端口规则数/ })).toBeNull()
    expect(fake.calls.filter((call) => call.path === '/docker')).toHaveLength(0)
  })

  it('未运行：显示未运行与启用按钮', async () => {
    await mountFirewall({
      'GET /firewall': () => ({ item: statusWith({ running: false, active: false }) }),
    })
    expect(screen.getByText('未运行')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '启用防火墙' })).toBeInTheDocument()
  })

  it('刷新：先 POST recheck 再取状态', async () => {
    const fake = await mountFirewall()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '刷新' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/firewall/recheck')).toHaveLength(1))
    const paths = fake.calls.map((call) => call.method + ' ' + call.path)
    expect(paths.lastIndexOf('GET /firewall')).toBeGreaterThan(paths.indexOf('POST /firewall/recheck'))
  })

  it('10 秒可见轮询；隐藏时停，回来立即补一次', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage('/security/firewall')
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(1)

    await act(async () => { await vi.advanceTimersByTimeAsync(9999) })
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(1)
    await act(async () => { await vi.advanceTimersByTimeAsync(1) })
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(2)

    await act(async () => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(20000)
    })
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(2)

    await act(async () => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(3)
  })
})

describe('系统防火墙 · nftables 只读识别（C6-02）', () => {
  it('未探测或不可用：不产生文案', () => {
    expect(firewallNftablesText(null)).toBeNull()
    expect(firewallNftablesText(undefined)).toBeNull()
    expect(firewallNftablesText({ manager: null })).toBeNull()
    expect(firewallNftablesText({ manager: null, nftables: null })).toBeNull()
    expect(firewallNftablesText({
      nftables: { available: false, tables: 2, chains: 5, rules: 17, note: 'nft 不可用' },
    })).toBeNull()
  })

  it('可用但空规则集：说明没有规则且面板不管理', () => {
    expect(firewallNftablesText({ nftables: { available: true, tables: 0, chains: 0, rules: 0 } }))
      .toBe('nft 可用，但当前没有规则（面板不管理 nftables）。')
    // 数字缺失按 0。
    expect(firewallNftablesText({ nftables: { available: true } }))
      .toBe('nft 可用，但当前没有规则（面板不管理 nftables）。')
  })

  it('可用且有条目：表 / 链 / 规则数量写入文案', () => {
    const text = firewallNftablesText({ nftables: { available: true, tables: 2, chains: 3, rules: 5, note: null } })
    expect(text).toContain('检测到 nftables')
    expect(text).toContain('2 张表')
    expect(text).toContain('3 条链')
    expect(text).toContain('5 条规则')
    expect(text).toContain('面板不管理 nftables')
  })

  it('空态 + nftables 可用：body 同时给出数量与安装建议', async () => {
    const fake = setup({
      'GET /firewall': () => ({
        item: { ...clone(EMPTY_STATUS), nftables: { available: true, tables: 2, chains: 3, rules: 5, note: null } },
      }),
    })
    fake.renderPage('/security/firewall')
    expect(await screen.findByText('系统里没有可管理的防火墙（ufw / firewalld）')).toBeInTheDocument()
    const description = screen.getByText(/检测到 nftables/)
    expect(description.textContent).toContain('2 张表')
    expect(description.textContent).toContain('3 条链')
    expect(description.textContent).toContain('5 条规则')
    expect(description.textContent).toContain('装上 ufw 或 firewalld')
  })

  it('空态 + nftables 为 null：保持原文案，不出现 nftables', async () => {
    const fake = setup({
      'GET /firewall': () => ({ item: { ...clone(EMPTY_STATUS), nftables: null } }),
    })
    fake.renderPage('/security/firewall')
    expect(await screen.findByText('系统里没有可管理的防火墙（ufw / firewalld）')).toBeInTheDocument()
    expect(screen.getByText('装上 ufw 或 firewalld 并启用后，这里会显示状态与规则。')).toBeInTheDocument()
    expect(screen.queryByText(/nftables/i)).toBeNull()
  })
})

describe('系统防火墙 · Docker 暴露端口 · 纯函数（C11-02）', () => {
  it('正常 2 条：字段保留、顺序保持，条数以实际列表为准', () => {
    const item: FirewallItem = {
      docker_ports: {
        count: 2,
        items: [
          { container: 'redis', ports: '0.0.0.0:6379->6379/tcp' },
          { container: 'web', ports: '0.0.0.0:80->80/tcp, [::]:80->80/tcp' },
        ],
      },
    }
    expect(firewallDockerPorts(item)).toEqual([
      { container: 'redis', ports: '0.0.0.0:6379->6379/tcp' },
      { container: 'web', ports: '0.0.0.0:80->80/tcp, [::]:80->80/tcp' },
    ])
    // count 不参与归一化：界面按实际列表长度显示。
    expect(firewallDockerPorts({
      docker_ports: { count: 9, items: [{ container: 'a', ports: 'b' }] },
    })).toHaveLength(1)
  })

  it('缺字段/空字符串/非数组：跳过或返回空；字段两端空白会去掉', () => {
    expect(firewallDockerPorts(null)).toEqual([])
    expect(firewallDockerPorts(undefined)).toEqual([])
    expect(firewallDockerPorts({})).toEqual([])
    expect(firewallDockerPorts({ docker_ports: null })).toEqual([])
    expect(firewallDockerPorts({ docker_ports: { count: 2 } })).toEqual([])
    expect(firewallDockerPorts({
      docker_ports: { items: 'redis' as unknown as FirewallDockerPort[] },
    })).toEqual([])
    expect(firewallDockerPorts({
      docker_ports: {
        items: [
          null as unknown as FirewallDockerPort,
          'redis' as unknown as FirewallDockerPort,
          { container: 'redis' },
          { ports: '0.0.0.0:6379->6379/tcp' },
          { container: '   ', ports: 'x' },
          { container: 'web', ports: '   ' },
        ],
      },
    })).toEqual([])
    expect(firewallDockerPorts({
      docker_ports: { items: [{ container: ' redis ', ports: ' 0.0.0.0:6379->6379/tcp ' }] },
    })).toEqual([{ container: 'redis', ports: '0.0.0.0:6379->6379/tcp' }])
  })

  it('超过 20 条截断，保留前 20 条顺序', () => {
    const items = Array.from({ length: 25 }, (_, index) => ({
      container: 'c' + index,
      ports: '0.0.0.0:' + (7000 + index) + '->' + (7000 + index) + '/tcp',
    }))
    const list = firewallDockerPorts({ docker_ports: { count: 25, items } })
    expect(list).toHaveLength(20)
    expect(list[0].container).toBe('c0')
    expect(list[19].container).toBe('c19')
  })
})

describe('系统防火墙 · Docker 暴露端口 · Alert（C11-02）', () => {
  function dockerStatus(items: FirewallDockerPort[], count = items.length, dockerUser: FirewallDockerUser | null = null): FirewallItem {
    return statusWith({ docker_ports: { count, items }, docker_user: dockerUser })
  }

  it('有暴露端口：显示数量、容器/端口清单与 DOCKER-USER 提示', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: dockerStatus([
          { container: 'redis', ports: '0.0.0.0:6379->6379/tcp' },
          { container: 'web', ports: '0.0.0.0:80->80/tcp, [::]:80->80/tcp' },
        ]),
      }),
    })
    const alert = screen.getByText('Docker 与系统防火墙').closest('[data-slot="alert"]') as HTMLElement
    expect(within(alert).getByText('2 个容器把端口发布到所有网卡，绕过 ufw/firewalld：')).toBeInTheDocument()
    const rows = within(alert).getAllByRole('listitem')
    expect(rows).toHaveLength(2)
    expect(rows[0]).toHaveTextContent('redis：0.0.0.0:6379->6379/tcp')
    expect(rows[1]).toHaveTextContent('web：0.0.0.0:80->80/tcp, [::]:80->80/tcp')
    for (const row of rows) {
      expect(row.className).toContain('mono')
      expect(row.className).toContain('break-all')
    }
    expect(within(alert).getByText(/面板不接管 DOCKER-USER；可把 publish 改为 127\.0\.0\.1 由 nginx 反代，或用 Docker 自身规则限制。/)).toBeInTheDocument()
    expect(within(alert).queryByText(DOCKER_HINT)).toBeNull()
  })

  it('空或缺失：仍显示原 DOCKER_HINT，不出现「绕过」计数', async () => {
    await mountFirewall({
      'GET /firewall': () => ({ item: dockerStatus([], 0) }),
    })
    expect(screen.getByText(DOCKER_HINT)).toBeInTheDocument()
    expect(screen.queryByText(/个容器把端口发布到所有网卡/)).toBeNull()
    expect(screen.queryByText(/绕过 ufw\/firewalld/)).toBeNull()
    expect(screen.queryByText(/DOCKER-USER；/)).toBeNull()
  })
})

describe('系统防火墙 · DOCKER-USER 链状态 · 纯函数（C19-02）', () => {
  it('无 docker_user 时为 null；不可读时写「无法读取」与 note', () => {
    expect(firewallDockerUserText(null)).toBeNull()
    expect(firewallDockerUserText(undefined)).toBeNull()
    expect(firewallDockerUserText({})).toBeNull()
    expect(firewallDockerUserText({ docker_user: null })).toBeNull()
    expect(firewallDockerUserText({ docker_user: { available: false, note: 'iptables 不可用：权限不足' } }))
      .toBe('无法读取 DOCKER-USER 链：iptables 不可用：权限不足')
    expect(firewallDockerUserText({ docker_user: { available: false, note: '无法读取 DOCKER-USER 链：iptables 权限不足' } }))
      .toBe('无法读取 DOCKER-USER 链：iptables 权限不足')
    expect(firewallDockerUserText({ docker_user: { available: false } }))
      .toBe('无法读取 DOCKER-USER 链：iptables/nft 不可用')
  })

  it('chain_exists 为 false 时说明链不存在与 nftables 模式', () => {
    const text = firewallDockerUserText({
      docker_user: { available: true, backend: 'nft', chain_exists: false, rules: 0 },
    })
    expect(text).toContain('DOCKER-USER 链不存在')
    expect(text).toContain('nftables')
  })

  it('链存在时写规则条数与后端', () => {
    expect(firewallDockerUserText({
      docker_user: { available: true, backend: 'iptables', chain_exists: true, rules: 2, note: null },
    })).toBe('DOCKER-USER 链：2 条规则（iptables）')
  })

  it('0 条规则时追加未在链上做额外限制', () => {
    const text = firewallDockerUserText({
      docker_user: { available: true, backend: 'iptables', chain_exists: true, rules: 0 },
    })
    expect(text).toContain('0 条规则')
    expect(text).toContain('未在链上做额外限制')
  })
})

describe('系统防火墙 · DOCKER-USER 链状态 · Alert（C19-02）', () => {
  const DOCKER_PORTS: FirewallDockerPort[] = [
    { container: 'redis', ports: '0.0.0.0:6379->6379/tcp' },
    { container: 'web', ports: '0.0.0.0:80->80/tcp, [::]:80->80/tcp' },
  ]

  it('有 docker_user：清单之后显示链状态，容器清单与提示句保留', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: statusWith({
          docker_ports: { count: 2, items: DOCKER_PORTS },
          docker_user: { available: true, backend: 'iptables', chain_exists: true, rules: 2, note: null },
        }),
      }),
    })
    const alert = screen.getByText('Docker 与系统防火墙').closest('[data-slot="alert"]') as HTMLElement
    const chain = within(alert).getByText('DOCKER-USER 链：2 条规则（iptables）')
    expect(chain.className).toContain('text-xs')
    expect(chain.className).toContain('text-ink-3')
    expect(within(alert).getAllByRole('listitem')).toHaveLength(2)
    const hint = within(alert).getByText(/面板不接管 DOCKER-USER；/)
    expect(chain.compareDocumentPosition(hint) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })

  it('无 docker_user：不出现链状态行，原提示句仍在', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: statusWith({ docker_ports: { count: 2, items: DOCKER_PORTS }, docker_user: null }),
      }),
    })
    expect(screen.getByText('2 个容器把端口发布到所有网卡，绕过 ufw/firewalld：')).toBeInTheDocument()
    expect(screen.queryByText(/DOCKER-USER 链：/)).toBeNull()
    expect(screen.getByText(/面板不接管 DOCKER-USER；可把 publish 改为 127\.0\.0\.1 由 nginx 反代，或用 Docker 自身规则限制。/)).toBeInTheDocument()
  })
})

describe('系统防火墙 · DOCKER-USER 顺序 · 纯函数（C26-02）', () => {
  it('order_note 只认非空字符串，缺失或其它类型为 null', () => {
    expect(firewallDockerOrderText(null)).toBeNull()
    expect(firewallDockerOrderText(undefined)).toBeNull()
    expect(firewallDockerOrderText({})).toBeNull()
    expect(firewallDockerOrderText({ docker_user: null })).toBeNull()
    expect(firewallDockerOrderText({ docker_user: { order_note: '' } })).toBeNull()
    expect(firewallDockerOrderText({ docker_user: { order_note: '   ' } })).toBeNull()
    expect(firewallDockerOrderText({
      docker_user: { order_ok: true, order_note: 'FORWARD 中 DOCKER-USER 在 Docker 规则之前' },
    })).toBe('FORWARD 中 DOCKER-USER 在 Docker 规则之前')
    expect(firewallDockerOrderText({
      docker_user: { order_note: 42 as unknown as string },
    })).toBeNull()
    expect(firewallDockerOrderText({
      docker_user: { available: false, order_note: '未判定 FORWARD 顺序' },
    })).toBeNull()
  })

  it('firewallDockerOrderBad 仅 order_ok === false', () => {
    expect(firewallDockerOrderBad(null)).toBe(false)
    expect(firewallDockerOrderBad({})).toBe(false)
    expect(firewallDockerOrderBad({ docker_user: { order_ok: true } })).toBe(false)
    expect(firewallDockerOrderBad({ docker_user: { order_ok: null } })).toBe(false)
    expect(firewallDockerOrderBad({ docker_user: { order_ok: 'false' as unknown as boolean } })).toBe(false)
    expect(firewallDockerOrderBad({ docker_user: { order_ok: false } })).toBe(true)
  })

  it('forward_jumps 只保留字符串、去空串、最多 12 条', () => {
    const jumps = firewallDockerOrder({
      docker_user: {
        forward_jumps: [
          'DOCKER-USER',
          ' DOCKER-ISOLATION-STAGE-1 ',
          '',
          '   ',
          42 as unknown as string,
          ...Array.from({ length: 15 }, (_, index) => 'J' + index),
        ],
      },
    }).jumps
    expect(jumps).toEqual([
      'DOCKER-USER', 'DOCKER-ISOLATION-STAGE-1',
      'J0', 'J1', 'J2', 'J3', 'J4', 'J5', 'J6', 'J7', 'J8', 'J9',
    ])
    expect(firewallDockerOrder({
      docker_user: { forward_jumps: 'DOCKER' as unknown as string[] },
    }).jumps).toEqual([])
  })
})

describe('系统防火墙 · DOCKER-USER 顺序 · Alert（C26-02）', () => {
  const DOCKER_PORTS: FirewallDockerPort[] = [
    { container: 'redis', ports: '0.0.0.0:6379->6379/tcp' },
  ]

  function orderStatus(dockerUser: Partial<FirewallDockerUser>): FirewallItem {
    return statusWith({
      docker_ports: { count: 1, items: DOCKER_PORTS },
      docker_user: { available: true, backend: 'iptables', chain_exists: true, rules: 0, note: null, ...dockerUser },
    })
  }

  function dockerAlert(): HTMLElement {
    return screen.getByText('Docker 与系统防火墙').closest('[data-slot="alert"]') as HTMLElement
  }

  it('order_ok=true：显示正常顺序文案，不出现异常 Alert', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: orderStatus({ order_ok: true, order_note: 'FORWARD 中 DOCKER-USER 在 Docker 规则之前' }),
      }),
    })
    const alert = dockerAlert()
    const order = within(alert).getByText('FORWARD 中 DOCKER-USER 在 Docker 规则之前')
    expect(order.className).toContain('text-xs')
    expect(order.className).toContain('text-ink-3')
    expect(screen.getAllByText('FORWARD 中 DOCKER-USER 在 Docker 规则之前')).toHaveLength(1)
    expect(screen.queryByText('DOCKER-USER 顺序异常，规则可能不生效')).toBeNull()
  })

  it('order_ok=false：异常 Alert 在 Docker 提示之前，含 note、回环建议且没有写按钮', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: orderStatus({ order_ok: false, order_note: 'DOCKER-USER 排在 DOCKER-ISOLATION-STAGE-1 之后' }),
      }),
    })
    const warning = screen.getByText('DOCKER-USER 顺序异常，规则可能不生效').closest('[data-slot="alert"]') as HTMLElement
    expect(within(warning).getByText('DOCKER-USER 排在 DOCKER-ISOLATION-STAGE-1 之后')).toBeInTheDocument()
    expect(within(warning).getByText(/面板不接管 DOCKER-USER；请人工检查 FORWARD 顺序，或把容器 publish 改为 127\.0\.0\.1 由 nginx 反代。/)).toBeInTheDocument()
    expect(within(warning).queryByRole('button')).toBeNull()
    const hint = dockerAlert()
    expect(warning.compareDocumentPosition(hint) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    // 异常说明只在页面出现一次：普通 Docker 提示内不再重复 order_note。
    expect(screen.getAllByText('DOCKER-USER 排在 DOCKER-ISOLATION-STAGE-1 之后')).toHaveLength(1)
    expect(within(hint).queryByText('DOCKER-USER 排在 DOCKER-ISOLATION-STAGE-1 之后')).toBeNull()
  })

  it('order_ok=null：只显示说明，不出现异常 Alert', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: orderStatus({ order_ok: null, order_note: 'nftables 后端未判定 FORWARD 顺序' }),
      }),
    })
    expect(screen.getByText('nftables 后端未判定 FORWARD 顺序')).toBeInTheDocument()
    expect(screen.getAllByText('nftables 后端未判定 FORWARD 顺序')).toHaveLength(1)
    expect(screen.queryByText('DOCKER-USER 顺序异常，规则可能不生效')).toBeNull()
  })

  it('available=false：链不可读只出现一次，不再重复显示顺序说明', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: orderStatus({
          available: false,
          note: '无法读取 DOCKER-USER 链：iptables 权限不足',
          order_ok: null,
          order_note: '未判定 FORWARD 顺序',
        }),
      }),
    })
    expect(screen.getAllByText('无法读取 DOCKER-USER 链：iptables 权限不足')).toHaveLength(1)
    expect(screen.queryByText(/无法读取 DOCKER-USER 链：无法读取 DOCKER-USER 链/)).toBeNull()
    expect(screen.queryByText('未判定 FORWARD 顺序')).toBeNull()
    expect(dockerAlert()).toBeInTheDocument()
  })

  it('docker_user=null：不出现顺序文案与异常 Alert，原提示不变', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: statusWith({ docker_ports: { count: 1, items: DOCKER_PORTS }, docker_user: null }),
      }),
    })
    expect(screen.getByText('1 个容器把端口发布到所有网卡，绕过 ufw/firewalld：')).toBeInTheDocument()
    expect(screen.queryByText('DOCKER-USER 顺序异常，规则可能不生效')).toBeNull()
    expect(screen.queryByText(/FORWARD 中 DOCKER-USER/)).toBeNull()
  })

  it('无发布端口：即使 docker_user 带顺序字段也只显示原 DOCKER_HINT', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: statusWith({
          docker_ports: { count: 0, items: [] },
          docker_user: { available: true, order_ok: false, order_note: 'DOCKER-USER 缺失' },
        }),
      }),
    })
    expect(screen.getByText(DOCKER_HINT)).toBeInTheDocument()
    expect(screen.queryByText('DOCKER-USER 顺序异常，规则可能不生效')).toBeNull()
    expect(screen.queryByText('DOCKER-USER 缺失')).toBeNull()
  })

  it('390：异常 Alert 与 Docker 提示无固定最小宽度，文字可换行', async () => {
    await mountFirewall({
      'GET /firewall': () => ({
        item: orderStatus({ order_ok: false, order_note: 'DOCKER-USER 排在 DOCKER-ISOLATION-STAGE-1 之后' }),
      }),
    })
    const warning = screen.getByText('DOCKER-USER 顺序异常，规则可能不生效').closest('[data-slot="alert"]') as HTMLElement
    const hint = dockerAlert()
    for (const alert of [warning, hint]) {
      expect(alert.className).not.toContain('min-w-[')
      expect(alert.className).toContain('w-full')
    }
    const note = within(warning).getByText('DOCKER-USER 排在 DOCKER-ISOLATION-STAGE-1 之后')
    expect(note.className).toContain('min-w-0')
    expect(note.className).toContain('break-words')
    expect(note.className).not.toContain('min-w-[')
    const advice = within(warning).getByText(/请人工检查 FORWARD 顺序/)
    expect(advice.className).toContain('min-w-0')
    expect(advice.className).toContain('break-words')
    const rows = within(hint).getAllByRole('listitem')
    expect(rows).toHaveLength(1)
    expect(rows[0].className).toContain('break-all')
    expect(rows[0].className).not.toContain('min-w-[')
  })
})

describe('系统防火墙 · 规则表', () => {
  it('表头与行数据来自接口；协议、端口、状态与允许/拒绝标签正确', async () => {
    await mountFirewall()
    expect(within(ruleTable()).getAllByRole('columnheader').map((cell) => cell.textContent)).toEqual([
      '协议', '端口', '来源', '动作/策略', '状态', '备注', '操作',
    ])
    expect(screen.getByText('3 条')).toBeInTheDocument()
    expect(within(ruleTable()).getAllByText('允许')).toHaveLength(2)
    expect(within(ruleTable()).getAllByText('拒绝')).toHaveLength(1)
    expect(within(ruleTable()).getAllByText('所有地址')).toHaveLength(2)
    expect(within(ruleTable()).getByText('10.0.0.0/8')).toBeInTheDocument()
    expect(within(ruleTable()).getAllByText('tcp')).toHaveLength(3)
    expect(within(ruleTable()).getAllByText('生效中')).toHaveLength(3)
    expect(within(ruleTable()).getByText('受保护')).toBeInTheDocument()
    expect(within(ruleTable()).getAllByText('—').length).toBeGreaterThan(0)
  })

  it('空规则表给出宝塔式空态与添加按钮', async () => {
    const fake = await mountFirewall({
      'GET /firewall': () => ({ item: statusWith({ rules: [] }) }),
    })
    expect(screen.getByText('端口列表为空')).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '添加第一条规则' }))
    expect(await screen.findByRole('dialog', { name: '新增规则' })).toBeInTheDocument()
    expect(fake.calls.filter((call) => call.path.startsWith('/playbooks/'))).toHaveLength(0)
  })

  it('UI 层拒绝删除 SSH 端口的放行规则', async () => {
    await mountFirewall()
    const button = within(ruleRow('22')).getByRole('button', { name: '删除规则 22/tcp' })
    expect(button).toBeDisabled()
    expect(button).toHaveAttribute('title', '不能删除 SSH 端口 22 的放行规则，删除后你将失去远程访问')
  })

  it('UI 层拒绝删除面板端口的放行规则', async () => {
    const item = statusWith({ rules: [...clone(STATUS.rules || []), { to: '20090/tcp', action: 'allow', from: 'Anywhere' }] })
    await mountFirewall({ 'GET /firewall': () => ({ item }) })
    const button = within(ruleRow('20090')).getByRole('button', { name: '删除规则 20090/tcp' })
    expect(button).toBeDisabled()
    expect(button).toHaveAttribute('title', '不能删除面板端口 20090 的放行规则，删除后你将失去面板访问')
  })

  it('外部字符串只当文本，不生成元素', async () => {
    const item = statusWith({ rules: [{ to: '<img src=x onerror=alert(1)>', action: 'allow', from: '<script>alert(2)</script>' }] })
    await mountFirewall({ 'GET /firewall': () => ({ item }) })
    expect(document.querySelector('img[src="x"]')).toBeNull()
    expect(document.querySelector('script')).toBeNull()
    expect(within(ruleTable()).getByText('<img src=x onerror=alert(1)>')).toBeInTheDocument()
  })
})

describe('系统防火墙 · 新增规则', () => {
  async function openAdd() {
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '添加端口规则' }))
    const dialog = await screen.findByRole('dialog', { name: '新增规则' })
    return { user, dialog }
  }

  it('默认允许、tcp、来源可见，端口获得焦点', async () => {
    await mountFirewall()
    const { dialog } = await openAdd()
    expect(within(dialog).getByRole('radio', { name: '允许' })).toHaveAttribute('aria-checked', 'true')
    expect(within(dialog).getByRole('radio', { name: 'tcp' })).toHaveAttribute('aria-checked', 'true')
    expect(within(dialog).getByLabelText('来源')).toHaveValue('')
    expect(within(dialog).getByLabelText('端口')).toHaveFocus()
  })

  it('切到拒绝时来源消失，切回允许又出现', async () => {
    await mountFirewall()
    const { user, dialog } = await openAdd()
    await user.click(within(dialog).getByRole('radio', { name: '拒绝' }))
    expect(within(dialog).queryByLabelText('来源')).toBeNull()
    await user.click(within(dialog).getByRole('radio', { name: '允许' }))
    expect(within(dialog).getByLabelText('来源')).toBeInTheDocument()
  })

  it('端口越界时前端拦下，不发确认也不发请求', async () => {
    const fake = await mountFirewall()
    const { user, dialog } = await openAdd()
    await user.clear(within(dialog).getByLabelText('端口'))
    await user.type(within(dialog).getByLabelText('端口'), '70000')
    await user.click(within(dialog).getByRole('button', { name: '提交' }))
    expect(await within(dialog).findByText('端口必须在 1–65535 之间')).toBeInTheDocument()
    expect(screen.queryByRole('dialog', { name: /允许端口/ })).toBeNull()
    expect(runBodies(fake.calls, 'firewall_allow')).toHaveLength(0)
  })

  it('非法 CIDR 时给出字段错误，对话框不关', async () => {
    const fake = await mountFirewall()
    const { user, dialog } = await openAdd()
    await user.type(within(dialog).getByLabelText('端口'), '8080')
    await user.type(within(dialog).getByLabelText('来源'), '10.0.0.0/33')
    await user.click(within(dialog).getByRole('button', { name: '提交' }))
    expect(await within(dialog).findByText('IPv4 网段前缀必须在 0–32 之间')).toBeInTheDocument()
    expect(screen.getByRole('dialog', { name: '新增规则' })).toBeInTheDocument()
    expect(runBodies(fake.calls, 'firewall_allow')).toHaveLength(0)
  })

  it('允许规则：确认文案含端口与来源，先预演再执行，成功后刷新', async () => {
    const fake = await mountFirewall()
    const { user, dialog } = await openAdd()
    await user.type(within(dialog).getByLabelText('端口'), '8080')
    await user.type(within(dialog).getByLabelText('来源'), '10.0.0.0/8')
    await user.click(within(dialog).getByRole('radio', { name: 'udp' }))
    await user.click(within(dialog).getByRole('button', { name: '提交' }))

    const confirm = await screen.findByRole('dialog', { name: '允许端口 8080/udp' })
    expect(within(confirm).getByText('将在系统防火墙上允许 8080/udp（来源：10.0.0.0/8）。')).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '允许' }))

    await waitFor(() => expect(runBodies(fake.calls, 'firewall_allow')).toHaveLength(2))
    const [dry, run] = runBodies(fake.calls, 'firewall_allow')
    expect(dry.dry_run).toBe(true)
    expect(run.dry_run).toBe(false)
    expect(run.params).toEqual({ manager: 'ufw', port: '8080', protocol: 'udp', from: '10.0.0.0/8' })
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '新增规则' })).toBeNull())
    expect(env.toast.success).toHaveBeenCalledWith('已允许 8080/udp')
    expect(callsTo(fake.calls, 'GET', '/firewall').length).toBeGreaterThanOrEqual(2)
  })

  it('拒绝规则不带 from，走 firewall_deny', async () => {
    const fake = await mountFirewall()
    const { user, dialog } = await openAdd()
    await user.click(within(dialog).getByRole('radio', { name: '拒绝' }))
    await user.type(within(dialog).getByLabelText('端口'), '23')
    await user.click(within(dialog).getByRole('button', { name: '提交' }))
    const confirm = await screen.findByRole('dialog', { name: '拒绝端口 23/tcp' })
    await user.click(within(confirm).getByRole('button', { name: '拒绝' }))
    await waitFor(() => expect(runBodies(fake.calls, 'firewall_deny')).toHaveLength(2))
    expect(runBodies(fake.calls, 'firewall_deny')[1].params).toEqual({ manager: 'ufw', port: '23', protocol: 'tcp', zaobot_port: '20090' })
  })

  it('中央兜底：真实执行 400 reauth_required 后弹一次密码并重试，预演不带密码', async () => {
    const fake = await mountFirewall({
      'POST /playbooks/firewall_allow/run': (call) => {
        const body = (call.body || {}) as { dry_run?: boolean; password?: string }
        if (body.dry_run) return { run: okRun('firewall_allow', 'dry_run', [], true) }
        if (!body.password) {
          throw new ApiError({
            kind: 'http', status: 400, message: '该操作需要输入当前密码', code: 'reauth_required',
          })
        }
        return { run: okRun('firewall_allow') }
      },
    })
    const { user, dialog } = await openAdd()
    await user.type(within(dialog).getByLabelText('端口'), '8080')
    await user.click(within(dialog).getByRole('button', { name: '提交' }))
    const confirm = await screen.findByRole('dialog', { name: '允许端口 8080/tcp' })
    await user.click(within(confirm).getByRole('button', { name: '允许' }))

    await waitFor(() => expect(fake.reauth.ask).toHaveBeenCalledTimes(1))
    const bodies = runBodies(fake.calls, 'firewall_allow')
    expect(bodies).toHaveLength(3)
    expect(bodies[0].dry_run).toBe(true)
    expect(bodies[0]).not.toHaveProperty('password')
    expect(bodies[1].dry_run).toBe(false)
    expect(bodies[1]).not.toHaveProperty('password')
    expect(bodies[2]).toMatchObject({ dry_run: false, password: 'firewall-current-pw' })
    expect(env.toast.success).toHaveBeenCalledWith('已允许 8080/tcp')
  })

  it('确认取消后留在对话框，不发请求', async () => {
    const fake = await mountFirewall()
    const { user, dialog } = await openAdd()
    await user.type(within(dialog).getByLabelText('端口'), '8080')
    await user.click(within(dialog).getByRole('button', { name: '提交' }))
    const confirm = await screen.findByRole('dialog', { name: '允许端口 8080/tcp' })
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '允许端口 8080/tcp' })).toBeNull())
    expect(screen.getByRole('dialog', { name: '新增规则' })).toBeInTheDocument()
    expect(runBodies(fake.calls, 'firewall_allow')).toHaveLength(0)
  })

  it('预演失败留在框内显示失败步骤，不执行真正的写操作', async () => {
    const fake = await mountFirewall({
      'POST /playbooks/firewall_allow/run': staged('firewall_allow', { dryFail: true, step: '写入规则', error: 'ufw: not permitted' }),
    })
    const { user, dialog } = await openAdd()
    await user.type(within(dialog).getByLabelText('端口'), '8080')
    await user.click(within(dialog).getByRole('button', { name: '提交' }))
    const confirm = await screen.findByRole('dialog', { name: '允许端口 8080/tcp' })
    await user.click(within(confirm).getByRole('button', { name: '允许' }))
    expect(await within(dialog).findByText('预演没有通过，未改动系统。写入规则：ufw: not permitted')).toBeInTheDocument()
    expect(runBodies(fake.calls, 'firewall_allow')).toHaveLength(1)
    expect(runBodies(fake.calls, 'firewall_allow')[0].dry_run).toBe(true)
  })
})

describe('系统防火墙 · 删除/启停', () => {
  it('删除要求逐字输入端口，参数带 zaobot_port 与来源', async () => {
    const fake = await mountFirewall()
    const user = userEvent.setup()
    await user.click(within(ruleRow('8080')).getByRole('button', { name: '删除规则 8080/tcp' }))
    const confirm = await screen.findByRole('dialog', { name: '删除规则 8080/tcp' })
    const submit = within(confirm).getByRole('button', { name: '删除' })
    expect(submit).toBeDisabled()
    const input = within(confirm).getByLabelText('输入确认')
    await user.type(input, '8081')
    expect(submit).toBeDisabled()
    await user.clear(input)
    await user.type(input, '8080')
    expect(submit).toBeEnabled()
    await user.click(submit)

    await waitFor(() => expect(runBodies(fake.calls, 'firewall_delete')).toHaveLength(2))
    const [dry, run] = runBodies(fake.calls, 'firewall_delete')
    expect(dry.dry_run).toBe(true)
    expect(run.params).toEqual({
      manager: 'ufw',
      port: '8080',
      protocol: 'tcp',
      zaobot_port: '20090',
      from: '10.0.0.0/8',
    })
    expect(env.toast.success).toHaveBeenCalledWith('规则已删除')
  })

  it('删除执行失败：错误 Banner + toast，规则表保留', async () => {
    const fake = await mountFirewall({
      'POST /playbooks/firewall_delete/run': staged('firewall_delete', {
        runFail: true,
        step: '删除规则',
        error: '不能删除 SSH 端口 22 的放行规则，删除后你将失去远程访问',
      }),
    })
    const user = userEvent.setup()
    await user.click(within(ruleRow('8080')).getByRole('button', { name: '删除规则 8080/tcp' }))
    const confirm = await screen.findByRole('dialog', { name: '删除规则 8080/tcp' })
    await user.type(within(confirm).getByLabelText('输入确认'), '8080')
    await user.click(within(confirm).getByRole('button', { name: '删除' }))
    expect(await screen.findByText('删除失败')).toBeInTheDocument()
    expect(screen.getByText('执行失败。删除规则：不能删除 SSH 端口 22 的放行规则，删除后你将失去远程访问')).toBeInTheDocument()
    expect(env.toast.error).toHaveBeenCalled()
    expect(within(ruleTable()).getAllByRole('row')).toHaveLength(4)
    expect(fake.calls.filter((call) => call.path === '/firewall')).toHaveLength(1)
  })

  it('启用：确认文案含 SSH/面板与自动停用，参数带 zaobot_port', async () => {
    const fake = await mountFirewall({
      'GET /firewall': () => ({ item: statusWith({ running: false, active: false }) }),
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用防火墙' }))
    const confirm = await screen.findByRole('dialog', { name: '启用系统防火墙' })
    expect(within(confirm).getByText('将放行 SSH 22/tcp 与面板 20090/tcp，失败会自动停用。')).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '启用' }))
    await waitFor(() => expect(runBodies(fake.calls, 'firewall_enable')).toHaveLength(2))
    const [dry, run] = runBodies(fake.calls, 'firewall_enable')
    expect(dry.dry_run).toBe(true)
    expect(run.params).toEqual({ manager: 'ufw', zaobot_port: '20090' })
    expect(env.toast.success).toHaveBeenCalledWith('防火墙已启用')
  })

  it('缺少面板端口时拒绝启用，不发任何请求', async () => {
    const fake = await mountFirewall({
      'GET /firewall': () => ({ item: statusWith({ running: false, active: false, zaobot_port: null }) }),
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用防火墙' }))
    expect(await screen.findByText('无法启用')).toBeInTheDocument()
    expect(screen.getByText('接口没有给出面板端口，无法保证启用后还能访问面板。')).toBeInTheDocument()
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(runBodies(fake.calls, 'firewall_enable')).toHaveLength(0)
  })

  it('停用：确认文案与参数只有 manager', async () => {
    const fake = await mountFirewall()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '停用防火墙' }))
    const confirm = await screen.findByRole('dialog', { name: '停用系统防火墙' })
    expect(within(confirm).getByText('停用后端口不再被拦截，SSH 与面板连接将改由系统其他配置决定。')).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '停用' }))
    await waitFor(() => expect(runBodies(fake.calls, 'firewall_disable')).toHaveLength(2))
    expect(runBodies(fake.calls, 'firewall_disable')[1].params).toEqual({ manager: 'ufw' })
    expect(env.toast.success).toHaveBeenCalledWith('防火墙已停用')
  })

  it('Docker 提示文案固定、可关闭、不额外请求 docker', async () => {
    const fake = await mountFirewall()
    const hint = screen.getByText('Docker 发布的端口不经过系统防火墙（DOCKER-USER 链），容器模块上线前请手动管理')
    expect(hint).toBeInTheDocument()
    expect(fake.calls.some((call) => call.path.includes('docker'))).toBe(false)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '关闭 Docker 提示' }))
    expect(screen.queryByText('Docker 发布的端口不经过系统防火墙（DOCKER-USER 链），容器模块上线前请手动管理')).toBeNull()
  })

  it('轮询失败保留旧规则表并显示错误', async () => {
    let firewallCalls = 0
    const fake = setup({
      'GET /firewall': () => {
        firewallCalls += 1
        if (firewallCalls === 1) return { item: clone(STATUS) }
        throw new ApiError({ kind: 'http', status: 503, message: '轮询失败', hint: 'ss 不在 PATH' })
      },
    })
    fake.renderPage('/security/firewall')
    await screen.findByRole('button', { name: '添加端口规则' })
    act(() => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    act(() => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    expect(await screen.findByText('轮询失败')).toBeInTheDocument()
    expect(screen.getByText('ss 不在 PATH')).toBeInTheDocument()
    expect(within(ruleTable()).getAllByRole('row')).toHaveLength(4)
    expect(within(ruleTable()).getByText('22')).toBeInTheDocument()
  })
})

/* ============================================================
 * 系统防火墙 · 防自锁回滚（C2-03）
 * ============================================================ */

function pendingWith(patch: Partial<FirewallPendingItem> = {}): FirewallPendingItem {
  return { ...clone(PENDING_ITEM), ...patch }
}

async function mountPending(items: FirewallPendingItem[], overrides: Record<string, Handler> = {}) {
  return mountFirewall({
    'GET /firewall/pending': () => ({ items: clone(items) }),
    ...overrides,
  })
}

/** 横幅的 Alert：用倒计时那一段的文本定位，避免和页面上的其它 Alert 混淆。 */
function pendingAlert(): HTMLElement {
  return screen.getByText(/后自动回滚$/).closest('[data-slot="alert"]') as HTMLElement
}

describe('系统防火墙 · 防自锁回滚 · 纯函数', () => {
  const item = (patch: Partial<FirewallPendingItem> = {}): FirewallPendingItem => ({ id: 'pending-1', ...patch })

  it('pendingCountdown 优先 remaining_secs，其次 deadline_at，缺失或过期按 0', () => {
    expect(pendingCountdown(item({ remaining_secs: 42 }), 1000)).toBe(42)
    expect(pendingCountdown(item({ remaining_secs: 42 }), 1000, 3)).toBe(39)
    expect(pendingCountdown(item({ remaining_secs: 2 }), 1000, 5)).toBe(0)
    expect(pendingCountdown(item({ deadline_at: 1030 }), 1000)).toBe(30)
    expect(pendingCountdown(item({}), 1000)).toBe(0)
    expect(pendingCountdown(item({ remaining_secs: -5 }), 1000)).toBe(0)
  })

  it('pendingCountdownText 用分秒与「即将回滚」', () => {
    expect(pendingCountdownText(125)).toBe('2 分 5 秒')
    expect(pendingCountdownText(59)).toBe('59 秒')
    expect(pendingCountdownText(0)).toBe('即将回滚')
  })

  it('pendingTriggerText / pendingForwardText 覆盖 deny、来源与 enable', () => {
    expect(pendingTriggerText(item({ trigger: 'firewall_deny' }))).toBe('拒绝端口')
    expect(pendingForwardText(item({
      forward: { action: 'firewall_rule', operation: 'deny', port: 22, protocol: 'tcp' },
    }))).toBe('拒绝 22/tcp')
    expect(pendingForwardText(item({
      forward: { action: 'firewall_rule', operation: 'deny', port: 22, protocol: 'tcp', from: '10.0.0.0/8' },
    }))).toBe('拒绝 22/tcp（来源 10.0.0.0/8）')
    expect(pendingTriggerText(item({ trigger: 'firewall_enable' }))).toBe('启用防火墙')
    expect(pendingForwardText(item({ forward: { action: 'firewall_toggle', enable: true } }))).toBe('启用')
    expect(pendingForwardText(item({ forward: { action: 'firewall_unknown' } }))).toBe('未知变更')
  })

  it('pendingRevertFailed 只在 attempts > 0 时为真', () => {
    expect(pendingRevertFailed(item({ attempts: 0 }))).toBe(false)
    expect(pendingRevertFailed(item({}))).toBe(false)
    expect(pendingRevertFailed(item({ attempts: 2 }))).toBe(true)
  })
})

describe('系统防火墙 · 防自锁回滚 · 横幅', () => {
  it('空列表不渲染横幅，规则表正常', async () => {
    await mountFirewall({ 'GET /firewall/pending': () => ({ items: [] }) })
    expect(screen.queryByText(/自动回滚/)).toBeNull()
    expect(ruleTable()).toBeInTheDocument()
  })

  it('接口失败时不渲染横幅，也不把整页变成错误', async () => {
    const fake = await mountFirewall({
      'GET /firewall/pending': () => {
        throw new ApiError({ kind: 'http', status: 500, message: 'pending 读取失败' })
      },
    })
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/firewall/pending')).toHaveLength(1))
    expect(screen.queryByText(/自动回滚/)).toBeNull()
    expect(screen.queryByText('pending 读取失败')).toBeNull()
    expect(ruleTable()).toBeInTheDocument()
  })

  it('一条 deny 记录显示触发原因、倒计时、变更与两个按钮', async () => {
    await mountPending([PENDING_ITEM])
    expect(await screen.findByText(/\d+ 秒后自动回滚/)).toBeInTheDocument()
    const banner = pendingAlert()
    expect(banner).toHaveTextContent('拒绝端口')
    expect(banner).toHaveTextContent('拒绝 2222/tcp')
    expect(within(banner).getByRole('button', { name: '保留' })).toBeInTheDocument()
    expect(within(banner).getByRole('button', { name: '立即回滚' })).toBeInTheDocument()
  })

  it('attempts > 0 时追加自动回滚失败提醒', async () => {
    await mountPending([pendingWith({ attempts: 2 })])
    expect(await screen.findByText('自动回滚已失败 2 次，请立即检查')).toBeInTheDocument()
  })

  it('倒计时归零时标题写「即将自动回滚」，不出现病句', async () => {
    await mountPending([pendingWith({ remaining_secs: 0 })])
    const title = await screen.findByText('即将自动回滚')
    const banner = title.closest('[data-slot="alert"]') as HTMLElement
    expect(banner).toHaveTextContent('拒绝端口')
    expect(banner).toHaveTextContent('即将自动回滚')
    expect(banner).not.toHaveTextContent('即将回滚后自动回滚')
    expect(within(banner).getByRole('button', { name: '保留' })).toBeInTheDocument()
    expect(within(banner).getByRole('button', { name: '立即回滚' })).toBeInTheDocument()
  })

  it('点「保留」后在确认框取消：不发请求，横幅仍在', async () => {
    const fake = await mountPending([PENDING_ITEM])
    const user = userEvent.setup()
    const banner = await screen.findByText(/秒后自动回滚/)
    await user.click(within(banner.closest('[data-slot="alert"]') as HTMLElement).getByRole('button', { name: '保留' }))
    const confirm = await screen.findByRole('dialog', { name: '保留这次防火墙变更' })
    expect(within(confirm).getByText('保留后不再自动回滚；如果这次是误操作，你将失去自动兜底。')).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '保留这次防火墙变更' })).toBeNull())
    expect(runBodies(fake.calls, 'firewall_revert_confirm')).toHaveLength(0)
    expect(screen.getByText(/\d+ 秒后自动回滚/)).toBeInTheDocument()
  })

  it('点「保留」确认后走 dryThenRun，成功重取待回滚列表', async () => {
    const fake = await mountPending([PENDING_ITEM])
    const user = userEvent.setup()
    expect(await screen.findByText(/\d+ 秒后自动回滚/)).toBeInTheDocument()
    const banner = pendingAlert()
    await user.click(within(banner).getByRole('button', { name: '保留' }))
    const confirm = await screen.findByRole('dialog', { name: '保留这次防火墙变更' })
    await user.click(within(confirm).getByRole('button', { name: '保留' }))

    await waitFor(() => expect(runBodies(fake.calls, 'firewall_revert_confirm')).toHaveLength(2))
    const [dry, run] = runBodies(fake.calls, 'firewall_revert_confirm')
    expect(dry).toMatchObject({ dry_run: true, params: { id: PENDING_ITEM.id } })
    expect(run).toMatchObject({ dry_run: false, params: { id: PENDING_ITEM.id } })
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/firewall/pending').length).toBeGreaterThanOrEqual(2))
    expect(env.toast.success).toHaveBeenCalledWith('已保留这次变更')
  })

  it('点「立即回滚」确认后调用 firewall_revert_now，成功重取列表', async () => {
    const fake = await mountPending([PENDING_ITEM])
    const user = userEvent.setup()
    expect(await screen.findByText(/\d+ 秒后自动回滚/)).toBeInTheDocument()
    const banner = pendingAlert()
    await user.click(within(banner).getByRole('button', { name: '立即回滚' }))
    const confirm = await screen.findByRole('dialog', { name: '立即回滚防火墙变更' })
    expect(within(confirm).getByText('拒绝 2222/tcp。将恢复为变更前的状态。')).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '立即回滚' }))

    await waitFor(() => expect(runBodies(fake.calls, 'firewall_revert_now')).toHaveLength(2))
    const [dry, run] = runBodies(fake.calls, 'firewall_revert_now')
    expect(dry).toMatchObject({ dry_run: true, params: { id: PENDING_ITEM.id } })
    expect(run).toMatchObject({ dry_run: false, params: { id: PENDING_ITEM.id } })
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/firewall/pending').length).toBeGreaterThanOrEqual(2))
    expect(env.toast.success).toHaveBeenCalledWith('已立即回滚')
  })

  it('缺密码 400 reauth_required 后弹出既有密码框并自动重试', async () => {
    const fake = await mountPending([PENDING_ITEM], {
      'POST /playbooks/firewall_revert_confirm/run': (call) => {
        const body = (call.body || {}) as { dry_run?: boolean; password?: string }
        if (body.dry_run) return { run: okRun('firewall_revert_confirm', 'dry_run', [], true) }
        if (!body.password) {
          throw new ApiError({
            kind: 'http', status: 400, message: '该操作需要输入当前密码', code: 'reauth_required',
          })
        }
        return { run: okRun('firewall_revert_confirm') }
      },
    })
    const user = userEvent.setup()
    expect(await screen.findByText(/\d+ 秒后自动回滚/)).toBeInTheDocument()
    const banner = pendingAlert()
    await user.click(within(banner).getByRole('button', { name: '保留' }))
    const confirm = await screen.findByRole('dialog', { name: '保留这次防火墙变更' })
    await user.click(within(confirm).getByRole('button', { name: '保留' }))

    await waitFor(() => expect(fake.reauth.ask).toHaveBeenCalledTimes(1))
    const bodies = runBodies(fake.calls, 'firewall_revert_confirm')
    expect(bodies).toHaveLength(3)
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { id: PENDING_ITEM.id } })
    expect(bodies[0]).not.toHaveProperty('password')
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { id: PENDING_ITEM.id } })
    expect(bodies[1]).not.toHaveProperty('password')
    expect(bodies[2]).toMatchObject({ dry_run: false, password: 'firewall-current-pw', params: { id: PENDING_ITEM.id } })
  })

  it('动作失败：toast + 顶部 actionError，横幅仍在', async () => {
    await mountPending([PENDING_ITEM], {
      'POST /playbooks/firewall_revert_now/run': staged('firewall_revert_now', {
        runFail: true,
        step: '恢复规则',
        error: 'ufw: not permitted',
      }),
    })
    const user = userEvent.setup()
    expect(await screen.findByText(/\d+ 秒后自动回滚/)).toBeInTheDocument()
    const banner = pendingAlert()
    await user.click(within(banner).getByRole('button', { name: '立即回滚' }))
    const confirm = await screen.findByRole('dialog', { name: '立即回滚防火墙变更' })
    await user.click(within(confirm).getByRole('button', { name: '立即回滚' }))

    expect(await screen.findByText('回滚失败')).toBeInTheDocument()
    expect(screen.getByText('执行失败。恢复规则：ufw: not permitted')).toBeInTheDocument()
    expect(env.toast.error).toHaveBeenCalled()
    expect(screen.getByText(/\d+ 秒后自动回滚/)).toBeInTheDocument()
  })

  it('倒计时每秒本地刷新，不额外轮询后端', async () => {
    vi.useFakeTimers()
    const now = Math.floor(Date.now() / 1000)
    const fake = setup({
      'GET /firewall/pending': () => ({
        items: [{
          id: 'pending-countdown',
          trigger: 'firewall_deny',
          forward: { action: 'firewall_rule', operation: 'deny', port: 22, protocol: 'tcp' },
          deadline_at: now + 42,
        }],
      }),
    })
    fake.renderPage('/security/firewall')
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(screen.getByText('42 秒后自动回滚')).toBeInTheDocument()

    await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
    expect(screen.getByText('41 秒后自动回滚')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/firewall/pending')).toHaveLength(1)
  })

  it('remaining_secs 记录也每秒递减，不会停在后端快照上', async () => {
    vi.useFakeTimers()
    const now = Math.floor(Date.now() / 1000)
    const fake = setup({
      'GET /firewall/pending': () => ({
        items: [{
          id: 'pending-remaining',
          trigger: 'firewall_deny',
          forward: { action: 'firewall_rule', operation: 'deny', port: 22, protocol: 'tcp' },
          remaining_secs: 42,
          deadline_at: now + 600,
        }],
      }),
    })
    fake.renderPage('/security/firewall')
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(screen.getByText('42 秒后自动回滚')).toBeInTheDocument()

    await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
    expect(screen.getByText('41 秒后自动回滚')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/firewall/pending')).toHaveLength(1)
  })

  it('待回滚列表与状态一起 10 秒可见轮询，隐藏时停、回来补一次', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage('/security/firewall')
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(callsTo(fake.calls, 'GET', '/firewall/pending')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(1)

    await act(async () => { await vi.advanceTimersByTimeAsync(9999) })
    expect(callsTo(fake.calls, 'GET', '/firewall/pending')).toHaveLength(1)
    await act(async () => { await vi.advanceTimersByTimeAsync(1) })
    expect(callsTo(fake.calls, 'GET', '/firewall/pending')).toHaveLength(2)
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(2)

    await act(async () => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(20000)
    })
    expect(callsTo(fake.calls, 'GET', '/firewall/pending')).toHaveLength(2)
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(2)

    await act(async () => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(callsTo(fake.calls, 'GET', '/firewall/pending')).toHaveLength(3)
    expect(callsTo(fake.calls, 'GET', '/firewall')).toHaveLength(3)
  })
})

describe('系统防火墙 · 拒绝端口的 zaobot_port（C2-03）', () => {
  it('允许端口请求不含 zaobot_port', async () => {
    const fake = await mountFirewall()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '添加端口规则' }))
    const dialog = await screen.findByRole('dialog', { name: '新增规则' })
    await user.type(within(dialog).getByLabelText('端口'), '8080')
    await user.click(within(dialog).getByRole('button', { name: '提交' }))
    const confirm = await screen.findByRole('dialog', { name: '允许端口 8080/tcp' })
    await user.click(within(confirm).getByRole('button', { name: '允许' }))
    await waitFor(() => expect(runBodies(fake.calls, 'firewall_allow')).toHaveLength(2))
    expect(runBodies(fake.calls, 'firewall_allow')[1].params).toEqual({
      manager: 'ufw',
      port: '8080',
      protocol: 'tcp',
    })
  })

  it('状态缺少 zaobot_port 时拒绝端口也不带该键', async () => {
    const fake = await mountFirewall({
      'GET /firewall': () => ({ item: statusWith({ zaobot_port: null }) }),
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '添加端口规则' }))
    const dialog = await screen.findByRole('dialog', { name: '新增规则' })
    await user.click(within(dialog).getByRole('radio', { name: '拒绝' }))
    await user.type(within(dialog).getByLabelText('端口'), '23')
    await user.click(within(dialog).getByRole('button', { name: '提交' }))
    const confirm = await screen.findByRole('dialog', { name: '拒绝端口 23/tcp' })
    await user.click(within(confirm).getByRole('button', { name: '拒绝' }))
    await waitFor(() => expect(runBodies(fake.calls, 'firewall_deny')).toHaveLength(2))
    expect(runBodies(fake.calls, 'firewall_deny')[1].params).toEqual({
      manager: 'ufw',
      port: '23',
      protocol: 'tcp',
    })
  })
})

describe('路由', () => {
  it('/security 已就绪', async () => {
    const { ROUTES } = await import('@/lib/routes')
    const route = ROUTES.find((item) => item.path === '/security')
    expect(route).toBeDefined()
  })
})