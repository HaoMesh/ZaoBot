/* 网络与监听端口只读页的数据层（M22-07）。
 *
 * 数据只来自一个只读接口：
 *   GET /network
 *
 * 后端不接受查询参数；搜索、过滤与排序全部在前端完成。本文件只做只读查询、
 * 类型与格式化，**没有**修改地址 / 路由 / DNS、起停接口或关闭端口的请求函数，
 * 也不生成任何 `/network` 写请求。
 *
 * 分层：lib 不得 import components/pages（v2 guards）。这里只依赖
 * `@/lib/*` 与 hooks。
 */

import { useCallback } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

/** 整页 30 秒一轮，仅页面可见时。 */
export const NETWORK_POLL_MS = 30_000
/** 后端监听端口上限（用于界面提示，不参与请求）。 */
export const SOCKET_LIMIT = 2000

export type InterfaceFilter = 'all' | 'up' | 'down' | 'loopback'
export type InterfaceSort = 'name' | 'mtu'
export type RouteFilter = 'all' | 'ipv4' | 'ipv6'
export type RouteSort = 'family' | 'target' | 'metric'
export type SocketFilter = 'all' | 'tcp' | 'tcp6' | 'udp' | 'udp6' | 'exposed'
export type SocketSort = 'port' | 'family' | 'address'

export const INTERFACE_FILTERS: ReadonlyArray<{ id: InterfaceFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'up', label: '已启用' },
  { id: 'down', label: '已停用' },
  { id: 'loopback', label: '回环' },
]

export const ROUTE_FILTERS: ReadonlyArray<{ id: RouteFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'ipv4', label: 'IPv4' },
  { id: 'ipv6', label: 'IPv6' },
]

export const SOCKET_FILTERS: ReadonlyArray<{ id: SocketFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'tcp', label: 'TCP' },
  { id: 'tcp6', label: 'TCP6' },
  { id: 'udp', label: 'UDP' },
  { id: 'udp6', label: 'UDP6' },
  { id: 'exposed', label: '暴露端口' },
]

export const INTERFACE_SORTS: ReadonlyArray<{ id: InterfaceSort; label: string }> = [
  { id: 'name', label: '名称' },
  { id: 'mtu', label: 'MTU' },
]

export const SOCKET_SORTS: ReadonlyArray<{ id: SocketSort; label: string }> = [
  { id: 'port', label: '端口' },
  { id: 'family', label: '协议' },
  { id: 'address', label: '地址' },
]

export interface NetworkAddress {
  family?: string | null
  address?: string | null
  /** 网络前缀长度；读不到为 null（不伪造 0）。 */
  prefix?: number | null
  /** IPv6 链路本地 scope id；没有时为 null。 */
  scope_id?: number | null
}

export interface NetworkInterface {
  name?: string | null
  up?: boolean | null
  loopback?: boolean | null
  /** sysfs 读不到时为 null（接口消失 / 非 Linux）。 */
  mtu?: number | null
  mac?: string | null
  operstate?: string | null
  addresses?: NetworkAddress[] | null
}

export interface NetworkRoute {
  family?: string | null
  target?: string | null
  prefix?: number | null
  /** 全零网关（直连路由）为 null，不是 0.0.0.0。 */
  gateway?: string | null
  iface?: string | null
  metric?: number | null
}

export interface NetworkDns {
  nameservers?: string[] | null
  search?: string[] | null
  options?: string[] | null
  note?: string | null
}

export interface NetworkSocket {
  family?: string | null
  address?: string | null
  port?: number | null
  /** 后端只返回 LISTEN（TCP）与 UNCONN（UDP）。 */
  state?: string | null
}

export interface NetworkSockets {
  items?: NetworkSocket[] | null
  returned?: number
  limit?: number
  truncated?: boolean
  skipped_lines?: number
  note?: string | null
}

export interface NetworkResponse {
  interfaces?: NetworkInterface[] | null
  routes?: NetworkRoute[] | null
  dns?: NetworkDns | null
  sockets?: NetworkSockets | null
  /** 各个块不可用 / 部分降级的原因，键为 interfaces / routes / dns / sockets。 */
  notes?: Record<string, string> | null
}

