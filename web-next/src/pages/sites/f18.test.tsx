/* F-18：站点详情五页签 + 证书库 + 日志 / 备份 / 片段。
 *
 * 接口全部用项目既有的假 api 写法（不引 msw）：按 method + 正则匹配路由，
 * 记录每次调用；runs 用真实的 createRuns 包在假 api 上，所以 dryThenRun 的
 * 两次请求、参数与错峰都在测试里可见。 */

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation, useNavigate } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns } from '@/lib/runs'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { SitesPage } from './index'
import { clearContextSelection } from '@/lib/context'
import {
  buildSiteSpec,
  editorForCreate,
  editorForEdit,
  httpsFilesOf,
  setSiteHttps,
  type Site,
  type SiteSpecMeta,
} from '@/lib/sites'
import {
  backupTimeText,
  formatBytes,
  normalizeSiteTab,
  snippetNameError,
} from '@/lib/site-ext'
import {
  certSourceLabel,
  daysTone,
  expiryText,
  findCertByPaths,
  notAfterText,
  type Cert,
} from '@/lib/certs'

/* ---------------- 夹具 ---------------- */

const DOMAIN = 'fixture-live.test'

const SITE: Site = {
  domain: DOMAIN,
  server_names: [DOMAIN],
  root: '/srv/www/fixture-live.test',
  listen: ['80', '[::]:80'],
  enabled: true,
  config_path: '/srv/zaobot/nginx/sites-available/' + DOMAIN + '.conf',
  bytes: 512,
  modified_at: 1795093004,
  access_log: '/srv/zaobot/nginx/logs/' + DOMAIN + '.access.log',
  error_log: '/srv/zaobot/nginx/logs/' + DOMAIN + '.error.log',
  created_by_zaobot: true,
  kind: 'php',
  origin: 'zaobot',
  php_version: '8.2',
  remark: '主站',
}

const SITE_ROOT = '/srv/zaobot/nginx'

const BASE_SPEC: SiteSpecMeta = {
  v: 1,
  kind: 'php',
  domain: DOMAIN,
  root: SITE.root as string,
  listen: '80',
  php: { version: '8.2' },
  snippets: ['common'],
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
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

const CERTS: Cert[] = [
  {
    id: 'c_upload',
    name: '主证书',
    domain: 'a.test',
    source: 'upload',
    not_after: '2027-03-01',
    days_left: 120,
    fingerprint: 'AA:BB:CC:DD:EE:FF:00:11:22:33',
    usable: true,
    in_use_by: ['a.test', 'b.test', 'c.test'],
    cert_path: '/data/certs/c_upload/fullchain.pem',
    key_path: '/data/certs/c_upload/privkey.pem',
  },
  {
    id: 'c_path',
    name: '宿主旧证书',
    domain: 'old.test',
    source: 'path',
    not_after: '2026-12-02',
    days_left: 10,
    fingerprint: '11:22:33:44:55:66:77:88:99:00',
    usable: false,
    in_use_by: [],
    cert_path: '/etc/ssl/old/fullchain.pem',
    key_path: '/etc/ssl/old/privkey.pem',
  },
  {
    id: 'c_acme',
    name: 'ACME 证书',
    domain: 'acme.test',
    source: 'acme',
    not_after: '2026-11-27',
    days_left: 5,
    fingerprint: '99:88:77:66:55:44:33:22:11:00',
    usable: true,
    in_use_by: ['acme.test'],
    cert_path: '/etc/letsencrypt/live/acme.test/fullchain.pem',
    key_path: '/etc/letsencrypt/live/acme.test/privkey.pem',
  },
]

const SNIPPETS = [
  { name: 'common', bytes: 128, modified_at: 1795093004, used_by: [DOMAIN] },
  { name: 'security', bytes: 64, modified_at: 1795093004, used_by: [] },
]

const BACKUPS = [
  { file: DOMAIN + '-2026-11-20.tar.gz', bytes: 2097152, created_at: '2026-11-20 10:00:00' },
  { file: DOMAIN + '-2026-11-19.tar.gz', bytes: 2048, created_at: '2026-11-19 09:30:00' },
]

/* 每个用例可改的运行时夹具。 */
let spec: SiteSpecMeta
let certs: Cert[]
let snippets: typeof SNIPPETS
let backups: typeof BACKUPS
let logs: { text: string; size: number; rotated_size: number }

function resetFixtures() {
  spec = clone(BASE_SPEC)
  certs = clone(CERTS)
  snippets = clone(SNIPPETS)
  backups = clone(BACKUPS)
  logs = { text: '10.0.0.1 - - "GET / HTTP/1.1" 200 12\n10.0.0.2 - - "GET /x HTTP/1.1" 404 0', size: 1258291, rotated_size: 0 }
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST' | 'PUT' | 'DELETE'
  path: string
  body?: unknown
  query?: Record<string, unknown>
  options?: { timeoutMs?: number }
}

interface RouteDef {
  method: Call['method']
  pattern: RegExp
  handler: (call: Call) => unknown
}

function okRun(id: string, status = 'ok', report: unknown[] = []) {
  return { id: 'run_' + id, playbook_id: id, playbook_name: id, status, dry_run: status === 'dry_run', report }
}

function makeApi(routes: RouteDef[]) {
  const calls: Call[] = []
  function invoke(call: Call) {
    const route = routes.find((item) => item.method === call.method && item.pattern.test(call.path))
    if (!route) {
      return Promise.reject(new ApiError({
        kind: 'http', status: 404, message: '没有处理 ' + call.method + ' ' + call.path,
      }))
    }
    try {
      return Promise.resolve(route.handler(call))
    } catch (error) {
      return Promise.reject(error)
    }
  }
  function request(method: Call['method']) {
    return (path: string, bodyOrOptions?: unknown, maybeOptions?: unknown) => {
      const isBody = method !== 'GET'
      const options = (isBody ? maybeOptions : bodyOrOptions) as Call['options'] | undefined
      const call: Call = {
        method,
        path,
        body: isBody ? bodyOrOptions : undefined,
        query: (options as { query?: Record<string, unknown> } | undefined)?.query,
        options,
      }
      calls.push(call)
      return invoke(call)
    }
  }
  const api = {
    get: request('GET'),
    post: request('POST'),
    put: request('PUT'),
    del: request('DELETE'),
    head: (path: string) => request('GET')(path),
    raw: () => Promise.reject(new Error('not used')),
    stream: () => Promise.reject(new Error('not used')),
  }
  return { api: api as unknown as Api, calls }
}

function baseRoutes(): RouteDef[] {
  return [
    { method: 'GET', pattern: /^\/sites$/, handler: () => ({
      root: SITE_ROOT, has_root: true, adopted: true, count: 1, items: [clone(SITE)],
    }) },
    { method: 'GET', pattern: /^\/sites\/import\/preview$/, handler: () => ({
      source: SITE.config_path,
      exists: true,
      content: '# 由 ZaoBot 生成\n# zaobot-meta: ' + JSON.stringify(spec) + '\nserver {}\n',
      deps: [],
      generator: null,
    }) },
    { method: 'GET', pattern: /^\/sites\/php-versions$/, handler: () => ({
      versions: [{ version: '8.2', socket: '/run/php/php8.2-fpm.sock', fpm_running: true }],
      hint: null,
    }) },
    { method: 'GET', pattern: /^\/sites\/[^/]+$/, handler: () => clone(SITE) },
    { method: 'GET', pattern: /^\/containers$/, handler: () => ({ items: [] }) },
    { method: 'GET', pattern: /^\/certs$/, handler: () => ({ items: clone(certs) }) },
    { method: 'GET', pattern: /^\/snippets$/, handler: () => ({ items: clone(snippets) }) },
    { method: 'GET', pattern: /^\/snippets\/[^/]+$/, handler: (call) => {
      const name = decodeURIComponent(call.path.split('/').pop() || '')
      return { name, content: '# ' + name + ' content\nadd_header X-Test 1;' }
    } },
    { method: 'GET', pattern: /^\/sites\/[^/]+\/logs$/, handler: () => clone(logs) },
    { method: 'GET', pattern: /^\/sites\/[^/]+\/backups$/, handler: () => ({ items: clone(backups) }) },
    { method: 'POST', pattern: /^\/playbooks\/site_apply\/run$/, handler: (call) => {
      const run = call.body as { dry_run?: boolean }
      return { run: run && run.dry_run ? okRun('site_apply', 'dry_run') : okRun('site_apply') }
    } },
    { method: 'POST', pattern: /^\/playbooks\/site_create\/run$/, handler: () => ({ run: okRun('site_create') }) },
    { method: 'POST', pattern: /^\/playbooks\/site_enable\/run$/, handler: () => ({ run: okRun('site_enable') }) },
    { method: 'POST', pattern: /^\/playbooks\/site_disable\/run$/, handler: () => ({ run: okRun('site_disable') }) },
    { method: 'POST', pattern: /^\/playbooks\/site_delete\/run$/, handler: () => ({ run: okRun('site_delete') }) },
    { method: 'POST', pattern: /^\/sites\/[^/]+\/logs\/clear$/, handler: () => ({ ok: true }) },
    { method: 'POST', pattern: /^\/sites\/[^/]+\/backups$/, handler: () => ({ run: okRun('site_backup') }) },
    { method: 'POST', pattern: /^\/sites\/[^/]+\/backups\/[^/]+\/verify$/, handler: () => ({
      ok: true,
      file: DOMAIN + '-2026-11-20.tar.gz',
      bytes: 2097152,
      entries: 3,
      note: 'tar 归档可读',
    }) },
    { method: 'POST', pattern: /^\/sites\/[^/]+\/restore$/, handler: () => ({ run: okRun('site_restore') }) },
    { method: 'DELETE', pattern: /^\/sites\/[^/]+\/backups\/[^/]+$/, handler: () => ({ ok: true }) },
    { method: 'PUT', pattern: /^\/snippets\/[^/]+$/, handler: () => ({ ok: true }) },
    { method: 'DELETE', pattern: /^\/snippets\/[^/]+$/, handler: () => ({ ok: true }) },
    { method: 'POST', pattern: /^\/certs\/[^/]+\/verify$/, handler: () => ({ item: clone(certs[0]) }) },
    { method: 'POST', pattern: /^\/certs\/[^/]+\/renew$/, handler: () => ({ run: okRun('cert_renew') }) },
    { method: 'DELETE', pattern: /^\/certs\/[^/]+$/, handler: () => ({ ok: true, in_use_by: [] }) },
  ]
}

function LocationProbe() {
  const location = useLocation()
  return <div data-testid="location">{location.pathname + location.search}</div>
}

function BackButton() {
  const navigate = useNavigate()
  return <button type="button" onClick={() => navigate(-1)}>测试后退</button>
}

function setup(overrides: RouteDef[] = []) {
  const fake = makeApi([...overrides, ...baseRoutes()])
  const reauth = { ask: vi.fn(async () => 'site-current-pw' as string | null) }
  env.services = {
    status: 'authed',
    api: fake.api,
    runs: createRuns({ api: fake.api }),
    reauth,
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 60000, staleTime: 0 } },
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
  function renderHistory(entries: string[], index: number) {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={entries} initialIndex={index}>
          <LocationProbe />
          <BackButton />
          <Routes>
            <Route path="/sites" element={<SitesPage />} />
            <Route path="/sites/:domain" element={<SitesPage />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage, renderHistory, client, reauth }
}

function callsTo(calls: Call[], method: Call['method'], pattern: RegExp) {
  return calls.filter((call) => call.method === method && pattern.test(call.path))
}

function applyPosts(calls: Call[]) {
  return callsTo(calls, 'POST', /^\/playbooks\/site_apply\/run$/).map((call) => call.body as {
    dry_run?: boolean
    params?: Record<string, string>
  })
}

async function rowFor(text: string): Promise<HTMLElement> {
  const cell = await screen.findByText(text)
  const row = cell.closest('tr')
  if (!row) throw new Error('找不到行：' + text)
  return row as HTMLElement
}

function locationText() {
  return screen.getByTestId('location').textContent || ''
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
  resetFixtures()
  env.toast.success.mockClear()
  env.toast.error.mockClear()
  clearContextSelection()
})

