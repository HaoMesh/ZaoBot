/* 数据库页的数据层（F-17）：类型、校验、选择器模型、备份命名与查询钩子。
 *
 * 契约以 `crates/server/src/routes_dbadmin.rs`（M17-04）与
 * `crates/dbadmin/src/types.rs` 为准：
 *
 *   GET /api/db/instances        → { items: [{engine,label,present,running,version,...}] }
 *   GET /api/db/connections      → { items: [{id,engine,name,socket,host,port,username,has_password,created_at}] }
 *   POST/PUT /api/db/connections → { ok, item }（口令空 = 沿用）
 *   POST /api/db/connections/{id}/probe → { ok, version } | 503 {kind:auth|unavailable}
 *   GET /api/db/{connection}/databases?sizes=1&engine= → { items: [{name,bytes?}] }
 *   GET /api/db/{connection}/users?engine=  → { items: [{name,host?,superuser}] }
 *   GET /api/db/{connection}/backups?engine=&database= → { items: [{file,bytes,created_at}] }
 *
 * 纪律：
 * - 口令只进请求体；类型里没有「拿回口令」的字段（只有 has_password）。
 * - 标识符规则与后端的 newtype 一致：MySQL 库/用户 `[A-Za-z0-9_]`，
 *   PG 库/用户 `[a-z0-9_]`；用户口令 `[A-Za-z0-9!@#%^&*()_+=-]{8,64}`。
 * - 备份文件名只能是 basename；目录由后端按 `data_dir` 解析，前端不拼路径。
 * - 删除备份是唯一的直连写接口（M17-04b）：只删备份目录里的普通文件。
 * - 其余写操作走 services.runs（剧本）。 */

import { useQuery } from '@tanstack/react-query'
import { ApiError, type Api } from './api'
import { useServices } from './services'
import { formatDateTime } from './automation'

/* ---------------- 引擎 ---------------- */

export type DbEngine = 'mysql' | 'postgres'

export const DB_ENGINES: Array<{ id: DbEngine; label: string }> = [
  { id: 'mysql', label: 'MySQL' },
  { id: 'postgres', label: 'PostgreSQL' },
]

export const ENGINE_DEFAULT_PORT: Record<DbEngine, number> = {
  mysql: 3306,
  postgres: 5432,
}

/* ---------------- 引擎标签（页面顶部） ----------------
 * 宝塔式布局把引擎放在最外层。后端目前只管理 MySQL（含 MariaDB）与 PostgreSQL；
 * 其余引擎保留标签入口，但只显示「当前版本暂不支持」空态，不发任何请求。 */
export type DbEngineTab = DbEngine | 'sqlserver' | 'mongodb' | 'redis' | 'sqlite'

export const DB_ENGINE_TABS: ReadonlyArray<{ id: DbEngineTab; label: string }> = [
  { id: 'mysql', label: 'MySQL' },
  { id: 'sqlserver', label: 'SQLServer' },
  { id: 'mongodb', label: 'MongoDB' },
  { id: 'redis', label: 'Redis' },
  { id: 'postgres', label: 'PgSQL' },
  { id: 'sqlite', label: 'SQLite' },
]

export function isSupportedEngineTab(id: DbEngineTab): id is DbEngine {
  return id === 'mysql' || id === 'postgres'
}

/** 引擎标签的展示名：PostgreSQL 在标签里写作 PgSQL，与宝塔一致。 */
export function engineTabLabel(id: DbEngineTab): string {
  const tab = DB_ENGINE_TABS.find((item) => item.id === id)
  return tab ? tab.label : String(id)
}

export function normalizeEngine(raw: unknown): DbEngine | null {
  const text = raw == null ? '' : String(raw).trim().toLowerCase()
  if (text === 'mysql' || text === 'mariadb') return 'mysql'
  if (text === 'postgres' || text === 'postgresql' || text === 'pgsql') return 'postgres'
  return null
}

export function engineLabel(raw: unknown): string {
  const engine = normalizeEngine(raw)
  if (engine === 'mysql') return 'MySQL'
  if (engine === 'postgres') return 'PostgreSQL'
  return raw == null || raw === '' ? '—' : String(raw)
}

/* ---------------- 接口形状 ---------------- */

export interface DbInstance {
  engine?: string
  label?: string
  present?: boolean
  running?: boolean | null
  version?: string | null
  config_root?: string | null
  summary?: string
  items?: unknown[]
}

export interface DbInstancesResponse {
  items?: DbInstance[]
}

export interface DbConnection {
  id: string
  engine?: string
  name?: string
  socket?: string | null
  host?: string
  port?: number
  username?: string
  has_password?: boolean
  created_at?: number
  /** v17 起：manual | docker。Docker 受管连接只读，来自 App Store 实例。 */
  origin?: string
  app_instance?: string | null
}

export interface DbConnectionsResponse {
  items?: DbConnection[]
}

/* ---------------- 统一来源（ADR-041 §2.1） ----------------
 *
 * `GET /api/db/sources` 把本机、Docker 受管、远程手工三类合并成一个视图。
 * 地址仍落回 `connection=<connection_id>&engine=`，所以来源只是选择器的一层，
 * 不改变数据库 / 用户 / 备份接口。 */

export type DbSourceOrigin = 'local' | 'docker' | 'remote'
export type DbSourceStatus = 'running' | 'stopped' | 'missing' | 'unknown' | 'absent'

export interface DbSource {
  /** 规范来源 id：`local:<engine>` / `app:<instance>` / `conn:<connection_id>`。 */
  id: string
  engine?: string
  origin?: DbSourceOrigin | string
  name?: string
  label?: string
  address?: string
  status?: DbSourceStatus | string
  version?: string | null
  managed?: boolean
  instance?: string | null
  /** 现有接口使用的连接 id：local / 受管连接 id / 手工连接 id。 */
  connection_id: string
  note?: string | null
  username?: string
  has_password?: boolean
  socket?: string | null
  app_key?: string | null
  app_version?: string | null
}

