/* 网络与监听端口只读页（M22-07）：接口卡片、路由表、DNS、监听端口、搜索 /
 * 过滤 / 排序、空态 / 错误 / 骨架 / 30 秒可见轮询 / 375 / XSS，以及
 * 「只有 GET /network、没有写按钮」边界。 */

import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import type { NetworkResponse } from '@/lib/network'

const env = vi.hoisted(() => ({ services: null as unknown }))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { NetworkPage } from './index'

type Method = 'GET' | 'POST' | 'PUT' | 'DELETE'
type Call = { method: Method; path: string; query?: Record<string, unknown>; body?: unknown }
type Handler = (call: Call) => unknown

const VIEW: NetworkResponse = {
  interfaces: [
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
        { family: 'ipv6', address: '2001:db8::5', prefix: 64, scope_id: null },
      ],
    },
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
      name: 'lo',
      up: true,
      loopback: true,
      mtu: 65536,
      mac: '00:00:00:00:00:00',
      operstate: 'unknown',
      addresses: [
        { family: 'ipv4', address: '127.0.0.1', prefix: 8, scope_id: null },
        { family: 'ipv6', address: '::1', prefix: 128, scope_id: null },
      ],
    },
  ],
  routes: [
    { family: 'ipv4', target: '192.168.5.0', prefix: 24, gateway: null, iface: 'eth0', metric: 0 },
    { family: 'ipv6', target: '::', prefix: 0, gateway: 'fe80::1', iface: 'eth0', metric: 1024 },
    { family: 'ipv4', target: '0.0.0.0', prefix: 0, gateway: '192.168.5.1', iface: 'eth0', metric: 100 },
  ],
  dns: {
    nameservers: ['1.1.1.1', '8.8.8.8'],
    search: ['example.com', 'corp.example.com'],
    options: ['edns0', 'trust-ad'],
  },
  sockets: {
    items: [
      { family: 'udp6', address: '::1', port: 53, state: 'UNCONN' },
      { family: 'tcp', address: '0.0.0.0', port: 22, state: 'LISTEN' },
      { family: 'tcp6', address: '::', port: 80, state: 'LISTEN' },
      { family: 'udp', address: '0.0.0.0', port: 53, state: 'UNCONN' },
    ],
    returned: 4,
    limit: 2000,
    truncated: false,
    skipped_lines: 0,
  },
  notes: {},
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function view(): NetworkResponse {
  return clone(VIEW)
}

function makeApi(handlers: Record<string, Handler>) {
  const calls: Call[] = []
  function invoke(call: Call) {
    const handler = handlers[call.method + ' ' + call.path]
    if (!handler) {
      return Promise.reject(
        new ApiError({ kind: 'http', status: 404, message: '没有处理 ' + call.method + ' ' + call.path }),
      )
    }
    try {
      return Promise.resolve(handler(call))
    } catch (error) {
      return Promise.reject(error)
    }
  }
  const record = (method: Method, path: string, query?: Record<string, unknown>, body?: unknown) => {
    const call: Call = { method, path, query, body }
    calls.push(call)
    return invoke(call)
  }
  const api = {
    get: (path: string, options: { query?: Record<string, unknown> } = {}) =>
      record('GET', path, options.query),
    post: (path: string, body?: unknown) => record('POST', path, undefined, body),
    put: (path: string, body?: unknown) => record('PUT', path, undefined, body),
    del: (path: string, body?: unknown) => record('DELETE', path, undefined, body),
  }
  return { api: api as unknown as Api, calls }
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ 'GET /network': () => view(), ...overrides })
  env.services = { status: 'authed', api: fake.api }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage() {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={['/network']}>
          <NetworkPage />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage, client }
}