afterEach(() => {
  clearContextSelection()
})

/* ============================================================
 * 纯函数（规格 / 展示）
 * ============================================================ */

describe('规格与纯函数', () => {
  it('normalizeSiteTab：五个合法值，其余回 overview', () => {
    for (const id of ['overview', 'https', 'logs', 'backup', 'snippets']) {
      expect(normalizeSiteTab(id)).toBe(id)
    }
    expect(normalizeSiteTab('nope')).toBe('overview')
    expect(normalizeSiteTab(null)).toBe('overview')
    expect(normalizeSiteTab('HTTPS')).toBe('https')
  })

  it('setSiteHttps：对象写入、null 删除、其他键原样保留', () => {
    const base = clone(BASE_SPEC)
    const withHttps = setSiteHttps(base, { files: { cert: '/a', key: '/b', hsts: true } })
    expect(withHttps.https).toEqual({ files: { cert: '/a', key: '/b', hsts: true } })
    expect(withHttps.snippets).toEqual(['common'])
    const cleared = setSiteHttps(withHttps, null)
    expect('https' in cleared).toBe(false)
    expect(cleared.snippets).toEqual(['common'])
    expect(base.https).toBeUndefined()
  })

  it('httpsFilesOf：只认 {files:{cert,key}}，旧占位返回 null', () => {
    expect(httpsFilesOf({ https: { enabled: false } })).toBeNull()
    expect(httpsFilesOf({ https: { files: { cert: '/a', key: '/b', hsts: 1 } } })).toEqual({
      cert: '/a', key: '/b', hsts: true,
    })
    expect(httpsFilesOf({})).toBeNull()
  })

  it('buildSiteSpec：保留 base 的 https，snippets 由表单覆盖', () => {
    const editor = editorForEdit(SITE)
    editor.baseSpec = {
      ...clone(BASE_SPEC),
      https: { files: { cert: '/c', key: '/k', hsts: true } },
      snippets: ['common'],
    }
    editor.snippets = ['common', 'security']
    const next = buildSiteSpec(editor, { root: SITE.root as string, listen: '80', upstream: '', sendHost: '' })
    expect(next.https).toEqual({ files: { cert: '/c', key: '/k', hsts: true } })
    expect(next.snippets).toEqual(['common', 'security'])
    editor.snippets = []
    const cleared = buildSiteSpec(editor, { root: SITE.root as string, listen: '80', upstream: '', sendHost: '' })
    expect('snippets' in cleared).toBe(false)
    expect(cleared.https).toBeDefined()
    expect(editorForCreate('php').snippets).toEqual([])
  })

  it('证书来源与到期色阶只按接口值判断', () => {
    expect(certSourceLabel('upload')).toBe('上传')
    expect(certSourceLabel('path')).toBe('宿主路径')
    expect(certSourceLabel('acme')).toBe('面板签发')
    expect(daysTone(120)).toBeNull()
    expect(daysTone(29)).toBe('warn')
    expect(daysTone(0)).toBe('warn')
    expect(daysTone(-1)).toBe('danger')
    expect(expiryText({ not_after: '2027-03-01', days_left: 120 })).toBe('2027-03-01（剩余 120 天）')
    expect(expiryText({ not_after: '2026-01-01', days_left: -3 })).toBe('2026-01-01（已过期 3 天）')
    expect(notAfterText(1795093004)).toMatch(/^\d{4}-\d{2}-\d{2}$/)
  })

  it('findCertByPaths：优先双路径匹配，退到证书路径', () => {
    expect(findCertByPaths(CERTS, '/data/certs/c_upload/fullchain.pem', '/x')?.id).toBe('c_upload')
    expect(findCertByPaths(CERTS, '/data/certs/c_upload/fullchain.pem', undefined)?.id).toBe('c_upload')
    expect(findCertByPaths(CERTS, '/nope', undefined)).toBeNull()
  })

  it('字节与时间展示、片段名校验', () => {
    expect(formatBytes(512)).toBe('512 B')
    expect(formatBytes(819200)).toBe('800 KB')
    expect(formatBytes(1310720)).toBe('1.3 MB')
    expect(backupTimeText('2026-11-20 10:00:00')).toBe('2026-11-20 10:00:00')
    expect(backupTimeText(1795093004)).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    expect(snippetNameError('proxy-headers')).toBeNull()
    expect(snippetNameError('Bad Name')).toContain('只能用小写字母')
    expect(snippetNameError('')).toBe('名称不能为空')
  })
})

/* ============================================================
 * 页签与 URL
 * ============================================================ */

