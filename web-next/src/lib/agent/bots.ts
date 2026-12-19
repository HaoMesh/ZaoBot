/* ZAO-01/ZAO-02 HTTP 契约：Bot、显式记忆、例行任务定义与执行回执。
 * 只组合现有 Api，不改变同源认证、重试、超时或 ApiError.code 语义。 */

import { ApiError, type Api } from '@/lib/api'

export interface BotCapabilities {
  propose: boolean
  execute_low_risk: boolean
  execute_dangerous: boolean
}

export interface BotLimits {
  max_steps: number | null
  max_history_messages: number | null
  max_tool_result_chars: number | null
}

export interface Bot {
  id: string
  name: string
  avatar: string | null
  instructions: string
  provider_id: string | null
  capabilities: BotCapabilities
  limits: BotLimits
  is_default: boolean
  created_at: number
  updated_at: number
}

export type BotInput = Pick<Bot, 'name' | 'avatar' | 'instructions' | 'provider_id' | 'capabilities' | 'limits'>

export interface BotMemory {
  id: string
  bot_id: string
  title: string
  content: string
  source_session_id: string | null
  created_at: number
  updated_at: number
}

export type MemoryInput = Pick<BotMemory, 'title' | 'content' | 'source_session_id'>

/** 全局知识库文档：所有 Bot 共用，不绑定任何一个 Bot。 */
export interface KnowledgeDocument {
  id: string
  title: string
  content: string
  enabled: boolean
  created_at: number
  updated_at: number
}

export type KnowledgeInput = Pick<KnowledgeDocument, 'title' | 'content' | 'enabled'>

export type RoutineTaskType = 'host_inspect' | 'site_backup' | 'db_dump'

export const ROUTINE_TASK_TYPES: ReadonlyArray<{ id: RoutineTaskType; label: string }> = [
  { id: 'host_inspect', label: '主机巡检' },
  { id: 'site_backup', label: '站点备份' },
  { id: 'db_dump', label: '数据库导出' },
]

export type RoutineSection = 'host' | 'resources' | 'disks' | 'failed_services' | 'security'

export const ROUTINE_SECTIONS: ReadonlyArray<{ id: RoutineSection; label: string }> = [
  { id: 'host', label: '主机信息' },
  { id: 'resources', label: '资源用量' },
  { id: 'disks', label: '磁盘用量' },
  { id: 'failed_services', label: '失败服务' },
  { id: 'security', label: '安全摘要' },
]

export type RoutineRunStatus = 'queued' | 'running' | 'ok' | 'failed' | 'skipped' | 'interrupted'
export type RoutineDeliveryStatus = 'not_requested' | 'pending' | 'sent' | 'failed'
export type RoutineBlockedReason =
  | 'disabled'
  | 'capability_denied'
  | 'invalid_schedule'
  | 'invalid_params'
  | 'policy_changed'

/** ZAO-02 定义。运行态字段全部可选：ZAO-01 旧响应没有这些字段，也不能假装已支持执行。 */
export interface BotRoutine {
  id: string
  bot_id: string
  name: string
  instruction: string
  task_type: RoutineTaskType
  params: Record<string, unknown>
  schedule: string | null
  enabled: boolean
  /** 后端明确给出是否存在 queued/running 回执；优先于 last_status。 */
  active?: boolean
  effective_enabled?: boolean
  blocked_reason?: RoutineBlockedReason | null
  next_run_at?: number | null
  last_run_at?: number | null
  last_status?: RoutineRunStatus | null
  config_revision?: number
  schedule_timezone?: string | null
  created_at: number
  updated_at: number
}

export type RoutineInput = Pick<BotRoutine, 'name' | 'instruction' | 'task_type' | 'params' | 'schedule' | 'enabled'>

