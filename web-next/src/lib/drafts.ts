/* 待批准（执行提案）数据层：列表/详情查询、批准/拒绝动作。
 *
 * 后端契约（crates/server 的 routes_draft.rs）：
 *   GET  /api/drafts?status=draft|approved|rejected|expired|all → { items }
 *   GET  /api/drafts/{id}                                      → { draft }
 *   POST /api/drafts/{id}/approve  { confirm, detach, password? } → { run, draft }
 *   POST /api/drafts/{id}/reject   { note }                    → { ok: true }
 *
 * 红线：
 * - 批准/拒绝只能从浏览器会话发出；API Key 没有这个权限。
 * - 密码只在 requires_reauth 的批准请求里出现，且只存于调用栈；不写日志/缓存。
 * - `confirm` 跟着 `danger` 走；`detach` 恒为 true，让长执行在后台继续。
 * - 前端不编辑参数，也不提供任意执行入口：只处理服务端已有的草稿。 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { ApiError, type Api } from './api'
import type { DraftItem, DraftStatusFilter, DraftsResponse } from './automation'
import { draftStatusMeta } from './automation'
import type { RunRecord } from './runs'
import { useServices } from './services'

export const DRAFTS_QUERY_KEY = ['drafts'] as const
export const DRAFT_POLL_MS = 15000

export interface DraftDetailResponse {
  draft?: DraftItem
}

export interface ApproveDraftInput {
  /** danger 剧本必须显式 true，后端没有它会拒绝。 */
  danger: boolean
  /** true：立刻返回 202，执行在后台继续。 */
  detach: boolean
  /** 仅 requires_reauth 时提供；非 reauth 提案不发送。 */
  password?: string | null
}

export interface ApproveDraftResult {
  run: RunRecord | null
  draft: DraftItem | null
}

/** 列表：页面可见时每 15 秒重取；隐藏时 TanStack 停止排下一轮。 */
export function useDraftsQuery(status: DraftStatusFilter) {
  const { api, status: sessionStatus } = useServices()
  const interval = useVisiblePolling(DRAFT_POLL_MS)
  const query = useQuery({
    queryKey: [...DRAFTS_QUERY_KEY, 'list', status],
    queryFn: () => api.get<DraftsResponse>('/drafts', { query: { status } }),
    enabled: sessionStatus === 'authed',
    refetchInterval: interval,
    placeholderData: keepPreviousData,
    staleTime: 0,
    retry: false,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/** 详情：每次打开都取最新；列表里的信息可能已经过期。 */
export function useDraftDetailQuery(id: string | null) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: [...DRAFTS_QUERY_KEY, 'detail', id],
    queryFn: () =>
      api.get<DraftDetailResponse | DraftItem>('/drafts/' + encodeURIComponent(String(id))),
    enabled: status === 'authed' && Boolean(id),
    staleTime: 0,
    retry: false,
  })
}

/** 兼容 `{ draft }` 与直接返回记录两种形状。 */
export function unwrapDraft(
  data: DraftDetailResponse | DraftItem | null | undefined,
): DraftItem | null {
  if (!data || typeof data !== 'object') return null
  if ('draft' in data) return data.draft ?? null
  return (data as DraftItem).id ? (data as DraftItem) : null
}

/** 批准并开始执行。detach=true 时响应是 202；run 一定带 id，报告可能还没写完。 */
export async function approveDraft(
  api: Api,
  id: string,
  input: ApproveDraftInput,
): Promise<ApproveDraftResult> {
  const body: Record<string, unknown> = {
    confirm: Boolean(input.danger),
    detach: Boolean(input.detach),
  }
  if (input.password) body.password = input.password
  const data = await api.post<{ run?: RunRecord; draft?: DraftItem }>(
    '/drafts/' + encodeURIComponent(id) + '/approve',
    body,
  )
  return { run: data?.run ?? null, draft: data?.draft ?? null }
}

/** 拒绝提案；note 可以为空字符串。 */
export async function rejectDraft(api: Api, id: string, note: string): Promise<void> {
  await api.post('/drafts/' + encodeURIComponent(id) + '/reject', { note })
}

/** 列表/详情共用的状态徽标色。未知状态保持中性，不伪造成功/失败。 */
export function draftStatusVariant(
  draft: DraftItem | null | undefined,
): 'ok' | 'danger' | 'warn' | 'muted' | 'neutral' {
  const tone = draftStatusMeta(draft).tone
  if (tone === 'ok') return 'ok'
  if (tone === 'danger') return 'danger'
  if (tone === 'warn') return 'warn'
  if (tone === 'off') return 'muted'
  return 'neutral'
}

/** 列表/详情/动作共用的错误文案：401 明确提示重新登录，其余用请求层原文。 */
export function draftsErrorText(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 401) return '会话已过期，请重新登录后再处理提案。'
    return error.display
  }
  if (error instanceof Error) return error.message || '请求失败'
  return error ? String(error) : '请求失败'
}