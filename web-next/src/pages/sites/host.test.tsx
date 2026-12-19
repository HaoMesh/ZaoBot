/* 宿主站点视图（工具型放开）：列表 / 扁平目录 / 启停确认与 POST / 编辑地址 /
 * ?view=host 切换。
 *
 * 与 sites.test.tsx 一样：接口全部用假实现，不连真实面板；确认框用真实组件，
 * 从而覆盖「先确认、再发请求」这条链路。 */

import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns } from '@/lib/runs'
import {
  hostSiteAction,
  hostSiteEditUrl,
  hostSiteStatus,
  type HostSite,
  type HostSitesResponse,
} from '@/lib/sites'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { HostSitesView } from './host'
import { SitesPage } from './index'

/* ---------------- 夹具 ---------------- */

const ENABLED: HostSite = {
  domain: 'live.example.com',
  config_path: '/etc/nginx/sites-available/live.example.com.conf',
  enabled_path: '/etc/nginx/sites-enabled/live.example.com.conf',
  enabled: true,
  enableable: false,
  disableable: true,
  bytes: 321,
  modified_at: 1_700_000_000,
  zaobot_managed: true,
  server_names: ['live.example.com', 'www.live.example.com'],
  root: '/var/www/live',
  listen: ['80', '[::]:80'],
}

const DISABLED: HostSite = {
  domain: 'off.example.com',
  config_path: '/etc/nginx/sites-available/off.example.com.conf',
  enabled_path: '/etc/nginx/sites-enabled/off.example.com.conf',
  enabled: false,
  enableable: true,
  disableable: false,
  bytes: 200,
  modified_at: 1_700_000_000,
  zaobot_managed: false,
  server_names: ['off.example.com'],
  root: '/var/www/off',
  listen: ['80'],
}

const REGULAR: HostSite = {
  domain: 'direct.example.com',
  config_path: '/etc/nginx/sites-enabled/direct.example.com.conf',
  enabled_path: '/etc/nginx/sites-enabled/direct.example.com.conf',
  enabled: true,
  enableable: false,
  disableable: false,
  bytes: 100,
  modified_at: 1_700_000_000,
  zaobot_managed: false,
  server_names: ['direct.example.com'],
  root: null,
  listen: ['80'],
}

/* 悬空软链：enabled 里的软链指向不存在的 available 文件。
 * 配置读不到（config_exists=false），但停用仍可用——停用只删软链不读文件。 */
const UNREADABLE: HostSite = {
  domain: 'ghost.example.com',
  config_path: '/etc/nginx/sites-enabled/ghost.example.com.conf',
  enabled_path: '/etc/nginx/sites-enabled/ghost.example.com.conf',
  enabled: true,
  enableable: false,
  disableable: true,
  config_exists: false,
  bytes: 0,
  modified_at: 0,
  zaobot_managed: false,
  server_names: [],
  root: null,
  listen: [],
}

const HOST: HostSitesResponse = {
  layout: 'debian',
  available_root: '/etc/nginx/sites-available',
  enabled_root: '/etc/nginx/sites-enabled',
  count: 3,
  items: [ENABLED, DISABLED, REGULAR],
  message: null,
}

const FLAT: HostSitesResponse = {
  layout: 'flat',
  available_root: '/www/server/zaobot/vhost/nginx',
  enabled_root: '/www/server/zaobot/vhost/nginx',
  count: 2,
  items: [
    { ...ENABLED, domain: 'a.example.com', enabled: true, enableable: false, disableable: false },
    { ...DISABLED, domain: 'b.example.com', enabled: true, enableable: false, disableable: false },
  ],
  message: null,
}

const EMPTY_SITES = {
  adopted: true,
  count: 0,
  has_root: true,
  items: [] as unknown[],
  root: '/var/lib/zaobot/nginx',
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST'
  path: string
  options?: { timeoutMs?: number }
}

