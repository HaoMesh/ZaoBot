/* C29-02 系统更新 / 需重启只读卡的数据层。
 *
 * 数据只来自 `GET /api/system/updates`：后端用 `apt-get -s dist-upgrade`
 * 模拟检查，不刷新列表、不升级、不重启。卡片唯一的动作是「重新检查」，
 * 通过递增 token 换 queryKey 并带 `?refresh=1` 重新探测。
 *
 * 不可检查、列表陈旧/为空都不伪装成 0；`updatesHeadline` 只在列表新鲜且
 * 没有可升级项时才说「已是最新」。
 *
 * 分层：lib 不得 import components/pages（v2 guards）；这里只依赖
 * `@/lib/*` 与 hooks。
 */

import { useCallback, useRef, useState } from 'react'
import { keepPreviousData, useQuery, type UseQueryResult } from '@tanstack/react-query'
import { useServices } from './services'
import { dateTime } from './overview'

export interface SystemUpdateItem {
  name: string
  from?: string | null
  to: string
  security: boolean
  phased: boolean
}

export interface SystemUpdates {
  available: boolean
  manager?: 'apt' | 'dnf' | string | null
  note?: string | null
  checked_at: number
  boot_id?: string | null
  container?: boolean
  reboot?: {
    required: boolean
    packages: string[]
    note?: string | null
  } | null
  lists?: {
    updated_at?: number | null
    age_secs?: number | null
    stale: boolean
    empty: boolean
  } | null
  packages?: {
    upgradable: number
    security: number
    security_known: boolean
    new_installs: number
    removals: number
    kept_back: string[]
    phased: string[]
    items: SystemUpdateItem[]
    items_truncated: boolean
  } | null
}

export type UpdatesTone = 'ok' | 'warn' | 'danger' | 'muted'

/** 后端首次模拟检查可能接近 30 秒；客户端留出余量，避免误报超时。 */
export const SYSTEM_UPDATES_TIMEOUT_MS = 45_000
/** 后端成功缓存 30 分钟；前端 5 分钟内不重复请求，手动「重新检查」可绕过。 */
export const SYSTEM_UPDATES_STALE_TIME = 5 * 60 * 1000
/** 卡片里展示的包行数与重启包数。 */
export const SYSTEM_UPDATES_SHOW_ITEMS = 6
export const SYSTEM_UPDATES_SHOW_REBOOT_PACKAGES = 6

export const SYSTEM_UPDATES_STALE_TEXT =
  'apt 列表可能不完整，面板不会自动 apt update；请先在终端刷新列表。'
export const SYSTEM_UPDATES_FOOTNOTE =
  '只读检查：面板不会执行 apt update / upgrade，也不会重启系统。'
export const SYSTEM_UPDATES_DNF_STALE_TEXT =
  'dnf 本地缓存可能不完整，面板不会自动 dnf makecache；请先在终端刷新缓存。'
export const SYSTEM_UPDATES_DNF_FOOTNOTE =
  '只读检查：面板不会执行 dnf makecache / upgrade，也不会重启系统。'

export function updatesStaleText(data?: SystemUpdates | null): string {
  return data?.manager === 'dnf' ? SYSTEM_UPDATES_DNF_STALE_TEXT : SYSTEM_UPDATES_STALE_TEXT
}

export function updatesFootnote(data?: SystemUpdates | null): string {
  return data?.manager === 'dnf' ? SYSTEM_UPDATES_DNF_FOOTNOTE : SYSTEM_UPDATES_FOOTNOTE
}

function finiteCount(value: unknown): number {
  const number = Number(value)
  return Number.isFinite(number) && number > 0 ? Math.floor(number) : 0
}

/** 状态灯：不可检查一律 muted；重启与安全更新才是 danger。 */
export function updatesTone(data: SystemUpdates): UpdatesTone {
  if (!data.available) return 'muted'
  if (data.reboot?.required) return 'danger'
  if (finiteCount(data.packages?.security) > 0) return 'danger'
  if (finiteCount(data.packages?.upgradable) > 0) return 'warn'
  if (data.lists?.stale || data.lists?.empty) return 'warn'
  return 'ok'
}

/**
 * 一句话状态。只有「可检查 + 无重启 + 无安全/普通更新 + 列表新鲜」才是
 * 「已是最新」；stale/empty 的零更新必须显示「无法确认」。
 */