/** 回执：routine_name 是创建时快照；报告是服务端构造的有界 DTO。 */
export interface BotRoutineRun {
  id: string
  routine_id: string
  routine_name: string
  bot_id: string
  task_type: RoutineTaskType
  scheduled_at: number
  started_at: number | null
  finished_at: number | null
  execution_status: RoutineRunStatus
  execution_kind: 'schedule' | 'manual'
  delivery_status: RoutineDeliveryStatus
  /** ZAO-NOTIFY-01：投递失败的安全摘要与尝试时间；旧响应没有这两个字段。 */
  delivery_error?: string | null
  delivery_attempted_at?: number | null
  config_revision: number
  policy_revision: number
  error_code: string | null
  report?: unknown
  playbook_run_id: string | null
  created_at: number
  updated_at: number
}

export interface RoutineRunsPage {
  items: BotRoutineRun[]
  /** 不透明游标；没有下一页时为 null/缺失。兼容后端可能使用的 next 字段。 */
  next_cursor?: string | null
  next?: string | null
}

/** ZAO-NOTIFY-01：单个例行任务的通知配置。
 * GET/PUT 响应绝不包含 Webhook URL 或密文；`last_status/last_error` 只是最近回执的摘要。 */
export interface RoutineNotification {
  enabled: boolean
  configured: boolean
  on_success: boolean
  on_failure: boolean
  on_skipped: boolean
  last_status?: RoutineDeliveryStatus | null
  /** 后端已脱敏的安全摘要；前端仍会做有界截断与 URL 遮盖。 */
  last_error?: string | null
}

/** PUT 只写字段：URL 留空表示不修改；空字符串表示清除地址并停用。 */
export interface RoutineNotificationInput {
  enabled?: boolean
  webhook_url?: string
  on_success?: boolean
  on_failure?: boolean
  on_skipped?: boolean
}

/** POST test 的响应；status 可能是投递状态或 HTTP 状态码，未知文本不展示。 */
export interface RoutineNotificationTestResponse {
  ok?: boolean
  status?: string | number | null
}

export interface ItemResponse<T> { item: T }
export interface ItemsResponse<T> { items: T[] }

export const BOT_MEMORY_TITLE_MAX = 120
export const BOT_MEMORY_CONTENT_MAX = 2000
export const BOT_KNOWLEDGE_TITLE_MAX = 120
export const BOT_KNOWLEDGE_CONTENT_MAX = 5000

export function botPath(id: string): string {
  return '/bots/' + encodeURIComponent(id)
}

export function memoryPath(botId: string, memoryId?: string): string {
  return botPath(botId) + '/memories' + (memoryId ? '/' + encodeURIComponent(memoryId) : '')
}

export function knowledgePath(knowledgeId?: string): string {
  return '/knowledge' + (knowledgeId ? '/' + encodeURIComponent(knowledgeId) : '')
}

export function routinePath(botId: string, routineId?: string): string {
  return botPath(botId) + '/routines' + (routineId ? '/' + encodeURIComponent(routineId) : '')
}

/** 回执游标分页：GET …/routines/{routine_id}/runs?limit=20&cursor=… */
export function routineRunsPath(botId: string, routineId: string): string {
  return routinePath(botId, routineId) + '/runs'
}

/** 手动执行一次已保存配置：POST …/routines/{routine_id}/run（请求体为空对象）。 */
export function routineRunNowPath(botId: string, routineId: string): string {
  return routinePath(botId, routineId) + '/run'
}

/** ZAO-NOTIFY-01：GET/PUT …/routines/{routine_id}/notification；test 追加 /test。 */
export function routineNotificationPath(botId: string, routineId: string): string {
  return routinePath(botId, routineId) + '/notification'
}

export function routineNotificationTestPath(botId: string, routineId: string): string {
  return routineNotificationPath(botId, routineId) + '/test'
}

/** 列表与设置对话框共用的 query key；切换 Bot/routine 自动隔离缓存。 */
export function routineNotificationQueryKey(botId: string, routineId: string) {
  return ['agent', 'routine-notification', botId, routineId] as const
}

/* 现有 Api 没有 patch()。Bot PATCH 复用同源 raw() 的认证/错误语义，
 * 只显式发送 JSON；不修改全局传输层，也不把 PATCH 伪装成 POST。 */
