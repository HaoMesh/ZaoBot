import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { configureAgentStore, resetAgentStore } from '@/lib/agent/store'
import { makeFakeAgentApi, memoryStorage, type FakeCall, type FakeHandler } from '@/test/agent-fixtures'
import type {
  ConnectorDetail,
  ConnectorHealth,
  ConnectorInput,
  ConnectorSummary,
  ConnectorTool,
} from '@/lib/agent/connectors'

const env = vi.hoisted(() => ({ services: null as unknown }))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: { success: vi.fn(), error: vi.fn() }, Toaster: () => null }))

import { ConnectorsPanel } from './connectors'
import { toast } from '@/lib/toast'

const now = Math.floor(Date.now() / 1000)

const githubTools: ConnectorTool[] = [
  { name: 'list_repositories', description: '列出当前账号可访问的仓库。', read_only: true, allowed: true },
  { name: 'get_file_contents', description: '读取仓库中的文件内容。', read_only: true, allowed: true },
  { name: 'create_issue', description: '在指定仓库创建 issue。', read_only: false, allowed: false },
  { name: 'search_code', description: '在代码中搜索关键字；风险注解缺失。', read_only: null, allowed: false },
]

const seed: ConnectorDetail[] = [
  {
    id: 'mcp_github', name: 'GitHub 仓库', endpoint: 'https://mcp.github.example.com/mcp',
    enabled: true, status: 'connected', auth_mode: 'bearer',
    tools_count: 4, allowed_count: 2, grant_count: 1, last_checked_at: now - 120, last_error: null,
    grants: [{ bot_id: 'bot_default_1', enabled: true }],
    tools: githubTools,
  },
  {
    id: 'mcp_knowledge', name: '内部知识检索', endpoint: 'https://knowledge.internal.example.com/mcp',
    enabled: true, status: 'connected', auth_mode: 'none',
    tools_count: 1, allowed_count: 1, grant_count: 2, last_checked_at: now - 600, last_error: null,
    grants: [
      { bot_id: 'bot_default_1', enabled: true },
      { bot_id: 'bot_site', enabled: true },
    ],
    tools: [{ name: 'search_knowledge', description: '检索内部知识。', read_only: true, allowed: true }],
  },
  {
    id: 'mcp_alerts', name: '告警中心', endpoint: 'https://alerts.example.com/mcp',
    enabled: false, status: 'error', auth_mode: 'header',
    tools_count: 0, allowed_count: 0, grant_count: 0, last_checked_at: now - 300,
    last_error: '连接失败：服务器返回 401 Unauthorized', grants: [], tools: [],
  },
  {
    id: 'mcp_tickets', name: '内部工单', endpoint: 'https://tickets.internal.example.com/mcp',
    enabled: false, status: 'untested', auth_mode: 'bearer',
    tools_count: 0, allowed_count: 0, grant_count: 0, last_checked_at: null, last_error: null,
    grants: [], tools: [],
  },
]

const sampleTools: ConnectorTool[] = [
  { name: 'search_records', description: '检索记录。', read_only: true, allowed: false },
  { name: 'read_record', description: '读取单条记录。', read_only: true, allowed: false },
  { name: 'create_record', description: '创建记录。', read_only: false, allowed: false },
  { name: 'update_record', description: '更新记录。', read_only: false, allowed: false },
  { name: 'run_operation', description: '执行未声明风险的运维操作。', read_only: null, allowed: false },
]

let store: ConnectorDetail[] = []
let patchError: Error | null = null
let grantError: Error | null = null
let testHealth: ConnectorHealth | null = null
let created = 0

function snapshot(item: ConnectorDetail): ConnectorDetail {
  return {
    ...item,
    tools_count: item.tools.length,
    allowed_count: item.tools.filter((tool) => tool.allowed).length,
    grant_count: item.grants.filter((grant) => grant.enabled).length,
    tools: item.tools.map((tool) => ({ ...tool })),
    grants: item.grants.map((grant) => ({ ...grant })),
  }
}

