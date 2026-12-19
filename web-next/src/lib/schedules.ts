/* 定时计划（F-08b）的类型与纯函数。
 *
 * 纪律：
 * 1. 前端**不**自行计算下次执行时间——列表显示服务端给的 next_run_at /
 *    next_run_in_secs，只在打开页面时换算成本地时间。
 * 2. cron 校验与 crates/playbook/src/cron.rs 的解析规则对齐：五段、别名、
 *    `*`、星号加步长、`a`、`a-b`、`a-b` 加步长、`a,b,c`；周 0 与 7 都是周日。
 *    前端只是早提示，服务端 CronSpec::parse 仍是权威。
 * 3. 敏感参数（sensitive: true）不参与定时：选择剧本时过滤掉，URL 预填到
 *    敏感剧本时给出提示并停用保存。参数摘要按剧本定义打码。 */

import {
  formatDateTime,
  maskParamEntries,
  paramsText,
} from './automation'

/* ---------------- 模型（GET /schedules） ---------------- */

export interface ScheduleItem {
  id: string
  playbook_id: string
  playbook_name: string
  params: Record<string, unknown> | null
  cron: string
  enabled: boolean
  next_run_at: number
  next_run_in_secs: number
  last_run_at?: number | null
  last_status?: string | null
  created_by?: string
  created_at?: number
  /** 后端判定：危险剧本的定时已被暂停，需要手动再认证。 */
  requires_reauth?: boolean
}

export interface SchedulesResponse {
  items?: ScheduleItem[]
}

/* ---------------- ADR-042：可调度的内置备份任务 ---------------- */

/** 首批固定 allowlist；UI 不提供其它剧本或任意命令入口。 */
export const SCHEDULABLE_JOB_IDS = ['site_backup', 'db_dump'] as const
export type SchedulableJobId = (typeof SCHEDULABLE_JOB_IDS)[number]

export interface SchedulableJob {
  id: SchedulableJobId
  label: string
  description: string
}

export const SCHEDULABLE_JOBS: readonly SchedulableJob[] = [
  {
    id: 'site_backup',
    label: '站点备份',
    description: '把 ZaoBot 管理的站点配置与被引用的片段打包成 tar.gz',
  },
  {
    id: 'db_dump',
    label: '数据库导出',
    description: '导出 MySQL 或 PostgreSQL 数据库到面板固定的备份目录',
  },
] as const

export function isSchedulableJobId(value: unknown): value is SchedulableJobId {
  return typeof value === 'string' && (SCHEDULABLE_JOB_IDS as readonly string[]).includes(value)
}

/** 任务类型标签；未知/历史剧本原样返回 id，避免把「目录备份」写成空。 */
export function schedulableJobLabel(value: unknown): string {
  const id = typeof value === 'string' ? value : ''
  const job = SCHEDULABLE_JOBS.find((item) => item.id === id)
  return job ? job.label : id
}

/** 该计划是否允许执行/编辑/暂停：只认固定 allowlist。 */
export function isSchedulable(
  schedule: Pick<ScheduleItem, 'playbook_id'> | null | undefined,
): boolean {
  return Boolean(schedule && isSchedulableJobId(schedule.playbook_id))
}

export const SITE_BACKUP_DEFAULT_SITE_ROOT = '/var/lib/zaobot/nginx'
export const SITE_BACKUP_DEFAULT_BACKUP_DIR = '/var/lib/zaobot/backups/sites'

export type DbDumpEngine = 'mysql' | 'postgres'

export const DB_DUMP_ENGINES: readonly { id: DbDumpEngine; label: string }[] = [
  { id: 'mysql', label: 'MySQL' },
  { id: 'postgres', label: 'PostgreSQL' },
] as const

export function normalizeDbDumpEngine(value: unknown): DbDumpEngine {
  return typeof value === 'string' && value.trim().toLowerCase() === 'postgres'
    ? 'postgres'
    : 'mysql'
}

