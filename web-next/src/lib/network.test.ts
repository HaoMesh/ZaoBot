/* 网络只读页数据层（M22-07）：格式化、搜索、过滤、排序、上限/notes 读取。
 * 断言未知值不被当成 0，IPv6 scope / 前缀与端口排序稳定。 */

import { describe, expect, it } from 'vitest'
import {
  INTERFACE_FILTERS,
  ROUTE_FILTERS,
  SOCKET_FILTERS,
  addressFamilyLabel,
  addressScope,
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
  isExposedSocket,
  networkInsights,
  normalizeInterfaceFilter,
  normalizeInterfaceSort,
  normalizeRouteFilter,
  normalizeRouteSort,
  normalizeSocketFilter,
  normalizeSocketSort,
  searchInterfaces,
  searchRoutes,
  searchSockets,
  skippedSocketLines,
  socketFamilyLabel,
  socketItems,
  socketExposure,
  socketsLimit,
  socketsTruncated,
  sortInterfaces,
  sortRoutes,
  sortSockets,
  totalInterfaces,
  totalRoutes,
  totalSockets,
  type NetworkInterface,
  type NetworkResponse,
  type NetworkRoute,
  type NetworkSocket,
} from './network'

const IFACES: NetworkInterface[] = [
  {
    name: 'eth1',
    up: false,
    loopback: false,
    mtu: null,
    mac: null,
    operstate: null,
    addresses: [],
  },
  {
    name: 'eth0',
    up: true,
    loopback: false,
    mtu: 1500,
    mac: 'aa:bb:cc:dd:ee:ff',
    operstate: 'up',
    addresses: [
      { family: 'ipv4', address: '192.168.5.105', prefix: 24, scope_id: null },
      { family: 'ipv6', address: 'fe80::1', prefix: 64, scope_id: 2 },
    ],
  },
  {
    name: 'lo',
    up: true,
    loopback: true,
    mtu: 65536,
    mac: '00:00:00:00:00:00',
    operstate: 'unknown',
    addresses: [{ family: 'ipv4', address: '127.0.0.1', prefix: 8 }],
  },
]

const ROUTES: NetworkRoute[] = [
  {
    family: 'ipv6',
    target: '::',
    prefix: 0,
    gateway: 'fe80::1',
    iface: 'eth0',
    metric: 1024,
  },
  {
    family: 'ipv4',
    target: '192.168.5.0',
    prefix: 24,
    gateway: null,
    iface: 'eth0',
    metric: 0,
  },
  {
    family: 'ipv4',
    target: '0.0.0.0',
    prefix: 0,
    gateway: '192.168.5.1',
    iface: 'eth0',
    metric: 100,
  },
  {
    family: 'ipv4',
    target: '10.0.0.0',
    prefix: 8,
    gateway: '10.0.0.1',
    iface: 'eth1',
    metric: null,
  },
]

const SOCKETS: NetworkSocket[] = [
  { family: 'udp6', address: '::1', port: 53, state: 'UNCONN' },
  { family: 'tcp', address: '0.0.0.0', port: 22, state: 'LISTEN' },
  { family: 'tcp6', address: '::', port: 80, state: 'LISTEN' },
  { family: 'udp', address: '0.0.0.0', port: 53, state: 'UNCONN' },
]

function response(overrides: Partial<NetworkResponse> = {}): NetworkResponse {
  return {
    interfaces: IFACES,
    routes: ROUTES,
    dns: {
      nameservers: ['1.1.1.1', '8.8.8.8'],
      search: ['example.com'],
      options: ['edns0'],
    },
    sockets: { items: SOCKETS, returned: SOCKETS.length, limit: 2000, truncated: false },
    notes: {},
    ...overrides,
  }
}

