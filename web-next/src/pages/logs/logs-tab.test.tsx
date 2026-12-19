/* F-06c 日志页签 v2：纯函数 / 来源 / 工具条 / 自动刷新 / 渲染 / 错误 / 下载 / 竞态。
 *
 * 共享 LogsTab 现在挂在统一日志页 /logs 的运行页签下；安全中心不再有日志页签。
 * 骨架对照 v1 `crates/server/web-tests/page-security-logs.test.js`；接口全部用假实现。 */

import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { createRuns } from '@/lib/runs'
import {
  LOG_AUTO_REFRESH_MS,
  LOG_DEFAULT_LINES,
  LOG_EMPTY_TEXT,
  LOG_FILTER_DEBOUNCE_MS,
  LOG_LEVEL_HINT,
  LOG_LEVELS,
  LOG_SOURCE_GROUPS,
  defaultLogSourceId,
  groupLogSources,
  logDownloadName,
  logDownloadUrl,
  logFilterValue,
  logSourceLevelCapable,
  logTailQuery,
  normalizeLogLevel,
  normalizeLogLines,
  type LogSource,
} from '@/lib/logs'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { LogsPage } from './index'

/* ---------------- 夹具（形状与 crates/server/web-tests/fixtures 一致） ---------------- */

const SOURCES: { items: LogSource[] } = {
  items: [
    { id: 'zaobot-audit', name: '面板审计', kind: 'db', available: true },
    { id: 'zaobot-login', name: '登录记录', kind: 'db', available: true, note: '审计表中的 login / login_failed / login_locked' },
    { id: 'journal-zaobot', name: '面板服务日志', kind: 'journal', available: false, note: 'systemd 单元不存在或 systemctl 不可用' },
    { id: 'journal-nginx', name: 'nginx 服务日志', kind: 'journal', available: true },
    { id: 'journal-ssh', name: 'SSH 服务日志', kind: 'journal', available: true, note: '使用单元 sshd' },
    { id: 'journal-fail2ban', name: 'fail2ban 服务日志', kind: 'journal', available: false, note: 'systemd 单元不存在或 systemctl 不可用' },
    { id: 'nginx-access:example.com', name: '站点访问日志 · example.com', kind: 'file', available: true },
    { id: 'nginx-error:example.com', name: '站点错误日志 · example.com', kind: 'file', available: true },
    { id: 'nginx-access:shop.example', name: '站点访问日志 · shop.example', kind: 'file', available: false, note: '日志文件尚未生成' },
    { id: 'nginx-error:shop.example', name: '站点错误日志 · shop.example', kind: 'file', available: false, note: '日志文件尚未生成' },
    { id: 'waf-block', name: 'WAF 拦截日志', kind: 'file', available: true },
    { id: 'fail2ban-log', name: 'fail2ban 日志', kind: 'file', available: false, note: '未安装 fail2ban，或日志不可读' },
  ],
}

const LINES = ['10.0.0.1 GET /a 200', '', '    leading spaces preserved', 'tabbed\tline\tkept']

const TAIL = { source: 'zaobot-audit', lines: LINES, truncated: true, available: true }

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

/* ---------------- 假 API ---------------- */

interface Call {
  method: 'GET' | 'POST' | 'PUT' | 'DELETE' | 'RAW'
  path: string
  body?: Record<string, unknown>
  query?: Record<string, unknown>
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
    get: (path: string, options: { query?: Record<string, unknown> } = {}) => {
      const call: Call = { method: 'GET', path, query: options.query, options }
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
    raw: (path: string, options: { query?: Record<string, unknown> } = {}) => {
      const call: Call = { method: 'RAW', path, query: options.query }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function baseHandlers(): Record<string, Handler> {
  return {
    'GET /logs/sources': () => clone(SOURCES),
    'GET /logs/tail': () => clone(TAIL),
    'RAW /logs/download': () => ({ text: async () => LINES.join('\n') }),
  }
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ ...baseHandlers(), ...overrides })
  env.services = { status: 'authed', api: fake.api, runs: createRuns({ api: fake.api }) }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage(initial = '/logs?tab=runtime') {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/logs" element={<LogsPage />} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage }
}

function tailCalls(calls: Call[]) {
  return calls.filter((call) => call.method === 'GET' && call.path === '/logs/tail')
}

function sourceCalls(calls: Call[]) {
  return calls.filter((call) => call.method === 'GET' && call.path === '/logs/sources')
}

function setVisibility(value: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => value })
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
  setVisibility('visible')
})

