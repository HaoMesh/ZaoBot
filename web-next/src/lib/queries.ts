import { keepPreviousData, useQuery } from '@tanstack/react-query'
import type { Api } from './api'
import { useServices } from './services'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import type {
  AuditResponse,
  MetricsResponse,
  OverviewResponse,
  Shortcut,
  SystemInfo,
} from './overview'

/** 全局重试策略（F-15b）：查询失败最多再试 2 次，写操作不重试。
 * 指数退避 1s → 2s 封顶；API 层自己已做短退避，这里管的是轮询/页面级重取。 */
export const QUERY_RETRY_DELAY = (attemptIndex: number) => Math.min(1000 * 2 ** attemptIndex, 2000)
export const QUERY_CLIENT_DEFAULTS = {
  queries: {
    retry: 2,
    retryDelay: QUERY_RETRY_DELAY,
    refetchOnWindowFocus: false,
  },
  mutations: {
    retry: 0,
  },
}

/** 后端长组：`/overview` 聚合站点/容器/服务探测，可能超过 Api 默认的 30s；
 * 与 `/env` 一致，`timeoutMs: 0` 表示不设客户端上限，避免后端仍在扫描时被 abort。 */
export const OVERVIEW_LONG_REQUEST = { timeoutMs: 0 } as const

/** 概览 + 侧栏共用 `/system/info`；默认 10 秒轮询，隐藏时停、回来立即补拉。
 * 总览读数传 5000，复用同一个 queryKey，侧栏与设置页仍按自己的节奏观察。 */
export function useSystemInfo(pollMs = 10000) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(pollMs)
  const query = useQuery({
    queryKey: ['system-info'],
    queryFn: () => api.get<SystemInfo>('/system/info'),
    enabled: status === 'authed',
    refetchInterval: interval,
    placeholderData: keepPreviousData,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/** 审计日志固定 limit=30；10 秒轮询（与 v1 一致）。 */
export function useAudit(limit = 30) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(10000)
  const query = useQuery({
    queryKey: ['audit', limit],
    queryFn: () => api.get<AuditResponse>('/audit', { query: { limit } }),
    enabled: status === 'authed',
    refetchInterval: interval,
    placeholderData: keepPreviousData,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/** 指标由服务端每 30 秒采样；页面按 30 秒刷新，同样遵守可见时轮询与回来补拉。 */
export function useMetrics(range = '1h') {
  const { api, status } = useServices()
  const interval = useVisiblePolling(30000)
  const query = useQuery({
    queryKey: ['metrics', range],
    queryFn: () => api.get<MetricsResponse>('/metrics', { query: { range } }),
    enabled: status === 'authed',
    refetchInterval: interval,
    placeholderData: keepPreviousData,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/**
 * F-10 首页的聚合查询（B-02）：一次拿到读数、计数、服务器信息与快捷入口。
 * 与 `/system/info` 同样 10 秒轮询；各块自己的失败由响应里的 null + notes 表达。
 * 顶部主机读数已由 `useSystemInfo(5000)` 独立刷新，不再被站点/容器扫描拖住。
 * `/overview` 在后端长组，客户端不限时（见 OVERVIEW_LONG_REQUEST）。
 */
export function useOverview() {
  const { api, status } = useServices()
  const interval = useVisiblePolling(10000)
  const query = useQuery({
    queryKey: ['overview'],
    queryFn: () => api.get<OverviewResponse>('/overview', OVERVIEW_LONG_REQUEST),
    enabled: status === 'authed',
    refetchInterval: interval,
    placeholderData: keepPreviousData,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/** 保存快捷入口：PUT 的主题是 `{shortcuts:[{path,label}]}`，后端返回落库后的数组。 */
export async function putOverviewShortcuts(api: Api, items: Shortcut[]): Promise<Shortcut[]> {
  const data = await api.put<{ shortcuts?: Shortcut[] }>('/overview/shortcuts', { shortcuts: items })
  return Array.isArray(data?.shortcuts) ? data.shortcuts : items
}