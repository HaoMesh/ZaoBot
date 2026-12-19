/* F-03 容器页 v2：五段、状态门、抽屉、动作矩阵、Compose、确认门与列语义。
 * 骨架对照 v1 web-tests/page-containers*.test.js；接口全部用假实现，不连 Docker。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import type { ComposeProject } from '@/lib/containers'
import { createRuns } from '@/lib/runs'
import { clearProxyPrefill, takeProxyPrefill } from '@/lib/sites'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))
/* 容器终端入口只验证抽屉按钮与 state；xterm/WebSocket 行为在 terminal.test.tsx
 * 覆盖，这里用轻量替身避免拉起真实终端。 */
vi.mock('../files/terminal', () => ({
  TerminalDialog: (props: {
    open: boolean
    cwd: string | null
    containerName?: string | null
    title?: string
    onOpenChange: (open: boolean) => void
  }) =>
    props.open ? (
      <div
        role="dialog"
        aria-label={props.title ?? ('容器终端 · ' + (props.containerName ?? ''))}
        data-testid="terminal-dialog"
        data-container={props.containerName ?? ''}
        data-cwd={props.cwd == null ? 'null' : props.cwd}
      >
        <span>{props.title ?? props.containerName}</span>
        <button type="button" onClick={() => props.onOpenChange(false)}>关闭终端</button>
      </div>
    ) : null,
}))

import { ContainersPage } from './index'
import { ComposeStopDialog } from './dialogs'
import { editorViewFor } from '@/components/editor/codemirror-editor'
import type { EditorView } from '@codemirror/view'

/* ---------------- 夹具（与 crates/server/web-tests/fixtures 一致） ---------------- */

const STATUS = { installed: true, daemon: true, version: '27.1.1', reason: null }
const STATUS_MISSING = { installed: false, daemon: false, version: null, reason: '没找到 docker 可执行文件（docker --version 失败：未找到命令）' }
const STATUS_DAEMON = { installed: true, daemon: false, version: '27.1.1', reason: 'permission denied while trying to connect to the Docker daemon socket' }

/** 未安装 Docker 时，缺失状态要用统一对话框安装引擎。 */
const RUNTIMES = {
  distro: { id: 'debian', version_id: '12', pretty_name: 'Debian GNU/Linux 12', family: 'debian', supported: true },
  items: [
    {
      runtime: 'docker',
      label: 'Docker 引擎',
      status: {
        installed: false,
        client_version: null,
        server_version: null,
        daemon_running: false,
        compose_available: false,
        compose_version: null,
        notes: [],
      },
      installable: { supported: true, versions: [], playbook: 'runtime_docker', notes: [] },
    },
  ],
  hints: [],
  source: 'probe',
}

/** Docker 页「应用」页签：catalog + 已安装实例。 */
const APP_CATALOG = {
  zaobot_version: '0.5.0',
  host_port_scan: true,
  items: [
    {
      app: {
        id: 'postgres', name: 'PostgreSQL', kind: 'docker',
        source: { type: 'official', name: 'Docker 官方镜像', url: 'https://hub.docker.com/_/postgres' },
        category: 'database', version: '19', zaobot_min: '0.5.0',
        description: 'PostgreSQL 19 数据库，数据保存在命名卷。', icon: 'database',
        params: [], volumes: ['postgres_data'], ports: ['${PORT}'], notes: '',
      },
      installed_instances: [],
      availability: { zaobot_version: '0.5.0', zaobot_min_ok: true, default_ports: [5432], port_conflicts: [], host_port_scan: true },
    },
    {
      app: {
        id: 'uptime-kuma', name: 'Uptime Kuma', kind: 'docker',
        source: { type: 'official', name: 'Docker 官方镜像', url: '' },
        category: 'tool', version: '2.5.13', zaobot_min: '0.5.0',
        description: '自托管监控与状态页，数据保存在命名卷。', icon: 'activity',
        params: [], volumes: ['uptime_kuma_data'], ports: ['${PORT}'], notes: '',
      },
      installed_instances: [],
      availability: { zaobot_version: '0.5.0', zaobot_min_ok: true, default_ports: [3001], port_conflicts: [], host_port_scan: true },
    },
    {
      app: {
        id: 'whoami', name: 'whoami', kind: 'docker',
        source: { type: 'official', name: 'Docker 官方镜像', url: '' },
        category: 'tool', version: '1.12.0', zaobot_min: '0.5.0',
        description: '回显请求信息的轻量 HTTP 服务。', icon: 'terminal',
        params: [], volumes: [], ports: ['${PORT}'], notes: '',
      },
      installed_instances: [],
      availability: { zaobot_version: '0.5.0', zaobot_min_ok: true, default_ports: [8080], port_conflicts: [], host_port_scan: true },
    },
  ],
}

const APP_INSTANCES = {
  items: [
    {
      id: 'postgres', app_key: 'postgres', app_version: '19',
      dir: '/var/lib/zaobot/apps/postgres', ports: [5432], created_at: 1_700_000_000,
      status: 'running', dir_exists: true, container_count: 1, running_count: 1, referenced_by: [],
    },
  ],
  docker_available: true,
}

const LIST = {
  items: [
    { name: 'web-nginx-1', image: 'nginx:1.25', state: 'running', ports: '0.0.0.0:8080->80/tcp, :::8080->80/tcp', compose_project: 'shop' },
    { name: 'db-1', image: 'postgres:16', state: 'exited', ports: '', compose_project: null },
    { name: 'cache-1', image: 'redis:7', state: 'paused', ports: '6379/tcp', compose_project: null },
    { name: 'worker-1', image: 'ghcr.io/acme/worker:v3', state: 'restarting', ports: '', compose_project: null },
    { name: 'ghost-1', image: 'busybox', state: 'dead', ports: '', compose_project: null },
    { name: 'mystery-1', image: 'alpine:3', state: 'created', ports: '', compose_project: null },
  ],
  df: {
    entries: [
      { kind: 'Images', total_count: 8, active: 2, size_text: '1.2GB', size_bytes: 1, reclaimable_text: '640MB (52%)', reclaimable_bytes: 1 },
      { kind: 'Containers', total_count: 6, active: 1, size_text: '120MB', size_bytes: 1, reclaimable_text: '0B (0%)', reclaimable_bytes: 0 },
      { kind: 'Local Volumes', total_count: 2, active: 1, size_text: '10MB', size_bytes: 1, reclaimable_text: '10MB (100%)', reclaimable_bytes: 1 },
    ],
  },
}

const SITES = {
  root: '/etc/nginx/zaobot',
  has_root: true,
  adopted: true,
  count: 2,
  items: [
    { domain: 'shop.test', origin: 'docker', container: { name: 'web-nginx-1', port: 8080 }, kind: 'proxy', enabled: true },
    { domain: 'hand.test', origin: 'zaobot', kind: 'php', enabled: true },
  ],
}

const FULL_DETAIL_ID = 'a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4'

const DETAIL = {
  item: {
    id: FULL_DETAIL_ID,
    name: 'web-nginx-1',
    image: 'nginx:1.25',
    state: 'running',
    started_at: '2024-05-01T10:00:00Z',
    restart_count: 3,
    exit_code: null,
    health: 'healthy',
    mounts: [
      { type: 'volume', source: '/var/lib/docker/volumes/data/_data', destination: '/data', read_only: false },
      { type: 'bind', source: '/srv/app', destination: '/app', read_only: true },
    ],
    env_count: 12,
    command: ['nginx', '-g', 'daemon off;'],
    ports: [{ container_port: '80/tcp', host_ip: '0.0.0.0', host_port: '8080' }],
  },
}

const DETAIL_EXITED = {
  item: {
    id: 'f00dbabe', name: 'db-1', image: 'postgres:16', state: 'exited',
    started_at: '2024-04-30T09:00:00Z', restart_count: 0, exit_code: 137, health: null,
    mounts: [], env_count: 0, command: ['postgres'], ports: [],
  },
}

const STATS = {
  item: {
    cpu_percent: 0.12, mem_usage_bytes: 1258291, mem_limit_bytes: 2147483648, mem_percent: 0.05,
    net_input_bytes: 1200, net_output_bytes: 3400, block_read_bytes: 0, block_write_bytes: 4500000,
    pids: 12, raw: {},
  },
}

const LOGS = { text: '2024-05-01T10:00:00Z GET /health 200\n2024-05-01T10:00:02Z upstream timed out\n' }

const IMAGES = {
  items: [
    {
      id: 'sha256:0123456789ab' + 'c'.repeat(52), repository: 'nginx', tag: '1.25',
      created_since: '2 weeks ago', created_at: '2024-05-01 10:00:00 +0000 UTC', size_text: '187MB',
      used_by: ['web-nginx-1'], used_count: 1, note: '生产基础镜像', keep: false, cleanable: false,
    },
    {
      id: 'sha256:abcdef012345' + 'd'.repeat(52), repository: '', tag: '<none>',
      created_since: '3 days ago', created_at: '2024-05-02 10:00:00 +0000 UTC', size_text: '72MB',
      used_by: [], used_count: 0, note: '', keep: false, cleanable: true,
    },
    {
      id: 'sha256:fedcba987654' + 'e'.repeat(52), repository: 'redis', tag: '7',
      created_since: '1 month ago', created_at: '2024-04-01 10:00:00 +0000 UTC', size_text: '120MB',
      used_by: [], used_count: 0, note: '保留，别删', keep: true, cleanable: false,
    },
  ],
}

const SETTINGS = {
  version: '27.1.1',
  storage_driver: 'overlay2',
  logging_driver: 'json-file',
  cgroup_driver: 'systemd',
  registry_mirrors: ['https://mirror.example.test'],
  daemon_config: '/etc/docker/daemon.json',
  compose_root: '/var/lib/zaobot/compose',
  writable: false,
  unsupported: ['registry-mirrors', 'log-driver', 'ipv6'],
}

/** GET /registries：只有 host/username/时间，永不含密码。 */
const REGISTRIES = {
  items: [
    { id: 1, host: 'registry.example.test', username: 'deploy', created_at: 1_700_000_000, updated_at: 1_700_000_000 },
    { id: 2, host: 'ghcr.io', username: 'acme', created_at: 1_700_000_000, updated_at: 1_700_000_000 },
  ],
}

const VOLUMES = { items: [
  {
    name: 'data', driver: 'local', mountpoint: '/var/lib/docker/volumes/data/_data',
    used_by: ['web-nginx-1', 'db-1'], used_count: 2, note: '生产数据',
  },
  {
    name: 'app_logs', driver: 'local', mountpoint: '/var/lib/docker/volumes/app_logs/_data',
    used_by: [], used_count: 0, note: '',
  },
] }

const NETWORKS = { items: [
  /* frontend 故意不给 used_count：使用数应退回 used_by 的长度。 */
  {
    id: 'net1', name: 'frontend', driver: 'bridge', scope: 'local',
    used_by: ['web-nginx-1'], note: '对外入口',
  },
  {
    id: 'net2', name: 'isolated', driver: 'bridge', scope: 'local',
    used_by: [], used_count: 0, note: '',
  },
] }

const COMPOSE = { items: [
  { name: 'shop', services: ['web', 'db'], container_count: 2, running_count: 1, working_dir: '/var/lib/zaobot/compose/shop', file: '/var/lib/zaobot/compose/shop/compose.yaml', managed: true },
  { name: 'ext', services: ['db'], container_count: 1, running_count: 1, working_dir: '/srv/ext', file: '/srv/ext/docker-compose.prod.yml', managed: false },
  { name: 'ghostproj', services: ['worker'], container_count: 1, running_count: 0, working_dir: null, file: null, managed: false },
  { name: 'multi', services: ['a', 'b'], container_count: 2, running_count: 1, working_dir: '/srv/multi', file: null, managed: false, multiple_config_files: true },
  { name: 'gone', services: ['web'], container_count: 1, running_count: 1, working_dir: '/srv/gone', file: '/srv/gone/compose.yaml', managed: false, file_exists: false, file_is_symlink: false },
  { name: 'linked', services: ['web'], container_count: 1, running_count: 1, working_dir: '/srv/linked', file: '/srv/linked/compose.yaml', managed: false, file_exists: false, file_is_symlink: true },
] }

const COMPOSE_STOPPED = { items: [
  { name: 'ext', services: ['db'], container_count: 1, running_count: 1, working_dir: '/srv/ext', file: '/srv/ext/docker-compose.prod.yml', managed: false },
  { name: 'parked', services: [], container_count: 0, running_count: 0, working_dir: '/var/lib/zaobot/compose/parked', file: '/var/lib/zaobot/compose/parked/compose.yaml', managed: true },
] }

const COMPOSE_CONFIG = {
  project: 'shop',
  compose: {
    path: '/var/lib/zaobot/compose/shop/compose.yaml',
    exists: true,
    is_symlink: false,
    too_large: false,
    content: 'services:\n  web:\n    image: nginx:1.25\n  db:\n    image: postgres:16\n',
  },
  env: {
    path: '/var/lib/zaobot/compose/shop/.env',
    exists: true,
    is_symlink: false,
    too_large: false,
    content: 'TZ=Asia/Shanghai\nPOSTGRES_PASSWORD=secret\n',
  },
}

const COMPOSE_LOGS = {
  project: 'shop',
  text: 'shop-web-1 | listening on :80\nshop-db-1 | database system is ready to accept connections\n',
}

const VALID = { valid: true, services: ['web', 'db', 'cache'], warnings: [] }
const YAML = 'services:\n  web:\n    image: nginx\n  db:\n    image: postgres\n'

const GUARD = '已有同名的 Compose 项目 ext（工作目录 /srv/ext）不是由面板创建的，面板不会接管或修改它。请换一个项目名。'

function okRun(id: string, status = 'ok', report: unknown[] = []) {
  return { id: 'run_' + id, playbook_id: id, playbook_name: id, status, dry_run: false, report }
}

function failedRun(id: string, step = '执行', error = '权限不足') {
  return okRun(id, 'failed', [{ id: 'step', name: step, status: 'failed', error }])
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function composeEditor(dialog: HTMLElement, id: string): EditorView | undefined {
  const wrapper = within(dialog).queryByTestId(id)
  if (!wrapper) return undefined
  const host = wrapper.querySelector('[data-testid="editor-codemirror"]') as HTMLElement | null
  return editorViewFor(host)
}

async function setComposeText(dialog: HTMLElement, id: string, text: string) {
  await waitFor(() => expect(composeEditor(dialog, id)).toBeTruthy())
  const view = composeEditor(dialog, id)!
  await act(async () => {
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } })
  })
}

function staged(id: string) {
  let count = 0
  return () => {
    count += 1
    return { run: count === 1 ? okRun(id, 'dry_run') : okRun(id) }
  }
}

/* ---------------- 假 API ---------------- */

