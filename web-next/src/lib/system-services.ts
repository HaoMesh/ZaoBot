/* 系统服务只读页的数据层（M22-01）。
 *
 * 数据只来自三个只读接口：
 *   GET /services?state=all|running|failed&limit=200
 *   GET /services/{unit}
 *   GET /services/{unit}/logs?lines=200
 *
 * 本阶段零写：这里没有启动 / 停止 / 重启 / 启停自启的请求函数。
 * 后端把非 systemd 机器表达为 200 + 空结果 + `note`；界面原样展示 note，
 * 不把「读不到」写成「0 个服务」。
 *
 * 分层：lib 不得 import components/pages（v2 guards）。这里只依赖
 * `@/lib/*` 与 hooks。
 */

import { useCallback } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'
import { servicePurpose } from './service-labels'

/** 列表 30 秒一轮，仅页面可见时。 */
export const SERVICE_POLL_MS = 30_000
/** 后端允许的最大列表条数。 */
export const SERVICE_LIMIT = 200
/** 抽屉里的 journal 行数。 */
export const JOURNAL_LINES = 200

export type ServiceFilter = 'all' | 'running' | 'failed'

export const SERVICE_FILTERS: ReadonlyArray<{ id: ServiceFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'running', label: '运行中' },
  { id: 'failed', label: '失败' },
]

export interface ServiceListItem {
  unit?: string
  load?: string
  active?: string
  sub?: string
  description?: string
  /** 后端 service_policy 的只读判定；前端只消费，不复制名单。 */
  protected?: boolean
  protected_reason?: string
}

export interface ServiceListResponse {
  items?: ServiceListItem[]
  returned?: number
  note?: string
}

export interface ServiceDetail {
  unit?: string
  exists?: boolean
  load_state?: string
  active_state?: string
  sub_state?: string
  unit_file_state?: string
  main_pid?: number | null
  exec_main_status?: number | null
  active_since?: string | null
  description?: string
  fragment_path?: string | null
  /** 后端 service_policy 的只读判定；前端只消费，不复制名单。 */
  protected?: boolean
  protected_reason?: string
}

export interface ServiceDetailResponse {
  item?: ServiceDetail | null
  note?: string
}

export interface ServiceLogsResponse {
  source?: string
  unit?: string
  line_count?: number
  text?: string
  note?: string
}

export const SERVICE_QUERY_KEYS = {
  list: (filter: ServiceFilter) => ['services', 'list', filter] as const,
  detail: (unit: string) => ['services', 'detail', unit] as const,
  logs: (unit: string) => ['services', 'logs', unit] as const,
}

export function normalizeFilter(value: unknown): ServiceFilter {
  return value === 'running' || value === 'failed' ? value : 'all'
}

export type ServiceTone = 'ok' | 'warn' | 'danger' | 'muted' | 'unknown'

export interface ServiceStatusInfo {
  label: string
  tone: ServiceTone
}

/** active/sub → 中文标签与语义色。未知值原样显示，灯按未知处理。 */
export function statusInfo(
  item: { active?: string | null; sub?: string | null; load?: string | null } | null | undefined,
): ServiceStatusInfo {
  if (!item) return { label: '未知', tone: 'unknown' }
  const active = typeof item.active === 'string' ? item.active : ''
  const sub = typeof item.sub === 'string' ? item.sub : ''
  if (item.load === 'not-found') return { label: '不存在', tone: 'muted' }
  switch (active) {
    case 'active':
      return sub === 'exited'
        ? { label: '已完成', tone: 'ok' }
        : { label: '运行中', tone: 'ok' }
    case 'failed':
      return { label: '失败', tone: 'danger' }
    case 'activating':
      return { label: '启动中', tone: 'warn' }
    case 'deactivating':
      return { label: '停止中', tone: 'warn' }
    case 'reloading':
      return { label: '重载中', tone: 'warn' }
    case 'inactive':
      return { label: '未运行', tone: 'muted' }
    case 'maintenance':
      return { label: '维护中', tone: 'warn' }
    default:
      return { label: active || '未知', tone: 'unknown' }
  }
}

