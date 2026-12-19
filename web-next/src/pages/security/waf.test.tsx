/* F-06b WAF 页签 v2：纯函数 / 四个子页签 / 写操作顺序 / 轮询 / 地址。
 *
 * 骨架对照 v1 `crates/server/web-tests/page-security-waf.test.js`；接口全部
 * 用假实现，不连机器。封禁 / 解封只对假 api 与假 runs 发请求。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns } from '@/lib/runs'
import {
  WAF_AUTO_BAN_TEXT,
  WAF_BOUNDARY_TEXT,
  WAF_F2B_INSTALL_HINT,
  WAF_IP_NOTE,
  WAF_LOG_EMPTY,
  WAF_LOG_NO_FILE,
  WAF_MAX_EXEMPTIONS,
  WAF_METHODS,
  WAF_TABS,
  addWafCustomRule,
  addWafExemption,
  defaultWafLogFilters,
  defaultWafSettings,
  normalizeWafLogFilters,
  normalizeWafTab,
  removeWafExemption,
  truncateUa,
  updateWafExemption,
  validateIpList,
  validateWafForm,
  wafApplyConfirmText,
  wafBanIpError,
  wafEnabledRuleCount,
  wafExemptionCount,
  wafFormFromSettings,
  wafFormToSettings,
  wafIpCount,
  wafIpError,
  wafListCounts,
  wafLogEmptyText,
  wafLogRuleOptions,
  wafLogStatusMatch,
  wafRuleDist,
  wafStatCards,
  wafStatusDetail,
  wafStatusInfo,
  wafStatusKey,
  wafTopIps,
  wafTopPaths,
  wafTrend24h,
  wafTrendRows,
  type WafForm,
  type WafSettings,
  type WafStatusResponse,
  type WafStats,
} from '@/lib/waf'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { SecurityPage } from './index'

/* ---------------- 夹具（与 crates/server/web-tests/fixtures 一致） ---------------- */

const SETTINGS: WafSettings = {
  enabled: true,
  rate: { enabled: true, rps: 30, burst: 60, conn: 40 },
  allow_methods: ['GET', 'POST', 'HEAD', 'PUT'],
  block_empty_ua: true,
  blocked_uas: ['nikto', 'masscan'],
  sensitive_paths: ['/server-status', '/.git', '/.env'],
  blocked_exts: ['.bak', '.sql'],
  rules: [
    { id: 'sqli', name: 'SQL 注入', target: 'args', pattern: '', enabled: true },
    { id: 'xss', name: 'XSS', target: 'args', pattern: '', enabled: true },
    { id: 'lfi', name: '文件包含/穿越', target: 'both', pattern: '', enabled: true },
    { id: 'rce', name: '命令执行', target: 'args', pattern: '', enabled: false },
    { id: 'scanner', name: '扫描器 UA', target: 'ua', pattern: '', enabled: true },
    { id: 'sensitive', name: '敏感文件', target: 'uri', pattern: '', enabled: true },
  ],
  custom_rules: [{ id: 'c1', name: '后台扫描', target: 'uri', pattern: '/admin', enabled: true }],
  exempt_uris: [],
  ip_whitelist: ['10.0.0.0/8'],
  ip_blacklist: ['203.0.113.9'],
  http: { body_timeout: 30, header_timeout: 20, max_body_bytes: 1048576 },
  block_log_max_bytes: 10485760,
  block_log_keep: 7,
}

const ON: WafStatusResponse = {
  enabled: true,
  applied: true,
  nginx_adopted: true,
  include_present: true,
  settings: SETTINGS,
  coverage: {
    protected: ['shop.example', 'api.example'],
    unprotected: [
      {
        domain: 'old.example',
        file: '/var/lib/zaobot/nginx/sites-available/old.example.conf',
        missing: 'include /var/lib/zaobot/waf/server.conf;',
      },
      {
        domain: 'blog.example',
        file: '/var/lib/zaobot/nginx/sites-available/blog.example.conf',
        missing: 'include /var/lib/zaobot/waf/server.conf;',
      },
    ],
  },
  fail2ban: {
    installed: true,
    running: true,
    message: '',
    jails: {
      sshd: { enabled: true, file: '/etc/fail2ban/jail.d/00-zaobot-sshd.local' },
      waf: {
        enabled: true,
        file: '/etc/fail2ban/jail.d/00-zaobot-waf.local',
        bantime: '1h',
        findtime: '10m',
        maxretry: 5,
      },
    },
    banned: { sshd: [], waf: [] },
  },
}

const OFF: WafStatusResponse = {
  enabled: false,
  applied: false,
  nginx_adopted: true,
  include_present: false,
  settings: {
    enabled: false,
    rate: { enabled: true, rps: 20, burst: 40, conn: 50 },
    allow_methods: ['GET', 'POST', 'HEAD'],
    block_empty_ua: true,
    blocked_uas: [],
    sensitive_paths: ['/server-status', '/server-info'],
    blocked_exts: ['.bak', '.sql', '.tar.gz', '.tgz', '.old', '.swp', '.orig', '.save'],
    rules: SETTINGS.rules?.map((rule) => ({ ...rule, enabled: true })),
    custom_rules: [],
    ip_whitelist: [],
    ip_blacklist: [],
    http: { body_timeout: 30, header_timeout: 30, max_body_bytes: 10485760 },
    block_log_max_bytes: 10485760,
    block_log_keep: 7,
  },
  coverage: {
    protected: [],
    unprotected: [
      {
        domain: 'shop.example',
        file: '/var/lib/zaobot/nginx/sites-available/shop.example.conf',
        missing: 'include /var/lib/zaobot/waf/server.conf;',
      },
    ],
  },
  fail2ban: {
    installed: false,
    running: false,
    message: WAF_F2B_INSTALL_HINT,
    jails: { sshd: null, waf: null },
    banned: { sshd: [], waf: [] },
  },
}

const STATS: WafStats = {
  today: 37,
  total: 1234,
  last_hour: 5,
  by_rule: [
    ['signature', 21],
    ['ua', 9],
    ['method', 5],
    ['ext', 2],
  ],
  top_ips: [
    ['203.0.113.9', 30],
    ['198.51.100.23', 12],
    ['192.0.2.44', 9],
    ['198.51.100.7', 7],
    ['203.0.113.51', 6],
    ['192.0.2.18', 5],
    ['198.51.100.99', 4],
    ['203.0.113.200', 3],
    ['192.0.2.155', 2],
    ['198.51.100.3', 1],
  ],
  top_paths: [
    { host: 'shop.example', path: '/admin', rule: 'uri', count: 12 },
    { host: 'api.example', path: '/wp-login.php', rule: 'signature', count: 8 },
    { host: 'shop.example', path: '/.env', rule: 'path', count: 5 },
  ],
  trend_24h: [0, 0, 1, 2, 3, 5, 8, 6, 4, 2, 1, 0, 1, 3, 7, 9, 12, 8, 4, 2, 1, 3, 2, 4],
}

const LOGS = {
  items: [
    {
      at: '2026-11-20T12:00:00+08:00',
      ip: '203.0.113.9',
      host: 'shop.example',
      request: 'GET /?id=1%20union%20select HTTP/1.1',
      status: 403,
      rule: 'signature',
      user_agent: 'Mozilla/5.0 (compatible; sqlmap/1.7.2#stable; https://sqlmap.org)',
    },
    {
      at: '2026-11-20T11:58:31Z',
      ip: '198.51.100.23',
      host: 'api.example',
      request: 'GET /admin HTTP/1.1',
      status: 403,
      rule: 'uri',
      user_agent: 'curl/8.0',
    },
    {
      at: '2026-11-20T11:57:02Z',
      ip: '203.0.113.9',
      host: 'shop.example',
      request: 'GET /.env HTTP/1.1',
      status: 403,
      rule: 'path',
      user_agent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36',
    },
  ],
  truncated: false,
}

const PREVIEW = {
  http: '# 由 ZaoBot 生成（WAF v1）\nmap $args $waf_args_hit { default 0; }\n',
  server: '# 由 ZaoBot 生成（WAF v1）\nif ($waf_args_hit) { return 403; }\n',
  ip_lists: '# 由 ZaoBot 生成（WAF v1）\ndeny 203.0.113.9;\n',
}

const APPLY_ERROR = {
  run: {
    id: 'run_waf_apply_failed',
    playbook_id: 'waf_apply',
    status: 'failed',
    dry_run: false,
    report: [
      { name: '写入 http.conf', status: 'ok' },
      { name: 'nginx_test', status: 'failed', error: 'nginx: [emerg] unknown directive "map"' },
    ],
  },
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function statusWith(patch: Partial<WafStatusResponse>, settings?: WafSettings): WafStatusResponse {
  return { ...clone(ON), ...patch, settings: clone(settings || (patch.settings as WafSettings) || SETTINGS) }
}

function okRun(id: string, status = 'ok') {
  return { id: 'run_' + id, playbook_id: id, status, dry_run: false, report: [{ name: 'nginx_test', status: 'ok' }] }
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST' | 'PUT'
  path: string
  body?: Record<string, unknown>
  query?: Record<string, unknown>
  options?: Record<string, unknown>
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
      const call: Call = { method: 'GET', path, query: options.query, options: options as Record<string, unknown> }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, body?: Record<string, unknown>, options?: Record<string, unknown>) => {
      const call: Call = { method: 'POST', path, body, options }
      calls.push(call)
      return invoke(call)
    },
    put: (path: string, body?: Record<string, unknown>, options?: Record<string, unknown>) => {
      const call: Call = { method: 'PUT', path, body, options }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /waf': () => clone(ON),
    'GET /waf/stats': () => clone(STATS),
    'GET /waf/logs': () => clone(LOGS),
    'PUT /waf/settings': (call) => ({ settings: clone(call.body), preview: clone(PREVIEW) }),
    'POST /waf/apply': () => ({ run: okRun('waf_apply') }),
    'POST /waf/disable': () => ({ run: okRun('waf_disable') }),
    'POST /waf/ban': () => ({ run: okRun('fail2ban_ban') }),
    'POST /playbooks/fail2ban_unban/run': () => ({ run: okRun('fail2ban_unban') }),
  }
}