describe('页签与 URL 即状态', () => {
  it('缺省 overview：站点信息与外部依赖可见', async () => {
    const fake = setup()
    fake.renderPage('/sites/' + DOMAIN)
    expect(await screen.findByRole('heading', { name: '站点信息' })).toBeInTheDocument()
    expect(await screen.findByText('外部依赖')).toBeInTheDocument()
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent)).toEqual([
      '概览', 'HTTPS', '日志', '备份', '片段',
    ])
    expect(locationText()).toBe('/sites/' + DOMAIN)
  })

  it('深链 ?tab=logs 直接加载日志页签', async () => {
    const fake = setup()
    fake.renderPage('/sites/' + DOMAIN + '?tab=logs')
    expect(await screen.findByLabelText('访问日志')).toBeInTheDocument()
    expect(locationText()).toBe('/sites/' + DOMAIN + '?tab=logs')
    expect(callsTo(fake.calls, 'GET', /\/logs$/)).toHaveLength(1)
  })

  it('非法 tab 回退 overview 并 toast 一次、地址被替换', async () => {
    const fake = setup()
    fake.renderPage('/sites/' + DOMAIN + '?tab=nope')
    expect(await screen.findByRole('heading', { name: '站点信息' })).toBeInTheDocument()
    await waitFor(() => expect(env.toast.error).toHaveBeenCalledTimes(1))
    expect(String(env.toast.error.mock.calls[0][0])).toContain('未知的页签')
    expect(locationText()).toBe('/sites/' + DOMAIN + '?tab=overview')
  })

  it('切页签用 replace：后退回到进入详情前的地址', async () => {
    const fake = setup()
    fake.renderHistory(['/sites?type=php', '/sites/' + DOMAIN], 1)
    await screen.findByRole('heading', { name: '站点信息' })
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: '日志' }))
    await screen.findByLabelText('访问日志')
    expect(locationText()).toBe('/sites/' + DOMAIN + '?tab=logs')
    await user.click(screen.getByRole('button', { name: '测试后退' }))
    await waitFor(() => expect(locationText()).toBe('/sites?type=php'))
  })

  it('375 页签条：横向滚动容器 + 不换行不拆字', async () => {
    const fake = setup()
    fake.renderPage('/sites/' + DOMAIN)
    await screen.findByRole('heading', { name: '站点信息' })
    const list = document.querySelector('[role="tablist"]') as HTMLElement
    expect(list.className).toContain('overflow-x-auto')
    expect(list.className).toContain('justify-start')
    for (const tab of screen.getAllByRole('tab')) {
      expect(tab.className).toContain('shrink-0')
      expect(tab.className).toContain('whitespace-nowrap')
    }
  })

  it('懒加载：overview 不发 HTTPS / 日志 / 备份 / 片段请求', async () => {
    const fake = setup()
    fake.renderPage('/sites/' + DOMAIN)
    await screen.findByRole('heading', { name: '站点信息' })
    expect(callsTo(fake.calls, 'GET', /^\/certs$/)).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', /\/logs$/)).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', /\/backups$/)).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', /^\/snippets$/)).toHaveLength(0)
  })

  it('只有激活页签发请求；切回已加载页签立即用缓存渲染', async () => {
    const fake = setup()
    fake.renderPage('/sites/' + DOMAIN + '?tab=logs')
    await screen.findByLabelText('访问日志')
    expect(callsTo(fake.calls, 'GET', /^\/certs$/)).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', /\/backups$/)).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', /^\/sites\/import\/preview$/)).toHaveLength(0)
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: 'HTTPS' }))
    expect(await screen.findByText('无 HTTPS')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', /^\/sites\/import\/preview$/)).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', /\/backups$/)).toHaveLength(0)
    await user.click(screen.getByRole('tab', { name: '日志' }))
    /* 缓存命中：不需要等待新响应就能看到上次的文本。 */
    expect(screen.getByLabelText('访问日志').textContent).toContain('GET / HTTP/1.1')
  })
})

/* ============================================================
 * 证书库
 * ============================================================ */

describe('证书库视图', () => {
  it('/sites?view=certs 直接打开证书库；返回网站', async () => {
    const fake = setup()
    fake.renderPage('/sites?view=certs')
    expect(await screen.findByRole('heading', { name: '证书库' })).toBeInTheDocument()
    expect(screen.getByText(/到期前 30 天自动续期并重载 Nginx/)).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '返回网站' }))
    await waitFor(() => expect(locationText()).toBe('/sites'))
    expect(await screen.findByRole('heading', { name: '网站' })).toBeInTheDocument()
  })

  it('列表页右上「证书库」进入页内视图', async () => {
    const fake = setup()
    fake.renderPage('/sites')
    await screen.findByText(DOMAIN)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '证书库' }))
    expect(await screen.findByRole('heading', { name: '证书库' })).toBeInTheDocument()
    expect(locationText()).toBe('/sites?view=certs')
  })

  it('列表字段与三种来源 Tag', async () => {
    const fake = setup()
    fake.renderPage('/sites?view=certs')
    await screen.findByText('主证书')
    const heads = [...document.querySelectorAll('thead th')].map((th) => th.textContent?.trim())
    expect(heads).toEqual(['名称', '域名', '来源', '到期', '指纹', '被站点使用', '操作'])
    expect(screen.getByText('上传')).toBeInTheDocument()
    expect(screen.getByText('宿主路径')).toBeInTheDocument()
    expect(screen.getByText('面板签发')).toBeInTheDocument()
    const row = await rowFor('主证书')
    expect(row.textContent).toContain('a.test')
    expect(row.textContent).toContain('2027-03-01（剩余 120 天）')
    expect(row.querySelector('[title="AA:BB:CC:DD:EE:FF:00:11:22:33"]')).not.toBeNull()
  })

  it('到期色阶：<30 天 warn，<0 danger；usable=false 标文件不存在', async () => {
    certs[1].days_left = -2
    const fake = setup()
    fake.renderPage('/sites?view=certs')
    const warn = await rowFor('宿主旧证书')
    await waitFor(() => expect(warn.textContent).toContain('已过期 2 天'))
    const expiry = [...warn.querySelectorAll('td')].find((td) => td.textContent?.includes('已过期')) as HTMLElement
    expect(expiry.querySelector('.text-danger')).not.toBeNull()
    expect(warn.textContent).toContain('文件不存在')
    expect(within(warn).getByRole('button', { name: '删除' })).toBeEnabled()
  })

  it('被站点使用：最多 2 个 chip + N，title 给全量', async () => {
    const fake = setup()
    fake.renderPage('/sites?view=certs')
    const row = await rowFor('主证书')
    expect(row.textContent).toContain('a.test')
    expect(row.textContent).toContain('b.test')
    expect(row.textContent).toContain('+1')
    expect(row.textContent).not.toContain('c.test')
    const holder = row.querySelector('[title="a.test、b.test、c.test"]')
    expect(holder).not.toBeNull()
    expect((await rowFor('宿主旧证书')).textContent).toContain('—')
  })

  it('上传：两个等宽 textarea、私钥 autocomplete=off、成功后关闭并刷新', async () => {
    const fake = setup([
      { method: 'POST', pattern: /^\/certs\/upload$/, handler: (call) => {
        const body = call.body as { name: string }
        certs = [...certs, {
          ...clone(CERTS[0]), id: 'c_new', name: body.name,
          cert_path: '/data/certs/c_new/fullchain.pem', key_path: '/data/certs/c_new/privkey.pem',
        }]
        return { item: certs[certs.length - 1] }
      } },
    ])
    fake.renderPage('/sites?view=certs')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '上传证书' }))
    const dialog = await screen.findByRole('dialog')
    const certArea = within(dialog).getByLabelText('证书 PEM（含链）') as HTMLTextAreaElement
    const keyArea = within(dialog).getByLabelText('私钥 PEM') as HTMLTextAreaElement
    expect(certArea.tagName).toBe('TEXTAREA')
    expect(keyArea.tagName).toBe('TEXTAREA')
    expect(keyArea).toHaveAttribute('autocomplete', 'off')
    expect(certArea.className).toContain('font-mono')
    expect(keyArea.className).toContain('font-mono')
    await user.type(within(dialog).getByLabelText('名称'), '新证书')
    await user.type(certArea, 'CERT')
    await user.type(keyArea, 'KEY')
    const before = callsTo(fake.calls, 'GET', /^\/certs$/).length
    await user.click(within(dialog).getByRole('button', { name: '上传' }))
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('证书已保存'))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    const post = callsTo(fake.calls, 'POST', /^\/certs\/upload$/)[0]
    expect(post.body).toEqual({ name: '新证书', cert_pem: 'CERT', key_pem: 'KEY' })
    await waitFor(() => expect(callsTo(fake.calls, 'GET', /^\/certs$/).length).toBeGreaterThan(before))
    expect(await screen.findByText('新证书')).toBeInTheDocument()
  })

  it('上传 warnings 在框内黄色提示且不阻断保存；私钥提交后清空', async () => {
    const fake = setup([
      { method: 'POST', pattern: /^\/certs\/upload$/, handler: () => ({
        item: clone(CERTS[0]), warnings: ['证书链无法验证：self signed certificate'],
      }) },
    ])
    fake.renderPage('/sites?view=certs')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '上传证书' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('名称'), '自签')
    await user.type(within(dialog).getByLabelText('证书 PEM（含链）'), 'CERT')
    await user.type(within(dialog).getByLabelText('私钥 PEM'), 'SECRETKEY')
    await user.click(within(dialog).getByRole('button', { name: '上传' }))
    expect(await within(dialog).findByText(/证书链无法验证/)).toBeInTheDocument()
    expect((within(dialog).getByLabelText('私钥 PEM') as HTMLTextAreaElement).value).toBe('')
    expect(within(dialog).getByRole('button', { name: '关闭' })).toBeInTheDocument()
    const warning = within(dialog).getByText(/证书链无法验证/).closest('div')
    expect(warning?.className).toContain('text-warn')
  })

  it('引用路径：前端只做绝对路径轻校验，存在性交给接口', async () => {
    const fake = setup([
      { method: 'POST', pattern: /^\/certs\/path$/, handler: () => ({ item: clone(CERTS[1]) }) },
    ])
    fake.renderPage('/sites?view=certs')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '引用路径' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('名称'), '宿主证书')
    await user.type(within(dialog).getByLabelText('证书路径'), 'relative/fullchain.pem')
    await user.type(within(dialog).getByLabelText('私钥路径'), '/etc/ssl/key.pem')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText(/都必须以 \/ 开头/)).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', /^\/certs\/path$/)).toHaveLength(0)
    fireEvent.change(within(dialog).getByLabelText('证书路径'), { target: { value: '/etc/ssl/fullchain.pem' } })
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', /^\/certs\/path$/)).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', /^\/certs\/path$/)[0].body).toEqual({
      name: '宿主证书', cert_path: '/etc/ssl/fullchain.pem', key_path: '/etc/ssl/key.pem',
    })
  })

  it('删除被引用的证书：确认框列出域名与「下次保存前不会自动改配置」', async () => {
    const fake = setup([
      { method: 'DELETE', pattern: /^\/certs\/c_upload$/, handler: () => {
        certs = certs.filter((cert) => cert.id !== 'c_upload')
        return { ok: true, in_use_by: ['a.test'] }
      } },
    ])
    fake.renderPage('/sites?view=certs')
    const row = await rowFor('主证书')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText('a.test')).toBeInTheDocument()
    expect(within(dialog).getByText('b.test')).toBeInTheDocument()
    expect(within(dialog).getByText('c.test')).toBeInTheDocument()
    expect(within(dialog).getByText(/站点会失去证书引用，下次保存前不会自动改配置/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(callsTo(fake.calls, 'DELETE', /^\/certs\/c_upload$/)).toHaveLength(1))
    await waitFor(() => expect(screen.queryByText('主证书')).toBeNull())
  })

  it('续期只对 acme 显示；确认后调接口并显示执行报告', async () => {
    const fake = setup()
    fake.renderPage('/sites?view=certs')
    const uploadRow = await rowFor('主证书')
    const pathRow = await rowFor('宿主旧证书')
    const acmeRow = await rowFor('ACME 证书')
    expect(within(uploadRow).queryByRole('button', { name: '续期' })).toBeNull()
    expect(within(pathRow).queryByRole('button', { name: '续期' })).toBeNull()
    const user = userEvent.setup()
    await user.click(within(acmeRow).getByRole('button', { name: '续期' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/证书文件路径不变/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '续期' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', /^\/certs\/c_acme\/renew$/)).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', /^\/certs\/c_acme\/renew$/)[0].body).toEqual({ password: 'site-current-pw' })
    expect(callsTo(fake.calls, 'POST', /^\/certs\/c_acme\/renew$/)[0].options).toEqual({ timeoutMs: 0 })
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
  })

  it('续期时取消再认证：不发 renew 请求', async () => {
    const fake = setup()
    fake.reauth.ask.mockResolvedValueOnce(null)
    fake.renderPage('/sites?view=certs')
    const acmeRow = await rowFor('ACME 证书')
    const user = userEvent.setup()
    await user.click(within(acmeRow).getByRole('button', { name: '续期' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '续期' }))
    await waitFor(() => expect(fake.reauth.ask).toHaveBeenCalledTimes(1))
    expect(callsTo(fake.calls, 'POST', /^\/certs\/c_acme\/renew$/)).toHaveLength(0)
  })

  it('校验按钮对所有证书可用：POST /verify，成功后刷新并 toast', async () => {
    const fake = setup()
    fake.renderPage('/sites?view=certs')
    const uploadRow = await rowFor('主证书')
    const pathRow = await rowFor('宿主旧证书')
    expect(within(uploadRow).getByRole('button', { name: '校验' })).toBeEnabled()
    expect(within(pathRow).getByRole('button', { name: '校验' })).toBeEnabled()
    const before = callsTo(fake.calls, 'GET', /^\/certs$/).length
    const user = userEvent.setup()
    await user.click(within(uploadRow).getByRole('button', { name: '校验' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', /^\/certs\/c_upload\/verify$/)).toHaveLength(1))
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('校验完成'))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', /^\/certs$/).length).toBeGreaterThan(before))
  })

  it('校验失败：显示 errorText，不弹成功 toast', async () => {
    const fake = setup([
      { method: 'POST', pattern: /^\/certs\/c_upload\/verify$/, handler: () => {
        throw new ApiError({ kind: 'http', status: 500, message: '证书文件无法读取' })
      } },
    ])
    fake.renderPage('/sites?view=certs')
    const row = await rowFor('主证书')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '校验' }))
    expect(await screen.findByText('校验失败：证书文件无法读取')).toBeInTheDocument()
    expect(env.toast.success).not.toHaveBeenCalledWith('校验完成')
  })

  it('usable=false 按 missing 显示缺失文件；无 missing 退回通用文案', async () => {
    function broken(id: string, name: string, missing?: string[]): Cert {
      return { ...clone(CERTS[0]), id, name, usable: false, missing }
    }
    certs = [
      broken('m_cert', '缺证书', ['cert']),
      broken('m_key', '缺私钥', ['key']),
      broken('m_both', '两份都缺', ['cert', 'key']),
      broken('m_legacy', '旧接口'),
    ]
    const fake = setup()
    fake.renderPage('/sites?view=certs')
    expect((await rowFor('缺证书')).textContent).toContain('证书文件不存在')
    expect((await rowFor('缺私钥')).textContent).toContain('私钥文件不存在')
    expect((await rowFor('两份都缺')).textContent).toContain('证书和私钥都不存在')
    expect((await rowFor('旧接口')).textContent).toContain('文件不存在')
    expect((await rowFor('旧接口')).textContent).not.toContain('证书文件不存在')
  })

  it('空态：说明可以上传或去站点 HTTPS 页签发', async () => {
    certs = []
    const fake = setup()
    fake.renderPage('/sites?view=certs')
    expect(await screen.findByText('还没有证书')).toBeInTheDocument()
    expect(screen.getByText(/也可以在站点的 HTTPS 页签里用面板签发/)).toBeInTheDocument()
    expect(document.querySelector('tbody tr')).toBeNull()
  })
})

