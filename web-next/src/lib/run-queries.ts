/* 执行记录查询（F-08b）：列表 30 秒可见轮询；详情按 id 取一条。 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'
import type { RunRecord, RunsResponse } from './runs'

export const RUN_POLL_MS = 30000

export interface RunsQueryOptions {
  limit: number
  playbookId?: string
}

export function useRunsQuery({ limit, playbookId = '' }: RunsQueryOptions) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(RUN_POLL_MS)
  const query = useQuery({
    queryKey: ['runs', 'list', limit, playbookId],
    queryFn: () =>
      api.get<RunsResponse>('/runs', {
        query: {
          limit,
          playbook_id: playbookId || undefined,
        },
      }),
    enabled: status === 'authed',
    refetchInterval: interval,
    placeholderData: keepPreviousData,
    staleTime: 0,
    retry: false,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

export function useRunDetailQuery(id: string | null | undefined) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['runs', 'detail', id],
    queryFn: () => api.get<{ run?: RunRecord } | RunRecord>('/runs/' + encodeURIComponent(String(id))),
    enabled: status === 'authed' && Boolean(id),
    staleTime: 0,
    retry: false,
  })
}

/** 兼容 `{run}` 与直接记录两种响应（与 runs.get 一致）。 */
export function unwrapRun(data: { run?: RunRecord } | RunRecord | null | undefined): RunRecord | null {
  if (!data || typeof data !== 'object') return null
  if ('run' in data) return (data as { run?: RunRecord }).run ?? null
  return (data as RunRecord).id ? (data as RunRecord) : null
}