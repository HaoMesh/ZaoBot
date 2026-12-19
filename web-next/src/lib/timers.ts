/* 定时任务 / 定时器只读页的数据层（M22-08）。
 *
 * 数据只来自一个只读接口：
 *   GET /timers
 *
 * 后端不接受查询参数；搜索、过滤与排序全部在前端完成。本文件只做只读查询、
 * 类型与格式化，**没有**创建 / 修改 / 删除 cron、启停 systemd timer 或立即
 * 执行的请求函数，也不生成任何 `/timers` 写请求。
 *
 * 分层：lib 不得 import components/pages（v2 guards）。这里只依赖
 * `@/lib/*` 与 hooks。
 */

import { useCallback } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

/** 整页 30 秒一轮，仅页面可见时。 */
export const TIMERS_POLL_MS = 30_000
/** 后端命令展示上限（字符）；用于界面提示，不参与请求。 */
export const COMMAND_DISPLAY_LIMIT = 400

export type TimerFilter = 'all' | 'scheduled' | 'unscheduled'
export type TimerSort = 'unit' | 'next'
export type CronFilter = 'all' | 'system' | 'cron.d' | 'user' | 'run-parts'
export type CronSort = 'source' | 'path' | 'schedule'

export const TIMER_FILTERS: ReadonlyArray<{ id: TimerFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'scheduled', label: '有计划' },
  { id: 'unscheduled', label: '无计划' },
]

export const TIMER_SORTS: ReadonlyArray<{ id: TimerSort; label: string }> = [
  { id: 'unit', label: 'unit' },
  { id: 'next', label: '下次' },
]

export const CRON_FILTERS: ReadonlyArray<{ id: CronFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'system', label: '系统' },
  { id: 'cron.d', label: 'cron.d' },
  { id: 'user', label: '用户' },
  { id: 'run-parts', label: 'run-parts' },
]

export const CRON_SORTS: ReadonlyArray<{ id: CronSort; label: string }> = [
  { id: 'source', label: '来源' },
  { id: 'path', label: '路径' },
  { id: 'schedule', label: '计划' },
]

export interface SystemdTimer {
  /** 恒为 `systemd`；用于和 cron 区分。 */
  source?: string | null
  unit?: string | null
  activates?: string | null
  next?: string | null
  last?: string | null
  left?: string | null
  passed?: string | null
}

export interface CronEntry {
  /** `system` / `cron.d` / `user` / `run-parts`。 */
  source?: string | null
  /** `crontab`（cron 文件里的记录）或 `script`（run-parts 脚本）。 */
  kind?: string | null
  path?: string | null
  /** 5 段 cron 或 `@daily` / `@reboot` 等宏，原样展示。 */
  schedule?: string | null
  /** 系统文件 / cron.d 的 user 列；用户 crontab 为 null。 */
  user?: string | null
  /** 后端已脱敏并截断到 400 字符的命令；脚本为 null。 */
  command?: string | null
  /** run-parts 周期：hourly / daily / weekly / monthly。 */
  period?: string | null
  /** run-parts 脚本文件名。 */
  name?: string | null
  /** run-parts 脚本 mode（八进制）。 */
  mode?: string | null
  executable?: boolean | null
  /** cron 文件没有启用位；恒为 null，不伪造 true / false。 */
  enabled?: boolean | null
}

export interface TimersResponse {
  /** null = systemctl 不可用 / 非 systemd，不伪造空列表。 */
  timers?: SystemdTimer[] | null
  /** null = 没有任何可读 cron 来源，不伪造空列表。 */
  cron?: CronEntry[] | null
  /** 各块不可用的原因，键为 timers / cron。 */
  notes?: Record<string, string> | null
  /** 后端跳过的无法解析 / 超长行数。 */
  skipped?: number | null
  /** 后端因大小上限截断的文件或行数。 */
  truncated?: number | null
}

export const TIMERS_QUERY_KEYS = {
  view: () => ['timers', 'view'] as const,
}