/** 列表筛选：状态按 active 字段，搜索匹配单位名与描述（大小写不敏感）。 */
export function filterServices(
  items: ServiceListItem[] | null | undefined,
  filter: ServiceFilter,
  search = '',
): ServiceListItem[] {
  const list = Array.isArray(items) ? items : []
  const keyword = search.trim().toLowerCase()
  return list.filter((item) => {
    if (filter === 'running' && item.active !== 'active') return false
    if (filter === 'failed' && item.active !== 'failed') return false
    if (!keyword) return true
    const unit = typeof item.unit === 'string' ? item.unit.toLowerCase() : ''
    const description = typeof item.description === 'string' ? item.description.toLowerCase() : ''
    const purpose = servicePurpose(item.unit, item.description).toLowerCase()
    return unit.includes(keyword) || description.includes(keyword) || purpose.includes(keyword)
  })
}

/** 服务名默认最多 34 个字符；完整值放在 title 里。 */
export const UNIT_DISPLAY_LIMIT = 34

export function compactUnit(unit: unknown, limit = UNIT_DISPLAY_LIMIT): string {
  const text = unit === null || unit === undefined ? '' : String(unit)
  return text.length > limit ? text.slice(0, limit) + '…' : text
}

/** 服务名徽标：`nginx.service` 显示为 `nginx`，其余原样。 */
export function shortUnit(unit: unknown): string {
  const text = unit === null || unit === undefined ? '' : String(unit)
  return text.endsWith('.service') ? text.slice(0, -'.service'.length) : text
}

/** journal 原文按纯文本返回；空内容给一句可读的占位。 */
export function journalText(text: unknown): string {
  return typeof text === 'string' && text.length > 0 ? text : ''
}

export function hasNote(note: unknown): note is string {
  return typeof note === 'string' && note.trim().length > 0
}

/* ---------- 受控动作（M22-02） ----------
 *
 * 六个动作全部映射到 per-op 内置剧本，真实执行走 POST /playbooks/{id}/run，
 * 本文件**没有**任何写 `/services/...` 的请求函数。可用性只做界面禁用与
 * 原因提示；最终校验在动作层（ServiceUnit / 保护名单 / confirm_unit）。
 */

export type ServiceActionOp = 'start' | 'stop' | 'restart' | 'reload' | 'enable' | 'disable'

export interface ServiceActionDef {
  op: ServiceActionOp
  label: string
  playbook: string
  /** 界面上写明的后果；与动作层文案保持同一语义。 */
  consequence: string
}

export const SERVICE_ACTIONS: ReadonlyArray<ServiceActionDef> = [
  {
    op: 'start',
    label: '启动',
    playbook: 'service_start',
    consequence: '启动后服务立即提供能力；若它监听端口，会对外暴露到网络。',
  },
  {
    op: 'stop',
    label: '停止',
    playbook: 'service_stop',
    consequence: '停止会中断该服务正在处理的工作，期间不可用。',
  },
  {
    op: 'restart',
    label: '重启',
    playbook: 'service_restart',
    consequence: '重启会中断服务，重启期间不可用；写后会等待并确认进入 active。',
  },
  {
    op: 'reload',
    label: '重载',
    playbook: 'service_reload',
    consequence: '重载会重新读取配置，期间可能短暂不可用；只有运行中的服务可重载。',
  },
  {
    op: 'enable',
    label: '设置开机自启',
    playbook: 'service_enable',
    consequence: '设置开机自启：机器重启后该服务会自动运行。需要再次输入完整服务名。',
  },
  {
    op: 'disable',
    label: '取消开机自启',
    playbook: 'service_disable',
    consequence: '只取消开机自启，不会立即停止；但机器重启后可能不会自动恢复。需要再次输入完整服务名。',
  },
]

export function serviceActionDef(op: ServiceActionOp): ServiceActionDef {
  const found = SERVICE_ACTIONS.find((action) => action.op === op)
  if (!found) throw new Error('未知服务动作：' + op)
  return found
}

export function serviceActionPlaybook(op: ServiceActionOp): string {
  return serviceActionDef(op).playbook
}

