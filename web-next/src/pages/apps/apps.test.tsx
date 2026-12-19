/* F-14 软件市场（/apps）：系统应用与运行时安装；Docker 应用商店行为通过
 * DockerStoreHarness 覆盖同一套 StoreSection / DeploySection。
 * 接口全部用假实现；不连 Docker、不跑剧本。 */

import { useState } from 'react'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns, type RunRecord } from '@/lib/runs'
import {
  appDeployParams,
  appDestroyParams,
  appInstallSummary,
  appStartParams,
  appStopParams,
  appVersionMajor,
  defaultParamValues,
  generatePassword,
  generatedPasswordLength,
  groupApps,
  instanceNameError,
  isMajorAppUpgrade,
  nextInstanceName,
  nginxSummary,
  portCheckOutcome,
  previewOf,
  RUNTIME_COPY,
  runtimeInstallRequest,
  runtimeSummary,
  validateAppParams,
  validateParam,
  type AppCatalogItem,
  type AppInstance,
  type AppManifest,
  type AppParam,
  type PortCheckResponse,
  type RuntimeId,
} from '@/lib/apps'
import { normalizePhpExtensions } from '@/lib/php-extensions'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { AppsPage } from './index'
import { AppInstallDialog } from '@/components/apps/install-dialog'
import { StoreSection } from '@/components/apps/store-section'
import { DeploySection } from '@/components/apps/deploy-section'
import { RunReportDialog } from '@/components/run-report-dialog'

/* ---------------- manifest 夹具（与 crates/appstore/catalog 一致） ---------------- */

function param(over: Partial<AppParam> & Pick<AppParam, 'key' | 'label' | 'type'>): AppParam {
  return {
    required: false,
    default: null,
    generate: false,
    values: [],
    help: '',
    ...over,
  }
}

const REDIS: AppManifest = {
  id: 'redis',
  name: 'Redis',
  kind: 'docker',
  source: { type: 'official', name: 'Docker 官方镜像', url: '' },
  category: 'cache',
  version: '8.12',
  zaobot_min: '0.5.0',
  description: '内存键值数据库，开启 AOF 持久化与访问口令。',
  icon: 'database',
  params: [
    param({ key: 'PORT', label: '宿主端口', type: 'port', required: true, default: '6379', help: '只绑定回环地址 127.0.0.1。' }),
    param({ key: 'REDIS_PASSWORD', label: '访问口令', type: 'password', required: true, generate: true, min_len: 12, max_len: 64, help: '至少 12 位；写入实例目录 .env（0600）。' }),
  ],
  volumes: ['redis_data'],
  ports: ['${PORT}'],
  notes: '口令保存在实例目录的 .env（权限 0600）。',
}

const POSTGRES: AppManifest = {
  id: 'postgres',
  name: 'PostgreSQL',
  kind: 'docker',
  source: { type: 'official', name: 'Docker 官方镜像', url: 'https://hub.docker.com/_/postgres' },
  category: 'database',
  version: '19',
  zaobot_min: '0.5.0',
  description: 'PostgreSQL 19 数据库，数据保存在命名卷。',
  icon: 'database',
  params: [
    param({ key: 'PORT', label: '宿主端口', type: 'port', required: true, default: '5432' }),
    param({ key: 'POSTGRES_PASSWORD', label: '数据库口令', type: 'password', required: true, generate: true, min_len: 12, max_len: 64 }),
    param({ key: 'POSTGRES_DB', label: '数据库名', type: 'text', default: 'postgres', max_len: 63, charset: 'alnum_underscore' }),
    param({ key: 'POSTGRES_USER', label: '用户名', type: 'text', default: 'postgres', max_len: 63, charset: 'alnum_underscore' }),
  ],
  volumes: ['postgres_data'],
  ports: ['${PORT}'],
  notes: '',
}

const UPTIME: AppManifest = {
  id: 'uptime-kuma',
  name: 'Uptime Kuma',
  kind: 'docker',
  source: { type: 'official', name: 'Docker 官方镜像', url: '' },
  category: 'tool',
  version: '2.5.13',
  zaobot_min: '0.5.0',
  description: '自托管监控与状态页，数据保存在命名卷。',
  icon: 'activity',
  params: [param({ key: 'PORT', label: '宿主端口', type: 'port', required: true, default: '3001' })],
  volumes: ['uptime_kuma_data'],
  ports: ['${PORT}'],
  notes: '',
}

const WHOAMI: AppManifest = {
  id: 'whoami',
  name: 'whoami',
  kind: 'docker',
  source: { type: 'official', name: 'Docker 官方镜像', url: '' },
  category: 'tool',
  version: '1.12.0',
  zaobot_min: '0.5.0',
  description: '回显请求信息的轻量 HTTP 服务，用于验证端口与反代链路。',
  icon: 'terminal',
  params: [param({ key: 'PORT', label: '宿主端口', type: 'port', required: true, default: '8080' })],
  volumes: [],
  ports: ['${PORT}'],
  notes: '打开 http://127.0.0.1:<端口>/ 可看到容器回显的请求头；无持久化数据。',
}

const ALL_TYPES: AppManifest = {
  id: 'demo-all',
  name: '全类型演示',
  kind: 'docker',
  source: { type: 'official', name: 'Docker 官方镜像', url: '' },
  category: 'other',
  version: '1.0',
  zaobot_min: '0.5.0',
  description: '覆盖 port/text/password/select/number/bool 的测试应用。',
  icon: 'box',
  params: [
    param({ key: 'PORT', label: '端口', type: 'port', required: true, default: '9000' }),
    param({ key: 'NAME', label: '名称', type: 'text', required: true, max_len: 16, charset: 'alnum_dash' }),
    param({ key: 'SECRET', label: '口令', type: 'password', required: false, generate: true, min_len: 12, max_len: 20 }),
    param({ key: 'MODE', label: '模式', type: 'select', required: true, values: ['fast', 'safe'], default: 'safe' }),
    param({ key: 'WORKERS', label: '工作进程', type: 'number', required: false, default: '2', min: 1, max: 8 }),
    param({ key: 'DEBUG', label: '调试', type: 'bool', default: 'false' }),
  ],
  volumes: [],
  ports: ['${PORT}'],
  notes: '',
}

const RUNNING: AppInstance = {
  id: 'redis',
  app_key: 'redis',
  app_version: '7.4',
  dir: '/var/lib/zaobot/apps/redis',
  ports: [6379],
  created_at: 1_700_000_000,
  status: 'running',
  dir_exists: true,
  container_count: 1,
  running_count: 1,
  referenced_by: ['app.test'],
}

const STOPPED: AppInstance = {
  id: 'whoami',
  app_key: 'whoami',
  app_version: '1.10',
  dir: '/var/lib/zaobot/apps/whoami',
  ports: [8080],
  created_at: 1_700_100_000,
  status: 'stopped',
  dir_exists: true,
  container_count: 0,
  running_count: 0,
  referenced_by: [],
}

/** 旧主版本实例：catalog 已到 PostgreSQL 19，实例仍停在 v16。 */
const PG_OLD: AppInstance = {
  id: 'postgres',
  app_key: 'postgres',
  app_version: '16',
  dir: '/var/lib/zaobot/apps/postgres',
  ports: [5432],
  created_at: 1_700_200_000,
  status: 'running',
  dir_exists: true,
  container_count: 1,
  running_count: 1,
  referenced_by: [],
}

function availability(over: Partial<AppCatalogItem['availability']> = {}): AppCatalogItem['availability'] {
  return {
    zaobot_version: '0.5.0',
    zaobot_min_ok: true,
    default_ports: [],
    port_conflicts: [],
    host_port_scan: true,
    ...over,
  }
}

function catalog(over: Partial<Record<string, unknown>> = {}) {
  return {
    zaobot_version: '0.5.0',
    host_port_scan: true,
    items: [
      { app: REDIS, installed_instances: [RUNNING], availability: availability({ default_ports: [6379], port_conflicts: [6379] }) },
      { app: POSTGRES, installed_instances: [], availability: availability({ default_ports: [5432] }) },
      { app: UPTIME, installed_instances: [], availability: availability({ default_ports: [3001] }) },
      { app: WHOAMI, installed_instances: [STOPPED], availability: availability({ default_ports: [8080] }) },
    ],
    ...over,
  }
}

const INSTANCES = { items: [RUNNING, STOPPED], docker_available: true }

const RUNTIMES = {
  distro: { id: 'debian', version_id: '12', pretty_name: 'Debian GNU/Linux 12', family: 'debian', supported: true },
  items: [
    {
      runtime: 'docker',
      label: 'Docker 引擎',
      status: {
        installed: true,
        client_version: '27.3.1',
        server_version: '27.3.1',
        daemon_running: true,
        compose_available: true,
        compose_version: '2.29.7',
        notes: [],
      },
      installable: {
        supported: true,
        versions: [],
        playbook: 'runtime_docker',
        notes: ['使用发行版仓库安装 docker.io；不写 daemon.json，不添加第三方仓库。'],
      },
    },
    {
      runtime: 'php',
      label: 'PHP 运行环境',
      status: {
        installed: true,
        cli_version: 'PHP 8.2.20 (cli)',
        fpm_version: 'PHP 8.2.20 (fpm-fcgi)',
        versions: [
          { version: '8.2', fpm_unit: 'php8.2-fpm', fpm_state: 'active', fpm_running: true, sockets: ['php8.2-fpm.sock'] },
        ],
        socket_dir: '/run/php',
        notes: [],
      },
      installable: {
        supported: true,
        versions: ['8.5', '8.4', '8.3', '8.2', '8.1'],
        default_version: '8.3',
        playbook: 'runtime_php',
        multi_version: {
          supported: true,
          note: 'Debian SURY：面板内置公钥 15058500A0235D97F5D10063B188E2B695BD4743，需要显式同意。',
        },
        notes: ['发行版单版本 + 常用扩展；可选扩展逐个安装，失败只警告（不中止）。'],
      },
    },
    {
      runtime: 'node',
      label: 'Node（托管版本）',
      status: {
        installed: true,
        root: '/var/lib/zaobot/runtimes/node',
        versions: [
          { version: '22.11.0', dir: '/var/lib/zaobot/runtimes/node/22.11.0', bin_present: true, archive_present: true },
        ],
        notes: [],
      },
      installable: {
        supported: true,
        versions: ['22.11.0', '20.18.1'],
        default_version: '22.11.0',
        playbook: 'runtime_node',
        notes: ['Node 官方 tarball 解包到 <data_dir>/runtimes/node/<version>；不写 /usr/local。'],
      },
    },
    {
      runtime: 'nginx',
      label: 'Nginx',
      status: {
        installed: true,
        version: '1.24.0',
        running: true,
        notes: [],
      },
      installable: {
        supported: true,
        versions: [],
        playbook: 'runtime_nginx',
        notes: ['安装只来自发行版仓库（Debian/Ubuntu 用 apt-get，RHEL 系用 dnf）；不执行远程脚本、不添加第三方仓库。'],
      },
    },
  ],
  hints: [
    '状态来自只读探测；非 root 下可能读不到 docker daemon 或 /etc/php，空结果不等于未安装。安装需要面板以 root 运行，并且只通过 runtime_* 剧本执行。',
  ],
  source: 'probe',
}

const PHP_EXTENSIONS = {
  available: true,
  version: '8.2',
  binary: 'php8.2',
  note: null,
  modules: ['Core', 'ctype', 'curl', 'json', 'mbstring', 'openssl'],
  zend_modules: ['Xdebug', 'Zend OPcache'],
  ini: {
    loaded: '/etc/php/8.2/fpm/php.ini',
    scan_dir: '/etc/php/8.2/fpm/conf.d',
  },
}

/** ADR-043 固定目录夹具：覆盖已启用 / 已安装未启用 / 未安装 / 状态未知。 */
const PHP_EXTENSION_CATALOG = {
  version: '8.2',
  family: 'debian',
  supported: true,
  note: null,
  items: [
    {
      id: 'bcmath',
      label: 'BCMath',
      package: 'php8.2-bcmath',
      module: 'bcmath',
      installed: false,
      enabled: false,
      can_install: true,
      can_toggle: false,
      can_remove: false,
    },
    {
      id: 'gd',
      label: 'GD',
      package: 'php8.2-gd',
      module: 'gd',
      installed: true,
      enabled: true,
      can_install: false,
      can_toggle: true,
      can_remove: true,
    },
    {
      id: 'intl',
      label: 'Intl',
      package: 'php8.2-intl',
      module: 'intl',
      installed: true,
      enabled: false,
      can_install: false,
      can_toggle: true,
      can_remove: true,
    },
    {
      id: 'zip',
      label: 'Zip',
      package: 'php8.2-zip',
      module: 'zip',
      installed: null,
      enabled: null,
      can_install: false,
      can_toggle: false,
      can_remove: false,
    },
  ],
}

/** RHEL 只读目录：即使后端误报 can_*，前端也必须禁用所有写按钮。 */
const PHP_EXTENSION_CATALOG_READONLY = {
  version: '8.2',
  family: 'rhel',
  supported: false,
  note: 'RHEL 系的 PHP 扩展随包启用，暂不提供启停。',
  items: [
    {
      id: 'bcmath',
      label: 'BCMath',
      package: 'php-bcmath',
      module: 'bcmath',
      installed: false,
      enabled: null,
      can_install: true,
      can_toggle: true,
      can_remove: true,
    },
  ],
}

/** 两版 PHP 夹具：验证扩展页签跟随顶部版本选择器。 */
function runtimesWithPhpVersions(versions: Array<Record<string, unknown>>) {
  const base = JSON.parse(JSON.stringify(RUNTIMES)) as {
    items: Array<{ runtime: string; status: Record<string, unknown> }>
  }
  const php = base.items.find((item) => item.runtime === 'php')
  if (php) php.status.versions = versions
  return base
}

const NGINX_OVERVIEW = {
  installed: true,
  running: true,
  version: '1.24.0',
  binary: '/usr/sbin/nginx',
  main_config: '/etc/nginx/nginx.conf',
  config_root: '/etc/nginx',
  site_dir: '/etc/nginx/sites-enabled',
  zaobot_site_dir: '/var/lib/zaobot/nginx/sites-available',
  distro: 'Debian GNU/Linux 12',
  family: 'debian',
  configs: [
    { path: '/etc/nginx/nginx.conf', name: 'nginx.conf', scope: 'main', enabled: true, editable: true, bytes: 48, mtime: 1 },
    { path: '/etc/nginx/conf.d/security.conf', name: 'security.conf', scope: 'conf', enabled: true, editable: true, bytes: 20, mtime: 1 },
    { path: '/etc/nginx/sites-available/example.conf', name: 'example.conf', scope: 'site', enabled: true, editable: true, bytes: 24, mtime: 1 },
  ],
  settings: {
    worker_processes: 'auto',
    worker_connections: '1024',
    keepalive_timeout: '65',
    client_max_body_size: '1m',
    gzip: 'on',
  },
  logs: { error_log: '/var/log/nginx/error.log', error_log_exists: true },
  notes: [],
}

