/* F-09 环境页 v2：扫描三态、归属分组、纳管/释放、未安装折叠与写入边界。
 * 接口全部用假实现；纳管/释放只作用于假 nginx 快照。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { canFixInclude, componentFileLinks, filesHref } from '@/lib/env'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
  reauth: { ask: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { EnvPage } from './index'

/* ---------------- 夹具 ---------------- */

function absent(kind: string, label: string): Record<string, unknown> {
  return {
    kind,
    label,
    present: false,
    running: null,
    version: null,
    config_root: null,
    main_config: null,
    site_dir: null,
    managed: false,
    summary: '未安装 ' + label,
    items: [],
    notes: [],
    zaobot_paths: [],
    can: [],
    cannot: [],
  }
}

const NGINX = {
  kind: 'nginx',
  label: 'Nginx',
  present: true,
  running: true,
  version: 'nginx/1.24.0-smoke',
  config_root: '/tmp/zaobot-smoke-ngx',
  main_config: '/tmp/zaobot-smoke-ngx/nginx.conf',
  site_dir: '/tmp/zaobot-smoke-ngx/conf.d',
  managed: false,
  summary: '宿主管理，0 个已启用站点',
  items: [
    { name: 'site-a.test', detail: 'listen 8080', status: 'running' },
    { name: 'site-b.test', detail: 'disabled', status: 'disabled' },
  ],
  notes: [
    '站点清单目录：/tmp/zaobot-smoke-ngx/conf.d（来自 include）',
    '这台机器上的 nginx 是宿主自己装的。面板默认不接管——纳管需要你点一下。',
  ],
  zaobot_paths: [],
  can: ['读配置与站点清单（只读）', '读 access / error 日志'],
  cannot: ['新建或修改站点配置', '启用/停用已有站点', '改 fpm 池配置'],
}

const MYSQL = {
  ...absent('mysql', 'MariaDB'),
  present: true,
  running: null,
  version: 'MariaDB 10.11.6',
  config_root: '/etc/mysql',
  summary: '宿主管理，2 个数据库',
  items: [{ name: 'app', detail: 'utf8mb4', status: 'enabled' }],
  notes: [],
  can: ['查看版本、socket、配置位置（只读）'],
  cannot: ['建库、建用户、改权限', '执行任意 SQL'],
}

const DOCKER = {
  ...absent('docker', 'Docker'),
  present: true,
  running: false,
  version: '27.3.1',
  config_root: '/etc/docker',
  summary: '宿主管理，5 个容器',
  items: [],
  notes: [],
  can: ['看容器列表（只读）'],
  cannot: ['启停容器（需走剧本）'],
}

function snapshot(overrides: Record<string, unknown> = {}) {
  return {
    scanned_at: 1795092711,
    hostname: 'demo-host',
    distro: 'Debian GNU/Linux 13 (trixie)',
    init: 'systemd',
    kernel: '6.12.111+deb13-amd64',
    pending: false,
    boundary: {
      writable: [],
      blocked: ['/etc/docker', '/etc/mysql/my.cnf', '/tmp/zaobot-smoke-ngx'],
    },
    components: [
      NGINX,
      MYSQL,
      DOCKER,
      absent('apache2', 'Apache'),
      absent('php', 'PHP'),
      absent('postgres', 'PostgreSQL'),
      absent('certbot', "证书（Let's Encrypt）"),
    ],
    ...overrides,
  }
}

const HOST = snapshot()
const ADOPTED = snapshot({
  boundary: { writable: ['/tmp/zaobot-smoke-ngx/conf.d/00-zaobot.conf', '/tmp/zaobot-smoke/nginx'], blocked: ['/etc/docker'] },
  components: [
    { ...NGINX, managed: true, zaobot_paths: ['/tmp/zaobot-smoke/nginx'] },
    MYSQL,
    DOCKER,
    absent('apache2', 'Apache'),
    absent('php', 'PHP'),
    absent('postgres', 'PostgreSQL'),
    absent('certbot', "证书（Let's Encrypt）"),
  ],
})

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST' | 'PUT' | 'DELETE'
  path: string
  body?: Record<string, unknown>
  options?: Record<string, unknown>
}
type Handler = (call: Call) => unknown