/** 定时导出的默认文件名；`{database}` 与 `{timestamp}` 是面板约定的占位符。 */
export function defaultDbDumpFile(engine: unknown): string {
  return normalizeDbDumpEngine(engine) === 'postgres'
    ? '{database}-{timestamp}.dump'
    : '{database}-{timestamp}.sql'
}

export const DB_DUMP_TIMESTAMP_TOKEN = '{timestamp}'
export const DB_DUMP_FILE_MAX = 255

/**
 * `db_dump` 定时文件名前端校验（服务端仍是权威）。定时任务必须带
 * `{timestamp}`，否则第一次导出之后每次都会撞名；只接受 basename。
 */
export function dbDumpFileError(value: unknown): string | null {
  const raw = typeof value === 'string' ? value : ''
  const file = raw.trim()
  if (!file) return '文件名不能为空'
  if (file.length > DB_DUMP_FILE_MAX) {
    return '文件名不能超过 ' + DB_DUMP_FILE_MAX + ' 个字符'
  }
  if (file === '.' || file === '..') return '文件名不能是 . 或 ..'
  if (file.includes('/') || file.includes('\\')) {
    return '文件名只能是 basename，不能包含 / 或 \\'
  }
  if (!file.includes(DB_DUMP_TIMESTAMP_TOKEN)) {
    return '定时导出文件名必须包含 {timestamp}，否则每次都会覆盖同一个文件'
  }
  return null
}

/** 计划列表参数是 JSON 值；提交接口要求 Record<string,string>。 */
export function scheduleSubmitParams(
  params: Record<string, unknown> | null | undefined,
): Record<string, string> {
  const result: Record<string, string> = {}
  for (const [key, value] of Object.entries(params ?? {})) {
    if (value === null || value === undefined) continue
    result[key] = typeof value === 'string' ? value : String(value)
  }
  return result
}

/* ---------------- 页签 ---------------- */

export const TIMERS_TABS = [
  { id: 'plans', label: '计划任务' },
  { id: 'system', label: '系统定时器' },
] as const

export type TimersTab = (typeof TIMERS_TABS)[number]['id']

/** 默认进入「计划任务」；只有明确 system 才落在只读页签。 */
export function normalizeTimersTab(value: unknown): TimersTab {
  return value === 'system' ? 'system' : 'plans'
}

/* ---------------- 时间与摘要（与 v1 同款） ---------------- */

/** 倒计时：≥1 天「N 天 N 小时」，≥1 小时「N 小时 N 分」，否则「N 分钟」；
 *  0 或负数「即将」；59 秒也至少显示 1 分钟（v1 文案）。 */
export function fmtIn(secs: unknown): string {
  const value = Number(secs)
  if (!Number.isFinite(value) || value <= 0) return '即将'
  const days = Math.floor(value / 86400)
  const hours = Math.floor((value % 86400) / 3600)
  const minutes = Math.floor((value % 3600) / 60)
  if (days > 0) return days + ' 天 ' + hours + ' 小时'
  if (hours > 0) return hours + ' 小时 ' + minutes + ' 分'
  return Math.max(minutes, 1) + ' 分钟'
}

function pad2(value: number): string {
  return String(value).padStart(2, '0')
}

/** 本地时区 MM-DD HH:MM:SS。 */
export function shortStamp(tsSecs: unknown): string {
  const value = Number(tsSecs)
  if (!Number.isFinite(value)) return '—'
  const date = new Date(value * 1000)
  if (Number.isNaN(date.getTime())) return '—'
  return (
    pad2(date.getMonth() + 1) + '-' + pad2(date.getDate()) +
    ' ' + pad2(date.getHours()) + ':' + pad2(date.getMinutes()) + ':' + pad2(date.getSeconds())
  )
}