const NGINX_MAIN = 'worker_processes auto;\\nevents { worker_connections 1024; }\\nhttp { keepalive_timeout 65; client_max_body_size 1m; gzip on; }\\n'

function unsupportedRuntimes() {
  const base = JSON.parse(JSON.stringify(RUNTIMES)) as typeof RUNTIMES
  base.distro = { id: 'alpine', version_id: '3.20', pretty_name: 'Alpine Linux 3.20', family: 'unknown', supported: false }
  for (const item of base.items) {
    Object.assign(item.installable, {
      supported: false,
      reason: '未知发行版「Alpine Linux 3.20」：面板拒绝自动安装运行时。',
    })
  }
  return base
}

/** 把指定运行时标记为未安装，用于验证「详情 / 安装」两页签分支。 */
function runtimesWithout(runtime: RuntimeId) {
  const base = JSON.parse(JSON.stringify(RUNTIMES)) as {
    items: Array<{ runtime: string; status: Record<string, unknown> }>
  }
  const entry = base.items.find((item) => item.runtime === runtime)
  if (entry) Object.assign(entry.status, { installed: false })
  return base as unknown as typeof RUNTIMES
}

/* ---------------- 剧本运行夹具 ---------------- */

function step(over: Record<string, unknown> = {}) {
  return {
    id: 'deploy',
    name: '部署',
    action: 'app_deploy',
    status: 'ok',
    duration_ms: 1,
    text: '',
    deferred: false,
    ...over,
  }
}

function run(status: string, id: string, report: unknown[] = []): RunRecord {
  return {
    id: 'run_' + id,
    playbook_id: id,
    playbook_name: id,
    status,
    dry_run: status === 'dry_run',
    report: report as RunRecord['report'],
  }
}

function deployDry(over: Record<string, unknown> = {}) {
  return run('dry_run', 'app_deploy', [
    step({
      text: '将部署 whoami 1.12.0（实例 whoami，mode deploy）：服务 whoami；镜像 traefik/whoami:v1.12.0；端口 8080；卷 无。写入 /var/lib/zaobot/apps/whoami/compose.yaml 与 .env（字段：PORT；值不展示）。',
      plan: [
        'mkdir -p /var/lib/zaobot/apps/whoami',
        'write /var/lib/zaobot/apps/whoami/compose.yaml (compose 模板, 420 字节, mode 0644)',
        'write /var/lib/zaobot/apps/whoami/.env (0600；字段：PORT；值不展示)',
        'docker compose -f /var/lib/zaobot/apps/whoami/compose.yaml -p whoami up -d',
      ],
      ...over,
    }),
  ])
}

function runtimeDry(runtime: string, version?: string) {
  const text =
    runtime === 'docker'
      ? '预演：在 Debian GNU/Linux 12（debian）上安装 Docker 引擎。将新增包：docker.io；可选包：docker-compose-plugin（失败只警告）。共 4 步，未执行任何命令。'
      : runtime === 'php'
        ? '预演：在 Debian GNU/Linux 12（debian）上安装发行版 PHP 单版本与常用扩展。将新增包：php-cli、php-fpm。共 8 步，未执行任何命令。'
        : runtime === 'nginx'
          ? '预演：在 Debian GNU/Linux 12（debian）上安装 Nginx。将新增包：nginx。安装只来自发行版仓库，不执行远程脚本、不添加第三方仓库；可选启动服务（systemctl enable --now nginx），配置已有错误时可能启动失败、只警告；安装步骤不删除。共 3 步，未执行任何命令。'
          : `预演：下载 Node 官方 tarball v${version || '22.11.0'}：https://nodejs.org/dist/v${version || '22.11.0'}/node-v${version || '22.11.0'}-linux-x64.tar.xz（sha256 ${version === '20.18.1' ? 'c6fa75c841cbffac851678a472f2a5bd612fff8308ef39236190e1f8dbb0e567' : '83bf07dd343002a26211cf1fcd46a9d9534219aad42ee02847816940bf610a72'}），解包到 /var/lib/zaobot/runtimes/node/${version || '22.11.0'}。共 5 步，未执行任何命令。`
  const plan =
    runtime === 'docker'
      ? [
          'apt-get install -y --no-install-recommends docker.io',
          'apt-get install -y --no-install-recommends docker-compose-plugin',
          'docker version --format {{.Server.Version}}',
          'docker compose version --short',
        ]
      : runtime === 'php'
        ? ['apt-get install -y --no-install-recommends php-fpm php-cli', 'php -v', 'php-fpm -v']
        : runtime === 'nginx'
          ? [
              'apt-get install -y --no-install-recommends nginx',
              'systemctl enable --now nginx',
              'nginx -v',
            ]
          : [
              `mkdir -p /var/lib/zaobot/runtimes/node/${version || '22.11.0'}`,
              `curl --fail --location --proto =https --output node-v${version || '22.11.0'}-linux-x64.tar.xz https://nodejs.org/dist/v${version || '22.11.0'}/node-v${version || '22.11.0'}-linux-x64.tar.xz`,
              'sha256sum node-v22.11.0-linux-x64.tar.xz',
            ]
  return run('dry_run', 'runtime_' + runtime, [
    step({ id: 'install', name: '安装', action: 'runtime_install', text, plan }),
  ])
}

/* ---------------- 假 API ---------------- */

interface Call { method: 'GET' | 'POST' | 'PUT'; path: string; body?: unknown; query?: unknown }
type Handler = (call: Call) => unknown

function sseResponse(events: unknown[]): Response {
  return new Response(
    events.map((event) => 'event: run\ndata: ' + JSON.stringify(event) + '\n\n').join(''),
    { headers: { 'content-type': 'text/event-stream' } },
  )
}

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
    stream: (path: string, options: { method?: string } = {}) => {
      const call: Call = { method: (options.method as Call['method']) || 'POST', path }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /apps': () => catalog(),
    'GET /apps/instances': () => ({ ...INSTANCES, items: [RUNNING, STOPPED] }),
    'GET /runtimes': () => RUNTIMES,
    'GET /ports/check': ({ query }) => {
      const port = Number((query as { port?: number } | undefined)?.port)
      return { port, in_use: false, listeners: [] }
    },
    'POST /playbooks/app_deploy/run': ({ body }) => {
      const dry = (body as { dry_run?: boolean }).dry_run
      return { run: dry ? deployDry() : run('ok', 'app_deploy') }
    },
    'POST /playbooks/app_start/run': ({ body }) => {
      const dry = (body as { dry_run?: boolean }).dry_run
      return {
        run: dry
          ? run('dry_run', 'app_start', [step({ id: 'start', name: '启动', action: 'app_start', text: '将启动实例：docker compose up -d', plan: ['docker compose up -d'] })])
          : run('ok', 'app_start'),
      }
    },
    'POST /playbooks/app_stop/run': ({ body }) => {
      const dry = (body as { dry_run?: boolean }).dry_run
      return {
        run: dry
          ? run('dry_run', 'app_stop', [step({ id: 'stop', name: '停止', action: 'app_stop', text: '将停止实例：docker compose stop', plan: ['docker compose stop'] })])
          : run('ok', 'app_stop'),
      }
    },
    'POST /playbooks/app_update/run': ({ body }) => {
      const dry = (body as { dry_run?: boolean }).dry_run
      return {
        run: dry
          ? run('dry_run', 'app_update', [step({ id: 'update', name: '更新', action: 'app_update', text: '将拉取镜像并重建容器', plan: ['docker compose pull', 'docker compose up -d'] })])
          : run('ok', 'app_update'),
      }
    },
    'POST /playbooks/app_destroy/run': ({ body }) => {
      const dry = (body as { dry_run?: boolean }).dry_run
      return { run: dry ? run('dry_run', 'app_destroy', [step({ id: 'destroy', name: '卸载', action: 'app_destroy', text: '将停止并移除实例' })]) : run('ok', 'app_destroy') }
    },
    'GET /docker/settings': () => ({
      version: '27.3.1',
      storage_driver: 'overlay2',
      logging_driver: 'json-file',
      cgroup_driver: 'systemd',
      registry_mirrors: ['https://docker.m.daocloud.io'],
      daemon_config: '/etc/docker/daemon.json',
      compose_root: '/var/lib/zaobot/compose',
      writable: false,
    }),
    'GET /services/docker.service': () => ({
      item: {
        unit: 'docker.service',
        exists: true,
        load_state: 'loaded',
        active_state: 'active',
        sub_state: 'running',
        unit_file_state: 'enabled',
        main_pid: 200,
      },
    }),
    'GET /services/docker.service/logs': () => ({ text: 'dockerd started', line_count: 1 }),
    'GET /services/php8.2-fpm.service': () => ({
      item: {
        unit: 'php8.2-fpm.service',
        exists: true,
        load_state: 'loaded',
        active_state: 'active',
        sub_state: 'running',
        unit_file_state: 'enabled',
        main_pid: 300,
      },
    }),
    'GET /services/php8.2-fpm.service/logs': () => ({ text: 'fpm started', line_count: 1 }),
    'PUT /files/write': () => ({ rev: 'file-rev-2', mtime: 2, size: 32, backup: null }),
    'GET /files/read': ({ query }) => {
      const path = (query as { path?: string } | undefined)?.path ?? ''
      return {
        content: path.endsWith('daemon.json') ? '{"log-driver":"json-file"}' : 'memory_limit = 256M',
        size: 32,
        mtime: 1,
        mode: 420,
        bom: false,
        eol: 'lf',
        rev: 'file-rev-1',
        access: 'host_config',
      }
    },
    'GET /nginx/overview': () => NGINX_OVERVIEW,
    'GET /nginx/versions': () => ({
      supported: true,
      current_version: '1.24.0',
      current_package: '1.26.3-3+deb13u10',
      versions: [
        { version: '1.26.3-3+deb13u10', repository: 'trixie-security/main' },
        { version: '1.26.3-3+deb13u7', repository: 'trixie/main' },
      ],
      note: null,
    }),
    'GET /nginx/config': ({ query }) => {
      const path = (query as { path?: string } | undefined)?.path ?? ''
      return {
        path,
        content: path.endsWith('security.conf') ? 'add_header X-Test 1;\n' : NGINX_MAIN,
        size: 48,
        mtime: 1,
        rev: 'rev-1',
        access: 'host_config',
      }
    },
    'PUT /nginx/config': ({ body }) => ({
      path: (body as { path?: string } | undefined)?.path ?? '',
      rev: 'rev-2',
      mtime: 2,
      size: 48,
      backup: null,
      tested: true,
      test_output: '',
      reloaded: true,
      note: null,
    }),
    'GET /nginx/load': () => ({
      available: true,
      master_pid: 100,
      worker_count: 2,
      process_count: 3,
      cpu_percent: 0.3,
      memory_percent: 0.4,
      rss_bytes: 4096,
      uptime: '00:01:02',
      established_total: 2,
      established_http: 1,
      established_https: 1,
      notes: [],
    }),
    'GET /nginx/error-log': () => ({
      available: true,
      path: '/var/log/nginx/error.log',
      text: 'worker process started',
      line_count: 1,
      note: null,
    }),
    'GET /services/nginx.service': () => ({
      item: {
        unit: 'nginx.service',
        exists: true,
        load_state: 'loaded',
        active_state: 'active',
        sub_state: 'running',
        unit_file_state: 'enabled',
        main_pid: 100,
        active_since: '2026-01-01 00:00:00',
      },
    }),
    'POST /playbooks/runtime_remove/run': ({ body }) => {
      const dry = (body as { dry_run?: boolean }).dry_run
      return {
        run: dry
          ? run('dry_run', 'runtime_remove', [step({
              id: 'remove',
              name: '停止并卸载 Nginx',
              action: 'runtime_remove',
              text: '将停止并卸载 Nginx；保留配置',
              plan: ['systemctl stop nginx', 'apt-get remove -y nginx'],
            })])
          : run('ok', 'runtime_remove'),
      }
    },
    'POST /playbooks/nginx_version_switch/run': ({ body }) => {
      const dry = (body as { dry_run?: boolean }).dry_run
      return {
        run: dry
          ? run('dry_run', 'nginx_version_switch', [step({
              id: 'switch',
              name: '切换 Nginx 版本',
              action: 'nginx_version_switch',
              text: '将安装 nginx=1.26.3-3+deb13u7',
              plan: ['apt-get install -y --no-install-recommends --allow-downgrades nginx=1.26.3-3+deb13u7'],
            })])
          : run('ok', 'nginx_version_switch'),
      }
    },
    'POST /playbooks/runtime_docker/run': ({ body }) => runtimeRun('docker', body),
    'POST /playbooks/runtime_php/run': ({ body }) => runtimeRun('php', body),
    'POST /playbooks/runtime_node/run': ({ body }) => runtimeRun('node', body),
    'POST /playbooks/runtime_nginx/run': ({ body }) => runtimeRun('nginx', body),
    'GET /runtimes/php/extension-catalog': () => PHP_EXTENSION_CATALOG,
    'POST /playbooks/php_extension/run': ({ body }) => {
      const data = body as { dry_run?: boolean; params?: Record<string, string> }
      if (data.dry_run) {
        return {
          run: run('dry_run', 'php_extension', [
            step({
              id: 'extension',
              name: 'PHP 扩展',
              action: 'php_extension',
              text: `预演：${data.params?.op ?? ''} ${data.params?.extension ?? ''}`,
              plan: [`php8.2-${data.params?.extension ?? ''}`],
            }),
          ]),
        }
      }
      return { run: run('ok', 'php_extension') }
    },
    'GET /runs/run_runtime_docker/events': () =>
      sseResponse([{ type: 'snapshot', run: run('ok', 'runtime_docker') }]),
    'GET /runs/run_runtime_php/events': () =>
      sseResponse([{ type: 'snapshot', run: run('ok', 'runtime_php') }]),
    'GET /runs/run_runtime_node/events': () =>
      sseResponse([{ type: 'snapshot', run: run('ok', 'runtime_node') }]),
    'GET /runs/run_runtime_nginx/events': () =>
      sseResponse([{ type: 'snapshot', run: run('ok', 'runtime_nginx') }]),
  }
}

/** 运行环境安装：预演同步；真实执行先回 detach 的 queued 记录，再走事件流。 */
function runtimeRun(runtime: string, body: unknown) {
  const data = body as { dry_run?: boolean; detach?: boolean; params?: Record<string, string> }
  if (data.dry_run) return { run: runtimeDry(runtime, data.params?.version) }
  if (data.detach) return { run: run('queued', 'runtime_' + runtime) }
  return { run: run('ok', 'runtime_' + runtime) }
}

/** Docker 应用商店页签的测试替身：catalog + 已安装实例 + 执行报告。
 * 软件市场（/apps）现在只含系统应用，Docker 应用行为集中在 Docker 页。 */
