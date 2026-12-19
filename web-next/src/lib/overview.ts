/* 概览页的纯函数：数值格式与视图模型照 v1 `pages/overview/store.js` 与
 * `lib/format.js` 逐条搬运，组件只负责摆放。 */

export interface DiskInfo {
  name?: string
  mount?: string
  fs?: string
  total?: number
  available?: number
}

export interface SystemInfo {
  hostname?: string
  timezone?: string
  os?: string
  kernel?: string
  arch?: string
  uptime_secs?: number
  cpu_count?: number
  cpu_usage?: number
  mem_total?: number
  mem_used?: number
  swap_total?: number
  swap_used?: number
  disks?: DiskInfo[]
  load_avg?: number[]
  zaobot_version?: string
  zaobot_uptime_secs?: number
  sampled_at?: number
}

/** 顶部四块读数专用的轻量数据；不依赖站点/容器等重聚合字段。 */
export type LiveReadouts = Pick<OverviewResponse, 'load' | 'cpu' | 'memory' | 'disk'>

/** `/system/info` 的字节/数组口径 → 总览读数的 MB/GiB/对象口径。 */
export function liveReadouts(info: SystemInfo): LiveReadouts {
  const load = Array.isArray(info.load_avg) ? info.load_avg : []
  const mib = 1024 * 1024
  const gib = 1024 * 1024 * 1024
  return {
    load: { one: finite(load[0]), five: finite(load[1]), fifteen: finite(load[2]) },
    cpu: { usage_percent: finite(info.cpu_usage), cores: info.cpu_count },
    memory: {
      used: finite(info.mem_used) / mib,
      total: finite(info.mem_total) / mib,
      swap_used: finite(info.swap_used) / mib,
      swap_total: finite(info.swap_total) / mib,
    },
    disk: {
      mounts: (Array.isArray(info.disks) ? info.disks : []).map((disk) => {
        const total = finite(disk.total)
        const available = finite(disk.available)
        return {
          mount: disk.mount,
          fs: disk.fs,
          used: Math.max(0, total - available) / gib,
          total: total / gib,
        }
      }),
    },
  }
}

export interface AuditItem {
  ts?: number
  username?: string
  ip?: string
  action?: string
  detail?: string
}

export interface AuditResponse {
  items?: AuditItem[]
}

export interface MetricPoint {
  ts: number
  cpu: number
  cpu_max: number
  mem: number
  mem_max: number
  swap: number
  load1: number
  load5: number
  load15: number
  disk: number
}

export interface MetricsSummary {
  cpu_avg?: number
  cpu_max?: number
  mem_avg?: number
  mem_max?: number
  /** 磁盘占用率是最后一次采样，不是区间平均（ADR-009）。 */
  disk?: number
}

export interface MetricsResponse {
  range: string
  step_secs: number
  since: number
  now: number
  count?: number
  summary?: MetricsSummary
  points: MetricPoint[]
}

/* ---------- F-10 总览首页：B-02 的 `/api/overview` 形状 ---------- */

/** 单位与 B-02 一致：内存 MB、磁盘 GB、网络字节。可空 = 该块降级。 */
export interface OverviewHost {
  hostname?: string
  timezone?: string
  os?: string
  distro_family?: string
  selinux?: string
  kernel?: string
  arch?: string
  ips?: string[]
  uptime_secs?: number
  zaobot_uptime_secs?: number
  sampled_at?: number
}

export interface OverviewLoad {
  one?: number
  five?: number
  fifteen?: number
}

export interface OverviewCpu {
  usage_percent?: number
  cores?: number
}

export interface OverviewMemory {
  used?: number
  total?: number
  swap_used?: number
  swap_total?: number
}

export interface OverviewDiskMount {
  mount?: string
  fs?: string
  used?: number
  total?: number
}

export interface OverviewDisk {
  mounts?: OverviewDiskMount[]
}

export interface OverviewNetwork {
  rx_bytes?: number
  tx_bytes?: number
  since?: number
  ifaces?: string[]
  note?: string
}

export interface OverviewCounts {
  sites?: number
  sites_enabled?: number
  containers?: number | null
  containers_running?: number | null
  containers_note?: string | null
  db_engines?: number | null
  db_engines_note?: string | null
}

