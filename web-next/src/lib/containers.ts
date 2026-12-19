/* 容器页的数据层：类型、纯函数与查询钩子。
 * 规则来自 ADR-015 与 M14-04/M14-07：
 * 1. 接口只读；所有写操作走内置剧本（lib/runs.ts），页面不拼 docker 命令。
 * 2. 可逆的状态切换直接执行；不可逆的删除一律 confirm + 输入名字。
 * 3. Compose 只要接口给了真实 file 且不是多配置文件项目就可操作；外部项目
 *    走 compose_host_* 原地启停/拉取，不迁移、不改写文件。managed 缺失
 *    （旧接口）才保持只读。
 * 4. file 永远取接口字段（优先 config_files 标签），前端不拼 compose 路径。
 */

import { useCallback } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { ApiError } from './api'
import { useServices } from './services'

/** F-12 九页签（ADR-024 §2.3 + Docker 应用）。顺序固定；地址里用 ?tab=<id>，非法值回总览。 */
export const TABS = [
  { id: 'overview', label: '总览' },
  { id: 'containers', label: '容器' },
  { id: 'apps', label: '应用' },
  { id: 'images-local', label: '本地镜像' },
  { id: 'compose', label: '编排' },
  { id: 'networks', label: '网络' },
  { id: 'volumes', label: '存储卷' },
  { id: 'registries', label: '仓库' },
  { id: 'settings', label: '设置' },
] as const

export type TabId = (typeof TABS)[number]['id']
export const DEFAULT_TAB: TabId = 'overview'
export const CONTAINER_POLL_MS = 5000
export const STATS_POLL_MS = 2000
export const LOG_TAIL = 200

export function normalizeTab(value: unknown): TabId {
  const text = value == null ? '' : String(value)
  return TABS.some((tab) => tab.id === text) ? (text as TabId) : DEFAULT_TAB
}

/** 页签徽标的数据源：只有列表类页签显示条数。 */
export type CountTab = 'containers' | 'images-local' | 'compose' | 'networks' | 'volumes'

export const COUNT_TAB: Partial<Record<TabId, CountTab>> = {
  containers: 'containers',
  'images-local': 'images-local',
  compose: 'compose',
  networks: 'networks',
  volumes: 'volumes',
}

/** 列表长度；没加载过（data 为空）返回 undefined，标签上就不显示数字。 */
export function listCount(data: { items?: unknown[] } | null | undefined): number | undefined {
  return data && Array.isArray(data.items) ? data.items.length : undefined
}

/* ---------- 接口形状（M14-01/M14-03 的解析结果） ---------- */

export interface ContainersStatus {
  installed?: boolean
  daemon?: boolean
  version?: string | null
  reason?: string | null
}

export interface ContainerItem {
  name: string
  image?: string
  state?: string
  status_text?: string
  ports?: unknown
  created_at_text?: string
  labels?: Record<string, string>
  compose_project?: string | null
  compose_service?: string | null
  compose_working_dir?: string | null
}

export interface ContainerMount {
  type?: string
  source?: string
  destination?: string
  read_only?: boolean
}

export interface ContainerDetail extends ContainerItem {
  id?: string
  started_at?: string | null
  restart_count?: number | null
  exit_code?: number | null
  health?: string | null
  mounts?: ContainerMount[]
  env_count?: number | null
  command?: string[]
}

export interface ContainerStats {
  cpu_percent?: number | null
  mem_usage_bytes?: number | null
  mem_limit_bytes?: number | null
  mem_percent?: number | null
  net_input_bytes?: number | null
  net_output_bytes?: number | null
  block_read_bytes?: number | null
  block_write_bytes?: number | null
  pids?: number | null
  raw?: Record<string, string>
}

export interface ImageItem {
  id?: string
  repository?: string
  tag?: string
  digest?: string | null
  created_at?: string
  created_since?: string
  size_bytes?: number
  size_text?: string
  /** B-03：占用这个镜像的容器名（含已停止的），按名称排序。 */
  used_by?: string[]
  used_count?: number
  note?: string
  keep?: boolean
  cleanable?: boolean
}

/** `docker system df --format '{{json .}}'` 的一行。 */
export interface DfEntry {
  kind: string
  total_count?: number
  active?: number | null
  size_text?: string
  size_bytes?: number | null
  reclaimable_text?: string
  reclaimable_bytes?: number | null
}

export interface DfReport {
  entries?: DfEntry[]
}

/** GET /containers 的响应：df 只在 ?df=1 时出现。 */
export interface ContainersListResponse extends ItemsResponse<ContainerItem> {
  df?: DfReport | null
}