type Handler = (call: Call) => unknown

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
  const api = {
    get: (path: string) => {
      const call: Call = { method: 'GET', path }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, _body?: unknown, options?: Call['options']) => {
      const call: Call = { method: 'POST', path, options }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /sites': () => clone(EMPTY_SITES),
    'GET /sites/host': () => clone(HOST),
    'POST /sites/host/live.example.com/disable': () => ({ ok: true, domain: 'live.example.com', enabled: false }),
    'POST /sites/host/off.example.com/enable': () => ({
      ok: true,
      domain: 'off.example.com',
      enabled: true,
      link: '/etc/nginx/sites-enabled/off.example.com.conf',
    }),
  }
}

function LocationProbe() {
  const location = useLocation()
  return <div data-testid="location">{location.pathname + location.search}</div>
}

function setup(overrides: Record<string, Handler> = {}, host: HostSitesResponse = HOST) {
  const fake = makeApi({
    ...baseHandlers(),
    'GET /sites/host': () => clone(host),
    ...overrides,
  })
  env.services = {
    status: 'authed',
    api: fake.api,
    runs: createRuns({ api: fake.api }),
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })

  function renderHost() {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={['/sites']}>
          <HostSitesView onBack={() => {}} />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }

  function renderPage(initial = '/sites') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <LocationProbe />
          <Routes>
            <Route path="/sites" element={<SitesPage />} />
            <Route path="/sites/:domain" element={<SitesPage />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }

  return { ...fake, renderHost, renderPage }
}

function callsTo(calls: Call[], method: 'GET' | 'POST', path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

async function rowFor(text: string): Promise<HTMLElement> {
  // 域名同时可能出现在「server_names」列里；取第一个能挂到表格行上的命中。
  const cells = await screen.findAllByText(text)
  for (const cell of cells) {
    const row = cell.closest('tr')
    if (row) return row as HTMLElement
  }
  throw new Error('找不到行：' + text)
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
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
})

beforeEach(() => {
  env.toast.success.mockClear()
  env.toast.error.mockClear()
})

/* ============================================================
 * 纯函数
 * ============================================================ */

describe('宿主站点纯函数', () => {
  it('启停判据用后端给的 enableable / disableable，不按 enabled 猜', () => {
    expect(hostSiteAction(ENABLED)).toBe('disable')
    expect(hostSiteAction(DISABLED)).toBe('enable')
    expect(hostSiteAction(REGULAR)).toBeNull()
    expect(hostSiteAction(null)).toBeNull()
  })

  it('扁平目录固定「默认加载」，其余按 enabled 分启用 / 未启用', () => {
    expect(hostSiteStatus(ENABLED, 'debian')).toBe('enabled')
    expect(hostSiteStatus(DISABLED, 'debian')).toBe('disabled')
    expect(hostSiteStatus(DISABLED, 'flat')).toBe('flat')
    expect(hostSiteStatus(ENABLED, undefined)).toBe('enabled')
  })

  it('编辑地址：path=父目录、edit=文件，两段都做 URL 编码', () => {
    expect(hostSiteEditUrl({ config_path: '/etc/nginx/sites-available/live.example.com.conf' })).toBe(
      '/files?path=%2Fetc%2Fnginx%2Fsites-available&edit=%2Fetc%2Fnginx%2Fsites-available%2Flive.example.com.conf',
    )
    expect(hostSiteEditUrl({ config_path: '/etc/nginx/sites-available/中文 站点.conf' })).toBe(
      '/files?path=%2Fetc%2Fnginx%2Fsites-available&edit=%2Fetc%2Fnginx%2Fsites-available%2F%E4%B8%AD%E6%96%87%20%E7%AB%99%E7%82%B9.conf',
    )
    expect(hostSiteEditUrl({ config_path: '' })).toBeNull()
    expect(hostSiteEditUrl(null)).toBeNull()
  })
})

/* ============================================================
 * 列表
 * ============================================================ */

