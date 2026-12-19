/* 磁盘与挂载页的数据层（M22-05 / 磁盘管理）。
 *
 * 数据只来自两个只读接口：
 *   GET /disks          → 已挂载文件系统容量 / inode / 只读状态
 *   GET /disks/devices  → lsblk 可挂载块设备（part / lvm / crypt）
 *
 * 后端不接受查询参数；排序与过滤全部在前端完成。本文件只做只读查询、
 * 类型与格式化；挂载 / 卸载 / 更改挂载点全部走内置剧本
 * （`runs.dryThenRun('disk_mount' | 'disk_unmount' | 'disk_remount')`），
 * 没有格式化 / 分区 / fsck 的请求函数。
 *
 * 分层：lib 不得 import components/pages（v2 guards）。这里只依赖
 * `@/lib/*` 与 hooks。
 */

import { useCallback } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

/** 列表 30 秒一轮，仅页面可见时。 */
export const DISK_POLL_MS = 30_000
/** `/disks/devices` 要跑 lsblk，按长请求给足客户端超时。 */
export const DISK_DEVICES_TIMEOUT_MS = 60_000
/** 挂载选项在列表里的显示上限；完整值放在 title 里。 */
export const DISK_OPTIONS_DISPLAY_CHARS = 48

/** 与后端 `DISK_PROTECTED_MOUNTS` 同源的系统路径清单（动作层会重判）。 */
export const DISK_PROTECTED_MOUNTS = [
  '/',
  '/boot',
  '/boot/efi',
  '/etc',
  '/usr',
  '/var',
  '/proc',
  '/sys',
  '/dev',
  '/run',
] as const

export type DiskSort = 'mount' | 'usage' | 'inode'
export type DiskFilter = 'all' | 'read_only' | 'removable'

export const DISK_SORTS: ReadonlyArray<{ id: DiskSort; label: string }> = [
  { id: 'mount', label: '挂载点' },
  { id: 'usage', label: '使用率' },
  { id: 'inode', label: 'inode 使用率' },
]

export const DISK_FILTERS: ReadonlyArray<{ id: DiskFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'read_only', label: '只读' },
  { id: 'removable', label: '可移动' },
]

export interface DiskItem {
  mount?: string
  device?: string
  fs?: string
  total_bytes?: number
  used_bytes?: number
  available_bytes?: number
  /** 后端 0.1 精度百分比；不可用时为 null。 */
  used_percent?: number | null
  removable?: boolean
  /** 来自 `/proc/self/mounts`；非 Linux / 读不到时为 null（未知，不伪造可写）。 */
  read_only?: boolean | null
  /** 转义后的挂载选项；读不到时为空串。 */
  options?: string | null
  inodes_total?: number | null
  inodes_used?: number | null
  inodes_free?: number | null
  inodes_percent?: number | null
}

export interface DiskListResponse {
  mounts?: number
  skipped_pseudo_fs?: number
  items?: DiskItem[]
}

/** lsblk 返回的可挂载块设备（type 只会是 part / lvm / crypt）。 */
export interface DiskDevice {
  name?: string
  path?: string
  type?: string
  fstype?: string
  label?: string
  uuid?: string
  /** 原始 size 文本（例如 `32G`），不由前端换算。 */
  size?: string
  /** 空串 = 未挂载。 */
  mountpoint?: string
  /** 未知时为 null，不伪造成可写。 */
  read_only?: boolean | null
}

export interface DiskDevicesResponse {
  items?: DiskDevice[]
  /** lsblk 不可用时的说明；成功时为空串。 */
  note?: string
}

/* ---------- 磁盘健康（C25-02 / SMART） ---------- */

export type DiskHealthStatus = 'passed' | 'failed' | 'unknown'

/** `GET /disks/health` 的单个整盘；字段已由后端归一化 ATA / NVMe。 */
export interface DiskHealthDevice {
  name?: string
  path?: string
  model?: string | null
  serial?: string | null
  size?: string | null
  tran?: string | null
  health: DiskHealthStatus
  temperature_c?: number | null
  power_on_hours?: number | null
  reallocated_sectors?: number | null
  pending_sectors?: number | null
  uncorrectable_sectors?: number | null
  percentage_used?: number | null
  media_errors?: number | null
  note?: string
}