afterEach(() => {
  vi.useRealTimers()
  setVisibility('visible')
})

async function mountLogs(overrides: Record<string, Handler> = {}, initial = '/logs?tab=runtime') {
  const fake = setup(overrides)
  fake.renderPage(initial)
  await screen.findByRole('region', { name: '日志视图' })
  return fake
}

function sourceButton(id: string) {
  return document.querySelector('button[data-source-id="' + id + '"]') as HTMLButtonElement
}

function lineSelect() {
  return document.getElementById('logs-lines') as HTMLSelectElement
}

function levelSelect() {
  return document.getElementById('logs-level') as HTMLSelectElement
}

function filterInput() {
  return document.getElementById('logs-filter') as HTMLInputElement
}

function lastQuery(calls: Call[]) {
  return tailCalls(calls).at(-1)?.query || {}
}

/* ============================================================
 * 纯函数
 * ============================================================ */

describe('日志纯函数', () => {
  it('来源按面板 / 系统服务 / 站点 / WAF 分组', () => {
    const groups = groupLogSources(SOURCES.items)
    expect(groups.map((group) => group.id)).toEqual(LOG_SOURCE_GROUPS.map((group) => group.id))
    expect(groups.map((group) => group.label)).toEqual(['面板', '系统服务', '站点', 'WAF'])
    expect(groups[0].items.map((item) => item.id)).toEqual(['zaobot-audit', 'zaobot-login'])
    expect(groups[1].items.map((item) => item.id)).toEqual([
      'journal-zaobot', 'journal-nginx', 'journal-ssh', 'journal-fail2ban', 'fail2ban-log',
    ])
    expect(groups[2].items.map((item) => item.id)).toEqual([
      'nginx-access:example.com', 'nginx-error:example.com',
      'nginx-access:shop.example', 'nginx-error:shop.example',
    ])
    expect(groups[3].items.map((item) => item.id)).toEqual(['waf-block'])
  })

  it('默认来源优先 zaobot-audit，否则第一个可用；全不可用为 null', () => {
    expect(defaultLogSourceId(SOURCES.items)).toBe('zaobot-audit')
    expect(defaultLogSourceId(SOURCES.items.filter((item) => item.id !== 'zaobot-audit'))).toBe('zaobot-login')
    expect(defaultLogSourceId([{ id: 'a', available: false }])).toBeNull()
    expect(defaultLogSourceId([])).toBeNull()
  })

  it('查询串只带 source / lines / 非空过滤 / 非全部级别', () => {
    expect(logTailQuery('zaobot-audit', { lines: '200', filter: '   ', level: 'all' }))
      .toEqual({ source: 'zaobot-audit', lines: 200 })
    expect(logTailQuery('journal-ssh', { lines: '500', filter: '  ERROR ', level: 'warn' }))
      .toEqual({ source: 'journal-ssh', lines: 500, filter: 'ERROR', level: 'warn' })
    expect(logFilterValue('x'.repeat(260))).toHaveLength(200)
  })

  it('行数与级别只接受合法值，非法值回默认', () => {
    expect(normalizeLogLines('1000')).toBe('1000')
    expect(normalizeLogLines('42')).toBe(LOG_DEFAULT_LINES)
    expect(normalizeLogLines(null)).toBe(LOG_DEFAULT_LINES)
    expect(normalizeLogLevel('ERROR')).toBe('error')
    expect(normalizeLogLevel('warn')).toBe('warn')
    expect(normalizeLogLevel('fatal')).toBe('all')
    expect(LOG_LEVELS.map((level) => level.value)).toEqual(['all', 'error', 'warn', 'info'])
  })

  it('级别能力只认 journal / nginx error / fail2ban', () => {
    const byId = Object.fromEntries(SOURCES.items.map((item) => [item.id, item]))
    expect(logSourceLevelCapable(byId['journal-ssh'])).toBe(true)
    expect(logSourceLevelCapable(byId['nginx-error:example.com'])).toBe(true)
    expect(logSourceLevelCapable(byId['fail2ban-log'])).toBe(true)
    expect(logSourceLevelCapable(byId['nginx-access:example.com'])).toBe(false)
    expect(logSourceLevelCapable(byId['waf-block'])).toBe(false)
    expect(logSourceLevelCapable(byId['zaobot-audit'])).toBe(false)
  })

  it('下载 URL 编码来源 id，文件名去掉路径字符', () => {
    expect(logDownloadUrl('zaobot-audit')).toBe('/api/logs/download?source=zaobot-audit')
    expect(logDownloadUrl('nginx-access:example.com')).toBe('/api/logs/download?source=nginx-access%3Aexample.com')
    expect(logDownloadName('zaobot-audit')).toBe('zaobot-audit.log')
    expect(logDownloadName('nginx-access:example.com')).toBe('nginx-access_example.com.log')
  })
})

