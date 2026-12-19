/* F-04 网站页 v2：列表 / 详情 / 新建与编辑 / 导入 / 启停删。
 * 骨架对照 v1 `crates/server/web-tests/page-sites.test.js`（81 条）；
 * 接口全部用假实现，不连真实面板。 */

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { dbNameError } from '@/lib/db'
import { createRuns } from '@/lib/runs'
import type { Cert } from '@/lib/certs'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { SitesPage } from './index'
import { CONFIG_SYMLINK_NOTICE, ENABLED_FILE_EDIT_NOTICE, ENABLED_FILE_NOTICE } from './actions'
import { getContextSelection, clearContextSelection } from '@/lib/context'
import {
  LIST_FAILED,
  NOT_ADOPTED,
  aliasCount,
  applyBaseSpec,
  buildSiteSpec,
  clearProxyPrefill,
  countByTab,
  databaseSubmission,
  dateTime,
  dbNameFromDomain,
  depTitle,
  editorForCreate,
  editorForEdit,
  groupDeps,
  isAbsPath,
  isDomain,
  isPort,
  normalizeSiteType,
  openProxyFromContainer,
  parseDatabaseChoice,
  parsePanelMeta,
  portOf,
  prepareSubmission,
  redirectTargetError,
  relTime,
  sendHostError,
  siteAction,
  siteHasHttps,
  siteKind,
  siteMatchesSearch,
  siteMatchesTab,
  siteRedirectLabel,
  siteSslStatus,
  siteTypeLabel,
  takeProxyPrefill,
  upstreamError,
  type Site,
} from '@/lib/sites'

/* ---------------- 夹具（与 crates/server/web-tests/fixtures 一致） ---------------- */

interface MutableSites {
  adopted: boolean
  count: number
  has_root: boolean
  items: Site[]
  root: string
}

interface MutableImportable {
  adopted: boolean
  count: number
  host_root: string
  host_root_exists: boolean
  items: Array<{
    bytes: number
    config_path: string
    conflict: string | null
    domain: string
    enabled: boolean
    generator: { kind?: string; label?: string; conflicts?: boolean } | null
    importable: boolean
    listen: string[]
    root: string
    server_names: string[]
  }>
  message: string | null
  zaobot_root: string
}

interface MutablePreview {
  bytes: number
  conflict: string | null
  content: string
  counts: Record<string, number>
  deps: Array<{ kind: string; value?: string; note?: string }>
  domain: string
  exists: boolean
  generator: { kind?: string; label?: string } | null
  next_steps: string[]
  source: string
  truncated: boolean
  warnings: string[]
}

const SITES: MutableSites = {
  adopted: true,
  count: 3,
  has_root: true,
  items: [
    {
      access_log: '/tmp/zaobot-smoke/nginx/logs/fixture-live.test.access.log',
      bytes: 441,
      config_path: '/tmp/zaobot-smoke/nginx/sites-available/fixture-live.test.conf',
      created_by_zaobot: true,
      domain: 'fixture-live.test',
      enabled: true,
      error_log: '/tmp/zaobot-smoke/nginx/logs/fixture-live.test.error.log',
      kind: 'php',
      listen: ['8080', '[::]:8080'],
      modified_at: 1795093004,
      origin: 'zaobot',
      php_version: '8.2',
      remark: '主站',
      root: '/tmp/zaobot-smoke-www/a',
      server_names: ['fixture-live.test'],
    },
    {
      access_log: '/tmp/zaobot-smoke/nginx/logs/fixture-off.test.access.log',
      bytes: 438,
      config_path: '/tmp/zaobot-smoke/nginx/sites-available/fixture-off.test.conf',
      created_by_zaobot: true,
      domain: 'fixture-off.test',
      enabled: false,
      error_log: '/tmp/zaobot-smoke/nginx/logs/fixture-off.test.error.log',
      kind: 'php',
      listen: ['8080', '[::]:8080'],
      modified_at: 1795093004,
      origin: 'zaobot',
      php_version: '8.1',
      remark: null,
      root: '/tmp/zaobot-smoke-www/a',
      server_names: ['fixture-off.test'],
    },
    {
      access_log: '/tmp/zaobot-smoke-host/x.log',
      bytes: 428,
      config_path: '/tmp/zaobot-smoke/nginx/sites-available/import-me.test.conf',
      created_by_zaobot: true,
      domain: 'import-me.test',
      enabled: false,
      error_log: null,
      kind: 'php',
      listen: ['18099'],
      modified_at: 1795092938,
      origin: 'import',
      php_version: null,
      remark: '导入的站',
      root: '/tmp/zaobot-smoke-www/a',
      server_names: ['import-me.test'],
    },
  ],
  root: '/tmp/zaobot-smoke/nginx',
}

const DETAIL = {
  domain: 'fixture-live.test',
  server_names: ['fixture-live.test'],
  root: '/tmp/zaobot-smoke-www/a',
  listen: ['8080', '[::]:8080'],
  enabled: true,
  config_path: '/tmp/zaobot-smoke/nginx/sites-available/fixture-live.test.conf',
  bytes: 441,
  modified_at: 1795093004,
  access_log: '/tmp/zaobot-smoke/nginx/logs/fixture-live.test.access.log',
  error_log: '/tmp/zaobot-smoke/nginx/logs/fixture-live.test.error.log',
  created_by_zaobot: true,
  kind: 'php',
  origin: 'zaobot',
  php_version: '8.2',
  remark: '主站',
}

const PHP_VERSIONS = {
  versions: [
    { version: '8.3', socket: '/run/php/php8.3-fpm.sock', fpm_running: true },
    { version: '8.2', socket: '/run/php/php8.2-fpm.sock', fpm_running: true },
  ],
  source: 'discover',
  hint: null,
}

const PROXY_SITE: Site = {
  access_log: '/tmp/zaobot-smoke/nginx/logs/app.test.access.log',
  bytes: 410,
  config_path: '/tmp/zaobot-smoke/nginx/sites-available/app.test.conf',
  container: { name: 'web-1', port: 3000 },
  created_by_zaobot: true,
  domain: 'app.test',
  enabled: true,
  error_log: null,
  kind: 'proxy',
  listen: ['80'],
  modified_at: 1795093004,
  origin: 'docker',
  proxy_upstream: '127.0.0.1:3000',
  remark: '容器接入',
  root: null,
  server_names: ['app.test'],
}

/* F-19：证书库夹具；fields 与 GET /certs 契约一致。 */
function certFixture(overrides: Partial<Cert> = {}): Cert {
  return {
    id: 'cert-1',
    name: '站点证书',
    domain: 'fixture-live.test',
    source: 'upload',
    not_after: 1795093004,
    days_left: 120,
    fingerprint: 'AA:BB:CC',
    usable: true,
    in_use_by: [],
    ...overrides,
  }
}

/** 三个 fixture 站点都改成 HTTPS，用来测 SSL 列。 */
function httpsData(): MutableSites {
  const data = clone(SITES)
  data.items = data.items.map((site) => ({ ...site, listen: ['443 ssl', '[::]:443 ssl'] }))
  return data
}

const IMPORTABLE: MutableImportable = {
  adopted: true,
  count: 1,
  host_root: '/tmp/zaobot-smoke-ngx/conf.d',
  host_root_exists: true,
  items: [
    {
      bytes: 236,
      config_path: '/tmp/zaobot-smoke-ngx/conf.d/import-me.test.conf',
      conflict: null,
      domain: 'import-me.test',
      enabled: true,
      generator: null,
      importable: true,
      listen: ['18099'],
      root: '/tmp/zaobot-smoke-www/a',
      server_names: ['import-me.test'],
    },
  ],
  message: null,
  zaobot_root: '/tmp/zaobot-smoke/nginx',
}

const PREVIEW: MutablePreview = {
  bytes: 236,
  conflict: null,
  content: 'server {\n    listen 18099;\n}\n',
  counts: { certificate: 1, include: 1, log: 1, root: 1 },
  deps: [
    { kind: 'root', value: '/tmp/zaobot-smoke-www/a' },
    { kind: 'include', value: '/tmp/zaobot-smoke-host/extra.conf' },
    { kind: 'certificate', value: '/tmp/zaobot-smoke-host/fake.pem' },
    { kind: 'log', note: '日志目录不存在会导致 reload 失败', value: '/tmp/zaobot-smoke-host/x.log' },
  ],
  domain: 'import-me.test',
  exists: true,
  generator: null,
  next_steps: [
    '导入后这个站在 ZaoBot 里是「已导入、未启用」——这是合法状态，不是失败（ADR-011 决策二）。',
    '要让 ZaoBot 的这份生效：先 rm /tmp/zaobot-smoke-ngx/conf.d/import-me.test.conf（宿主的目录，面板不会替你动），再 systemctl reload nginx，最后回到站点页点「启用」。',
  ],
  source: '/tmp/zaobot-smoke-ngx/conf.d/import-me.test.conf',
  truncated: false,
  warnings: [
    '配置依赖宿主上的 4 个路径，导入后它们仍指向宿主原地（证书、站点文件、snippet 都不复制）。',
  ],
}

const FAILED_REPORT = [
  { id: 'test', name: '校验配置', status: 'failed', error: 'nginx: [emerg] unexpected "}"' },
]

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function okRun(id: string, status = 'ok', report: unknown[] = []) {
  return { id: 'run_' + id, playbook_id: id, playbook_name: id, status, dry_run: status === 'dry_run', report }
}

function staged(id: string) {
  let count = 0
  return () => {
    count += 1
    return { run: count === 1 ? okRun(id, 'dry_run') : okRun(id) }
  }
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST'
  path: string
  body?: { dry_run?: boolean; params?: Record<string, string> }
  query?: Record<string, unknown>
  options?: { timeoutMs?: number }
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
    post: (path: string, body?: Call['body'], options?: Call['options']) => {
      const call: Call = { method: 'POST', path, body, options }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /sites': () => clone(SITES),
    'GET /sites/fixture-live.test': () => clone(DETAIL),
    'GET /sites/importable': () => clone(IMPORTABLE),
    'GET /sites/import/preview': () => clone(PREVIEW),
    'GET /sites/php-versions': () => clone(PHP_VERSIONS),
    'GET /certs': () => ({ items: [] }),
    'GET /containers': () => ({ items: [{ name: 'web-1' }] }),
    /* F-20：新建 PHP 站点时数据库选择器会读这两份；默认给一个本机 MySQL。 */
    'GET /db/instances': () => ({
      items: [{ engine: 'mysql', label: 'MySQL', present: true, running: true, version: '8.0.36' }],
    }),
    'GET /db/connections': () => ({ items: [] }),
    'POST /playbooks/site_create/run': staged('site_create'),
    'POST /playbooks/site_apply/run': staged('site_apply'),
    'POST /playbooks/site_enable/run': () => ({ run: okRun('site_enable') }),
    'POST /playbooks/site_disable/run': () => ({ run: okRun('site_disable') }),
    'POST /playbooks/site_delete/run': () => ({ run: okRun('site_delete') }),
    'POST /playbooks/site_delete_disabled/run': () => ({ run: okRun('site_delete_disabled') }),
    'POST /playbooks/site_import/run': staged('site_import'),
    'POST /playbooks/db_create/run': () => ({ run: okRun('db_create') }),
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
    runs: createRuns({ api: fake.api }),
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage(initial = '/sites') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <LocationProbe />
          <Routes>
            <Route path="/sites" element={<SitesPage />} />
            <Route path="/sites/:domain" element={<SitesPage />} />
            <Route path="/env" element={<div>环境页</div>} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage }
}

function callsTo(calls: Call[], method: 'GET' | 'POST', path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

function runPosts(calls: Call[], id: string) {
  return calls
    .filter((call) => call.method === 'POST' && call.path === '/playbooks/' + id + '/run')
    .map((call) => call.body || {})
}

async function rowFor(text: string): Promise<HTMLElement> {
  const cell = await screen.findByText(text)
  const row = cell.closest('tr')
  if (!row) throw new Error('找不到行：' + text)
  return row as HTMLElement
}

async function openRowMenu(domain: string): Promise<HTMLElement> {
  const user = userEvent.setup()
  const row = await rowFor(domain)
  await user.click(within(row).getByRole('button', { name: '更多操作：' + domain }))
  return screen.findByRole('menuitem', { name: '删除' })
}

async function openImportDialog() {
  const user = userEvent.setup()
  await user.click(screen.getByRole('button', { name: '导入站点' }))
  const dialog = await screen.findByRole('dialog')
  return { user, dialog }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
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
  clearContextSelection()
  clearProxyPrefill()
  document.title = ''
})

afterEach(() => {
  try {
    delete (navigator as { clipboard?: unknown }).clipboard
  } catch {
    /* ignore */
  }
  clearContextSelection()
})

/* ============================================================
 * 纯函数
 * ============================================================ */

describe('纯函数', () => {
  it('端口初值：取 listen 第一项里的第一串数字，拿不到用 80', () => {
    expect(portOf(['[::]:8080'])).toBe('8080')
    expect(portOf(['443 ssl'])).toBe('443')
    expect(portOf(['80', '[::]:80'])).toBe('80')
    expect(portOf([])).toBe('80')
    expect(portOf(undefined)).toBe('80')
    expect(portOf(['default_server'])).toBe('80')
  })

  it('互斥判据：enabled 为真给停用，其余（含 undefined）给启用', () => {
    expect(siteAction({ domain: 'x', enabled: true })).toBe('disable')
    expect(siteAction({ domain: 'x', enabled: false })).toBe('enable')
    expect(siteAction({ domain: 'x', enabled: undefined })).toBe('enable')
    expect(siteAction(null)).toBe('enable')
  })

  it('依赖分组标题：七种固定标题', () => {
    expect(depTitle('include')).toBe('include 的文件')
    expect(depTitle('certificate')).toBe('证书')
    expect(depTitle('root')).toBe('站点根目录')
    expect(depTitle('log')).toBe('日志文件')
    expect(depTitle('cache_dir')).toBe('缓存目录（nginx 需要可写）')
    expect(depTitle('socket')).toBe('本地 socket')
    expect(depTitle('variable')).toBe('含变量的值（无法判断指向）')
  })

  it('依赖分组：固定顺序在前，未知 kind 按出现顺序排最后', () => {
    const groups = groupDeps([
      { kind: 'weird', value: '/x' },
      { kind: 'log', value: '/log' },
      { kind: 'certificate', value: '/cert' },
      { kind: 'another', value: '/y' },
    ])
    expect(groups.map((group) => group.kind)).toEqual(['certificate', 'log', 'weird', 'another'])
    expect(groups[2].items).toEqual([{ kind: 'weird', value: '/x' }])
    expect(groups[2].title).toBe('weird')
  })

  it('别名数量只数主域名之外的项', () => {
    expect(aliasCount({ domain: 'a.test', server_names: ['a.test', 'www.a.test'] })).toBe(1)
    expect(aliasCount({ domain: 'a.test', server_names: ['a.test'] })).toBe(0)
    expect(aliasCount(null)).toBe(0)
  })

  it('列表搜索只匹配域名、别名与根目录，空词不过滤', () => {
    const site = {
      domain: 'Example.COM',
      server_names: ['Example.COM', 'www.example.com'],
      root: '/srv/Sites/Example',
    }
    expect(siteMatchesSearch(site, 'example.com')).toBe(true)
    expect(siteMatchesSearch(site, 'www.')).toBe(true)
    expect(siteMatchesSearch(site, 'sites/exa')).toBe(true)
    expect(siteMatchesSearch(site, 'other.test')).toBe(false)
    expect(siteMatchesSearch(site, '   ')).toBe(true)
    expect(siteMatchesSearch(null, 'example')).toBe(false)
  })

  it('类型短标签：static 归 HTML，未知类型归其他', () => {
    expect(siteTypeLabel({ domain: 'a.test', kind: 'php' })).toBe('PHP')
    expect(siteTypeLabel({ domain: 'a.test', kind: 'proxy' })).toBe('反向代理')
    expect(siteTypeLabel({ domain: 'a.test', kind: 'html' })).toBe('HTML')
    expect(siteTypeLabel({ domain: 'a.test', kind: 'static' })).toBe('HTML')
    expect(siteTypeLabel({ domain: 'a.test', kind: 'java' })).toBe('Java')
    expect(siteTypeLabel({ domain: 'a.test', kind: 'nope' })).toBe('其他')
    expect(siteTypeLabel(null)).toBe('其他')
  })

  it('域名、根目录与端口校验返回中文原因', () => {
    expect(isDomain('example.com')).toBeNull()
    expect(isDomain('')).toBe('域名不能为空')
    expect(isDomain('bad domain')).toBe('域名只能包含字母、数字和连字符')
    expect(isAbsPath('/var/www/a')).toBeNull()
    expect(isAbsPath('relative/path')).toBe('路径必须是绝对路径')
    expect(isAbsPath('/a/../b')).toBe('路径不能含 ..')
    expect(isPort('80')).toBeNull()
    expect(isPort('99999')).toBe('端口必须在 1–65535 之间')
    expect(isPort('abc')).toBe('端口必须是整数')
  })

  it('时间：绝对格式固定，相对时间按 v1 口径', () => {
    expect(dateTime(0)).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    expect(relTime(1000, 1030)).toBe('刚刚')
    expect(relTime(1000, 1000 + 120)).toBe('2 分钟前')
    expect(relTime(1000, 1000 + 7200)).toBe('2 小时前')
  })
})

