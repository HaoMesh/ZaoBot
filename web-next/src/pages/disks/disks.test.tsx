/* 磁盘与挂载页（M22-05 / 磁盘管理）：列表、排序、过滤、空态、错误、轮询、
 * 375 版式、XSS，以及挂载 / 卸载 / 更改挂载点全部走剧本的边界。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'

const env = vi.hoisted(() => ({ services: null as unknown }))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { DisksPage } from './index'

type Method = 'GET' | 'POST' | 'PUT' | 'DELETE'
type Call = { method: Method; path: string; query?: Record<string, unknown>; body?: unknown }
type Handler = (call: Call) => unknown

const GIB = 1024 * 1024 * 1024

/** 故意不按挂载点排序；/srv/data 的使用率与 inode 都是未知（null）。 */
const ALL = [
  {
    mount: '/srv/data',
    device: '/dev/sdc1',
    fs: 'xfs',
    total_bytes: 200 * GIB,
    used_bytes: 35 * GIB,
    available_bytes: 165 * GIB,
    used_percent: null,
    removable: false,
    read_only: null,
    options: '',
    inodes_total: null,
    inodes_used: null,
    inodes_free: null,
    inodes_percent: null,
  },
  {
    mount: '/',
    device: '/dev/sda1',
    fs: 'ext4',
    total_bytes: 100 * GIB,
    used_bytes: 80 * GIB,
    available_bytes: 20 * GIB,
    used_percent: 80,
    removable: false,
    read_only: false,
    options: 'rw,relatime',
    inodes_total: 1000,
    inodes_used: 800,
    inodes_free: 200,
    inodes_percent: 80,
  },
  {
    mount: '/mnt/usb',
    device: '/dev/sdb1',
    fs: 'vfat',
    total_bytes: 32 * GIB,
    used_bytes: 8 * GIB,
    available_bytes: 24 * GIB,
    used_percent: 25,
    removable: true,
    read_only: true,
    options: 'ro,nosuid,nodev,noexec',
    inodes_total: 500,
    inodes_used: 0,
    inodes_free: 500,
    inodes_percent: 0,
  },
]

const DEVICES = [
  {
    name: 'sdb1',
    path: '/dev/sdb1',
    type: 'part',
    fstype: 'ext4',
    label: 'backup',
    uuid: 'uuid-sdb1',
    size: '32G',
    mountpoint: '',
    read_only: false,
  },
  {
    name: 'sdc1',
    path: '/dev/sdc1',
    type: 'lvm',
    fstype: 'xfs',
    label: '',
    uuid: 'uuid-sdc1',
    size: '500G',
    mountpoint: '/mnt/already',
    read_only: false,
  },
  {
    name: 'crypt0',
    path: '/dev/mapper/crypt0',
    type: 'crypt',
    fstype: 'ext4',
    label: '',
    uuid: 'uuid-crypt',
    size: '200G',
    mountpoint: '',
    read_only: true,
  },
]

/** 默认两块整盘：ATA 与 NVMe 各一，健康都通过。 */
const HEALTH_DEVICES = [
  {
    name: 'sda',
    path: '/dev/sda',
    model: 'Samsung SSD 870',
    serial: 'S-SAMSUNG',
    size: '500G',
    tran: 'sata',
    health: 'passed',
    temperature_c: 35,
    power_on_hours: 1234,
    reallocated_sectors: 0,
    pending_sectors: 2,
    uncorrectable_sectors: 1,
    percentage_used: null,
    media_errors: null,
    note: '',
  },
  {
    name: 'nvme0n1',
    path: '/dev/nvme0n1',
    model: 'WD Black SN850',
    serial: 'S-WD',
    size: '1T',
    tran: 'nvme',
    health: 'passed',
    temperature_c: 40,
    power_on_hours: 500,
    reallocated_sectors: null,
    pending_sectors: null,
    uncorrectable_sectors: null,
    percentage_used: 3,
    media_errors: 0,
    note: '',
  },
]

function healthResponse(overrides: Record<string, unknown> = {}) {
  const devices = overrides.devices ?? HEALTH_DEVICES
  return {
    available: true,
    note: '',
    checked: Array.isArray(devices) ? devices.length : 0,
    truncated: false,
    ...overrides,
    devices: clone(devices),
  }
}

