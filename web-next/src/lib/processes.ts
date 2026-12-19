/* 进程与资源只读页的数据层（M22-03 / M22-04）。
 *
 * 数据只来自一个只读接口：
 *   GET /processes?sort=cpu|mem|pid|name&limit=100&name_contains=
 *
 * 本文件只做只读查询、类型与格式化；受控动作（terminate/kill/renice）在
 * `lib/process-actions.ts`，真实执行只走 `runs.dryThenRun`（playbooks），
 * 这里没有 kill / renice / signal 的请求函数，也没有任何 `/processes` 写。
 *
 * 分层：lib 不得 import components/pages（v2 guards）。这里只依赖
 * `@/lib/*` 与 hooks。
 */

import { useCallback } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

/** 列表 10 秒一轮，仅页面可见时。 */
export const PROCESS_POLL_MS = 10_000
/** 页面默认请求条数（后端允许到 500，工具一次最多 200）。 */
export const PROCESS_LIMIT = 100
/** 名称过滤的最大字符数，与后端一致。 */
export const PROCESS_NAME_MAX = 64
/** 命令行在列表里的显示上限；完整值放在 title 里。 */
export const PROCESS_CMD_DISPLAY_CHARS = 120

export type ProcessSort = 'cpu' | 'mem' | 'pid' | 'name'
export type ProcessSortDirection = 'asc' | 'desc'

export function normalizeSortDirection(value: unknown): ProcessSortDirection {
  return value === 'asc' ? 'asc' : 'desc'
}

export const PROCESS_SORTS: ReadonlyArray<{ id: ProcessSort; label: string }> = [
  { id: 'cpu', label: 'CPU' },
  { id: 'mem', label: '内存' },
  { id: 'pid', label: 'PID' },
  { id: 'name', label: '名称' },
]

export interface ProcessItem {
  pid?: number
  name?: string
  cpu_percent?: number
  /** 后端按 rss_bytes / total_memory_bytes 计算，0.1 精度。 */
  mem_percent?: number
  rss_bytes?: number
  run_time_secs?: number
  cmd?: string
  /** 以下身份/保护字段由 M22-04 的 `/api/processes` 补充，来自同一份 /proc stat。 */
  comm?: string | null
  start_ticks?: number | null
  start_time?: number | null
  state?: string | null
  protected?: boolean
  protected_reason?: string | null
  actions_available?: string[]
  actions_reason?: string | null
}

export interface ProcessListResponse {
  total_processes?: number
  returned?: number
  total_memory_bytes?: number
  items?: ProcessItem[]
}

export const PROCESS_QUERY_KEYS = {
  list: (sort: ProcessSort, nameContains: string) =>
    ['processes', 'list', sort, nameContains] as const,
}

export function normalizeSort(value: unknown): ProcessSort {
  return value === 'mem' || value === 'pid' || value === 'name' ? value : 'cpu'
}

/** 过滤串按字符截断到 64；空白视为不过滤。 */
export function normalizeNameContains(value: unknown): string {
  const text = value === null || value === undefined ? '' : String(value)
  const chars = [...text.trim()]
  return chars.length > PROCESS_NAME_MAX
    ? chars.slice(0, PROCESS_NAME_MAX).join('')
    : chars.join('')
}

function numberOr(value: unknown, fallback = 0): number {
  const n = Number(value)
  return Number.isFinite(n) ? n : fallback
}

function nameKey(item: ProcessItem | null | undefined): string {
  return String(item?.name ?? '').toLowerCase()
}

function primaryProcessValue(item: ProcessItem | null | undefined, sort: ProcessSort): number | string {
  if (sort === 'mem') return numberOr(item?.rss_bytes)
  if (sort === 'pid') return numberOr(item?.pid)
  if (sort === 'name') return nameKey(item)
  return numberOr(item?.cpu_percent)
}

/** 与后端一致的主键比较；同值 tie-break 交给 sortProcesses，便于方向只作用于主键。 */
export function compareProcesses(
  a: ProcessItem | null | undefined,
  b: ProcessItem | null | undefined,
  sort: ProcessSort,
): number {
  const valueA = primaryProcessValue(a, sort)
  const valueB = primaryProcessValue(b, sort)
  const pidA = numberOr(a?.pid)
  const pidB = numberOr(b?.pid)
  if (sort === 'pid') return pidA - pidB
  const primary = typeof valueA === 'string'
    ? valueA.localeCompare(valueB as string)
    : (valueB as number) - (valueA as number)
  return primary || pidA - pidB
}

/**
 * 返回新数组，不修改接口数据。
 * 默认沿用后端口径（CPU/MEM 降序，PID/名称升序）；显式方向可覆盖默认值。
 * 主键同值时仍按 PID 升序，反向排序也不会打乱同值记录。
 */
