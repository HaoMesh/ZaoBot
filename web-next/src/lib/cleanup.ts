/* 安全清理页（磁盘页内）：只读扫描 + 固定四类缓存清理。
 *
 * 数据来自 GET /cleanup；真正执行只走 system_cleanup 内置剧本，
 * 页面不拼 rm/apt/docker 命令，也没有清理路径参数。 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useServices } from './services'

export type CleanupId = 'apt_cache' | 'journal' | 'docker_images' | 'docker_build_cache'

export interface CleanupItem {
  id: CleanupId
  label: string
  description: string
  bytes: number | null
}

export interface CleanupScanResponse {
  items?: CleanupItem[]
  notes?: string[]
}

export const CLEANUP_LONG_REQUEST = { timeoutMs: 0 } as const

export function useCleanupScan(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['cleanup', 'scan'],
    queryFn: () => api.get<CleanupScanResponse>('/cleanup', CLEANUP_LONG_REQUEST),
    enabled: status === 'authed' && enabled,
    staleTime: 0,
    placeholderData: keepPreviousData,
  })
}

export function cleanupItems(data: CleanupScanResponse | undefined): CleanupItem[] {
  return Array.isArray(data?.items) ? data.items : []
}

export function cleanupDefaultSelection(data: CleanupScanResponse | undefined): Record<CleanupId, boolean> {
  const out: Record<CleanupId, boolean> = {
    apt_cache: false,
    journal: false,
    docker_images: false,
    docker_build_cache: false,
  }
  for (const item of cleanupItems(data)) out[item.id] = true
  return out
}

export function cleanupParams(selected: Record<CleanupId, boolean>): Record<string, string> {
  return {
    apt_cache: selected.apt_cache ? 'true' : 'false',
    journal: selected.journal ? 'true' : 'false',
    docker_images: selected.docker_images ? 'true' : 'false',
    docker_build_cache: selected.docker_build_cache ? 'true' : 'false',
  }
}

export function cleanupSelectedCount(selected: Record<CleanupId, boolean>): number {
  return Object.values(selected).filter(Boolean).length
}