export interface DiskHealthResponse {
  available: boolean
  note?: string
  checked?: number
  truncated?: boolean
  devices?: DiskHealthDevice[]
}

export const DISK_HEALTH_QUERY_KEY = ['disks', 'health'] as const

/** smartctl 要逐盘执行；后端每盘 5 秒、最多 8 块，客户端给足余量。 */
export const DISK_HEALTH_TIMEOUT_MS = 45_000

export const DISK_QUERY_KEYS = {
  list: () => ['disks', 'list'] as const,
  devices: () => ['disks', 'devices'] as const,
  health: () => DISK_HEALTH_QUERY_KEY,
}

function numberOrNull(value: unknown): number | null {
  if (value === null || value === undefined || value === '') return null
  const n = Number(value)
  return Number.isFinite(n) ? n : null
}

function mountKey(item: DiskItem | null | undefined): string {
  return String(item?.mount ?? '')
}

export function normalizeSort(value: unknown): DiskSort {
  return value === 'usage' || value === 'inode' ? value : 'mount'
}

export function normalizeFilter(value: unknown): DiskFilter {
  return value === 'read_only' || value === 'removable' ? value : 'all'
}

/** 使用率；缺失 / 非数字为 null。页面据此显示「未知」而不是 0%。 */
export function usagePercentOf(item: DiskItem | null | undefined): number | null {
  return numberOrNull(item?.used_percent)
}

/** inode 使用率；inode 不可用时为 null。 */
export function inodePercentOf(item: DiskItem | null | undefined): number | null {
  return numberOrNull(item?.inodes_percent)
}

/** inode 数字是否可用。三者不全为数字就不画 inode 条，避免伪造 0。 */
export function inodeAvailable(item: DiskItem | null | undefined): boolean {
  const total = numberOrNull(item?.inodes_total)
  const used = numberOrNull(item?.inodes_used)
  const free = numberOrNull(item?.inodes_free)
  return total !== null && total > 0 && used !== null && free !== null
}

/** null 排最后，不允许把「未知」当成 0。 */
function compareKnownLastDesc(a: number | null, b: number | null): number {
  if (a === null && b === null) return 0
  if (a === null) return 1
  if (b === null) return -1
  return b - a
}

/**
 * 排序：挂载点升序；使用率 / inode 使用率降序，**未知（null）排最后**。
 * 同值时按挂载点升序，保证界面稳定。
 */
export function compareDisks(
  a: DiskItem | null | undefined,
  b: DiskItem | null | undefined,
  sort: DiskSort,
): number {
  const byMount = mountKey(a).localeCompare(mountKey(b))
  switch (sort) {
    case 'usage':
      return compareKnownLastDesc(usagePercentOf(a), usagePercentOf(b)) || byMount
    case 'inode':
      return compareKnownLastDesc(inodePercentOf(a), inodePercentOf(b)) || byMount
    default:
      return byMount
  }
}

/** 返回新数组，不修改接口数据。 */
export function sortDisks(items: DiskItem[] | null | undefined, sort: DiskSort): DiskItem[] {
  return (Array.isArray(items) ? [...items] : []).sort((a, b) => compareDisks(a, b, sort))
}

export function matchesDiskFilter(item: DiskItem | null | undefined, filter: DiskFilter): boolean {
  switch (filter) {
    case 'read_only':
      // null 是「未知」，不能算作只读。
      return item?.read_only === true
    case 'removable':
      return item?.removable === true
    default:
      return true
  }
}

/** 返回新数组，不修改接口数据。 */
export function filterDisks(items: DiskItem[] | null | undefined, filter: DiskFilter): DiskItem[] {
  const list = Array.isArray(items) ? items : []
  return filter === 'all' ? [...list] : list.filter((item) => matchesDiskFilter(item, filter))
}

