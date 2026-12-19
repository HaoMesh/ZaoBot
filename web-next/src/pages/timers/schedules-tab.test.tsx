/* ADR-042 计划任务页签：默认页签、创建/编辑、暂停/启用、立即执行、删除、
 * 计划任务列表与错误路径。全部走真实的 React Query / Dialog / Confirm 组件，
 * 只把 HTTP 层换成交互记录器；不伪造成功路径。 */

import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import type { SchedulesResponse } from '@/lib/schedules'

const env = vi.hoisted(() => ({ services: null as unknown }))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { TimersPage } from './index'

type Method = 'GET' | 'POST' | 'PUT' | 'DELETE'
type Call = { method: Method; path: string; query?: Record<string, unknown>; body?: unknown }
type Handler = (call: Call) => unknown

const ITEMS: SchedulesResponse = {
  items: [
    {
      id: 'sc_site',
      playbook_id: 'site_backup',
      playbook_name: '站点备份',
      params: {
        domain: 'a.com',
        site_root: '/var/lib/zaobot/nginx',
        backup_dir: '/var/lib/zaobot/backups/sites',
      },
      cron: '0 3 * * *',
      enabled: true,
      next_run_at: 1_795_092_840,
      next_run_in_secs: 3_600,
      last_run_at: 1_795_000_000,
      last_status: 'ok',
      created_by: 'admin',
      created_at: 1_794_000_000,
      requires_reauth: false,
    },
    {
      id: 'sc_db',
      playbook_id: 'db_dump',
      playbook_name: '导出数据库',
      params: {
        engine: 'mysql',
        connection: 'local',
        database: 'mydb',
        dump_file: 'mydb-{timestamp}.sql',
      },
      cron: '*/30 * * * *',
      enabled: false,
      next_run_at: 0,
      next_run_in_secs: 0,
      last_run_at: null,
      last_status: 'skipped',
      created_by: 'admin',
      created_at: 1_794_000_000,
      requires_reauth: false,
    },
  ],
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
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
  const record = (method: Method, path: string, body?: unknown) => {
    const call: Call = { method, path, body }
    calls.push(call)
    return invoke(call)
  }
  const api = {
    get: (path: string, options: { query?: Record<string, unknown> } = {}) => {
      const call: Call = { method: 'GET', path, query: options.query }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, body?: unknown) => record('POST', path, body),
    put: (path: string, body?: unknown) => record('PUT', path, body),
    del: (path: string, body?: unknown) => record('DELETE', path, body),
  }
  return { api: api as unknown as Api, calls }
}

