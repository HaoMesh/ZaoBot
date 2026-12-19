/* 告警页 v2 数据层（M19-04 / ADR-020）。
 *
 * 契约以 `crates/server/src/routes_alerts.rs`（M19-03）为准：
 *   GET    /api/alerts/rules              → { items: AlertRuleView[] }
 *   POST   /api/alerts/rules              → { item, warn? }
 *   PUT    /api/alerts/rules/{id}         → { item, warn? }（target 留空 = 沿用）
 *   DELETE /api/alerts/rules/{id}         → { ok }
 *   POST   /api/alerts/rules/{id}/test    → { ok } | 400 { error }
 *   GET    /api/alerts/events?limit=50    → { items: [{ts,rule_id,rule_name,kind,value,detail}] }
 *
 * 纪律：
 * - 接口只回 target_hint（`https://host:port/****`）；前端从不拼 URL、不做「还原」。
 * - op 在后端是 gt / lt，界面显示 > / <；提交时始终写 gt / lt。
 * - 阈值：cpu/mem/disk 是百分比（0 < x ≤ 100），load 是核数倍率（x > 0），
 *   disk_health 是 0–1（>0 表示存在失败盘），disk_temp 是 °C（0 < x ≤ 120），
 *   ssh_login_failed / ssh_login_success 是窗口内 sshd journal 行数（≥0 整数，单位：次）。
 * - 持续时间 1–1440 分钟；名称 1–64 个字符。
 * - 负载事件的 value 没有单位可推断，界面只按两位小数展示，不臆造 % 或倍。 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useServices } from './services'

/* ============================================================
 * 页签
 * ============================================================ */

export const ALERTS_TABS = [
  { id: 'rules', label: '规则' },
  { id: 'events', label: '最近发送' },
] as const

export type AlertsTab = (typeof ALERTS_TABS)[number]['id']

export const DEFAULT_ALERTS_TAB: AlertsTab = 'rules'

/** 非法值一律回到规则页签；页面据此用 replace 修正地址。 */
export function normalizeAlertsTab(value: unknown): AlertsTab {
  const text = value == null ? '' : String(value)
  return ALERTS_TABS.some((tab) => tab.id === text) ? (text as AlertsTab) : DEFAULT_ALERTS_TAB
}

/* ============================================================
 * 接口形状
 * ============================================================ */

export type AlertMetric =
  | 'cpu'
  | 'mem'
  | 'disk'
  | 'disk_health'
  | 'disk_temp'
  | 'load'
  | 'login_failed'
  | 'login_new_ip'
  | 'ssh_login_failed'
  | 'ssh_login_success'
  | 'waf_block'
  | 'security_change'
  | 'cert_days_left'
export type AlertOp = 'gt' | 'lt'
export type AlertAggregate = 'avg' | 'all'

export interface AlertRule {
  id: string
  name: string
  metric: string
  op: string
  threshold: number
  duration_min: number
  aggregate: string
  channel: string
  enabled: boolean
  state: string
  pending_since?: number | null
  firing_since?: number | null
  last_notified_at?: number | null
  last_resolved_at?: number | null
  /** 永远只显示这个；接口不回明文，也不回密文。 */
  target_hint?: string
  /** 夹具/防御：即使后端多给了字段，界面也绝不渲染明文 URL。 */
  target?: string | null
}

export interface AlertRulesResponse {
  items?: AlertRule[]
}

export interface AlertEvent {
  id?: number | string | null
  ts: number
  rule_id?: string | null
  rule_name?: string | null
  kind: string
  value?: number | null
  detail?: string | null
}

export interface AlertEventsResponse {
  items?: AlertEvent[]
}

export interface AlertRuleResponse {
  item?: AlertRule
  warn?: string
}

/* ============================================================
 * 指标与文案
 * ============================================================ */

export interface MetricInfo {
  id: AlertMetric
  label: string
  unit: string
  placeholder: string
  /** 指标含义、窗口与已知误报边界；显示在规则对话框。 */
  hint: string
  /** 建议阈值（只做文案，不预填）。 */
  suggested: string
  /** 选到该指标时建议的比较符；缺省不改动用户当前选择。 */
  suggestedOp?: AlertOp
}