export const NETWORK_QUERY_KEYS = {
  view: () => ['network', 'view'] as const,
}

function numberOrNull(value: unknown): number | null {
  if (value === null || value === undefined || value === '') return null
  const n = Number(value)
  return Number.isFinite(n) ? n : null
}

function textOf(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

function intOrNull(value: unknown): number | null {
  const n = numberOrNull(value)
  return n === null ? null : Math.trunc(n)
}

export function normalizeInterfaceFilter(value: unknown): InterfaceFilter {
  return value === 'up' || value === 'down' || value === 'loopback' ? value : 'all'
}

export function normalizeInterfaceSort(value: unknown): InterfaceSort {
  return value === 'mtu' ? 'mtu' : 'name'
}

export function normalizeRouteFilter(value: unknown): RouteFilter {
  return value === 'ipv4' || value === 'ipv6' ? value : 'all'
}

export function normalizeRouteSort(value: unknown): RouteSort {
  return value === 'target' || value === 'metric' ? value : 'family'
}

export function normalizeSocketFilter(value: unknown): SocketFilter {
  return value === 'tcp' || value === 'tcp6' || value === 'udp' || value === 'udp6' || value === 'exposed'
    ? value
    : 'all'
}

export function normalizeSocketSort(value: unknown): SocketSort {
  return value === 'family' || value === 'address' ? value : 'port'
}

export function interfaceName(item: NetworkInterface | null | undefined): string {
  return textOf(item?.name)
}

/** 只保留带非空地址的记录；不改接口数据。 */
export function interfaceAddresses(item: NetworkInterface | null | undefined): NetworkAddress[] {
  if (!Array.isArray(item?.addresses)) return []
  return item.addresses.filter(
    (address): address is NetworkAddress =>
      address !== null
      && typeof address === 'object'
      && typeof address.address === 'string'
      && address.address.trim().length > 0,
  )
}

export function addressFamilyLabel(family: unknown): string {
  switch (textOf(family)) {
    case 'ipv4':
      return 'IPv4'
    case 'ipv6':
      return 'IPv6'
    default:
      return textOf(family) || '未知'
  }
}

/** `192.168.5.105/24`、`fe80::1%2/64`；前缀未知时不写 `/`，不伪造 /0。 */
export function formatAddress(address: NetworkAddress | null | undefined): string {
  const text = textOf(address?.address)
  if (!text) return '—'
  const scope = intOrNull(address?.scope_id)
  const zone = scope !== null && scope > 0 ? '%' + scope : ''
  const prefix = intOrNull(address?.prefix)
  const suffix = prefix !== null && prefix >= 0 ? '/' + prefix : ''
  return text + zone + suffix
}

export function formatMtu(value: unknown): string {
  const n = intOrNull(value)
  return n === null || n < 0 ? '—' : String(n)
}

export function formatMac(value: unknown): string {
  return textOf(value) || '—'
}

export function formatOperstate(value: unknown): string {
  return textOf(value) || '未知'
}

export function interfaceStatusLabel(item: NetworkInterface | null | undefined): string {
  if (item?.up === true) return '已启用'
  if (item?.up === false) return '已停用'
  return '状态未知'
}

export function isLoopbackInterface(item: NetworkInterface | null | undefined): boolean {
  return item?.loopback === true
}

export function matchesInterfaceFilter(
  item: NetworkInterface | null | undefined,
  filter: InterfaceFilter,
): boolean {
  switch (filter) {
    case 'up':
      return item?.up === true
    case 'down':
      return item?.up === false
    case 'loopback':
      return item?.loopback === true
    default:
      return true
  }
}

/** 返回新数组，不修改接口数据。 */
export function filterInterfaces(
  items: NetworkInterface[] | null | undefined,
  filter: InterfaceFilter,
): NetworkInterface[] {
  const list = Array.isArray(items) ? items : []
  return filter === 'all' ? [...list] : list.filter((item) => matchesInterfaceFilter(item, filter))
}

/** 数字降序，未知（null）排最后，不把未知当 0。 */
function compareKnownLastDesc(a: number | null, b: number | null): number {
  if (a === null && b === null) return 0
  if (a === null) return 1
  if (b === null) return -1
  return b - a
}

function compareKnownLastAsc(a: number | null, b: number | null): number {
  if (a === null && b === null) return 0
  if (a === null) return 1
  if (b === null) return -1
  return a - b
}

export function compareInterfaces(
  a: NetworkInterface | null | undefined,
  b: NetworkInterface | null | undefined,
  sort: InterfaceSort,
): number {
  const byName = interfaceName(a).localeCompare(interfaceName(b))
  if (sort === 'mtu') {
    return compareKnownLastDesc(numberOrNull(a?.mtu), numberOrNull(b?.mtu)) || byName
  }
  return byName
}

/** 返回新数组，不修改接口数据。 */
export function sortInterfaces(
  items: NetworkInterface[] | null | undefined,
  sort: InterfaceSort,
): NetworkInterface[] {
  return (Array.isArray(items) ? [...items] : []).sort((a, b) => compareInterfaces(a, b, sort))
}

export function routeFamily(item: NetworkRoute | null | undefined): string {
  return textOf(item?.family)
}

export function matchesRouteFilter(
  item: NetworkRoute | null | undefined,
  filter: RouteFilter,
): boolean {
  return filter === 'all' || routeFamily(item) === filter
}

/** 返回新数组，不修改接口数据。 */
export function filterRoutes(
  items: NetworkRoute[] | null | undefined,
  filter: RouteFilter,
): NetworkRoute[] {
  const list = Array.isArray(items) ? items : []
  return filter === 'all' ? [...list] : list.filter((item) => matchesRouteFilter(item, filter))
}

/** `0.0.0.0/0`、`2001:db8::/64`；目标缺失显示 `—`。 */
export function formatRouteTarget(item: NetworkRoute | null | undefined): string {
  const target = textOf(item?.target)
  if (!target) return '—'
  const prefix = intOrNull(item?.prefix)
  return prefix !== null && prefix >= 0 ? target + '/' + prefix : target
}

/** 全零网关在接口里是 null（直连），显示文字而不是伪造 0.0.0.0。 */
export function formatRouteGateway(item: NetworkRoute | null | undefined): string {
  const gateway = textOf(item?.gateway)
  return gateway || '无网关'
}

export function formatRouteIface(item: NetworkRoute | null | undefined): string {
  return textOf(item?.iface) || '—'
}

export function formatMetric(value: unknown): string {
  const n = intOrNull(value)
  return n === null || n < 0 ? '—' : String(n)
}

function routeFamilyRank(family: string): number {
  if (family === 'ipv4') return 0
  if (family === 'ipv6') return 1
  return 2
}

export function compareRoutes(
  a: NetworkRoute | null | undefined,
  b: NetworkRoute | null | undefined,
  sort: RouteSort,
): number {
  const byFamily = routeFamilyRank(routeFamily(a)) - routeFamilyRank(routeFamily(b))
  const byTarget = compareText(textOf(a?.target), textOf(b?.target))
  const byPrefix = (intOrNull(a?.prefix) ?? 999) - (intOrNull(b?.prefix) ?? 999)
  const byIface = textOf(a?.iface).localeCompare(textOf(b?.iface))
  switch (sort) {
    case 'target':
      return byTarget || byPrefix || byFamily || byIface
    case 'metric':
      return compareKnownLastAsc(numberOrNull(a?.metric), numberOrNull(b?.metric))
        || byFamily
        || byTarget
        || byPrefix
    default:
      return byFamily || byTarget || byPrefix || byIface
  }
}

/** 返回新数组，不修改接口数据。 */
export function sortRoutes(
  items: NetworkRoute[] | null | undefined,
  sort: RouteSort,
): NetworkRoute[] {
  return (Array.isArray(items) ? [...items] : []).sort((a, b) => compareRoutes(a, b, sort))
}

export function socketFamily(item: NetworkSocket | null | undefined): string {
  return textOf(item?.family)
}

export function socketFamilyLabel(item: NetworkSocket | null | undefined): string {
  const family = socketFamily(item)
  return family ? family.toUpperCase() : '未知'
}

export function matchesSocketFilter(
  item: NetworkSocket | null | undefined,
  filter: SocketFilter,
): boolean {
  if (filter === 'exposed') return isExposedSocket(item)
  return filter === 'all' || socketFamily(item) === filter
}

/** 返回新数组，不修改接口数据。 */
export function filterSockets(
  items: NetworkSocket[] | null | undefined,
  filter: SocketFilter,
): NetworkSocket[] {
  const list = Array.isArray(items) ? items : []
  return filter === 'all' ? [...list] : list.filter((item) => matchesSocketFilter(item, filter))
}

/** 监听端点：IPv6 加方括号（`[::]:80`），端口未知时不编造数字。 */
export function formatSocketEndpoint(item: NetworkSocket | null | undefined): string {
  const address = textOf(item?.address)
  if (!address) return '—'
  const host = address.includes(':') ? '[' + address + ']' : address
  const port = intOrNull(item?.port)
  return port === null || port < 0 ? host : host + ':' + port
}

export type AddressScope = 'loopback' | 'private' | 'link-local' | 'public' | 'unknown'

function bareAddress(raw: unknown): string {
  return textOf(raw).split('%')[0].trim().toLowerCase()
}

/** 本机地址的暴露范围。private 包含 RFC1918 与 IPv6 ULA；link-local 单列。 */
export function addressScope(raw: unknown): AddressScope {
  const address = bareAddress(raw)
  if (!address) return 'unknown'
  // IPv4-mapped IPv6（`::ffff:127.0.0.1`、`::ffff:10.0.0.1`）在内核
  // /proc 里很常见；先还原成 IPv4 再判 scope，否则回环会被误报成公网暴露。
  const mapped = /^::ffff:(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})$/.exec(address)
  if (mapped) return addressScope(mapped[1])
  if (address === '::1' || address.startsWith('127.')) return 'loopback'
  if (address.startsWith('fe80:')) return 'link-local'
  if (address.startsWith('fc') || address.startsWith('fd')) return 'private'
  const v4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(address)
  if (v4) {
    const [a, b] = [Number(v4[1]), Number(v4[2])]
    if (a === 10) return 'private'
    if (a === 172 && b >= 16 && b <= 31) return 'private'
    if (a === 192 && b === 168) return 'private'
    if (a === 169 && b === 254) return 'link-local'
    return 'public'
  }
  if (address.includes(':')) return 'public'
  return 'unknown'
}