/* ============================================================
 * SSL 证书状态（F-19）
 * ============================================================ */

describe('SSL 证书状态', () => {
  const httpsSite = { domain: 'fixture-live.test', listen: ['443 ssl'] }

  it('纯 HTTP 与查询未就绪：一律 —，不冒充「无证书」', () => {
    expect(siteSslStatus({ domain: 'a.test', listen: ['8080'] }, [])).toMatchObject({
      tone: 'muted',
      label: '—',
      title: '纯 HTTP',
      days: null,
    })
    expect(siteSslStatus(httpsSite, null, 'loading')).toMatchObject({
      tone: 'muted',
      label: '—',
      title: '正在读取证书库…',
    })
    expect(siteSslStatus(httpsSite, [], 'error')).toMatchObject({ tone: 'muted', label: '—' })
    expect(siteSslStatus(httpsSite, [], 'error').title).toContain('读取失败')
    expect(siteSslStatus(httpsSite, [])).toMatchObject({
      tone: 'neutral',
      label: '外部证书',
      title: '证书库未登记，可能由宿主管里；详情页可查看',
      days: null,
    })
  })

  it('有效 / 即将到期 / 已过期 / 不可用：色阶、文案与 30 天边界', () => {
    expect(siteSslStatus(httpsSite, [certFixture({ days_left: 120 })])).toMatchObject({
      tone: 'ok',
      label: '有效 · 剩余 120 天',
      days: 120,
    })
    expect(siteSslStatus(httpsSite, [certFixture({ days_left: 31 })])).toMatchObject({
      tone: 'ok',
      label: '有效 · 剩余 31 天',
    })
    expect(siteSslStatus(httpsSite, [certFixture({ days_left: 30 })])).toMatchObject({
      tone: 'warn',
      label: '即将到期 · 剩余 30 天',
    })
    expect(siteSslStatus(httpsSite, [certFixture({ days_left: 0 })])).toMatchObject({
      tone: 'warn',
      label: '即将到期 · 剩余 0 天',
    })
    expect(siteSslStatus(httpsSite, [certFixture({ days_left: -5 })])).toMatchObject({
      tone: 'danger',
      label: '已过期',
      days: -5,
    })
    const unusable = siteSslStatus(httpsSite, [
      certFixture({ days_left: 20, usable: false, missing: ['key'] }),
    ])
    expect(unusable).toMatchObject({ tone: 'danger', label: '不可用', days: 20 })
    expect(unusable.title).toContain('私钥文件不存在')
  })

  it('证书域名大小写不敏感；www 双向别名算匹配；近似域名不匹配', () => {
    expect(siteSslStatus({ domain: 'Fixture-Live.TEST', listen: ['SSL'] }, [certFixture()])).toMatchObject({
      tone: 'ok',
    })
    expect(siteSslStatus(httpsSite, [certFixture({ domain: 'WWW.Fixture-Live.test' })])).toMatchObject({
      tone: 'ok',
    })
    expect(siteSslStatus({ domain: 'www.fixture-live.test', listen: ['443 ssl'] }, [certFixture()])).toMatchObject({
      tone: 'ok',
    })
    expect(siteSslStatus(httpsSite, [certFixture({ domain: 'fixture-live.test.evil' })])).toMatchObject({
      label: '外部证书',
    })
  })

  it('in_use_by 也算匹配：主域名不同但被该站点使用时不误判外部证书', () => {
    const used = siteSslStatus({ domain: 'b.com', listen: ['443 ssl'] }, [
      certFixture({ domain: 'a.com', in_use_by: ['B.COM.'] }),
    ])
    expect(used).toMatchObject({ tone: 'ok', label: '有效 · 剩余 120 天' })
    expect(used.title).toContain('站点证书')

    expect(
      siteSslStatus({ domain: 'b.com', listen: ['443 ssl'] }, [
        certFixture({ domain: 'a.com', in_use_by: ['www.b.com'] }),
      ]),
    ).toMatchObject({ tone: 'ok', label: '有效 · 剩余 120 天' })
  })

  it('in_use_by 为空时仍按证书域名匹配回退', () => {
    expect(siteSslStatus(httpsSite, [certFixture({ in_use_by: [] })])).toMatchObject({
      tone: 'ok',
      label: '有效 · 剩余 120 天',
    })
    expect(siteSslStatus(httpsSite, [certFixture({ domain: 'other.test', in_use_by: [] })])).toMatchObject({
      label: '外部证书',
    })
  })

  it('同域名多张证书：可用的优先，其次到期最晚', () => {
    const status = siteSslStatus(httpsSite, [
      certFixture({ id: 'expired', days_left: -1 }),
      certFixture({ id: 'fresh', days_left: 100 }),
    ])
    expect(status.label).toBe('有效 · 剩余 100 天')
    const unusableFirst = siteSslStatus(httpsSite, [
      certFixture({ id: 'broken', days_left: 90, usable: false, missing: ['cert'] }),
      certFixture({ id: 'old', days_left: 10 }),
    ])
    expect(unusableFirst.label).toBe('即将到期 · 剩余 10 天')
  })

  it('listen 判据：443 或 ssl 才算 HTTPS，8443 纯端口不误判', () => {
    expect(siteHasHttps({ listen: ['443 ssl'] })).toBe(true)
    expect(siteHasHttps({ listen: ['[::]:443 ssl http2'] })).toBe(true)
    expect(siteHasHttps({ listen: ['8443 ssl'] })).toBe(true)
    expect(siteHasHttps({ listen: ['8443'] })).toBe(false)
    expect(siteHasHttps({ listen: ['80', 'default_server'] })).toBe(false)
    expect(siteHasHttps({})).toBe(false)
    expect(siteHasHttps(null)).toBe(false)
  })
})

/* ============================================================
 * 列表
 * ============================================================ */

describe('列表', () => {
  it('纳管且有站点：表格、计数与站点目录；无提示条', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    expect(document.querySelectorAll('tbody tr')).toHaveLength(3)
    expect(screen.getByText('3 个')).toBeInTheDocument()
    expect(screen.getByText('/tmp/zaobot-smoke/nginx')).toBeInTheDocument()
    expect(screen.getByText(/这里只列面板自己管的站点/)).toBeInTheDocument()
    expect(screen.queryByText('面板还没有纳管 nginx，站点只能看不能改。')).toBeNull()
    expect(screen.queryByText('还没有站点。')).toBeNull()
  })

  it('域名带别名标签，数量只数主域名之外的项', async () => {
    const data = clone(SITES)
    data.items[0].server_names = ['fixture-live.test', 'www.fixture-live.test', 'a.fixture-live.test']
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    const row = await rowFor('fixture-live.test')
    expect(row.textContent).toContain('+2 别名')
    expect((await rowFor('fixture-off.test')).textContent).not.toContain('别名')
  })

  it('由面板创建标记：true 显示，false 不显示', async () => {
    const data = clone(SITES)
    data.items[1].created_by_zaobot = false
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    const created = await rowFor('fixture-live.test')
    const external = await rowFor('fixture-off.test')
    expect(created.textContent).toContain('面板创建')
    expect(external.textContent).not.toContain('面板创建')
  })

  it('站点表格列：域名、类型、状态、根目录、证书、操作', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const heads = [...document.querySelectorAll('thead th')].map((th) => th.textContent?.trim())
    expect(heads).toEqual(['域名', '类型', '状态', '根目录', '证书', '操作'])
    const first = await rowFor('fixture-live.test')
    expect(first.textContent).toContain('主站')
    expect(first.textContent).toContain('PHP')
    expect(first.textContent).toContain('8.2')
    const detail = within(first).getByRole('link', { name: '详情' })
    expect(detail).toHaveAttribute('href', '/sites/fixture-live.test')
    const ssl = within(first).getByTitle('纯 HTTP；点击管理 HTTPS')
    expect(ssl.textContent).toBe('—')
    const second = await rowFor('fixture-off.test')
    expect(second.textContent).toContain('—')
    expect(within(second).getByRole('button', { name: '启用' })).toBeInTheDocument()
    expect(within(second).getByRole('button', { name: '编辑' })).toBeInTheDocument()
  })

  it('SSL 列：纯 HTTP 的行都是 —，title 说明纯 HTTP 并提示可点', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    for (const cell of document.querySelectorAll('tbody td a[title="纯 HTTP；点击管理 HTTPS"]')) {
      expect(cell.textContent).toBe('—')
    }
    expect(document.querySelectorAll('tbody td a[title="纯 HTTP；点击管理 HTTPS"]').length).toBe(3)
  })

  it('状态列：已启用 / 未启用与对应的灯', async () => {
    const fake = setup()
    fake.renderPage()
    const first = await rowFor('fixture-live.test')
    const second = await rowFor('fixture-off.test')
    expect(first.textContent).toContain('已启用')
    expect(second.textContent).toContain('未启用')
    expect(document.querySelectorAll('.lamp-ok').length).toBeGreaterThanOrEqual(1)
    expect(document.querySelectorAll('.lamp-off').length).toBeGreaterThanOrEqual(2)
  })

  it('备注为空显示 —；PHP 版本为空显示 —', async () => {
    const data = clone(SITES)
    data.items[1].remark = null
    data.items[1].php_version = null
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    const second = await rowFor('fixture-off.test')
    expect(second.textContent).toContain('—')
    expect(second.querySelectorAll('code')).toHaveLength(1)
  })

  it('点域名进入详情，深链接可用', async () => {
    const fake = setup()
    fake.renderPage()
    const user = userEvent.setup()
    await user.click(await screen.findByRole('link', { name: 'fixture-live.test' }))
    expect(await screen.findByRole('heading', { name: '站点信息' })).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/sites/fixture-live.test')).toHaveLength(1)
  })

  it('互斥：已启用只有停用，未启用只有启用（含 undefined）', async () => {
    const data = clone(SITES)
    data.items[2].enabled = undefined
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    const live = await rowFor('fixture-live.test')
    const off = await rowFor('fixture-off.test')
    const third = await rowFor('import-me.test')
    expect(within(live).getByRole('button', { name: '停用' })).toBeInTheDocument()
    expect(within(live).queryByRole('button', { name: '启用' })).toBeNull()
    expect(within(off).getByRole('button', { name: '启用' })).toBeInTheDocument()
    expect(within(off).queryByRole('button', { name: '停用' })).toBeNull()
    expect(within(third).getByRole('button', { name: '启用' })).toBeInTheDocument()
  })

  it('未纳管：提示条与去环境纳管；写按钮全部禁用并给同一句原因', async () => {
    const data = clone(SITES)
    data.adopted = false
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    expect(await screen.findByText('面板还没有纳管 nginx，站点只能看不能改。')).toBeInTheDocument()

    const live = await rowFor('fixture-live.test')
    for (const name of ['导入站点', '新建站点']) {
      const button = screen.getByRole('button', { name })
      expect(button).toBeDisabled()
      expect(button).toHaveAttribute('title', NOT_ADOPTED)
    }
    for (const name of ['停用', '编辑']) {
      const button = within(live).getByRole('button', { name })
      expect(button).toBeDisabled()
      expect(button).toHaveAttribute('title', NOT_ADOPTED)
    }

    const user = userEvent.setup()
    await user.click(within(live).getByRole('button', { name: '更多操作：fixture-live.test' }))
    const remove = await screen.findByRole('menuitem', { name: '删除' })
    expect(remove.getAttribute('aria-disabled') === 'true' || remove.hasAttribute('data-disabled')).toBe(true)
    expect(remove).toHaveAttribute('title', NOT_ADOPTED)

    await user.click(screen.getByRole('button', { name: '去环境纳管' }))
    expect(await screen.findByText('环境页')).toBeInTheDocument()
  })

  it('未纳管：点禁用按钮不发请求', async () => {
    const data = clone(SITES)
    data.adopted = false
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    const live = await rowFor('fixture-live.test')
    const off = await rowFor('fixture-off.test')
    fake.calls.length = 0
    fireEvent.click(within(live).getByRole('button', { name: '停用' }))
    fireEvent.click(within(off).getByRole('button', { name: '启用' }))
    expect(fake.calls).toHaveLength(0)
  })

  it('列表读取失败：就地错误与重试；新建/导入禁用给原因', async () => {
    let attempts = 0
    const fake = setup({
      'GET /sites': () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError({ kind: 'http', status: 500, message: '后端没起来', hint: '检查服务' })
        }
        return clone(SITES)
      },
    })
    fake.renderPage()
    expect(await screen.findByText(/后端没起来/)).toBeInTheDocument()
    expect(screen.getByText(/检查服务/)).toBeInTheDocument()
    for (const name of ['导入站点', '新建站点']) {
      const button = screen.getByRole('button', { name })
      expect(button).toBeDisabled()
      expect(button).toHaveAttribute('title', LIST_FAILED)
    }

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '重试' }))
    await screen.findByText('fixture-live.test')
    expect(document.querySelectorAll('tbody tr')).toHaveLength(3)
  })

  it('加载中显示骨架，不先画空状态', async () => {
    const fake = setup({ 'GET /sites': () => new Promise(() => {}) })
    fake.renderPage()
    await waitFor(() => expect(document.querySelector('[data-slot="skeleton"]')).not.toBeNull())
    expect(screen.queryByText('还没有站点。')).toBeNull()
  })

  it('刷新保留旧数据并重新取一次', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const before = callsTo(fake.calls, 'GET', '/sites').length
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '刷新' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites').length).toBe(before + 1))
    expect(document.querySelectorAll('tbody tr')).toHaveLength(3)
  })

  it('空状态：已纳管引导新建站点', async () => {
    const data = clone(SITES)
    data.items = []
    data.count = 0
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    await screen.findByText('还没有站点。')
    const empty = document.querySelector('[data-slot="empty"]') as HTMLElement
    expect(within(empty).getByRole('button', { name: /新建站点/ })).toBeInTheDocument()
    expect(document.querySelector('tbody tr')).toBeNull()
  })

  it('空状态：未纳管引导去环境纳管', async () => {
    const data = clone(SITES)
    data.items = []
    data.count = 0
    data.adopted = false
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    await screen.findByText('面板还没有纳管 nginx，所以这里还没有站点。')
    const empty = document.querySelector('[data-slot="empty"]') as HTMLElement
    const user = userEvent.setup()
    await user.click(within(empty).getByRole('button', { name: /去环境纳管/ }))
    expect(await screen.findByText('环境页')).toBeInTheDocument()
  })

  it('空状态：has_root 为假时按 adopted 分流', async () => {
    const adopted = clone(SITES)
    adopted.items = []
    adopted.count = 0
    adopted.has_root = false
    const first = setup({ 'GET /sites': () => adopted })
    const firstView = first.renderPage()
    expect(await screen.findByText('还没有站点。')).toBeInTheDocument()
    firstView.unmount()

    const pending = clone(SITES)
    pending.items = []
    pending.count = 0
    pending.has_root = false
    pending.adopted = false
    const second = setup({ 'GET /sites': () => pending })
    second.renderPage()
    expect(await screen.findByText('面板还没有纳管 nginx，所以这里还没有站点。')).toBeInTheDocument()
  })
})

/* ============================================================
 * 启用目录中的普通文件（sites-enabled 里不是软链）
 * ============================================================ */