describe('标签与格式化', () => {
  it('地址带前缀与 IPv6 scope；未知前缀不写 /0，缺失地址显示 —', () => {
    expect(formatAddress({ family: 'ipv4', address: '192.168.5.105', prefix: 24 })).toBe(
      '192.168.5.105/24',
    )
    expect(formatAddress({ family: 'ipv6', address: 'fe80::1', prefix: 64, scope_id: 2 })).toBe(
      'fe80::1%2/64',
    )
    expect(formatAddress({ family: 'ipv4', address: '10.0.0.1', prefix: null })).toBe('10.0.0.1')
    expect(formatAddress({ address: '' })).toBe('—')
    expect(formatAddress(null)).toBe('—')
    expect(addressFamilyLabel('ipv4')).toBe('IPv4')
    expect(addressFamilyLabel('ipv6')).toBe('IPv6')
    expect(addressFamilyLabel('other')).toBe('other')
    expect(addressFamilyLabel(null)).toBe('未知')
  })

  it('MTU / MAC / operstate / 状态：缺失显式写未知，不显示 0', () => {
    expect(formatMtu(1500)).toBe('1500')
    expect(formatMtu(null)).toBe('—')
    expect(formatMtu('abc')).toBe('—')
    expect(formatMac('aa:bb:cc:dd:ee:ff')).toBe('aa:bb:cc:dd:ee:ff')
    expect(formatMac('')).toBe('—')
    expect(formatOperstate('up')).toBe('up')
    expect(formatOperstate(null)).toBe('未知')
    expect(interfaceStatusLabel({ up: true })).toBe('已启用')
    expect(interfaceStatusLabel({ up: false })).toBe('已停用')
    expect(interfaceStatusLabel({})).toBe('状态未知')
    expect(interfaceName({ name: ' eth0 ' })).toBe('eth0')
    expect(interfaceAddresses(null)).toEqual([])
    expect(interfaceAddresses({ addresses: [{ address: '' }, { address: '1.2.3.4' }] })).toHaveLength(1)
  })

  it('路由目标 / 网关 / 接口 / metric：直连不伪造 0.0.0.0', () => {
    expect(formatRouteTarget({ target: '0.0.0.0', prefix: 0 })).toBe('0.0.0.0/0')
    expect(formatRouteTarget({ target: '2001:db8::', prefix: 64 })).toBe('2001:db8::/64')
    expect(formatRouteTarget({ target: '10.0.0.0', prefix: null })).toBe('10.0.0.0')
    expect(formatRouteTarget({})).toBe('—')
    expect(formatRouteGateway({ gateway: null })).toBe('无网关')
    expect(formatRouteGateway({ gateway: '192.168.5.1' })).toBe('192.168.5.1')
    expect(formatRouteIface({ iface: null })).toBe('—')
    expect(formatMetric(0)).toBe('0')
    expect(formatMetric(null)).toBe('—')
  })

  it('端口端点与状态：IPv6 方括号，LISTEN / UNCONN 中英并列', () => {
    expect(formatSocketEndpoint({ family: 'tcp', address: '0.0.0.0', port: 22 })).toBe('0.0.0.0:22')
    expect(formatSocketEndpoint({ family: 'tcp6', address: '::', port: 80 })).toBe('[::]:80')
    expect(formatSocketEndpoint({ address: '::1', port: null })).toBe('[::1]')
    expect(formatSocketEndpoint({ address: '', port: 80 })).toBe('—')
    expect(formatSocketState('LISTEN')).toBe('LISTEN · 监听')
    expect(formatSocketState('UNCONN')).toBe('UNCONN · 未连接')
    expect(formatSocketState('OTHER')).toBe('OTHER')
    expect(formatSocketState(null)).toBe('状态未知')
    expect(socketFamilyLabel({ family: 'tcp6' })).toBe('TCP6')
    expect(socketFamilyLabel({})).toBe('未知')
  })

  it('过滤与排序选项清单完整', () => {
    expect(INTERFACE_FILTERS.map((item) => item.id)).toEqual(['all', 'up', 'down', 'loopback'])
    expect(ROUTE_FILTERS.map((item) => item.id)).toEqual(['all', 'ipv4', 'ipv6'])
    expect(SOCKET_FILTERS.map((item) => item.id)).toEqual(['all', 'tcp', 'tcp6', 'udp', 'udp6', 'exposed'])
    expect(normalizeSocketFilter('exposed')).toBe('exposed')
    expect(normalizeInterfaceFilter('down')).toBe('down')
    expect(normalizeInterfaceFilter('nope')).toBe('all')
    expect(normalizeInterfaceSort('mtu')).toBe('mtu')
    expect(normalizeInterfaceSort('nope')).toBe('name')
    expect(normalizeRouteFilter('ipv6')).toBe('ipv6')
    expect(normalizeRouteFilter('tcp')).toBe('all')
    expect(normalizeRouteSort('metric')).toBe('metric')
    expect(normalizeRouteSort('nope')).toBe('family')
    expect(normalizeSocketFilter('udp6')).toBe('udp6')
    expect(normalizeSocketFilter('ipv6')).toBe('all')
    expect(normalizeSocketSort('address')).toBe('address')
    expect(normalizeSocketSort('nope')).toBe('port')
  })
})