/* ============================================================
 * 来源与工具条
 * ============================================================ */

describe('日志来源', () => {
  it('四个分组标题与不可用灰显、tooltip 原因都在', async () => {
    await mountLogs()
    const titles = screen.getAllByRole('heading', { level: 2 }).map((node) => node.textContent)
    expect(titles).toEqual(['面板', '系统服务', '站点', 'WAF'])
    const zaobot = sourceButton('journal-zaobot')
    expect(zaobot).toHaveAttribute('aria-disabled', 'true')
    expect(zaobot.className).toContain('cursor-not-allowed')
    expect(zaobot).toHaveAttribute('title', 'systemd 单元不存在或 systemctl 不可用')
    expect(sourceButton('nginx-access:shop.example')).toHaveAttribute('title', '日志文件尚未生成')
    expect(sourceButton('zaobot-audit')).not.toHaveAttribute('aria-disabled')
  })

  it('默认选中 zaobot-audit，挂载只取一次来源与一次尾读', async () => {
    const fake = await mountLogs()
    expect(sourceCalls(fake.calls)).toHaveLength(1)
    expect(tailCalls(fake.calls)).toHaveLength(1)
    expect(lastQuery(fake.calls)).toMatchObject({ source: 'zaobot-audit', lines: 200 })
    expect(sourceButton('zaobot-audit')).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getAllByText('面板审计').length).toBeGreaterThan(0)
  })

  it('切换后重取，旧来源不再占用选中态', async () => {
    const fake = await mountLogs()
    const before = tailCalls(fake.calls).length
    await userEvent.setup().click(sourceButton('zaobot-login'))
    await waitFor(() => expect(tailCalls(fake.calls).length).toBe(before + 1))
    expect(lastQuery(fake.calls).source).toBe('zaobot-login')
    expect(sourceButton('zaobot-login')).toHaveAttribute('aria-pressed', 'true')
    expect(sourceButton('zaobot-audit')).toHaveAttribute('aria-pressed', 'false')
  })

  it('不可用的按钮点不动，不产生请求', async () => {
    const fake = await mountLogs()
    const before = tailCalls(fake.calls).length
    await userEvent.setup().click(sourceButton('journal-zaobot'))
    await act(async () => { await Promise.resolve() })
    expect(tailCalls(fake.calls).length).toBe(before)
    expect(sourceButton('zaobot-audit')).toHaveAttribute('aria-pressed', 'true')
  })

  it('全部不可用时显示无可用来源', async () => {
    const allOff = SOURCES.items.map((item) => ({ ...item, available: false }))
    const fake = setup({ 'GET /logs/sources': () => ({ items: allOff }) })
    fake.renderPage()
    expect(await screen.findByText('没有可用的日志来源')).toBeInTheDocument()
    expect(tailCalls(fake.calls)).toHaveLength(0)
  })

  it('移动端下拉存在，不可用项 disabled，可切换来源', async () => {
    const fake = await mountLogs()
    const picker = document.getElementById('logs-source-mobile') as HTMLSelectElement
    expect(picker).toBeInTheDocument()
    expect(picker.value).toBe('zaobot-audit')
    const disabled = Array.from(picker.options).filter((option) => option.disabled)
    expect(disabled).toHaveLength(5)
    const before = tailCalls(fake.calls).length
    fireEvent.change(picker, { target: { value: 'zaobot-login' } })
    await waitFor(() => expect(tailCalls(fake.calls).length).toBe(before + 1))
    expect(lastQuery(fake.calls).source).toBe('zaobot-login')
  })
})