export const METRICS: MetricInfo[] = [
  {
    id: 'cpu',
    label: 'CPU',
    unit: '%',
    placeholder: '80',
    hint: '常见起点 80%。不会预填阈值。',
    suggested: '80',
  },
  {
    id: 'mem',
    label: '内存',
    unit: '%',
    placeholder: '90',
    hint: '常见起点 90%。不会预填阈值。',
    suggested: '90',
  },
  {
    id: 'disk',
    label: '磁盘',
    unit: '%',
    placeholder: '90',
    hint: '常见起点 90%。不会预填阈值。',
    suggested: '90',
  },
  {
    id: 'disk_health',
    label: '磁盘健康',
    unit: '',
    placeholder: '0',
    hint: '0=全部通过；>0=存在失败磁盘。只统计可读 SMART 的盘；unknown/缺工具不告警。',
    suggested: '0',
    suggestedOp: 'gt',
  },
  {
    id: 'disk_temp',
    label: '磁盘温度',
    unit: '°C',
    placeholder: '55',
    hint: '取所有可读盘的最高温度；HDD 55°C、NVMe 70°C 是保守起点，按盘型调整。',
    suggested: '55',
    suggestedOp: 'gt',
  },
  {
    id: 'load',
    label: '负载',
    unit: '倍',
    placeholder: '1.0',
    hint: '1.0 = 单核满载；阈值按核数倍率填写。',
    suggested: '1.0',
  },
  {
    id: 'login_failed',
    label: '登录失败',
    unit: '次',
    placeholder: '5',
    hint: '窗口内 login_failed 审计条数；阈值填次数（整数）。',
    suggested: '5',
  },
  {
    id: 'login_new_ip',
    label: '新 IP 登录',
    unit: '次',
    placeholder: '1',
    hint: '窗口内该用户首次使用的成功登录 IP 数；NAT/CGNAT 可能误报。',
    suggested: '1',
  },
  {
    id: 'ssh_login_failed',
    label: 'SSH 登录失败',
    unit: '次',
    placeholder: '5',
    hint: '窗口内 sshd journal 的 Failed 行数；journal 不可用按 0。阈值填次数（整数）。',
    suggested: '5',
  },
  {
    id: 'ssh_login_success',
    label: 'SSH 登录成功',
    unit: '次',
    placeholder: '1',
    hint: '窗口内 sshd journal 的 Accepted 行数；journal 不可用按 0。阈值填次数（整数）。',
    suggested: '1',
  },
  {
    id: 'waf_block',
    label: 'WAF 拦截',
    unit: '次',
    placeholder: '20',
    hint: '窗口内 WAF block.log 的拦截条数；日志缺失按 0，只读尾部。',
    suggested: '20',
  },
  {
    id: 'security_change',
    label: '安全变更',
    unit: '次',
    placeholder: '1',
    hint: '窗口内 firewall/SSH/fail2ban/WAF 剧本与 IP 白名单变更；告警规则自身写入不计。',
    suggested: '1',
  },
  {
    id: 'cert_days_left',
    label: '证书剩余天数',
    unit: '天',
    placeholder: '14',
    hint: '证书库内可用证书的最小剩余天数（向下取整，已过期为负）；只覆盖证书库、不含面板 TLS 证书；无可用证书时无数据、不告警。',
    suggested: '14',
    suggestedOp: 'lt',
  },
]

export function isEventMetric(raw: unknown): boolean {
  return (
    raw === 'login_failed' ||
    raw === 'login_new_ip' ||
    raw === 'ssh_login_failed' ||
    raw === 'ssh_login_success' ||
    raw === 'waf_block' ||
    raw === 'security_change'
  )
}

/** 证书库指标：单一整数天数，只读证书表，无可用证书时无样本。 */
export function isCertMetric(raw: unknown): boolean {
  return raw === 'cert_days_left'
}

/** SMART 健康：0=全部通过，1=存在失败磁盘；无样本时不评估。 */
export function isDiskHealthMetric(raw: unknown): boolean {
  return raw === 'disk_health'
}

/** SMART 温度：所有可读盘的最高温度（°C）；无样本时不评估。 */
export function isDiskTempMetric(raw: unknown): boolean {
  return raw === 'disk_temp'
}

export function normalizeMetric(raw: unknown): AlertMetric {
  const text = raw == null ? '' : String(raw).trim()
  return METRICS.some((metric) => metric.id === text) ? (text as AlertMetric) : 'cpu'
}

export function metricInfo(raw: unknown) {
  const id = normalizeMetric(raw)
  return METRICS.find((metric) => metric.id === id) ?? METRICS[0]
}

export function metricLabel(raw: unknown): string {
  const text = raw == null ? '' : String(raw).trim()
  const known = METRICS.find((metric) => metric.id === text)
  return known ? known.label : text || '—'
}