describe('过滤与排序', () => {
  it('接口过滤：启用 / 停用 / 回环，未知状态不冒充停用', () => {
    expect(filterInterfaces(IFACES, 'all')).toHaveLength(3)
    expect(filterInterfaces(IFACES, 'up').map((item) => item.name)).toEqual(['eth0', 'lo'])
    expect(filterInterfaces(IFACES, 'down').map((item) => item.name)).toEqual(['eth1'])
    expect(filterInterfaces(IFACES, 'loopback').map((item) => item.name)).toEqual(['lo'])
    expect(filterInterfaces([{ name: 'x' }], 'down')).toHaveLength(0)
    expect(filterInterfaces(null, 'all')).toEqual([])
    // 不修改原数组。
    const original = [...IFACES]
    filterInterfaces(IFACES, 'up')
    expect(IFACES).toEqual(original)
  })

  it('接口排序：名称升序；MTU 降序且 null 最后', () => {
    expect(sortInterfaces(IFACES, 'name').map((item) => item.name)).toEqual(['eth0', 'eth1', 'lo'])
    expect(sortInterfaces(IFACES, 'mtu').map((item) => item.name)).toEqual(['lo', 'eth0', 'eth1'])
    expect(sortInterfaces(null, 'name')).toEqual([])
  })

  it('路由过滤与排序：地址族、目标、metric（null 最后）', () => {
    expect(filterRoutes(ROUTES, 'all')).toHaveLength(4)
    expect(filterRoutes(ROUTES, 'ipv4').map((item) => item.target)).toEqual([
      '192.168.5.0',
      '0.0.0.0',
      '10.0.0.0',
    ])
    expect(filterRoutes(ROUTES, 'ipv6').map((item) => item.target)).toEqual(['::'])
    expect(filterRoutes([{ family: 'other' }], 'ipv6')).toHaveLength(0)
    expect(filterRoutes(null, 'all')).toEqual([])

    // family 排序：ipv4 在前；同族按 target。
    expect(sortRoutes(ROUTES, 'family').map((item) => item.target)).toEqual([
      '0.0.0.0',
      '10.0.0.0',
      '192.168.5.0',
      '::',
    ])
    expect(sortRoutes(ROUTES, 'metric').map((item) => item.metric)).toEqual([0, 100, 1024, null])
    expect(sortRoutes(ROUTES, 'target')[0].target).toBe('0.0.0.0')
    expect(sortRoutes(null, 'family')).toEqual([])
  })

  it('端口过滤精确到 tcp / tcp6 / udp / udp6；排序按端口、协议、地址', () => {
    expect(filterSockets(SOCKETS, 'all')).toHaveLength(4)
    expect(filterSockets(SOCKETS, 'tcp').map((item) => item.port)).toEqual([22])
    expect(filterSockets(SOCKETS, 'tcp6').map((item) => item.port)).toEqual([80])
    expect(filterSockets(SOCKETS, 'udp').map((item) => item.address)).toEqual(['0.0.0.0'])
    expect(filterSockets(SOCKETS, 'udp6').map((item) => item.address)).toEqual(['::1'])
    expect(filterSockets(null, 'all')).toEqual([])

    expect(sortSockets(SOCKETS, 'port').map((item) => item.port)).toEqual([22, 53, 53, 80])
    expect(sortSockets(SOCKETS, 'family').map((item) => item.family)).toEqual([
      'tcp',
      'tcp6',
      'udp',
      'udp6',
    ])
    expect(sortSockets(SOCKETS, 'address')[0].address).toBe('0.0.0.0')
    expect(sortSockets([{ address: 'z' }, { address: 'a', port: null }, { address: 'b', port: 5 }], 'port').map((item) => item.address)).toEqual([
      'b',
      'a',
      'z',
    ])
    expect(sortSockets(null, 'port')).toEqual([])
  })
})