function makeApi(handlers: Record<string, Handler>) {
  const calls: Call[] = []
  function invoke(call: Call): Promise<unknown> {
    const handler = handlers[call.method + ' ' + call.path]
    if (!handler) {
      return Promise.reject(new ApiError({ kind: 'http', status: 404, message: '没有处理 ' + call.method + ' ' + call.path }))
    }
    try {
      return Promise.resolve(handler(call))
    } catch (error) {
      return Promise.reject(error)
    }
  }
  const api = {
    get: (path: string, options?: Record<string, unknown>) => {
      const call: Call = { method: 'GET', path, options }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, body?: Record<string, unknown>, options?: Record<string, unknown>) => {
      const call: Call = { method: 'POST', path, body, options }
      calls.push(call)
      return invoke(call)
    },
    put: (path: string, body?: Record<string, unknown>) => {
      const call: Call = { method: 'PUT', path, body }
      calls.push(call)
      return invoke(call)
    },
    del: (path: string, body?: Record<string, unknown>) => {
      const call: Call = { method: 'DELETE', path, body }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function setup(overrides: Record<string, Handler> = {}) {
  const handlers: Record<string, Handler> = {
    'GET /env': () => clone(HOST),
    'POST /env/scan': () => clone(HOST),
    'POST /env/adopt': () => clone(ADOPTED),
    'POST /env/release': () => clone(HOST),
    ...overrides,
  }
  const fake = makeApi(handlers)
  env.services = { status: 'authed', api: fake.api, reauth: env.reauth }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 }, mutations: { retry: 0 } },
  })
  function renderPage() {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={['/env']}>
          <Routes>
            <Route path="/env" element={<EnvPage />} />
            <Route path="*" element={<div />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage }
}

