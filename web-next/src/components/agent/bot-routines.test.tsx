/* ZAO-02 例行任务组件测试：列表、表单、三态操作与历史分页。
 * 全部使用 fake API；不连接真实后端。 */

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { formatDateTime } from '@/lib/automation'
import { configureAgentStore, resetAgentStore } from '@/lib/agent/store'
import type { Bot, BotRoutine, BotRoutineRun } from '@/lib/agent/bots'
import { makeFakeAgentApi, memoryStorage, type FakeCall } from '@/test/agent-fixtures'
import {
  bot_default_1,
  bot_site,
  routine_backup,
  routine_inspect,
  routine_notify_empty,
  routine_notify_enabled,
  routine_run_backup,
  routine_run_delivered,
  routine_run_delivery_failed,
  routine_run_ok,
  routine_run_queued,
  routine_run_running,
  routine_run_skipped,
} from '@/test/bot-fixtures'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { BotRoutines } from './bot-routines'

beforeAll(() => {
  if (!('ResizeObserver' in globalThis)) {
    Object.defineProperty(globalThis, 'ResizeObserver', {
      configurable: true,
      value: class { observe() {} unobserve() {} disconnect() {} },
    })
  }
  if (!HTMLElement.prototype.scrollTo) HTMLElement.prototype.scrollTo = () => {}
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
  })
})
beforeEach(() => {
  env.toast.success.mockClear()
  env.toast.error.mockClear()
})
afterEach(() => {
  cleanup()
  resetAgentStore()
})

interface SetupOptions {
  routines?: BotRoutine[]
  runs?: BotRoutineRun[]
  handlers?: Record<string, unknown>
  bots?: Bot[]
}

function fakeRunPath(routineId: string): string {
  return '/bots/bot_default_1/routines/' + routineId + '/runs'
}

function setup(options: SetupOptions = {}) {
  const bots = options.bots ?? [bot_default_1, bot_site]
  const routines = options.routines ?? [routine_inspect, routine_backup]
  const runs = options.runs ?? [routine_run_running, routine_run_skipped, routine_run_queued]
  const handlers: Record<string, unknown> = {
    '/bots': { items: bots },
    '/bots/bot_default_1/routines': { items: routines },
    '/bots/bot_site/routines': { items: [] },
    '/sites': {
      root: '/srv/nginx', has_root: true, adopted: true, count: 2,
      items: [
        { domain: 'example.com', created_by_zaobot: true },
        { domain: 'external.com', created_by_zaobot: false },
      ],
    },
    '/db/connections': {
      items: [{ id: 'conn_pg', name: '业务库', engine: 'postgres', has_password: true }],
    },
    '/runs/run_site_backup_1': {
      run: { id: 'run_site_backup_1', playbook_id: 'site_backup', playbook_name: '站点备份', status: 'ok', report: [] },
    },
    ...options.handlers,
  }
  for (const routine of routines) {
    const path = '/bots/' + routine.bot_id + '/routines/' + routine.id
    if (!handlers[path]) {
      handlers[path] = (call: FakeCall) => call.method === 'RAW'
        ? { item: { ...routine, ...(call.body as object) } }
        : { item: routine }
    }
    const runsPath = path + '/runs'
    if (!handlers[runsPath]) {
      handlers[runsPath] = (call: FakeCall) => {
        const cursor = (call.options as { query?: { cursor?: string } } | undefined)?.query?.cursor
        const list = runs.filter((run) => run.routine_id === routine.id)
        return cursor ? { items: [], next_cursor: null } : { items: list, next_cursor: null }
      }
    }
    const runPath = path + '/run'
    if (!handlers[runPath]) {
      handlers[runPath] = {
        item: { ...routine_run_queued, id: 'brr_manual_' + routine.id, routine_id: routine.id, execution_kind: 'manual' },
      }
    }
  }
  const fake = makeFakeAgentApi({ handlers })
  env.services = { status: 'authed', api: fake.api, runs: {} }
  resetAgentStore()
  const store = configureAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, refetchOnWindowFocus: false } },
  })
  function renderRoutines() {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter><BotRoutines /></MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { fake, store, renderRoutines, client }
}