/** 停用固定写「已暂停，不会触发」；启用时只看服务端打开页面那一刻的值。 */
export function nextRunText(schedule: ScheduleItem | null | undefined): string {
  if (!schedule || !schedule.enabled) return '已暂停，不会触发'
  const secs = Number(schedule.next_run_in_secs)
  const when = !Number.isFinite(secs) || secs <= 0 ? '即将' : fmtIn(secs) + '后'
  return '下次 ' + shortStamp(schedule.next_run_at) + '（' + when + '）'
}

/** 上次执行时间；没有就 —。 */
export function lastRunText(schedule: ScheduleItem | null | undefined): string {
  const value = Number(schedule?.last_run_at)
  if (!Number.isFinite(value) || value <= 0) return '上次 —'
  return '上次 ' + formatDateTime(value)
}

/** 参数摘要；敏感键替换为 <redacted>，空参数写「无参数」。 */
export function scheduleParamsText(
  params: Record<string, unknown> | null | undefined,
  sensitive: string[] = [],
): string {
  return paramsText(params, sensitive) || '无参数'
}

/** 参数条目（详情/测试复用的同一口径）。 */
export function scheduleParamEntries(
  params: Record<string, unknown> | null | undefined,
  sensitive: string[] = [],
): Array<[string, string]> {
  return maskParamEntries(params, sensitive)
}

/* ---------------- cron 校验与人类可读描述 ---------------- */

const CRON_ALIASES: Record<string, string> = {
  '@hourly': '0 * * * *',
  '@daily': '0 0 * * *',
  '@midnight': '0 0 * * *',
  '@weekly': '0 0 * * 0',
  '@monthly': '0 0 1 * *',
  '@yearly': '0 0 1 1 *',
  '@annually': '0 0 1 1 *',
}

export interface CronField {
  raw: string
  label: string
  min: number
  max: number
  values: number[]
  /** 原样就是 `*`。星号加步长不是 all。 */
  all: boolean
}

export interface ParsedCron {
  expr: string
  expanded: string
  fields: [CronField, CronField, CronField, CronField, CronField]
  description: string
}

export type CronParseResult =
  | { ok: true; cron: ParsedCron }
  | { ok: false; error: string }

interface FieldSpec {
  label: string
  min: number
  max: number
}

const FIELD_SPECS: [FieldSpec, FieldSpec, FieldSpec, FieldSpec, FieldSpec] = [
  { label: '分', min: 0, max: 59 },
  { label: '时', min: 0, max: 23 },
  { label: '日', min: 1, max: 31 },
  { label: '月', min: 1, max: 12 },
  { label: '周', min: 0, max: 7 },
]

function parseField(raw: string, spec: FieldSpec): { field: CronField } | { error: string } {
  const { label, min, max } = spec
  if (!raw) return { error: label + ' 段不能为空' }
  const values = new Set<number>()

  for (const rawPart of raw.split(',')) {
    const part = rawPart.trim()
    if (!part) return { error: label + ' 段有空项：`' + raw + '`' }

    const slash = part.indexOf('/')
    const base = slash === -1 ? part : part.slice(0, slash)
    const stepText = slash === -1 ? '' : part.slice(slash + 1)
    if (slash !== -1 && stepText.includes('/')) {
      return { error: label + ' 段的步长不是数字：`' + part + '`' }
    }
    let step = 1
    if (slash !== -1) {
      if (!/^\d+$/.test(stepText)) {
        return { error: label + ' 段的步长不是数字：`' + part + '`' }
      }
      step = Number(stepText)
      if (step === 0) return { error: label + ' 段的步长不能为 0：`' + part + '`' }
    }

    let lo: number
    let hi: number
    if (base === '*') {
      lo = min
      hi = max
    } else if (base.includes('-')) {
      const range = base.split('-')
      if (range.length !== 2 || !/^\d+$/.test(range[0]) || !/^\d+$/.test(range[1])) {
        return { error: label + ' 段的范围不是数字：`' + part + '`' }
      }
      lo = Number(range[0])
      hi = Number(range[1])
      if (lo > hi) return { error: label + ' 段的范围颠倒了：`' + part + '`' }
    } else {
      if (!/^\d+$/.test(base)) return { error: label + ' 段不是数字：`' + part + '`' }
      const value = Number(base)
      lo = value
      // 单值带步长（`5/10`）等价 `5-max/10`，与后端 Vixie 兼容规则一致。
      hi = step > 1 ? max : value
    }

    if (lo < min || hi > max) {
      return { error: label + ' 段取值超出范围 ' + min + '-' + max + '：`' + part + '`' }
    }
    for (let value = lo; value <= hi; value += step) values.add(value)
  }

  if (values.size === 0) return { error: label + ' 段没有匹配任何值：`' + raw + '`' }
  return {
    field: {
      raw,
      label,
      min,
      max,
      values: [...values].sort((a, b) => a - b),
      all: raw === '*',
    },
  }
}