async function patchJson<T>(api: Api, path: string, input: unknown): Promise<T> {
  const response = await api.raw(path, {
    method: 'PATCH',
    body: JSON.stringify(input),
    headers: { 'content-type': 'application/json' },
  })
  const text = await response.text()
  if (!text.trim()) throw new Error('响应不是 JSON')
  try {
    return JSON.parse(text) as T
  } catch {
    throw new Error('响应不是 JSON')
  }
}

export function createBotApi(api: Api) {
  return {
    list: () => api.get<ItemsResponse<Bot>>('/bots'),
    get: (id: string) => api.get<ItemResponse<Bot>>(botPath(id)),
    update: (id: string, input: Partial<BotInput>) =>
      patchJson<ItemResponse<Bot>>(api, botPath(id), input),
    memories: (botId: string) => api.get<ItemsResponse<BotMemory>>(memoryPath(botId)),
    createMemory: (botId: string, input: MemoryInput) => api.post<ItemResponse<BotMemory>>(memoryPath(botId), input),
    updateMemory: (botId: string, memoryId: string, input: Partial<MemoryInput>) =>
      patchJson<ItemResponse<BotMemory>>(api, memoryPath(botId, memoryId), input),
    deleteMemory: (botId: string, memoryId: string) => api.del<{ ok: boolean }>(memoryPath(botId, memoryId)),
    knowledge: () => api.get<ItemsResponse<KnowledgeDocument>>(knowledgePath()),
    createKnowledge: (input: KnowledgeInput) =>
      api.post<ItemResponse<KnowledgeDocument>>(knowledgePath(), input),
    updateKnowledge: (knowledgeId: string, input: Partial<KnowledgeInput>) =>
      patchJson<ItemResponse<KnowledgeDocument>>(api, knowledgePath(knowledgeId), input),
    deleteKnowledge: (knowledgeId: string) =>
      api.del<{ ok: boolean }>(knowledgePath(knowledgeId)),
    routines: (botId: string) => api.get<ItemsResponse<BotRoutine>>(routinePath(botId)),
    routine: (botId: string, routineId: string) =>
      api.get<ItemResponse<BotRoutine>>(routinePath(botId, routineId)),
    createRoutine: (botId: string, input: RoutineInput) => api.post<ItemResponse<BotRoutine>>(routinePath(botId), input),
    updateRoutine: (botId: string, routineId: string, input: Partial<RoutineInput>) =>
      patchJson<ItemResponse<BotRoutine>>(api, routinePath(botId, routineId), input),
    deleteRoutine: (botId: string, routineId: string) => api.del<{ ok: boolean }>(routinePath(botId, routineId)),
    routineRuns: (
      botId: string,
      routineId: string,
      options: { limit?: number; cursor?: string | null } = {},
    ) => api.get<RoutineRunsPage>(routineRunsPath(botId, routineId), {
      query: { limit: options.limit ?? 20, cursor: options.cursor || undefined },
    }),
    runRoutine: (botId: string, routineId: string) =>
      api.post<ItemResponse<BotRoutineRun>>(routineRunNowPath(botId, routineId), {}),
    routineNotification: (botId: string, routineId: string) =>
      api.get<ItemResponse<RoutineNotification>>(routineNotificationPath(botId, routineId)),
    updateRoutineNotification: (botId: string, routineId: string, input: RoutineNotificationInput) =>
      api.put<ItemResponse<RoutineNotification>>(routineNotificationPath(botId, routineId), input),
    testRoutineNotification: (botId: string, routineId: string) =>
      api.post<RoutineNotificationTestResponse>(routineNotificationTestPath(botId, routineId)),
  }
}

export type BotApi = ReturnType<typeof createBotApi>