export function serviceActionNeedsConfirmUnit(op: ServiceActionOp): boolean {
  return op === 'enable' || op === 'disable'
}

/** 预演/执行对话框展示的完整命令；动作层实际 argv 与此一致。 */
export function serviceActionCommand(op: ServiceActionOp, unit: string): string {
  return 'systemctl ' + op + ' ' + unit
}

export interface ServiceActionAvailability {
  enabled: boolean
  reason?: string
}

const ALLOWED: ServiceActionAvailability = { enabled: true }

function blocked(reason: string): ServiceActionAvailability {
  return { enabled: false, reason }
}

function enabledFileState(state: string): boolean {
  return state === 'enabled' || state === 'enabled-runtime'
}

/**
 * 界面可用性。只做禁用与原因提示，不是安全边界：
 * 受保护、不存在、非 systemd、非 `.service`、状态不适用都禁用。
 */
export function serviceActionAvailability(
  op: ServiceActionOp,
  item: ServiceDetail | null | undefined,
  options: { loading?: boolean; note?: string } = {},
): ServiceActionAvailability {
  if (options.loading) return blocked('正在读取服务状态，稍后再试')
  if (hasNote(options.note)) return blocked('这台机器没有可用的 systemd 服务状态（见上方附注）')
  if (!item) return blocked('服务状态尚未读到')
  if (item.protected) return blocked(item.protected_reason || '该服务受保护，面板不允许启停')
  if (item.exists === false || item.load_state === 'not-found') return blocked('单元不存在')

  const unit = typeof item.unit === 'string' ? item.unit : ''
  if (!unit.endsWith('.service')) return blocked('只支持 .service 单元')

  const active = typeof item.active_state === 'string' ? item.active_state : ''
  const fileState = typeof item.unit_file_state === 'string' ? item.unit_file_state : ''

  switch (op) {
    case 'start':
      return active === 'active' ? blocked('服务已在运行') : ALLOWED
    case 'stop':
      return active === 'active' ? ALLOWED : blocked('服务未在运行')
    case 'restart':
      if (active === 'activating' || active === 'deactivating' || active === 'reloading') {
        return blocked('服务状态切换中，稍后再试')
      }
      return ALLOWED
    case 'reload':
      return active === 'active' ? ALLOWED : blocked('只有运行中的服务可以重载')
    case 'enable':
      if (enabledFileState(fileState)) return blocked('已设置开机自启')
      if (fileState === 'masked') return blocked('单元已被 mask，无法设置开机自启')
      if (['static', 'alias', 'indirect', 'generated', 'transient', 'bad'].includes(fileState)) {
        return blocked('该单元不支持 enable')
      }
      return ALLOWED
    case 'disable':
      return enabledFileState(fileState) ? ALLOWED : blocked('当前未设置开机自启')
    default:
      return blocked('未知服务动作')
  }
}

/* ---------- 查询钩子 ---------- */

export function useServiceList(filter: ServiceFilter) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(SERVICE_POLL_MS)
  const query = useQuery({
    queryKey: SERVICE_QUERY_KEYS.list(filter),
    queryFn: () =>
      api.get<ServiceListResponse>('/services', {
        query: { state: filter, limit: SERVICE_LIMIT },
      }),
    enabled: status === 'authed',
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

export function useServiceDetail(unit: string | null) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: SERVICE_QUERY_KEYS.detail(unit ?? ''),
    queryFn: () => api.get<ServiceDetailResponse>('/services/' + encodeURIComponent(String(unit))),
    enabled: status === 'authed' && Boolean(unit),
    staleTime: 0,
    retry: false,
  })
}

export function useServiceLogs(unit: string | null) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: SERVICE_QUERY_KEYS.logs(unit ?? ''),
    queryFn: () =>
      api.get<ServiceLogsResponse>('/services/' + encodeURIComponent(String(unit)) + '/logs', {
        query: { lines: JOURNAL_LINES },
      }),
    enabled: status === 'authed' && Boolean(unit),
    staleTime: 0,
    retry: false,
  })
}