function DockerStoreHarness() {
  const [run, setRun] = useState<RunRecord | null>(null)
  return (
    <>
      <StoreSection
        scope="docker"
        onShowReport={setRun}
        onOpenDeploy={() => document.getElementById('apps-installed')?.scrollIntoView({ behavior: 'smooth', block: 'start' })}
      />
      <DeploySection onShowReport={setRun} onOpenRuntimes={() => undefined} />
      <RunReportDialog run={run} onClose={() => setRun(null)} />
    </>
  )
}

function setup(overrides: Record<string, Handler> = {}, options: { store?: boolean } = {}) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  env.services = { status: 'authed', api: fake.api, runs: createRuns({ api: fake.api }) }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage(initial = '/apps') {
    if (options.store) {
      return render(
        <QueryClientProvider client={client}>
          <MemoryRouter initialEntries={[initial]}>
            <DockerStoreHarness />
          </MemoryRouter>
        </QueryClientProvider>,
      )
    }
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/apps" element={<AppsPage />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage }
}

/** 旧的 /apps Docker 商店用例仍覆盖同一套 StoreSection/DeploySection。 */
function setupStore(overrides: Record<string, Handler> = {}) {
  return setup(overrides, { store: true })
}

/** 旧主版本实例夹具：catalog PostgreSQL 19，实例仍停在 v16。 */
function oldPostgresHandlers(overrides: Record<string, Handler> = {}) {
  return {
    'GET /apps': () => {
      const data = catalog()
      data.items[1] = { ...data.items[1], installed_instances: [PG_OLD] }
      return data
    },
    'GET /apps/instances': () => ({ items: [PG_OLD], docker_available: true }),
    'GET /apps/instances/postgres/config': () => ({
      app: POSTGRES,
      instance: PG_OLD,
      values: { PORT: '5432', POSTGRES_DB: 'postgres', POSTGRES_USER: 'postgres' },
      secrets_set: ['POSTGRES_PASSWORD'],
      image_mirror: '',
      env_exists: true,
    }),
    ...overrides,
  }
}

function oldPostgresStoreSetup(overrides: Record<string, Handler> = {}) {
  return setupStore(oldPostgresHandlers(overrides))
}

function bodiesFor(calls: Call[], id: string) {
  return calls
    .filter((call) => call.method === 'POST' && call.path === '/playbooks/' + id + '/run')
    .map((call) => call.body as { params?: Record<string, string>; dry_run?: boolean; detach?: boolean })
}

function appCard(name: string): HTMLElement {
  const cards = Array.from(document.querySelectorAll('[data-app-card]'))
  if (cards.length > 0) {
    const match = cards.find((element) =>
      (element.querySelector('h3')?.textContent || '').includes(name),
    )
    if (match) return match as HTMLElement
  }
  const row = Array.from(document.querySelectorAll('tbody tr')).find((element) =>
    (element.querySelector('td')?.textContent || '').includes(name),
  )
  if (!row) throw new Error('找不到应用项：' + name)
  return row as HTMLElement
}

function visibleAppItems(): HTMLElement[] {
  const cards = Array.from(document.querySelectorAll('[data-app-card]')) as HTMLElement[]
  if (cards.length > 0) return cards
  return Array.from(document.querySelectorAll('tbody tr')) as HTMLElement[]
}

/** 统一应用表 → 系统应用行 → 管理对话框。 */
async function openSystemApp(user: ReturnType<typeof userEvent.setup>, name: string): Promise<HTMLElement> {
  await waitFor(() => expect(appCard(name)).toBeInTheDocument())
  await user.click(appCard(name))
  return screen.findByRole('dialog')
}

/** 应用表格 → 单个合并安装对话框（详情 / 安装或配置 页签）。 */
async function openInstallDialog(user: ReturnType<typeof userEvent.setup>, name: string): Promise<HTMLElement> {
  await waitFor(() => expect(appCard(name)).toBeInTheDocument())
  await user.click(appCard(name))
  const title = await screen.findByText(new RegExp('安装 ' + name))
  return title.closest('[role="dialog"]') as HTMLElement
}

/** 合并对话框的第二个页签：未安装是「安装」，已安装是「配置」。 */
async function openSecondTab(user: ReturnType<typeof userEvent.setup>, dialog: HTMLElement): Promise<void> {
  await user.click(within(dialog).getByRole('tab', { name: /^(安装|配置)$/ }))
}

/** 打开安装表单：第二个页签后再点「安装新实例」（仅已安装应用需要）。 */
async function openInstallForm(user: ReturnType<typeof userEvent.setup>, dialog: HTMLElement): Promise<void> {
  await openSecondTab(user, dialog)
  const addInstance = within(dialog).queryByRole('button', { name: '安装新实例' })
  if (addInstance) await user.click(addInstance)
}

function instanceRow(id: string): HTMLElement {
  const row = document.querySelector(`[data-instance="${id}"]`)
  if (!row) throw new Error('找不到实例卡片：' + id)
  return row as HTMLElement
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
  window.localStorage.removeItem('zaobot.apps.store.view')
  env.toast.success.mockClear()
  env.toast.error.mockClear()
})

/* ============================================================
 * 数据层：分组、校验、口令、端口与参数
 * ============================================================ */

describe('catalog 分组与状态', () => {
  it('按固定分类顺序分组，空分类不出现', () => {
    const groups = groupApps(catalog().items)
    expect(groups.map((group) => group.label)).toEqual(['数据库', '工具', '缓存'])
    expect(groups.find((group) => group.category === 'cache')?.items).toHaveLength(1)
  })

  it('未安装与 N 个实例的卡片摘要', () => {
    expect(appInstallSummary([])).toMatchObject({ installed: 0, label: '未安装' })
    expect(appInstallSummary([RUNNING, STOPPED])).toMatchObject({ installed: 2, running: 1, label: '2 个实例' })
  })

  it('未知分类归入其他', () => {
    const item = { ...catalog().items[0], app: { ...REDIS, category: 'weird' } } as unknown as AppCatalogItem
    expect(groupApps([item])[0].category).toBe('other')
  })
})

describe('主版本解析与升级判定', () => {
  it('appVersionMajor 取开头数字，支持 v 前缀，非法返回 null', () => {
    expect(appVersionMajor('19')).toBe(19)
    expect(appVersionMajor('8.12')).toBe(8)
    expect(appVersionMajor('2.5.13')).toBe(2)
    expect(appVersionMajor('1.12.0')).toBe(1)
    expect(appVersionMajor('v1.12.0')).toBe(1)
    expect(appVersionMajor(' V8.12 ')).toBe(8)
    expect(appVersionMajor(19)).toBe(19)
    expect(appVersionMajor('latest')).toBeNull()
    expect(appVersionMajor('0')).toBeNull()
    expect(appVersionMajor('')).toBeNull()
    expect(appVersionMajor(null)).toBeNull()
    expect(appVersionMajor(undefined)).toBeNull()
  })

  it('isMajorAppUpgrade 只在两端都能解析且主版本不同时成立', () => {
    expect(isMajorAppUpgrade('19', '16')).toBe(true)
    expect(isMajorAppUpgrade('8.12', '7.4')).toBe(true)
    expect(isMajorAppUpgrade('2.5.13', '1.23.16')).toBe(true)
    expect(isMajorAppUpgrade('1.12.0', '1.10')).toBe(false)
    expect(isMajorAppUpgrade('1.12.0', 'v1.10.3')).toBe(false)
    expect(isMajorAppUpgrade('19', 'unknown')).toBe(false)
    expect(isMajorAppUpgrade(null, '16')).toBe(false)
    expect(isMajorAppUpgrade('latest', '16')).toBe(false)
  })
})

describe('manifest 字段校验', () => {
  it('端口必须是 1..65535 的整数', () => {
    const port = REDIS.params[0]
    expect(validateParam(port, '6379')).toEqual({ value: '6379' })
    expect(validateParam(port, '0').error).toContain('1..65535')
    expect(validateParam(port, '70000').error).toContain('1..65535')
    expect(validateParam(port, '1e3').error).toContain('1..65535')
    expect(validateParam(port, ' 8080 ').value).toBe('8080')
  })

  it('text 的字符集与长度按 manifest 收窄', () => {
    const text = POSTGRES.params[2]
    expect(validateParam(text, 'zaobot_db').value).toBe('zaobot_db')
    expect(validateParam(text, 'zaobot-db').error).toContain('A-Za-z0-9_')
    expect(validateParam({ ...text, max_len: 4 }, 'abcdef').error).toContain('1..=4')
  })

  it('必填口令为空、长度越界、字符越界都就地报错', () => {
    const password = REDIS.params[1]
    expect(validateParam(password, '').error).toBe('访问口令是必填的')
    expect(validateParam(password, 'short').error).toContain('12..=64')
    expect(validateParam(password, 'has space in it 123').error).toContain('不允许的字符')
    expect(validateParam(password, generatePassword(20)).value).toHaveLength(20)
  })

  it('select / number / bool 的类型化校验', () => {
    const [, name, secret, mode, workers, debug] = ALL_TYPES.params
    expect(validateParam(name, 'web_1').value).toBe('web_1')
    expect(validateParam(secret, '').value).toBe('')
    expect(validateParam(mode, 'fast').value).toBe('fast')
    expect(validateParam(mode, 'turbo').error).toContain('fast / safe')
    expect(validateParam(workers, '8').value).toBe('8')
    expect(validateParam(workers, '9').error).toContain('不能大于 8')
    expect(validateParam(workers, '1.5').error).toContain('需要整数')
    expect(validateParam(debug, 'false').value).toBe('false')
    expect(validateParam(debug, 'true').value).toBe('true')
  })

  it('整组校验收集每个字段的错误并归一默认值', () => {
    const values = defaultParamValues(ALL_TYPES)
    expect(values).toMatchObject({ PORT: '9000', MODE: 'safe', WORKERS: '2', DEBUG: 'false', NAME: '', SECRET: '' })
    const result = validateAppParams(ALL_TYPES, values)
    expect(result.errors).toHaveProperty('NAME')
    expect(result.errors).not.toHaveProperty('PORT')
  })

  it('「再装一个」顺延到第一个空闲实例名', () => {
    expect(nextInstanceName('redis', [])).toBe('')
    expect(nextInstanceName('redis', [RUNNING])).toBe('redis-2')
    expect(nextInstanceName('redis', [RUNNING, { ...RUNNING, id: 'redis-2' }])).toBe('redis-3')
    expect(nextInstanceName('postgres', [RUNNING])).toBe('')
  })

  it('实例名规则与 compose 项目名一致', () => {
    expect(instanceNameError('')).toBeNull()
    expect(instanceNameError('redis-2')).toBeNull()
    expect(instanceNameError('redis_2')).toBeNull()
    expect(instanceNameError('Redis')).toContain('小写')
    expect(instanceNameError('-redis')).toContain('首字符')
    expect(instanceNameError('re dis')).toContain('只允许')
    expect(instanceNameError('a'.repeat(64))).toContain('上限 63')
  })
})