interface Call { method: 'GET' | 'POST' | 'PUT'; path: string; body?: unknown; query?: unknown }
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
    get: (path: string, options: { query?: unknown } = {}) => {
      const call: Call = { method: 'GET', path, query: options.query }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, body?: unknown) => {
      const call: Call = { method: 'POST', path, body }
      calls.push(call)
      return invoke(call)
    },
    put: (path: string, body?: unknown) => {
      const call: Call = { method: 'PUT', path, body }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /containers/status': () => clone(STATUS),
    'GET /containers': () => clone(LIST),
    'GET /containers/web-nginx-1': () => clone(DETAIL),
    'GET /containers/web-nginx-1/stats': () => clone(STATS),
    'GET /containers/web-nginx-1/logs': () => clone(LOGS),
    'GET /containers/db-1': () => clone(DETAIL_EXITED),
    'GET /containers/db-1/stats': () => clone(STATS),
    'GET /containers/db-1/logs': () => ({ text: '' }),
    'GET /images': () => clone(IMAGES),
    'GET /volumes': () => clone(VOLUMES),
    'GET /networks': () => clone(NETWORKS),
    'GET /compose/projects': () => clone(COMPOSE),
    'GET /compose/projects/shop/config': () => clone(COMPOSE_CONFIG),
    'GET /compose/projects/shop/logs': () => clone(COMPOSE_LOGS),
    'GET /sites': () => clone(SITES),
    'GET /apps': () => clone(APP_CATALOG),
    'GET /apps/instances': () => clone(APP_INSTANCES),
    'GET /runtimes': () => clone(RUNTIMES),
    'GET /docker/settings': () => clone(SETTINGS),
    'GET /registries': () => clone(REGISTRIES),
    'POST /registries': () => ({ item: { id: 3, host: 'registry.internal.test', username: 'deployer' } }),
    'PUT /registries/2': () => ({ item: { id: 2, host: 'ghcr.io', username: 'acme-bot' } }),
    'POST /registries/2/logout': () => ({ ok: true }),
    ['PUT /images/sha256:0123456789ab' + 'c'.repeat(52) + '/note']: () => ({ ok: true }),
    'PUT /networks/frontend/note': () => ({ ok: true, name: 'frontend', note: 'saved' }),
    'PUT /volumes/data/note': () => ({ ok: true, name: 'data', note: 'saved' }),
    'GET /playbooks/docker_cleanup': () => ({ playbook: { id: 'docker_cleanup', name: '清理未使用对象', description: '清理悬空镜像。' } }),
    'POST /playbooks/container_ctl/run': () => ({ run: okRun('container_ctl') }),
    'POST /playbooks/container_remove/run': () => ({ run: okRun('container_remove') }),
    'POST /playbooks/container_stop_remove/run': () => ({ run: okRun('container_stop_remove') }),
    'POST /playbooks/image_pull/run': staged('image_pull'),
    'POST /playbooks/image_remove/run': () => ({ run: okRun('image_remove') }),
    'POST /playbooks/volume_remove/run': () => ({ run: okRun('volume_remove') }),
    'POST /playbooks/network_remove/run': () => ({ run: okRun('network_remove') }),
    'POST /playbooks/network_create/run': () => ({ run: okRun('network_create') }),
    'POST /playbooks/volume_create/run': () => ({ run: okRun('volume_create') }),
    'POST /playbooks/compose_up/run': staged('compose_up'),
    'POST /playbooks/compose_pull/run': staged('compose_pull'),
    'POST /playbooks/compose_down/run': () => ({ run: okRun('compose_down') }),
    'POST /playbooks/compose_host_up/run': staged('compose_host_up'),
    'POST /playbooks/compose_host_pull/run': staged('compose_host_pull'),
    'POST /playbooks/compose_host_down/run': () => ({ run: okRun('compose_host_down') }),
    'POST /playbooks/compose_apply/run': () => ({ run: okRun('compose_apply') }),
    'POST /compose/validate': () => clone(VALID),
    'POST /playbooks/docker_cleanup/run': staged('docker_cleanup'),
  }
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  const services = {
    status: 'authed',
    api: fake.api,
    runs: createRuns({ api: fake.api }),
  }
  env.services = services
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage(initial = '/containers?tab=containers') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/containers" element={<ContainersPage />} />
            <Route path="/env" element={<div>环境页</div>} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage, client }
}

function callsTo(calls: Call[], method: 'GET' | 'POST' | 'PUT', path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

function bodiesFor(calls: Call[], id: string) {
  return calls
    .filter((call) => call.method === 'POST' && call.path === '/playbooks/' + id + '/run')
    .map((call) => call.body)
}

async function selectTab(name: RegExp) {
  const user = userEvent.setup()
  await user.click(screen.getByRole('tab', { name }))
}

async function openMenu(label: string) {
  const user = userEvent.setup()
  await user.click(screen.getByRole('button', { name: label }))
  return user
}

/** 编排工作台左侧列表。 */
function projectList(): HTMLElement {
  return screen.getByLabelText('编排项目列表')
}

/** 编排工作台的项目行（<li>）：标记、工作目录都限定在行内查找。 */
function projectItem(name: string): HTMLElement {
  const button = within(projectList()).getByRole('button', { name: '选择编排项目 ' + name })
  const item = button.closest('li')
  if (!item) throw new Error('找不到编排项目行：' + name)
  return item as HTMLElement
}

async function selectProject(name: string) {
  const user = userEvent.setup()
  await user.click(within(projectList()).getByRole('button', { name: '选择编排项目 ' + name }))
  return user
}

/** 桌面表格的 tbody；窄屏容器卡片与表格同时在 DOM 里，行查找必须限定在表格内。 */
function tableBody(): HTMLElement {
  const body = document.querySelector('[data-slot="table-body"]')
  if (!body) throw new Error('找不到数据表格')
  return body as HTMLElement
}

function rowFor(text: string): HTMLElement {
  const cell = within(tableBody()).getByText(text)
  const row = cell.closest('tr')
  if (!row) throw new Error('找不到行：' + text)
  return row as HTMLElement
}

/** 等容器表格出现某一行（卡片列表也有同名文本，必须限定表格）。 */
async function findContainerRow(text: string): Promise<HTMLElement> {
  return waitFor(() => rowFor(text))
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
 * 状态门
 * ============================================================ */

describe('状态门', () => {
  it('未安装：只有空状态，可安装 Docker 引擎或重新检测', async () => {
    const fake = setup({ 'GET /containers/status': () => clone(STATUS_MISSING) })
    fake.renderPage()
    expect(await screen.findByText('这台机器没有安装 Docker')).toBeInTheDocument()
    expect(screen.getByText('没找到 docker 可执行文件（docker --version 失败：未找到命令）')).toBeInTheDocument()
    expect(screen.queryAllByRole('tab')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(0)

    const user = userEvent.setup()
    const install = await screen.findByRole('button', { name: '安装 Docker 引擎' })
    await waitFor(() => expect(install).toBeEnabled())
    expect(screen.getByRole('button', { name: '重新检测' })).toBeInTheDocument()
    await user.click(install)
    const dialog = await screen.findByRole('dialog', { name: /Docker 引擎/ })
    expect(within(dialog).getByRole('tab', { name: '安装' })).toBeInTheDocument()
    expect(within(dialog).getAllByText(/系统包管理器/).length).toBeGreaterThan(0)
  })

  it('daemon 不通：显示 reason；重新检测发 ?refresh=1', async () => {
    let statusHits = 0
    const fake = setup({
      'GET /containers/status': (call) => {
        statusHits += 1
        return call.query ? clone(STATUS) : clone(STATUS_DAEMON)
      },
    })
    fake.renderPage()
    expect(await screen.findByText('Docker daemon 无法连接')).toBeInTheDocument()
    expect(screen.getByText('permission denied while trying to connect to the Docker daemon socket')).toBeInTheDocument()
    expect(screen.queryAllByRole('tab')).toHaveLength(0)

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /重新检测/ }))
    await waitFor(() => expect(statusHits).toBeGreaterThanOrEqual(2))
    const refresh = fake.calls.find((call) => call.path === '/containers/status' && call.query)
    expect(refresh?.query).toEqual({ refresh: 1 })
    expect(await screen.findByRole('tab', { name: /容器/ })).toBeInTheDocument()
  })

  it('状态接口出错：就地报错并可重试', async () => {
    let hits = 0
    const fake = setup({
      'GET /containers/status': () => {
        hits += 1
        if (hits === 1) throw new ApiError({ kind: 'http', status: 500, message: '内部错误', hint: '详情已记入面板日志' })
        return clone(STATUS)
      },
    })
    fake.renderPage()
    expect(await screen.findByText(/内部错误/)).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByRole('tab', { name: /容器/ })).toBeInTheDocument()
  })

  it('列表返回 503：整页按 daemon 处理并可重新检测', async () => {
    let listHits = 0
    const fake = setup({
      'GET /containers': () => {
        listHits += 1
        if (listHits === 1) {
          throw new ApiError({ kind: 'http', status: 503, message: 'Docker daemon 无法连接', hint: '检查 docker 服务与面板进程的 docker 组权限' })
        }
        return clone(LIST)
      },
    })
    fake.renderPage()
    expect(await screen.findByText('Docker daemon 无法连接')).toBeInTheDocument()
    expect(screen.getByText(/检查 docker 服务与面板进程的 docker 组权限/)).toBeInTheDocument()
    expect(screen.queryAllByRole('tab')).toHaveLength(0)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /重新检测/ }))
    await waitFor(() => expect(listHits).toBeGreaterThanOrEqual(2))
    expect(await screen.findByRole('tab', { name: /容器/ })).toBeInTheDocument()
  })
})

/* ============================================================
 * 列表、分段与轮询
 * ============================================================ */

describe('列表与分段', () => {
  it('正常：九个分段、容器行与计数徽标', async () => {
    const fake = setup()
    fake.renderPage()
    expect(await findContainerRow('web-nginx-1')).toBeInTheDocument()
    expect(screen.getAllByRole('tab')).toHaveLength(9)
    const tab = screen.getByRole('tab', { name: /容器/ })
    expect(tab).toHaveAttribute('aria-selected', 'true')
    expect(within(tab).getByText('6')).toBeInTheDocument()
    const body = tableBody()
    expect(within(body).getByText('0.0.0.0:8080->80/tcp, :::8080->80/tcp')).toBeInTheDocument()
    for (const label of ['运行中', '已停止', '已暂停', '重启中', '已死亡', '已创建']) {
      expect(within(body).getByText(label)).toBeInTheDocument()
    }
    expect(screen.getByRole('button', { name: /快速部署…/ })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /拉取镜像…/ })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /^刷新$/ })).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(1)
  })

  it('页头操作：容器页签也能快速部署（按需加载编排清单）与拉取镜像', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const user = userEvent.setup()

    await user.click(screen.getByRole('button', { name: /快速部署…/ }))
    const deploy = await screen.findByRole('dialog', { name: '快速部署' })
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/compose/projects')).toHaveLength(1))
    await user.click(within(deploy).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '快速部署' })).toBeNull())

    await user.click(screen.getByRole('button', { name: /拉取镜像…/ }))
    expect(await screen.findByRole('dialog', { name: '拉取镜像' })).toBeInTheDocument()
  })

  it('深链接 ?tab=images-local 直达本地镜像，不先取容器列表', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    expect(await screen.findByText('nginx:1.25')).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: /本地镜像/ })).toHaveAttribute('aria-selected', 'true')
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/images')).toHaveLength(1)
  })

  it('应用页签：Docker 应用 catalog 与已安装实例同页', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=apps')
    expect(await screen.findByText('Uptime Kuma')).toBeInTheDocument()
    expect(screen.getAllByText('PostgreSQL').length).toBeGreaterThan(0)
    expect(screen.getByRole('tab', { name: '应用' })).toHaveAttribute('aria-selected', 'true')
    expect(await screen.findByText('已安装实例')).toBeInTheDocument()
    await waitFor(() => expect(document.querySelector('[data-instance="postgres"]')).not.toBeNull())
    expect(document.getElementById('apps-installed')).not.toBeNull()
    // 应用页签不预取容器列表。
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/apps')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/apps/instances')).toHaveLength(1)
  })

  it('非法 tab 回总览（F-12 默认页签）', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=bogus')
    expect(await screen.findByRole('tab', { name: /总览/ })).toHaveAttribute('aria-selected', 'true')
    expect(screen.queryByText('web-nginx-1')).toBeNull()
  })

  it('点标签才加载该分段并回填计数', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const imagesTab = screen.getByRole('tab', { name: /本地镜像/ })
    expect(within(imagesTab).queryByText('3')).toBeNull()

    await selectTab(/本地镜像/)
    expect(await screen.findByText('nginx:1.25')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/images')).toHaveLength(1)
    expect(within(screen.getByRole('tab', { name: /本地镜像/ })).getByText('3')).toBeInTheDocument()
  })

  it('方向键在页签之间移动并加载对应分段', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const user = userEvent.setup()
    await user.click(screen.getByRole('tab', { name: /容器/ }))
    await user.keyboard('{ArrowRight}')
    await waitFor(() => expect(screen.getByRole('tab', { name: '应用' })).toHaveAttribute('aria-selected', 'true'))
    await user.keyboard('{ArrowRight}')
    await waitFor(() => expect(screen.getByRole('tab', { name: /本地镜像/ })).toHaveAttribute('aria-selected', 'true'))
    expect(await screen.findByText('nginx:1.25')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/images')).toHaveLength(1)
  })

  it('空容器显示空状态，不画空表行', async () => {
    const fake = setup({ 'GET /containers': () => ({ items: [] }) })
    fake.renderPage()
    expect(await screen.findByText('没有容器。')).toBeInTheDocument()
    expect(screen.queryByRole('table')).toBeNull()
  })

  it('名称深链 ?name=nginx 只显示匹配容器并给出状态 Banner', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=containers&name=nginx')
    expect(await findContainerRow('web-nginx-1')).toBeInTheDocument()
    const body = tableBody()
    expect(within(body).getByText('web-nginx-1')).toBeInTheDocument()
    expect(within(body).queryByText('db-1')).toBeNull()
    expect(within(body).queryByText('cache-1')).toBeNull()
    const banner = screen.getByRole('status')
    expect(banner).toHaveTextContent('只看名称包含 nginx 的容器。')
    expect(banner).toHaveTextContent('当前 1 个')
  })

  it('名称筛选的「显示全部」清除 name，恢复完整列表', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=containers&name=nginx')
    await findContainerRow('web-nginx-1')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '显示全部' }))
    expect(await findContainerRow('db-1')).toBeInTheDocument()
    expect(screen.queryByRole('status')).toBeNull()
  })

  it('名称无匹配：空态提示换名称或显示全部', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=containers&name=no-such-container')
    expect(await screen.findByText('没有名称匹配的容器。')).toBeInTheDocument()
    expect(screen.getByText('换一个名称，或点上方「显示全部」。')).toBeInTheDocument()
    expect(screen.queryByRole('table')).toBeNull()
  })

  it('5 秒轮询：可见时重取容器列表', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage()
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(1)
    await act(async () => { await vi.advanceTimersByTimeAsync(4999) })
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(1)
    await act(async () => { await vi.advanceTimersByTimeAsync(1) })
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(2)
  })

  it('标签页隐藏时不轮询，回到可见立即补一次', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage()
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(1)

    await act(async () => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(5000)
    })
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(1)

    await act(async () => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(2)
  })

  it('切到别的分段后容器列表不再轮询', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage()
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    fireEvent.focus(screen.getByRole('tab', { name: /本地镜像/ }))
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    await act(async () => { await vi.advanceTimersByTimeAsync(20000) })
    expect(screen.getByRole('tab', { name: /本地镜像/ })).toHaveAttribute('aria-selected', 'true')
    expect(callsTo(fake.calls, 'GET', '/containers')).toHaveLength(1)
  })
})