export interface DbSourcesResponse {
  items?: DbSource[]
  /** 来源缺失等需要提示的说明（例如 Docker 实例登记已不存在）。 */
  hints?: string[]
}

/* ---------------- 应用绑定（ADR-041 §2.3 / C41-02） ---------------- */

export type DbBindingTargetKind = 'site' | 'app' | 'manual'

export interface DbBinding {
  id: string
  source_id: string
  engine?: string
  database: string
  username: string
  target_kind: DbBindingTargetKind | string
  target_id: string
  note?: string | null
  created_at?: number
  updated_at?: number
}

export interface DbBindingsResponse {
  items?: DbBinding[]
}

export interface DbBindingCreateBody {
  source_id: string
  database: string
  username: string
  target_kind: DbBindingTargetKind
  target_id: string
  note?: string | null
}

export interface DbBindingPatchBody {
  target_kind?: DbBindingTargetKind
  target_id?: string
  note?: string | null
}

export interface DbDatabase {
  name: string
  bytes?: number | null
}

export interface DbDatabasesResponse {
  items?: DbDatabase[]
  engine?: string
}

export interface DbUser {
  name: string
  host?: string | null
  superuser?: boolean
}

export interface DbUsersResponse {
  items?: DbUser[]
  engine?: string
}

export interface DbBackup {
  file: string
  bytes?: number
  created_at?: number
}

export interface DbBackupsResponse {
  items?: DbBackup[]
  engine?: string
}

/* ---------------- 运行态诊断（只读） ---------------- */

export interface DbDiagnosticsCounters {
  questions?: number | null
  aborted_connects?: number | null
  buffer_pool_read_requests?: number | null
  buffer_pool_reads?: number | null
  xact_commit?: number | null
  xact_rollback?: number | null
  blks_hit?: number | null
  blks_read?: number | null
}

/** `GET /db/{connection}/diagnostics`。可选字段为 null 表示服务端没给读数。 */
export interface DbDiagnostics {
  engine?: string
  version?: string
  uptime_secs?: number | null
  connections?: number | null
  max_connections?: number | null
  active_sessions?: number | null
  slow_queries?: number | null
  deadlocks?: number | null
  qps?: number | null
  commits?: number | null
  rollbacks?: number | null
  cache_hit_ratio?: number | null
  counters?: DbDiagnosticsCounters
}

export interface DbProcess {
  id: string
  user?: string
  host?: string | null
  database?: string | null
  command?: string | null
  time_secs?: number | null
  state?: string | null
  query?: string | null
}

export interface DbProcessesResponse {
  items?: DbProcess[]
  engine?: string
  limit?: number
}

/** 进程清单一次请求的条数；后端上限是 200。 */
export const DB_PROCESS_LIMIT = 200

/* ---------------- 选择器 ---------------- */

export interface LocalInstance {
  engine: DbEngine
  label: string
  version: string | null
  running: boolean
}

/** 只把「探测到且正在运行」的本机实例列进选择器；同一引擎只留一个。
 * 只装了客户端（present=true / running=null）或服务未启动（running=false）
 * 都不算可用：选进本机后所有查询都会 503。 */
export function localInstances(items: DbInstance[] | null | undefined): LocalInstance[] {
  const seen = new Set<DbEngine>()
  const out: LocalInstance[] = []
  for (const item of Array.isArray(items) ? items : []) {
    const engine = normalizeEngine(item && item.engine)
    if (!engine || seen.has(engine) || item.present === false || item.running !== true) continue
    seen.add(engine)
    out.push({
      engine,
      label: item.label || engineLabel(engine),
      version: item.version == null ? null : String(item.version),
      running: true,
    })
  }
  return out
}

export interface ConnectionChoice {
  /** 选择器 option 的 value；同一 local 的两种引擎必须可区分。 */
  key: string
  connection: string
  engine: DbEngine
  label: string
  isLocal: boolean
}

export function connectionChoices(
  local: LocalInstance[] | null | undefined,
  connections: DbConnection[] | null | undefined,
): ConnectionChoice[] {
  const out: ConnectionChoice[] = []
  const locals = Array.isArray(local) ? local : []
  for (const item of locals) {
    out.push({
      key: 'local|' + item.engine,
      connection: 'local',
      engine: item.engine,
      label: '本机 ' + engineLabel(item.engine),
      isLocal: true,
    })
  }
  for (const connection of Array.isArray(connections) ? connections : []) {
    if (!connection || !connection.id) continue
    const engine = normalizeEngine(connection.engine)
    if (!engine) continue
    out.push({
      key: connection.id + '|' + engine,
      connection: connection.id,
      engine,
      label: connection.name || connection.id,
      isLocal: false,
    })
  }
  return out
}

export interface DbSelection {
  connection: string
  engine: DbEngine
  label: string
  isLocal: boolean
}

/** 选择某个引擎的连接：本机优先，其次第一条远程连接；没有就返回 null。 */
export function choiceForEngine(
  choices: ConnectionChoice[] | null | undefined,
  engine: DbEngine,
): ConnectionChoice | null {
  const list = Array.isArray(choices) ? choices : []
  return (
    list.find((choice) => choice.isLocal && choice.engine === engine) ||
    list.find((choice) => choice.engine === engine) ||
    null
  )
}

function toSelection(choice: ConnectionChoice): DbSelection {
  return {
    connection: choice.connection,
    engine: choice.engine,
    label: choice.label,
    isLocal: choice.isLocal,
  }
}

export function normalizeConnectionParam(raw: unknown): string {
  const text = raw == null ? '' : String(raw).trim()
  return text || 'local'
}

/**
 * URL 的 connection/engine 落到一个真实可用的选择。找不到就回退到第一项，
 * 并把 fellBack 告诉页面（页面据此用 replace 修正地址，避免死链）。
 */