export function socketExposure(item: NetworkSocket | null | undefined): 'loopback' | 'wildcard' | 'specific' {
  const address = bareAddress(item?.address)
  if (!address || address === '0.0.0.0' || address === '::' || address === '*') return 'wildcard'
  if (addressScope(address) === 'loopback') return 'loopback'
  return 'specific'
}

/** 监听在所有网卡或非回环地址的端口，可能被同网段/公网访问。 */
export function isExposedSocket(item: NetworkSocket | null | undefined): boolean {
  return socketExposure(item) !== 'loopback'
}

export interface NetworkInsightAddress {
  iface: string
  address: string
  scope: AddressScope
}

export interface NetworkInsight {
  privateAddresses: NetworkInsightAddress[]
  publicAddresses: NetworkInsightAddress[]
  linkLocalAddresses: NetworkInsightAddress[]
  gateways: NetworkRoute[]
  dnsServers: string[]
  exposedSockets: NetworkSocket[]
  wildcardSockets: NetworkSocket[]
  /** 监听表是否读到；读不到时不能给出「没有暴露」的结论。 */
  socketsAvailable: boolean
  /** 监听表不可用的原因（后端 notes，可能为空串）。 */
  socketsNote: string
  /** 监听表是否被截断；被截断时计数只是下界。 */
  socketsTruncated: boolean
  /** 按端口去重后的暴露端口数（0.0.0.0 与 :: 双栈同端口算一个）。 */
  exposedPortCount: number
  /** 按端口去重后的全网卡监听数。 */
  wildcardPortCount: number
}