/* ============================================================
 * 抽屉
 * ============================================================ */

describe('抽屉', () => {
  async function openDrawer(name = 'web-nginx-1') {
    const user = userEvent.setup()
    await user.click(await findContainerRow(name))
    const dialog = await screen.findByRole('dialog')
    return { user, dialog }
  }

  it('点击行打开；ID 截断、环境变量只说数量、health 展示', async () => {
    const fake = setup()
    fake.renderPage()
    const { dialog } = await openDrawer()
    expect(within(dialog).getByText('web-nginx-1')).toBeInTheDocument()
    expect(within(dialog).getByText('运行中')).toBeInTheDocument()
    expect(dialog.textContent).toContain(FULL_DETAIL_ID.slice(0, 12))
    expect(dialog.textContent).not.toContain(FULL_DETAIL_ID)
    expect(dialog.textContent).toContain('nginx -g daemon off;')
    expect(within(dialog).getByText('12 项（值不展示）')).toBeInTheDocument()
    expect(within(dialog).getByText('healthy')).toBeInTheDocument()
  })

  it('exited：显示退出码，不显示健康行，无挂载', async () => {
    const fake = setup()
    fake.renderPage()
    const user = userEvent.setup()
    await user.click(await findContainerRow('db-1'))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).queryByText('健康')).toBeNull()
    expect(within(dialog).getByText('退出码')).toBeInTheDocument()
    expect(within(dialog).getByText('137')).toBeInTheDocument()
    expect(within(dialog).getByText('无挂载')).toBeInTheDocument()
  })

  it('挂载一行一个，源 → 目标与读写标记', async () => {
    const fake = setup()
    fake.renderPage()
    const { dialog } = await openDrawer()
    expect(within(dialog).getByTitle('/var/lib/docker/volumes/data/_data')).toBeInTheDocument()
    expect(within(dialog).getByTitle('/data')).toBeInTheDocument()
    expect(within(dialog).getByText('读写')).toBeInTheDocument()
    expect(within(dialog).getByTitle('/srv/app')).toBeInTheDocument()
    expect(within(dialog).getByTitle('/app')).toBeInTheDocument()
    expect(within(dialog).getByText('只读')).toBeInTheDocument()
  })

  it('日志：首次滚到底，手动上翻后刷新不跳回；行数统计', async () => {
    const fake = setup()
    fake.renderPage()
    const { user, dialog } = await openDrawer()
    const pre = await within(dialog).findByLabelText('容器日志')
    expect(pre.textContent).toContain('upstream timed out')
    expect(within(dialog).getByText(/最近 200 行 · 2 行/)).toBeInTheDocument()

    Object.defineProperty(pre, 'scrollHeight', { configurable: true, value: 1000 })
    await user.click(within(dialog).getByRole('button', { name: /刷新/ }))
    await waitFor(() => expect(pre.scrollTop).toBe(1000))

    pre.scrollTop = 20
    await user.click(within(dialog).getByRole('button', { name: /刷新/ }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/containers/web-nginx-1/logs').length).toBeGreaterThanOrEqual(3))
    expect(pre.scrollTop).toBe(20)
  })

  it('日志为空时给一句事实', async () => {
    const fake = setup()
    fake.renderPage()
    const user = userEvent.setup()
    await user.click(await findContainerRow('db-1'))
    const dialog = await screen.findByRole('dialog')
    expect(await within(dialog).findByText('最近 200 行里没有输出。')).toBeInTheDocument()
  })

  it('日志下载：有文本时生成 Blob 链接', async () => {
    const fake = setup()
    fake.renderPage()
    const { dialog } = await openDrawer()
    const createObjectURL = vi.fn(() => 'blob:mock')
    const revokeObjectURL = vi.fn()
    Object.assign(URL, { createObjectURL, revokeObjectURL })
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => undefined)
    const user = userEvent.setup()
    await user.click(within(dialog).getByRole('button', { name: /下载/ }))
    expect(createObjectURL).toHaveBeenCalledTimes(1)
    expect(click).toHaveBeenCalledTimes(1)
    expect(env.toast.error).not.toHaveBeenCalled()
  })

  it('Stats：打开拉一次、每 2 秒一次、关闭即停', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage()
    for (let i = 0; i < 20; i += 1) {
      await act(async () => { await vi.advanceTimersByTimeAsync(1) })
    }
    fireEvent.click(rowFor('web-nginx-1'))
    for (let i = 0; i < 20; i += 1) {
      await act(async () => { await vi.advanceTimersByTimeAsync(1) })
    }
    const statsPath = '/containers/web-nginx-1/stats'
    expect(callsTo(fake.calls, 'GET', statsPath)).toHaveLength(1)

    await act(async () => { await vi.advanceTimersByTimeAsync(2000) })
    expect(callsTo(fake.calls, 'GET', statsPath)).toHaveLength(2)
    await act(async () => { await vi.advanceTimersByTimeAsync(2000) })
    expect(callsTo(fake.calls, 'GET', statsPath)).toHaveLength(3)

    const dialog = screen.getByRole('dialog')
    expect(within(dialog).getByText('0.1%')).toBeInTheDocument()
    expect(within(dialog).getByText('1.2 MB / 2.0 GB（0.1%）')).toBeInTheDocument()

    fireEvent.click(within(dialog).getByRole('button', { name: '关闭' }))
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    await act(async () => { await vi.advanceTimersByTimeAsync(10000) })
    expect(callsTo(fake.calls, 'GET', statsPath)).toHaveLength(3)
  })

  it('键盘 Enter 打开抽屉', async () => {
    const fake = setup()
    fake.renderPage()
    const row = await findContainerRow('web-nginx-1')
    row.focus()
    fireEvent.keyDown(row, { key: 'Enter' })
    expect(await screen.findByRole('dialog')).toBeInTheDocument()
  })
})

/* ============================================================
 * 容器终端入口
 * ============================================================ */

describe('容器终端入口', () => {
  async function openDrawer(name: string) {
    const user = userEvent.setup()
    await user.click(await findContainerRow(name))
    const drawer = await screen.findByRole('dialog')
    return { user, drawer }
  }

  it('running 容器抽屉出现「终端」，点击打开带容器名的容器终端', async () => {
    const fake = setup()
    fake.renderPage()
    const { user, drawer } = await openDrawer('web-nginx-1')
    const button = within(drawer).getByRole('button', { name: '终端' })
    expect(button).not.toBeDisabled()

    await user.click(button)
    const terminal = await screen.findByTestId('terminal-dialog')
    expect(terminal).toHaveAttribute('data-container', 'web-nginx-1')
    expect(terminal).toHaveAttribute('data-cwd', 'null')
    expect(terminal).toHaveTextContent('容器终端 · web-nginx-1')
    expect(screen.getByRole('dialog', { name: '容器终端 · web-nginx-1', hidden: true })).toBe(terminal)
  })

  it('exited/paused 容器「终端」禁用并给出原因', async () => {
    const fake = setup()
    fake.renderPage()
    for (const name of ['db-1', 'cache-1']) {
      const { user, drawer } = await openDrawer(name)
      const button = within(drawer).getByRole('button', { name: '终端' })
      expect(button).toBeDisabled()
      expect(button).toHaveAttribute('title', '容器未运行')
      await user.click(within(drawer).getByRole('button', { name: '关闭' }))
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    }
  })

  it('关闭容器终端后清空 state，抽屉仍打开', async () => {
    const fake = setup()
    fake.renderPage()
    const { user, drawer } = await openDrawer('web-nginx-1')
    await user.click(within(drawer).getByRole('button', { name: '终端' }))
    const terminal = await screen.findByTestId('terminal-dialog')
    /* Radix Sheet 会把抽屉外的兄弟节点标成 aria-hidden/pointer-events:none；
     * 真实 TerminalDialog 是 Radix Dialog 会接管，这里替身只用 fireEvent 触发关闭。 */
    fireEvent.click(within(terminal).getByText('关闭终端'))
    await waitFor(() => expect(screen.queryByTestId('terminal-dialog')).toBeNull())
    expect(screen.getByRole('dialog')).toBe(drawer)
  })

  it('390 布局：终端按钮有 40px 触控高度，操作区可换行', async () => {
    const fake = setup()
    fake.renderPage()
    const { drawer } = await openDrawer('web-nginx-1')
    const button = within(drawer).getByRole('button', { name: '终端' })
    expect(button.className).toContain('max-[959px]:h-[40px]')
    expect(button.parentElement?.className).toContain('flex-wrap')
  })
})

/* ============================================================
 * 容器动作
 * ============================================================ */

describe('容器动作', () => {
  it('运行中：停止/暂停可用，启动禁用并给原因', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    await openMenu('操作：web-nginx-1')
    expect(screen.getByRole('menuitem', { name: '启动' })).toHaveAttribute('data-disabled')
    expect(screen.getByRole('menuitem', { name: '启动' })).toHaveAttribute('title', '只有已停止的容器可以启动')
    expect(screen.getByRole('menuitem', { name: '停止' })).not.toHaveAttribute('data-disabled')
    expect(screen.getByRole('menuitem', { name: '暂停' })).not.toHaveAttribute('data-disabled')
    expect(screen.getByRole('menuitem', { name: '删除' })).not.toHaveAttribute('data-disabled')
  })

  it('已停止：启动可用，停止/暂停禁用', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('db-1')
    await openMenu('操作：db-1')
    expect(screen.getByRole('menuitem', { name: '启动' })).not.toHaveAttribute('data-disabled')
    expect(screen.getByRole('menuitem', { name: '停止' })).toHaveAttribute('data-disabled')
    expect(screen.getByRole('menuitem', { name: '暂停' })).toHaveAttribute('data-disabled')
  })

  it('已暂停：菜单项是「恢复」而不是「暂停」', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('cache-1')
    await openMenu('操作：cache-1')
    expect(screen.getByRole('menuitem', { name: '恢复' })).not.toHaveAttribute('data-disabled')
    expect(screen.queryByRole('menuitem', { name: '暂停' })).toBeNull()
  })

  it('启动：runDirect container_ctl，参数 name/verb；成功后刷列表', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('db-1')
    const user = await openMenu('操作：db-1')
    await user.click(screen.getByRole('menuitem', { name: '启动' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'container_ctl')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'container_ctl')[0]).toEqual({ params: { name: 'db-1', verb: 'start' }, dry_run: false })
    expect(env.toast.success).toHaveBeenCalledWith('已启动 db-1')
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/containers').length).toBeGreaterThanOrEqual(2))
  })

  it('动作进行中：对应项显示「执行中…」并禁用', async () => {
    let resolveGate: (value: unknown) => void = () => undefined
    const gate = new Promise((resolve) => { resolveGate = resolve })
    const fake = setup({ 'POST /playbooks/container_ctl/run': () => gate })
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const user = await openMenu('操作：web-nginx-1')
    await user.click(screen.getByRole('menuitem', { name: '停止' }))

    await openMenu('操作：web-nginx-1')
    const running = screen.getByRole('menuitem', { name: '执行中…' })
    expect(running).toHaveAttribute('data-disabled')
    expect(screen.getByRole('menuitem', { name: '启动' })).toHaveAttribute('data-disabled')

    await act(async () => { resolveGate({ run: okRun('container_ctl') }) })
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已停止 web-nginx-1'))
  })

  it('失败：toast 带失败步骤名，并打开执行报告', async () => {
    const fake = setup({
      'POST /playbooks/container_ctl/run': () => ({ run: failedRun('container_ctl', '执行 stop', 'daemon 拒绝') }),
    })
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const user = await openMenu('操作：web-nginx-1')
    await user.click(screen.getByRole('menuitem', { name: '停止' }))
    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith('停止 web-nginx-1 失败：执行 stop：daemon 拒绝'))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/执行 stop/)).toBeInTheDocument()
  })

  it('删除运行中容器：输入名字，走 container_stop_remove 且不带 force', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const user = await openMenu('操作：web-nginx-1')
    await user.click(screen.getByRole('menuitem', { name: '删除' }))

    const dialog = await screen.findByRole('dialog')
    expect(dialog).toHaveAccessibleName('删除容器 web-nginx-1')
    expect(dialog.textContent).toContain('不可恢复')
    const input = within(dialog).getByLabelText('输入确认')
    const submit = within(dialog).getByRole('button', { name: '停止并删除' })
    expect(submit).toBeDisabled()

    await user.type(input, 'web-nginx')
    expect(submit).toBeDisabled()
    await user.click(submit)
    expect(bodiesFor(fake.calls, 'container_stop_remove')).toHaveLength(0)

    await user.clear(input)
    await user.type(input, 'web-nginx-1')
    expect(submit).not.toBeDisabled()
    await user.click(submit)
    await waitFor(() => expect(bodiesFor(fake.calls, 'container_stop_remove')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'container_stop_remove')[0]).toEqual({ params: { name: 'web-nginx-1' }, dry_run: false, confirm: 'web-nginx-1' })
    expect(bodiesFor(fake.calls, 'container_stop_remove')[0]).not.toHaveProperty('params.force')
    expect(env.toast.success).toHaveBeenCalledWith('已停止并删除容器 web-nginx-1')
  })

  it('删除已停止容器：container_remove + force=false', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('db-1')
    const user = await openMenu('操作：db-1')
    await user.click(screen.getByRole('menuitem', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    const submit = within(dialog).getByRole('button', { name: '删除容器' })
    await user.type(within(dialog).getByLabelText('输入确认'), 'db-1')
    await user.click(submit)
    await waitFor(() => expect(bodiesFor(fake.calls, 'container_remove')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'container_remove')[0]).toEqual({
      params: { name: 'db-1', force: 'false' },
      dry_run: false,
      confirm: 'db-1',
    })
    expect(bodiesFor(fake.calls, 'container_stop_remove')).toHaveLength(0)
  })

  it('任何删除路径都不发 force: true；取消不发请求', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('db-1')
    const user = await openMenu('操作：db-1')
    await user.click(screen.getByRole('menuitem', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(bodiesFor(fake.calls, 'container_remove')).toHaveLength(0)
    const forced = fake.calls.filter((call) => {
      const params = (call.body as { params?: Record<string, string> } | undefined)?.params
      return params?.force === 'true'
    })
    expect(forced).toHaveLength(0)
  })

  it('服务端 confirm_required：确认后仍被拒时显示服务端原因，不发第二次请求', async () => {
    const fake = setup({
      'POST /playbooks/container_remove/run': () => {
        throw new ApiError({
          kind: 'http',
          status: 400,
          message: '需要逐字输入对象名确认',
          body: { error: '需要逐字输入对象名确认', code: 'confirm_required' },
        })
      },
    })
    fake.renderPage()
    await findContainerRow('db-1')
    const user = await openMenu('操作：db-1')
    await user.click(screen.getByRole('menuitem', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), 'db-1')
    await user.click(within(dialog).getByRole('button', { name: '删除容器' }))
    await waitFor(() => expect(env.toast.error).toHaveBeenCalled())
    expect(String(env.toast.error.mock.calls.at(-1)?.[0])).toContain('逐字输入对象名')
    expect(bodiesFor(fake.calls, 'container_remove')).toHaveLength(1)
  })

  it('抽屉里删除成功后抽屉关闭', async () => {
    const fake = setup()
    fake.renderPage()
    const user = userEvent.setup()
    await user.click(await findContainerRow('web-nginx-1'))
    const drawer = await screen.findByRole('dialog')
    await user.click(within(drawer).getByRole('button', { name: '容器操作：web-nginx-1' }))
    await user.click(screen.getByRole('menuitem', { name: '删除' }))
    const confirmDialog = await screen.findByRole('dialog', { name: /删除容器 web-nginx-1/ })
    await user.type(within(confirmDialog).getByLabelText('输入确认'), 'web-nginx-1')
    await user.click(within(confirmDialog).getByRole('button', { name: '停止并删除' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'container_stop_remove')).toHaveLength(1))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /容器 web-nginx-1/ })).toBeNull())
  })
})