function LocationProbe() {
  const location = useLocation()
  return <div data-testid="location">{location.pathname + location.search}</div>
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  const reauth = { ask: vi.fn(async () => 'waf-current-pw' as string | null) }
  const services = { status: 'authed', api: fake.api, runs: createRuns({ api: fake.api }), reauth }
  env.services = services
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 }, mutations: { retry: false } },
  })
  function renderPage(initial = '/security/waf') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/security" element={<SecurityPage />} />
            <Route path="/security/:section" element={<SecurityPage />} />
            <Route path="/env" element={<div>环境页</div>} />
          </Routes>
          <LocationProbe />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage, reauth }
}

function callsTo(calls: Call[], method: 'GET' | 'POST' | 'PUT', path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

function logCalls(calls: Call[]) {
  return calls.filter((call) => call.method === 'GET' && call.path === '/waf/logs')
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
  try {
    delete (navigator as { clipboard?: unknown }).clipboard
  } catch {
    /* ignore */
  }
})

async function mountWaf(overrides: Record<string, Handler> = {}, initial = '/security/waf') {
  const fake = setup(overrides)
  fake.renderPage(initial)
  await screen.findByRole('tab', { name: '总览' })
  return fake
}

async function confirmCurrent(title: string, label: string, user = userEvent.setup()) {
  const dialog = await screen.findByRole('dialog', { name: title })
  await user.click(within(dialog).getByRole('button', { name: label }))
  return dialog
}

/* ============================================================
 * 纯函数
 * ============================================================ */