/** 按端口去重；端口未知的条目各算一个，不能悄悄丢掉。 */
function uniquePortCount(items: NetworkSocket[]): number {
  const ports = new Set<number>()
  let unknown = 0
  for (const item of items) {
    const port = numberOrNull(item?.port)
    if (port !== null && port >= 0) ports.add(port)
    else unknown += 1
  }
  return ports.size + unknown
}

/** 把已读到的接口/路由/监听表整理成「内网与暴露面」摘要。 */
export function networkInsights(network: NetworkResponse | null | undefined): NetworkInsight {
  const privateAddresses: NetworkInsightAddress[] = []
  const publicAddresses: NetworkInsightAddress[] = []
  const linkLocalAddresses: NetworkInsightAddress[] = []
  const seen = new Set<string>()
  for (const iface of Array.isArray(network?.interfaces) ? network.interfaces : []) {
    // 回环接口上的 127.0.0.1 / ::1 不是「内网可达地址」，不进入暴露面摘要。
    if (iface?.loopback === true) continue
    const name = interfaceName(iface) || '—'
    for (const address of interfaceAddresses(iface)) {
      const value = textOf(address.address)
      const key = name + '|' + value
      if (!value || seen.has(key)) continue
      seen.add(key)
      const item = { iface: name, address: formatAddress(address), scope: addressScope(value) }
      if (item.scope === 'private') privateAddresses.push(item)
      else if (item.scope === 'public') publicAddresses.push(item)
      else if (item.scope === 'link-local') linkLocalAddresses.push(item)
    }
  }
  const routes = Array.isArray(network?.routes) ? network.routes : []
  const gateways = routes.filter((route) => {
    const target = textOf(route.target)
    return (target === '0.0.0.0' || target === '::') && (route.prefix === 0 || route.prefix == null)
  })
  const sockets = network?.sockets
  const exposedSockets = socketItems(sockets).filter(isExposedSocket)
  const wildcardSockets = exposedSockets.filter((item) => socketExposure(item) === 'wildcard')
  return {
    privateAddresses,
    publicAddresses,
    linkLocalAddresses,
    gateways,
    dnsServers: dnsNameservers(network?.dns),
    exposedSockets,
    wildcardSockets,
    socketsAvailable: sockets != null && Array.isArray(sockets.items),
    socketsNote: blockNote(network, 'sockets'),
    socketsTruncated: sockets?.truncated === true,
    exposedPortCount: uniquePortCount(exposedSockets),
    wildcardPortCount: uniquePortCount(wildcardSockets),
  }
}