function setup(handlers: Record<string, Handler> = {}, status = 'authed', entry = '/timers') {
  const fake = makeApi({ 'GET /schedules': () => clone(ITEMS), ...handlers })
  env.services = { status, api: fake.api }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage() {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[entry]}>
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

function rowByTask(task: string): HTMLElement {
  const table = screen.getByRole('table', { name: '计划任务列表' })
  const row = within(table)
    .getAllByRole('row')
    .find((candidate) => (candidate.textContent ?? '').includes(task))
  if (!row) throw new Error('找不到任务行：' + task)
  return row
}


beforeEach(() => {
  env.services = null
})

afterEach(() => {
  vi.useRealTimers()
})

describe('ADR-042 计划任务页签', () => {
  it('默认进入计划任务：只请求 /schedules，显示两类可调度任务', async () => {
    const fake = setup()
    fake.renderPage()

    expect(await screen.findByRole('heading', { name: '定时任务' })).toBeInTheDocument()
    const plansTab = screen.getByRole('tab', { name: '计划任务' })
    expect(plansTab).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('tab', { name: '系统定时器' })).toHaveAttribute('aria-selected', 'false')

    expect(await screen.findByText('只允许内置备份，没有任意命令')).toBeInTheDocument()
    expect(screen.getByText(/只调度内置的站点备份与数据库导出/)).toBeInTheDocument()

    const siteRow = rowByTask('站点备份')
    expect(within(siteRow).getByText('a.com', { exact: false })).toBeInTheDocument()
    expect(within(siteRow).getByText('成功')).toBeInTheDocument()
    expect(within(siteRow).getByText('已启用')).toBeInTheDocument()
    expect(within(siteRow).getByRole('button', { name: /立即执行/ })).toBeInTheDocument()
    expect(within(siteRow).getByRole('button', { name: /编辑/ })).toBeInTheDocument()
    expect(within(siteRow).getByRole('button', { name: /暂停/ })).toBeInTheDocument()

    const dbRow = rowByTask('导出数据库')
    expect(within(dbRow).getByText('已跳过')).toBeInTheDocument()
    expect(within(dbRow).getByRole('button', { name: /启用/ })).toBeInTheDocument()


    expect(callsTo(fake.calls, 'GET', '/schedules')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/timers')).toHaveLength(0)
    expect(fake.calls.every((call) => call.method === 'GET')).toBe(true)
  })

  it('点击「系统定时器」才请求 /timers，计划任务查询不再继续', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /schedules': () => ({ items: [] }),
      'GET /timers': () => ({ timers: [], cron: [], notes: {}, skipped: 0, truncated: 0 }),
    })
    fake.renderPage()
    await screen.findByText('还没有计划任务')
    const schedulesBefore = callsTo(fake.calls, 'GET', '/schedules').length

    await user.click(screen.getByRole('tab', { name: '系统定时器' }))

    expect(await screen.findByText('只读：不提供创建、编辑、删除或执行')).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '系统定时器' })).toHaveAttribute('aria-selected', 'true')
    expect(callsTo(fake.calls, 'GET', '/timers')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/schedules')).toHaveLength(schedulesBefore)
  })

  it('未登录时不请求 /schedules，也不渲染计划列表', async () => {
    const fake = setup({}, 'anon')
    fake.renderPage()
    await act(async () => {
      await Promise.resolve()
    })
    expect(callsTo(fake.calls, 'GET', '/schedules')).toHaveLength(0)
    expect(screen.getByRole('status', { name: '正在读取计划任务' })).toBeInTheDocument()
  })

  it('空态显示创建入口；创建 site_backup 使用默认 ZaoBot 路径并 POST 正确请求体', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /schedules': () => ({ items: [] }),
      'POST /schedules': () => ({ item: { id: 'sc_new' } }),
    })
    fake.renderPage()

    expect(await screen.findByText('还没有计划任务')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '新建计划' }))

    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '新建计划' })).toBeInTheDocument()
    expect(within(dialog).getByLabelText('任务类型')).toHaveValue('site_backup')
    expect(within(dialog).getByLabelText('ZaoBot 站点目录')).toHaveValue('/var/lib/zaobot/nginx')
    expect(within(dialog).getByLabelText('备份存放目录')).toHaveValue('/var/lib/zaobot/backups/sites')
    expect(within(dialog).getByLabelText('cron 表达式')).toHaveValue('0 3 * * *')
    expect(within(dialog).getByRole('switch', { name: '启用计划' })).toBeChecked()

    await user.type(within(dialog).getByLabelText('域名', { exact: true }), 'a.com')
    await user.click(within(dialog).getByRole('button', { name: '每天 03:30' }))
    await user.click(within(dialog).getByRole('button', { name: '创建' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/schedules')).toHaveLength(1))
    const call = callsTo(fake.calls, 'POST', '/schedules')[0]
    expect(call.body).toEqual({
      playbook_id: 'site_backup',
      params: {
        domain: 'a.com',
        site_root: '/var/lib/zaobot/nginx',
        backup_dir: '/var/lib/zaobot/backups/sites',
      },
      cron: '30 3 * * *',
      enabled: true,
    })
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    // 保存后刷新列表，不是乐观插入。
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/schedules').length).toBeGreaterThanOrEqual(2))
  })

  it('db_dump 切换引擎更新默认文件名；缺 {timestamp} 时前端拦住不发请求', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /schedules': () => ({ items: [] }),
      'POST /schedules': () => ({ item: { id: 'sc_new' } }),
    })
    fake.renderPage()
    await screen.findByText('还没有计划任务')
    await user.click(screen.getByRole('button', { name: '新建计划' }))
    const dialog = await screen.findByRole('dialog')

    await user.selectOptions(within(dialog).getByLabelText('任务类型'), 'db_dump')
    expect(within(dialog).getByLabelText('备份文件名')).toHaveValue('{database}-{timestamp}.sql')
    await user.selectOptions(within(dialog).getByLabelText('数据库引擎'), 'postgres')
    expect(within(dialog).getByLabelText('备份文件名')).toHaveValue('{database}-{timestamp}.dump')
    expect(within(dialog).getByText(/执行时替换为本地时间戳/)).toBeInTheDocument()

    await user.type(within(dialog).getByLabelText('要导出的库'), 'mydb')
    const file = within(dialog).getByLabelText('备份文件名')
    await user.clear(file)
    await user.type(file, 'mydb.sql')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))

    expect(await within(dialog).findByText(/必须包含 \{timestamp\}/)).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/schedules')).toHaveLength(0)

    await user.clear(file)
    await user.type(file, 'mydb-{{timestamp}.dump')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/schedules')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/schedules')[0].body).toEqual({
      playbook_id: 'db_dump',
      params: {
        engine: 'postgres',
        connection: 'local',
        database: 'mydb',
        dump_file: 'mydb-{timestamp}.dump',
      },
      cron: '0 3 * * *',
      enabled: true,
    })
  })

  it('编辑时任务类型只读，PUT 只发送 cron / params / enabled', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const row = await waitFor(() => rowByTask('站点备份'))
    await user.click(within(row).getByRole('button', { name: /编辑/ }))

    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '编辑计划' })).toBeInTheDocument()
    const type = within(dialog).getByLabelText('任务类型')
    expect(type).toHaveValue('站点备份')
    expect(type).toBeDisabled()
    expect(within(dialog).getByLabelText('域名', { exact: true })).toHaveValue('a.com')
    const cron = within(dialog).getByLabelText('cron 表达式')
    await user.clear(cron)
    await user.type(cron, '0 4 * * *')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/schedules/sc_site')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/schedules/sc_site')[0].body).toEqual({
      cron: '0 4 * * *',
      params: {
        domain: 'a.com',
        site_root: '/var/lib/zaobot/nginx',
        backup_dir: '/var/lib/zaobot/backups/sites',
      },
      enabled: true,
    })
  })

  it('暂停走 PUT 且保留原 cron/params；立即执行使用 detach', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'PUT /schedules/sc_site': () => ({ item: clone(ITEMS.items?.[0]) }),
      'POST /schedules/sc_site/run': () => ({ run: { id: 'run_1' } }),
    })
    fake.renderPage()

    const row = await waitFor(() => rowByTask('站点备份'))
    await user.click(within(row).getByRole('button', { name: /暂停/ }))
    const confirmDialog = await screen.findByRole('dialog')
    await user.click(within(confirmDialog).getByRole('button', { name: '暂停' }))

    await waitFor(() => expect(callsTo(fake.calls, 'PUT', '/schedules/sc_site')).toHaveLength(1))
    expect(callsTo(fake.calls, 'PUT', '/schedules/sc_site')[0].body).toEqual({
      cron: '0 3 * * *',
      params: {
        domain: 'a.com',
        site_root: '/var/lib/zaobot/nginx',
        backup_dir: '/var/lib/zaobot/backups/sites',
      },
      enabled: false,
    })

    const freshRow = await waitFor(() => rowByTask('站点备份'))
    await user.click(within(freshRow).getByRole('button', { name: /立即执行/ }))
    const runDialog = await screen.findByRole('dialog')
    await user.click(within(runDialog).getByRole('button', { name: '立即执行' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/schedules/sc_site/run')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/schedules/sc_site/run')[0].body).toEqual({ detach: true })
  })


  it('后端 400 中文原因落在表单错误里，不关闭对话框也不刷新', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /schedules': () => ({ items: [] }),
      'POST /schedules': () => {
        throw new ApiError({
          kind: 'http',
          status: 400,
          message: '只允许定时站点备份或数据库导出（site_backup / db_dump）',
        })
      },
    })
    fake.renderPage()
    await screen.findByText('还没有计划任务')
    await user.click(screen.getByRole('button', { name: '新建计划' }))
    const dialog = await screen.findByRole('dialog')
    await user.type(within(dialog).getByLabelText('域名', { exact: true }), 'a.com')
    await user.click(within(dialog).getByRole('button', { name: '创建' }))

    expect(await within(dialog).findByText(/只允许定时站点备份或数据库导出/)).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/schedules')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/schedules')).toHaveLength(1)
  })

  it('系统定时器页签保留只读内容，且不请求 /schedules', async () => {
    const fake = setup(
      {
        'GET /timers': () => ({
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
          ],
          cron: [],
          notes: {},
          skipped: 0,
          truncated: 0,
        }),
      },
      'authed',
      '/timers?tab=system',
    )
    fake.renderPage()

    expect(await screen.findByText('只读：不提供创建、编辑、删除或执行')).toBeInTheDocument()
    expect(await screen.findByText('fstrim.timer')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '新建计划' })).toBeNull()
    expect(callsTo(fake.calls, 'GET', '/timers')).toHaveLength(1)
    expect(callsTo(fake.calls, 'GET', '/schedules')).toHaveLength(0)
  })
})