function callsTo(calls: Call[], method: Call['method'], path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

async function mountEnv(overrides: Record<string, Handler> = {}, readyText: string | RegExp = 'demo-host') {
  const fake = setup(overrides)
  fake.renderPage()
  await screen.findAllByText(readyText)
  return fake
}

function deferred() {
  let resolve!: (value: unknown) => void
  let reject!: (error: unknown) => void
  const promise = new Promise((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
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
  if (!HTMLElement.prototype.scrollIntoView) HTMLElement.prototype.scrollIntoView = vi.fn()
})

beforeEach(() => {
  env.toast.success.mockClear()
  env.toast.error.mockClear()
  env.reauth.ask.mockReset()
})

afterEach(() => {
  vi.useRealTimers()
})

/* ============================================================
 * 渲染
 * ============================================================ */

describe('环境页渲染', () => {
  it('首屏一次 GET /env，主机、边界与三张已安装组件卡片', async () => {
    const fake = await mountEnv()
    expect(callsTo(fake.calls, 'GET', '/env')).toHaveLength(1)
    expect(screen.getByRole('heading', { level: 1, name: '环境' })).toBeInTheDocument()
    expect(screen.getByText('demo-host')).toBeInTheDocument()
    expect(screen.getByText('Debian GNU/Linux 13 (trixie)')).toBeInTheDocument()
    expect(screen.getByText('6.12.111+deb13-amd64')).toBeInTheDocument()
    expect(screen.getByText('systemd')).toBeInTheDocument()
    expect(screen.getByText('可写')).toBeInTheDocument()
    expect(screen.getByText('禁区')).toBeInTheDocument()
    expect(screen.getByText('还没有 ZaoBot 拥有的路径。纳管之后会出现在这里。')).toBeInTheDocument()
    expect(screen.getAllByText('/etc/docker').length).toBeGreaterThan(0)
    expect(screen.getAllByText('未纳管').length).toBeGreaterThan(0)
    expect(screen.getByText('MariaDB')).toBeInTheDocument()
    expect(screen.getByText('Docker')).toBeInTheDocument()
    expect(screen.getByText('安装与管理在「软件市场」与 Docker 页')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: '去软件市场' })).toHaveAttribute('href', '/apps')
    expect(screen.getByRole('link', { name: '去 Docker 页' })).toHaveAttribute('href', '/containers')
  })

  it('已安装组件按归属分组：已纳管 1、未纳管 2', async () => {
    await mountEnv({ 'GET /env': () => clone(ADOPTED) })
    expect(screen.getByText('已纳管')).toBeInTheDocument()
    expect(screen.getByText('ZaoBot 纳管')).toBeInTheDocument()
    expect(screen.getByRole('region', { name: '已纳管' })).toBeInTheDocument()
    expect(screen.getByRole('region', { name: '未纳管' })).toBeInTheDocument()
    expect(screen.getByText('/tmp/zaobot-smoke/nginx')).toBeInTheDocument()
  })

  it('能力边界、说明与路径按卡片分组显示', async () => {
    await mountEnv()
    expect(screen.getAllByText('能做').length).toBeGreaterThan(0)
    expect(screen.getAllByText('不能做')).toHaveLength(3)
    expect(screen.getByText('改 fpm 池配置')).toBeInTheDocument()
    expect(screen.getByText('读配置与站点清单（只读）')).toBeInTheDocument()
    expect(screen.getByText(/站点清单目录：\/tmp\/zaobot-smoke-ngx\/conf.d/)).toBeInTheDocument()
    expect(screen.getByText('/tmp/zaobot-smoke-ngx/conf.d')).toBeInTheDocument()
    expect(screen.getByText('site-a.test')).toBeInTheDocument()
    expect(screen.getByText('site-b.test')).toBeInTheDocument()
  })

  it('只有已安装的 nginx 有纳管按钮', async () => {
    await mountEnv()
    expect(screen.getAllByRole('button', { name: '纳管' })).toHaveLength(1)
    expect(
      screen.getAllByText('面板不会自动改写该组件的配置；需要修改时可在文件页手动编辑。'),
    ).toHaveLength(2)
  })

  it('顶部说明：宿主配置不被自动重写，修改走文件页且有备份与再认证', async () => {
    await mountEnv()
    expect(
      screen.getByText(/宿主配置不会被面板自动重写；需要修改时走文件页，保存有备份和再认证/),
    ).toBeInTheDocument()
  })

  it('Nginx 与 Docker 卡片给出文件页直达入口', async () => {
    await mountEnv()
    expect(screen.getByRole('link', { name: '打开主配置' })).toHaveAttribute(
      'href',
      '/files?path=/tmp/zaobot-smoke-ngx&edit=/tmp/zaobot-smoke-ngx/nginx.conf',
    )
    expect(screen.getByRole('link', { name: '打开站点目录' })).toHaveAttribute(
      'href',
      '/files?path=/tmp/zaobot-smoke-ngx/conf.d',
    )
    expect(screen.getByRole('link', { name: '打开 daemon.json' })).toHaveAttribute(
      'href',
      '/files?path=/etc/docker&edit=/etc/docker/daemon.json',
    )
    expect(screen.getByRole('link', { name: '打开 Docker 配置目录' })).toHaveAttribute(
      'href',
      '/files?path=/etc/docker',
    )
  })

  it('没有 main_config / site_dir 时不显示 Nginx 文件入口', async () => {
    const data = clone(HOST)
    const nginx = data.components[0] as Record<string, unknown>
    nginx.main_config = null
    nginx.site_dir = null
    await mountEnv({ 'GET /env': () => data })
    expect(screen.queryByRole('link', { name: '打开主配置' })).toBeNull()
    expect(screen.queryByRole('link', { name: '打开站点目录' })).toBeNull()
    expect(screen.getByRole('link', { name: '打开 daemon.json' })).toBeInTheDocument()
  })

  it('入口 URL 纯函数：只接受绝对路径，其他组件没有入口', () => {
    expect(componentFileLinks({ kind: 'nginx', main_config: null, site_dir: null })).toEqual([])
    expect(componentFileLinks({ kind: 'nginx', main_config: 'etc/nginx/nginx.conf' })).toEqual([])
    expect(componentFileLinks({ kind: 'mysql', main_config: '/etc/mysql/my.cnf' })).toEqual([])
    expect(componentFileLinks(null)).toEqual([])
    expect(filesHref('/etc/nginx')).toBe('/files?path=/etc/nginx')
    expect(filesHref('/etc/nginx', 'relative.conf')).toBe('/files?path=/etc/nginx')
    expect(filesHref('/etc/nginx', '/etc/nginx/nginx.conf')).toBe(
      '/files?path=/etc/nginx&edit=/etc/nginx/nginx.conf',
    )
  })

  it('未安装组件折叠：点开后显示每个组件的说明', async () => {
    await mountEnv()
    expect(screen.queryByText('未安装 Apache')).toBeNull()
    await userEvent.setup().click(screen.getByRole('button', { name: '未安装（4）' }))
    expect(screen.getByText('未安装 Apache')).toBeInTheDocument()
    expect(screen.getByText('未安装 PHP')).toBeInTheDocument()
    expect(screen.getByText('未安装 PostgreSQL')).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '未安装（4）' }))
    expect(screen.queryByText('未安装 Apache')).toBeNull()
  })

  it('条目最多 12 条，超出给「…还有 1 条」', async () => {
    const data = clone(HOST)
    const nginx = data.components[0] as unknown as { items: Array<Record<string, string>> }
    nginx.items = Array.from({ length: 13 }).map((_, index) => ({
      name: 'svc-' + index,
      detail: 'detail',
      status: index === 0 ? 'running' : index === 1 ? 'stopped' : 'unknown',
    }))
    await mountEnv({ 'GET /env': () => data })
    expect(screen.getByText('…还有 1 条')).toBeInTheDocument()
    expect(screen.getByText('运行')).toBeInTheDocument()
    expect(screen.getByText('停止')).toBeInTheDocument()
  })

  it('空机器：全部未安装时显示 Empty 与 v1 文案', async () => {
    await mountEnv(
      { 'GET /env': () => snapshot({ components: [absent('apache2', 'Apache'), absent('php', 'PHP')] }) },
      '这台机器还没有装任何被面板识别的服务。',
    )
    expect(screen.getByText('这台机器还没有装任何被面板识别的服务。')).toBeInTheDocument()
    expect(screen.getByText(/面板会以「全新安装」的方式接管/)).toBeInTheDocument()
    expect(screen.getByText('未安装（2）')).toBeInTheDocument()
  })

  it('XSS：主机、组件名、说明与条目都按文字渲染', async () => {
    const payload = '<img src=x onerror=alert(1)>'
    const data = clone(HOST)
    ;(data as Record<string, unknown>).hostname = payload
    const nginx = data.components[0] as Record<string, unknown>
    nginx.label = payload
    nginx.summary = payload
    nginx.notes = [payload]
    nginx.can = [payload]
    nginx.items = [{ name: payload, detail: payload, status: payload }]
    await mountEnv({ 'GET /env': () => data }, payload)
    expect(document.querySelectorAll('img')).toHaveLength(0)
    expect(screen.getAllByText(payload).length).toBeGreaterThan(0)
  })
})