/** GET /api/docker/settings 的只读形状（B-03）。 */
export interface DockerSettings {
  version?: string
  storage_driver?: string
  logging_driver?: string
  cgroup_driver?: string
  registry_mirrors?: string[]
  daemon_config?: string
  compose_root?: string
  writable?: boolean
  unsupported?: string[]
}

export interface VolumeItem {
  name: string
  driver?: string
  mountpoint?: string
  scope?: string
  created_at?: string | null
  labels?: Record<string, string>
  /** 占用这个卷的容器名（与镜像的 used_by 同一口径）。 */
  used_by?: string[]
  used_count?: number
  note?: string
}

export interface NetworkItem {
  id?: string
  name: string
  driver?: string
  scope?: string
  ipv6?: boolean
  internal?: boolean
  created_at?: string | null
  labels?: Record<string, string>
  /** 占用这个网络的容器名（与镜像的 used_by 同一口径）。 */
  used_by?: string[]
  used_count?: number
  note?: string
}

export interface ComposeProject {
  name: string
  services?: string[]
  container_count?: number
  running_count?: number
  working_dir?: string | null
  /** 真实配置文件路径（容器标签 config_files；标签缺失时后端回退 compose.yaml）。 */
  file?: string | null
  /**
   * 配置文件是否是普通文件。`null/undefined` = 后端未检查（旧接口），
   * 不能按缺失处理；`false` 且不是软链才是「配置缺失」。
   */
  file_exists?: boolean | null
  /** 配置文件条目本身是否是软链。`true` 时 engine 会拒绝宿主模式操作。 */
  file_is_symlink?: boolean | null
  /** 项目用了多个 `-f`（Compose 合并语义）：面板不做任何操作。 */
  multiple_config_files?: boolean
  managed?: boolean
}

export interface ItemsResponse<T> {
  items: T[]
}

/** GET /compose/projects/{name}/config 里的单个文件预览（只读；path 可能为 null）。 */
export interface ComposeFilePreview {
  /** 文件路径；接口读不到时为 null。 */
  path?: string | null
  /** 文件是否存在；null/undefined = 后端未提供，不能按缺失处理。 */
  exists?: boolean | null
  /** 文件条目本身是否是软链。 */
  is_symlink?: boolean | null
  /** 超过预览上限时为 true，content 不返回。 */
  too_large?: boolean | null
  /** 文件内容（只读预览用）。 */
  content?: string | null
}

/** GET /compose/projects/{name}/config 的响应。 */
export interface ComposeProjectConfig {
  project?: string
  compose?: ComposeFilePreview | null
  env?: ComposeFilePreview | null
}

/** GET /compose/projects/{name}/logs 的响应。 */
export interface ComposeLogsResponse {
  project?: string
  text?: string
}

export interface RunReportResponse {
  run?: unknown
}

/* ---------- 容器状态 ---------- */

export interface LampInfo {
  lamp: 'ok' | 'muted' | 'warn' | 'danger' | 'unknown'
  label: string
}

const CONTAINER_STATES: Record<string, LampInfo> = {
  running: { lamp: 'ok', label: '运行中' },
  created: { lamp: 'muted', label: '已创建' },
  exited: { lamp: 'muted', label: '已停止' },
  paused: { lamp: 'warn', label: '已暂停' },
  restarting: { lamp: 'warn', label: '重启中' },
  dead: { lamp: 'danger', label: '已死亡' },
}

export function containerState(state: unknown): LampInfo {
  const key = state == null ? '' : String(state)
  if (CONTAINER_STATES[key]) return CONTAINER_STATES[key]
  return { lamp: 'unknown', label: key === '' ? '未知' : key }
}

export interface ContainerVerbFlags {
  start: boolean
  stop: boolean
  restart: boolean
  pause: boolean
  unpause: boolean
}

/** 菜单项按当前状态启用。重启总是有。 */
export function containerVerbs(state: unknown): ContainerVerbFlags {
  const key = state == null ? '' : String(state)
  return {
    start: key === 'exited',
    stop: key === 'running',
    restart: true,
    pause: key === 'running',
    unpause: key === 'paused',
  }
}

export const VERB_LABELS: Record<string, string> = {
  start: '启动',
  stop: '停止',
  restart: '重启',
  pause: '暂停',
  unpause: '恢复',
}

/** 这三种已停止状态可以直接 container_remove；其余一律先停再删。 */
export const CONTAINER_REMOVABLE_STATES = ['exited', 'created', 'dead']

export function containerDeleteRoute(state: unknown): 'remove' | 'stop_remove' {
  const key = state == null ? '' : String(state)
  return CONTAINER_REMOVABLE_STATES.includes(key) ? 'remove' : 'stop_remove'
}

export function verbDoneText(verb: string, name: string): string {
  return '已' + (VERB_LABELS[verb] || verb) + ' ' + name
}