export function resolveSelection(
  choices: ConnectionChoice[] | null | undefined,
  connectionParam: unknown,
  engineParam: unknown,
): { selection: DbSelection | null; fellBack: boolean } {
  const list = Array.isArray(choices) ? choices : []
  if (!list.length) return { selection: null, fellBack: false }
  const connection = normalizeConnectionParam(connectionParam)
  const rawEngine = engineParam == null ? '' : String(engineParam).trim()
  const engine = normalizeEngine(engineParam)

  if (connection === 'local') {
    const match = list.find(
      (choice) => choice.isLocal && (!engine || choice.engine === engine),
    )
    if (match) {
      return {
        selection: toSelection(match),
        fellBack: Boolean(rawEngine && (!engine || match.engine !== engine)),
      }
    }
    const local = list.find((choice) => choice.isLocal)
    if (local) return { selection: toSelection(local), fellBack: true }
  } else {
    const match = list.find((choice) => !choice.isLocal && choice.connection === connection)
    if (match) return { selection: toSelection(match), fellBack: false }
  }

  return { selection: toSelection(list[0]), fellBack: true }
}

/** 选择器 option 的 key（受控 select 的 value）。 */
export function selectionKey(selection: DbSelection | null): string {
  if (!selection) return ''
  return (selection.isLocal ? 'local' : selection.connection) + '|' + selection.engine
}

/* ---------------- 来源展示 / 分组 ---------------- */

export const SOURCE_ORIGIN_ORDER: ReadonlyArray<DbSourceOrigin> = ['local', 'docker', 'remote']

export const SOURCE_ORIGIN_LABELS: Record<DbSourceOrigin, string> = {
  local: '本机',
  docker: 'Docker 应用',
  remote: '远程连接',
}

export const SOURCE_STATUS_LABELS: Record<DbSourceStatus, string> = {
  running: '运行中',
  stopped: '已停止',
  missing: '实例缺失',
  unknown: '未探测',
  absent: '不存在',
}

export function normalizeSourceOrigin(raw: unknown): DbSourceOrigin | null {
  const text = raw == null ? '' : String(raw).trim().toLowerCase()
  return text === 'local' || text === 'docker' || text === 'remote' ? text : null
}

export function normalizeSourceStatus(raw: unknown): DbSourceStatus {
  const text = raw == null ? '' : String(raw).trim().toLowerCase()
  return text === 'running' || text === 'stopped' || text === 'missing' || text === 'absent'
    ? text
    : 'unknown'
}

export function sourceOriginLabel(origin: unknown): string {
  const parsed = normalizeSourceOrigin(origin)
  return parsed ? SOURCE_ORIGIN_LABELS[parsed] : '未知来源'
}

export function sourceStatusLabel(status: unknown): string {
  return SOURCE_STATUS_LABELS[normalizeSourceStatus(status)]
}

/** 状态灯的语义色；unknown 不伪装成运行中。 */
export function sourceStatusTone(status: unknown): 'ok' | 'off' | 'warn' | 'danger' {
  const parsed = normalizeSourceStatus(status)
  if (parsed === 'running') return 'ok'
  if (parsed === 'missing' || parsed === 'absent') return 'danger'
  if (parsed === 'stopped') return 'off'
  return 'warn'
}

export interface SourceDisplay {
  name: string
  engine: string
  origin: DbSourceOrigin
  originLabel: string
  status: DbSourceStatus
  statusLabel: string
  address: string
  version: string | null
}

export function sourceDisplay(source: DbSource | null | undefined): SourceDisplay | null {
  if (!source) return null
  const engine = normalizeEngine(source.engine)
  return {
    name: source.name || source.label || source.id || source.connection_id,
    engine: engine ? engineLabel(engine) : source.engine == null ? '—' : String(source.engine),
    origin: normalizeSourceOrigin(source.origin) || 'remote',
    originLabel: sourceOriginLabel(source.origin),
    status: normalizeSourceStatus(source.status),
    statusLabel: sourceStatusLabel(source.status),
    address: source.address && source.address.trim() ? source.address : '—',
    version: source.version == null || source.version === '' ? null : String(source.version),
  }
}

/** 稳定的来源排序：本机 → Docker → 远程；组内按引擎、名称、id。 */
export function sortSources(sources: DbSource[] | null | undefined): DbSource[] {
  const rankOrigin = (origin: unknown) => {
    const parsed = normalizeSourceOrigin(origin)
    return parsed ? SOURCE_ORIGIN_ORDER.indexOf(parsed) : SOURCE_ORIGIN_ORDER.length
  }
  const rankEngine = (engine: unknown) => {
    const parsed = normalizeEngine(engine)
    return parsed === 'mysql' ? 0 : parsed === 'postgres' ? 1 : 2
  }
  return (Array.isArray(sources) ? sources : [])
    .filter((source) => source && source.connection_id)
    .slice()
    .sort((a, b) => {
      const byOrigin = rankOrigin(a.origin) - rankOrigin(b.origin)
      if (byOrigin !== 0) return byOrigin
      const byEngine = rankEngine(a.engine) - rankEngine(b.engine)
      if (byEngine !== 0) return byEngine
      const byName = String(a.name || a.label || '').localeCompare(
        String(b.name || b.label || ''),
        'zh-Hans-CN',
      )
      if (byName !== 0) return byName
      return String(a.id || a.connection_id).localeCompare(String(b.id || b.connection_id))
    })
}

export interface SourceGroup {
  origin: DbSourceOrigin
  label: string
  items: DbSource[]
}

export function sourceGroups(sources: DbSource[] | null | undefined): SourceGroup[] {
  const sorted = sortSources(sources)
  return SOURCE_ORIGIN_ORDER.map((origin) => ({
    origin,
    label: SOURCE_ORIGIN_LABELS[origin],
    items: sorted.filter((source) => (normalizeSourceOrigin(source.origin) || 'remote') === origin),
  })).filter((group) => group.items.length > 0)
}

export interface SourceChoice extends ConnectionChoice {
  sourceId: string
  origin: DbSourceOrigin
  status: DbSourceStatus
  managed: boolean
  instance: string | null
  address: string
  version: string | null
  source: DbSource
}

/**
 * 来源 → 选择器项。本机只接受运行中的实例：没有运行的 local 选进去后所有查询都会
 * 503，和旧选择器口径一致。Docker 的 stopped/missing 仍列出，但标签写明状态，
 * 页面另给可读提示；不伪造 running。
 */