/** `LISTEN · 监听` / `UNCONN · 未连接`；其它值原样显示。 */
export function formatSocketState(value: unknown): string {
  const state = textOf(value)
  if (state === 'LISTEN') return 'LISTEN · 监听'
  if (state === 'UNCONN') return 'UNCONN · 未连接'
  return state || '状态未知'
}

/** 协议排序：tcp / tcp6 / udp / udp6，未知最后。 */
export function compareSockets(
  a: NetworkSocket | null | undefined,
  b: NetworkSocket | null | undefined,
  sort: SocketSort,
): number {
  const familyRank = (item: NetworkSocket | null | undefined) => {
    switch (socketFamily(item)) {
      case 'tcp':
        return 0
      case 'tcp6':
        return 1
      case 'udp':
        return 2
      case 'udp6':
        return 3
      default:
        return 4
    }
  }
  const byPort = compareKnownLastAsc(numberOrNull(a?.port), numberOrNull(b?.port))
  const byFamily = familyRank(a) - familyRank(b)
  const byAddress = compareText(textOf(a?.address), textOf(b?.address))
  switch (sort) {
    case 'family':
      return byFamily || byPort || byAddress
    case 'address':
      return byAddress || byPort || byFamily
    default:
      return byPort || byFamily || byAddress
  }
}

/** 返回新数组，不修改接口数据。 */
export function sortSockets(
  items: NetworkSocket[] | null | undefined,
  sort: SocketSort,
): NetworkSocket[] {
  return (Array.isArray(items) ? [...items] : []).sort((a, b) => compareSockets(a, b, sort))
}

export function socketItems(data: NetworkSockets | null | undefined): NetworkSocket[] {
  return Array.isArray(data?.items) ? data.items : []
}

/** 接口里的 returned；缺失时回落到 items 长度。 */
export function totalSockets(data: NetworkSockets | null | undefined): number {
  const n = numberOrNull(data?.returned)
  if (n !== null && n >= 0) return Math.trunc(n)
  return socketItems(data).length
}