/* ---------- 机器字符串 ---------- */

/** 镜像 ID 只显示前 12 位；sha256: 前缀不占这 12 位。 */
export function shortId(value: unknown): string {
  const text = value == null ? '' : String(value)
  const body = text.startsWith('sha256:') ? text.slice(7) : text
  return body.length > 12 ? body.slice(0, 12) : body
}

function cleanDockerValue(value: unknown): string {
  if (value == null) return ''
  const text = String(value)
  return text === '<none>' ? '' : text
}

/** 镜像的完整引用（仓库:标签）；没有仓库时退回短 ID。 */
export function imageRefOf(image: ImageItem | null | undefined): string {
  if (!image) return ''
  const repository = cleanDockerValue(image.repository)
  const tag = cleanDockerValue(image.tag)
  if (!repository) return shortId(image.id)
  return tag ? repository + ':' + tag : repository
}

/** 列表/表格里的「仓库 / 标签」：没有仓库时写（无标签）。 */
export function imageLabel(image: ImageItem | null | undefined): string {
  if (!image) return '（无标签）'
  const repository = cleanDockerValue(image.repository)
  const tag = cleanDockerValue(image.tag)
  if (!repository) return '（无标签）'
  return tag ? repository + ':' + tag : repository
}

export function portsText(ports: unknown): string {
  return ports == null ? '' : String(ports)
}

/* ---------- 总览计数 ---------- */

export interface ContainerSummary {
  total: number
  running: number
  stopped: number
}

/** 停止 = 总数 - 运行中（paused/restarting/created/dead 都算不运行的那一边）。 */
export function containerSummary(items: ContainerItem[] | null | undefined): ContainerSummary {
  const list = Array.isArray(items) ? items : []
  const running = list.filter((item) => item && item.state === 'running').length
  return { total: list.length, running, stopped: list.length - running }
}

export function dfEntries(report: DfReport | null | undefined): DfEntry[] {
  return report && Array.isArray(report.entries) ? report.entries : []
}

/* ---------- 端口 → 反代目标 ---------- */

export interface PublishedPort {
  host_port: number
  container_port: string
}

/**
 * 从 `0.0.0.0:8080->80/tcp, :::8080->80/tcp` 里取出已发布的宿主端口。
 * 同一个端口 IPv4/IPv6 各一行时按端口去重；未发布的 `6379/tcp` 不算。
 */
export function publishedPorts(ports: unknown): PublishedPort[] {
  const text = ports == null ? '' : String(ports)
  const found: PublishedPort[] = []
  const seen = new Set<number>()
  for (const piece of text.split(',')) {
    const part = piece.trim()
    if (!part || !part.includes('->')) continue
    const [left, right] = part.split('->', 2)
    const hostPart = left.trim()
    const colon = hostPart.lastIndexOf(':')
    if (colon < 0) continue
    const rawPort = hostPart.slice(colon + 1).trim()
    if (!/^\d{1,5}$/.test(rawPort)) continue
    const port = Number(rawPort)
    if (port < 1 || port > 65535 || seen.has(port)) continue
    seen.add(port)
    found.push({ host_port: port, container_port: (right || '').trim() })
  }
  return found
}

/** 运行中且有发布端口才允许「接入网站（反向代理）」。 */
export function proxyEligible(container: ContainerItem | null | undefined): boolean {
  return Boolean(container && container.state === 'running' && publishedPorts(container.ports).length > 0)
}

/** 不可用时给一句为什么（与动作菜单的其他项同一种文案）。 */
export function proxyOffReason(container: ContainerItem | null | undefined): string | null {
  if (!container) return '没有容器信息'
  if (container.state !== 'running') return '只有运行中的容器可以接入网站'
  if (publishedPorts(container.ports).length === 0) return '容器没有发布端口，先映射端口再接入'
  return null
}

/** 预填的反代目标：127.0.0.1:<第一个发布端口>。没有发布端口返回 null。 */
export function proxyTargetOf(container: ContainerItem | null | undefined): { host: string; port: number } | null {
  const first = publishedPorts(container && container.ports)[0]
  return first ? { host: '127.0.0.1', port: first.host_port } : null
}

/* ---------- 容器 → 网站（origin=docker） ---------- */

export interface SiteRef {
  domain: string
  origin?: string
  container?: { name: string; port?: number } | null
}

/** 反过来：哪些 origin=docker 站点引用了这个容器。 */
export function sitesForContainer<T extends SiteRef>(
  sites: T[] | null | undefined,
  containerName: string,
): T[] {
  const list = Array.isArray(sites) ? sites : []
  return list.filter(
    (site) =>
      site &&
      site.origin === 'docker' &&
      site.container != null &&
      site.container.name === containerName,
  )
}

