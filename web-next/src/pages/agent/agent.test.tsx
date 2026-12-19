/* Bot 整页：对话、能做什么、设置页签，?session 恢复与窄屏抽屉。 */

import { cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { clearContextSelections } from '@/lib/context'
import { configureAgentStore, resetAgentStore } from '@/lib/agent/store'
import { liveSse, makeFakeAgentApi, memoryStorage } from '@/test/agent-fixtures'
import { bot_default_1 } from '@/test/bot-fixtures'
import { AGENT_PERMISSIONS, DOCK_FOOT, EMPTY_BODY, normalizeAgentPermission, storedAgentPermission } from '@/lib/agent/constants'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { AgentPage, agentTabOf } from './index'
import {
  BOUNDARIES,
  budgetOf,
  currentProvider,
  firstSentence,
  toolKind,
  toolRows,
  toolsSupport,
} from '@/lib/agent/constants'

/* 会话时间夹具改用固定的本地基准时间，测试不再依赖运行时刻：
   基准取本地 2026-11-20 14:00（远离午夜），「今天/昨天/更早」按日历日显式锚定。
   groupSessions() 按本地午夜切分，若用 Date.now() 实时取时间，跨过午夜后 25h 前
   的会话会从「昨天」掉进「更早」——这是原有的时间性 flake（见午夜边界用例）。 */
const BASE_TIME = new Date(2026, 10, 20, 14, 0, 0, 0)
const NOW = Math.floor(BASE_TIME.getTime() / 1000)
/* 本地 2026-11-<day> <hour>:<minute> 的秒级时间戳。 */
const local = (day: number, hour: number, minute = 0, second = 0) =>
  Math.floor(new Date(2026, 10, day, hour, minute, second, 0).getTime() / 1000)

const SESSIONS = {
  items: [
    { id: 's_today', title: '今天的会话', message_count: 4, created_at: NOW - 100, updated_at: NOW - 30 },
    { id: 's_yest', title: '昨天的会话', message_count: 2, created_at: local(19, 13), updated_at: local(19, 13) },
    { id: 's_old', title: '更早的会话', message_count: 1, created_at: local(17, 9), updated_at: local(17, 9) },
  ],
}

const DETAIL = {
  item: { id: 's_today', title: '今天的会话', message_count: 2, created_at: NOW - 100, updated_at: NOW - 30 },
  messages: [
    { role: 'user', content: '磁盘满了吗' },
    { role: 'assistant', content: '根分区 82%' },
  ],
}

const TOOL_NAMES = [
  'system_overview',
  'process_list',
  'service_status',
  'service_list',
  'docker_ps',
  'log_read',
  'disk_usage',
  'playbook_list',
  'site_list',
  'metric_trend',
  'security_findings',
  'run_detail',
  'container_inspect',
  'container_logs',
  'file_list',
  'file_read',
  'database_list',
  'database_users',
  'system_updates',
  'host_environment',
  'propose_playbook',
  'playbook_status',
]

function toolsPayload(names = TOOL_NAMES) {
  return {
    direct_writes: false,
    can_propose: true,
    notice: '当前面板处于只读档：直接改机器的路径不存在。',
    count: names.length,
    tools: names.map((name) => ({
      name,
      description: name + ' 的用途第一句。这句话不该出现。',
      schema: { type: 'object', additionalProperties: false },
    })),
  }
}

/* 工具数与分类计数一律从夹具派生：后端增删工具时，只要同步 TOOL_NAMES，
   这里的断言自动跟随，不再写死 18/17/1。 */
const FIXTURE_TOOLS = toolsPayload().tools
const FIXTURE_TOOL_COUNT = FIXTURE_TOOLS.length
const FIXTURE_READONLY_COUNT = FIXTURE_TOOLS.filter((tool) => toolKind(tool.name) === 'readonly').length
const FIXTURE_PROPOSAL_COUNT = FIXTURE_TOOLS.filter((tool) => toolKind(tool.name) === 'proposal').length

function budgetItems(overrides: Record<string, string> = {}) {
  const values: Record<string, string> = {
    'agent.max_steps': '7',
    'agent.max_tool_result_chars': '3000',
    'agent.max_history_messages': '12',
    'agent.retention_days': '30',
    ...overrides,
  }
  return Object.keys(values).map((key) => ({
    key,
    section: 'Bot',
    kind: 'int',
    value: values[key],
  }))
}

const PROVIDER = {
  id: 'p_main',
  name: '主模型',
  protocol: 'openai',
  model: 'm-1',
  is_default: true,
  supports_tools: true,
}

function baseHandlers() {
  return {
    '/providers': { items: [PROVIDER] },
    '/bot/sessions': SESSIONS,
    '/bot/sessions/s_today': DETAIL,
    '/bot/tools': toolsPayload(),
    '/settings': { items: budgetItems() },
  } as Record<string, unknown>
}

function setup(options: { handlers?: Record<string, unknown>; streams?: Array<Response | Error> } = {}) {
  setViewport('(min-width: 960px)', true)
  const handlers = { ...baseHandlers(), ...(options.handlers || {}) }
  const fake = makeFakeAgentApi({
    handlers,
    streams: options.streams,
  })
  env.services = { status: 'authed', api: fake.api, runs: {} }
  resetAgentStore()
  const store = configureAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } } })
  function renderPage(initial = '/bot') {
    function Probe() {
      const location = useLocation()
      return <div data-testid="location">{location.pathname + location.search}</div>
    }
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Probe />
          <AgentPage />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { fake, store, renderPage, handlers }
}

