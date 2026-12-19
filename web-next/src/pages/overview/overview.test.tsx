/* F-10 总览首页：四块数据、三态、快捷入口编辑与后端错误。
 * 接口与查询全部用假实现，不连真实面板。 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import type { OverviewResponse, OverviewService, SystemInfo } from '@/lib/overview'

vi.mock('@/lib/queries', () => ({
  useOverview: vi.fn(),
  useSystemInfo: vi.fn(),
  useAudit: vi.fn(),
  useMetrics: vi.fn(),
  putOverviewShortcuts: vi.fn(),
}))
vi.mock('@/lib/services', () => ({
  useServices: () => ({ api: { put: vi.fn() } }),
}))
vi.mock('@/lib/system-updates', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/system-updates')>()
  return { ...actual, useSystemUpdates: vi.fn() }
})

import { putOverviewShortcuts, useAudit, useMetrics, useOverview, useSystemInfo } from '@/lib/queries'
import { useSystemUpdates, type SystemUpdates } from '@/lib/system-updates'
import { OverviewPage } from './index'

const SHORTCUTS = [
  { path: '/containers', label: '容器' },
  { path: '/sites', label: '网站' },
  { path: '/metrics', label: '监控' },
  { path: '/bot', label: 'Bot' },
]

const OVERVIEW: OverviewResponse = {
  host: {
    hostname: 'frf',
    os: 'Debian GNU/Linux 13',
    kernel: 'Linux 6.12.0',
    arch: 'x86_64',
    ips: ['192.168.5.105', '10.0.0.8'],
    uptime_secs: 1234,
    zaobot_uptime_secs: 567,
    sampled_at: 1_700_000_000,
  },
  load: { one: 0.12, five: 0.1, fifteen: 0.08 },
  cpu: { usage_percent: 3.4, cores: 20 },
  memory: { used: 123, total: 2048, swap_used: 0, swap_total: 0 },
  disk: {
    mounts: [
      { mount: '/', fs: 'ext4', used: 4.7, total: 40 },
      { mount: '/data', fs: 'xfs', used: 1.2, total: 10 },
    ],
  },
  network: {
    rx_bytes: 1234567,
    tx_bytes: 2048,
    since: 1732000000,
    ifaces: ['eth0'],
    note: '后端原文不使用',
  },
  counts: {
    sites: 2,
    sites_enabled: 1,
    containers: 3,
    containers_running: 2,
    containers_note: null,
    db_engines: 1,
    db_engines_note: '已识别的数据库服务（面板尚未管理数据库实例）',
  },
  services: [
    { kind: 'nginx', label: 'Nginx', present: true, running: true, version: '1.24.0' },
    { kind: 'php', label: 'PHP', present: true, running: null, version: '8.3.6' },
    { kind: 'mysql', label: 'MySQL', present: true, running: false, version: null },
  ],
  shortcuts: SHORTCUTS,
  notes: {},
}

/** 真实轻量读数的字节口径；默认与 OVERVIEW 的主机块数值一致。 */
const LIVE_INFO: SystemInfo = {
  hostname: 'frf',
  cpu_count: 20,
  cpu_usage: 3.4,
  mem_total: 2048 * 1024 * 1024,
  mem_used: 123 * 1024 * 1024,
  swap_total: 0,
  swap_used: 0,
  load_avg: [0.12, 0.1, 0.08],
  disks: [
    { mount: '/', fs: 'ext4', total: 40 * 1024 ** 3, available: (40 - 4.7) * 1024 ** 3 },
    { mount: '/data', fs: 'xfs', total: 10 * 1024 ** 3, available: (10 - 1.2) * 1024 ** 3 },
  ],
  sampled_at: 1_700_000_000,
}

const AUDIT = {
  items: [
    { ts: 1732000000, username: 'admin', ip: '10.0.0.5', action: 'login', detail: '登录成功' },
  ],
}

const METRICS = { range: '1h', step_secs: 30, since: 0, now: 0, count: 0, points: [] }