/** 搜索挂载点 / 设备 / 文件系统 / 挂载选项 / 只读标记；大小写不敏感。 */
export function searchDisks(items: DiskItem[] | null | undefined, query: string): DiskItem[] {
  const list = Array.isArray(items) ? items : []
  const needle = String(query ?? '').trim().toLowerCase()
  if (!needle) return [...list]
  return list.filter((item) => {
    const haystack = [
      String(item?.mount ?? ''),
      String(item?.device ?? ''),
      String(item?.fs ?? ''),
      String(item?.options ?? ''),
      readOnlyLabel(item),
    ]
      .join('\n')
      .toLowerCase()
    return haystack.includes(needle)
  })
}

/** 二进制单位；0 显示 `0 B`，缺失 / 非法显示 `—`。 */
export function formatDiskBytes(value: unknown): string {
  const n = numberOrNull(value)
  if (n === null || n < 0) return '—'
  if (n === 0) return '0 B'
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']
  let size = n
  let index = 0
  while (size >= 1024 && index < units.length - 1) {
    size /= 1024
    index += 1
  }
  return index === 0 ? Math.round(size) + ' B' : size.toFixed(1) + ' ' + units[index]
}

/** 百分比保留 1 位并夹在 0–100；null / 非法显示 `—`，不显示 0%。 */
export function formatDiskPercent(value: unknown): string {
  const n = numberOrNull(value)
  if (n === null) return '—'
  return Math.max(0, Math.min(100, n)).toFixed(1) + '%'
}

/** inode 数量：紧凑显示（如 `2.7M`，按 1000 进制）；null / 非法显示 `—`。 */
export function formatInodeCount(value: unknown): string {
  const n = numberOrNull(value)
  if (n === null || n < 0) return '—'
  const count = Math.trunc(n)
  if (count < 1000) return String(count)
  const units = ['K', 'M', 'G', 'T', 'P']
  let size = count / 1000
  let index = 0
  while (size >= 1000 && index < units.length - 1) {
    size /= 1000
    index += 1
  }
  return size.toFixed(1) + units[index]
}

/** inode 数量完整值（千分位），用于 title；null / 非法显示 `—`。 */
export function formatInodeCountFull(value: unknown): string {
  const n = numberOrNull(value)
  if (n === null || n < 0) return '—'
  return String(Math.trunc(n)).replace(/\B(?=(\d{3})+(?!\d))/g, ',')
}

/** 挂载选项按字符截断；完整值由调用方放进 title。空值显示 `—`。 */
export function formatMountOptions(
  value: unknown,
  limit = DISK_OPTIONS_DISPLAY_CHARS,
): string {
  const text = String(value ?? '').trim()
  if (text.length === 0) return '—'
  const chars = [...text]
  return chars.length > limit ? chars.slice(0, limit).join('') + '…' : text
}

/** 只读标记文案：未知显式写出来，不让用户误以为可写。 */
export function readOnlyLabel(item: DiskItem | null | undefined): string {
  if (item?.read_only === true) return '只读'
  if (item?.read_only === false) return '可写'
  return '只读状态未知'
}

/** 可移动标记；不是可移动设备时返回空串，页面不渲染徽标。 */
export function removableLabel(item: DiskItem | null | undefined): string {
  return item?.removable === true ? '可移动' : ''
}

/** 伪文件系统说明；0 / 非法值不显示。 */
export function pseudoFsNote(skipped: unknown): string {
  const n = numberOrNull(skipped)
  if (n === null || n <= 0) return ''
  return '已跳过 ' + Math.trunc(n) + ' 个伪文件系统（如 squashfs / snap，没有实际容量）'
}

/** 接口里的挂载点总数；缺失时回落到 items 长度。 */
export function totalMounts(data: DiskListResponse | null | undefined): number {
  const n = numberOrNull(data?.mounts)
  if (n !== null && n >= 0) return Math.trunc(n)
  return Array.isArray(data?.items) ? data.items.length : 0
}

/* ---------- 磁盘健康展示 ---------- */

