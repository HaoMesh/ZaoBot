import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { makeFakeAgentApi, type FakeCall, type FakeHandler } from '@/test/agent-fixtures'
import type {
  Computer,
  ComputerInput,
} from '@/lib/agent/computers'
import type {
  ConnectorDetail,
  ConnectorStatus,
  ConnectorTool,
} from '@/lib/agent/connectors'

const env = vi.hoisted(() => ({ services: null as unknown }))
const viewerMock = vi.hoisted(() => ({
  ids: [] as string[],
  onClose: null as (() => void) | null,
}))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: { success: vi.fn(), error: vi.fn() }, Toaster: () => null }))
vi.mock('./computer-viewer', () => ({
  ComputerViewer: ({ id, onClose }: { id: string; onClose: () => void }) => {
    viewerMock.ids.push(id)
    viewerMock.onClose = onClose
    return <div data-testid="computer-viewer">查看器 {id}</div>
  },
}))

import { ComputerPanel } from './computer'
import { toast } from '@/lib/toast'

const now = Math.floor(Date.now() / 1000)
const viewerPassword = 'vnc-secret'

const browserTools: ConnectorTool[] = [
  { name: 'browser_open', description: '打开白名单页面。', read_only: true, allowed: true },
  { name: 'browser_read', description: '读取页面文本。', read_only: true, allowed: true },
  { name: 'browser_click', description: '点击页面元素。', read_only: false, allowed: false },
  { name: 'browser_type', description: '在输入框填写文字；风险注解缺失。', read_only: null, allowed: false },
]

const runningComputer: Computer = {
  id: 'pc_main',
  name: '主云电脑',
  bot_id: 'bot_default_1',
  session_id: null,
  runtime: 'process',
  status: 'running',
  display: ':121',
  mcp_port: 8801,
  vnc_port: 6081,
  connector_id: 'mcp_pc_main',
  allowed_hosts: 'example.com,*.example.org',
  memory_mb: 1024,
  cpus: 1,
  last_started_at: now - 3600,
  last_active_at: now - 120,
  last_error: null,
  created_at: now - 86400,
  updated_at: now - 120,
}

const stoppedComputer: Computer = {
  ...runningComputer,
  id: 'pc_stopped',
  name: '备用电脑',
  bot_id: null,
  status: 'stopped',
  connector_id: 'mcp_pc_stopped',
  allowed_hosts: '',
  memory_mb: null,
  cpus: null,
  last_started_at: null,
  last_active_at: null,
  created_at: now - 43200,
  updated_at: now - 43200,
}

const containerComputer: Computer = {
  ...runningComputer,
  id: 'pc_container',
  name: '容器电脑',
  bot_id: null,
  runtime: 'podman',
  connector_id: 'mcp_pc_container',
}

const stoppedContainerComputer: Computer = {
  ...containerComputer,
  id: 'pc_container_stopped',
  name: '容器备用',
  status: 'stopped',
  connector_id: 'mcp_pc_container_stopped',
  last_started_at: null,
  last_active_at: null,
}

const runtimeError = '云电脑运行时未就绪：缺少 zao-computer 用户或 workers/browser'
const runtimeHint = '请先创建 zao-computer 用户并安装 workers/browser，确认 systemd 可用。'
const podmanRuntimeHint = '请由管理员预装 rootless Podman、专用用户与浏览器镜像后重试。'

let store: Computer[] = []
let connectorStore: Record<string, ConnectorDetail> = {}
let startMode: 'running' | 'item-error' | 'http-runtime' = 'running'
let createError: Error | null = null
let created = 0

function cloneComputer(item: Computer): Computer {
  return { ...item }
}

function cloneConnector(item: ConnectorDetail): ConnectorDetail {
  return {
    ...item,
    tools: item.tools.map((tool) => ({ ...tool })),
    grants: item.grants.map((grant) => ({ ...grant })),
  }
}

function syncCounts(item: ConnectorDetail) {
  item.tools_count = item.tools.length
  item.allowed_count = item.tools.filter((tool) => tool.allowed).length
  item.grant_count = item.grants.filter((grant) => grant.enabled).length
}

