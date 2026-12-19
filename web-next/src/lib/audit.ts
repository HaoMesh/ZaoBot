/* 审计页数据层（M20-02）：接口形状、时间范围、查询参数、分页与下载。
 *
 * 纯函数放在这里，页面只负责摆放；测试不需要浏览器也能覆盖筛选与导出 URL。
 * 接口契约见 `crates/server/src/routes_audit.rs`：
 * - `/audit` 的 `items` 保持旧结构（id/ts/username/ip/action/detail），新增 `total`；
 * - `/audit/actions` 是去重排序后的动作名；
 * - `/audit/export` 是 CSV 附件，超过 10 万行时带 `X-Truncated: true`。
 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useServices } from './services'
import type { SettingItem } from './settings'

export interface AuditItem {
  id?: number
  ts: number
  username?: string | null
  ip?: string | null
  action: string
  detail?: string | null
}

export interface AuditListResponse {
  items?: AuditItem[]
  total?: number
}

export interface AuditActionsResponse {
  actions?: string[]
}

export const AUDIT_PAGE_SIZE = 100
export const AUDIT_EMPTY_TEXT = '没有符合条件的记录'
export const AUDIT_TRUNCATED_TEXT = '已截断：本次导出只包含最新的 10 万条记录。'
export const AUDIT_RETENTION_KEY = 'audit.retention_days'

export const AUDIT_RANGES = [
  { id: '1h', label: '近 1 小时', seconds: 60 * 60 },
  { id: '24h', label: '近 24 小时', seconds: 24 * 60 * 60 },
  { id: '7d', label: '近 7 天', seconds: 7 * 24 * 60 * 60 },
  { id: '30d', label: '近 30 天', seconds: 30 * 24 * 60 * 60 },
  { id: 'custom', label: '自定义', seconds: null },
] as const

export type AuditRangeId = (typeof AUDIT_RANGES)[number]['id']

export function normalizeAuditRange(value: unknown): AuditRangeId {
  const text = value == null ? '' : String(value)
  return AUDIT_RANGES.some((range) => range.id === text) ? (text as AuditRangeId) : '24h'
}

export interface AuditTimeBounds {
  since?: number
  until?: number
}

/** `YYYY-MM-DD` 的本地当天起点（秒）。非法日期返回 undefined。 */
export function dateStartSecs(value: string): number | undefined {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value.trim())
  if (!match) return undefined
  const year = Number(match[1])
  const month = Number(match[2])
  const day = Number(match[3])
  const date = new Date(year, month - 1, day, 0, 0, 0, 0)
  // 拒绝 2026-02-31：Date 会把它滚到 3 月。
  if (
    date.getFullYear() !== year ||
    date.getMonth() !== month - 1 ||
    date.getDate() !== day
  ) {
    return undefined
  }
  return Math.floor(date.getTime() / 1000)
}

/** `YYYY-MM-DD` 的本地当天最后一秒（秒）。 */
export function dateEndSecs(value: string): number | undefined {
  const start = dateStartSecs(value)
  if (start === undefined) return undefined
  const date = new Date(start * 1000)
  date.setDate(date.getDate() + 1)
  return Math.floor(date.getTime() / 1000) - 1
}

/**
 * 时间范围 → since/until。预设只给 since（到「现在」为止）；
 * 自定义两端都可空，空的一端表示不限。
 */
export function auditRangeBounds(
  range: AuditRangeId,
  nowSecs: number,
  customSince = '',
  customUntil = '',
): AuditTimeBounds {
  if (range === 'custom') {
    return {
      since: dateStartSecs(customSince),
      until: dateEndSecs(customUntil),
    }
  }
  const preset = AUDIT_RANGES.find((item) => item.id === range)
  if (!preset || preset.seconds == null) return {}
  return { since: nowSecs - preset.seconds }
}

export interface AuditListParams {
  limit?: number
  offset?: number
  action?: string
  username?: string
  since?: number
  until?: number
}