describe('WAF 纯函数', () => {
  it('二级页签顺序与非法值回落', () => {
    expect(WAF_TABS.map((tab) => tab.id)).toEqual(['overview', 'settings', 'ip', 'logs'])
    expect(WAF_TABS.map((tab) => tab.label)).toEqual(['总览', '防护设置', 'IP 黑白名单', '拦截日志'])
    expect(normalizeWafTab('settings')).toBe('settings')
    expect(normalizeWafTab('ip')).toBe('ip')
    expect(normalizeWafTab('logs')).toBe('logs')
    expect(normalizeWafTab('nope')).toBe('overview')
    expect(normalizeWafTab(undefined)).toBe('overview')
  })

  it('状态组合只由 nginx_adopted / enabled / applied 决定', () => {
    expect(wafStatusKey({ nginx_adopted: false, enabled: false, applied: false })).toBe('unmanaged')
    expect(wafStatusKey({ nginx_adopted: true, enabled: false, applied: false })).toBe('disabled')
    expect(wafStatusKey({ nginx_adopted: true, enabled: false, applied: true })).toBe('disabled')
    expect(wafStatusKey({ nginx_adopted: true, enabled: true, applied: false })).toBe('pending')
    expect(wafStatusKey({ nginx_adopted: true, enabled: true, applied: true })).toBe('enabled')
    expect(wafStatusInfo({ nginx_adopted: true, enabled: true, applied: false }).label).toBe('未应用')
    expect(wafStatusDetail({ nginx_adopted: true, enabled: false, applied: true })).toContain('旧的拦截配置仍在磁盘上')
    expect(wafStatusDetail({ nginx_adopted: true, enabled: true, applied: false })).toContain('还没应用到 nginx')
  })

  it('默认设置与 WafSettings::default 对齐', () => {
    const form = defaultWafSettings()
    expect(form.enabled).toBe(false)
    expect(form.rate).toEqual({ enabled: true, rps: '20', burst: '40', conn: '50' })
    expect(form.allow_methods).toEqual(['GET', 'POST', 'HEAD'])
    expect(form.block_empty_ua).toBe(true)
    expect(form.rules.map((rule) => rule.id)).toEqual(['sqli', 'xss', 'lfi', 'rce', 'scanner', 'sensitive'])
    expect(form.rules.every((rule) => rule.enabled && rule.pattern === '')).toBe(true)
    expect(form.http.max_body_bytes).toBe('10485760')
    expect(form.block_log_max_bytes).toBe('10485760')
    expect(form.block_log_keep).toBe('7')
    expect(wafFormToSettings(form).http).toEqual({ body_timeout: 30, header_timeout: 30, max_body_bytes: 10 * 1024 * 1024 })
    expect(wafFormToSettings(form).block_log_max_bytes).toBe(10 * 1024 * 1024)
    expect(wafFormToSettings(form).block_log_keep).toBe(7)
  })

  it('设置转表单再转请求体是逐字段往返', () => {
    const form = wafFormFromSettings(SETTINGS)
    expect(form.rate.rps).toBe('30')
    expect(form.blocked_uas).toBe('nikto\nmasscan')
    expect(form.custom_rules[0].pattern).toBe('/admin')
    expect(wafFormToSettings(form)).toEqual(SETTINGS)
  })

  it('数字范围在前端挡下', () => {
    const base = defaultWafSettings()
    const cases: Array<[Partial<WafForm>, string]> = [
      [{ rate: { ...base.rate, rps: '0' } }, 'rps 必须在 1–10000 之间'],
      [{ rate: { ...base.rate, burst: '10001' } }, 'burst 必须在 0–10000 之间'],
      [{ rate: { ...base.rate, conn: '1001' } }, 'conn 必须在 0–1000 之间'],
      [{ http: { ...base.http, body_timeout: '4' } }, '请求体超时 必须在 5–120 之间'],
      [{ http: { ...base.http, header_timeout: '121' } }, '请求头超时 必须在 5–120 之间'],
      [{ http: { ...base.http, max_body_bytes: '1023' } }, '最大请求体 必须在 1024–104857600 之间'],
      [{ block_log_max_bytes: '1048575' }, '拦截日志上限 必须在 1048576–104857600 之间'],
      [{ block_log_max_bytes: '104857601' }, '拦截日志上限 必须在 1048576–104857600 之间'],
      [{ block_log_keep: '0' }, '保留份数 必须在 1–10 之间'],
      [{ block_log_keep: '11' }, '保留份数 必须在 1–10 之间'],
    ]
    for (const [patch, message] of cases) {
      const checked = validateWafForm({ ...base, ...patch })
      expect(checked.valid, message).toBe(false)
      expect(Object.values(checked.errors).some((text) => text.includes(message)), JSON.stringify(checked.errors)).toBe(true)
      expect(checked.payload).toBeNull()
    }
  })

  it('方法全关、空模式与超长行都被挡下', () => {
    const base = defaultWafSettings()
    expect(validateWafForm({ ...base, allow_methods: [] }).errors.allow_methods).toBe('至少要允许一种 HTTP 方法')
    expect(validateWafForm({
      ...base,
      custom_rules: [{ id: 'c1', name: 'x', target: 'args', pattern: '  ', enabled: true }],
    }).errors['custom_rules.0.pattern']).toBe('模式不能为空')
    expect(validateWafForm({ ...base, blocked_uas: 'a'.repeat(513) }).errors.blocked_uas).toMatch(/512 字符/)
  })

  it('IP 名单的明显错误与上限', () => {
    expect(wafIpError('10.0.0.0/8')).toBeNull()
    expect(wafIpError('2001:db8::/32')).toBeNull()
    expect(wafIpError('999.1.1.1')).toMatch(/IPv4/)
    expect(wafIpError('1.2.3')).toMatch(/IPv4/)
    expect(wafIpError('10.0.0.0/33')).toMatch(/0–32/)
    expect(wafIpError('2001:db8::/129')).toMatch(/0–128/)
    expect(wafIpError('1/2/3')).toMatch(/一个 IP 或 CIDR/)
    expect(wafBanIpError('10.0.0.0/8')).toMatch(/单个 IP/)
    expect(wafBanIpError('203.0.113.9')).toBeNull()

    const tooMany = validateIpList(Array.from({ length: 501 }, (_item, index) => '10.0.0.' + (index % 250)).join('\n'))
    expect(tooMany.error).toMatch(/最多 500 条/)
  })

  it('应用确认文案列出规则数、IP 数与限流状态', () => {
    const text = wafApplyConfirmText(wafFormFromSettings(SETTINGS))
    expect(text).toContain('6 条启用规则')
    expect(text).toContain('2 条 IP 名单')
    expect(text).toContain('限流已开启')
    expect(text).toContain('reload nginx')
  })

  it('统计字段、24 桶、Top IP 与规则分布', () => {
    expect(wafTrend24h(STATS)).toEqual(STATS.trend_24h)
    expect(wafTrend24h({}).length).toBe(24)
    expect(wafTrend24h({ trend_24h: [1] }).length).toBe(24)
    expect(wafTrendRows(STATS).at(-1)).toMatchObject({ label: '当前小时', count: 4 })
    expect(wafRuleDist(STATS)[0]).toEqual({ rule: 'signature', count: 21, label: '签名规则' })
    expect(wafTopIps(STATS).length).toBe(10)
    expect(wafTopIps(STATS)[0].ip).toBe('203.0.113.9')
    expect(wafStatCards(ON, STATS).map((card) => card.value)).toEqual([37, 1234, 5, 2])
    expect(wafLogEmptyText({ applied: true })).toBe(WAF_LOG_EMPTY)
    expect(wafLogEmptyText({ applied: false })).toBe(WAF_LOG_NO_FILE)
  })

  it('Top 路径归一化：字段、规则标签与顺序保持', () => {
    const rows = wafTopPaths({
      top_paths: [
        { host: 'shop.example', path: '/admin', rule: 'uri', count: 12 },
        { host: 'api.example', path: '/wp-login.php', rule: 'signature', count: 8 },
        { host: 'shop.example', path: '/.env', rule: 'path', count: 3 },
      ],
    })
    expect(rows).toEqual([
      { host: 'shop.example', path: '/admin', rule: 'uri', count: 12, label: 'URI 规则' },
      { host: 'api.example', path: '/wp-login.php', rule: 'signature', count: 8, label: '签名规则' },
      { host: 'shop.example', path: '/.env', rule: 'path', count: 3, label: '敏感路径' },
    ])
  })

  it('Top 路径跳过空站点/空路径，非法次数归零且最多 10 条', () => {
    const rows = wafTopPaths({
      top_paths: [
        { host: '', path: '/a', rule: 'ua', count: 5 },
        { host: 'a.example', path: '', rule: 'ua', count: 5 },
        { host: 'a.example', path: '/b', rule: 'ua', count: -1 },
        { host: 'a.example', path: '/c', rule: 'ua', count: 2.5 },
        { host: 'a.example', path: '/d', rule: 'ua', count: 'abc' },
        { host: 'a.example', path: '/e' },
        null,
        ['a.example', '/f'],
        'x',
      ],
    })
    expect(rows.map((row) => [row.path, row.count, row.label])).toEqual([
      ['/b', 0, 'UA 规则'],
      ['/c', 0, 'UA 规则'],
      ['/d', 0, 'UA 规则'],
      ['/e', 0, '—'],
    ])
    const many = wafTopPaths({
      top_paths: Array.from({ length: 12 }, (_item, index) => ({
        host: 'h.example',
        path: '/p' + index,
        rule: 'ua',
        count: index,
      })),
    })
    expect(many).toHaveLength(10)
    expect(many.at(-1)?.path).toBe('/p9')
  })

  it('Top 路径空值与非数组返回空数组', () => {
    expect(wafTopPaths(null)).toEqual([])
    expect(wafTopPaths(undefined)).toEqual([])
    expect(wafTopPaths({})).toEqual([])
    expect(wafTopPaths({ top_paths: null })).toEqual([])
    expect(wafTopPaths({ top_paths: 'x' })).toEqual([])
    expect(wafTopPaths({ top_paths: { host: 'a.example', path: '/a' } })).toEqual([])
  })

  it('UA 截断保留短文本，长文本加省略号', () => {
    expect(truncateUa('curl/8.0')).toBe('curl/8.0')
    const cut = truncateUa('Mozilla/5.0 ' + 'x'.repeat(80), 20)
    expect(cut.length).toBe(20)
    expect(cut.endsWith('…')).toBe(true)
  })

  it('日志筛选、规则选项、名单计数与表单编辑', () => {
    expect(defaultWafLogFilters()).toEqual({ lines: '200', rule: '', ip: '', status: '' })
    expect(normalizeWafLogFilters({ lines: '9999', ip: ' 1.2.3.4 ' })).toEqual({ lines: '200', rule: '', ip: '1.2.3.4', status: '' })
    expect(wafLogStatusMatch(403, '403')).toBe(true)
    expect(wafLogStatusMatch(404, '4xx')).toBe(true)
    expect(wafLogStatusMatch(503, '4xx')).toBe(false)
    expect(wafLogStatusMatch(503, '')).toBe(true)
    const options = wafLogRuleOptions(SETTINGS)
    expect(options[0]).toEqual({ value: '', label: '全部规则' })
    expect(options.some((option) => option.label === '后台扫描')).toBe(true)
    expect(wafListCounts(wafFormFromSettings(SETTINGS))).toEqual({ whitelist: 1, blacklist: 1, total: 2 })
    expect(wafEnabledRuleCount(wafFormFromSettings(SETTINGS))).toBe(6)
    expect(wafIpCount(wafFormFromSettings(SETTINGS))).toBe(2)

    const added = addWafCustomRule(defaultWafSettings())
    expect(added.form.custom_rules[0].id).toBe('custom-1')
    expect(added.form.custom_rules[0].enabled).toBe(true)
  })

  it('自动封禁文案：由 fail2ban 的 zaobot-waf jail 执行，面板不自行封禁', () => {
    expect(WAF_AUTO_BAN_TEXT).toContain('fail2ban')
    expect(WAF_AUTO_BAN_TEXT).toContain('zaobot-waf')
    expect(WAF_AUTO_BAN_TEXT).toContain('面板不自行封禁')
    expect(WAF_AUTO_BAN_TEXT).not.toContain('每 60 秒汇总')
    expect(WAF_BOUNDARY_TEXT).toContain(WAF_AUTO_BAN_TEXT)
  })

  it('旧设置没有 exempt_uris 时误报豁免为空', () => {
    const old = clone(SETTINGS)
    delete old.exempt_uris
    expect(wafFormFromSettings(old).exemptions).toEqual([])
    expect(wafFormFromSettings({}).exemptions).toEqual([])
    expect(wafFormFromSettings(null).exemptions).toEqual([])
  })

  it('误报豁免往返：逐字段一致，首尾空白被 trim', () => {
    const settings = clone(SETTINGS)
    settings.exempt_uris = [
      { host: ' example.com ', path: ' /api/webhook ', match_kind: 'prefix' },
      { host: '', path: '/healthz', match_kind: 'exact' },
    ]
    const form = wafFormFromSettings(settings)
    expect(form.exemptions).toEqual([
      { host: ' example.com ', path: ' /api/webhook ', match_kind: 'prefix' },
      { host: '', path: '/healthz', match_kind: 'exact' },
    ])
    expect(wafFormToSettings(form).exempt_uris).toEqual([
      { host: 'example.com', path: '/api/webhook', match_kind: 'prefix' },
      { host: '', path: '/healthz', match_kind: 'exact' },
    ])
    settings.exempt_uris = [{ host: '', path: '/x', match_kind: 'nope' }]
    expect(wafFormFromSettings(settings).exemptions[0].match_kind).toBe('exact')
  })

  it('误报豁免路径校验：必须 / 开头、不含查询串与空白', () => {
    const base = defaultWafSettings()
    const pathError = (path: string) => validateWafForm({
      ...base,
      exemptions: [{ host: '', path, match_kind: 'exact' }],
    }).errors['exemptions.0.path']
    expect(pathError('')).toBe('路径不能为空')
    expect(pathError('api/webhook')).toContain('/ 开头')
    expect(pathError('/api/webhook?x=1')).toContain('?')
    expect(pathError('/api webhook')).toContain('空白')
    expect(pathError('/' + 'a'.repeat(512))).toContain('512')
    expect(pathError('/api/webhook')).toBeUndefined()
  })

  it('误报豁免站点校验：大写、端口、通配符与连续点都报错', () => {
    const base = defaultWafSettings()
    const hostError = (host: string) => validateWafForm({
      ...base,
      exemptions: [{ host, path: '/x', match_kind: 'exact' }],
    }).errors['exemptions.0.host']
    for (const host of ['Example.com', 'example.com:443', '*', 'a..b', '.example.com', 'example.com.']) {
      expect(hostError(host), host).toBeTruthy()
    }
    expect(hostError('')).toBeUndefined()
    expect(hostError('api.example.com')).toBeUndefined()
  })

  it('误报豁免前缀匹配拒绝根路径，精确匹配允许', () => {
    const base = defaultWafSettings()
    const prefix = validateWafForm({
      ...base,
      exemptions: [{ host: '', path: '/', match_kind: 'prefix' }],
    })
    expect(prefix.valid).toBe(false)
    expect(prefix.errors['exemptions.0.path']).toContain('整站关闭 WAF')
    const exact = validateWafForm({
      ...base,
      exemptions: [{ host: '', path: '/', match_kind: 'exact' }],
    })
    expect(exact.valid).toBe(true)
  })

  it('误报豁免拒绝重复与超过 50 条', () => {
    const base = defaultWafSettings()
    const dup = validateWafForm({
      ...base,
      exemptions: [
        { host: 'example.com', path: '/hook', match_kind: 'prefix' },
        { host: 'example.com', path: '/hook', match_kind: 'prefix' },
      ],
    })
    expect(dup.errors['exemptions.1.path']).toBe('与前面的豁免重复')
    const many = validateWafForm({
      ...base,
      exemptions: Array.from({ length: WAF_MAX_EXEMPTIONS + 1 }, (_item, index) => ({
        host: '',
        path: '/p' + index,
        match_kind: 'exact' as const,
      })),
    })
    expect(many.errors.exemptions).toBe('误报豁免最多 50 条')
    expect(many.valid).toBe(false)
    const limit = validateWafForm({
      ...base,
      exemptions: Array.from({ length: WAF_MAX_EXEMPTIONS }, (_item, index) => ({
        host: '',
        path: '/p' + index,
        match_kind: 'exact' as const,
      })),
    })
    expect(limit.valid).toBe(true)
  })

  it('误报豁免 helpers 不修改原对象，达到上限后添加不变', () => {
    const base = defaultWafSettings()
    const added = addWafExemption(base)
    expect(base.exemptions).toEqual([])
    expect(added.exemptions).toHaveLength(1)
    const updated = updateWafExemption(added, 0, { path: '/api/x', match_kind: 'prefix' })
    expect(added.exemptions[0]).toEqual({ host: '', path: '', match_kind: 'exact' })
    expect(updated.exemptions[0]).toEqual({ host: '', path: '/api/x', match_kind: 'prefix' })
    const removed = removeWafExemption(updated, 0)
    expect(updated.exemptions).toHaveLength(1)
    expect(removed.exemptions).toEqual([])
    expect(wafExemptionCount(base)).toBe(0)
    expect(wafExemptionCount(undefined)).toBe(0)
    const full = {
      ...base,
      exemptions: Array.from({ length: WAF_MAX_EXEMPTIONS }, () => ({
        host: '',
        path: '/x',
        match_kind: 'exact' as const,
      })),
    }
    expect(addWafExemption(full)).toBe(full)
    expect(wafExemptionCount(full)).toBe(WAF_MAX_EXEMPTIONS)
  })
})