function devicesResponse(items: unknown[] = DEVICES, note = '') {
  return { items: clone(items), note }
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function listResponse(items: unknown[] = ALL) {
  return {
    mounts: items.length,
    skipped_pseudo_fs: 2,
    items: clone(items),
  }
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

function makeRuns() {
  const execute = vi.fn(async (id: string, params?: Record<string, unknown>, options?: { dry?: boolean }) => ({
    id: 'run-' + id,
    playbook_id: id,
    playbook_name: id,
    status: options?.dry ? 'dry_run' : 'ok',
    report: [{
      id: 'step',
      name: '清理',
      status: 'ok',
      text: '将清理固定缓存，不删除用户数据。',
      plan: ['apt-get clean', 'journalctl --vacuum-time=7d'],
    }],
    params: params ?? {},
  }))
  const dryThenRun = vi.fn(async (id: string, params?: Record<string, unknown>): Promise<{
    ok: boolean
    stage: 'dry' | 'run'
    run: {
      id: string
      playbook_id: string
      playbook_name: string
      status: string
      report: Array<{ id?: string; name?: string; status: string; text?: string; error?: string }>
      params?: Record<string, unknown>
    }
  }> => ({
    ok: true,
    stage: 'run',
    run: {
      id: 'run-' + id,
      playbook_id: id,
      playbook_name: id,
      status: 'ok',
      report: [{ id: 'step', name: '执行', status: 'ok', text: 'ok' }],
      params: params ?? {},
    },
  }))
  return { execute, dryThenRun }
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({
    'GET /disks': () => listResponse(),
    'GET /disks/devices': () => devicesResponse(),
    'GET /disks/health': () => healthResponse(),
    ...overrides,
  })
  const runs = makeRuns()
  env.services = { status: 'authed', api: fake.api, runs }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage() {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={['/disks']}>
          <DisksPage />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, runs, renderPage, client }
}

function callsTo(calls: Call[], method: Method, path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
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

describe('磁盘列表', () => {
  it('渲染挂载点/设备/文件系统/容量/使用率/inode/选项/标记，默认无查询参数且只有 GET', async () => {
    const fake = setup()
    fake.renderPage()

    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })
    expect(within(list).getByText('/')).toBeInTheDocument()
    expect(within(list).getByText('/mnt/usb')).toBeInTheDocument()
    expect(within(list).getByText('/dev/sda1')).toBeInTheDocument()
    expect(within(list).getByText(/文件系统 ext4/)).toBeInTheDocument()
    expect(within(list).getByText('80.0 / 100.0 GiB')).toBeInTheDocument()
    expect(within(list).getByText('可用 20.0 GiB')).toBeInTheDocument()
    expect(within(list).getAllByText('80.0%').length).toBeGreaterThanOrEqual(2) // 使用率 + inode
    expect(within(list).getByText('800 / 1.0K')).toBeInTheDocument()
    const inodeLine = within(list).getByText('800 / 1.0K')
    expect(inodeLine).toHaveAttribute('title', '已用 800 / 总量 1,000')
    expect(inodeLine.className).not.toContain('truncate')
    expect(inodeLine.className).toContain('whitespace-normal')
    const capacityLine = within(list).getByText('80.0 / 100.0 GiB')
    expect(capacityLine).toHaveAttribute('title', '已用 80.0 GiB / 总量 100.0 GiB')
    expect(within(list).getByText('rw,relatime')).toBeInTheDocument()

    const deviceHeader = within(list).getByRole('columnheader', { name: '设备 / 文件系统 / 选项' })
    expect(deviceHeader).toBeInTheDocument()

    // 标记：可写 / 只读 / 可移动；未知不冒充可写。
    expect(within(list).getByText('可写')).toBeInTheDocument()
    expect(within(list).getByText('只读')).toBeInTheDocument()
    expect(within(list).getByText('可移动')).toBeInTheDocument()
    expect(within(list).getByText('只读状态未知')).toBeInTheDocument()

    expect(screen.getByText(/共 3 个挂载点/)).toBeInTheDocument()
    expect(screen.getByText(/已跳过 2 个伪文件系统/)).toBeInTheDocument()
    expect(screen.getAllByText(/每 30 秒自动刷新/).length).toBeGreaterThan(0)
    expect(screen.getByText('挂载与卸载只走内置剧本')).toBeInTheDocument()

    const call = callsTo(fake.calls, 'GET', '/disks')[0]
    expect(call.query).toBeUndefined()
    expect(fake.calls.every((item) => item.method === 'GET')).toBe(true)
    expect(
      fake.calls.every((item) =>
        item.path === '/disks' || item.path === '/disks/devices' || item.path === '/disks/health',
      ),
    ).toBe(true)
  })

  it('未知的容量与 inode 显示未知，不画 0 进度条', async () => {
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })

    expect(within(list).getAllByText('未知').length).toBeGreaterThanOrEqual(2)
    expect(within(list).getByTitle('使用率不可用（未从 statvfs 读到容量）')).toBeInTheDocument()
    expect(within(list).getByTitle('inode 用量不可用')).toBeInTheDocument()

    expect(screen.getByRole('progressbar', { name: '使用率 /' })).toBeInTheDocument()
    expect(screen.queryByRole('progressbar', { name: '使用率 /srv/data' })).toBeNull()
    expect(screen.queryByRole('progressbar', { name: 'inode 使用率 /srv/data' })).toBeNull()
  })

  it('显示后端脱敏后的挂载选项', async () => {
    const redacted = 'rw,password=<redacted>,token=<redacted>'
    const fake = setup({
      'GET /disks': () => listResponse([{ ...clone(ALL[1]), options: redacted }]),
    })
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })
    expect(within(list).getByText(redacted)).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('s3cr3t-value')
  })

  it('挂载选项超长时截断，title 保留完整值', async () => {
    const long = 'rw,' + 'x'.repeat(120)
    const fake = setup({
      'GET /disks': () => listResponse([{ ...clone(ALL[1]), options: long }]),
    })
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })

    const shown = within(list).getByText(/^rw,x/)
    expect(shown.textContent?.endsWith('…')).toBe(true)
    expect(shown.getAttribute('title')).toBe(long)
  })

  it('未挂载设备为空时显示紧凑 EmptyState（无边框、高度受限 ≤160）', async () => {
    const fake = setup({ 'GET /disks/devices': () => devicesResponse([]) })
    fake.renderPage()

    const title = await screen.findByText('没有检测到未挂载的可挂载块设备。')
    const empty = title.closest('[data-slot="empty"]') as HTMLElement
    expect(empty).not.toBeNull()
    expect(empty.className).toContain('border-0')
    expect(empty.className).toContain('bg-transparent')
    expect(empty.className).toContain('max-h-40')
    expect(empty.textContent).toContain('分区、LVM 卷或加密卷只有在未挂载时才会出现在这里。')
    expect(screen.queryByRole('table', { name: '未挂载设备列表' })).toBeNull()
  })
})