/* ============================================================
 * 镜像
 * ============================================================ */

describe('镜像', () => {
  it('ID 只显示前 12 位；无标签规则', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    expect(await screen.findByText('nginx:1.25')).toBeInTheDocument()
    expect(screen.getByText('0123456789ab')).toBeInTheDocument()
    expect(screen.queryByText(/0123456789abcccc/)).toBeNull()
    expect(screen.getByText('（无标签）')).toBeInTheDocument()
    expect(screen.getByText('187MB')).toBeInTheDocument()
    expect(screen.getByText('2 weeks ago')).toBeInTheDocument()
  })

  it('无镜像时空状态里有拉取入口', async () => {
    const fake = setup({ 'GET /images': () => ({ items: [] }) })
    fake.renderPage('/containers?tab=images-local')
    expect(await screen.findByText('没有镜像。')).toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: /拉取镜像…/ }).length).toBeGreaterThanOrEqual(1)
  })

  it('拉取非法引用在本地拦住，不发请求', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: /拉取镜像…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/镜像引用/), 'nginx:')
    await user.click(within(dialog).getByRole('button', { name: '拉取' }))
    expect(await within(dialog).findByText('tag 不能为空')).toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'image_pull')).toHaveLength(0)
  })

  it('拉取合法引用：先预演再执行，成功后关框并刷新', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: /拉取镜像…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/镜像引用/), 'nginx:1.27')
    await user.click(within(dialog).getByRole('button', { name: '拉取' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'image_pull')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'image_pull')).toEqual([
      { params: { image: 'nginx:1.27' }, dry_run: true },
      { params: { image: 'nginx:1.27' }, dry_run: false },
    ])
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /拉取镜像/ })).toBeNull())
    expect(env.toast.success).toHaveBeenCalledWith('已拉取 nginx:1.27')
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/images').length).toBeGreaterThanOrEqual(2))
  })

  it('预演失败留在对话框，说明未改动系统', async () => {
    const fake = setup({
      'POST /playbooks/image_pull/run': () => ({ run: failedRun('image_pull', '拉取镜像', '镜像不存在') }),
    })
    fake.renderPage('/containers?tab=images-local')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: /拉取镜像…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/镜像引用/), 'nginx:9.9')
    await user.click(within(dialog).getByRole('button', { name: '拉取' }))
    expect(await within(dialog).findByText('预演没有通过，未改动系统。拉取镜像：镜像不存在')).toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'image_pull')).toHaveLength(1)
  })

  it('删除镜像：输入完整引用，image_remove + force=false', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    const row = rowFor((await screen.findByText('nginx:1.25')).textContent || 'nginx:1.25')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: /删除/ }))
    const dialog = await screen.findByRole('dialog')
    const input = within(dialog).getByLabelText('输入确认')
    await user.type(input, 'nginx:1.25')
    await user.click(within(dialog).getByRole('button', { name: '删除镜像' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'image_remove')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'image_remove')[0]).toEqual({
      params: { image: 'nginx:1.25', force: 'false' },
      dry_run: false,
      confirm: 'nginx:1.25',
    })
  })

  it('本地镜像：>50 条分页，第 2 页看到第 51 条，筛选变化回第 1 页', async () => {
    const many = {
      items: Array.from({ length: 55 }, (_, index) => ({
        id: 'sha256:' + String(index + 1).padStart(12, '0') + 'a'.repeat(52),
        repository: 'image' + String(index + 1).padStart(2, '0'),
        tag: 'latest',
        created_since: '1 day ago',
        created_at: '2024-05-01 10:00:00 +0000 UTC',
        size_text: '10MB',
        used_by: ['web-nginx-1'],
        used_count: 1,
        note: '',
        keep: false,
        cleanable: false,
      })),
    }
    const fake = setup({ 'GET /images': () => clone(many) })
    fake.renderPage('/containers?tab=images-local')

    expect(await screen.findByText('image01:latest')).toBeInTheDocument()
    expect(screen.getByText('第 1 / 2 页 · 共 55 条')).toBeInTheDocument()
    expect(screen.queryByText('image51:latest')).toBeNull()

    const firstRow = screen.getByText('image01:latest').closest('tr') as HTMLElement
    expect(firstRow.className).toContain('group')
    expect(firstRow.querySelector('td')?.className).toContain('group-hover:bg-muted')
    expect(firstRow.querySelector('td')?.className).not.toContain('group-hover:bg-muted/40')
    expect(firstRow.querySelector('td')?.className).toContain('bg-card')

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '下一页' }))
    expect(await screen.findByText('image51:latest')).toBeInTheDocument()
    expect(screen.getByText('第 2 / 2 页 · 共 55 条')).toBeInTheDocument()
    expect(screen.queryByText('image01:latest')).toBeNull()

    await user.click(screen.getByRole('radio', { name: /已用/ }))
    expect(await screen.findByText('第 1 / 2 页 · 共 55 条')).toBeInTheDocument()
    expect(screen.getByText('image01:latest')).toBeInTheDocument()

    const pager = screen.getByText('第 1 / 2 页 · 共 55 条').closest('[data-slot="list-pager"]') as HTMLElement
    expect(pager.className).toContain('flex-wrap')
    expect(pager.className).toContain('min-h-11')
    expect(screen.getByRole('button', { name: '上一页' })).toBeDisabled()
    expect(screen.getByRole('button', { name: '下一页' }).className).toContain('max-[959px]:size-10')
  })
})

/* ============================================================
 * 卷 / 网络
 * ============================================================ */

describe('卷与网络', () => {
  it('删除卷：确认文案与输入卷名，参数 volume', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=volumes')
    const row = rowFor((await screen.findByText('data')).textContent || 'data')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: /删除/ }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('卷中的数据会一起删除，不可恢复')
    await user.type(within(dialog).getByLabelText('输入确认'), 'data')
    await user.click(within(dialog).getByRole('button', { name: '删除数据卷' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'volume_remove')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'volume_remove')[0]).toEqual({ params: { volume: 'data' }, dry_run: false, confirm: 'data' })
  })

  it('数据卷：清理未使用卷预选未使用数据卷，输入确认后才可用，scope 交给 docker_cleanup', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=volumes')
    await screen.findByText('data')
    const user = userEvent.setup()

    await user.click(screen.getByRole('button', { name: '清理未使用卷' }))
    const dialog = await screen.findByRole('dialog', { name: '清理未使用对象' })
    expect(within(dialog).getByLabelText('清理范围')).toHaveValue('unused_volumes')
    expect(within(dialog).getByRole('option', { name: /未使用数据卷（不可恢复）/ })).toBeInTheDocument()

    await user.click(within(dialog).getByRole('button', { name: '执行清理' }))
    const confirm = await screen.findByRole('dialog', { name: '清理未使用数据卷' })
    expect(confirm.textContent).toContain('未被任何容器使用')
    expect(confirm.textContent).toContain('命名数据卷')
    expect(confirm.textContent).toContain('无法恢复')
    expect(confirm.textContent).toContain('建议先备份')
    expect(confirm.textContent).not.toContain('清理不会删除任何卷')

    const submit = within(confirm).getByRole('button', { name: '永久删除数据卷' })
    expect(submit).toBeDisabled()
    const input = within(confirm).getByLabelText('输入确认')
    await user.type(input, '清理未使用')
    expect(submit).toBeDisabled()
    await user.click(submit)
    expect(bodiesFor(fake.calls, 'docker_cleanup')).toHaveLength(0)
    await user.type(input, '卷')
    expect(submit).toBeEnabled()
    await user.click(submit)

    await waitFor(() => expect(bodiesFor(fake.calls, 'docker_cleanup')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'docker_cleanup')).toEqual([
      { params: { scope: 'unused_volumes' }, dry_run: true },
      { params: { scope: 'unused_volumes' }, dry_run: false },
    ])
    expect(env.toast.success).toHaveBeenCalledWith('清理完成')
  })

  it('数据卷清理后再从镜像入口打开：范围重置为悬空镜像，确认文案不带输入', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=volumes')
    await screen.findByText('data')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '清理未使用卷' }))
    let dialog = await screen.findByRole('dialog', { name: '清理未使用对象' })
    expect(within(dialog).getByLabelText('清理范围')).toHaveValue('unused_volumes')
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '清理未使用对象' })).toBeNull())

    await selectTab(/本地镜像/)
    await screen.findByText('nginx:1.25')
    await user.click(screen.getByRole('button', { name: /清理…/ }))
    dialog = await screen.findByRole('dialog', { name: '清理未使用对象' })
    expect(within(dialog).getByLabelText('清理范围')).toHaveValue('dangling_images')

    await user.click(within(dialog).getByRole('button', { name: '执行清理' }))
    const confirm = await screen.findByRole('dialog', { name: '执行清理剧本' })
    expect(confirm.textContent).toContain('清理不会删除任何卷')
    expect(within(confirm).queryByLabelText('输入确认')).toBeNull()
  })

  it('删除网络：输入网络名确认，参数 network + confirm', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=networks')
    const row = rowFor((await screen.findByText('frontend')).textContent || 'frontend')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: /删除/ }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('服务发现会失效')
    const submit = within(dialog).getByRole('button', { name: '删除网络' })
    expect(submit).toBeDisabled()
    const input = within(dialog).getByLabelText('输入确认')
    await user.type(input, 'front')
    expect(submit).toBeDisabled()
    await user.type(input, 'end')
    expect(submit).toBeEnabled()
    await user.click(submit)
    await waitFor(() => expect(bodiesFor(fake.calls, 'network_remove')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'network_remove')[0]).toEqual({
      params: { network: 'frontend' },
      dry_run: false,
      confirm: 'frontend',
    })
  })

  it('数据卷：>50 条分页，第 2 页看到第 51 条，刷新变少后夹回第 1 页', async () => {
    const many = {
      items: Array.from({ length: 55 }, (_, index) => ({
        name: 'vol-' + String(index + 1).padStart(2, '0'),
        driver: 'local',
        mountpoint: '/var/lib/docker/volumes/vol-' + String(index + 1).padStart(2, '0') + '/_data',
      })),
    }
    let rounds = 0
    const fake = setup({
      'GET /volumes': () => {
        rounds += 1
        return clone(rounds === 1 ? many : { items: many.items.slice(0, 30) })
      },
    })
    fake.renderPage('/containers?tab=volumes')

    expect(await screen.findByText('vol-01')).toBeInTheDocument()
    expect(screen.getByText('第 1 / 2 页 · 共 55 条')).toBeInTheDocument()
    expect(screen.queryByText('vol-51')).toBeNull()

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '下一页' }))
    expect(await screen.findByText('vol-51')).toBeInTheDocument()
    expect(screen.getByText('第 2 / 2 页 · 共 55 条')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '刷新' }))
    await waitFor(() => expect(screen.queryByText('第 2 / 2 页 · 共 55 条')).toBeNull())
    expect(await screen.findByText('vol-01')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '下一页' })).toBeNull()
    expect(screen.queryByText('vol-51')).toBeNull()
  })
})

/* ============================================================
 * 网络 / 数据卷：添加、使用中、备注
 * ============================================================ */

describe('网络与数据卷管理', () => {
  it('添加网络：合法名称走 network_create，成功提示并刷新列表后关框', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=networks')
    await screen.findByText('frontend')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '添加网络' }))
    const dialog = await screen.findByRole('dialog', { name: '添加网络' })
    await user.type(within(dialog).getByLabelText('名称'), 'backend_net')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))

    await waitFor(() => expect(bodiesFor(fake.calls, 'network_create')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'network_create')[0]).toEqual({
      params: { name: 'backend_net' },
      dry_run: false,
    })
    expect(env.toast.success).toHaveBeenCalledWith('已创建网络 backend_net')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '添加网络' })).toBeNull())
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/networks').length).toBeGreaterThanOrEqual(2))
  })

  it('添加数据卷：空名拦住；合法名称走 volume_create 并刷新', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=volumes')
    await screen.findByText('data')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '添加数据卷' }))
    const dialog = await screen.findByRole('dialog', { name: '添加数据卷' })

    await user.click(within(dialog).getByRole('button', { name: '创建' }))
    expect(await within(dialog).findByText('名称不能为空。')).toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'volume_create')).toHaveLength(0)

    await user.type(within(dialog).getByLabelText('名称'), 'app_data')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'volume_create')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'volume_create')[0]).toEqual({
      params: { name: 'app_data' },
      dry_run: false,
    })
    expect(env.toast.success).toHaveBeenCalledWith('已创建数据卷 app_data')
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/volumes').length).toBeGreaterThanOrEqual(2))
  })

  it('添加网络：非法字符在前端拦住，不发剧本请求', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=networks')
    await screen.findByText('frontend')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '添加网络' }))
    const dialog = await screen.findByRole('dialog', { name: '添加网络' })
    await user.type(within(dialog).getByLabelText('名称'), 'bad name')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))
    expect(await within(dialog).findByText(/必须以字母或数字开头/)).toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'network_create')).toHaveLength(0)
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('网络使用中列：容器名徽标 + 完整名单 title；无使用方显示 —', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=networks')
    await screen.findByText('frontend')

    const row = rowFor('frontend')
    expect(within(row).getByText('web-nginx-1')).toBeInTheDocument()
    expect(within(row).getByTitle('容器：web-nginx-1')).toBeInTheDocument()

    const idle = rowFor('isolated')
    expect(within(idle).getAllByText('—').length).toBeGreaterThanOrEqual(1)
    expect(within(idle).queryByTitle(/容器：/)).toBeNull()
  })

  it('数据卷使用中列：首个容器名 + N，完整名单在 title', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=volumes')
    await screen.findByText('data')
    const row = rowFor('data')
    expect(within(row).getByText('web-nginx-1')).toBeInTheDocument()
    expect(within(row).getByText('+1')).toBeInTheDocument()
    expect(within(row).getByTitle('容器：web-nginx-1、db-1')).toBeInTheDocument()
  })

  it('网络备注：行内编辑按 Enter 保存 PUT /networks/{name}/note 并刷新', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=networks')
    await screen.findByText('frontend')
    const user = userEvent.setup()
    const row = rowFor('frontend')
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const input = within(row).getByLabelText('网络备注：frontend')
    await user.clear(input)
    await user.type(input, '对外入口 A')
    await user.keyboard('{Enter}')

    await waitFor(() => expect(fake.calls.filter((call) => call.method === 'PUT')).toHaveLength(1))
    const put = fake.calls.find((call) => call.method === 'PUT')!
    expect(put.path).toBe('/networks/frontend/note')
    expect(put.body).toEqual({ note: '对外入口 A' })
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/networks').length).toBeGreaterThanOrEqual(2))
  })

  it('数据卷备注：保存按钮 PUT /volumes/{name}/note；>200 字符禁用保存且不发请求', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=volumes')
    await screen.findByText('data')
    const user = userEvent.setup()

    let row = rowFor('data')
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    let input = within(row).getByLabelText('数据卷备注：data')
    await user.clear(input)
    await user.type(input, '生产数据卷')
    await user.click(within(row).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(fake.calls.filter((call) => call.method === 'PUT')).toHaveLength(1))
    const put = fake.calls.find((call) => call.method === 'PUT')!
    expect(put.path).toBe('/volumes/data/note')
    expect(put.body).toEqual({ note: '生产数据卷' })

    /* 空备注用「添加备注」进入编辑；超长就地拦住。 */
    row = rowFor('app_logs')
    await user.click(within(row).getByRole('button', { name: '添加备注' }))
    input = within(row).getByLabelText('数据卷备注：app_logs')
    fireEvent.change(input, { target: { value: 'x'.repeat(201) } })
    expect(within(row).getByText('201/200')).toBeInTheDocument()
    expect(within(row).getByRole('button', { name: '保存' })).toBeDisabled()
    expect(fake.calls.filter((call) => call.method === 'PUT')).toHaveLength(1)
  })
})

