/* 定时页查询（F-08b）：列表 30 秒可见轮询；剧本定义与剧本库共用同一 key。 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import type { PlaybooksResponse } from './automation'
import type { SchedulesResponse } from './schedules'
import { useServices } from './services'

export const SCHEDULE_POLL_MS = 30000

export function useSchedulesQuery(enabled = true) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(SCHEDULE_POLL_MS)
  const query = useQuery({
    queryKey: ['schedules', 'list'],
    queryFn: () => api.get<SchedulesResponse>('/schedules'),
    enabled: enabled && status === 'authed',
    refetchInterval: interval,
    placeholderData: keepPreviousData,
    staleTime: 0,
    retry: false,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/** 页面把查询对象传给页签；类型保持与 hook 返回值一致。 */
export type SchedulesQuery = ReturnType<typeof useSchedulesQuery>

/** 剧本库列表：定时表单与执行记录详情都只需要定义（参数、sensitive）。 */
export function useAutomationPlaybooksQuery() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['playbooks', 'list'],
    queryFn: () => api.get<PlaybooksResponse>('/playbooks'),
    enabled: status === 'authed',
    staleTime: 0,
    retry: false,
  })
}