describe('口令生成与端口预检', () => {
  it('生成口令长度在 12..64 且只含 ADR-017 字符集', () => {
    for (const length of [12, 20, 64]) {
      const password = generatePassword(length)
      expect(password).toHaveLength(length)
      expect(password).toMatch(/^[A-Za-z0-9!@#%^&*()_+=-]+$/)
    }
    expect(generatePassword(999)).toHaveLength(64)
    expect(generatePassword(1)).toHaveLength(12)
  })

  it('按 manifest 的 min/max 选生成长度', () => {
    expect(generatedPasswordLength({ min_len: 12, max_len: 64 })).toBe(20)
    expect(generatedPasswordLength({ min_len: 24, max_len: 64 })).toBe(24)
    expect(generatedPasswordLength({ min_len: 12, max_len: 16 })).toBe(16)
  })
})

describe('剧本参数与预演', () => {
  it('app_deploy 的 params 是 JSON 字符串，mode 可切 redeploy', () => {
    const params = appDeployParams('redis', '', { PORT: '6379' }, 'redeploy')
    expect(params).toEqual({ app: 'redis', instance: '', params: '{"PORT":"6379"}', mode: 'redeploy', image_mirror: '' })
  })

  it('app_destroy 的 purge 以字符串布尔传参', () => {
    expect(appDestroyParams('redis', 'redis', false)).toEqual({ app: 'redis', instance: 'redis', purge: 'false' })
    expect(appDestroyParams('redis', 'redis', true).purge).toBe('true')
  })

  it('运行时安装：Node 传固定版本，PHP 多版本透传版本与仓库同意', () => {
    expect(runtimeInstallRequest('docker')).toEqual({ playbook: 'runtime_docker', params: {} })
    expect(runtimeInstallRequest('php')).toEqual({ playbook: 'runtime_php', params: {} })
    expect(runtimeInstallRequest('php', '8.3', { phpRepoConsent: true })).toEqual({
      playbook: 'runtime_php',
      params: { version: '8.3', repo_consent: 'true' },
    })
    expect(runtimeInstallRequest('php', '8.3')).toEqual({
      playbook: 'runtime_php',
      params: { version: '8.3', repo_consent: 'false' },
    })
    expect(runtimeInstallRequest('node', '20.18.1')).toEqual({ playbook: 'runtime_node', params: { version: '20.18.1' } })
    expect(runtimeInstallRequest('nginx')).toEqual({ playbook: 'runtime_nginx', params: {} })
  })

  it('四个运行时 id 都有文案与安装请求', () => {
    const ids: RuntimeId[] = ['docker', 'php', 'node', 'nginx']
    for (const id of ids) {
      expect(RUNTIME_COPY[id].title.length).toBeGreaterThan(0)
      expect(RUNTIME_COPY[id].why.length).toBeGreaterThan(0)
      expect(runtimeInstallRequest(id).playbook).toBe('runtime_' + id)
    }
  })

  it('预演摘要与计划来自后端第一步', () => {
    const preview = previewOf(deployDry())
    expect(preview.summary).toContain('镜像 traefik/whoami:v1.12.0')
    expect(preview.plan[0]).toContain('mkdir -p')
    expect(previewOf(null).plan).toEqual([])
  })

  it('运行环境摘要按状态给出灯与文字', () => {
    expect(runtimeSummary(RUNTIMES.items[0] as never)).toMatchObject({ tone: 'ok', label: 'daemon 运行中' })
    expect(runtimeSummary(RUNTIMES.items[1] as never)).toMatchObject({ tone: 'ok', label: 'FPM 运行中' })
    expect(runtimeSummary(RUNTIMES.items[2] as never)).toMatchObject({ tone: 'ok', label: '1 个版本可用' })
    expect(runtimeSummary(RUNTIMES.items[3] as never)).toMatchObject({ tone: 'ok', label: '运行中' })
  })

  it('Nginx 摘要区分未安装、已安装未运行与运行中', () => {
    expect(nginxSummary({ installed: false, version: null, running: false, notes: [] })).toEqual({
      tone: 'off',
      label: '未安装',
    })
    expect(nginxSummary({ installed: true, version: '1.24.0', running: false, notes: [] })).toEqual({
      tone: 'warn',
      label: '已安装，未运行',
    })
    expect(nginxSummary({ installed: true, version: '1.24.0', running: true, notes: [] })).toEqual({
      tone: 'ok',
      label: '运行中',
    })
    expect(runtimeSummary(undefined)).toEqual({ tone: 'unknown', label: '未知' })
  })

})

/* ============================================================
 * 应用商店页面
 * ============================================================ */

describe('应用商店', () => {
  it('按分类渲染卡片、版本、说明与未安装状态', async () => {
    const fake = setupStore()
    fake.renderPage()
    await waitFor(() => expect(appCard('PostgreSQL')).toBeInTheDocument())
    expect(screen.getAllByText('缓存').length).toBeGreaterThan(0)
    expect(screen.getAllByText('工具').length).toBeGreaterThan(0)
    expect(screen.getAllByText('数据库').length).toBeGreaterThan(0)
    expect(appCard('PostgreSQL').textContent).toContain('v19')
    expect(appCard('PostgreSQL').textContent).toContain('未安装')
    expect(appCard('Redis').textContent).toContain('1 个实例')
    expect(appCard('Redis').textContent).toContain('运行中')
  })

  it('搜索、分类筛选与卡片/列表视图切换', async () => {
    const fake = setupStore()
    fake.renderPage()
    await waitFor(() => expect(appCard('PostgreSQL')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.type(screen.getByRole('textbox', { name: '搜索应用' }), 'postgres')
    expect(visibleAppItems().some((item) => item.textContent?.includes('Redis'))).toBe(false)
    await user.click(screen.getByRole('button', { name: '清空搜索' }))
    await user.click(screen.getByRole('button', { name: '缓存' }))
    await waitFor(() => expect(appCard('Redis')).toBeInTheDocument())
    expect(visibleAppItems().some((item) => item.textContent?.includes('PostgreSQL'))).toBe(false)

    // 切换到列表视图，仍然按当前筛选渲染表格
    await user.click(screen.getByRole('button', { name: '列表' }))
    await waitFor(() => expect(document.querySelectorAll('tbody tr').length).toBeGreaterThan(0))
    expect(Array.from(document.querySelectorAll('tbody tr')).some((row) => row.textContent?.includes('Redis'))).toBe(true)
    await user.click(screen.getByRole('button', { name: '卡片' }))
    await waitFor(() => expect(document.querySelectorAll('[data-app-card]').length).toBeGreaterThan(0))
  })

  it('应用行标注 Docker 应用与来源', async () => {
    const fake = setupStore()
    fake.renderPage()
    await waitFor(() => expect(appCard('PostgreSQL')).toBeInTheDocument())
    expect(appCard('PostgreSQL').textContent).toContain('Docker 应用')
    expect(appCard('PostgreSQL').textContent).toContain('官方')
    expect(document.querySelector('a[href="https://hub.docker.com/_/postgres"]')).toBeInTheDocument()
  })

  it('安装对话框可选镜像加速，预演参数带 image_mirror', async () => {
    const fake = setupStore()
    fake.renderPage()
    const user = userEvent.setup()
    const dialog = await openInstallDialog(user, 'Redis')
    await openInstallForm(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: /生成/ }))
    await user.selectOptions(within(dialog).getByLabelText('镜像下载源'), 'daocloud')
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'app_deploy')[0].params?.image_mirror).toBe('docker.m.daocloud.io')
  })

  it('自定义镜像源非法时就地报错并禁用提交', async () => {
    const fake = setupStore()
    fake.renderPage()
    const user = userEvent.setup()
    const dialog = await openInstallDialog(user, 'PostgreSQL')
    await openInstallForm(user, dialog)
    await user.selectOptions(within(dialog).getByLabelText('镜像下载源'), 'custom')
    await user.type(within(dialog).getByPlaceholderText('例如 docker.m.daocloud.io'), 'bad host')
    expect(within(dialog).getByRole('button', { name: '查看预演' })).toBeDisabled()
    expect(within(dialog).getByText(/不能包含空白字符/)).toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(0)
  })

  it('设置对话框读取当前参数与镜像源，口令留空保持', async () => {
    const fake = setupStore({
      'GET /apps/instances/redis/config': () => ({
        app: REDIS,
        instance: RUNNING,
        values: { PORT: '6379' },
        secrets_set: ['REDIS_PASSWORD'],
        image_mirror: 'docker.m.daocloud.io',
        env_exists: true,
      }),
    })
    fake.renderPage()
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(within(instanceRow('redis')).getByRole('button', { name: '设置' }))
    const dialog = await screen.findByRole('dialog')
    expect(await within(dialog).findByLabelText(/宿主端口/)).toHaveValue('6379')
    expect(within(dialog).getByLabelText('镜像下载源')).toHaveValue('daocloud')
    expect(within(dialog).getByLabelText(/访问口令/)).toHaveValue('')
    expect(within(dialog).getByText(/留空保持当前口令/)).toBeInTheDocument()
    // 设置流程仍使用原对话框：没有商店合并布局。
    expect(within(dialog).queryByText('安装设置')).not.toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: '管理实例' })).not.toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(1))
    const body = bodiesFor(fake.calls, 'app_deploy')[0]
    expect(body.params).toMatchObject({ app: 'redis', mode: 'redeploy', image_mirror: 'docker.m.daocloud.io' })
    expect(JSON.parse(body.params?.params || '{}')).toMatchObject({ PORT: '6379', REDIS_PASSWORD: '' })
  })

  it('更新按钮拉取镜像并重建容器', async () => {
    // 版本一致时才走 app_update；catalog 更高时按钮改为打开设置。
    const fake = setupStore({
      'GET /apps': () => {
        const data = catalog()
        data.items[0] = { ...data.items[0], app: { ...REDIS, version: '7.4' } }
        return data
      },
    })
    fake.renderPage()
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(within(instanceRow('redis')).getByRole('button', { name: '更新' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_update')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'app_update').map((body) => body.dry_run)).toEqual([true, false])
    for (const body of bodiesFor(fake.calls, 'app_update')) {
      expect(body.params).toEqual({ app: 'redis', instance: 'redis' })
    }
    expect(env.toast.success).toHaveBeenCalledWith('实例 redis 已拉取镜像并重建容器（数据卷保留）')
  })

  it('catalog 同主版本更高时更新按钮打开设置，可预演 redeploy（whoami 1.10 → 1.12.0）', async () => {
    const fake = setupStore({
      'GET /apps/instances/whoami/config': () => ({
        app: WHOAMI,
        instance: STOPPED,
        values: { PORT: '8080' },
        secrets_set: [],
        image_mirror: '',
        env_exists: true,
      }),
    })
    fake.renderPage()
    await waitFor(() => expect(instanceRow('whoami')).toBeInTheDocument())
    const user = userEvent.setup()
    const update = within(instanceRow('whoami')).getByRole('button', { name: '更新到 v1.12.0' })
    expect(update).toBeEnabled()
    await user.click(update)
    expect(await screen.findByText(/应用设置/)).toBeInTheDocument()
    expect(fake.calls.some((call) => call.method === 'GET' && call.path === '/apps/instances/whoami/config')).toBe(true)
    expect(await screen.findByLabelText(/宿主端口/)).toHaveValue('8080')
    await user.click(screen.getByRole('button', { name: '查看预演' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(1))
    expect(bodiesFor(fake.calls, 'app_deploy')[0].params).toMatchObject({
      app: 'whoami',
      instance: 'whoami',
      mode: 'redeploy',
    })
    expect(JSON.parse(bodiesFor(fake.calls, 'app_deploy')[0].params?.params || '{}')).toMatchObject({ PORT: '8080' })
  })

  it('合并对话框用页签切换：默认详情，点「安装」才显示安装字段', async () => {
    const fake = setupStore()
    fake.renderPage()
    await waitFor(() => expect(appCard('PostgreSQL')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(appCard('PostgreSQL'))
    const dialog = await screen.findByRole('dialog')

    // 只有一个对话框；默认停在详情页签，不自动切到安装。
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
    expect(within(dialog).getByRole('tab', { name: '详情' })).toHaveAttribute('aria-selected', 'true')
    expect(within(dialog).getByRole('tab', { name: '安装' })).toBeInTheDocument()
    expect(within(dialog).queryByLabelText(/宿主端口/)).not.toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: '立即安装' })).not.toBeInTheDocument()

    // 详情页签：说明与概览。
    expect(within(dialog).getByText(/PostgreSQL 19 数据库/)).toBeInTheDocument()
    expect(within(dialog).getByText('类型')).toBeInTheDocument()
    expect(within(dialog).getByText('来源')).toBeInTheDocument()
    expect(within(dialog).getByText('默认端口')).toBeInTheDocument()
    expect(within(dialog).getByText('数据卷')).toBeInTheDocument()
    expect(within(dialog).getByText('面板最低版本')).toBeInTheDocument()
    expect(within(dialog).getByText('postgres_data')).toBeInTheDocument()
    expect(within(dialog).getByText('安装参数')).toBeInTheDocument()
    expect(within(dialog).queryByText('安装设置')).not.toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '关闭' })).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '去安装' })).toBeInTheDocument()

    // 安装页签：字段与底部动作。
    await user.click(within(dialog).getByRole('tab', { name: '安装' }))
    expect(within(dialog).getByText('安装设置')).toBeInTheDocument()
    expect(within(dialog).getByLabelText(/宿主端口/)).toHaveValue('5432')
    expect(within(dialog).getByLabelText('镜像下载源')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '查看预演' })).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '安装' })).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '返回详情' })).toBeInTheDocument()
  })

  it('列表视图的行内「安装」也直接打开同一个合并对话框', async () => {
    const fake = setupStore()
    fake.renderPage()
    await waitFor(() => expect(appCard('PostgreSQL')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '列表' }))
    await waitFor(() => expect(document.querySelectorAll('tbody tr').length).toBeGreaterThan(0))

    const row = appCard('PostgreSQL')
    await user.click(within(row).getByRole('button', { name: '安装' }))
    const dialog = await screen.findByRole('dialog')
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
    await openSecondTab(user, dialog)
    expect(within(dialog).getByText('安装设置')).toBeInTheDocument()
    expect(within(dialog).getByLabelText(/宿主端口/)).toHaveValue('5432')
  })

  it('已安装应用显示管理实例，点击后关闭对话框并跳到已安装实例', async () => {
    const fake = setupStore()
    fake.renderPage()
    await waitFor(() => expect(appCard('Redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(appCard('Redis'))
    const dialog = await screen.findByRole('dialog')

    expect(within(dialog).getByText('1 个实例')).toBeInTheDocument()
    await openSecondTab(user, dialog)
    const manage = await within(dialog).findByRole('button', { name: '管理实例' })
    expect(manage).toBeInTheDocument()
    await user.click(manage)

    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(document.getElementById('apps-installed')).not.toBeNull()
  })

  it('已安装应用：配置页签内嵌实例设置，不打开第二个对话框', async () => {
    const fake = setupStore({
      'GET /apps/instances/redis/config': () => ({
        app: REDIS,
        instance: RUNNING,
        values: { PORT: '6379' },
        secrets_set: ['REDIS_PASSWORD'],
        image_mirror: '',
        env_exists: true,
      }),
    })
    fake.renderPage()
    await waitFor(() => expect(appCard('Redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(appCard('Redis'))
    const dialog = await screen.findByRole('dialog')

    expect(within(dialog).getByRole('tab', { name: '配置' })).toBeInTheDocument()
    await openSecondTab(user, dialog)

    expect(await within(dialog).findByLabelText(/宿主端口/)).toHaveValue('6379')
    expect(within(dialog).getByLabelText(/访问口令/)).toHaveValue('')
    expect(within(dialog).getByText(/留空保持当前口令/)).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '安装新实例' })).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '重新部署' })).toBeInTheDocument()
    // 设置表单内嵌在同一个对话框里，没有第二个 Dialog。
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
    expect(fake.calls.some((call) => call.method === 'GET' && call.path === '/apps/instances/redis/config')).toBe(true)
  })

  it('配置页签的「安装新实例」仍可切回安装表单', async () => {
    const fake = setupStore({
      'GET /apps/instances/redis/config': () => ({
        app: REDIS,
        instance: RUNNING,
        values: { PORT: '6379' },
        secrets_set: ['REDIS_PASSWORD'],
        image_mirror: '',
        env_exists: true,
      }),
    })
    fake.renderPage()
    await waitFor(() => expect(appCard('Redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(appCard('Redis'))
    const dialog = await screen.findByRole('dialog')

    expect(within(dialog).getByRole('button', { name: '去配置' })).toBeInTheDocument()
    await openSecondTab(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: '安装新实例' }))

    expect(within(dialog).getByText('安装设置')).toBeInTheDocument()
    expect(within(dialog).getByLabelText(/实例名/)).toHaveValue('redis-2')
    expect(within(dialog).getByRole('button', { name: '返回配置' })).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '安装' })).toBeInTheDocument()
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
  })

  it('软件市场只展示系统应用，不再嵌入 Docker 应用与已安装实例', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    expect(await screen.findByRole('heading', { level: 1, name: '软件市场' })).toBeInTheDocument()
    await waitFor(() => expect(appCard('PHP 运行环境')).toBeInTheDocument())
    expect(appCard('Node（托管版本）')).toBeInTheDocument()
    expect(appCard('Nginx')).toBeInTheDocument()
    expect(screen.queryByText('Docker 引擎')).not.toBeInTheDocument()
    expect(screen.queryByText('已安装实例')).not.toBeInTheDocument()
    expect(screen.queryByRole('tablist')).not.toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: '一键部署' })).not.toBeInTheDocument()
  })

  it('Docker daemon 不可用时 catalog 仍可浏览并提示去 Docker 页安装', async () => {
    const fake = setupStore({ 'GET /apps/instances': () => ({ items: [RUNNING], docker_available: false }) })
    fake.renderPage()
    expect(await screen.findByText('Docker daemon 不可用，暂时不能部署应用')).toBeInTheDocument()
    expect(screen.getByText(/请到 Docker 页安装并启动 Docker 引擎/)).toBeInTheDocument()
    expect((await screen.findAllByText('PostgreSQL')).length).toBeGreaterThan(0)
  })

  it('catalog 首载失败显示错误与重试', async () => {
    const fake = setupStore({
      'GET /apps': () => {
        throw new ApiError({ kind: 'http', status: 500, message: 'catalog 读取失败' })
      },
    })
    fake.renderPage()
    expect(await screen.findByText('应用 catalog 加载失败')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '重试' })).toBeInTheDocument()
  })

  it('catalog 与运行时都为空时有说明而不是空白', async () => {
    const fake = setupStore({
      'GET /apps': () => ({ zaobot_version: '0.5.0', host_port_scan: true, items: [] }),
      'GET /runtimes': () => ({ ...RUNTIMES, items: [] }),
    })
    fake.renderPage()
    expect(await screen.findByText('应用目录是空的')).toBeInTheDocument()
  })

  it('实例查询为空时隐藏底部已安装实例段，只保留顶部「已安装」筛选', async () => {
    const fake = setupStore({
      'GET /apps': () => {
        const data = catalog()
        data.items = data.items.map((item) => ({ ...item, installed_instances: [] }))
        return data
      },
      'GET /apps/instances': () => ({ items: [], docker_available: true }),
    })
    fake.renderPage('/apps?tab=deploy')
    await waitFor(() => expect(appCard('PostgreSQL')).toBeInTheDocument())

    // 查询成功返回 0 个实例后，底部整段（标题、计数、空态与编排链接）都不渲染。
    await waitFor(() => expect(document.getElementById('apps-installed')).toBeNull())
    expect(screen.queryByText('已安装实例')).not.toBeInTheDocument()
    expect(screen.queryByText('还没有已安装的应用')).not.toBeInTheDocument()
    expect(screen.queryByRole('link', { name: '在 Docker 编排中查看' })).not.toBeInTheDocument()

    // 顶部「已安装」筛选仍然可用，空态由它承担。
    expect(screen.getByRole('button', { name: '已安装' })).toBeInTheDocument()
  })

  it('安装对话框按 manifest 生成字段，必填口令就地报错且不发请求', async () => {
    const fake = setupStore()
    fake.renderPage()
    const user = userEvent.setup()
    const dialog = await openInstallDialog(user, 'Redis')
    await openInstallForm(user, dialog)
    expect(within(dialog).getByLabelText(/宿主端口/)).toHaveValue('6379')
    expect(within(dialog).getByLabelText(/访问口令/)).toHaveValue('')
    expect(within(dialog).getByLabelText(/实例名/)).toHaveValue('redis-2')
    expect(within(dialog).getByRole('button', { name: /生成/ })).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    expect(await within(dialog).findByText('访问口令是必填的')).toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(0)
  })

  it('生成口令、显示切换与端口失焦预检', async () => {
    const fake = setupStore({
      'GET /ports/check': () => ({
        port: 6379,
        in_use: true,
        listeners: [{ address: '127.0.0.1', process: 'redis-server' }],
      }),
    })
    fake.renderPage()
    const user = userEvent.setup()
    const dialog = await openInstallDialog(user, 'Redis')
    await openInstallForm(user, dialog)
    const password = within(dialog).getByLabelText(/访问口令/) as HTMLInputElement
    await user.click(within(dialog).getByRole('button', { name: /生成/ }))
    expect(password.value.length).toBeGreaterThanOrEqual(12)
    expect(password.value).toMatch(/^[A-Za-z0-9!@#%^&*()_+=-]+$/)
    await user.click(within(dialog).getByRole('button', { name: '显示口令' }))
    expect(password.type).toBe('text')
    const port = within(dialog).getByLabelText(/宿主端口/)
    await user.click(port)
    await user.tab()
    const notices = await within(dialog).findAllByText(/端口 6379 已被占用（监听地址 127\.0\.0\.1；进程 redis-server）/)
    expect(notices.length).toBeGreaterThan(0)
    expect(within(dialog).getByRole('button', { name: '查看预演' })).toBeDisabled()
  })

  it('端口越界就地报错', async () => {
    const fake = setupStore()
    fake.renderPage()
    const user = userEvent.setup()
    const dialog = await openInstallDialog(user, 'PostgreSQL')
    await openInstallForm(user, dialog)
    const port = within(dialog).getByLabelText(/宿主端口/)
    await user.clear(port)
    await user.type(port, '70000')
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    expect(await within(dialog).findByText(/需要 1..65535 的端口/)).toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(0)
  })

  it('预演展示服务/镜像/端口/卷摘要与计划，确认后才执行且口令不进预演', async () => {
    const fake = setupStore()
    fake.renderPage()
    const user = userEvent.setup()
    let dialog = await openInstallDialog(user, 'Redis')
    await openInstallForm(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: /生成/ }))
    const generated = (within(dialog).getByLabelText(/访问口令/) as HTMLInputElement).value
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    expect(await within(dialog).findByText(/预演通过，尚未执行/)).toBeInTheDocument()
    expect(within(dialog).getByText(/镜像 traefik\/whoami:v1.12.0/)).toBeInTheDocument()
    expect(within(dialog).getAllByText(/字段：PORT；值不展示/).length).toBeGreaterThan(0)
    expect(document.body.textContent).not.toContain(generated)
    expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(1)
    expect(bodiesFor(fake.calls, 'app_deploy')[0].dry_run).toBe(true)
    await user.click(within(dialog).getByRole('button', { name: '确认安装' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(2))
    const body = bodiesFor(fake.calls, 'app_deploy')[1]
    expect(body.dry_run).toBe(false)
    expect(body.params).toMatchObject({ app: 'redis', mode: 'deploy' })
    expect(JSON.parse(body.params?.params || '{}')).toMatchObject({ PORT: '6379', REDIS_PASSWORD: generated })
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(env.toast.success).toHaveBeenCalledWith('Redis 已部署')
  })

  it('预演失败停在对话框并可打开报告', async () => {
    const fake = setupStore({
      'POST /playbooks/app_deploy/run': () =>
        run('failed', 'app_deploy', [step({ status: 'failed', error: '宿主端口 8080 已被占用' })]),
    })
    fake.renderPage()
    const user = userEvent.setup()
    const dialog = await openInstallDialog(user, 'whoami')
    await openInstallForm(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    expect(await within(dialog).findByText(/宿主端口 8080 已被占用/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '打开报告' }))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    expect(screen.getAllByRole('dialog').length).toBeGreaterThan(0)
  })

  it('真实执行失败停在对话框并保留输入', async () => {
    const fake = setupStore({
      'POST /playbooks/app_deploy/run': ({ body }) => {
        const dry = (body as { dry_run?: boolean }).dry_run
        return { run: dry ? deployDry() : run('failed', 'app_deploy', [step({ status: 'failed', error: 'docker compose up 失败：镜像拉取超时' })]) }
      },
    })
    fake.renderPage()
    const user = userEvent.setup()
    const dialog = await openInstallDialog(user, 'whoami')
    await openInstallForm(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    await within(dialog).findByText(/预演通过/)
    await user.click(within(dialog).getByRole('button', { name: '确认安装' }))
    expect(await within(dialog).findByText(/镜像拉取超时/)).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '返回修改' })).toBeInTheDocument()
  })
})