/* ============================================================
 * 清理范围（按入口收窄）
 * ============================================================ */

describe('清理范围', () => {
  function scopeValues(dialog: HTMLElement): string[] {
    return within(dialog).getAllByRole('option').map((option) => (option as HTMLOptionElement).value)
  }

  it('本地镜像：清理只提供悬空镜像', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '清理…' }))
    const dialog = await screen.findByRole('dialog', { name: '清理未使用对象' })
    expect(within(dialog).getByLabelText('清理范围')).toHaveValue('dangling_images')
    expect(scopeValues(dialog)).toEqual(['dangling_images'])
    expect(within(dialog).getByRole('option', { name: /悬空镜像/ })).toBeInTheDocument()
    expect(within(dialog).queryByRole('option', { name: /已停止容器/ })).toBeNull()
  })

  it('容器：清理只提供已停止容器', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '清理…' }))
    const dialog = await screen.findByRole('dialog', { name: '清理未使用对象' })
    expect(within(dialog).getByLabelText('清理范围')).toHaveValue('stopped_containers')
    expect(scopeValues(dialog)).toEqual(['stopped_containers'])
  })

  it('网络：清理未使用网络打开只含未使用网络的对话框，逐条删除不变', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=networks')
    await screen.findByText('frontend')
    expect(within(rowFor('frontend')).getByRole('button', { name: /删除/ })).toBeInTheDocument()

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '清理未使用网络' }))
    const dialog = await screen.findByRole('dialog', { name: '清理未使用对象' })
    expect(within(dialog).getByLabelText('清理范围')).toHaveValue('unused_networks')
    expect(scopeValues(dialog)).toEqual(['unused_networks'])
    expect(within(dialog).getByRole('option', { name: /未使用网络/ })).toBeInTheDocument()
  })

  it('数据卷：清理只提供未使用数据卷', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=volumes')
    await screen.findByText('data')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '清理未使用卷' }))
    const dialog = await screen.findByRole('dialog', { name: '清理未使用对象' })
    expect(within(dialog).getByLabelText('清理范围')).toHaveValue('unused_volumes')
    expect(scopeValues(dialog)).toEqual(['unused_volumes'])
  })

  it('总览：通用清理仍提供全部五个范围', async () => {
    const fake = setup()
    fake.renderPage('/containers')
    await screen.findByText('磁盘占用')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '清理…' }))
    const dialog = await screen.findByRole('dialog', { name: '清理未使用对象' })
    expect(within(dialog).getByLabelText('清理范围')).toHaveValue('dangling_images')
    expect(scopeValues(dialog)).toEqual([
      'dangling_images',
      'stopped_containers',
      'unused_networks',
      'build_cache',
      'unused_volumes',
    ])
  })
})

/* ============================================================
 * 动作后的数据刷新（清理 / 删除）
 * ============================================================ */

describe('动作后的数据刷新', () => {
  async function executeCleanup(user: ReturnType<typeof userEvent.setup>) {
    await user.click(screen.getByRole('button', { name: /清理…/ }))
    const dialog = await screen.findByRole('dialog', { name: '清理未使用对象' })
    await user.click(within(dialog).getByRole('button', { name: '执行清理' }))
    const confirm = await screen.findByRole('dialog', { name: '执行清理剧本' })
    await user.click(within(confirm).getByRole('button', { name: '执行清理' }))
  }

  it('清理成功：整域失效 Docker 查询并重取当前页签，刷新完成后才关框', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const spy = vi.spyOn(fake.client, 'invalidateQueries')
    const user = userEvent.setup()
    await executeCleanup(user)

    await waitFor(() => expect(bodiesFor(fake.calls, 'docker_cleanup')).toHaveLength(2))
    expect(env.toast.success).toHaveBeenCalledWith('清理完成')
    await waitFor(() => expect(spy).toHaveBeenCalledWith({ queryKey: ['containers'], refetchType: 'all' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '清理未使用对象' })).toBeNull())
    /* onCompleted 在 onClose 之前被 await：框关掉时镜像列表与状态已经重取。 */
    expect(callsTo(fake.calls, 'GET', '/images').length).toBeGreaterThanOrEqual(2)
    expect(callsTo(fake.calls, 'GET', '/containers/status').length).toBeGreaterThanOrEqual(2)
  })

  it('清理失败：不出成功提示、不触发整域失效，对话框保留错误', async () => {
    const fake = setup({
      'POST /playbooks/docker_cleanup/run': () => ({ run: failedRun('docker_cleanup', '清理', 'daemon 拒绝') }),
    })
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const spy = vi.spyOn(fake.client, 'invalidateQueries')
    const user = userEvent.setup()
    await executeCleanup(user)

    expect(await screen.findByText('预演没有通过，未改动系统。清理：daemon 拒绝')).toBeInTheDocument()
    expect(env.toast.success).not.toHaveBeenCalled()
    expect(spy).not.toHaveBeenCalled()
    expect(callsTo(fake.calls, 'GET', '/images')).toHaveLength(1)
  })

  it('删除容器成功：整域失效并重取容器列表，成功提示与执行报告保持', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('db-1')
    const spy = vi.spyOn(fake.client, 'invalidateQueries')
    const user = await openMenu('操作：db-1')
    await user.click(screen.getByRole('menuitem', { name: '删除' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), 'db-1')
    await user.click(within(dialog).getByRole('button', { name: '删除容器' }))

    await waitFor(() => expect(bodiesFor(fake.calls, 'container_remove')).toHaveLength(1))
    await waitFor(() => expect(spy).toHaveBeenCalledWith({ queryKey: ['containers'], refetchType: 'all' }))
    expect(env.toast.success).toHaveBeenCalledWith('已删除容器 db-1')
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/containers').length).toBeGreaterThanOrEqual(2))
  })

  it('删除镜像失败：只报错与执行报告，不显示成功也不触发整域失效', async () => {
    const fake = setup({
      'POST /playbooks/image_remove/run': () => ({ run: failedRun('image_remove', '删除镜像', '镜像被占用') }),
    })
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const spy = vi.spyOn(fake.client, 'invalidateQueries')
    const user = userEvent.setup()
    await user.click(within(rowFor('nginx:1.25')).getByRole('button', { name: /删除/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('输入确认'), 'nginx:1.25')
    await user.click(within(dialog).getByRole('button', { name: '删除镜像' }))

    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith('删除镜像 nginx:1.25 失败：删除镜像：镜像被占用'))
    expect(env.toast.success).not.toHaveBeenCalled()
    expect(spy).not.toHaveBeenCalled()
    expect(callsTo(fake.calls, 'GET', '/images')).toHaveLength(1)
  })
})

/* ============================================================
 * Compose
 * ============================================================ */