function connectorFor(computer: Computer, status: ConnectorStatus = computer.status === 'running' ? 'connected' : 'untested'): ConnectorDetail {
  const tools = status === 'connected' ? browserTools.map((tool) => ({ ...tool })) : []
  const item: ConnectorDetail = {
    id: computer.connector_id ?? 'mcp_none',
    name: `云电脑 ${computer.name}`,
    endpoint: `http://127.0.0.1:${computer.mcp_port ?? 8800}/mcp`,
    enabled: status === 'connected',
    status,
    auth_mode: 'bearer',
    tools_count: tools.length,
    allowed_count: tools.filter((tool) => tool.allowed).length,
    grant_count: computer.bot_id ? 1 : 0,
    last_checked_at: status === 'connected' ? now - 60 : null,
    last_error: null,
    grants: computer.bot_id ? [{ bot_id: computer.bot_id, enabled: true }] : [],
    tools,
  }
  return item
}

function setup(initial: Computer[] = []) {
  store = initial.map(cloneComputer)
  connectorStore = {}
  startMode = 'running'
  createError = null
  created = 0
  const handlers: Record<string, FakeHandler | unknown> = {}

  function registerConnector(connectorId: string) {
    handlers['/connectors/' + connectorId] = (call: FakeCall) => {
      const item = connectorStore[connectorId]
      if (!item) {
        throw new ApiError({ kind: 'http', status: 404, code: 'connector_not_found', message: 'missing' })
      }
      if (call.method === 'GET') return { item: cloneConnector(item) }
      return {}
    }

    handlers['/connectors/' + connectorId + '/test'] = () => {
      const item = connectorStore[connectorId]
      if (!item) {
        throw new ApiError({ kind: 'http', status: 404, code: 'connector_not_found', message: 'missing' })
      }
      item.status = 'connected'
      item.enabled = true
      item.last_checked_at = Math.floor(Date.now() / 1000)
      item.last_error = null
      if (!item.tools.length) item.tools = browserTools.map((tool) => ({ ...tool }))
      syncCounts(item)
      return { item: cloneConnector(item) }
    }

    for (const tool of browserTools) {
      handlers['/connectors/' + connectorId + '/tools/' + encodeURIComponent(tool.name)] = (call: FakeCall) => {
        const item = connectorStore[connectorId]
        const target = item?.tools.find((entry) => entry.name === tool.name)
        if (!item || !target) {
          throw new ApiError({ kind: 'http', status: 404, code: 'tool_not_found', message: 'missing' })
        }
        target.allowed = (call.body as { allowed?: boolean } | undefined)?.allowed === true
        syncCounts(item)
        return { item: cloneConnector(item) }
      }
    }

    for (const botId of ['bot_default_1', 'bot_site']) {
      handlers['/connectors/' + connectorId + '/grants/' + botId] = (call: FakeCall) => {
        const item = connectorStore[connectorId]
        if (!item) {
          throw new ApiError({ kind: 'http', status: 404, code: 'connector_not_found', message: 'missing' })
        }
        const enabled = (call.body as { enabled?: boolean } | undefined)?.enabled === true
        const grant = item.grants.find((entry) => entry.bot_id === botId)
        if (grant) grant.enabled = enabled
        else item.grants.push({ bot_id: botId, enabled })
        syncCounts(item)
        return { ok: true }
      }
    }
  }

  function registerComputer(computer: Computer) {
    const id = computer.id
    handlers['/computers/' + id] = (call: FakeCall) => {
      const item = store.find((entry) => entry.id === id)
      if (!item) {
        throw new ApiError({ kind: 'http', status: 404, code: 'computer_not_found', message: 'missing' })
      }
      if (call.method === 'GET') return { item: cloneComputer(item) }
      if (call.method === 'RAW') {
        const body = (call.body ?? {}) as Partial<ComputerInput>
        if (typeof body.name === 'string') item.name = body.name
        if ('bot_id' in body) item.bot_id = body.bot_id ?? null
        if (typeof body.allowed_hosts === 'string') item.allowed_hosts = body.allowed_hosts
        if ('memory_mb' in body) item.memory_mb = body.memory_mb ?? null
        if ('cpus' in body) item.cpus = body.cpus ?? null
        item.updated_at = Math.floor(Date.now() / 1000)
        return { item: cloneComputer(item) }
      }
      if (call.method === 'DELETE') {
        store = store.filter((entry) => entry.id !== id)
        if (item.connector_id) delete connectorStore[item.connector_id]
        return { ok: true }
      }
      return {}
    }

    handlers['/computers/' + id + '/start'] = () => {
      const item = store.find((entry) => entry.id === id)!
      if (startMode === 'http-runtime') {
        throw new ApiError({
          kind: 'http',
          status: 503,
          code: 'computer_runtime_unavailable',
          message: 'raw runtime path /opt/zao secret',
          hint: item.runtime === 'podman' ? podmanRuntimeHint : runtimeHint,
        })
      }
      if (startMode === 'item-error') {
        item.status = 'error'
        item.last_error = runtimeError
        item.updated_at = Math.floor(Date.now() / 1000)
        return { item: cloneComputer(item) }
      }
      item.status = 'running'
      item.last_error = null
      item.last_started_at = Math.floor(Date.now() / 1000)
      item.last_active_at = Math.floor(Date.now() / 1000)
      item.updated_at = Math.floor(Date.now() / 1000)
      if (item.connector_id) {
        const connector = connectorStore[item.connector_id]
        if (connector) {
          connector.enabled = true
          connector.status = 'untested'
        }
      }
      return { item: cloneComputer(item) }
    }

    handlers['/computers/' + id + '/stop'] = () => {
      const item = store.find((entry) => entry.id === id)!
      item.status = 'stopped'
      item.last_error = null
      item.updated_at = Math.floor(Date.now() / 1000)
      if (item.connector_id) {
        const connector = connectorStore[item.connector_id]
        if (connector) {
          connector.enabled = false
          connector.status = 'untested'
        }
      }
      return { item: cloneComputer(item) }
    }

    handlers['/computers/' + id + '/restart'] = () => {
      const item = store.find((entry) => entry.id === id)!
      item.status = 'running'
      item.last_error = null
      item.last_started_at = Math.floor(Date.now() / 1000)
      item.last_active_at = Math.floor(Date.now() / 1000)
      item.updated_at = Math.floor(Date.now() / 1000)
      if (item.connector_id) {
        const connector = connectorStore[item.connector_id]
        if (connector) {
          connector.enabled = true
          connector.status = 'untested'
        }
      }
      return { item: cloneComputer(item) }
    }

    handlers['/computers/' + id + '/viewer-password'] = () => ({ password: viewerPassword })
  }

  for (const computer of store) {
    if (computer.connector_id) {
      connectorStore[computer.connector_id] = connectorFor(computer)
      registerConnector(computer.connector_id)
    }
    registerComputer(computer)
  }

  handlers['/computers'] = (call: FakeCall) => {
    if (call.method === 'GET') return { items: store.map(cloneComputer) }
    if (call.method === 'POST') {
      if (createError) throw createError
      const body = call.body as ComputerInput
      created += 1
      const id = 'pc_new_' + created
      const item: Computer = {
        id,
        name: body.name,
        bot_id: body.bot_id ?? null,
        session_id: null,
        runtime: body.runtime ?? 'process',
        status: 'stopped',
        display: ':' + (120 + created),
        mcp_port: 8800 + created,
        vnc_port: 6080 + created,
        connector_id: 'mcp_' + id,
        allowed_hosts: body.allowed_hosts,
        memory_mb: body.memory_mb ?? null,
        cpus: body.cpus ?? null,
        last_started_at: null,
        last_active_at: null,
        last_error: null,
        created_at: Math.floor(Date.now() / 1000),
        updated_at: Math.floor(Date.now() / 1000),
      }
      store.push(item)
      connectorStore[item.connector_id!] = connectorFor(item, 'untested')
      registerConnector(item.connector_id!)
      registerComputer(item)
      return { item: cloneComputer(item) }
    }
    return {}
  }

  const fake = makeFakeAgentApi({ handlers })
  env.services = { status: 'authed', api: fake.api, runs: {} }
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  const wrap = (node: React.ReactNode, initialEntry = '/assistants/apps?tab=computer') => (
    <QueryClientProvider client={client}>
      <MemoryRouter initialEntries={[initialEntry]}>
        {node}
        <LocationProbe />
      </MemoryRouter>
    </QueryClientProvider>
  )
  return { fake, wrap }
}