export function sortProcesses(
  items: ProcessItem[] | null | undefined,
  sort: ProcessSort,
  direction: ProcessSortDirection = sort === 'cpu' || sort === 'mem' ? 'desc' : 'asc',
): ProcessItem[] {
  const multiplier = direction === 'asc' ? 1 : -1
  return [...(Array.isArray(items) ? items : [])].sort((a, b) => {
    const valueA = primaryProcessValue(a, sort)
    const valueB = primaryProcessValue(b, sort)
    if (valueA !== valueB) {
      const primary = typeof valueA === 'string'
        ? valueA.localeCompare(valueB as string)
        : (valueA as number) - (valueB as number)
      return primary * multiplier
    }
    // 主键同值始终按 PID 升序；反向只翻转主键，不制造同值抖动。
    return numberOr(a?.pid) - numberOr(b?.pid)
  })
}

/** 表头排序状态的 accessibility 文案。 */
export function processSortAriaLabel(
  label: string,
  active: boolean,
  direction: ProcessSortDirection,
): string {
  if (!active) return label + '，点击排序'
  return label + '，当前' + (direction === 'asc' ? '升序' : '降序') + '，点击切换'
}

/** CPU% 保留 1 位；不设上限（多核机器上可以超过 100）。 */
export function formatCpuPercent(value: unknown): string {
  const n = Number(value)
  if (!Number.isFinite(n)) return '—'
  return Math.max(0, n).toFixed(1) + '%'
}

/** MEM% 保留 1 位并夹在 0–100（后端口径是 RSS / 总内存）。 */
export function formatMemPercent(value: unknown): string {
  const n = Number(value)
  if (!Number.isFinite(n)) return '—'
  return Math.max(0, Math.min(100, n)).toFixed(1) + '%'
}

/** RSS / 内存总量的可读单位；0 或非法值写 `0 B`。 */
export function formatBytes(value: unknown): string {
  const n = Number(value)
  if (!Number.isFinite(n) || n <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB']
  let size = n
  let index = 0
  while (size >= 1024 && index < units.length - 1) {
    size /= 1024
    index += 1
  }
  return index === 0 ? Math.round(size) + ' B' : size.toFixed(1) + ' ' + units[index]
}

/**
 * 运行时长：秒 → 「45 秒」「12 分 3 秒」「3 小时 5 分」「2 天 4 小时」。
 * 天数以上不再显示秒，避免长进程的数字过长。
 */
export function formatRunTime(value: unknown): string {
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

/** 命令行按字符截断；完整值由调用方放进 title。 */
export function compactCommand(value: unknown, limit = PROCESS_CMD_DISPLAY_CHARS): string {
  const text = value === null || value === undefined ? '' : String(value)
  const chars = [...text]
  return chars.length > limit ? chars.slice(0, limit).join('') + '…' : text
}

/**
 * 启动时间（epoch 秒）→ `YYYY-MM-DD HH:MM:SS UTC`。
 * 固定 UTC，避免同一台机器上页面与报告因时区显示不一致；非法值给 `—`。
 */
export function formatStartTime(value: unknown): string {
  const n = Number(value)
  if (!Number.isFinite(n) || n <= 0) return '—'
  const date = new Date(n * 1000)
  if (Number.isNaN(date.getTime())) return '—'
  return date.toISOString().replace('T', ' ').slice(0, 19) + ' UTC'
}

/** 列表里显示的命令：空命令给一个可读占位。 */
export function commandText(value: unknown): string {
  const text = compactCommand(value)
  return text.length > 0 ? text : '—'
}

/** 后端返回的总内存；缺失或非法按 0（此时 MEM% 也是 0）。 */
export function totalMemoryBytes(data: ProcessListResponse | null | undefined): number {
  return Math.max(0, numberOr(data?.total_memory_bytes))
}

/* ---------- 查询钩子 ---------- */

export function useProcessList(sort: ProcessSort, nameContains: string) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(PROCESS_POLL_MS)
  const needle = normalizeNameContains(nameContains)
  const query = useQuery({
    queryKey: PROCESS_QUERY_KEYS.list(sort, needle),
    queryFn: () =>
      api.get<ProcessListResponse>('/processes', {
        query: {
          sort,
          limit: PROCESS_LIMIT,
          ...(needle ? { name_contains: needle } : {}),
        },
      }),
    enabled: status === 'authed',
    refetchInterval: interval,
    placeholderData: keepPreviousData,
    staleTime: 0,
    retry: false,
  })
  useVisibilityRefetch(useCallback(() => {
    void query.refetch()
  }, [query.refetch]))
  return query
}