describe('排序与过滤', () => {
  it('按使用率 / inode 排序时 null 排最后，0 是已知值', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })

    // 默认按挂载点升序。
    expect(rowTexts(list)[0]).toContain('/dev/sda1')
    expect(rowTexts(list)[1]).toContain('/mnt/usb')
    expect(rowTexts(list)[2]).toContain('/srv/data')

    await user.selectOptions(screen.getByLabelText('排序方式'), 'usage')
    await waitFor(() => {
      const rows = rowTexts(list)
      expect(rows[0]).toContain('/dev/sda1') // 80%
      expect(rows[1]).toContain('/mnt/usb') // 25%
      expect(rows[2]).toContain('/srv/data') // null 最后
    })

    await user.selectOptions(screen.getByLabelText('排序方式'), 'inode')
    await waitFor(() => {
      const rows = rowTexts(list)
      expect(rows[0]).toContain('/dev/sda1') // 80%
      expect(rows[1]).toContain('/mnt/usb') // 真实的 0%，仍在 null 之前
      expect(rows[2]).toContain('/srv/data') // null 最后
    })
    expect(callsTo(fake.calls, 'GET', '/disks')).toHaveLength(1)
  })

  it('过滤：只读 / 可移动只看匹配项，未知只读状态不算只读', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })

    await user.selectOptions(screen.getByLabelText('过滤挂载点'), 'read_only')
    await waitFor(() => expect(dataRows(list)).toHaveLength(1))
    expect(within(list).getByText('/mnt/usb')).toBeInTheDocument()
    expect(within(list).queryByText('/srv/data')).toBeNull()
    expect(within(list).queryByText('/')).toBeNull()
    expect(screen.getByText(/当前显示 1 个/)).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤挂载点'), 'removable')
    await waitFor(() => expect(dataRows(list)).toHaveLength(1))
    expect(within(list).getByText('/mnt/usb')).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤挂载点'), 'all')
    await waitFor(() => expect(dataRows(list)).toHaveLength(3))
    expect(callsTo(fake.calls, 'GET', '/disks')).toHaveLength(1)
  })

  it('搜索挂载点 / 设备 / 文件系统，只在前端过滤', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })

    await user.type(screen.getByLabelText('搜索挂载点'), 'vfat')
    await waitFor(() => expect(dataRows(list)).toHaveLength(1))
    expect(within(list).getByText('/mnt/usb')).toBeInTheDocument()
    expect(screen.getByText(/当前显示 1 个/)).toBeInTheDocument()

    await user.clear(screen.getByLabelText('搜索挂载点'))
    await user.type(screen.getByLabelText('搜索挂载点'), 'sda1')
    await waitFor(() => expect(dataRows(list)).toHaveLength(1))
    expect(within(list).getByText('/')).toBeInTheDocument()

    expect(callsTo(fake.calls, 'GET', '/disks')).toHaveLength(1)
  })

  it('过滤后没有匹配项显示「没有匹配的挂载点」（不是错误）', async () => {
    const fake = setup({
      'GET /disks': () => listResponse([ALL[1]]),
    })
    fake.renderPage()
    await screen.findByRole('table', { name: '磁盘挂载列表' })

    fireEvent.change(screen.getByLabelText('过滤挂载点'), { target: { value: 'read_only' } })
    expect(await screen.findByText('没有匹配的挂载点')).toBeInTheDocument()
    expect(screen.queryByText('磁盘列表加载失败')).toBeNull()
  })

  it('接口返回空列表时显示空态，不伪造挂载点', async () => {
    const fake = setup({
      'GET /disks': () => ({ mounts: 0, skipped_pseudo_fs: 0, items: [] }),
    })
    fake.renderPage()
    expect(await screen.findByText('没有可显示的挂载点')).toBeInTheDocument()
    expect(screen.queryByRole('table', { name: '磁盘挂载列表' })).toBeNull()
    expect(screen.queryByText('磁盘列表加载失败')).toBeNull()
  })
})

