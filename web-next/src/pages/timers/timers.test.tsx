/* 定时任务只读页（M22-08）：systemd timers + cron 两块、搜索 / 过滤 / 排序、
 * 空态 / 错误 / 骨架 / 30 秒可见轮询 / 375 / XSS，以及「只有 GET /timers、
 * 没有写按钮」边界。 */

import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { formatTimerWhen, type TimersResponse } from '@/lib/timers'

const env = vi.hoisted(() => ({ services: null as unknown }))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { TimersPage } from './index'

type Method = 'GET' | 'POST' | 'PUT' | 'DELETE'
type Call = { method: Method; path: string; query?: Record<string, unknown>; body?: unknown }
type Handler = (call: Call) => unknown

const VIEW: TimersResponse = {
  timers: [
    {
      source: 'systemd',
      unit: 'fstrim.timer',
      activates: 'fstrim.service',
      next: 'Wed 2024-01-03 00:00:00 UTC',
      last: 'Tue 2024-01-02 00:00:00 UTC',
      left: '1h left',
      passed: '1h ago',
    },
    {
      source: 'systemd',
      unit: 'logrotate.timer',
      activates: 'logrotate.service',
      next: 'n/a',
      last: 'Tue 2024-01-02 00:00:00 UTC',
      left: 'n/a',
      passed: '1d ago',
    },
    {
      source: 'systemd',
      unit: 'aaa.timer',
      activates: 'aaa.service',
      next: 'n/a',
      last: 'n/a',
      left: 'n/a',
      passed: 'n/a',
    },
  ],
  cron: [
    {
      source: 'system',
      kind: 'crontab',
      path: '/etc/crontab',
      schedule: '17 * * * *',
      user: 'root',
      command: 'run-parts --report /etc/cron.hourly',
    },
    {
      source: 'cron.d',
      kind: 'crontab',
      path: '/etc/cron.d/app',
      schedule: '*/5 * * * *',
      user: 'www-data',
      command: 'app --password <redacted>',
    },
    {
      source: 'user',
      kind: 'crontab',
      path: '/var/spool/cron/crontabs/alice',
      schedule: '@daily',
      user: null,
      command: '/home/alice/bin/job',
    },
    {
      source: 'run-parts',
      kind: 'script',
      path: '/etc/cron.daily/cleanup',
      name: 'cleanup',
      period: 'daily',
      mode: '0755',
      executable: true,
      schedule: null,
      user: null,
      command: null,
    },
  ],
  notes: {},
  skipped: 2,
  truncated: 1,
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function view(): TimersResponse {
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
  const fake = makeApi({ 'GET /timers': () => view(), ...overrides })
  env.services = { status: 'authed', api: fake.api }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage() {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={['/timers?tab=system']}>
          <TimersPage />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage, client }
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

describe('定时任务总览', () => {
  it('时间格式统一压缩到分钟并保留原文 title', () => {
    expect(formatTimerWhen('Wed 2024-01-03 00:00:00 UTC')).toBe('2024-01-03 00:00')
    expect(formatTimerWhen('Sat 2026-11-28 21:30:08 CST')).toBe('2026-11-28 21:30')
    expect(formatTimerWhen('n/a')).toBe('')
    expect(formatTimerWhen(null)).toBe('')
    expect(formatTimerWhen('自定义时间')).toBe('自定义时间')
  })

  it('渲染 systemd timers 与 cron 两块、脱敏命令与 run-parts 元数据，只有 GET 且无参数', async () => {
    const fake = setup()
    fake.renderPage()

    expect(await screen.findByRole('heading', { name: '定时任务' })).toBeInTheDocument()
    expect(screen.getByText('只读：不提供创建、编辑、删除或执行')).toBeInTheDocument()

    const timers = await screen.findByRole('region', { name: 'systemd 定时器' })
    const timerRows = rowTexts(within(timers).getByRole('table', { name: 'systemd 定时器列表' }))
    expect(timerRows[0]).toContain('aaa.timer')
    expect(timerRows[1]).toContain('fstrim.timer')
    expect(timerRows[1]).toContain('→ fstrim.service')
    expect(timerRows[1]).toContain('2024-01-03 00:00')
    expect(timerRows[1]).not.toContain('Wed 2024-01-03 00:00:00 UTC')
    expect(timerRows[1]).toContain('2024-01-02 00:00')
    expect(timerRows[1]).toContain('剩余 1h left')
    expect(timerRows[1]).toContain('已过 1h ago')
    expect(within(timers).getByTitle('Wed 2024-01-03 00:00:00 UTC')).toBeInTheDocument()
    expect(within(timers).getAllByTitle('Tue 2024-01-02 00:00:00 UTC').length).toBeGreaterThanOrEqual(1)
    expect(timerRows[0]).toContain('无计划')
    expect(timerRows[0]).toContain('从未运行')
    expect(timerRows[2]).toContain('无计划')
    expect(timerRows[2]).toContain('已过 1d ago')
    expect(within(timers).getByText(/共 3 个/)).toBeInTheDocument()

    const cron = await screen.findByRole('region', { name: 'cron 任务' })
    const cronRows = rowTexts(within(cron).getByRole('table', { name: 'cron 任务列表' }))
    expect(cronRows[0]).toContain('/etc/crontab')
    expect(cronRows[0]).toContain('计划 17 * * * *')
    expect(cronRows[0]).toContain('用户 root')
    expect(cronRows[0]).toContain('run-parts --report /etc/cron.hourly')
    expect(cronRows[1]).toContain('/etc/cron.d/app')
    expect(cronRows[1]).toContain('用户 www-data')
    expect(cronRows[1]).toContain('<redacted>')
    expect(cronRows[2]).toContain('/var/spool/cron/crontabs/alice')
    expect(cronRows[2]).toContain('计划 @daily')
    expect(cronRows[2]).toContain('用户 文件属主')
    expect(cronRows[3]).toContain('/etc/cron.daily/cleanup')
    expect(cronRows[3]).toContain('cleanup')
    expect(cronRows[3]).toContain('每天')
    expect(cronRows[3]).toContain('mode 0755')
    expect(cronRows[3]).toContain('可执行')
    expect(cronRows[3]).toContain('不读取脚本内容')
    expect(within(cron).getByText(/共 4 条/)).toBeInTheDocument()

    const cronTable = within(cron).getByRole('table', { name: 'cron 任务列表' })
    const firstCronRow = dataRows(cronTable)[0]
    const prefixes = firstCronRow.querySelectorAll('[data-slot="cron-prefix"]')
    expect(prefixes).toHaveLength(3)
    for (const prefix of prefixes) {
      expect(prefix.className).toContain('hidden')
      expect(prefix.className).toContain('max-[959px]:inline')
    }

    expect(screen.getAllByText(/每 30 秒自动刷新/).length).toBeGreaterThan(0)
    expect(screen.getAllByText(/仍可能含敏感信息/).length).toBeGreaterThan(0)
    expect(screen.getAllByText(/已跳过 2 行/).length).toBeGreaterThan(0)
    expect(screen.getAllByText(/1 处因大小上限被截断/).length).toBeGreaterThan(0)

    const call = callsTo(fake.calls, 'GET', '/timers')[0]
    expect(call.query).toBeUndefined()
    expect(fake.calls.every((item) => item.method === 'GET')).toBe(true)
    expect(fake.calls.every((item) => item.path === '/timers')).toBe(true)
    expect(fake.calls.some((item) => item.path.startsWith('/timers/'))).toBe(false)
  })

  it('搜索 / 过滤 / 排序只改前端，不新增请求', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const timers = await screen.findByRole('region', { name: 'systemd 定时器' })
    const cron = await screen.findByRole('region', { name: 'cron 任务' })

    await user.selectOptions(screen.getByLabelText('过滤定时器'), 'scheduled')
    await waitFor(() => expect(within(timers).queryByText('aaa.timer')).toBeNull())
    expect(within(timers).getByText('fstrim.timer')).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤定时器'), 'unscheduled')
    await waitFor(() => expect(within(timers).queryByText('fstrim.timer')).toBeNull())
    expect(within(timers).getByText('aaa.timer')).toBeInTheDocument()
    expect(within(timers).getByText('logrotate.timer')).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤定时器'), 'all')
    await user.selectOptions(screen.getByLabelText('定时器排序'), 'next')
    const rows = within(timers).getByRole('table', { name: 'systemd 定时器列表' })
    await waitFor(() => expect(rowTexts(rows)[0]).toContain('fstrim.timer'))
    expect(rowTexts(rows)[1]).toContain('aaa.timer')
    expect(rowTexts(rows)[2]).toContain('logrotate.timer')

    await user.selectOptions(screen.getByLabelText('过滤 cron'), 'run-parts')
    await waitFor(() => expect(dataRows(within(cron).getByRole('table', { name: 'cron 任务列表' }))).toHaveLength(1))
    expect(within(cron).getByText('/etc/cron.daily/cleanup')).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤 cron'), 'all')
    await user.type(screen.getByLabelText('搜索定时任务'), 'www-data')
    await waitFor(() => expect(screen.getByText('没有匹配的 systemd timer')).toBeInTheDocument())
    const cronRows = dataRows(within(cron).getByRole('table', { name: 'cron 任务列表' }))
    expect(cronRows).toHaveLength(1)
    expect(cronRows[0].textContent).toContain('/etc/cron.d/app')

    expect(callsTo(fake.calls, 'GET', '/timers')).toHaveLength(1)
  })

  it('cron 按路径排序在前端完成', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const cron = await screen.findByRole('region', { name: 'cron 任务' })
    const list = within(cron).getByRole('table', { name: 'cron 任务列表' })

    await user.selectOptions(screen.getByLabelText('cron 排序'), 'path')
    await waitFor(() => expect(rowTexts(list)[0]).toContain('/etc/cron.d/app'))
    expect(rowTexts(list)[1]).toContain('/etc/cron.daily/cleanup')
    expect(rowTexts(list)[2]).toContain('/etc/crontab')
    expect(rowTexts(list)[3]).toContain('/var/spool/cron/crontabs/alice')
    expect(callsTo(fake.calls, 'GET', '/timers')).toHaveLength(1)
  })
})