export function sourceChoices(
  sources: DbSource[] | null | undefined,
  { includeStoppedLocal = false }: { includeStoppedLocal?: boolean } = {},
): SourceChoice[] {
  const out: SourceChoice[] = []
  for (const source of sortSources(sources)) {
    const engine = normalizeEngine(source.engine)
    if (!engine) continue
    const origin = normalizeSourceOrigin(source.origin) || 'remote'
    const status = normalizeSourceStatus(source.status)
    if (origin === 'local' && status !== 'running' && !includeStoppedLocal) continue
    const display = sourceDisplay(source)
    const base = origin === 'local' ? '本机 ' + engineLabel(engine) : source.name || source.id
    let label = base
    if (origin === 'docker') {
      label += '（Docker 应用' + (status === 'running' ? '' : ' · ' + sourceStatusLabel(status)) + '）'
    } else if (origin === 'remote' && status !== 'unknown') {
      label += '（' + sourceStatusLabel(status) + '）'
    }
    out.push({
      key: source.connection_id + '|' + engine,
      connection: source.connection_id,
      engine,
      label,
      isLocal: origin === 'local',
      sourceId: source.id || (origin === 'local' ? 'local:' + engine : origin === 'docker' ? 'app:' + (source.instance || source.connection_id) : 'conn:' + source.connection_id),
      origin,
      status,
      managed: Boolean(source.managed) || origin === 'docker',
      instance: source.instance || null,
      address: display ? display.address : '—',
      version: display ? display.version : null,
      source,
    })
  }
  return out
}

/** 当前 selection 对应的来源项（用于 Docker 徽标、绑定 source_id）。 */
export function sourceForSelection(
  choices: SourceChoice[] | null | undefined,
  selection: DbSelection | null | undefined,
): SourceChoice | null {
  if (!selection) return null
  const list = Array.isArray(choices) ? choices : []
  return (
    list.find(
      (choice) => choice.connection === selection.connection && choice.engine === selection.engine,
    ) || null
  )
}

/** 绑定用的规范 source_id；缺少来源数据时按本机/远程兜底，不编造 Docker 实例。 */
export function sourceIdForSelection(
  selection: DbSelection | null | undefined,
  choice: SourceChoice | null | undefined,
): string | null {
  if (choice) return choice.sourceId
  if (!selection) return null
  return selection.isLocal ? 'local:' + selection.engine : 'conn:' + selection.connection
}

/* ---------------- 受管连接 ---------------- */

/** Docker 受管连接：来自 App Store 实例，连接管理里只读。 */
export function isManagedConnection(connection: DbConnection | null | undefined): boolean {
  return Boolean(
    connection &&
      (String(connection.origin || '').toLowerCase() === 'docker' || Boolean(connection.app_instance)),
  )
}

/* ---------------- 绑定展示 / 环境变量 ---------------- */

/** 绑定里从不保存口令；复制模板时用这个占位符，永远不读取明文。 */
export const BINDING_PASSWORD_PLACEHOLDER = '__PASSWORD__'

export function bindingTargetLabel(kind: unknown): string {
  const text = kind == null ? '' : String(kind)
  if (text === 'site') return '站点'
  if (text === 'app') return '应用'
  if (text === 'manual') return '手动'
  return text || '目标'
}

export function bindingTargetText(binding: DbBinding | null | undefined): string {
  if (!binding) return '—'
  return bindingTargetLabel(binding.target_kind) + ' · ' + (binding.target_id || '—')
}

function addressParts(
  address: unknown,
  engine: DbEngine,
): { host: string; port: number } {
  const text = address == null ? '' : String(address).trim()
  if (!text || text === '—') {
    return { host: '127.0.0.1', port: ENGINE_DEFAULT_PORT[engine] }
  }
  // socket 路径直接作为 host（MySQL/PostgreSQL 客户端都接受）。
  if (text.startsWith('/')) return { host: text, port: ENGINE_DEFAULT_PORT[engine] }
  const bracket = text.match(/^\[([^\]]+)\](?::(\d+))?$/)
  if (bracket) {
    return {
      host: bracket[1],
      port: bracket[2] ? Number(bracket[2]) : ENGINE_DEFAULT_PORT[engine],
    }
  }
  const hostPort = text.match(/^(.+):(\d+)$/)
  if (hostPort) return { host: hostPort[1], port: Number(hostPort[2]) }
  return { host: text, port: ENGINE_DEFAULT_PORT[engine] }
}

/**
 * 绑定的连接信息模板。只接收绑定元数据与来源展示信息，函数签名里没有口令；
 * `DB_PASSWORD` 固定为占位符，口令必须在创建/改密用户时保存。
 */
export function bindingEnvTemplate(
  binding: Pick<DbBinding, 'database' | 'username' | 'engine'>,
  source: Pick<DbSource, 'engine' | 'address' | 'name' | 'id'> | null | undefined,
): string {
  const engine = normalizeEngine(source?.engine) || normalizeEngine(binding.engine) || 'mysql'
  const { host, port } = addressParts(source?.address, engine)
  const sourceName = source?.name || source?.id || ''
  return [
    '# database binding' + (sourceName ? ' · ' + sourceName : ''),
    'DB_HOST=' + host,
    'DB_PORT=' + String(port),
    'DB_NAME=' + binding.database,
    'DB_USER=' + binding.username,
    'DB_PASSWORD=' + BINDING_PASSWORD_PLACEHOLDER,
  ].join('\n')
}

/**
 * 删除用户/库命中后端绑定守卫（409 conflict）时，返回给界面的可读文案。
 * 后端原文已经说明有几个绑定；这里补齐「去哪解除」的引导。
 */