describe('错误与轮询', () => {
  it('首次加载失败显示错误卡片，重试成功后恢复', async () => {
    let attempts = 0
    const fake = setup({
      'GET /disks': () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError({
            kind: 'http',
            status: 502,
            message: '查询磁盘信息失败',
            hint: '详情已记入面板日志',
          })
        }
        return listResponse()
      },
    })
    fake.renderPage()

    expect(await screen.findByText('磁盘列表加载失败')).toBeInTheDocument()
    expect(screen.getByText(/查询磁盘信息失败/)).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('/mnt/usb')).toBeInTheDocument()
    expect(attempts).toBe(2)
  })

  it('刷新失败保留旧数据并给出警告', async () => {
    let fail = false
    const fake = setup({
      'GET /disks': () => {
        if (fail) {
          throw new ApiError({ kind: 'http', status: 502, message: '查询磁盘信息失败' })
        }
        return listResponse()
      },
    })
    fake.renderPage()
    expect(await screen.findByText('/mnt/usb')).toBeInTheDocument()

    fail = true
    await userEvent.setup().click(screen.getByRole('button', { name: '刷新磁盘列表' }))
    expect(await screen.findByText(/刷新失败，显示的是上次读取的结果/)).toBeInTheDocument()
    expect(screen.getByText('/mnt/usb')).toBeInTheDocument()
  })

  it('可见时每 30 秒重新取一次', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage()
    await flush()
    expect(callsTo(fake.calls, 'GET', '/disks')).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_999)
    })
    expect(callsTo(fake.calls, 'GET', '/disks')).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(callsTo(fake.calls, 'GET', '/disks').length).toBeGreaterThanOrEqual(2)
  })
})