/* ---------- 网络 / 数据卷：使用关系与备注 ---------- */

export interface UsedByFields {
  used_by?: string[]
  used_count?: number
}

/** 使用方容器名；数组缺失或混入非字符串时过滤掉，界面只拿干净名单。 */
export function resourceUsedBy(item: UsedByFields | null | undefined): string[] {
  if (!item || !Array.isArray(item.used_by)) return []
  return item.used_by.filter((name) => typeof name === 'string' && name !== '')
}

/** used_count 缺失时退回 used_by 的长度；再缺失按 0（旧接口的只读形态）。 */
export function resourceUsedCount(item: UsedByFields | null | undefined): number {
  if (!item) return 0
  if (typeof item.used_count === 'number' && Number.isFinite(item.used_count)) return item.used_count
  return Array.isArray(item.used_by) ? item.used_by.length : 0
}

/** 备注上限按字符（码点）计，与后端 MAX_NOTE_CHARS 一致；镜像/网络/数据卷共用。 */
export const NOTE_MAX = 200

export function noteLength(text: unknown): number {
  return [...String(text == null ? '' : text)].length
}

export function noteError(text: unknown): string | null {
  return noteLength(text) > NOTE_MAX ? '备注最多 ' + NOTE_MAX + ' 个字符' : null
}

/* ---------- 镜像：使用关系 / 筛选 / 备注 ---------- */

export type ImageFilter = 'all' | 'used' | 'unused' | 'cleanable' | 'keep'

export const IMAGE_FILTERS: Array<{ id: ImageFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'used', label: '已用' },
  { id: 'unused', label: '未用' },
  { id: 'cleanable', label: '可清理' },
  { id: 'keep', label: '保留' },
]

/** used_count 缺失时退回 used_by 的长度；再缺失按 0（B-03 之前的只读形态）。 */
export function imageUsedCount(image: ImageItem | null | undefined): number {
  return resourceUsedCount(image)
}

/** 可清理 = 未被引用且未保留；接口没给 cleanable 时按同一规则算。 */
export function imageCleanable(image: ImageItem | null | undefined): boolean {
  if (!image) return false
  if (typeof image.cleanable === 'boolean') return image.cleanable
  return imageUsedCount(image) === 0 && image.keep !== true
}

export function imageMatchesFilter(image: ImageItem, filter: ImageFilter): boolean {
  switch (filter) {
    case 'used':
      return imageUsedCount(image) > 0
    case 'unused':
      return imageUsedCount(image) === 0
    case 'cleanable':
      return imageCleanable(image)
    case 'keep':
      return image.keep === true
    default:
      return true
  }
}

export function countImages(images: ImageItem[] | null | undefined, filter: ImageFilter): number {
  return (Array.isArray(images) ? images : []).filter((image) => imageMatchesFilter(image, filter)).length
}

export const IMAGE_NOTE_MAX = NOTE_MAX

/** 备注上限按字符（码点）计，与后端 MAX_NOTE_CHARS 一致。 */
export function imageNoteLength(text: unknown): number {
  return noteLength(text)
}

export function imageNoteError(text: unknown): string | null {
  return noteError(text)
}

/* ---------- 快速部署：.env 校验与参数 ---------- */

/**
 * 只做「非空 / 行格式」检查：非空行要么是注释（#），要么以 KEY 开头
 * （KEY 或 KEY=值；允许 `export KEY=值`）。值里有什么不检查。
 */
export function envContentError(text: unknown): string | null {
  const raw = String(text == null ? '' : text)
  if (raw.includes('\0')) return '.env 不能包含 NUL 字符。'
  const lines = raw.split(/\r?\n/)
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index].trim()
    if (!line || line.startsWith('#')) continue
    if (!/^(?:export\s+)?[A-Za-z_][A-Za-z0-9_.-]*\s*(?:=|$)/.test(line)) {
      return '第 ' + (index + 1) + ' 行不像 .env（应写成 KEY=值 或注释）。'
    }
  }
  return null
}

/**
 * compose_apply 的参数：.env 留空时**不传** env_content（剧本会跳过写 .env），
 * 避免产生一个空的 .env 文件。返回值只用于执行，不用于展示。
 */
export function composeDeployParams(project: string, yaml: string, env: unknown): Record<string, string> {
  const params: Record<string, string> = { project, file_content: yaml }
  const envText = String(env == null ? '' : env)
  if (envText.trim() !== '') params.env_content = envText
  return params
}

/* ---------- Compose ---------- */

export function composeFile(project: ComposeProject | null | undefined): string | null {
  return project && typeof project.file === 'string' && project.file !== '' ? project.file : null
}

/** 配置缺失或软链时，UI 统一说明面板不做什么、用户该修什么。 */
export const COMPOSE_FILE_BLOCKED_HINT = '面板不会启动/停止/拉取，请先在宿主修复配置路径或改用真实文件'