describe('日志工具条', () => {
  it('行数 500 进入查询参数并保留来源', async () => {
    const fake = await mountLogs()
    fireEvent.change(lineSelect(), { target: { value: '500' } })
    await waitFor(() => expect(lastQuery(fake.calls).lines).toBe(500))
    expect(lastQuery(fake.calls).source).toBe('zaobot-audit')
  })

  it('过滤 300ms 防抖，连打多次只发一次', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage()
    for (let index = 0; index < 80 && tailCalls(fake.calls).length === 0; index += 1) await flush(1)
    const before = tailCalls(fake.calls).length
    fireEvent.change(filterInput(), { target: { value: 'E' } })
    fireEvent.change(filterInput(), { target: { value: 'ER' } })
    fireEvent.change(filterInput(), { target: { value: 'ERR' } })
    await flush(LOG_FILTER_DEBOUNCE_MS - 1)
    expect(tailCalls(fake.calls).length).toBe(before)
    await flush(1)
    expect(tailCalls(fake.calls).length).toBe(before + 1)
    expect(lastQuery(fake.calls).filter).toBe('ERR')
  })

  it('过滤回车立即请求，随后清掉防抖', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage()
    for (let index = 0; index < 80 && tailCalls(fake.calls).length === 0; index += 1) await flush(1)
    const before = tailCalls(fake.calls).length
    fireEvent.change(filterInput(), { target: { value: 'disk' } })
    fireEvent.keyDown(filterInput(), { key: 'Enter' })
    await flush(1)
    expect(tailCalls(fake.calls).length).toBe(before + 1)
    expect(lastQuery(fake.calls).filter).toBe('disk')
    await flush(LOG_FILTER_DEBOUNCE_MS)
    expect(tailCalls(fake.calls).length).toBe(before + 1)
  })

  it('级别参数对 journal 来源生效', async () => {
    const fake = await mountLogs()
    await userEvent.setup().click(sourceButton('journal-ssh'))
    await waitFor(() => expect(lastQuery(fake.calls).source).toBe('journal-ssh'))
    fireEvent.change(levelSelect(), { target: { value: 'error' } })
    await waitFor(() => expect(lastQuery(fake.calls).level).toBe('error'))
    expect(screen.queryByText(LOG_LEVEL_HINT)).toBeNull()
  })

  it('无级别字段的来源切换级别只提示一次', async () => {
    const fake = await mountLogs()
    expect(screen.queryByText(LOG_LEVEL_HINT)).toBeNull()
    fireEvent.change(levelSelect(), { target: { value: 'error' } })
    expect(await screen.findByText(LOG_LEVEL_HINT)).toBeInTheDocument()
    await waitFor(() => expect(lastQuery(fake.calls).level).toBe('error'))
    expect(screen.getAllByText(LOG_LEVEL_HINT)).toHaveLength(1)
  })

  it('刷新按钮重新尾读当前来源', async () => {
    const fake = await mountLogs()
    const before = tailCalls(fake.calls).length
    await userEvent.setup().click(screen.getByRole('button', { name: '刷新' }))
    await waitFor(() => expect(tailCalls(fake.calls).length).toBe(before + 1))
    expect(lastQuery(fake.calls).source).toBe('zaobot-audit')
  })
})

/* ============================================================
 * 自动刷新
 * ============================================================ */