function textOf(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

function numberOrNull(value: unknown): number | null {
  if (value === null || value === undefined || value === '') return null
  const n = Number(value)
  return Number.isFinite(n) ? n : null
}

function intOrNull(value: unknown): number | null {
  const n = numberOrNull(value)
  return n === null ? null : Math.trunc(n)
}

function isNa(value: string): boolean {
  return value.toLowerCase() === 'n/a'
}

export function normalizeTimerFilter(value: unknown): TimerFilter {
  return value === 'scheduled' || value === 'unscheduled' ? value : 'all'
}

export function normalizeTimerSort(value: unknown): TimerSort {
  return value === 'next' ? 'next' : 'unit'
}

export function normalizeCronFilter(value: unknown): CronFilter {
  return value === 'system' || value === 'cron.d' || value === 'user' || value === 'run-parts'
    ? value
    : 'all'
}

export function normalizeCronSort(value: unknown): CronSort {
  return value === 'path' || value === 'schedule' ? value : 'source'
}

/* ---------- systemd timers ---------- */

export function timerUnit(item: SystemdTimer | null | undefined): string {
  return textOf(item?.unit)
}

export function timerNext(item: SystemdTimer | null | undefined): string {
  return textOf(item?.next)
}

/** 有计划 = next 是具体时间，不是 `n/a` / 空。 */
export function timerIsScheduled(item: SystemdTimer | null | undefined): boolean {
  const next = timerNext(item)
  return next.length > 0 && !isNa(next)
}

export function formatTimerUnit(item: SystemdTimer | null | undefined): string {
  return timerUnit(item) || '—'
}

export function formatTimerActivates(item: SystemdTimer | null | undefined): string {
  return textOf(item?.activates) || '—'
}

/** next 原样展示；`n/a` = 没有下次触发，不编造时间。 */
export function formatTimerNext(item: SystemdTimer | null | undefined): string {
  const next = timerNext(item)
  if (!next) return '—'
  return isNa(next) ? '无计划' : next
}

/** last 原样展示；`n/a` = 从未运行，不编造时间。 */
export function formatTimerLast(item: SystemdTimer | null | undefined): string {
  const last = textOf(item?.last)
  if (!last) return '—'
  return isNa(last) ? '从未运行' : last
}

/** left / passed 是 systemctl 的原始时长文本（`1h 23min left`）。 */
export function formatTimerLeft(item: SystemdTimer | null | undefined): string {
  const left = textOf(item?.left)
  return !left || isNa(left) ? '—' : left
}

export function formatTimerPassed(item: SystemdTimer | null | undefined): string {
  const passed = textOf(item?.passed)
  return !passed || isNa(passed) ? '—' : passed
}

/**
 * systemctl 时间原文压缩成 `2024-01-03 00:00`（保留年份，跨年不会歧义）。
 * 只识别 `Wed 2024-01-03 00:00:00 UTC` / `Sat 2026-11-28 21:30:08 CST`
 * 这类文本；`n/a` / 空返回空串，其它未知格式原样返回。调用方用 title 保留原文。
 */
export function formatTimerWhen(value: unknown): string {
  const text = textOf(value)
  if (!text || isNa(text)) return ''
  const match = /^(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun)\s+(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2}):\d{2}(?:\s+\S+)?$/.exec(text)
  return match ? match[1] + ' ' + match[2] : text
}

export function matchesTimerFilter(
  item: SystemdTimer | null | undefined,
  filter: TimerFilter,
): boolean {
  switch (filter) {
    case 'scheduled':
      return timerIsScheduled(item)
    case 'unscheduled':
      return !timerIsScheduled(item)
    default:
      return true
  }
}

/** 返回新数组，不修改接口数据。 */
export function filterTimers(
  items: SystemdTimer[] | null | undefined,
  filter: TimerFilter,
): SystemdTimer[] {
  const list = Array.isArray(items) ? items : []
  return filter === 'all' ? [...list] : list.filter((item) => matchesTimerFilter(item, filter))
}

/** 确定性的码点顺序，避免不同 locale 下排序漂移。 */
function compareText(a: string, b: string): number {
  if (a < b) return -1
  if (a > b) return 1
  return 0
}

/** 有计划排前面；同为 n/a 时按 unit。 */
export function compareTimers(
  a: SystemdTimer | null | undefined,
  b: SystemdTimer | null | undefined,
  sort: TimerSort,
): number {
  const byUnit = compareText(timerUnit(a), timerUnit(b))
  if (sort === 'next') {
    const rankA = timerIsScheduled(a) ? 0 : 1
    const rankB = timerIsScheduled(b) ? 0 : 1
    return rankA - rankB || compareText(timerNext(a), timerNext(b)) || byUnit
  }
  return byUnit
}

/** 返回新数组，不修改接口数据。 */
export function sortTimers(
  items: SystemdTimer[] | null | undefined,
  sort: TimerSort,
): SystemdTimer[] {
  return (Array.isArray(items) ? [...items] : []).sort((a, b) => compareTimers(a, b, sort))
}

export function searchTimers(
  items: SystemdTimer[] | null | undefined,
  query: string,
): SystemdTimer[] {
  const list = Array.isArray(items) ? items : []
  const needle = textOf(query).toLowerCase()
  if (!needle) return [...list]
  return list.filter((item) => {
    const haystack = [
      timerUnit(item),
      formatTimerActivates(item),
      formatTimerNext(item),
      formatTimerLast(item),
      formatTimerLeft(item),
      formatTimerPassed(item),
      textOf(item?.source),
    ]
      .join('\n')
      .toLowerCase()
    return haystack.includes(needle)
  })
}

export function totalTimers(data: TimersResponse | null | undefined): number {
  return Array.isArray(data?.timers) ? data.timers.length : 0
}

/* ---------- cron ---------- */

export function cronSource(item: CronEntry | null | undefined): string {
  return textOf(item?.source)
}

export function cronPath(item: CronEntry | null | undefined): string {
  return textOf(item?.path)
}

export function cronIsScript(item: CronEntry | null | undefined): boolean {
  return textOf(item?.kind) === 'script'
}