describe('宿主站点列表', () => {
  it('渲染域名、server_names / root、状态、配置路径与面板生成标记', async () => {
    const fake = setup()
    fake.renderHost()

    await screen.findByText('live.example.com')
    expect(screen.getByText('www.live.example.com', { exact: false })).toBeInTheDocument()
    expect(screen.getByText('/var/www/live')).toBeInTheDocument()
    expect(
      screen.getByText('/etc/nginx/sites-available/live.example.com.conf'),
    ).toBeInTheDocument()
    expect(screen.getAllByText('已启用').length).toBeGreaterThanOrEqual(1)
    expect(screen.getByText('未启用')).toBeInTheDocument()
    expect(screen.getByText('面板生成')).toBeInTheDocument()
    expect(screen.getByText('普通文件，不能停用')).toBeInTheDocument()
    expect(screen.getByText('Debian：sites-available / sites-enabled')).toBeInTheDocument()
  })

  it('扁平目录：所有站「默认加载」，没有启用 / 停用按钮', async () => {
    const fake = setup({}, FLAT)
    fake.renderHost()

    await screen.findByText('a.example.com')
    expect(screen.getAllByText('默认加载')).toHaveLength(2)
    expect(screen.queryByRole('button', { name: '启用' })).toBeNull()
    expect(screen.queryByRole('button', { name: '停用' })).toBeNull()
    expect(screen.getAllByRole('link', { name: '编辑配置' })).toHaveLength(2)
  })

  it('message + 空列表：显示说明，不显示错误', async () => {
    const fake = setup(
      {},
      {
        layout: null,
        available_root: null,
        enabled_root: null,
        count: 0,
        items: [],
        message: '环境探测里没有 nginx：nginx 未安装，或探测还没完成。',
      },
    )
    fake.renderHost()

    expect(await screen.findByText(/环境探测里没有 nginx/)).toBeInTheDocument()
    expect(screen.getByText('宿主站点目录里没有站点')).toBeInTheDocument()
    expect(screen.queryByText('加载失败')).toBeNull()
  })
})

/* ============================================================
 * 配置不可读
 * ============================================================ */

describe('配置不可读', () => {
  const UNREADABLE_HOST: HostSitesResponse = {
    layout: 'debian',
    available_root: '/etc/nginx/sites-available',
    enabled_root: '/etc/nginx/sites-enabled',
    count: 1,
    items: [UNREADABLE],
    message: null,
  }

  it('config_exists=false：不显示编辑入口、显示徽标；停用悬空软链仍可用', async () => {
    const fake = setup(
      {
        'POST /sites/host/ghost.example.com/disable': () => ({
          ok: true,
          domain: 'ghost.example.com',
          enabled: false,
        }),
      },
      UNREADABLE_HOST,
    )
    fake.renderHost()
    const row = await rowFor('ghost.example.com')

    // 文件页对这条必然报错：编辑入口必须隐藏。
    expect(within(row).queryByRole('link', { name: '编辑配置' })).toBeNull()
    expect(within(row).getByText('配置不可读')).toBeInTheDocument()
    expect(within(row).getByTitle(/悬空软链/)).toBeInTheDocument()

    // 停用不读配置，只删 enabled 里的软链：悬空链接仍要能停用。
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '停用' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '停用' }))
    await waitFor(() =>
      expect(callsTo(fake.calls, 'POST', '/sites/host/ghost.example.com/disable')).toHaveLength(1),
    )
    expect(callsTo(fake.calls, 'GET', '/sites/host')).toHaveLength(2)
  })

  it('config_exists 缺省或 true：编辑入口照常显示，不出现「配置不可读」', async () => {
    const host: HostSitesResponse = {
      ...HOST,
      count: 2,
      // 旧接口没有 config_exists（JSON 序列化后字段消失）；true 是正常可读。
      items: [{ ...ENABLED, config_exists: undefined }, { ...DISABLED, config_exists: true }],
    }
    const fake = setup({}, host)
    fake.renderHost()

    const live = await rowFor('live.example.com')
    expect(within(live).getByRole('link', { name: '编辑配置' })).toBeInTheDocument()
    const off = await rowFor('off.example.com')
    expect(within(off).getByRole('link', { name: '编辑配置' })).toBeInTheDocument()
    expect(screen.queryByText('配置不可读')).toBeNull()
  })
})