describe('空态、降级与错误', () => {
  it('两块都为空时显示空态，不伪造任务', async () => {
    const fake = setup({
      'GET /timers': () => ({ timers: [], cron: [], notes: {}, skipped: 0, truncated: 0 }),
    })
    fake.renderPage()

    expect(await screen.findByText('没有读到 systemd timer')).toBeInTheDocument()
    expect(screen.getByText('没有读到 cron 任务')).toBeInTheDocument()
    expect(screen.queryByText('定时任务加载失败')).toBeNull()
    expect(screen.queryByRole('table', { name: 'systemd 定时器列表' })).toBeNull()
    expect(screen.queryByRole('table', { name: 'cron 任务列表' })).toBeNull()
  })

  it('块为 null 时逐块显示原因，整页仍可用', async () => {
    const fake = setup({
      'GET /timers': () => ({
        timers: null,
        cron: null,
        notes: {
          timers: 'systemctl 不可用（非 systemd 或受限容器）',
          cron: '固定 cron 路径都不可读',
        },
        skipped: 0,
        truncated: 0,
      }),
    })
    fake.renderPage()

    expect(await screen.findByText('无法读取 systemd 定时器')).toBeInTheDocument()
    expect(screen.getByText('systemctl 不可用（非 systemd 或受限容器）')).toBeInTheDocument()
    expect(screen.getByText('无法读取 cron 任务')).toBeInTheDocument()
    expect(screen.getByText('固定 cron 路径都不可读')).toBeInTheDocument()
    expect(screen.queryByText('定时任务加载失败')).toBeNull()

    // 整块不可用时计数显示 —，不能把「读不到」展示成真实的 0 条。
    const timers = screen.getByRole('region', { name: 'systemd 定时器' })
    const cron = screen.getByRole('region', { name: 'cron 任务' })
    expect(within(timers).getByText('—')).toBeInTheDocument()
    expect(within(cron).getByText('—')).toBeInTheDocument()
    expect(within(timers).queryByText(/共 0 个/)).toBeNull()
    expect(within(cron).queryByText(/共 0 条/)).toBeNull()
  })

  it('首次加载失败显示错误卡片，重试成功后恢复', async () => {
    let attempts = 0
    const fake = setup({
      'GET /timers': () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError({
            kind: 'http',
            status: 502,
            message: '读取定时任务失败',
            hint: '详情已记入面板日志',
          })
        }
        return view()
      },
    })
    fake.renderPage()

    expect(await screen.findByText('定时任务加载失败')).toBeInTheDocument()
    expect(screen.getByText(/读取定时任务失败/)).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('fstrim.timer')).toBeInTheDocument()
    expect(attempts).toBe(2)
  })

  it('刷新失败保留旧数据并给出警告', async () => {
    let fail = false
    const fake = setup({
      'GET /timers': () => {
        if (fail) {
          throw new ApiError({ kind: 'http', status: 502, message: '读取定时任务失败' })
        }
        return view()
      },
    })
    fake.renderPage()
    await screen.findByRole('table', { name: 'cron 任务列表' })

    fail = true
    await userEvent.setup().click(screen.getByRole('button', { name: '刷新定时任务' }))
    expect(await screen.findByText(/刷新失败，显示的是上次读取的结果/)).toBeInTheDocument()
    expect(screen.getByText('fstrim.timer')).toBeInTheDocument()
  })

  it('可见时每 30 秒重新取一次', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage()
    await flush()
    expect(callsTo(fake.calls, 'GET', '/timers')).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_999)
    })
    expect(callsTo(fake.calls, 'GET', '/timers')).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(callsTo(fake.calls, 'GET', '/timers').length).toBeGreaterThanOrEqual(2)
  })
})

