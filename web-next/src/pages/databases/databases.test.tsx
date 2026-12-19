/* F-17 数据库页 v2：连接选择器 / 三个分段 / 连接管理 / 两步执行 / 备份 / 安全。
 *
 * 接口全部用页面级的假实现（与 sites.test.tsx 同款），不连真实面板。 */

import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { DEFAULT_RUN_TIMEOUT_MS, createRuns } from '@/lib/runs'
import type {
  DbBinding,
  DbConnection,
  DbDatabase,
  DbUser,
  DbBackup,
  DbInstance,
  DbDiagnostics,
  DbProcess,
  DbSource,
} from '@/lib/db'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { DatabasesPage } from './index'

/* ---------------- 夹具 ---------------- */

const INSTANCES: DbInstance[] = [
  { engine: 'mysql', label: 'MySQL', present: true, running: true, version: '8.0.36' },
  { engine: 'postgres', label: 'PostgreSQL', present: true, running: true, version: '16.2' },
]

const CONNECTIONS: DbConnection[] = [
  {
    id: 'd_app',
    engine: 'mysql',
    name: '应用库',
    host: '10.0.0.5',
    port: 3306,
    username: 'appuser',
    has_password: true,
    created_at: 1700000000,
  },
  {
    id: 'd_pg',
    engine: 'postgres',
    name: '报表库',
    socket: '/var/run/postgresql',
    host: '',
    port: 5432,
    username: 'postgres',
    has_password: false,
    created_at: 1700000001,
  },
]

const DOCKER_CONNECTION: DbConnection = {
  id: 'app:pg-one',
  engine: 'postgres',
  name: 'PostgreSQL 应用库',
  host: '127.0.0.1',
  port: 55432,
  username: 'appdb',
  has_password: true,
  created_at: 1700000100,
  origin: 'docker',
  app_instance: 'pg-one',
}

function addressOf(connection: DbConnection): string {
  if (connection.socket && connection.socket.trim()) return connection.socket
  return (connection.host || '—') + (connection.port == null ? '' : ':' + connection.port)
}

/** 用旧的 instances/connections 夹具推导一份 /db/sources 响应。
 * 这样既保留原有用例的语义，又让页面只吃统一来源接口。 */
function sourcesFromInstancesAndConnections(
  instances: DbInstance[],
  connections: DbConnection[],
): DbSource[] {
  const out: DbSource[] = []
  for (const item of instances) {
    if (!item || item.present === false) continue
    const engine = item.engine === 'mysql' || item.engine === 'postgres' ? item.engine : null
    if (!engine) continue
    const running = item.running === true
    out.push({
      id: 'local:' + engine,
      connection_id: 'local',
      origin: 'local',
      managed: false,
      engine,
      name: item.label || engine,
      label: item.label,
      address: engine === 'mysql' ? '/run/mysqld/mysqld.sock' : '/var/run/postgresql',
      status: running ? 'running' : 'stopped',
      version: item.version == null ? null : String(item.version),
    })
  }
  for (const connection of connections) {
    const engine = connection.engine === 'mysql' || connection.engine === 'postgres' ? connection.engine : null
    if (!engine) continue
    if (connection.origin === 'docker') {
      const instance = connection.app_instance || connection.id
      out.push({
        id: 'app:' + instance,
        connection_id: connection.id,
        origin: 'docker',
        managed: true,
        engine,
        name: connection.name || connection.id,
        instance,
        address: addressOf(connection),
        status: 'running',
        username: connection.username,
        has_password: connection.has_password,
      })
      continue
    }
    out.push({
      id: 'conn:' + connection.id,
      connection_id: connection.id,
      origin: 'remote',
      managed: false,
      engine,
      name: connection.name || connection.id,
      address: addressOf(connection),
      status: 'unknown',
      username: connection.username,
      has_password: connection.has_password,
    })
  }
  return out
}

const DOCKER_RUNNING: DbSource = {
  id: 'app:pg-one',
  connection_id: 'app:pg-one',
  origin: 'docker',
  managed: true,
  engine: 'postgres',
  name: 'PostgreSQL 应用库',
  instance: 'pg-one',
  address: '127.0.0.1:55432',
  status: 'running',
  version: '16.2',
  username: 'appdb',
  has_password: true,
}

const DOCKER_STOPPED: DbSource = {
  ...DOCKER_RUNNING,
  id: 'app:pg-old',
  connection_id: 'app:pg-old',
  name: '旧 PostgreSQL 应用',
  instance: 'pg-old',
  address: '127.0.0.1:55433',
  status: 'stopped',
}

const DOCKER_MISSING: DbSource = {
  ...DOCKER_RUNNING,
  id: 'app:pg-gone',
  connection_id: 'app:pg-gone',
  name: '已删除的 PostgreSQL 应用',
  instance: 'pg-gone',
  address: '127.0.0.1:55434',
  status: 'missing',
  note: '应用实例已不存在',
}

const SOURCES: DbSource[] = [
  ...sourcesFromInstancesAndConnections(INSTANCES, CONNECTIONS),
  DOCKER_RUNNING,
  DOCKER_STOPPED,
  DOCKER_MISSING,
]

const BINDINGS: DbBinding[] = [
  {
    id: 'b_1',
    source_id: 'local:mysql',
    engine: 'mysql',
    database: 'appdb',
    username: 'appuser',
    target_kind: 'site',
    target_id: 'example.com',
    note: '主站订单库',
    created_at: 1764000000,
    updated_at: 1764000100,
  },
  {
    id: 'b_2',
    source_id: 'local:mysql',
    engine: 'mysql',
    database: 'logs',
    username: 'appuser',
    target_kind: 'manual',
    target_id: '报表任务',
    note: null,
    created_at: 1764000200,
    updated_at: 1764000200,
  },
]

const SITES = {
  root: '/www',
  has_root: true,
  adopted: true,
  count: 1,
  items: [{ domain: 'example.com', enabled: true }],
}

const APP_INSTANCES = {
  items: [
    {
      id: 'pg-one',
      app_key: 'postgres',
      app_version: '19',
      dir: '/opt/zaobot/apps/pg-one',
      ports: [55432],
      created_at: 1700000100,
      status: 'running',
      dir_exists: true,
    },
  ],
  docker_available: true,
}

const DATABASES: DbDatabase[] = [
  { name: 'appdb', bytes: 1048576 },
  { name: 'logs', bytes: 0 },
  { name: 'empty' },
]

const USERS: DbUser[] = [
  { name: 'appuser', host: 'localhost', superuser: false },
  { name: 'root', host: '127.0.0.1', superuser: true },
]

/* MySQL 备份条目。 */
const BACKUPS: DbBackup[] = [
  { file: 'appdb-20261123-101500.sql', bytes: 2048, created_at: 1764000000 },
  { file: 'appdb-20261120-090000.sql', bytes: 1024, created_at: 1763000000 },
]

const DIAGNOSTICS: DbDiagnostics = {
  engine: 'mysql',
  version: '8.0.36',
  uptime_secs: 90061,
  connections: 7,
  max_connections: 151,
  active_sessions: 2,
  slow_queries: 3,
  deadlocks: null,
  qps: 5.25,
  commits: null,
  rollbacks: null,
  cache_hit_ratio: 0.9876,
  counters: {
    questions: 500,
    aborted_connects: 1,
    buffer_pool_read_requests: 1000,
    buffer_pool_reads: 100,
  },
}

const PROCESSES: DbProcess[] = [
  {
    id: '12',
    user: 'root',
    host: 'localhost',
    database: 'appdb',
    command: 'Query',
    time_secs: 5,
    state: 'Sending data',
    query: 'SELECT * FROM users',
  },
  {
    id: '13',
    user: 'app',
    host: '10.0.0.9:555',
    database: null,
    command: 'Sleep',
    time_secs: 42,
    state: null,
    query: null,
  },
]

function diagnosticsHandler(): DbDiagnostics {
  return clone(DIAGNOSTICS)
}

