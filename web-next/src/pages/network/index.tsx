/* 网络与监听端口只读页（M22-07）。
 *
 * - 接口卡片：名称、启用 / 回环 / operstate、MTU、MAC、IPv4 / IPv6 地址与前缀、
 *   IPv6 scope id；sysfs 属性读不到时显示未知，不伪造 0。
 * - 路由表：IPv4 / IPv6 目标与前缀、网关、接口、metric。
 * - DNS：/etc/resolv.conf 的 nameserver / search / options 与截断说明。
 * - 监听端口：TCP LISTEN / UDP UNCONN 的本地地址与端口；不含远端、进程与环境。
 * - 搜索、接口 / 路由 / 端口过滤、端口排序、刷新全部在前端完成；
 *   `GET /api/network` 固定无参数。
 * - **只读**：本页没有修改地址 / 路由 / DNS、起停接口或关闭端口的按钮，也不发
 *   任何写请求；不调用 ip / ifup / ifdown / iptables / nft / ss / netstat。
 * - 版式：PageHeader 与总览 / 监控 / 服务共用；搜索与过滤 / 排序共用一个工具行。
 *   路由与监听端口桌面是带表头的表格，<960 同一份 DOM 收成卡片式行，不横向挤压。
 */

import { useMemo, useState } from 'react'
import {
  AlertTriangleIcon,
  ArrowRightIcon,
  GlobeIcon,
  LockIcon,
  NetworkIcon,
  RefreshCwIcon,
  SearchIcon,
  ShieldCheckIcon,
} from 'lucide-react'
import { Link } from 'react-router'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { EmptyState } from '@/components/empty-state'
import { ListCard, ListToolbar } from '@/components/list-card'
import { ListPager } from '@/components/list-pager'
import { PageHeader } from '@/components/page-header'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import { useClientPage } from '@/lib/pagination'
import {
  INTERFACE_FILTERS,
  ROUTE_FILTERS,
  SOCKET_FILTERS,
  SOCKET_SORTS,
  addressFamilyLabel,
  blockNote,
  dnsNameservers,
  dnsNote,
  dnsOptions,
  dnsSearch,
  filterInterfaces,
  filterRoutes,
  filterSockets,
  formatAddress,
  formatMac,
  formatMetric,
  formatMtu,
  formatOperstate,
  formatRouteGateway,
  formatRouteIface,
  formatRouteTarget,
  formatSocketEndpoint,
  formatSocketState,
  interfaceAddresses,
  interfaceName,
  interfaceStatusLabel,
  networkInsights,
  normalizeInterfaceFilter,
  normalizeRouteFilter,
  normalizeSocketFilter,
  normalizeSocketSort,
  searchInterfaces,
  searchRoutes,
  searchSockets,
  sortInterfaces,
  sortRoutes,
  sortSockets,
  socketFamilyLabel,
  socketItems,
  socketsLimit,
  socketsTruncated,
  skippedSocketLines,
  totalInterfaces,
  totalRoutes,
  totalSockets,
  useNetwork,
  type InterfaceFilter,
  type NetworkDns,
  type NetworkInsight,
  type NetworkInterface,
  type NetworkRoute,
  type NetworkSocket,
  type RouteFilter,
  type SocketFilter,
  type SocketSort,
} from '@/lib/network'

const READ_ONLY_TITLE = '只读：不提供修改地址、路由、DNS 或端口'

const MOBILE_CELL =
  'align-top whitespace-normal max-[959px]:block max-[959px]:h-auto max-[959px]:w-auto max-[959px]:border-0 max-[959px]:p-0 max-[959px]:align-top max-[959px]:whitespace-normal'

function ListSkeleton() {
  return (
    <div className="flex min-w-0 flex-col gap-3" role="status" aria-label="正在读取网络信息">
      <div className="grid grid-cols-1 gap-3 min-[960px]:grid-cols-2">
        {Array.from({ length: 2 }).map((_, index) => (
          <Skeleton key={index} className="h-44 w-full" />
        ))}
      </div>
      <Skeleton className="h-36 w-full" />
      <Skeleton className="h-28 w-full" />
    </div>
  )
}