/**
 * 配置文件缺失（接口明确检查过）：`file_exists === false` 且不是软链。
 * `null/undefined` 是「未检查」（旧接口），不能误杀成缺失。
 */
export function composeFileMissing(project: ComposeProject | null | undefined): boolean {
  return Boolean(project && project.file_exists === false && project.file_is_symlink !== true)
}

/** 配置文件本身是软链：engine 的宿主模式拒绝，面板不操作。 */
export function composeFileSymlink(project: ComposeProject | null | undefined): boolean {
  return Boolean(project && project.file_is_symlink === true)
}

/**
 * 可原地操作：managed 明确为 true/false，接口给了真实配置路径，且不是
 * 多配置文件项目（Compose 对多个 `-f` 是合并语义，只拿一个会改变行为）。
 * 配置文件已缺失或是软链时 engine 会拒绝，也提前标成不可操作；
 * `file_exists/file_is_symlink` 为 null/undefined（旧接口）视为未检查，不误杀。
 * managed=false（外部创建）也可以启停/拉取，但绝不迁移或改写它的文件。
 * managed 缺失（旧接口）保持只读，避免把来历不明的项目当成外部项目操作。
 */
export function composeOperable(project: ComposeProject | null | undefined): boolean {
  return Boolean(
    project &&
      typeof project.managed === 'boolean' &&
      project.multiple_config_files !== true &&
      project.file_exists !== false &&
      project.file_is_symlink !== true &&
      composeFile(project),
  )
}

/** 多配置文件项目：Compose 合并语义，面板不操作（前端只显示，不执行）。 */
export function composeMultipleConfigFiles(project: ComposeProject | null | undefined): boolean {
  return Boolean(project && project.multiple_config_files === true)
}

/** 外部创建的项目（面板未纳管）：操作走 compose_host_* 剧本。 */
export function composeExternal(project: ComposeProject | null | undefined): boolean {
  return Boolean(project && project.managed === false)
}

export interface ComposeLampInfo {
  lamp: 'ok' | 'off' | 'warn'
  label: string
}

export function composeState(project: ComposeProject | null | undefined): ComposeLampInfo {
  const total = Number(project?.container_count) || 0
  const running = Number(project?.running_count) || 0
  /* 目录来源的已停止项目计数为 0/0；0/0 不是「全部运行」。 */
  if (total === 0 || running === 0) return { lamp: 'off', label: '已停止' }
  if (running === total) return { lamp: 'ok', label: '全部运行' }
  return { lamp: 'warn', label: '部分运行' }
}

/** 配置预览的展示状态：过大优先，其次缺失、软链、空文件、有内容。 */
export type ComposeFileState = 'missing' | 'symlink' | 'too_large' | 'empty' | 'content'

export function composeFileState(
  file: ComposeFilePreview | null | undefined,
): ComposeFileState {
  if (!file || !file.path) return 'missing'
  if (file.too_large === true) return 'too_large'
  if (file.exists === false && file.is_symlink !== true) return 'missing'
  if (file.is_symlink === true) return 'symlink'
  if (typeof file.content !== 'string' || file.content === '') return 'empty'
  return 'content'
}

/** 预览内容；接口没给或不是字符串时按空串处理（复制按钮不该出现）。 */
export function composeFileContent(file: ComposeFilePreview | null | undefined): string {
  return file && typeof file.content === 'string' ? file.content : ''
}

/** 编排项目的只读配置预览：只在编排页签激活且选中项目时请求。 */
export function useComposeConfig(project: string | null, enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'compose', 'config', project],
    queryFn: () => api.get<ComposeProjectConfig>(
      '/compose/projects/' + encodeURIComponent(String(project)) + '/config',
    ),
    enabled: status === 'authed' && enabled && Boolean(project),
    staleTime: 0,
    retry: false,
  })
}

/** 项目日志（全部容器）：只在选中项目、且没有切到单容器日志时请求。 */
export function useComposeLogs(project: string | null, enabled: boolean, tail: number = LOG_TAIL) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'compose', 'logs', project, tail],
    queryFn: () => api.get<ComposeLogsResponse>(
      '/compose/projects/' + encodeURIComponent(String(project)) + '/logs',
      { query: { tail } },
    ),
    enabled: status === 'authed' && enabled && Boolean(project),
    staleTime: 0,
    retry: false,
  })
}

/** 与 crates/docker/src/types.rs 的 ProjectName::parse 对齐。 */
export function composeProjectError(name: unknown): string | null {
  const text = name == null ? '' : String(name).trim()
  if (!text) return '项目名不能为空。'
  if (text.length > 63) return '项目名过长（最多 63 个字符）。'
  if (!/^[a-z0-9]/.test(text)) return '项目名必须以小写字母或数字开头。'
  if (!/^[a-z0-9_-]+$/.test(text)) return '项目名只允许小写字母、数字、下划线、连字符。'
  return null
}