function processesHandler(): { items: DbProcess[]; engine: string; limit: number } {
  return { items: clone(PROCESSES), engine: 'mysql', limit: 200 }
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

function okRun(id: string, status = 'ok', report: unknown[] = []) {
  return {
    run: {
      id: 'run_' + id,
      playbook_id: id,
      playbook_name: id,
      status,
      dry_run: status === 'dry_run',
      started_at: 1,
      finished_at: 2,
      report,
    },
  }
}

function failedRun(id: string) {
  return okRun(id, 'failed', [
    { id: 'step', name: '步骤', status: 'failed', error: 'boom-' + id },
  ])
}

function staged(id: string, { runFail = false }: { runFail?: boolean } = {}) {
  let count = 0
  return () => {
    count += 1
    return count === 1
      ? okRun(id, 'dry_run', [{ id: 'dry', name: '预演', status: 'ok', plan: ['echo'] }])
      : runFail
        ? failedRun(id)
        : okRun(id)
  }
}

function apiError(kind: string, message = '数据库错误', hint?: string) {
  return new ApiError({
    kind: 'http',
    status: kind === 'not_found' ? 404 : 503,
    message,
    hint,
    body: hint ? { kind, error: message, hint } : { kind, error: message },
  })
}

function conflictError(message: string) {
  return new ApiError({
    kind: 'http',
    status: 409,
    message,
    body: { error: message, kind: 'conflict' },
  })
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'
  path: string
  body?: unknown
  query?: Record<string, unknown>
  options?: { timeoutMs?: number }
}
type Handler = (call: Call) => unknown

function makeApi(handlers: Record<string, Handler>) {
  const calls: Call[] = []
  function invoke(call: Call) {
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
    get: (path: string, options: { query?: Record<string, unknown>; timeoutMs?: number } = {}) => {
      const call: Call = {
        method: 'GET',
        path,
        query: options.query,
        options: { timeoutMs: options.timeoutMs },
      }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, body?: unknown, options?: { timeoutMs?: number; query?: Record<string, unknown> }) => {
      const call: Call = { method: 'POST', path, body, query: options?.query, options }
      calls.push(call)
      return invoke(call)
    },
    put: (path: string, body?: unknown) => {
      const call: Call = { method: 'PUT', path, body }
      calls.push(call)
      return invoke(call)
    },
    del: (path: string, body?: unknown, options: { query?: Record<string, unknown> } = {}) => {
      const call: Call = { method: 'DELETE', path, body, query: options.query }
      calls.push(call)
      return invoke(call)
    },
    raw: (path: string, options: { method?: string; body?: unknown; query?: Record<string, unknown> } = {}) => {
      const call: Call = {
        method: (options.method as Call['method']) || 'GET',
        path,
        body: options.body,
        query: options.query,
      }
      calls.push(call)
      return invoke(call).then(
        (data) => ({ json: async () => data }) as unknown as Response,
      )
    },
  }
  return { api: api as unknown as Api, calls }
}

function jsonBody(call: Call): Record<string, unknown> {
  if (call.body && typeof call.body === 'object') return call.body as Record<string, unknown>
  try {
    return JSON.parse(String(call.body ?? '{}')) as Record<string, unknown>
  } catch {
    return {}
  }
}

function listHandler<T>(items: T[]) {
  return () => ({ items: clone(items), engine: 'mysql' })
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /db/sources': () => ({ items: clone(SOURCES), hints: [] }),
    'GET /db/instances': () => ({ items: clone(INSTANCES) }),
    'GET /db/connections': () => ({ items: clone(CONNECTIONS) }),
    'GET /db/bindings': (call) => {
      const source = call.query?.source == null ? null : String(call.query.source)
      return {
        items: clone(BINDINGS.filter((binding) => !source || binding.source_id === source)),
      }
    },
    'POST /db/bindings': (call) => {
      const body = call.body as Record<string, unknown>
      return {
        ok: true,
        item: {
          id: 'b_new',
          engine: 'mysql',
          created_at: 1764000300,
          updated_at: 1764000300,
          ...body,
        },
      }
    },
    'PATCH /db/bindings/b_1': (call) => ({
      ok: true,
      item: { ...clone(BINDINGS[0]), ...jsonBody(call) },
    }),
    'DELETE /db/bindings/b_1': () => ({ ok: true }),
    'DELETE /db/bindings/b_2': () => ({ ok: true }),
    'GET /sites': () => clone(SITES),
    'GET /apps/instances': () => clone(APP_INSTANCES),
    'GET /db/local/databases': listHandler(DATABASES),
    'GET /db/app%3Apg-one/databases': listHandler(DATABASES),
    'GET /db/app%3Apg-one/users': listHandler(USERS),
    'GET /db/d_app/databases': listHandler(DATABASES),
    'GET /db/d_pg/databases': listHandler(DATABASES),
    'GET /db/local/users': listHandler(USERS),
    'GET /db/d_app/users': listHandler(USERS),
    'GET /db/d_pg/users': () => ({
      items: [{ name: 'pgadmin', superuser: true }],
      engine: 'postgres',
    }),
    'GET /db/local/backups': listHandler(BACKUPS),
    'GET /db/d_app/backups': listHandler(BACKUPS),
    'GET /db/d_pg/backups': listHandler(BACKUPS),
    'GET /db/local/diagnostics': diagnosticsHandler,
    'GET /db/d_app/diagnostics': diagnosticsHandler,
    'GET /db/d_pg/diagnostics': diagnosticsHandler,
    'GET /db/local/processes': processesHandler,
    'GET /db/d_app/processes': processesHandler,
    'GET /db/d_pg/processes': processesHandler,
    'POST /playbooks/db_create/run': () => okRun('db_create'),
    'POST /playbooks/db_drop/run': () => okRun('db_drop'),
    'POST /playbooks/db_user_create/run': () => okRun('db_user_create'),
    'POST /playbooks/db_grant/run': () => okRun('db_grant'),
    'POST /playbooks/db_user_password/run': () => okRun('db_user_password'),
    'POST /playbooks/db_user_drop/run': () => okRun('db_user_drop'),
    'POST /playbooks/db_dump/run': staged('db_dump'),
    'POST /playbooks/db_restore/run': staged('db_restore'),
    'POST /db/connections': () => ({ ok: true, item: clone(CONNECTIONS[0]) }),
    'PUT /db/connections/d_app': () => ({ ok: true, item: clone(CONNECTIONS[0]) }),
    'DELETE /db/connections/d_app': () => ({ ok: true }),
    'POST /db/connections/d_app/probe': () => ({
      ok: true,
      version: '8.0.36',
      engine: 'mysql',
      connection: 'd_app',
      name: '应用库',
    }),
    'POST /db/connections/d_pg/probe': () => ({
      ok: true,
      version: '16.2',
      engine: 'postgres',
      connection: 'd_pg',
      name: '报表库',
    }),
    'DELETE /db/local/backups/appdb-20261123-101500.sql': () => ({ ok: true }),
  }
}

function LocationProbe() {
  const location = useLocation()
  return <output aria-label="当前位置">{location.pathname + location.search}</output>
}

function setup(overrides: Record<string, Handler> = {}) {
  const handlers = { ...baseHandlers(), ...overrides }
  /* 旧用例只覆盖 /db/instances 或 /db/connections；页面现在只读 /db/sources。
   * 用同一份夹具推导来源，保持这些用例的语义不变。 */
  if (
    (overrides['GET /db/instances'] || overrides['GET /db/connections']) &&
    !overrides['GET /db/sources']
  ) {
    const instances = handlers['GET /db/instances']({
      method: 'GET',
      path: '/db/instances',
    }) as { items?: DbInstance[] } | undefined
    const connections = handlers['GET /db/connections']({
      method: 'GET',
      path: '/db/connections',
    }) as { items?: DbConnection[] } | undefined
    handlers['GET /db/sources'] = () => ({
      items: sourcesFromInstancesAndConnections(instances?.items || [], connections?.items || []),
      hints: [],
    })
  }
  const fake = makeApi(handlers)
  env.services = {
    status: 'authed',
    api: fake.api,
    runs: createRuns({ api: fake.api }),
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage(initial = '/databases') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <LocationProbe />
          <Routes>
            <Route path="/databases" element={<DatabasesPage />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage, client }
}

function runPosts(calls: Call[], id: string) {
  return calls
    .filter((call) => call.method === 'POST' && call.path === '/playbooks/' + id + '/run')
    .map((call) => call.body as { params?: Record<string, string>; dry_run?: boolean })
}

/** 同 runPosts，但一并带出每次请求的 api options，用来断言客户端超时。 */
function runCalls(calls: Call[], id: string) {
  return calls
    .filter((call) => call.method === 'POST' && call.path === '/playbooks/' + id + '/run')
    .map((call) => ({
      body: call.body as { params?: Record<string, string>; dry_run?: boolean },
      options: call.options as { timeoutMs?: number } | undefined,
    }))
}

/** db_dump / db_restore 是大库长任务：预演与执行两步都不能设客户端上限。 */
function expectNoClientTimeout(calls: Call[], id: string) {
  const posts = runCalls(calls, id)
  expect(posts.length).toBeGreaterThan(0)
  for (const post of posts) expect(post.options).toEqual({ timeoutMs: 0 })
}

/** 其余短剧本沿用默认超时，不能误设成 0。 */
function expectDefaultTimeout(calls: Call[], id: string) {
  const posts = runCalls(calls, id)
  expect(posts.length).toBeGreaterThan(0)
  for (const post of posts) expect(post.options).toEqual({ timeoutMs: DEFAULT_RUN_TIMEOUT_MS })
}

function locationText() {
  return screen.getByLabelText('当前位置').textContent
}

/** 桌面表格的 tbody；窄屏卡片列表与表格同时在 DOM 里，行查找必须限定在表格内。 */
function tableBody(): HTMLElement {
  const body = document.querySelector('[data-slot="table-body"]')
  if (!body) throw new Error('找不到数据表格')
  return body as HTMLElement
}

async function rowFor(text: string): Promise<HTMLElement> {
  const body = await waitFor(() => {
    const found = document.querySelector('[data-slot="table-body"]')
    if (!found) throw new Error('找不到数据表格')
    return found as HTMLElement
  })
  const cell = await within(body).findByText(text)
  const row = cell.closest('tr')
  if (!row) throw new Error('找不到行：' + text)
  return row as HTMLElement
}

async function openConnections() {
  const user = userEvent.setup()
  await user.click(screen.getByRole('button', { name: '远程数据库' }))
  const dialog = await screen.findByRole('dialog', { name: '数据库连接' })
  return { user, dialog }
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
  document.title = ''
})

afterEach(() => {
  vi.useRealTimers()
})

/* ---------------- 路由与空态 ---------------- */

