/* F-05 监控页的数据与视图模型。
 *
 * 功能对照 v1 `crates/server/web/js/pages/metrics/store.js`：四个范围、`?range=`、
 * 读数带、主图（CPU 平均/峰值、内存、磁盘）与负载图、空数据一句话、切范围保留旧图。
 * v2 新增「范围回声」：响应覆盖的范围与当前请求不一致（典型是 keepPreviousData
 * 还挂着旧图）或最后一个桶已经落后于 now 时，标注「旧数据」并给出实际覆盖区间。
 *
 * 接口形状见 `crates/server/src/routes_metric.rs`：
 *   { range, step_secs, since, now, count, summary:{cpu_avg,cpu_max,mem_avg,mem_max,disk}, points }
 * `step_secs` 是服务端降采样的桶宽；原始采样仍是 30 秒一个点（ADR-009）。
 * 磁盘只有根分区占用率快照，没有磁盘 IO —— 图上画占用率并在卡片里写清楚。
 */

import type { MetricPoint, MetricsResponse } from './overview'

export type RangeId = '1h' | '6h' | '24h' | '7d'

export interface RangeDef {
  id: RangeId
  label: string
}

export const RANGES: RangeDef[] = [
  { id: '1h', label: '1 小时' },
  { id: '6h', label: '6 小时' },
  { id: '24h', label: '24 小时' },
  { id: '7d', label: '7 天' },
]

export const RANGE_IDS: RangeId[] = RANGES.map((item) => item.id)

const RANGE_LABEL: Record<RangeId, string> = {
  '1h': '1 小时',
  '6h': '6 小时',
  '24h': '24 小时',
  '7d': '7 天',
}

/* 一小时内只标 HH:MM；跨天的范围必须带日期，否则三条刻度全一样。 */
const WITH_DATE: Record<RangeId, boolean> = {
  '1h': false,
  '6h': false,
  '24h': true,
  '7d': true,
}

/** 与服务端采样周期一致；页面可见时按这个节奏刷新。 */
export const POLL_MS = 30000
export const SAMPLE_SECS = 30

export const EMPTY_SENTENCE = '还没有数据。采样器每 30 秒记一次，稍等再看。'
export const LOAD_NOTE = '1 / 5 / 15 分钟平均负载。超过 CPU 核数意味着有任务在排队。'

export const MAIN_SUMMARY_RANGE_NOTE = '的 CPU、内存、磁盘占用'
export const LOAD_SUMMARY_RANGE_NOTE = '的 1、5、15 分钟平均负载'

const LOAD_KEYS = ['load1', 'load5', 'load15'] as const

/** 地址里的 range 只认四个值；别的（含缺省、空串、乱写）一律当作 1h。 */
export function normalizeRange(value: unknown): RangeId {
  return typeof value === 'string' && (RANGE_IDS as string[]).includes(value) ? (value as RangeId) : '1h'
}

export function rangeLabel(value: unknown): string {
  return RANGE_LABEL[normalizeRange(value)]
}

export function usesDate(value: unknown): boolean {
  return WITH_DATE[normalizeRange(value)] === true
}

/** 一位小数；缺失、空串、非数字给破折号。 */
export function formatMetric(value: unknown): string {
  if (value === null || value === undefined || value === '') return '—'
  const number = Number(value)
  return Number.isFinite(number) ? number.toFixed(1) : '—'
}

export function percentText(value: unknown): string {
  const text = formatMetric(value)
  return text === '—' ? text : text + '%'
}

/** 刻度时间。1h/6h 只要 HH:MM，24h/7d 带 MM-DD。 */
export function clock(seconds: unknown, withDate: boolean): string {
  const numeric = Number(seconds)
  if (!Number.isFinite(numeric)) return '—'
  const date = new Date(numeric * 1000)
  const pad = (number: number) => String(number).padStart(2, '0')
  const hm = pad(date.getHours()) + ':' + pad(date.getMinutes())
  return withDate ? pad(date.getMonth() + 1) + '-' + pad(date.getDate()) + ' ' + hm : hm
}

/** count 是采样桶数。缺字段时退回 points 的长度。 */
export function countOf(data: MetricsResponse | null | undefined): number {
  if (data === null || data === undefined) return 0
  if (data.count !== undefined && data.count !== null) return Math.max(0, Number(data.count) || 0)
  return Array.isArray(data.points) ? data.points.length : 0
}

