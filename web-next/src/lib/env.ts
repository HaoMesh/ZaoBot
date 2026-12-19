/* 环境页数据层（F-09）：探测快照、纳管/释放与展示用纯函数。
 *
 * 判据来自 v1 `crates/server/web/js/pages/env/**`：
 * 1. 归属只信后端的 `managed`；没见过的状态原样显示。
 * 2. 纳管/释放响应就是新的快照，直接替换页面数据；失败保留旧数据。
 * 3. 纳管只会发生在 nginx 上；动作按钮必须真的能点。
 * 4. `pending` 时每 2 秒重取一次快照（v1 的轮询），完成后自动停。
 *
 * 请求超时：`/env`、`/env/scan`、`/env/adopt`、`/env/release` 在后端「长」组，
 * 客户端不能按 30 秒砍掉（timeoutMs: 0 表示不设上限）。 */

import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useServices } from './services'

export const VERSION_LIMIT = 34
export const ITEM_LIMIT = 12
export const PENDING_POLL_MS = 2000

/** 后端长组：扫描与纳管都可能跑几十秒。 */
export const ENV_LONG_REQUEST = { timeoutMs: 0 } as const

export interface EnvComponentItem {
  name?: string
  detail?: string
  status?: string
}

export interface EnvComponent {
  kind: string
  label: string
  present: boolean
  running: boolean | null
  version: string | null
  config_root?: string | null
  main_config?: string | null
  site_dir?: string | null
  managed: boolean
  summary?: string
  items?: EnvComponentItem[]
  notes?: string[]
  zaobot_paths?: string[]
  can?: string[]
  cannot?: string[]
}

export interface EnvBoundary {
  writable?: string[]
  blocked?: string[]
}

export interface EnvSnapshot {
  scanned_at: number | null
  hostname?: string
  distro?: string
  init?: string
  kernel?: string
  pending: boolean
  boundary?: EnvBoundary
  components?: EnvComponent[]
}

export type StatusTone = 'ok' | 'off' | 'unknown'

const STATUS: Record<string, { label: string; tone: StatusTone }> = {
  running: { label: '运行', tone: 'ok' },
  stopped: { label: '停止', tone: 'off' },
  enabled: { label: '启用', tone: 'ok' },
  disabled: { label: '未启用', tone: 'off' },
  unknown: { label: '未知', tone: 'unknown' },
}

/** 条目状态映射。没见过的值原样显示，灯按未知处理。 */
export function statusInfo(status: unknown): { label: string; tone: StatusTone } {
  if (typeof status === 'string' && STATUS[status]) return STATUS[status]
  const label = status === null || status === undefined || status === '' ? '未知' : String(status)
  return { label, tone: 'unknown' }
}

/** 超过 34 个字符截断加省略号。完整值放在 title 里由视图决定。 */
export function truncateVersion(version: unknown, limit = VERSION_LIMIT): string {
  const text = version === null || version === undefined ? '' : String(version)
  return text.length > limit ? text.slice(0, limit) + '…' : text
}

export function versionTitle(version: unknown, limit = VERSION_LIMIT): string | undefined {
  const text = version === null || version === undefined ? '' : String(version)
  return text.length > limit ? text : undefined
}

/** 已安装的组件与未安装的组件。两者在页面上的呈现完全不同。 */
export function splitComponents(components: EnvComponent[] | null | undefined): {
  present: EnvComponent[]
  absent: EnvComponent[]
} {
  const list = Array.isArray(components) ? components : []
  return {
    present: list.filter((component) => Boolean(component && component.present)),
    absent: list.filter((component) => !(component && component.present)),
  }
}

export interface PresentGroup {
  id: 'managed' | 'unmanaged'
  label: string
  components: EnvComponent[]
}

/** 已安装组件按归属分成两类；空组不出现。 */
export function presentGroups(components: EnvComponent[] | null | undefined): PresentGroup[] {
  const { present } = splitComponents(components)
  return [
    { id: 'managed' as const, label: '已纳管', components: present.filter((component) => component.managed) },
    { id: 'unmanaged' as const, label: '未纳管', components: present.filter((component) => !component.managed) },
  ].filter((group) => group.components.length > 0)
}

/** 条目最多显示 12 条，其余只给计数。 */
export function itemWindow(items: EnvComponentItem[] | null | undefined): {
  shown: EnvComponentItem[]
  more: number
} {
  const list = Array.isArray(items) ? items : []
  return {
    shown: list.slice(0, ITEM_LIMIT),
    more: Math.max(0, list.length - ITEM_LIMIT),
  }
}

/** 归属标签只对已安装的组件有意义。 */
export function ownershipInfo(component: Pick<EnvComponent, 'managed'> | null | undefined): {
  label: string
  tone: 'ok' | 'neutral'
} {
  return component && component.managed
    ? { label: 'ZaoBot 纳管', tone: 'ok' }
    : { label: '宿主管理', tone: 'neutral' }
}

