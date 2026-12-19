/* 进程受控动作的数据层（M22-04）。
 *
 * 三个动作全部映射到 per-op 内置剧本，真实执行只走 `runs.dryThenRun`
 * （POST /playbooks/{id}/run）。本文件**没有**任何 `/processes/...` 写请求，
 * 也不导入 components/pages（v2 guards）。
 *
 * 可用性只做界面禁用与原因提示，不是安全边界：动作层会重新校验
 * pid/comm/start_ticks/start_time、保护名单、confirm 与密码。
 */

import type { ProcessItem } from './processes'

export type ProcessActionOp = 'terminate' | 'kill' | 'renice'

export interface ProcessActionDef {
  op: ProcessActionOp
  label: string
  playbook: string
  /** 界面上写明的后果；与动作层 process_policy 文案保持同一语义。 */
  consequence: string
  /** 破坏性最强的强制结束用 danger 样式。 */
  tone: 'danger' | 'warn'
}

export const PROCESS_ACTIONS: ReadonlyArray<ProcessActionDef> = [
  {
    op: 'terminate',
    label: '终止',
    playbook: 'process_terminate',
    consequence:
      '发送 SIGTERM：请求进程正常退出；进程可能忽略或延迟处理，面板不会自动升级为强制结束。',
    tone: 'warn',
  },
  {
    op: 'kill',
    label: '强制结束',
    playbook: 'process_kill',
    consequence:
      '发送 SIGKILL：立即强制结束进程，未保存的数据会丢失；服务不会自动重启。',
    tone: 'danger',
  },
  {
    op: 'renice',
    label: '降低优先级',
    playbook: 'process_renice',
    consequence:
      '降低进程调度优先级（nice +1..+19，最多到 19）：不会结束进程，只减少它获得的 CPU。',
    tone: 'warn',
  },
]

export function processActionDef(op: ProcessActionOp): ProcessActionDef {
  const found = PROCESS_ACTIONS.find((action) => action.op === op)
  if (!found) throw new Error('未知进程动作：' + op)
  return found
}

export function processActionPlaybook(op: ProcessActionOp): string {
  return processActionDef(op).playbook
}

export function processActionNeedsNice(op: ProcessActionOp): boolean {
  return op === 'renice'
}

export interface ProcessActionAvailability {
  enabled: boolean
  reason?: string
}

const ALLOWED: ProcessActionAvailability = { enabled: true }

function blocked(reason: string): ProcessActionAvailability {
  return { enabled: false, reason }
}

function finiteNumber(value: unknown): number | null {
  const n = Number(value)
  return Number.isFinite(n) ? n : null
}

/** 身份四元组齐全才允许动作；comm 只做展示/确认，不参与路径。 */
export function processIdentity(item: ProcessItem | null | undefined): {
  pid: number
  comm: string
  start_ticks: number
  start_time: number
} | null {
  const pid = finiteNumber(item?.pid)
  const startTicks = finiteNumber(item?.start_ticks)
  const startTime = finiteNumber(item?.start_time)
  const comm = typeof item?.comm === 'string' ? item.comm : ''
  if (pid === null || pid < 2 || !comm || startTicks === null || startTime === null) return null
  if (!Number.isInteger(startTicks) || startTicks <= 0) return null
  if (!Number.isInteger(startTime) || startTime <= 0) return null
  return { pid, comm, start_ticks: startTicks, start_time: startTime }
}

export function processConfirmText(item: ProcessItem | null | undefined): string {
  const identity = processIdentity(item)
  return identity ? identity.pid + ':' + identity.comm : ''
}

/**
 * 界面可用性。原因优先用接口字段（受保护原因 / 无身份原因），
 * 页面不复制保护名单。
 */
export function processActionAvailability(
  op: ProcessActionOp,
  item: ProcessItem | null | undefined,
): ProcessActionAvailability {
  if (!item) return blocked('进程尚未选中')
  if (item.protected) return blocked(item.protected_reason || '该进程受保护，面板不允许操作')
  if (!processIdentity(item)) {
    return blocked(item.actions_reason || '进程身份不完整（可能已退出），请刷新进程列表')
  }
  const available = Array.isArray(item.actions_available) ? item.actions_available : []
  if (!available.includes(op)) {
    return blocked(item.actions_reason || '当前进程不支持该动作')
  }
  if (item.state === 'Z') return blocked('进程是僵尸（Z），不能执行受控动作')
  return ALLOWED
}

/** 预演/对话框展示的动作摘要；真实 argv 由动作层决定。 */
export function processActionPreview(
  op: ProcessActionOp,
  item: ProcessItem | null | undefined,
  nice = 0,
): string {
  const identity = processIdentity(item)
  if (!identity) return ''
  if (op === 'terminate') return 'SIGTERM → PID ' + identity.pid + '（' + identity.comm + '）'
  if (op === 'kill') return 'SIGKILL → PID ' + identity.pid + '（' + identity.comm + '）'
  const delta = Number.isFinite(nice) ? Math.trunc(Number(nice)) : 0
  return (
    'setpriority(PRIO_PROCESS, ' +
    identity.pid +
    ', nice +' +
    delta +
    '（最多 19）)'
  )
}

/** renice 增量：1..19 的整数；非法返回 null。 */
export function normalizeNice(value: unknown): number | null {
  const n = Number(value)
  if (!Number.isInteger(n) || n < 1 || n > 19) return null
  return n
}

export interface ProcessActionParams {
  pid: string
  name: string
  start_ticks: string
  start_time: string
  confirm: string
  nice?: string
  [key: string]: string | undefined
}

/** 构造剧本参数。confirm 必须是精确的 `PID:comm`。 */
export function processActionParams(
  op: ProcessActionOp,
  item: ProcessItem | null | undefined,
  confirm: string,
  nice?: number,
): ProcessActionParams | null {
  const identity = processIdentity(item)
  if (!identity) return null
  const params: ProcessActionParams = {
    pid: String(identity.pid),
    name: identity.comm,
    start_ticks: String(identity.start_ticks),
    start_time: String(identity.start_time),
    confirm,
  }
  if (processActionNeedsNice(op)) {
    const delta = normalizeNice(nice)
    if (delta === null) return null
    params.nice = String(delta)
  }
  return params
}