/* ============================================================
 * HTTPS 页签
 * ============================================================ */

async function openHttps(fake: ReturnType<typeof setup>) {
  fake.renderPage('/sites/' + DOMAIN + '?tab=https')
  await screen.findByRole('heading', { name: '当前状态' })
}

async function selectCert(name: string) {
  const user = userEvent.setup()
  const select = screen.getByLabelText('从证书库选择') as HTMLSelectElement
  await waitFor(() => expect(select.options.length).toBeGreaterThan(1))
  const option = Array.from(select.options).find((item) => (item.textContent || '').includes(name))
  if (!option) throw new Error('没有证书选项：' + name)
  await user.selectOptions(select, option.value)
}

describe('HTTPS 页签', () => {
  it('无证书时显示「无 HTTPS」', async () => {
    const fake = setup()
    await openHttps(fake)
    expect(screen.getByText('无 HTTPS')).toBeInTheDocument()
    expect(screen.getByText(/站点目前只有 HTTP/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '保存' })).toBeDisabled()
  })

  it('有证书：名称、域名、到期与 warn 配色', async () => {
    spec = setSiteHttps(clone(BASE_SPEC), { files: {
      cert: CERT_CERT_PATH('c_acme'), key: CERT_KEY_PATH('c_acme'), hsts: false,
    } })
    const fake = setup()
    await openHttps(fake)
    expect(await screen.findByText(/HTTPS 已启用/)).toBeInTheDocument()
    expect(screen.getByText('ACME 证书')).toBeInTheDocument()
    expect(document.body.textContent).toContain('HTTPS 已启用：证书 ACME 证书（acme.test）')
    expect(screen.getAllByText(/2026-11-27（剩余 5 天）/).length).toBeGreaterThan(0)
    expect(document.querySelector('.text-warn')).not.toBeNull()
  })

  function CERT_CERT_PATH(id: string) {
    return (CERTS.find((cert) => cert.id === id) as Cert).cert_path as string
  }
  function CERT_KEY_PATH(id: string) {
    return (CERTS.find((cert) => cert.id === id) as Cert).key_path as string
  }

  it('选证书保存：spec.https.files 正确且 dryThenRun 两次', async () => {
    const fake = setup()
    await openHttps(fake)
    await selectCert('主证书')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(applyPosts(fake.calls)).toHaveLength(2))
    const [dry, run] = applyPosts(fake.calls)
    expect(dry.dry_run).toBe(true)
    expect(run.dry_run).toBe(false)
    expect(callsTo(fake.calls, 'POST', /^\/playbooks\/site_apply\/run$/).map((call) => call.options))
      .toEqual([{ timeoutMs: 300_000 }, { timeoutMs: 300_000 }])
    const sent = JSON.parse(String(run.params?.spec)) as SiteSpecMeta
    expect(sent.https).toEqual({ files: {
      cert: '/data/certs/c_upload/fullchain.pem',
      key: '/data/certs/c_upload/privkey.pem',
      hsts: false,
    } })
    expect(run.params?.domain).toBe(DOMAIN)
    expect(run.params?.site_root).toBe(SITE_ROOT)
    expect(run.params?.nginx_unit).toBe('nginx')
    expect(env.toast.success).toHaveBeenCalledWith('已保存 HTTPS 配置')
  })

  it('证书列表没带路径时先 verify，用返回路径写 spec（不拼路径）', async () => {
    certs[0].cert_path = undefined
    certs[0].key_path = undefined
    const fake = setup([
      { method: 'POST', pattern: /^\/certs\/c_upload\/verify$/, handler: () => ({
        item: { ...clone(CERTS[0]), cert_path: '/verified/fullchain.pem', key_path: '/verified/privkey.pem' },
      }) },
    ])
    await openHttps(fake)
    await selectCert('主证书')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', /\/verify$/)).toHaveLength(1))
    await waitFor(() => expect(applyPosts(fake.calls)).toHaveLength(2))
    const sent = JSON.parse(String(applyPosts(fake.calls)[1].params?.spec)) as SiteSpecMeta
    expect(httpsFilesOf(sent)).toEqual({
      cert: '/verified/fullchain.pem', key: '/verified/privkey.pem', hsts: false,
    })
  })

  it('HSTS 开关只改 https.files.hsts，证书不变', async () => {
    const fake = setup()
    await openHttps(fake)
    await selectCert('主证书')
    const user = userEvent.setup()
    await user.click(screen.getByRole('switch'))
    await user.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(applyPosts(fake.calls)).toHaveLength(2))
    const sent = JSON.parse(String(applyPosts(fake.calls)[1].params?.spec)) as SiteSpecMeta
    expect(httpsFilesOf(sent)).toEqual({
      cert: '/data/certs/c_upload/fullchain.pem',
      key: '/data/certs/c_upload/privkey.pem',
      hsts: true,
    })
  })

  it('清空证书：显示回纯 HTTP 提示，确认框写明重载 nginx，spec 删除 https', async () => {
    spec = setSiteHttps(clone(BASE_SPEC), { files: {
      cert: '/data/certs/c_upload/fullchain.pem',
      key: '/data/certs/c_upload/privkey.pem',
      hsts: false,
    } })
    const fake = setup()
    await openHttps(fake)
    const user = userEvent.setup()
    fireEvent.change(screen.getByLabelText('从证书库选择'), { target: { value: '' } })
    expect(await screen.findByText(/保存后站点回到纯 HTTP/)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '保存' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/重载 nginx/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '保存并重载' }))
    await waitFor(() => expect(applyPosts(fake.calls)).toHaveLength(2))
    const sent = JSON.parse(String(applyPosts(fake.calls)[1].params?.spec)) as SiteSpecMeta
    expect('https' in sent).toBe(false)
    expect(env.toast.success).toHaveBeenCalledWith('已保存：站点使用纯 HTTP')
  })

  it('上传证书成功后自动选中新证书', async () => {
    const fake = setup([
      { method: 'POST', pattern: /^\/certs\/upload$/, handler: () => {
        certs = [...certs, {
          ...clone(CERTS[0]), id: 'c_fresh', name: '新上传', cert_path: '/data/certs/c_fresh/fullchain.pem',
          key_path: '/data/certs/c_fresh/privkey.pem',
        }]
        return { item: certs[certs.length - 1] }
      } },
    ])
    await openHttps(fake)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '上传证书…' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('名称'), '新上传')
    await user.type(within(dialog).getByLabelText('证书 PEM（含链）'), 'CERT')
    await user.type(within(dialog).getByLabelText('私钥 PEM'), 'KEY')
    await user.click(within(dialog).getByRole('button', { name: '上传' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    await waitFor(() => {
      expect((screen.getByLabelText('从证书库选择') as HTMLSelectElement).value).toBe('c_fresh')
    })
  })

  it('ACME 对话框：域名固定、staging 文案、邮箱空提示', async () => {
    const fake = setup()
    await openHttps(fake)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '用面板签发…' }))
    const dialog = await screen.findByRole('dialog')
    expect((within(dialog).getByLabelText('域名') as HTMLInputElement).value).toBe(DOMAIN)
    expect(within(dialog).getByLabelText('测试签发（Staging）')).toBeInTheDocument()
    expect(within(dialog).getByText('会签一张浏览器不信任的证书，仅用于验证流程。')).toBeInTheDocument()
    expect(within(dialog).getByText('不填邮箱会收不到到期提醒。')).toBeInTheDocument()
    await user.type(within(dialog).getByLabelText('邮箱（可空）'), 'ops@example.com')
    expect(within(dialog).queryByText('不填邮箱会收不到到期提醒。')).toBeNull()
    expect(within(dialog).getByLabelText('域名')).toHaveAttribute('readOnly')
  })

  it('ACME 成功：签发后绑定证书再跑 site_apply 两次，才 toast 已启用 HTTPS', async () => {
    const fake = setup([
      { method: 'POST', pattern: /^\/certs\/acme$/, handler: (call) => {
        expect(call.body).toEqual({ domain: DOMAIN, email: 'ops@example.com', password: 'site-current-pw' })
        return { item: clone(CERTS[2]), run: okRun('cert_issue') }
      } },
    ])
    await openHttps(fake)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '用面板签发…' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('邮箱（可空）'), 'ops@example.com')
    await user.click(within(dialog).getByRole('button', { name: '签发' }))
    await waitFor(() => expect(applyPosts(fake.calls)).toHaveLength(2))
    const sent = JSON.parse(String(applyPosts(fake.calls)[1].params?.spec)) as SiteSpecMeta
    expect(httpsFilesOf(sent)).toEqual({
      cert: '/etc/letsencrypt/live/acme.test/fullchain.pem',
      key: '/etc/letsencrypt/live/acme.test/privkey.pem',
      hsts: false,
    })
    expect(callsTo(fake.calls, 'POST', /^\/certs\/acme$/)[0].options).toEqual({ timeoutMs: 0 })
    expect(callsTo(fake.calls, 'POST', /^\/playbooks\/site_apply\/run$/).map((call) => call.options))
      .toEqual([{ timeoutMs: 300_000 }, { timeoutMs: 300_000 }])
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已启用 HTTPS'))
    const acmeIndex = fake.calls.findIndex((call) => call.method === 'POST' && call.path === '/certs/acme')
    const firstApply = fake.calls.findIndex((call) => call.method === 'POST' && call.path === '/playbooks/site_apply/run')
    expect(acmeIndex).toBeGreaterThanOrEqual(0)
    expect(firstApply).toBeGreaterThan(acmeIndex)
  })

  it('ACME 签发时取消再认证：不发 /certs/acme 请求', async () => {
    const fake = setup()
    fake.reauth.ask.mockResolvedValueOnce(null)
    await openHttps(fake)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '用面板签发…' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '签发' }))
    await waitFor(() => expect(fake.reauth.ask).toHaveBeenCalledTimes(1))
    expect(callsTo(fake.calls, 'POST', /^\/certs\/acme$/)).toHaveLength(0)
    expect(within(dialog).getByRole('button', { name: '签发' })).toBeEnabled()
  })

  it('ACME 400「ACME 预留验证路径」给出先应用一次站点配置', async () => {
    const fake = setup([
      { method: 'POST', pattern: /^\/certs\/acme$/, handler: () => {
        throw new ApiError({
          kind: 'http', status: 400, message: 'ACME 预留验证路径不存在，请先应用一次站点配置',
        })
      } },
    ])
    await openHttps(fake)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '用面板签发…' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '签发' }))
    expect(await within(dialog).findByText(/ACME 预留验证路径/)).toBeInTheDocument()
    const guide = within(dialog).getByRole('button', { name: '先应用一次站点配置' })
    await user.click(guide)
    await waitFor(() => expect(applyPosts(fake.calls)).toHaveLength(2))
    const sent = JSON.parse(String(applyPosts(fake.calls)[1].params?.spec)) as SiteSpecMeta
    expect('https' in sent).toBe(false)
    expect(env.toast.success).toHaveBeenCalledWith('站点配置已应用，可以重新签发')
  })

  it('到期 <30 天 Banner；acme 源有「现在续期」并二次确认', async () => {
    spec = setSiteHttps(clone(BASE_SPEC), { files: {
      cert: '/etc/letsencrypt/live/acme.test/fullchain.pem',
      key: '/etc/letsencrypt/live/acme.test/privkey.pem',
      hsts: false,
    } })
    const fake = setup()
    await openHttps(fake)
    expect(await screen.findByText(/证书即将到期/)).toBeInTheDocument()
    expect(screen.getAllByText(/2026-11-27（剩余 5 天）/).length).toBeGreaterThan(0)
    expect(screen.getByText(/到期前 30 天自动续期并重载 Nginx/)).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '现在续期' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/certbot 续期/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '续期' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', /\/certs\/c_acme\/renew$/)).toHaveLength(1))
  })

  it('证书来源为 path 时说明只引用宿主路径', async () => {
    spec = setSiteHttps(clone(BASE_SPEC), { files: {
      cert: '/etc/ssl/old/fullchain.pem', key: '/etc/ssl/old/privkey.pem', hsts: false,
    } })
    const fake = setup()
    await openHttps(fake)
    expect(await screen.findByText('引用宿主路径，面板不复制文件。')).toBeInTheDocument()
  })

  it('到期警告色：days_left < 0 显示 danger', async () => {
    certs[2].days_left = -1
    spec = setSiteHttps(clone(BASE_SPEC), { files: {
      cert: '/etc/letsencrypt/live/acme.test/fullchain.pem',
      key: '/etc/letsencrypt/live/acme.test/privkey.pem',
      hsts: false,
    } })
    const fake = setup()
    await openHttps(fake)
    expect((await screen.findAllByText(/已过期 1 天/)).length).toBeGreaterThan(0)
    expect(document.querySelector('.text-danger')).not.toBeNull()
  })
})