describe('写操作边界与 375 版式', () => {
  it('挂载/卸载只走剧本：没有格式化/分区/fsck 按钮，页面请求全是 GET', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await screen.findByRole('table', { name: '磁盘挂载列表' })
    await screen.findByRole('table', { name: '未挂载设备列表' })

    const forbidden = /格式化|分区|fsck|format|parted/i
    for (const button of screen.getAllByRole('button')) {
      expect(button.textContent ?? '').not.toMatch(forbidden)
      expect(button.getAttribute('aria-label') ?? '').not.toMatch(forbidden)
    }
    // 挂载/卸载/更改挂载点按钮存在，但都只打开对话框，不直接发 API 请求。
    expect(screen.getAllByRole('button', { name: '挂载' }).length).toBeGreaterThan(0)
    expect(screen.getAllByRole('button', { name: '卸载' }).length).toBeGreaterThan(0)

    await user.click(screen.getByRole('button', { name: '刷新磁盘列表' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/disks').length).toBeGreaterThanOrEqual(2))
    expect(fake.calls.every((call) => call.method === 'GET')).toBe(true)
    expect(
      fake.calls.every((call) =>
        call.path === '/disks' || call.path === '/disks/devices' || call.path === '/disks/health',
      ),
    ).toBe(true)
    expect(fake.runs.dryThenRun).not.toHaveBeenCalled()
  })

  it('挂载点 / 设备 / 选项里的 HTML 按文本渲染（XSS 入口为零）', async () => {
    const payload = '<img src=x onerror=alert(1)>'
    const fake = setup({
      'GET /disks': () => listResponse([{
        ...clone(ALL[1]),
        mount: payload,
        device: payload,
        options: payload,
      }]),
    })
    fake.renderPage()

    const matches = await screen.findAllByText(payload)
    expect(matches.length).toBeGreaterThanOrEqual(2)
    expect(document.querySelector('img')).toBeNull()
    expect(document.querySelector('script')).toBeNull()
  })

  it('375：行是卡片块，挂载点/设备/选项可换行，头部与工具行可换行且无横向滚动', async () => {
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })

    const row = within(list).getByText('/mnt/usb').closest('tr')
    expect(row).not.toBeNull()
    expect(row?.className).toContain('min-w-0')
    expect(row?.className).toContain('max-[959px]:block')
    expect(row?.className).toContain('max-[959px]:rounded-lg')

    const mount = within(row as HTMLElement).getByText('/mnt/usb')
    expect(mount.className).toContain('min-w-0')
    expect(mount.className).toContain('max-[959px]:break-all')

    const options = within(row as HTMLElement).getByText('ro,nosuid,nodev,noexec')
    expect(options.className).toContain('max-[959px]:break-all')

    const device = within(row as HTMLElement).getByText('/dev/sdb1')
    expect(device.className).toContain('truncate')

    // 窄屏卸载 / 更改挂载点提升到 36px 触控目标；桌面保持 xs 的 24px。
    for (const name of ['卸载', '更改挂载点']) {
      const button = within(row as HTMLElement).getByRole('button', { name })
      expect(button.className).toContain('max-[959px]:h-[36px]')
      expect(button.className).toContain('h-6')
    }

    const header = screen.getByRole('heading', { name: '磁盘' }).closest('header')
    expect(header?.className).toContain('flex-col')
    expect(header?.querySelector('.flex-wrap')).not.toBeNull()

    const toolbar = screen.getByLabelText('搜索挂载点').closest('[data-slot="list-toolbar-row"]') as HTMLElement
    expect(toolbar).not.toBeNull()
    expect(toolbar.className).toContain('flex-wrap')

    // 窄屏不设置最小宽度，容量 / inode 用两行收敛。
    expect(list.className).not.toContain('min-w-[')
  })
})

