/* 自动化页的数据层（F-08a）：剧本库与待批准的类型、校验与纯函数。
 *
 * 纪律：
 * 1. 剧本参数一律是字符串（后端 BTreeMap<String, String>）；前端校验只是
 *    早提示，后端 Engine::check_params 仍是权威。
 * 2. ParamKind 与 crates/playbook/src/model.rs 对齐：path / int / bool /
 *    domain / unit / string / choice / secret（M17-02 起后端隐式敏感）；
 *    choice 仅有 options 时渲染 select。
 * 3. 敏感参数永远不回显：`sensitive: true` 与 `kind: 'secret'` 同等对待
 *    （即使 API 的 sensitive 是 false）。初值不用 default、不读历史值；
 *    请求必须携带真实值（后端执行需要），但参数摘要、报告、复制文本只出现
 *    <redacted>。 */

import type { RunRecord, RunStep } from './runs'
import { reportOf, statusLabel } from './runs'
import { ApiError } from './api'

/* ---------------- 剧本模型（GET /playbooks） ---------------- */

export type PlaybookParamKind =
  | 'path'
  | 'int'
  | 'bool'
  | 'domain'
  | 'unit'
  | 'string'
  | 'choice'
  | 'secret'
  | string

export interface PlaybookParam {
  name: string
  label?: string
  kind?: PlaybookParamKind
  required?: boolean
  default?: string | number | boolean | null
  help?: string
  placeholder?: string
  sensitive?: boolean
  /** 后端模型目前没有；若将来加 options/values，select 直接可用。 */
  options?: string[]
  values?: string[]
}

export interface PlaybookRollback {
  action: string
  args?: Record<string, string>
}

export interface PlaybookStep {
  id: string
  name?: string
  action: string
  args?: Record<string, string>
  on_error?: 'stop' | 'continue' | string
  timeout_secs?: number
  rollback?: PlaybookRollback | null
}

export interface PlaybookRequires {
  adopted?: string | null
}

export interface Playbook {
  id: string
  name: string
  description?: string
  category?: string
  danger?: boolean
  /** 服务端判定的危险剧本（danger/reauth/危险动作）。前端只读。 */
  requires_reauth?: boolean
  params?: PlaybookParam[]
  requires?: PlaybookRequires
  steps?: PlaybookStep[]
  /** 列表接口带；详情接口外层带。对话框只用于标记。 */
  builtin?: boolean
}

export interface PlaybookLastRun {
  id?: string
  status?: string
  started_at?: number
  dry_run?: boolean
}

export interface PlaybookListItem extends Playbook {
  builtin?: boolean
  step_count?: number
  last_run?: PlaybookLastRun | null
}

export interface PlaybooksResponse {
  items?: PlaybookListItem[]
}

export interface PlaybookDetailResponse {
  playbook?: Playbook
  builtin?: boolean
}

/** 详情接口有两种形状（{playbook,builtin} 或直接剧本）；容器页的清理弹窗也这样兼容过。 */
export function unwrapPlaybookDetail(data: PlaybookDetailResponse | Playbook | null | undefined): {
  playbook: Playbook | null
  builtin: boolean
} {
  if (!data || typeof data !== 'object') return { playbook: null, builtin: true }
  if ('playbook' in data && data.playbook) {
    return { playbook: data.playbook, builtin: (data as PlaybookDetailResponse).builtin !== false }
  }
  const playbook = data as Playbook
  if (!playbook.id) return { playbook: null, builtin: true }
  return { playbook, builtin: true }
}

/* ---------------- 剧本库的纯函数 ---------------- */

/** 按首次出现顺序分组；没有分类的归到「未分类」（与 v1 相同）。 */
export function groupByCategory(items: PlaybookListItem[] | null | undefined): Array<{
  category: string
  items: PlaybookListItem[]
}> {
  const groups: Array<{ category: string; items: PlaybookListItem[] }> = []
  const index = new Map<string, number>()
  for (const playbook of Array.isArray(items) ? items : []) {
    const category = playbook.category || '未分类'
    if (!index.has(category)) {
      index.set(category, groups.length)
      groups.push({ category, items: [] })
    }
    groups[index.get(category) as number].items.push(playbook)
  }
  return groups
}