export function bindingConflictText(error: unknown): string | null {
  if (!(error instanceof ApiError)) return null
  const body =
    error.body && typeof error.body === 'object'
      ? (error.body as { error?: unknown; kind?: unknown })
      : null
  const conflict = error.status === 409 || (body && body.kind === 'conflict')
  if (!conflict) return null
  const message =
    body && typeof body.error === 'string' && body.error.trim()
      ? body.error.trim()
      : error.message || '操作被数据库绑定拦截'
  return message + '；可到「应用绑定」页签解除绑定或改密后再试。'
}

/* ---------------- 页签 ---------------- */

export const DB_TABS = [
  { id: 'databases', label: '数据库' },
  { id: 'users', label: '用户' },
  { id: 'backups', label: '备份' },
  { id: 'diagnostics', label: '诊断' },
  { id: 'bindings', label: '应用绑定' },
] as const

export type DbTab = (typeof DB_TABS)[number]['id']

export function normalizeDbTab(raw: unknown): DbTab {
  const text = raw == null ? '' : String(raw)
  return DB_TABS.some((tab) => tab.id === text) ? (text as DbTab) : 'databases'
}

/**
 * 页面地址。connection 缺省 local；本机 PostgreSQL 需要 engine=postgres
 * （接口对 local 的引擎靠这个参数判定）；tab 缺省 databases。
 */
export function dbPageQuery(
  selection: DbSelection | null,
  tab: DbTab,
  options: { keepConnection?: boolean } = {},
): Record<string, string> {
  const out: Record<string, string> = {}
  if (selection) {
    if (options.keepConnection || !selection.isLocal) out.connection = selection.connection
    if (selection.isLocal && selection.engine === 'postgres') out.engine = 'postgres'
  }
  if (tab !== 'databases') out.tab = tab
  return out
}

/* ---------------- 标识符 / 口令校验 ---------------- */

