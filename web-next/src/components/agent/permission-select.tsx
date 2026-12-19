/* Bot 权限选择（对话输入框底栏）。
 *
 * 值保存在 lib/agent/store，随每次对话请求发送；单管理员界面提供
 * 只读 / 标准 / 高信任三档。 */

import {
  AGENT_PERMISSIONS,
  permissionLabel,
  type AgentPermission,
} from '@/lib/agent/constants'
import { useAgentState, useAgentStore } from '@/lib/agent/store'
import { NativeSelect } from '@/components/ui/native-select'

export function AgentPermissionSelect({ compact = false, note = true }: { compact?: boolean; note?: boolean }) {
  const store = useAgentStore()
  const state = useAgentState()
  const current = AGENT_PERMISSIONS.find((item) => item.id === state.permission)
  const blocked = state.chat.busy || state.bots.status === 'loading'
  const noteText = state.chat.busy
    ? '对话进行中，当前能力仍属于正在运行的 Bot。'
    : '实际能力 = 请求模式 ∩ Bot 上限；requires_reauth 始终不能由 Bot 直接执行。'
  return (
    <label
      className="agent-permission flex items-center gap-1.5 whitespace-nowrap text-xs text-ink-3"
      title={blocked ? noteText : `${current?.hint || ''} ${noteText}`}
    >
      {compact ? (
        <span className="sr-only">权限</span>
      ) : (
        <span>权限</span>
      )}
      <NativeSelect
        aria-label="Bot 权限"
        size="sm"
        className="text-xs text-ink-2"
        value={state.permission}
        disabled={blocked}
        onChange={(event) => store.setPermission(event.target.value as AgentPermission)}
      >
        {AGENT_PERMISSIONS.map((item) => (
          <option key={item.id} value={item.id}>
            {item.label}
          </option>
        ))}
      </NativeSelect>
      <span className="sr-only">当前权限：{permissionLabel(state.permission)}</span>
      {blocked ? <span className="sr-only">{noteText}</span> : null}
      {note ? <span className="agent-permission__note hidden max-w-[18rem] truncate text-[11px] text-ink-3 min-[1180px]:inline">{noteText}</span> : null}
    </label>
  )
}