function ExposureCard({
  insight,
  onShowExposed,
  showingExposed,
}: {
  insight: NetworkInsight
  onShowExposed: () => void
  showingExposed: boolean
}) {
  const privateAddresses = insight.privateAddresses.slice(0, 6)
  const publicAddresses = insight.publicAddresses.slice(0, 6)
  return (
    <Card className="min-w-0 gap-0 py-0" data-testid="network-exposure">
      <CardHeader className="border-b p-4">
        <CardTitle className="flex flex-wrap items-center gap-2">
          <NetworkIcon className="size-4 text-ink-3" aria-hidden="true" />
          内网与暴露面
          <span className="text-xs font-normal text-ink-3">本机视角，不扫描其他主机</span>
        </CardTitle>
      </CardHeader>
      <CardContent className="grid gap-4 p-4 min-[900px]:grid-cols-3">
        <div className="flex min-w-0 flex-col gap-1">
          <p className="text-xs text-ink-3">内网地址</p>
          <p className="text-lg font-semibold tabular-nums">{insight.privateAddresses.length}</p>
          {privateAddresses.length ? (
            <ul className="flex min-w-0 flex-col gap-0.5 text-xs text-ink-2">
              {privateAddresses.map((item) => (
                <li key={item.iface + item.address} className="mono truncate" title={item.iface + ' ' + item.address}>
                  {item.iface} · {item.address}
                </li>
              ))}
            </ul>
          ) : (
            <p className="text-xs text-ink-3">没有读到 RFC1918/ULA 地址</p>
          )}
        </div>

        <div className="flex min-w-0 flex-col gap-1">
          <p className="text-xs text-ink-3">公网地址</p>
          <p className="text-lg font-semibold tabular-nums">{insight.publicAddresses.length}</p>
          {publicAddresses.length ? (
            <ul className="flex min-w-0 flex-col gap-0.5 text-xs text-ink-2">
              {publicAddresses.map((item) => (
                <li key={item.iface + item.address} className="mono truncate" title={item.iface + ' ' + item.address}>
                  {item.iface} · {item.address}
                </li>
              ))}
            </ul>
          ) : (
            <p className="text-xs text-ink-3">没有读到公网地址</p>
          )}
          <p className="text-xs text-ink-3">
            默认网关：{insight.gateways.length
              ? insight.gateways.map((route) => route.gateway).filter(Boolean).join('、') || '—'
              : '—'}
          </p>
          <p className="text-xs text-ink-3">
            DNS：{insight.dnsServers.length ? insight.dnsServers.join('、') : '—'}
          </p>
        </div>

        <div className="flex min-w-0 flex-col gap-2">
          <p className="text-xs text-ink-3">监听暴露面</p>
          {insight.socketsAvailable ? (
            <p className="flex items-baseline gap-2">
              <span className="text-lg font-semibold tabular-nums">
                {insight.socketsTruncated ? '≥' : ''}
                {insight.exposedPortCount}
              </span>
              <span className="text-xs text-ink-3">
                个端口不在回环地址，其中 {insight.wildcardPortCount} 个监听所有网卡
                {insight.socketsTruncated ? '（监听表已截断，计数为下界）' : ''}
              </span>
            </p>
          ) : (
            <p className="flex items-start gap-1 text-xs text-warn">
              <AlertTriangleIcon className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
              <span className="break-words">
                监听表不可用，无法判断暴露面
                {insight.socketsNote ? `：${insight.socketsNote}` : '。'}
              </span>
            </p>
          )}
          {insight.exposedSockets.length > 0 ? (
            <ul className="flex flex-col gap-0.5 text-xs text-ink-2">
              {insight.exposedSockets.slice(0, 3).map((item, index) => (
                <li key={String(item.family) + String(item.address) + String(item.port) + index} className="mono truncate">
                  {formatSocketEndpoint(item)}
                </li>
              ))}
              {insight.exposedSockets.length > 3 ? (
                <li className="text-ink-3">…还有 {insight.exposedSockets.length - 3} 个监听项</li>
              ) : null}
            </ul>
          ) : null}
          {insight.exposedSockets.length > 0 ? (
            <div className="rounded-md border border-warn/40 bg-warn-soft p-2 text-xs text-warn">
              <p className="flex items-center gap-1 font-medium">
                <AlertTriangleIcon className="size-3.5" aria-hidden="true" />
                内网/公网可能直接访问
              </p>
              <p className="mt-1 break-words">
                管理界面、VPN、数据库与未鉴权服务优先改回 127.0.0.1，或用防火墙限制来源。
                本页只显示本机监听，不确认上游设备是否会转发。
              </p>
              <Button
                size="xs"
                variant="outline"
                className="mt-2"
                onClick={onShowExposed}
              >
                {showingExposed ? '显示全部端口' : '只看暴露端口'}
                <ArrowRightIcon data-icon="inline-end" />
              </Button>
              <Button size="xs" variant="ghost" className="mt-2 ms-1" asChild>
                <Link to="/security/audit">安全检测（进程/防火墙）</Link>
              </Button>
            </div>
          ) : insight.socketsAvailable ? (
            <p className="flex items-center gap-1 text-xs text-ok">
              <ShieldCheckIcon className="size-3.5" aria-hidden="true" />
              {insight.socketsTruncated
                ? '已读取的监听项里没有非回环监听（列表已截断，可能不完整）'
                : '没有发现非回环监听（只读快照）'}
            </p>
          ) : null}
        </div>
      </CardContent>
    </Card>
  )
}