/* ============================================================
 * 实例列表与生命周期
 * ============================================================ */

describe('实例列表', () => {
  it('展示应用、实例、状态、端口、创建时间与引用站点', async () => {
    const fake = setupStore()
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    // 有实例时保留锚点与编排入口，应用行的「管理」仍能滚到这里。
    expect(document.getElementById('apps-installed')).not.toBeNull()
    expect(screen.getByRole('link', { name: '在 Docker 编排中查看' })).toHaveAttribute('href', '/containers?tab=compose')
    expect(within(instanceRow('redis')).getByText('运行中')).toBeInTheDocument()
    expect(within(instanceRow('redis')).getByText('127.0.0.1:6379')).toBeInTheDocument()
    expect(within(instanceRow('redis')).getByRole('link', { name: 'app.test' })).toBeInTheDocument()
    expect(within(instanceRow('whoami')).getByText('已停止')).toBeInTheDocument()
    expect(within(instanceRow('whoami')).getByRole('button', { name: '启动' })).toBeInTheDocument()
    expect(within(instanceRow('whoami')).queryByRole('button', { name: '停止' })).not.toBeInTheDocument()
  })

  it('旧主版本实例显示迁移警示并禁用更新，点击不发部署请求', async () => {
    const fake = oldPostgresStoreSetup()
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('postgres')).toBeInTheDocument())
    const row = instanceRow('postgres')

    expect(within(row).getByText('主版本升级需要迁移')).toBeInTheDocument()
    expect(within(row).getByText(
      /catalog 已更新到 v19（主版本 16 → 19）：不能复用旧数据卷原地重建。请先备份，在应用商店用新实例名安装 v19，再迁移数据。/,
    )).toBeInTheDocument()

    const update = within(row).getByRole('button', { name: '主版本 v19 需迁移' })
    expect(update).toBeDisabled()
    expect(update.getAttribute('title')).toContain('不能复用旧数据卷原地重建')
    expect(update.getAttribute('title')).toContain('请先备份')

    fireEvent.click(update)
    expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(0)
    expect(bodiesFor(fake.calls, 'app_update')).toHaveLength(0)

    // 设置与停止仍可用：设置可查看旧实例配置，停止可停旧实例。
    expect(within(row).getByRole('button', { name: '设置' })).toBeEnabled()
    expect(within(row).getByRole('button', { name: '停止' })).toBeEnabled()
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '设置' }))
    expect(await screen.findByText(/应用设置/)).toBeInTheDocument()
    expect(fake.calls.some((call) => call.method === 'GET' && call.path === '/apps/instances/postgres/config')).toBe(true)
    expect(await screen.findByLabelText(/宿主端口/)).toHaveValue('5432')
  })

  it('390：主版本警示换行、操作行可换行且禁用按钮可读', async () => {
    const fake = oldPostgresStoreSetup()
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('postgres')).toBeInTheDocument())
    const row = instanceRow('postgres')

    const alert = within(row).getByRole('alert')
    expect(alert.className).toContain('min-w-0')
    const description = alert.querySelector('[data-slot="alert-description"]') as HTMLElement
    expect(description.className).toContain('break-words')
    expect(description.textContent).toContain('不能复用旧数据卷原地重建')

    const update = within(row).getByRole('button', { name: '主版本 v19 需迁移' })
    const actions = update.parentElement as HTMLElement
    expect(actions.className).toContain('flex-wrap')
    expect(update.className).toContain('disabled:pointer-events-auto')
    expect(update.className).not.toContain('w-[')
    for (const element of Array.from(row.querySelectorAll<HTMLElement>('[class]'))) {
      expect(element.getAttribute('class') ?? '').not.toContain('min-w-[')
    }
  })

  it('有引用站点时彻底删除被阻断并列出域名，不发请求', async () => {
    const fake = setupStore()
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(within(instanceRow('redis')).getByRole('button', { name: '彻底删除' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText('被站点引用，不能彻底删除')).toBeInTheDocument()
    expect(within(dialog).getByRole('link', { name: 'app.test' })).toBeInTheDocument()
    expect(within(dialog).queryByLabelText(/输入实例名确认/)).not.toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'app_destroy')).toHaveLength(0)
  })

  it('停止并移除：确认后预演 + 执行 purge=false', async () => {
    const fake = setupStore()
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(within(instanceRow('whoami')).getByRole('button', { name: '停止并移除' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/命名卷与实例目录保留/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '停止并移除' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_destroy')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'app_destroy').map((body) => body.params?.purge)).toEqual(['false', 'false'])
    expect(env.toast.success).toHaveBeenCalledWith('实例 whoami 已停止并移除容器（数据保留）')
  })

  it('彻底删除要求输入实例名，两步都带 purge=true', async () => {
    const fake = setupStore()
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(within(instanceRow('whoami')).getByRole('button', { name: '彻底删除' }))
    const dialog = await screen.findByRole('dialog')
    const confirmButton = within(dialog).getByRole('button', { name: '彻底删除' })
    expect(confirmButton).toBeDisabled()
    await user.type(within(dialog).getByLabelText(/输入实例名确认/), 'whoami')
    expect(confirmButton).toBeEnabled()
    await user.click(confirmButton)
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_destroy')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'app_destroy').map((body) => body.params?.purge)).toEqual(['true', 'true'])
    expect(env.toast.success).toHaveBeenCalledWith('实例 whoami 已彻底删除（容器、命名卷与目录）')
  })

  it('重新部署走 app_deploy mode=redeploy，参数需要重填', async () => {
    const fake = setupStore()
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(within(instanceRow('redis')).getByRole('button', { name: '重新部署' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/重新部署 Redis/)).toBeInTheDocument()
    expect(within(dialog).getByText(/面板不会读取已存口令/)).toBeInTheDocument()
    // 重新部署保持原有窄表单布局，不出现合并布局的概览 / 管理实例。
    expect(within(dialog).queryByText('安装设置')).not.toBeInTheDocument()
    expect(within(dialog).queryByText('概览')).not.toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: '管理实例' })).not.toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: /生成/ }))
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    await within(dialog).findByText(/预演通过/)
    await user.click(within(dialog).getByRole('button', { name: '确认重新部署' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_deploy')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'app_deploy')[0].params).toMatchObject({ app: 'redis', instance: 'redis', mode: 'redeploy' })
  })

  it('每个实例都有在 Docker 编排中查看的链接', async () => {
    const fake = setupStore()
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    expect(within(instanceRow('redis')).getByRole('link', { name: /在 Docker 编排中查看/ })).toHaveAttribute('href', '/containers?tab=compose')
  })
})

function renderInstall(
  manifest: AppManifest,
  portCheck: (port: number) => Promise<PortCheckResponse>,
) {
  return render(
    <AppInstallDialog
      open
      manifest={manifest}
      onOpenChange={() => undefined}
      onInstalled={() => undefined}
      onShowReport={() => undefined}
      portCheck={portCheck}
    />,
  )
}

/* ============================================================
 * F-14b：启停参数、实例启停按钮、端口预检阻断/降级/竞态
 * ============================================================ */

describe('F-14b 启停参数与端口结果', () => {
  it('app_start/app_stop 只传 app 与 instance，data_dir 不由前端提供', () => {
    expect(appStartParams('whoami', '  who  ')).toEqual({ app: 'whoami', instance: 'who' })
    expect(appStartParams('redis', '')).toEqual({ app: 'redis', instance: '' })
    expect(appStopParams('redis', 'redis')).toEqual({ app: 'redis', instance: 'redis' })
    expect(appStartParams('redis', 'redis')).not.toHaveProperty('data_dir')
    expect(appStopParams('redis', 'redis')).not.toHaveProperty('data_dir')
  })

  it('端口占用结果给出端口、去重后的监听地址与进程', () => {
    const outcome = portCheckOutcome({
      port: 6379,
      in_use: true,
      listeners: [
        { address: '127.0.0.1', process: 'redis-server' },
        { address: '::', process: 'redis-server' },
        { address: '127.0.0.1', process: '' },
      ],
    })
    expect(outcome.status).toBe('occupied')
    expect(outcome.addresses).toEqual(['127.0.0.1', '::'])
    expect(outcome.message).toBe('端口 6379 已被占用（监听地址 127.0.0.1、::；进程 redis-server）')
  })

  it('空闲与 in_use:null 的降级文案（以后端为准，不假装占用）', () => {
    expect(portCheckOutcome({ port: 18080, in_use: false, listeners: [] })).toMatchObject({
      status: 'free',
      message: '端口 18080 未被监听',
    })
    const degraded = portCheckOutcome({
      port: 18080,
      in_use: null,
      listeners: [],
      note: 'ss 不可用，未能检查宿主端口占用：No such file or directory',
    })
    expect(degraded.status).toBe('unknown')
    expect(degraded.message).toContain('ss 不可用')
    expect(degraded.message).toContain('以后端为准')
    expect(portCheckOutcome(null).status).toBe('unknown')
  })
})