describe('路由与状态', () => {
  it('缺省 local + 数据库分段；sizes=1 与 engine 进请求', async () => {
    const fake = setup()
    fake.renderPage()
    const row = await rowFor('appdb')
    expect(within(row).getByText('MySQL')).toBeInTheDocument()
    expect(within(row).getByText('本机')).toBeInTheDocument()
    const body = tableBody()
    expect(within(body).getByText('1.0 MB')).toBeInTheDocument()
    expect(within(body).getByText('0 B')).toBeInTheDocument()
    const missing = await rowFor('empty')
    expect(within(missing).getAllByText('—').length).toBeGreaterThan(0)
    expect(locationText()).toBe('/databases')
    const call = fake.calls.find((item) => item.method === 'GET' && item.path === '/db/local/databases')
    expect(call?.query).toMatchObject({ sizes: 1, engine: 'mysql' })
  })

  it('非法 tab 回退数据库分段并 replace 地址', async () => {
    const fake = setup()
    fake.renderPage('/databases?tab=nope')
    await rowFor('appdb')
    await waitFor(() => expect(locationText()).toBe('/databases'))
  })

  it('切换连接用 replace，并重新取该连接的清单', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    await user.selectOptions(screen.getByLabelText('数据库连接'), 'd_app|mysql')
    await waitFor(() => expect(locationText()).toBe('/databases?connection=d_app'))
    const call = fake.calls.find((item) => item.method === 'GET' && item.path === '/db/d_app/databases')
    expect(call?.query).toMatchObject({ engine: 'mysql' })
  })

  it('深链 ?connection=d_app&tab=users 直达用户分段', async () => {
    const fake = setup()
    fake.renderPage('/databases?connection=d_app&tab=users')
    expect(await screen.findByText('appuser')).toBeInTheDocument()
    expect(locationText()).toBe('/databases?connection=d_app&tab=users')
    expect(fake.calls.some((call) => call.path === '/db/d_app/users')).toBe(true)
    expect(fake.calls.some((call) => call.path === '/db/local/databases')).toBe(false)
  })

  it('连接选择器按引擎列出本机与远程连接', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const mysqlSelect = screen.getByLabelText('数据库连接')
    expect(within(mysqlSelect).getByRole('option', { name: '本机 MySQL' })).toBeInTheDocument()
    expect(within(mysqlSelect).getByRole('option', { name: '应用库' })).toBeInTheDocument()
    expect(within(mysqlSelect).queryByRole('option', { name: '本机 PostgreSQL' })).toBeNull()
    expect(within(mysqlSelect).queryByRole('option', { name: '报表库' })).toBeNull()

    await user.click(screen.getByRole('tab', { name: 'PgSQL' }))
    await waitFor(() =>
      expect((screen.getByLabelText('数据库连接') as HTMLSelectElement).value).toBe('local|postgres'),
    )
    const pgSelect = screen.getByLabelText('数据库连接')
    expect(within(pgSelect).getByRole('option', { name: '本机 PostgreSQL' })).toBeInTheDocument()
    expect(within(pgSelect).getByRole('option', { name: '报表库' })).toBeInTheDocument()
    expect(within(pgSelect).queryByRole('option', { name: '应用库' })).toBeNull()
    expect(locationText()).toBe('/databases?engine=postgres')
  })

  it('local 的 PostgreSQL 用 ?engine=postgres 请求接口', async () => {
    const fake = setup()
    fake.renderPage('/databases?connection=local&engine=postgres')
    await rowFor('appdb')
    expect((screen.getByLabelText('数据库连接') as HTMLSelectElement).value).toBe('local|postgres')
    const call = fake.calls.find((item) => item.method === 'GET' && item.path === '/db/local/databases')
    expect(call?.query).toMatchObject({ engine: 'postgres' })
  })

  it('不存在的连接 id 回退到第一项并修正地址', async () => {
    const fake = setup()
    fake.renderPage('/databases?connection=d_missing')
    await rowFor('appdb')
    await waitFor(() => expect(locationText()).toBe('/databases?connection=local'))
  })

  it('没有本机实例也没有连接：引擎标签 + 提示条与添加入口', async () => {
    const fake = setup({
      'GET /db/instances': () => ({ items: [] }),
      'GET /db/connections': () => ({ items: [] }),
    })
    fake.renderPage()
    expect(
      await screen.findByText('当前未安装 MySQL 环境或远程数据库'),
    ).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: 'MySQL' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: 'PgSQL' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '添加远程数据库' })).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: '安装 MySQL 环境' })).toBeNull()
    expect(screen.getByText(/内置 Docker 应用目录没有 MySQL/)).toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: '数据库' })).toBeNull()
    // 空态统一用 EmptyState，不再用 Alert。
    expect(screen.getByText('当前未安装 MySQL 环境或远程数据库').closest('[data-slot="empty"]')).not.toBeNull()
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('引擎空态：MySQL 只给远程数据库入口并说明没有 Docker 应用', async () => {
    const fake = setup({
      'GET /db/instances': () => ({ items: [] }),
      'GET /db/connections': () => ({ items: [] }),
    })
    fake.renderPage()
    const empty = (await screen.findByText('当前未安装 MySQL 环境或远程数据库')).closest(
      '[data-slot="empty"]',
    ) as HTMLElement
    expect(within(empty).getByRole('button', { name: '添加远程数据库' })).toBeInTheDocument()
    expect(within(empty).queryByRole('link', { name: '安装 MySQL 环境' })).toBeNull()
    expect(within(empty).getByText(/内置 Docker 应用目录没有 MySQL/)).toBeInTheDocument()
  })

  it('只有客户端（present=true / running=null）：提示条且不请求本机库清单', async () => {
    const fake = setup({
      'GET /db/instances': () => ({
        items: [
          { engine: 'mysql', label: 'MariaDB', present: true, running: null, version: '11.4' },
          { engine: 'postgres', label: 'PostgreSQL', present: true, running: null, version: '16.2' },
        ],
      }),
      'GET /db/connections': () => ({ items: [] }),
    })
    fake.renderPage()
    expect(
      await screen.findByText('当前未安装 MySQL 环境或远程数据库'),
    ).toBeInTheDocument()
    expect(screen.queryByLabelText('数据库连接')).toBeNull()
    expect(screen.queryByRole('tab', { name: '数据库' })).toBeNull()
    /* 客户端-only 不能自动选中本机，否则 /db/local/databases 会 503。 */
    expect(fake.calls.some((call) => call.path.startsWith('/db/local/'))).toBe(false)
    expect(screen.getByText(/只装了客户端或服务没启动都不会出现在这里/)).toBeInTheDocument()
  })

  it('运行中的本机实例可选中；只装客户端的引擎不出现在选择器', async () => {
    const fake = setup({
      'GET /db/instances': () => ({
        items: [
          { engine: 'mysql', label: 'MySQL', present: true, running: true, version: '8.0.36' },
          { engine: 'postgres', label: 'PostgreSQL', present: true, running: null, version: '16.2' },
        ],
      }),
      'GET /db/connections': () => ({ items: [] }),
    })
    fake.renderPage()
    await rowFor('appdb')
    const select = screen.getByLabelText('数据库连接')
    expect(within(select).getByRole('option', { name: '本机 MySQL' })).toBeInTheDocument()
    expect(within(select).queryByRole('option', { name: '本机 PostgreSQL' })).toBeNull()
    const call = fake.calls.find((item) => item.method === 'GET' && item.path === '/db/local/databases')
    expect(call?.query).toMatchObject({ engine: 'mysql' })
  })

  it('只有本机实例：选择器不含远程连接', async () => {
    const fake = setup({ 'GET /db/connections': () => ({ items: [] }) })
    fake.renderPage()
    await rowFor('appdb')
    expect(screen.queryByRole('option', { name: '应用库' })).toBeNull()
    expect(screen.getByRole('option', { name: '本机 MySQL' })).toBeInTheDocument()
  })

  it('只有远程连接：没有 local 项，回退到第一台远程并修正地址', async () => {
    const fake = setup({ 'GET /db/instances': () => ({ items: [] }) })
    fake.renderPage()
    await rowFor('appdb')
    expect(screen.queryByRole('option', { name: /本机/ })).toBeNull()
    expect(screen.getByRole('option', { name: '应用库' })).toBeInTheDocument()
    await waitFor(() => expect(locationText()).toBe('/databases?connection=d_app'))
  })

  it('引擎标签与分段标签在 375 下横向滚动；表格容器内部滚动', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const engineList = screen.getByRole('tablist', { name: '数据库引擎' })
    expect(engineList.className).toContain('overflow-x-auto')
    const segmentList = screen.getByRole('tablist', { name: '数据库分段' })
    expect(segmentList.className).toContain('overflow-x-auto')
    expect(screen.getByRole('tab', { name: '数据库' }).className).toContain('whitespace-nowrap')
    const container = document.querySelector('[data-slot="table-container"]')
    expect(container?.className).toContain('overflow-x-auto')
  })
})

/* ---------------- 引擎标签与未支持引擎 ---------------- */

describe('引擎标签', () => {
  it('顶部按宝塔顺序列出六个引擎', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const tabs = within(screen.getByRole('tablist', { name: '数据库引擎' })).getAllByRole('tab')
    expect(tabs.map((tab) => tab.textContent)).toEqual([
      'MySQL',
      'SQLServer',
      'MongoDB',
      'Redis',
      'PgSQL',
      'SQLite',
    ])
  })

  it('未支持的引擎只显示空态，不发任何数据库查询', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /db/instances': () => ({ items: [] }),
      'GET /db/connections': () => ({ items: [] }),
    })
    fake.renderPage()
    await screen.findByText('当前未安装 MySQL 环境或远程数据库')
    const before = fake.calls.length

    await user.click(screen.getByRole('tab', { name: 'MongoDB' }))
    expect(await screen.findByText('当前版本暂不支持 MongoDB 引擎管理')).toBeInTheDocument()
    expect(screen.getByText(/不调用未接入的后端接口/)).toBeInTheDocument()
    expect(fake.calls.length).toBe(before)
    expect(fake.calls.some((call) => call.path.startsWith('/db/local/'))).toBe(false)

    await user.click(screen.getByRole('tab', { name: 'SQLite' }))
    expect(await screen.findByText('当前版本暂不支持 SQLite 引擎管理')).toBeInTheDocument()
    expect(fake.calls.length).toBe(before)
  })

  it('没有该引擎实例时提示条：添加远程数据库打开连接对话框', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /db/instances': () => ({
        items: [{ engine: 'mysql', label: 'MySQL', present: true, running: true, version: '8.0.36' }],
      }),
      'GET /db/connections': () => ({ items: [] }),
    })
    fake.renderPage()
    await rowFor('appdb')
    await user.click(screen.getByRole('tab', { name: 'PgSQL' }))
    expect(await screen.findByText('当前未安装 PgSQL 环境或远程数据库')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '添加远程数据库' }))
    expect(await screen.findByRole('dialog', { name: '数据库连接' })).toBeInTheDocument()
  })

  it('安装 PostgreSQL 只跳转 Docker 应用页签，不调用安装接口', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /db/instances': () => ({
        items: [{ engine: 'mysql', label: 'MySQL', present: true, running: true, version: '8.0.36' }],
      }),
      'GET /db/connections': () => ({ items: [] }),
    })
    fake.renderPage()
    await rowFor('appdb')
    const before = fake.calls.length
    await user.click(screen.getByRole('tab', { name: 'PgSQL' }))
    await user.click(await screen.findByRole('link', { name: '安装 PostgreSQL（Docker 应用）' }))
    await waitFor(() => expect(locationText()).toBe('/containers?tab=apps'))
    expect(fake.calls.length).toBe(before)
  })
})

/* ---------------- 数据库工具栏 ---------------- */

describe('数据库工具栏', () => {
  it('显示添加数据库、管理员密码、远程数据库、同步数据库、备份管理', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const toolbar = screen.getByRole('group', { name: '数据库操作' })
    expect(within(toolbar).getByRole('button', { name: '添加数据库' })).toBeInTheDocument()
    expect(within(toolbar).getByRole('button', { name: '管理员密码' })).toBeInTheDocument()
    expect(within(toolbar).getByRole('button', { name: '远程数据库' })).toBeInTheDocument()
    expect(within(toolbar).getByRole('button', { name: '同步数据库' })).toBeInTheDocument()
    expect(within(toolbar).getByRole('button', { name: '备份管理' })).toBeInTheDocument()
  })

  it('管理员密码切到用户分段', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    await user.click(screen.getByRole('button', { name: '管理员密码' }))
    await waitFor(() => expect(locationText()).toBe('/databases?tab=users'))
    expect(await screen.findByText('appuser')).toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: '改密' }).length).toBeGreaterThan(0)
  })

  it('备份管理切到备份分段', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    await user.click(screen.getByRole('button', { name: '备份管理' }))
    await waitFor(() => expect(locationText()).toBe('/databases?tab=backups'))
    expect(await screen.findByText('先选一个数据库')).toBeInTheDocument()
  })

  it('远程数据库打开连接对话框', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const { dialog } = await openConnections()
    expect(within(dialog).getByText('应用库')).toBeInTheDocument()
  })

  it('同步数据库刷新查询并显示同步中', async () => {
    const user = userEvent.setup()
    let calls = 0
    let release: (() => void) | null = null
    const fake = setup({
      'GET /db/local/databases': () => {
        calls += 1
        if (calls === 1) return { items: clone(DATABASES), engine: 'mysql' }
        return new Promise((resolve) => {
          release = () => resolve({ items: clone(DATABASES), engine: 'mysql' })
        })
      },
    })
    fake.renderPage()
    await rowFor('appdb')
    await user.click(screen.getByRole('button', { name: '同步数据库' }))
    const syncing = await screen.findByRole('button', { name: '同步中…' })
    expect(syncing).toBeDisabled()
    expect(release).not.toBeNull()
    release!()
    await waitFor(() => expect(screen.getByRole('button', { name: '同步数据库' })).toBeEnabled())
    expect(
      fake.calls.filter((call) => call.method === 'GET' && call.path === '/db/local/databases').length,
    ).toBe(2)
  })
})

/* ---------------- 数据库表格与移动端 ---------------- */