/** 环境探测里的一个组件（F-21）：总览只拿状态行，不含路径/条目等大字段。 */
export interface OverviewService {
  kind?: string
  label?: string
  present?: boolean
  running?: boolean | null
  version?: string | null
}

export interface Shortcut {
  path: string
  label: string
}

export interface OverviewResponse {
  host?: OverviewHost | null
  load?: OverviewLoad | null
  cpu?: OverviewCpu | null
  memory?: OverviewMemory | null
  disk?: OverviewDisk | null
  network?: OverviewNetwork | null
  counts?: OverviewCounts
  services?: OverviewService[] | null
  /** 后端聚合的待处理事项；旧后端没有这个字段时前端不渲染卡片。 */
  attention?: AttentionItem[] | null
  shortcuts?: Shortcut[]
  notes?: Record<string, string>
}

export interface AttentionItem {
  id?: string
  severity?: 'danger' | 'warn' | string
  title?: string
  detail?: string
  href?: string
}

/* ---------- F-21 服务状态：总览只展示，不触发新探测 ---------- */

/** 卡片最多显示 8 行；其余折叠成「还有 N 个」。 */
export const MAX_OVERVIEW_SERVICES = 8

export interface ServiceStatusRow {
  kind: string
  label: string
  /** true 运行中 / false 已停止 / null 无服务概念或探测不到 */
  running: boolean | null
  /** 无版本时统一显示 —。 */
  version: string
}

/**
 * 后端已只给 `present == true` 的组件；这里再过滤一次并统一排序，
 * 避免脏数据让总览出现「未安装」行。
 */
export function serviceStatusRows(services?: OverviewService[] | null): ServiceStatusRow[] {
  const list = Array.isArray(services) ? services : []
  return list
    .filter((service) => service && service.present !== false)
    .map((service) => ({
      kind: String(service.kind ?? ''),
      label: dash(service.label ?? service.kind),
      running: service.running === true ? true : service.running === false ? false : null,
      version: service.version ? String(service.version) : '—',
    }))
    .sort(
      (a, b) =>
        a.label.localeCompare(b.label, 'zh-Hans-CN') || a.kind.localeCompare(b.kind),
    )
}

export function serviceStatusWindow(services?: OverviewService[] | null): {
  shown: ServiceStatusRow[]
  more: number
  total: number
} {
  const rows = serviceStatusRows(services)
  return {
    shown: rows.slice(0, MAX_OVERVIEW_SERVICES),
    more: Math.max(0, rows.length - MAX_OVERVIEW_SERVICES),
    total: rows.length,
  }
}

/**
 * 网络累计的口径：后端 `since` 是「首次成功读取 /proc/net/dev」的时刻，
 * 不是进程启动时刻（两者通常只差几秒，但文案必须说前者）。
 * 不要显示后端 `network.note` 里的「自面板启动以来」——那会误导。
 */
export const NETWORK_SINCE_LABEL = '自面板启动后首次读取以来'
export const NETWORK_FOOTNOTE = '面板重启后归零；已排除 lo、docker*、veth*、br-* 虚拟接口'

const BYTE_UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB']

/** 字节 → 人类可读（1 位小数）；0 显示 0 B。 */
export function humanBytes(bytes: unknown): string {
  let value = Math.max(0, finite(bytes))
  if (value < 1024) return `${Math.round(value)} B`
  let unit = 0
  while (value >= 1024 && unit < BYTE_UNITS.length - 1) {
    value /= 1024
    unit += 1
  }
  return `${value.toFixed(1)} ${BYTE_UNITS[unit]}`
}

/** 字节 → 带千分位的精确值，用于把「人类可读」旁边补上原始数。 */
export function exactBytes(bytes: unknown): string {
  const value = Math.max(0, Math.round(finite(bytes)))
  return `${String(value).replace(/\B(?=(\d{3})+(?!\d))/g, ',')} B`
}

/** MB → 与首页读数一致的文本：≥1024 MB 用 GB。 */
export function mbText(mb: unknown): string {
  const value = Math.max(0, finite(mb))
  return value >= 1024 ? `${(value / 1024).toFixed(1)} GB` : `${Math.round(value)} MB`
}