/** 可能含敏感输入的 invalid_memory 不展示后端原文，避免把输入回显到界面。 */
export function safeBotError(error: unknown, fallback = '操作失败，请重试。'): string {
  if (error instanceof ApiError) {
    if (error.code === 'invalid_memory') return '记忆内容包含不支持的控制字符或疑似密钥，请修改后重试。'
    if (error.code === 'invalid_knowledge') return '知识内容包含不支持的控制字符或疑似密钥，请修改后重试。'
    if (error.code === 'invalid_bot') return 'Bot 信息不符合要求，请检查名称、指令、能力与上限。'
    if (error.code === 'invalid_routine') return '例行任务定义不符合要求，请检查名称、指令与计划。'
    if (error.code === 'default_bot_protected') return '默认 Bot 不可删除。'
    if (error.code === 'bot_has_sessions') return '该 Bot 仍有会话、运行或提案引用，请先处理这些记录后再删除。'
    if (error.code === 'bot_mismatch') return '会话不属于当前 Bot，请重新选择会话。'
    if (error.code === 'bot_chat_active') return '该 Bot 有进行中的对话，请先停止并等待结束。'
    if (error.code === 'provider_in_use') return '该模型仍被 Bot 使用，请先清除 Bot 的固定模型选择。'
    if (error.code === 'not_found') return '内容不存在或不属于当前 Bot。'
    if (error.code === 'permission_denied') return '当前 Bot 的能力上限不足，操作未执行。'
    if (error.kind === 'network' || error.kind === 'timeout') return error.display
  }
  return error instanceof Error && error.message ? error.message : fallback
}

/**
 * 例行任务错误的安全文案：只按稳定 error code 映射，不回显后端原文。
 * 未知 HTTP 错误也退回通用文案，避免把参数/路径/secret 形状的文本带进界面。
 */
export function safeRoutineError(error: unknown, fallback = '操作失败，请重试。'): string {
  if (error instanceof ApiError) {
    switch (error.code) {
      case 'invalid_routine':
        return '例行任务配置不符合要求，请检查名称、计划、任务类型与参数。'
      case 'routine_active':
        return '该例行任务仍有排队或执行中的回执；编辑、删除或再次手动执行前请先等待本次结束。'
      case 'routine_busy':
        return '任务状态正在变化，请稍后重试。'
      case 'routine_policy_changed':
        return 'Bot 能力或剧本策略已变化，本次未执行；请先暂停再重新启用，重新确认授权。'
      case 'routine_not_managed':
        return '备份目标已不受面板管理（站点被删除/转为外部站、连接被删除/换绑，或使用了 Docker 托管连接），请重新选择。'
      case 'permission_denied':
        return 'Bot 缺少低风险执行上限，操作未执行。请在「管理 Bot」中打开低风险执行。'
      case 'not_found':
        return '例行任务不存在或不属于当前 Bot。'
      case 'invalid_bot':
        return 'Bot 信息不符合要求，操作未执行。'
      case 'bot_has_sessions':
        return '该 Bot 仍有运行或提案引用，不能删除。'
      default:
        break
    }
    if (error.kind === 'network' || error.kind === 'timeout') return error.display
    if (error.kind === 'aborted') return '请求已取消。'
    return fallback
  }
  return fallback
}

export function routineTaskLabel(value: unknown): string {
  return ROUTINE_TASK_TYPES.find((item) => item.id === value)?.label || '未知类型'
}

const ROUTINE_STATUS_LABELS: Record<RoutineRunStatus, string> = {
  queued: '排队中',
  running: '执行中',
  ok: '成功',
  failed: '失败',
  skipped: '已跳过',
  interrupted: '已中断',
}

export function routineStatusLabel(status: unknown): string {
  const text = typeof status === 'string' ? status : ''
  return ROUTINE_STATUS_LABELS[text as RoutineRunStatus] || '未知'
}

const ROUTINE_DELIVERY_LABELS: Record<RoutineDeliveryStatus, string> = {
  not_requested: '不发送通知',
  pending: '待发送',
  sent: '已发送',
  failed: '发送失败',
}