const UPDATES: SystemUpdates = {
  available: true,
  checked_at: 1765000000,
  container: false,
  reboot: { required: false, packages: [], note: '未检测到重启标记' },
  lists: { updated_at: 1764900000, age_secs: 3600, stale: false, empty: false },
  packages: {
    upgradable: 0,
    security: 0,
    security_known: true,
    new_installs: 0,
    removals: 0,
    kept_back: [],
    phased: [],
    items: [],
    items_truncated: false,
  },
}

function query(data: unknown, overrides: Record<string, unknown> = {}) {
  return {
    data,
    isPending: false,
    isError: false,
    error: null,
    refetch: vi.fn(async () => undefined),
    ...overrides,
  } as never
}

/** 系统更新查询独立于 /overview：多一个 refresh()。 */
function updatesQuery(
  data: SystemUpdates | undefined = UPDATES,
  overrides: Record<string, unknown> = {},
) {
  return {
    data,
    isPending: false,
    isError: false,
    error: null,
    refetch: vi.fn(async () => undefined),
    refresh: vi.fn(),
    ...overrides,
  } as never
}

function renderPage() {
  return render(
    <MemoryRouter>
      <OverviewPage />
    </MemoryRouter>,
  )
}

function mockAll(
  overview = query(OVERVIEW),
  audit = query(AUDIT),
  metrics = query(METRICS),
  updates = updatesQuery(),
  live = query(LIVE_INFO),
) {
  vi.mocked(useOverview).mockReturnValue(overview)
  vi.mocked(useAudit).mockReturnValue(audit)
  vi.mocked(useMetrics).mockReturnValue(metrics)
  vi.mocked(useSystemUpdates).mockReturnValue(updates)
  vi.mocked(useSystemInfo).mockReturnValue(live)
}

beforeEach(() => {
  vi.mocked(useOverview).mockReset()
  vi.mocked(useSystemInfo).mockReset()
  vi.mocked(useAudit).mockReset()
  vi.mocked(useMetrics).mockReset()
  vi.mocked(useSystemUpdates).mockReset()
  vi.mocked(putOverviewShortcuts).mockReset()
  mockAll()
})