describe('启用目录中的普通文件', () => {
  async function menuItemState(domain: string) {
    const user = userEvent.setup()
    const row = await rowFor(domain)
    await user.click(within(row).getByRole('button', { name: '更多操作：' + domain }))
    const remove = await screen.findByRole('menuitem', { name: '删除' })
    return { row, user, remove }
  }

  it('普通文件：显示徽标；停用与删除禁用并给同一句原因；编辑也禁用并给编辑提示', async () => {
    const data = clone(SITES)
    data.items[0].enabled = true
    data.items[0].enabled_is_symlink = false
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()

    const row = await rowFor('fixture-live.test')
    expect(row.textContent).toContain('已启用')
    expect(row.textContent).toContain('启用文件非软链')
    const disable = within(row).getByRole('button', { name: '停用' })
    expect(disable).toBeDisabled()
    expect(disable).toHaveAttribute('title', ENABLED_FILE_NOTICE)
    const edit = within(row).getByRole('button', { name: '编辑' })
    expect(edit).toBeDisabled()
    expect(edit).toHaveAttribute('title', ENABLED_FILE_EDIT_NOTICE)

    const { remove } = await menuItemState('fixture-live.test')
    expect(remove.getAttribute('aria-disabled') === 'true' || remove.hasAttribute('data-disabled')).toBe(true)
    expect(remove).toHaveAttribute('title', ENABLED_FILE_NOTICE)
  })

  it('点禁用的停用、编辑与删除不发请求，也不打开编辑对话框', async () => {
    const data = clone(SITES)
    data.items[0].enabled = true
    data.items[0].enabled_is_symlink = false
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    const { row, user, remove } = await menuItemState('fixture-live.test')
    fake.calls.length = 0
    fireEvent.click(within(row).getByRole('button', { name: '停用' }))
    fireEvent.click(within(row).getByRole('button', { name: '编辑' }))
    fireEvent.click(remove)
    await new Promise((resolve) => setTimeout(resolve, 30))
    expect(fake.calls).toHaveLength(0)
    expect(screen.queryByRole('dialog')).toBeNull()
    await user.keyboard('{Escape}')
  })

  it('软链：停用、删除与编辑都可用，不显示普通文件徽标', async () => {
    const data = clone(SITES)
    data.items[1].enabled = true
    data.items[1].enabled_is_symlink = true
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()

    const row = await rowFor('fixture-off.test')
    expect(row.textContent).not.toContain('启用文件非软链')
    expect(within(row).getByRole('button', { name: '停用' })).toBeEnabled()
    const edit = within(row).getByRole('button', { name: '编辑' })
    expect(edit).toBeEnabled()
    expect(edit).not.toHaveAttribute('title')

    const { remove } = await menuItemState('fixture-off.test')
    expect(remove).toBeEnabled()
    expect(remove).not.toHaveAttribute('title')
  })

  it('旧接口缺 enabled_is_symlink：保持原行为，不误判为普通文件', async () => {
    const fake = setup()
    fake.renderPage()

    const row = await rowFor('fixture-live.test')
    expect(row.textContent).not.toContain('启用文件非软链')
    expect(within(row).getByRole('button', { name: '停用' })).toBeEnabled()
    const edit = within(row).getByRole('button', { name: '编辑' })
    expect(edit).toBeEnabled()
    expect(edit).not.toHaveAttribute('title')

    const { remove } = await menuItemState('fixture-live.test')
    expect(remove).toBeEnabled()
  })
})

/* ============================================================
 * 配置文件是软链（sites-available 里的 .conf 指向别处）
 * ============================================================ */

describe('配置文件是软链', () => {
  async function menuItemState(domain: string) {
    const user = userEvent.setup()
    const row = await rowFor(domain)
    await user.click(within(row).getByRole('button', { name: '更多操作：' + domain }))
    const remove = await screen.findByRole('menuitem', { name: '删除' })
    return { row, user, remove }
  }

  it('显示徽标；编辑、启用/停用与删除全部禁用并给统一说明', async () => {
    const data = clone(SITES)
    data.items[0].config_is_symlink = true // 已启用：按钮是「停用」
    data.items[1].config_is_symlink = true // 未启用：按钮是「启用」
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()

    const live = await rowFor('fixture-live.test')
    expect(live.textContent).toContain('配置是软链')
    const disable = within(live).getByRole('button', { name: '停用' })
    expect(disable).toBeDisabled()
    expect(disable).toHaveAttribute('title', CONFIG_SYMLINK_NOTICE)
    const liveEdit = within(live).getByRole('button', { name: '编辑' })
    expect(liveEdit).toBeDisabled()
    expect(liveEdit).toHaveAttribute('title', CONFIG_SYMLINK_NOTICE)
    const { remove } = await menuItemState('fixture-live.test')
    expect(remove.getAttribute('aria-disabled') === 'true' || remove.hasAttribute('data-disabled')).toBe(true)
    expect(remove).toHaveAttribute('title', CONFIG_SYMLINK_NOTICE)

    const off = await rowFor('fixture-off.test')
    expect(off.textContent).toContain('配置是软链')
    const enable = within(off).getByRole('button', { name: '启用' })
    expect(enable).toBeDisabled()
    expect(enable).toHaveAttribute('title', CONFIG_SYMLINK_NOTICE)
    const offEdit = within(off).getByRole('button', { name: '编辑' })
    expect(offEdit).toBeDisabled()
    expect(offEdit).toHaveAttribute('title', CONFIG_SYMLINK_NOTICE)
  })

  it('点禁用的编辑、启用/停用与删除不发请求，也不打开编辑对话框', async () => {
    const data = clone(SITES)
    data.items[0].config_is_symlink = true
    data.items[1].config_is_symlink = true
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    const { row, user, remove } = await menuItemState('fixture-live.test')
    const offRow = await rowFor('fixture-off.test')
    fake.calls.length = 0
    fireEvent.click(within(row).getByRole('button', { name: '停用' }))
    fireEvent.click(within(row).getByRole('button', { name: '编辑' }))
    fireEvent.click(within(offRow).getByRole('button', { name: '启用' }))
    fireEvent.click(within(offRow).getByRole('button', { name: '编辑' }))
    fireEvent.click(remove)
    await new Promise((resolve) => setTimeout(resolve, 30))
    expect(fake.calls).toHaveLength(0)
    expect(screen.queryByRole('dialog')).toBeNull()
    await user.keyboard('{Escape}')
  })

  it('旧接口缺 config_is_symlink：保持原行为，不显示徽标也不拦截', async () => {
    const fake = setup()
    fake.renderPage()

    const row = await rowFor('fixture-off.test')
    expect(row.textContent).not.toContain('配置是软链')
    expect(within(row).getByRole('button', { name: '启用' })).toBeEnabled()
    const edit = within(row).getByRole('button', { name: '编辑' })
    expect(edit).toBeEnabled()
    expect(edit).not.toHaveAttribute('title')

    const { remove } = await menuItemState('fixture-off.test')
    expect(remove).toBeEnabled()
  })
})

/* ============================================================
 * 搜索与筛选（只过滤已加载列表）
 * ============================================================ */

describe('搜索与筛选', () => {
  it('按域名过滤，不发新请求，计数显示筛选结果', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const user = userEvent.setup()
    fake.calls.length = 0
    await user.type(screen.getByLabelText('搜索站点'), 'fixture-off')
    expect(await screen.findByText('fixture-off.test')).toBeInTheDocument()
    expect(screen.queryByText('fixture-live.test')).toBeNull()
    expect(screen.queryByText('import-me.test')).toBeNull()
    expect(screen.getByText('1 / 3 个')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(0)
  })

  it('别名与根目录都参与匹配', async () => {
    const data = clone(SITES)
    data.items[0].server_names = ['fixture-live.test', 'www.alias.test']
    data.items[1].root = '/srv/beta-site'
    const fake = setup({ 'GET /sites': () => data })
    const view = fake.renderPage()
    await screen.findByText('fixture-live.test')
    const user = userEvent.setup()
    const search = screen.getByLabelText('搜索站点')

    await user.type(search, 'www.alias')
    expect(await screen.findByText('fixture-live.test')).toBeInTheDocument()
    expect(screen.queryByText('fixture-off.test')).toBeNull()

    await user.clear(search)
    await user.type(search, 'beta-site')
    expect(await screen.findByText('fixture-off.test')).toBeInTheDocument()
    expect(screen.queryByText('fixture-live.test')).toBeNull()
    view.unmount()
  })

  it('无匹配时给出空态；清空搜索恢复完整列表', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const user = userEvent.setup()
    const search = screen.getByLabelText('搜索站点')
    await user.type(search, 'no-such-site')
    expect(await screen.findByText('没有匹配的站点')).toBeInTheDocument()
    expect(document.querySelector('tbody tr')).toBeNull()
    const empty = document.querySelector('[data-slot="empty"]') as HTMLElement
    await user.click(within(empty).getByRole('button', { name: '清空搜索' }))
    expect(await screen.findByText('fixture-live.test')).toBeInTheDocument()
    expect(document.querySelectorAll('tbody tr')).toHaveLength(3)
  })

  it('搜索只在当前类型内过滤', async () => {
    const data = clone(SITES)
    data.items = [clone(PROXY_SITE)]
    data.count = 1
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage('/sites?type=proxy')
    await screen.findByText('app.test')
    const user = userEvent.setup()
    await user.type(screen.getByLabelText('搜索站点'), 'fixture-live')
    expect(await screen.findByText('没有匹配的站点')).toBeInTheDocument()
    expect(screen.queryByText('fixture-live.test')).toBeNull()
  })
})

/* ============================================================
 * SSL 证书列（F-19，列表层一次查询）
 * ============================================================ */

describe('SSL 证书列', () => {
  it('HTTPS 行显示证书库状态：有效 / 即将到期 / 已过期；证书只查一次', async () => {
    const fake = setup({
      'GET /sites': () => httpsData(),
      'GET /certs': () => ({
        items: [
          certFixture({ id: 'c1', domain: 'fixture-live.test', days_left: 120 }),
          certFixture({ id: 'c2', domain: 'fixture-off.test', days_left: 7, name: '即将到期证书' }),
          certFixture({ id: 'c3', domain: 'import-me.test', days_left: -3, name: '过期证书' }),
        ],
      }),
    })
    fake.renderPage()
    const live = await rowFor('fixture-live.test')
    const off = await rowFor('fixture-off.test')
    const imported = await rowFor('import-me.test')

    await waitFor(() => expect(within(live).getByTitle(/剩余 120 天/)).toBeInTheDocument())
    expect(within(live).getByText('有效 · 剩余 120 天')).toHaveAttribute('data-tone', 'ok')
    expect(within(off).getByText('即将到期 · 剩余 7 天')).toHaveAttribute('data-tone', 'warn')
    expect(within(off).getByTitle(/即将到期证书/)).toBeInTheDocument()
    expect(within(imported).getByText('已过期')).toHaveAttribute('data-tone', 'danger')
    expect(within(imported).getByTitle(/过期证书.*已过期 3 天/)).toBeInTheDocument()

    expect(callsTo(fake.calls, 'GET', '/certs')).toHaveLength(1)
  })

  it('证书主域名不同但 in_use_by 含本站：按使用关系匹配，不误判外部证书', async () => {
    const data = httpsData()
    data.items = [data.items[1]]
    data.count = 1
    const fake = setup({
      'GET /sites': () => data,
      'GET /certs': () => ({
        items: [certFixture({ domain: 'a.com', in_use_by: ['fixture-off.test'] })],
      }),
    })
    fake.renderPage()
    const off = await rowFor('fixture-off.test')

    await waitFor(() => expect(within(off).getByText('有效 · 剩余 120 天')).toHaveAttribute('data-tone', 'ok'))
    expect(within(off).queryByText('外部证书')).toBeNull()
  })

  it('有 HTTPS 但证书库无匹配 → 外部证书；证书文件缺失 → 不可用并给原因', async () => {
    const data = httpsData()
    data.items = data.items.slice(0, 2)
    data.count = 2
    const fake = setup({
      'GET /sites': () => data,
      'GET /certs': () => ({
        items: [
          certFixture({ domain: 'fixture-live.test', usable: false, missing: ['cert'], days_left: 40 }),
        ],
      }),
    })
    fake.renderPage()
    const live = await rowFor('fixture-live.test')
    const off = await rowFor('fixture-off.test')

    await waitFor(() => expect(within(live).getByText('不可用')).toHaveAttribute('data-tone', 'danger'))
    expect(within(live).getByTitle(/证书文件不存在/)).toBeInTheDocument()
    expect(within(off).getByText('外部证书')).toHaveAttribute('data-tone', 'neutral')
    expect(within(off).getByTitle('证书库未登记，可能由宿主管里；详情页可查看；点击管理 HTTPS')).toBeInTheDocument()
  })

  it('证书查询 401：SSL 列回退 —，整页不报错、不标成外部证书', async () => {
    const fake = setup({
      'GET /sites': () => httpsData(),
      'GET /certs': () => {
        throw new ApiError({ kind: 'http', status: 401, message: '登录已过期' })
      },
    })
    fake.renderPage()
    const live = await rowFor('fixture-live.test')

    await waitFor(() =>
      expect(within(live).getByTitle('证书库读取失败，暂不显示证书状态。；点击管理 HTTPS')).toBeInTheDocument(),
    )
    expect(document.querySelectorAll('tbody tr')).toHaveLength(3)
    expect(screen.queryByText('外部证书')).toBeNull()
    expect(screen.queryByText('加载失败')).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/certs')).toHaveLength(1)
  })

  it('证书查询未返回：先显示 — 而不是外部证书，回来后更新', async () => {
    const gate = deferred<{ items: Cert[] }>()
    const fake = setup({
      'GET /sites': () => httpsData(),
      'GET /certs': () => gate.promise,
    })
    fake.renderPage()
    const live = await rowFor('fixture-live.test')

    await waitFor(() => expect(within(live).getByTitle('正在读取证书库…；点击管理 HTTPS')).toBeInTheDocument())
    expect(within(live).queryByText('外部证书')).toBeNull()

    gate.resolve({ items: [certFixture({ days_left: 60 })] })
    await waitFor(() => expect(within(live).getByTitle(/剩余 60 天/)).toBeInTheDocument())
  })

  it('<960 改卡片：表格行变卡片、无横向最小宽度、每个字段带标签', async () => {
    const fake = setup({
      'GET /sites': () => httpsData(),
      'GET /certs': () => ({ items: [certFixture({ days_left: 120 })] }),
    })
    fake.renderPage()
    const live = await rowFor('fixture-live.test')
    await waitFor(() => expect(within(live).getByText('有效 · 剩余 120 天')).toBeInTheDocument())

    const table = document.querySelector('table') as HTMLElement
    expect(table.className).toContain('max-[959px]:block')
    expect(table.className).not.toContain('min-w-[')
    expect(live.className).toContain('max-[959px]:block')
    expect(live.className).toContain('max-[959px]:rounded-lg')
    expect(document.querySelector('thead')?.className).toContain('max-[959px]:hidden')

    const cells = [...live.querySelectorAll('td')]
    expect(cells).toHaveLength(6)
    for (const label of ['类型', '状态', '根目录', '证书', '操作']) {
      expect(cells.some((cell) => cell.textContent?.includes(label))).toBe(true)
    }
    expect(cells[4].textContent).toBe('证书有效 · 剩余 120 天')
  })
})

/* ============================================================
 * F-19b：根目录 → 文件页、SSL 格 → 详情 HTTPS 页签
 * ============================================================ */

describe('F-19b 列表联动', () => {
  it('根目录是链接：clean URL ?path=，中文与空格按 encodeURIComponent 编码', async () => {
    const data = clone(SITES)
    data.items = [data.items[0]]
    data.count = 1
    const root = '/tmp/面板 站点/测试'
    data.items[0].root = root
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()

    const row = await rowFor('fixture-live.test')
    const link = within(row).getByTitle('在文件管理中打开')
    expect(link.tagName).toBe('A')
    expect(link).toHaveAttribute('href', '/files?path=' + encodeURIComponent(root))
    expect(link.textContent).toBe(root)
    const code = link.closest('code')
    expect(code?.className).toContain('mono')
    expect(code?.className).toContain('truncate')
  })

  it('无根目录仍是 —，不生成文件页链接', async () => {
    const data = clone(SITES)
    data.items = [data.items[0]]
    data.count = 1
    data.items[0].root = null
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()

    const row = await rowFor('fixture-live.test')
    expect(within(row).queryByTitle('在文件管理中打开')).toBeNull()
    expect(row.querySelectorAll('a[href^="/files?path="]')).toHaveLength(0)
  })

  it('SSL 整格是链接：指向详情 ?tab=https，title 保留状态并加「点击管理 HTTPS」', async () => {
    const data = httpsData()
    data.items = [data.items[0]]
    data.count = 1
    const fake = setup({
      'GET /sites': () => data,
      'GET /certs': () => ({ items: [certFixture({ days_left: 12 })] }),
    })
    fake.renderPage()

    const row = await rowFor('fixture-live.test')
    const link = await within(row).findByRole('link', { name: '即将到期 · 剩余 12 天' })
    expect(link).toHaveAttribute('href', '/sites/fixture-live.test?tab=https')
    const title = link.getAttribute('title') || ''
    expect(title).toContain('剩余 12 天')
    expect(title).toContain('点击管理 HTTPS')
  })

  it('纯 HTTP 的 SSL 格也去 HTTPS 设置页签', async () => {
    const fake = setup()
    fake.renderPage()
    const row = await rowFor('fixture-live.test')
    const link = within(row).getByTitle('纯 HTTP；点击管理 HTTPS')
    expect(link).toHaveAttribute('href', '/sites/fixture-live.test?tab=https')
    expect(link.textContent).toBe('—')
  })

  it('点 SSL 链接进入详情，不打开编辑对话框、不发剧本请求', async () => {
    const fake = setup()
    fake.renderPage()
    const row = await rowFor('fixture-live.test')
    const link = within(row).getByTitle('纯 HTTP；点击管理 HTTPS')
    fake.calls.length = 0
    const user = userEvent.setup()
    await user.click(link)

    expect(await screen.findByRole('tab', { name: 'HTTPS', selected: true })).toBeInTheDocument()
    expect(screen.getByTestId('location').textContent).toBe('/sites/fixture-live.test?tab=https')
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(fake.calls.filter((call) => call.method === 'POST')).toHaveLength(0)
  })

  it('点根目录链接去文件页，不打开编辑对话框、不发剧本请求', async () => {
    const fake = setup()
    fake.renderPage()
    const row = await rowFor('fixture-live.test')
    const link = within(row).getByTitle('在文件管理中打开')
    fake.calls.length = 0
    const user = userEvent.setup()
    await user.click(link)

    await waitFor(() =>
      expect(screen.getByTestId('location').textContent).toBe(
        '/files?path=' + encodeURIComponent('/tmp/zaobot-smoke-www/a'),
      ),
    )
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(fake.calls.filter((call) => call.method === 'POST')).toHaveLength(0)
  })
})