function SectionTitle({
  icon: Icon,
  title,
  count,
  note,
}: {
  icon: typeof GlobeIcon
  title: string
  count?: string
  note?: string
}) {
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <h2 className="flex items-center gap-2 text-sm font-medium">
        <Icon className="size-4 shrink-0 text-ink-3" aria-hidden="true" />
        {title}
        {count ? <span className="text-xs font-normal text-ink-3">{count}</span> : null}
      </h2>
      {note ? <p className="min-w-0 break-words text-xs text-ink-3">{note}</p> : null}
    </div>
  )
}

const HEAD_CELL =
  'h-9 border-b border-border/60 bg-muted/60 px-3.5 py-2 text-xs font-semibold whitespace-nowrap text-ink-2'
const CELL =
  'h-[46px] border-b border-border/60 px-3.5 py-2 align-middle whitespace-nowrap'
const IFACE_MOBILE_CELL =
  'max-[959px]:block max-[959px]:h-auto max-[959px]:w-auto max-[959px]:border-0 max-[959px]:p-0 max-[959px]:align-top max-[959px]:whitespace-normal'

/** 桌面紧凑行：接口 / 状态 / 地址 / MTU·MAC；IPv4 最多两行、IPv6 只显示首条 +N。 */
function InterfaceRow({ item }: { item: NetworkInterface }) {
  const name = interfaceName(item) || '—'
  const addresses = interfaceAddresses(item)
  const ipv4 = addresses.filter((address) => String(address.family ?? '') === 'ipv4')
  const ipv6 = addresses.filter((address) => String(address.family ?? '') === 'ipv6')
  const shown = ipv4.length > 0 || ipv6.length > 0
    ? [...ipv4.slice(0, 2), ...(ipv6.length > 0 ? [ipv6[0]] : [])]
    : addresses.slice(0, 2)
  const rest = addresses.length - shown.length
  const allAddresses = addresses.map((address) => formatAddress(address)).join('、')

  return (
    <TableRow className="min-w-0 h-[46px] border-border/60 hover:bg-muted/40 max-[959px]:block max-[959px]:h-auto max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3.5">
      <TableCell className={cn(CELL, IFACE_MOBILE_CELL, 'max-[959px]:pb-0.5')}>
        <span className="flex min-w-0 items-center gap-1.5">
          <span className="mono min-w-0 truncate text-sm font-medium" title={name}>{name}</span>
          {item.loopback === true ? <Badge variant="secondary" className="shrink-0">回环</Badge> : null}
        </span>
      </TableCell>

      <TableCell className={cn(CELL, IFACE_MOBILE_CELL)}>
        <span className="flex min-w-0 flex-wrap items-center gap-1">
          <Badge variant={item.up === true ? 'ok' : item.up === false ? 'muted' : 'neutral'}>
            {interfaceStatusLabel(item)}
          </Badge>
          <span className="text-xs text-ink-3">operstate {formatOperstate(item.operstate)}</span>
        </span>
      </TableCell>

      <TableCell className={cn(CELL, IFACE_MOBILE_CELL, 'max-[959px]:py-0.5')}>
        {shown.length > 0 ? (
          <ul className="flex min-w-0 flex-col gap-0.5" aria-label={name + ' 的地址'} title={allAddresses}>
            {shown.map((address, index) => {
              const text = formatAddress(address)
              return (
                <li
                  key={text + '-' + index}
                  className={cn(
                    'flex min-w-0 items-baseline gap-1.5 text-xs',
                    index >= 2 && 'max-[959px]:hidden',
                  )}
                >
                  <Badge variant="muted" className="shrink-0">{addressFamilyLabel(address.family)}</Badge>
                  <span className="mono min-w-0 truncate" title={text}>{text}</span>
                  {index === shown.length - 1 && rest > 0 ? (
                    <span className="shrink-0 text-xs text-ink-3">+{rest}</span>
                  ) : null}
                </li>
              )
            })}
          </ul>
        ) : (
          <span className="text-xs text-ink-3">没有读到地址</span>
        )}
      </TableCell>

      <TableCell className={cn(CELL, IFACE_MOBILE_CELL)}>
        <span className="flex items-baseline gap-1 text-xs text-ink-3">
          <span>MTU</span>
          <span className="mono min-w-0 truncate text-ink-2">{formatMtu(item.mtu)}</span>
        </span>
        <span className="mono block min-w-0 truncate text-xs text-ink-3" title={String(item.mac ?? '')}>
          {formatMac(item.mac)}
        </span>
      </TableCell>
    </TableRow>
  )
}