export function isLoadMetric(raw: unknown): boolean {
  return raw === 'load'
}

/** 百分比去掉多余小数（80 → 80，93.25 → 93.25）；负载固定一位（1 → 1.0）；
 *  事件指标是次数，不补小数。 */
export function formatThreshold(metric: unknown, threshold: unknown): string {
  const value = Number(threshold)
  if (!Number.isFinite(value)) return '—'
  if (isLoadMetric(metric)) return value.toFixed(1)
  const rounded = Math.round(value * 100) / 100
  return String(rounded)
}

export function opSymbol(op: unknown): '>' | '<' {
  return op === 'lt' ? '<' : '>'
}

function aggregateText(aggregate: unknown): string {
  return aggregate === 'all' ? '每个采样点' : '平均'
}

/** 系统指标：`CPU 平均 > 80% 持续 10 分钟`；负载：`负载平均 > 1.0 倍 持续 15 分钟`；
 *  事件指标：`登录失败 近 10 分钟 > 5 次`（duration 同时是滚动窗口）；
 *  证书：`证书剩余天数 < 14 天 持续 10 分钟`（聚合不适用）；
 *  磁盘健康：阈值为 0 时写「存在失败磁盘」，否则照常写比较符与阈值；
 *  磁盘温度：`磁盘温度平均 > 55°C 持续 10 分钟`（用 °C，不写 %）。 */
export function conditionText(rule: AlertRule): string {
  const label = metricLabel(rule.metric)
  const threshold = formatThreshold(rule.metric, rule.threshold)
  if (isEventMetric(rule.metric)) {
    return label + ' 近 ' + rule.duration_min + ' 分钟 ' + opSymbol(rule.op) + ' ' + threshold + ' 次'
  }
  if (isCertMetric(rule.metric)) {
    return label + ' ' + opSymbol(rule.op) + ' ' + threshold + ' 天 持续 ' + rule.duration_min + ' 分钟'
  }
  if (isDiskHealthMetric(rule.metric)) {
    if (Number(rule.threshold) !== 0) {
      return label + ' ' + opSymbol(rule.op) + ' ' + threshold + ' 持续 ' + rule.duration_min + ' 分钟'
    }
    return label + '存在失败磁盘 持续 ' + rule.duration_min + ' 分钟'
  }
  if (isDiskTempMetric(rule.metric)) {
    const aggregate = aggregateText(rule.aggregate)
    return label + aggregate + ' ' + opSymbol(rule.op) + ' ' + threshold + '°C 持续 ' + rule.duration_min + ' 分钟'
  }
  const aggregate = aggregateText(rule.aggregate)
  const unit = isLoadMetric(rule.metric) ? ' 倍' : '%'
  /* v1/v2 文案：CPU 后面留空格（拉丁缩写），内存/磁盘/负载直接接聚合词。 */
  const subject = rule.metric === 'cpu' ? label + ' ' + aggregate : label + aggregate
  return subject + ' ' + opSymbol(rule.op) + ' ' + threshold + unit + ' 持续 ' + rule.duration_min + ' 分钟'
}

/** 负载条件的小字：`4 核 × 1.0 = load1 4.0`；拿不到核数时 `1.0 = 单核满载`。 */
export function loadDetailText(rule: AlertRule, cpuCount: number | null): string {
  const factor = formatThreshold('load', rule.threshold)
  if (cpuCount != null && Number.isInteger(cpuCount) && cpuCount > 0) {
    return cpuCount + ' 核 × ' + factor + ' = load1 ' + (cpuCount * Number(rule.threshold)).toFixed(1)
  }
  return factor + ' = 单核满载'
}

/** 接口给的 cpu_count 只在是正整数时采用；其余按未知处理（不猜）。 */
export function cpuCountOf(data: { cpu_count?: unknown } | null | undefined): number | null {
  const value = Number(data?.cpu_count)
  return Number.isInteger(value) && value > 0 ? value : null
}

export interface RuleStatus {
  tone: 'muted' | 'warn' | 'danger'
  label: string
}

/** 停用优先于运行态：一条停用的 firing 规则应显示「已停用」。 */
export function ruleStatus(rule: AlertRule): RuleStatus {
  if (!rule.enabled) return { tone: 'muted', label: '已停用' }
  if (rule.state === 'firing') return { tone: 'danger', label: '告警中' }
  if (rule.state === 'pending') return { tone: 'warn', label: '待确认' }
  if (rule.state === 'ok') return { tone: 'muted', label: '正常' }
  return { tone: 'muted', label: rule.state || '未知' }
}