/* ============================================================
 * 总览
 * ============================================================ */

describe('WAF 总览', () => {
  it('已启用：状态卡、能力边界固定可见、没有 include 提示', async () => {
    await mountWaf()
    const card = screen.getByText('WAF 防火墙', { selector: '[data-slot="card-title"]' }).closest('[data-slot="card"]') as HTMLElement
    expect(within(card).getAllByText('已启用').length).toBeGreaterThan(0)
    expect(within(card).getByText('配置已写入并 reload 过 nginx。')).toBeInTheDocument()
    expect(screen.getByText(/原生 nginx 规则：不检查 POST body/)).toHaveTextContent('私网 IP 永不自动封禁')
    expect(screen.queryByText('应用配置时会自动写入 include（00-zaobot.conf），不需要手工编辑。')).toBeNull()
    expect(screen.queryByTitle(/POST body/)).toBeNull()
    expect(WAF_BOUNDARY_TEXT).toContain('zaobot-waf')
  })

  it('未启用：显示未启用、include 提示与启用按钮', async () => {
    await mountWaf({ 'GET /waf': () => clone(OFF) })
    const card = screen.getByText('WAF 防火墙', { selector: '[data-slot="card-title"]' }).closest('[data-slot="card"]') as HTMLElement
    expect(within(card).getAllByText('未启用').length).toBeGreaterThan(0)
    expect(within(card).getByText('应用配置时会自动写入 include（00-zaobot.conf），不需要手工编辑。')).toBeInTheDocument()
    expect(within(card).getByRole('button', { name: '启用…' })).toBeInTheDocument()
    expect(within(card).getByRole('button', { name: '应用配置…' })).toBeInTheDocument()
  })

  it('已启用但 applied=false 显示未应用', async () => {
    await mountWaf({ 'GET /waf': () => statusWith({ applied: false, include_present: false }) })
    const card = screen.getByText('WAF 防火墙', { selector: '[data-slot="card-title"]' }).closest('[data-slot="card"]') as HTMLElement
    expect(within(card).getAllByText('未应用').length).toBeGreaterThan(0)
    expect(within(card).getByText('设置已启用，但配置还没应用到 nginx。')).toBeInTheDocument()
    expect(within(card).queryByRole('button', { name: '启用…' })).toBeNull()
    expect(within(card).getByRole('button', { name: '停用…' })).toBeInTheDocument()
  })

  it('设置已关闭但旧配置还在时解释中性配置', async () => {
    await mountWaf({ 'GET /waf': () => statusWith({ enabled: false, applied: true, include_present: true }) })
    expect(screen.getByText(/旧的拦截配置仍在磁盘上/)).toBeInTheDocument()
  })

  it('未纳管 nginx：整页 Empty、不取统计、按钮去环境页', async () => {
    const fake = setup({
      'GET /waf': () => statusWith({ nginx_adopted: false, enabled: false, applied: false }),
    })
    fake.renderPage()
    expect(await screen.findByText('WAF 需要先纳管 nginx')).toBeInTheDocument()
    expect(screen.queryByText('WAF 防火墙', { selector: '[data-slot="card-title"]' })).toBeNull()
    expect(screen.queryByRole('tab', { name: '总览' })).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/waf/stats')).toHaveLength(0)
    expect(screen.getByText(/私网 IP 永不自动封禁/)).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '去环境页纳管 nginx' }))
    expect(screen.getByTestId('location')).toHaveTextContent('/env')
  })

  it('四张读数卡来自 stats 与 coverage，挂载各取一次', async () => {
    const fake = await mountWaf()
    await screen.findByText('今日拦截')
    const cards = screen.getByRole('list', { name: 'WAF 拦截统计' })
    expect(within(cards).getAllByRole('listitem').map((item) => item.textContent)).toEqual([
      '今日拦截37', '累计拦截1234', '最近 1 小时5', '受保护站点数2',
    ])
    expect(callsTo(fake.calls, 'GET', '/waf')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/waf/stats')).toHaveLength(1)
  })

  it('24 小时趋势图 aria-label 写明总量与峰值', async () => {
    await mountWaf()
    expect(await screen.findByRole('img', { name: '24 小时拦截趋势：共 88 次，峰值 12 次' })).toBeInTheDocument()
  })

  it('攻击类型分布与 Top IP 表都来自 stats', async () => {
    await mountWaf()
    expect(await screen.findByRole('img', { name: /攻击类型分布：签名规则 21 次/ })).toBeInTheDocument()
    const table = screen.getByRole('table', { name: '拦截次数最多的 IP' })
    expect(within(table).getAllByRole('row')).toHaveLength(11)
    expect(within(table).getByText('203.0.113.9')).toBeInTheDocument()
    expect(within(table).getAllByRole('button', { name: '封禁' })).toHaveLength(10)
  })

  it('Top 路径表展示站点、路径、规则 label 与次数', async () => {
    await mountWaf()
    expect(await screen.findByText('/wp-login.php')).toBeInTheDocument()
    const table = screen.getByRole('table', { name: '拦截次数最多的路径' })
    expect(within(table).getAllByRole('columnheader').map((cell) => cell.textContent)).toEqual([
      '站点', '路径', '规则', '拦截次数',
    ])
    const rows = within(table).getAllByRole('row').slice(1)
    expect(rows.map((row) => row.textContent)).toEqual([
      'shop.example/adminURI 规则12',
      'api.example/wp-login.php签名规则8',
      'shop.example/.env敏感路径5',
    ])

    const title = screen.getByText(/Top 路径/, { selector: '[data-slot="card-title"]' })
    const card = title.closest('[data-slot="card"]') as HTMLElement
    expect(within(card).getByText(/路径已去掉查询串/)).toHaveTextContent('误报豁免')
    expect(title).toHaveTextContent('Top 10')
  })

  it('统计为空时 Top 路径显示空态', async () => {
    const fake = await mountWaf({
      'GET /waf/stats': () => ({ today: 0, total: 0, last_hour: 0, by_rule: [], top_ips: [], top_paths: [], trend_24h: [] }),
    })
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/waf/stats')).toHaveLength(1))
    const table = screen.getByRole('table', { name: '拦截次数最多的路径' })
    expect(within(table).getByText('还没有拦截记录。')).toBeInTheDocument()
    expect(within(table).getAllByRole('row')).toHaveLength(2)
  })

  it('站点覆盖抽屉列出受保护/未保护并复制 include 行', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    await mountWaf()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '站点覆盖…' }))
    const drawer = await screen.findByRole('dialog', { name: '站点覆盖' })
    for (const text of ['shop.example', 'api.example', 'old.example', 'blog.example', 'include /var/lib/zaobot/waf/server.conf;']) {
      expect(within(drawer).getAllByText(text).length).toBeGreaterThan(0)
    }
    /* userEvent.setup 会替换 navigator.clipboard 为自己的桩；在点击前换回
     * 我们的 mock，才能断言写入了哪一行。 */
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
    fireEvent.click(within(drawer).getAllByRole('button', { name: '复制 include 行' })[0])
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('include /var/lib/zaobot/waf/server.conf;'))
    expect(within(drawer).getByText('已复制')).toBeInTheDocument()
  })

  it('刷新统计重新请求 /waf/stats', async () => {
    const fake = await mountWaf()
    await screen.findByText('今日拦截')
    const user = userEvent.setup()
    const before = callsTo(fake.calls, 'GET', '/waf/stats').length
    await user.click(screen.getByRole('button', { name: '刷新统计' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/waf/stats')).toHaveLength(before + 1))
  })

  it('settings_error 用固定 Banner 展示', async () => {
    await mountWaf({ 'GET /waf': () => statusWith({ settings_error: 'waf.settings 无法解析，已回落默认值' }) })
    expect(screen.getByText('WAF 设置无法读取')).toBeInTheDocument()
    expect(screen.getByText('waf.settings 无法解析，已回落默认值')).toBeInTheDocument()
  })

  it('fail2ban 未安装展示安装命令', async () => {
    await mountWaf({ 'GET /waf': () => clone(OFF) })
    expect(screen.getAllByText('自动封禁（fail2ban）').length).toBeGreaterThan(0)
    expect(screen.getAllByText('未安装').length).toBeGreaterThan(0)
    expect(screen.getByText(WAF_F2B_INSTALL_HINT)).toBeInTheDocument()
  })

  it('总览的封禁列表可解封（解封走 fail2ban_unban）', async () => {
    const payload = clone(ON)
    payload.fail2ban!.banned!.waf = ['203.0.113.9']
    const fake = await mountWaf({ 'GET /waf': () => clone(payload) })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '解封' }))
    await confirmCurrent('解封 IP 203.0.113.9', '解封', user)
    const runs = callsTo(fake.calls, 'POST', '/playbooks/fail2ban_unban/run')
    expect(runs).toHaveLength(1)
    expect(runs[0].body).toMatchObject({ params: { jail: 'waf', ip: '203.0.113.9' }, dry_run: false })
    expect(env.toast.success).toHaveBeenCalledWith('已解封 203.0.113.9')
  })
})