export function composeNameTaken(items: ComposeProject[] | null | undefined, name: string): boolean {
  const list = Array.isArray(items) ? items : []
  return list.some((item) => item && item.name === name)
}

/** 后端守卫拒绝同名外部项目时，第一条失败步骤的 error 以「已有同名的 Compose 项目」开头。 */
export function composeBackendNameTakenError(run: unknown): string | null {
  const report = run && typeof run === 'object' && Array.isArray((run as { report?: unknown[] }).report)
    ? ((run as { report: Array<Record<string, unknown>> }).report)
    : []
  const failed = report.find((step) => step && step.status === 'failed')
  const error = failed && typeof failed.error === 'string' ? failed.error : ''
  return error.startsWith('已有同名的 Compose 项目') ? error : null
}

/**
 * 从 YAML 原文里摘出所有 volumes: 段（顶层命名卷与服务级宿主挂载都算），
 * 原样返回行文本。
 */
export function volumeSections(yaml: unknown): string[] {
  const lines = String(yaml == null ? '' : yaml).split(/\r?\n/)
  const blocks: string[] = []
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i]
    if (!/^\s*volumes:/.test(line)) continue
    const indent = (line.match(/^\s*/) || [''])[0].length
    const block = [line]
    let j = i + 1
    for (; j < lines.length; j += 1) {
      const next = lines[j]
      if (next.trim() === '') {
        block.push(next)
        continue
      }
      const nextIndent = (next.match(/^\s*/) || [''])[0].length
      if (nextIndent <= indent) break
      block.push(next)
    }
    while (block.length > 1 && block[block.length - 1].trim() === '') block.pop()
    blocks.push(block.join('\n'))
    i = j - 1
  }
  return blocks
}

/* ---------- 校验 ---------- */

function validImageSegment(segment: string): boolean {
  return /^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/.test(segment)
}

function validImageName(name: string): boolean {
  if (!name || name.startsWith('/') || name.endsWith('/') || name.includes('//')) return false
  const parts = name.split('/')
  const first = parts[0]
  const colon = first.indexOf(':')
  if (colon === -1) {
    if (!validImageSegment(first)) return false
  } else {
    const host = first.slice(0, colon)
    const port = first.slice(colon + 1)
    if (!validImageSegment(host)) return false
    if (!/^\d{1,5}$/.test(port)) return false
  }
  return parts.slice(1).every(validImageSegment)
}

/** 镜像引用校验，对照 crates/docker/src/types.rs 的 ImageRef::parse。返回 null 或中文原因。 */
export function isImageRef(value: unknown): string | null {
  if (typeof value !== 'string') return '镜像引用必须是字符串'
  const raw = value.trim()
  if (!raw) return '镜像引用不能为空'
  if (raw.length > 512) return '镜像引用过长'
  if (raw.startsWith('-')) return '镜像引用不能以 - 开头'
  if (/\s/.test(raw)) return '镜像引用不能包含空白'
  if (/[\u0000-\u001f]/.test(raw)) return '镜像引用不能包含控制字符'
  if (raw.includes('..')) return '镜像引用不能包含 ..'

  const at = raw.indexOf('@')
  let nameTag = raw
  if (at !== -1) {
    if (raw.indexOf('@', at + 1) !== -1) return '镜像引用只能有一个 @'
    const digest = raw.slice(at + 1)
    if (!/^sha256:[0-9a-fA-F]{64}$/.test(digest)) return 'digest 必须是 sha256:<64 位十六进制>'
    nameTag = raw.slice(0, at)
  }

  const slash = nameTag.lastIndexOf('/')
  const colon = nameTag.lastIndexOf(':')
  let name = nameTag
  let tag: string | null = null
  if (colon !== -1 && (slash === -1 || colon > slash)) {
    name = nameTag.slice(0, colon)
    tag = nameTag.slice(colon + 1)
  }

  if (tag != null) {
    if (!tag) return 'tag 不能为空'
    if (tag.length > 128) return 'tag 过长'
    if (!/^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$/.test(tag)) return 'tag 含非法字符（不能含冒号）'
  }
  if (!validImageName(name)) return '镜像名不合法：' + name
  return null
}

/** Docker 网络 / 数据卷名称上限（实际名字会落到宿主机目录/网桥名列，保守取 128）。 */
export const RESOURCE_NAME_MAX = 128

/**
 * Docker 网络 / 数据卷名称校验：字母或数字开头，只允许字母、数字、`_`、`.`、`-`。
 * 与 docker 的 RestrictedName 规则一致；空名和纯空白也拦在这里。
 */