describe('F-14b 实例启停', () => {
  it('运行中显示「停止」，已停止显示「启动」，两者都保留「重新部署」', async () => {
    const fake = setupStore()
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    const running = within(instanceRow('redis'))
    expect(running.getByRole('button', { name: '停止' })).toBeInTheDocument()
    expect(running.queryByRole('button', { name: '启动' })).not.toBeInTheDocument()
    expect(running.getByRole('button', { name: '重新部署' })).toBeInTheDocument()
    const stopped = within(instanceRow('whoami'))
    expect(stopped.getByRole('button', { name: '启动' })).toBeInTheDocument()
    expect(stopped.queryByRole('button', { name: '停止' })).not.toBeInTheDocument()
    expect(stopped.getByRole('button', { name: '重新部署' })).toBeInTheDocument()
  })

  it('停止走 app_stop 预演两级，参数不含 data_dir，状态切换后按钮变为启动', async () => {
    let redisStatus = 'running'
    const fake = setupStore({
      'GET /apps/instances': () => ({
        items: [{ ...RUNNING, status: redisStatus }, STOPPED],
        docker_available: true,
      }),
      'POST /playbooks/app_stop/run': ({ body }) => {
        const dry = (body as { dry_run?: boolean }).dry_run
        if (!dry) redisStatus = 'stopped'
        return {
          run: dry
            ? run('dry_run', 'app_stop', [step({ id: 'stop', name: '停止', action: 'app_stop', text: '将停止实例', plan: ['docker compose stop'] })])
            : run('ok', 'app_stop'),
        }
      },
    })
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(within(instanceRow('redis')).getByRole('button', { name: '停止' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_stop')).toHaveLength(2))
    const posts = bodiesFor(fake.calls, 'app_stop')
    expect(posts.map((post) => post.dry_run)).toEqual([true, false])
    for (const post of posts) expect(post.params).toEqual({ app: 'redis', instance: 'redis' })
    expect(env.toast.success).toHaveBeenCalledWith('实例 redis 已停止（容器保留，可再启动）')
    await waitFor(() => expect(within(instanceRow('redis')).getByRole('button', { name: '启动' })).toBeInTheDocument())
  })

  it('启动走 app_start 两级，不打开重填参数对话框，状态切换后按钮变为停止', async () => {
    let whoStatus = 'stopped'
    const fake = setupStore({
      'GET /apps/instances': () => ({
        items: [RUNNING, { ...STOPPED, status: whoStatus }],
        docker_available: true,
      }),
      'POST /playbooks/app_start/run': ({ body }) => {
        const dry = (body as { dry_run?: boolean }).dry_run
        if (!dry) whoStatus = 'running'
        return {
          run: dry
            ? run('dry_run', 'app_start', [step({ id: 'start', name: '启动', action: 'app_start', text: '将启动实例', plan: ['docker compose up -d'] })])
            : run('ok', 'app_start'),
        }
      },
    })
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('whoami')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(within(instanceRow('whoami')).getByRole('button', { name: '启动' }))
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    await waitFor(() => expect(bodiesFor(fake.calls, 'app_start')).toHaveLength(2))
    const posts = bodiesFor(fake.calls, 'app_start')
    expect(posts.map((post) => post.dry_run)).toEqual([true, false])
    for (const post of posts) expect(post.params).toEqual({ app: 'whoami', instance: 'whoami' })
    expect(env.toast.success).toHaveBeenCalledWith('实例 whoami 已启动')
    await waitFor(() => expect(within(instanceRow('whoami')).getByRole('button', { name: '停止' })).toBeInTheDocument())
  })

  it('启停失败就地显示失败步骤与报告链接，预演失败不再执行第二步', async () => {
    const fake = setupStore({
      'POST /playbooks/app_stop/run': () =>
        run('failed', 'app_stop', [
          step({ id: 'stop', name: '停止', action: 'app_stop', status: 'failed', error: 'docker compose stop 失败：权限不足' }),
        ]),
    })
    fake.renderPage('/apps?tab=deploy')
    await screen.findByText('已安装实例')
    await waitFor(() => expect(instanceRow('redis')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(within(instanceRow('redis')).getByRole('button', { name: '停止' }))
    const row = instanceRow('redis')
    expect(await within(row).findByText('停止失败')).toBeInTheDocument()
    expect(within(row).getByText(/停止：docker compose stop 失败：权限不足/)).toBeInTheDocument()
    expect(bodiesFor(fake.calls, 'app_stop')).toHaveLength(1)
    await user.click(within(row).getByRole('button', { name: '打开报告' }))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
  })
})

describe('F-14b 端口预检', () => {
  it('端口占用时显示端口与监听地址并禁用提交，换端口后恢复', async () => {
    const fake = setupStore({
      'GET /ports/check': ({ query }) => {
        const port = Number((query as { port?: number } | undefined)?.port)
        return port === 6379
          ? {
              port,
              in_use: true,
              listeners: [
                { address: '127.0.0.1', process: 'redis-server' },
                { address: '::', process: 'redis-server' },
              ],
            }
          : { port, in_use: false, listeners: [] }
      },
    })
    fake.renderPage()
    const user = userEvent.setup()
    const dialog = await openInstallDialog(user, 'Redis')
    await openInstallForm(user, dialog)
    const port = within(dialog).getByLabelText(/宿主端口/)
    await user.click(port)
    await user.tab()
    const occupied = await within(dialog).findAllByText(/端口 6379 已被占用（监听地址 127\.0\.0\.1、::；进程 redis-server）/)
    expect(occupied.length).toBeGreaterThan(0)
    const preview = within(dialog).getByRole('button', { name: '查看预演' })
    expect(preview).toBeDisabled()
    expect(fake.calls.filter((call) => call.path === '/ports/check').map((call) => call.query)).toContainEqual({ port: 6379 })

    await user.clear(port)
    await user.type(port, '16379')
    await user.tab()
    expect(await within(dialog).findByText('端口 16379 未被监听')).toBeInTheDocument()
    expect(preview).toBeEnabled()
  })

  it('接口降级（in_use:null）显示以后端为准，不禁用提交', async () => {
    const fake = setupStore({
      'GET /ports/check': ({ query }) => ({
        port: Number((query as { port?: number } | undefined)?.port),
        in_use: null,
        listeners: [],
        note: 'ss 不可用，未能检查宿主端口占用：No such file or directory',
      }),
    })
    fake.renderPage()
    const user = userEvent.setup()
    const dialog = await openInstallDialog(user, 'PostgreSQL')
    await openInstallForm(user, dialog)
    const port = within(dialog).getByLabelText(/宿主端口/)
    await user.click(port)
    await user.tab()
    const degraded = await within(dialog).findAllByText(/以后端为准/)
    expect(degraded.length).toBeGreaterThan(0)
    expect(within(dialog).queryByText(/已被占用/)).not.toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '查看预演' })).toBeEnabled()
  })

  it('输入停顿 400ms 才请求一次，连续输入只检查最后一次', async () => {
    setupStore()
    const portCheck = vi.fn(async (port: number): Promise<PortCheckResponse> => ({ port, in_use: false, listeners: [] }))
    renderInstall(WHOAMI, portCheck)
    const dialog = await screen.findByRole('dialog')
    const input = within(dialog).getByLabelText(/宿主端口/)
    vi.useFakeTimers()
    try {
      fireEvent.change(input, { target: { value: '18080' } })
      await act(async () => { vi.advanceTimersByTime(200) })
      fireEvent.change(input, { target: { value: '18081' } })
      await act(async () => { vi.advanceTimersByTime(250) })
      expect(portCheck).not.toHaveBeenCalled()
      await act(async () => { vi.advanceTimersByTime(200) })
      expect(portCheck).toHaveBeenCalledTimes(1)
      expect(portCheck).toHaveBeenCalledWith(18081)
      expect(within(dialog).getByText('端口 18081 未被监听')).toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })

  it('旧端口的晚到响应不覆盖新输入，也不误禁用提交', async () => {
    setupStore()
    const pending: Array<{ port: number; resolve: (data: PortCheckResponse) => void }> = []
    const portCheck = vi.fn((port: number) => new Promise<PortCheckResponse>((resolve) => {
      pending.push({ port, resolve })
    }))
    renderInstall(WHOAMI, portCheck)
    const dialog = await screen.findByRole('dialog')
    const input = within(dialog).getByLabelText(/宿主端口/)

    fireEvent.change(input, { target: { value: '18080' } })
    fireEvent.blur(input)
    await waitFor(() => expect(pending).toHaveLength(1))
    fireEvent.change(input, { target: { value: '18081' } })
    fireEvent.blur(input)
    await waitFor(() => expect(pending).toHaveLength(2))

    await act(async () => {
      pending.find((item) => item.port === 18081)!.resolve({ port: 18081, in_use: false, listeners: [] })
    })
    expect(await within(dialog).findByText('端口 18081 未被监听')).toBeInTheDocument()

    await act(async () => {
      pending.find((item) => item.port === 18080)!.resolve({
        port: 18080,
        in_use: true,
        listeners: [{ address: '0.0.0.0' }],
      })
      await Promise.resolve()
    })
    expect(within(dialog).queryByText(/端口 18080 已被占用/)).not.toBeInTheDocument()
    expect(within(dialog).getByText('端口 18081 未被监听')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '查看预演' })).toBeEnabled()
  })
})

/* ============================================================
 * 安装对话框的字段类型（直接渲染）
 * ============================================================ */

describe('manifest 表单字段类型', () => {
  it('select/number/bool/text 都有对应控件并读取默认值', async () => {
    const fake = setup()
    render(
      <AppInstallDialog
        open
        manifest={ALL_TYPES}
        onOpenChange={() => undefined}
        onInstalled={() => undefined}
        onShowReport={() => undefined}
        portCheck={() => Promise.resolve({ port: 9000, in_use: false, listeners: [] })}
      />,
    )
    const dialog = await screen.findByRole('dialog')
    const mode = within(dialog).getByLabelText(/模式/) as HTMLSelectElement
    expect(mode.tagName).toBe('SELECT')
    expect(mode.value).toBe('safe')
    expect(within(dialog).getByLabelText(/工作进程/)).toHaveValue('2')
    expect(within(dialog).getByLabelText(/调试/)).not.toBeChecked()
    await userEvent.setup().click(within(dialog).getByLabelText(/调试/))
    expect(within(dialog).getByLabelText(/调试/)).toBeChecked()
    expect(within(dialog).getByLabelText(/名称/)).toHaveValue('')
    expect(fake.calls).toHaveLength(0)
  })
})

/* ============================================================
 * 运行环境
 * ============================================================ */

describe('运行环境', () => {
  it('软件市场只显示 PHP / Node / Nginx 系统应用', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    await waitFor(() => expect(appCard('PHP 运行环境')).toBeInTheDocument())
    for (const name of ['PHP 运行环境', 'Node（托管版本）', 'Nginx']) {
      expect(appCard(name).textContent).toContain('系统应用')
    }
    expect(appCard('PHP 运行环境').textContent).toContain('FPM 运行中')
    expect(appCard('Node（托管版本）').textContent).toContain('1 个版本可用')
    expect(appCard('Nginx').textContent).toContain('1.24.0')
    expect(appCard('PHP 运行环境').textContent).toContain('PHP 站点由 Nginx 交给 PHP-FPM')
    expect(appCard('Node（托管版本）').textContent).toContain('Node 站点以后端进程运行')
    expect(appCard('Nginx').textContent).toContain('站点页需要 Nginx')
    expect(screen.queryByText('Docker 引擎')).not.toBeInTheDocument()
  })

  it('系统应用行打开单个合并对话框，默认停在详情页签', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    await waitFor(() => expect(appCard('PHP 运行环境')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(appCard('PHP 运行环境'))
    const dialog = await screen.findByRole('dialog')

    expect(screen.getAllByRole('dialog')).toHaveLength(1)
    expect(within(dialog).getByRole('tab', { name: '详情' })).toHaveAttribute('aria-selected', 'true')
    expect(within(dialog).getByRole('tab', { name: '配置' })).toBeInTheDocument()
    expect(within(dialog).getByRole('tab', { name: '安装' })).toBeInTheDocument()
    expect(within(dialog).getByText(/PHP 站点由 Nginx 交给 PHP-FPM/)).toBeInTheDocument()
    expect(within(dialog).getByText('安装信息')).toBeInTheDocument()
    expect(within(dialog).getByText('来源')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '管理 PHP' })).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '卸载 PHP 运行环境' })).toBeInTheDocument()
    // 详情页签不渲染安装或管理表单。
    expect(within(dialog).queryByRole('button', { name: '查看预演' })).not.toBeInTheDocument()
    expect(within(dialog).queryByRole('tab', { name: '服务' })).not.toBeInTheDocument()
  })

  it('详情页的安装/配置按钮只切换页签，不打开第二个对话框', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    await waitFor(() => expect(appCard('PHP 运行环境')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(appCard('PHP 运行环境'))
    const dialog = await screen.findByRole('dialog')

    await user.click(within(dialog).getByRole('button', { name: '安装 PHP' }))
    expect(within(dialog).getByRole('tab', { name: '安装' })).toHaveAttribute('aria-selected', 'true')
    expect(within(dialog).getByRole('button', { name: '查看预演' })).toBeInTheDocument()
    expect(within(dialog).getByText(/默认直接执行/)).toBeInTheDocument()
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
    expect(bodiesFor(fake.calls, 'runtime_php')).toHaveLength(0)

    await user.click(within(dialog).getByRole('tab', { name: '详情' }))
    await user.click(within(dialog).getByRole('button', { name: '管理 PHP' }))
    expect(within(dialog).getByRole('tab', { name: '配置' })).toHaveAttribute('aria-selected', 'true')
    expect(await within(dialog).findByRole('tab', { name: '服务' })).toBeInTheDocument()
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
  })

  it('已安装系统应用的配置页签内嵌管理内容，不打开第二个对话框', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    await waitFor(() => expect(appCard('PHP 运行环境')).toBeInTheDocument())
    const user = userEvent.setup()
    await user.click(appCard('PHP 运行环境'))
    const dialog = await screen.findByRole('dialog')

    await user.click(within(dialog).getByRole('tab', { name: '配置' }))
    expect(await within(dialog).findByRole('tab', { name: '服务' })).toBeInTheDocument()
    expect(within(dialog).getByRole('tab', { name: '配置文件' })).toBeInTheDocument()
    expect(within(dialog).getByRole('tab', { name: '扩展' })).toBeInTheDocument()
    expect(within(dialog).getByLabelText('PHP 版本')).toHaveValue('8.2')
    expect(within(dialog).getByRole('button', { name: '卸载 PHP 运行环境' })).toBeInTheDocument()
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
  })

  it('未安装系统应用的第二个页签是安装，安装内容内嵌且不自动预演', async () => {
    const fake = setup({ 'GET /runtimes': () => runtimesWithout('nginx') })
    fake.renderPage('/apps')
    await waitFor(() => expect(appCard('Nginx')).toBeInTheDocument())
    expect(appCard('Nginx').textContent).toContain('未安装')
    const user = userEvent.setup()
    await user.click(appCard('Nginx'))
    const dialog = await screen.findByRole('dialog')

    expect(within(dialog).getByRole('tab', { name: '详情' })).toHaveAttribute('aria-selected', 'true')
    expect(within(dialog).getByRole('tab', { name: '安装' })).toBeInTheDocument()
    expect(within(dialog).queryByRole('tab', { name: '配置' })).not.toBeInTheDocument()

    await user.click(within(dialog).getByRole('tab', { name: '安装' }))
    expect(within(dialog).getByRole('button', { name: '查看预演' })).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '安装' })).toBeInTheDocument()
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
    expect(bodiesFor(fake.calls, 'runtime_nginx')).toHaveLength(0)
  })

  it('非 root 的 hint 原样显示', async () => {
    const fake = setup()
    fake.renderPage('/apps?tab=runtimes')
    expect(await screen.findByText(/非 root 下可能读不到 docker daemon/)).toBeInTheDocument()
  })

  it('PHP 多版本：选择版本后必须先同意 SURY，预演/执行带版本与 repo_consent', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'PHP 运行环境')
    expect(within(systemDialog).getByText('多版本可用')).toBeInTheDocument()
    await user.click(within(systemDialog).getByRole('button', { name: '安装 PHP' }))
    const dialog = await screen.findByRole('dialog')
    await waitFor(() => expect(within(dialog).getByLabelText('PHP 安装方式')).toBeInTheDocument())
    await user.selectOptions(within(dialog).getByLabelText('PHP 安装方式'), '8.3')
    expect(await within(dialog).findByText('需要明确同意第三方仓库')).toBeInTheDocument()
    expect(
      bodiesFor(fake.calls, 'runtime_php').some((body) => body.params?.version === '8.3'),
    ).toBe(false)

    await user.click(within(dialog).getByRole('checkbox', { name: /我同意添加 SURY/ }))
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    await waitFor(() =>
      expect(bodiesFor(fake.calls, 'runtime_php').some(
        (body) =>
          body.dry_run === true &&
          body.params?.version === '8.3' &&
          body.params?.repo_consent === 'true',
      )).toBe(true),
    )
    await user.click(await within(dialog).findByRole('button', { name: '执行安装' }))
    await waitFor(() =>
      expect(bodiesFor(fake.calls, 'runtime_php').some(
        (body) =>
          body.dry_run === false &&
          body.params?.version === '8.3' &&
          body.params?.repo_consent === 'true',
      )).toBe(true),
    )
  })

  it('未知发行版：系统应用行标注不支持，详情里没有安装按钮', async () => {
    const fake = setup({ 'GET /runtimes': () => unsupportedRuntimes() })
    fake.renderPage('/apps')
    await waitFor(() => expect(appCard('PHP 运行环境')).toBeInTheDocument())
    for (const name of ['PHP 运行环境', 'Node（托管版本）', 'Nginx']) {
      expect(appCard(name).textContent).toContain('不支持自动安装')
    }
    const user = userEvent.setup()
    const dialog = await openSystemApp(user, 'PHP 运行环境')
    expect(within(dialog).getByText('这台机器不自动安装')).toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: '安装 PHP' })).not.toBeInTheDocument()
    expect(within(dialog).getAllByText(/未知发行版「Alpine Linux 3.20」/).length).toBeGreaterThan(0)
  })

  it('Nginx 安装：预演展示命令与新增包，确认后执行 runtime_nginx', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'Nginx')
    await user.click(within(systemDialog).getByRole('button', { name: '安装 Nginx' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    expect(await within(dialog).findByText(/将新增包：nginx/)).toBeInTheDocument()
    expect(within(dialog).getByText(/apt-get install -y --no-install-recommends nginx/)).toBeInTheDocument()
    expect(within(dialog).getAllByText(/systemctl enable --now nginx/).length).toBeGreaterThan(0)
    expect(within(dialog).getByText('nginx -v')).toBeInTheDocument()
    expect(within(dialog).getAllByText(/安装步骤不删除/).length).toBeGreaterThan(0)
    expect(within(dialog).queryByText(/remove|upgrade|curl|add-apt-repository/)).not.toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '执行安装' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'runtime_nginx')).toHaveLength(2))
    const posts = bodiesFor(fake.calls, 'runtime_nginx')
    expect(posts[0].dry_run).toBe(true)
    expect(posts[1].dry_run).toBe(false)
    expect(posts[0].params).toEqual({})
    expect(posts[1].params).toEqual({})
  })

  it('Nginx 安装对话框在窄屏下命令清单用换行而不是横向溢出', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'Nginx')
    expect(appCard('Nginx').textContent).toContain('1.24.0')
    await user.click(within(systemDialog).getByRole('button', { name: '安装 Nginx' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    const command = await within(dialog).findByText(/apt-get install -y --no-install-recommends nginx/)
    expect(command.className).toContain('break-all')
  })

  it('Node 安装：展示下载 URL 与 sha256，默认 LTS 且版本可切换', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'Node（托管版本）')
    await user.click(within(systemDialog).getByRole('button', { name: '安装 Node' }))
    const dialog = await screen.findByRole('dialog')
    const select = within(dialog).getByLabelText('Node 版本') as HTMLSelectElement
    expect(select.value).toBe('22.11.0')
    await user.selectOptions(select, '20.18.1')
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    expect((await within(dialog).findAllByText(/nodejs\.org\/dist\/v20\.18\.1/)).length).toBeGreaterThan(0)
    await user.click(within(dialog).getByRole('button', { name: '执行安装' }))
    await waitFor(() =>
      expect(
        bodiesFor(fake.calls, 'runtime_node').some(
          (body) => body.dry_run === false && body.params?.version === '20.18.1',
        ),
      ).toBe(true),
    )
    const posts = bodiesFor(fake.calls, 'runtime_node')
    expect(posts.some((body) => body.params?.version === '20.18.1' && body.dry_run === true)).toBe(true)
  })

  it('运行时预演失败停在对话框并可打开报告', async () => {
    const fake = setup({
      'POST /playbooks/runtime_php/run': () =>
        run('failed', 'runtime_php', [step({ id: 'install', status: 'failed', error: '未知发行版「Alpine Linux 3.20」' })]),
    })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'PHP 运行环境')
    await user.click(within(systemDialog).getByRole('button', { name: '安装 PHP' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    expect(await within(dialog).findByText(/未知发行版/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '打开报告' }))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
  })

  it('只读预演加载中允许 Esc 关闭对话框', async () => {
    const fake = setup({
      'POST /playbooks/runtime_php/run': () => new Promise(() => {}),
    })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'PHP 运行环境')
    await user.click(within(systemDialog).getByRole('button', { name: '安装 PHP' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    expect(within(dialog).getByText('正在生成计划…')).toBeInTheDocument()
    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('预演失败：打开报告留在 AlertAction，重试预演在底部操作区且可再次预演', async () => {
    const fake = setup({
      'POST /playbooks/runtime_php/run': () =>
        run('failed', 'runtime_php', [
          step({ id: 'install', status: 'failed', error: '未知发行版「Alpine Linux 3.20」' }),
        ]),
    })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'PHP 运行环境')
    await user.click(within(systemDialog).getByRole('button', { name: '安装 PHP' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    const alert = await within(dialog).findByRole('alert')
    expect(within(alert).getByRole('button', { name: '打开报告' })).toBeInTheDocument()
    expect(within(alert).queryByRole('button', { name: '重试预演' })).toBeNull()

    const footer = dialog.querySelector('[data-slot="dialog-footer"]') as HTMLElement | null
    expect(footer).not.toBeNull()
    const retry = within(footer as HTMLElement).getByRole('button', { name: '重试预演' })
    expect(retry).toBeInTheDocument()

    await user.click(retry)
    await waitFor(() =>
      expect(bodiesFor(fake.calls, 'runtime_php').length).toBeGreaterThanOrEqual(2),
    )
  })
})

describe('PHP 扩展管理（ADR-043）', () => {
  const EXT_PATH = '/runtimes/php/extensions'
  const CATALOG_PATH = '/runtimes/php/extension-catalog'

  function extensionCalls(calls: Call[]) {
    return calls.filter((call) => call.method === 'GET' && call.path === EXT_PATH)
  }

  function catalogCalls(calls: Call[]) {
    return calls.filter((call) => call.method === 'GET' && call.path === CATALOG_PATH)
  }

  function extensionItem(id: string): HTMLElement {
    const element = document.querySelector(`[data-extension-id="${id}"]`)
    if (!element) throw new Error('找不到扩展目录条目：' + id)
    return element as HTMLElement
  }

  async function openExtensions(user: ReturnType<typeof userEvent.setup>): Promise<HTMLElement> {
    const detail = await openSystemApp(user, 'PHP 运行环境')
    await user.click(within(detail).getByRole('button', { name: '管理 PHP' }))
    await user.click(await screen.findByRole('tab', { name: '扩展' }))
    return screen.getByRole('dialog')
  }

  it('normalizePhpExtensions 防御性归一：trim/去重/排序，available=false 保留 note', () => {
    expect(normalizePhpExtensions(null)).toEqual({
      available: false,
      version: '',
      binary: '',
      note: null,
      modules: [],
      zend_modules: [],
      ini: { loaded: null, scan_dir: null },
    })
    const data = normalizePhpExtensions({
      available: 'yes',
      version: ' 8.2 ',
      binary: ' php8.2 ',
      note: ' 回退到 php ',
      modules: [' curl ', 'Core', 'curl', 7, '', null],
      zend_modules: 'not-an-array',
      ini: { loaded: ' /etc/php/8.2/php.ini ', scan_dir: 42 },
    })
    expect(data.available).toBe(false)
    expect(data.version).toBe('8.2')
    expect(data.binary).toBe('php8.2')
    expect(data.note).toBe('回退到 php')
    expect(data.modules).toEqual(['Core', 'curl'])
    expect(data.zend_modules).toEqual([])
    expect(data.ini).toEqual({ loaded: '/etc/php/8.2/php.ini', scan_dir: null })
  })

  it('PHP 管理页显示扩展页签', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'PHP 运行环境')
    await user.click(within(systemDialog).getByRole('button', { name: '管理 PHP' }))
    expect(await screen.findByRole('tab', { name: '扩展' })).toBeInTheDocument()
  })

  it('Node 管理页不显示扩展页签', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()

    await openSystemApp(user, 'Node（托管版本）')
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '管理 Node' }))
    await screen.findByRole('tab', { name: '版本' })
    expect(within(dialog).queryByRole('tab', { name: '扩展' })).not.toBeInTheDocument()
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
  })

  it('只在扩展页签打开时请求，并跟随所选 PHP 版本', async () => {
    const twoVersions = runtimesWithPhpVersions([
      { version: '8.2', fpm_unit: 'php8.2-fpm', fpm_state: 'active', fpm_running: true, sockets: ['php8.2-fpm.sock'] },
      { version: '8.1', fpm_unit: 'php8.1-fpm', fpm_state: 'active', fpm_running: true, sockets: ['php8.1-fpm.sock'] },
    ])
    const fake = setup({
      'GET /runtimes': () => twoVersions,
      'GET /runtimes/php/extensions': () => PHP_EXTENSIONS,
      'GET /services/php8.1-fpm.service': () => ({
        item: {
          unit: 'php8.1-fpm.service',
          exists: true,
          load_state: 'loaded',
          active_state: 'active',
          sub_state: 'running',
          unit_file_state: 'enabled',
          main_pid: 301,
        },
      }),
      'GET /services/php8.1-fpm.service/logs': () => ({ text: 'fpm started', line_count: 1 }),
    })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'PHP 运行环境')
    await user.click(within(systemDialog).getByRole('button', { name: '管理 PHP' }))
    const select = await screen.findByLabelText('PHP 版本')
    expect(extensionCalls(fake.calls)).toHaveLength(0)
    expect(catalogCalls(fake.calls)).toHaveLength(0)
    await user.selectOptions(select, '8.1')
    expect(extensionCalls(fake.calls)).toHaveLength(0)
    expect(catalogCalls(fake.calls)).toHaveLength(0)

    await user.click(screen.getByRole('tab', { name: '扩展' }))
    await waitFor(() => expect(extensionCalls(fake.calls)).toHaveLength(1))
    expect(extensionCalls(fake.calls)[0].query).toEqual({ version: '8.1' })
    await waitFor(() => expect(catalogCalls(fake.calls)).toHaveLength(1))
    expect(catalogCalls(fake.calls)[0].query).toEqual({ version: '8.1' })
    expect(await screen.findByText('PHP 8.1')).toBeInTheDocument()
  })

  it('渲染模块、Zend 与 ini，搜索过滤且计数正确', async () => {
    const fake = setup({ 'GET /runtimes/php/extensions': () => PHP_EXTENSIONS })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    await openExtensions(user)

    expect(await screen.findByText('模块总数 8')).toBeInTheDocument()
    expect(screen.getByText('PHP 模块 6')).toBeInTheDocument()
    expect(screen.getByText('Zend 模块 2')).toBeInTheDocument()
    expect(screen.getByText('CLI php8.2')).toBeInTheDocument()
    expect(screen.getByText('Core')).toBeInTheDocument()
    expect(screen.getByText('curl')).toBeInTheDocument()
    expect(screen.getByText('Zend OPcache')).toBeInTheDocument()
    expect(screen.getByText('Xdebug')).toBeInTheDocument()
    expect(screen.getByText('/etc/php/8.2/fpm/php.ini')).toBeInTheDocument()
    expect(screen.getByText('/etc/php/8.2/fpm/conf.d')).toBeInTheDocument()
    // ADR-043：扩展页签同时展示可管理目录（有写按钮），不再宣称整页只读。
    expect(screen.getByText('可管理扩展')).toBeInTheDocument()
    expect(within(extensionItem('bcmath')).getByText('BCMath')).toBeInTheDocument()
    expect(within(extensionItem('bcmath')).getByText('未安装')).toBeInTheDocument()
    expect(within(extensionItem('bcmath')).getByRole('button', { name: '安装' })).toBeEnabled()
    expect(within(extensionItem('gd')).getByText('gd')).toBeInTheDocument()
    expect(within(extensionItem('gd')).getByText('已启用')).toBeInTheDocument()
    expect(within(extensionItem('gd')).getByRole('button', { name: '停用' })).toBeEnabled()
    expect(within(extensionItem('gd')).getByRole('button', { name: '卸载' })).toBeEnabled()
    expect(within(extensionItem('intl')).getByText('已安装未启用')).toBeInTheDocument()
    expect(within(extensionItem('intl')).getByRole('button', { name: '启用' })).toBeEnabled()
    expect(within(extensionItem('zip')).getByText('状态未知')).toBeInTheDocument()
    expect(within(extensionItem('zip')).queryByRole('button')).not.toBeInTheDocument()
    expect(screen.getByText(/只管理内置目录中的扩展/)).toBeInTheDocument()

    const search = screen.getByLabelText('搜索模块')
    await user.type(search, 'OPCACHE')
    expect(screen.getByText('Zend OPcache')).toBeInTheDocument()
    expect(screen.queryByText('Core')).not.toBeInTheDocument()
    expect(screen.queryByText('Xdebug')).not.toBeInTheDocument()
    expect(screen.getByText('匹配 1 个模块')).toBeInTheDocument()
    expect(screen.getByText('Zend')).toBeInTheDocument()

    await user.clear(search)
    await user.type(search, 'zzz')
    expect(screen.getByText('没有匹配「zzz」的模块')).toBeInTheDocument()
  })

  it('available=false 显示 note 与只读诊断，不渲染假模块', async () => {
    const fake = setup({
      'GET /runtimes/php/extensions': () => ({
        available: false,
        version: '8.2',
        binary: null,
        note: 'php8.2 -m 返回退出码 127：No such file or directory',
        modules: [],
        zend_modules: [],
        ini: { loaded: null, scan_dir: null },
      }),
    })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    await openExtensions(user)

    expect(
      await screen.findByText('php8.2 -m 返回退出码 127：No such file or directory'),
    ).toBeInTheDocument()
    expect(screen.getByText(/只读诊断：未执行安装\/启用/)).toBeInTheDocument()
    expect(screen.queryByLabelText('PHP 扩展模块列表')).not.toBeInTheDocument()
    expect(screen.queryByText('Core')).not.toBeInTheDocument()
    expect(screen.queryByText('模块总数 0')).not.toBeInTheDocument()
  })

  it('接口错误显示文案与重试；切走页签后不再请求', async () => {
    let attempts = 0
    const fake = setup({
      'GET /runtimes/php/extensions': () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError({ kind: 'http', status: 502, message: 'PHP 扩展读取失败' })
        }
        return PHP_EXTENSIONS
      },
    })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    await openExtensions(user)

    expect((await screen.findAllByText('PHP 扩展读取失败')).length).toBeGreaterThan(0)
    expect(extensionCalls(fake.calls)).toHaveLength(1)
    await user.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('Core')).toBeInTheDocument()
    expect(extensionCalls(fake.calls)).toHaveLength(2)

    await user.click(screen.getByRole('tab', { name: '服务' }))
    expect(await screen.findByLabelText('PHP 版本')).toBeInTheDocument()
    expect(extensionCalls(fake.calls)).toHaveLength(2)
  })

  it('390：页签行可横向滚动，内容无固定最小宽且输入为触控高度', async () => {
    const fake = setup({ 'GET /runtimes/php/extensions': () => PHP_EXTENSIONS })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const dialog = await openExtensions(user)
    await screen.findByText('Core')

    expect(dialog.className).toContain('w-[calc(100vw-2rem)]')
    expect(dialog.className).toContain('max-h-[90vh]')
    expect(dialog.className).not.toContain('min-w-[')
    // 外层还有「详情 / 配置 / 安装」页签；这里断言管理内容自己的页签行。
    const tablists = screen.getAllByRole('tablist')
    const tablist = tablists[tablists.length - 1]
    expect(tablist.className).toContain('w-max')
    expect(tablist.className).toContain('min-w-full')
    const tabScroller = tablist.parentElement as HTMLElement
    expect(tabScroller.className).toContain('overflow-x-auto')
    expect(tabScroller.className).toContain('min-w-0')
    expect(tabScroller.parentElement?.className).toContain('min-w-0')
    expect(screen.getByLabelText('搜索模块').className).toContain('max-[959px]:h-11')

    const list = screen.getByRole('list', { name: 'PHP 扩展模块列表' })
    expect(list.className).toContain('grid-cols-1')
    expect(list.className).toContain('min-[480px]:grid-cols-2')
    expect(list.className).not.toContain('min-w-[')
    for (const element of Array.from(dialog.querySelectorAll<HTMLElement>('[class]'))) {
      expect(element.getAttribute('class') ?? '').not.toContain('min-w-[')
    }
  })

  it('安装：确认后先 dry-run 再真实执行 php_extension，成功后刷新模块与目录', async () => {
    const fake = setup({ 'GET /runtimes/php/extensions': () => PHP_EXTENSIONS })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    await openExtensions(user)
    await screen.findByText('可管理扩展')

    const moduleGets = extensionCalls(fake.calls).length
    const catalogGets = catalogCalls(fake.calls).length
    await user.click(within(extensionItem('bcmath')).getByRole('button', { name: '安装' }))
    const confirm = await screen.findByRole('dialog', { name: '安装 BCMath' })
    expect(within(confirm).getByText(/php8\.2-bcmath/)).toBeInTheDocument()
    expect(within(confirm).getByText(/不会添加仓库/)).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '确认安装' }))

    await waitFor(() => expect(bodiesFor(fake.calls, 'php_extension')).toHaveLength(2))
    const posts = bodiesFor(fake.calls, 'php_extension')
    expect(posts.map((post) => post.dry_run)).toEqual([true, false])
    for (const post of posts) {
      expect(post.params).toEqual({ op: 'install', version: '8.2', extension: 'bcmath' })
    }
    expect(env.toast.success).toHaveBeenCalledWith('BCMath 已安装')
    // 成功后再取一次模块与目录；不做乐观更新。
    await waitFor(() => expect(extensionCalls(fake.calls).length).toBeGreaterThan(moduleGets))
    await waitFor(() => expect(catalogCalls(fake.calls).length).toBeGreaterThan(catalogGets))
  })

  it('启用/停用按目录状态显示，两步请求都带 op、version 与 extension', async () => {
    const fake = setup({ 'GET /runtimes/php/extensions': () => PHP_EXTENSIONS })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    await openExtensions(user)

    await user.click(within(extensionItem('intl')).getByRole('button', { name: '启用' }))
    const enableConfirm = await screen.findByRole('dialog', { name: '启用 Intl' })
    await user.click(within(enableConfirm).getByRole('button', { name: '确认启用' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'php_extension')).toHaveLength(2))
    for (const post of bodiesFor(fake.calls, 'php_extension')) {
      expect(post.params).toEqual({ op: 'enable', version: '8.2', extension: 'intl' })
    }
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('Intl 已启用'))

    await user.click(within(extensionItem('gd')).getByRole('button', { name: '停用' }))
    const disableConfirm = await screen.findByRole('dialog', { name: '停用 GD' })
    await user.click(within(disableConfirm).getByRole('button', { name: '确认停用' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'php_extension')).toHaveLength(4))
    expect(bodiesFor(fake.calls, 'php_extension').map((post) => [post.params?.op, post.dry_run])).toEqual([
      ['enable', true],
      ['enable', false],
      ['disable', true],
      ['disable', false],
    ])
    expect(env.toast.success).toHaveBeenCalledWith('GD 已停用')
  })

  it('卸载必须逐字输入扩展 id，dry 与真实执行都带 confirm', async () => {
    const fake = setup({ 'GET /runtimes/php/extensions': () => PHP_EXTENSIONS })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    await openExtensions(user)

    await user.click(within(extensionItem('gd')).getByRole('button', { name: '卸载' }))
    const confirm = await screen.findByRole('dialog', { name: '卸载 GD' })
    const submit = within(confirm).getByRole('button', { name: '确认卸载' })
    expect(submit).toBeDisabled()
    expect(within(confirm).getByText(/不会 purge/)).toBeInTheDocument()
    expect(within(confirm).getByText(/配置保留/)).toBeInTheDocument()

    await user.type(within(confirm).getByLabelText('输入确认'), 'gd')
    expect(submit).toBeEnabled()
    await user.click(submit)
    await waitFor(() => expect(bodiesFor(fake.calls, 'php_extension')).toHaveLength(2))
    for (const post of bodiesFor(fake.calls, 'php_extension')) {
      expect(post.params).toEqual({ op: 'remove', version: '8.2', extension: 'gd', confirm: 'gd' })
    }
    expect(env.toast.success).toHaveBeenCalledWith('GD 已卸载，配置保留')
  })

  it('RHEL/未知发行版显示只读警告并禁用所有写按钮', async () => {
    const fake = setup({
      'GET /runtimes/php/extensions': () => PHP_EXTENSIONS,
      'GET /runtimes/php/extension-catalog': () => PHP_EXTENSION_CATALOG_READONLY,
    })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    await openExtensions(user)

    expect(await screen.findByText('当前发行版只读')).toBeInTheDocument()
    expect(screen.getByText(/RHEL 系的 PHP 扩展随包启用/)).toBeInTheDocument()
    expect(within(extensionItem('bcmath')).getByText('BCMath')).toBeInTheDocument()
    const list = screen.getByRole('list', { name: '可管理扩展列表' })
    const buttons = within(list).getAllByRole('button')
    expect(buttons.length).toBeGreaterThan(0)
    for (const button of buttons) expect(button).toBeDisabled()
    fireEvent.click(buttons[0])
    expect(bodiesFor(fake.calls, 'php_extension')).toHaveLength(0)
  })

  it('失败就地显示报告摘要、不提示成功，也不乐观改状态', async () => {
    const fake = setup({
      'GET /runtimes/php/extensions': () => PHP_EXTENSIONS,
      'POST /playbooks/php_extension/run': ({ body }) => {
        const dry = (body as { dry_run?: boolean }).dry_run
        return {
          run: dry
            ? run('dry_run', 'php_extension', [
                step({
                  id: 'extension',
                  name: '安装 PHP 扩展',
                  action: 'php_extension',
                  text: '将安装 php8.2-bcmath',
                }),
              ])
            : run('failed', 'php_extension', [
                step({
                  id: 'extension',
                  name: '安装 PHP 扩展',
                  action: 'php_extension',
                  status: 'failed',
                  error: 'E: Unable to locate package php8.2-bcmath',
                }),
              ]),
        }
      },
    })
    fake.renderPage('/apps')
    const user = userEvent.setup()
    await openExtensions(user)

    await user.click(within(extensionItem('bcmath')).getByRole('button', { name: '安装' }))
    const confirm = await screen.findByRole('dialog', { name: '安装 BCMath' })
    await user.click(within(confirm).getByRole('button', { name: '确认安装' }))

    expect(await screen.findByText(/Unable to locate package php8\.2-bcmath/)).toBeInTheDocument()
    expect(screen.getByText('扩展操作失败')).toBeInTheDocument()
    expect(env.toast.success).not.toHaveBeenCalled()
    expect(bodiesFor(fake.calls, 'php_extension')).toHaveLength(2)
    // 重新拉取目录后仍是后端状态：BCMath 还是未安装，不做乐观更新。
    expect(within(extensionItem('bcmath')).getByText('未安装')).toBeInTheDocument()
    expect(within(extensionItem('bcmath')).queryByText('已安装')).not.toBeInTheDocument()
  })
})

