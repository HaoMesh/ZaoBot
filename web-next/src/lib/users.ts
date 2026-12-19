/* 用户与权限只读页的数据层（M22-06）。
 *
 * 数据只来自两个只读接口：
 *   GET /users
 *   GET /users/{name}
 *
 * 后端不接受查询参数；搜索、过滤与排序全部在前端完成。本文件只做只读查询、
 * 类型与格式化，**没有**创建 / 删除用户、改口令、改组、改 sudoers 的请求函数，
 * 也不生成任何 `/users` 写请求。
 *
 * 分层：lib 不得 import components/pages（v2 guards）。这里只依赖
 * `@/lib/*` 与 hooks。
 */

import { useCallback } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

/** 列表 30 秒一轮，仅页面可见时。 */
export const USER_POLL_MS = 30_000

export type UserFilter = 'all' | 'human' | 'system' | 'sudo'
export type UserSort = 'name' | 'uid' | 'gid'

export const USER_FILTERS: ReadonlyArray<{ id: UserFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'human', label: '人类' },
  { id: 'system', label: '系统' },
  { id: 'sudo', label: 'sudo/wheel' },
]

export const USER_SORTS: ReadonlyArray<{ id: UserSort; label: string }> = [
  { id: 'name', label: '用户名' },
  { id: 'uid', label: 'UID' },
  { id: 'gid', label: 'GID' },
]

export interface UserItem {
  name?: string
  uid?: number | null
  gid?: number | null
  gecos?: string | null
  home?: string | null
  shell?: string | null
  /** 组名数组：主组 + `/etc/group` 里列出该用户的组。 */
  groups?: string[] | null
  primary_group?: string | null
  /** UID < 1000 或 shell 为 nologin/false 的启发式，不是安全判定。 */
  is_system?: boolean
  /** 只是 `/etc/group` 里 sudo / wheel 组的成员，不代表完整 sudo 权限。 */
  sudo_member?: boolean
  /** `null` = 权限不足 / 读取失败，未知；不伪造 false。 */
  home_exists?: boolean | null
  home_kind?: string | null
  home_mode?: string | null
  home_uid?: number | null
  home_gid?: number | null
  duplicate_name?: boolean
  duplicate_uid?: boolean
  uid_zero?: boolean
}

export interface UserSummary {
  total?: number
  human?: number
  system?: number
  sudo?: number
  duplicate_names?: number
  duplicate_uids?: number
  uid_zero?: number
  skipped_lines?: number
  skipped_nis_lines?: number
}

export interface UserListResponse {
  items?: UserItem[]
  returned?: number
  summary?: UserSummary
  note?: string | null
}

export interface UserDetailResponse {
  item?: UserItem | null
  summary?: UserSummary
  note?: string | null
}

export const USER_QUERY_KEYS = {
  list: () => ['users', 'list'] as const,
  detail: (name: string) => ['users', 'detail', name] as const,
}

function numberOrNull(value: unknown): number | null {
  if (value === null || value === undefined || value === '') return null
  const n = Number(value)
  return Number.isFinite(n) ? n : null
}