/** 后端目前只支持纳管 nginx；未安装的组件不能点。 */
export function canManage(component: Pick<EnvComponent, 'present' | 'kind'> | null | undefined): boolean {
  return Boolean(component && component.present && component.kind === 'nginx')
}

/* ============================================================
 * 文件页直达入口
 * ============================================================ */

/** Docker 的固定配置路径；环境快照没有 main_config，按发行版惯例给出。 */
export const DOCKER_CONFIG_ROOT = '/etc/docker'
export const DOCKER_DAEMON_CONFIG = '/etc/docker/daemon.json'

export interface FileLink {
  label: string
  href: string
}

/** 路径值里的斜杠保留为字面量，其余字符正常转义；生成的 URL 人可读。 */
function encodePathValue(value: string): string {
  return encodeURIComponent(value).replace(/%2F/gi, '/')
}

function parentOf(path: string): string {
  const cut = path.lastIndexOf('/')
  return cut <= 0 ? '/' : path.slice(0, cut)
}

/** 文件页直达地址：`path` 是要列出的目录，`edit` 是可选的绝对文件路径。 */
export function filesHref(path: string, edit?: string | null): string {
  const dir = path.startsWith('/') ? path : '/' + path
  const base = '/files?path=' + encodePathValue(dir)
  return edit && edit.startsWith('/')
    ? base + '&edit=' + encodePathValue(edit)
    : base
}

/**
 * 组件卡片上的文件页入口。只给 nginx 与 docker：
 * - nginx 有 main_config / site_dir 时才出现（宿主管理也能手动编辑）；
 * - docker 按固定路径给出 daemon.json 与配置目录，文件不存在时由文件页报错。
 * 入口只是导航，不在这里写任何文件。
 */
export function componentFileLinks(
  component:
    | Pick<EnvComponent, 'kind' | 'config_root' | 'main_config' | 'site_dir'>
    | null
    | undefined,
): FileLink[] {
  if (!component) return []
  if (component.kind === 'nginx') {
    const links: FileLink[] = []
    if (component.main_config && component.main_config.startsWith('/')) {
      const dir = component.config_root && component.config_root.startsWith('/')
        ? component.config_root
        : parentOf(component.main_config)
      links.push({ label: '打开主配置', href: filesHref(dir, component.main_config) })
    }
    if (component.site_dir && component.site_dir.startsWith('/')) {
      links.push({ label: '打开站点目录', href: filesHref(component.site_dir) })
    }
    return links
  }
  if (component.kind === 'docker') {
    return [
      { label: '打开 daemon.json', href: filesHref(DOCKER_CONFIG_ROOT, DOCKER_DAEMON_CONFIG) },
      { label: '打开 Docker 配置目录', href: filesHref(DOCKER_CONFIG_ROOT) },
    ]
  }
  return []
}

/** 错误保留换行。后端会把要照着操作的命令放在第二行。 */
export function failureText(error: unknown): string {
  if (!error) return ''
  const source = error as { message?: unknown; hint?: unknown }
  const message = typeof source.message === 'string'
    ? source.message
    : error instanceof Error
      ? error.message
      : String(error)
  return typeof source.hint === 'string' && source.hint ? message + '\n' + source.hint : message
}

/** 后端可识别的「主配置缺少 include conf.d」文案；只有这种失败才提供自动补 include 的入口。 */
export function isMissingIncludeError(error: unknown): boolean {
  return failureText(error).includes('include conf.d')
}

/** 自动补 include 入口的完整条件：nginx、尚未纳管、最近一次是纳管失败、且错误是缺 include。 */
export function canFixInclude(
  component: Pick<EnvComponent, 'kind' | 'managed'> | null | undefined,
  failure: { action?: string; error?: unknown } | null | undefined,
): boolean {
  return Boolean(
    component
    && component.kind === 'nginx'
    && !component.managed
    && failure
    && failure.action === 'adopt'
    && isMissingIncludeError(failure.error),
  )
}

/** 纳管的确认框文案（逐条说明会发生什么）。 */
export function adoptDialog(component: Pick<EnvComponent, 'label' | 'config_root'> | null | undefined) {
  const label = component && component.label ? component.label : ''
  const configRoot = component && component.config_root ? component.config_root : ''
  return {
    tone: 'default' as const,
    title: '纳管 ' + label,
    body: [
      '只做一件事：新增一个 include 文件（' + configRoot + '/conf.d/00-zaobot.conf），不改动 nginx.conf 的任何一行。',
      '写完立刻 nginx -t，不通过就自动撤回。',
      '站点文件会写在面板自己的数据目录里，与系统原有的站点物理隔离。',
    ],
    confirmLabel: '纳管',
  }
}