/* ============================================================
 * 启用 / 停用
 * ============================================================ */

describe('启用 / 停用', () => {
  it('启用：一次请求、不预演、参数齐全，成功后报告、toast 与刷新', async () => {
    const fake = setup()
    fake.renderPage()
    const row = await rowFor('fixture-off.test')
    const user = userEvent.setup()
    fake.calls.length = 0
    await user.click(within(row).getByRole('button', { name: '启用' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_enable')).toHaveLength(1))
    const body = runPosts(fake.calls, 'site_enable')[0]
    expect(body.dry_run).toBe(false)
    expect(body.params).toEqual({
      domain: 'fixture-off.test',
      site_root: '/tmp/zaobot-smoke/nginx',
      nginx_unit: 'nginx',
    })
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已启用 fixture-off.test'))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1))
  })

  it('启用失败：不刷新、不弹报告，toast 带失败步骤与原因', async () => {
    const fake = setup({
      'POST /playbooks/site_enable/run': () => ({ run: okRun('site_enable', 'failed', FAILED_REPORT) }),
    })
    fake.renderPage()
    const row = await rowFor('fixture-off.test')
    const user = userEvent.setup()
    fake.calls.length = 0
    await user.click(within(row).getByRole('button', { name: '启用' }))

    await waitFor(() => expect(env.toast.error).toHaveBeenCalled())
    const message = env.toast.error.mock.calls.map((args) => String(args[0])).join('|')
    expect(message).toContain('启用 fixture-off.test 失败')
    expect(message).toContain('校验配置')
    expect(message).toContain('unexpected')
    expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(0)
    expect(screen.queryByText('执行结果')).toBeNull()
    await waitFor(() => expect(within(row).getByRole('button', { name: '启用' })).toBeEnabled())
  })

  it('停用：一次请求、不预演、不碰删除剧本', async () => {
    const fake = setup()
    fake.renderPage()
    const row = await rowFor('fixture-live.test')
    const user = userEvent.setup()
    fake.calls.length = 0
    await user.click(within(row).getByRole('button', { name: '停用' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_disable')).toHaveLength(1))
    expect(runPosts(fake.calls, 'site_disable')[0].params).toEqual({
      domain: 'fixture-live.test',
      site_root: '/tmp/zaobot-smoke/nginx',
      nginx_unit: 'nginx',
    })
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已停用 fixture-live.test'))
    expect(callsTo(fake.calls, 'POST', '/playbooks/site_delete/run')).toHaveLength(0)
    expect(screen.queryByText(/删除站点/)).toBeNull()
  })

  it('启用 / 停用：连点两次只发一个请求', async () => {
    const gate = deferred<{ run: unknown }>()
    const fake = setup({ 'POST /playbooks/site_enable/run': () => gate.promise })
    fake.renderPage()
    const row = await rowFor('fixture-off.test')
    const user = userEvent.setup()
    fake.calls.length = 0
    await user.click(within(row).getByRole('button', { name: '启用' }))
    await user.click(within(row).getByRole('button', { name: /启用中/ }))
    expect(runPosts(fake.calls, 'site_enable')).toHaveLength(1)
    gate.resolve({ run: okRun('site_enable') })
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已启用 fixture-off.test'))
  })
})

/* ============================================================
 * 新建
 * ============================================================ */

describe('新建', () => {
  async function openCreate() {
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新建站点/ }))
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByLabelText('PHP 版本')).toHaveValue('8.3'))
    return { user, dialog }
  }

  it('字段初值：域名空、备注空、根目录跟随域名、版本取探测结果、端口 80', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const { user, dialog } = await openCreate()
    const inputs = [...dialog.querySelectorAll('input')]
    expect(inputs).toHaveLength(4)
    expect(inputs[0].value).toBe('')
    expect(inputs[1].value).toBe('80')
    expect(inputs[2].value).toBe('')
    expect(inputs[3].value).toBe('')
    expect(within(dialog).queryByLabelText('伪静态预设')).toBeNull()
    expect(within(dialog).queryByRole('checkbox', { name: /启用整站重定向/ })).toBeNull()
    expect(within(dialog).queryByRole('checkbox', { name: /SPA 回退/ })).toBeNull()
    await user.type(within(dialog).getByLabelText(/^域名/), 'new.test')
    expect(within(dialog).getByLabelText(/站点根目录/)).toHaveValue('/var/www/new.test')
    expect(within(dialog).getByLabelText('PHP 版本')).toHaveValue('8.3')
    expect(screen.queryByText('ZaoBot 站点目录')).toBeNull()
    expect(screen.getByText('写配置 → 启用 → 校验 → 重载，任何一步失败都会自动回滚。')).toBeInTheDocument()
    expect(within(dialog).getByRole('heading', { name: '新建站点' })).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/sites/php-versions')).toHaveLength(1)
  })

  it('数据库选择器：默认不创建，列出本机实例；选中后库名跟随域名', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const { user, dialog } = await openCreate()
    const database = within(dialog).getByLabelText('数据库') as HTMLSelectElement
    await within(dialog).findByRole('option', { name: '本机 MySQL' })
    expect([...database.options].map((item) => item.textContent)).toEqual(['不创建', '本机 MySQL'])
    expect(database.value).toBe('none')
    expect(dialog.textContent).toContain('只创建一个空库')
    await user.type(within(dialog).getByLabelText(/^域名/), 'New.Test')
    await user.selectOptions(database, 'local|mysql')
    expect(within(dialog).getByLabelText(/^数据库名/)).toHaveValue('new_test')
  })

  it('先 dry_run 再执行，参数齐全且 site_root 来自列表 root', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText(/^域名/), 'new.test')
    await user.type(within(dialog).getByLabelText(/备注/), '新站备注')
    const listen = within(dialog).getByLabelText('端口')
    await user.clear(listen)
    await user.type(listen, '8080')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    const [dry, run] = runPosts(fake.calls, 'site_create')
    expect(dry.dry_run).toBe(true)
    expect(run.dry_run).toBe(false)
    for (const body of [dry, run]) {
      expect(body.params).toEqual({
        kind: 'php',
        domain: 'new.test',
        remark: '新站备注',
        root: '/var/www/new.test',
        listen: '8080',
        site_root: '/tmp/zaobot-smoke/nginx',
        php_version: '8.3',
        php_socket: '/run/php/php8.3-fpm.sock',
      })
    }
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('站点已创建'))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1))
    expect(screen.queryByRole('heading', { name: '新建站点' })).toBeNull()
  })

  it('新建不暴露伪静态/重定向/SPA；提交不带 rewrite/redirect/spa', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const { user, dialog } = await openCreate()
    expect(within(dialog).queryByLabelText('伪静态预设')).toBeNull()
    expect(within(dialog).queryByRole('checkbox', { name: /启用整站重定向/ })).toBeNull()
    expect(within(dialog).queryByRole('checkbox', { name: /SPA 回退/ })).toBeNull()
    await user.type(within(dialog).getByLabelText(/^域名/), 'php.test')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    for (const body of runPosts(fake.calls, 'site_create')) {
      expect(body.params).not.toHaveProperty('rewrite')
      expect(body.params).not.toHaveProperty('redirect_target')
      expect(body.params).not.toHaveProperty('spa')
    }
  })

  it('PHP 版本探测为空：禁用提交并说明，不发请求', async () => {
    const fake = setup({
      'GET /sites/php-versions': () => ({ versions: [], source: 'discover', hint: '读不到 /etc/php' }),
    })
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新建站点/ }))
    const dialog = await screen.findByRole('dialog')
    expect(await within(dialog).findAllByText(/未检测到 PHP-FPM/)).not.toHaveLength(0)
    const select = within(dialog).getByLabelText('PHP 版本') as HTMLSelectElement
    expect(select).toBeDisabled()
    await user.type(within(dialog).getByLabelText(/^域名/), 'nophp.test')
    const save = within(dialog).getByRole('button', { name: '保存' })
    expect(save).toBeDisabled()
    expect(save).toHaveAttribute('title', '未检测到 PHP-FPM')
    fake.calls.length = 0
    await user.click(save)
    expect(runPosts(fake.calls, 'site_create')).toHaveLength(0)
  })

  it('PHP 版本读取失败：显示原因与重试，禁用提交', async () => {
    const fake = setup({
      'GET /sites/php-versions': () => {
        throw new ApiError({ kind: 'http', status: 500, message: '探测失败' })
      },
    })
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新建站点/ }))
    const dialog = await screen.findByRole('dialog')
    expect(await within(dialog).findByText(/读取 PHP 版本失败/)).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '重试' })).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '保存' })).toBeDisabled()
  })

  it('预演失败：只发一个请求，文案逐字，对话框留着', async () => {
    const fake = setup({
      'POST /playbooks/site_create/run': () => ({ run: okRun('site_create', 'failed', FAILED_REPORT) }),
    })
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText(/^域名/), 'bad.test')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(within(dialog).getByRole('alert')).toBeInTheDocument())
    expect(within(dialog).getByRole('alert').textContent).toMatch(/^预演没有通过，未改动系统。/)
    expect(within(dialog).getByRole('alert').textContent).toContain('校验配置')
    expect(runPosts(fake.calls, 'site_create')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(0)
    expect(screen.queryByText('执行结果')).toBeNull()
    expect(env.toast.success).not.toHaveBeenCalled()
    expect(screen.getByRole('heading', { name: '新建站点' })).toBeInTheDocument()
  })

  it('执行失败：两次请求，文案是「执行失败。」，对话框留着', async () => {
    const fake = setup({
      'POST /playbooks/site_create/run': (call) => ({
        run: call.body?.dry_run
          ? okRun('site_create', 'dry_run')
          : okRun('site_create', 'failed', FAILED_REPORT),
      }),
    })
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText(/^域名/), 'bad.test')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    await waitFor(() => expect(within(dialog).getByRole('alert').textContent).toMatch(/^执行失败。/))
    expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(0)
    expect(screen.queryByText('执行结果')).toBeNull()
  })

  it('提交前前端校验域名、根目录与端口，不发请求', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText(/^域名/), 'bad domain')
    const root = within(dialog).getByLabelText(/站点根目录/)
    await user.clear(root)
    await user.type(root, 'relative/path')
    const listen = within(dialog).getByLabelText('端口')
    await user.clear(listen)
    await user.type(listen, '99999')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    expect(await within(dialog).findByText('域名只能包含字母、数字和连字符')).toBeInTheDocument()
    expect(within(dialog).getByText('路径必须是绝对路径')).toBeInTheDocument()
    expect(within(dialog).getByText('端口必须在 1–65535 之间')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/playbooks/site_create/run')).toHaveLength(0)
  })

  it('根目录留空按 /var/www/<域名> 提交，端口留空按 80', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const { user, dialog } = await openCreate()
    await user.type(within(dialog).getByLabelText(/^域名/), '  new.test  ')
    await user.clear(within(dialog).getByLabelText(/站点根目录/))
    await user.clear(within(dialog).getByLabelText('端口'))
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    expect(callsTo(fake.calls, 'POST', '/playbooks/site_create/run').map((call) => call.options))
      .toEqual([{ timeoutMs: 300_000 }, { timeoutMs: 300_000 }])
    expect(runPosts(fake.calls, 'site_create')[0].params).toMatchObject({
      domain: 'new.test',
      root: '/var/www/new.test',
      listen: '80',
    })
  })

  it('HTML 页签新建：kind=html，无 PHP 字段', async () => {
    const html = clone(SITES)
    html.items = [{
      ...clone(SITES.items[0]),
      domain: 'static.test',
      kind: 'html',
      php_version: null,
      remark: '静态站',
      server_names: ['static.test'],
    }]
    const fake = setup({ 'GET /sites': () => html })
    fake.renderPage('/sites?type=html')
    await screen.findByText('static.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新建站点/ }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).queryByLabelText('PHP 版本')).toBeNull()
    expect(within(dialog).queryByLabelText('数据库')).toBeNull()
    await user.type(within(dialog).getByLabelText(/^域名/), 'html.test')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    expect(runPosts(fake.calls, 'site_create')[0].params).toMatchObject({
      kind: 'html',
      domain: 'html.test',
      root: '/var/www/html.test',
    })
    expect(runPosts(fake.calls, 'site_create')[0].params).not.toHaveProperty('php_version')
  })
})

/* ============================================================
 * 编辑
 * ============================================================ */