const MYSQL_IDENT = /^[A-Za-z0-9_]+$/
const PG_IDENT = /^[a-z0-9_]+$/
const USER_SECRET = /^[A-Za-z0-9!@#%^&*()_+=-]+$/

export function dbNameError(engine: DbEngine, raw: string): string | null {
  const name = raw.trim()
  if (!name) return '库名不能为空'
  if (name.length > 64) return '库名最长 64 个字符'
  if (engine === 'postgres') {
    if (!PG_IDENT.test(name)) return 'PostgreSQL 库名只能用小写字母、数字与下划线（大写会被折成小写）'
    return null
  }
  if (!MYSQL_IDENT.test(name)) return 'MySQL 库名只能包含字母、数字与下划线（不含连字符与 $）'
  return null
}

export function dbUserError(engine: DbEngine, raw: string): string | null {
  const name = raw.trim()
  if (!name) return '用户名不能为空'
  if (name.length > 32) return '用户名最长 32 个字符'
  if (engine === 'postgres') {
    if (!PG_IDENT.test(name)) return 'PostgreSQL 用户名只能用小写字母、数字与下划线'
    return null
  }
  if (!MYSQL_IDENT.test(name)) return 'MySQL 用户名只能包含字母、数字与下划线（不含连字符与 $）'
  return null
}

/** 建用户 / 改密的口令。与面板 `dbadmin::Secret` 同一套字符集与长度。 */
export function dbSecretError(raw: string): string | null {
  const value = raw.trim()
  if (!value) return '口令不能为空'
  if (value.length < 8 || value.length > 64) return '口令长度应为 8 到 64 个字符'
  if (!USER_SECRET.test(value)) return '口令只能包含字母、数字与 !@#%^&*()_+=-'
  return null
}

/* ---------------- 连接表单 ---------------- */

export interface ConnectionDraft {
  engine: DbEngine
  name: string
  socket: string
  host: string
  port: string
  username: string
  pass: string
}

export interface ConnectionErrors {
  engine?: string
  name?: string
  socket?: string
  host?: string
  port?: string
  username?: string
  pass?: string
}

export function emptyConnectionDraft(engine: DbEngine = 'mysql'): ConnectionDraft {
  return {
    engine,
    name: '',
    socket: '',
    host: '127.0.0.1',
    port: String(ENGINE_DEFAULT_PORT[engine]),
    username: engine === 'postgres' ? 'postgres' : 'root',
    pass: '',
  }
}

export function connectionDraftFrom(connection: DbConnection): ConnectionDraft {
  const engine = normalizeEngine(connection.engine) || 'mysql'
  return {
    engine,
    name: connection.name || '',
    socket: connection.socket || '',
    host: connection.host || '',
    port: String(connection.port || ENGINE_DEFAULT_PORT[engine]),
    username: connection.username || '',
    pass: '',
  }
}

const HOST_CHARS = /^[A-Za-z0-9._:[\]-]+$/
const USERNAME_CHARS = /^[A-Za-z0-9_.-]+$/

/**
 * 前端只做「必填 / 字符集 / 端口范围」；后端仍是权威。
 * 编辑时口令留空是合法的（沿用旧口令），新建时也允许空（免密连接）。
 */
export function connectionErrors(draft: ConnectionDraft): ConnectionErrors {
  const errors: ConnectionErrors = {}
  const name = draft.name.trim()
  if (!name) errors.name = '名称不能为空'
  else if (name.length > 64) errors.name = '名称最长 64 个字符'

  const socket = draft.socket.trim()
  if (socket && !socket.startsWith('/')) errors.socket = 'socket 必须是绝对路径'

  const host = draft.host.trim()
  if (!host && !socket) errors.host = 'host 不能为空（或提供 socket）'
  if (host && (host.length > 253 || host.startsWith('-') || !HOST_CHARS.test(host))) {
    errors.host = 'host 只能包含字母、数字与 . _ - : [ ]，且不能以 - 开头'
  }

  const port = Number(draft.port)
  if (!/^\d+$/.test(draft.port.trim()) || !Number.isInteger(port) || port < 1 || port > 65535) {
    errors.port = 'port 必须是 1 到 65535 的整数'
  }

  const username = draft.username.trim()
  if (!username || username.length > 64) errors.username = '用户名不能为空且最长 64 个字符'
  else if (username.startsWith('-') || !USERNAME_CHARS.test(username)) {
    errors.username = '用户名只能包含字母、数字与 _ . -，且不能以 - 开头'
  }

  if (draft.pass.length > 256 || /[\0\n\r]/.test(draft.pass)) {
    errors.pass = '口令最长 256 个字符，且不能包含换行或 NUL'
  }
  return errors
}

export function hasErrors(errors: object): boolean {
  return Object.keys(errors).some((key) => Boolean((errors as Record<string, unknown>)[key]))
}

/**
 * 新建/编辑连接请求体。编辑时 pass 留空表示沿用，不发送该键；
 * 新建时空口令仍然发送空串（后端把它当免密）。
 */
export function connectionBody(
  draft: ConnectionDraft,
  { editing }: { editing: boolean },
): Record<string, unknown> {
  const body: Record<string, unknown> = {
    engine: draft.engine,
    name: draft.name.trim(),
    host: draft.host.trim(),
    port: Number(draft.port),
    username: draft.username.trim(),
  }
  const socket = draft.socket.trim()
  if (socket) body.socket = socket
  if (!editing || draft.pass !== '') body.password = draft.pass
  return body
}

/* ---------------- 授权主机 / 权限模板 ---------------- */

export interface GrantHostOption {
  /** 发给剧本的 host 参数值（M17-04b 起剧本接受 localhost / loopback / ::1 / any）。 */
  value: string
  /** 展示给用户的 SQL 主机名。 */
  label: string
  help: string
  warn?: boolean
}

/**
 * MySQL 的主机枚举。后端 `GrantHost` 的字面量是 localhost / 127.0.0.1 / ::1 / %；
 * 内置剧本的 choice 自 M17-04b 起接受 localhost / loopback / ::1 / any
 * （见 db_user_create.yaml），因此四项都能经剧本传入。
 */
export const MYSQL_GRANT_HOSTS: GrantHostOption[] = [
  { value: 'localhost', label: 'localhost', help: '本机 socket 或回环连接' },
  { value: 'loopback', label: '127.0.0.1', help: 'IPv4 回环' },
  { value: '::1', label: '::1', help: 'IPv6 回环' },
  {
    value: 'any',
    label: '%',
    help: '允许从任何主机连接。确认该用户在防火墙与数据库层面都受控。',
    warn: true,
  },
]

export function grantHosts(engine: DbEngine): GrantHostOption[] {
  return engine === 'mysql' ? MYSQL_GRANT_HOSTS : []
}

/**
 * 把 mysql.user.host 映射成剧本 host 参数。四个值都有对应写法；
 * 其它历史 host（任意网段等）无法映射，返回 null（页面据此禁用行内操作）。
 */
export function grantHostParam(host: string | null | undefined): string | null {
  const text = host == null ? '' : String(host).trim()
  if (!text || text === 'localhost') return 'localhost'
  if (text === '127.0.0.1') return 'loopback'
  if (text === '::1') return '::1'
  if (text === '%') return 'any'
  return null
}

export const PRIVILEGE_TEMPLATES = [
  { id: 'read', label: '只读', privileges: 'select', help: 'SELECT' },
  {
    id: 'readwrite',
    label: '读写',
    privileges: 'select,insert,update,delete',
    help: 'SELECT / INSERT / UPDATE / DELETE',
  },
  { id: 'all', label: '全部', privileges: 'all', help: 'ALL PRIVILEGES' },
] as const

export type PrivilegeTemplateId = (typeof PRIVILEGE_TEMPLATES)[number]['id']

/* ---------------- 备份 ---------------- */

/**
 * v1.0 备份格式（M17-06b）：MySQL 是未压缩 SQL（`.sql`），
 * PostgreSQL 是自定义格式（`.dump`）。
 */
export function backupSuffix(engine: DbEngine): string {
  return engine === 'postgres' ? '.dump' : '.sql'
}

/** 备份格式说明，放在备份对话框里；与 backupSuffix 保持同一口径。 */
export function backupFormatHelp(engine: DbEngine): string {
  return engine === 'postgres'
    ? 'PostgreSQL 使用自定义格式（pg_dump -Fc），文件名以 .dump 结尾。'
    : 'MySQL 备份是未压缩的 SQL 文本（.sql）。'
}

function timestamp(date: Date): string {
  const pad = (value: number) => String(value).padStart(2, '0')
  return (
    String(date.getFullYear()).padStart(4, '0') +
    pad(date.getMonth() + 1) +
    pad(date.getDate()) +
    '-' +
    pad(date.getHours()) +
    pad(date.getMinutes()) +
    pad(date.getSeconds())
  )
}

/** `<库名>-<YYYYMMDD-HHMMSS><后缀>`；新建备份的后缀必须匹配引擎。 */
export function backupFileName(engine: DbEngine, database: string, now: Date = new Date()): string {
  return database + '-' + timestamp(now) + backupSuffix(engine)
}

export function backupFileError(engine: DbEngine, raw: string): string | null {
  const file = raw.trim()
  if (!file) return '文件名不能为空'
  if (file === '.' || file === '..') return '文件名不能是 . 或 ..'
  if (file.length > 255) return '文件名最长 255 个字符'
  if (file.includes('/') || file.includes('\\') || file.includes('\0')) {
    return '文件名不能包含 / 或 \\'
  }
  if (!file.endsWith(backupSuffix(engine))) {
    return '文件名应以 ' + backupSuffix(engine) + ' 结尾，否则不会出现在备份列表'
  }
  return null
}

/**
 * 删除一份备份：`DELETE /api/db/{connection}/backups/{file}?engine=&database=`，
 * body 必须用文件名逐字确认。目录由后端按 `data_dir` 解析——自定义数据目录
 * 时前端也无需知道路径。失败时 ApiError.body 保留后端原文。
 */
export function deleteDbBackup(
  api: Api,
  connection: string,
  engine: DbEngine,
  database: string,
  file: string,
): Promise<{ ok?: boolean }> {
  return api.del<{ ok?: boolean }>(
    `/db/${encodeURIComponent(connection)}/backups/${encodeURIComponent(file)}`,
    { confirm: file },
    { query: { engine, database } },
  )
}

/** `POST /db/{connection}/backups/{file}/verify` 的返回；ok=false 不是 HTTP 错误。 */
export interface DbBackupVerifyResult {
  ok: boolean
  file: string
  bytes?: number
  engine?: string
  /** 后端说明：MySQL「仅校验非空」、PostgreSQL `pg_restore` 失败等。 */
  note?: string
}

/**
 * 只读校验一份数据库备份：MySQL `.sql` 只查非空，
 * PostgreSQL 跑 `pg_restore --list`。不连接数据库、不恢复、不删除文件。
 * `database` 参与文件名前缀校验，必须与备份所属库一致。
 */
export function verifyDbBackup(
  api: Api,
  connection: string,
  engine: DbEngine,
  database: string,
  file: string,
): Promise<DbBackupVerifyResult> {
  return api.post<DbBackupVerifyResult>(
    `/db/${encodeURIComponent(connection)}/backups/${encodeURIComponent(file)}/verify`,
    undefined,
    { query: { engine, database }, timeoutMs: 45_000 },
  )
}

/* ---------------- 展示 ---------------- */

export function formatBytes(bytes: unknown): string {
  const value = Number(bytes)
  if (bytes == null || !Number.isFinite(value) || value < 0) return '—'
  if (value < 1024) return String(Math.round(value)) + ' B'
  const units = ['KB', 'MB', 'GB', 'TB']
  let size = value
  let index = -1
  do {
    size /= 1024
    index += 1
  } while (size >= 1024 && index < units.length - 1)
  return (size >= 100 ? size.toFixed(0) : size.toFixed(1)) + ' ' + units[index]
}

/** 大小列：没拿到大小（未请求或后端没有值）显示 —，不把未知写成 0 B。 */
export function dbSizeText(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(Number(bytes))) return '—'
  return formatBytes(bytes)
}