describe('总览首页：读数 / 计数 / 服务器信息 / 快捷入口', () => {
  it('首载：每块各自骨架，标题已在', () => {
    mockAll(
      query(undefined, { isPending: true, isError: false }),
      query(AUDIT),
      query(METRICS),
      updatesQuery(undefined, { isPending: true }),
      query(undefined, { isPending: true }),
    )
    const { container } = renderPage()
    expect(screen.getByRole('heading', { name: '总览' })).toBeInTheDocument()
    expect(container.querySelectorAll('[data-slot="skeleton"]').length).toBeGreaterThan(6)
  })

  it('页头统一：标题、说明与唯一刷新按钮', () => {
    renderPage()
    const heading = screen.getByRole('heading', { name: '总览' })
    const header = heading.closest('header')
    expect(header).not.toBeNull()
    expect(within(header as HTMLElement).getByText('主机读数、资源计数、服务器信息与快捷入口')).toBeInTheDocument()
    expect(within(header as HTMLElement).getAllByRole('button', { name: '刷新' })).toHaveLength(1)
  })

  it('卡片按信息优先级排列，系统更新在服务器信息之后，指标与最近操作占满整行', () => {
    renderPage()
    const titles = ['资源计数', '服务状态', '服务器信息', '系统更新', '快捷入口', '指标', '最近操作']
    const found = screen.getAllByText(
      /^(资源计数|服务状态|服务器信息|系统更新|快捷入口|指标|最近操作)$/,
    )
    expect(found.map((node) => node.textContent)).toEqual(titles)
    expect(screen.getByText('指标').closest('[data-slot="card"]')?.className).toContain(
      'min-[1024px]:col-span-2',
    )
    expect(screen.getByText('最近操作').closest('[data-slot="card"]')?.className).toContain(
      'min-[1024px]:col-span-2',
    )
  })

  it('需要处理：渲染后端聚合项、链接与高危排序', () => {
    const overview = {
      ...OVERVIEW,
      attention: [
        { id: 'cert:expired', severity: 'danger', title: '1 张证书已过期', detail: 'old.test', href: '/sites?view=certs' },
        { id: 'service:nginx', severity: 'warn', title: 'Nginx 未运行', detail: '服务已安装', href: '/services' },
      ],
    }
    mockAll(query(overview), query(AUDIT), query(METRICS))
    renderPage()
    expect(screen.getByTestId('overview-attention')).toBeInTheDocument()
    expect(screen.getByText('2 项')).toBeInTheDocument()
    expect(screen.getByText('1 张证书已过期').closest('a')).toHaveAttribute('href', '/sites?view=certs')
    expect(screen.getByText('Nginx 未运行').closest('a')).toHaveAttribute('href', '/services')
    expect(screen.getAllByText('高危')).toHaveLength(1)
    expect(screen.getByText('注意')).toBeInTheDocument()
  })

  it('需要处理为空显示正向空态；旧接口缺字段不渲染卡片', () => {
    mockAll(query({ ...OVERVIEW, attention: [] }), query(AUDIT), query(METRICS))
    renderPage()
    expect(screen.getByText('没有需要处理的事项。纳管组件、systemd 失败单元、证书、备份、模型与磁盘检查正常。')).toBeInTheDocument()
    cleanup()
    mockAll(query(OVERVIEW), query(AUDIT), query(METRICS))
    renderPage()
    expect(screen.queryByTestId('overview-attention')).toBeNull()
  })

  it('读数、计数、服务器信息与网络累计齐全；实时读数按 5 秒来源展示', () => {
    renderPage()
    expect(vi.mocked(useSystemInfo)).toHaveBeenCalledWith(5000)
    expect(screen.getByText(/5 秒轮询 · 采样于/)).toBeInTheDocument()
    expect(screen.getByText('负载为 1 / 5 / 15 分钟平均值')).toBeInTheDocument()
    expect(screen.getByText('0.12')).toBeInTheDocument()
    expect(screen.getByText('0.10')).toBeInTheDocument()
    expect(screen.getByText('3.4')).toBeInTheDocument()
    expect(screen.getByText('20 核')).toBeInTheDocument()
    expect(screen.getByText('123 MB')).toBeInTheDocument()
    expect(screen.getByText('4.7 GB')).toBeInTheDocument()
    expect(screen.getByText('/data')).toBeInTheDocument()

    expect(screen.getByText('2 个')).toBeInTheDocument()
    expect(screen.getByText('1 个已启用')).toBeInTheDocument()
    expect(screen.getByText('3 个')).toBeInTheDocument()
    expect(screen.getByText('2 个运行中')).toBeInTheDocument()
    expect(screen.getByText('已识别 1 个')).toBeInTheDocument()

    expect(screen.getByText('frf')).toBeInTheDocument()
    expect(screen.getByText('Debian GNU/Linux 13')).toBeInTheDocument()
    expect(screen.getByText('Linux 6.12.0 · x86_64')).toBeInTheDocument()
    expect(screen.getByText('192.168.5.105')).toBeInTheDocument()
    expect(screen.getByText('10.0.0.8')).toBeInTheDocument()

    expect(screen.getByText('自面板启动后首次读取以来')).toBeInTheDocument()
    expect(screen.getByText('1.2 MB')).toBeInTheDocument()
    expect(screen.getByText('1,234,567 B')).toBeInTheDocument()
    expect(screen.getByText('2.0 KB')).toBeInTheDocument()
    expect(screen.getByText('2,048 B')).toBeInTheDocument()
  })

  it('数据库说明按后端原文显示', () => {
    renderPage()
    expect(screen.getByText('已识别的数据库服务（面板尚未管理数据库实例）')).toBeInTheDocument()
  })

  it('网络字节缺失显示「—」而不是 0 B，since 非法不产生 NaN 日期', () => {
    mockAll(
      query({
        ...OVERVIEW,
        network: { ifaces: [], since: Number.NaN },
      }),
    )
    renderPage()
    const dl = screen.getByText('下行').closest('dl') as HTMLElement
    expect(dl).not.toBeNull()
    // 下行、上行两项都没有原始字节 → 各显示「—」，精确值行直接不渲染。
    expect(within(dl).getAllByText('—')).toHaveLength(2)
    expect(within(dl).queryByText(/0 B/)).toBeNull()
    // 非法 since 也只显示「—」，不产出 NaN-NaN-NaN。
    expect(document.body.textContent?.includes('NaN')).toBe(false)
    expect(screen.getByText(/首次读取 —/)).toBeInTheDocument()
  })

  it('网络字节只缺一侧时，另一侧仍显示真实值', () => {
    mockAll(
      query({
        ...OVERVIEW,
        network: { rx_bytes: 1234567, since: 1732000000, ifaces: ['eth0'] },
      }),
    )
    renderPage()
    const card = screen.getByText('网络累计').closest('[data-slot="card"]') as HTMLElement
    expect(within(card).getByText('1.2 MB')).toBeInTheDocument()
    expect(within(card).getByText('1,234,567 B')).toBeInTheDocument()
    expect(within(card).queryByText(/0 B/)).toBeNull()
    const dl = screen.getByText('下行').closest('dl') as HTMLElement
    // 只有上行缺失：下行照常显示数值，上行显示「—」。
    expect(within(dl).getAllByText('—')).toHaveLength(1)
  })

  it('网络口径不写「面板启动以来」', () => {
    renderPage()
    expect(document.body.textContent).toContain('自面板启动后首次读取以来')
    expect(document.body.textContent?.includes('面板启动以来')).toBe(false)
  })

  it('默认四个快捷入口都可点，指标空态只有一句话', async () => {
    renderPage()
    for (const item of SHORTCUTS) {
      const matches = screen.getAllByRole('link', { name: new RegExp(item.label) })
      expect(matches.some((link) => link.getAttribute('href') === item.path)).toBe(true)
    }
    /* F-07c：指标图表按需加载，空态文案在图表 chunk 到达后出现。 */
    expect(await screen.findAllByText('还没有指标数据')).toHaveLength(1)
  })

  it('最近操作保留 F-01 的表格内容', () => {
    renderPage()
    expect(screen.getByText('登录成功')).toBeInTheDocument()
    expect(screen.getByText('登录')).toBeInTheDocument()
    expect(screen.getByText('admin')).toBeInTheDocument()
  })
})