function rowOf(id: string): HTMLElement {
  const row = document.querySelector('[data-routine-id="' + id + '"]')
  if (!(row instanceof HTMLElement)) throw new Error('找不到例行任务行：' + id)
  return row
}

async function openDefault() {
  const context = setup()
  await context.store.loadBots(bot_default_1.id)
  context.renderRoutines()
  await screen.findByText('每日巡检')
  return context
}

describe('例行任务列表', () => {
  it('展示类型中文、cron/时区、enabled/effective、下次运行、最近结果与 blocked_reason', async () => {
    await openDefault()

    const inspect = rowOf('br_inspect')
    expect(within(inspect).getByText('每日巡检')).toBeInTheDocument()
    expect(within(inspect).getByText('主机巡检')).toBeInTheDocument()
    expect(within(inspect).getByText('已暂停')).toBeInTheDocument()
    expect(within(inspect).getByText('0 9 * * *')).toBeInTheDocument()
    expect(within(inspect).getByText(/Asia\/Shanghai/)).toBeInTheDocument()
    expect(within(inspect).getByText(/下次运行：—/)).toBeInTheDocument()
    expect(within(inspect).getByText(/最近结果：成功/)).toBeInTheDocument()
    expect(within(inspect).getByText(/阻塞原因：已暂停/)).toBeInTheDocument()
    expect(within(inspect).getByRole('button', { name: '启用例行任务 每日巡检' })).toBeEnabled()
    expect(within(inspect).getByRole('button', { name: '手动执行 每日巡检' })).toBeEnabled()

    const backup = rowOf('br_backup')
    expect(within(backup).getByText('站点备份')).toBeInTheDocument()
    expect(within(backup).getByText('已启用')).toBeInTheDocument()
    expect(within(backup).getByText(/下次运行：\d{4}-\d{2}-\d{2}/)).toBeInTheDocument()
    expect(within(backup).getByRole('button', { name: '暂停例行任务 站点夜间备份' })).toBeEnabled()

    const root = document.querySelector('[data-bot-routines]') as HTMLElement
    expect(root.className).toContain('min-w-0')
    expect(root.className).toContain('max-w-full')
    const actions = within(inspect).getByRole('button', { name: '查看历史 每日巡检' }).parentElement!
    expect(actions.className).toContain('flex-wrap')
  })

  it('active 优先于 last_status：手动执行中即便计划回执 skipped，编辑/删除/手动执行仍禁用', async () => {
    const running: BotRoutine = {
      ...routine_inspect,
      id: 'br_active',
      name: '执行中的任务',
      enabled: true,
      effective_enabled: true,
      blocked_reason: null,
      active: true,
      last_status: 'skipped',
      next_run_at: 1763683200,
    }
    const context = setup({ routines: [running] })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('执行中的任务')
    const row = rowOf('br_active')
    expect(within(row).getByText(/本次仍在排队或执行中/)).toBeInTheDocument()
    expect(within(row).getByRole('button', { name: '编辑例行任务 执行中的任务' })).toBeDisabled()
    expect(within(row).getByRole('button', { name: '删除例行任务 执行中的任务' })).toBeDisabled()
    expect(within(row).getByRole('button', { name: '手动执行 执行中的任务' })).toBeDisabled()
    expect(within(row).getByRole('button', { name: '暂停例行任务 执行中的任务' })).toBeEnabled()
  })

  it('切换 Bot 后忽略旧 Bot 的迟到响应', async () => {
    let resolveDefault: ((value: unknown) => void) | null = null
    const context = setup({
      handlers: {
        '/bots/bot_default_1/routines': () => new Promise((resolve) => { resolveDefault = resolve }),
        '/bots/bot_site/routines': { items: [] },
      },
    })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await waitFor(() => expect(resolveDefault).not.toBeNull())
    await context.store.selectBot(bot_site.id)
    await screen.findByText('还没有例行任务')
    await act(async () => {
      resolveDefault!({ items: [routine_inspect] })
      await Promise.resolve()
    })
    expect(screen.queryByText('每日巡检')).toBeNull()
    expect(context.fake.calls.some((call) => call.path === '/bots/bot_site/routines')).toBe(true)
  })
})