function summaryOf(item: ConnectorDetail): ConnectorSummary {
  const { tools: _tools, grants: _grants, ...summary } = snapshot(item)
  return summary
}

function setup(initial: ConnectorDetail[] = seed) {
  store = initial.map(snapshot)
  patchError = null
  grantError = null
  testHealth = null
  created = 0
  const handlers: Record<string, FakeHandler | unknown> = {}

  function register(id: string) {
    handlers['/connectors/' + id] = (call: FakeCall) => {
      const item = store.find((entry) => entry.id === id)
      if (!item) throw new ApiError({ kind: 'http', status: 404, code: 'connector_not_found', message: 'missing' })
      if (call.method === 'GET') return { item: snapshot(item) }
      if (call.method === 'RAW') {
        if (patchError) throw patchError
        const body = (call.body ?? {}) as Record<string, unknown>
        if (typeof body.name === 'string') item.name = body.name
        if (typeof body.endpoint === 'string') item.endpoint = body.endpoint
        if (typeof body.enabled === 'boolean') item.enabled = body.enabled
        if (body.auth && typeof body.auth === 'object') {
          const mode = (body.auth as { mode?: unknown }).mode
          if (mode === 'none' || mode === 'bearer' || mode === 'header') item.auth_mode = mode
          item.status = 'untested'
          item.tools = []
          item.last_checked_at = null
          item.last_error = null
        }
        return { item: snapshot(item) }
      }
      if (call.method === 'DELETE') {
        store = store.filter((entry) => entry.id !== id)
        return { ok: true }
      }
      return {}
    }

    handlers['/connectors/' + id + '/test'] = () => {
      const item = store.find((entry) => entry.id === id)!
      item.last_checked_at = Math.floor(Date.now() / 1000)
      if (item.endpoint.includes('alerts')) {
        item.status = 'error'
        item.last_error = '连接失败：服务器返回 401 Unauthorized'
        item.tools = []
      } else {
        item.status = 'connected'
        item.last_error = null
        if (!item.tools.length) item.tools = sampleTools.map((tool) => ({ ...tool }))
      }
      const result: { item: ConnectorDetail; health?: ConnectorHealth } = { item: snapshot(item) }
      if (testHealth) {
        result.health = {
          ...testHealth,
          added: [...testHealth.added],
          removed: [...testHealth.removed],
          changed: [...testHealth.changed],
        }
      }
      return result
    }

    for (const tool of store.find((entry) => entry.id === id)?.tools ?? []) {
      handlers['/connectors/' + id + '/tools/' + encodeURIComponent(tool.name)] = (call: FakeCall) => {
        const owner = store.find((entry) => entry.id === id)
        const target = owner?.tools.find((entry) => entry.name === tool.name)
        if (!owner || !target) throw new ApiError({ kind: 'http', status: 404, code: 'tool_not_found', message: 'missing' })
        target.allowed = (call.body as { allowed?: boolean } | undefined)?.allowed === true
        return { item: snapshot(owner) }
      }
    }

    for (const botId of ['bot_default_1', 'bot_site']) {
      handlers['/connectors/' + id + '/grants/' + botId] = (call: FakeCall) => {
        if (grantError) throw grantError
        const owner = store.find((entry) => entry.id === id)
        if (!owner) throw new ApiError({ kind: 'http', status: 404, code: 'connector_not_found', message: 'missing' })
        const enabled = (call.body as { enabled?: boolean } | undefined)?.enabled === true
        const grant = owner.grants.find((entry) => entry.bot_id === botId)
        if (grant) grant.enabled = enabled
        else owner.grants.push({ bot_id: botId, enabled })
        return { ok: true }
      }
    }
  }

  handlers['/connectors'] = (call: FakeCall) => {
    if (call.method === 'GET') return { items: store.map(summaryOf) }
    if (call.method === 'POST') {
      const body = call.body as ConnectorInput
      created += 1
      const item: ConnectorDetail = {
        id: 'mcp_new_' + created,
        name: body.name,
        endpoint: body.endpoint,
        enabled: body.enabled === true,
        status: 'untested',
        auth_mode: body.auth?.mode ?? 'none',
        tools_count: 0,
        allowed_count: 0,
        grant_count: 0,
        last_checked_at: null,
        last_error: null,
        grants: [],
        tools: [],
      }
      store.push(item)
      register(item.id)
      return { item: snapshot(item) }
    }
    return {}
  }
  for (const item of store) register(item.id)

  const fake = makeFakeAgentApi({ handlers })
  env.services = { status: 'authed', api: fake.api, runs: {} }
  resetAgentStore()
  configureAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  const wrap = (node: React.ReactNode) => (
    <QueryClientProvider client={client}><MemoryRouter>{node}</MemoryRouter></QueryClientProvider>
  )
  return { fake, wrap }
}