describe('编辑', () => {
  /* 面板站点：编辑前读到的配置带 zaobot-meta（v=1），才允许结构化保存。 */
  function editPreview(): MutablePreview {
    const preview = clone(PREVIEW)
    preview.source = DETAIL.config_path
    preview.content =
      '# 由 ZaoBot 生成\n# zaobot-meta: ' +
      JSON.stringify({
        v: 1,
        kind: 'php',
        domain: 'fixture-live.test',
        root: '/tmp/zaobot-smoke-www/a',
        listen: '8080',
        php: { version: '8.2' },
        remark: '主站',
      }) +
      '\nserver {}\n'
    return preview
  }

  async function openEdit(domain = 'fixture-live.test') {
    const fake = setup({ 'GET /sites/import/preview': () => editPreview() })
    fake.renderPage('/sites')
    const row = await rowFor(domain)
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByLabelText(/站点根目录/)).toBeInTheDocument(), { timeout: 5000 })
    return { fake, user, dialog }
  }

  it('域名只读；备注、根目录与端口带初值；先读现有配置再可保存', async () => {
    const fake = setup({ 'GET /sites/import/preview': () => editPreview() })
    fake.renderPage('/sites')
    const row = await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '编辑站点 fixture-live.test' })).toBeInTheDocument()
    expect(dialog.textContent).toContain('保存会先自动做一次只读预检')
    await waitFor(() => expect(within(dialog).getByLabelText(/站点根目录/)).toBeInTheDocument())
    const inputs = [...dialog.querySelectorAll('input')]
    expect(inputs).toHaveLength(4)
    expect(inputs[0].value).toBe('fixture-live.test')
    expect(inputs[0]).toHaveAttribute('readonly')
    expect(inputs[1].value).toBe('8080')
    expect(inputs[2].value).toBe('主站')
    expect(inputs[3].value).toBe('/tmp/zaobot-smoke-www/a')
    expect(callsTo(fake.calls, 'GET', '/sites/import/preview')).toHaveLength(1)
  })

  it('读回重定向并保存：勾选态/目标/状态码正确，site_apply 写回 redirect', async () => {
    const preview = editPreview()
    preview.content =
      '# 由 ZaoBot 生成\n# zaobot-meta: ' +
      JSON.stringify({
        v: 1,
        kind: 'php',
        domain: 'fixture-live.test',
        root: '/tmp/zaobot-smoke-www/a',
        listen: '8080',
        php: { version: '8.2' },
        redirect: { target: 'https://new.example.com/', status: 302 },
      }) +
      '\nserver {}\n'
    const fake = setup({ 'GET /sites/import/preview': () => preview })
    fake.renderPage('/sites')
    const row = await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    const checkbox = await within(dialog).findByRole('checkbox', { name: /启用整站重定向/ })
    await waitFor(() => expect(checkbox).toBeChecked())
    const target = within(dialog).getByLabelText(/重定向目标/)
    expect(target).toHaveValue('https://new.example.com/')
    expect(within(dialog).getByLabelText('重定向类型')).toHaveValue('302')
    expect(within(dialog).queryByLabelText(/站点根目录/)).toBeNull()

    await user.clear(target)
    await user.type(target, 'https://newer.example.com/')
    await user.selectOptions(within(dialog).getByLabelText('重定向类型'), '301')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_apply')).toHaveLength(2))
    const spec = JSON.parse(runPosts(fake.calls, 'site_apply')[0].params!.spec)
    expect(spec.redirect).toEqual({ target: 'https://newer.example.com/', status: 301 })
    expect(spec.root).toBe('/tmp/zaobot-smoke-www/a')
    expect(spec.php).toEqual({ version: '8.2' })
  })

  it('走 site_apply：先预演再执行，spec 带 kind 与新字段并保留别名', async () => {
    const { fake, user, dialog } = await openEdit()
    // openEdit 用默认 SITES；这里只验证默认改名根目录的路径。
    const root = within(dialog).getByLabelText(/站点根目录/)
    await user.clear(root)
    await user.type(root, '/tmp/zaobot-smoke-www/b')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_apply')).toHaveLength(2))
    expect(callsTo(fake.calls, 'POST', '/playbooks/site_apply/run').map((call) => call.options))
      .toEqual([{ timeoutMs: 300_000 }, { timeoutMs: 300_000 }])
    const [dry, run] = runPosts(fake.calls, 'site_apply')
    expect(dry.dry_run).toBe(true)
    expect(run.dry_run).toBe(false)
    expect(runPosts(fake.calls, 'site_create')).toHaveLength(0)
    for (const body of [dry, run]) {
      expect(body.params).toMatchObject({
        domain: 'fixture-live.test',
        site_root: '/tmp/zaobot-smoke/nginx',
        nginx_unit: 'nginx',
      })
      const spec = JSON.parse(body.params!.spec)
      expect(spec).toMatchObject({
        v: 1,
        kind: 'php',
        domain: 'fixture-live.test',
        remark: '主站',
        root: '/tmp/zaobot-smoke-www/b',
        listen: '8080',
        php: { version: '8.2' },
      })
    }
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('站点已更新'))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1))
  })

  it('编辑仍可设置伪静态预设并写入 spec.rewrite', async () => {
    const { fake, user, dialog } = await openEdit()
    await user.selectOptions(within(dialog).getByLabelText('伪静态预设'), 'wordpress')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_apply')).toHaveLength(2))
    for (const body of runPosts(fake.calls, 'site_apply')) {
      expect(JSON.parse(body.params!.spec).rewrite).toBe('wordpress')
    }
  })

  it('现有 zaobot-meta 里的 send_host / socket / 别名 / max_body 不因编辑丢失', async () => {
    const proxy = clone(PROXY_SITE)
    const data = clone(SITES)
    data.items = [proxy]
    data.count = 1
    const meta = {
      v: 1, kind: 'proxy', domain: 'app.test', aliases: ['www.app.test'],
      remark: '容器接入', listen: '80', proxy: { upstream: '127.0.0.1:3000', send_host: 'app.internal' },
      origin: 'docker', container: { name: 'web-1', port: 3000 }, max_body: '20m',
    }
    const preview = clone(PREVIEW)
    preview.source = proxy.config_path!
    preview.content = '# 由 ZaoBot 生成\n# zaobot-meta: ' + JSON.stringify(meta) + '\nserver {}\n'
    const fake = setup({
      'GET /sites': () => data,
      'GET /sites/import/preview': () => preview,
    })
    fake.renderPage('/sites?type=proxy')
    const row = await rowFor('app.test')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByLabelText('发送域名')).toHaveValue('app.internal'))
    expect(within(dialog).getByLabelText(/目标/)).toHaveValue('127.0.0.1:3000')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_apply')).toHaveLength(2))
    const spec = JSON.parse(runPosts(fake.calls, 'site_apply')[0].params!.spec)
    expect(spec.proxy).toEqual({ upstream: '127.0.0.1:3000', send_host: 'app.internal' })
    expect(spec.aliases).toEqual(['www.app.test'])
    expect(spec.max_body).toBe('20m')
    expect(spec.origin).toBe('docker')
    expect(spec.container).toEqual({ name: 'web-1', port: 3000 })
  })

  it('读现有配置失败：停在对话框并禁用保存', async () => {
    const fake = setup({
      'GET /sites/import/preview': () => {
        throw new ApiError({ kind: 'http', status: 404, message: '文件不存在' })
      },
    })
    fake.renderPage('/sites')
    const row = await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    expect(await within(dialog).findByText(/读取现有配置失败，未改动系统/)).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '保存' })).toBeDisabled()
  })

  it('预演失败：只发一个请求，文案逐字', async () => {
    const fake = setup({
      'GET /sites/import/preview': () => editPreview(),
      'POST /playbooks/site_apply/run': () => ({
        run: okRun('site_apply', 'failed', [
          { id: 'check', name: '检查站点目录', status: 'failed', error: '目录不可访问：/nope（not found）' },
        ]),
      }),
    })
    fake.renderPage('/sites')
    const row = await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByLabelText(/站点根目录/)).toBeInTheDocument())
    const root = within(dialog).getByLabelText(/站点根目录/)
    await user.clear(root)
    await user.type(root, '/nope')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(within(dialog).getByRole('alert').textContent).toMatch(/^预演没有通过，未改动系统。/))
    expect(within(dialog).getByRole('alert').textContent).toContain('目录不可访问')
    expect(runPosts(fake.calls, 'site_apply')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(0)
    expect(screen.queryByText('执行结果')).toBeNull()
  })

  it('预演返回 dry_run 之外的状态也当失败，不发第二个请求', async () => {
    const fake = setup({
      'GET /sites/import/preview': () => editPreview(),
      'POST /playbooks/site_apply/run': () => ({ run: okRun('site_apply', 'ok') }),
    })
    fake.renderPage('/sites')
    const row = await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByLabelText(/站点根目录/)).toBeInTheDocument())
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(within(dialog).getByRole('alert').textContent).toMatch(/^预演没有通过，未改动系统。/))
    expect(runPosts(fake.calls, 'site_apply')).toHaveLength(1)
  })

  it('执行失败：两次请求，文案是「执行失败。」，对话框留着', async () => {
    const fake = setup({
      'GET /sites/import/preview': () => editPreview(),
      'POST /playbooks/site_apply/run': (call) => ({
        run: call.body?.dry_run
          ? okRun('site_apply', 'dry_run')
          : okRun('site_apply', 'failed', FAILED_REPORT),
      }),
    })
    fake.renderPage('/sites')
    const row = await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByLabelText(/站点根目录/)).toBeInTheDocument())
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_apply')).toHaveLength(2))
    await waitFor(() => expect(within(dialog).getByRole('alert').textContent).toMatch(/^执行失败。/))
    expect(env.toast.success).not.toHaveBeenCalled()
  })
})

/* ============================================================
 * 删除
 * ============================================================ */

describe('删除', () => {
  it('确认框参数逐字：危险、手打域名、说明日志保留；输错不解锁', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('fixture-live.test')
    const user = userEvent.setup()
    const menuItem = await openRowMenu('fixture-live.test')
    await user.click(menuItem)
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '删除站点 fixture-live.test' })).toBeInTheDocument()
    expect(within(dialog).getByText('会先停用、重载 nginx，然后删除配置文件。日志保留——站删掉之后还能查它为什么 502。')).toBeInTheDocument()
    const input = within(dialog).getByLabelText('输入确认')
    const confirmButton = within(dialog).getByRole('button', { name: '删除' })
    expect(confirmButton).toBeDisabled()

    await user.type(input, 'fixture-live.co')
    expect(confirmButton).toBeDisabled()
    fake.calls.length = 0
    await user.keyboard('{Enter}')
    expect(runPosts(fake.calls, 'site_delete')).toHaveLength(0)

    await user.clear(input)
    await user.type(input, 'fixture-live.test')
    expect(confirmButton).toBeEnabled()
  })

  it('取消则不发请求', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(await openRowMenu('fixture-live.test'))
    const dialog = await screen.findByRole('dialog')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    expect(fake.calls.filter((call) => call.method === 'POST')).toHaveLength(0)
  })

  it('确认后只发一次、不预演、参数是域名与列表 root', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(await openRowMenu('fixture-live.test'))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), 'fixture-live.test')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '删除' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_delete')).toHaveLength(1))
    expect(runPosts(fake.calls, 'site_delete')[0].dry_run).toBe(false)
    expect(runPosts(fake.calls, 'site_delete')[0].params).toEqual({
      domain: 'fixture-live.test',
      site_root: '/tmp/zaobot-smoke/nginx',
    })
    expect(runPosts(fake.calls, 'site_delete_disabled')).toHaveLength(0)
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('站点已删除'))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1))
  })

  it('未启用站点：删除走 site_delete_disabled，参数不含 nginx_unit，文案说明不 reload', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('fixture-off.test')
    const user = userEvent.setup()
    const menuItem = await openRowMenu('fixture-off.test')
    await user.click(menuItem)
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '删除站点 fixture-off.test' })).toBeInTheDocument()
    expect(
      within(dialog).getByText('站点未启用，直接删除配置文件，不会 reload nginx；日志保留。'),
    ).toBeInTheDocument()
    expect(
      within(dialog).queryByText('会先停用、重载 nginx，然后删除配置文件。日志保留——站删掉之后还能查它为什么 502。'),
    ).toBeNull()

    await user.type(within(dialog).getByLabelText('输入确认'), 'fixture-off.test')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '删除' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_delete_disabled')).toHaveLength(1))
    const body = runPosts(fake.calls, 'site_delete_disabled')[0]
    expect(body.dry_run).toBe(false)
    expect(body.params).toEqual({
      domain: 'fixture-off.test',
      site_root: '/tmp/zaobot-smoke/nginx',
    })
    expect(body.params).not.toHaveProperty('nginx_unit')
    expect(runPosts(fake.calls, 'site_delete')).toHaveLength(0)
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('站点已删除'))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1))
  })

  it('删除失败：toast「删除失败，站点可能还在。」，不刷新、不弹报告', async () => {
    const fake = setup({
      'POST /playbooks/site_delete/run': () => ({ run: okRun('site_delete', 'failed', FAILED_REPORT) }),
    })
    fake.renderPage()
    await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(await openRowMenu('fixture-live.test'))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), 'fixture-live.test')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '删除' }))

    await waitFor(() => expect(env.toast.error).toHaveBeenCalled())
    const message = env.toast.error.mock.calls.map((args) => String(args[0])).join('|')
    expect(message.startsWith('删除失败，站点可能还在。')).toBe(true)
    expect(message).toContain('校验配置')
    expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(0)
    expect(screen.queryByText('执行结果')).toBeNull()
  })
})

/* ============================================================
 * 详情
 * ============================================================ */

describe('详情', () => {
  it('取 /sites/<domain>，列出全部十一个字段', async () => {
    const fake = setup()
    fake.renderPage('/sites/fixture-live.test')
    expect(await screen.findByRole('heading', { name: '站点信息' })).toBeInTheDocument()
    await waitFor(() => expect(document.querySelectorAll('dt')).toHaveLength(11))
    expect(callsTo(fake.calls, 'GET', '/sites/fixture-live.test')).toHaveLength(1)
    const text = document.body.textContent || ''
    for (const piece of ['网站', 'fixture-live.test', '已启用', '/tmp/zaobot-smoke-www/a', '8080', '441 字节', '是']) {
      expect(text).toContain(piece)
    }
  })

  it('重定向/SPA 展示，根目录与配置文件直达文件页', async () => {
    const detail = clone(DETAIL) as Site
    detail.redirect_target = 'https://new.example.com/'
    detail.redirect_status = 302
    detail.spa = true
    const fake = setup({ 'GET /sites/fixture-live.test': () => detail })
    fake.renderPage('/sites/fixture-live.test')
    await screen.findByRole('heading', { name: '站点信息' })
    expect(await screen.findByText('302 临时 → https://new.example.com/')).toBeInTheDocument()
    expect(screen.getByText('SPA 回退到 index.html')).toBeInTheDocument()
    const links = [...document.querySelectorAll('a')].map((link) => link.getAttribute('href') || '')
    expect(links.some((href) => href.includes('/files?path=' + encodeURIComponent('/tmp/zaobot-smoke-www/a')))).toBe(true)
    expect(links.some((href) => href.includes('&edit=' + encodeURIComponent('/tmp/zaobot-smoke/nginx/sites-available/fixture-live.test.conf')))).toBe(true)
  })

  it('外部依赖：只读复用预览接口，分组展示并给软件指纹', async () => {
    const preview = clone(PREVIEW)
    preview.generator = { kind: 'baota', label: '宝塔' }
    const fake = setup({ 'GET /sites/import/preview': () => preview })
    fake.renderPage('/sites/fixture-live.test')
    await waitFor(() => expect(document.querySelectorAll('dt')).toHaveLength(11))
    expect(await screen.findByText('外部依赖')).toBeInTheDocument()
    await waitFor(() => expect(screen.getByText('生成者指纹：宝塔')).toBeInTheDocument())
    const heads = [...document.querySelectorAll('h4')].map((node) => node.textContent)
    expect(heads.slice(0, 4)).toEqual(['include 的文件 1', '证书 1', '站点根目录 1', '日志文件 1'])
    expect(screen.getByText('这些路径由配置引用，面板只读展示：证书、站点文件与 include 的 snippet 留在宿主原地，不会被复制。')).toBeInTheDocument()
    const previewCalls = fake.calls.filter((call) => call.path === '/sites/import/preview')
    expect(previewCalls).toHaveLength(1)
    expect(previewCalls[0].query).toEqual({ source: DETAIL.config_path })
  })

  it('外部依赖为空时给一句事实', async () => {
    const preview = clone(PREVIEW)
    preview.deps = []
    const fake = setup({ 'GET /sites/import/preview': () => preview })
    fake.renderPage('/sites/fixture-live.test')
    await waitFor(() => expect(document.querySelectorAll('dt')).toHaveLength(11))
    expect(await screen.findByText('这份配置没有引用宿主上的其他路径。')).toBeInTheDocument()
    expect(screen.getByText('生成者指纹：未识别到第三方面板')).toBeInTheDocument()
  })

  it('404 时显示「没有这个站点」并可以回列表', async () => {
    const fake = setup({
      'GET /sites/fixture-live.test': () => {
        throw new ApiError({ kind: 'http', status: 404, message: '没有这个站点', hint: '检查域名' })
      },
    })
    fake.renderPage('/sites/fixture-live.test')
    expect(await screen.findByText('没有这个站点')).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '回列表' }))
    expect(await screen.findByText('fixture-off.test')).toBeInTheDocument()
  })

  it('操作与列表行一致：启用时只有停用', async () => {
    const fake = setup()
    fake.renderPage('/sites/fixture-live.test')
    await screen.findByRole('button', { name: '停用' })
    expect(screen.queryByRole('button', { name: '启用' })).toBeNull()
    expect(screen.getByRole('button', { name: '编辑' })).toBeInTheDocument()
  })

  it('启用操作带上列表接口的 site_root', async () => {
    const data = clone(SITES)
    data.root = '/data/zaobot/nginx'
    const detail = clone(DETAIL)
    detail.enabled = false
    const fake = setup({
      'GET /sites': () => data,
      'GET /sites/fixture-live.test': () => detail,
    })
    fake.renderPage('/sites/fixture-live.test')
    await screen.findByRole('button', { name: '启用' })
    const user = userEvent.setup()
    fake.calls.length = 0
    await user.click(screen.getByRole('button', { name: '启用' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_enable')).toHaveLength(1))
    expect(runPosts(fake.calls, 'site_enable')[0].params).toMatchObject({ site_root: '/data/zaobot/nginx' })
  })

  it('详情页删除成功：刷新后回到列表', async () => {
    const fake = setup()
    fake.renderPage('/sites/fixture-live.test')
    await screen.findByRole('button', { name: '更多操作：fixture-live.test' })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '更多操作：fixture-live.test' }))
    await user.click(await screen.findByRole('menuitem', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), 'fixture-live.test')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_delete')).toHaveLength(1))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '关闭' }))
    expect(await screen.findByRole('heading', { name: '网站' })).toBeInTheDocument()
  })

  it('?domain 深链接直达详情；浏览器标题带域名', async () => {
    const fake = setup()
    fake.renderPage('/sites?domain=fixture-live.test')
    expect(await screen.findByRole('heading', { name: '站点信息' })).toBeInTheDocument()
    await waitFor(() => expect(document.title).toBe('fixture-live.test · 网站 · ZaoBot'))
  })

  it('站点上下文：进入详情写入 site，离开清除', async () => {
    const fake = setup()
    fake.renderPage('/sites/fixture-live.test')
    await screen.findByRole('heading', { name: '站点信息' })
    await waitFor(() => expect(getContextSelection()).toEqual({
      kind: 'site',
      id: 'fixture-live.test',
      label: '站点 fixture-live.test',
    }))
    const user = userEvent.setup()
    await user.click(screen.getByRole('link', { name: '网站' }))
    await waitFor(() => expect(getContextSelection()).toBeNull())
  })
})