export interface EventKindInfo {
  label: string
  variant: 'danger' | 'ok' | 'muted' | 'warn' | 'neutral'
}

/** 事件类型；未知 kind 原样显示为 neutral，不吞掉后端新增的类型。 */
export function eventKindInfo(kind: unknown): EventKindInfo {
  const text = kind == null ? '' : String(kind)
  if (text === 'firing') return { label: '触发', variant: 'danger' }
  if (text === 'resolved') return { label: '恢复', variant: 'ok' }
  if (text === 'disabled') return { label: '停用', variant: 'muted' }
  if (text === 'error') return { label: '错误', variant: 'warn' }
  return { label: text || '未知', variant: 'neutral' }
}

/** 事件值没有单位可推断：整数原样（事件计数），其余两位小数，空值破折号。
 *  传入指标时补语义：磁盘健康 0/1 → 通过/存在失败；磁盘温度补 °C。
 *  未知指标与原来完全一致，不臆造单位。 */
export function eventValueText(value: unknown, metric?: unknown): string {
  if (value === null || value === undefined || value === '') return '—'
  const number = Number(value)
  if (!Number.isFinite(number)) return String(value)
  const rounded = Math.round(number * 100) / 100
  const text = Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(2)
  if (isDiskHealthMetric(metric)) {
    if (number === 0) return '通过'
    if (number === 1) return '存在失败'
    return text
  }
  return isDiskTempMetric(metric) ? text + '°C' : text
}

export function formatAbsolute(ts: unknown): string {
  const value = Number(ts)
  if (!Number.isFinite(value) || value <= 0) return '—'
  const date = new Date(value * 1000)
  if (Number.isNaN(date.getTime())) return '—'
  const pad = (part: number) => String(part).padStart(2, '0')
  return (
    date.getFullYear() + '-' + pad(date.getMonth() + 1) + '-' + pad(date.getDate())
    + ' ' + pad(date.getHours()) + ':' + pad(date.getMinutes()) + ':' + pad(date.getSeconds())
  )
}

/** 相对时间（秒级时间戳）；与 v1 Time 组件同口径。 */
export function relativeTime(ts: unknown, nowSecs = Math.floor(Date.now() / 1000)): string {
  const value = Number(ts)
  if (!Number.isFinite(value) || value <= 0) return '—'
  const diff = Math.max(0, Math.floor(nowSecs - value))
  if (diff < 60) return '刚刚'
  if (diff < 3600) return Math.floor(diff / 60) + ' 分钟前'
  if (diff < 86400) return Math.floor(diff / 3600) + ' 小时前'
  return Math.floor(diff / 86400) + ' 天前'
}

export function eventKey(event: AlertEvent, index: number): string {
  if (event.id !== null && event.id !== undefined) return 'e-' + String(event.id)
  return [event.ts, event.rule_id || '', event.kind, index].join('|')
}

/* ============================================================
 * 编辑器：草稿、校验、请求体
 * ============================================================ */

export interface RuleDraft {
  name: string
  metric: AlertMetric
  op: AlertOp
  threshold: string
  duration: string
  aggregate: AlertAggregate
  target: string
}

export interface RuleErrors {
  name?: string
  threshold?: string
  duration?: string
  target?: string
}

export function emptyRuleDraft(): RuleDraft {
  return {
    name: '',
    metric: 'cpu',
    op: 'gt',
    threshold: '',
    duration: '10',
    aggregate: 'avg',
    target: '',
  }
}

/** 编辑时 target 永远留空：接口不回明文，留空即沿用原地址。 */
export function ruleDraftFrom(rule: AlertRule): RuleDraft {
  return {
    name: rule.name || '',
    metric: normalizeMetric(rule.metric),
    op: rule.op === 'lt' ? 'lt' : 'gt',
    threshold: Number.isFinite(Number(rule.threshold)) ? String(rule.threshold) : '',
    duration: String(rule.duration_min ?? 10),
    aggregate: rule.aggregate === 'all' ? 'all' : 'avg',
    target: '',
  }
}