export function resourceNameError(name: unknown): string | null {
  const text = name == null ? '' : String(name).trim()
  if (!text) return '名称不能为空。'
  if (text.length > RESOURCE_NAME_MAX) return '名称过长（最多 ' + RESOURCE_NAME_MAX + ' 个字符）。'
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/.test(text)) {
    return '名称必须以字母或数字开头，只能包含字母、数字、下划线、点、连字符。'
  }
  return null
}

/* ---------- 格式化 ---------- */

export function bytes(n: unknown): string {
  const value = Number(n)
  if (!Number.isFinite(value) || value <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB']
  let index = 0
  let size = value
  while (size >= 1024 && index < units.length - 1) {
    size /= 1024
    index++
  }
  return index === 0 ? Math.round(size) + ' B' : size.toFixed(1) + ' ' + units[index]
}

export function percent(x: unknown): string {
  const value = Number(x)
  if (!Number.isFinite(value)) return '—'
  const clamped = Math.max(0, Math.min(100, value))
  return clamped < 10 ? clamped.toFixed(1) + '%' : Math.round(clamped) + '%'
}

export interface StatItem {
  k: string
  v: string
}

export function statsItems(item: ContainerStats | null | undefined): StatItem[] {
  const s = item || {}
  const raw = s.raw || {}
  const mem = s.mem_usage_bytes != null && s.mem_limit_bytes != null
    ? bytes(s.mem_usage_bytes) + ' / ' + bytes(s.mem_limit_bytes) +
      (s.mem_percent != null ? '（' + percent(s.mem_percent) + '）' : '')
    : raw.MemUsage || '—'
  const net = s.net_input_bytes != null && s.net_output_bytes != null
    ? '接收 ' + bytes(s.net_input_bytes) + ' / 发送 ' + bytes(s.net_output_bytes)
    : raw.NetIO || '—'
  const block = s.block_read_bytes != null && s.block_write_bytes != null
    ? '读 ' + bytes(s.block_read_bytes) + ' / 写 ' + bytes(s.block_write_bytes)
    : raw.BlockIO || '—'
  return [
    { k: 'CPU', v: s.cpu_percent == null ? raw.CPUPerc || '—' : percent(s.cpu_percent) },
    { k: '内存', v: mem },
    { k: '网络', v: net },
    { k: '块 IO', v: block },
    { k: 'PIDs', v: s.pids == null ? raw.PIDs || '—' : String(s.pids) },
  ]
}

export function mountReadLabel(mount: ContainerMount | null | undefined): string {
  return mount && mount.read_only ? '只读' : '读写'
}

/** 日志行数：末尾换行不算一行。 */
export function logLineCount(text: unknown): number {
  if (text == null || text === '') return 0
  const lines = String(text).split(/\r?\n/)
  if (lines.length && lines[lines.length - 1] === '') lines.pop()
  return lines.length
}

/**
 * 日志只自动滚到底一次。返回 true 表示这次滚了。
 * 元素还没有尺寸（测试夹具）时不标记，等下一次渲染再试。
 */
export function scrollLogOnce(
  element: { scrollHeight?: number; scrollTop?: number } | null | undefined,
  flagRef: { current: boolean } | null | undefined,
): boolean {
  if (!element || !flagRef || flagRef.current) return false
  const height = Number(element.scrollHeight)
  if (!Number.isFinite(height) || height <= 0) return false
  element.scrollTop = height
  flagRef.current = true
  return true
}

export function errorText(error: unknown): string {
  if (!error) return '请求失败'
  if (error instanceof ApiError) return error.display
  if (typeof error === 'object' && typeof (error as { message?: unknown }).message === 'string') {
    const message = (error as { message: string }).message
    const hint = (error as { hint?: unknown }).hint
    return typeof hint === 'string' && hint ? message + '（' + hint + '）' : message
  }
  return String(error)
}

/** daemon 不通：状态接口已经说了，或者列表接口返回 503。以后者为准。 */
export function isDaemonError(error: unknown): boolean {
  if (!error) return false
  const status = (error as { status?: unknown }).status
  if (Number(status) === 503) return true
  const text = String((error as { message?: unknown }).message || '')
  return text.includes('Docker daemon 无法连接') || text.includes('Cannot connect to the Docker daemon')
}

export function filterByProject(items: ContainerItem[] | null | undefined, project: string): ContainerItem[] {
  const list = Array.isArray(items) ? items : []
  if (!project) return list
  return list.filter((item) => item && item.compose_project === project)
}

/** 名称包含（大小写不敏感、trim）；空 name 原样返回。 */
export function filterByName(items: ContainerItem[] | null | undefined, name: string): ContainerItem[] {
  const list = Array.isArray(items) ? items : []
  const needle = String(name == null ? '' : name).trim().toLowerCase()
  if (!needle) return list
  return list.filter((item) => item && String(item.name || '').toLowerCase().includes(needle))
}

/* ---------- 查询钩子 ---------- */

export function useContainersStatus() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'status'],
    queryFn: () => api.get<ContainersStatus>('/containers/status'),
    enabled: status === 'authed',
    staleTime: 0,
    retry: false,
  })
}