export function connectionAddress(connection: DbConnection | null | undefined): string {
  if (!connection) return '—'
  if (connection.socket && connection.socket.trim()) return connection.socket
  const host = connection.host && connection.host.trim() ? connection.host : '—'
  const port = connection.port == null ? '' : ':' + connection.port
  return host + port
}

export function connectionPassText(connection: DbConnection | null | undefined): string {
  return connection && connection.has_password ? '已保存' : '—'
}

export function backupTimeText(createdAt: unknown): string {
  const value = Number(createdAt)
  return Number.isFinite(value) && value > 0 ? formatDateTime(value) : '—'
}

/* ---------------- 诊断展示 ---------------- */

/** 计数列：null / 非数字一律「—」，未知不写成 0。 */
export function dbCountText(value: unknown): string {
  if (value == null) return '—'
  const n = Number(value)
  return Number.isFinite(n) ? String(Math.trunc(n)) : '—'
}

/** 比率 0..1 → 百分比；越界夹到 0..100，null 显示「—」。 */
export function dbRatioText(value: unknown): string {
  if (value == null) return '—'
  const n = Number(value)
  if (!Number.isFinite(n)) return '—'
  const ratio = Math.min(1, Math.max(0, n))
  return (ratio * 100).toFixed(1) + '%'
}

/** QPS 保留两位；null / 非数字显示「—」。 */
export function dbQpsText(value: unknown): string {
  if (value == null) return '—'
  const n = Number(value)
  return Number.isFinite(n) ? n.toFixed(2) : '—'
}

/**
 * 秒级运行时长：与进程页同口径（天以上不带秒，长读数不冗长）。
 * 未知显示「—」，不显示 0 秒。
 */
export function dbDurationText(value: unknown): string {
  if (value == null) return '—'
  const n = Number(value)
  if (!Number.isFinite(n)) return '—'
  const total = Math.max(0, Math.floor(n))
  const days = Math.floor(total / 86_400)
  const hours = Math.floor((total % 86_400) / 3_600)
  const minutes = Math.floor((total % 3_600) / 60)
  const seconds = total % 60
  if (days > 0) return hours > 0 ? days + ' 天 ' + hours + ' 小时' : days + ' 天'
  if (hours > 0) return minutes > 0 ? hours + ' 小时 ' + minutes + ' 分' : hours + ' 小时'
  if (minutes > 0) return seconds > 0 ? minutes + ' 分 ' + seconds + ' 秒' : minutes + ' 分'
  return seconds + ' 秒'
}

/**
 * 表格里的 query 预览：按字符截到 `limit`（默认 120），完整值由调用方放进
 * title。服务端已截到 2000 字符，这里只是让每行不撑破布局。
 */
export function dbQueryPreview(value: unknown, limit = 120): string {
  const text = value == null ? '' : String(value)
  const chars = Array.from(text)
  return chars.length > limit ? chars.slice(0, limit).join('') + '…' : text
}

/** 进程的「状态」列：command 与 state 合并展示，任一侧为空都能用。 */
export function dbProcessStateText(item: DbProcess): string {
  const command = item.command == null ? '' : String(item.command)
  const state = item.state == null ? '' : String(item.state)
  if (command && state) return command + ' · ' + state
  return command || state || '—'
}

/** probe 失败按后端 `kind` 分类：认证与服务连不上给不同的话。 */
export function probeErrorInfo(error: unknown): { kind: string; text: string } {
  if (error instanceof ApiError) {
    const body =
      error.body && typeof error.body === 'object'
        ? (error.body as { kind?: unknown; hint?: unknown })
        : null
    const kind = body && typeof body.kind === 'string' ? body.kind : 'http'
    const hint = typeof body?.hint === 'string' ? body.hint : error.hint || ''
    if (kind === 'auth') {
      return { kind, text: '认证失败：用户名或口令不对' + (hint ? '（' + hint + '）' : '') }
    }
    if (kind === 'unavailable') {
      return { kind, text: '数据库不可用：服务没启动或连不上' + (hint ? '（' + hint + '）' : '') }
    }
    if (kind === 'not_found') return { kind, text: '找不到数据库连接' }
    if (kind === 'invalid') return { kind, text: error.display }
    return { kind, text: error.display }
  }
  return { kind: 'unknown', text: error instanceof Error ? error.message : String(error) }
}