function RouteRow({ item }: { item: NetworkRoute }) {
  return (
    <TableRow className="min-w-0 h-[46px] align-top border-border/60 hover:bg-muted/40 max-[959px]:block max-[959px]:h-auto max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3.5">
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <Badge variant="muted">{addressFamilyLabel(item.family)}</Badge>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="mono min-w-0 break-all text-sm" title={formatRouteTarget(item)}>
          目标 {formatRouteTarget(item)}
        </span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="mono min-w-0 break-all text-xs text-ink-2" title={formatRouteGateway(item)}>
          网关 {formatRouteGateway(item)}
        </span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="mono min-w-0 break-all text-xs text-ink-3">
          接口 {formatRouteIface(item)}
        </span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="mono text-xs text-ink-3">metric {formatMetric(item.metric)}</span>
      </TableCell>
    </TableRow>
  )
}

function SocketRow({ item }: { item: NetworkSocket }) {
  const endpoint = formatSocketEndpoint(item)
  return (
    <TableRow className="min-w-0 h-[46px] align-top border-border/60 hover:bg-muted/40 max-[959px]:block max-[959px]:h-auto max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3.5">
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <Badge variant="neutral">{socketFamilyLabel(item)}</Badge>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="mono min-w-0 break-all text-sm" title={endpoint}>{endpoint}</span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <Badge variant={item.state === 'LISTEN' ? 'ok' : 'muted'}>
          {formatSocketState(item.state)}
        </Badge>
      </TableCell>
    </TableRow>
  )
}