describe('搜索', () => {
  it('接口：名称、地址、MAC、状态与 MTU；大小写不敏感', () => {
    expect(searchInterfaces(IFACES, 'ETH0').map((item) => item.name)).toEqual(['eth0'])
    expect(searchInterfaces(IFACES, '192.168.5').map((item) => item.name)).toEqual(['eth0'])
    expect(searchInterfaces(IFACES, 'fe80::1%2/64').map((item) => item.name)).toEqual(['eth0'])
    expect(searchInterfaces(IFACES, 'aa:bb').map((item) => item.name)).toEqual(['eth0'])
    expect(searchInterfaces(IFACES, '已停用').map((item) => item.name)).toEqual(['eth1'])
    expect(searchInterfaces(IFACES, '65536').map((item) => item.name)).toEqual(['lo'])
    expect(searchInterfaces(IFACES, '')).toEqual(IFACES)
    expect(searchInterfaces(null, 'eth0')).toEqual([])
  })

  it('路由：目标 / 网关 / 接口 / metric', () => {
    expect(searchRoutes(ROUTES, '192.168.5.1').map((item) => item.target)).toEqual(['0.0.0.0'])
    expect(searchRoutes(ROUTES, 'ipv6').map((item) => item.target)).toEqual(['::'])
    expect(searchRoutes(ROUTES, 'eth1').map((item) => item.target)).toEqual(['10.0.0.0'])
    expect(searchRoutes(ROUTES, '无网关').map((item) => item.target)).toEqual(['192.168.5.0'])
    expect(searchRoutes(ROUTES, '1024').map((item) => item.target)).toEqual(['::'])
    expect(searchRoutes(ROUTES, '')).toEqual(ROUTES)
  })

  it('监听端口：地址 / 端口 / 协议 / 状态', () => {
    expect(searchSockets(SOCKETS, 'udp').map((item) => item.family)).toEqual(['udp6', 'udp'])
    expect(searchSockets(SOCKETS, '::').map((item) => item.family)).toEqual(['udp6', 'tcp6'])
    expect(searchSockets(SOCKETS, '22').map((item) => item.port)).toEqual([22])
    expect(searchSockets(SOCKETS, 'listen').map((item) => item.port)).toEqual([22, 80])
    expect(searchSockets(SOCKETS, '未连接').map((item) => item.family)).toEqual(['udp6', 'udp'])
    expect(searchSockets(SOCKETS, '')).toEqual(SOCKETS)
  })
})