/* ============================================================
 * 日志
 * ============================================================ */

async function openLogs(fake: ReturnType<typeof setup>) {
  fake.renderPage('/sites/' + DOMAIN + '?tab=logs')
  await screen.findByLabelText('访问日志')
}

describe('日志页签', () => {
  it('默认访问日志：kind=access、lines=200，文本进 pre', async () => {
    const fake = setup()
    await openLogs(fake)
    const pre = screen.getByLabelText('访问日志')
    expect(pre.tagName).toBe('PRE')
    expect(pre.textContent).toContain('GET / HTTP/1.1')
    expect(pre.className).toContain('overflow-auto')
    expect(pre.className).toContain('max-h-[60vh]')
    const call = callsTo(fake.calls, 'GET', /\/logs$/)[0]
    expect(call.query).toEqual({ kind: 'access', lines: 200 })
    expect(screen.getByText('1.2 MB')).toBeInTheDocument()
  })

  it('切错误日志重新请求；刷新按钮强制 refetch', async () => {
    logs = { text: 'error line', size: 12, rotated_size: 0 }
    const fake = setup()
    await openLogs(fake)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '错误日志' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', /\/logs$/)).toHaveLength(2))
    expect(callsTo(fake.calls, 'GET', /\/logs$/)[1].query).toEqual({ kind: 'error', lines: 200 })
    expect(screen.getByLabelText('错误日志').textContent).toContain('error line')
    const before = callsTo(fake.calls, 'GET', /\/logs$/).length
    await user.click(screen.getByRole('button', { name: '刷新' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', /\/logs$/).length).toBe(before + 1))
  })

  it('空日志显示「日志为空」；文件不存在按空文本处理', async () => {
    logs = { text: '', size: 0, rotated_size: 0 }
    const fake = setup()
    await openLogs(fake)
    expect(screen.getByLabelText('访问日志').textContent).toBe('日志为空')
  })

  it('轮转大小非 0 显示「已轮转」Badge', async () => {
    logs = { text: 'x', size: 1024, rotated_size: 819200 }
    const fake = setup()
    await openLogs(fake)
    expect(screen.getByText('已轮转 800 KB')).toBeInTheDocument()
  })

  it('清空：必须输入域名；body 带 kind 与 confirm；成功后重取', async () => {
    const fake = setup()
    await openLogs(fake)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '清空…' }))
    const dialog = await screen.findByRole('dialog')
    const submit = within(dialog).getByRole('button', { name: '清空' })
    expect(submit).toBeDisabled()
    const input = within(dialog).getByLabelText('输入确认')
    await user.type(input, 'wrong.test')
    expect(submit).toBeDisabled()
    await user.clear(input)
    await user.type(input, DOMAIN)
    expect(submit).toBeEnabled()
    const before = callsTo(fake.calls, 'GET', /\/logs$/).length
    await user.click(submit)
    await waitFor(() => expect(callsTo(fake.calls, 'POST', /\/logs\/clear$/)).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', /\/logs\/clear$/)[0].body).toEqual({
      kind: 'access', confirm: DOMAIN,
    })
    await waitFor(() => expect(callsTo(fake.calls, 'GET', /\/logs$/).length).toBe(before + 1))
    expect(env.toast.success).toHaveBeenCalledWith('日志已清空')
  })
})