export function pointsOf(data: MetricsResponse | null | undefined): MetricPoint[] {
  return data && Array.isArray(data.points) ? data.points : []
}

/** 有图形可画：桶数 > 0 且确实带着点。 */
export function hasSamples(data: MetricsResponse | null | undefined): boolean {
  return countOf(data) > 0 && pointsOf(data).length > 0
}

interface ReadoutItem {
  id: string
  label: string
  value: string
  unit?: string
  sub: string
}

/**
 * 读数带的四格。磁盘是最后一个桶的瞬时占用，不是区间平均（ADR-009）；
 * 内存是「已用 / 总量」的百分比，接口只给占用率，没有绝对字节。
 */
export function readoutItems(data: MetricsResponse | null | undefined, range: unknown): ReadoutItem[] {
  const empty = !hasSamples(data)
  const summary = (data && data.summary) || {}
  const past = '过去 ' + rangeLabel(range)
  const text = (value: unknown) => (empty ? '—' : formatMetric(value))
  const unit = empty ? undefined : '%'

  return [
    { id: 'cpu_avg', label: 'CPU 平均', value: text(summary.cpu_avg), unit, sub: past },
    { id: 'cpu_max', label: 'CPU 峰值', value: text(summary.cpu_max), unit, sub: past },
    { id: 'mem', label: '内存', value: text(summary.mem_avg), unit, sub: '已用 / 总量 · ' + past },
    { id: 'disk', label: '磁盘', value: text(summary.disk), unit, sub: '当前（根分区）' },
  ]
}

export function emptySentence(range: unknown): string {
  return '过去 ' + rangeLabel(range) + '还没有采样数据。'
}

function numeric(value: unknown): number | null {
  const number = Number(value)
  return Number.isFinite(number) ? number : null
}

export interface MainRow extends Record<string, number | null> {
  ts: number
  cpu: number | null
  cpu_max: number | null
  mem: number | null
  disk: number | null
}

/** 主图的一行（Recharts 的 data 数组）。缺失值留 null，让折线断开而不是伪造 0。 */
export function mainRows(data: MetricsResponse | null | undefined): MainRow[] {
  const rows: MainRow[] = []
  for (const point of pointsOf(data)) {
    const ts = numeric(point && point.ts)
    if (ts === null) continue
    rows.push({
      ts,
      cpu: numeric(point.cpu),
      cpu_max: numeric(point.cpu_max),
      mem: numeric(point.mem),
      disk: numeric(point.disk),
    })
  }
  return rows
}

export interface LoadRow extends Record<string, number | null> {
  ts: number
  load1: number | null
  load5: number | null
  load15: number | null
}

export function loadRows(data: MetricsResponse | null | undefined): LoadRow[] {
  const rows: LoadRow[] = []
  for (const point of pointsOf(data)) {
    const ts = numeric(point && point.ts)
    if (ts === null) continue
    rows.push({
      ts,
      load1: numeric(point.load1),
      load5: numeric(point.load5),
      load15: numeric(point.load15),
    })
  }
  return rows
}

type LoadHost = { points?: Array<Partial<Record<(typeof LOAD_KEYS)[number], unknown>>> } | null | undefined

function loadPointsOf(data: LoadHost): Array<Partial<Record<(typeof LOAD_KEYS)[number], unknown>>> {
  return data && Array.isArray(data.points) ? data.points : []
}

/** 三条负载线里的最大值。短窗口可能抖得更高，看整体才不会裁线。 */
export function loadPeak(data: LoadHost): number {
  let peak = 0
  for (const point of loadPointsOf(data)) {
    for (const key of LOAD_KEYS) {
      const value = Number(point && point[key])
      if (Number.isFinite(value) && value > peak) peak = value
    }
  }
  return peak
}

function niceCeil(value: number): number {
  if (!Number.isFinite(value) || value <= 0) return 0
  const magnitude = Math.pow(10, Math.floor(Math.log10(value)))
  const normalized = value / magnitude
  const steps = [1, 2, 2.5, 5, 10]
  const step = steps.find((candidate) => normalized <= candidate) ?? 10
  return step * magnitude
}

/** Y 上限跟着数据走（niceCeil），但最低为 1：全 0 的负载不该把刻度画成 0–0。 */
export function loadTop(data: LoadHost): number {
  const peak = loadPeak(data)
  if (peak <= 0) return 1
  return Math.max(1, niceCeil(peak * 1.15))
}