const DAYS_IN_MONTH = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]

/** 月与日的组合是否在日历上存在（2 月 29 日按闰年算存在）。 */
function calendarError(dom: CronField, month: CronField): string | null {
  if (dom.all || month.all) return null
  const possible = month.values.some((m) =>
    dom.values.some((d) => d >= 1 && d <= DAYS_IN_MONTH[m - 1]),
  )
  return possible ? null : '月与日的组合在日历上不存在（例如 2 月 31 日）'
}

function uniformStep(field: CronField): number | null {
  if (field.values.length <= 1) return null
  if (field.values[0] !== field.min) return null
  const step = field.values[1] - field.values[0]
  if (step <= 0) return null
  for (let index = 0; index < field.values.length; index += 1) {
    if (field.values[index] !== field.min + index * step) return null
  }
  if (field.values[field.values.length - 1] + step <= field.max) return null
  return step
}

const WEEKDAY_NAMES = ['日', '一', '二', '三', '四', '五', '六']

function weekdayNames(field: CronField): string[] {
  const normalized = [...new Set(field.values.map((value) => (value === 7 ? 0 : value)))]
  return normalized.sort((a, b) => a - b).map((value) => WEEKDAY_NAMES[value] ?? String(value))
}

function listText(values: number[], unit = ''): string {
  const shown = values.slice(0, 4).map(String)
  const text = shown.join('、')
  return values.length > 4 ? text + ' 等 ' + values.length + unit : text + unit
}

function timeOfDay(minute: CronField, hour: CronField): string | null {
  if (minute.values.length !== 1 || hour.values.length > 4) return null
  const mm = pad2(minute.values[0])
  return hour.values.map((h) => pad2(h) + ':' + mm).join('、')
}

function describeCron(fields: ParsedCron['fields']): string {
  const [minute, hour, dom, month, dow] = fields
  const minuteStep = uniformStep(minute)
  const plainTime = timeOfDay(minute, hour)
  const daysAll = dom.all && month.all && dow.all

  if (hour.all && daysAll) {
    if (minute.all) return '每分钟'
    if (minute.values.length === 1 && minute.values[0] === 0) return '每小时整点'
    if (minuteStep !== null) return minuteStep === 1 ? '每分钟' : '每 ' + minuteStep + ' 分钟'
    return '每小时第 ' + minute.values.join('、') + ' 分'
  }

  if (daysAll && plainTime) return '每天 ' + plainTime

  if (month.all && dom.all && !dow.all && plainTime) {
    const names = weekdayNames(dow)
    if (names.length <= 3) return '每周' + names.join('、') + ' ' + plainTime
  }

  if (month.all && dow.all && !dom.all && plainTime) {
    return '每月 ' + listText(dom.values, ' 号') + ' ' + plainTime
  }

  if (month.all && !dom.all && !dow.all && plainTime) {
    return '每月 ' + listText(dom.values, ' 号') + '或每周' + weekdayNames(dow).join('、') + ' ' + plainTime
  }

  if (!month.all && dom.all && dow.all && plainTime) {
    return '每年 ' + listText(month.values, ' 月') + '的每天 ' + plainTime
  }

  if (!month.all && !dom.all && dow.all && plainTime) {
    return '每年 ' + listText(month.values, ' 月') + ' ' + listText(dom.values, ' 日') + ' ' + plainTime
  }

  return '复杂表达式：分 ' + minute.raw + ' · 时 ' + hour.raw + ' · 日 ' + dom.raw +
    ' · 月 ' + month.raw + ' · 周 ' + dow.raw
}