describe('Nginx 管理', () => {
  it('打开管理对话框，配置文件可编辑并保存校验', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'Nginx')
    await user.click(within(systemDialog).getByRole('button', { name: '管理 Nginx' }))
    expect(await screen.findByRole('tab', { name: '配置文件' })).toBeInTheDocument()
    await user.click(screen.getByRole('tab', { name: '配置文件' }))
    const editor = await screen.findByLabelText('Nginx 配置文件内容')
    fireEvent.change(editor, { target: { value: NGINX_MAIN + ' # edited' } })
    await user.click(screen.getByRole('button', { name: '保存并校验' }))
    await waitFor(() =>
      expect(fake.calls.some((call) => call.method === 'PUT' && call.path === '/nginx/config')).toBe(true),
    )
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('Nginx 配置已保存并通过校验'))
  })

  it('卸载 Nginx 需要输入 nginx，并走 runtime_remove 两步', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'Nginx')
    await user.click(within(systemDialog).getByRole('button', { name: '管理 Nginx' }))
    await screen.findByRole('tab', { name: '配置文件' })
    await user.click(screen.getByRole('button', { name: '卸载 Nginx' }))
    const confirm = await screen.findByRole('dialog', { name: '卸载 Nginx' })
    await user.type(within(confirm).getByLabelText('输入确认'), 'nginx')
    await user.click(within(confirm).getByRole('button', { name: '确认卸载' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'runtime_remove')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'runtime_remove')[0].dry_run).toBe(true)
    expect(bodiesFor(fake.calls, 'runtime_remove')[1].dry_run).toBe(false)
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('Nginx 已卸载，配置与站点文件保留'))
  })


  it('版本页签可从发行版仓库切换版本', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'Nginx')
    await user.click(within(systemDialog).getByRole('button', { name: '管理 Nginx' }))
    await screen.findByRole('tab', { name: '版本切换' })
    await user.click(screen.getByRole('tab', { name: '版本切换' }))
    expect(await screen.findByText('1.26.3-3+deb13u7')).toBeInTheDocument()
    const switches = screen.getAllByRole('button', { name: '切换' })
    await user.click(switches[1])
    const confirm = await screen.findByRole('dialog', { name: '切换 Nginx 版本' })
    await user.click(within(confirm).getByRole('button', { name: '确认切换' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'nginx_version_switch')).toHaveLength(2))
    const posts = bodiesFor(fake.calls, 'nginx_version_switch')
    expect(posts[0].dry_run).toBe(true)
    expect(posts[1].dry_run).toBe(false)
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('Nginx 已切换到 1.26.3-3+deb13u7'))
  })

  it('PHP 卸载要求选择版本并带 version 参数', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'PHP 运行环境')
    await user.click(within(systemDialog).getByRole('button', { name: '卸载 PHP 运行环境' }))
    const confirm = await screen.findByRole('dialog', { name: '卸载 PHP 运行环境' })
    expect(within(confirm).getByLabelText('要卸载的版本')).toHaveValue('8.2')
    await user.type(within(confirm).getByLabelText('输入确认'), 'php')
    await user.click(within(confirm).getByRole('button', { name: '确认卸载' }))
    await waitFor(() => expect(bodiesFor(fake.calls, 'runtime_remove')).toHaveLength(2))
    expect(bodiesFor(fake.calls, 'runtime_remove')[0]).toMatchObject({
      dry_run: true,
      params: { runtime: 'php', confirm: 'php', version: '8.2' },
    })
  })


  it('PHP 管理页按版本打开 FPM 服务与 php.ini', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'PHP 运行环境')
    await user.click(within(systemDialog).getByRole('button', { name: '管理 PHP' }))
    expect(await screen.findByRole('tab', { name: '配置文件' })).toBeInTheDocument()
    await user.click(screen.getByRole('tab', { name: '配置文件' }))
    expect((await screen.findByLabelText('系统应用配置文件内容') as HTMLTextAreaElement).value).toContain('memory_limit')
  })

  it('Node 管理页只显示版本与目录状态', async () => {
    const fake = setup()
    fake.renderPage('/apps')
    const user = userEvent.setup()
    const systemDialog = await openSystemApp(user, 'Node（托管版本）')
    await user.click(within(systemDialog).getByRole('button', { name: '管理 Node' }))
    expect(await screen.findByRole('tab', { name: '版本' })).toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: '服务' })).not.toBeInTheDocument()
  })

})