describe('数据库表格', () => {
  it('桌面表格有数据库名/大小/位置/操作列，并说明口令不回显', async () => {
    const fake = setup()
    fake.renderPage()
    const row = await rowFor('appdb')
    expect(screen.getByRole('columnheader', { name: '数据库名' })).toBeInTheDocument()
    expect(screen.getByRole('columnheader', { name: '大小' })).toBeInTheDocument()
    expect(screen.getByRole('columnheader', { name: '位置' })).toBeInTheDocument()
    expect(screen.getByRole('columnheader', { name: '操作' })).toBeInTheDocument()
    expect(within(row).getByText('本机')).toBeInTheDocument()
    expect(within(row).getByText('MySQL')).toBeInTheDocument()
    expect(screen.getByText(/口令不回显，用户管理见「用户」分段/)).toBeInTheDocument()
    expect(screen.queryByRole('columnheader', { name: /用户名/ })).toBeNull()
    expect(screen.queryByRole('columnheader', { name: /密码/ })).toBeNull()
  })

  it('远程连接的位置列显示连接名与引擎', async () => {
    const fake = setup()
    fake.renderPage('/databases?connection=d_app&tab=databases')
    const row = await rowFor('appdb')
    expect(within(row).getByText('远程')).toBeInTheDocument()
    expect(within(row).getByText('应用库（MySQL）')).toBeInTheDocument()
  })

  it('窄屏卡片列表：名称、大小、位置与行内操作', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const cards = screen.getByLabelText('数据库列表')
    expect(within(cards).getByText('appdb')).toBeInTheDocument()
    expect(within(cards).getByText('1.0 MB')).toBeInTheDocument()
    expect(within(cards).getAllByText('本机').length).toBeGreaterThan(0)
    expect(within(cards).getAllByText('MySQL').length).toBeGreaterThan(0)
    expect(within(cards).getAllByRole('button', { name: '备份' }).length).toBe(DATABASES.length)
    expect(within(cards).getAllByRole('button', { name: '删除' }).length).toBe(DATABASES.length)
  })

  it('空连接：暂无数据 + 添加数据库入口', async () => {
    const user = userEvent.setup()
    const fake = setup({ 'GET /db/local/databases': () => ({ items: [], engine: 'mysql' }) })
    fake.renderPage()
    expect(await screen.findByText('暂无数据')).toBeInTheDocument()
    const addButtons = screen.getAllByRole('button', { name: '添加数据库' })
    expect(addButtons.length).toBeGreaterThan(0)
    await user.click(addButtons[0])
    expect(await screen.findByRole('dialog', { name: '新建数据库' })).toBeInTheDocument()
  })
})

/* ---------------- 数据库分段 ---------------- */

describe('数据库分段', () => {
  it('新建：前端校验库名，成功后按引擎发送 charset', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    await user.click(screen.getByRole('button', { name: '添加数据库' }))
    const dialog = await screen.findByRole('dialog', { name: '新建数据库' })
    expect(within(dialog).getByLabelText('字符集')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '创建' }))
    expect(within(dialog).getByText('库名不能为空')).toBeInTheDocument()
    await user.type(within(dialog).getByLabelText('库名'), 'bad-name')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))
    expect(within(dialog).getByText(/不含连字符/)).toBeInTheDocument()
    expect(runPosts(fake.calls, 'db_create')).toHaveLength(0)

    await user.clear(within(dialog).getByLabelText('库名'))
    await user.type(within(dialog).getByLabelText('库名'), 'newdb')
    await user.selectOptions(within(dialog).getByLabelText('字符集'), 'utf8mb4_unicode_ci')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_create')).toHaveLength(1))
    expectDefaultTimeout(fake.calls, 'db_create')
    expect(runPosts(fake.calls, 'db_create')[0]).toEqual({
      params: {
        engine: 'mysql',
        connection: 'local',
        database: 'newdb',
        charset: 'utf8mb4_unicode_ci',
      },
      dry_run: false,
    })
    expect(env.toast.success).toHaveBeenCalledWith('数据库 newdb 已创建')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '新建数据库' })).toBeNull())
  })

  it('PostgreSQL：没有字符集字段，库名拒绝大写，发送不带 charset', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?connection=d_pg&tab=databases')
    await rowFor('appdb')
    await user.click(screen.getByRole('button', { name: '添加数据库' }))
    const dialog = await screen.findByRole('dialog', { name: '新建数据库' })
    expect(within(dialog).queryByLabelText('字符集')).toBeNull()
    expect(within(dialog).getAllByText(/PostgreSQL 没有字符集概念/).length).toBeGreaterThan(0)
    await user.type(within(dialog).getByLabelText('库名'), 'UpperDb')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))
    expect(within(dialog).getByText(/只能用小写/)).toBeInTheDocument()
    await user.clear(within(dialog).getByLabelText('库名'))
    await user.type(within(dialog).getByLabelText('库名'), 'lowerdb')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_create')).toHaveLength(1))
    expectDefaultTimeout(fake.calls, 'db_create')
    const params = runPosts(fake.calls, 'db_create')[0].params
    expect(params).toEqual({
      engine: 'postgres',
      connection: 'd_pg',
      database: 'lowerdb',
    })
    expect(params).not.toHaveProperty('charset')
  })

  it('删除库：必须输入库名；提交 db_drop 参数', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const row = await rowFor('appdb')
    await user.click(within(row).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog', { name: '删除数据库 appdb' })
    expect(within(dialog).getByText(/库内数据会一并删除，不可恢复/)).toBeInTheDocument()
    const submit = within(dialog).getByRole('button', { name: '删除数据库' })
    expect(submit).toBeDisabled()
    await user.type(within(dialog).getByLabelText('输入确认'), 'appdb')
    await user.click(submit)
    await waitFor(() => expect(runPosts(fake.calls, 'db_drop')).toHaveLength(1))
    expectDefaultTimeout(fake.calls, 'db_drop')
    expect(runPosts(fake.calls, 'db_drop')[0].params).toEqual({
      engine: 'mysql',
      connection: 'local',
      database: 'appdb',
    })
    expect(env.toast.success).toHaveBeenCalledWith('数据库 appdb 已删除')
  })

  it('备份：默认文件名带时间戳与引擎后缀；成功后切到备份分段并高亮', async () => {
    const user = userEvent.setup()
    let dumped = ''
    const dumpRun = staged('db_dump')
    const fake = setup({
      'POST /playbooks/db_dump/run': (call) => {
        const params = (call.body as { params?: Record<string, string> })?.params
        if (params?.dump_file) dumped = params.dump_file
        return dumpRun()
      },
      'GET /db/local/backups': () => ({
        items: dumped ? [{ file: dumped, bytes: 2048, created_at: 1764000000 }] : [],
        engine: 'mysql',
      }),
    })
    fake.renderPage()
    const row = await rowFor('appdb')
    await user.click(within(row).getByRole('button', { name: '备份' }))
    const dialog = await screen.findByRole('dialog', { name: '备份数据库 appdb' })
    expect(within(dialog).getByText(/MySQL 备份是未压缩的 SQL/)).toBeInTheDocument()
    const input = within(dialog).getByLabelText('文件名') as HTMLInputElement
    expect(input.value).toMatch(/^appdb-\d{8}-\d{6}\.sql$/)
    const file = input.value
    await user.click(within(dialog).getByRole('button', { name: '备份' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_dump')).toHaveLength(2))
    /* 预演与执行两步都必须关掉客户端超时；否则大库导出会先被前端 abort。 */
    expectNoClientTimeout(fake.calls, 'db_dump')
    expect(runPosts(fake.calls, 'db_dump')[0]).toEqual({
      params: { engine: 'mysql', connection: 'local', database: 'appdb', dump_file: file },
      dry_run: true,
    })
    expect(runPosts(fake.calls, 'db_dump')[1]).toEqual({
      params: { engine: 'mysql', connection: 'local', database: 'appdb', dump_file: file },
      dry_run: false,
    })
    await waitFor(() => expect(locationText()).toBe('/databases?tab=backups'))
    expect(await screen.findByText('刚导出')).toBeInTheDocument()
    const call = fake.calls.find(
      (item) => item.method === 'GET' && item.path === '/db/local/backups',
    )
    expect(call?.query).toMatchObject({ engine: 'mysql', database: 'appdb' })
  })

  it('备份文件名后缀不匹配时提示，不发请求', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const row = await rowFor('appdb')
    await user.click(within(row).getByRole('button', { name: '备份' }))
    const dialog = await screen.findByRole('dialog', { name: '备份数据库 appdb' })
    const input = within(dialog).getByLabelText('文件名')
    await user.clear(input)
    await user.type(input, 'dump.txt')
    await user.click(within(dialog).getByRole('button', { name: '备份' }))
    expect(within(dialog).getByText(/应以 \.sql 结尾/)).toBeInTheDocument()
    expect(runPosts(fake.calls, 'db_dump')).toHaveLength(0)
  })

  it('PostgreSQL 备份：默认 .dump，说明是自定义格式', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?connection=d_pg&tab=databases')
    const row = await rowFor('appdb')
    await user.click(within(row).getByRole('button', { name: '备份' }))
    const dialog = await screen.findByRole('dialog', { name: '备份数据库 appdb' })
    expect(within(dialog).getByText(/PostgreSQL 使用自定义格式/)).toBeInTheDocument()
    expect(within(dialog).getByText(/文件名以 \.dump 结尾/)).toBeInTheDocument()
    const input = within(dialog).getByLabelText('文件名') as HTMLInputElement
    expect(input.value).toMatch(/^appdb-\d{8}-\d{6}\.dump$/)
  })
})

/* ---------------- 用户分段 ---------------- */