/* ============================================================
 * 启用 / 停用 / 应用
 * ============================================================ */

describe('WAF 启停与应用', () => {
  it('启用：确认写明 reload，先 PUT enabled=true 再 POST apply', async () => {
    const fake = await mountWaf({ 'GET /waf': () => clone(OFF) })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用…' }))
    const dialog = await screen.findByRole('dialog', { name: '启用 WAF' })
    expect(dialog.textContent).toContain('reload nginx')
    await user.click(within(dialog).getByRole('button', { name: '启用' }))
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].body?.enabled).toBe(true)
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].options).toBeUndefined()
    expect(callsTo(fake.calls, 'POST', '/waf/apply')).toHaveLength(1)
    expect(callsTo(fake.calls, 'POST', '/waf/apply')[0].options).toEqual({ timeoutMs: 0 })
    const paths = fake.calls.map((call) => call.method + ' ' + call.path)
    expect(paths.lastIndexOf('PUT /waf/settings')).toBeLessThan(paths.indexOf('POST /waf/apply'))
    expect(env.toast.success).toHaveBeenCalledWith('WAF 已启用并重载 nginx')
  })

  it('停用：先 PUT enabled=false 再 POST disable', async () => {
    const fake = await mountWaf()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '停用…' }))
    const dialog = await screen.findByRole('dialog', { name: '停用 WAF' })
    expect(dialog.textContent).toContain('reload nginx')
    await user.click(within(dialog).getByRole('button', { name: '停用' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/waf/disable')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].body?.enabled).toBe(false)
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].options).toBeUndefined()
    expect(callsTo(fake.calls, 'POST', '/waf/disable')[0].options).toEqual({ timeoutMs: 0 })
    const paths = fake.calls.map((call) => call.method + ' ' + call.path)
    expect(paths.lastIndexOf('PUT /waf/settings')).toBeLessThan(paths.indexOf('POST /waf/disable'))
    expect(env.toast.success).toHaveBeenCalledWith('WAF 已停用并重载 nginx')
  })

  it('应用配置只 POST apply，不写设置', async () => {
    const fake = await mountWaf()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '应用配置…' }))
    const dialog = await screen.findByRole('dialog', { name: '应用 WAF 配置' })
    expect(dialog.textContent).toContain('已保存的设置')
    await user.click(within(dialog).getByRole('button', { name: '应用' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/waf/apply')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/waf/apply')[0].body).toEqual({ password: 'waf-current-pw' })
    expect(callsTo(fake.calls, 'POST', '/waf/apply')[0].options).toEqual({ timeoutMs: 0 })
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
    expect(env.toast.success).toHaveBeenCalledWith('已应用并重载 nginx')
  })

  it('应用失败展示失败步骤原文，不显示成功 toast', async () => {
    const fake = await mountWaf({ 'POST /waf/apply': () => clone(APPLY_ERROR) })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '应用配置…' }))
    await confirmCurrent('应用 WAF 配置', '应用', user)
    expect(await screen.findByText(/nginx_test：nginx: \[emerg\] unknown directive "map"/)).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/waf/apply')[0].options).toEqual({ timeoutMs: 0 })
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('启用失败时标题为启用失败，不显示成功 toast', async () => {
    await mountWaf({
      'GET /waf': () => clone(OFF),
      'POST /waf/apply': () => clone(APPLY_ERROR),
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用…' }))
    await confirmCurrent('启用 WAF', '启用', user)
    expect(await screen.findByText('启用失败')).toBeInTheDocument()
    expect(screen.getByText(/nginx_test：/)).toBeInTheDocument()
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('取消确认后不发任何写请求', async () => {
    const fake = await mountWaf({ 'GET /waf': () => clone(OFF) })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用…' }))
    await confirmCurrent('启用 WAF', '取消', user)
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
    expect(callsTo(fake.calls, 'POST', '/waf/apply')).toHaveLength(0)
  })

  it('启用时取消再认证：不写设置、不发 apply', async () => {
    const fake = await mountWaf({ 'GET /waf': () => clone(OFF) })
    fake.reauth.ask.mockResolvedValueOnce(null)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '启用…' }))
    await confirmCurrent('启用 WAF', '启用', user)
    await waitFor(() => expect(fake.reauth.ask).toHaveBeenCalledTimes(1))
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
    expect(callsTo(fake.calls, 'POST', '/waf/apply')).toHaveLength(0)
  })

  it('应用配置时取消再认证：不 POST apply', async () => {
    const fake = await mountWaf()
    fake.reauth.ask.mockResolvedValueOnce(null)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '应用配置…' }))
    await confirmCurrent('应用 WAF 配置', '应用', user)
    await waitFor(() => expect(fake.reauth.ask).toHaveBeenCalledTimes(1))
    expect(callsTo(fake.calls, 'POST', '/waf/apply')).toHaveLength(0)
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
  })
})

/* ============================================================
 * 防护设置
 * ============================================================ */

async function settingsView(overrides: Record<string, Handler> = {}, status = ON) {
  const fake = setup({ ...overrides, 'GET /waf': overrides['GET /waf'] || (() => clone(status)) })
  fake.renderPage('/security/waf?waf=settings')
  await screen.findByLabelText('速率 rps')
  const user = userEvent.setup()
  return { fake, user }
}

function saveButton() {
  return screen.getAllByRole('button', { name: '保存' })[0]
}