beforeAll(() => {
  if (!('ResizeObserver' in globalThis)) Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })
  if (!HTMLElement.prototype.scrollTo) Object.defineProperty(HTMLElement.prototype, 'scrollTo', { configurable: true, value: () => {} })
  if (!HTMLElement.prototype.hasPointerCapture) Object.defineProperty(HTMLElement.prototype, 'hasPointerCapture', { configurable: true, value: () => false })
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
  Object.defineProperty(window, 'matchMedia', { configurable: true, value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) })
})

beforeEach(() => {
  vi.clearAllMocks()
  resetAgentStore()
})
afterEach(() => { cleanup(); resetAgentStore() })

describe('connectors page', () => {
  it('列出连接器、状态、工具计数与错误文案', async () => {
    const { wrap } = setup()
    render(wrap(<ConnectorsPanel />))

    expect(await screen.findByText('GitHub 仓库')).toBeInTheDocument()
    expect(screen.getByText('内部知识检索')).toBeInTheDocument()
    expect(screen.getByText('告警中心')).toBeInTheDocument()
    expect(screen.getByText('内部工单')).toBeInTheDocument()

    const github = screen.getByText('GitHub 仓库').closest('li')!
    expect(github).toHaveAttribute('data-connector-id', 'mcp_github')
    expect(github.querySelector('[data-tone="ok"]')).not.toBeNull()
    expect(within(github).getByText('4 个工具 · 2 个已允许 · 1 个 Bot')).toBeInTheDocument()
    expect(within(github).getByText(/最后检查/)).toBeInTheDocument()

    const alerts = screen.getByText('告警中心').closest('li')!
    expect(alerts.querySelector('[data-tone="danger"]')).not.toBeNull()
    expect(within(alerts).getByText('连接失败：服务器返回 401 Unauthorized')).toBeInTheDocument()

    const tickets = screen.getByText('内部工单').closest('li')!
    expect(tickets.querySelector('[data-tone="off"]')).not.toBeNull()
    expect(within(tickets).getByText('最后检查 尚未检查')).toBeInTheDocument()
  })

  it('启用 Switch 调用 PATCH，失败时回滚并提示', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<ConnectorsPanel />))
    await screen.findByText('内部工单')

    const ticketsSwitch = screen.getByRole('switch', { name: '启用连接器 内部工单' })
    expect(ticketsSwitch).not.toBeChecked()
    await user.click(ticketsSwitch)
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path === '/connectors/mcp_tickets')).toBe(true))
    expect(fake.calls.find((call) => call.method === 'RAW' && call.path === '/connectors/mcp_tickets')?.body).toEqual({ enabled: true })
    await waitFor(() => expect(screen.getByRole('switch', { name: '启用连接器 内部工单' })).toBeChecked())

    patchError = new ApiError({ kind: 'http', status: 400, code: 'invalid_connector', message: 'raw secret value' })
    await user.click(screen.getByRole('switch', { name: '启用连接器 GitHub 仓库' }))
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith(expect.stringContaining('不符合要求')))
    expect(screen.getByRole('switch', { name: '启用连接器 GitHub 仓库' })).toBeChecked()
    expect(screen.queryByText(/raw secret value/)).toBeNull()
  })

  it('详情抽屉展示工具风险；只读、可写入与未知风险工具都可允许，未连接时禁用', async () => {
    const user = userEvent.setup()
    const withStaleTool = seed.map((item) => item.id === 'mcp_tickets'
      ? {
          ...item,
          tools: [{ name: 'stale_lookup', description: '上次连接时发现的工具。', read_only: null, allowed: false }],
        }
      : item)
    const { fake, wrap } = setup(withStaleTool)
    render(wrap(<ConnectorsPanel />))
    await screen.findByText('GitHub 仓库')

    await user.click(screen.getByRole('button', { name: '查看连接器 GitHub 仓库' }))
    const sheet = await screen.findByRole('dialog')
    expect(await within(sheet).findByText('list_repositories')).toBeInTheDocument()
    expect(within(sheet).getByText('get_file_contents')).toBeInTheDocument()
    expect(within(sheet).getByText('create_issue')).toBeInTheDocument()

    const readOnlyTool = within(sheet).getByText('list_repositories').closest('li')!
    expect(readOnlyTool).toHaveAttribute('data-tool-name', 'list_repositories')
    expect(readOnlyTool).toHaveAttribute('data-risk', 'read-only')
    expect(within(readOnlyTool).getByText('只读')).toBeInTheDocument()
    expect(within(readOnlyTool).getByRole('switch', { name: '允许工具 list_repositories' })).toBeEnabled()

    const writeTool = within(sheet).getByText('create_issue').closest('li')!
    expect(writeTool).toHaveAttribute('data-risk', 'write')
    expect(within(writeTool).getByText('可写入')).toBeInTheDocument()
    expect(within(writeTool).getByText('可写入/未知风险工具每次调用都需要在对话里批准')).toBeInTheDocument()
    expect(within(writeTool).getByRole('switch', { name: '允许工具 create_issue' })).toBeEnabled()

    const unknownTool = within(sheet).getByText('search_code').closest('li')!
    expect(unknownTool).toHaveAttribute('data-risk', 'unknown')
    expect(within(unknownTool).getByText('未知风险')).toBeInTheDocument()
    expect(within(unknownTool).getByText('可写入/未知风险工具每次调用都需要在对话里批准')).toBeInTheDocument()
    expect(within(unknownTool).getByRole('switch', { name: '允许工具 search_code' })).toBeEnabled()

    expect(within(sheet).getByText('只读工具直接调用；可写入/未知风险工具需先允许并授权给 Bot，每次调用都要在对话里批准。')).toBeInTheDocument()

    await user.click(within(sheet).getByRole('switch', { name: '允许工具 get_file_contents' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path === '/connectors/mcp_github/tools/get_file_contents')).toBe(true))
    expect(fake.calls.find((call) => call.method === 'RAW' && call.path === '/connectors/mcp_github/tools/get_file_contents')?.body).toEqual({ allowed: false })
    await waitFor(() => expect(within(sheet).getByRole('switch', { name: '允许工具 get_file_contents' })).not.toBeChecked())

    await user.click(within(sheet).getByRole('switch', { name: '允许工具 create_issue' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path === '/connectors/mcp_github/tools/create_issue')).toBe(true))
    expect(fake.calls.find((call) => call.method === 'RAW' && call.path === '/connectors/mcp_github/tools/create_issue')?.body).toEqual({ allowed: true })
    await waitFor(() => expect(within(sheet).getByRole('switch', { name: '允许工具 create_issue' })).toBeChecked())

    await user.click(within(sheet).getByRole('switch', { name: '允许工具 search_code' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path === '/connectors/mcp_github/tools/search_code')).toBe(true))
    expect(fake.calls.find((call) => call.method === 'RAW' && call.path === '/connectors/mcp_github/tools/search_code')?.body).toEqual({ allowed: true })
    await waitFor(() => expect(within(sheet).getByRole('switch', { name: '允许工具 search_code' })).toBeChecked())

    await user.click(screen.getByRole('button', { name: 'Close' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())

    await user.click(screen.getByRole('button', { name: '查看连接器 内部工单' }))
    const unconnected = await screen.findByRole('dialog')
    expect(await within(unconnected).findByText('连接成功后才能发现工具')).toBeInTheDocument()
    expect(within(unconnected).getByRole('switch', { name: '允许工具 stale_lookup' })).toBeDisabled()
    expect(await within(unconnected).findByText('默认 Bot')).toBeInTheDocument()
    expect(within(unconnected).queryByText('旧助手')).toBeNull()
    expect(within(unconnected).getByText('连接成功后可授权')).toBeInTheDocument()
    expect(within(unconnected).getByRole('switch', { name: '授权连接器 内部工单 给 默认 Bot' })).toBeDisabled()
  })

  it('授权给 Bot 可切换，失败时回滚', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<ConnectorsPanel />))
    await screen.findByText('GitHub 仓库')

    await user.click(screen.getByRole('button', { name: '查看连接器 GitHub 仓库' }))
    const sheet = await screen.findByRole('dialog')
    await within(sheet).findByText('list_repositories')

    expect(await within(sheet).findByText('默认 Bot')).toBeInTheDocument()
    expect(within(sheet).getByText('网站助手')).toBeInTheDocument()
    expect(within(sheet).queryByText('旧助手')).toBeNull()
    expect(within(sheet).getByText('未授权的 Bot 看不到这个连接器的任何工具；授权与工具白名单同时生效')).toBeInTheDocument()
    expect(within(sheet).getByRole('switch', { name: '授权连接器 GitHub 仓库 给 默认 Bot' })).toBeChecked()
    expect(within(sheet).getByRole('switch', { name: '授权连接器 GitHub 仓库 给 网站助手' })).not.toBeChecked()

    await user.click(within(sheet).getByRole('switch', { name: '授权连接器 GitHub 仓库 给 网站助手' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path === '/connectors/mcp_github/grants/bot_site')).toBe(true))
    expect(fake.calls.find((call) => call.method === 'RAW' && call.path === '/connectors/mcp_github/grants/bot_site')?.body).toEqual({ enabled: true })
    await waitFor(() => expect(within(sheet).getByRole('switch', { name: '授权连接器 GitHub 仓库 给 网站助手' })).toBeChecked())

    grantError = new ApiError({ kind: 'http', status: 400, code: 'invalid_connector', message: 'raw grant error' })
    await user.click(within(sheet).getByRole('switch', { name: '授权连接器 GitHub 仓库 给 默认 Bot' }))
    await waitFor(() => expect(toast.error).toHaveBeenCalled())
    expect(within(sheet).getByRole('switch', { name: '授权连接器 GitHub 仓库 给 默认 Bot' })).toBeChecked()
    expect(screen.queryByText(/raw grant error/)).toBeNull()
  })

  it('添加对话框就地校验，保存后自动测试并出现在列表', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<ConnectorsPanel />))
    await screen.findByText('GitHub 仓库')

    await user.click(screen.getByRole('button', { name: '添加连接器' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '添加连接器' })).toBeInTheDocument()

    await user.click(within(dialog).getByRole('button', { name: '保存并测试' }))
    expect(within(dialog).getByText('请填写连接器名称。')).toBeInTheDocument()
    expect(within(dialog).getByText('请填写端点 URL。')).toBeInTheDocument()

    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '新连接器' } })
    fireEvent.change(within(dialog).getByLabelText('端点 URL'), { target: { value: 'http://insecure.example.com/mcp' } })
    await user.click(within(dialog).getByRole('button', { name: '保存并测试' }))
    expect(within(dialog).getByText('端点必须以 https:// 开头。')).toBeInTheDocument()

    fireEvent.change(within(dialog).getByLabelText('端点 URL'), { target: { value: 'https://mcp.example.com/mcp' } })
    await user.click(within(dialog).getByRole('button', { name: '保存并测试' }))

    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    const post = fake.calls.find((call) => call.method === 'POST' && call.path === '/connectors')
    expect(post?.body).toMatchObject({ name: '新连接器', endpoint: 'https://mcp.example.com/mcp', auth: { mode: 'none' } })
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/connectors/mcp_new_1/test')).toBe(true))
    expect(await screen.findByText('新连接器')).toBeInTheDocument()
    expect(toast.success).toHaveBeenCalledWith('连接成功，已发现 5 个工具')
  })

  it('测试连接成功/失败会提示并刷新列表状态', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<ConnectorsPanel />))
    await screen.findByText('内部工单')

    await user.click(screen.getByRole('button', { name: '查看连接器 内部工单' }))
    const sheet = await screen.findByRole('dialog')
    await user.click(within(sheet).getByRole('button', { name: '测试连接' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/connectors/mcp_tickets/test')).toBe(true))
    await waitFor(() => expect(toast.success).toHaveBeenCalledWith('连接成功，已发现 5 个工具'))
    await waitFor(() => expect(sheet.querySelector('[data-tone="ok"]')).not.toBeNull())
    await waitFor(() => expect(
      document.querySelector('[data-connector-id="mcp_tickets"] [data-tone="ok"]'),
    ).not.toBeNull())

    await user.click(screen.getByRole('button', { name: 'Close' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())

    await user.click(screen.getByRole('button', { name: '查看连接器 告警中心' }))
    const alertsSheet = await screen.findByRole('dialog')
    await user.click(within(alertsSheet).getByRole('button', { name: '测试连接' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/connectors/mcp_alerts/test')).toBe(true))
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith('连接失败：服务器返回 401 Unauthorized'))
    expect(await within(alertsSheet).findByText('连接成功后才能发现工具')).toBeInTheDocument()
  })

  it('测试连接后展示延迟、工具数与 schema 变化警告（工具名纯文本）', async () => {
    const user = userEvent.setup()
    const { wrap } = setup()
    testHealth = {
      status: 'connected',
      error: null,
      checked_at: now,
      latency_ms: 87,
      tools_count: 5,
      added: ['search_records', 'read_record'],
      removed: ['removed_lookup'],
      changed: ['create_record', '<img src=x onerror="alert(1)">'],
      truncated: true,
    }
    render(wrap(<ConnectorsPanel />))
    await screen.findByText('内部工单')

    await user.click(screen.getByRole('button', { name: '查看连接器 内部工单' }))
    const sheet = await screen.findByRole('dialog')
    await user.click(within(sheet).getByRole('button', { name: '测试连接' }))

    expect(await within(sheet).findByText(/健康检查：连接正常/)).toBeInTheDocument()
    expect(within(sheet).getByText(/延迟 87 ms · 发现 5 个工具/)).toBeInTheDocument()
    expect(within(sheet).getByText('工具定义已变化')).toBeInTheDocument()
    expect(
      within(sheet).getByText('工具白名单（allowlist）与 Bot 授权不会自动变更，请复核后再交给 Bot 使用。'),
    ).toBeInTheDocument()
    expect(within(sheet).getByText('search_records、read_record')).toBeInTheDocument()
    expect(within(sheet).getByText('removed_lookup')).toBeInTheDocument()
    const addedLine = within(sheet).getByText('search_records、read_record').closest('[data-slot="trace-line"]')
    expect(addedLine).toHaveAttribute('data-change', 'added')
    expect(
      within(sheet).getByText('removed_lookup').closest('[data-slot="trace-line"]'),
    ).toHaveAttribute('data-change', 'removed')
    expect(sheet.querySelector('[data-slot="trace"][aria-label="工具定义变化"]')).not.toBeNull()
    // 工具名按文本渲染：尖括号内容仍然是可见文本，不会被当成 HTML。
    expect(within(sheet).getByText(/<img src=x onerror/)).toBeInTheDocument()
    expect(sheet.querySelector('img')).toBeNull()
    expect(within(sheet).getByText('变化较多，每类仅显示前 100 个工具名。')).toBeInTheDocument()
  })

  it('测试失败时在健康面板显示安全文案与延迟', async () => {
    const user = userEvent.setup()
    const { wrap } = setup()
    testHealth = {
      status: 'error',
      error: '连接失败：HTTP 401',
      checked_at: now,
      latency_ms: 12,
      tools_count: 0,
      added: [],
      removed: [],
      changed: [],
      truncated: false,
    }
    render(wrap(<ConnectorsPanel />))
    await screen.findByText('告警中心')

    await user.click(screen.getByRole('button', { name: '查看连接器 告警中心' }))
    const sheet = await screen.findByRole('dialog')
    await user.click(within(sheet).getByRole('button', { name: '测试连接' }))

    expect(await within(sheet).findByText('连接失败：HTTP 401')).toBeInTheDocument()
    expect(within(sheet).getByText(/健康检查：连接失败/)).toBeInTheDocument()
    expect(within(sheet).getByText(/延迟 12 ms/)).toBeInTheDocument()
    expect(within(sheet).queryByText('工具定义已变化')).toBeNull()
    expect(within(sheet).queryByText(/mock-secret-body/)).toBeNull()
    expect(within(sheet).queryByText(/super-secret/)).toBeNull()
  })

  it('旧后端测试响应没有 health 时不显示健康面板也不报错', async () => {
    const user = userEvent.setup()
    const { wrap } = setup()
    render(wrap(<ConnectorsPanel />))
    await screen.findByText('内部工单')

    await user.click(screen.getByRole('button', { name: '查看连接器 内部工单' }))
    const sheet = await screen.findByRole('dialog')
    await user.click(within(sheet).getByRole('button', { name: '测试连接' }))

    await waitFor(() => expect(toast.success).toHaveBeenCalledWith('连接成功，已发现 5 个工具'))
    expect(sheet.querySelector('[aria-label="最近一次健康检查"]')).toBeNull()
    expect(within(sheet).queryByText(/健康检查：/)).toBeNull()
    expect(within(sheet).queryByText('工具定义已变化')).toBeNull()
  })

  it('删除需要确认并从列表移除', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<ConnectorsPanel />))
    await screen.findByText('GitHub 仓库')

    await user.click(screen.getByRole('button', { name: '查看连接器 GitHub 仓库' }))
    const sheet = await screen.findByRole('dialog')
    await within(sheet).findByText('list_repositories')
    await user.click(within(sheet).getByRole('button', { name: '删除连接器 GitHub 仓库' }))

    const confirmDialog = await screen.findByRole('dialog', { name: /删除连接器「GitHub 仓库」/ })
    expect(within(confirmDialog).getByText(/Bot 立即失去该连接器，无法撤销/)).toBeInTheDocument()
    await user.click(within(confirmDialog).getByRole('button', { name: '删除连接器' }))

    await waitFor(() => expect(fake.calls.some((call) => call.method === 'DELETE' && call.path === '/connectors/mcp_github')).toBe(true))
    await waitFor(() => expect(screen.queryByText('GitHub 仓库')).toBeNull())
  })

  it('空状态给出添加入口', async () => {
    const user = userEvent.setup()
    const { wrap } = setup([])
    render(wrap(<ConnectorsPanel />))
    expect(await screen.findByText('还没有连接器')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '添加第一个连接器' }))
    expect(await screen.findByRole('dialog')).toBeInTheDocument()
  })

  it('后端未实现时显示连接器服务尚未启用而不是原始报错', async () => {
    const fake = makeFakeAgentApi({ handlers: {
      '/connectors': () => { throw new ApiError({ kind: 'http', status: 404, code: 'not_found', message: 'endpoint /connectors not found' }) },
    } })
    env.services = { status: 'authed', api: fake.api, runs: {} }
    const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
    render(
      <QueryClientProvider client={client}>
        <MemoryRouter><ConnectorsPanel /></MemoryRouter>
      </QueryClientProvider>,
    )

    expect(await screen.findByText('连接器服务尚未启用')).toBeInTheDocument()
    expect(screen.queryByText(/not found/)).toBeNull()
    expect(screen.getByRole('button', { name: '重试' })).toBeInTheDocument()
  })
})