describe('用户分段', () => {
  it('MySQL 用户表有主机列与超级用户标记', async () => {
    const fake = setup()
    fake.renderPage('/databases?tab=users')
    expect(await screen.findByText('appuser')).toBeInTheDocument()
    expect(screen.getByRole('columnheader', { name: '主机' })).toBeInTheDocument()
    expect(screen.getByText('127.0.0.1')).toBeInTheDocument()
    expect(screen.getAllByText('是').length).toBeGreaterThan(0)
    expect(fake.calls.some((call) => call.path === '/db/local/users')).toBe(true)
  })

  it('PG 用户表隐藏主机列', async () => {
    const fake = setup()
    fake.renderPage('/databases?connection=d_pg&tab=users')
    expect(await screen.findByText('pgadmin')).toBeInTheDocument()
    expect(screen.queryByRole('columnheader', { name: '主机' })).toBeNull()
    expect(fake.calls.some((call) => call.path === '/db/d_pg/users')).toBe(true)
  })

  it('新建用户：主机候选、% 警告、create → grant 顺序、口令清空且不进 URL/DOM', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?tab=users')
    await screen.findByText('appuser')
    await user.click(screen.getByRole('button', { name: '新建用户' }))
    const dialog = await screen.findByRole('dialog', { name: '新建用户' })
    const host = within(dialog).getByLabelText('允许从哪连接') as HTMLSelectElement
    expect(Array.from(host.options).map((option) => option.textContent)).toEqual([
      'localhost',
      '127.0.0.1',
      '::1',
      '%',
    ])
    expect(Array.from(host.options).map((option) => option.value)).toEqual([
      'localhost',
      'loopback',
      '::1',
      'any',
    ])
    await user.selectOptions(host, 'any')
    expect(within(dialog).getByText('允许从任何主机连接')).toBeInTheDocument()

    await user.type(within(dialog).getByLabelText('用户名'), 'newuser')
    const pass = within(dialog).getByLabelText('初始口令') as HTMLInputElement
    expect(pass.type).toBe('password')
    await user.type(pass, 'Passw0rdXyz1')
    await user.click(within(dialog).getByRole('checkbox', { name: 'appdb' }))
    await user.selectOptions(within(dialog).getByLabelText('权限模板'), 'read')
    await user.click(within(dialog).getByRole('button', { name: '创建并授权' }))

    await waitFor(() => expect(runPosts(fake.calls, 'db_user_create')).toHaveLength(1))
    await waitFor(() => expect(runPosts(fake.calls, 'db_grant')).toHaveLength(1))
    expectDefaultTimeout(fake.calls, 'db_user_create')
    expectDefaultTimeout(fake.calls, 'db_grant')
    expect(runPosts(fake.calls, 'db_user_create')[0].params).toEqual({
      engine: 'mysql',
      connection: 'local',
      user: 'newuser',
      host: 'any',
      password: 'Passw0rdXyz1',
    })
    expect(runPosts(fake.calls, 'db_grant')[0].params).toEqual({
      engine: 'mysql',
      connection: 'local',
      user: 'newuser',
      host: 'any',
      database: 'appdb',
      privileges: 'select',
    })
    expect(env.toast.success).toHaveBeenCalledTimes(1)
    expect(env.toast.success.mock.calls[0][0]).toContain('已创建并授权 1 个库')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '新建用户' })).toBeNull())

    /* 口令不留在 URL、页面文本、DOM 属性或 toast 里。 */
    expect(locationText()).not.toContain('Passw0rdXyz1')
    expect(document.body.textContent).not.toContain('Passw0rdXyz1')
    expect(document.body.innerHTML).not.toContain('Passw0rdXyz1')
    expect(JSON.stringify(env.toast.success.mock.calls)).not.toContain('Passw0rdXyz1')
    expect(JSON.stringify(env.toast.error.mock.calls)).not.toContain('Passw0rdXyz1')
  })

  it('PG 新建用户没有主机字段，也不发送 host', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?connection=d_pg&tab=users')
    await screen.findByText('pgadmin')
    await user.click(screen.getByRole('button', { name: '新建用户' }))
    const dialog = await screen.findByRole('dialog', { name: '新建用户' })
    expect(within(dialog).queryByLabelText('允许从哪连接')).toBeNull()
    await user.type(within(dialog).getByLabelText('用户名'), 'pguser')
    await user.type(within(dialog).getByLabelText('初始口令'), 'PagingPass1')
    await user.click(within(dialog).getByRole('checkbox', { name: 'appdb' }))
    await user.click(within(dialog).getByRole('button', { name: '创建并授权' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_grant')).toHaveLength(1))
    expectDefaultTimeout(fake.calls, 'db_user_create')
    expectDefaultTimeout(fake.calls, 'db_grant')
    const create = runPosts(fake.calls, 'db_user_create')[0].params
    const grant = runPosts(fake.calls, 'db_grant')[0].params
    expect(create).not.toHaveProperty('host')
    expect(grant).not.toHaveProperty('host')
    expect(grant).toMatchObject({ engine: 'postgres', database: 'appdb' })
  })

  it('创建用户失败：不授权、打开执行报告、提示失败', async () => {
    const user = userEvent.setup()
    const fake = setup({ 'POST /playbooks/db_user_create/run': () => failedRun('db_user_create') })
    fake.renderPage('/databases?tab=users')
    await screen.findByText('appuser')
    await user.click(screen.getByRole('button', { name: '新建用户' }))
    const dialog = await screen.findByRole('dialog', { name: '新建用户' })
    await user.type(within(dialog).getByLabelText('用户名'), 'newuser')
    await user.type(within(dialog).getByLabelText('初始口令'), 'Passw0rdXyz1')
    await user.click(within(dialog).getByRole('checkbox', { name: 'appdb' }))
    await user.click(within(dialog).getByRole('button', { name: '创建并授权' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_user_create')).toHaveLength(1))
    expect(runPosts(fake.calls, 'db_grant')).toHaveLength(0)
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    expect(screen.getByText(/boom-db_user_create/)).toBeInTheDocument()
    expect(env.toast.error).toHaveBeenCalledTimes(1)
    expect(env.toast.error.mock.calls[0][0]).toContain('创建用户失败')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '新建用户' })).toBeNull())
  })

  it('授权失败：用户已创建，报告说明部分成功；不再继续余下的库', async () => {
    const user = userEvent.setup()
    const fake = setup({ 'POST /playbooks/db_grant/run': () => failedRun('db_grant') })
    fake.renderPage('/databases?tab=users')
    await screen.findByText('appuser')
    await user.click(screen.getByRole('button', { name: '新建用户' }))
    const dialog = await screen.findByRole('dialog', { name: '新建用户' })
    await user.type(within(dialog).getByLabelText('用户名'), 'newuser')
    await user.type(within(dialog).getByLabelText('初始口令'), 'Passw0rdXyz1')
    await user.click(within(dialog).getByRole('checkbox', { name: 'appdb' }))
    await user.click(within(dialog).getByRole('checkbox', { name: 'logs' }))
    await user.click(within(dialog).getByRole('button', { name: '创建并授权' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_grant')).toHaveLength(1))
    expect(runPosts(fake.calls, 'db_user_create')).toHaveLength(1)
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    expect(env.toast.error).toHaveBeenCalledTimes(1)
    expect(String(env.toast.error.mock.calls[0][0])).toContain('已创建')
    expect(String(env.toast.error.mock.calls[0][0])).toContain('授权')
  })

  it('改密：两次不一致就地提示；成功后提示口令不会再次显示', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?tab=users')
    const row = await rowFor('appuser')
    await user.click(within(row).getByRole('button', { name: '改密' }))
    const dialog = await screen.findByRole('dialog', { name: '修改口令：appuser' })
    await user.type(within(dialog).getByLabelText('新口令'), 'ChangedPass1')
    await user.type(within(dialog).getByLabelText('确认新口令'), 'OtherPass1')
    await user.click(within(dialog).getByRole('button', { name: '修改口令' }))
    expect(within(dialog).getByText('两次输入的口令不一致')).toBeInTheDocument()
    expect(runPosts(fake.calls, 'db_user_password')).toHaveLength(0)

    await user.clear(within(dialog).getByLabelText('确认新口令'))
    await user.type(within(dialog).getByLabelText('确认新口令'), 'ChangedPass1')
    await user.click(within(dialog).getByRole('button', { name: '修改口令' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_user_password')).toHaveLength(1))
    expectDefaultTimeout(fake.calls, 'db_user_password')
    expect(runPosts(fake.calls, 'db_user_password')[0].params).toEqual({
      engine: 'mysql',
      connection: 'local',
      user: 'appuser',
      host: 'localhost',
      password: 'ChangedPass1',
    })
    expect(String(env.toast.success.mock.calls[0][0])).toContain('不会再次显示')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '修改口令：appuser' })).toBeNull())
  })

  it('删除用户：输入用户名；MySQL 带上该行的 host 映射', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?tab=users')
    const row = await rowFor('root')
    await user.click(within(row).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog', { name: '删除用户 root' })
    expect(within(dialog).getByText(/DROP USER/)).toBeInTheDocument()
    await user.type(within(dialog).getByLabelText('输入确认'), 'root')
    await user.click(within(dialog).getByRole('button', { name: '删除用户' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_user_drop')).toHaveLength(1))
    expectDefaultTimeout(fake.calls, 'db_user_drop')
    expect(runPosts(fake.calls, 'db_user_drop')[0].params).toEqual({
      engine: 'mysql',
      connection: 'local',
      user: 'root',
      host: 'loopback',
    })
  })

  it('::1 用户可改密/删除，host 参数映射为 ::1', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /db/local/users': () => ({
        items: [{ name: 'v6user', host: '::1', superuser: false }],
        engine: 'mysql',
      }),
    })
    fake.renderPage('/databases?tab=users')
    const row = await rowFor('v6user')
    expect(within(row).getByText('::1')).toBeInTheDocument()
    expect(within(row).getByRole('button', { name: '改密' })).toBeEnabled()
    expect(within(row).getByRole('button', { name: '删除' })).toBeEnabled()

    await user.click(within(row).getByRole('button', { name: '改密' }))
    const change = await screen.findByRole('dialog', { name: '修改口令：v6user' })
    await user.type(within(change).getByLabelText('新口令'), 'ChangedPass1')
    await user.type(within(change).getByLabelText('确认新口令'), 'ChangedPass1')
    await user.click(within(change).getByRole('button', { name: '修改口令' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_user_password')).toHaveLength(1))
    expect(runPosts(fake.calls, 'db_user_password')[0].params).toMatchObject({
      user: 'v6user',
      host: '::1',
    })

    const dropRow = await rowFor('v6user')
    await user.click(within(dropRow).getByRole('button', { name: '删除' }))
    const drop = await screen.findByRole('dialog', { name: '删除用户 v6user' })
    await user.type(within(drop).getByLabelText('输入确认'), 'v6user')
    await user.click(within(drop).getByRole('button', { name: '删除用户' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_user_drop')).toHaveLength(1))
    expect(runPosts(fake.calls, 'db_user_drop')[0].params).toMatchObject({
      user: 'v6user',
      host: '::1',
    })
  })

  it('无法映射的 MySQL host 禁用改密/删除并说明原因', async () => {
    const fake = setup({
      'GET /db/local/users': () => ({
        items: [{ name: 'weird', host: '10.0.0.7', superuser: false }],
        engine: 'mysql',
      }),
    })
    fake.renderPage('/databases?tab=users')
    const row = await rowFor('weird')
    expect(within(row).getByRole('button', { name: '改密' })).toBeDisabled()
    expect(within(row).getByRole('button', { name: '删除' })).toBeDisabled()
    expect(row.textContent).toBeTruthy()
  })
})

/* ---------------- 备份分段 ---------------- */

describe('备份分段', () => {
  it('没选库不请求备份清单', async () => {
    const fake = setup()
    fake.renderPage('/databases?tab=backups')
    expect(await screen.findByText('先选一个数据库')).toBeInTheDocument()
    expect(fake.calls.some((call) => call.path.endsWith('/backups'))).toBe(false)
  })

  it('选库后列出文件/大小/时间，并按 engine+database 请求', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    expect(await screen.findByText('appdb-20261123-101500.sql')).toBeInTheDocument()
    expect(screen.getByText('2.0 KB')).toBeInTheDocument()
    const call = fake.calls.find(
      (item) => item.method === 'GET' && item.path === '/db/local/backups',
    )
    expect(call?.query).toMatchObject({ engine: 'mysql', database: 'appdb' })
  })

  it('空态：还没有备份 + 去数据库分段备份', async () => {
    const user = userEvent.setup()
    const fake = setup({ 'GET /db/local/backups': () => ({ items: [], engine: 'mysql' }) })
    fake.renderPage('/databases?tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    expect(await screen.findByText('还没有备份')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '去数据库分段备份' }))
    await waitFor(() => expect(locationText()).toBe('/databases'))
    await rowFor('appdb')
  })

  it('恢复：确认后预演→执行，参数是 dump_file + clean:false', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    const row = await rowFor('appdb-20261123-101500.sql')
    await user.click(within(row).getByRole('button', { name: '恢复' }))
    const dialog = await screen.findByRole('dialog', { name: /恢复 appdb/ })
    expect(within(dialog).getByText(/只替换备份归档里已有的对象，不会清空备份之外的表/)).toBeInTheDocument()
    expect(within(dialog).getByText(/MySQL 不支持 clean：恢复前不会先删除已有对象/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '恢复' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_restore')).toHaveLength(2))
    /* 预演与执行两步都必须关掉客户端超时；否则大库恢复会先被前端 abort。 */
    expectNoClientTimeout(fake.calls, 'db_restore')
    expect(runPosts(fake.calls, 'db_restore')[0]).toEqual({
      params: {
        engine: 'mysql',
        connection: 'local',
        database: 'appdb',
        dump_file: 'appdb-20261123-101500.sql',
        clean: 'false',
      },
      dry_run: true,
    })
    expect(runPosts(fake.calls, 'db_restore')[1].dry_run).toBe(false)
    expect(env.toast.success).toHaveBeenCalled()
  })

  it('PostgreSQL 恢复：说明 clean 只对归档内对象 DROP/CREATE，参数 clean:false', async () => {
    const user = userEvent.setup()
    const dump = { file: 'appdb-20261123-101500.dump', bytes: 4096, created_at: 1764000000 }
    const fake = setup({ 'GET /db/d_pg/backups': () => ({ items: [dump], engine: 'postgres' }) })
    fake.renderPage('/databases?connection=d_pg&tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    const row = await rowFor(dump.file)
    await user.click(within(row).getByRole('button', { name: '恢复' }))
    const dialog = await screen.findByRole('dialog', { name: /恢复 appdb/ })
    expect(within(dialog).getByText(/只替换备份归档里已有的对象，不会清空备份之外的表/)).toBeInTheDocument()
    expect(within(dialog).getByText(/clean 只对归档内对象做 DROP\/CREATE/)).toBeInTheDocument()
    expect(within(dialog).queryByText(/MySQL 不支持 clean/)).not.toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '恢复' }))
    await waitFor(() => expect(runPosts(fake.calls, 'db_restore')).toHaveLength(2))
    expectNoClientTimeout(fake.calls, 'db_restore')
    expect(runPosts(fake.calls, 'db_restore')[0]).toEqual({
      params: {
        engine: 'postgres',
        connection: 'd_pg',
        database: 'appdb',
        dump_file: dump.file,
        clean: 'false',
      },
      dry_run: true,
    })
    expect(runPosts(fake.calls, 'db_restore')[1].dry_run).toBe(false)
  })

  it('恢复失败：显示失败步骤并打开报告', async () => {
    const user = userEvent.setup()
    const fake = setup({ 'POST /playbooks/db_restore/run': staged('db_restore', { runFail: true }) })
    fake.renderPage('/databases?tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    const row = await rowFor('appdb-20261123-101500.sql')
    await user.click(within(row).getByRole('button', { name: '恢复' }))
    await user.click(
      within(await screen.findByRole('dialog', { name: /恢复 appdb/ })).getByRole('button', { name: '恢复' }),
    )
    expect(await screen.findAllByText(/恢复失败/)).not.toHaveLength(0)
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
  })

  it('删除备份：输入文件名，DELETE 后端接口带 engine/database 与 confirm，成功后刷新', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    const row = await rowFor('appdb-20261123-101500.sql')
    await user.click(within(row).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog', { name: '删除备份 appdb-20261123-101500.sql' })
    await user.type(within(dialog).getByLabelText('输入确认'), 'appdb-20261123-101500.sql')
    await user.click(within(dialog).getByRole('button', { name: '删除备份' }))
    await waitFor(() =>
      expect(
        fake.calls.filter(
          (call) => call.method === 'DELETE' && call.path === '/db/local/backups/appdb-20261123-101500.sql',
        ),
      ).toHaveLength(1),
    )
    const del = fake.calls.find(
      (call) => call.method === 'DELETE' && call.path === '/db/local/backups/appdb-20261123-101500.sql',
    )
    expect(del?.query).toEqual({ engine: 'mysql', database: 'appdb' })
    expect(del?.body).toEqual({ confirm: 'appdb-20261123-101500.sql' })
    expect(fake.calls.some((call) => call.path === '/files')).toBe(false)
    expect(env.toast.success).toHaveBeenCalled()
    await waitFor(() =>
      expect(fake.calls.filter((call) => call.method === 'GET' && call.path === '/db/local/backups')).toHaveLength(2),
    )
  })

  it('删除备份失败：显示后端原文', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'DELETE /db/local/backups/appdb-20261123-101500.sql': () => {
        throw new ApiError({
          kind: 'http',
          status: 400,
          message: '`appdb-20261123-101500.sql` 不是合法的备份文件名',
          hint: '只接受 basename',
        })
      },
    })
    fake.renderPage('/databases?tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    const row = await rowFor('appdb-20261123-101500.sql')
    await user.click(within(row).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog', { name: '删除备份 appdb-20261123-101500.sql' })
    await user.type(within(dialog).getByLabelText('输入确认'), 'appdb-20261123-101500.sql')
    await user.click(within(dialog).getByRole('button', { name: '删除备份' }))
    await waitFor(() => expect(env.toast.error).toHaveBeenCalled())
    expect(String(env.toast.error.mock.calls[0][0])).toContain('不是合法的备份文件名')
    expect(String(env.toast.error.mock.calls[0][0])).toContain('只接受 basename')
  })
})

/* ---------------- 备份完整性校验 ---------------- */

describe('备份完整性校验', () => {
  it('MySQL：POST verify 带 engine/database 与 45s 超时；成功显示已校验与「仅校验非空」', async () => {
    const user = userEvent.setup()
    const file = 'appdb-20261123-101500.sql'
    const fake = setup({
      'GET /db/local/backups': () => ({
        items: [{ file, bytes: 2048, created_at: 1764000000 }],
        engine: 'mysql',
      }),
      ['POST /db/local/backups/' + file + '/verify']: (call) => {
        expect(call.query).toEqual({ engine: 'mysql', database: 'appdb' })
        expect(call.options).toEqual({ query: { engine: 'mysql', database: 'appdb' }, timeoutMs: 45_000 })
        expect(call.body).toBeUndefined()
        return { ok: true, file, bytes: 2048, engine: 'mysql', note: '仅校验非空，未连接数据库' }
      },
    })
    fake.renderPage('/databases?tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    await screen.findByText(file)

    expect(screen.getByText(/MySQL \.sql 备份仅校验非空/)).toBeInTheDocument()
    const row = await rowFor(file)
    await user.click(within(row).getByRole('button', { name: '校验 ' + file }))

    const badge = await within(row).findByText('已校验')
    expect(badge).toHaveAttribute('data-variant', 'ok')
    expect(badge).toHaveAttribute('title', '已校验：仅校验非空，未连接数据库')
    expect(fake.calls.filter((call) => call.method === 'POST' && call.path.endsWith('/verify'))).toHaveLength(1)
    expect(runPosts(fake.calls, 'db_restore')).toHaveLength(0)
    expect(fake.calls.some((call) => call.method === 'DELETE')).toBe(false)
  })

  it('PostgreSQL：engine/database 参数正确；pg_restore 不可用显示校验失败与 note', async () => {
    const user = userEvent.setup()
    const file = 'appdb-20261123-101500.dump'
    const note = 'pg_restore 不可用或归档不可读'
    const fake = setup({
      'GET /db/d_pg/backups': () => ({
        items: [{ file, bytes: 4096, created_at: 1764000000 }],
        engine: 'postgres',
      }),
      ['POST /db/d_pg/backups/' + file + '/verify']: (call) => {
        expect(call.query).toEqual({ engine: 'postgres', database: 'appdb' })
        return { ok: false, file, bytes: 4096, engine: 'postgres', note }
      },
    })
    fake.renderPage('/databases?connection=d_pg&tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    const row = await rowFor(file)
    await user.click(within(row).getByRole('button', { name: '校验 ' + file }))

    const badge = await within(row).findByText('校验失败')
    expect(badge).toHaveAttribute('data-variant', 'danger')
    expect(badge).toHaveAttribute('title', note)
    expect(await screen.findByText(note)).toBeInTheDocument()
    expect(screen.getByText(/PostgreSQL \.dump 用 pg_restore --list/)).toBeInTheDocument()
    expect(runPosts(fake.calls, 'db_restore')).toHaveLength(0)
    expect(fake.calls.some((call) => call.method === 'DELETE')).toBe(false)
  })

  it('校验中：按钮 busy 并显示 Loader，连点只发一次', async () => {
    const user = userEvent.setup()
    const file = 'appdb-20261123-101500.sql'
    const gate = deferred<unknown>()
    const fake = setup({
      ['POST /db/local/backups/' + file + '/verify']: () => gate.promise,
    })
    fake.renderPage('/databases?tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    const row = await rowFor(file)
    const button = within(row).getByRole('button', { name: '校验 ' + file })
    await user.click(button)

    await waitFor(() => expect(button).toBeDisabled())
    expect(button).toHaveAttribute('aria-busy', 'true')
    expect(button.querySelector('.animate-spin')).not.toBeNull()
    await user.click(button)
    expect(fake.calls.filter((call) => call.method === 'POST' && call.path.endsWith('/verify'))).toHaveLength(1)

    gate.resolve({ ok: true, file, bytes: 2048, engine: 'mysql', note: '' })
    await within(row).findByText('已校验')
    expect(button).not.toHaveAttribute('aria-busy')
  })

  it('校验请求抛错：errorText 显示在校验失败与 Alert，不触发恢复/删除', async () => {
    const user = userEvent.setup()
    const file = 'appdb-20261123-101500.sql'
    const fake = setup({
      ['POST /db/local/backups/' + file + '/verify']: () => {
        throw new ApiError({ kind: 'http', status: 503, message: '校验工具不可用', hint: '校验失败' })
      },
    })
    fake.renderPage('/databases?tab=backups')
    await screen.findByText('先选一个数据库')
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(screen.getByLabelText('备份数据库'), 'appdb')
    const row = await rowFor(file)
    await user.click(within(row).getByRole('button', { name: '校验 ' + file }))

    expect(await within(row).findByText('校验失败')).toHaveAttribute(
      'title',
      '校验工具不可用（校验失败）',
    )
    expect(await screen.findByText('校验工具不可用（校验失败）')).toBeInTheDocument()
    expect(runPosts(fake.calls, 'db_restore')).toHaveLength(0)
    expect(fake.calls.some((call) => call.method === 'DELETE')).toBe(false)
  })
})

/* ---------------- 连接管理 ---------------- */

describe('连接管理', () => {
  it('列表显示名称/引擎/地址/用户/口令标记', async () => {
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const { dialog } = await openConnections()
    expect(within(dialog).getByText('应用库')).toBeInTheDocument()
    expect(within(dialog).getByText('10.0.0.5:3306')).toBeInTheDocument()
    expect(within(dialog).getAllByText('已保存').length).toBe(1)
    const pgRow = within(dialog).getByText('报表库').closest('tr') as HTMLElement
    expect(within(pgRow).getByText('/var/run/postgresql')).toBeInTheDocument()
    expect(within(pgRow).getAllByText('—').length).toBeGreaterThan(0)
  })

  it('探测成功显示版本', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const { dialog } = await openConnections()
    const row = within(dialog).getByText('应用库').closest('tr') as HTMLElement
    await user.click(within(row).getByRole('button', { name: '探测' }))
    await waitFor(() =>
      expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/db/connections/d_app/probe')).toBe(true),
    )
    const probeCall = fake.calls.find((call) => call.method === 'POST' && call.path === '/db/connections/d_app/probe')
    expect(probeCall?.options).toEqual({ timeoutMs: 0 })
    expect(await within(row).findByText('版本 8.0.36')).toBeInTheDocument()
    expect(env.toast.success).toHaveBeenCalledWith('连接可用：8.0.36')
  })

  it('探测失败按 auth / unavailable 分类显示', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'POST /db/connections/d_app/probe': () => {
        throw apiError('auth', '数据库认证失败', '检查连接凭证')
      },
      'POST /db/connections/d_pg/probe': () => {
        throw apiError('unavailable', '数据库不可用', '确认服务在运行')
      },
    })
    fake.renderPage()
    await rowFor('appdb')
    const { dialog } = await openConnections()
    const appRow = within(dialog).getByText('应用库').closest('tr') as HTMLElement
    await user.click(within(appRow).getByRole('button', { name: '探测' }))
    expect(await within(appRow).findByText(/认证失败/)).toBeInTheDocument()
    const pgRow = within(dialog).getByText('报表库').closest('tr') as HTMLElement
    await user.click(within(pgRow).getByRole('button', { name: '探测' }))
    expect(await within(pgRow).findByText(/服务没启动或连不上/)).toBeInTheDocument()
    expect(
      fake.calls.find((call) => call.method === 'POST' && call.path === '/db/connections/d_pg/probe')?.options,
    ).toEqual({ timeoutMs: 0 })
    expect(env.toast.error).toHaveBeenCalledTimes(2)
  })

  it('新建连接：请求体含口令字段，成功后回到列表', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const { dialog } = await openConnections()
    await user.click(within(dialog).getByRole('button', { name: '新建连接' }))
    const form = await screen.findByRole('dialog', { name: '新建连接' })
    await user.type(within(form).getByLabelText('名称'), '备份库')
    await user.clear(within(form).getByLabelText('主机'))
    await user.type(within(form).getByLabelText('主机'), 'db.example')
    await user.clear(within(form).getByLabelText('端口'))
    await user.type(within(form).getByLabelText('端口'), '3307')
    await user.clear(within(form).getByLabelText('用户名'))
    await user.type(within(form).getByLabelText('用户名'), 'backup')
    await user.type(within(form).getByLabelText('口令'), 'ConnPass123')
    await user.click(within(form).getByRole('button', { name: '创建连接' }))
    await waitFor(() =>
      expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/db/connections')).toBe(true),
    )
    const post = fake.calls.find((call) => call.method === 'POST' && call.path === '/db/connections')
    expect(post?.options).toBeUndefined()
    expect(post?.body).toEqual({
      engine: 'mysql',
      name: '备份库',
      host: 'db.example',
      port: 3307,
      username: 'backup',
      password: 'ConnPass123',
    })
    expect(env.toast.success).toHaveBeenCalledWith('连接已创建')
    expect(await screen.findByRole('dialog', { name: '数据库连接' })).toBeInTheDocument()
  })

  it('编辑留空口令：PUT 不发送口令字段；地址字段预填', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const { dialog } = await openConnections()
    const row = within(dialog).getByText('应用库').closest('tr') as HTMLElement
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const form = await screen.findByRole('dialog', { name: '编辑连接' })
    expect((within(form).getByLabelText('名称') as HTMLInputElement).value).toBe('应用库')
    expect((within(form).getByLabelText('口令') as HTMLInputElement).getAttribute('placeholder')).toContain(
      '留空沿用已保存的口令',
    )
    await user.clear(within(form).getByLabelText('名称'))
    await user.type(within(form).getByLabelText('名称'), '应用库2')
    await user.click(within(form).getByRole('button', { name: '保存修改' }))
    await waitFor(() =>
      expect(fake.calls.some((call) => call.method === 'PUT' && call.path === '/db/connections/d_app')).toBe(true),
    )
    const put = fake.calls.find((call) => call.method === 'PUT' && call.path === '/db/connections/d_app')
    const body = put?.body as Record<string, unknown>
    expect(body.name).toBe('应用库2')
    expect(body).not.toHaveProperty('password')
    expect(env.toast.success).toHaveBeenCalledWith('连接已更新')
  })

  it('删除连接：确认文案说明不影响数据库本身', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const { dialog } = await openConnections()
    const row = within(dialog).getByText('应用库').closest('tr') as HTMLElement
    await user.click(within(row).getByRole('button', { name: '删除' }))
    const confirm = await screen.findByRole('dialog', { name: '删除连接 应用库' })
    expect(within(confirm).getByText(/不影响数据库本身/)).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '删除连接' }))
    await waitFor(() =>
      expect(
        fake.calls.some((call) => call.method === 'DELETE' && call.path === '/db/connections/d_app'),
      ).toBe(true),
    )
    expect(env.toast.success).toHaveBeenCalledWith('连接已删除')
  })

  it('端口越界与必填就地提示，不发请求', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await rowFor('appdb')
    const { dialog } = await openConnections()
    await user.click(within(dialog).getByRole('button', { name: '新建连接' }))
    const form = await screen.findByRole('dialog', { name: '新建连接' })
    await user.click(within(form).getByRole('button', { name: '创建连接' }))
    expect(within(form).getByText('名称不能为空')).toBeInTheDocument()
    await user.type(within(form).getByLabelText('名称'), 'x')
    await user.clear(within(form).getByLabelText('端口'))
    await user.type(within(form).getByLabelText('端口'), '70000')
    await user.click(within(form).getByRole('button', { name: '创建连接' }))
    expect(within(form).getByText(/1 到 65535/)).toBeInTheDocument()
    expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/db/connections')).toBe(false)
  })
})