/** 容器列表：页面可见时 5 秒一轮；切走分段（enabled=false）即停。
 *  df=true 时附带 `docker system df`（总览用），查询键与普通列表分开，互不覆盖。
 *  poll=false 用于总览：`system df` 要 1~3 秒，只按「刷新」取，不跟着轮询。 */
export function useContainersList(enabled: boolean, options: { df?: boolean; poll?: boolean } = {}) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(CONTAINER_POLL_MS)
  const withDf = Boolean(options.df)
  const poll = options.poll !== false
  const query = useQuery({
    queryKey: ['containers', 'list', withDf ? 'df' : 'plain'],
    queryFn: () => api.get<ContainersListResponse>('/containers', withDf ? { query: { df: 1 } } : {}),
    enabled: status === 'authed' && enabled,
    refetchInterval: poll ? interval : false,
    placeholderData: keepPreviousData,
    retry: false,
  })
  useVisibilityRefetch(useCallback(() => {
    if (enabled) void query.refetch()
  }, [enabled, query.refetch]))
  return query
}

export function useImages(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'images'],
    queryFn: () => api.get<ItemsResponse<ImageItem>>('/images'),
    enabled: status === 'authed' && enabled,
    placeholderData: keepPreviousData,
    retry: false,
  })
}

export function useVolumes(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'volumes'],
    queryFn: () => api.get<ItemsResponse<VolumeItem>>('/volumes'),
    enabled: status === 'authed' && enabled,
    placeholderData: keepPreviousData,
    retry: false,
  })
}

export function useNetworks(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'networks'],
    queryFn: () => api.get<ItemsResponse<NetworkItem>>('/networks'),
    enabled: status === 'authed' && enabled,
    placeholderData: keepPreviousData,
    retry: false,
  })
}

export function useComposeProjects(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'compose'],
    queryFn: () => api.get<ItemsResponse<ComposeProject>>('/compose/projects'),
    enabled: status === 'authed' && enabled,
    placeholderData: keepPreviousData,
    retry: false,
  })
}

/** 只读 Docker 设置（仓库 / 设置页）。后端在长组（docker info 可能慢），
 * 客户端不设上限，避免默认 30s 造成假失败。 */
export const DOCKER_SETTINGS_LONG_REQUEST = { timeoutMs: 0 } as const

export function useDockerSettings(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'settings'],
    queryFn: () => api.get<DockerSettings>('/docker/settings', DOCKER_SETTINGS_LONG_REQUEST),
    enabled: status === 'authed' && enabled,
    placeholderData: keepPreviousData,
    retry: false,
  })
}

export function useContainerDetail(name: string | null) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'detail', name],
    queryFn: () => api.get<{ item?: ContainerDetail } | ContainerDetail>('/containers/' + encodeURIComponent(String(name))),
    enabled: status === 'authed' && Boolean(name),
    staleTime: 0,
    retry: false,
  })
}

/** Stats 2 秒一轮；只有抽屉里的组件挂载时才启用，关闭抽屉即卸载。 */
export function useContainerStats(name: string | null) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(STATS_POLL_MS)
  const query = useQuery({
    queryKey: ['containers', 'stats', name],
    queryFn: () => api.get<{ item?: ContainerStats } | ContainerStats>(
      '/containers/' + encodeURIComponent(String(name)) + '/stats',
    ),
    enabled: status === 'authed' && Boolean(name),
    refetchInterval: interval,
    staleTime: 0,
    retry: false,
  })
  useVisibilityRefetch(useCallback(() => {
    if (name) void query.refetch()
  }, [name, query.refetch]))
  return query
}

export function useContainerLogs(name: string | null) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'logs', name],
    queryFn: () => api.get<{ text?: string }>('/containers/' + encodeURIComponent(String(name)) + '/logs', {
      query: { tail: LOG_TAIL },
    }),
    enabled: status === 'authed' && Boolean(name),
    staleTime: 0,
    retry: false,
  })
}

/** 接口的详情/统计有时包一层 { item }，有时直接是对象。 */
export function itemOf<T>(data: T | { item?: T } | null | undefined): T | null {
  if (!data) return null
  if (typeof data === 'object' && 'item' in (data as object)) {
    return ((data as { item?: T }).item ?? null)
  }
  return data as T
}