function DnsBlock({ dns }: { dns: NetworkDns }) {
  const nameservers = dnsNameservers(dns)
  const search = dnsSearch(dns)
  const options = dnsOptions(dns)
  const note = dnsNote(dns)

  if (nameservers.length === 0 && search.length === 0 && options.length === 0) {
    return (
      <EmptyState
        icon={GlobeIcon}
        title="没有读到 DNS 配置"
        body={note || '/etc/resolv.conf 可读，但没有 nameserver / search / options 指令。'}
      />
    )
  }

  return (
    <Card className="min-w-0 gap-0 py-0">
      <div className="flex min-w-0 flex-col gap-3 p-3">
        {note ? <p className="min-w-0 break-words text-xs text-ink-3">{note}</p> : null}
        <div className="flex min-w-0 flex-col gap-1">
          <span className="text-xs text-ink-3">nameserver</span>
          {nameservers.length > 0 ? (
            <ul className="flex min-w-0 flex-wrap gap-1.5" aria-label="DNS nameserver">
              {nameservers.map((server) => (
                <li key={server} className="mono rounded-md border border-border bg-muted/40 px-2 py-1 text-xs">
                  {server}
                </li>
              ))}
            </ul>
          ) : (
            <span className="text-xs text-ink-3">未配置</span>
          )}
        </div>
        <div className="flex min-w-0 flex-col gap-1">
          <span className="text-xs text-ink-3">search</span>
          <span className="mono min-w-0 break-all text-xs">
            {search.length > 0 ? search.join(', ') : '未配置'}
          </span>
        </div>
        <div className="flex min-w-0 flex-col gap-1">
          <span className="text-xs text-ink-3">options</span>
          <span className="mono min-w-0 break-all text-xs">
            {options.length > 0 ? options.join(', ') : '未配置'}
          </span>
        </div>
      </div>
    </Card>
  )
}