function callsTo(calls: Call[], method: Method, path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

function interfaceSection() {
  return screen.getByRole('region', { name: '网络接口' })
}

/** 表格数据行：跳过表头行（<960 时表头隐藏，但仍在 DOM 里）。 */
function dataRows(list: HTMLElement) {
  return within(list)
    .getAllByRole('row')
    .filter((row) => within(row).queryAllByRole('columnheader').length === 0)
}

function rowTexts(list: HTMLElement) {
  return dataRows(list).map((row) => row.textContent ?? '')
}

async function flush() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
}

beforeEach(() => {
  env.services = null
})

afterEach(() => {
  vi.useRealTimers()
})

describe('网络总览', () => {
  it('渲染接口 / 地址 / 前缀 / scope / MTU / MAC / 状态、路由、DNS 与监听端口，只有 GET 且无参数', async () => {
    const fake = setup()
    fake.renderPage()

    expect(await screen.findByRole('heading', { name: '网络' })).toBeInTheDocument()
    expect(screen.getByText('只读：不提供修改地址、路由、DNS 或端口')).toBeInTheDocument()

    const ifaces = await screen.findByRole('region', { name: '网络接口' })
    expect(within(ifaces).getByText('eth0')).toBeInTheDocument()
    expect(within(ifaces).getByText('192.168.5.105/24')).toBeInTheDocument()
    expect(within(ifaces).getByText('fe80::1%2/64')).toBeInTheDocument()
    expect(within(ifaces).getByText('+1')).toBeInTheDocument()
    expect(
      within(ifaces).getByTitle('192.168.5.105/24、fe80::1%2/64、2001:db8::5/64'),
    ).toBeInTheDocument()
    expect(within(ifaces).getByText('1500')).toBeInTheDocument()
    expect(within(ifaces).getByText('aa:bb:cc:dd:ee:ff')).toBeInTheDocument()
    expect(within(ifaces).getAllByText('已启用')).toHaveLength(2)
    expect(within(ifaces).getByText('回环')).toBeInTheDocument()
    expect(within(ifaces).getByText('operstate up')).toBeInTheDocument()

    const eth1 = within(ifaces).getByText('eth1').closest('tr') as HTMLElement
    expect(eth1).not.toBeNull()
    expect(within(eth1).getByText('已停用')).toBeInTheDocument()
    expect(within(eth1).getAllByText('—')).toHaveLength(2)
    expect(within(eth1).getByText('没有读到地址')).toBeInTheDocument()

    const routes = await screen.findByRole('table', { name: '路由表列表' })
    const routeRows = rowTexts(routes)
    expect(routeRows[0]).toContain('目标 0.0.0.0/0')
    expect(routeRows[0]).toContain('网关 192.168.5.1')
    expect(routeRows[0]).toContain('metric 100')
    expect(routeRows[1]).toContain('目标 192.168.5.0/24')
    expect(routeRows[1]).toContain('网关 无网关')
    expect(routeRows[2]).toContain('目标 ::/0')
    expect(routeRows[2]).toContain('metric 1024')

    expect(screen.getByText('1.1.1.1')).toBeInTheDocument()
    expect(screen.getByText('8.8.8.8')).toBeInTheDocument()
    expect(screen.getByText('example.com, corp.example.com')).toBeInTheDocument()
    expect(screen.getByText('edns0, trust-ad')).toBeInTheDocument()

    const sockets = await screen.findByRole('table', { name: '监听端口列表' })
    expect(within(sockets).getByText('0.0.0.0:22')).toBeInTheDocument()
    expect(within(sockets).getByText('[::]:80')).toBeInTheDocument()
    expect(within(sockets).getByText('[::1]:53')).toBeInTheDocument()
    expect(within(sockets).getAllByText('LISTEN · 监听')).toHaveLength(2)
    expect(within(sockets).getAllByText('UNCONN · 未连接')).toHaveLength(2)
    expect(sockets.textContent).not.toMatch(/pid|进程名|environ|进程归属/i)

    expect(screen.getByText(/共 3 个/)).toBeInTheDocument()
    expect(screen.getByText(/共 3 条/)).toBeInTheDocument()
    expect(screen.getByText(/共 4 个/)).toBeInTheDocument()
    expect(screen.getAllByText(/每 30 秒自动刷新/).length).toBeGreaterThan(0)
    expect(screen.getByText(/不含远端地址、进程与环境/)).toBeInTheDocument()

    const call = callsTo(fake.calls, 'GET', '/network')[0]
    expect(call.query).toBeUndefined()
    expect(fake.calls.every((item) => item.method === 'GET')).toBe(true)
    expect(fake.calls.every((item) => item.path === '/network')).toBe(true)
    expect(fake.calls.some((item) => item.path.startsWith('/network/'))).toBe(false)
  })

  it('搜索与过滤只改前端：接口 / 路由 / 端口各取交集，不新增请求', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await screen.findByRole('table', { name: '路由表列表' })

    await user.selectOptions(screen.getByLabelText('过滤接口'), 'loopback')
    const ifaces = interfaceSection()
    await waitFor(() => expect(within(ifaces).queryByText('eth0')).toBeNull())
    expect(within(ifaces).getByText('lo')).toBeInTheDocument()
    expect(within(ifaces).getByText('127.0.0.1/8')).toBeInTheDocument()
    expect(within(ifaces).getByText('::1/128')).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤路由'), 'ipv6')
    const routes = screen.getByRole('table', { name: '路由表列表' })
    await waitFor(() => expect(dataRows(routes)).toHaveLength(1))
    expect(within(routes).getByText('目标 ::/0')).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤监听端口'), 'tcp6')
    const sockets = screen.getByRole('table', { name: '监听端口列表' })
    await waitFor(() => expect(dataRows(sockets)).toHaveLength(1))
    expect(within(sockets).getByText('[::]:80')).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤接口'), 'all')
    await user.selectOptions(screen.getByLabelText('过滤路由'), 'all')
    await user.selectOptions(screen.getByLabelText('过滤监听端口'), 'all')
    await user.type(screen.getByLabelText('搜索网络'), '192.168.5')
    await waitFor(() => expect(screen.getByText('没有匹配的监听端口')).toBeInTheDocument())
    expect(within(interfaceSection()).getByText('eth0')).toBeInTheDocument()
    expect(within(interfaceSection()).queryByText('lo')).toBeNull()
    expect(screen.getByText(/当前显示 1 个/)).toBeInTheDocument()

    expect(callsTo(fake.calls, 'GET', '/network')).toHaveLength(1)
  })

  it('端口排序在前端完成：端口 / 协议 / 地址', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const sockets = await screen.findByRole('table', { name: '监听端口列表' })

    expect(rowTexts(sockets)[0]).toContain('0.0.0.0:22')
    await user.selectOptions(screen.getByLabelText('监听端口排序'), 'family')
    await waitFor(() => expect(rowTexts(sockets)[0]).toContain('0.0.0.0:22'))
    expect(rowTexts(sockets)[1]).toContain('[::]:80')
    expect(rowTexts(sockets)[2]).toContain('0.0.0.0:53')
    expect(rowTexts(sockets)[3]).toContain('[::1]:53')

    await user.selectOptions(screen.getByLabelText('监听端口排序'), 'address')
    await waitFor(() => expect(rowTexts(sockets)[0]).toContain('0.0.0.0:22'))
    expect(callsTo(fake.calls, 'GET', '/network')).toHaveLength(1)
  })

  it('路由 179 条分页：第 2 页看到第 51 条；过滤变化回第 1 页', async () => {
    const data = view()
    data.routes = Array.from({ length: 179 }, (_, index) => ({
      family: 'ipv4',
      target: '10.0.' + String(index + 1).padStart(3, '0') + '.0',
      prefix: 24,
      gateway: null,
      iface: 'eth0',
      metric: index,
    }))
    const fake = setup({ 'GET /network': () => data })
    fake.renderPage()

    const region = await screen.findByRole('region', { name: '路由表' })
    const routes = await within(region).findByRole('table', { name: '路由表列表' })
    expect(within(region).getByText('第 1 / 4 页 · 共 179 条')).toBeInTheDocument()
    expect(within(routes).queryByText('目标 10.0.051.0/24')).toBeNull()

    const user = userEvent.setup()
    await user.click(within(region).getByRole('button', { name: '下一页' }))
    expect(await within(routes).findByText('目标 10.0.051.0/24')).toBeInTheDocument()
    expect(within(region).getByText('第 2 / 4 页 · 共 179 条')).toBeInTheDocument()

    const pager = within(region).getByText('第 2 / 4 页 · 共 179 条').closest('[data-slot="list-pager"]') as HTMLElement
    expect(pager.className).toContain('flex-wrap')
    expect(within(region).getByRole('button', { name: '下一页' }).className).toContain('max-[959px]:size-10')

    await user.selectOptions(screen.getByLabelText('过滤路由'), 'ipv4')
    expect(await within(region).findByText('第 1 / 4 页 · 共 179 条')).toBeInTheDocument()
    expect(within(routes).getByText('目标 10.0.001.0/24')).toBeInTheDocument()
  })

  it('监听端口 100 条分页：第 2 页看到第 51 条；过滤变化回第 1 页；刷新说明合并进页脚', async () => {
    const data = view()
    data.sockets = {
      items: Array.from({ length: 100 }, (_, index) => ({
        family: 'tcp',
        address: '0.0.0.0',
        port: 1001 + index,
        state: 'LISTEN',
      })),
      returned: 100,
      limit: 2000,
      truncated: false,
      skipped_lines: 0,
    }
    const fake = setup({ 'GET /network': () => data })
    fake.renderPage()

    const region = await screen.findByRole('region', { name: '监听端口' })
    const sockets = await within(region).findByRole('table', { name: '监听端口列表' })
    expect(within(region).getByText('第 1 / 2 页 · 共 100 条')).toBeInTheDocument()
    expect(within(sockets).queryByText('0.0.0.0:1051')).toBeNull()

    const user = userEvent.setup()
    await user.click(within(region).getByRole('button', { name: '下一页' }))
    expect(await within(sockets).findByText('0.0.0.0:1051')).toBeInTheDocument()
    expect(within(region).getByText('第 2 / 2 页 · 共 100 条')).toBeInTheDocument()

    const pager = within(region).getByText('第 2 / 2 页 · 共 100 条').closest('[data-slot="list-pager"]') as HTMLElement
    expect(within(pager).getByText(/每 30 秒自动刷新/)).toBeInTheDocument()
    expect(within(pager).getByText(/不含远端地址、进程与环境/)).toBeInTheDocument()
    expect(within(region).queryAllByText(/每 30 秒自动刷新/)).toHaveLength(1)

    await user.selectOptions(screen.getByLabelText('过滤监听端口'), 'tcp')
    expect(await within(region).findByText('第 1 / 2 页 · 共 100 条')).toBeInTheDocument()
    expect(within(sockets).getByText('0.0.0.0:1001')).toBeInTheDocument()
  })
})