describe('日志自动刷新', () => {
  it('默认关闭，5 秒不会自己请求', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage()
    for (let index = 0; index < 80 && tailCalls(fake.calls).length === 0; index += 1) await flush(1)
    expect(screen.getByRole('switch')).not.toBeChecked()
    const before = tailCalls(fake.calls).length
    await flush(LOG_AUTO_REFRESH_MS)
    expect(tailCalls(fake.calls).length).toBe(before)
  })

  it('开启后每 5 秒拉一次', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage()
    for (let index = 0; index < 80 && tailCalls(fake.calls).length === 0; index += 1) await flush(1)
    fireEvent.click(screen.getByRole('switch'))
    await flush(1)
    const before = tailCalls(fake.calls).length
    await flush(LOG_AUTO_REFRESH_MS)
    expect(tailCalls(fake.calls).length).toBe(before + 1)
    await flush(LOG_AUTO_REFRESH_MS)
    expect(tailCalls(fake.calls).length).toBe(before + 2)
  })

  it('页面隐藏时停止，恢复可见立即补一次', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage()
    for (let index = 0; index < 80 && tailCalls(fake.calls).length === 0; index += 1) await flush(1)
    fireEvent.click(screen.getByRole('switch'))
    await flush(1)
    const before = tailCalls(fake.calls).length
    await act(async () => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(LOG_AUTO_REFRESH_MS * 3)
    })
    expect(tailCalls(fake.calls).length).toBe(before)
    await act(async () => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(tailCalls(fake.calls).length).toBe(before + 1)
  })

  it('自动拍的请求不会带上未到防抖点的半截过滤词', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage()
    for (let index = 0; index < 80 && tailCalls(fake.calls).length === 0; index += 1) await flush(1)
    fireEvent.click(screen.getByRole('switch'))
    await flush(LOG_AUTO_REFRESH_MS - 100)
    const before = tailCalls(fake.calls).length
    fireEvent.change(filterInput(), { target: { value: 'ERR' } })
    await flush(100)
    expect(tailCalls(fake.calls).length).toBe(before + 1)
    expect(lastQuery(fake.calls).filter).toBeUndefined()
    await flush(LOG_FILTER_DEBOUNCE_MS)
    expect(tailCalls(fake.calls).length).toBe(before + 2)
    expect(lastQuery(fake.calls).filter).toBe('ERR')
  })

  it('切来源后定时器不叠加', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage()
    for (let index = 0; index < 80 && tailCalls(fake.calls).length === 0; index += 1) await flush(1)
    fireEvent.click(screen.getByRole('switch'))
    await flush(1)
    fireEvent.click(sourceButton('zaobot-login'))
    await flush(1)
    const before = tailCalls(fake.calls).length
    await flush(LOG_AUTO_REFRESH_MS)
    expect(tailCalls(fake.calls).length).toBe(before + 1)
    expect(lastQuery(fake.calls).source).toBe('zaobot-login')
  })

  it('切走运行日志页签后不再拉', async () => {
    vi.useFakeTimers()
    const flush = async (ms = 0) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const fake = setup()
    fake.renderPage()
    for (let index = 0; index < 80 && tailCalls(fake.calls).length === 0; index += 1) await flush(1)
    fireEvent.click(screen.getByRole('switch'))
    await flush(1)
    const tab = screen.getByRole('tab', { name: '登录日志' })
    fireEvent.mouseDown(tab)
    fireEvent.click(tab)
    await flush(1)
    expect(tab).toHaveAttribute('aria-selected', 'true')
    /* 登录页签自己取一次登录来源；运行页签的自动刷新必须停下。 */
    const afterSwitch = tailCalls(fake.calls).length
    expect(lastQuery(fake.calls).source).toBe('zaobot-login')
    await flush(LOG_AUTO_REFRESH_MS * 2)
    expect(tailCalls(fake.calls).length).toBe(afterSwitch)
  })
})

/* ============================================================
 * 渲染 / 错误 / 下载 / 竞态
 * ============================================================ */

describe('日志渲染与错误', () => {
  it('空白与换行原样保留，pre 里只有文本节点', async () => {
    await mountLogs()
    const pre = await screen.findByLabelText('日志内容：面板审计')
    expect(pre.textContent).toBe(LINES.join('\n'))
    expect(pre.textContent).toContain('\n\n')
    expect(pre.textContent).toContain('    leading spaces preserved')
    expect(pre.textContent).toContain('tabbed\tline\tkept')
    expect(Array.from(pre.childNodes).every((node) => node.nodeType === 3)).toBe(true)
    expect(pre.querySelector('b, img, script')).toBeNull()
  })

  it('日志内容里的标签字样不会变成元素', async () => {
    const evil = ['</pre><b>injected</b>', '<img src=x onerror=alert(1)>', '<script>bad()</script>']
    await mountLogs({ 'GET /logs/tail': () => ({ ...TAIL, lines: evil, truncated: false }) })
    await waitFor(() => expect(screen.getByLabelText('日志内容：面板审计').textContent).toBe(evil.join('\n')))
    const pre = screen.getByLabelText('日志内容：面板审计')
    expect(pre.querySelector('b, img, script')).toBeNull()
    expect(document.body.textContent).toContain('<script>bad()</script>')
  })

  it('空内容显示空态', async () => {
    await mountLogs({ 'GET /logs/tail': () => ({ ...TAIL, lines: [], truncated: false }) })
    expect(await screen.findByText(LOG_EMPTY_TEXT)).toBeInTheDocument()
  })

  it('截断标记出现在工具条', async () => {
    await mountLogs()
    expect(await screen.findByText(/已截断/)).toHaveTextContent(String(LINES.length) + ' 行（已截断）')
  })

  it('来源不可读时给如实文案而不是空行', async () => {
    await mountLogs({ 'GET /logs/tail': () => ({ source: 'zaobot-audit', lines: [], truncated: false, available: false }) })
    expect(await screen.findByText('这个来源现在还读不到内容')).toBeInTheDocument()
    expect(screen.getByText('服务没有运行，或日志文件还没有生成。')).toBeInTheDocument()
  })

  it('首次尾读失败显示错误空态与原文，可重试', async () => {
    let attempt = 0
    await mountLogs({
      'GET /logs/tail': () => {
        attempt += 1
        if (attempt === 1) throw new ApiError({ kind: 'http', status: 500, message: 'journalctl 不可用', hint: 'systemd 没有运行' })
        return clone(TAIL)
      },
    })
    expect(await screen.findByText('读取日志失败')).toBeInTheDocument()
    expect(screen.getByText('journalctl 不可用（systemd 没有运行）')).toBeInTheDocument()
    expect(screen.queryByLabelText(/日志内容/)).toBeNull()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByLabelText('日志内容：面板审计')).toBeInTheDocument()
  })

  it('后续失败保留旧行，顶部 warn 提示原因', async () => {
    let attempt = 0
    await mountLogs({
      'GET /logs/tail': () => {
        attempt += 1
        if (attempt === 1) return clone(TAIL)
        throw new ApiError({ kind: 'http', status: 500, message: '读取超时', hint: '文件被锁定' })
      },
    })
    const pre = await screen.findByLabelText('日志内容：面板审计')
    expect(pre.textContent).toContain(LINES[0])
    await userEvent.setup().click(screen.getByRole('button', { name: '刷新' }))
    expect(await screen.findByText('刷新失败，下面是上一次的内容')).toBeInTheDocument()
    expect(screen.getByText('读取超时（文件被锁定）')).toBeInTheDocument()
    expect(screen.getByLabelText('日志内容：面板审计').textContent).toContain(LINES[0])
  })

  it('来源列表读取失败显示错误空态并可重试', async () => {
    let attempt = 0
    const fake = setup({
      'GET /logs/sources': () => {
        attempt += 1
        if (attempt === 1) throw new ApiError({ kind: 'http', status: 500, message: '读取来源失败' })
        return clone(SOURCES)
      },
    })
    fake.renderPage()
    expect(await screen.findByText('读取日志来源失败')).toBeInTheDocument()
    expect(screen.getByText('读取来源失败')).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByLabelText('日志内容：面板审计')).toBeInTheDocument()
  })
})

