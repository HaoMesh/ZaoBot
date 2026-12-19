import type { Bot, BotMemory, BotRoutine, BotRoutineRun, RoutineNotification } from '@/lib/agent/bots'

export const bot_default_1: Bot = {
  id: 'bot_default_1', name: '默认 Bot', avatar: null, instructions: '', provider_id: null,
  capabilities: { propose: true, execute_low_risk: false, execute_dangerous: false },
  limits: { max_steps: null, max_history_messages: null, max_tool_result_chars: null },
  is_default: true, created_at: 1, updated_at: 1,
}
export const bot_site: Bot = {
  ...bot_default_1, id: 'bot_site', name: '网站助手', avatar: 'W', instructions: '关注网站可用性。', is_default: false, created_at: 2,
}
export const memory_a: BotMemory = {
  id: 'mem_a', bot_id: bot_default_1.id, title: '默认偏好', content: '默认 Bot 的记忆。', source_session_id: null, created_at: 1, updated_at: 1,
}
export const memory_b: BotMemory = {
  id: 'mem_b', bot_id: bot_site.id, title: '网站偏好', content: '网站 Bot 的记忆。', source_session_id: null, created_at: 2, updated_at: 2,
}

/* ZAO-02 例行任务夹具。时间用固定的本地可读秒值（2026-11-20 前后）。 */
export const routine_inspect: BotRoutine = {
  id: 'br_inspect', bot_id: bot_default_1.id, name: '每日巡检',
  instruction: '关注磁盘与失败服务。', task_type: 'host_inspect',
  params: { sections: ['host', 'disks', 'failed_services', 'security'] },
  schedule: '0 9 * * *', enabled: false,
  active: false, effective_enabled: false, blocked_reason: 'disabled',
  next_run_at: null, last_run_at: 1763600000, last_status: 'ok',
  config_revision: 2, schedule_timezone: 'Asia/Shanghai', created_at: 1760000000, updated_at: 1763600000,
}
export const routine_backup: BotRoutine = {
  id: 'br_backup', bot_id: bot_default_1.id, name: '站点夜间备份',
  instruction: '', task_type: 'site_backup', params: { site: 'example.com' },
  schedule: '0 3 * * *', enabled: true,
  active: false, effective_enabled: true, blocked_reason: null,
  next_run_at: 1763683200, last_run_at: 1763600000, last_status: 'ok',
  config_revision: 3, schedule_timezone: 'Asia/Shanghai', created_at: 1760000000, updated_at: 1763600000,
}

/* ZAO-NOTIFY-01 通知配置夹具；响应形状按任务书，不含 URL/密文。 */
export const routine_notify_enabled: RoutineNotification = {
  enabled: true, configured: true,
  on_success: true, on_failure: true, on_skipped: false,
  last_status: 'sent', last_error: null,
}
export const routine_notify_disabled: RoutineNotification = {
  enabled: false, configured: true,
  on_success: true, on_failure: true, on_skipped: false,
  last_status: 'failed', last_error: 'HTTP 500：接收端拒绝',
}
export const routine_notify_empty: RoutineNotification = {
  enabled: false, configured: false,
  on_success: true, on_failure: true, on_skipped: false,
  last_status: null, last_error: null,
}
export const routine_run_queued: BotRoutineRun = {
  id: 'brr_queued', routine_id: routine_inspect.id, routine_name: routine_inspect.name,
  bot_id: bot_default_1.id, task_type: 'host_inspect', scheduled_at: 1763600000,
  started_at: null, finished_at: null, execution_status: 'queued', execution_kind: 'schedule',
  delivery_status: 'not_requested', config_revision: 2, policy_revision: 1,
  error_code: null, report: {}, playbook_run_id: null, created_at: 1763600000, updated_at: 1763600000,
}
export const routine_run_ok: BotRoutineRun = {
  id: 'brr_ok', routine_id: routine_inspect.id, routine_name: routine_inspect.name,
  bot_id: bot_default_1.id, task_type: 'host_inspect', scheduled_at: 1763599000,
  started_at: 1763599001, finished_at: 1763599003, execution_status: 'ok', execution_kind: 'schedule',
  delivery_status: 'not_requested', config_revision: 2, policy_revision: 1,
  error_code: null, report: { schema_version: 1, partial: false, sections: { host: { hostname: 'frf' } } },
  playbook_run_id: null, created_at: 1763599000, updated_at: 1763599003,
}
export const routine_run_skipped: BotRoutineRun = {
  id: 'brr_skipped', routine_id: routine_inspect.id, routine_name: routine_inspect.name,
  bot_id: bot_default_1.id, task_type: 'host_inspect', scheduled_at: 1763598000,
  started_at: null, finished_at: null, execution_status: 'skipped', execution_kind: 'schedule',
  delivery_status: 'not_requested', config_revision: 2, policy_revision: 1,
  error_code: 'gate_busy', report: {}, playbook_run_id: null, created_at: 1763598000, updated_at: 1763598050,
}
export const routine_run_running: BotRoutineRun = {
  id: 'brr_running', routine_id: routine_inspect.id, routine_name: routine_inspect.name,
  bot_id: bot_default_1.id, task_type: 'host_inspect', scheduled_at: 1763597000,
  started_at: 1763597002, finished_at: null, execution_status: 'running', execution_kind: 'manual',
  delivery_status: 'not_requested', config_revision: 2, policy_revision: 1,
  error_code: null, report: {}, playbook_run_id: null, created_at: 1763597000, updated_at: 1763597002,
}
export const routine_run_backup: BotRoutineRun = {
  id: 'brr_backup', routine_id: routine_backup.id, routine_name: routine_backup.name,
  bot_id: bot_default_1.id, task_type: 'site_backup', scheduled_at: 1763500000,
  started_at: 1763500001, finished_at: 1763500030, execution_status: 'ok', execution_kind: 'schedule',
  delivery_status: 'not_requested', config_revision: 3, policy_revision: 2,
  error_code: null, report: {}, playbook_run_id: 'run_site_backup_1', created_at: 1763500000, updated_at: 1763500030,
}
/** ZAO-NOTIFY-01：执行成功且通知已发送；旧响应没有 delivery_* 扩展字段。 */
export const routine_run_delivered: BotRoutineRun = {
  ...routine_run_ok, id: 'brr_delivered',
  delivery_status: 'sent', delivery_attempted_at: 1763599010,
}
/** 执行成功但通知失败：执行结果不变，仅回执的投递状态失败。 */
export const routine_run_delivery_failed: BotRoutineRun = {
  ...routine_run_ok, id: 'brr_delivery_failed',
  delivery_status: 'failed', delivery_error: 'HTTP 500：接收端拒绝', delivery_attempted_at: 1763599015,
}