describe('空态、降级与错误', () => {
  it('空列表显示四个空态，不伪造端口或接口', async () => {
    const fake = setup({
      'GET /network': () => ({
        interfaces: [],
        routes: [],
        dns: { nameservers: [], search: [], options: [] },
        sockets: { items: [], returned: 0, limit: 2000, truncated: false, skipped_lines: 0 },
        notes: {},
      }),
    })
    fake.renderPage()

    expect(await screen.findByText('没有读到网络接口')).toBeInTheDocument()
    expect(screen.getByText('没有读到路由')).toBeInTheDocument()
    expect(screen.getByText('没有读到 DNS 配置')).toBeInTheDocument()
    expect(screen.getByText('没有读到监听端口')).toBeInTheDocument()
    expect(screen.queryByText('网络信息加载失败')).toBeNull()
    expect(screen.queryByRole('table', { name: '监听端口列表' })).toBeNull()
  })

  it('DNS 为空但有 dns.note 时把 note 作为空态说明显示', async () => {
    const note = '已忽略 3 个无效的 DNS 配置值'
    const fake = setup({
      'GET /network': () => ({
        interfaces: [],
        routes: [],
        dns: { nameservers: [], search: [], options: [], note },
        sockets: { items: [], returned: 0, limit: 2000, truncated: false, skipped_lines: 0 },
        notes: {},
      }),
    })
    fake.renderPage()

    expect(await screen.findByText('没有读到 DNS 配置')).toBeInTheDocument()
    expect(screen.getByText(note)).toBeInTheDocument()
  })

  it('块为 null 时逐块显示原因，整页仍可用', async () => {
    const fake = setup({
      'GET /network': () => ({
        interfaces: null,
        routes: null,
        dns: null,
        sockets: null,
        notes: {
          interfaces: 'getifaddrs 枚举失败',
          routes: 'IPv6 路由不可读',
          dns: '/etc/resolv.conf 越界或不可读',
          sockets: 'tcp6 监听表不可读',
        },
      }),
    })
    fake.renderPage()

    expect(await screen.findByText('无法读取网络接口')).toBeInTheDocument()
    expect(screen.getByText('getifaddrs 枚举失败')).toBeInTheDocument()
    expect(screen.getByText('无法读取路由表')).toBeInTheDocument()
    expect(screen.getByText('IPv6 路由不可读')).toBeInTheDocument()
    expect(screen.getByText('无法读取 DNS 配置')).toBeInTheDocument()
    expect(screen.getByText('/etc/resolv.conf 越界或不可读')).toBeInTheDocument()
    expect(screen.getByText('无法读取监听端口')).toBeInTheDocument()
    expect(screen.getByText('tcp6 监听表不可读')).toBeInTheDocument()
    expect(screen.queryByText('网络信息加载失败')).toBeNull()
  })

  it('首次加载失败显示错误卡片，重试成功后恢复', async () => {
    let attempts = 0
    const fake = setup({
      'GET /network': () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError({
            kind: 'http',
            status: 502,
            message: '读取网络信息失败',
            hint: '详情已记入面板日志',
          })
        }
        return view()
      },
    })
    fake.renderPage()

    expect(await screen.findByText('网络信息加载失败')).toBeInTheDocument()
    expect(screen.getByText(/读取网络信息失败/)).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('eth0')).toBeInTheDocument()
    expect(attempts).toBe(2)
  })

  it('刷新失败保留旧数据并给出警告', async () => {
    let fail = false
    const fake = setup({
      'GET /network': () => {
        if (fail) {
          throw new ApiError({ kind: 'http', status: 502, message: '读取网络信息失败' })
        }
        return view()
      },
    })
    fake.renderPage()
    await screen.findByRole('table', { name: '路由表列表' })

    fail = true
    await userEvent.setup().click(screen.getByRole('button', { name: '刷新网络信息' }))
    expect(await screen.findByText(/刷新失败，显示的是上次读取的结果/)).toBeInTheDocument()
    expect(screen.getByText('eth0')).toBeInTheDocument()
  })

  it('可见时每 30 秒重新取一次', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage()
    await flush()
    expect(callsTo(fake.calls, 'GET', '/network')).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_999)
    })
    expect(callsTo(fake.calls, 'GET', '/network')).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(callsTo(fake.calls, 'GET', '/network').length).toBeGreaterThanOrEqual(2)
  })
})