function textOf(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

export function userName(item: UserItem | null | undefined): string {
  return textOf(item?.name)
}

/** 组名数组，过滤非字符串与空串；不改接口数据。 */
export function groupsOf(item: UserItem | null | undefined): string[] {
  if (!Array.isArray(item?.groups)) return []
  return item.groups.filter((group): group is string => typeof group === 'string' && group.length > 0)
}

export function normalizeFilter(value: unknown): UserFilter {
  return value === 'human' || value === 'system' || value === 'sudo' ? value : 'all'
}

export function normalizeSort(value: unknown): UserSort {
  return value === 'uid' || value === 'gid' ? value : 'name'
}

export function matchesUserFilter(item: UserItem | null | undefined, filter: UserFilter): boolean {
  switch (filter) {
    case 'human':
      return item?.is_system === false
    case 'system':
      return item?.is_system === true
    case 'sudo':
      return item?.sudo_member === true
    default:
      return true
  }
}

/** 返回新数组，不修改接口数据。 */
export function filterUsers(items: UserItem[] | null | undefined, filter: UserFilter): UserItem[] {
  const list = Array.isArray(items) ? items : []
  return filter === 'all' ? [...list] : list.filter((item) => matchesUserFilter(item, filter))
}

/** 搜索用户名、UID/GID、GECOS、shell、家目录、主组与所有组名；大小写不敏感。 */
export function searchUsers(items: UserItem[] | null | undefined, query: string): UserItem[] {
  const list = Array.isArray(items) ? items : []
  const needle = textOf(query).toLowerCase()
  if (!needle) return [...list]
  return list.filter((item) => {
    const haystack = [
      userName(item),
      formatId(item.uid),
      formatId(item.gid),
      textOf(item.gecos),
      textOf(item.shell),
      textOf(item.home),
      textOf(item.primary_group),
      groupsOf(item).join(' '),
    ]
      .join('\n')
      .toLowerCase()
    return haystack.includes(needle)
  })
}

/** 数字升序；未知（null）排最后，不允许把「未知」当成 0。 */
function compareKnownLastAsc(a: number | null, b: number | null): number {
  if (a === null && b === null) return 0
  if (a === null) return 1
  if (b === null) return -1
  return a - b
}

/**
 * 排序：用户名升序；UID / GID 升序，未知排最后。同值时按用户名升序，
 * 保证界面稳定。
 */
export function compareUsers(
  a: UserItem | null | undefined,
  b: UserItem | null | undefined,
  sort: UserSort,
): number {
  const byName = userName(a).localeCompare(userName(b))
  switch (sort) {
    case 'uid':
      return compareKnownLastAsc(numberOrNull(a?.uid), numberOrNull(b?.uid)) || byName
    case 'gid':
      return compareKnownLastAsc(numberOrNull(a?.gid), numberOrNull(b?.gid)) || byName
    default:
      return byName
  }
}

/** 返回新数组，不修改接口数据。 */
export function sortUsers(items: UserItem[] | null | undefined, sort: UserSort): UserItem[] {
  return (Array.isArray(items) ? [...items] : []).sort((a, b) => compareUsers(a, b, sort))
}

/** UID / GID：整数；缺失或非法显示 `—`。0 是合法值。 */
export function formatId(value: unknown): string {
  const n = numberOrNull(value)
  if (n === null || n < 0) return '—'
  return String(Math.trunc(n))
}

/** 系统 / 人类按后端启发式；未知显式写出来。 */
export function formatUserType(item: UserItem | null | undefined): string {
  if (item?.is_system === true) return '系统'
  if (item?.is_system === false) return '人类'
  return '未知'
}

/** sudo/wheel 只是组成员，文案不声称完整 sudo 权限。 */
export function formatSudo(item: UserItem | null | undefined): string {
  if (item?.sudo_member === true) return 'sudo/wheel 组成员'
  if (item?.sudo_member === false) return '不在 sudo/wheel 组'
  return '未知'
}

export function formatGroups(item: UserItem | null | undefined): string {
  const groups = groupsOf(item)
  return groups.length > 0 ? groups.join(', ') : '—'
}

export function formatHome(item: UserItem | null | undefined): string {
  return textOf(item?.home) || '—'
}

export function formatShell(item: UserItem | null | undefined): string {
  return textOf(item?.shell) || '—'
}

export function formatGecos(item: UserItem | null | undefined): string {
  return textOf(item?.gecos) || '—'
}

export function formatPrimaryGroup(item: UserItem | null | undefined): string {
  return textOf(item?.primary_group) || '—'
}

export function formatMode(value: unknown): string {
  return textOf(value) || '—'
}

/** 家目录类型文案。符号链接明确写「未跟随」，避免误以为读到了目标目录。 */
export function homeKindLabel(kind: unknown): string {
  switch (textOf(kind)) {
    case 'dir':
      return '目录'
    case 'file':
      return '普通文件'
    case 'symlink':
      return '符号链接（未跟随）'
    case 'other':
      return '其它类型'
    case 'missing':
      return '不存在'
    case 'unknown':
      return '未知（无权限或读取失败）'
    default:
      return '未知'
  }
}

/** `true` 按类型显示；`false` 显示不存在；`null` / 缺失显示未知。 */
export function homeStatusLabel(item: UserItem | null | undefined): string {
  if (item?.home_exists === true) return homeKindLabel(item?.home_kind)
  if (item?.home_exists === false) return '不存在'
  if (item?.home_kind === 'unknown') return homeKindLabel('unknown')
  return '未知'
}

/** mode / owner 摘要；未知字段不显示，全部缺失显示 `—`。 */
export function formatHomeMeta(item: UserItem | null | undefined): string {
  const parts: string[] = []
  if (textOf(item?.home_mode)) parts.push('mode ' + textOf(item?.home_mode))
  const uid = numberOrNull(item?.home_uid)
  if (uid !== null && uid >= 0) parts.push('uid ' + Math.trunc(uid))
  const gid = numberOrNull(item?.home_gid)
  if (gid !== null && gid >= 0) parts.push('gid ' + Math.trunc(gid))
  return parts.length > 0 ? parts.join(' · ') : '—'
}

/** 重复 / UID 0 标记文案；没有标记时返回空数组。 */
export function userFlags(item: UserItem | null | undefined): string[] {
  const flags: string[] = []
  if (item?.uid_zero === true) flags.push('UID 0')
  if (item?.duplicate_name === true) flags.push('重复用户名')
  if (item?.duplicate_uid === true) flags.push('重复 UID')
  return flags
}

/** 接口里的账户总数；缺失时回落到 items 长度。 */
export function totalUsers(data: UserListResponse | null | undefined): number {
  const n = numberOrNull(data?.returned)
  if (n !== null && n >= 0) return Math.trunc(n)
  const fallback = numberOrNull(data?.summary?.total)
  if (fallback !== null && fallback >= 0) return Math.trunc(fallback)
  return Array.isArray(data?.items) ? data.items.length : 0
}

/* ---------- 查询钩子 ---------- */

export function useUsers() {
  const { api, status } = useServices()
  const interval = useVisiblePolling(USER_POLL_MS)
  const query = useQuery({
    queryKey: USER_QUERY_KEYS.list(),
    queryFn: () => api.get<UserListResponse>('/users'),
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

/** 详情只在抽屉打开时启用；同样 30 秒可见轮询。 */
export function useUser(name: string | null) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(USER_POLL_MS)
  const target = name ?? ''
  const query = useQuery({
    queryKey: USER_QUERY_KEYS.detail(target),
    queryFn: () => api.get<UserDetailResponse>('/users/' + encodeURIComponent(target)),
    enabled: status === 'authed' && target.length > 0,
    refetchInterval: target.length > 0 ? interval : false,
    staleTime: 0,
    retry: false,
  })
  useVisibilityRefetch(useCallback(() => {
    if (target.length > 0) void query.refetch()
  }, [target, query.refetch]))
  return query
}