export function paramNames(playbook: Playbook | null | undefined): string {
  const params = playbook && Array.isArray(playbook.params) ? playbook.params : []
  return params.length ? params.map((param) => param.name).join('、') : '无参数'
}

export type OriginFilter = 'all' | 'builtin' | 'custom'

/** 搜索命中名字 / id / 说明 / 分类；origin 再按内置/自定义筛。 */
export function filterPlaybooks(
  items: PlaybookListItem[] | null | undefined,
  { search = '', origin = 'all' as OriginFilter }: { search?: string; origin?: OriginFilter } = {},
): PlaybookListItem[] {
  const needle = search.trim().toLowerCase()
  return (Array.isArray(items) ? items : []).filter((playbook) => {
    if (origin === 'builtin' && playbook.builtin === false) return false
    if (origin === 'custom' && playbook.builtin !== false) return false
    if (!needle) return true
    const haystack = [playbook.name, playbook.id, playbook.description, playbook.category]
      .filter(Boolean)
      .join(' ')
      .toLowerCase()
    return haystack.includes(needle)
  })
}

/** 上次结果的措辞：预演与真跑分开（v1 同款）。 */
export function lastRunText(last: PlaybookLastRun | null | undefined): string {
  if (!last) return '—'
  return (last.dry_run ? '预演：' : '上次：') + statusLabel(last.status)
}

/* ---------------- 参数表单 ---------------- */

const KINDS = new Set(['path', 'int', 'bool', 'domain', 'unit', 'string', 'choice', 'secret'])

export function kindOf(param: PlaybookParam | null | undefined): PlaybookParamKind {
  const kind = param && typeof param.kind === 'string' ? param.kind : ''
  return KINDS.has(kind) ? kind : 'string'
}

export function paramLabel(param: PlaybookParam): string {
  return param.label || param.name
}

/** `kind: secret` 由后端隐式标为敏感（M17-02），API 的 sensitive 可能是 false。 */
export function isSensitiveParam(param: PlaybookParam | null | undefined): boolean {
  if (!param) return false
  return Boolean(param.sensitive) || kindOf(param) === 'secret'
}

export function sensitiveParams(params: PlaybookParam[] | null | undefined): PlaybookParam[] {
  return (Array.isArray(params) ? params : []).filter(isSensitiveParam)
}

export function sensitiveNames(params: PlaybookParam[] | null | undefined): string[] {
  return sensitiveParams(params).map((param) => param.name)
}

/** choice 的候选；后端没有 options 时返回空（当作普通文本）。 */
export function choiceOptions(param: PlaybookParam): string[] {
  if (kindOf(param) !== 'choice') return []
  const list = Array.isArray(param.options) ? param.options : Array.isArray(param.values) ? param.values : []
  return list.map(String)
}

/**
 * 初值三级：preset[name] → default → 空。
 * 敏感参数**一律空**：默认值也是机密，表单不回显任何历史值或内置值。
 * bool 缺省为 'false'。
 */
export function initialValues(
  params: PlaybookParam[] | null | undefined,
  preset: Record<string, unknown> = {},
): Record<string, string> {
  const values: Record<string, string> = {}
  for (const param of Array.isArray(params) ? params : []) {
    if (!param || !param.name) continue
    const kind = kindOf(param)
    if (kind === 'bool') {
      const raw = hasOwn(preset, param.name)
        ? preset[param.name]
        : isSensitiveParam(param) ? '' : param.default
      values[param.name] = String(raw ?? '').toLowerCase() === 'true' ? 'true' : 'false'
      continue
    }
    const raw = isSensitiveParam(param)
      ? ''
      : hasOwn(preset, param.name)
        ? preset[param.name]
        : param.default
    values[param.name] = raw == null ? '' : String(raw)
  }
  return values
}