describe('Compose', () => {
  it('managed 与外部项目都有启停/拉取；file=null 与多配置文件项目只读', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')

    for (const name of ['shop', 'ext']) {
      await openMenu('Compose 操作：' + name)
      expect(screen.getByRole('menuitem', { name: '启动' })).not.toHaveAttribute('data-disabled')
      expect(screen.getByRole('menuitem', { name: '停止' })).not.toHaveAttribute('data-disabled')
      fireEvent.keyDown(document, { key: 'Escape' })
    }

    const extItem = projectItem('ext')
    expect(within(extItem).getByText('外部')).toBeInTheDocument()
    expect(within(extItem).getByTitle('/srv/ext')).toBeInTheDocument()
    expect(within(extItem).queryByRole('button', { name: '查看容器' })).toBeNull()
    expect(screen.getByText(/外部项目原地操作，不迁移文件/)).toBeInTheDocument()

    const ghostItem = projectItem('ghostproj')
    expect(within(ghostItem).getByRole('button', { name: '查看容器' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Compose 操作：ghostproj' })).toBeNull()

    const multiItem = projectItem('multi')
    expect(within(multiItem).getByRole('button', { name: '查看容器' })).toBeInTheDocument()
    expect(within(multiItem).getByText('多配置文件')).toBeInTheDocument()
    expect(within(multiItem).getByText('面板不操作')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Compose 操作：multi' })).toBeNull()

    /* 项目行仍给计数与服务清单（旧卡片的覆盖迁移到工作台）。 */
    const shopItem = projectItem('shop')
    expect(within(shopItem).getByText('1/2 容器')).toBeInTheDocument()
    expect(within(shopItem).getByText('web、db')).toBeInTheDocument()
    expect(within(projectItem('ghostproj')).getByText('worker')).toBeInTheDocument()
  })

  it('缺文件与软链项目只读、显示原因标签；正常/未检查项目不变', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('gone')

    for (const name of ['gone', 'linked']) {
      const item = projectItem(name)
      expect(within(item).getByRole('button', { name: '查看容器' })).toBeInTheDocument()
      expect(screen.queryByRole('button', { name: 'Compose 操作：' + name })).toBeNull()
    }

    const goneItem = projectItem('gone')
    expect(within(goneItem).getByText('外部')).toBeInTheDocument()
    const missingBadge = within(goneItem).getByText('配置缺失')
    expect(missingBadge.getAttribute('title')).toContain(
      '面板不会启动/停止/拉取，请先在宿主修复配置路径或改用真实文件',
    )
    expect(within(goneItem).queryByText('配置是软链')).toBeNull()

    const linkedItem = projectItem('linked')
    expect(within(linkedItem).getByText('外部')).toBeInTheDocument()
    const symlinkBadge = within(linkedItem).getByText('配置是软链')
    expect(symlinkBadge.getAttribute('title')).toContain('配置文件是软链')
    expect(symlinkBadge.getAttribute('title')).toContain(
      '面板不会启动/停止/拉取，请先在宿主修复配置路径或改用真实文件',
    )
    expect(within(linkedItem).queryByText('配置缺失')).toBeNull()

    // 正常文件（或旧接口未检查）的项目行为不变。
    for (const name of ['shop', 'ext']) {
      expect(screen.getByRole('button', { name: 'Compose 操作：' + name })).toBeInTheDocument()
    }
    expect(screen.getByText(/配置缺失或软链的项目不操作/)).toBeInTheDocument()
  })

  it('停止对话框：外部项目缺文件/软链时禁用并说明原因', async () => {
    const renderDialog = (project: ComposeProject) => {
      const fake = makeApi(baseHandlers())
      const view = render(
        <ComposeStopDialog
          open
          project={project}
          onClose={() => undefined}
          runs={createRuns({ api: fake.api })}
          onDone={() => undefined}
          onRun={() => undefined}
        />,
      )
      return { ...view, fake }
    }

    const missing = renderDialog({
      name: 'gone', managed: false, file: '/srv/gone/compose.yaml',
      file_exists: false, file_is_symlink: false,
    })
    const missingDialog = await screen.findByRole('dialog', { name: /停止 Compose 项目 gone/ })
    const missingStop = within(missingDialog).getByRole('button', { name: '停止' })
    expect(missingStop).toBeDisabled()
    expect(missingStop.getAttribute('title')).toContain('配置文件不存在')
    expect(missingStop.getAttribute('title')).toContain(
      '面板不会启动/停止/拉取，请先在宿主修复配置路径或改用真实文件',
    )
    expect(bodiesFor(missing.fake.calls, 'compose_host_down')).toHaveLength(0)
    missing.unmount()

    renderDialog({
      name: 'linked', managed: false, file: '/srv/linked/compose.yaml',
      file_exists: false, file_is_symlink: true,
    })
    const linkedDialog = await screen.findByRole('dialog', { name: /停止 Compose 项目 linked/ })
    const linkedStop = within(linkedDialog).getByRole('button', { name: '停止' })
    expect(linkedStop).toBeDisabled()
    expect(linkedStop.getAttribute('title')).toContain('配置文件是软链')
  })

  it('查看容器：跳到容器分段并按项目过滤；显示全部恢复', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('ghostproj')
    const user = userEvent.setup()
    await user.click(within(projectItem('ghostproj')).getByRole('button', { name: '查看容器' }))
    expect(await screen.findByText('只看 Compose 项目 ghostproj 的容器。')).toBeInTheDocument()
    expect(screen.getByText('这个 Compose 项目没有运行中的容器。')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '显示全部' }))
    expect(await findContainerRow('web-nginx-1')).toBeInTheDocument()
  })

  it('刷新项目数据：项目列表与容器都重新请求', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    const user = await selectProject('shop')
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/compose/projects')).toHaveLength(1))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/containers').length).toBeGreaterThanOrEqual(1))

    await user.click(screen.getByRole('button', { name: '刷新项目数据' }))

    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/compose/projects')).toHaveLength(2))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/containers').length).toBeGreaterThanOrEqual(2))
  })

  it('启动：compose_up dryThenRun，file 来自接口', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    const user = await openMenu('Compose 操作：shop')
    await user.click(screen.getByRole('menuitem', { name: '启动' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_up')).toHaveLength(2))
    const expected = { project: 'shop', file: '/var/lib/zaobot/compose/shop/compose.yaml' }
    expect(bodiesFor(fake.calls, 'compose_up')).toEqual([
      { params: expected, dry_run: true },
      { params: expected, dry_run: false },
    ])
    expect(env.toast.success).toHaveBeenCalledWith('已启动 Compose 项目 shop')
  })

  it('外部项目启动/拉取：走 compose_host_*，file 用接口的真实配置路径', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('ext')
    let user = await openMenu('Compose 操作：ext')
    await user.click(screen.getByRole('menuitem', { name: '启动' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_host_up')).toHaveLength(2))
    const expected = { project: 'ext', file: '/srv/ext/docker-compose.prod.yml' }
    expect(bodiesFor(fake.calls, 'compose_host_up')).toEqual([
      { params: expected, dry_run: true },
      { params: expected, dry_run: false },
    ])
    expect(env.toast.success).toHaveBeenCalledWith('已启动 Compose 项目 ext')

    await user.click(within(screen.getByRole('dialog', { name: /执行结果/ })).getByRole('button', { name: '关闭' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /执行结果/ })).toBeNull())
    user = await openMenu('Compose 操作：ext')
    await user.click(screen.getByRole('menuitem', { name: '拉取' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_host_pull')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'compose_host_pull')).toEqual([
      { params: expected, dry_run: true },
      { params: expected, dry_run: false },
    ])
  })

  it('外部项目停止：compose_host_down，file 带真实路径，默认不删卷', async () => {
    const fake = setup({ 'GET /compose/projects': () => clone(COMPOSE_STOPPED) })
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('ext')
    const user = await openMenu('Compose 操作：ext')
    await user.click(screen.getByRole('menuitem', { name: '停止' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('外部项目不由面板管理')
    expect(dialog.textContent).toContain('卸载 ZaoBot 也不会停止这些容器')
    await user.click(within(dialog).getByRole('button', { name: '停止' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_host_down')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'compose_host_down')[0]).toEqual({
      params: {
        project: 'ext',
        file: '/srv/ext/docker-compose.prod.yml',
        remove_volumes: 'false',
      },
      dry_run: false,
    })
    expect(bodiesFor(fake.calls, 'compose_down')).toHaveLength(0)
  })

  it('停止：默认 remove_volumes=false；勾选删除卷后必须输入项目名', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    const user = await openMenu('Compose 操作：shop')
    await user.click(screen.getByRole('menuitem', { name: '停止' }))
    let dialog = await screen.findByRole('dialog')
    expect(within(dialog).queryByLabelText('输入确认')).toBeNull()
    await user.click(within(dialog).getByRole('button', { name: '停止' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_down')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'compose_down')[0]).toEqual({
      params: { project: 'shop', remove_volumes: 'false' },
      dry_run: false,
    })

    // 成功后会打开执行报告；先关掉，背景的菜单才不在 aria-hidden 下。
    await user.click(within(screen.getByRole('dialog', { name: /执行结果/ })).getByRole('button', { name: '关闭' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /执行结果/ })).toBeNull())
    await openMenu('Compose 操作：shop')
    await user.click(screen.getByRole('menuitem', { name: '停止' }))
    dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByLabelText(/同时删除命名卷/))
    const submit = within(dialog).getByRole('button', { name: '停止并删除卷' })
    expect(submit).toBeDisabled()
    await user.type(within(dialog).getByLabelText('输入项目名确认'), 'shop')
    expect(submit).not.toBeDisabled()
    await user.click(submit)
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_down')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'compose_down')[1]).toEqual({
      params: { project: 'shop', remove_volumes: 'true' },
      dry_run: false,
    })
    expect(env.toast.success).toHaveBeenCalledWith('已停止 Compose 项目 shop 并删除命名卷')
  })

  it('已停止项目：状态已停止，启动可用、停止禁用', async () => {
    const fake = setup({ 'GET /compose/projects': () => clone(COMPOSE_STOPPED) })
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('parked')
    expect(within(projectItem('parked')).getByText('已停止')).toBeInTheDocument()
    expect(within(projectItem('parked')).getByText('无服务')).toBeInTheDocument()
    await openMenu('Compose 操作：parked')
    expect(screen.getByRole('menuitem', { name: '启动' })).not.toHaveAttribute('data-disabled')
    expect(screen.getByRole('menuitem', { name: '停止' })).toHaveAttribute('data-disabled')
    expect(screen.getByRole('menuitem', { name: '停止' })).toHaveAttribute('title', '项目已经停止')
  })

  it('新建：非法项目名与重名在前端拦住，不发校验', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: /新建编排/ }))
    const dialog = await screen.findByRole('dialog')
    const name = within(dialog).getByLabelText(/项目名/)
    await user.type(name, 'My App')
    await user.click(within(dialog).getByRole('button', { name: '校验' }))
    expect(await within(dialog).findByText(/小写字母或数字/)).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/compose/validate')).toHaveLength(0)

    await user.clear(name)
    await user.type(name, 'shop')
    await user.click(within(dialog).getByRole('button', { name: '校验' }))
    expect(await within(dialog).findByText('项目 shop 已存在，换一个名字。')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/compose/validate')).toHaveLength(0)
  })

  it('新建：校验展示服务清单与 volumes 原文；保存确认后 compose_apply', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: /新建编排/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/项目名/), 'myapp')
    const yaml = 'services:\n  web:\n    image: nginx\n    volumes:\n      - /srv/data:/data\nvolumes:\n  cache:\n'
    await setComposeText(dialog, 'compose-yaml-editor', yaml)
    await user.click(within(dialog).getByRole('button', { name: '校验' }))
    expect(await within(dialog).findByText(/将启动 3 个服务：web、db、cache/)).toBeInTheDocument()
    expect(within(dialog).getAllByText(/\/srv\/data:\/data/).length).toBeGreaterThan(0)
    expect(within(dialog).getAllByText(/cache:/).length).toBeGreaterThan(0)
    expect(callsTo(fake.calls, 'POST', '/compose/validate')).toHaveLength(1)
    expect(callsTo(fake.calls, 'POST', '/compose/validate')[0].body).toEqual({ project: 'myapp', yaml })

    await user.click(within(dialog).getByRole('button', { name: '保存并启动' }))
    const confirm = await screen.findByRole('dialog', { name: /创建 Compose 项目 myapp/ })
    expect(confirm.textContent).toContain('3 个服务')
    expect(confirm.textContent).toContain('拉取镜像并启动容器')
    await user.click(within(confirm).getByRole('button', { name: '保存并启动' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_apply')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'compose_apply')[0]).toEqual({
      params: { project: 'myapp', file_content: yaml },
      dry_run: false,
    })
    expect(env.toast.success).toHaveBeenCalledWith('已启动 Compose 项目 myapp')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /新建 Compose 项目/ })).toBeNull())
  })

  it('新建：后端同名守卫拒绝时对话框不关，错误在项目名字段', async () => {
    const fake = setup({
      'POST /playbooks/compose_apply/run': () => ({ run: failedRun('compose_apply', '检查同名项目', GUARD) }),
    })
    fake.renderPage('/containers?tab=compose')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: /新建编排/ }))
    let dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/项目名/), 'myapp')
    await setComposeText(dialog, 'compose-yaml-editor', YAML)
    await user.click(within(dialog).getByRole('button', { name: '保存并启动' }))
    const confirm = await screen.findByRole('dialog', { name: /创建 Compose 项目 myapp/ })
    await user.click(within(confirm).getByRole('button', { name: '保存并启动' }))

    await waitFor(() => expect(screen.getByRole('dialog', { name: /新建 Compose 项目/ })).toBeInTheDocument())
    dialog = screen.getByRole('dialog', { name: /新建 Compose 项目/ })
    expect(await within(dialog).findByText(GUARD)).toBeInTheDocument()
    const input = within(dialog).getByLabelText(/项目名/)
    expect(input).toHaveAttribute('aria-invalid', 'true')
    await waitFor(() => expect(input).toHaveFocus())
    expect(env.toast.error).not.toHaveBeenCalled()
    expect(screen.queryByRole('dialog', { name: /执行结果/ })).toBeNull()
  })
})

/* ============================================================
 * Compose 工作台（三栏）
 * ============================================================ */

describe('Compose 工作台', () => {
  it('未选中：中间与右侧显示选择提示，且不请求配置/日志', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    expect(screen.getByText('选择一个编排项目。')).toBeInTheDocument()
    expect(screen.getByText('配置预览。')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/compose/projects/shop/config')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/compose/projects/shop/logs')).toHaveLength(0)
  })

  it('选中项目：中间容器/项目日志与右侧 compose、.env 预览；打开容器页保留过滤', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    const user = await selectProject('shop')

    expect(await screen.findByRole('button', { name: '查看容器日志：web-nginx-1' })).toBeInTheDocument()
    expect(await screen.findByText(/listening on :80/)).toBeInTheDocument()
    expect(await screen.findByText(/image: nginx:1.25/)).toBeInTheDocument()
    expect(await screen.findByText(/TZ=Asia\/Shanghai/)).toBeInTheDocument()
    expect(screen.getByText('/var/lib/zaobot/compose/shop/compose.yaml')).toBeInTheDocument()
    expect(screen.getByText('/var/lib/zaobot/compose/shop/.env')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/compose/projects/shop/config')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/compose/projects/shop/logs').length).toBeGreaterThanOrEqual(1)

    await user.click(screen.getByRole('button', { name: '打开容器页' }))
    expect(await screen.findByText('只看 Compose 项目 shop 的容器。')).toBeInTheDocument()
  })

  it('点容器行：日志切到该容器；日志来源可切回项目日志', async () => {
    const fake = setup({
      'GET /containers/web-nginx-1/logs': () => ({ text: 'container log line\n' }),
    })
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    const user = await selectProject('shop')
    await user.click(await screen.findByRole('button', { name: '查看容器日志：web-nginx-1' }))
    expect(await screen.findByText('container log line')).toBeInTheDocument()

    const source = screen.getByLabelText('日志来源')
    expect(source).toHaveValue('web-nginx-1')
    await user.selectOptions(source, '')
    expect(await screen.findByText(/listening on :80/)).toBeInTheDocument()
  })

  it('搜索：按名称过滤项目列表，清空恢复', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    const user = userEvent.setup()
    await user.type(screen.getByLabelText('搜索编排项目'), 'ext')
    expect(within(projectList()).queryByRole('button', { name: '选择编排项目 shop' })).toBeNull()
    expect(within(projectList()).getByRole('button', { name: '选择编排项目 ext' })).toBeInTheDocument()
    await user.clear(screen.getByLabelText('搜索编排项目'))
    expect(within(projectList()).getByRole('button', { name: '选择编排项目 shop' })).toBeInTheDocument()
  })

  it('配置缺失与软链：右侧给出原因，不渲染配置 pre', async () => {
    const fake = setup({
      'GET /compose/projects/shop/config': () => ({
        project: 'shop',
        compose: {
          path: '/var/lib/zaobot/compose/shop/compose.yaml',
          exists: false, is_symlink: false, content: null,
        },
        env: {
          path: '/var/lib/zaobot/compose/shop/.env',
          exists: false, is_symlink: true, content: null,
        },
      }),
    })
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    await selectProject('shop')
    expect(await screen.findByText(/文件不存在，面板没有可预览的内容/)).toBeInTheDocument()
    expect(await screen.findByText(/该文件是软链；面板只读预览/)).toBeInTheDocument()
    expect(screen.getByLabelText('compose.yaml 配置').querySelector('pre')).toBeNull()
    expect(screen.getByLabelText('.env 配置').querySelector('pre')).toBeNull()
  })

  it('配置过大或为空：提示清晰且没有复制按钮', async () => {
    const fake = setup({
      'GET /compose/projects/shop/config': () => ({
        project: 'shop',
        compose: {
          path: '/var/lib/zaobot/compose/shop/compose.yaml',
          exists: true, too_large: true, content: null,
        },
        env: {
          path: '/var/lib/zaobot/compose/shop/.env',
          exists: true, too_large: false, content: '',
        },
      }),
    })
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    await selectProject('shop')
    expect(await screen.findByText('文件过大，未加载预览；请到文件页查看。')).toBeInTheDocument()
    expect(screen.getByText('文件为空。')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^复制 / })).toBeNull()
  })

  it('复制按钮把 compose 内容写入剪贴板', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('shop')
    /* userEvent.setup() 会把 navigator.clipboard 换成可读写的替身。 */
    const user = await selectProject('shop')
    await user.click(await screen.findByRole('button', { name: '复制 compose.yaml 内容' }))
    expect(await screen.findByText('已复制')).toBeInTheDocument()
    expect(await navigator.clipboard.readText()).toContain('image: nginx:1.25')
  })

  it('新建：.env 与 compose 一起提交，但确认文案不展示 .env 内容', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: /新建编排/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/项目名/), 'withenv')
    const yaml = 'services:\n  web:\n    image: nginx\n    env_file: .env\n'
    await setComposeText(dialog, 'compose-yaml-editor', yaml)
    await setComposeText(dialog, 'compose-env-editor', 'FOO=bar\n')
    await user.click(within(dialog).getByRole('button', { name: '保存并启动' }))
    const confirm = await screen.findByRole('dialog', { name: /创建 Compose 项目 withenv/ })
    expect(confirm.textContent).not.toContain('FOO=bar')
    expect(confirm.textContent).toContain('同时写入 .env')
    await user.click(within(confirm).getByRole('button', { name: '保存并启动' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_apply')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'compose_apply')[0]).toEqual({
      params: { project: 'withenv', file_content: yaml, env_content: 'FOO=bar\n' },
      dry_run: false,
    })
  })

  it('编辑配置：预填 compose/.env，保存用同一项目名并刷新配置', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '选择编排项目 shop' }))
    await screen.findByText('/var/lib/zaobot/compose/shop/compose.yaml')
    await user.click(await screen.findByRole('button', { name: '编辑配置' }))
    const dialog = await screen.findByRole('dialog', { name: '编辑 Compose 项目 shop' })
    await waitFor(() => expect(composeEditor(dialog, 'compose-yaml-editor')?.state.doc.toString()).toContain('nginx:1.25'))
    expect(composeEditor(dialog, 'compose-env-editor')?.state.doc.toString()).toContain('TZ=Asia/Shanghai')
    expect(within(dialog).queryByLabelText(/项目名/)).toBeNull()
    const nextYaml = 'services:\n  web:\n    image: nginx:1.27\n'
    await setComposeText(dialog, 'compose-yaml-editor', nextYaml)
    await setComposeText(dialog, 'compose-env-editor', 'TZ=UTC\n')
    await user.click(within(dialog).getByRole('button', { name: '保存并重启' }))
    const confirm = await screen.findByRole('dialog', { name: '保存并重启 Compose 项目 shop' })
    expect(confirm.textContent).not.toContain('TZ=UTC')
    await user.click(within(confirm).getByRole('button', { name: '保存并重启' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_apply')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'compose_apply')[0]).toEqual({
      params: { project: 'shop', file_content: nextYaml, env_content: 'TZ=UTC\n' },
      dry_run: false,
    })
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/compose/projects/shop/config').length).toBeGreaterThan(1))
  })

  it('外部项目不提供配置编辑入口', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: '选择编排项目 ext' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/compose/projects/ext/config')).toHaveLength(1))
    expect(screen.queryByRole('button', { name: '编辑配置' })).toBeNull()
  })

  it('空列表：显示空态，新建编排打开模板对话框', async () => {
    const fake = setup({ 'GET /compose/projects': () => ({ items: [] }) })
    fake.renderPage('/containers?tab=compose')
    expect(await screen.findByText('没有 Compose 项目。')).toBeInTheDocument()
    const buttons = screen.getAllByRole('button', { name: '新建编排' })
    expect(buttons.length).toBeGreaterThanOrEqual(1)
    const user = userEvent.setup()
    await user.click(buttons[0])
    expect(await screen.findByRole('dialog', { name: /新建 Compose 项目/ })).toBeInTheDocument()
  })
})

/* ============================================================
 * 列语义 / 转义
 * ============================================================ */