/* ============================================================
 * 导入
 * ============================================================ */

describe('导入', () => {
  it('打开时拉 /sites/importable，显示宿主目录与站点行；确认默认禁用', async () => {
    const fake = setup()
    fake.renderPage()
    const { dialog } = await openImportDialog()
    expect(callsTo(fake.calls, 'GET', '/sites/importable')).toHaveLength(1)
    expect(within(dialog).getByRole('heading', { name: '导入宿主上已有的站点' })).toBeInTheDocument()
    expect(within(dialog).getByText('只复制配置文件。证书、站点文件、include 的 snippet 留在宿主原地。')).toBeInTheDocument()
    expect(within(dialog).getByText('/tmp/zaobot-smoke-ngx/conf.d')).toBeInTheDocument()
    expect(within(dialog).getByText('1 个站点')).toBeInTheDocument()
    const confirm = within(dialog).getByRole('button', { name: '确认导入' })
    expect(confirm).toBeDisabled()
    expect(confirm).toHaveAttribute('title', '先在左边选一个站点')
  })

  it('列表为空时原样显示后端给的 message', async () => {
    const data = clone(IMPORTABLE)
    data.items = []
    data.count = 0
    data.message = '探测还没完成，稍后再打开这个对话框。'
    const fake = setup({ 'GET /sites/importable': () => data })
    fake.renderPage()
    const { dialog } = await openImportDialog()
    expect(within(dialog).getAllByText('探测还没完成，稍后再打开这个对话框。').length).toBeGreaterThanOrEqual(1)
  })

  it('不可导入的项禁用、带「已存在」与 conflict 原因；空 conflict 用缺省原因', async () => {
    const first = clone(IMPORTABLE)
    first.items[0].importable = false
    first.items[0].conflict = 'ZaoBot 里已有同名站点 import-me.test'
    const fakeOne = setup({ 'GET /sites/importable': () => first })
    fakeOne.renderPage()
    const { dialog: d1 } = await openImportDialog()
    const row = within(d1).getByRole('button', { name: /import-me\.test/ })
    expect(row).toBeDisabled()
    expect(row).toHaveAttribute('title', 'ZaoBot 里已有同名站点 import-me.test')
    expect(row.textContent).toContain('已存在')
  })

  it('conflict 为空时用缺省原因；第三方生成者只警告不拦', async () => {
    const data = clone(IMPORTABLE)
    data.items[0].importable = false
    data.items[0].conflict = null
    const fake = setup({ 'GET /sites/importable': () => data })
    const firstView = fake.renderPage()
    const { dialog } = await openImportDialog()
    const row = within(dialog).getByRole('button', { name: /import-me\.test/ })
    expect(row).toHaveAttribute('title', 'ZaoBot 里已有同名站点 import-me.test')
    firstView.unmount()

    const data2 = clone(IMPORTABLE)
    data2.items[0].generator = { kind: 'baota', label: '宝塔', conflicts: true }
    const fake2 = setup({ 'GET /sites/importable': () => data2 })
    fake2.renderPage()
    const { dialog: d2 } = await openImportDialog()
    const row2 = within(d2).getByRole('button', { name: /import-me\.test/ })
    expect(row2).toBeEnabled()
    expect(row2.textContent).toContain('宝塔')
  })

  it('行上显示别名数与字节数', async () => {
    const data = clone(IMPORTABLE)
    data.items[0].server_names = ['import-me.test', 'www.import-me.test']
    const fake = setup({ 'GET /sites/importable': () => data })
    fake.renderPage()
    const { dialog } = await openImportDialog()
    const row = within(dialog).getByRole('button', { name: /import-me\.test/ })
    expect(row.textContent).toContain('1 个别名')
    expect(row.textContent).toContain('236 字节')
  })

  it('对话框已开时再点导入不重复拉列表', async () => {
    const fake = setup()
    fake.renderPage()
    const header = screen.getByRole('button', { name: '导入站点' })
    const { user } = await openImportDialog()
    expect(user).toBeDefined()
    fireEvent.click(header)
    await new Promise((resolve) => setTimeout(resolve, 30))
    expect(callsTo(fake.calls, 'GET', '/sites/importable')).toHaveLength(1)
    expect(document.querySelectorAll('[role="dialog"]')).toHaveLength(1)
  })

  it('选中后拉预览（source 正确），确认可用且行标记为选中', async () => {
    const fake = setup()
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    const row = within(dialog).getByRole('button', { name: /import-me\.test/ })
    fake.calls.length = 0
    await user.click(row)
    await waitFor(() => expect(within(dialog).getByRole('button', { name: '确认导入' })).toBeEnabled())
    const previewCalls = fake.calls.filter((call) => call.path === '/sites/import/preview')
    expect(previewCalls).toHaveLength(1)
    expect(previewCalls[0].query).toEqual({ source: '/tmp/zaobot-smoke-ngx/conf.d/import-me.test.conf' })
    expect(row).toHaveAttribute('aria-pressed', 'true')
  })

  it('每次选择都重新取预览，不缓存', async () => {
    const fake = setup()
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    const row = within(dialog).getByRole('button', { name: /import-me\.test/ })
    fake.calls.length = 0
    await user.click(row)
    await waitFor(() => expect(fake.calls.filter((call) => call.path === '/sites/import/preview')).toHaveLength(1))
    await user.click(row)
    await waitFor(() => expect(fake.calls.filter((call) => call.path === '/sites/import/preview')).toHaveLength(2))
  })

  it('依赖分组标题与顺序固定，同 kind 归一组并带数量；两条硬边界文案逐字', async () => {
    const fake = setup()
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await within(dialog).findByText('/tmp/zaobot-smoke-host/extra.conf')
    const heads = [...dialog.querySelectorAll('h4')].map((node) => node.textContent)
    expect(heads.slice(0, 4)).toEqual(['include 的文件 1', '证书 1', '站点根目录 1', '日志文件 1'])
    expect(within(dialog).getByText('这些不会复制，导入后仍指向宿主原地。')).toBeInTheDocument()
    expect(within(dialog).getAllByText(/这些不会复制/)).toHaveLength(1)
  })

  it('未知 kind 排在最后；没有依赖时写一句事实', async () => {
    const preview = clone(PREVIEW)
    preview.deps = [...preview.deps, { kind: 'upstream', value: '/run/upstream.sock' }]
    const fake = setup({ 'GET /sites/import/preview': () => preview })
    const firstView = fake.renderPage()
    const { user, dialog } = await openImportDialog()
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await within(dialog).findByText('/run/upstream.sock')
    const heads = [...dialog.querySelectorAll('h4')]
      .map((node) => node.textContent)
      .filter((text) => text !== '要注意' && text !== '导入之后')
    expect(heads[heads.length - 1]).toBe('upstream 1')
    firstView.unmount()

    const empty = clone(PREVIEW)
    empty.deps = []
    const fake2 = setup({ 'GET /sites/import/preview': () => empty })
    fake2.renderPage()
    const { user: user2, dialog: d2 } = await openImportDialog()
    await user2.click(within(d2).getByRole('button', { name: /import-me\.test/ }))
    expect(await within(d2).findByText('这份配置没有引用宿主上的其他路径。')).toBeInTheDocument()
    expect(within(d2).queryByText(/这些不会复制/)).toBeNull()
  })

  it('摘要含域名、大小、源路径与生成者', async () => {
    const preview = clone(PREVIEW)
    preview.generator = { kind: 'baota', label: '宝塔' }
    const fake = setup({ 'GET /sites/import/preview': () => preview })
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await within(dialog).findByText('/tmp/zaobot-smoke-host/extra.conf')
    for (const piece of ['import-me.test', '236 字节', '/tmp/zaobot-smoke-ngx/conf.d/import-me.test.conf', '宝塔']) {
      expect(dialog.textContent).toContain(piece)
    }
  })

  it('warnings 逐条成卡片，next_steps 每条一个代码块 + 复制', async () => {
    const copied: string[] = []
    const fake = setup()
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    /* userEvent.setup() 会安装自己的剪贴板 stub；在它之后再覆盖。 */
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async (value: string) => { copied.push(value) } },
    })
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await within(dialog).findByText('/tmp/zaobot-smoke-host/extra.conf')

    expect(within(dialog).getAllByRole('alert')).toHaveLength(PREVIEW.warnings.length)
    expect(dialog.textContent).toContain('要注意')
    expect(dialog.textContent).toContain('导入之后')
    expect(dialog.querySelectorAll('pre')).toHaveLength(PREVIEW.next_steps.length)

    await user.click(within(dialog).getAllByRole('button', { name: /复制/ })[0])
    await waitFor(() => expect(screen.getByText('已复制')).toBeInTheDocument())
    expect(copied).toEqual([PREVIEW.next_steps[0]])
  })

  it('剪贴板不可用时复制按钮仍在，并给出「复制失败」', async () => {
    const fake = setup()
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    try {
      delete (navigator as { clipboard?: unknown }).clipboard
    } catch {
      Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined })
    }
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await within(dialog).findByText('/tmp/zaobot-smoke-host/extra.conf')
    await user.click(within(dialog).getAllByRole('button', { name: /复制/ })[0])
    await waitFor(() => expect(screen.getByText('复制失败')).toBeInTheDocument())
  })

  it('预览取不到时确认退回禁用，显示指定文案，错误在对话框底部', async () => {
    const fake = setup({
      'GET /sites/import/preview': () => {
        throw new ApiError({ kind: 'http', status: 500, message: '读取失败', hint: '检查路径' })
      },
    })
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await within(dialog).findByText('预览读取失败，换一个站点或稍后再试。')
    const confirm = within(dialog).getByRole('button', { name: '确认导入' })
    expect(confirm).toBeDisabled()
    expect(confirm).toHaveAttribute('title', '预览读取失败，换一个站点或稍后再试。')
    expect(within(dialog).getByText(/读不了 import-me\.test 的预览/)).toBeInTheDocument()
    expect(within(dialog).getByRole('alert').textContent).toMatch(/读取失败/)
  })

  it('竞态：先选 A 再快速选 B，A 的响应后到，界面仍是 B', async () => {
    const previewA = clone(PREVIEW)
    previewA.domain = 'a-race.test'
    previewA.bytes = 111
    previewA.deps = [{ kind: 'root', value: '/race/a' }]
    const previewB = clone(PREVIEW)
    previewB.domain = 'b-race.test'
    previewB.bytes = 222
    previewB.deps = [{ kind: 'root', value: '/race/b' }]
    const data = clone(IMPORTABLE)
    data.items = [
      { ...clone(IMPORTABLE.items[0]), domain: 'a-race.test', config_path: '/host/a-race.test.conf' },
      { ...clone(IMPORTABLE.items[0]), domain: 'b-race.test', config_path: '/host/b-race.test.conf' },
    ]
    data.count = 2
    const pending: Array<{ source: string; resolve: (value: unknown) => void }> = []
    const fake = setup({
      'GET /sites/importable': () => data,
      'GET /sites/import/preview': (call) => {
        const entry = deferred<unknown>()
        pending.push({ source: String(call.query?.source || ''), resolve: entry.resolve })
        return entry.promise
      },
    })
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    await user.click(within(dialog).getByRole('button', { name: /a-race\.test/ }))
    await user.click(within(dialog).getByRole('button', { name: /b-race\.test/ }))
    expect(pending).toHaveLength(2)

    const b = pending.find((item) => item.source.includes('b-race.test'))!
    const a = pending.find((item) => item.source.includes('a-race.test'))!
    b.resolve(clone(previewB))
    await waitFor(() => expect(dialog.textContent).toContain('/race/b'))
    a.resolve(clone(previewA))
    await new Promise((resolve) => setTimeout(resolve, 50))
    expect(dialog.textContent).toContain('b-race.test')
    expect(dialog.textContent).not.toContain('/race/a')
  })

  it('导入执行：预演过了才真跑；source 是 config_path、site_root 是 zaobot_root', async () => {
    const fake = setup()
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await waitFor(() => expect(within(dialog).getByRole('button', { name: '确认导入' })).toBeEnabled())
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '确认导入' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_import')).toHaveLength(2))
    const [dry, run] = runPosts(fake.calls, 'site_import')
    expect(dry.dry_run).toBe(true)
    expect(run.dry_run).toBe(false)
    expect(run.params).toEqual({
      domain: 'import-me.test',
      source: '/tmp/zaobot-smoke-ngx/conf.d/import-me.test.conf',
      site_root: '/tmp/zaobot-smoke/nginx',
    })
    await waitFor(() => expect(screen.queryByRole('heading', { name: '导入宿主上已有的站点' })).toBeNull())
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已导入 import-me.test（未启用）'))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/playbooks/site_enable/run')).toHaveLength(0)
  })

  it('导入预演失败：只发一个请求，文案同编辑，对话框留着', async () => {
    const fake = setup({
      'POST /playbooks/site_import/run': () => ({
        run: okRun('site_import', 'failed', [
          { id: 'src', name: '检查源配置', status: 'failed', error: '文件不存在：/nope.conf' },
        ]),
      }),
    })
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await waitFor(() => expect(within(dialog).getByRole('button', { name: '确认导入' })).toBeEnabled())
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '确认导入' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_import')).toHaveLength(1))
    expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(0)
    expect(screen.getByRole('heading', { name: '导入宿主上已有的站点' })).toBeInTheDocument()
    const error = within(dialog).getByText(/^预演没有通过，未改动系统。/)
    expect(error.textContent).toContain('/nope.conf')
    expect(within(dialog).getByRole('button', { name: '确认导入' })).toBeEnabled()
  })

  it('导入执行失败：两次请求，文案是「执行失败。」，对话框留着', async () => {
    const fake = setup({
      'POST /playbooks/site_import/run': (call) => ({
        run: call.body?.dry_run
          ? okRun('site_import', 'dry_run')
          : okRun('site_import', 'failed', FAILED_REPORT),
      }),
    })
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await waitFor(() => expect(within(dialog).getByRole('button', { name: '确认导入' })).toBeEnabled())
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '确认导入' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_import')).toHaveLength(2))
    expect(screen.getByRole('heading', { name: '导入宿主上已有的站点' })).toBeInTheDocument()
    await waitFor(() => expect(within(dialog).getByText(/^执行失败。/)).toBeInTheDocument())
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('zaobot_root 变化时 site_root 跟着接口走', async () => {
    const data = clone(IMPORTABLE)
    data.zaobot_root = '/data/zaobot/nginx'
    const fake = setup({ 'GET /sites/importable': () => data })
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await waitFor(() => expect(within(dialog).getByRole('button', { name: '确认导入' })).toBeEnabled())
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '确认导入' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_import')).toHaveLength(2))
    expect(runPosts(fake.calls, 'site_import')[1].params).toMatchObject({ site_root: '/data/zaobot/nginx' })
  })

  it('三条硬边界：不复制证书/站点文件/snippet、不替代用户停用原站、导入后未启用', async () => {
    const fake = setup()
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    expect(within(dialog).getByText('只复制配置文件。证书、站点文件、include 的 snippet 留在宿主原地。')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: /import-me\.test/ }))
    await within(dialog).findByText('/tmp/zaobot-smoke-host/extra.conf')
    expect(within(dialog).getByText('这些不会复制，导入后仍指向宿主原地。')).toBeInTheDocument()
    expect(within(dialog).getByText(/已导入、未启用/)).toBeInTheDocument()
    expect(within(dialog).getByText(/systemctl reload nginx/)).toBeInTheDocument()
  })
})

/* ============================================================
 * F-11 类型页签 / 反向代理 / 容器接入
 * ============================================================ */

