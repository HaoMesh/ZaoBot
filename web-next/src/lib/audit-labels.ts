/* 审计动作 → 中文标签与色调。
 *
 * M12-20 的动作表原本在 `lib/overview.ts`（概览的最近操作共用）。M20-02 的
 * 审计页也要用，于是搬到 `lib/audit-labels.ts`，概览侧从原位置再导出一次，
 * 旧导入路径（`actionInfo` / `ACTION_META`）保持可用。两处共用同一张表：
 * 新增动作只改这里，不要再在页面里复制一份。
 *
 * 表里没有的动作原样显示（tone = neutral）。审计页的下拉里可能出现 M12-20
 * 之后新增的动作，这是预期行为，不是缺失。 */

export type ActionTone = 'ok' | 'warn' | 'bad' | 'neutral'

export const ACTION_META: Record<string, { label: string; tone: ActionTone }> = {
  login: { label: '登录', tone: 'ok' },
  logout: { label: '退出', tone: 'ok' },
  login_failed: { label: '登录失败', tone: 'bad' },
  login_locked: { label: '登录锁定', tone: 'bad' },
  password_changed: { label: '修改密码', tone: 'ok' },
  password_change_failed: { label: '改密失败', tone: 'bad' },
  password_reset: { label: '重置密码', tone: 'ok' },
  reauth_failed: { label: '再验证失败', tone: 'bad' },
  totp_enabled: { label: '启用两步验证', tone: 'ok' },
  totp_disabled: { label: '关闭两步验证', tone: 'ok' },
  totp_reset: { label: '重置两步验证', tone: 'warn' },
  bootstrap: { label: '初始化管理员', tone: 'ok' },
  provider_created: { label: '新增模型', tone: 'ok' },
  provider_updated: { label: '修改模型', tone: 'ok' },
  provider_deleted: { label: '删除模型', tone: 'ok' },
  provider_default: { label: '切换默认模型', tone: 'ok' },
  provider_probe: { label: '探测模型', tone: 'ok' },
  playbook_run: { label: '执行剧本', tone: 'ok' },
  playbook_imported: { label: '导入剧本', tone: 'ok' },
  playbook_deleted: { label: '删除剧本', tone: 'ok' },
  draft_approved: { label: '批准提案', tone: 'ok' },
  draft_rejected: { label: '驳回提案', tone: 'ok' },
  env_scan: { label: '扫描环境', tone: 'ok' },
  env_adopt: { label: '纳管', tone: 'ok' },
  env_release: { label: '解除纳管', tone: 'ok' },
  schedule_created: { label: '新增定时', tone: 'ok' },
  schedule_updated: { label: '修改定时', tone: 'ok' },
  schedule_deleted: { label: '删除定时', tone: 'ok' },
  schedule_run: { label: '定时执行', tone: 'ok' },
  schedule_skipped: { label: '定时跳过', tone: 'warn' },
  settings_changed: { label: '修改设置', tone: 'ok' },
  site_log_clear: { label: '清空站点日志', tone: 'warn' },
  log_clear: { label: '清空应用日志', tone: 'warn' },
  agent_chat: { label: '对话', tone: 'ok' },
  agent_chat_failed: { label: '对话失败', tone: 'bad' },
}

/** 表里没有的动作：原样显示、普通色。 */
export function actionInfo(action: string): { label: string; tone: ActionTone } {
  return ACTION_META[action] || { label: action, tone: 'neutral' }
}