/* ============================================================
 * 启用 / 停用
 * ============================================================ */

describe('宿主站点启用 / 停用', () => {
  it('启用：确认后 POST 到域名路径，成功后刷新列表', async () => {
    let gets = 0
    const fake = setup({
      'GET /sites/host': () => {
        gets += 1
        if (gets === 1) return clone({ ...HOST, count: 1, items: [DISABLED] })
        return clone({ ...HOST, count: 1, items: [{ ...DISABLED, enabled: true, enableable: false, disableable: true }] })
      },
    })
    fake.renderHost()
    const row = await rowFor('off.example.com')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '启用' }))

    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/systemctl reload nginx/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '启用' }))

    await waitFor(() =>
      expect(callsTo(fake.calls, 'POST', '/sites/host/off.example.com/enable')).toHaveLength(1),
    )
    // 启停是长组请求（nginx -t + reload 最多约 90s）：必须显式放宽超时。
    expect(callsTo(fake.calls, 'POST', '/sites/host/off.example.com/enable')[0].options).toEqual({
      timeoutMs: 120_000,
    })
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已启用 off.example.com'))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/sites/host')).toHaveLength(2))
    expect((await screen.findAllByText('已启用')).length).toBeGreaterThan(0)
  })

  it('取消确认：不发 POST、不刷新', async () => {
    const fake = setup()
    fake.renderHost()
    const row = await rowFor('off.example.com')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '启用' }))

    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '取消' }))

    expect(callsTo(fake.calls, 'POST', '/sites/host/off.example.com/enable')).toHaveLength(0)
    expect(callsTo(fake.calls, 'GET', '/sites/host')).toHaveLength(1)
  })

  it('停用失败：toast 带原因，保留原数据、不刷新', async () => {
    const fake = setup({
      'POST /sites/host/live.example.com/disable': () => {
        throw new ApiError({
          kind: 'http',
          status: 500,
          message: '服务器内部错误',
          hint: 'nginx 重载失败，已恢复原来的启用链接',
        })
      },
    })
    fake.renderHost()
    const row = await rowFor('live.example.com')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '停用' }))

    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '停用' }))

    await waitFor(() => expect(env.toast.error).toHaveBeenCalled())
    expect(callsTo(fake.calls, 'POST', '/sites/host/live.example.com/disable')).toHaveLength(1)
    const message = env.toast.error.mock.calls.map((args) => String(args[0])).join('|')
    expect(message).toContain('停用 live.example.com 失败')
    expect(message).toContain('已恢复原来的启用链接')
    // 4xx/5xx 是后端明确拒绝：不能写成「状态不确定」。
    expect(message).not.toContain('实际状态可能已改变')
    expect(callsTo(fake.calls, 'GET', '/sites/host')).toHaveLength(1)
    // 失败后行仍是操作前的「已启用 + 停用」，没有被本地乐观状态改掉。
    const still = await rowFor('live.example.com')
    expect(within(still).getByRole('button', { name: '停用' })).toBeInTheDocument()
  })

  /* 网络中断 / 超时没有拿到后端结论：后端可能已成功或正在回滚。
   * 此时必须换一句文案，避免用户把它当成「明确失败」而重复启停。 */
  const UNCERTAIN_ERRORS: Array<[string, ApiError]> = [
    ['timeout', new ApiError({ kind: 'timeout', message: '请求超时（120 秒没有响应）', hint: '检查网络或代理' })],
    ['network', new ApiError({ kind: 'network', message: '网络连接中断', hint: '检查网络或代理' })],
  ]

  it.each(UNCERTAIN_ERRORS)(
    '%s：提示实际状态可能已改变、保留原列表且不自动刷新',
    async (_kind, error) => {
      const fake = setup({
        'POST /sites/host/live.example.com/disable': () => {
          throw error
        },
      })
      fake.renderHost()
      const row = await rowFor('live.example.com')
      const user = userEvent.setup()
      await user.click(within(row).getByRole('button', { name: '停用' }))

      const dialog = await screen.findByRole('dialog')
      await user.click(within(dialog).getByRole('button', { name: '停用' }))

      await waitFor(() => expect(env.toast.error).toHaveBeenCalled())
      expect(env.toast.success).not.toHaveBeenCalled()
      const message = env.toast.error.mock.calls.map((args) => String(args[0])).join('|')
      expect(message).toContain('停用 live.example.com 的请求中断')
      expect(message).toContain('实际状态可能已改变')
      expect(message).toContain('刷新')
      // 明确失败用「失败：」；不确定状态不能用同一种口吻。
      expect(message).not.toContain('停用 live.example.com 失败')
      // 不刷新：保留操作前的数据，等用户自己点「刷新」确认。
      expect(callsTo(fake.calls, 'GET', '/sites/host')).toHaveLength(1)
      const still = await rowFor('live.example.com')
      expect(within(still).getByRole('button', { name: '停用' })).toBeInTheDocument()
    },
  )

  it('请求进行中：所有启停按钮禁用，重复点击不会再发 POST', async () => {
    let release: (value: unknown) => void = () => {}
    const fake = setup({
      'POST /sites/host/off.example.com/enable': () =>
        new Promise((resolve) => {
          release = resolve
        }),
    })
    fake.renderHost()
    const row = await rowFor('off.example.com')
    const user = userEvent.setup()
    await user.click(within(row).getByRole('button', { name: '启用' }))

    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: '启用' }))

    await waitFor(() =>
      expect(callsTo(fake.calls, 'POST', '/sites/host/off.example.com/enable')).toHaveLength(1),
    )
    // 进行中的按钮显示「启用中…」，其他站点的启停按钮也一起锁住。
    expect(await screen.findByRole('button', { name: /启用中/ })).toBeDisabled()
    const other = within(await rowFor('live.example.com')).getByRole('button', { name: '停用' })
    expect(other).toBeDisabled()
    await user.click(other)
    expect(callsTo(fake.calls, 'POST', '/sites/host/live.example.com/disable')).toHaveLength(0)

    release({ ok: true, domain: 'off.example.com', enabled: true })
    await waitFor(() => expect(env.toast.success).toHaveBeenCalledWith('已启用 off.example.com'))
  })
})

/* ============================================================
 * ?view=host 切换
 * ============================================================ */

describe('?view=host', () => {
  it('直接打开 ?view=host：渲染宿主站点视图并请求 /sites/host', async () => {
    const fake = setup()
    fake.renderPage('/sites?view=host')

    expect(await screen.findByRole('heading', { name: '宿主站点', level: 1 })).toBeInTheDocument()
    await screen.findByText('live.example.com')
    expect(callsTo(fake.calls, 'GET', '/sites/host')).toHaveLength(1)
    // 宿主视图不需要证书库。
    expect(callsTo(fake.calls, 'GET', '/certs')).toHaveLength(0)
  })

  it('列表页的「宿主站点」入口跳到 ?view=host', async () => {
    const fake = setup()
    fake.renderPage('/sites')
    await screen.findByText('网站')

    const user = userEvent.setup()
    await user.click(screen.getByRole('link', { name: '宿主站点' }))

    await waitFor(() =>
      expect(screen.getByTestId('location')).toHaveTextContent('/sites?view=host'),
    )
    expect(await screen.findByRole('heading', { name: '宿主站点', level: 1 })).toBeInTheDocument()
    await screen.findByText('live.example.com')
  })
})