describe('只读边界与 375 版式', () => {
  it('没有任何写 / 执行按钮，刷新也只发 GET /timers', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await screen.findByRole('table', { name: 'cron 任务列表' })

    const forbidden = /创建|新建|编辑|保存|删除|启用|禁用|停止|启动|执行|运行|重启|立即/i
    for (const button of screen.getAllByRole('button')) {
      expect(button.textContent ?? '').not.toMatch(forbidden)
      expect(button.getAttribute('aria-label') ?? '').not.toMatch(forbidden)
    }

    await user.click(screen.getByRole('button', { name: '刷新定时任务' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/timers').length).toBeGreaterThanOrEqual(2))
    expect(fake.calls.every((call) => call.method === 'GET')).toBe(true)
    expect(fake.calls.every((call) => call.path === '/timers')).toBe(true)
    expect(fake.calls.some((call) => call.path.includes('/timers/'))).toBe(false)
  })

  it('unit / 路径 / 命令 / 名称里的 HTML 按文本渲染', async () => {
    const payload = '<img src=x onerror=alert(1)>'
    const data = view()
    const timer = data.timers?.[0]
    const cron = data.cron?.[0]
    const script = data.cron?.[3]
    if (!timer || !cron || !script) throw new Error('测试夹具缺少条目')
    timer.unit = payload
    timer.activates = payload
    cron.path = payload
    cron.command = payload
    cron.user = payload
    script.path = payload
    script.name = payload

    const fake = setup({ 'GET /timers': () => data })
    fake.renderPage()

    await screen.findByRole('table', { name: 'cron 任务列表' })
    expect(document.body.textContent).toContain(payload)
    expect(document.querySelector('img')).toBeNull()
    expect(document.querySelector('script')).toBeNull()
    expect(screen.getByText('→ ' + payload)).toBeInTheDocument()
  })

  it('375：卡片与行是网格/卡片块，unit / 路径 / 命令可换行，头部与工具行可换行', async () => {
    const fake = setup()
    fake.renderPage()
    const timers = await screen.findByRole('region', { name: 'systemd 定时器' })

    const timerTable = within(timers).getByRole('table', { name: 'systemd 定时器列表' })
    const timerRow = dataRows(timerTable)[0]
    expect(timerRow.className).toContain('min-w-0')
    expect(timerRow.className).toContain('max-[959px]:grid')
    expect(timerRow.className).toContain('max-[959px]:rounded-lg')
    const unit = within(timerRow).getByText('aaa.timer')
    expect(unit.className).toContain('min-w-0')
    expect(unit.className).toContain('max-[959px]:break-all')

    const cron = screen.getByRole('region', { name: 'cron 任务' })
    const cronTable = within(cron).getByRole('table', { name: 'cron 任务列表' })
    const cronRow = dataRows(cronTable)[0]
    expect(cronRow.className).toContain('min-w-0')
    expect(cronRow.className).toContain('max-[959px]:block')
    // 所有单元格覆盖 CELL 的 h-[42px] / whitespace-nowrap / align-middle，长命令在列内换行。
    for (const cell of within(cronRow).getAllByRole('cell')) {
      expect(cell.className).toContain('h-auto')
      expect(cell.className).toContain('whitespace-normal')
      expect(cell.className).toContain('align-top')
      expect(cell.className).not.toContain('whitespace-nowrap')
    }
    const command = within(cronRow).getByTitle('run-parts --report /etc/cron.hourly')
    expect(command.className).toContain('break-all')
    expect(command.textContent).toContain('命令 run-parts --report /etc/cron.hourly')
    const path = within(cronRow).getByText('/etc/crontab')
    expect(path.className).toContain('break-all')

    const header = screen.getByRole('heading', { name: '定时任务' }).closest('header')
    expect(header?.className).toContain('flex-col')
    expect(header?.querySelector('.flex-wrap')).not.toBeNull()

    const toolbar = screen.getByLabelText('搜索定时任务').closest('[data-slot="list-toolbar-row"]') as HTMLElement
    expect(toolbar).not.toBeNull()
    expect(toolbar.className).toContain('flex-wrap')

    // 窄屏不设置表格最小宽度，时间行在卡片内换行。
    expect(timerTable.className).not.toContain('min-w-[')
    expect(timerRow.textContent).toContain('无计划')
  })
})