/** 解除纳管的确认框：危险操作，说明会删什么、不会删什么。 */
export function releaseDialog(component: Pick<EnvComponent, 'label'> | null | undefined) {
  const label = component && component.label ? component.label : ''
  return {
    tone: 'danger' as const,
    title: '解除对 ' + label + ' 的纳管？',
    body: [
      '会删除 include 文件，之后剧本不能再往面板的站点目录写。',
      '已有的站点文件会保留，不会删任何东西。',
    ],
    confirmLabel: '解除纳管',
  }
}

export function writablePaths(snapshot: EnvSnapshot | null | undefined): string[] {
  const paths = snapshot && snapshot.boundary ? snapshot.boundary.writable : []
  return Array.isArray(paths) ? paths : []
}

export function blockedPaths(snapshot: EnvSnapshot | null | undefined): string[] {
  const paths = snapshot && snapshot.boundary ? snapshot.boundary.blocked : []
  return Array.isArray(paths) ? paths : []
}

export function componentsOf(snapshot: EnvSnapshot | null | undefined): EnvComponent[] {
  return snapshot && Array.isArray(snapshot.components) ? snapshot.components : []
}

export function scanSubtitle(scanning: boolean): string {
  return scanning
    ? '正在扫描：读配置、问版本、看服务状态…'
    : '面板启动时自动扫描并接管 nginx；这里查看归属与自动接管结果'
}

/** 「扫描完成：发现 3 个组件（已纳管 1 个）」。 */
export function scanSummary(snapshot: EnvSnapshot | null | undefined): string {
  const components = componentsOf(snapshot)
  const present = components.filter((component) => component.present)
  const managed = present.filter((component) => component.managed).length
  return '扫描完成：发现 ' + present.length + ' 个组件' + (managed ? '（已纳管 ' + managed + ' 个）' : '')
}

export function pendingHint(): string {
  return '环境探测还在进行，写入边界尚未确定。此刻所有写操作都会被拒绝。完成后这里会自动刷新，不需要手动重扫。'
}

function pad2(value: number): string {
  return String(value).padStart(2, '0')
}

/** 本地时区的绝对时间（秒级时间戳）。 */
export function formatTimestamp(ts: number | null | undefined): string {
  const value = Number(ts)
  if (!Number.isFinite(value) || value <= 0) return '—'
  const date = new Date(value * 1000)
  return (
    date.getFullYear() + '-' + pad2(date.getMonth() + 1) + '-' + pad2(date.getDate())
    + ' ' + pad2(date.getHours()) + ':' + pad2(date.getMinutes()) + ':' + pad2(date.getSeconds())
  )
}

/* ============================================================
 * 查询与动作
 * ============================================================ */

export const ENV_QUERY_KEY = ['env'] as const

export function useEnvSnapshot() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ENV_QUERY_KEY,
    queryFn: () => api.get<EnvSnapshot>('/env', ENV_LONG_REQUEST),
    enabled: status === 'authed',
    refetchInterval: (query) => (query.state.data?.pending ? PENDING_POLL_MS : false),
    refetchIntervalInBackground: false,
  })
}

/** 重新扫描：响应与 GET /env 同形，成功后直接替换缓存；失败保留旧数据。 */
export function useRescanEnv() {
  const { api } = useServices()
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: () => api.post<EnvSnapshot>('/env/scan', undefined, ENV_LONG_REQUEST),
    onSuccess: (data) => {
      queryClient.setQueryData(ENV_QUERY_KEY, data)
    },
  })
}

export interface AdoptOptions {
  /** nginx.conf 缺少 include conf.d/*.conf 时：备份、在 http 块插入 include、nginx -t，
   *  失败自动还原，成功后继续纳管。密码只沿调用栈传递，不放进 React 状态/URL/日志。 */
  fixInclude?: boolean
  /** 当前密码；fixInclude 路径后端要求必填。 */
  password?: string
}

/** 普通纳管传 kind 字符串；自动补 include 时传带选项的对象。 */
export type AdoptInput = string | ({ kind: string } & AdoptOptions)

/** /env/adopt 请求体：后端 deny_unknown_fields，未设置的键绝不出现。 */
export function adoptRequestBody(input: AdoptInput): Record<string, unknown> {
  if (typeof input === 'string') return { kind: input }
  const body: Record<string, unknown> = { kind: input.kind }
  if (input.fixInclude) body.fix_include = true
  if (input.password != null) body.password = input.password
  return body
}

export function useAdoptComponent() {
  const { api } = useServices()
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (input: AdoptInput) =>
      api.post<EnvSnapshot>('/env/adopt', adoptRequestBody(input), ENV_LONG_REQUEST),
    onSuccess: (data) => {
      queryClient.setQueryData(ENV_QUERY_KEY, data)
    },
  })
}

export function useReleaseComponent() {
  const { api } = useServices()
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (kind: string) => api.post<EnvSnapshot>('/env/release', { kind }, ENV_LONG_REQUEST),
    onSuccess: (data) => {
      queryClient.setQueryData(ENV_QUERY_KEY, data)
    },
  })
}