/* ============================================================
 * 备份
 * ============================================================ */

async function openBackup(fake: ReturnType<typeof setup>) {
  fake.renderPage('/sites/' + DOMAIN + '?tab=backup')
  await screen.findByRole('heading', { name: '备份' })
}

describe('备份页签', () => {
  it('列表字段：时间 / 大小 / 文件', async () => {
    const fake = setup()
    await openBackup(fake)
    const row = await rowFor(DOMAIN + '-2026-11-20.tar.gz')
    expect(row.textContent).toContain('2026-11-20 10:00:00')
    expect(row.textContent).toContain('2 MB')
    const heads = [...document.querySelectorAll('thead th')].map((th) => th.textContent?.trim())
    expect(heads).toEqual(['时间', '大小', '文件', '操作'])
  })

  it('立即备份：确认后 POST /backups（不传目录），显示报告并刷新', async () => {
    const fake = setup()
    await openBackup(fake)
    await screen.findByText(DOMAIN + '-2026-11-20.tar.gz')
    const before = callsTo(fake.calls, 'GET', /\/backups$/).length
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '立即备份' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/备份是真实执行/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '备份' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', /\/backups$/)).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', /\/backups$/)[0].options).toEqual({ timeoutMs: 0 })
    expect(callsTo(fake.calls, 'POST', /^\/playbooks\/site_backup\/run$/)).toHaveLength(0)
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    await waitFor(() => expect(callsTo(fake.calls, 'GET', /\/backups$/).length).toBeGreaterThan(before))
  })

  it('备份失败：打开报告、不刷新列表、显示后端原文', async () => {
    const fake = setup([
      { method: 'POST', pattern: /^\/sites\/[^/]+\/backups$/, handler: () => ({
        run: {
          ...okRun('site_backup', 'failed'),
          report: [{ id: 'meta', name: '读取 zaobot-meta', status: 'failed', error: '外部配置没有 zaobot-meta' }],
        },
      }) },
    ])
    await openBackup(fake)
    await screen.findByText(DOMAIN + '-2026-11-20.tar.gz')
    const before = callsTo(fake.calls, 'GET', /\/backups$/).length
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '立即备份' }))
    const confirmDialog = await screen.findByRole('dialog')
    await user.click(within(confirmDialog).getByRole('button', { name: '备份' }))
    expect(await screen.findByText('外部配置没有 zaobot-meta')).toBeInTheDocument()
    expect(env.toast.error).toHaveBeenCalled()
    expect(callsTo(fake.calls, 'GET', /\/backups$/).length).toBe(before)
  })

  it('恢复：确认文案固定、输入文件名、POST { file }、显示报告并刷新', async () => {
    const fake = setup()
    await openBackup(fake)
    const row = await rowFor(DOMAIN + '-2026-11-19.tar.gz')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: /恢复…/ }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText('会用备份覆盖当前配置并重载 nginx；失败不会自动还原。')).toBeInTheDocument()
    const input = within(dialog).getByLabelText('输入确认')
    await user.type(input, 'wrong')
    expect(within(dialog).getByRole('button', { name: '恢复' })).toBeDisabled()
    await user.clear(input)
    await user.type(input, DOMAIN + '-2026-11-19.tar.gz')
    await user.click(within(dialog).getByRole('button', { name: '恢复' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', /\/restore$/)).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', /\/restore$/)[0].options).toEqual({ timeoutMs: 0 })
    expect(callsTo(fake.calls, 'POST', /\/restore$/)[0].body).toEqual({
      file: DOMAIN + '-2026-11-19.tar.gz',
      password: 'site-current-pw',
    })
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
  })

  it('恢复失败 400 + { run }：仍打开执行报告并显示后端步骤', async () => {
    const failedRun = {
      ...okRun('site_restore', 'failed'),
      report: [{ id: 'restore', name: '恢复文件', status: 'failed', error: 'tar 解包失败：unexpected EOF' }],
    }
    const fake = setup([
      { method: 'POST', pattern: /^\/sites\/[^/]+\/restore$/, handler: () => {
        throw new ApiError({ kind: 'http', status: 400, message: '恢复失败', body: { run: failedRun } })
      } },
    ])
    await openBackup(fake)
    const row = await rowFor(DOMAIN + '-2026-11-20.tar.gz')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: /恢复…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), DOMAIN + '-2026-11-20.tar.gz')
    await user.click(within(dialog).getByRole('button', { name: '恢复' }))
    expect((await screen.findAllByText(/tar 解包失败/)).length).toBeGreaterThan(0)
    expect(screen.getByText('执行结果')).toBeInTheDocument()
  })

  it('删除：输入文件名；DELETE 路径 + confirm body', async () => {
    const fake = setup()
    await openBackup(fake)
    const row = await rowFor(DOMAIN + '-2026-11-20.tar.gz')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: /删除…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), DOMAIN + '-2026-11-20.tar.gz')
    await user.click(within(dialog).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(callsTo(fake.calls, 'DELETE', /\/backups\//)).toHaveLength(1))
    const call = callsTo(fake.calls, 'DELETE', /\/backups\//)[0]
    expect(call.path).toBe('/sites/' + DOMAIN + '/backups/' + DOMAIN + '-2026-11-20.tar.gz')
    expect(call.body).toEqual({ confirm: DOMAIN + '-2026-11-20.tar.gz' })
  })

  it('空态「还没有备份」', async () => {
    backups = []
    const fake = setup()
    await openBackup(fake)
    expect(await screen.findByText('还没有备份')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '立即备份' })).toBeEnabled()
  })

  it('配置文件是软链：备份/恢复禁用并说明，历史备份仍可删除', async () => {
    const fake = setup([
      { method: 'GET', pattern: /^\/sites\/[^/]+$/, handler: () => ({
        ...clone(SITE), config_is_symlink: true,
      }) },
    ])
    await openBackup(fake)
    expect(await screen.findByText('配置文件是软链，备份与恢复不可用')).toBeInTheDocument()
    expect(screen.getByText(/历史备份仍可查看和删除/)).toBeInTheDocument()

    const notice = '配置文件是软链，面板无法备份/恢复；请到文件页手动处理'
    const backupButton = screen.getByRole('button', { name: '立即备份' })
    expect(backupButton).toBeDisabled()
    expect(backupButton).toHaveAttribute('title', notice)

    const row = await rowFor(DOMAIN + '-2026-11-20.tar.gz')
    const restoreButton = within(row).getByRole('button', { name: /恢复…/ })
    expect(restoreButton).toBeDisabled()
    expect(restoreButton).toHaveAttribute('title', notice)
    /* 刷新与删除历史备份不受影响。 */
    expect(screen.getByRole('button', { name: '刷新' })).toBeEnabled()
    expect(within(row).getByRole('button', { name: /删除…/ })).toBeEnabled()

    /* 点击禁用按钮不发 POST。 */
    fireEvent.click(backupButton)
    fireEvent.click(restoreButton)
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(callsTo(fake.calls, 'POST', /\/backups$/)).toHaveLength(0)
    expect(callsTo(fake.calls, 'POST', /\/restore$/)).toHaveLength(0)

    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: /删除…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), DOMAIN + '-2026-11-20.tar.gz')
    await user.click(within(dialog).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(callsTo(fake.calls, 'DELETE', /\/backups\//)).toHaveLength(1))
  })
})