describe('类型页签', () => {
  it('纯函数：合法值原样，非法与 static 回落 php', () => {
    expect(normalizeSiteType('php')).toBe('php')
    expect(normalizeSiteType('proxy')).toBe('proxy')
    expect(normalizeSiteType('java')).toBe('java')
    expect(normalizeSiteType('html')).toBe('html')
    expect(normalizeSiteType('static')).toBe('php')
    expect(normalizeSiteType('nope')).toBe('php')
    expect(normalizeSiteType(null)).toBe('php')
    expect(normalizeSiteType(undefined)).toBe('php')
  })

  it('纯函数：HTML 页签收 static；缺 kind 按 other，不猜', () => {
    expect(siteMatchesTab({ domain: 'a', kind: 'html' }, 'html')).toBe(true)
    expect(siteMatchesTab({ domain: 'a', kind: 'static' }, 'html')).toBe(true)
    expect(siteMatchesTab({ domain: 'a', kind: 'php' }, 'html')).toBe(false)
    expect(siteKind({ domain: 'a' })).toBe('other')
    expect(siteKind({ domain: 'a', kind: 'PHP' })).toBe('php')
    const items: Site[] = [
      { domain: 'a', kind: 'php' },
      { domain: 'b', kind: 'proxy' },
      { domain: 'c', kind: 'static' },
      { domain: 'd' },
    ]
    expect(countByTab(items, 'php')).toBe(1)
    expect(countByTab(items, 'proxy')).toBe(1)
    expect(countByTab(items, 'html')).toBe(1)
    expect(countByTab(items, 'other')).toBe(1)
  })

  it('只展示可用类型页签；未上线类型收进「更多类型」并标未上线', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const names = screen.getAllByRole('tab').map((tab) => (tab.textContent || '').replace(/\d+$/, '').trim())
    expect(names).toEqual(['PHP 项目', '反向代理', 'HTML 项目'])
    expect(screen.queryByRole('tab', { name: /Java 项目/ })).toBeNull()
    expect(screen.queryByRole('tab', { name: /Node 项目/ })).toBeNull()
    expect(screen.queryByRole('tab', { name: '全部' })).toBeNull()
    expect(screen.getByRole('button', { name: /新建站点/ })).toBeInTheDocument()

    const tablist = screen.getByRole('tablist', { name: '网站类型' })
    expect(tablist.className).not.toContain('flex-1')
    expect(tablist.className).toContain('w-fit')
    expect(tablist.className).toContain('max-w-[calc(100%-84px)]')
    expect(tablist.className).not.toContain('max-w-full')
    expect(tablist.className).toContain('overflow-x-auto')
    for (const tab of screen.getAllByRole('tab')) {
      expect(tab.className).toContain('flex-none')
    }

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /更多类型/ }))
    for (const label of ['Java 项目', 'Node 项目', 'Go 项目', 'Python 项目', '其他项目']) {
      const item = await screen.findByRole('menuitem', { name: new RegExp(label) })
      expect(item.getAttribute('aria-disabled') === 'true' || item.hasAttribute('data-disabled')).toBe(true)
      expect(item.textContent).toContain('未上线')
    }
  })

  it('可用页签切换仍写 ?type=', async () => {
    const data = clone(SITES)
    data.items = [...data.items, clone(PROXY_SITE)]
    data.count = 4
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: /反向代理/ }))
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/sites?type=proxy'))
    expect(await screen.findByText('app.test')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /新建站点/ })).toBeInTheDocument()
    await user.click(screen.getByRole('tab', { name: /HTML 项目/ }))
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/sites?type=html'))
  })

  it('未上线类型深链接没有新建入口，更多类型显示当前类型', async () => {
    const fake = setup()
    fake.renderPage('/sites?type=java')
    await screen.findByText('「Java 项目」尚未上线')
    expect(screen.queryByRole('button', { name: /新建站点/ })).toBeNull()
    expect(screen.getByRole('button', { name: /更多类型/ }).textContent).toContain('Java 项目')
  })

  it('未上线类型的深链接：只显示空态，没有表格也没有激活页签', async () => {
    const fake = setup()
    fake.renderPage('/sites?type=python')
    await screen.findByText('「Python 项目」尚未上线')
    expect(document.querySelector('tbody tr')).toBeNull()
    expect(screen.getAllByRole('tab').every((tab) => tab.getAttribute('data-state') !== 'active')).toBe(true)
    expect(screen.getByText(/当前可用：PHP、反向代理、HTML/)).toBeInTheDocument()
  })

  it('地址：?type 决定页签，非法值 replace 回 php', async () => {
    const fake = setup()
    fake.renderPage('/sites?type=nope')
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/sites?type=php'))
    expect(screen.getByRole('tab', { name: /PHP 项目/ })).toHaveAttribute('data-state', 'active')
    expect(await screen.findByText('fixture-live.test')).toBeInTheDocument()
  })

  it('地址：切页签写进 ?type=，检索/详情不受类型限制', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: /HTML 项目/ }))
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/sites?type=html'))
    await user.click(screen.getByRole('tab', { name: /反向代理/ }))
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/sites?type=proxy'))
  })

  it('页签按 kind 过滤；HTML 页签也收 static', async () => {
    const data = clone(SITES)
    data.items = [
      clone(SITES.items[0]),
      { ...clone(SITES.items[0]), domain: 'static.test', kind: 'static', php_version: null, server_names: ['static.test'] },
      clone(PROXY_SITE),
    ]
    data.count = 3
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    expect((await rowFor('fixture-live.test')).textContent).toContain('fixture-live.test')
    expect(screen.queryByText('static.test')).toBeNull()
    expect(screen.queryByText('app.test')).toBeNull()
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: /HTML 项目/ }))
    expect(await screen.findByText('static.test')).toBeInTheDocument()
    expect(screen.queryByText('fixture-live.test')).toBeNull()
    await user.click(screen.getByRole('tab', { name: /反向代理/ }))
    expect(await screen.findByText('app.test')).toBeInTheDocument()
  })

  it('详情不受 ?type 影响：仍显示站点信息与十一个字段', async () => {
    const fake = setup()
    fake.renderPage('/sites/fixture-live.test?type=java')
    expect(await screen.findByRole('heading', { name: '站点信息' })).toBeInTheDocument()
    await waitFor(() => expect(document.querySelectorAll('dt')).toHaveLength(11))
    /* F-18：详情固定有五个页签；?type 只属于列表。 */
    expect(screen.queryAllByRole('tab')).toHaveLength(5)
  })
})

describe('反向代理', () => {
  function proxyData() {
    const data = clone(SITES)
    data.items = [clone(PROXY_SITE)]
    data.count = 1
    return data
  }

  it('列表列：域名、类型、状态、根目录、证书、操作；反代目标在类型列', async () => {
    const fake = setup({ 'GET /sites': () => proxyData() })
    fake.renderPage('/sites?type=proxy')
    await screen.findByText('app.test')
    const heads = [...document.querySelectorAll('thead th')].map((th) => th.textContent?.trim())
    expect(heads).toEqual(['域名', '类型', '状态', '根目录', '证书', '操作'])
    const row = await rowFor('app.test')
    expect(row.textContent).toContain('反向代理')
    expect(row.textContent).toContain('127.0.0.1:3000')
    expect(row.querySelector('code')?.textContent).toBe('127.0.0.1:3000')
    expect(within(row).getByTitle('纯 HTTP；点击管理 HTTPS').textContent).toBe('—')
  })

  it('来自容器：标签显示容器名，点击跳 Docker 页', async () => {
    const fake = setup({ 'GET /sites': () => proxyData() })
    fake.renderPage('/sites?type=proxy')
    const row = await rowFor('app.test')
    const link = within(row).getByRole('link', { name: /来自容器\s*web-1/ })
    expect(link).toHaveAttribute('href', '/containers?tab=containers')
    expect(row.textContent).toContain('来自容器')
  })

  it('上游容器列表里没有该容器：行旁 warn「上游容器不存在」', async () => {
    const fake = setup({
      'GET /sites': () => proxyData(),
      'GET /containers': () => ({ items: [] }),
    })
    fake.renderPage('/sites?type=proxy')
    expect(await screen.findByText('上游容器不存在')).toBeInTheDocument()
  })

  it('容器列表读取失败时不猜：不标上游不存在', async () => {
    const fake = setup({
      'GET /sites': () => proxyData(),
      'GET /containers': () => {
        throw new ApiError({ kind: 'http', status: 503, message: 'Docker daemon 无法连接' })
      },
    })
    fake.renderPage('/sites?type=proxy')
    await rowFor('app.test')
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(1))
    expect(screen.queryByText('上游容器不存在')).toBeNull()
  })

  it('新建对话框：目标、发送域名说明逐字，没有 PHP 字段', async () => {
    const fake = setup({ 'GET /sites': () => proxyData() })
    fake.renderPage('/sites?type=proxy')
    await screen.findByText('app.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新建站点/ }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '新建反向代理' })).toBeInTheDocument()
    expect(within(dialog).getByText('留空则把浏览器请求的 Host 原样转发；目标服务按域名分流时填写。')).toBeInTheDocument()
    expect(within(dialog).queryByLabelText('PHP 版本')).toBeNull()
    expect(within(dialog).queryByLabelText('数据库')).toBeNull()
    expect([...dialog.querySelectorAll('input')]).toHaveLength(5)
  })

  it('新建提交：site_create 参数 kind=proxy 与两个 proxy 字段；toast 给去反向代理链接', async () => {
    const fake = setup({ 'GET /sites': () => proxyData() })
    fake.renderPage('/sites?type=proxy')
    await screen.findByText('app.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新建站点/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/^域名/), 'proxy-new.test')
    await user.type(within(dialog).getByLabelText(/备注/), '容器转发')
    await user.type(within(dialog).getByLabelText(/目标/), '10.0.0.5:8080')
    await user.type(within(dialog).getByLabelText('发送域名'), 'app.internal')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    expect(runPosts(fake.calls, 'site_create')[0].params).toEqual({
      kind: 'proxy',
      domain: 'proxy-new.test',
      remark: '容器转发',
      listen: '80',
      site_root: '/tmp/zaobot-smoke/nginx',
      proxy_upstream: '10.0.0.5:8080',
      proxy_send_host: 'app.internal',
    })
    await waitFor(() =>
      expect(env.toast.success).toHaveBeenCalledWith('站点已创建', { label: '去反向代理', to: '/sites?type=proxy' }),
    )
  })

  it('目标校验与后端同边界：协议、路径、空格都报错且不发请求', async () => {
    const fake = setup({ 'GET /sites': () => proxyData() })
    fake.renderPage('/sites?type=proxy')
    await screen.findByText('app.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新建站点/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/^域名/), 'bad-proxy.test')
    const target = within(dialog).getByLabelText(/目标/)
    fake.calls.length = 0
    await user.type(target, 'http://10.0.0.5:8080')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('目标只接受 host[:port]，不要写 http:// 之类的协议前缀')).toBeInTheDocument()
    await user.clear(target)
    await user.type(target, '10.0.0.5:8080/api')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('目标只接受 host[:port]，不要带路径或查询串')).toBeInTheDocument()
    await user.clear(target)
    await user.type(target, 'bad host')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('目标不能含空白')).toBeInTheDocument()
    expect(runPosts(fake.calls, 'site_create')).toHaveLength(0)
  })

  it('发送域名可空（$host），非法变量被拦下', async () => {
    const fake = setup({ 'GET /sites': () => proxyData() })
    fake.renderPage('/sites?type=proxy')
    await screen.findByText('app.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新建站点/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/^域名/), 'p.test')
    await user.type(within(dialog).getByLabelText(/目标/), '127.0.0.1:3000')
    const send = within(dialog).getByLabelText('发送域名')
    fake.calls.length = 0
    await user.type(send, '$bad var')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText('发送域名含非法字符')).toBeInTheDocument()
    expect(runPosts(fake.calls, 'site_create')).toHaveLength(0)
    await user.clear(send)
    await user.type(send, '$host')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    expect(runPosts(fake.calls, 'site_create')[0].params?.proxy_send_host).toBe('$host')
  })

  it('校验纯函数：接受的 host[:port] 与拒绝的写法', () => {
    for (const good of ['127.0.0.1:3000', 'localhost', 'backend:9000', '[::1]:8080', '[::1]', 'a-b.example.com:80']) {
      expect(upstreamError(good)).toBeNull()
    }
    for (const bad of ['', 'http://x:80', 'x/path', 'a b', '999.1.1.1:80', 'x:0', 'x:99999', 'x:y']) {
      expect(upstreamError(bad)).not.toBeNull()
    }
    expect(sendHostError('')).toBeNull()
    expect(sendHostError('$host')).toBeNull()
    expect(sendHostError('app.internal')).toBeNull()
    expect(sendHostError('bad host')).not.toBeNull()
    expect(sendHostError('$bad-var')).not.toBeNull()
  })
})

describe('从容器接入', () => {
  it('openProxyFromContainer：记录预填（host 缺省 127.0.0.1），取一次即清', () => {
    const value = openProxyFromContainer({ container: 'web-1', port: 3000, domain: 'c.test' })
    expect(value).toEqual({ container: 'web-1', port: 3000, host: '127.0.0.1', domain: 'c.test' })
    expect(takeProxyPrefill()).toEqual(value)
    expect(takeProxyPrefill()).toBeNull()
    expect(openProxyFromContainer({ container: 'db', port: '5432', host: '10.0.0.2' })).toMatchObject({
      container: 'db', port: 5432, host: '10.0.0.2', domain: '',
    })
  })

  it('网站页消费预填：打开反向代理对话框并填好目标与备注', async () => {
    const data = clone(SITES)
    data.items = [clone(PROXY_SITE)]
    data.count = 1
    const fake = setup({ 'GET /sites': () => data })
    openProxyFromContainer({ container: 'web-1', port: 3000, host: '10.0.0.9', domain: 'from-container.test' })
    fake.renderPage('/sites?type=proxy&create=proxy')
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByRole('heading', { name: '新建反向代理' })).toBeInTheDocument())
    expect(within(dialog).getByLabelText(/^域名/)).toHaveValue('from-container.test')
    expect(within(dialog).getByLabelText(/目标/)).toHaveValue('10.0.0.9:3000')
    expect(within(dialog).getByLabelText(/备注/)).toHaveValue('web-1')
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/sites?type=proxy'))
    const user = userEvent.setup()
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    await waitFor(() =>
      expect(env.toast.success).toHaveBeenCalledWith(
        '已加入 网站 → 反向代理',
        { label: '去反向代理', to: '/sites?type=proxy' },
      ),
    )
  })
})

describe('规格与元数据', () => {
  it('parsePanelMeta：只认自己的 v1 文件头，坏 JSON / v2 / 外部配置都返回 null', () => {
    const spec = { v: 1, kind: 'proxy', domain: 'a.test', proxy: { upstream: '127.0.0.1:1' } }
    expect(parsePanelMeta('# 由 ZaoBot 生成\n# zaobot-meta: ' + JSON.stringify(spec) + '\nserver {}\n')).toEqual(spec)
    expect(parsePanelMeta('server { listen 80; }')).toBeNull()
    expect(parsePanelMeta('# zaobot-meta: {oops\n')).toBeNull()
    expect(parsePanelMeta('# zaobot-meta: {"v":2,"kind":"php","domain":"a"}\n')).toBeNull()
  })

  it('buildSiteSpec：从现有规格出发，保留别名 / max_body / origin / container / https', () => {
    const editor = editorForCreate('proxy')
    editor.domain = 'app.test'
    editor.remark = '新备注'
    editor.baseSpec = {
      v: 1,
      kind: 'proxy',
      domain: 'app.test',
      aliases: ['www.app.test'],
      max_body: '20m',
      origin: 'docker',
      container: { name: 'web-1', port: 3000 },
      https: { enabled: false },
      proxy: { upstream: 'old:1', send_host: 'old.internal' },
    }
    const spec = buildSiteSpec(editor, { root: '', listen: '80', upstream: '127.0.0.1:3000', sendHost: 'app.internal' })
    expect(spec).toMatchObject({
      v: 1,
      kind: 'proxy',
      domain: 'app.test',
      remark: '新备注',
      listen: '80',
      aliases: ['www.app.test'],
      max_body: '20m',
      origin: 'docker',
      container: { name: 'web-1', port: 3000 },
      https: { enabled: false },
      proxy: { upstream: '127.0.0.1:3000', send_host: 'app.internal' },
    })
    expect(spec.root).toBeUndefined()
    expect(spec.php).toBeUndefined()
  })

  it('applyBaseSpec 读回 zaobot-meta 的重定向与 SPA，并保留关闭重定向后的类型字段', () => {
    const base = {
      v: 1,
      kind: 'php',
      domain: 'old.example.com',
      root: '/var/www/old',
      redirect: { target: 'https://new.example.com/', status: 302 },
      spa: true,
      php: { version: '8.3' },
    }
    const editor = applyBaseSpec(editorForEdit({ ...DETAIL, domain: 'old.example.com', kind: 'php' } as Site), base)
    expect(editor.redirect).toBe(true)
    expect(editor.redirectTarget).toBe('https://new.example.com/')
    expect(editor.redirectStatus).toBe('302')
    expect(editor.spa).toBe(true)
    expect(editor.phpVersion).toBe('8.3')
    const without = applyBaseSpec(editorForEdit({ ...DETAIL, domain: 'old.example.com', kind: 'php' } as Site), {
      v: 1,
      kind: 'php',
      domain: 'old.example.com',
    })
    expect(without.redirect).toBe(false)
    expect(without.redirectTarget).toBe('')
    expect(without.spa).toBe(false)
  })

  it('重定向目标校验与摘要：只接受绝对 http(s)，拒绝注入字符', () => {
    expect(redirectTargetError('https://new.example.com/path?q=1')).toBeNull()
    expect(redirectTargetError('http://new.example.com')).toBeNull()
    for (const value of [
      '',
      'new.example.com',
      'ftp://new.example.com',
      'https://',
      ' https://new.example.com',
      'https://new.example.com/a b',
      'https://new.example.com/a;b',
      'https://new.example.com/$host',
      'https://new.example.com/{x}',
      'https://new.example.com/"x"',
    ]) {
      expect(redirectTargetError(value), value).not.toBeNull()
    }
    expect(siteRedirectLabel({ redirect_target: 'https://new.example.com', redirect_status: 301 }))
      .toBe('301 → https://new.example.com')
    expect(siteRedirectLabel({ redirect_target: 'https://new.example.com', redirect_status: 302 }))
      .toBe('302 → https://new.example.com')
    expect(siteRedirectLabel({ redirect_target: null })).toBeNull()
  })

  it('buildSiteSpec 写入 redirect/spa；prepareSubmission 在建站参数里带重定向并跳过 PHP 必填', () => {
    const editor = editorForCreate('php')
    editor.domain = 'old.example.com'
    editor.redirect = true
    editor.redirectTarget = ' https://new.example.com/ '
    editor.redirectStatus = '302'
    const spec = buildSiteSpec(editor, { root: '', listen: '80', upstream: '', sendHost: '' })
    expect(spec.redirect).toEqual({ target: 'https://new.example.com/', status: 302 })
    expect(spec.spa).toBeUndefined()

    const spa = editorForCreate('static')
    spa.domain = 'spa.example.com'
    spa.spa = true
    expect(buildSiteSpec(spa, { root: '/var/www/spa', listen: '80', upstream: '', sendHost: '' }).spa).toBe(true)
    expect(prepareSubmission(spa, '/var/lib/zaobot/nginx').params).toMatchObject({ spa: 'true' })

    const prepared = prepareSubmission(editor, '/var/lib/zaobot/nginx')
    expect(prepared.errors).toEqual({})
    expect(prepared.params).toMatchObject({
      kind: 'php',
      domain: 'old.example.com',
      site_root: '/var/lib/zaobot/nginx',
      redirect_target: 'https://new.example.com/',
      redirect_status: '302',
    })
    expect(prepared.params).not.toHaveProperty('root')
    expect(prepared.params).not.toHaveProperty('php_version')

    editor.redirectTarget = 'https://bad.example.com/;x'
    expect(prepareSubmission(editor, '/var/lib/zaobot/nginx').errors.redirect).toBeTruthy()
  })
})