describe('列语义与转义', () => {
  it('容器表：桌面表格在 <960 隐藏，镜像/端口弹性列，操作列固定宽', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const table = screen.getByRole('table')
    expect(table.className).toContain('max-[959px]:hidden')

    const body = tableBody()
    const imageCell = within(body).getByText('nginx:1.25')
    expect(imageCell).toHaveAttribute('title', 'nginx:1.25')
    expect(imageCell.closest('td')?.className).toContain('w-[30%]')
    const portsCell = within(body).getByText('0.0.0.0:8080->80/tcp, :::8080->80/tcp')
    expect(portsCell.closest('td')?.className).toContain('w-[45%]')
    expect(portsCell).toHaveAttribute('title', '0.0.0.0:8080->80/tcp, :::8080->80/tcp')

    const heads = screen.getAllByRole('columnheader')
    expect(heads[heads.length - 1].className).toContain('w-24')
    expect(heads[0].className).toContain('sticky')
  })

  it('窄屏容器卡片：名称、镜像、端口、状态与操作菜单', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const cards = screen.getByLabelText('容器列表')
    expect(within(cards).getByText('web-nginx-1')).toBeInTheDocument()
    expect(within(cards).getByText('nginx:1.25')).toBeInTheDocument()
    expect(within(cards).getByText('0.0.0.0:8080->80/tcp, :::8080->80/tcp')).toBeInTheDocument()
    expect(within(cards).getByText('运行中')).toBeInTheDocument()
    expect(within(cards).getByRole('button', { name: '卡片操作：web-nginx-1' })).toBeInTheDocument()

    const user = userEvent.setup()
    await user.click(within(cards).getByRole('button', { name: '查看容器详情：web-nginx-1' }))
    expect(await screen.findByRole('dialog')).toBeInTheDocument()
  })

  it('外部字符串按文本渲染（React 转义），不生成元素', async () => {
    const evil = clone(LIST)
    evil.items[0].name = '<img src=x onerror=alert(1)>'
    const fake = setup({ 'GET /containers': () => evil })
    fake.renderPage()
    expect(await findContainerRow('<img src=x onerror=alert(1)>')).toBeInTheDocument()
    expect(document.querySelector('img[src="x"]')).toBeNull()
  })

  it('Compose 项目行：工作目录与「外部」标记在同一行里', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByText('ext')
    const item = projectItem('ext')
    const dir = within(item).getByTitle('/srv/ext')
    const external = within(item).getByText('外部')
    expect(item.contains(dir)).toBe(true)
    expect(item.contains(external)).toBe(true)
    expect(dir.closest('li')).toBe(item)
  })
})

/* ============================================================
 * 容器视图切换（列表 / 卡片）
 * ============================================================ */

describe('容器视图切换', () => {
  const VIEW_KEY = 'zaobot.containers.view'
  let saved: string | null = null

  beforeEach(() => {
    saved = localStorage.getItem(VIEW_KEY)
    localStorage.removeItem(VIEW_KEY)
  })

  afterEach(() => {
    if (saved == null) localStorage.removeItem(VIEW_KEY)
    else localStorage.setItem(VIEW_KEY, saved)
  })

  it('默认列表：表格渲染、容器卡片不渲染', async () => {
    const fake = setup()
    fake.renderPage()
    expect(await findContainerRow('web-nginx-1')).toBeInTheDocument()
    expect(screen.queryByLabelText('容器卡片')).toBeNull()

    const group = screen.getByRole('radiogroup', { name: '容器列表视图' })
    expect(within(group).getByRole('radio', { name: '列表视图' })).toHaveAttribute('aria-checked', 'true')
    expect(within(group).getByRole('radio', { name: '卡片视图' })).toHaveAttribute('aria-checked', 'false')
    expect(localStorage.getItem(VIEW_KEY)).toBeNull()
  })

  it('切到卡片：数量与 shown 一致，名称/状态/镜像/端口/Compose 徽标可见，点名称开详情', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const user = userEvent.setup()
    await user.click(screen.getByRole('radio', { name: '卡片视图' }))

    const cards = await screen.findByLabelText('容器卡片')
    expect(screen.queryByRole('table')).toBeNull()
    expect(localStorage.getItem(VIEW_KEY)).toBe('cards')
    expect(within(cards).getAllByRole('button', { name: /^查看容器详情：/ })).toHaveLength(6)
    expect(within(cards).getByText('web-nginx-1')).toBeInTheDocument()
    expect(within(cards).getByText('运行中')).toBeInTheDocument()
    expect(within(cards).getByText('nginx:1.25')).toBeInTheDocument()
    expect(within(cards).getByText('0.0.0.0:8080->80/tcp, :::8080->80/tcp')).toBeInTheDocument()
    expect(within(cards).getByText('shop')).toBeInTheDocument()

    await user.click(within(cards).getByRole('button', { name: '查看容器详情：web-nginx-1' }))
    const drawer = await screen.findByRole('dialog')
    expect(within(drawer).getByText('web-nginx-1')).toBeInTheDocument()
  })

  it('卡片动作菜单：打开并触发启动，参数与表格一致', async () => {
    localStorage.setItem(VIEW_KEY, 'cards')
    const fake = setup()
    fake.renderPage()
    const cards = await screen.findByLabelText('容器卡片')
    const user = userEvent.setup()
    await user.click(within(cards).getByRole('button', { name: '卡片操作：db-1' }))
    const start = screen.getByRole('menuitem', { name: '启动' })
    expect(start).not.toHaveAttribute('data-disabled')
    await user.click(start)
    await waitFor(() => expect(bodiesFor(fake.calls, 'container_ctl')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'container_ctl')[0]).toEqual({
      params: { name: 'db-1', verb: 'start' },
      dry_run: false,
    })
    expect(env.toast.success).toHaveBeenCalledWith('已启动 db-1')
  })

  it('偏好持久化：切卡片后重挂仍是卡片，切回列表后重挂仍是列表', async () => {
    const fake = setup()
    const first = fake.renderPage()
    await findContainerRow('web-nginx-1')
    const user = userEvent.setup()
    await user.click(screen.getByRole('radio', { name: '卡片视图' }))
    expect(await screen.findByLabelText('容器卡片')).toBeInTheDocument()
    expect(localStorage.getItem(VIEW_KEY)).toBe('cards')
    first.unmount()

    const second = fake.renderPage()
    expect(await screen.findByLabelText('容器卡片')).toBeInTheDocument()
    expect(screen.queryByRole('table')).toBeNull()

    await user.click(screen.getByRole('radio', { name: '列表视图' }))
    expect(await screen.findByRole('table')).toBeInTheDocument()
    expect(screen.queryByLabelText('容器卡片')).toBeNull()
    expect(localStorage.getItem(VIEW_KEY)).toBe('list')
    second.unmount()

    fake.renderPage()
    expect(await screen.findByRole('table')).toBeInTheDocument()
    expect(screen.queryByLabelText('容器卡片')).toBeNull()
  })

  it('localStorage 非法值：回落列表视图', async () => {
    localStorage.setItem(VIEW_KEY, 'grid')
    const fake = setup()
    fake.renderPage()
    expect(await findContainerRow('web-nginx-1')).toBeInTheDocument()
    expect(screen.queryByLabelText('容器卡片')).toBeNull()
    expect(screen.getByRole('radio', { name: '列表视图' })).toHaveAttribute('aria-checked', 'true')
  })

  it('localStorage 读写抛错：回落列表且切换不崩', async () => {
    const get = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('storage disabled')
    })
    const set = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('storage disabled')
    })
    try {
      const fake = setup()
      fake.renderPage()
      expect(await findContainerRow('web-nginx-1')).toBeInTheDocument()
      expect(screen.queryByLabelText('容器卡片')).toBeNull()

      const user = userEvent.setup()
      await user.click(screen.getByRole('radio', { name: '卡片视图' }))
      expect(await screen.findByLabelText('容器卡片')).toBeInTheDocument()
      expect(screen.queryByRole('table')).toBeNull()
    } finally {
      get.mockRestore()
      set.mockRestore()
    }
  })
})

/* ============================================================
 * F-12：九页签 / 总览 / 镜像备注 / 容器接入反代 / 快速部署 / 只读设置
 * ============================================================ */