function hasOwn(object: Record<string, unknown>, key: string): boolean {
  return Object.prototype.hasOwnProperty.call(object, key)
}

function utf8Length(text: string): number {
  return new TextEncoder().encode(text).length
}

/** 与 v1 `lib/validate.js` 同一套规则；返回 null 或中文原因。 */
export function pathError(value: string): string | null {
  const trimmed = value.trim()
  if (!trimmed) return '路径不能为空'
  if (utf8Length(trimmed) > 4096) return '路径过长'
  if (!trimmed.startsWith('/')) return '路径必须是绝对路径'
  if (trimmed.includes('\0')) return '路径不能含 NUL'
  if (trimmed.split('/').some((segment) => segment === '..')) return '路径不能含 ..'
  return null
}

export function domainError(value: string): string | null {
  if (value.length === 0) return '域名不能为空'
  if (value.length > 253) return '域名过长（最多 253 个字符）'
  if (value.startsWith('.') || value.endsWith('.')) return '域名不能以点开头或结尾'
  if (value.includes('..')) return '域名不能含连续的点'
  for (const label of value.toLowerCase().split('.')) {
    if (label.length === 0) return '域名不能有空标签'
    if (label.length > 63) return '每一段最多 63 个字符'
    if (label.startsWith('-') || label.endsWith('-')) return '每一段不能以连字符开头或结尾'
    if (!/^[a-z0-9-]+$/.test(label)) return '域名只能包含字母、数字和连字符'
  }
  return null
}

/** 与 zaobot_tools::UnitName 同一套字符集与长度。 */
export function unitError(value: string): string | null {
  const text = value.trim()
  if (!text) return '单元名不能为空'
  if (utf8Length(text) > 128) return '单元名过长（上限 128）'
  if (text.startsWith('-')) return '单元名不能以 - 开头'
  for (const char of text) {
    if (!/[a-zA-Z0-9:_.@-]/.test(char)) return '单元名含非法字符 `' + char + '`'
  }
  return null
}

/**
 * `kind: secret` 的口令规则（后端 zaobot_dbadmin::Secret）：
 * `[A-Za-z0-9!@#%^&*()_+=-]{8,64}`。前端提前提示，后端仍是权威。
 */