export function NetworkPage() {
  const [search, setSearch] = useState('')
  const [interfaceFilter, setInterfaceFilter] = useState<InterfaceFilter>('all')
  const [routeFilter, setRouteFilter] = useState<RouteFilter>('all')
  const [socketFilter, setSocketFilter] = useState<SocketFilter>('all')
  const [socketSort, setSocketSort] = useState<SocketSort>('port')
  const query = useNetwork()

  const allInterfaces = useMemo(
    () => (Array.isArray(query.data?.interfaces) ? query.data.interfaces : []),
    [query.data?.interfaces],
  )
  const allRoutes = useMemo(
    () => (Array.isArray(query.data?.routes) ? query.data.routes : []),
    [query.data?.routes],
  )
  const allSockets = useMemo(() => socketItems(query.data?.sockets), [query.data?.sockets])

  const interfaces = useMemo(
    () => sortInterfaces(searchInterfaces(filterInterfaces(allInterfaces, interfaceFilter), search), 'name'),
    [allInterfaces, interfaceFilter, search],
  )
  const routes = useMemo(
    () => sortRoutes(searchRoutes(filterRoutes(allRoutes, routeFilter), search), 'family'),
    [allRoutes, routeFilter, search],
  )
  const sockets = useMemo(
    () => sortSockets(searchSockets(filterSockets(allSockets, socketFilter), search), socketSort),
    [allSockets, socketFilter, search, socketSort],
  )
  const routePaged = useClientPage(routes, routeFilter + '|' + search)
  const socketPaged = useClientPage(sockets, socketFilter + '|' + socketSort + '|' + search)

  const data = query.data
  const insight = useMemo(() => networkInsights(data), [data])
  const dns = data?.dns ?? null
  const socketsBlock = data?.sockets ?? null
  const totalIface = totalInterfaces(data)
  const totalRoute = totalRoutes(data)
  const totalSocket = totalSockets(socketsBlock)
  const truncatedSockets = socketsTruncated(socketsBlock)
  const socketLimit = socketsLimit(socketsBlock)
  const skippedSockets = skippedSocketLines(socketsBlock)
  const socketLocalNote = typeof socketsBlock?.note === 'string' ? socketsBlock.note.trim() : ''
  const searched = search.trim().length > 0
  const interfaceNarrowed = interfaceFilter !== 'all' || searched
  const routeNarrowed = routeFilter !== 'all' || searched
  const socketNarrowed = socketFilter !== 'all' || searched
  const refreshing = query.isFetching && !query.isPending

  const interfaceEmptyTitle = interfaceNarrowed && allInterfaces.length > 0
    ? '没有匹配的网络接口'
    : '没有读到网络接口'
  const interfaceEmptyBody = interfaceNarrowed && allInterfaces.length > 0
    ? '换个搜索词或过滤条件，或切回「全部」。'
    : '没有从 getifaddrs 读到任何接口；非 Linux 主机或受限容器可能没有网络接口。'
  const routeEmptyTitle = routeNarrowed && allRoutes.length > 0 ? '没有匹配的路由' : '没有读到路由'
  const routeEmptyBody = routeNarrowed && allRoutes.length > 0
    ? '换个搜索词或地址族过滤，或切回「全部」。'
    : '没有从 /proc/net/route 或 /proc/net/ipv6_route 读到路由。'
  const socketEmptyTitle = socketNarrowed && allSockets.length > 0
    ? '没有匹配的监听端口'
    : '没有读到监听端口'
  const socketEmptyBody = socketNarrowed && allSockets.length > 0
    ? '换个搜索词或协议过滤，或切回「全部」。'
    : '没有从 /proc/net/{tcp,tcp6,udp,udp6} 读到监听中的本地端点。'

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="网络"
        icon={NetworkIcon}
        description="本机接口、地址与前缀、路由、DNS 与监听端口，只读展示。数据来自 getifaddrs、/sys/class/net、/proc/net 与 /etc/resolv.conf；缺失时显示未知，不以 0 代替。"
        actions={
          <Button
            size="sm"
            variant="outline"
            aria-label="刷新网络信息"
            disabled={refreshing}
            onClick={() => void query.refetch()}
          >
            <RefreshCwIcon data-icon="inline-start" className={refreshing ? 'animate-spin' : undefined} />
            刷新
          </Button>
        }
      />

      <Alert>
        <LockIcon />
        <AlertTitle>{READ_ONLY_TITLE}</AlertTitle>
        <AlertDescription>
          本页只调用 GET /api/network，读取 getifaddrs、/sys/class/net、/proc/net 与
          /etc/resolv.conf。不调用 ip / ifup / ifdown / iptables / nft / ss / netstat，
          不抓包、不打开 socket 做连接，也不读取进程 / 环境变量 / 私钥 / 证书。需要修改
          地址、路由、DNS 或防火墙时，请在宿主机上操作。监听端口只显示本地端点，不含进程归属。
        </AlertDescription>
      </Alert>

      {data ? (
        <ExposureCard
          insight={insight}
          showingExposed={socketFilter === 'exposed'}
          onShowExposed={() => {
            setSocketFilter(socketFilter === 'exposed' ? 'all' : 'exposed')
            document.getElementById('network-sockets')?.scrollIntoView({ behavior: 'smooth', block: 'start' })
          }}
        />
      ) : null}

      <ListToolbar>
        <div className="relative w-full min-w-[180px] sm:max-w-xs">
          <SearchIcon
            className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-ink-3"
            aria-hidden="true"
          />
          <Input
            aria-label="搜索网络"
            className="pl-8"
            placeholder="接口 / 地址 / 网关 / 端口"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
          />
        </div>
        <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
          <span>接口</span>
          <NativeSelect
            aria-label="过滤接口"
            className="w-[104px] max-[959px]:h-10"
            value={interfaceFilter}
            onChange={(event) => setInterfaceFilter(normalizeInterfaceFilter(event.target.value))}
          >
            {INTERFACE_FILTERS.map((option) => (
              <option key={option.id} value={option.id}>{option.label}</option>
            ))}
          </NativeSelect>
        </label>
        <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
          <span>路由</span>
          <NativeSelect
            aria-label="过滤路由"
            className="w-[92px] max-[959px]:h-10"
            value={routeFilter}
            onChange={(event) => setRouteFilter(normalizeRouteFilter(event.target.value))}
          >
            {ROUTE_FILTERS.map((option) => (
              <option key={option.id} value={option.id}>{option.label}</option>
            ))}
          </NativeSelect>
        </label>
        <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
          <span>端口</span>
          <NativeSelect
            aria-label="过滤监听端口"
            className="w-[104px] max-[959px]:h-10"
            value={socketFilter}
            onChange={(event) => setSocketFilter(normalizeSocketFilter(event.target.value))}
          >
            {SOCKET_FILTERS.map((option) => (
              <option key={option.id} value={option.id}>{option.label}</option>
            ))}
          </NativeSelect>
        </label>
        <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
          <span>端口排序</span>
          <NativeSelect
            aria-label="监听端口排序"
            className="w-[104px] max-[959px]:h-10"
            value={socketSort}
            onChange={(event) => setSocketSort(normalizeSocketSort(event.target.value))}
          >
            {SOCKET_SORTS.map((option) => (
              <option key={option.id} value={option.id}>{option.label}</option>
            ))}
          </NativeSelect>
        </label>
      </ListToolbar>

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>网络信息加载失败</AlertTitle>
          <AlertDescription className="break-words">{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次读取的结果</AlertTitle>
          <AlertDescription className="break-words">{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isPending ? <ListSkeleton /> : null}

      {query.data ? (
        <>
          <section className="flex min-w-0 flex-col" role="region" aria-label="网络接口">
            <ListCard
              title="接口"
              meta={'共 ' + totalIface + ' 个' + (interfaceNarrowed ? ' · 当前显示 ' + interfaces.length + ' 个' : '')}
              hint={data?.interfaces === null ? undefined : blockNote(data, 'interfaces') || undefined}
            >
              {data?.interfaces === null ? (
                <div className="p-3">
                  <Alert variant="warning">
                    <AlertTitle>无法读取网络接口</AlertTitle>
                    <AlertDescription className="break-words">
                      {blockNote(data, 'interfaces') || 'getifaddrs 枚举失败。'}
                    </AlertDescription>
                  </Alert>
                </div>
              ) : interfaces.length > 0 ? (
                <Table
                  aria-label="网络接口列表"
                  className="min-w-0 [table-layout:fixed] max-[959px]:block"
                >
                  <TableHeader className="max-[959px]:hidden">
                    <TableRow className="hover:bg-transparent">
                      <TableHead className={cn(HEAD_CELL, 'w-[26%]')}>接口</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[14%]')}>状态</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[42%]')}>地址</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[18%]')}>MTU · MAC</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                    {interfaces.map((item, index) => (
                      <InterfaceRow key={(interfaceName(item) || 'iface') + '-' + index} item={item} />
                    ))}
                  </TableBody>
                </Table>
              ) : (
                <EmptyState
                  icon={NetworkIcon}
                  title={interfaceEmptyTitle}
                  body={interfaceEmptyBody}
                  className="min-h-52 border-0 bg-transparent whitespace-normal"
                />
              )}
            </ListCard>
          </section>

          <section className="flex min-w-0 flex-col gap-2" role="region" aria-label="路由表">
            <SectionTitle
              icon={GlobeIcon}
              title="路由"
              count={'共 ' + totalRoute + ' 条' + (routeNarrowed ? ' · 当前显示 ' + routes.length + ' 条' : '')}
              note={data?.routes === null ? undefined : blockNote(data, 'routes') || undefined}
            />
            {data?.routes === null ? (
              <Alert variant="warning">
                <AlertTitle>无法读取路由表</AlertTitle>
                <AlertDescription className="break-words">
                  {blockNote(data, 'routes') || '路由表不可用。'}
                </AlertDescription>
              </Alert>
            ) : routes.length > 0 ? (
              <Card className="min-w-0 gap-0 overflow-hidden py-0">
                <Table
                  aria-label="路由表列表"
                  className="min-w-0 [table-layout:fixed] max-[959px]:block"
                >
                  <TableHeader className="max-[959px]:hidden">
                    <TableRow className="hover:bg-transparent">
                      <TableHead className={cn(HEAD_CELL, 'w-[72px]')}>协议</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[30%]')}>目标</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[28%]')}>网关</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[16%]')}>接口</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[72px]')}>metric</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                    {routePaged.pageItems.map((item, index) => (
                      <RouteRow key={(item.family ?? 'route') + '-' + String(item.target ?? '') + '-' + index} item={item} />
                    ))}
                  </TableBody>
                </Table>
                <ListPager
                  page={routePaged.page}
                  pageCount={routePaged.pageCount}
                  total={routePaged.total}
                  onPageChange={routePaged.setPage}
                />
              </Card>
            ) : (
              <EmptyState icon={GlobeIcon} title={routeEmptyTitle} body={routeEmptyBody} />
            )}
          </section>

          <section className="flex min-w-0 flex-col gap-2" role="region" aria-label="DNS 配置">
            <SectionTitle
              icon={GlobeIcon}
              title="DNS"
              note={dns === null ? undefined : blockNote(data, 'dns') || undefined}
            />
            {dns === null ? (
              <Alert variant="warning">
                <AlertTitle>无法读取 DNS 配置</AlertTitle>
                <AlertDescription className="break-words">
                  {blockNote(data, 'dns') || '/etc/resolv.conf 不可用。'}
                </AlertDescription>
              </Alert>
            ) : (
              <DnsBlock dns={dns} />
            )}
          </section>

          <section id="network-sockets" className="flex min-w-0 flex-col gap-2 scroll-mt-4" role="region" aria-label="监听端口">
            <SectionTitle
              icon={NetworkIcon}
              title="监听端口"
              count={'共 ' + totalSocket + ' 个' + (socketNarrowed ? ' · 当前显示 ' + sockets.length + ' 个' : '')}
              note={
                socketsBlock === null
                  ? undefined
                  : socketLocalNote || blockNote(data, 'sockets') || undefined
              }
            />
            {socketsBlock === null ? (
              <Alert variant="warning">
                <AlertTitle>无法读取监听端口</AlertTitle>
                <AlertDescription className="break-words">
                  {blockNote(data, 'sockets') || '/proc/net 监听表不可用。'}
                </AlertDescription>
              </Alert>
            ) : sockets.length > 0 ? (
              <Card className="min-w-0 gap-0 overflow-hidden py-0">
                <Table
                  aria-label="监听端口列表"
                  className="min-w-0 [table-layout:fixed] max-[959px]:block"
                >
                  <TableHeader className="max-[959px]:hidden">
                    <TableRow className="hover:bg-transparent">
                      <TableHead className={cn(HEAD_CELL, 'w-[88px]')}>协议</TableHead>
                      <TableHead className={HEAD_CELL}>本地端点</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[150px]')}>状态</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                    {socketPaged.pageItems.map((item, index) => (
                      <SocketRow key={(item.family ?? 'sock') + '-' + String(item.address ?? '') + '-' + String(item.port ?? '') + '-' + index} item={item} />
                    ))}
                  </TableBody>
                </Table>
                <ListPager
                  page={socketPaged.page}
                  pageCount={socketPaged.pageCount}
                  total={socketPaged.total}
                  onPageChange={socketPaged.setPage}
                  note={
                    <span className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
                      <span className="flex items-center gap-1">
                        <LockIcon className="size-3" aria-hidden="true" />
                        每 30 秒自动刷新，页面不可见时暂停
                      </span>
                      <span className="min-w-0 break-words">
                        上限 {socketLimit} 条{truncatedSockets ? ' · 已截断' : ''}
                        {skippedSockets > 0 ? ' · 已跳过 ' + skippedSockets + ' 行无法解析的记录' : ''}
                        {' · '}不含远端地址、进程与环境
                      </span>
                    </span>
                  }
                />
              </Card>
            ) : (
              <EmptyState icon={NetworkIcon} title={socketEmptyTitle} body={socketEmptyBody} />
            )}
            {socketPaged.pageCount > 1 ? null : (
              <p className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-xs text-ink-3">
                <span className="flex items-center gap-1">
                  <LockIcon className="size-3" aria-hidden="true" />
                  每 30 秒自动刷新，页面不可见时暂停
                </span>
                <span className="min-w-0 break-words">
                  上限 {socketLimit} 条{truncatedSockets ? ' · 已截断' : ''}
                  {skippedSockets > 0 ? ' · 已跳过 ' + skippedSockets + ' 行无法解析的记录' : ''}
                  {' · '}不含远端地址、进程与环境
                </span>
              </p>
            )}
          </section>
        </>
      ) : null}
    </div>
  )
}