/* ---------------- 诊断分段 ---------------- */

describe('诊断分段', () => {
  it('深链 tab=diagnostics 展示状态卡与进程表；窄屏进程卡片同时在 DOM 里', async () => {
    const fake = setup()
    fake.renderPage('/databases?tab=diagnostics')

    expect(await screen.findByText('8.0.36')).toBeInTheDocument()
    expect(screen.getByText('运行时长')).toBeInTheDocument()
    expect(screen.getByText('1 天 1 小时')).toBeInTheDocument()
    expect(screen.getByText('连接 / 上限')).toBeInTheDocument()
    expect(screen.getByText('7 / 151')).toBeInTheDocument()
    expect(screen.getByText('活跃线程')).toBeInTheDocument()
    expect(screen.getByText('QPS')).toBeInTheDocument()
    expect(screen.getByText('5.25')).toBeInTheDocument()
    expect(screen.getByText('98.8%')).toBeInTheDocument()
    expect(screen.getByText('慢查询')).toBeInTheDocument()

    const row = await rowFor('12')
    expect(within(row).getByText('SELECT * FROM users')).toBeInTheDocument()
    const mobile = document.querySelector('[aria-label="数据库进程"]')
    expect(mobile?.className).toContain('max-[959px]:flex')
    expect(locationText()).toBe('/databases?tab=diagnostics')
  })

  it('诊断与进程请求带 engine/limit，使用长请求超时（timeoutMs: 0）', async () => {
    const fake = setup()
    fake.renderPage('/databases?tab=diagnostics')
    await screen.findByText('8.0.36')

    const diagnosticsCall = fake.calls.find((call) => call.path === '/db/local/diagnostics')
    expect(diagnosticsCall?.query).toEqual({ engine: 'mysql' })
    expect(diagnosticsCall?.options).toEqual({ timeoutMs: 0 })

    const processesCall = fake.calls.find((call) => call.path === '/db/local/processes')
    expect(processesCall?.query).toEqual({ engine: 'mysql', limit: 200 })
    expect(processesCall?.options).toEqual({ timeoutMs: 0 })
  })

  it('空读数显示「—」，不伪造 0', async () => {
    const fake = setup({
      'GET /db/local/diagnostics': () =>
        ({
          engine: 'mysql',
          version: '8.0.36',
          uptime_secs: null,
          connections: 0,
          max_connections: null,
          active_sessions: null,
          slow_queries: null,
          qps: null,
          cache_hit_ratio: null,
          counters: {},
        }) as DbDiagnostics,
    })
    fake.renderPage('/databases?tab=diagnostics')

    expect(await screen.findByText('8.0.36')).toBeInTheDocument()
    expect(screen.getByText('0 / —')).toBeInTheDocument()
    expect(screen.getAllByText('—').length).toBeGreaterThan(0)
    expect(screen.queryByText('0.0%')).toBeNull()
  })

  it('诊断失败显示错误，连接设置入口打开现有连接对话框', async () => {
    const fake = setup({
      'GET /db/local/diagnostics': () => {
        throw apiError('unavailable', '数据库不可用', '确认服务在运行')
      },
    })
    fake.renderPage('/databases?tab=diagnostics')

    expect(await screen.findByText('读取数据库诊断失败')).toBeInTheDocument()
    expect(screen.getByText(/数据库不可用/)).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '连接设置' }))
    expect(await screen.findByRole('dialog', { name: '数据库连接' })).toBeInTheDocument()
  })

  it('刷新按钮重新请求进程并替换表格数据', async () => {
    let processCalls = 0
    const fake = setup({
      'GET /db/local/processes': () => {
        processCalls += 1
        return processCalls === 1
          ? { items: [clone(PROCESSES[0])], engine: 'mysql', limit: 200 }
          : { items: [clone(PROCESSES[1])], engine: 'mysql', limit: 200 }
      },
    })
    fake.renderPage('/databases?tab=diagnostics')
    await rowFor('12')

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '刷新' }))
    await rowFor('13')
    expect(screen.queryByText('SELECT * FROM users')).toBeNull()
    expect(
      fake.calls.filter((call) => call.path === '/db/local/processes').length,
    ).toBeGreaterThanOrEqual(2)
  })
})