export interface DiskViewModel {
  mount: string
  fs: string
  used: number
  total: number
  usedText: string
  totalText: string
  percent: number
  percentText: string
}

export function diskMountView(mount: OverviewDiskMount): DiskViewModel {
  const total = finite(mount.total)
  const used = finite(mount.used)
  const percent = total > 0 ? Math.max(0, Math.min(100, (used / total) * 100)) : 0
  return {
    mount: mount.mount == null || mount.mount === '' ? '—' : String(mount.mount),
    fs: mount.fs == null || mount.fs === '' ? '—' : String(mount.fs),
    used,
    total,
    usedText: `${used.toFixed(1)} GB`,
    totalText: `${total.toFixed(1)} GB`,
    percent,
    percentText: `${percent.toFixed(0)}%`,
  }
}

/** 根分区排第一，其余按后端顺序；后端不保证顺序。 */
export function sortedDisks(disk?: OverviewDisk | null): DiskViewModel[] {
  const mounts = Array.isArray(disk?.mounts) ? disk.mounts : []
  return mounts
    .map(diskMountView)
    .sort((a, b) => (a.mount === '/' ? -1 : b.mount === '/' ? 1 : 0))
}

/* ---------- 快捷入口：与 B-02 `routes_overview.rs` 的白名单同源 ---------- */

export const MAX_SHORTCUTS = 12
export const MAX_SHORTCUT_LABEL = 12

export interface ShortcutOption {
  path: string
  label: string
}

/**
 * 后端 `ALLOWED_PATHS` 的逐条镜像。后端没有提供「允许清单」接口，所以这里
 * 必须与 `routes_overview.rs` 保持一致；PUT 仍由后端校验，前端只做
 * 「先拦一眼」，错误以后端返回为准。
 */
export const SHORTCUT_OPTIONS: ShortcutOption[] = [
  { path: '/', label: '总览' },
  { path: '/bot', label: 'Bot' },
  { path: '/sites', label: '网站' },
  { path: '/containers', label: '容器' },
  { path: '/files', label: '文件' },
  { path: '/databases', label: '数据库' },
  { path: '/metrics', label: '监控' },
  { path: '/security', label: '安全' },
  { path: '/env', label: '环境' },
  { path: '/settings', label: '设置' },
]

/** 快捷入口只接受上面的固定页面。 */
export function allowedShortcutPath(path: string): boolean {
  return SHORTCUT_OPTIONS.some((option) => option.path === path)
}

export function shortcutLabelFor(path: string, fallback?: string): string {
  return SHORTCUT_OPTIONS.find((option) => option.path === path)?.label ?? fallback ?? path
}

/**
 * 前端的保存前校验，规则与后端一致（数组 ≤12、path 白名单、label 1..12 字符）。
 * 返回 null 表示可以发 PUT；后端仍会再校验一次。
 */
export function validateShortcuts(items: Shortcut[]): string | null {
  if (items.length > MAX_SHORTCUTS) {
    return `最多 ${MAX_SHORTCUTS} 条快捷入口，收到 ${items.length} 条`
  }
  for (const [index, item] of items.entries()) {
    if (!allowedShortcutPath(item.path)) {
      return `第 ${index + 1} 条快捷入口的 path \`${item.path}\` 不在允许清单里`
    }
    const length = Array.from(item.label).length
    if (length === 0 || length > MAX_SHORTCUT_LABEL || item.label.trim() === '') {
      return `第 ${index + 1} 条快捷入口的 label 需为 1..${MAX_SHORTCUT_LABEL} 个字符且不能只有空白`
    }
  }
  return null
}

/* 动作表已搬到 `lib/audit-labels.ts`（审计页与概览共用）；这里保留旧导出，
 * 概览的审计表与既有测试不用改导入路径。 */
export { ACTION_META, actionInfo, type ActionTone } from './audit-labels'

/** Meter 阈值是含等号一侧普通：v1 的 > 75 / > 90。 */
export const METER_WARN_AT = 75
export const METER_DANGER_AT = 90

export function meterTone(percent: number): 'accent' | 'warn' | 'danger' {
  if (percent > METER_DANGER_AT) return 'danger'
  if (percent > METER_WARN_AT) return 'warn'
  return 'accent'
}