function setViewport(query: string, matches: boolean) {
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    writable: true,
    value: (next: string) => ({
      matches: next === query ? matches : false,
      media: next,
      onchange: null,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => false,
    }),
  })
}

beforeAll(() => {
  class ResizeObserverMock {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  if (!('ResizeObserver' in globalThis)) {
    Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: ResizeObserverMock })
  }
  if (!HTMLElement.prototype.scrollTo) HTMLElement.prototype.scrollTo = () => {}
  if (!window.requestAnimationFrame) {
    window.requestAnimationFrame = (callback: FrameRequestCallback) => window.setTimeout(() => callback(Date.now()), 0)
    window.cancelAnimationFrame = (handle: number) => window.clearTimeout(handle)
  }
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
})

beforeEach(() => {
  env.toast.success.mockClear()
  env.toast.error.mockClear()
  clearContextSelections()
  // 只伪造 Date（setTimeout 等仍是真实计时器），把「现在」钉在固定本地时间上。
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(BASE_TIME)
})

afterEach(() => {
  vi.useRealTimers()
  resetAgentStore()
  setViewport('__none__', false)
})

describe('会话列表', () => {
  it('加载 GET /bot/sessions?limit=50 并按今天/昨天/更早分组', async () => {
    const { fake, renderPage } = setup()
    renderPage()
    await waitFor(() => expect(screen.getByText('今天的会话')).toBeInTheDocument())
    expect(screen.getByText('今天')).toBeInTheDocument()
    expect(screen.getByText('昨天')).toBeInTheDocument()
    expect(screen.getByText('更早')).toBeInTheDocument()
    expect(screen.getByText('4 条')).toBeInTheDocument()
    const call = fake.calls.find((entry) => entry.method === 'GET' && entry.path === '/bot/sessions')
    expect((call?.options as { query?: { limit?: number } })?.query?.limit).toBe(50)
  })

  it('点一条会话：取详情、灌入对话、地址带 ?session= 并高亮', async () => {
    const { fake, store, renderPage } = setup()
    renderPage()
    await waitFor(() => expect(screen.getByText('今天的会话')).toBeInTheDocument())
    const row = screen.getAllByRole('button').find((button) => button.textContent?.includes('今天的会话'))!
    await userEvent.click(row)
    await waitFor(() => expect(store.get().chat.sessionId).toBe('s_today'))
    expect(fake.calls.some((entry) => entry.method === 'GET' && entry.path === '/bot/sessions/s_today')).toBe(true)
    expect(screen.getByText('根分区 82%')).toBeInTheDocument()
    const expected = { session: 's_today', bot: 'bot_default_1' }
    await waitFor(() => {
      const actual = new URLSearchParams(screen.getByTestId('location').textContent?.split('?')[1])
      expect(Object.fromEntries(actual.entries())).toEqual(expected)
    })
    const active = document.querySelector('li.agent-session.is-active')
    expect(active?.getAttribute('data-session-id')).toBe('s_today')
  })

  it('?session= 直达并在刷新后恢复同一会话', async () => {
    const { store, renderPage } = setup()
    renderPage('/bot?session=s_today')
    await waitFor(() => expect(store.get().chat.sessionId).toBe('s_today'))
    expect(screen.getByText('磁盘满了吗')).toBeInTheDocument()
    expect(screen.getByText('根分区 82%')).toBeInTheDocument()
  })

  it('新建对话：清空当前会话与地址，不发新请求，也不删会话', async () => {
    const { fake, store, renderPage } = setup()
    renderPage('/bot?session=s_today')
    await waitFor(() => expect(store.get().chat.sessionId).toBe('s_today'))
    const streamsBefore = fake.calls.filter((call) => call.method === 'STREAM').length
    await userEvent.click(screen.getByRole('button', { name: '新建对话' }))
    await waitFor(() => expect(store.get().chat.sessionId).toBeNull())
    expect(store.get().chat.items).toEqual([])
    expect(screen.getByTestId('location').textContent).toBe('/bot?bot=bot_default_1')
    expect(fake.calls.filter((call) => call.method === 'STREAM').length).toBe(streamsBefore)
    expect(fake.calls.some((call) => call.method === 'DELETE')).toBe(false)
    expect(screen.getAllByText('今天的会话').length).toBeGreaterThan(0)
  })

  it('进行中「新建对话」禁用并写明原因', async () => {
    const live = liveSse()
    const { fake, store, renderPage } = setup({ streams: [live.response] })
    await store.loadBots(bot_default_1.id)
    const pending = store.send('占住')
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'STREAM')).toBe(true))
    live.push({ type: 'session', id: 's_busy', chat_id: 'c_busy', title: '占住' })
    await waitFor(() => {
      expect(store.get().chat.sessionId).toBe('s_busy')
      expect(store.get().chat.chatId).toBe('c_busy')
      expect(store.get().chat.busy).toBe(true)
    })
    renderPage()
    const button = await screen.findByRole('button', { name: '新建对话' })
    expect(button).toBeDisabled()
    expect(button.getAttribute('title')).toContain('正在回答')
    live.push({ type: 'done', content: '', stop: 'cancelled' })
    live.end()
    await pending
  })

  it('删除：先确认；确认后 DELETE、行移除、toast 成功', async () => {
    const { fake, renderPage } = setup()
    renderPage()
    await waitFor(() => expect(screen.getByText('今天的会话')).toBeInTheDocument())
    const deleteButton = screen.getByRole('button', { name: '删除会话 今天的会话' })
    await userEvent.click(deleteButton)
    await screen.findByRole('dialog')
    expect(screen.getAllByText('删除会话「今天的会话」').length).toBeGreaterThan(0)
    expect(screen.getByText('对话记录会一起删除，无法恢复。')).toBeInTheDocument()
    const confirm = within(screen.getByRole('dialog')).getByRole('button', { name: '删除' })
    await userEvent.click(confirm)
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'DELETE' && call.path === '/bot/sessions/s_today')).toBe(true))
    await waitFor(() => expect(screen.queryByText('今天的会话')).not.toBeInTheDocument())
    expect(env.toast.success).toHaveBeenCalledWith('已删除会话')
  })

  it('午夜边界：00:05 时昨晚 23:30 归「昨天」，25 小时前归「更早」', async () => {
    // 本用例单独把「现在」拨到本地 00:05，验证分组以本地午夜切日：
    // 23:30（35 分钟前）仍是「昨天」；25 小时前已是前天 23:05，应归「更早」。
    // 旧夹具把「昨天」写成 now - 25h，在这一时刻就会掉进「更早」而红——这正是原 flake。
    vi.setSystemTime(new Date(2026, 10, 20, 0, 5, 0, 0))
    const nowSeconds = Math.floor(Date.now() / 1000)
    const lastNight = local(19, 23, 30)
    const { renderPage } = setup({
      handlers: {
        '/bot/sessions': {
          items: [
            { id: 's_night', title: '昨晚的会话', message_count: 1, created_at: lastNight, updated_at: lastNight },
            {
              id: 's_25h',
              title: '二十五小时前的会话',
              message_count: 1,
              created_at: nowSeconds - 90000,
              updated_at: nowSeconds - 90000,
            },
          ],
        },
      },
    })
    renderPage()
    await screen.findByText('昨晚的会话')
    const yesterday = screen.getByText('昨天').closest('section')!
    const earlier = screen.getByText('更早').closest('section')!
    expect(within(yesterday).getByText('昨晚的会话')).toBeInTheDocument()
    expect(within(earlier).getByText('二十五小时前的会话')).toBeInTheDocument()
    expect(screen.queryByText('今天')).not.toBeInTheDocument()
  })

  it('删除当前会话后回到空状态且地址不再带 session', async () => {
    const { store, renderPage } = setup()
    renderPage('/bot?session=s_today')
    await waitFor(() => expect(store.get().chat.sessionId).toBe('s_today'))
    await userEvent.click(screen.getByRole('button', { name: '删除会话 今天的会话' }))
    await screen.findByRole('dialog')
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(store.get().chat.sessionId).toBeNull())
    expect(store.get().chat.items).toEqual([])
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/bot?bot=bot_default_1'))
    expect(screen.getByText('问点什么。')).toBeInTheDocument()
  })

  it('列表加载失败就地显示错误与重试', async () => {
    const { renderPage, handlers } = setup()
    handlers['/bot/sessions'] = new ApiError({ kind: 'http', status: 500, message: '会话库炸了' })
    renderPage()
    await waitFor(() => expect(screen.getByText('会话列表加载失败')).toBeInTheDocument())
    expect(screen.getByText('会话库炸了')).toBeInTheDocument()
    handlers['/bot/sessions'] = SESSIONS
    await userEvent.click(screen.getByRole('button', { name: '重试' }))
    await waitFor(() => expect(screen.getByText('今天的会话')).toBeInTheDocument())
    expect(screen.queryByText('会话列表加载失败')).not.toBeInTheDocument()
  })

  it('<960：列表收进抽屉；点一条后载入并关掉抽屉', async () => {
    const { store, renderPage } = setup()
    setViewport('(min-width: 960px)', false)
    renderPage()
    await waitFor(() => expect(screen.getByRole('button', { name: '会话' })).toBeInTheDocument())
    expect(document.querySelector('aside.agent-sessions')).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: '会话' }))
    await screen.findByRole('dialog')
    const dialog = screen.getByRole('dialog')
    await userEvent.click(within(dialog).getByText('今天的会话'))
    await waitFor(() => expect(store.get().chat.sessionId).toBe('s_today'))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
  })

  it('收起为侧栏：展开 Dock 并回到上一页（无历史时回总览）', async () => {
    const { store, renderPage } = setup()
    renderPage()
    expect(store.get().open).toBe(true)
    store.setOpen(false)
    await userEvent.click(screen.getByRole('button', { name: '收起为侧栏' }))
    expect(store.get().open).toBe(true)
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/?bot=bot_default_1'))
  })
})