export function socketsTruncated(data: NetworkSockets | null | undefined): boolean {
  return data?.truncated === true
}

export function socketsLimit(data: NetworkSockets | null | undefined): number {
  const n = numberOrNull(data?.limit)
  return n !== null && n > 0 ? Math.trunc(n) : SOCKET_LIMIT
}

export function skippedSocketLines(data: NetworkSockets | null | undefined): number {
  const n = numberOrNull(data?.skipped_lines)
  return n !== null && n > 0 ? Math.trunc(n) : 0
}

export function totalInterfaces(data: NetworkResponse | null | undefined): number {
  return Array.isArray(data?.interfaces) ? data.interfaces.length : 0
}

export function totalRoutes(data: NetworkResponse | null | undefined): number {
  return Array.isArray(data?.routes) ? data.routes.length : 0
}

/** 顶层 notes 的某个块；空串表示没有说明。 */
export function blockNote(
  data: NetworkResponse | null | undefined,
  block: 'interfaces' | 'routes' | 'dns' | 'sockets',
): string {
  const value = data?.notes && typeof data.notes === 'object' ? data.notes[block] : undefined
  return textOf(value)
}

export function dnsNameservers(dns: NetworkDns | null | undefined): string[] {
  return Array.isArray(dns?.nameservers)
    ? dns.nameservers.filter((item): item is string => typeof item === 'string' && item.length > 0)
    : []
}

export function dnsSearch(dns: NetworkDns | null | undefined): string[] {
  return Array.isArray(dns?.search)
    ? dns.search.filter((item): item is string => typeof item === 'string' && item.length > 0)
    : []
}

export function dnsOptions(dns: NetworkDns | null | undefined): string[] {
  return Array.isArray(dns?.options)
    ? dns.options.filter((item): item is string => typeof item === 'string' && item.length > 0)
    : []
}

export function dnsNote(dns: NetworkDns | null | undefined): string {
  return textOf(dns?.note)
}

/* ---------- 搜索 ---------- */

function matchesQuery(haystack: string[], query: string): boolean {
  const needle = textOf(query).toLowerCase()
  if (!needle) return true
  return haystack.join('\n').toLowerCase().includes(needle)
}

/** 地址与目标用确定性的码点顺序，避免不同 locale 下排序漂移。 */
function compareText(a: string, b: string): number {
  if (a < b) return -1
  if (a > b) return 1
  return 0
}

export function searchInterfaces(
  items: NetworkInterface[] | null | undefined,
  query: string,
): NetworkInterface[] {
  const list = Array.isArray(items) ? items : []
  return list.filter((item) =>
    matchesQuery(
      [
        interfaceName(item),
        interfaceStatusLabel(item),
        formatOperstate(item?.operstate),
        formatMtu(item?.mtu),
        formatMac(item?.mac),
        interfaceAddresses(item).map((address) => addressFamilyLabel(address.family) + ' ' + formatAddress(address)).join(' '),
      ],
      query,
    ),
  )
}

export function searchRoutes(
  items: NetworkRoute[] | null | undefined,
  query: string,
): NetworkRoute[] {
  const list = Array.isArray(items) ? items : []
  return list.filter((item) =>
    matchesQuery(
      [
        routeFamily(item),
        formatRouteTarget(item),
        formatRouteGateway(item),
        formatRouteIface(item),
        formatMetric(item?.metric),
      ],
      query,
    ),
  )
}

export function searchSockets(
  items: NetworkSocket[] | null | undefined,
  query: string,
): NetworkSocket[] {
  const list = Array.isArray(items) ? items : []
  return list.filter((item) =>
    matchesQuery(
      [
        socketFamily(item),
        socketFamilyLabel(item),
        textOf(item?.address),
        formatSocketEndpoint(item),
        formatMetric(item?.port),
        formatSocketState(item?.state),
      ],
      query,
    ),
  )
}

/* ---------- 查询钩子 ---------- */

export function useNetwork() {
  const { api, status } = useServices()
  const interval = useVisiblePolling(NETWORK_POLL_MS)
  const query = useQuery({
    queryKey: NETWORK_QUERY_KEYS.view(),
    queryFn: () => api.get<NetworkResponse>('/network'),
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