/** 未知 / 非法值一律归成 unknown，绝不把读不到当成通过。 */
export function normalizeDiskHealth(value: unknown): DiskHealthStatus {
  return value === 'passed' || value === 'failed' ? value : 'unknown'
}

export function diskHealthLabel(value: unknown): '通过' | '失败' | '未知' {
  const health = normalizeDiskHealth(value)
  if (health === 'passed') return '通过'
  if (health === 'failed') return '失败'
  return '未知'
}

/** Badge 语义色；未知用 muted，不用 ok。 */
export function diskHealthTone(value: unknown): 'ok' | 'danger' | 'muted' {
  const health = normalizeDiskHealth(value)
  if (health === 'passed') return 'ok'
  if (health === 'failed') return 'danger'
  return 'muted'
}

/** 温度：四舍五入到整数；缺失 / 非法显示 `—`。 */
export function formatDiskTemperature(value: unknown): string {
  const n = numberOrNull(value)
  return n === null ? '—' : Math.round(n) + '°C'
}

function formatHealthInteger(value: number): string {
  return String(Math.trunc(value)).replace(/\B(?=(\d{3})+(?!\d))/g, ',')
}

/** 通电小时：千分位 + 「小时」；缺失 / 非法显示 `—`。 */
export function formatPowerOnHours(value: unknown): string {
  const n = numberOrNull(value)
  if (n === null || n < 0) return '—'
  return formatHealthInteger(n) + ' 小时'
}

/**
 * SMART 摘要：ATA 显示重分配 / 待定 / 不可纠正，NVMe 显示已用 / 媒体错误。
 * 只展示后端实际返回的字段；全空显示 `—`，不伪造 0。
 */
export function smartHealthSummary(device: DiskHealthDevice | null | undefined): string {
  const parts: string[] = []
  const reallocated = numberOrNull(device?.reallocated_sectors)
  const pending = numberOrNull(device?.pending_sectors)
  const uncorrectable = numberOrNull(device?.uncorrectable_sectors)
  if (reallocated !== null) parts.push('重分配 ' + formatHealthInteger(reallocated))
  if (pending !== null) parts.push('待定 ' + formatHealthInteger(pending))
  if (uncorrectable !== null) parts.push('不可纠正 ' + formatHealthInteger(uncorrectable))

  const used = numberOrNull(device?.percentage_used)
  const mediaErrors = numberOrNull(device?.media_errors)
  if (used !== null) parts.push('已用 ' + Math.max(0, Math.min(100, Math.trunc(used))) + '%')
  if (mediaErrors !== null) parts.push('媒体错误 ' + formatHealthInteger(mediaErrors))

  return parts.length > 0 ? parts.join(' · ') : '—'
}

/* ---------- 挂载管理 ---------- */

/** 系统路径是否受保护（精确匹配或以 `/root/` 开头，避免 `/bootcamp` 误伤）。 */
export function isProtectedMount(mount: unknown): boolean {
  let path = String(mount ?? '').trim()
  if (path.length > 1) path = path.replace(/\/+$/, '')
  if (!path) return false
  return DISK_PROTECTED_MOUNTS.some((root) =>
    root === '/' ? path === '/' : path === root || path.startsWith(root + '/'),
  )
}

/** 已挂载行为什么不能卸载 / 更改挂载点；空串表示可以操作。 */
export function mountActionBlockedReason(item: DiskItem | null | undefined): string {
  const mount = String(item?.mount ?? '').trim()
  if (!mount) return '未知挂载点'
  if (isProtectedMount(mount)) return '系统挂载点受保护，面板不允许卸载或更改'
  return ''
}

/** `disk_mount` 的默认目标：`/mnt/<设备名>`；缺设备名时用 /mnt/data。 */
export function defaultMountTarget(device: Pick<DiskDevice, 'name'> | null | undefined): string {
  const name = String(device?.name ?? '').trim()
  return '/mnt/' + (name || 'data')
}