describe('日志下载', () => {
  it('链接是带 download 的 <a>，切来源后跟着变', async () => {
    await mountLogs()
    const link = await screen.findByRole('link', { name: /下载/ })
    expect(link).toHaveAttribute('href', '/api/logs/download?source=zaobot-audit')
    expect(link).toHaveAttribute('download', 'zaobot-audit.log')
    await userEvent.setup().click(sourceButton('nginx-access:example.com'))
    await waitFor(() => {
      expect(screen.getByRole('link', { name: /下载/ })).toHaveAttribute('href', '/api/logs/download?source=nginx-access%3Aexample.com')
    })
    expect(screen.getByRole('link', { name: /下载/ })).toHaveAttribute('download', 'nginx-access_example.com.log')
  })

  it('点击后请求下载接口，失败时用 toast 说明原因', async () => {
    const fake = await mountLogs({
      'RAW /logs/download': () => {
        throw new ApiError({ kind: 'http', status: 404, message: 'WAF 拦截日志', hint: '尚未产生拦截日志' })
      },
    })
    await userEvent.setup().click(await screen.findByRole('link', { name: /下载/ }))
    await waitFor(() => {
      expect(fake.calls.filter((call) => call.method === 'RAW' && call.path === '/logs/download')).toHaveLength(1)
    })
    expect(env.toast.error).toHaveBeenCalledWith('下载失败：WAF 拦截日志（尚未产生拦截日志）')
  })
})

describe('日志竞态', () => {
  it('旧来源的慢响应晚到也不会覆盖新来源', async () => {
    let resolveFirst = () => {}
    const slow = new Promise<void>((resolve) => {
      resolveFirst = resolve
    })
    await mountLogs({
      'GET /logs/tail': async (call) => {
        const source = String(call.query?.source || '')
        if (source === 'zaobot-audit') {
          await slow
          return { source, lines: ['OLD SOURCE LINE'], truncated: false, available: true }
        }
        return { source, lines: ['NEW SOURCE LINE'], truncated: false, available: true }
      },
    })
    await userEvent.setup().click(sourceButton('zaobot-login'))
    expect(await screen.findByText('NEW SOURCE LINE')).toBeInTheDocument()
    resolveFirst()
    await act(async () => { await Promise.resolve() })
    await waitFor(() => expect(screen.getByLabelText('日志内容：登录记录').textContent).toContain('NEW SOURCE LINE'))
    expect(screen.getByLabelText('日志内容：登录记录').textContent).not.toContain('OLD SOURCE LINE')
  })
})