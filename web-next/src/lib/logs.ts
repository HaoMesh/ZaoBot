/* 日志页签数据层（F-06c）：来源分组、tail 查询与 5 秒可见轮询。
 *
 * 判据来自 v1 `crates/server/web/js/pages/security/logs.js` 与 store.js：
 * 1. 来源只认 GET /api/logs/sources 的 id，前端不拼文件路径；
 * 2. 空过滤与「全部」级别不写进查询串；filter 超过 200 字符由后端 400；
 * 3. tail 按 (source, lines, filter, level) 建 query key，切来源时旧响应
 *    属于旧 key，绝不会覆盖新来源；同一 key 的刷新交给 TanStack 取消旧请求；
 * 4. 自动刷新只在「页签可见 + 页面可见 + 开关打开」时排 5 秒；
 * 5. 下载走 /logs/download（单次上限 5 MB），失败由调用方 toast。 */

import { useCallback } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

export const LOG_DEFAULT_LINES = '200'
export const LOG_FILTER_MAX = 200
export const LOG_FILTER_DEBOUNCE_MS = 300
export const LOG_AUTO_REFRESH_MS = 5000

export const LOG_LINE_OPTIONS = [
  { value: '200', label: '200 行' },
  { value: '500', label: '500 行' },
  { value: '1000', label: '1000 行' },
] as const

export const LOG_LEVELS = [
  { value: 'all', label: '全部' },
  { value: 'error', label: '错误' },
  { value: 'warn', label: '警告' },
  { value: 'info', label: '信息' },
] as const

/** 固定分组顺序：空组也保留标题，布局不随这台机器装了哪些服务跳动。 */
export const LOG_SOURCE_GROUPS = [
  { id: 'zaobot', label: '面板' },
  { id: 'service', label: '系统服务' },
  { id: 'site', label: '站点' },
  { id: 'waf', label: 'WAF' },
] as const

export const LOG_LEVEL_HINT = '该来源没有级别字段，切换级别不会改变显示的行。'
export const LOG_EMPTY_TEXT = '这个来源还没有内容'
export const LOG_UNAVAILABLE_TITLE = '这个来源现在还读不到内容'
export const LOG_UNAVAILABLE_BODY = '服务没有运行，或日志文件还没有生成。'

/** 日志中心页签固定顺序；地址是 /logs?tab=<id>，默认 operation。 */
export const LOG_PAGE_TABS = [
  { id: 'operation', label: '操作日志' },
  { id: 'login', label: '登录日志' },
  { id: 'runtime', label: '运行日志' },
  { id: 'app', label: '应用日志' },
  { id: 'cron', label: '计划任务日志' },
] as const

export type LogPageTabId = (typeof LOG_PAGE_TABS)[number]['id']

export function normalizeLogPageTab(value: unknown): LogPageTabId {
  const text = String(value == null ? '' : value).toLowerCase()
  return LOG_PAGE_TABS.some((tab) => tab.id === text) ? (text as LogPageTabId) : 'operation'
}

/** 应用列表固定分组顺序：Docker 在前，系统服务在后。 */
export const APP_LOG_GROUPS = [
  { id: 'docker', label: 'Docker 容器' },
  { id: 'systemd', label: '系统服务' },
] as const

export type AppLogGroupId = (typeof APP_LOG_GROUPS)[number]['id']

export const JOURNAL_ALL_SOURCE = 'journal-all'
export const JOURNAL_CLEAR_CONFIRM = '清理系统日志'
export const JOURNAL_CLEAR_KEEP_DAYS = 7
export const JOURNAL_CLEAR_BODY =
  '只保留最近 7 天，影响所有 systemd 单元。更早的系统日志会被删除，不能恢复。'
export const APP_DOCKER_CLEAR_BODY = '清空容器日志会直接截断文件，不能恢复。'
export const APP_UNIT_CLEAR_NOTE =
  'journald 不支持按单元删除；请使用“清理系统日志”。'

export interface LogSource {
  id: string
  name?: string
  kind?: string
  available?: boolean
  note?: string
}

export interface LogSourcesResponse {
  items?: LogSource[]
}

/** 应用日志页签（/logs?tab=app）的列表项；id 可直接作为 tail 的 source。 */
export interface AppLogItem {
  id: string
  name?: string
  kind?: string
  state?: string
  description?: string
  available?: boolean
  clearable?: boolean
  note?: string
}