describe('WAF 防护设置', () => {
  it('表单初值来自服务端设置', async () => {
    await settingsView()
    expect(screen.getByLabelText('速率 rps')).toHaveValue(30)
    expect(screen.getByLabelText('突发 burst')).toHaveValue(60)
    expect(screen.getByLabelText('并发连接 conn')).toHaveValue(40)
    expect(screen.getByLabelText('请求体超时（秒）')).toHaveValue(30)
    expect(screen.getByLabelText('请求头超时（秒）')).toHaveValue(20)
    expect(screen.getByLabelText('最大请求体（字节）')).toHaveValue(1048576)
    expect(screen.getByLabelText('单份上限（字节）')).toHaveValue(10485760)
    expect(screen.getByLabelText('保留份数')).toHaveValue(7)
    expect(screen.getByText(/下调份数不会立即删除既有副本/)).toBeInTheDocument()
    expect(screen.getByRole('switch', { name: '启用 WAF' })).toHaveAttribute('aria-checked', 'true')
    const checks = WAF_METHODS.map((method) => screen.getByRole('checkbox', { name: method }))
    expect(checks.filter((node) => node.getAttribute('aria-checked') === 'true').map((node) => node.getAttribute('aria-label') || node.id)).toHaveLength(4)
  })

  it('未保存过的实例回显默认值', async () => {
    await settingsView({}, OFF)
    expect(screen.getByLabelText('速率 rps')).toHaveValue(20)
    expect(screen.getByLabelText('突发 burst')).toHaveValue(40)
    expect(screen.getByLabelText('并发连接 conn')).toHaveValue(50)
    expect(screen.getByLabelText('敏感路径')).toHaveValue('/server-status\n/server-info')
    expect(screen.getAllByText('SQL 注入').length).toBeGreaterThan(0)
    expect(screen.getByRole('switch', { name: '拦截空 UA' })).toHaveAttribute('aria-checked', 'true')
  })

  it('六个内置规则都显示名称与说明', async () => {
    await settingsView()
    for (const text of ['SQL 注入', 'XSS', '文件包含/穿越', '命令执行', '扫描器 UA', '敏感文件']) {
      expect(screen.getAllByText(text).length).toBeGreaterThan(0)
    }
    expect(screen.getByText(/查询串里的 union select/)).toBeInTheDocument()
    expect(screen.getByRole('switch', { name: '命令执行' })).toHaveAttribute('aria-checked', 'false')
  })

  it('修改数字后保存，PUT body 逐字段完整提交', async () => {
    const { fake, user } = await settingsView()
    const rps = screen.getByLabelText('速率 rps')
    await user.clear(rps)
    await user.type(rps, '35')
    await user.click(saveButton())
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    const expected = { ...clone(SETTINGS), rate: { ...clone(SETTINGS.rate!), rps: 35 } }
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].body).toEqual(expected)
    expect(callsTo(fake.calls, 'POST', '/waf/apply')).toHaveLength(0)
  })

  it('轮转设置进入 PUT body', async () => {
    const { fake, user } = await settingsView()
    const max = screen.getByLabelText('单份上限（字节）')
    await user.clear(max)
    await user.type(max, '20971520')
    const keep = screen.getByLabelText('保留份数')
    await user.clear(keep)
    await user.type(keep, '10')
    await user.click(saveButton())
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    const body = callsTo(fake.calls, 'PUT', '/waf/settings')[0].body
    expect(body?.block_log_max_bytes).toBe(20 * 1024 * 1024)
    expect(body?.block_log_keep).toBe(10)
  })

  it('保存后展示后端返回的正则提示，且不阻断保存', async () => {
    const { fake, user } = await settingsView({
      'PUT /waf/settings': (call) => ({
        settings: clone(call.body),
        preview: clone(PREVIEW),
        warnings: ['custom_rules[0]：疑似嵌套量词 `(a+)+`：可能造成灾难性回溯（ReDoS）'],
      }),
    })
    await user.click(saveButton())
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    expect(await screen.findByText(/疑似嵌套量词/)).toBeInTheDocument()
    expect(screen.getByText(/不阻断保存/)).toBeInTheDocument()
  })

  it('rps 越界在前端拦下，不发 PUT', async () => {
    const { fake, user } = await settingsView()
    const rps = screen.getByLabelText('速率 rps')
    await user.clear(rps)
    await user.type(rps, '0')
    await user.click(saveButton())
    expect(await screen.findByText('rps 必须在 1–10000 之间')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
  })

  it('限流三项与请求限制越界都按字段提示', async () => {
    const { fake, user } = await settingsView()
    for (const [label, value] of [
      ['突发 burst', '10001'],
      ['并发连接 conn', '1001'],
      ['请求体超时（秒）', '4'],
      ['请求头超时（秒）', '121'],
      ['最大请求体（字节）', '1023'],
    ] as const) {
      const input = screen.getByLabelText(label)
      await user.clear(input)
      await user.type(input, value)
    }
    await user.click(saveButton())
    for (const text of ['burst 必须在 0–10000 之间', 'conn 必须在 0–1000 之间', '请求体超时 必须在 5–120 之间', '请求头超时 必须在 5–120 之间', '最大请求体 必须在 1024–104857600 之间']) {
      expect(await screen.findByText(text)).toBeInTheDocument()
    }
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
  })

  it('方法全部取消时拒绝保存', async () => {
    const { fake, user } = await settingsView()
    for (const label of ['GET', 'POST', 'HEAD', 'PUT']) {
      await user.click(screen.getByRole('checkbox', { name: label }))
    }
    await user.click(saveButton())
    expect(await screen.findByText('至少要允许一种 HTTP 方法')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
  })

  it('UA / 路径 / 扩展名按行转数组提交', async () => {
    const { fake, user } = await settingsView()
    const uas = screen.getByLabelText('UA 黑名单')
    await user.clear(uas)
    await user.type(uas, 'nikto\nmasscan\nzgrab')
    const paths = screen.getByLabelText('敏感路径')
    await user.clear(paths)
    await user.type(paths, '/server-status\n/.env\n/admin')
    const exts = screen.getByLabelText('危险扩展名')
    await user.clear(exts)
    await user.type(exts, '.bak\n.sql\n.old')
    await user.click(saveButton())
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    const body = callsTo(fake.calls, 'PUT', '/waf/settings')[0].body
    expect(body?.blocked_uas).toEqual(['nikto', 'masscan', 'zgrab'])
    expect(body?.sensitive_paths).toEqual(['/server-status', '/.env', '/admin'])
    expect(body?.blocked_exts).toEqual(['.bak', '.sql', '.old'])
  })

  it('内置规则开关进入 PUT body', async () => {
    const { fake, user } = await settingsView()
    await user.click(screen.getByRole('switch', { name: '命令执行' }))
    expect(screen.getByRole('switch', { name: '命令执行' })).toHaveAttribute('aria-checked', 'true')
    await user.click(saveButton())
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    const rules = callsTo(fake.calls, 'PUT', '/waf/settings')[0].body?.rules as Array<{ id: string; enabled: boolean }>
    expect(rules.find((rule) => rule.id === 'rce')?.enabled).toBe(true)
  })

  it('自定义规则可添加并进入 PUT body', async () => {
    const { fake, user } = await settingsView()
    await user.click(screen.getByRole('button', { name: '添加规则' }))
    expect(document.getElementById('waf-custom-name-1')).not.toBeNull()
    await user.type(document.getElementById('waf-custom-name-1') as HTMLInputElement, '后台入口')
    await user.selectOptions(document.getElementById('waf-custom-target-1') as HTMLSelectElement, 'uri')
    await user.type(document.getElementById('waf-custom-pattern-1') as HTMLInputElement, '/wp-login')
    await user.click(saveButton())
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    const custom = callsTo(fake.calls, 'PUT', '/waf/settings')[0].body?.custom_rules as Array<Record<string, unknown>>
    expect(custom).toHaveLength(2)
    expect(custom[1]).toEqual({ id: 'custom-2', name: '后台入口', target: 'uri', pattern: '/wp-login', enabled: true })
  })

  it('删除自定义规则后 PUT body 只剩其余规则', async () => {
    const { fake, user } = await settingsView()
    await user.click(screen.getByRole('button', { name: '删除自定义规则 1' }))
    await user.click(saveButton())
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].body?.custom_rules).toEqual([])
  })

  it('自定义规则到 50 条时添加按钮禁用', async () => {
    const settings = clone(SETTINGS)
    settings.custom_rules = Array.from({ length: 50 }, (_item, index) => ({
      id: 'c' + index,
      name: '规则 ' + index,
      target: 'args',
      pattern: 'x' + index,
      enabled: true,
    }))
    await settingsView({}, statusWith({}, settings))
    expect(screen.getByText('50 / 50')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '添加规则' })).toBeDisabled()
  })

  it('空模式在前端拦下，不发 PUT', async () => {
    const { fake, user } = await settingsView()
    await user.click(screen.getByRole('button', { name: '添加规则' }))
    await user.click(saveButton())
    expect(await screen.findByText('模式不能为空')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
  })

  it('误报豁免空态与添加', async () => {
    const { user } = await settingsView()
    expect(screen.getByText('还没有误报豁免。')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '添加豁免' }))
    expect(document.getElementById('waf-exempt-host-0')).not.toBeNull()
    expect(document.getElementById('waf-exempt-path-0')).not.toBeNull()
    expect(document.getElementById('waf-exempt-kind-0')).not.toBeNull()
    expect(screen.queryByText('还没有误报豁免。')).toBeNull()
  })

  it('误报豁免输入小写化，保存 body 带 exempt_uris', async () => {
    const { fake, user } = await settingsView()
    await user.click(screen.getByRole('button', { name: '添加豁免' }))
    const host = document.getElementById('waf-exempt-host-0') as HTMLInputElement
    await user.type(host, 'Example.COM')
    expect(host).toHaveValue('example.com')
    await user.type(document.getElementById('waf-exempt-path-0') as HTMLInputElement, '/api/x')
    await user.selectOptions(document.getElementById('waf-exempt-kind-0') as HTMLSelectElement, 'prefix')
    await user.click(saveButton())
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].body?.exempt_uris).toEqual([
      { host: 'example.com', path: '/api/x', match_kind: 'prefix' },
    ])
  })

  it('删除误报豁免后保存为空数组', async () => {
    const { fake, user } = await settingsView()
    await user.click(screen.getByRole('button', { name: '添加豁免' }))
    await user.click(screen.getByRole('button', { name: '删除豁免 1' }))
    expect(document.getElementById('waf-exempt-host-0')).toBeNull()
    expect(screen.getByText('还没有误报豁免。')).toBeInTheDocument()
    await user.click(saveButton())
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].body?.exempt_uris).toEqual([])
  })

  it('保存后预览默认折叠，三份配置都在，且不回填表单', async () => {
    const { user } = await settingsView({
      'PUT /waf/settings': (call) => ({
        settings: { ...clone(call.body), rate: { ...(call.body?.rate as Record<string, unknown>), rps: 999 } },
        preview: clone(PREVIEW),
      }),
    })
    const rps = screen.getByLabelText('速率 rps')
    await user.clear(rps)
    await user.type(rps, '35')
    await user.click(saveButton())
    const details = await waitFor(() => {
      const node = document.querySelector('[data-slot="collapsible"]')
      if (!node) throw new Error('还没有预览')
      return node as HTMLElement
    })
    expect(details.getAttribute('data-state')).toBe('closed')
    for (const text of ['http.conf', 'server.conf', 'ip-lists.conf', 'map $args']) {
      expect(document.body.textContent).toContain(text)
    }
    expect(screen.getByLabelText('速率 rps')).toHaveValue(35)
  })

  it('保存并应用是 PUT → 确认 → POST apply', async () => {
    const { fake, user } = await settingsView()
    await user.click(screen.getByRole('button', { name: '保存并应用…' }))
    const dialog = await screen.findByRole('dialog', { name: '应用 WAF 配置' })
    expect(dialog.textContent).toContain('6 条启用规则')
    expect(dialog.textContent).toContain('2 条 IP 名单')
    expect(dialog.textContent).toContain('限流已开启')
    expect(dialog.textContent).toContain('reload nginx')
    await user.click(within(dialog).getByRole('button', { name: '保存并应用' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/waf/apply')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].options).toBeUndefined()
    expect(callsTo(fake.calls, 'POST', '/waf/apply')[0].options).toEqual({ timeoutMs: 0 })
    const order = fake.calls
      .filter((call) => (call.method === 'PUT' && call.path === '/waf/settings') || (call.method === 'POST' && call.path === '/waf/apply'))
      .map((call) => call.method + ' ' + call.path)
    expect(order).toEqual(['PUT /waf/settings', 'POST /waf/apply'])
  })

  it('保存并应用的确认取消后只保存不应用', async () => {
    const { fake, user } = await settingsView()
    await user.click(screen.getByRole('button', { name: '保存并应用…' }))
    const dialog = await screen.findByRole('dialog', { name: '应用 WAF 配置' })
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/waf/apply')).toHaveLength(0)
  })

  it('后端拒绝时展示错误，表单内容保留', async () => {
    const { user } = await settingsView({
      'PUT /waf/settings': () => { throw new ApiError({ kind: 'http', status: 400, message: 'rules[sqli] 的模式包含不允许的字符 ";"' }) },
    })
    const rps = screen.getByLabelText('速率 rps')
    await user.clear(rps)
    await user.type(rps, '41')
    await user.click(saveButton())
    expect(await screen.findByText(/rules\[sqli\] 的模式包含不允许的字符/)).toBeInTheDocument()
    expect(screen.getByLabelText('速率 rps')).toHaveValue(41)
  })

  it('设置页显示当前运行状态，停用仍走 PUT → disable', async () => {
    const { fake, user } = await settingsView()
    expect(screen.getByText('当前：已启用')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '停用…' }))
    await confirmCurrent('停用 WAF', '停用', user)
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/waf/disable')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].body?.enabled).toBe(false)
    const paths = fake.calls.map((call) => call.method + ' ' + call.path)
    expect(paths.lastIndexOf('PUT /waf/settings')).toBeLessThan(paths.indexOf('POST /waf/disable'))
  })

  it('设置页在未启用时可直接启用', async () => {
    const { fake, user } = await settingsView({}, OFF)
    expect(screen.getByText('当前：未启用')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '启用…' }))
    await confirmCurrent('启用 WAF', '启用', user)
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/waf/apply')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')[0].body?.enabled).toBe(true)
  })

  it('恢复默认只改表单，不写设置', async () => {
    const { fake, user } = await settingsView()
    const rps = screen.getByLabelText('速率 rps')
    await user.clear(rps)
    await user.type(rps, '99')
    await user.click(screen.getByRole('button', { name: '恢复默认' }))
    expect(screen.getByLabelText('速率 rps')).toHaveValue(20)
    expect(screen.getByLabelText('突发 burst')).toHaveValue(40)
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
    expect(env.toast.success).toHaveBeenCalledWith('表单已恢复默认值，保存后才生效')
  })
})