export function blockDeviceTypeLabel(type: unknown): string {
  switch (String(type ?? '').trim()) {
    case 'part':
      return '分区'
    case 'lvm':
      return 'LVM 卷'
    case 'crypt':
      return '加密卷'
    case 'disk':
      return '整盘'
    default:
      return '块设备'
  }
}

/** 设备挂载状态标签；mountpoint 为空才算未挂载。 */
export function diskDeviceStatusLabel(device: DiskDevice | null | undefined): string {
  return String(device?.mountpoint ?? '').trim() ? '已挂载' : '未挂载'
}

/** 只返回未挂载设备，按设备名稳定排序；不修改入参。 */
export function filterUnmountedDevices(items: DiskDevice[] | null | undefined): DiskDevice[] {
  const list = Array.isArray(items) ? items : []
  return list
    .filter((item) => !String(item?.mountpoint ?? '').trim())
    .sort((a, b) => String(a?.name ?? '').localeCompare(String(b?.name ?? '')))
}

export interface DiskMountFields {
  target: string
  fstype?: string
  options?: string
  persist?: boolean
}

/** `disk_mount` 参数：全部转成字符串，后端 `RunReq.params` 只接受字符串。 */
export function diskMountParams(
  device: Pick<DiskDevice, 'path'> | string,
  fields: DiskMountFields,
): Record<string, string> {
  const devicePath = typeof device === 'string' ? device : String(device?.path ?? '')
  return {
    device: devicePath.trim(),
    target: fields.target.trim(),
    fstype: (fields.fstype ?? '').trim() || 'auto',
    options: (fields.options ?? '').trim() || 'defaults,nofail',
    persist: fields.persist ? 'true' : 'false',
  }
}

export function diskUnmountParams(target: unknown, removeFstab: boolean): Record<string, string> {
  return {
    target: String(target ?? '').trim(),
    remove_fstab: removeFstab ? 'true' : 'false',
  }
}

export interface DiskRemountFields extends DiskMountFields {
  oldTarget: string
}

/** `disk_remount` 参数：旧目标、新目标与新的 fstype/options/persist。 */
export function diskRemountParams(
  device: Pick<DiskDevice, 'path'> | string,
  fields: DiskRemountFields,
): Record<string, string> {
  const devicePath = typeof device === 'string' ? device : String(device?.path ?? '')
  return {
    device: devicePath.trim(),
    old_target: fields.oldTarget.trim(),
    new_target: fields.target.trim(),
    fstype: (fields.fstype ?? '').trim() || 'auto',
    options: (fields.options ?? '').trim() || 'defaults,nofail',
    persist: fields.persist ? 'true' : 'false',
  }
}

/* ---------- 查询钩子 ---------- */

export function useDisks() {
  const { api, status } = useServices()
  const interval = useVisiblePolling(DISK_POLL_MS)
  const query = useQuery({
    queryKey: DISK_QUERY_KEYS.list(),
    queryFn: () => api.get<DiskListResponse>('/disks'),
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

/** 可挂载设备列表。lsblk 不可用时接口仍 200，note 由页面展示。 */
export function useDiskDevices() {
  const { api, status } = useServices()
  const interval = useVisiblePolling(DISK_POLL_MS)
  const query = useQuery({
    queryKey: DISK_QUERY_KEYS.devices(),
    queryFn: () => api.get<DiskDevicesResponse>('/disks/devices', { timeoutMs: DISK_DEVICES_TIMEOUT_MS }),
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

/**
 * 磁盘 SMART 健康（C25-02）：只读 GET；无轮询，60 秒内复用结果。
 * smartctl 逐盘执行较慢，客户端超时放宽到 45 秒；窗口重新聚焦不重取。
 */
export function useDiskHealth() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: DISK_HEALTH_QUERY_KEY,
    queryFn: () => api.get<DiskHealthResponse>('/disks/health', { timeoutMs: DISK_HEALTH_TIMEOUT_MS }),
    enabled: status === 'authed',
    staleTime: 60_000,
    refetchOnWindowFocus: false,
    retry: false,
  })
}