export function routineDeliveryLabel(status: unknown): string {
  const text = typeof status === 'string' ? status : ''
  return ROUTINE_DELIVERY_LABELS[text as RoutineDeliveryStatus] || '未知'
}

/** 只接受契约里的四种投递状态；旧/异常响应一律回退为 null，不猜。 */
export function normalizeRoutineDeliveryStatus(value: unknown): RoutineDeliveryStatus | null {
  return typeof value === 'string' && Object.prototype.hasOwnProperty.call(ROUTINE_DELIVERY_LABELS, value)
    ? (value as RoutineDeliveryStatus)
    : null
}

/** 通知配置的防御性归一化：旧后端可能没有这些字段，缺失时按“未配置、成功/失败开、跳过关”。 */
export function normalizeRoutineNotification(value: unknown): RoutineNotification {
  const record = value && typeof value === 'object' ? (value as Record<string, unknown>) : {}
  return {
    enabled: record.enabled === true,
    configured: record.configured === true,
    on_success: record.on_success !== false,
    on_failure: record.on_failure !== false,
    on_skipped: record.on_skipped === true,
    last_status: normalizeRoutineDeliveryStatus(record.last_status),
    last_error: safeDeliveryError(record.last_error),
  }
}

/**
 * 投递错误摘要的展示文本：React 按文本渲染，这里再做控制字符清理、URL 遮盖
 * 与 300 字符上限。后端保证不含 URL；前端兜底避免日志/响应回归时把 token 带进界面。
 */
export function safeDeliveryError(value: unknown): string | null {
  if (typeof value !== 'string') return null
  const cleaned = value
    .replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
  if (!cleaned) return null
  const redacted = cleaned.replace(/https?:\/\/\S+/gi, '（地址已隐藏）')
  return redacted.length > 300 ? redacted.slice(0, 300) + '…' : redacted
}

/** Webhook URL 的客户端预校验；与现有告警 Webhook 的长度/协议边界一致，服务端仍是权威。 */
export function routineNotificationUrlError(
  value: string,
  { required = false }: { required?: boolean } = {},
): string | null {
  const text = value.trim()
  if (!text) return required ? '启用通知前请填写 Webhook 地址。' : null
  if (text.length > 2048) return 'Webhook 地址最长 2048 个字符。'
  let parsed: URL
  try {
    parsed = new URL(text)
  } catch {
    return 'Webhook 地址必须是合法的 http:// 或 https:// URL。'
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    return 'Webhook 地址只接受 http:// 或 https://。'
  }
  if (!parsed.hostname) return 'Webhook 地址缺少主机名。'
  return null
}

/** 测试发送结果的安全文案：只使用 ok 与已知投递状态/数字 HTTP 状态，绝不回显未知文本。 */
export function routineNotificationTestText(result: unknown): { ok: boolean; text: string } {
  const record = result && typeof result === 'object' ? (result as Record<string, unknown>) : {}
  const status = record.status
  const ok = record.ok === true || (record.ok !== false && status === 'sent')
  const httpStatus = typeof status === 'number' && Number.isInteger(status) && status >= 100 && status <= 599
  if (ok) {
    return { ok: true, text: httpStatus ? '测试发送成功（HTTP ' + status + '）。' : '测试发送成功。' }
  }
  return {
    ok: false,
    text: httpStatus
      ? '测试发送失败（HTTP ' + status + '）。请检查地址与接收端。'
      : '测试发送失败，请检查 Webhook 地址与接收端。',
  }
}

/**
 * 通知设置错误的安全文案：只按稳定 error code 映射；URL/密文/后端原文绝不进入界面。
 * 后端若复用 `invalid_routine` 或新增 notification 专属 code，都落到同一句可操作提示。
 */