/**
 * 解析并描述 cron。返回结构化结果：界面用 error 就地显示，用 description
 * 作为人类可读摘要。服务端仍是唯一权威（尤其是「未来五年是否有触发点」）。
 */
export function parseCron(expr: string): CronParseResult {
  const raw = String(expr ?? '').trim()
  if (!raw) return { ok: false, error: 'cron 表达式不能为空' }
  const lowered = raw.toLowerCase()
  const expanded = CRON_ALIASES[lowered] ?? lowered
  const parts = expanded.split(/\s+/).filter(Boolean)
  if (parts.length !== 5) {
    return { ok: false, error: 'cron 需要 5 段（分 时 日 月 周），收到 ' + parts.length + ' 段：`' + raw + '`' }
  }

  const parsed: CronField[] = []
  for (let index = 0; index < 5; index += 1) {
    const result = parseField(parts[index], FIELD_SPECS[index])
    if ('error' in result) return { ok: false, error: result.error }
    parsed.push(result.field)
  }
  const fields = parsed as ParsedCron['fields']
  const calendar = calendarError(fields[2], fields[3])
  if (calendar) return { ok: false, error: calendar }

  return {
    ok: true,
    cron: {
      expr: raw,
      expanded,
      fields,
      description: describeCron(fields),
    },
  }
}

/** 人类可读描述；非法表达式返回 null（错误文案由 parseCron 给）。 */
export function cronDescription(expr: string): string | null {
  const parsed = parseCron(expr)
  return parsed.ok ? parsed.cron.description : null
}

/* ---------------- 预置与确认文案 ---------------- */

export const CRON_PRESETS = [
  { label: '每 30 分钟', cron: '*/30 * * * *' },
  { label: '每小时整点', cron: '0 * * * *' },
  { label: '每天 03:30', cron: '30 3 * * *' },
  { label: '每周日 04:00', cron: '0 4 * * 0' },
  { label: '每月 1 号 05:00', cron: '0 5 1 * *' },
]

export const DEFAULT_CRON = '0 3 * * *'

/** 排程三条语义（固定文案；页面与测试共用一份）。 */
export const SCHEDULE_SEMANTICS = [
  { title: '重叠跳过', body: '到点时上一次还在运行，本次跳过并记一条「已跳过」。' },
  { title: '失败不重试', body: '执行失败不自动重试，下个周期照常。' },
  { title: '迟到不补跑', body: '服务停机超过 10 分钟的错过触发不补跑，只记一条跳过。' },
]

export function runQuestion(schedule: ScheduleItem): { title: string } {
  return { title: '立即执行一次「' + schedule.playbook_name + '」？这不会改变原有的定时节奏。' }
}

export function deleteQuestion(schedule: ScheduleItem): {
  title: string
  body: string
  tone: 'danger'
} {
  return {
    title: '删除定时任务「' + schedule.playbook_name + '」？',
    body: '已执行的历史会保留。',
    tone: 'danger',
  }
}

export function toggleQuestion(schedule: ScheduleItem): {
  title: string
  body: string
} {
  return schedule.enabled
    ? {
        title: '暂停定时「' + schedule.playbook_name + '」？',
        body: '暂停后不再排期；已经产生的执行记录会保留。',
      }
    : {
        title: '启用定时「' + schedule.playbook_name + '」？',
        body: '启用后由服务端重新计算下次执行时间。',
      }
}