describe('F-12 Docker 九页签', () => {
  function cardByDescription(text: string): HTMLElement {
    const card = screen.getByText(text).closest('[data-slot=card]')
    if (!card) throw new Error('找不到卡片：' + text)
    return card as HTMLElement
  }

  it('总览：daemon 版本、容器计数、镜像/卷/网络计数、df 表；只发 ?df=1', async () => {
    const fake = setup()
    fake.renderPage('/containers')
    expect(await screen.findByText('磁盘占用')).toBeInTheDocument()
    const listCall = fake.calls.find((call) => call.method === 'GET' && call.path === '/containers')
    expect(listCall?.query).toEqual({ df: 1 })
    expect(await screen.findByText('27.1.1')).toBeInTheDocument()

    const containers = cardByDescription('总数 / 运行 / 停止')
    expect(within(containers).getByText('6')).toBeInTheDocument()
    expect(within(containers).getByText('1')).toBeInTheDocument()
    expect(within(containers).getByText('5')).toBeInTheDocument()
    expect(within(cardByDescription('docker image ls')).getByText('3')).toBeInTheDocument()
    expect(within(cardByDescription('docker volume ls')).getByText('2')).toBeInTheDocument()
    expect(within(cardByDescription('docker network ls')).getByText('2')).toBeInTheDocument()

    expect(await screen.findByText('Local Volumes')).toBeInTheDocument()
    expect(screen.getByText('1.2GB')).toBeInTheDocument()
    expect(screen.getByText('640MB (52%)')).toBeInTheDocument()
    expect(document.querySelector('.recharts-wrapper')).toBeNull()
  })

  it('容器行：origin=docker 站点显示域名标签，其它站点不显示', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const row = rowFor('web-nginx-1')
    expect(within(row).getByText('shop.test')).toBeInTheDocument()
    expect(within(rowFor('db-1')).queryByText('shop.test')).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/sites')).toHaveLength(1)
  })

  it('接入网站：运行中且有发布端口可用；预填 127.0.0.1:8080 与容器名', async () => {
    clearProxyPrefill()
    const fake = setup()
    fake.renderPage()
    await findContainerRow('web-nginx-1')
    const user = await openMenu('操作：web-nginx-1')
    const item = screen.getByRole('menuitem', { name: '接入网站（反向代理）' })
    expect(item).not.toHaveAttribute('data-disabled')
    await user.click(item)
    expect(takeProxyPrefill()).toEqual({
      container: 'web-nginx-1',
      port: 8080,
      host: '127.0.0.1',
      domain: '',
    })
    expect(window.location.pathname).toBe('/sites')
    expect(window.location.search).toBe('?type=proxy&create=proxy')
    expect(window.location.hash).toBe('')
    clearProxyPrefill()
  })

  it('接入网站：已停止与无发布端口时禁用并给出原因', async () => {
    const fake = setup()
    fake.renderPage()
    await findContainerRow('db-1')
    const user = await openMenu('操作：db-1')
    const stopped = screen.getByRole('menuitem', { name: '接入网站（反向代理）' })
    expect(stopped).toHaveAttribute('data-disabled')
    expect(stopped).toHaveAttribute('title', '只有运行中的容器可以接入网站')
    await user.keyboard('{Escape}')

    const noPort = setup({
      'GET /containers': () => ({ items: [{ name: 'job-1', image: 'alpine:3.20', state: 'running', ports: '6379/tcp' }] }),
    })
    noPort.renderPage()
    await screen.findAllByText('job-1')
    await openMenu('操作：job-1')
    const item = screen.getByRole('menuitem', { name: '接入网站（反向代理）' })
    expect(item).toHaveAttribute('data-disabled')
    expect(item).toHaveAttribute('title', '容器没有发布端口，先映射端口再接入')
  })

  it('本地镜像：五个筛选按使用关系与保留标记过滤', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const user = userEvent.setup()

    await user.click(screen.getByRole('radio', { name: /已用/ }))
    await waitFor(() => expect(screen.queryByText('redis:7')).toBeNull())
    expect(screen.getByText('nginx:1.25')).toBeInTheDocument()
    expect(screen.queryByText('（无标签）')).toBeNull()

    await user.click(screen.getByRole('radio', { name: /未用/ }))
    await waitFor(() => expect(screen.getByText('redis:7')).toBeInTheDocument())
    expect(screen.queryByText('nginx:1.25')).toBeNull()

    await user.click(screen.getByRole('radio', { name: /可清理/ }))
    await waitFor(() => expect(screen.queryByText('redis:7')).toBeNull())
    expect(screen.getByText('（无标签）')).toBeInTheDocument()

    await user.click(screen.getByRole('radio', { name: /保留/ }))
    await waitFor(() => expect(screen.getByText('redis:7')).toBeInTheDocument())
    expect(screen.queryByText('（无标签）')).toBeNull()

    // 390：筛选条被 SectionCard 的 overflow-hidden 夹住时改为内部横向滚动，选项不缩水。
    const filterGroup = screen.getByLabelText('镜像筛选')
    expect(filterGroup.className).toContain('max-w-full')
    expect(filterGroup.className).toContain('overflow-x-auto')
    expect(filterGroup.className).toContain('[scrollbar-width:none]')
    for (const radio of within(filterGroup).getAllByRole('radio')) {
      expect(radio.className).toContain('shrink-0')
    }
  })

  it('本地镜像：使用中列 hover 给出容器名', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const row = rowFor('nginx:1.25')
    expect(within(row).getByTitle('容器：web-nginx-1')).toBeInTheDocument()
    expect(within(rowFor('redis:7')).getByTitle('没有被容器引用')).toBeInTheDocument()
  })

  it('镜像备注：行内编辑 PUT /images/{id}/note，带 keep 开关', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const user = userEvent.setup()
    const row = rowFor('nginx:1.25')
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const input = within(row).getByLabelText('镜像备注：nginx:1.25')
    await user.clear(input)
    await user.type(input, '改过的备注')
    await user.click(within(row).getByRole('checkbox'))
    await user.click(within(row).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(fake.calls.filter((call) => call.method === 'PUT')).toHaveLength(1))
    const put = fake.calls.find((call) => call.method === 'PUT')!
    expect(put.path).toBe('/images/' + encodeURIComponent(IMAGES.items[0].id!) + '/note')
    expect(put.body).toEqual({ note: '改过的备注', keep: true })
  })

  it('镜像备注：超过 200 字符就地报错，保存禁用且不发请求', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const user = userEvent.setup()
    const row = rowFor('nginx:1.25')
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    const input = within(row).getByLabelText('镜像备注：nginx:1.25')
    await user.clear(input)
    fireEvent.change(input, { target: { value: 'x'.repeat(201) } })
    expect(within(row).getByText('201/200')).toBeInTheDocument()
    expect(within(row).getByRole('button', { name: '保存' })).toBeDisabled()
    expect(fake.calls.filter((call) => call.method === 'PUT')).toHaveLength(0)
  })

  it('镜像备注：保存失败就地显示，编辑框不关闭', async () => {
    const fake = setup({
      ['PUT /images/' + encodeURIComponent(IMAGES.items[0].id!) + '/note']: () => {
        throw new ApiError({ kind: 'http', status: 500, message: '备注写入失败' })
      },
    })
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const user = userEvent.setup()
    const row = rowFor('nginx:1.25')
    await user.click(within(row).getByRole('button', { name: '编辑' }))
    await user.click(within(row).getByRole('button', { name: '保存' }))
    expect(await within(row).findByText('备注写入失败')).toBeInTheDocument()
    expect(within(row).getByLabelText('镜像备注：nginx:1.25')).toBeInTheDocument()
  })

  it('本地镜像：清理入口打开 docker_cleanup 对话框', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=images-local')
    await screen.findByText('nginx:1.25')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /清理…/ }))
    expect(await screen.findByText('清理未使用对象')).toBeInTheDocument()
    expect(fake.calls.some((call) => call.path === '/playbooks/docker_cleanup')).toBe(true)
  })

  it('仓库：已登录仓库列表 + 只读 registry-mirrors 与 daemon 版本', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=registries')
    expect(await screen.findByText('registry.example.test')).toBeInTheDocument()
    expect(screen.getByText('https://mirror.example.test')).toBeInTheDocument()
    expect(screen.getByText('27.1.1')).toBeInTheDocument()
    expect(screen.getByText('/etc/docker/daemon.json')).toBeInTheDocument()
    /* 凭据只以列表形式展示，页面初始没有可输入的文本框。 */
    expect(screen.queryByRole('textbox')).toBeNull()
    expect(screen.queryByDisplayValue('deploy')).toBeNull()

    const list = screen.getByLabelText('已登录仓库')
    const row = within(list).getByText('ghcr.io').closest('li') as HTMLElement
    expect(within(row).getByText('acme')).toBeInTheDocument()
    expect(row.textContent).toMatch(/更新于 \d{4}-\d{2}-\d{2} \d{2}:\d{2}/)
    expect(callsTo(fake.calls, 'GET', '/registries')).toHaveLength(1)
  })

  it('仓库：没有已登录仓库时给出空状态与添加入口', async () => {
    const fake = setup({ 'GET /registries': () => ({ items: [] }) })
    fake.renderPage('/containers?tab=registries')
    expect(await screen.findByText('还没有登录的仓库。')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '添加仓库' })).toBeInTheDocument()
  })

  it('仓库：没有 registry-mirrors 时写「未上线」', async () => {
    const fake = setup({
      'GET /docker/settings': () => ({ ...clone(SETTINGS), registry_mirrors: [] }),
    })
    fake.renderPage('/containers?tab=registries')
    expect(await screen.findByText('未上线')).toBeInTheDocument()
  })

  it('添加仓库：POST body 带主机/用户名/密码/当前密码，成功后刷新且密码不留在 DOM', async () => {
    const password = 'REG-PASS-SENTINEL'
    const current = 'CURRENT-PASS-SENTINEL'
    const fake = setup()
    fake.renderPage('/containers?tab=registries')
    await screen.findByText('registry.example.test')
    const user = userEvent.setup()

    await user.click(screen.getByRole('button', { name: '添加仓库' }))
    const dialog = await screen.findByRole('dialog', { name: '添加仓库' })
    await user.type(within(dialog).getByLabelText('仓库地址'), 'registry.internal.test:5000')
    await user.type(within(dialog).getByLabelText('用户名'), 'deployer')
    await user.type(within(dialog).getByLabelText('仓库密码'), password)
    await user.type(within(dialog).getByLabelText('当前密码'), current)
    await user.click(within(dialog).getByRole('button', { name: '添加' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/registries')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/registries')[0].body).toEqual({
      host: 'registry.internal.test:5000',
      username: 'deployer',
      password,
      current_password: current,
    })
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '添加仓库' })).toBeNull())
    expect(env.toast.success).toHaveBeenCalledWith('已添加仓库 registry.internal.test:5000')
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/registries').length).toBeGreaterThanOrEqual(2))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/docker/settings').length).toBeGreaterThanOrEqual(2))

    /* 密码只在对话框输入里出现过；关闭后既不在 DOM，也不在 URL 或提示里。 */
    expect(document.body.textContent).not.toContain(password)
    expect(document.body.textContent).not.toContain(current)
    expect(document.querySelector('input[type="password"]')).toBeNull()
    for (const call of fake.calls) expect(call.path).not.toContain(password)
    for (const call of env.toast.success.mock.calls) expect(JSON.stringify(call)).not.toContain(password)
  })

  it('添加仓库：主机协议/路径、空用户名/密码/当前密码在前端拦住，不发请求', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=registries')
    await screen.findByText('registry.example.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '添加仓库' }))
    const dialog = await screen.findByRole('dialog', { name: '添加仓库' })
    const submit = within(dialog).getByRole('button', { name: '添加' })

    await user.click(submit)
    expect(await within(dialog).findByText('仓库地址不能为空。')).toBeInTheDocument()
    expect(within(dialog).getByText('用户名不能为空。')).toBeInTheDocument()
    expect(within(dialog).getByText('密码不能为空。')).toBeInTheDocument()
    expect(within(dialog).getByText('请输入当前密码。')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/registries')).toHaveLength(0)

    const host = within(dialog).getByLabelText('仓库地址')
    await user.type(host, 'https://registry.example.test')
    await user.click(submit)
    expect(await within(dialog).findByText('只填 host[:port]，不要带 http:// 或 https://。')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/registries')).toHaveLength(0)

    await user.clear(host)
    await user.type(host, 'registry.example.test/v2')
    await user.click(submit)
    expect(await within(dialog).findByText('只填 host[:port]，不要带路径。')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/registries')).toHaveLength(0)
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('编辑仓库：用户名可改；密码留空不带 password，填写后带上', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=registries')
    await screen.findByText('ghcr.io')
    const user = userEvent.setup()

    await user.click(screen.getByRole('button', { name: '编辑仓库 ghcr.io' }))
    let dialog = await screen.findByRole('dialog', { name: '编辑仓库 ghcr.io' })
    const username = within(dialog).getByLabelText('用户名')
    expect(username).toHaveValue('acme')
    await user.clear(username)
    await user.type(username, 'acme-bot')
    await user.type(within(dialog).getByLabelText('当前密码'), 'cur-pass')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/registries/2')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/registries/2')[0].body).toEqual({
      username: 'acme-bot',
      current_password: 'cur-pass',
    })
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '编辑仓库 ghcr.io' })).toBeNull())

    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/registries').length).toBeGreaterThanOrEqual(2))
    await user.click(screen.getByRole('button', { name: '编辑仓库 ghcr.io' }))
    dialog = await screen.findByRole('dialog', { name: '编辑仓库 ghcr.io' })
    await user.type(within(dialog).getByLabelText('新密码（可选）'), 'new-secret')
    await user.type(within(dialog).getByLabelText('当前密码'), 'cur-pass-2')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/registries/2')).toHaveLength(2))
    expect(callsTo(fake.calls, 'PUT', '/registries/2')[1].body).toEqual({
      username: 'acme',
      password: 'new-secret',
      current_password: 'cur-pass-2',
    })
    expect(document.body.textContent).not.toContain('new-secret')
  })

  it('退出登录：确认框输入当前密码，POST logout 后刷新列表', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=registries')
    await screen.findByText('ghcr.io')
    const user = userEvent.setup()

    await user.click(screen.getByRole('button', { name: '退出登录 ghcr.io' }))
    const dialog = await screen.findByRole('dialog', { name: '退出仓库登录 ghcr.io' })
    expect(dialog.textContent).toContain('正在运行的容器不受影响')
    const submit = within(dialog).getByRole('button', { name: '退出登录' })
    await user.click(submit)
    expect(await within(dialog).findByText('请输入当前密码。')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/registries/2/logout')).toHaveLength(0)

    await user.type(within(dialog).getByLabelText('当前密码'), 'cur-pass')
    await user.click(submit)
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/registries/2/logout')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/registries/2/logout')[0].body).toEqual({ current_password: 'cur-pass' })
    expect(env.toast.success).toHaveBeenCalledWith('已退出仓库 ghcr.io')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '退出仓库登录 ghcr.io' })).toBeNull())
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/registries').length).toBeGreaterThanOrEqual(2))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/docker/settings').length).toBeGreaterThanOrEqual(2))
  })

  it('添加仓库：后端错误就地显示，对话框不关', async () => {
    const fake = setup({
      'POST /registries': () => {
        throw new ApiError({ kind: 'http', status: 400, message: '当前密码不正确' })
      },
    })
    fake.renderPage('/containers?tab=registries')
    await screen.findByText('registry.example.test')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '添加仓库' }))
    const dialog = await screen.findByRole('dialog', { name: '添加仓库' })
    await user.type(within(dialog).getByLabelText('仓库地址'), 'registry.internal.test')
    await user.type(within(dialog).getByLabelText('用户名'), 'deployer')
    await user.type(within(dialog).getByLabelText('仓库密码'), 'secret')
    await user.type(within(dialog).getByLabelText('当前密码'), 'wrong-pass')
    await user.click(within(dialog).getByRole('button', { name: '添加' }))

    expect(await within(dialog).findByText('当前密码不正确')).toBeInTheDocument()
    expect(screen.getByRole('dialog', { name: '添加仓库' })).toBeInTheDocument()
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('设置：只读展示驱动与 compose 路径；三项写配置标未上线，无保存', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=settings')
    expect(await screen.findByText('overlay2')).toBeInTheDocument()
    expect(screen.getByText('json-file')).toBeInTheDocument()
    expect(screen.getByText('/var/lib/zaobot/compose')).toBeInTheDocument()
    expect(screen.getByText('未上线：需要修改 daemon.json')).toBeInTheDocument()
    for (const label of ['加速 URL', '日志切割', 'IPv6']) {
      expect(screen.getByText(label)).toBeInTheDocument()
    }
    expect(screen.getAllByText('未上线')).toHaveLength(3)
    expect(screen.queryByRole('button', { name: /保存/ })).toBeNull()
    expect(screen.queryByRole('textbox')).toBeNull()
  })

  it('快速部署：校验 → 确认 → compose_apply 预演+执行，env 传入但不出现在提示', async () => {
    const sentinel = 'SENTINEL-T0KEN-XYZZY'
    const fake = setup({ 'POST /playbooks/compose_apply/run': staged('compose_apply') })
    fake.renderPage('/containers?tab=compose')
    await screen.findByRole('tab', { name: /编排/ })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /快速部署…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/项目名/), 'quickapp')
    await user.type(within(dialog).getByLabelText(/compose.yaml/), 'services:\n  web:\n    image: alpine:3.20\n')
    await user.type(within(dialog).getByLabelText(/\.env（可选）/), 'TOKEN=' + sentinel)
    await user.click(within(dialog).getByRole('button', { name: '校验' }))
    await within(dialog).findByText('校验通过')
    expect(within(dialog).getByText(/将启动 3 个服务/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '部署' }))

    const confirm = await waitFor(() => {
      const found = screen.getAllByRole('dialog').find((item) => item.textContent?.includes('快速部署 Compose 项目 quickapp'))
      if (!found) throw new Error('确认框未出现')
      return found
    })
    expect(confirm.textContent).not.toContain(sentinel)
    const buttons = within(confirm).getAllByRole('button', { name: '确认部署' })
    await user.click(buttons[buttons.length - 1])

    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_apply')).toHaveLength(2))
    const bodies = bodiesFor(fake.calls, 'compose_apply')
    expect(bodies[0]).toMatchObject({ dry_run: true, params: { project: 'quickapp', env_content: 'TOKEN=' + sentinel } })
    expect(bodies[1]).toMatchObject({ dry_run: false, params: { project: 'quickapp', env_content: 'TOKEN=' + sentinel } })
    expect(env.toast.success).toHaveBeenCalledWith('已启动 Compose 项目 quickapp')
    for (const call of env.toast.success.mock.calls) {
      expect(JSON.stringify(call)).not.toContain(sentinel)
    }
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '快速部署' })).toBeNull())
    expect(document.body.textContent).not.toContain(sentinel)
  })

  it('快速部署：env 留空不传 env_content', async () => {
    const fake = setup({ 'POST /playbooks/compose_apply/run': staged('compose_apply') })
    fake.renderPage('/containers?tab=compose')
    await screen.findByRole('tab', { name: /编排/ })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /快速部署…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/项目名/), 'noenv')
    await user.type(within(dialog).getByLabelText(/compose.yaml/), 'services:\n  web:\n    image: alpine:3.20\n')
    await user.click(within(dialog).getByRole('button', { name: '校验' }))
    await within(dialog).findByText('校验通过')
    await user.click(within(dialog).getByRole('button', { name: '部署' }))
    const confirm = await waitFor(() => {
      const found = screen.getAllByRole('dialog').find((item) => item.textContent?.includes('快速部署 Compose 项目 noenv'))
      if (!found) throw new Error('确认框未出现')
      return found
    })
    const buttons = within(confirm).getAllByRole('button', { name: '确认部署' })
    await user.click(buttons[buttons.length - 1])
    await waitFor(() => expect(bodiesFor(fake.calls, 'compose_apply')).toHaveLength(2))
    for (const body of bodiesFor(fake.calls, 'compose_apply')) {
      expect((body as { params: Record<string, string> }).params).not.toHaveProperty('env_content')
    }
  })

  it('快速部署：.env 行格式错误在前端拦住，不发校验', async () => {
    const fake = setup()
    fake.renderPage('/containers?tab=compose')
    await screen.findByRole('tab', { name: /编排/ })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /快速部署…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/项目名/), 'badenv')
    await user.type(within(dialog).getByLabelText(/compose.yaml/), 'services:\n  web:\n    image: alpine:3.20\n')
    await user.type(within(dialog).getByLabelText(/\.env（可选）/), 'bad line')
    await user.click(within(dialog).getByRole('button', { name: '校验' }))
    expect(await within(dialog).findByText('第 1 行不像 .env（应写成 KEY=值 或注释）。')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/compose/validate')).toHaveLength(0)
  })

  it('快速部署：预演失败留在对话框并说明未改动系统，只发一次预演', async () => {
    const fake = setup({
      'POST /playbooks/compose_apply/run': () => ({ run: failedRun('compose_apply', '部署', '预演拒绝') }),
    })
    fake.renderPage('/containers?tab=compose')
    await screen.findByRole('tab', { name: /编排/ })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: /快速部署…/ }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText(/项目名/), 'failapp')
    await user.type(within(dialog).getByLabelText(/compose.yaml/), 'services:\n  web:\n    image: alpine:3.20\n')
    await user.click(within(dialog).getByRole('button', { name: '校验' }))
    await within(dialog).findByText('校验通过')
    await user.click(within(dialog).getByRole('button', { name: '部署' }))
    const confirm = await waitFor(() => {
      const found = screen.getAllByRole('dialog').find((item) => item.textContent?.includes('快速部署 Compose 项目 failapp'))
      if (!found) throw new Error('确认框未出现')
      return found
    })
    const buttons = within(confirm).getAllByRole('button', { name: '确认部署' })
    await user.click(buttons[buttons.length - 1])
    expect(await screen.findByText(/预演没有通过，未改动系统。部署：预演拒绝/)).toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'compose_apply')).toHaveLength(1)
  })
})