describe('磁盘健康（C25-02）', () => {
  it('smartctl 不可用时提示安装命令，设备仍列出、健康为未知且无安装按钮', async () => {
    const fake = setup({
      'GET /disks/health': () => healthResponse({
        available: false,
        note: '未安装 smartmontools；可执行 apt install smartmontools 后刷新',
        devices: [
          { ...clone(HEALTH_DEVICES[0]), health: 'unknown', note: '未安装 smartctl，无法读取 SMART' },
        ],
      }),
    })
    fake.renderPage()

    expect(await screen.findByText('SMART 工具不可用')).toBeInTheDocument()
    const body = document.body.textContent ?? ''
    expect(body).toContain('未安装 smartmontools')
    expect(body).toContain('apt install smartmontools')
    // 静态安装提示与后端 topNote 是同一句：只出现一次。
    expect((body.match(/apt install smartmontools/g) ?? []).length).toBe(1)

    const table = await screen.findByRole('table', { name: '磁盘健康列表' })
    expect(within(table).getByText('sda')).toBeInTheDocument()
    const badge = within(table).getByText('未知')
    expect(badge).toHaveAttribute('data-variant', 'muted')
    expect(badge).toHaveAttribute('title', '未安装 smartctl，无法读取 SMART')
    // 每卡不再重复「未安装…」说明；title 仍保留完整 note。
    expect(within(table).queryByText('未安装 smartctl，无法读取 SMART')).toBeNull()
    // 有设备时才提示「下方设备健康状态为未知」。
    expect(screen.getByText(/下方设备的健康状态/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /安装/ })).toBeNull()
  })

  it('lsblk 失败（设备为空）时显示「磁盘健康不可用」，不给安装命令', async () => {
    const fake = setup({
      'GET /disks/health': () => healthResponse({
        available: false,
        note: 'lsblk 不可用，无法枚举整盘设备',
        devices: [],
      }),
    })
    fake.renderPage()

    expect(await screen.findByText('磁盘健康不可用')).toBeInTheDocument()
    expect(screen.getByText('lsblk 不可用，无法枚举整盘设备')).toBeInTheDocument()
    expect(screen.queryByText('SMART 工具不可用')).toBeNull()
    expect(document.body.textContent).not.toContain('apt install smartmontools')
    // 设备为空时不再提示「下方设备…」。
    expect(screen.queryByText(/下方设备的健康状态/)).toBeNull()
    // 错误提示已经说明不可用，不再渲染「没有可检查的整盘」造成矛盾。
    expect(screen.queryByText('没有可检查的整盘')).toBeNull()
  })

  it('ATA / NVMe 字段按契约映射：温度、通电、坏扇区、已用与媒体错误', async () => {
    const fake = setup()
    fake.renderPage()
    const table = await screen.findByRole('table', { name: '磁盘健康列表' })

    expect(within(table).getAllByRole('columnheader').map((head) => head.textContent)).toEqual([
      '设备', '健康', '温度', '通电', 'SMART',
    ])

    // ATA：设备 / 型号、温度、通电、重分配 / 待定 / 不可纠正。
    const sda = within(table).getByText('sda')
    expect(sda).toHaveAttribute('title', '/dev/sda')
    expect(within(table).getByText('Samsung SSD 870')).toBeInTheDocument()
    expect(within(table).getByText('35°C')).toBeInTheDocument()
    expect(within(table).getByText('1,234 小时')).toBeInTheDocument()
    expect(within(table).getByText('重分配 0 · 待定 2 · 不可纠正 1')).toBeInTheDocument()

    // NVMe：已用 / 媒体错误。
    expect(within(table).getByText('nvme0n1')).toBeInTheDocument()
    expect(within(table).getByText('40°C')).toBeInTheDocument()
    expect(within(table).getByText('500 小时')).toBeInTheDocument()
    expect(within(table).getByText('已用 3% · 媒体错误 0')).toBeInTheDocument()

    const passed = within(table).getAllByText('通过')
    expect(passed).toHaveLength(2)
    expect(passed[0]).toHaveAttribute('data-variant', 'ok')
    expect(screen.getByText('2 块')).toBeInTheDocument()
  })

  it('failed / unknown 徽标分别使用 danger / muted，note 放进 title', async () => {
    const fake = setup({
      'GET /disks/health': () => healthResponse({
        devices: [
          { ...clone(HEALTH_DEVICES[0]), health: 'failed', note: 'SMART 自检失败' },
          { ...clone(HEALTH_DEVICES[1]), health: 'unknown', note: '无法解析 smartctl 输出' },
        ],
      }),
    })
    fake.renderPage()
    const table = await screen.findByRole('table', { name: '磁盘健康列表' })

    const failed = within(table).getByText('失败')
    expect(failed).toHaveAttribute('data-variant', 'danger')
    expect(failed).toHaveAttribute('title', 'SMART 自检失败')

    const unknown = within(table).getByText('未知')
    expect(unknown).toHaveAttribute('data-variant', 'muted')
    expect(unknown).toHaveAttribute('title', '无法解析 smartctl 输出')
  })

  it('没有可检查的整盘时显示 EmptyState，不画空表', async () => {
    const fake = setup({
      'GET /disks/health': () => healthResponse({ devices: [] }),
    })
    fake.renderPage()

    expect(await screen.findByText('没有可检查的整盘')).toBeInTheDocument()
    expect(screen.getByText('0 块')).toBeInTheDocument()
    expect(screen.queryByRole('table', { name: '磁盘健康列表' })).toBeNull()
  })

  it('只发 GET /disks/health，无写请求、无安装或自检按钮', async () => {
    const fake = setup()
    fake.renderPage()
    await screen.findByRole('table', { name: '磁盘健康列表' })

    const healthCalls = callsTo(fake.calls, 'GET', '/disks/health')
    expect(healthCalls).toHaveLength(1)
    expect(healthCalls[0].query).toBeUndefined()
    expect(fake.calls.every((call) => call.method === 'GET')).toBe(true)
    for (const button of screen.getAllByRole('button')) {
      expect(button.textContent ?? '').not.toMatch(/安装|自检|修复/)
      expect(button.getAttribute('aria-label') ?? '').not.toMatch(/安装|自检|修复/)
    }
    expect(fake.runs.execute).not.toHaveBeenCalled()
    expect(fake.runs.dryThenRun).not.toHaveBeenCalled()
  })

  it('390：每盘三组网格布局，无 min-w-[ 且单元格允许换行', async () => {
    const fake = setup()
    fake.renderPage()
    const table = await screen.findByRole('table', { name: '磁盘健康列表' })

    expect(table.className).toContain('[table-layout:fixed]')
    expect(table.className).not.toContain('min-w-[')

    const row = within(table).getByText('sda').closest('tr') as HTMLElement
    expect(row.className).toContain('max-[959px]:grid')
    expect(row.className).toContain('max-[959px]:grid-cols-2')
    expect(row.className).toContain('max-[959px]:rounded-lg')

    const cells = row.querySelectorAll('td')
    expect(cells).toHaveLength(5)
    for (const cell of cells) {
      expect(cell.className).toContain('max-[959px]:whitespace-normal')
      expect(cell.className).not.toContain('min-w-[')
    }
    // 第五格（SMART）跨两列，与 note 一起成为第三组。
    expect(cells[4].className).toContain('max-[959px]:col-span-2')
  })

  it('读取失败显示错误与重试，重试成功后恢复列表', async () => {
    let attempts = 0
    const fake = setup({
      'GET /disks/health': () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError({ kind: 'http', status: 502, message: '读取 SMART 健康失败' })
        }
        return healthResponse()
      },
    })
    fake.renderPage()

    expect(await screen.findByText('磁盘健康读取失败')).toBeInTheDocument()
    expect(screen.getByText(/读取 SMART 健康失败/)).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('Samsung SSD 870')).toBeInTheDocument()
    expect(attempts).toBe(2)
  })
})