/* ============================================================
 * XSS（React 自带转义；断言不产生元素）
 * ============================================================ */

const XSS = '<img src=x onerror=alert(1)>'

describe('XSS', () => {
  it('列表里的域名、别名、根目录与 listen 按文字显示', async () => {
    const data = clone(SITES)
    data.items[0].domain = XSS
    data.items[0].server_names = [XSS, 'www.x']
    data.items[0].root = XSS
    data.items[0].listen = [XSS]
    data.root = XSS
    const fake = setup({ 'GET /sites': () => data })
    fake.renderPage()
    await screen.findByText('fixture-off.test')
    expect(document.querySelector('img')).toBeNull()
    expect(document.body.textContent).toContain(XSS)
  })

  it('详情里的外部字符串按文字显示', async () => {
    const detail = clone(DETAIL)
    detail.domain = XSS
    detail.server_names = [XSS]
    detail.root = XSS
    detail.listen = [XSS]
    detail.config_path = XSS
    detail.access_log = XSS
    detail.error_log = XSS
    const fake = setup({ 'GET /sites/fixture-live.test': () => detail })
    fake.renderPage('/sites/fixture-live.test')
    await screen.findByRole('heading', { name: '站点信息' })
    await waitFor(() => expect(document.querySelectorAll('dt')).toHaveLength(11))
    expect(document.querySelector('img')).toBeNull()
    expect(document.body.textContent).toContain(XSS)
  })

  it('导入列表与预览里的外部字符串按文字显示', async () => {
    const data = clone(IMPORTABLE)
    data.host_root = XSS
    data.items[0].domain = XSS
    data.items[0].server_names = [XSS]
    data.items[0].generator = { kind: 'x', label: XSS, conflicts: true }
    const preview = clone(PREVIEW)
    preview.domain = XSS
    preview.source = XSS
    preview.deps = [{ kind: 'include', value: XSS, note: XSS }]
    preview.warnings = [XSS]
    preview.next_steps = [XSS]
    const fake = setup({
      'GET /sites/importable': () => data,
      'GET /sites/import/preview': () => preview,
    })
    fake.renderPage()
    const { user, dialog } = await openImportDialog()
    const row = within(dialog).getAllByRole('button').find((button) => button.textContent?.includes(XSS))
    expect(row).toBeTruthy()
    await user.click(row!)
    await within(dialog).findByText('这些不会复制，导入后仍指向宿主原地。')
    expect(document.querySelector('img')).toBeNull()
    expect(document.body.textContent).toContain(XSS)
  })
})

/* ============================================================
 * F-20 新建 PHP 站点时建库
 * ============================================================ */

const PG_CONNECTION = {
  id: 'd_pg',
  engine: 'postgres',
  name: '生产 PG',
  host: '127.0.0.1',
  port: 5432,
  username: 'postgres',
  has_password: true,
  created_at: 1,
}

describe('F-20 新建站点建库', () => {
  async function openPhpCreate(overrides: Record<string, Handler> = {}) {
    const fake = setup(overrides)
    fake.renderPage()
    await screen.findByText('fixture-live.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /新建站点/ }))
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByLabelText('PHP 版本')).toHaveValue('8.3'))
    return { fake, user, dialog }
  }

  async function chooseMysql(user: ReturnType<typeof userEvent.setup>, dialog: HTMLElement) {
    await within(dialog).findByRole('option', { name: '本机 MySQL' })
    await user.selectOptions(within(dialog).getByLabelText('数据库'), 'local|mysql')
  }

  it('默认库名派生：小写、非法字符转 _、压缩/去首尾 _、截断 32', () => {
    expect(dbNameFromDomain('New.Test')).toBe('new_test')
    expect(dbNameFromDomain('my-site.example.com')).toBe('my_site_example_com')
    expect(dbNameFromDomain('__A--b..c__')).toBe('a_b_c')
    expect(dbNameFromDomain('中文.example')).toBe('example')
    expect(dbNameFromDomain('  New.Test  ')).toBe('new_test')
    expect(dbNameFromDomain('a'.repeat(40))).toBe('a'.repeat(32))
    expect(dbNameFromDomain('')).toBe('')
    expect(dbNameFromDomain(null)).toBe('')
  })

  it('解析选择键：engine 只认 mysql/postgres，connection 不能为空', () => {
    expect(parseDatabaseChoice('local|mysql')).toEqual({ connection: 'local', engine: 'mysql' })
    expect(parseDatabaseChoice('d_pg|postgres')).toEqual({ connection: 'd_pg', engine: 'postgres' })
    expect(parseDatabaseChoice('d_x|MYSQL')).toEqual({ connection: 'd_x', engine: 'mysql' })
    expect(parseDatabaseChoice('local|sqlite')).toBeNull()
    expect(parseDatabaseChoice('|mysql')).toBeNull()
    expect(parseDatabaseChoice('local')).toBeNull()
    expect(parseDatabaseChoice(null)).toBeNull()
  })

  it('库名校验按引擎：MySQL 允许大写，PostgreSQL 只小写；非法字符被拦', () => {
    expect(dbNameError('mysql', 'MyDB')).toBeNull()
    expect(dbNameError('postgres', 'MyDB')).toContain('只能用小写')
    expect(dbNameError('mysql', 'bad-name')).toContain('MySQL')
    expect(dbNameError('postgres', '')).not.toBeNull()
  })

  it('提交模型：编辑与「不创建」都不产生 db_create 请求；非法名带原因', () => {
    const create = editorForCreate('php')
    expect(create.database).toBe('none')
    expect(create.databaseName).toBe('')
    expect(databaseSubmission(create)).toEqual({ error: null, request: null })

    const edit = editorForEdit(SITES.items[0])
    expect(edit.database).toBe('none')
    expect(edit.databaseName).toBe('')
    edit.database = 'local|mysql'
    edit.databaseName = 'somedb'
    expect(databaseSubmission(edit).request).toBeNull()

    const chosen = editorForCreate('php')
    chosen.database = 'd_pg|postgres'
    chosen.databaseName = 'BadName'
    const invalid = databaseSubmission(chosen)
    expect(invalid.request).toBeNull()
    expect(invalid.error).toContain('只能用小写')
    chosen.databaseName = 'good_name'
    expect(databaseSubmission(chosen).request).toEqual({
      connection: 'd_pg',
      engine: 'postgres',
      database: 'good_name',
    })
  })

  it('没有可用实例/连接：只有「不创建」，并指向数据库页', async () => {
    const { dialog } = await openPhpCreate({
      'GET /db/instances': () => ({ items: [] }),
      'GET /db/connections': () => ({ items: [] }),
    })
    const database = within(dialog).getByLabelText('数据库') as HTMLSelectElement
    await screen.findByText('未发现数据库实例或连接；可先到数据库页配置。')
    expect([...database.options].map((item) => item.textContent)).toEqual(['不创建'])
  })

  it('数据库选项读取失败（401）：只留「不创建」并说明；站点仍可单独创建', async () => {
    const { fake, user, dialog } = await openPhpCreate({
      'GET /db/instances': () => {
        throw new ApiError({ kind: 'http', status: 401, message: '登录已过期' })
      },
      'GET /db/connections': () => {
        throw new ApiError({ kind: 'http', status: 401, message: '登录已过期' })
      },
    })
    const database = within(dialog).getByLabelText('数据库') as HTMLSelectElement
    expect(await within(dialog).findByText(/数据库实例读取失败/)).toBeInTheDocument()
    expect([...database.options].map((item) => item.textContent)).toEqual(['不创建'])
    await user.type(within(dialog).getByLabelText(/^域名/), 'nodb.test')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    expect(runPosts(fake.calls, 'db_create')).toHaveLength(0)
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('站点已创建'))
  })

  it('选本机 MySQL：库名默认由域名派生，db_create 带 charset=utf8mb4', async () => {
    const { fake, user, dialog } = await openPhpCreate()
    await user.type(within(dialog).getByLabelText(/^域名/), 'New.Test')
    await chooseMysql(user, dialog)
    expect(within(dialog).getByLabelText(/^数据库名/)).toHaveValue('new_test')
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    await waitFor(() => expect(runPosts(fake.calls, 'db_create')).toHaveLength(1))
    const body = runPosts(fake.calls, 'db_create')[0]
    expect(body.dry_run).toBe(false)
    expect(body.params).toEqual({
      engine: 'mysql',
      connection: 'local',
      database: 'new_test',
      charset: 'utf8mb4',
    })
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('站点与数据库 new_test 已创建'))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1))
    expect(screen.queryByRole('heading', { name: '新建站点' })).toBeNull()
  })

  it('PostgreSQL：大写库名被拦下且不发请求；小写后 db_create 不带 charset', async () => {
    const { fake, user, dialog } = await openPhpCreate({
      'GET /db/connections': () => ({ items: [PG_CONNECTION] }),
    })
    await user.type(within(dialog).getByLabelText(/^域名/), 'new.test')
    await within(dialog).findByRole('option', { name: '生产 PG' })
    await user.selectOptions(within(dialog).getByLabelText('数据库'), 'd_pg|postgres')
    const name = within(dialog).getByLabelText(/^数据库名/)
    expect(name).toHaveValue('new_test')

    await user.clear(name)
    await user.type(name, 'NewDB')
    expect(await within(dialog).findByText(/只能用小写字母/)).toBeInTheDocument()
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(runPosts(fake.calls, 'site_create')).toHaveLength(0)

    await user.clear(name)
    await user.type(name, 'newdb')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    await waitFor(() => expect(runPosts(fake.calls, 'db_create')).toHaveLength(1))
    expect(runPosts(fake.calls, 'db_create')[0].params).toEqual({
      engine: 'postgres',
      connection: 'd_pg',
      database: 'newdb',
    })
  })

  it('站点失败：不调用 db_create，编辑器保留', async () => {
    const { fake, user, dialog } = await openPhpCreate({
      'POST /playbooks/site_create/run': () => ({
        run: okRun('site_create', 'failed', FAILED_REPORT),
      }),
    })
    await user.type(within(dialog).getByLabelText(/^域名/), 'fail.test')
    await chooseMysql(user, dialog)
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(within(dialog).getByRole('alert')).toBeInTheDocument())
    expect(within(dialog).getByRole('alert').textContent).toMatch(/^预演没有通过，未改动系统。/)
    expect(runPosts(fake.calls, 'db_create')).toHaveLength(0)
    expect(screen.getByRole('heading', { name: '新建站点' })).toBeInTheDocument()
  })

  it('DB 失败：提示站点已创建、打开该次报告、刷新列表、不回滚站点', async () => {
    const dbReport = [{ id: 'db', name: '创建数据库', status: 'failed', error: '权限不足：CREATE denied' }]
    const { fake, user, dialog } = await openPhpCreate({
      'POST /playbooks/db_create/run': () => ({ run: okRun('db_create', 'failed', dbReport) }),
    })
    await user.type(within(dialog).getByLabelText(/^域名/), 'new.test')
    await chooseMysql(user, dialog)
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runPosts(fake.calls, 'db_create')).toHaveLength(1))
    await waitFor(() =>
      expect(env.toast.error).toHaveBeenCalledWith('站点已创建，但数据库创建失败；可到数据库页重试'),
    )
    expect(env.toast.success).not.toHaveBeenCalledWith('站点已创建')
    expect(env.toast.success).not.toHaveBeenCalledWith('站点与数据库 new_test 已创建')
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    expect(await screen.findByText(/权限不足/)).toBeInTheDocument()
    await waitFor(() => expect(screen.queryByRole('heading', { name: '新建站点' })).toBeNull())
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1))
    expect(runPosts(fake.calls, 'site_delete')).toHaveLength(0)
    expect(runPosts(fake.calls, 'site_disable')).toHaveLength(0)
  })

  it('db_create 请求抛出（401）：同样提示站点已创建，不谎称整体失败', async () => {
    const { fake, user, dialog } = await openPhpCreate({
      'POST /playbooks/db_create/run': () => {
        throw new ApiError({ kind: 'http', status: 401, message: '登录已过期' })
      },
    })
    await user.type(within(dialog).getByLabelText(/^域名/), 'new.test')
    await chooseMysql(user, dialog)
    fake.calls.length = 0
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(runPosts(fake.calls, 'site_create')).toHaveLength(2))
    await waitFor(() =>
      expect(env.toast.error).toHaveBeenCalledWith('站点已创建，但数据库创建失败；可到数据库页重试'),
    )
    expect(env.toast.success).not.toHaveBeenCalled()
    await waitFor(() => expect(screen.queryByRole('heading', { name: '新建站点' })).toBeNull())
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1))
    expect(runPosts(fake.calls, 'site_delete')).toHaveLength(0)
  })

  it('db_create 参数不含口令；请求体与报告不写 console', async () => {
    const captured: unknown[][] = []
    const spies = (['log', 'info', 'warn'] as const).map((level) =>
      vi.spyOn(console, level).mockImplementation((...args: unknown[]) => {
        captured.push(args)
      }),
    )
    try {
      const { fake, user, dialog } = await openPhpCreate()
      await user.type(within(dialog).getByLabelText(/^域名/), 'new.test')
      await chooseMysql(user, dialog)
      await user.click(within(dialog).getByRole('button', { name: '保存' }))
      await waitFor(() => expect(runPosts(fake.calls, 'db_create')).toHaveLength(1))

      const body = runPosts(fake.calls, 'db_create')[0]
      expect(Object.keys(body.params || {}).sort()).toEqual(['charset', 'connection', 'database', 'engine'])
      expect(JSON.stringify(body)).not.toMatch(/password|passwd|pass/i)
      expect(
        captured.some((args) =>
          args.some((arg) => typeof arg === 'string' && /new_test|password|db_create/i.test(arg)),
        ),
      ).toBe(false)
    } finally {
      for (const spy of spies) spy.mockRestore()
    }
  })

  it('编辑模式不显示数据库字段', async () => {
    const fake = setup()
    fake.renderPage('/sites')
    const row = await rowFor('fixture-live.test')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByLabelText(/站点根目录/)).toBeInTheDocument())
    expect(within(dialog).queryByLabelText('数据库')).toBeNull()
    expect(within(dialog).queryByLabelText(/^数据库名/)).toBeNull()
  })
})