/* ============================================================
 * IP 黑白名单
 * ============================================================ */

describe('WAF IP 黑白名单', () => {
  async function ipView(overrides: Record<string, Handler> = {}, status = ON) {
    const fake = setup({ ...overrides, 'GET /waf': overrides['GET /waf'] || (() => clone(status)) })
    fake.renderPage('/security/waf?waf=ip')
    await screen.findByLabelText('白名单')
    const user = userEvent.setup()
    return { fake, user }
  }

  it('两个 textarea 回显并保存为两个数组', async () => {
    const { fake, user } = await ipView()
    expect(screen.getByLabelText('白名单')).toHaveValue('10.0.0.0/8')
    expect(screen.getByLabelText('黑名单')).toHaveValue('203.0.113.9')
    await user.type(screen.getByLabelText('白名单'), '\n192.168.0.0/16')
    await user.type(screen.getByLabelText('黑名单'), '\n198.51.100.0/24')
    await user.click(screen.getAllByRole('button', { name: '保存' })[0])
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(1))
    const body = callsTo(fake.calls, 'PUT', '/waf/settings')[0].body
    expect(body?.ip_whitelist).toEqual(['10.0.0.0/8', '192.168.0.0/16'])
    expect(body?.ip_blacklist).toEqual(['203.0.113.9', '198.51.100.0/24'])
  })

  it('明显非法 IP 在前端提示，不发 PUT', async () => {
    const { fake, user } = await ipView()
    const black = screen.getByLabelText('黑名单')
    await user.clear(black)
    await user.type(black, '999.1.1.1')
    await user.click(screen.getAllByRole('button', { name: '保存' })[0])
    expect(await screen.findByText(/IPv4 地址格式不正确/)).toBeInTheDocument()
    expect(callsTo(fake.calls, 'PUT', '/waf/settings')).toHaveLength(0)
  })

  it('固定说明与名单为空的状态', async () => {
    await ipView({}, OFF)
    expect(screen.getByText(WAF_IP_NOTE)).toBeInTheDocument()
    expect(screen.getByText(/两份名单都是空的/)).toBeInTheDocument()
  })

  it('waf jail 已启用时只显示状态', async () => {
    await ipView()
    expect(screen.getAllByText('waf jail 已启用').length).toBeGreaterThan(0)
    expect(screen.getAllByText('封禁时长 1h').length).toBeGreaterThan(0)
    expect(screen.queryByRole('button', { name: '去 SSH 安全页启用' })).toBeNull()
  })

  it('waf jail 未启用时给「去 SSH 安全页启用」', async () => {
    const payload = clone(ON)
    payload.fail2ban!.jails!.waf = { enabled: false, bantime: '1h' }
    const { user } = await ipView({ 'GET /waf': () => clone(payload) })
    expect(screen.getAllByText('waf jail 未启用').length).toBeGreaterThan(0)
    await user.click(screen.getAllByRole('button', { name: '去 SSH 安全页启用' })[0])
    expect(screen.getByTestId('location')).toHaveTextContent('/security/ssh')
  })

  it('手动封禁校验 CIDR，合法 IP 走 /waf/ban', async () => {
    const { fake, user } = await ipView()
    const input = screen.getByLabelText('手动封禁 IP')
    await user.type(input, '10.0.0.0/8')
    await user.click(screen.getByRole('button', { name: '封禁' }))
    expect(await screen.findByText('只能封禁单个 IP，不能写网段')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/waf/ban')).toHaveLength(0)

    await user.clear(input)
    await user.type(input, '198.51.100.77')
    await user.click(screen.getByRole('button', { name: '封禁' }))
    await confirmCurrent('封禁 IP 198.51.100.77', '封禁', user)
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/waf/ban')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/waf/ban')[0].body).toEqual({ ip: '198.51.100.77', password: 'waf-current-pw' })
    expect(callsTo(fake.calls, 'POST', '/waf/ban')[0].options).toEqual({ timeoutMs: 0 })
    await waitFor(() => expect(screen.getByLabelText('手动封禁 IP')).toHaveValue(''))
  })
})

/* ============================================================
 * 拦截日志
 * ============================================================ */