export interface AppLogsResponse {
  items?: AppLogItem[]
  docker?: { installed?: boolean; reason?: string | null } | null
  note?: string | null
}

export interface LogClearRequest {
  source: string
  confirm: string
  password: string
  keep_days?: number
}

export interface LogClearResult {
  ok?: boolean
  cleared_bytes?: number
  keep_days?: number
}

export interface LogTail {
  source?: string
  lines?: string[]
  truncated?: boolean
  available?: boolean
}

export type LogGroupId = (typeof LOG_SOURCE_GROUPS)[number]['id']

export function logSourceAvailable(item: LogSource | null | undefined): boolean {
  return Boolean(item && item.available !== false)
}

/**
 * 来源 id 是后端白名单的一部分：
 *   zaobot-audit / zaobot-login → 面板
 *   journal-* / fail2ban-log → 系统服务
 *   nginx-access:<domain> / nginx-error:<domain> → 站点
 *   waf-block → WAF
 * 未知 id 按 kind 兜底，绝不按 id 拼路径。
 */
export function logSourceGroup(item: LogSource | null | undefined): LogGroupId {
  const id = String((item && item.id) || '')
  if (id.startsWith('zaobot-')) return 'zaobot'
  if (id.startsWith('app-unit:') || id.startsWith('app-docker:')) return 'service'
  if (id.startsWith('journal-') || id === 'fail2ban-log') return 'service'
  if (id.startsWith('nginx-access:') || id.startsWith('nginx-error:')) return 'site'
  if (id === 'waf-block') return 'waf'
  const kind = item && item.kind
  if (kind === 'journal') return 'service'
  if (kind === 'db') return 'zaobot'
  return 'site'
}

export function groupLogSources(items: LogSource[] | null | undefined) {
  const list = Array.isArray(items) ? items.filter((item) => item && item.id) : []
  return LOG_SOURCE_GROUPS.map((group) => ({
    ...group,
    items: list.filter((item) => logSourceGroup(item) === group.id),
  }))
}

/** 默认选中第一个可用来源，优先面板审计；一个都不可用时返回 null。 */
export function defaultLogSourceId(items: LogSource[] | null | undefined): string | null {
  const list = Array.isArray(items) ? items : []
  const audit = list.find((item) => item && item.id === 'zaobot-audit' && logSourceAvailable(item))
  if (audit) return audit.id
  const first = list.find((item) => logSourceAvailable(item))
  return first ? first.id : null
}

/** 级别筛选只在后端标记 level_capable 的来源上生效。 */
export function logSourceLevelCapable(item: LogSource | null | undefined): boolean {
  const id = String((item && item.id) || '')
  return id.startsWith('journal-')
    || id.startsWith('app-unit:')
    || id.startsWith('nginx-error:')
    || id === 'fail2ban-log'
}

export function appLogKind(item: AppLogItem | null | undefined): AppLogGroupId {
  const id = String((item && item.id) || '')
  if ((item && item.kind) === 'docker' || id.startsWith('app-docker:')) return 'docker'
  return 'systemd'
}

/** 按 Docker / 系统服务分组；空组保留标题，布局不随机器装了哪些应用跳动。 */
export function groupAppLogs(items: AppLogItem[] | null | undefined) {
  const list = Array.isArray(items) ? items.filter((item) => item && item.id) : []
  return APP_LOG_GROUPS.map((group) => ({
    ...group,
    items: list.filter((item) => appLogKind(item) === group.id),
  }))
}

/** 应用列表搜索：名称、描述（以及 id 兜底）的子串，不区分大小写。 */
export function filterAppLogs(items: AppLogItem[] | null | undefined, query: unknown): AppLogItem[] {
  const list = Array.isArray(items) ? items.filter((item) => item && item.id) : []
  const needle = String(query == null ? '' : query).trim().toLowerCase()
  if (!needle) return list
  return list.filter((item) =>
    [item.name, item.description, item.id]
      .some((value) => String(value == null ? '' : value).toLowerCase().includes(needle)),
  )
}