describe('能做什么页签', () => {
  it(`?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算`, async () => {
    const { fake, renderPage } = setup()
    renderPage('/bot?tab=abilities')
    await waitFor(() => expect(screen.getByText('Bot 工具目录')).toBeInTheDocument())

    await waitFor(() => expect(document.querySelectorAll('.agent-abilities__sheet--tools tbody tr')).toHaveLength(FIXTURE_TOOL_COUNT))
    expect(screen.getByText(`${FIXTURE_TOOL_COUNT} 个`)).toBeInTheDocument()
    expect(document.querySelectorAll('.agent-abilities__kind--readonly')).toHaveLength(FIXTURE_READONLY_COUNT)
    expect(document.querySelectorAll('.agent-abilities__kind--proposal')).toHaveLength(FIXTURE_PROPOSAL_COUNT)
    expect(document.querySelector('.agent-abilities__kind--proposal')?.textContent).toBe('可提议')
    expect(screen.queryByText('未归类')).not.toBeInTheDocument()
    expect(toolKind('database_list')).toBe('readonly')
    expect(toolKind('database_users')).toBe('readonly')
    expect(screen.getByText('system_overview 的用途第一句。')).toBeInTheDocument()
    expect(screen.queryByText(/这句话不该出现/)).not.toBeInTheDocument()

    const boundaries = Array.from(document.querySelectorAll('.agent-boundaries__item')).map((node) => node.textContent)
    expect(boundaries).toEqual(BOUNDARIES)
    expect(screen.getByText(/ADR-010/)).toBeInTheDocument()
    expect(screen.getByText('Bot 读到的文件内容会发给你配置的模型服务。')).toBeInTheDocument()

    await waitFor(() => expect(screen.getByText(/最多/)).toBeInTheDocument())
    expect(document.querySelector('.agent-abilities__budget')?.textContent).toContain('7')
    expect(document.querySelector('.agent-abilities__budget')?.textContent).toContain('3000')
    expect(screen.getByText(/下一次对话生效/)).toBeInTheDocument()
    expect(screen.getByText('主模型')).toBeInTheDocument()
    expect(screen.getByText('m-1')).toBeInTheDocument()
    expect(screen.getByText('支持工具调用')).toBeInTheDocument()
    expect(
      fake.calls.some((call) => call.method === 'GET' && call.path.startsWith('/bot/sessions')),
    ).toBe(false)
  })

  it('未知工具醒目标「未归类」；能做什么页不请求会话列表', async () => {
    const { renderPage } = setup({ handlers: { '/bot/tools': toolsPayload(['brand_new_tool']) } })
    renderPage('/bot?tab=abilities')
    await waitFor(() => expect(screen.getByText('未归类')).toBeInTheDocument())
    expect(document.querySelector('.agent-abilities__kind--unknown')).toBeTruthy()
    expect(document.querySelectorAll('.agent-abilities__kind--readonly')).toHaveLength(0)
  })

  it('fixed Bot provider takes precedence over the global default', async () => {
    const fixed = { ...bot_default_1, id: 'bot_fixed', provider_id: 'p_fixed', is_default: false }
    const { store, renderPage } = setup({
      handlers: {
        '/bots': { items: [{ ...bot_default_1 }, fixed] },
        '/providers': { items: [PROVIDER, { id: 'p_fixed', name: '固定模型', protocol: 'openai', model: 'm-fixed', supports_tools: true }] },
      },
    })
    await store.loadBots(fixed.id)
    renderPage(`/bot?bot=${fixed.id}&tab=abilities`)
    await waitFor(() => expect(screen.getByText('固定模型')).toBeInTheDocument())
    expect(screen.getByText('m-fixed')).toBeInTheDocument()
    expect(screen.queryByText('m-1')).not.toBeInTheDocument()
  })

  it('tools 500 就地报错，重试后表格出现', async () => {
    let attempts = 0
    const handlers = baseHandlers()
    handlers['/bot/tools'] = () => {
      attempts += 1
      if (attempts === 1) throw new ApiError({ kind: 'http', status: 500, message: '工具清单炸了' })
      return toolsPayload()
    }
    const { renderPage } = setup({ handlers })
    renderPage('/bot?tab=abilities')
    await waitFor(() => expect(screen.getByText('工具清单炸了')).toBeInTheDocument())
    await userEvent.click(document.querySelector('.agent-abilities__sheet--tools .resource-error button') as HTMLButtonElement)
    await waitFor(() => expect(document.querySelectorAll('.agent-abilities__sheet--tools tbody tr')).toHaveLength(FIXTURE_TOOL_COUNT))
  })

  it('例行任务页签：只在激活时请求当前 Bot；离开页签后不再请求', async () => {
    const { fake, renderPage } = setup({
      handlers: { '/bots/bot_default_1/routines': { items: [] } },
    })
    expect(fake.calls.some((call) => call.path.endsWith('/routines'))).toBe(false)
    renderPage('/bot?tab=routines')
    await waitFor(() => expect(screen.getByRole('heading', { level: 2, name: '例行任务' })).toBeInTheDocument())
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'GET' && call.path === '/bots/bot_default_1/routines')).toBe(true))
    expect(screen.getByTestId('location').textContent?.includes('tab=routines')).toBe(true)
    const before = fake.calls.filter((call) => call.path === '/bots/bot_default_1/routines').length
    cleanup()
    renderPage('/bot?tab=settings')
    await screen.findByRole('heading', { level: 1, name: 'Bot 设置' })
    expect(fake.calls.filter((call) => call.path === '/bots/bot_default_1/routines').length).toBe(before)
  })

})