/* ============================================================
 * 扫描三态
 * ============================================================ */

describe('环境扫描', () => {
  it('pending：信息说明 + 骨架，完成后显示组件', async () => {
    const pending = snapshot({ pending: true, components: [] })
    let ready = false
    const fake = setup({ 'GET /env': () => clone(ready ? HOST : pending) })
    fake.renderPage()
    await screen.findByText('正在探测这台机器（只读）')
    expect(screen.getByText(/写入边界尚未确定/)).toBeInTheDocument()
    expect(screen.getByRole('status', { name: '环境探测中' })).toBeInTheDocument()
    expect(screen.queryByText('Nginx')).toBeNull()

    ready = true
    const before = callsTo(fake.calls, 'GET', '/env').length
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/env').length).toBeGreaterThan(before), { timeout: 5000 })
    await screen.findByText('Nginx', undefined, { timeout: 4000 })
    expect(screen.queryByText('正在探测这台机器（只读）')).toBeNull()
  })

  it('重新扫描：长组请求期间保留旧数据，副标题说明扫描中，成功后替换与 toast', async () => {
    const pending = deferred()
    const fake = await mountEnv({ 'POST /env/scan': () => pending.promise })
    await userEvent.setup().click(screen.getByRole('button', { name: '重新扫描' }))
    expect(callsTo(fake.calls, 'POST', '/env/scan')).toHaveLength(1)
    expect(screen.getByText('正在扫描：读配置、问版本、看服务状态…')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /扫描中…/ })).toBeDisabled()
    expect(screen.getByText('Nginx')).toBeInTheDocument()
    expect(fake.calls.find((call) => call.path === '/env/scan')?.options).toEqual({ timeoutMs: 0 })

    await act(async () => { pending.resolve(clone(ADOPTED)) })
    await waitFor(() => expect(screen.getByText('ZaoBot 纳管')).toBeInTheDocument())
    expect(screen.getByText('面板启动时自动扫描并接管 nginx；这里查看归属与自动接管结果')).toBeInTheDocument()
    expect(env.toast.success).toHaveBeenCalledWith('扫描完成：发现 3 个组件（已纳管 1 个）')
  })

  it('重新扫描连点两次只发一个请求', async () => {
    const pending = deferred()
    const fake = await mountEnv({ 'POST /env/scan': () => pending.promise })
    const button = screen.getByRole('button', { name: '重新扫描' })
    fireEvent.click(button)
    fireEvent.click(button)
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/env/scan')).toHaveLength(1))
    await act(async () => { pending.resolve(clone(HOST)) })
    await waitFor(() => expect(screen.getByRole('button', { name: '重新扫描' })).toBeEnabled())
  })

  it('扫描失败：Banner 原文、旧数据保留、可重试成功', async () => {
    let attempts = 0
    const fake = await mountEnv({
      'POST /env/scan': () => {
        attempts += 1
        if (attempts === 1) throw new ApiError({ kind: 'http', status: 500, message: '扫描进程挂了', hint: '看面板日志' })
        return clone(ADOPTED)
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '重新扫描' }))
    await screen.findByText('扫描失败')
    expect(screen.getByText(/扫描进程挂了/)).toBeInTheDocument()
    expect(screen.getByText('Nginx')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '重试' }))
    await screen.findByText('ZaoBot 纳管')
    expect(callsTo(fake.calls, 'POST', '/env/scan')).toHaveLength(2)
  })

  it('首屏失败：就地错误 + 重试成功', async () => {
    let attempts = 0
    const fake = setup({
      'GET /env': () => {
        attempts += 1
        if (attempts === 1) throw new ApiError({ kind: 'http', status: 500, message: '探测失败', hint: '看面板日志' })
        return clone(HOST)
      },
    })
    fake.renderPage()
    await screen.findByText('环境信息加载失败')
    expect(screen.getByText(/看面板日志/)).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    await screen.findByText('Nginx')
    expect(callsTo(fake.calls, 'GET', '/env')).toHaveLength(2)
  })
})