function LocationProbe() {
  const location = useLocation()
  return <output data-testid="location">{location.pathname + location.search}</output>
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
  viewerMock.ids = []
  viewerMock.onClose = null
  vi.clearAllMocks()
})
afterEach(() => { cleanup(); vi.restoreAllMocks() })

describe('computer zaobot', () => {
  it('列出云电脑、绑定 Bot、状态、资源与最后活动', async () => {
    const { wrap } = setup([runningComputer, stoppedComputer])
    render(wrap(<ComputerPanel />))

    const main = (await screen.findByText('主云电脑')).closest('li')!
    expect(main).toHaveAttribute('data-computer-id', 'pc_main')
    expect(within(main).getByText('运行中')).toBeInTheDocument()
    expect(within(main).getByText('Bot：默认 Bot')).toBeInTheDocument()
    expect(within(main).getByText('进程')).toBeInTheDocument()
    expect(within(main).getByText(/1024 MB · 1 CPU/)).toBeInTheDocument()
    expect(within(main).getByText(/最后活动/)).toBeInTheDocument()
    expect(within(main).getByRole('button', { name: '停止云电脑 主云电脑' })).toBeInTheDocument()
    expect(within(main).getByRole('button', { name: '打开云电脑 主云电脑 的查看器' })).toBeInTheDocument()

    const stopped = screen.getByText('备用电脑').closest('li')!
    expect(within(stopped).getByText('已停止')).toBeInTheDocument()
    expect(within(stopped).getByText('未绑定')).toBeInTheDocument()
    expect(within(stopped).getByText(/默认资源/)).toBeInTheDocument()
    expect(within(stopped).getByRole('button', { name: '启动云电脑 备用电脑' })).toBeInTheDocument()
    expect(within(stopped).queryByRole('button', { name: /查看器/ })).toBeNull()
  })

  it('标注对话专用云电脑', async () => {
    const sessionComputer: Computer = {
      ...runningComputer,
      id: 'pc_session',
      name: '对话 · 检查磁盘',
      session_id: 's_0123456789ab',
      connector_id: 'mcp_pc_session',
    }
    const { wrap } = setup([sessionComputer])
    render(wrap(<ComputerPanel />))

    const row = (await screen.findByText('对话 · 检查磁盘')).closest('li')!
    expect(within(row).getByText('对话专用')).toBeInTheDocument()
  })

  it('空状态给出新建入口', async () => {
    const user = userEvent.setup()
    const { wrap } = setup([])
    render(wrap(<ComputerPanel />))

    expect(await screen.findByText('还没有云电脑')).toBeInTheDocument()
    expect(screen.getByText('还没有云电脑')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '新建第一台云电脑' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('heading', { name: '新建云电脑' })).toBeInTheDocument()
  })

  it('新建对话框校验资源范围，并按所选 Bot 与域名提交', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup([])
    render(wrap(<ComputerPanel />))
    await screen.findByText('还没有云电脑')

    await user.click(screen.getByRole('button', { name: '新建云电脑' }))
    const dialog = await screen.findByRole('dialog')

    const runtimeSelect = within(dialog).getByLabelText('运行时')
    expect(runtimeSelect).toHaveValue('process')
    expect(within(dialog).getByText(/独立低权限系统用户/)).toBeInTheDocument()

    await user.click(within(dialog).getByRole('button', { name: '创建云电脑' }))
    expect(within(dialog).getByText('请填写云电脑名称。')).toBeInTheDocument()

    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '工作电脑' } })
    await user.selectOptions(within(dialog).getByLabelText('绑定 Bot'), 'bot_site')
    fireEvent.change(within(dialog).getByLabelText('允许访问的域名'), {
      target: { value: 'example.com\n*.example.org' },
    })
    fireEvent.change(within(dialog).getByLabelText('内存（MB）'), { target: { value: '64' } })
    await user.click(within(dialog).getByRole('button', { name: '创建云电脑' }))
    expect(within(dialog).getByText(/内存需为 128–8192 之间的整数/)).toBeInTheDocument()
    expect(fake.calls.filter((call) => call.method === 'POST' && call.path === '/computers')).toHaveLength(0)

    fireEvent.change(within(dialog).getByLabelText('内存（MB）'), { target: { value: '2048' } })
    fireEvent.change(within(dialog).getByLabelText('CPU'), { target: { value: '2' } })
    await user.click(within(dialog).getByRole('button', { name: '创建云电脑' }))

    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    const post = fake.calls.find((call) => call.method === 'POST' && call.path === '/computers')
    expect(post?.body).toEqual({
      name: '工作电脑',
      bot_id: 'bot_site',
      runtime: 'process',
      allowed_hosts: 'example.com,*.example.org',
      memory_mb: 2048,
      cpus: 2,
    })
    expect(await screen.findByText('工作电脑')).toBeInTheDocument()
    expect(toast.success).toHaveBeenCalledWith('云电脑已创建')
  })

  it('运行时可在进程与容器之间切换，最终按所选值提交', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup([])
    render(wrap(<ComputerPanel />))
    await screen.findByText('还没有云电脑')

    await user.click(screen.getByRole('button', { name: '新建云电脑' }))
    const dialog = await screen.findByRole('dialog')
    const runtimeSelect = within(dialog).getByLabelText('运行时')
    expect(runtimeSelect).toHaveValue('process')

    await user.selectOptions(runtimeSelect, 'podman')
    expect(runtimeSelect).toHaveValue('podman')
    expect(within(dialog).getByText(/rootless Podman 容器内/)).toBeInTheDocument()
    expect(within(dialog).getByText(/启动前自动预检/)).toBeInTheDocument()

    await user.selectOptions(runtimeSelect, 'process')
    expect(runtimeSelect).toHaveValue('process')
    expect(within(dialog).getByText(/独立低权限系统用户/)).toBeInTheDocument()

    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '切换电脑' } })
    await user.click(within(dialog).getByRole('button', { name: '创建云电脑' }))

    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    const post = fake.calls.find((call) => call.method === 'POST' && call.path === '/computers')
    expect(post?.body).toEqual({ name: '切换电脑', runtime: 'process', allowed_hosts: '' })
  })

  it('选择容器运行时提交 podman，创建后列表显示容器', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup([])
    render(wrap(<ComputerPanel />))
    await screen.findByText('还没有云电脑')

    await user.click(screen.getByRole('button', { name: '新建云电脑' }))
    const dialog = await screen.findByRole('dialog')
    await user.selectOptions(within(dialog).getByLabelText('运行时'), 'podman')
    expect(within(dialog).getByText(/管理员预装/)).toBeInTheDocument()
    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '容器工作机' } })
    await user.click(within(dialog).getByRole('button', { name: '创建云电脑' }))

    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    const post = fake.calls.find((call) => call.method === 'POST' && call.path === '/computers')
    expect(post?.body).toMatchObject({ name: '容器工作机', runtime: 'podman' })
    const row = (await screen.findByText('容器工作机')).closest('li')!
    expect(within(row).getByText('容器')).toBeInTheDocument()
    expect(within(row).queryByText('进程')).toBeNull()
  })

  it('创建时后端返回运行时不可用，只显示安全 hint，不回显内部错误', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup([])
    createError = new ApiError({
      kind: 'http',
      status: 503,
      code: 'computer_runtime_unavailable',
      message: 'raw /opt/zao/image digest sha256:deadbeef',
      hint: podmanRuntimeHint,
    })
    render(wrap(<ComputerPanel />))
    await screen.findByText('还没有云电脑')

    await user.click(screen.getByRole('button', { name: '新建云电脑' }))
    const dialog = await screen.findByRole('dialog')
    await user.selectOptions(within(dialog).getByLabelText('运行时'), 'podman')
    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '容器工作机' } })
    await user.click(within(dialog).getByRole('button', { name: '创建云电脑' }))

    await waitFor(() => expect(fake.calls.some(
      (call) => call.method === 'POST' && call.path === '/computers',
    )).toBe(true))
    const alerts = await within(dialog).findAllByRole('alert')
    const alert = alerts.find((entry) => entry.textContent?.includes(podmanRuntimeHint))
    expect(alert).toBeDefined()
    expect(alert?.textContent ?? '').not.toMatch(/\/opt\/zao|sha256:deadbeef/)
  })

  it('列表与详情显示容器运行时，且不暴露镜像摘要或宿主路径', async () => {
    const user = userEvent.setup()
    const { wrap } = setup([containerComputer])
    render(wrap(<ComputerPanel />))

    const row = (await screen.findByText('容器电脑')).closest('li')!
    expect(within(row).getByText('容器')).toBeInTheDocument()
    expect(within(row).queryByText('进程')).toBeNull()

    await user.click(within(row).getByRole('button', { name: '查看云电脑 容器电脑' }))
    const sheet = await screen.findByRole('dialog')
    expect(await within(sheet).findByText('browser_open')).toBeInTheDocument()
    expect(within(sheet).getAllByText('容器').length).toBeGreaterThan(0)
    expect(within(sheet).getByText(/rootless Podman（管理员预装镜像，启动前自动预检）/)).toBeInTheDocument()
    expect(within(sheet).queryByText(/sha256:|digest=/i)).toBeNull()
    expect(within(sheet).queryByText(/\/var\/|\/opt\/|\/run\//)).toBeNull()
  })

  it('启动成功后自动测试连接器并刷新状态与工具', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup([stoppedComputer])
    render(wrap(<ComputerPanel />))

    const row = (await screen.findByText('备用电脑')).closest('li')!
    await user.click(within(row).getByRole('button', { name: '启动云电脑 备用电脑' }))

    await waitFor(() => expect(fake.calls.some(
      (call) => call.method === 'POST' && call.path === '/computers/pc_stopped/start',
    )).toBe(true))
    await waitFor(() => expect(fake.calls.some(
      (call) => call.method === 'POST' && call.path === '/connectors/mcp_pc_stopped/test',
    )).toBe(true))
    await waitFor(() => expect(toast.success).toHaveBeenCalledWith('云电脑已启动，连接器已发现 4 个工具'))
    await waitFor(() => {
      const updated = document.querySelector('[data-computer-id="pc_stopped"]') as HTMLElement
      expect(within(updated).getByText('运行中')).toBeInTheDocument()
    })
  })

  it('停止运行中的云电脑并刷新状态', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup([runningComputer])
    render(wrap(<ComputerPanel />))

    const row = (await screen.findByText('主云电脑')).closest('li')!
    await user.click(within(row).getByRole('button', { name: '停止云电脑 主云电脑' }))

    await waitFor(() => expect(fake.calls.some(
      (call) => call.method === 'POST' && call.path === '/computers/pc_main/stop',
    )).toBe(true))
    await waitFor(() => {
      const updated = document.querySelector('[data-computer-id="pc_main"]') as HTMLElement
      expect(within(updated).getByText('已停止')).toBeInTheDocument()
    })
    expect(toast.success).toHaveBeenCalledWith('云电脑已停止')
  })

  it('详情展示资源与白名单，可查看/复制密码并打开查看器', async () => {
    const user = userEvent.setup()
    if (!navigator.clipboard) {
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: { writeText: async () => {} },
      })
    }
    const writeText = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue(undefined)
    const openSpy = vi.spyOn(window, 'open').mockImplementation(() => null)
    const { fake, wrap } = setup([runningComputer])
    render(wrap(<ComputerPanel />))

    await screen.findByText('主云电脑')
    await user.click(screen.getByRole('button', { name: '查看云电脑 主云电脑' }))
    const sheet = await screen.findByRole('dialog')
    expect(await within(sheet).findByText('browser_open')).toBeInTheDocument()
    expect(within(sheet).getByText('example.com,*.example.org')).toBeInTheDocument()
    expect(within(sheet).getByText('1024 MB · 1 CPU')).toBeInTheDocument()
    expect(within(sheet).getAllByText(/绑定 Bot/).length).toBeGreaterThan(0)
    expect(within(sheet).getAllByText('默认 Bot').length).toBeGreaterThan(0)
    expect(within(sheet).queryByLabelText('查看器密码')).toBeNull()

    await user.click(within(sheet).getByRole('button', { name: '查看云电脑 主云电脑 的查看器密码' }))
    await waitFor(() => expect(fake.calls.some(
      (call) => call.method === 'GET' && call.path === '/computers/pc_main/viewer-password',
    )).toBe(true))
    const passwordField = await within(sheet).findByLabelText('查看器密码')
    expect(passwordField).toHaveValue(viewerPassword)

    await user.click(within(sheet).getByRole('button', { name: '复制查看器密码' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(viewerPassword))
    expect(toast.success).toHaveBeenCalledWith('查看器密码已复制')

    await user.click(within(sheet).getByRole('button', { name: '打开云电脑 主云电脑 的查看器' }))
    expect(openSpy).toHaveBeenCalledWith('/api/computers/pc_main/viewer', '_blank', 'noopener,noreferrer')
  })

  it('view 查询在列表之上渲染查看器，关闭后移除 view 并保留云电脑标签', async () => {
    const { wrap } = setup([runningComputer])
    render(wrap(<ComputerPanel />, '/assistants/apps?tab=computer&view=pc_main'))

    expect(await screen.findByTestId('computer-viewer')).toHaveTextContent('查看器 pc_main')
    expect(screen.getByTestId('location')).toHaveTextContent('tab=computer')
    expect(screen.getByTestId('location')).toHaveTextContent('view=pc_main')
    // 列表仍在覆盖层后面渲染。
    expect(await screen.findByText('主云电脑')).toBeInTheDocument()
    expect(viewerMock.ids[0]).toBe('pc_main')
    expect(viewerMock.ids.every((id) => id === 'pc_main')).toBe(true)

    act(() => viewerMock.onClose?.())
    await waitFor(() => {
      expect(screen.getByTestId('location')).not.toHaveTextContent('view=')
    })
    expect(screen.getByTestId('location')).toHaveTextContent('tab=computer')
    expect(screen.queryByTestId('computer-viewer')).toBeNull()
  })

  it('view 为空串时不渲染查看器', async () => {
    const { wrap } = setup([runningComputer])
    render(wrap(<ComputerPanel />, '/assistants/apps?tab=computer&view='))
    await screen.findByText('主云电脑')
    expect(screen.queryByTestId('computer-viewer')).toBeNull()
  })

  it('工具允许与 Bot 授权开关调用连接器 API', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup([runningComputer])
    render(wrap(<ComputerPanel />))

    await screen.findByText('主云电脑')
    await user.click(screen.getByRole('button', { name: '查看云电脑 主云电脑' }))
    const sheet = await screen.findByRole('dialog')
    await within(sheet).findByText('browser_open')

    const clickTool = within(sheet).getByRole('switch', { name: '允许工具 browser_click' })
    expect(clickTool).not.toBeChecked()
    const clickRow = clickTool.closest('li')
    expect(clickRow).not.toBeNull()
    expect(clickRow).toHaveAttribute('data-tool-name', 'browser_click')
    expect(clickRow).toHaveAttribute('data-risk', 'write')
    expect(clickRow).toHaveAttribute('data-allowed', 'false')
    await user.click(clickTool)
    await waitFor(() => expect(fake.calls.some(
      (call) => call.method === 'RAW' && call.path === '/connectors/mcp_pc_main/tools/browser_click',
    )).toBe(true))
    expect(fake.calls.find(
      (call) => call.method === 'RAW' && call.path === '/connectors/mcp_pc_main/tools/browser_click',
    )?.body).toEqual({ allowed: true })
    await waitFor(() => expect(within(sheet).getByRole('switch', { name: '允许工具 browser_click' })).toBeChecked())
    expect(within(sheet).getByRole('switch', { name: '允许工具 browser_click' }).closest('li'))
      .toHaveAttribute('data-allowed', 'true')
    expect(within(sheet).getAllByText('可写入/未知风险工具每次调用都需要在对话里批准').length).toBeGreaterThan(0)

    expect(within(sheet).getByRole('switch', { name: '授权云电脑 主云电脑 给 默认 Bot' })).toBeChecked()
    const grantSwitch = within(sheet).getByRole('switch', { name: '授权云电脑 主云电脑 给 网站助手' })
    expect(grantSwitch).not.toBeChecked()
    await user.click(grantSwitch)
    await waitFor(() => expect(fake.calls.some(
      (call) => call.method === 'RAW' && call.path === '/connectors/mcp_pc_main/grants/bot_site',
    )).toBe(true))
    expect(fake.calls.find(
      (call) => call.method === 'RAW' && call.path === '/connectors/mcp_pc_main/grants/bot_site',
    )?.body).toEqual({ enabled: true })
    await waitFor(() => expect(within(sheet).getByRole('switch', { name: '授权云电脑 主云电脑 给 网站助手' })).toBeChecked())
  })

  it('删除需要确认，运行中的电脑提示先停止', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup([runningComputer])
    render(wrap(<ComputerPanel />))

    await screen.findByText('主云电脑')
    await user.click(screen.getByRole('button', { name: '查看云电脑 主云电脑' }))
    const sheet = await screen.findByRole('dialog')
    await within(sheet).findByText('browser_open')
    await user.click(within(sheet).getByRole('button', { name: '删除云电脑 主云电脑' }))

    const confirmDialog = await screen.findByRole('dialog', { name: /删除云电脑「主云电脑」/ })
    expect(within(confirmDialog).getByText(/先停止/)).toBeInTheDocument()
    await user.click(within(confirmDialog).getByRole('button', { name: '删除云电脑' }))

    await waitFor(() => expect(fake.calls.some(
      (call) => call.method === 'DELETE' && call.path === '/computers/pc_main',
    )).toBe(true))
    await waitFor(() => expect(screen.queryByText('主云电脑')).toBeNull())
  })

  it('启动失败显示 last_error、hint 与服务器初始化说明，不伪造在线', async () => {
    const user = userEvent.setup()
    const { wrap } = setup([stoppedComputer])
    startMode = 'item-error'
    render(wrap(<ComputerPanel />))

    await screen.findByText('备用电脑')
    await user.click(screen.getByRole('button', { name: '启动云电脑 备用电脑' }))

    expect((await screen.findAllByText(runtimeError)).length).toBeGreaterThan(0)
    await waitFor(() => {
      const updated = document.querySelector('[data-computer-id="pc_stopped"]') as HTMLElement
      expect(within(updated).getByText('错误')).toBeInTheDocument()
    })
    await user.click(screen.getByRole('button', { name: /服务器初始化/ }))
    expect(await screen.findByText(/systemd-run/)).toBeInTheDocument()
    expect(screen.getByText(/完成初始化后重新启动即可/)).toBeInTheDocument()

    startMode = 'http-runtime'
    const row = screen.getByText('备用电脑').closest('li')!
    await user.click(within(row).getByRole('button', { name: '启动云电脑 备用电脑' }))
    expect(await screen.findByText(runtimeHint)).toBeInTheDocument()
    expect(toast.error).toHaveBeenCalledWith('服务器运行环境未就绪，暂时无法启动云电脑。')
    expect(screen.queryByText(/raw runtime path/)).toBeNull()
  })

  it('容器启动失败显示安全 hint 与容器初始化说明，不暴露镜像摘要或宿主路径', async () => {
    const user = userEvent.setup()
    const { wrap } = setup([stoppedContainerComputer])
    startMode = 'http-runtime'
    render(wrap(<ComputerPanel />))

    const row = (await screen.findByText('容器备用')).closest('li')!
    await user.click(within(row).getByRole('button', { name: '启动云电脑 容器备用' }))

    const hints = await screen.findAllByText(podmanRuntimeHint)
    expect(hints.length).toBeGreaterThan(0)
    expect(screen.queryByText(/raw runtime path/)).toBeNull()
    expect(toast.error).toHaveBeenCalledWith('服务器运行环境未就绪，暂时无法启动云电脑。')

    await user.click(screen.getByRole('button', { name: /服务器初始化/ }))
    expect(await screen.findByText(/由管理员安装 rootless Podman/)).toBeInTheDocument()
    expect(screen.getByText(/构建并预装浏览器桌面镜像/)).toBeInTheDocument()
    expect(screen.queryByText(/sha256:|digest=/i)).toBeNull()
    expect(screen.queryByText(/\/var\/|\/opt\/|\/run\//)).toBeNull()
  })

  it('375px 下结构可换行，不依赖固定宽度', async () => {
    const originalWidth = window.innerWidth
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 375 })
    try {
      const { wrap } = setup([runningComputer])
      const { container } = render(wrap(<ComputerPanel />))
      await screen.findByText('主云电脑')

      const root = container.firstElementChild as HTMLElement
      expect(root.className).toContain('min-w-0')
      expect(root.className).not.toMatch(/w-\[\d{3,}px\]/)
      expect(screen.getByRole('button', { name: '新建云电脑' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: '打开云电脑 主云电脑 的查看器' })).toBeInTheDocument()

      const row = screen.getByText('主云电脑').closest('li')!
      const grid = row.firstElementChild as HTMLElement
      expect(grid.className).toContain('max-[720px]:grid-cols-1')
      expect(grid.className).not.toMatch(/w-\[\d{3,}px\]/)

      const user = userEvent.setup()
      await user.click(screen.getByRole('button', { name: '新建云电脑' }))
      const dialog = await screen.findByRole('dialog')
      expect(within(dialog).getByLabelText('运行时')).toHaveValue('process')
      expect(dialog.className).toContain('w-full')
      expect(dialog.className).not.toMatch(/min-w-\[\d{3,}px\]/)
    } finally {
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: originalWidth })
    }
  })
})