describe('例行任务表单', () => {
  it('host_inspect：sections 复选、无路径/命令/密钥输入，创建默认暂停', async () => {
    const routines = [routine_inspect]
    const context = setup({
      routines,
      handlers: {
        '/bots/bot_default_1/routines': (call: FakeCall) => call.method === 'POST'
          ? { item: { ...routine_inspect, id: 'br_new', ...(call.body as object) } }
          : { items: routines },
      },
    })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('每日巡检')
    await userEvent.click(screen.getByRole('button', { name: '新建例行任务' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).queryByLabelText(/命令|路径|密钥|dump_file|SQL/)).toBeNull()
    expect(within(dialog).getAllByRole('checkbox')).toHaveLength(5)
    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '新巡检' } })
    fireEvent.change(within(dialog).getByLabelText('计划（cron）'), { target: { value: '0 8 * * *' } })
    await userEvent.click(within(dialog).getByRole('checkbox', { name: '磁盘用量' }))
    await userEvent.click(within(dialog).getByRole('button', { name: '创建（保持暂停）' }))
    await waitFor(() => expect(context.fake.calls.some((call) => call.method === 'POST' && call.path === '/bots/bot_default_1/routines')).toBe(true))
    const created = context.fake.calls.find((call) => call.method === 'POST' && call.path === '/bots/bot_default_1/routines')!
    expect(created.body).toMatchObject({
      name: '新巡检',
      instruction: '',
      task_type: 'host_inspect',
      schedule: '0 8 * * *',
      enabled: false,
    })
    expect((created.body as { params?: { sections?: string[] } }).params?.sections).toEqual([
      'host', 'resources', 'failed_services', 'security',
    ])
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('site_backup：只列出面板站点，显示备份边界，创建参数只含 site', async () => {
    const routines = [routine_inspect]
    const context = setup({
      routines,
      handlers: {
        '/bots/bot_default_1/routines': (call: FakeCall) => call.method === 'POST'
          ? { item: { ...routine_backup, id: 'br_new', ...(call.body as object) } }
          : { items: routines },
      },
    })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('每日巡检')
    await userEvent.click(screen.getByRole('button', { name: '新建例行任务' }))
    const dialog = await screen.findByRole('dialog')
    await userEvent.selectOptions(within(dialog).getByLabelText('任务类型'), 'site_backup')
    await within(dialog).findByRole('option', { name: 'example.com' })
    expect(within(dialog).queryByRole('option', { name: /external\.com/ })).toBeNull()
    expect(within(dialog).getByText(/不含站点文件/)).toBeInTheDocument()
    expect(within(dialog).queryByLabelText(/命令|路径|密钥|dump_file/)).toBeNull()
    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '站点备份任务' } })
    await userEvent.selectOptions(within(dialog).getByLabelText('站点'), 'example.com')
    await userEvent.click(within(dialog).getByRole('button', { name: '创建（保持暂停）' }))
    await waitFor(() => expect(context.fake.calls.some((call) => call.method === 'POST')).toBe(true))
    const created = context.fake.calls.find((call) => call.method === 'POST')!
    expect(created.body).toMatchObject({ task_type: 'site_backup', params: { site: 'example.com' }, enabled: false })
  })

  it('db_dump：连接选择 + 数据库名校验，无 dump_file/host/密码输入', async () => {
    const routines = [routine_inspect]
    const context = setup({
      routines,
      handlers: {
        '/bots/bot_default_1/routines': (call: FakeCall) => call.method === 'POST'
          ? { item: { ...routine_backup, id: 'br_new', ...(call.body as object) } }
          : { items: routines },
        '/db/connections': {
          items: [
            { id: 'conn_pg', name: '业务库', engine: 'postgres', has_password: true },
            { id: 'app:mysql1', name: 'Docker 应用库', engine: 'mysql', origin: 'docker' },
            { id: 'conn_docker', name: 'Docker 连接', engine: 'mysql', origin: 'docker' },
            { id: 'app:pg2', name: '来源别名', engine: 'postgres' },
          ],
        },
      },
    })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('每日巡检')
    await userEvent.click(screen.getByRole('button', { name: '新建例行任务' }))
    const dialog = await screen.findByRole('dialog')
    await userEvent.selectOptions(within(dialog).getByLabelText('任务类型'), 'db_dump')
    await within(dialog).findByRole('option', { name: '业务库 · PostgreSQL' })
    expect(within(dialog).queryByRole('option', { name: /Docker 应用库|Docker 连接|来源别名/ })).toBeNull()
    expect(within(dialog).getByText(/Docker 托管连接暂不支持例行导出/)).toBeInTheDocument()
    expect(within(dialog).queryByLabelText(/dump_file|host|密码|SQL|命令|路径/)).toBeNull()
    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '业务库导出' } })
    await userEvent.selectOptions(within(dialog).getByLabelText('数据库连接'), 'conn_pg')
    fireEvent.change(within(dialog).getByLabelText('数据库名'), { target: { value: 'Bad-Name' } })
    await userEvent.click(within(dialog).getByRole('button', { name: '创建（保持暂停）' }))
    const validation = await within(dialog).findAllByRole('alert')
    expect(validation.some((node) => /PostgreSQL 库名/.test(node.textContent || ''))).toBe(true)
    fireEvent.change(within(dialog).getByLabelText('数据库名'), { target: { value: 'shop' } })
    await userEvent.click(within(dialog).getByRole('button', { name: '创建（保持暂停）' }))
    await waitFor(() => expect(context.fake.calls.some((call) => call.method === 'POST')).toBe(true))
    const created = context.fake.calls.find((call) => call.method === 'POST')!
    expect(created.body).toMatchObject({
      task_type: 'db_dump',
      params: { connection: 'conn_pg', database: 'shop' },
      enabled: false,
    })
  })

  it('编辑只提交变化字段，不重发未改的 params/schedule', async () => {
    const context = await openDefault()
    const getCallsBefore = context.fake.calls.filter((call) => call.method === 'GET' && call.path === '/bots/bot_default_1/routines').length
    await userEvent.click(screen.getByRole('button', { name: '编辑例行任务 每日巡检' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/当前记录时区：Asia\/Shanghai/)).toBeInTheDocument()
    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '每日巡检（改）' } })
    await userEvent.click(within(dialog).getByRole('button', { name: '保存修改' }))
    await waitFor(() => {
      const patch = context.fake.calls.find((call) => call.method === 'RAW' && call.path === '/bots/bot_default_1/routines/br_inspect')
      expect(patch?.body).toEqual({ name: '每日巡检（改）' })
    })
    await waitFor(() => {
      const getCalls = context.fake.calls.filter((call) => call.method === 'GET' && call.path === '/bots/bot_default_1/routines').length
      expect(getCalls).toBeGreaterThan(getCallsBefore)
    })
  })
})