describe('只读边界与 375 版式', () => {
  it('没有任何写按钮，刷新也只发 GET /network', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await screen.findByRole('table', { name: '监听端口列表' })

    const forbidden = /修改|编辑|保存|删除|禁用|断开|重启|关闭|flush|reset/i
    for (const button of screen.getAllByRole('button')) {
      expect(button.textContent ?? '').not.toMatch(forbidden)
      expect(button.getAttribute('aria-label') ?? '').not.toMatch(forbidden)
    }

    await user.click(screen.getByRole('button', { name: '刷新网络信息' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/network').length).toBeGreaterThanOrEqual(2))
    expect(fake.calls.every((call) => call.method === 'GET')).toBe(true)
    expect(fake.calls.every((call) => call.path === '/network')).toBe(true)
    expect(fake.calls.some((call) => call.path.includes('/network/'))).toBe(false)
  })

  it('接口名 / MAC / 地址 / 路由 / DNS / 端口里的 HTML 按文本渲染', async () => {
    const payload = '<img src=x onerror=alert(1)>'
    const data = view()
    const iface = data.interfaces?.[0]
    const route = data.routes?.[0]
    const dns = data.dns
    const socket = data.sockets?.items?.[0]
    if (!iface || !route || !dns || !socket) throw new Error('测试夹具缺少块')
    iface.name = payload
    iface.mac = payload
    iface.addresses = [{ family: 'ipv4', address: payload, prefix: null, scope_id: null }]
    route.target = payload
    route.prefix = null
    route.gateway = payload
    route.iface = payload
    dns.nameservers = [payload]
    socket.address = payload

    const fake = setup({ 'GET /network': () => data })
    fake.renderPage()

    await screen.findByRole('table', { name: '路由表列表' })
    expect(document.body.textContent).toContain(payload)
    expect(document.querySelector('img')).toBeNull()
    expect(document.querySelector('script')).toBeNull()
    expect(screen.getAllByText('目标 ' + payload).length).toBeGreaterThan(0)
    expect(screen.getByText('接口 ' + payload)).toBeInTheDocument()
  })

  it('375：接口行收成卡片，地址/网关可截断，头部与工具行可换行且无横向滚动', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByRole('table', { name: '路由表列表' })

    const ifaceTable = screen.getByRole('table', { name: '网络接口列表' })
    const row = screen.getByText('eth0').closest('tr') as HTMLElement
    expect(row.className).toContain('min-w-0')
    expect(row.className).toContain('max-[959px]:block')
    expect(row.className).toContain('max-[959px]:rounded-lg')

    const address = screen.getByText('192.168.5.105/24')
    expect(address.className).toContain('min-w-0')
    expect(address.className).toContain('truncate')

    const mac = screen.getByText('aa:bb:cc:dd:ee:ff')
    expect(mac.className).toContain('truncate')

    // 多余地址不渲染，靠 +1 与 title 保留完整信息。
    const extra = within(row).getByText('+1')
    expect(extra).toBeInTheDocument()
    expect(within(row).queryByText('2001:db8::5/64')).toBeNull()
    expect(
      within(row).getByTitle('192.168.5.105/24、fe80::1%2/64、2001:db8::5/64'),
    ).toBeInTheDocument()

    const routes = screen.getByRole('table', { name: '路由表列表' })
    const routeRow = dataRows(routes)[0]
    expect(routeRow.className).toContain('min-w-0')
    expect(routeRow.className).toContain('max-[959px]:block')
    expect(routeRow.className).toContain('max-[959px]:rounded-lg')
    const target = within(routeRow).getByText('目标 0.0.0.0/0')
    expect(target.className).toContain('break-all')
    const gateway = within(routeRow).getByText('网关 192.168.5.1')
    expect(gateway.className).toContain('break-all')

    const header = screen.getByRole('heading', { name: '网络' }).closest('header')
    expect(header?.className).toContain('flex-col')
    expect(header?.querySelector('.flex-wrap')).not.toBeNull()

    const toolbar = screen.getByLabelText('搜索网络').closest('[data-slot="list-toolbar-row"]') as HTMLElement
    expect(toolbar).not.toBeNull()
    expect(toolbar.className).toContain('flex-wrap')

    expect(ifaceTable.className).not.toContain('min-w-[')

    const socketRow = dataRows(screen.getByRole('table', { name: '监听端口列表' }))[0]
    expect(socketRow.className).toContain('min-w-0')
    expect(socketRow.className).toContain('max-[959px]:block')
  })
})