describe('挂载 / 卸载 / 更改挂载点', () => {
  it('未挂载设备显示名称/路径/大小/文件系统/UUID，挂载请求参数来自对话框', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()

    const devices = await screen.findByRole('table', { name: '未挂载设备列表' })
    const row = within(devices).getByText('sdb1').closest('tr')
    expect(row).not.toBeNull()
    expect(within(row as HTMLElement).getByText('/dev/sdb1')).toBeInTheDocument()
    expect(within(row as HTMLElement).getByText('32G')).toBeInTheDocument()
    expect(within(row as HTMLElement).getByText('ext4')).toBeInTheDocument()
    expect(within(row as HTMLElement).getByText('uuid-sdb1')).toBeInTheDocument()
    expect(within(row as HTMLElement).getAllByText('未挂载').length).toBeGreaterThan(0)

    await user.click(within(row as HTMLElement).getByRole('button', { name: '挂载' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText('挂载磁盘 sdb1')).toBeInTheDocument()
    expect(within(dialog).getByLabelText('挂载点')).toHaveValue('/mnt/sdb1')
    expect(within(dialog).getByLabelText('文件系统类型')).toHaveValue('ext4')
    expect(within(dialog).getByLabelText('挂载选项')).toHaveValue('defaults,nofail')

    await user.clear(within(dialog).getByLabelText('挂载点'))
    await user.type(within(dialog).getByLabelText('挂载点'), '/mnt/backup')
    await user.click(within(dialog).getByRole('checkbox'))
    await user.click(within(dialog).getByRole('button', { name: '挂载' }))

    await waitFor(() =>
      expect(fake.runs.dryThenRun).toHaveBeenCalledWith('disk_mount', {
        device: '/dev/sdb1',
        target: '/mnt/backup',
        fstype: 'ext4',
        options: 'defaults,nofail',
        persist: 'true',
      }),
    )
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/disks').length).toBeGreaterThanOrEqual(2))
  })

  it('卸载确认说明会立即断开但不会删除数据，默认同时移除 fstab 托管块', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })
    const row = within(list).getByText('/mnt/usb').closest('tr') as HTMLElement

    await user.click(within(row).getByRole('button', { name: '卸载' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText('卸载 /mnt/usb？')).toBeInTheDocument()
    expect(within(dialog).getAllByText(/立即断开/).length).toBeGreaterThan(0)
    expect(within(dialog).getByText(/不会格式化/)).toBeInTheDocument()
    expect(within(dialog).getByText(/不会删除磁盘上的数据/)).toBeInTheDocument()
    expect(within(dialog).getByRole('checkbox')).toBeChecked()

    await user.click(within(dialog).getByRole('button', { name: '卸载' }))
    await waitFor(() =>
      expect(fake.runs.dryThenRun).toHaveBeenCalledWith('disk_unmount', {
        target: '/mnt/usb',
        remove_fstab: 'true',
      }),
    )
  })

  it('更改挂载点使用旧目标与新目标参数，并说明会短暂卸载', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })
    const row = within(list).getByText('/srv/data').closest('tr') as HTMLElement

    await user.click(within(row).getByRole('button', { name: '更改挂载点' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/短暂中断/)).toBeInTheDocument()
    expect(within(dialog).getByLabelText('新挂载点')).toHaveValue('')
    expect(within(dialog).getByLabelText('文件系统类型')).toHaveValue('xfs')

    await user.type(within(dialog).getByLabelText('新挂载点'), '/mnt/data2')
    await user.click(within(dialog).getByRole('button', { name: '更改挂载点' }))
    await waitFor(() =>
      expect(fake.runs.dryThenRun).toHaveBeenCalledWith('disk_remount', {
        device: '/dev/sdc1',
        old_target: '/srv/data',
        new_target: '/mnt/data2',
        fstype: 'xfs',
        options: 'defaults,nofail',
        persist: 'false',
      }),
    )
  })

  it('受保护挂载点禁用卸载与更改，title 说明原因', async () => {
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '磁盘挂载列表' })
    const row = within(list).getByText('/').closest('tr') as HTMLElement

    const unmount = within(row).getByRole('button', { name: '卸载' })
    expect(unmount).toBeDisabled()
    expect(unmount.getAttribute('title')).toContain('受保护')
    const remount = within(row).getByRole('button', { name: '更改挂载点' })
    expect(remount).toBeDisabled()
    expect(remount.getAttribute('title')).toContain('受保护')
  })

  it('失败就地显示失败步骤并可打开报告', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.runs.dryThenRun.mockResolvedValueOnce({
      ok: false,
      stage: 'run',
      run: {
        id: 'run-fail',
        playbook_id: 'disk_mount',
        playbook_name: '挂载磁盘',
        status: 'failed',
        report: [{ id: 'mount', name: '挂载 /dev/sdb1', status: 'failed', error: '目标设备忙' }],
      },
    })
    fake.renderPage()
    const devices = await screen.findByRole('table', { name: '未挂载设备列表' })
    const row = within(devices).getByText('sdb1').closest('tr') as HTMLElement
    await user.click(within(row).getByRole('button', { name: '挂载' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '挂载' }))

    expect(await within(dialog).findByText('挂载失败')).toBeInTheDocument()
    expect(within(dialog).getByText(/目标设备忙/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '打开报告' }))
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
  })
  it('一键清理：扫描固定类别、预演参数与文案', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /cleanup': () => ({
        items: [
          { id: 'apt_cache', label: 'APT 下载缓存', description: '已下载的 .deb', bytes: 1024 },
          { id: 'journal', label: '系统日志（保留最近 7 天）', description: '旧日志', bytes: null },
          { id: 'docker_images', label: 'Docker 悬空镜像', description: '无标签镜像', bytes: 2048 },
          { id: 'docker_build_cache', label: 'Docker 构建缓存（7 天前）', description: '旧缓存', bytes: 4096 },
        ],
        notes: [],
      }),
    })
    fake.renderPage()
    await user.click(await screen.findByRole('button', { name: '清理垃圾' }))
    const dialog = await screen.findByRole('dialog')
    expect(await within(dialog).findByText('APT 下载缓存')).toBeInTheDocument()
    expect(within(dialog).getByText('大小未知')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '查看预演' }))
    await waitFor(() => expect(fake.runs.execute).toHaveBeenCalled())
    const [id, params] = fake.runs.execute.mock.calls[0]
    expect(id).toBe('system_cleanup')
    expect(params).toMatchObject({
      apt_cache: 'true',
      journal: 'true',
      docker_images: 'true',
      docker_build_cache: 'true',
    })
    expect(await within(dialog).findByText(/将清理固定缓存/)).toBeInTheDocument()
    expect(within(dialog).getByText('apt-get clean')).toBeInTheDocument()
  })

})