describe('设置页签', () => {
  it('设置页签：模型账号与预算同页，模型表、默认模型与预算都渲染', async () => {
    const { fake, renderPage } = setup()
    renderPage('/bot?tab=settings')
    await screen.findByRole('heading', { level: 1, name: 'Bot 设置' })
    expect(screen.getByRole('heading', { level: 2, name: '模型账号' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '预算' })).toBeInTheDocument()
    await screen.findByText('主模型')
    expect((await screen.findAllByText('主模型 · m-1')).length).toBeGreaterThan(0)
    expect(document.getElementById('agent-default-model')).toBeInTheDocument()
    expect(screen.getByText('Bot 预算')).toBeInTheDocument()
    expect(fake.calls.map((call) => call.method + ' ' + call.path).sort()).toEqual([
      'GET /bots',
      'GET /providers',
      'GET /settings',
    ])
  })

  it('?session= 只留在对话页签：直达非对话页签会清掉', async () => {
    const { renderPage } = setup()
    renderPage('/bot?session=s_today')
    await waitFor(() => expect(screen.getByText('磁盘满了吗')).toBeInTheDocument())
    cleanup()
    renderPage('/bot?tab=abilities&session=s_today')
    await waitFor(() => expect(screen.getByTestId('location').textContent?.includes('tab=abilities')).toBe(true))
    expect(screen.getByTestId('location').textContent).not.toContain('session=')
  })

  it('权限仅缺省计划，已有 bypass 原样保留；绕过权限仍不能突破上限', async () => {
    const { store, renderPage } = setup()
    renderPage()
    const select = await screen.findByRole('combobox', { name: 'Bot 权限' })
    expect(select).toHaveValue('plan')
    expect(select).toBeEnabled()
    expect(AGENT_PERMISSIONS.map((item) => item.id)).toEqual(['read', 'plan', 'bypass'])
    expect(normalizeAgentPermission(null)).toBe('plan')
    expect(normalizeAgentPermission('bypass')).toBe('bypass')
    expect(storedAgentPermission('bypass')).toBe('bypass')
    expect(DOCK_FOOT).toContain('请求模式 ∩ Bot 上限')
    expect(EMPTY_BODY).toContain('不能直接执行')
    expect(BOUNDARIES.join('\n')).toContain('requires_reauth')
    await userEvent.selectOptions(select, 'bypass')
    expect(store.get().permission).toBe('bypass')
    expect(select).toHaveValue('bypass')
  })

  it('忙态禁用权限修改，避免进行中的请求误解为可切换执行状态', async () => {
    const live = liveSse()
    const { store, renderPage } = setup({ streams: [live.response] })
    await store.loadBots(bot_default_1.id)
    const pending = store.send('忙')
    await new Promise((resolve) => setTimeout(resolve, 5))
    renderPage()
    expect(await screen.findByRole('combobox', { name: 'Bot 权限' })).toBeDisabled()
    live.push({ type: 'done', content: '', stop: 'cancelled' })
    live.end()
    await pending
  })

  it('标题随页签变化；模型/上下文/权限只在对话输入框里', async () => {
    const { renderPage } = setup()
    renderPage('/bot?tab=settings')
    await waitFor(() => expect(document.title).toBe('Bot 设置 · ZaoBot'))
    expect(screen.queryByRole('combobox', { name: 'Bot 权限' })).toBeNull()
    expect(screen.queryAllByRole('tab')).toHaveLength(0)
    cleanup()
    renderPage('/bot?tab=abilities')
    await waitFor(() => expect(document.title).toBe('能做什么 · ZaoBot'))
    expect(screen.getByRole('heading', { level: 1, name: '能做什么' })).toBeInTheDocument()
    expect(screen.queryByRole('combobox', { name: 'Bot 权限' })).toBeNull()
    cleanup()
    renderPage('/bot')
    await waitFor(() => expect(document.title).toBe('对话 · ZaoBot'))
    const composer = document.querySelector('.agent-chat__input-group') as HTMLElement
    expect(composer).toBeTruthy()
    expect(within(composer).getByRole('combobox', { name: 'Bot 权限' })).toBeInTheDocument()
    expect(within(composer).getByRole('button', { name: '选择模型' })).toBeInTheDocument()
    expect(within(composer).getByRole('button', { name: /上下文/ })).toBeInTheDocument()
  })
})