/* ============================================================
 * 备份完整性校验（C27-05，只读）
 * ============================================================ */

describe('备份完整性校验', () => {
  it('校验：POST /backups/{file}/verify 带 45s 超时；成功显示已校验与条目数，无恢复/删除', async () => {
    const file = DOMAIN + '-2026-11-20.tar.gz'
    const fake = setup([
      { method: 'POST', pattern: /^\/sites\/[^/]+\/backups\/[^/]+\/verify$/, handler: (call) => {
        expect(call.path).toBe('/sites/' + DOMAIN + '/backups/' + file + '/verify')
        expect(call.options).toEqual({ timeoutMs: 45_000 })
        return { ok: true, file, bytes: 2097152, entries: 12, note: 'tar 归档可读' }
      } },
    ])
    await openBackup(fake)
    const row = await rowFor(file)
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '校验 ' + file }))

    const badge = await within(row).findByText('已校验')
    expect(badge).toHaveAttribute('data-variant', 'ok')
    expect(badge).toHaveAttribute('title', '已校验：12 个条目；tar 归档可读')
    expect(callsTo(fake.calls, 'POST', /\/verify$/)).toHaveLength(1)
    expect(callsTo(fake.calls, 'POST', /\/restore$/)).toHaveLength(0)
    expect(callsTo(fake.calls, 'DELETE', /\/backups\//)).toHaveLength(0)
    expect(screen.queryByText('执行结果')).toBeNull()
  })

  it('校验中：按钮 busy 并显示 Loader，连点只发一次', async () => {
    const file = DOMAIN + '-2026-11-20.tar.gz'
    const gate = deferred<unknown>()
    const fake = setup([
      { method: 'POST', pattern: /\/verify$/, handler: () => gate.promise },
    ])
    await openBackup(fake)
    const row = await rowFor(file)
    const user = userEvent.setup()
    const button = within(row).getByRole('button', { name: '校验 ' + file })
    await user.click(button)

    await waitFor(() => expect(button).toBeDisabled())
    expect(button).toHaveAttribute('aria-busy', 'true')
    expect(button.querySelector('.animate-spin')).not.toBeNull()
    await user.click(button)
    expect(callsTo(fake.calls, 'POST', /\/verify$/)).toHaveLength(1)

    gate.resolve({ ok: true, file, bytes: 2097152, entries: 2, note: '' })
    await within(row).findByText('已校验')
    expect(button).not.toHaveAttribute('aria-busy')
    expect(button.querySelector('.animate-spin')).toBeNull()
  })

  it('校验失败：Badge 校验失败 + title note，顶部 Alert 给出 note；不改动文件', async () => {
    const file = DOMAIN + '-2026-11-20.tar.gz'
    const note = 'tar 不可用或归档不可读'
    const fake = setup([
      { method: 'POST', pattern: /\/verify$/, handler: () => ({ ok: false, file, note }) },
    ])
    await openBackup(fake)
    const row = await rowFor(file)
    const before = callsTo(fake.calls, 'GET', /\/backups$/).length
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '校验 ' + file }))

    const badge = await within(row).findByText('校验失败')
    expect(badge).toHaveAttribute('data-variant', 'danger')
    expect(badge).toHaveAttribute('title', note)
    expect(await screen.findByText(note)).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', /\/restore$/)).toHaveLength(0)
    expect(callsTo(fake.calls, 'DELETE', /\/backups\//)).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', /\/backups$/)).toHaveLength(before)
  })

  it('校验请求抛错：沿用 errorText 显示在校验失败与 Alert', async () => {
    const file = DOMAIN + '-2026-11-20.tar.gz'
    const fake = setup([
      { method: 'POST', pattern: /\/verify$/, handler: () => {
        throw new ApiError({ kind: 'http', status: 500, message: 'tar 进程启动失败', hint: '检查 PATH' })
      } },
    ])
    await openBackup(fake)
    const row = await rowFor(file)
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '校验 ' + file }))

    expect(await within(row).findByText('校验失败')).toHaveAttribute(
      'title',
      'tar 进程启动失败（检查 PATH）',
    )
    expect(await screen.findByText('tar 进程启动失败（检查 PATH）')).toBeInTheDocument()
  })

  it('390 操作列：校验按钮 icon-only、操作区可换行且无固定最小宽', async () => {
    const file = DOMAIN + '-2026-11-20.tar.gz'
    const fake = setup()
    await openBackup(fake)
    const row = await rowFor(file)
    const verifyButton = within(row).getByRole('button', { name: '校验 ' + file })
    expect(verifyButton.textContent).toBe('')
    expect(verifyButton.className).toContain('size-7')
    expect(verifyButton.className).toContain('max-[959px]:size-9')

    const actions = verifyButton.parentElement as HTMLElement
    expect(actions.className).toContain('flex-wrap')
    expect(actions.className).not.toContain('min-w-')
    expect(actions.className).not.toContain('w-[')
    const cell = verifyButton.closest('td') as HTMLElement
    expect(cell.className).not.toContain('min-w-')
    /* 恢复/删除仍在同一排，按钮没被替换。 */
    expect(within(row).getByRole('button', { name: /恢复…/ })).toBeInTheDocument()
    expect(within(row).getByRole('button', { name: /删除…/ })).toBeInTheDocument()
  })
})

/* ============================================================
 * 片段
 * ============================================================ */

async function openSnippets(fake: ReturnType<typeof setup>) {
  fake.renderPage('/sites/' + DOMAIN + '?tab=snippets')
  await screen.findByRole('heading', { name: '片段' })
}