/** 空字符串不发给后端：`action=`/`username=` 与「全部」等价，少一段噪声。 */
export function auditListQuery(params: AuditListParams): Record<string, string | number> {
  const query: Record<string, string | number> = {
    limit: params.limit ?? AUDIT_PAGE_SIZE,
    offset: params.offset ?? 0,
  }
  if (params.action) query.action = params.action
  if (params.username) query.username = params.username
  if (params.since != null) query.since = params.since
  if (params.until != null) query.until = params.until
  return query
}

export function auditPageCount(total: number, pageSize = AUDIT_PAGE_SIZE): number {
  if (!Number.isFinite(total) || total <= 0) return 1
  return Math.max(1, Math.ceil(total / Math.max(1, pageSize)))
}

/** 页脚：`第 N 页 · 共 M 条`。页码越界时夹回 1..pages。 */
export function auditFooterText(page: number, total: number, pageSize = AUDIT_PAGE_SIZE): string {
  const pages = auditPageCount(total, pageSize)
  const current = Math.min(Math.max(1, Math.floor(page) || 1), pages)
  return `第 ${current} 页 · 共 ${Math.max(0, total)} 条`
}

/** 设置里的保留期文案；没有这一项或值不合法时不显示。 */
export function auditRetentionText(items: SettingItem[] | null | undefined): string | null {
  const item = (Array.isArray(items) ? items : []).find(
    (entry) => entry && entry.key === AUDIT_RETENTION_KEY,
  )
  if (!item) return null
  const raw =
    item.value != null && String(item.value).trim() !== '' ? item.value : item.default
  const days = Number(raw)
  if (!Number.isFinite(days) || days <= 0) return null
  return `审计日志保留 ${days} 天，更早的记录会被自动删除`
}

/** 导出地址：与页面共用同一个 `/api` 前缀；没有过滤条件时不带查询串。 */
export function auditExportUrl(since?: number, until?: number): string {
  const params = new URLSearchParams()
  if (since != null) params.set('since', String(since))
  if (until != null) params.set('until', String(until))
  const query = params.toString()
  return query ? `/api/audit/export?${query}` : '/api/audit/export'
}

/** 从 `Content-Disposition` 取附件名；取不到时用固定名。 */
export function auditExportFilename(disposition: string | null): string {
  const match = /filename="?([^";]+)"?/i.exec(disposition || '')
  return match?.[1] || 'audit.csv'
}

export interface AuditDownloadResult {
  truncated: boolean
  filename: string
}

/**
 * 下载 CSV。用 `fetch` 而不是 `location.href`：只有读响应头才能知道
 * `X-Truncated`，页面需要给出「已截断」提示。
 */
export async function downloadAuditCsv(
  since?: number,
  until?: number,
  fetchImpl: typeof fetch = fetch,
): Promise<AuditDownloadResult> {
  const response = await fetchImpl(auditExportUrl(since, until), {
    credentials: 'same-origin',
  })
  if (!response.ok) {
    throw new Error(`导出失败（HTTP ${response.status}）`)
  }
  const blob = await response.blob()
  const filename = auditExportFilename(response.headers.get('content-disposition'))
  const url = URL.createObjectURL(blob)
  try {
    const link = document.createElement('a')
    link.href = url
    link.download = filename
    link.rel = 'noopener'
    document.body.appendChild(link)
    link.click()
    link.remove()
  } finally {
    URL.revokeObjectURL(url)
  }
  return {
    truncated: response.headers.get('x-truncated') === 'true',
    filename,
  }
}

export function useAuditList(params: AuditListParams, enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['audit-list', params],
    queryFn: () => api.get<AuditListResponse>('/audit', { query: auditListQuery(params) }),
    enabled: enabled && status === 'authed',
    placeholderData: keepPreviousData,
  })
}

export function useAuditActions(enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['audit-actions'],
    queryFn: async () => {
      const data = await api.get<AuditActionsResponse>('/audit/actions')
      return Array.isArray(data?.actions) ? data.actions : []
    },
    enabled: enabled && status === 'authed',
    staleTime: 60_000,
  })
}