describe('页签归一', () => {
  it('agentTabOf 只认 chat/abilities/memory/routines/settings', () => {
    expect(agentTabOf('chat')).toBe('chat')
    expect(agentTabOf('abilities')).toBe('abilities')
    expect(agentTabOf('memory')).toBe('memory')
    expect(agentTabOf('routines')).toBe('routines')
    expect(agentTabOf('settings')).toBe('settings')
    expect(agentTabOf(null)).toBe('chat')
    expect(agentTabOf('nope')).toBe('chat')
  })
})

describe('能力页纯函数', () => {
  it('firstSentence / toolKind / toolRows', () => {
    expect(firstSentence('第一句。第二句。')).toBe('第一句。')
    expect(firstSentence('没有句号')).toBe('没有句号')
    expect(toolKind('propose_playbook')).toBe('proposal')
    expect(toolKind('brand_new')).toBe('unknown')
    expect(toolRows(toolsPayload())).toHaveLength(FIXTURE_TOOL_COUNT)
  })

  it('budgetOf 读当前值，缺项给破折号', () => {
    expect(budgetOf(budgetItems())).toEqual({ steps: '7', chars: '3000', history: '12', retention: '30' })
    expect(budgetOf([{ key: 'agent.max_steps', value: null }]).steps).toBe('—')
  })

  it('currentProvider / toolsSupport 三态', () => {
    expect(currentProvider([PROVIDER])?.id).toBe('p_main')
    expect(currentProvider([{ ...PROVIDER, is_default: null }])).toBeNull()
    expect(toolsSupport(true).tone).toBe('ok')
    expect(toolsSupport(false).note).toContain('只能聊天')
    expect(toolsSupport(null).label).toBe('未探测')
  })
})