export function updatesHeadline(data: SystemUpdates): string {
  if (!data.available) return '无法检查'
  if (data.reboot?.required) return '系统需要重启'
  const security = finiteCount(data.packages?.security)
  if (security > 0) return `有 ${security} 个安全更新`
  const upgradable = finiteCount(data.packages?.upgradable)
  if (upgradable > 0) return `有 ${upgradable} 个包可升级`
  if (data.lists?.stale || data.lists?.empty) return '列表可能不完整，无法确认'
  return '已是最新'
}

/** 检查时间、列表年龄与 phased / kept back 摘要；结果里永远不出现「最新」。 */
export function updatesDetail(data: SystemUpdates): string {
  const parts: string[] = [`检查时间：${formatCheckedAt(data.checked_at)}`]

  if (!data.available) {
    parts.push(`无法检查${data.note ? `：${data.note}` : ''}`)
    return parts.join('；')
  }

  if (data.lists) {
    parts.push(`列表年龄：${formatListAge(data.lists.age_secs)}`)
    if (data.lists.stale || data.lists.empty) parts.push('列表可能不完整')
  }

  const phased = Array.isArray(data.packages?.phased) ? data.packages.phased : []
  if (phased.length > 0) {
    parts.push(`暂缓升级 ${phased.length} 个：${phased.join('、')}`)
  }
  const keptBack = Array.isArray(data.packages?.kept_back) ? data.packages.kept_back : []
  if (keptBack.length > 0) {
    parts.push(`保持不升级 ${keptBack.length} 个：${keptBack.join('、')}`)
  }

  return parts.join('；')
}

/** 秒级时间戳 → 本地 `YYYY-MM-DD HH:MM:SS`；无值或非法值显示 —。 */
export function formatCheckedAt(ts?: number | null): string {
  if (ts == null) return '—'
  const value = Number(ts)
  if (!Number.isFinite(value) || value <= 0) return '—'
  return dateTime(value)
}

/** 列表年龄：刚刚 / N 分钟前 / N 小时前 / N 天前；无值显示 —。 */
export function formatListAge(secs?: number | null): string {
  if (secs == null) return '—'
  const value = Number(secs)
  if (!Number.isFinite(value) || value < 0) return '—'
  const total = Math.floor(value)
  if (total < 60) return '刚刚'
  const minutes = Math.floor(total / 60)
  if (minutes < 60) return `${minutes} 分钟前`
  const hours = Math.floor(total / 3600)
  if (hours < 24) return `${hours} 小时前`
  return `${Math.floor(total / 86400)} 天前`
}

export type SystemUpdatesQuery = UseQueryResult<SystemUpdates> & { refresh: () => void }

/**
 * 系统更新查询。首次不带参数；「重新检查」递增 token，新的 queryKey 让
 * queryFn 带 `refresh=1`。keepPreviousData + 最近一次有效值保证刷新期间
 * 和刷新失败时旧卡片不消失（失败提示由 SectionCard 的 StaleNotice 负责）。
 */
export function useSystemUpdates(): SystemUpdatesQuery {
  const { api, status } = useServices()
  const [token, setToken] = useState(0)
  const refresh = useCallback(() => setToken((value) => value + 1), [])

  const query = useQuery({
    queryKey: ['system-updates', token],
    queryFn: () =>
      token === 0
        ? api.get<SystemUpdates>('/system/updates', {
            timeoutMs: SYSTEM_UPDATES_TIMEOUT_MS,
          })
        : api.get<SystemUpdates>('/system/updates', {
            query: { refresh: 1 },
            timeoutMs: SYSTEM_UPDATES_TIMEOUT_MS,
          }),
    enabled: status === 'authed',
    staleTime: SYSTEM_UPDATES_STALE_TIME,
    placeholderData: keepPreviousData,
  })

  /* token 换 key 后若刷新失败，v5 会把 data 置空；缓存住最近一次有效值，
   * 让 SectionCard 的「刷新失败，显示的是上次的数据」仍然成立。 */
  const lastData = useRef<SystemUpdates | undefined>(undefined)
  if (query.data !== undefined) lastData.current = query.data

  return {
    ...query,
    data: query.data ?? lastData.current,
    refresh,
  } as SystemUpdatesQuery
}