/* ============================================================
 * 纳管与释放
 * ============================================================ */

describe('纳管与释放', () => {
  it('纳管确认：取消不发请求', async () => {
    const fake = await mountEnv()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '纳管' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getAllByText('纳管 Nginx').length).toBeGreaterThan(0)
    expect(within(dialog).getByText(/\/tmp\/zaobot-smoke-ngx\/conf.d\/00-zaobot.conf/)).toBeInTheDocument()
    expect(within(dialog).getByText(/物理隔离/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '取消' }))
    expect(callsTo(fake.calls, 'POST', '/env/adopt')).toHaveLength(0)
  })

  it('纳管成功：POST { kind }、直接替换数据、toast 与边界更新', async () => {
    const fake = await mountEnv()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '纳管' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '纳管' }))
    await screen.findByText('ZaoBot 纳管')
    const call = fake.calls.find((item) => item.path === '/env/adopt')
    expect(call?.body).toEqual({ kind: 'nginx' })
    expect(call?.options).toEqual({ timeoutMs: 0 })
    expect(env.toast.success).toHaveBeenCalledWith('Nginx 已纳管')
    expect(screen.getByText('/tmp/zaobot-smoke/nginx')).toBeInTheDocument()
    expect(env.toast.success).not.toHaveBeenCalledWith('已解除纳管，站点文件保留')
  })

  it('纳管连点两次只确认一次、只发一个请求', async () => {
    const fake = await mountEnv()
    const button = screen.getByRole('button', { name: '纳管' })
    fireEvent.click(button)
    fireEvent.click(button)
    const dialogs = screen.getAllByRole('dialog')
    expect(dialogs).toHaveLength(1)
    await userEvent.setup().click(within(dialogs[0]).getByRole('button', { name: '纳管' }))
    await screen.findByText('ZaoBot 纳管')
    expect(callsTo(fake.calls, 'POST', '/env/adopt')).toHaveLength(1)
  })

  it('纳管失败：多行原文留在卡片里，按钮恢复、数据不变', async () => {
    const message = 'nginx.conf 里没有 include conf.d/*.conf。\ninclude /tmp/zaobot-smoke-ngx/conf.d/*.conf;\n然后重新扫描再纳管。'
    const fake = await mountEnv({
      'POST /env/adopt': () => {
        throw new ApiError({ kind: 'http', status: 400, message, hint: '加完重新扫描' })
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '纳管' }))
    await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: '纳管' }))
    await screen.findByText('纳管失败')
    const alert = screen.getByText('纳管失败').closest('[role="alert"]') as HTMLElement
    const description = alert.querySelector('[data-slot="alert-description"]') as HTMLElement
    expect(description.textContent).toContain('include /tmp/zaobot-smoke-ngx/conf.d/*.conf;')
    expect(description.textContent).toContain('加完重新扫描')
    expect(description.className).toContain('whitespace-pre-wrap')
    expect(screen.queryByText('ZaoBot 纳管')).toBeNull()
    expect(screen.getAllByRole('button', { name: '纳管' })).toHaveLength(1)
    expect(env.toast.success).not.toHaveBeenCalled()
    expect(callsTo(fake.calls, 'POST', '/env/adopt')).toHaveLength(1)
  })

  it('释放：danger 确认、POST { kind }、toast 与归属回退', async () => {
    const fake = await mountEnv({ 'GET /env': () => clone(ADOPTED) })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '解除纳管' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getAllByText('解除对 Nginx 的纳管？').length).toBeGreaterThan(0)
    expect(within(dialog).getByText('已有的站点文件会保留，不会删任何东西。')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '解除纳管' }))
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已解除纳管，站点文件保留'))
    const call = fake.calls.find((item) => item.path === '/env/release')
    expect(call?.body).toEqual({ kind: 'nginx' })
    expect(screen.queryByText('ZaoBot 纳管')).toBeNull()
  })

  it('释放失败：Banner 标题是解除纳管失败', async () => {
    await mountEnv({
      'GET /env': () => clone(ADOPTED),
      'POST /env/release': () => {
        throw new ApiError({ kind: 'http', status: 500, message: '删除 include 失败' })
      },
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '解除纳管' }))
    await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: '解除纳管' }))
    await screen.findByText('解除纳管失败')
    expect(screen.getByText('删除 include 失败')).toBeInTheDocument()
    expect(screen.getByText('ZaoBot 纳管')).toBeInTheDocument()
  })
})