/** 默认选中分组顺序里的第一个可用应用；一个都不可用时返回 null。 */
export function defaultAppLogId(items: AppLogItem[] | null | undefined): string | null {
  for (const group of groupAppLogs(items)) {
    const first = group.items.find((item) => logSourceAvailable(item))
    if (first) return first.id
  }
  return null
}

/** 容器名用于清空确认；后端 id 形如 app-docker:<name>，name 缺省时从 id 回退。 */
export function appLogConfirmText(item: AppLogItem | null | undefined): string {
  if (!item) return ''
  if (item.name) return item.name
  const id = String(item.id || '')
  return id.startsWith('app-docker:') ? id.slice('app-docker:'.length) : id
}

export function normalizeLogLines(value: unknown): string {
  const text = String(value == null ? '' : value)
  return LOG_LINE_OPTIONS.some((option) => option.value === text) ? text : LOG_DEFAULT_LINES
}

export function normalizeLogLevel(value: unknown): string {
  const text = String(value == null ? '' : value).toLowerCase()
  return LOG_LEVELS.some((level) => level.value === text) ? text : 'all'
}

/** 输入框原值（保留用户输入的空格，长度封顶 200）；请求时再 trim。 */
export function logFilterValue(value: unknown): string {
  return String(value == null ? '' : value).slice(0, LOG_FILTER_MAX)
}

/** 只把有意义的参数放进查询串：空过滤与「全部」级别不写。 */
export function logTailQuery(
  source: string,
  options: { lines?: unknown; filter?: unknown; level?: unknown } = {},
): Record<string, string | number> {
  const query: Record<string, string | number> = {
    source: String(source == null ? '' : source),
    lines: Number(normalizeLogLines(options.lines)),
  }
  const filter = logFilterValue(options.filter).trim()
  if (filter) query.filter = filter
  const level = normalizeLogLevel(options.level)
  if (level !== 'all') query.level = level
  return query
}

export function logDownloadPath(source: string): string {
  return '/logs/download?source=' + encodeURIComponent(String(source == null ? '' : source))
}

/** <a href> 用绝对路径；api 客户端自己加 /api 前缀。 */
export function logDownloadUrl(source: string): string {
  return '/api' + logDownloadPath(source)
}

/** `<a download>` 的建议文件名。斜杠与冒号不能出现在文件名里。 */
export function logDownloadName(source: string): string {
  const name = String(source == null ? 'logs' : source).replace(/[^\w.-]+/g, '_')
  return (name || 'logs') + '.log'
}

/* ============================================================
 * 查询钩子
 * ============================================================ */

export function useLogSources(active: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['logs', 'sources'],
    queryFn: () => api.get<LogSourcesResponse>('/logs/sources'),
    enabled: status === 'authed' && active,
    retry: false,
    staleTime: 15_000,
  })
}

/** 应用日志来源（所有 systemd 单元 + Docker 容器）。只在应用页签激活时请求。 */
export function useAppLogs(active: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['logs', 'apps'],
    queryFn: () => api.get<AppLogsResponse>('/logs/apps'),
    enabled: status === 'authed' && active,
    retry: false,
    staleTime: 15_000,
  })
}

export interface LogTailOptions {
  source: string
  lines: string
  filter: string
  level: string
  auto: boolean
  active: boolean
  enabled: boolean
}

/**
 * tail 查询。key 含来源与筛选；切来源时旧响应不会写进新 key。
 * 自动刷新与页面可见性合在一起：隐藏时 refetchInterval=false，
 * 恢复可见立即补拉一次（与 v1 useAutoRefresh 一致）。
 */
export function useLogTail(options: LogTailOptions) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(LOG_AUTO_REFRESH_MS)
  const query = useQuery({
    queryKey: ['logs', 'tail', options.source, options.lines, options.filter, options.level],
    queryFn: ({ signal }) =>
      api.get<LogTail>('/logs/tail', {
        query: logTailQuery(options.source, {
          lines: options.lines,
          filter: options.filter,
          level: options.level,
        }),
        signal,
      }),
    enabled: status === 'authed' && options.active && options.enabled && Boolean(options.source),
    retry: false,
    staleTime: 0,
    refetchInterval: options.auto ? interval : false,
  })

  const refetchIfVisible = useCallback(() => {
    if (options.active && options.auto) void query.refetch()
  }, [options.active, options.auto, query])
  useVisibilityRefetch(refetchIfVisible)

  return query
}