describe('启用、暂停、手动执行与删除', () => {
  it('启用/暂停只发送 {enabled}，确认文案包含全部安全边界', async () => {
    const context = await openDefault()
    const getCallsBefore = context.fake.calls.filter((call) => call.method === 'GET' && call.path === '/bots/bot_default_1/routines').length
    await userEvent.click(screen.getByRole('button', { name: '启用例行任务 每日巡检' }))
    let dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('不会调用模型')
    expect(dialog.textContent).toContain('不会执行命令')
    expect(dialog.textContent).toContain('失败不自动重试')
    expect(dialog.textContent).toContain('停机不补跑')
    await userEvent.click(within(dialog).getByRole('button', { name: '启用' }))
    await waitFor(() => {
      const patch = context.fake.calls.find((call) => call.method === 'RAW' && call.path === '/bots/bot_default_1/routines/br_inspect')
      expect(patch?.body).toEqual({ enabled: true })
    })
    await waitFor(() => {
      const getCalls = context.fake.calls.filter((call) => call.method === 'GET' && call.path === '/bots/bot_default_1/routines').length
      expect(getCalls).toBeGreaterThan(getCallsBefore)
    })

    await userEvent.click(screen.getByRole('button', { name: '暂停例行任务 站点夜间备份' }))
    dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('不会取消已经开始的任务')
    await userEvent.click(within(dialog).getByRole('button', { name: '暂停' }))
    await waitFor(() => {
      const patch = context.fake.calls.find((call) => call.method === 'RAW' && call.path === '/bots/bot_default_1/routines/br_backup')
      expect(patch?.body).toEqual({ enabled: false })
    })
  })

  it('手动执行 POST 空对象，确认文案说明固定范围与不重试', async () => {
    const context = await openDefault()
    await userEvent.click(screen.getByRole('button', { name: '手动执行 站点夜间备份' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('写入固定备份目录')
    expect(dialog.textContent).toContain('不会调用模型')
    expect(dialog.textContent).toContain('不会执行命令')
    expect(dialog.textContent).toContain('失败不自动重试')
    expect(dialog.textContent).toContain('停机不补跑')
    await userEvent.click(within(dialog).getByRole('button', { name: '立即执行' }))
    await waitFor(() => {
      const manual = context.fake.calls.find((call) => call.method === 'POST' && call.path === '/bots/bot_default_1/routines/br_backup/run')
      expect(manual?.body).toEqual({})
    })
    expect(env.toast.success).toHaveBeenCalledWith('已提交，排队执行')
  })

  it('删除需要确认，并明确历史回执仍保留', async () => {
    const context = await openDefault()
    await userEvent.click(screen.getByRole('button', { name: '删除例行任务 每日巡检' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain('定义删除后历史回执仍保留')
    await userEvent.click(within(dialog).getByRole('button', { name: '删除' }))
    await waitFor(() => {
      expect(context.fake.calls.some((call) => call.method === 'DELETE' && call.path === '/bots/bot_default_1/routines/br_inspect')).toBe(true)
    })
  })

  it('routine_active 等错误按安全中文文案展示，不回显后端原文', async () => {
    const context = await openDefault()
    context.fake.api.raw = vi.fn().mockRejectedValue(
      new ApiError({ kind: 'http', status: 409, code: 'routine_active', message: 'raw /srv/secret' }),
    )
    await userEvent.click(screen.getByRole('button', { name: '启用例行任务 每日巡检' }))
    const dialog = await screen.findByRole('dialog')
    await userEvent.click(within(dialog).getByRole('button', { name: '启用' }))
    await waitFor(() => {
      const alerts = screen.getAllByRole('alert')
      expect(alerts.some((node) => node.textContent?.includes('排队或执行中'))).toBe(true)
    })
    const alerts = screen.getAllByRole('alert')
    expect(alerts.every((node) => !node.textContent?.includes('/srv/secret'))).toBe(true)
  })
})

describe('历史回执', () => {
  it('queued/skipped 不显示开始/结束，running 只显示开始，skipped 用 updated_at，错误码中文映射', async () => {
    await openDefault()
    await userEvent.click(screen.getByRole('button', { name: '查看历史 每日巡检' }))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByText('已跳过')

    const queued = document.querySelector('[data-run-id="brr_queued"]') as HTMLElement
    expect(queued.querySelector('[data-slot="item"]')).not.toBeNull()
    expect(within(queued).getByText('排队中')).toBeInTheDocument()
    expect(within(queued).queryByText(/开始时间/)).toBeNull()
    expect(within(queued).queryByText(/结束时间/)).toBeNull()
    expect(within(queued).queryByText(/记录时间/)).toBeNull()
    expect(within(queued).getByText(/通知：不发送通知/)).toBeInTheDocument()

    const skipped = document.querySelector('[data-run-id="brr_skipped"]') as HTMLElement
    expect(within(skipped).getByText('已跳过')).toBeInTheDocument()
    expect(within(skipped).queryByText(/开始时间/)).toBeNull()
    expect(within(skipped).queryByText(/结束时间/)).toBeNull()
    expect(skipped.textContent).toContain('记录时间：' + formatDateTime(1763598050))
    expect(within(skipped).getByText(/其他任务占用执行通道/)).toBeInTheDocument()

    const running = document.querySelector('[data-run-id="brr_running"]') as HTMLElement
    expect(within(running).getByText('执行中')).toBeInTheDocument()
    expect(running.textContent).toContain('开始时间：' + formatDateTime(1763597002))
    expect(within(running).queryByText(/结束时间/)).toBeNull()
  })

  it('回执游标分页加载更早记录；ok 记录显示开始/结束与折叠报告', async () => {
    const firstPage = [routine_run_running, routine_run_skipped, routine_run_queued]
    const context = setup({
      handlers: {
        [fakeRunPath(routine_inspect.id)]: (call: FakeCall) => {
          const cursor = (call.options as { query?: { cursor?: string } } | undefined)?.query?.cursor
          return cursor === 'cursor_2'
            ? { items: [routine_run_ok], next_cursor: null }
            : { items: firstPage, next_cursor: 'cursor_2' }
        },
      },
    })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('每日巡检')
    await userEvent.click(screen.getByRole('button', { name: '查看历史 每日巡检' }))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByText('已跳过')
    expect(document.querySelector('[data-run-id="brr_ok"]')).toBeNull()
    await userEvent.click(within(dialog).getByRole('button', { name: '加载更早' }))
    await waitFor(() => expect(document.querySelector('[data-run-id="brr_ok"]')).not.toBeNull())
    const calls = context.fake.calls.filter((call) => call.path === fakeRunPath(routine_inspect.id))
    expect((calls[0].options as { query?: { limit?: number } }).query?.limit).toBe(20)
    expect((calls[calls.length - 1].options as { query?: { cursor?: string } }).query?.cursor).toBe('cursor_2')
    const ok = document.querySelector('[data-run-id="brr_ok"]') as HTMLElement
    expect(ok.textContent).toContain('开始时间：' + formatDateTime(1763599001))
    expect(ok.textContent).toContain('结束时间：' + formatDateTime(1763599003))
    expect(ok.querySelector('[data-slot="item"]')).not.toBeNull()
    expect(within(ok).getByText('报告摘要（有界）')).toBeInTheDocument()
    expect(within(ok).queryByText(/hostname/)).toBeNull()
    await userEvent.click(within(ok).getByRole('button', { name: /报告摘要（有界）/ }))
    expect(await within(ok).findByText(/hostname/)).toBeInTheDocument()
    expect(ok.querySelector('[data-slot="code-block"]')).not.toBeNull()
  })

  it('备份回执可打开现有运行详情', async () => {
    const context = setup({ runs: [routine_run_backup] })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('站点夜间备份')
    await userEvent.click(screen.getByRole('button', { name: '查看历史 站点夜间备份' }))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByRole('button', { name: '查看运行详情' })
    await userEvent.click(within(dialog).getByRole('button', { name: '查看运行详情' }))
    expect((await screen.findAllByText('真实执行')).length).toBeGreaterThan(0)
    expect(context.fake.calls.some((call) => call.method === 'GET' && call.path === '/runs/run_site_backup_1')).toBe(true)
  })
})

/* ZAO-NOTIFY-01：通知配置 GET/PUT/test、URL 只写、投递状态与安全文案。 */
describe('例行任务通知', () => {
  const notifyPath = '/bots/bot_default_1/routines/br_inspect/notification'
  const testPath = notifyPath + '/test'

  it('列表显示通知已启用与最近投递；GET 不回显 URL，保存/测试互不影响', async () => {
    const secret = 'https://hooks.example.com/secret-token'
    const context = setup({
      handlers: {
        [notifyPath]: (call: FakeCall) => call.method === 'GET'
          ? {
              item: {
                ...routine_notify_enabled,
                webhook_url: secret,
                notify_webhook_enc: 'deadbeef-ciphertext',
              },
            }
          : { item: routine_notify_enabled },
        [testPath]: { ok: true, status: 200 },
      },
    })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('每日巡检')
    await within(rowOf('br_inspect')).findByText('通知已启用')
    expect(within(rowOf('br_inspect')).getByText(/最近投递：已发送/)).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('secret-token')
    expect(document.body.textContent).not.toContain('deadbeef-ciphertext')
    expect(context.fake.calls.some((call) => call.method === 'GET' && call.path === notifyPath)).toBe(true)

    await userEvent.click(screen.getByRole('button', { name: '通知设置 每日巡检' }))
    const dialog = await screen.findByRole('dialog')
    const urlInput = within(dialog).getByLabelText('Webhook URL')
    expect(urlInput).toHaveValue('')
    expect(urlInput).toHaveAttribute('placeholder', '已配置，留空不修改')
    expect(within(dialog).getByRole('switch', { name: '启用通知' })).toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: '成功' })).toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: '失败' })).toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: '跳过' })).not.toBeChecked()

    await userEvent.click(within(dialog).getByRole('checkbox', { name: '失败' }))
    await userEvent.click(within(dialog).getByRole('checkbox', { name: '跳过' }))
    await userEvent.click(within(dialog).getByRole('checkbox', { name: '成功' }))
    await userEvent.click(within(dialog).getByRole('checkbox', { name: '成功' }))
    await userEvent.click(within(dialog).getByRole('button', { name: '保存通知设置' }))
    await waitFor(() => expect(context.fake.calls.some((call) => call.method === 'PUT' && call.path === notifyPath)).toBe(true))
    const put = context.fake.calls.find((call) => call.method === 'PUT' && call.path === notifyPath)!
    expect(put.body).toEqual({
      enabled: true,
      on_success: true,
      on_failure: false,
      on_skipped: true,
    })
    expect(JSON.stringify(put.body)).not.toContain('secret-token')
    expect(env.toast.success).toHaveBeenCalledWith('通知设置已保存')
    expect(JSON.stringify(env.toast.success.mock.calls)).not.toContain('secret-token')
    expect(JSON.stringify(window.localStorage)).not.toContain('secret-token')
    await within(dialog).findByText('通知设置已保存。')
    expect(within(dialog).getByLabelText('Webhook URL')).toHaveValue('')

    await userEvent.click(within(dialog).getByRole('button', { name: '测试发送' }))
    await waitFor(() => expect(context.fake.calls.some((call) => call.method === 'POST' && call.path === testPath)).toBe(true))
    const tested = context.fake.calls.find((call) => call.method === 'POST' && call.path === testPath)!
    expect(tested.body).toBeUndefined()
    await within(dialog).findByText('测试发送成功（HTTP 200）。')
  })

  it('新 URL 只写并加密保存；空 URL 清除地址并停用通知', async () => {
    const typedUrl = 'https://hooks.example.com/new-token'
    const context = setup({
      handlers: {
        [notifyPath]: (call: FakeCall) => call.method === 'GET'
          ? { item: routine_notify_empty }
          : { item: { ...routine_notify_empty, enabled: true, configured: true } },
      },
    })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('每日巡检')
    await userEvent.click(screen.getByRole('button', { name: '通知设置 每日巡检' }))
    let dialog = await screen.findByRole('dialog')
    await within(dialog).findByLabelText('Webhook URL')
    await userEvent.click(within(dialog).getByRole('switch', { name: '启用通知' }))
    await userEvent.type(within(dialog).getByLabelText('Webhook URL'), typedUrl)
    await userEvent.click(within(dialog).getByRole('button', { name: '保存通知设置' }))
    await waitFor(() => expect(context.fake.calls.some((call) => call.method === 'PUT' && call.path === notifyPath)).toBe(true))
    let put = context.fake.calls.find((call) => call.method === 'PUT' && call.path === notifyPath)!
    expect(put.body).toMatchObject({
      enabled: true,
      webhook_url: typedUrl,
      on_success: true,
      on_failure: true,
      on_skipped: false,
    })
    expect(JSON.stringify(env.toast.success.mock.calls)).not.toContain('new-token')
    await waitFor(() => expect(within(dialog).getByLabelText('Webhook URL')).toHaveValue(''))

    await userEvent.click(within(dialog).getByRole('checkbox', { name: '清除已保存的 Webhook 地址' }))
    await userEvent.click(within(dialog).getByRole('button', { name: '保存通知设置' }))
    await waitFor(() => {
      const puts = context.fake.calls.filter((call) => call.method === 'PUT' && call.path === notifyPath)
      expect(puts.length).toBe(2)
      expect(puts[1].body).toEqual({
        enabled: false,
        webhook_url: '',
        on_success: true,
        on_failure: true,
        on_skipped: false,
      })
    })
    expect(within(dialog).getByRole('switch', { name: '启用通知' })).not.toBeChecked()
  })

  it('回执显示投递状态、尝试时间与安全错误；投递失败不改变执行结果', async () => {
    const runs = [
      routine_run_delivered,
      {
        ...routine_run_delivery_failed,
        delivery_error: 'HTTP 500：https://hooks.example.com/secret-token',
      },
    ]
    const context = setup({ runs })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('每日巡检')
    await userEvent.click(screen.getByRole('button', { name: '查看历史 每日巡检' }))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByText(/通知：已发送/)

    const delivered = document.querySelector('[data-run-id="brr_delivered"]') as HTMLElement
    expect(within(delivered).getByText(/通知：已发送 · 尝试时间：/)).toBeInTheDocument()
    expect(delivered.textContent).toContain(formatDateTime(1763599010))

    const failed = document.querySelector('[data-run-id="brr_delivery_failed"]') as HTMLElement
    expect(within(failed).getByText(/通知：发送失败 · 尝试时间：/)).toBeInTheDocument()
    expect(within(failed).getByText(/通知失败原因：HTTP 500：（地址已隐藏）/)).toBeInTheDocument()
    expect(failed.textContent).not.toContain('secret-token')
    expect(within(failed).getByText('成功')).toBeInTheDocument()
    expect(within(failed).queryByText(/原因：任务执行失败/)).toBeNull()
  })

  it('旧/异常通知响应按默认值兼容，保存错误只显示安全文案', async () => {
    const secret = 'https://hooks.example.com/secret-token'
    const context = setup({
      handlers: {
        [notifyPath]: (call: FakeCall) => call.method === 'GET'
          ? {}
          : new ApiError({
              kind: 'http',
              status: 400,
              code: 'invalid_notification',
              message: 'bad webhook ' + secret,
            }),
      },
    })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('每日巡检')
    expect(document.body.textContent).not.toContain('undefined')
    await userEvent.click(screen.getByRole('button', { name: '通知设置 每日巡检' }))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByLabelText('Webhook URL')
    expect(within(dialog).getByRole('switch', { name: '启用通知' })).not.toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: '成功' })).toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: '失败' })).toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: '跳过' })).not.toBeChecked()
    await userEvent.click(within(dialog).getByRole('switch', { name: '启用通知' }))
    await userEvent.type(within(dialog).getByLabelText('Webhook URL'), secret)
    await userEvent.click(within(dialog).getByRole('button', { name: '保存通知设置' }))
    await within(dialog).findByText('通知配置不符合要求，请检查 Webhook 地址与通知事件。')
    const alerts = within(dialog).getAllByRole('alert')
    expect(alerts.every((node) => !(node.textContent || '').includes('secret-token'))).toBe(true)
  })

  it('测试发送失败按安全文案展示，不回显后端原文或 URL', async () => {
    const secret = 'https://hooks.example.com/secret-token'
    const context = setup({
      handlers: {
        [notifyPath]: { item: routine_notify_enabled },
        [testPath]: new ApiError({
          kind: 'http',
          status: 502,
          code: 'notification_test_failed',
          message: 'failed for ' + secret,
        }),
      },
    })
    await context.store.loadBots(bot_default_1.id)
    context.renderRoutines()
    await screen.findByText('每日巡检')
    await userEvent.click(screen.getByRole('button', { name: '通知设置 每日巡检' }))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByRole('button', { name: '测试发送' })
    await userEvent.click(within(dialog).getByRole('button', { name: '测试发送' }))
    await within(dialog).findByText('测试发送失败，请检查 Webhook 地址与接收端；不会自动重试。')
    expect(within(dialog).getAllByRole('alert').every((node) => !(node.textContent || '').includes('secret-token'))).toBe(true)
  })

})