describe('总览首页：块级降级与三态', () => {
  const DEGRADED_NOTE = '主机指标不可用（sysinfo 初始化失败）'

  it('主机五块为 null 时各自显示 notes 原因与重试，其它块照常', () => {
    const refetch = vi.fn(async () => undefined)
    const notes = { host: DEGRADED_NOTE, load: DEGRADED_NOTE, cpu: DEGRADED_NOTE, memory: DEGRADED_NOTE, disk: DEGRADED_NOTE }
    mockAll(
      query({
        ...OVERVIEW,
        host: null,
        load: null,
        cpu: null,
        memory: null,
        disk: null,
        notes,
      }, { refetch }),
      query(AUDIT),
      query(METRICS),
      updatesQuery(),
      query(undefined, { isPending: true }),
    )

    renderPage()
    expect(screen.getAllByText(DEGRADED_NOTE)).toHaveLength(5)
    expect(screen.getByText('轻量读数不可用，显示总览快照')).toBeInTheDocument()
    expect(screen.getByText('已识别 1 个')).toBeInTheDocument()
    expect(screen.getByText('自面板启动后首次读取以来')).toBeInTheDocument()

    fireEvent.click(screen.getAllByRole('button', { name: '重试' })[0])
    expect(refetch).toHaveBeenCalled()
  })

  it('轻量读数优先于总览快照，采样时间来自轻量接口', () => {
    mockAll(
      query(OVERVIEW),
      query(AUDIT),
      query(METRICS),
      updatesQuery(),
      query({ ...LIVE_INFO, cpu_usage: 42.5, mem_used: 768 * 1024 ** 2, sampled_at: 1_700_000_100 }),
    )
    renderPage()
    expect(screen.getByText('42.5')).toBeInTheDocument()
    expect(screen.queryByText('3.4')).not.toBeInTheDocument()
    expect(screen.getByText('768 MB')).toBeInTheDocument()
    expect(screen.getByText(/5 秒轮询 · 采样于/)).toBeInTheDocument()
  })

  it('轻量接口不可用时回退总览读数；只有轻量接口时也保留主机读数', () => {
    const liveFailed = query(undefined, {
      isPending: true,
      isError: false,
    })
    mockAll(query(OVERVIEW), query(AUDIT), query(METRICS), updatesQuery(), liveFailed)
    const first = renderPage()
    expect(screen.getByText(/轻量读数不可用，显示总览快照/)).toBeInTheDocument()
    expect(screen.getByText('3.4')).toBeInTheDocument()

    cleanup()
    const overviewPending = query(undefined, { isPending: true, isError: false })
    mockAll(overviewPending, query(AUDIT), query(METRICS), updatesQuery(), query(LIVE_INFO))
    renderPage()
    expect(screen.getByText(/5 秒轮询 · 采样于/)).toBeInTheDocument()
    expect(screen.getByText('3.4')).toBeInTheDocument()
    first.unmount()
  })

  it('轻量降级快照不会显示成实时 0；总览可用时回退，否则明确不可用', () => {
    const degraded: SystemInfo = {
      cpu_count: 0,
      cpu_usage: 0,
      mem_total: 0,
      mem_used: 0,
      load_avg: [0, 0, 0],
      disks: [],
      sampled_at: 0,
    }
    mockAll(query(OVERVIEW), query(AUDIT), query(METRICS), updatesQuery(), query(degraded))
    const first = renderPage()
    expect(screen.getByText('3.4')).toBeInTheDocument()
    expect(screen.getByText(/轻量读数不可用，显示总览快照/)).toBeInTheDocument()

    cleanup()
    mockAll(
      query(undefined, { isPending: true, isError: false }),
      query(AUDIT),
      query(METRICS),
      updatesQuery(),
      query(degraded),
    )
    renderPage()
    expect(screen.getAllByText('主机指标暂不可用')).toHaveLength(4)
    first.unmount()
  })

  it('容器不可用与数据库待探测各自带原因', () => {
    mockAll(
      query({
        ...OVERVIEW,
        counts: {
          ...OVERVIEW.counts,
          containers: null,
          containers_running: null,
          containers_note: 'Docker daemon 无法连接',
          db_engines: null,
          db_engines_note: '环境探测尚未完成，暂时无法统计数据库服务',
        },
      }),
    )
    renderPage()
    expect(screen.getByText('暂不可用')).toBeInTheDocument()
    expect(screen.getByText('Docker daemon 无法连接')).toBeInTheDocument()
    expect(screen.getByText('待探测')).toBeInTheDocument()
    expect(screen.getByText('环境探测尚未完成，暂时无法统计数据库服务')).toBeInTheDocument()
    expect(screen.getByText('2 个')).toBeInTheDocument()
  })

  it('网络累计为 null 时只降级网络块', () => {
    mockAll(
      query({
        ...OVERVIEW,
        network: null,
        notes: { ...OVERVIEW.notes, network: '读取 /proc/net/dev 失败：权限不足' },
      }),
    )
    renderPage()
    expect(screen.getByText('网络累计暂不可用')).toBeInTheDocument()
    expect(screen.getByText('读取 /proc/net/dev 失败：权限不足')).toBeInTheDocument()
    expect(screen.getByText('frf')).toBeInTheDocument()
  })

  it('整页首载失败：每块就地错误与重试，审计不受影响', () => {
    const refetch = vi.fn(async () => undefined)
    const liveRefetch = vi.fn(async () => undefined)
    mockAll(
      query(undefined, {
        isError: true,
        error: new ApiError({ kind: 'http', status: 500, message: '总览数据读取失败' }),
        refetch,
      }),
      query(AUDIT),
      query(METRICS),
      updatesQuery(),
      query(undefined, {
        isError: true,
        error: new ApiError({ kind: 'http', status: 500, message: '主机读数读取失败' }),
        refetch: liveRefetch,
      }),
    )
    renderPage()
    expect(screen.getAllByText('加载失败').length).toBeGreaterThanOrEqual(5)
    expect(screen.getAllByText(/总览数据读取失败/).length).toBeGreaterThan(0)
    expect(screen.getAllByText(/主机读数读取失败/).length).toBeGreaterThan(0)
    expect(screen.getByText('最近操作')).toBeInTheDocument()
    expect(vi.mocked(useAudit)).toHaveBeenCalledWith(30)
    fireEvent.click(screen.getAllByRole('button', { name: '重试' })[0])
    expect(liveRefetch).toHaveBeenCalled()
  })

  it('实时读数独立刷新失败时保留旧值并就地重试', () => {
    const refetch = vi.fn(async () => undefined)
    mockAll(
      query(OVERVIEW),
      query(AUDIT),
      query(METRICS),
      updatesQuery(),
      query(LIVE_INFO, {
        isError: true,
        error: new ApiError({ kind: 'network', message: '主机读数连接中断' }),
        refetch,
      }),
    )
    renderPage()
    expect(screen.getByText('3.4')).toBeInTheDocument()
    expect(screen.getAllByText(/网络连接中断/).length).toBeGreaterThan(0)
    fireEvent.click(screen.getAllByRole('button', { name: '重试' })[0])
    expect(refetch).toHaveBeenCalledTimes(1)
  })

  it('刷新失败保留旧值并给 warn', () => {
    mockAll(
      query(OVERVIEW, {
        isError: true,
        error: new ApiError({ kind: 'network', message: '连不上面板' }),
      }),
    )
    const { container } = renderPage()
    expect(screen.getAllByText('刷新失败，显示的是上次的数据').length).toBeGreaterThan(0)
    expect(screen.getByText('3.4')).toBeInTheDocument()
    expect(container.querySelectorAll('[data-slot="card"]').length).toBeGreaterThanOrEqual(5)
  })

  it('审计失败不影响读数，并在表卡内重试', () => {
    const auditRefetch = vi.fn(async () => undefined)
    mockAll(
      query(OVERVIEW),
      query(undefined, {
        isError: true,
        error: new ApiError({ kind: 'http', status: 500, message: '审计日志读取失败' }),
        refetch: auditRefetch,
      }),
    )
    renderPage()
    expect(screen.getByText('3.4')).toBeInTheDocument()
    expect(screen.getByText('审计日志读取失败')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(auditRefetch).toHaveBeenCalled()
  })

  it('指标失败独立于总览与审计', () => {
    mockAll(
      query(OVERVIEW),
      query(AUDIT),
      query(undefined, {
        isError: true,
        error: new ApiError({ kind: 'timeout', message: '请求超时' }),
      }),
    )
    renderPage()
    expect(screen.getByText('3.4')).toBeInTheDocument()
    expect(screen.getByText('登录成功')).toBeInTheDocument()
    expect(screen.getByText(/请求超时/)).toBeInTheDocument()
  })

  it('刷新按钮重发四个高频查询，不触发系统更新重查', async () => {
    const overviewRefetch = vi.fn(async () => undefined)
    const liveRefetch = vi.fn(async () => undefined)
    const auditRefetch = vi.fn(async () => undefined)
    const metricsRefetch = vi.fn(async () => undefined)
    const updatesRefresh = vi.fn()
    mockAll(
      query(OVERVIEW, { refetch: overviewRefetch }),
      query(AUDIT, { refetch: auditRefetch }),
      query(METRICS, { refetch: metricsRefetch }),
      updatesQuery(UPDATES, { refresh: updatesRefresh }),
      query(LIVE_INFO, { refetch: liveRefetch }),
    )
    const user = userEvent.setup()
    renderPage()
    await user.click(screen.getByRole('button', { name: '刷新' }))
    expect(liveRefetch).toHaveBeenCalledTimes(1)
    expect(overviewRefetch).toHaveBeenCalledTimes(1)
    expect(auditRefetch).toHaveBeenCalledTimes(1)
    expect(metricsRefetch).toHaveBeenCalledTimes(1)
    expect(updatesRefresh).not.toHaveBeenCalled()
  })
})

describe('总览首页：服务状态卡', () => {
  function serviceCard() {
    const title = screen.getByText('服务状态')
    const card = title.closest('[data-slot="card"]')
    if (!(card instanceof HTMLElement)) throw new Error('服务状态卡不存在')
    return card
  }

  it('按 label 排序显示状态点与版本：绿 / 灰 / 红', () => {
    renderPage()
    const card = serviceCard()
    expect(within(card).getByText('来自环境探测，不主动 systemctl')).toBeInTheDocument()

    const rows = within(card).getAllByRole('listitem')
    expect(rows.map((row) => row.querySelector('[data-tone]')?.getAttribute('data-tone'))).toEqual([
      'danger', 'ok', 'muted',
    ])
    expect(within(rows[0]).getByText('MySQL')).toBeInTheDocument()
    expect(within(rows[0]).getByText('已停止')).toBeInTheDocument()
    expect(within(rows[0]).getByText('—')).toBeInTheDocument()
    expect(within(rows[1]).getByText('Nginx')).toBeInTheDocument()
    expect(within(rows[1]).getByText('运行中')).toBeInTheDocument()
    expect(within(rows[1]).getByText('1.24.0')).toBeInTheDocument()
    expect(within(rows[2]).getByText('PHP')).toBeInTheDocument()
    expect(within(rows[2]).getByText('未知')).toBeInTheDocument()
    expect(within(rows[2]).getByText('8.3.6')).toBeInTheDocument()
  })

  it('块为 null 时显示后端 note，不伪造服务行', () => {
    mockAll(
      query({
        ...OVERVIEW,
        services: null,
        notes: { services: '环境探测尚未完成，稍后刷新' },
      }),
    )
    renderPage()
    const card = serviceCard()
    expect(within(card).getByText('环境探测尚未完成，稍后刷新')).toBeInTheDocument()
    expect(within(card).getByText('服务状态待探测')).toBeInTheDocument()
    expect(within(card).queryByText('Nginx')).not.toBeInTheDocument()
    expect(within(card).queryByRole('listitem')).not.toBeInTheDocument()
  })

  it('底部有去环境页链接', () => {
    renderPage()
    expect(within(serviceCard()).getByRole('link', { name: /去环境页/ })).toHaveAttribute('href', '/env')
  })

  it('超过 8 个只显示 8 行，余下折叠为「还有 N 个」', () => {
    const many: OverviewService[] = Array.from({ length: 10 }, (_, index) => ({
      kind: `svc-${index}`,
      label: `Svc ${String(index).padStart(2, '0')}`,
      present: true,
      running: index % 2 === 0,
      version: `${index}.0`,
    }))
    mockAll(query({ ...OVERVIEW, services: many }))
    renderPage()
    const card = serviceCard()
    expect(within(card).getAllByRole('listitem')).toHaveLength(8)
    expect(within(card).getByText('还有 2 个')).toBeInTheDocument()
    expect(within(card).queryByText('Svc 08')).not.toBeInTheDocument()
  })

  it('接入总览两列网格，行内用 min-w-0/truncate 防止 375 横向溢出', () => {
    renderPage()
    const card = serviceCard()
    const grid = card.parentElement
    expect(grid?.className).toContain('grid')
    expect(grid?.className).toContain('min-[1024px]:grid-cols-2')
    for (const row of within(card).getAllByRole('listitem')) {
      expect(row.className).toContain('min-w-0')
      expect(row.className).toContain('flex')
    }
    expect(within(card).getByText('Nginx').className).toContain('truncate')
  })
})

describe('总览首页：快捷入口编辑', () => {
  async function openDialog() {
    renderPage()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog')
    return { user, dialog }
  }

  it('勾选新页面并保存：PUT 带顺序，卡片立即出现', async () => {
    vi.mocked(putOverviewShortcuts).mockImplementation(async (_api, items) => items)
    const { user, dialog } = await openDialog()
    expect(within(dialog).getByText('已选 4/12')).toBeInTheDocument()
    await user.click(within(dialog).getByLabelText(/文件/))
    expect(within(dialog).getByText('已选 5/12')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(vi.mocked(putOverviewShortcuts)).toHaveBeenCalledTimes(1))
    const items = vi.mocked(putOverviewShortcuts).mock.calls[0][1]
    expect(items.map((item) => item.path)).toEqual([
      '/containers', '/sites', '/metrics', '/bot', '/files',
    ])
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(screen.getByRole('link', { name: /文件/ })).toHaveAttribute('href', '/files')
  })

  it('保存失败就地显示后端 error，网格不变', async () => {
    vi.mocked(putOverviewShortcuts).mockRejectedValue(
      new ApiError({
        kind: 'http',
        status: 400,
        message: '第 5 条快捷入口的 path `/files` 不在允许清单里（允许：/、/sites）',
      }),
    )
    const { user, dialog } = await openDialog()
    await user.click(within(dialog).getByLabelText(/文件/))
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText(/第 5 条快捷入口/)).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: /文件/ })).not.toBeInTheDocument()
  })

  it('允许页面全部选上后仍未触及 12 个上限', async () => {
    const { user, dialog } = await openDialog()
    const boxes = within(dialog).getAllByRole('checkbox')
    for (const box of boxes) {
      if (box.getAttribute('aria-checked') !== 'true') await user.click(box)
    }
    expect(within(dialog).getByText(`已选 ${boxes.length}/12`)).toBeInTheDocument()
    expect(within(dialog).queryByText('已达上限，先取消一项才能再选。')).not.toBeInTheDocument()
  })

  it('上移改变保存顺序', async () => {
    vi.mocked(putOverviewShortcuts).mockImplementation(async (_api, items) => items)
    const { user, dialog } = await openDialog()
    await user.click(within(dialog).getByRole('button', { name: '上移 网站' }))
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(vi.mocked(putOverviewShortcuts)).toHaveBeenCalledTimes(1))
    const items = vi.mocked(putOverviewShortcuts).mock.calls[0][1]
    expect(items.map((item) => item.path).slice(0, 2)).toEqual(['/sites', '/containers'])
  })

  it('非白名单由前端先拦，不发 PUT', async () => {
    mockAll(
      query({
        ...OVERVIEW,
        shortcuts: [{ path: '/nope', label: '坏的' }, ...SHORTCUTS],
      }),
    )
    const { user, dialog } = await openDialog()
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText(/不在允许清单里/)).toBeInTheDocument()
    expect(vi.mocked(putOverviewShortcuts)).not.toHaveBeenCalled()
  })

  it('后端提示快捷入口设置无效时在卡片上显示', () => {
    mockAll(query({ ...OVERVIEW, notes: { shortcuts: '快捷入口设置不是有效 JSON，已使用默认值' } }))
    renderPage()
    expect(screen.getByText('快捷入口设置不是有效 JSON，已使用默认值')).toBeInTheDocument()
  })

  it('空列表显示空态并可打开编辑', async () => {
    mockAll(query({ ...OVERVIEW, shortcuts: [] }))
    renderPage()
    expect(screen.getByText('还没有快捷入口')).toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: '编辑' }).length).toBeGreaterThan(0)
  })
})