function finite(value: unknown, fallback = 0): number {
  const number = Number(value)
  return Number.isFinite(number) ? number : fallback
}

/** 组件里把可空数字转成可计算的数（0 兜底）；保留给读数与条宽。 */
export function finiteLoad(value: unknown): number {
  return finite(value)
}

function pad2(n: number): string {
  return String(n).padStart(2, '0')
}

export function dateTime(tsSecs: number): string {
  const d = new Date(Number(tsSecs) * 1000)
  return (
    `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ` +
    `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`
  )
}

/** 审计时间：MM-DD HH:MM:SS（本地时区）。 */
export function auditTime(tsSecs?: number): string {
  return dateTime(finite(tsSecs)).slice(5)
}

/** 容量（旧总览的 gb()）：≥ 1 GiB 一位小数 GB，否则取整 MB。 */
export function capacity(bytes: number): string {
  const value = Number(bytes)
  if (!Number.isFinite(value)) return '0 MB'
  const gigabytes = value / 1024 / 1024 / 1024
  return gigabytes >= 1 ? `${gigabytes.toFixed(1)} GB` : `${(value / 1024 / 1024).toFixed(0)} MB`
}

/** 秒级时长：整点也写零（1 天 0 小时 / 1 小时 0 分）。 */
export function durationSecs(secs?: number): string {
  const value = Math.max(0, Math.floor(Number(secs) || 0))
  const days = Math.floor(value / 86400)
  const hours = Math.floor((value % 86400) / 3600)
  const minutes = Math.floor((value % 3600) / 60)
  if (days > 0) return `${days} 天 ${hours} 小时`
  if (hours > 0) return `${hours} 小时 ${minutes} 分`
  return `${minutes} 分`
}

/** CPU 读数：四舍五入到一位小数再固定一位。 */
export function cpuReading(value: unknown): string {
  return (Math.round(finite(value) * 10) / 10).toFixed(1)
}

export function systemViewModel(info: SystemInfo = {}) {
  const source = info || {}
  const cpuPercent = Math.round(finite(source.cpu_usage) * 10) / 10
  const memUsed = finite(source.mem_used)
  const memTotal = finite(source.mem_total)
  const memPercent = memTotal ? (memUsed / memTotal) * 100 : 0
  const swapTotal = finite(source.swap_total)
  const swapUsed = finite(source.swap_used)
  const load = Array.isArray(source.load_avg) ? source.load_avg : []

  return {
    cpu: {
      value: cpuReading(source.cpu_usage),
      percent: cpuPercent,
      cores: `${source.cpu_count == null ? '—' : source.cpu_count} 核`,
      os: source.os == null ? '—' : String(source.os),
    },
    memory: {
      value: `${capacity(memUsed)} / ${capacity(memTotal)}`,
      usedText: capacity(memUsed),
      totalText: capacity(memTotal),
      percent: memPercent,
      swap: swapTotal
        ? `交换分区 ${capacity(swapUsed)} / ${capacity(swapTotal)}`
        : '无交换分区',
    },
    load: { value: load.map((n) => finite(n).toFixed(2)).join('  ') },
    uptime: {
      value: durationSecs(source.uptime_secs),
      zaobot: `面板已运行 ${durationSecs(source.zaobot_uptime_secs)}`,
    },
    disks: diskRows(source.disks),
  }
}

export function diskRows(disks?: DiskInfo[]) {
  return (Array.isArray(disks) ? disks : []).map((disk) => {
    const total = finite(disk.total)
    const available = finite(disk.available)
    const used = total - available
    const percent = total ? (used / total) * 100 : 0
    return {
      mount: disk.mount == null ? '—' : String(disk.mount),
      fs: disk.fs == null ? '—' : String(disk.fs),
      name: disk.name == null ? '—' : String(disk.name),
      usedTotal: `${capacity(used)} / ${capacity(total)}`,
      percent,
      percentText: `${percent.toFixed(0)}%`,
    }
  })
}

/** 表格里的空值统一显示 —。 */
export function dash(value: unknown): string {
  const text = value == null ? '' : String(value)
  return text === '' ? '—' : text
}