describe('WAF 拦截日志', () => {
  async function logsView(overrides: Record<string, Handler> = {}, status = ON) {
    const fake = setup({ ...overrides, 'GET /waf': overrides['GET /waf'] || (() => clone(status)) })
    fake.renderPage('/security/waf?waf=logs')
    await screen.findByRole('table', { name: 'WAF 拦截日志' })
    /* 表格先于数据渲染；等标题 meta 从「尾读最近 2000 行」变成「N 条」。 */
    await screen.findByText(/\d+ 条/)
    const user = userEvent.setup()
    return { fake, user }
  }

  it('挂载请求 lines=200，表格七列、三行数据', async () => {
    const { fake } = await logsView()
    expect(logCalls(fake.calls)).toHaveLength(1)
    expect(String(logCalls(fake.calls)[0].query?.lines)).toBe('200')
    const table = screen.getByRole('table', { name: 'WAF 拦截日志' })
    expect(within(table).getAllByRole('columnheader').map((cell) => cell.textContent)).toEqual([
      '时间', 'IP', 'Host', '请求', '规则', 'UA', '操作',
    ])
    expect(within(table).getAllByRole('row')).toHaveLength(4)
    expect(within(table).getAllByText('203.0.113.9').length).toBeGreaterThan(0)
    expect(within(table).getAllByText('shop.example').length).toBeGreaterThan(0)
    expect(within(table).getAllByText('签名规则').length).toBeGreaterThan(0)
  })

  it('UA 截断显示，title 保留全文', async () => {
    await logsView()
    const table = screen.getByRole('table', { name: 'WAF 拦截日志' })
    const full = LOGS.items[0].user_agent
    const node = within(table).getAllByTitle(full)[0]
    expect(node.textContent?.endsWith('…')).toBe(true)
    expect(within(table).getByText('curl/8.0')).toBeInTheDocument()
  })

  it('规则下拉包含固定类别与自定义规则名称', async () => {
    await logsView()
    const options = within(screen.getByLabelText('规则')).getAllByRole('option').map((node) => node.textContent)
    expect(options[0]).toBe('全部规则')
    for (const label of ['方法白名单', 'UA 规则', '危险扩展名', '敏感路径', '签名规则', 'URI 规则']) {
      expect(options).toContain(label)
    }
    expect(options).toContain('后台扫描')
  })

  it('规则下拉只发一次带 rule 的请求', async () => {
    const { fake, user } = await logsView()
    const before = logCalls(fake.calls).length
    await user.selectOptions(screen.getByLabelText('规则'), 'ua')
    await waitFor(() => expect(logCalls(fake.calls).length).toBe(before + 1))
    expect(logCalls(fake.calls).at(-1)?.query?.rule).toBe('ua')
  })

  it('IP 输入与行数下拉进入查询参数', async () => {
    const { fake, user } = await logsView()
    const ip = screen.getByLabelText('IP')
    await user.type(ip, '203.0.113.9')
    await user.tab()
    await waitFor(() => expect(logCalls(fake.calls).at(-1)?.query?.ip).toBe('203.0.113.9'))
    await user.selectOptions(screen.getByLabelText('行数'), '500')
    await waitFor(() => expect(logCalls(fake.calls).at(-1)?.query?.lines).toBe(500))
    expect(logCalls(fake.calls).at(-1)?.query?.ip).toBe('203.0.113.9')
  })

  it('状态筛选在当前行内生效且不触发新请求', async () => {
    const { fake, user } = await logsView()
    const before = logCalls(fake.calls).length
    await user.selectOptions(screen.getByLabelText('状态'), '5xx')
    expect(within(screen.getByRole('table', { name: 'WAF 拦截日志' })).getByText(WAF_LOG_EMPTY)).toBeInTheDocument()
    expect(logCalls(fake.calls).length).toBe(before)
  })

  it('每行封禁先确认，再 POST /waf/ban', async () => {
    const { fake, user } = await logsView()
    const table = screen.getByRole('table', { name: 'WAF 拦截日志' })
    await user.click(within(table).getAllByRole('button', { name: '封禁' })[0])
    const dialog = await screen.findByRole('dialog', { name: '封禁 IP 203.0.113.9' })
    expect(dialog.textContent).toContain('fail2ban')
    expect(dialog.textContent).toContain('不会改写 IP 黑名单')
    await user.click(within(dialog).getByRole('button', { name: '封禁' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/waf/ban')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/waf/ban')[0].body).toEqual({ ip: '203.0.113.9', password: 'waf-current-pw' })
    expect(callsTo(fake.calls, 'POST', '/waf/ban')[0].options).toEqual({ timeoutMs: 0 })
    expect(env.toast.success).toHaveBeenCalledWith('已封禁 203.0.113.9')
  })

  it('封禁失败原样展示 fail2ban 安装命令', async () => {
    const { fake } = await logsView({
      'POST /waf/ban': () => { throw new ApiError({ kind: 'http', status: 400, message: WAF_F2B_INSTALL_HINT }) },
    })
    const user = userEvent.setup()
    const table = screen.getByRole('table', { name: 'WAF 拦截日志' })
    await user.click(within(table).getAllByRole('button', { name: '封禁' })[0])
    await confirmCurrent('封禁 IP 203.0.113.9', '封禁', user)
    expect(await screen.findByText('封禁失败')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/waf/ban')[0].options).toEqual({ timeoutMs: 0 })
    expect(screen.getByText(WAF_F2B_INSTALL_HINT)).toBeInTheDocument()
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('空日志在已应用时提示最近没有拦截记录', async () => {
    await logsView({ 'GET /waf/logs': () => ({ items: [], truncated: false }) })
    expect(within(screen.getByRole('table', { name: 'WAF 拦截日志' })).getByText(WAF_LOG_EMPTY)).toBeInTheDocument()
  })

  it('未应用时提示 WAF 启用后才会产生拦截日志', async () => {
    await logsView({ 'GET /waf/logs': () => ({ items: [], truncated: false }) }, OFF)
    expect(within(screen.getByRole('table', { name: 'WAF 拦截日志' })).getByText(WAF_LOG_NO_FILE)).toBeInTheDocument()
  })

  it('截断标记出现在标题', async () => {
    await logsView({ 'GET /waf/logs': () => ({ items: clone(LOGS.items), truncated: true }) })
    expect(screen.getByText(/已截断/)).toBeInTheDocument()
  })

  it('15 秒可见轮询保留筛选条件', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const until = async (predicate: () => boolean) => {
      for (let index = 0; index < 80; index += 1) {
        await flush(1)
        if (predicate()) return
      }
      throw new Error('轮询测试等待超时')
    }
    const fake = setup()
    fake.renderPage('/security/waf?waf=logs')
    await until(() => logCalls(fake.calls).length >= 1)
    fireEvent.change(screen.getByLabelText('规则'), { target: { value: 'ua' } })
    await until(() => logCalls(fake.calls).at(-1)?.query?.rule === 'ua')
    const before = logCalls(fake.calls).length
    await flush(15000)
    expect(logCalls(fake.calls).length).toBe(before + 1)
    expect(logCalls(fake.calls).at(-1)?.query?.rule).toBe('ua')
  })

  it('页面隐藏时停止轮询，恢复可见立即补一次', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage('/security/waf?waf=logs')
    for (let index = 0; index < 80 && logCalls(fake.calls).length === 0; index += 1) await flush(1)
    expect(logCalls(fake.calls).length).toBeGreaterThan(0)
    const before = logCalls(fake.calls).length
    await act(async () => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(15000)
    })
    expect(logCalls(fake.calls).length).toBe(before)
    await act(async () => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(logCalls(fake.calls).length).toBe(before + 1)
  })

  it('日志页签不可见时，页面可见性变化不补拉日志', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage('/security/waf?waf=logs')
    for (let index = 0; index < 80 && logCalls(fake.calls).length === 0; index += 1) await flush(1)
    expect(logCalls(fake.calls).length).toBeGreaterThan(0)
    fireEvent.keyDown(screen.getByRole('tab', { name: '拦截日志' }), { key: 'ArrowRight', code: 'ArrowRight' })
    await flush(1)
    expect(screen.getByTestId('location')).toHaveTextContent('waf=overview')
    const before = logCalls(fake.calls).length
    await act(async () => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(logCalls(fake.calls).length).toBe(before)
  })

  it('切走二级页签后停止轮询', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage('/security/waf?waf=logs')
    for (let index = 0; index < 80 && logCalls(fake.calls).length === 0; index += 1) await flush(1)
    expect(logCalls(fake.calls).length).toBeGreaterThan(0)
    fireEvent.keyDown(screen.getByRole('tab', { name: '拦截日志' }), { key: 'ArrowRight', code: 'ArrowRight' })
    await flush(1)
    expect(screen.getByTestId('location')).toHaveTextContent('waf=overview')
    expect(screen.getByRole('tab', { name: '总览' })).toHaveAttribute('aria-selected', 'true')
    const before = logCalls(fake.calls).length
    await flush(30000)
    expect(logCalls(fake.calls).length).toBe(before)
  })
})

/* ============================================================
 * 地址与页签
 * ============================================================ */

describe('WAF 地址与页签', () => {
  it('深链接 ?tab=waf&waf=settings 直达防护设置', async () => {
    setup().renderPage('/security/waf?waf=settings')
    expect(await screen.findByLabelText('速率 rps')).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '防护设置' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByTestId('location')).toHaveTextContent('/security/waf?waf=settings')
  })

  it('非法 waf 值回落总览', async () => {
    setup().renderPage('/security/waf?waf=nope')
    await screen.findByRole('tab', { name: '总览' })
    expect(screen.getByRole('tab', { name: '总览' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByText('WAF 防火墙', { selector: '[data-slot="card-title"]' })).toBeInTheDocument()
  })

  it('点二级页签写入 waf 查询参数', async () => {
    await mountWaf()
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: '拦截日志' }))
    await screen.findByRole('table', { name: 'WAF 拦截日志' })
    expect(screen.getByTestId('location')).toHaveTextContent('/security/waf?waf=logs')
  })

  it('四个子页签单行可滚动，切换后草稿仍在', async () => {
    await mountWaf()
    const list = screen.getByRole('tablist', { name: 'WAF 分区' })
    expect(list.className).toContain('overflow-x-auto')
    for (const tab of within(list).getAllByRole('tab')) {
      expect(tab.className).toContain('whitespace-nowrap')
      expect(tab.className).toContain('flex-none')
    }
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: '防护设置' }))
    const rps = await screen.findByLabelText('速率 rps')
    await user.clear(rps)
    await user.type(rps, '44')
    await user.click(screen.getByRole('tab', { name: '总览' }))
    await user.click(screen.getByRole('tab', { name: '防护设置' }))
    expect(screen.getByLabelText('速率 rps')).toHaveValue(44)
  })
})