export function secretError(value: string): string | null {
  const text = value.trim()
  if (!text) return '口令不能为空'
  if (text.length < 8 || text.length > 64) return '口令长度应为 8 到 64 个字符'
  if (!/^[A-Za-z0-9!@#%^&*()_+=-]+$/.test(text)) {
    return '口令只能包含字母、数字与 !@#%^&*()_+=-'
  }
  return null
}

/** 返回 { name: 原因 }；没有错误时是空对象。 */
export function validateValues(
  params: PlaybookParam[] | null | undefined,
  values: Record<string, string> = {},
): Record<string, string> {
  const errors: Record<string, string> = {}
  for (const param of Array.isArray(params) ? params : []) {
    if (!param || !param.name) continue
    const kind = kindOf(param)
    const raw = values[param.name]
    const value = raw == null ? '' : String(raw)
    const trimmed = value.trim()

    if (param.required && trimmed === '') {
      errors[param.name] = '必填'
      continue
    }
    if (trimmed === '') continue

    if (kind === 'int') {
      if (!/^-?\d+$/.test(trimmed)) errors[param.name] = '必须是整数'
      continue
    }
    if (kind === 'path') {
      const reason = pathError(value)
      if (reason) errors[param.name] = reason
      continue
    }
    if (kind === 'domain') {
      const reason = domainError(value)
      if (reason) errors[param.name] = reason
      continue
    }
    if (kind === 'unit') {
      const reason = unitError(value)
      if (reason) errors[param.name] = reason
      continue
    }
    if (kind === 'secret') {
      const reason = secretError(value)
      if (reason) errors[param.name] = reason
      continue
    }
    if (kind === 'choice') {
      const options = choiceOptions(param)
      if (options.length && !options.includes(value)) {
        errors[param.name] = '只能从候选里选：' + options.join(' / ')
      }
      continue
    }
    if (utf8Length(value) > 256 * 1024) errors[param.name] = '过长'
  }
  return errors
}

/** 域名统一小写（后端也会小写；前端先做同一件事，避免用户以为没生效）。 */
export function normalizeDomain(value: string): string {
  return value.toLowerCase()
}

/**
 * 后端 400 的参数错误形如「参数 `dir`：路径必须是绝对路径」。把它落到字段上，
 * 原文保留（用户要看到后端实际说了什么）；识别不了就只留通用错误。
 */
export function fieldErrorFromApiError(
  error: unknown,
  params: PlaybookParam[] | null | undefined,
): { field: string | null; message: string } {
  const message = error instanceof ApiError
    ? error.display
    : error instanceof Error
      ? error.message
      : String(error)
  const known = new Set((Array.isArray(params) ? params : []).map((param) => param.name))
  const match = message.match(/参数\s*`([^`]+)`/)
  if (match && known.has(match[1])) return { field: match[1], message }
  return { field: null, message }
}

/** 提交参数：过滤空敏感值？不——空串交给后端按必填/默认处理；这里只保证字符串。 */
export function requestParams(values: Record<string, string>): Record<string, string> {
  const out: Record<string, string> = {}
  for (const key of Object.keys(values)) {
    out[key] = values[key] == null ? '' : String(values[key])
  }
  return out
}

/* ---------------- 敏感值展示 ---------------- */

/**
 * 参数摘要（如 dest=… dir=…）与展示用对象。
 * 敏感键的值替换成 <redacted>；未声明 sensitive 的键保持原样。
 */
export function maskParamEntries(
  params: Record<string, unknown> | null | undefined,
  sensitive: string[] = [],
): Array<[string, string]> {
  if (!params || typeof params !== 'object' || Array.isArray(params)) return []
  const names = new Set(sensitive)
  return Object.entries(params).map(([key, value]) => [
    key,
    names.has(key) ? '<redacted>' : String(value ?? ''),
  ])
}

export function paramsText(
  params: Record<string, unknown> | null | undefined,
  sensitive: string[] = [],
): string {
  return maskParamEntries(params, sensitive)
    .map(([key, value]) => key + '=' + value)
    .join(' ')
}

/** 把文本里的敏感实际值替换掉（草稿预演计划可能带出值）。 */
export function maskText(text: string, secretValues: string[]): string {
  let out = String(text ?? '')
  for (const secret of secretValues) {
    if (!secret) continue
    out = out.split(secret).join('<redacted>')
  }
  return out
}

/** 深度清洗报告里的字符串（不改原对象）。 */
export function maskReport<T>(report: T, secretValues: string[]): T {
  if (!secretValues.length) return report
  if (typeof report === 'string') return maskText(report, secretValues) as T
  if (Array.isArray(report)) return report.map((item) => maskReport(item, secretValues)) as T
  if (report && typeof report === 'object') {
    const out: Record<string, unknown> = {}
    for (const [key, value] of Object.entries(report as Record<string, unknown>)) {
      out[key] = maskReport(value, secretValues)
    }
    return out as T
  }
  return report
}

/** 草稿参数里真正需要清洗的值（按 sensitive 名单取得）。
 * 敏感参数可能是结构化文本（例如 app_deploy 的 params 是 JSON 字符串），
 * 预演计划/错误文本里可能只出现里面的某个口令，因此把 JSON 叶子值一并收集。 */
export function secretValuesOf(
  params: Record<string, unknown> | null | undefined,
  sensitive: string[] = [],
): string[] {
  if (!params || typeof params !== 'object' || Array.isArray(params)) return []
  const values: string[] = []
  for (const name of sensitive) {
    const value = params[name]
    if (value == null) continue
    if (typeof value === 'string') {
      const text = value.trim()
      if (!text) continue
      values.push(text)
      try {
        collectSecretLeaves(JSON.parse(text), values)
      } catch {
        /* 普通字符串不是 JSON，原值已收集 */
      }
    } else {
      collectSecretLeaves(value, values)
    }
  }
  return Array.from(new Set(values.filter((value) => value !== '')))
}

function collectSecretLeaves(value: unknown, out: string[]): void {
  if (typeof value === 'string') {
    if (value.trim()) out.push(value.trim())
    return
  }
  if (typeof value === 'number' || typeof value === 'boolean') {
    out.push(String(value))
    return
  }
  if (Array.isArray(value)) {
    for (const item of value) collectSecretLeaves(item, out)
    return
  }
  if (value && typeof value === 'object') {
    for (const item of Object.values(value as Record<string, unknown>)) collectSecretLeaves(item, out)
  }
}

/* ---------------- 待批准 ---------------- */

export interface DraftItem {
  id: string
  playbook_id?: string
  playbook_name?: string
  title?: string
  reason?: string
  params?: Record<string, unknown> | null
  dry_report?: RunStep[] | null
  status?: string
  created_by?: string
  created_at?: number
  expires_at?: number
  expires_in_secs?: number
  decided_at?: number | null
  decided_by?: string | null
  run_id?: string | null
  danger?: boolean
  /** 后端判定：批准这条提案需要输入当前密码。 */
  requires_reauth?: boolean
}

export interface DraftsResponse {
  items?: DraftItem[]
}

export interface DraftDetailResponse {
  draft?: DraftItem
}

export type DraftStatusFilter = 'draft' | 'approved' | 'rejected' | 'expired' | 'all'

export const DRAFT_STATUS_TABS: Array<{ id: DraftStatusFilter; label: string }> = [
  { id: 'draft', label: '待批准' },
  { id: 'approved', label: '已批准' },
  { id: 'rejected', label: '已拒绝' },
  { id: 'expired', label: '已过期' },
  { id: 'all', label: '全部' },
]

export function normalizeDraftStatus(value: unknown): DraftStatusFilter {
  const text = value == null ? '' : String(value)
  return DRAFT_STATUS_TABS.some((tab) => tab.id === text) ? (text as DraftStatusFilter) : 'draft'
}

/** ≥ 60 秒「N 分钟」，否则「N 秒」；0 或负数「已过期」（与 v1 相同）。 */
export function fmtTtl(secs: unknown): string {
  const value = Number(secs)
  if (!Number.isFinite(value) || value <= 0) return '已过期'
  const minutes = Math.floor(value / 60)
  return minutes > 0 ? minutes + ' 分钟' : Math.floor(value) + ' 秒'
}

export function ttlText(secs: unknown): string {
  const value = Number(secs)
  if (!Number.isFinite(value) || value <= 0) return '已过期'
  return '剩余 ' + fmtTtl(value)
}

export function isExpired(draft: DraftItem | null | undefined): boolean {
  if (!draft) return false
  const value = Number(draft.expires_in_secs)
  return Number.isFinite(value) && value <= 0
}

export function draftTitle(draft: DraftItem | null | undefined): string {
  if (!draft) return '待批准提案'
  return draft.title || draft.playbook_name || draft.playbook_id || '待批准提案'
}

export interface DraftStatusMeta {
  label: string
  tone: 'ok' | 'danger' | 'warn' | 'off' | 'pending' | 'unknown' | 'skipped'
  actionable: boolean
}

/** 状态灯与动作可用性。过期优先于 draft（服务端会先 expire 再返回）。 */
export function draftStatusMeta(draft: DraftItem | null | undefined): DraftStatusMeta {
  const status = draft && draft.status ? String(draft.status) : 'draft'
  if (status === 'draft') {
    return isExpired(draft)
      ? { label: '已过期', tone: 'warn', actionable: false }
      : { label: '待批准', tone: 'pending', actionable: true }
  }
  if (status === 'approved') return { label: '已批准', tone: 'ok', actionable: false }
  if (status === 'rejected') return { label: '已拒绝', tone: 'off', actionable: false }
  if (status === 'expired') return { label: '已过期', tone: 'warn', actionable: false }
  return { label: status || '未知', tone: 'unknown', actionable: false }
}

export function approveQuestion(
  draft: DraftItem,
  sensitive: string[] = [],
): { title: string; tone?: 'danger'; body?: string } {
  const name = draft.playbook_name || draft.playbook_id || '这个剧本'
  if (draft.danger) {
    return {
      title: '「' + name + '」被标记为谨慎剧本，确认批准执行？',
      tone: 'danger',
      body: draft.requires_reauth ? '该操作需要输入当前密码。' : undefined,
    }
  }
  const params = paramsText(draft.params, sensitive) || '无参数'
  const title = '批准后立即执行「' + name + '」，参数：' + params + '。继续？'
  return {
    title: draft.requires_reauth ? title + '该操作需要输入当前密码。' : title,
  }
}

export function rejectQuestion(draft: DraftItem): { title: string } {
  return { title: '拒绝「' + draftTitle(draft) + '」？' }
}

/* ---------------- 报告 ---------------- */

export function flattenPlan(report: unknown): string[] {
  const out: string[] = []
  for (const step of Array.isArray(report) ? report : []) {
    if (!step || !Array.isArray(step.plan)) continue
    for (const line of step.plan) out.push(String(line))
  }
  return out
}

export const STEP_STATUS_META: Record<string, { label: string; tone: 'ok' | 'danger' | 'warn' | 'off' | 'skipped' | 'pending' | 'rolled_back' | 'rollback_failed' | 'running' | 'unknown' }> = {
  ok: { label: '成功', tone: 'ok' },
  failed: { label: '失败', tone: 'danger' },
  skipped: { label: '已跳过', tone: 'skipped' },
  rolled_back: { label: '已回滚', tone: 'rolled_back' },
  rollback_failed: { label: '回滚失败', tone: 'rollback_failed' },
  running: { label: '执行中', tone: 'running' },
  queued: { label: '排队中', tone: 'pending' },
  cancelled: { label: '已中止', tone: 'warn' },
  dry_run: { label: '预演', tone: 'off' },
}

export function stepStatusMeta(status: unknown): { label: string; tone: 'ok' | 'danger' | 'warn' | 'off' | 'skipped' | 'pending' | 'rolled_back' | 'rollback_failed' | 'running' | 'unknown' } {
  const text = status == null ? '' : String(status)
  return STEP_STATUS_META[text] ?? { label: text || '未知', tone: 'unknown' }
}

export function isRollbackStep(step: RunStep, index: number, steps: RunStep[]): boolean {
  if (step.status === 'rolled_back' || step.status === 'rollback_failed') return true
  const id = String(step.id || '')
  if (id.startsWith('undo_')) return true
  return index > 0 && steps.length > 0 && index >= steps.length - 1 && Boolean(step.action === 'rollback')
}

/** 报告里可以显示的「耗时」：优先结束时间差，其次步骤 duration_ms 之和。 */
export function reportDurationMs(run: RunRecord | null | undefined): number {
  if (!run) return 0
  const started = Number(run.started_at)
  const finished = Number(run.finished_at)
  if (Number.isFinite(started) && Number.isFinite(finished) && finished >= started) {
    return Math.max(0, Math.round((finished - started) * 1000))
  }
  const total = reportOf(run).reduce((sum, step) => {
    const value = Number((step as { duration_ms?: number }).duration_ms)
    return sum + (Number.isFinite(value) ? value : 0)
  }, 0)
  return Math.max(0, Math.round(total))
}

export function durationText(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0 ms'
  if (ms < 1000) return Math.round(ms) + ' ms'
  if (ms < 60000) return (ms / 1000).toFixed(ms < 10000 ? 1 : 0) + ' 秒'
  const minutes = Math.floor(ms / 60000)
  const seconds = Math.round((ms % 60000) / 1000)
  return minutes + ' 分 ' + String(seconds).padStart(2, '0') + ' 秒'
}

export function reportCounts(run: RunRecord | null | undefined): {
  total: number
  ok: number
  failed: number
  skipped: number
  rollbacks: number
} {
  const steps = reportOf(run)
  return {
    total: steps.length,
    ok: steps.filter((step) => step.status === 'ok').length,
    failed: steps.filter((step) => step.status === 'failed').length,
    skipped: steps.filter((step) => step.status === 'skipped').length,
    rollbacks: steps.filter((step) => step.status === 'rolled_back' || step.status === 'rollback_failed').length,
  }
}

/**
 * 复制报告用的纯文本。预演/真实两套措辞；不回显任何敏感值——调用方应传
 * 后端脱敏后的 run（runs.params 与 report 已由后端替换）。
 */
export function reportText(run: RunRecord | null | undefined): string {
  if (!run) return '没有执行记录。'
  const dry = Boolean(run.dry_run)
  const lines: string[] = []
  lines.push((dry ? '预演结果' : '执行结果') + '：' + (run.playbook_name || run.playbook_id || '—'))
  lines.push('状态：' + statusLabel(run.status) + (dry ? '（未改动系统）' : ''))
  lines.push('用时：' + durationText(reportDurationMs(run)))
  if (run.started_at != null) lines.push('开始：' + formatDateTime(Number(run.started_at)))
  const params = run.params && typeof run.params === 'object' && !Array.isArray(run.params)
    ? Object.entries(run.params as Record<string, unknown>).map(([key, value]) => key + '=' + String(value)).join(' ')
    : ''
  if (params) lines.push('参数：' + params)

  const steps = reportOf(run)
  if (!steps.length) {
    lines.push('（没有步骤记录）')
  }
  steps.forEach((step, index) => {
    const meta = stepStatusMeta(step.status)
    const name = step.name || step.id || '步骤'
    const rollback = step.status === 'rolled_back' || step.status === 'rollback_failed' || String(step.id || '').startsWith('undo_')
    const duration = Number((step as { duration_ms?: number }).duration_ms)
    const parts = [String(index + 1) + '. ' + (rollback ? '回滚 ' : '') + name + ' [' + meta.label + ']']
    if (Number.isFinite(duration) && duration > 0) parts.push(durationText(duration))
    lines.push(parts.join(' · '))
    if (step.text) lines.push('   ' + step.text)
    if (step.error) lines.push('   错误：' + step.error)
    const plan = Array.isArray(step.plan) ? step.plan : []
    if (plan.length) lines.push(...plan.map((line) => '   计划：' + line))
  })
  return lines.join('\n')
}

export function triggerLabel(trigger: unknown): string {
  const text = trigger == null ? '' : String(trigger)
  if (text === 'manual') return '手动'
  if (text === 'draft') return '批准'
  if (text === 'scheduler' || text === 'schedule' || text === 'cron') return '定时'
  if (text === 'waf_apply' || text === 'waf_disable' || text === 'waf_ban') return '安全'
  return text || '—'
}

/* ---------------- 时间 ---------------- */

function pad2(value: number): string {
  return String(value).padStart(2, '0')
}

export function formatDateTime(tsSecs: number): string {
  if (!Number.isFinite(tsSecs)) return '—'
  const date = new Date(tsSecs * 1000)
  if (Number.isNaN(date.getTime())) return '—'
  return (
    String(date.getFullYear()).padStart(4, '0') + '-' + pad2(date.getMonth() + 1) + '-' + pad2(date.getDate()) +
    ' ' + pad2(date.getHours()) + ':' + pad2(date.getMinutes()) + ':' + pad2(date.getSeconds())
  )
}