export function ruleErrors(draft: RuleDraft, { editing }: { editing: boolean }): RuleErrors {
  const errors: RuleErrors = {}

  const name = draft.name.trim()
  if (!name) errors.name = '名称不能为空'
  else if (name.length > 64) errors.name = '名称最长 64 个字符'

  const thresholdRaw = draft.threshold.trim()
  if (!thresholdRaw) {
    errors.threshold = '阈值不能为空'
  } else {
    const threshold = Number(thresholdRaw)
    if (!Number.isFinite(threshold)) {
      errors.threshold = '阈值必须是数字'
    } else if (isEventMetric(draft.metric)) {
      if (!Number.isInteger(threshold) || threshold < 0 || threshold > 1_000_000) {
        errors.threshold = '事件阈值必须是 0 到 1000000 的整数（单位：次）'
      }
    } else if (isCertMetric(draft.metric)) {
      if (!Number.isInteger(threshold) || threshold < 0 || threshold > 36_500) {
        errors.threshold = '证书阈值必须是 0 到 36500 的整数（单位：天）'
      }
    } else if (isDiskHealthMetric(draft.metric)) {
      if (threshold < 0 || threshold > 1) {
        errors.threshold = '磁盘健康阈值必须在 0 到 1 之间（0 表示只看是否存在失败）'
      }
    } else if (isDiskTempMetric(draft.metric)) {
      if (threshold <= 0 || threshold > 120) {
        errors.threshold = '磁盘温度阈值必须大于 0 且不超过 120（单位：°C）'
      }
    } else if (draft.metric === 'load') {
      if (threshold <= 0) errors.threshold = '负载阈值必须大于 0（1.0 = 单核满载）'
    } else if (threshold <= 0 || threshold > 100) {
      errors.threshold = '百分比阈值必须在 0 到 100 之间'
    }
  }

  const durationRaw = draft.duration.trim()
  if (!/^\d+$/.test(durationRaw)) {
    errors.duration = '持续时间必须是 1 到 1440 分钟的整数'
  } else {
    const duration = Number(durationRaw)
    if (duration < 1 || duration > 1440) errors.duration = '持续时间必须是 1 到 1440 分钟的整数'
  }

  const target = draft.target.trim()
  if (!target) {
    if (!editing) errors.target = 'webhook 地址不能为空'
  } else if (!/^https?:\/\//i.test(target)) {
    errors.target = 'webhook 地址必须以 http:// 或 https:// 开头'
  } else if (target.length > 2048) {
    errors.target = 'webhook 地址最长 2048 个字符'
  }

  return errors
}

export function hasRuleErrors(errors: RuleErrors): boolean {
  return Object.values(errors).some(Boolean)
}

export interface RuleBody {
  name: string
  metric: AlertMetric
  op: AlertOp
  threshold: number
  duration_min: number
  aggregate: AlertAggregate
  channel: 'webhook'
  target: string
}

/** 与 `RuleReq` 同形；创建时 target 必填，编辑时空串表示沿用。 */
export function ruleBody(draft: RuleDraft): RuleBody {
  return {
    name: draft.name.trim(),
    metric: draft.metric,
    op: draft.op,
    threshold: Number(draft.threshold.trim()),
    duration_min: Number(draft.duration.trim()),
    aggregate: draft.aggregate,
    channel: 'webhook',
    target: draft.target.trim(),
  }
}

export const DELETE_CONFIRM_TEXT = '如果它正在告警，会发一条『规则已停用』通知。'

export function deleteConfirmBody(rule: AlertRule): string {
  return '删除后不再评估这条规则。' + DELETE_CONFIRM_TEXT + '规则名称：' + rule.name + '。'
}

/* ============================================================
 * 查询钩子
 * ============================================================ */

export function useAlertRules(active: boolean) {
  const { api, status } = useServices()
  return useQuery<AlertRulesResponse>({
    queryKey: ['alerts', 'rules'],
    queryFn: () => api.get<AlertRulesResponse>('/alerts/rules'),
    enabled: status === 'authed' && active,
    placeholderData: keepPreviousData,
    staleTime: 5_000,
  })
}

export function useAlertEvents(active: boolean) {
  const { api, status } = useServices()
  return useQuery<AlertEventsResponse>({
    queryKey: ['alerts', 'events', 50],
    queryFn: () => api.get<AlertEventsResponse>('/alerts/events', { query: { limit: 50 } }),
    enabled: status === 'authed' && active,
    placeholderData: keepPreviousData,
    staleTime: 5_000,
  })
}

/** 只用于负载条件的小字。与侧栏共用同一缓存键；不在告警页签时不请求。 */
export function useCpuCount(active: boolean) {
  const { api, status } = useServices()
  return useQuery<{ cpu_count?: number | null }>({
    queryKey: ['system-info'],
    queryFn: () => api.get<{ cpu_count?: number | null }>('/system/info'),
    enabled: status === 'authed' && active,
    staleTime: 60_000,
  })
}