/* ---------------- 查询钩子 ---------------- */

export function useDbInstances() {
  const { api, status } = useServices()
  return useQuery<DbInstancesResponse>({
    queryKey: ['db', 'instances'],
    queryFn: () => api.get<DbInstancesResponse>('/db/instances'),
    enabled: status === 'authed',
    staleTime: 30_000,
  })
}

/** 统一来源视图：本机 / Docker 应用 / 远程连接。 */
export function useDbSources() {
  const { api, status } = useServices()
  return useQuery<DbSourcesResponse>({
    queryKey: ['db', 'sources'],
    queryFn: () => api.get<DbSourcesResponse>('/db/sources'),
    enabled: status === 'authed',
    staleTime: 10_000,
  })
}

export function useDbBindings(source: string | null | undefined, enabled = true) {
  const { api, status } = useServices()
  return useQuery<DbBindingsResponse>({
    queryKey: ['db', 'bindings', source ?? null],
    queryFn: () =>
      api.get<DbBindingsResponse>('/db/bindings', {
        query: { source: source || undefined },
      }),
    enabled: status === 'authed' && enabled && Boolean(source),
    staleTime: 5_000,
  })
}

export function createDbBinding(
  api: Api,
  body: DbBindingCreateBody,
): Promise<{ ok?: boolean; item?: DbBinding }> {
  return api.post<{ ok?: boolean; item?: DbBinding }>('/db/bindings', body)
}

export function updateDbBinding(
  api: Api,
  id: string,
  body: DbBindingPatchBody,
): Promise<{ ok?: boolean; item?: DbBinding }> {
  /* Api 层没有通用的 patch 便捷方法；raw 保留同一套 cookie / 401 / 错误体解析，
   * 这里补 JSON 头后自行解析成功响应。 */
  return api
    .raw('/db/bindings/' + encodeURIComponent(id), {
      method: 'PATCH',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    })
    .then((response) => response.json() as Promise<{ ok?: boolean; item?: DbBinding }>)
}

export function deleteDbBinding(api: Api, id: string): Promise<{ ok?: boolean }> {
  return api.del<{ ok?: boolean }>('/db/bindings/' + encodeURIComponent(id))
}

export function useDbConnections(enabled = true) {
  const { api, status } = useServices()
  return useQuery<DbConnectionsResponse>({
    queryKey: ['db', 'connections'],
    queryFn: () => api.get<DbConnectionsResponse>('/db/connections'),
    enabled: status === 'authed' && enabled,
    staleTime: 10_000,
  })
}

export function useDbDatabases(
  connection: string | null,
  engine: DbEngine | null,
  { sizes = true, enabled = true }: { sizes?: boolean; enabled?: boolean } = {},
) {
  const { api, status } = useServices()
  return useQuery<DbDatabasesResponse>({
    queryKey: ['db', 'databases', connection, engine, sizes],
    queryFn: () =>
      api.get<DbDatabasesResponse>(`/db/${encodeURIComponent(connection || '')}/databases`, {
        query: { ...(sizes ? { sizes: 1 } : {}), engine: engine || undefined },
      }),
    enabled: status === 'authed' && enabled && Boolean(connection && engine),
    staleTime: 5_000,
  })
}

export function useDbUsers(connection: string | null, engine: DbEngine | null, enabled = true) {
  const { api, status } = useServices()
  return useQuery<DbUsersResponse>({
    queryKey: ['db', 'users', connection, engine],
    queryFn: () =>
      api.get<DbUsersResponse>(`/db/${encodeURIComponent(connection || '')}/users`, {
        query: { engine: engine || undefined },
      }),
    enabled: status === 'authed' && enabled && Boolean(connection && engine),
    staleTime: 5_000,
  })
}

export function useDbBackups(
  connection: string | null,
  engine: DbEngine | null,
  database: string | null,
) {
  const { api, status } = useServices()
  return useQuery<DbBackupsResponse>({
    queryKey: ['db', 'backups', connection, engine, database],
    queryFn: () =>
      api.get<DbBackupsResponse>(`/db/${encodeURIComponent(connection || '')}/backups`, {
        query: { engine: engine || undefined, database: database || undefined },
      }),
    enabled: status === 'authed' && Boolean(connection && engine && database),
    staleTime: 2_000,
  })
}

/**
 * 运行态诊断。诊断接口在服务端「长」组（要启动 mysql/psql 客户端），
 * 客户端不设 30 秒上限：`timeoutMs: 0` 交给服务端与 runner 的超时决定。
 */
export function useDbDiagnostics(
  connection: string | null,
  engine: DbEngine | null,
  { enabled = true }: { enabled?: boolean } = {},
) {
  const { api, status } = useServices()
  return useQuery<DbDiagnostics>({
    queryKey: ['db', 'diagnostics', connection, engine],
    queryFn: () =>
      api.get<DbDiagnostics>(`/db/${encodeURIComponent(connection || '')}/diagnostics`, {
        query: { engine: engine || undefined },
        timeoutMs: 0,
      }),
    enabled: status === 'authed' && enabled && Boolean(connection && engine),
    staleTime: 5_000,
    refetchOnWindowFocus: false,
  })
}

/** 会话/进程快照；只读，limit 由调用方给（后端夹到 1..200）。 */
export function useDbProcesses(
  connection: string | null,
  engine: DbEngine | null,
  limit: number = DB_PROCESS_LIMIT,
  { enabled = true }: { enabled?: boolean } = {},
) {
  const { api, status } = useServices()
  return useQuery<DbProcessesResponse>({
    queryKey: ['db', 'processes', connection, engine, limit],
    queryFn: () =>
      api.get<DbProcessesResponse>(`/db/${encodeURIComponent(connection || '')}/processes`, {
        query: { engine: engine || undefined, limit },
        timeoutMs: 0,
      }),
    enabled: status === 'authed' && enabled && Boolean(connection && engine),
    staleTime: 5_000,
    refetchOnWindowFocus: false,
  })
}