export function cronSourceLabel(source: unknown): string {
  switch (textOf(source)) {
    case 'system':
      return '系统 crontab'
    case 'cron.d':
      return 'cron.d'
    case 'user':
      return '用户 crontab'
    case 'run-parts':
      return 'run-parts'
    default:
      return textOf(source) || '未知来源'
  }
}

export function cronPeriodLabel(period: unknown): string {
  switch (textOf(period)) {
    case 'hourly':
      return '每小时'
    case 'daily':
      return '每天'
    case 'weekly':
      return '每周'
    case 'monthly':
      return '每月'
    default:
      return textOf(period) || '—'
  }
}

/** `@daily` / `@reboot` / 5 段式原样展示，不计算下次触发时间。 */
export function formatCronSchedule(item: CronEntry | null | undefined): string {
  return textOf(item?.schedule) || '—'
}

/** 系统文件 / cron.d 显示 user 列；用户 crontab 标明文件属主。 */
export function formatCronUser(item: CronEntry | null | undefined): string {
  const user = textOf(item?.user)
  if (user) return user
  return cronSource(item) === 'user' ? '文件属主' : '—'
}

/** 后端已脱敏；这里只负责空值说明，**不做第二次脱敏**。 */
export function formatCronCommand(item: CronEntry | null | undefined): string {
  if (cronIsScript(item)) return '不读取脚本内容'
  return textOf(item?.command) || '—'
}

export function formatCronPeriod(item: CronEntry | null | undefined): string {
  return cronPeriodLabel(item?.period)
}

export function formatCronMode(item: CronEntry | null | undefined): string {
  return textOf(item?.mode) || '—'
}

export function formatCronExecutable(item: CronEntry | null | undefined): string {
  if (item?.executable === true) return '可执行'
  if (item?.executable === false) return '不可执行'
  return '—'
}

export function formatCronName(item: CronEntry | null | undefined): string {
  return textOf(item?.name) || '—'
}

export function matchesCronFilter(
  item: CronEntry | null | undefined,
  filter: CronFilter,
): boolean {
  return filter === 'all' || cronSource(item) === filter
}

/** 返回新数组，不修改接口数据。 */
export function filterCron(
  items: CronEntry[] | null | undefined,
  filter: CronFilter,
): CronEntry[] {
  const list = Array.isArray(items) ? items : []
  return filter === 'all' ? [...list] : list.filter((item) => matchesCronFilter(item, filter))
}

function cronSourceRank(source: string): number {
  switch (source) {
    case 'system':
      return 0
    case 'cron.d':
      return 1
    case 'user':
      return 2
    case 'run-parts':
      return 3
    default:
      return 4
  }
}

export function compareCron(
  a: CronEntry | null | undefined,
  b: CronEntry | null | undefined,
  sort: CronSort,
): number {
  const byPath = compareText(cronPath(a), cronPath(b))
  const bySource = cronSourceRank(cronSource(a)) - cronSourceRank(cronSource(b))
  const bySchedule = compareText(textOf(a?.schedule), textOf(b?.schedule))
  switch (sort) {
    case 'path':
      return byPath || bySource
    case 'schedule':
      return bySchedule || bySource || byPath
    default:
      return bySource || byPath
  }
}

/** 返回新数组，不修改接口数据。 */
export function sortCron(items: CronEntry[] | null | undefined, sort: CronSort): CronEntry[] {
  return (Array.isArray(items) ? [...items] : []).sort((a, b) => compareCron(a, b, sort))
}

export function searchCron(
  items: CronEntry[] | null | undefined,
  query: string,
): CronEntry[] {
  const list = Array.isArray(items) ? items : []
  const needle = textOf(query).toLowerCase()
  if (!needle) return [...list]
  return list.filter((item) => {
    const haystack = [
      cronPath(item),
      formatCronName(item),
      cronSourceLabel(item?.source),
      formatCronSchedule(item),
      formatCronPeriod(item),
      formatCronUser(item),
      formatCronCommand(item),
      formatCronMode(item),
    ]
      .join('\n')
      .toLowerCase()
    return haystack.includes(needle)
  })
}

export function totalCron(data: TimersResponse | null | undefined): number {
  return Array.isArray(data?.cron) ? data.cron.length : 0
}

/* ---------- 计数、说明与查询钩子 ---------- */

/** 顶层 notes 的某个块；空串表示没有说明。 */
export function blockNote(
  data: TimersResponse | null | undefined,
  block: 'timers' | 'cron',
): string {
  const value = data?.notes && typeof data.notes === 'object' ? data.notes[block] : undefined
  return textOf(value)
}

export function skippedTotal(data: TimersResponse | null | undefined): number {
  const n = intOrNull(data?.skipped)
  return n !== null && n > 0 ? n : 0
}

export function truncatedTotal(data: TimersResponse | null | undefined): number {
  const n = intOrNull(data?.truncated)
  return n !== null && n > 0 ? n : 0
}

export function useTimers(enabled = true) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(TIMERS_POLL_MS)
  const query = useQuery({
    queryKey: TIMERS_QUERY_KEYS.view(),
    queryFn: () => api.get<TimersResponse>('/timers'),
    enabled: enabled && status === 'authed',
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

export type TimersQuery = ReturnType<typeof useTimers>