describe('片段页签', () => {
  it('列表字段与 used_by chip；空引用显示 —', async () => {
    const fake = setup()
    await openSnippets(fake)
    const common = await rowFor('common')
    expect(common.textContent).toContain(DOMAIN)
    expect(common.textContent).toContain('128 B')
    const security = await rowFor('security')
    expect(security.textContent).toContain('—')
    const heads = [...document.querySelectorAll('thead th')].map((th) => th.textContent?.trim())
    expect(heads).toEqual(['名称', '大小', '被引用', '操作'])
  })

  it('常驻提示「保存片段不会自动重载 nginx」', async () => {
    const fake = setup()
    await openSnippets(fake)
    expect(screen.getAllByText(/保存片段不会自动重载 nginx/).length).toBeGreaterThan(0)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '新建片段' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getAllByText(/保存片段不会自动重载 nginx/).length).toBeGreaterThan(0)
  })

  it('新建片段：PUT /snippets/{name} { content }', async () => {
    const fake = setup()
    await openSnippets(fake)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '新建片段' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('名称'), 'new-headers')
    await user.type(within(dialog).getByLabelText('内容'), 'add_header X-New 1;')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', /^\/snippets\/new-headers$/)).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', /^\/snippets\/new-headers$/)[0].body).toEqual({
      content: 'add_header X-New 1;',
      password: 'site-current-pw',
    })
    expect(env.toast.success).toHaveBeenCalledWith('片段已创建')
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('编辑片段：读取内容后保存 PUT，刷新预览', async () => {
    const fake = setup()
    await openSnippets(fake)
    const row = await rowFor('common')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    const area = within(dialog).getByLabelText('内容') as HTMLTextAreaElement
    await waitFor(() => expect(area.value).toContain('common content'))
    const previewBefore = callsTo(fake.calls, 'GET', /^\/sites\/import\/preview$/).length
    fireEvent.change(area, { target: { value: 'add_header X-Edited 2;' } })
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(callsTo(fake.calls, 'PUT', /^\/snippets\/common$/)).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', /^\/snippets\/common$/)[0].body).toEqual({
      content: 'add_header X-Edited 2;',
      password: 'site-current-pw',
    })
    /* 片段页签不拉站点规格；切回概览时按需重新读取（staleTime 0）。 */
    await user.click(screen.getByRole('tab', { name: '概览' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', /^\/sites\/import\/preview$/).length).toBeGreaterThan(previewBefore))
  })

  it('删除被引用片段：显示后端 400 原文与站点列表', async () => {
    const fake = setup([
      { method: 'DELETE', pattern: /^\/snippets\/common$/, handler: () => {
        throw new ApiError({
          kind: 'http', status: 400,
          message: '片段 common 正被 2 个站点引用，不能删除',
          hint: DOMAIN + '、other.test',
        })
      } },
    ])
    await openSnippets(fake)
    const row = await rowFor('common')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), 'common')
    await user.click(within(dialog).getByRole('button', { name: '删除' }))
    expect(await screen.findByText(/正被 2 个站点引用/)).toBeInTheDocument()
    expect(screen.getByText(new RegExp(DOMAIN + '、other\\.test'))).toBeInTheDocument()
  })

  it('空态「还没有片段」', async () => {
    snippets = []
    const fake = setup()
    await openSnippets(fake)
    expect(await screen.findByText('还没有片段')).toBeInTheDocument()
  })
})

/* ============================================================
 * 概览编辑表单的片段多选
 * ============================================================ */

describe('概览编辑表单：片段多选', () => {
  it('读取 GET /snippets，勾选写进 spec.snippets，保留 https', async () => {
    spec = setSiteHttps(clone(BASE_SPEC), { files: { cert: '/c', key: '/k', hsts: true } })
    const fake = setup()
    fake.renderPage('/sites/' + DOMAIN)
    await screen.findByRole('heading', { name: '站点信息' })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    expect(await within(dialog).findByText('片段')).toBeInTheDocument()
    const common = await within(dialog).findByRole('checkbox', { name: /common/ })
    await waitFor(() => expect(common).toBeChecked())
    const security = within(dialog).getByRole('checkbox', { name: /security/ })
    expect(security).not.toBeChecked()
    await user.click(security)
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(applyPosts(fake.calls)).toHaveLength(2))
    const sent = JSON.parse(String(applyPosts(fake.calls)[1].params?.spec)) as SiteSpecMeta
    expect(sent.snippets).toEqual(['common', 'security'])
    expect(sent.https).toEqual({ files: { cert: '/c', key: '/k', hsts: true } })
    expect(callsTo(fake.calls, 'GET', /^\/snippets$/).length).toBeGreaterThanOrEqual(1)
  })

  it('取消勾选全部片段：spec 删除 snippets', async () => {
    spec = clone(BASE_SPEC)
    const fake = setup()
    fake.renderPage('/sites/' + DOMAIN)
    await screen.findByRole('heading', { name: '站点信息' })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    const common = await within(dialog).findByRole('checkbox', { name: /common/ })
    await waitFor(() => expect(common).toBeChecked())
    await user.click(common)
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(applyPosts(fake.calls)).toHaveLength(2))
    const sent = JSON.parse(String(applyPosts(fake.calls)[1].params?.spec)) as SiteSpecMeta
    expect('snippets' in sent).toBe(false)
  })
})

/* ============================================================
 * 外部配置（F-18c）：没有 zaobot-meta 的站点只读
 * ============================================================ */

describe('外部配置：编辑只读', () => {
  async function openSiteEditor(fake: ReturnType<typeof setup>) {
    fake.renderPage('/sites/' + DOMAIN)
    await screen.findByRole('heading', { name: '站点信息' })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    return { user, dialog }
  }

  function externalPreview(content: string): RouteDef[] {
    return [
      { method: 'GET', pattern: /^\/sites\/import\/preview$/, handler: () => ({
        source: SITE.config_path,
        exists: true,
        content,
        deps: [],
      }) },
    ]
  }

  function saveButton(dialog: HTMLElement) {
    return within(dialog).getByRole('button', { name: '保存' })
  }

  it('没有 zaobot-meta：提示可见、表单与保存禁用，点击不发 site_apply', async () => {
    const fake = setup(externalPreview('server {\n    listen 80;\n}\n'))
    const { dialog } = await openSiteEditor(fake)
    expect(await within(dialog).findByText('这是外部配置（没有 zaobot-meta）。')).toBeInTheDocument()
    expect(within(dialog).getByText('面板只能启用/停用/删除；要结构化编辑请删除后重建。')).toBeInTheDocument()
    expect(saveButton(dialog)).toBeDisabled()
    expect(within(dialog).getByLabelText(/站点根目录/)).toBeDisabled()
    expect(within(dialog).getByLabelText('备注')).toBeDisabled()
    fake.calls.length = 0
    fireEvent.click(saveButton(dialog))
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(applyPosts(fake.calls)).toHaveLength(0)
  })

  it('zaobot-meta JSON 损坏：同样按外部配置处理', async () => {
    const fake = setup(externalPreview('# zaobot-meta: {oops\nserver {}\n'))
    const { dialog } = await openSiteEditor(fake)
    expect(await within(dialog).findByText('这是外部配置（没有 zaobot-meta）。')).toBeInTheDocument()
    expect(saveButton(dialog)).toBeDisabled()
  })

  it('没有 config_path：按外部配置处理，不给文件页链接', async () => {
    const site = clone(SITE)
    delete site.config_path
    const fake = setup([
      { method: 'GET', pattern: /^\/sites$/, handler: () => ({
        root: SITE_ROOT, has_root: true, adopted: true, count: 1, items: [site],
      }) },
      { method: 'GET', pattern: /^\/sites\/[^/]+$/, handler: () => clone(site) },
    ])
    const { dialog } = await openSiteEditor(fake)
    expect(await within(dialog).findByText('这是外部配置（没有 zaobot-meta）。')).toBeInTheDocument()
    expect(within(dialog).queryByRole('link', { name: '去文件页查看配置' })).toBeNull()
    expect(callsTo(fake.calls, 'GET', /^\/sites\/import\/preview$/)).toHaveLength(0)
  })

  it('有 config_path：文件页链接指向父目录且已 URL 编码', async () => {
    const fake = setup(externalPreview('server {}\n'))
    const { dialog, user } = await openSiteEditor(fake)
    const link = await within(dialog).findByRole('link', { name: '去文件页查看配置' })
    const parent = '/srv/zaobot/nginx/sites-available'
    const href = '/files?path=' + encodeURIComponent(parent)
    expect(link).toHaveAttribute('href', href)
    await user.click(link)
    await waitFor(() => expect(locationText()).toBe(href))
  })

  it('正常 zaobot-meta：表单可编辑，保存仍走 dryThenRun', async () => {
    const fake = setup()
    const { dialog, user } = await openSiteEditor(fake)
    await waitFor(() => expect(within(dialog).getByLabelText(/站点根目录/)).toBeEnabled())
    expect(within(dialog).queryByText('这是外部配置（没有 zaobot-meta）。')).toBeNull()
    fake.calls.length = 0
    await user.click(saveButton(dialog))
    await waitFor(() => expect(applyPosts(fake.calls)).toHaveLength(2))
    expect(applyPosts(fake.calls)[0].dry_run).toBe(true)
    expect(applyPosts(fake.calls)[1].dry_run).toBe(false)
  })

  it('读取失败（500）：显示 specError，不当成外部配置', async () => {
    const fake = setup([
      { method: 'GET', pattern: /^\/sites\/import\/preview$/, handler: () => {
        throw new ApiError({ kind: 'http', status: 500, message: '读取配置文件失败：EIO' })
      } },
    ])
    const { dialog } = await openSiteEditor(fake)
    expect(await within(dialog).findByText(/读取现有配置失败，未改动系统/)).toBeInTheDocument()
    expect(within(dialog).queryByText('这是外部配置（没有 zaobot-meta）。')).toBeNull()
    expect(saveButton(dialog)).toBeDisabled()
  })
})