/* ---------------- C41-03：统一来源与状态 ---------------- */

describe('统一来源', () => {
  it('按本机 / Docker 应用 / 远程连接分组，Docker stopped/missing 如实标注', async () => {
    const fake = setup()
    fake.renderPage('/databases?connection=local&engine=postgres')
    await rowFor('appdb')
    const select = screen.getByLabelText('数据库连接') as HTMLSelectElement
    const groups = Array.from(select.querySelectorAll('optgroup'))
    expect(groups.map((group) => group.label)).toEqual(['本机', 'Docker 应用', '远程连接'])
    expect(
      within(select).getByRole('option', { name: 'PostgreSQL 应用库（Docker 应用）' }),
    ).toBeInTheDocument()
    expect(
      within(select).getByRole('option', {
        name: '旧 PostgreSQL 应用（Docker 应用 · 已停止）',
      }),
    ).toBeInTheDocument()
    expect(
      within(select).getByRole('option', {
        name: '已删除的 PostgreSQL 应用（Docker 应用 · 实例缺失）',
      }),
    ).toBeInTheDocument()
    expect(within(select).getByRole('option', { name: '报表库' })).toBeInTheDocument()
  })

  it('选 Docker 来源用受管 connection_id + engine 请求；位置列显示 Docker 徽标', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?connection=local&engine=postgres')
    await rowFor('appdb')

    await user.selectOptions(screen.getByLabelText('数据库连接'), 'app:pg-one|postgres')
    await waitFor(() =>
      expect(
        fake.calls.some(
          (call) =>
            call.method === 'GET' &&
            call.path === '/db/app%3Apg-one/databases' &&
            (call.query as Record<string, unknown>)?.engine === 'postgres',
        ),
      ).toBe(true),
    )
    await waitFor(() => expect(locationText()).toBe('/databases?connection=app%3Apg-one'))
    const row = await rowFor('appdb')
    expect(within(row).getByText('Docker 应用')).toBeInTheDocument()
    expect(within(row).getByText('PostgreSQL 应用库（PostgreSQL）')).toBeInTheDocument()
    expect(screen.getByText('运行中')).toBeInTheDocument()
  })

  it('Docker stopped/missing 给出可读提示，不伪造 running', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?connection=local&engine=postgres')
    await rowFor('appdb')

    await user.selectOptions(screen.getByLabelText('数据库连接'), 'app:pg-old|postgres')
    expect(
      await screen.findByText(/Docker 应用「pg-old」当前已停止/),
    ).toBeInTheDocument()
    expect(screen.getByText(/不会把状态伪装成运行中/)).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('数据库连接'), 'app:pg-gone|postgres')
    expect(
      await screen.findByText(/Docker 应用「pg-gone」当前实例缺失/),
    ).toBeInTheDocument()
    expect(screen.getByText(/应用实例登记已不存在/)).toBeInTheDocument()
  })

  it('旧 connection=local 书签仍落到本机来源', async () => {
    const fake = setup()
    fake.renderPage('/databases?connection=local')
    await rowFor('appdb')
    expect((screen.getByLabelText('数据库连接') as HTMLSelectElement).value).toBe('local|mysql')
    expect(locationText()).toBe('/databases?connection=local')
  })
})