/* ============================================================
 * 纳管失败：自动补 include
 * ============================================================ */

const FIX_BUTTON = '自动添加 include 并纳管'
const INCLUDE_MESSAGE =
  'nginx.conf 里没有 include conf.d/*.conf。纳管依赖这一行——请先在 http 块里加上它，再重新纳管。'

function includeFailure() {
  return new ApiError({ kind: 'http', status: 400, message: INCLUDE_MESSAGE, hint: '加完重新扫描再纳管' })
}

async function adoptAndFail(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole('button', { name: '纳管' }))
  await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: '纳管' }))
  await screen.findByText('纳管失败')
}

describe('纳管自动补 include', () => {
  it('include 缺失失败：失败 Banner 出现「自动添加 include 并纳管」', async () => {
    await mountEnv({ 'POST /env/adopt': () => { throw includeFailure() } })
    const user = userEvent.setup()
    await adoptAndFail(user)
    expect(screen.getByText(/include conf\.d/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: FIX_BUTTON })).toBeInTheDocument()
  })

  it('自动修复取消：密码框取消后不发请求，Banner 与按钮保留', async () => {
    const fake = await mountEnv({ 'POST /env/adopt': () => { throw includeFailure() } })
    const user = userEvent.setup()
    await adoptAndFail(user)

    env.reauth.ask.mockResolvedValueOnce(null)
    await user.click(screen.getByRole('button', { name: FIX_BUTTON }))
    await waitFor(() => expect(env.reauth.ask).toHaveBeenCalledTimes(1))
    expect(env.reauth.ask).toHaveBeenCalledWith({
      title: '添加 Nginx include',
      description: '将备份 nginx.conf 并在 http 块中加入 conf.d include，然后执行 nginx -t；失败会自动还原。',
    })
    expect(callsTo(fake.calls, 'POST', '/env/adopt')).toHaveLength(1)
    expect(screen.getByText('纳管失败')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: FIX_BUTTON })).toBeInTheDocument()
  })

  it('自动修复确认：POST { kind, fix_include, password }，成功后刷新快照并清除 Banner', async () => {
    let attempts = 0
    const fake = await mountEnv({
      'POST /env/adopt': () => {
        attempts += 1
        if (attempts === 1) throw includeFailure()
        return clone(ADOPTED)
      },
    })
    const user = userEvent.setup()
    await adoptAndFail(user)

    env.reauth.ask.mockResolvedValueOnce('pw-secret-123')
    await user.click(screen.getByRole('button', { name: FIX_BUTTON }))

    await screen.findByText('ZaoBot 纳管')
    const adopts = callsTo(fake.calls, 'POST', '/env/adopt')
    expect(adopts).toHaveLength(2)
    expect(adopts[0].body).toEqual({ kind: 'nginx' })
    expect(adopts[1].body).toEqual({ kind: 'nginx', fix_include: true, password: 'pw-secret-123' })
    expect(adopts[1].options).toEqual({ timeoutMs: 0 })
    expect(env.toast.success).toHaveBeenCalledWith('Nginx 已纳管')
    expect(screen.queryByText('纳管失败')).toBeNull()
    expect(screen.queryByRole('button', { name: FIX_BUTTON })).toBeNull()
    /* 密码只进请求，不落页面。 */
    expect(document.body.textContent).not.toContain('pw-secret-123')
    expect(callsTo(fake.calls, 'GET', '/env')).toHaveLength(1)
  })

  it('自动修复失败：同一个 Banner 换成新错误（多行保留），修复按钮消失', async () => {
    const fixMessage = 'nginx -t 失败：\nnginx: [emerg] unknown directive "server"\n已还原 nginx.conf。'
    let attempts = 0
    const fake = await mountEnv({
      'POST /env/adopt': () => {
        attempts += 1
        if (attempts === 1) throw includeFailure()
        throw new ApiError({ kind: 'http', status: 400, message: fixMessage })
      },
    })
    const user = userEvent.setup()
    await adoptAndFail(user)

    env.reauth.ask.mockResolvedValueOnce('pw-secret-123')
    await user.click(screen.getByRole('button', { name: FIX_BUTTON }))

    await waitFor(() => expect(screen.getByText(/已还原 nginx\.conf/)).toBeInTheDocument())
    const alert = screen.getByText('纳管失败').closest('[role="alert"]') as HTMLElement
    const description = alert.querySelector('[data-slot="alert-description"]') as HTMLElement
    expect(description.textContent).toContain('nginx -t 失败：')
    expect(description.textContent).toContain('已还原 nginx.conf。')
    expect(description.className).toContain('whitespace-pre-wrap')
    expect(screen.queryByText(/没有 include conf\.d/)).toBeNull()
    expect(screen.queryByRole('button', { name: FIX_BUTTON })).toBeNull()
    expect(callsTo(fake.calls, 'POST', '/env/adopt')).toHaveLength(2)
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('非 include 失败不显示修复按钮；非 nginx 组件同样文案也不提供', async () => {
    await mountEnv({
      'POST /env/adopt': () => {
        throw new ApiError({ kind: 'http', status: 500, message: '写入权限不足\n请检查目录权限' })
      },
    })
    const user = userEvent.setup()
    await adoptAndFail(user)
    expect(screen.getByText(/请检查目录权限/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: FIX_BUTTON })).toBeNull()

    expect(canFixInclude({ kind: 'mysql', managed: false }, { action: 'adopt', error: includeFailure() })).toBe(false)
    expect(canFixInclude({ kind: 'nginx', managed: true }, { action: 'adopt', error: includeFailure() })).toBe(false)
    expect(canFixInclude({ kind: 'nginx', managed: false }, { action: 'release', error: includeFailure() })).toBe(false)
    expect(canFixInclude({ kind: 'nginx', managed: false }, { action: 'adopt', error: includeFailure() })).toBe(true)
  })
})