export function safeRoutineNotificationError(error: unknown, fallback = '通知设置操作失败，请重试。'): string {
  if (error instanceof ApiError) {
    switch (error.code) {
      case 'invalid_routine':
      case 'invalid_notification':
      case 'invalid_routine_notification':
      case 'invalid_notify':
      case 'invalid_webhook':
      case 'invalid_webhook_url':
      case 'invalid_url':
      case 'invalid_target':
      case 'url_invalid':
        return '通知配置不符合要求，请检查 Webhook 地址与通知事件。'
      case 'notification_not_configured':
      case 'routine_notification_not_configured':
      case 'notify_not_configured':
        return '尚未保存通知配置，请先保存 Webhook 地址后再测试。'
      case 'notification_test_failed':
      case 'routine_notification_test_failed':
        return '测试发送失败，请检查 Webhook 地址与接收端；不会自动重试。'
      case 'not_found':
        return '例行任务不存在或不属于当前 Bot。'
      case 'permission_denied':
        return '当前账号无权修改该例行任务的通知设置。'
      case 'routine_active':
        return '该例行任务仍在排队或执行中，请稍后重试。'
      case 'routine_busy':
        return '任务状态正在变化，请稍后重试。'
      default:
        break
    }
    if (error.kind === 'network' || error.kind === 'timeout') return error.display
    if (error.kind === 'aborted') return '请求已取消。'
    return fallback
  }
  return fallback
}

const ROUTINE_BLOCKED_LABELS: Record<RoutineBlockedReason, string> = {
  disabled: '已暂停',
  capability_denied: '缺少低风险执行上限',
  invalid_schedule: '计划表达式无效',
  invalid_params: '参数无效',
  policy_changed: '授权策略已变化，需重新启用',
}

export function routineBlockedLabel(reason: unknown): string | null {
  if (reason == null || reason === '') return null
  const text = typeof reason === 'string' ? reason : ''
  return ROUTINE_BLOCKED_LABELS[text as RoutineBlockedReason] || '配置有问题'
}

/** 回执错误码的中文映射；不渲染后端原始 error 文本。 */
const ROUTINE_ERROR_LABELS: Record<string, string> = {
  invalid_config: '配置无效',
  invalid_params: '参数无效',
  capability_denied: 'Bot 能力上限不足',
  policy_changed: '授权策略已变化，需重新启用',
  late: '错过执行窗口（迟到超过 10 分钟）',
  timezone_changed: '时区已变化，本次跳过',
  overlap: '上一次仍在执行，本次已跳过',
  gate_busy: '其他任务占用执行通道，本次已跳过',
  task_failed: '任务执行失败',
  interrupted: '服务重启，执行中断（不会自动补跑）',
  site_not_managed: '站点或连接已不受面板管理',
}

export function routineErrorText(code: unknown): string | null {
  if (code == null || code === '') return null
  const text = typeof code === 'string' ? code : ''
  const known = ROUTINE_ERROR_LABELS[text]
  if (known) return known
  const safe = /^[a-z0-9_]{1,64}$/.test(text) ? text : '未知'
  return '执行失败（' + safe + '）'
}

/** 只有后端明确给出 effective_enabled=true 才算正在生效；不把 enabled 当成功。 */
export function routineEffectiveEnabled(routine: Pick<BotRoutine, 'effective_enabled'>): boolean {
  return routine.effective_enabled === true
}

/** 有排队/执行中的回执：修改执行配置、删除与再次手动执行都会被后端拒绝。
 * `active` 是后端直接判定的权威值；旧响应缺少该字段时才回退到 last_status。
 * 手动执行进行中而计划 occurrence 因 overlap 记为 skipped 时，仍必须按 active 禁用操作。 */
export function routineIsActive(routine: Pick<BotRoutine, 'active' | 'last_status'>): boolean {
  if (routine.active === true) return true
  if (routine.active === false) return false
  return routine.last_status === 'queued' || routine.last_status === 'running'
}

/** 启用与手动执行共用的安全文案：写入范围、不调模型、不执行命令、不重试、不补跑。 */
export function routineSafetyText(taskType: RoutineTaskType): string {
  const write = taskType === 'host_inspect' ? '仅只读采集，不写入文件' : '写入固定备份目录'
  return write + '；不会调用模型，不会执行命令；失败不自动重试，停机不补跑'
}