describe('接口数据与 notes', () => {
  it('总数、socket 上限 / 截断 / 跳过与 returned 回落', () => {
    const data = response({
      sockets: {
        items: SOCKETS,
        returned: 4,
        limit: 2000,
        truncated: true,
        skipped_lines: 3,
      },
    })
    expect(totalInterfaces(data)).toBe(3)
    expect(totalRoutes(data)).toBe(4)
    expect(totalSockets(data.sockets)).toBe(4)
    expect(totalSockets({ items: SOCKETS })).toBe(4)
    expect(totalSockets(null)).toBe(0)
    expect(socketsTruncated(data.sockets)).toBe(true)
    expect(socketsTruncated({})).toBe(false)
    expect(socketsLimit(data.sockets)).toBe(2000)
    expect(socketsLimit({})).toBe(2000)
    expect(skippedSocketLines(data.sockets)).toBe(3)
    expect(skippedSocketLines({ skipped_lines: -1 })).toBe(0)
    expect(socketItems(null)).toEqual([])
  })

  it('顶层 notes 与 resolv.conf 的 nameserver / search / options / note', () => {
    const data = response({
      notes: {
        interfaces: '接口部分降级',
        routes: 'IPv6 路由不可读',
        dns: '/etc/resolv.conf 不可读',
        sockets: 'tcp6 监听表不可读',
      },
    })
    expect(blockNote(data, 'interfaces')).toBe('接口部分降级')
    expect(blockNote(data, 'routes')).toBe('IPv6 路由不可读')
    expect(blockNote(data, 'dns')).toBe('/etc/resolv.conf 不可读')
    expect(blockNote(data, 'sockets')).toBe('tcp6 监听表不可读')
    expect(blockNote({}, 'dns')).toBe('')
    expect(blockNote(null, 'dns')).toBe('')

    expect(dnsNameservers(data.dns)).toEqual(['1.1.1.1', '8.8.8.8'])
    expect(dnsSearch(data.dns)).toEqual(['example.com'])
    expect(dnsOptions(data.dns)).toEqual(['edns0'])
    expect(dnsNote({ note: ' 截断 ' })).toBe('截断')
    expect(dnsNameservers(null)).toEqual([])
    expect(dnsSearch(null)).toEqual([])
    expect(dnsOptions(null)).toEqual([])
    expect(dnsNote(null)).toBe('')
  })

  it('空块是 null / 空数组而不是伪造 0', () => {
    const empty = response({
      interfaces: [],
      routes: null,
      dns: null,
      sockets: null,
      notes: { routes: '不可用', dns: '不可用', sockets: '不可用' },
    })
    expect(totalInterfaces(empty)).toBe(0)
    expect(totalRoutes(empty)).toBe(0)
    expect(totalSockets(empty.sockets)).toBe(0)
    expect(blockNote(empty, 'routes')).toBe('不可用')
    expect(empty.dns).toBeNull()
  })

  it('内网/公网地址与暴露端口：只按本机监听分类', () => {
    expect(addressScope('127.0.0.1')).toBe('loopback')
    expect(addressScope('::1')).toBe('loopback')
    // IPv4-mapped IPv6：内核监听表里常见，回环不能误报成公网暴露。
    expect(addressScope('::ffff:127.0.0.1')).toBe('loopback')
    expect(addressScope('::ffff:192.168.1.5')).toBe('private')
    expect(addressScope('10.1.2.3')).toBe('private')
    expect(addressScope('172.20.0.1')).toBe('private')
    expect(addressScope('192.168.1.1')).toBe('private')
    expect(addressScope('fd00::1')).toBe('private')
    expect(addressScope('fe80::1%eth0')).toBe('link-local')
    expect(addressScope('203.0.113.9')).toBe('public')
    expect(socketExposure({ address: '0.0.0.0', port: 22 })).toBe('wildcard')
    expect(socketExposure({ address: '::', port: 22 })).toBe('wildcard')
    expect(socketExposure({ address: '127.0.0.1', port: 22 })).toBe('loopback')
    expect(socketExposure({ address: '192.168.1.2', port: 22 })).toBe('specific')
    expect(isExposedSocket({ address: '127.0.0.1' })).toBe(false)
    expect(isExposedSocket({ address: '0.0.0.0' })).toBe(true)
    expect(filterSockets(SOCKETS, 'exposed')).toHaveLength(3)

    const insight = networkInsights(response())
    expect(insight.privateAddresses.map((item) => item.address)).toContain('192.168.5.105/24')
    expect(insight.linkLocalAddresses.map((item) => item.address)).toContain('fe80::1%2/64')
    expect(insight.gateways.map((route) => route.gateway)).toEqual(['fe80::1', '192.168.5.1'])
    expect(insight.dnsServers).toEqual(['1.1.1.1', '8.8.8.8'])
    expect(insight.exposedSockets).toHaveLength(3)
    expect(insight.wildcardSockets).toHaveLength(3)
  })
})