export function loadTicks(data: LoadHost): number[] {
  const top = loadTop(data)
  return [0, top / 2, top]
}

/** 上限 ≥ 10 时取整数，否则两位小数（旧规则）。 */
export function formatLoadTick(value: unknown): string {
  const number = Number(value)
  if (!Number.isFinite(number)) return '—'
  return number >= 10 ? number.toFixed(0) : number.toFixed(2)
}

/** 显式给时间域，刻度就落在 since / now 上。 */
export function xDomainOf(data: MetricsResponse | null | undefined): [number, number] | undefined {
  if (!data) return undefined
  const since = Number(data.since)
  const now = Number(data.now)
  if (!Number.isFinite(since) || !Number.isFinite(now) || now < since) return undefined
  return [since, now]
}

/** 图表的数据属于哪一段范围：跟着响应走，别在切范围的空窗期错标旧图。 */
export function displayRangeOf(data: MetricsResponse | null | undefined, fallback: unknown): RangeId {
  if (data && (RANGE_IDS as string[]).includes(String(data.range))) return data.range as RangeId
  return normalizeRange(fallback)
}

export interface RangeEcho {
  requested: RangeId
  /** 响应里的 range；非法/缺失时为 null。 */
  actual: RangeId | null
  /** 当前显示的图不是所请求范围的数据，或最后一个桶已明显落后。 */
  stale: boolean
  rangeMismatch: boolean
  lagging: boolean
  coverageStart: number | null
  coverageEnd: number | null
  coverageText: string
  /** 如「旧数据 · 1 小时」；不旧时为 null。 */
  label: string | null
}

/**
 * 「范围回声」。两种情况算旧：
 * 1. 响应自报的 range 与当前请求不一致（切范围时 keepPreviousData 还挂着旧图）；
 * 2. 最后一个桶落后 now 超过两个桶宽 + 30 秒（采样器停了或数据停更）。
 * 空数据不算旧 —— 那时页面只显示空态一句话，没有图可误导。
 * `coverageText` 始终给出真实覆盖区间，给「实际范围」用。
 */
export function rangeEcho(data: MetricsResponse | null | undefined, requested: unknown): RangeEcho {
  const asked = normalizeRange(requested)
  const actual = data && (RANGE_IDS as string[]).includes(String(data.range)) ? (data.range as RangeId) : null
  const points = pointsOf(data)
  const first = points.length ? numeric(points[0] && points[0].ts) : null
  const last = points.length ? numeric(points[points.length - 1] && points[points.length - 1].ts) : null
  const now = numeric(data && data.now)
  const step = numeric(data && data.step_secs)

  const rangeMismatch = Boolean(actual && actual !== asked && points.length > 0)
  const allowedLag = step && step > 0 ? Math.max(step * 2, 90) : 120
  const lagging = Boolean(
    points.length > 0 && last !== null && now !== null && now - last > allowedLag,
  )
  const stale = Boolean(points.length > 0) && (rangeMismatch || lagging)

  const since = numeric(data && data.since)
  const start = first ?? since
  const end = last ?? now
  const withDate = usesDate(actual ?? asked)
  const coverageText =
    start !== null && end !== null ? '覆盖 ' + clock(start, withDate) + ' – ' + clock(end, withDate) : ''

  return {
    requested: asked,
    actual,
    stale,
    rangeMismatch,
    lagging,
    coverageStart: start,
    coverageEnd: end,
    coverageText,
    label: stale ? '旧数据 · ' + rangeLabel(actual ?? asked) : null,
  }
}

/** 「降采样」说明：step_secs 是桶宽，count 是桶数；接口没给就返回 null。 */
export function bucketNote(data: MetricsResponse | null | undefined): string | null {
  const step = numeric(data && data.step_secs)
  if (step === null || step <= 0) return null
  const stepText = step % 3600 === 0 ? `${step / 3600} 小时` : step % 60 === 0 ? `${step / 60} 分钟` : `${step} 秒`
  return `降采样：每 ${stepText}一个桶 · 共 ${countOf(data)} 个桶（原始采样 ${SAMPLE_SECS} 秒）`
}

export function mainSummary(range: unknown): string {
  return '过去 ' + rangeLabel(range) + MAIN_SUMMARY_RANGE_NOTE
}

export function loadSummary(range: unknown): string {
  return '过去 ' + rangeLabel(range) + LOAD_SUMMARY_RANGE_NOTE
}