/* ---------------- C41-03：应用绑定 ---------------- */

describe('应用绑定', () => {
  it('列表展示库/用户/目标/来源/更新时间', async () => {
    const fake = setup()
    fake.renderPage('/databases?tab=bindings')
    const row = await rowFor('appdb')
    expect(within(row).getByText('appuser')).toBeInTheDocument()
    expect(within(row).getByText('站点')).toBeInTheDocument()
    expect(within(row).getByText('example.com')).toBeInTheDocument()
    expect(within(row).getByText('主站订单库')).toBeInTheDocument()
    expect(within(row).getByText('本机')).toBeInTheDocument()
    expect(within(row).getByText('MySQL')).toBeInTheDocument()
    const call = fake.calls.find((item) => item.method === 'GET' && item.path === '/db/bindings')
    expect(call?.query).toMatchObject({ source: 'local:mysql' })
  })

  it('新建绑定：来源固定、库/用户/站点下拉，POST 正确 body', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?tab=bindings')
    await rowFor('appdb')

    await user.click(screen.getByRole('button', { name: '新建绑定' }))
    const dialog = await screen.findByRole('dialog', { name: '新建绑定' })
    expect(within(dialog).getByText(/来源固定为当前选择/)).toBeInTheDocument()

    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(within(dialog).getByLabelText('数据库'), 'appdb')
    await screen.findByRole('option', { name: 'appuser' })
    await user.selectOptions(within(dialog).getByLabelText('用户'), 'appuser')
    await user.selectOptions(within(dialog).getByLabelText('目标类型'), 'site')
    await screen.findByRole('option', { name: 'example.com' })
    await user.selectOptions(within(dialog).getByLabelText('目标站点'), 'example.com')
    await user.type(within(dialog).getByLabelText(/备注/), '新绑定')
    await user.click(within(dialog).getByRole('button', { name: '创建绑定' }))

    await waitFor(() =>
      expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/db/bindings')).toBe(true),
    )
    const post = fake.calls.find((call) => call.method === 'POST' && call.path === '/db/bindings')
    expect(post?.body).toEqual({
      source_id: 'local:mysql',
      database: 'appdb',
      username: 'appuser',
      target_kind: 'site',
      target_id: 'example.com',
      note: '新绑定',
    })
    expect(env.toast.success).toHaveBeenCalledWith('应用绑定已创建')
  })

  it('重复绑定 409 显示可读错误', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'POST /db/bindings': () => {
        throw conflictError('该绑定已存在（来源、库、用户与目标都相同）')
      },
    })
    fake.renderPage('/databases?tab=bindings')
    await rowFor('appdb')
    await user.click(screen.getByRole('button', { name: '新建绑定' }))
    const dialog = await screen.findByRole('dialog', { name: '新建绑定' })
    await screen.findByRole('option', { name: 'appdb' })
    await user.selectOptions(within(dialog).getByLabelText('数据库'), 'appdb')
    await screen.findByRole('option', { name: 'appuser' })
    await user.selectOptions(within(dialog).getByLabelText('用户'), 'appuser')
    await screen.findByRole('option', { name: 'example.com' })
    await user.selectOptions(within(dialog).getByLabelText('目标站点'), 'example.com')
    await user.click(within(dialog).getByRole('button', { name: '创建绑定' }))

    expect(await within(dialog).findByText(/该绑定已存在/)).toBeInTheDocument()
    expect(within(dialog).getByText(/可在列表中编辑目标或备注/)).toBeInTheDocument()
  })

  it('编辑目标/备注走 PATCH', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?tab=bindings')
    const row = await rowFor('appdb')
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog', { name: '编辑绑定' })
    expect(within(dialog).getByText(/只能修改目标与备注/)).toBeInTheDocument()
    await user.clear(within(dialog).getByLabelText(/备注/))
    await user.type(within(dialog).getByLabelText(/备注/), '更新后的备注')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() =>
      expect(
        fake.calls.some((call) => call.method === 'PATCH' && call.path === '/db/bindings/b_1'),
      ).toBe(true),
    )
    const patch = fake.calls.find(
      (call) => call.method === 'PATCH' && call.path === '/db/bindings/b_1',
    )
    expect(jsonBody(patch as Call)).toEqual({
      target_kind: 'site',
      target_id: 'example.com',
      note: '更新后的备注',
    })
    expect(env.toast.success).toHaveBeenCalledWith('绑定已更新')
  })

  it('解除绑定有确认，只删元数据', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage('/databases?tab=bindings')
    const row = await rowFor('logs')
    await user.click(within(row).getByRole('button', { name: '解除绑定' }))
    const confirm = await screen.findByRole('dialog', { name: '解除绑定 logs' })
    expect(within(confirm).getByText(/不会改动数据库、用户或站点配置/)).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '解除绑定' }))
    await waitFor(() =>
      expect(
        fake.calls.some((call) => call.method === 'DELETE' && call.path === '/db/bindings/b_2'),
      ).toBe(true),
    )
    expect(env.toast.success).toHaveBeenCalledWith('绑定已解除')
  })

  it('连接信息模板不含明文口令，口令位置是占位符', async () => {
    const user = userEvent.setup()
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
    const fake = setup()
    fake.renderPage('/databases?tab=bindings')
    const row = await rowFor('appdb')
    await user.click(within(row).getByRole('button', { name: '连接信息' }))
    const dialog = await screen.findByRole('dialog', { name: '连接信息' })
    const template = (within(dialog).getByLabelText('环境变量模板') as HTMLTextAreaElement).value
    expect(template).toContain('DB_HOST=')
    expect(template).toContain('DB_PORT=3306')
    expect(template).toContain('DB_NAME=appdb')
    expect(template).toContain('DB_USER=appuser')
    expect(template).toContain('DB_PASSWORD=__PASSWORD__')
    expect(template).not.toMatch(/password\s*=\s*[^*_]/i)
    expect(within(dialog).getByText(/绑定不保存口令/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '复制' }))
    await waitFor(() => expect(writeText).toHaveBeenCalled())
    expect(String(writeText.mock.calls[0][0])).toContain('DB_PASSWORD=__PASSWORD__')
    expect(env.toast.success).toHaveBeenCalledWith('连接信息已复制（口令为占位符）')
  })

  it('390：绑定卡片列表与按钮可用，表格隐藏且无横向撑开', async () => {
    const fake = setup()
    fake.renderPage('/databases?tab=bindings')
    await rowFor('appdb')
    const cards = screen.getByLabelText('应用绑定列表')
    expect(cards.className).toContain('max-[959px]:flex')
    expect(cards.className).toContain('flex-col')
    for (const button of within(cards).getAllByRole('button')) {
      expect(button.className).toContain('max-[959px]:h-10')
    }
    const select = screen.getByLabelText('数据库连接')
    expect(select.className).toContain('max-w-full')
    expect(screen.getByRole('tab', { name: '应用绑定' })).toBeInTheDocument()
  })
})

/* ---------------- C41-03：绑定守卫 409 ---------------- */

describe('删除被绑定引用', () => {
  it('删除用户 409：显示可读错误并引导到应用绑定页签', async () => {
    const user = userEvent.setup()
    const message = '该用户还有 1 个数据库绑定，请先在数据库页解除绑定或改密'
    const fake = setup({
      'POST /playbooks/db_user_drop/run': () => {
        throw conflictError(message)
      },
    })
    fake.renderPage('/databases?tab=users')
    const row = await rowFor('root')
    await user.click(within(row).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog', { name: '删除用户 root' })
    await user.type(within(dialog).getByLabelText('输入确认'), 'root')
    await user.click(within(dialog).getByRole('button', { name: '删除用户' }))

    expect(await screen.findByText('用户被应用绑定引用')).toBeInTheDocument()
    expect(screen.getByText(new RegExp(message))).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '查看应用绑定' }))
    await waitFor(() => expect(locationText()).toBe('/databases?tab=bindings'))
    await rowFor('appdb')
  })

  it('删除库 409：显示可读错误并引导到应用绑定页签', async () => {
    const user = userEvent.setup()
    const message = '该库仍有 2 个应用绑定，请先在数据库页解除绑定'
    const fake = setup({
      'POST /playbooks/db_drop/run': () => {
        throw conflictError(message)
      },
    })
    fake.renderPage()
    const row = await rowFor('appdb')
    await user.click(within(row).getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog', { name: '删除数据库 appdb' })
    await user.type(within(dialog).getByLabelText('输入确认'), 'appdb')
    await user.click(within(dialog).getByRole('button', { name: '删除数据库' }))

    expect(await screen.findByText('数据库被应用绑定引用')).toBeInTheDocument()
    expect(screen.getByText(new RegExp(message))).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '查看应用绑定' }))
    await waitFor(() => expect(locationText()).toBe('/databases?tab=bindings'))
  })
})

/* ---------------- C41-03：Docker 受管连接只读 ---------------- */

describe('Docker 受管连接', () => {
  it('连接对话框显示 Docker 徽标，编辑/删除禁用，探测仍可用', async () => {
    const fake = setup({
      'GET /db/connections': () => ({
        items: clone([...CONNECTIONS, DOCKER_CONNECTION]),
      }),
    })
    fake.renderPage()
    await rowFor('appdb')
    const { dialog } = await openConnections()
    expect(within(dialog).getByText(/Docker 应用连接是只读的/)).toBeInTheDocument()
    const body = dialog.querySelector('[data-slot="table-body"]') as HTMLElement
    const dockerCell = await within(body).findByText('PostgreSQL 应用库')
    const dockerRow = dockerCell.closest('tr') as HTMLElement
    expect(within(dockerRow).getByText('Docker 应用')).toBeInTheDocument()
    expect(within(dockerRow).getByRole('button', { name: '编辑' })).toBeDisabled()
    expect(within(dockerRow).getByRole('button', { name: '删除' })).toBeDisabled()
    expect(within(dockerRow).getByRole('button', { name: '探测' })).toBeEnabled()

    const manualCell = await within(body).findByText('应用库')
    const manualRow = manualCell.closest('tr') as HTMLElement
    expect(within(manualRow).getByRole('button', { name: '编辑' })).toBeEnabled()
    expect(within(manualRow).getByRole('button', { name: '删除' })).toBeEnabled()
  })
})