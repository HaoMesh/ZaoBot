/* F-05 监控页 v2：范围 / 地址 / 三态 / 范围回声 / 自动刷新 / 图表与读数。
 * 接口全部用假实现，不连真实面板；图表用 Recharts，在 jsdom 里靠 initialDimension。 */

import { readFileSync } from 'node:fs'
import path from 'node:path'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation, useNavigate } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { ROUTES } from '@/lib/routes'
import { EMPTY_SENTENCE, LOAD_NOTE } from '@/lib/metrics'
import type { MetricsResponse } from '@/lib/overview'

const env = vi.hoisted(() => ({ services: null as unknown }))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { MetricsPage } from './index'

const NOW = 1795093200

interface Call {
  method: 'GET'
  path: string
  query?: Record<string, unknown>
}

type Handler = (call: Call) => unknown
type Handlers = Record<string, Handler>

function makeApi(handlers: Handlers) {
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
    get: (path: string, options: { query?: Record<string, unknown> } = {}) => {
      const call: Call = { method: 'GET', path, query: options.query }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api, calls }
}

function point(index: number, overrides: Record<string, unknown> = {}) {
  return {
    ts: NOW - 600 + index * 300,
    cpu: 4 + index,
    cpu_max: 4.5 + index,
    mem: 20 + index,
    mem_max: 22 + index,
    swap: 0,
    load1: 0.3 + index / 10,
    load5: 0.2 + index / 10,
    load15: 0.1 + index / 10,
    disk: 61.2,
    ...overrides,
  }
}

function metrics(range = '1h', count = 3): MetricsResponse {
  const points = Array.from({ length: count }, (_, index) => point(index))
  return {
    range,
    step_secs: range === '6h' ? 300 : 60,
    since: NOW - 3600,
    now: NOW,
    count,
    summary: { cpu_avg: 4.16, cpu_max: 4.5, mem_avg: 21.0, mem_max: 22.0, disk: 61.2 },
    points,
  }
}

function emptyMetrics(range = '1h'): MetricsResponse {
  return { ...metrics(range, 0), count: 0, points: [] }
}

function rangeOf(call: Call): string {
  return String(call.query?.range ?? '')
}

function setup(overrides: Handlers = {}) {
  const fake = makeApi({ 'GET /metrics': (call) => metrics(rangeOf(call)), ...overrides })
  env.services = { api: fake.api, status: 'authed' }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  return { ...fake, client }
}

function Harness() {
  const location = useLocation()
  const navigate = useNavigate()
  return (
    <>
      <div data-testid="location">{location.pathname + location.search}</div>
      <button type="button" onClick={() => navigate(-1)}>
        后退
      </button>
      <button type="button" onClick={() => navigate(1)}>
        前进
      </button>
    </>
  )
}

type Initial = string | { entries: string[]; index?: number }

function renderPage(fake: ReturnType<typeof setup>, initial: Initial = '/metrics') {
  const entries = typeof initial === 'string' ? [initial] : initial.entries
  const index = typeof initial === 'string' ? entries.length - 1 : (initial.index ?? entries.length - 1)
  return render(
    <QueryClientProvider client={fake.client}>
      <MemoryRouter initialEntries={entries} initialIndex={index}>
        <Routes>
          <Route
            path="/metrics"
            element={
              <>
                <MetricsPage />
                <Harness />
              </>
            }
          />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  )
}

function locationText(): string {
  return screen.getByTestId('location').textContent || ''
}

function setVisibility(value: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => value })
}

async function flush() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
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
  if (!(globalThis as { DOMRect?: unknown }).DOMRect) {
    Object.defineProperty(globalThis, 'DOMRect', {
      configurable: true,
      value: class DOMRectMock {
        x = 0
        y = 0
        width = 640
        height = 240
        top = 0
        left = 0
        right = 640
        bottom = 240
        toJSON() {
          return this
        }
      },
    })
  }
  if (!HTMLElement.prototype.scrollIntoView) HTMLElement.prototype.scrollIntoView = vi.fn()
})

beforeEach(() => {
  setVisibility('visible')
})

afterEach(() => {
  vi.useRealTimers()
  setVisibility('visible')
})

describe('加载与三态', () => {
  it('首载未回来时显示骨架，请求已经发出', () => {
    const fake = setup({ 'GET /metrics': () => new Promise(() => {}) })
    renderPage(fake)
    expect(screen.getByLabelText('正在加载指标')).toBeInTheDocument()
    expect(document.querySelectorAll('[data-slot=skeleton]').length).toBeGreaterThan(0)
    expect(fake.calls).toHaveLength(1)
    expect(fake.calls[0].path).toBe('/metrics')
    expect(rangeOf(fake.calls[0])).toBe('1h')
  })

  it('首载失败显示错误与重试；重试成功后恢复图表', async () => {
    let broken = true
    const fake = setup({
      'GET /metrics': () => {
        if (broken) throw new ApiError({ kind: 'http', status: 500, message: '指标读取失败' })
        return metrics('1h')
      },
    })
    renderPage(fake)
    expect(await screen.findByText('加载失败')).toBeInTheDocument()
    expect(screen.getByText(/指标读取失败/)).toBeInTheDocument()
    expect(screen.queryAllByText('CPU 平均')).toHaveLength(0)

    broken = false
    await userEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('读数')).toBeInTheDocument()
    /* F-07c：图表 chunk 异步到达，等两张图挂载后再断言。 */
    await waitFor(() => expect(document.querySelectorAll('[data-slot=chart]')).toHaveLength(2))
    await waitFor(() => expect(fake.calls.length).toBe(2))
  })

  it('空数据只显示一句话，不画空网格', async () => {
    const fake = setup({ 'GET /metrics': () => emptyMetrics('1h') })
    renderPage(fake)
    expect(await screen.findByRole('status')).toHaveTextContent(EMPTY_SENTENCE)
    expect(document.querySelectorAll('[data-slot=chart]')).toHaveLength(0)
    expect(screen.queryByText('资源占用')).not.toBeInTheDocument()
    expect(screen.queryByText('CPU 平均')).not.toBeInTheDocument()
  })

  it('刷新失败保留旧图与读数，并给 warn 提示与重试', async () => {
    let broken = false
    const fake = setup({
      'GET /metrics': () => {
        if (broken) throw new ApiError({ kind: 'http', status: 500, message: '指标读取失败' })
        return metrics('1h')
      },
    })
    renderPage(fake)
    expect(await screen.findByText('4.2')).toBeInTheDocument()
    broken = true
    await userEvent.click(screen.getByRole('button', { name: '刷新' }))

    expect(await screen.findByText('刷新失败，显示的是上次的数据')).toBeInTheDocument()
    expect(screen.getByText(/指标读取失败/)).toBeInTheDocument()
    expect(screen.getByText('4.2')).toBeInTheDocument()
    await waitFor(() => expect(document.querySelectorAll('[data-slot=chart]')).toHaveLength(2))
    expect(screen.getByRole('button', { name: '重试' })).toBeInTheDocument()
  })
})

describe('页面头与图表', () => {
  it('标题、四个范围与刷新按钮齐全，默认 1 小时', async () => {
    const fake = setup()
    renderPage(fake)
    expect(await screen.findByText('读数')).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: '监控' })).toBeInTheDocument()
    for (const label of ['1 小时', '6 小时', '24 小时', '7 天']) {
      expect(screen.getByText(label)).toBeInTheDocument()
    }
    expect(screen.getByText('1 小时').closest('button')).toHaveAttribute('data-state', 'on')
    expect(screen.getByRole('button', { name: '刷新' })).toBeInTheDocument()
    expect(fake.calls).toHaveLength(1)
  })

  it('读数带四格文字值，主图与负载图各一张', async () => {
    const fake = setup()
    renderPage(fake)
    expect(await screen.findByText('读数')).toBeInTheDocument()
    for (const value of ['4.2', '4.5', '21.0', '61.2']) {
      expect(screen.getByText(value)).toBeInTheDocument()
    }
    expect(screen.getByText('已用 / 总量 · 过去 1 小时')).toBeInTheDocument()
    await waitFor(() => expect(document.querySelectorAll('[data-slot=chart]')).toHaveLength(2))
    const charts = document.querySelectorAll('[data-slot=chart]')
    expect(charts[0].getAttribute('aria-label')).toContain('过去 1 小时的 CPU、内存、磁盘占用')
    expect(charts[1].getAttribute('aria-label')).toContain('过去 1 小时的 1、5、15 分钟平均负载')
    expect(screen.getByText('资源占用')).toBeInTheDocument()
    expect(screen.getByText('负载')).toBeInTheDocument()
    expect(screen.getByText(LOAD_NOTE)).toBeInTheDocument()
  })

  it('图例是 flex-wrap 行，四项齐全且负载三条线靠线型区分', async () => {
    const fake = setup()
    renderPage(fake)
    expect(await screen.findByText('读数')).toBeInTheDocument()
    const legends = await waitFor(() => {
      const found = [...document.querySelectorAll('ul[aria-label$="图例"]')] as HTMLElement[]
      expect(found).toHaveLength(2)
      return found
    })
    for (const legend of legends) expect(legend.className).toContain('flex-wrap')
    expect(within(legends[0]).getByText('CPU 峰值')).toBeInTheDocument()
    expect(within(legends[0]).getByText('内存（已用 / 总量）')).toBeInTheDocument()
    expect(within(legends[0]).getByText('磁盘')).toBeInTheDocument()
    for (const label of ['1 分钟', '5 分钟', '15 分钟']) {
      expect(within(legends[1]).getByText(label)).toBeInTheDocument()
    }
  })

  it('降采样说明给桶宽与桶数；磁盘口径写清楚（没有 IO）', async () => {
    const fake = setup()
    renderPage(fake)
    expect(await screen.findByText('读数')).toBeInTheDocument()
    expect(screen.getAllByText(/降采样：每 1 分钟一个桶 · 共 3 个桶（原始采样 30 秒）/)).toHaveLength(2)
    expect(screen.getByText(/磁盘是根分区占用率/)).toBeInTheDocument()
    expect(screen.getByText(/接口没有磁盘 IO/)).toBeInTheDocument()
  })

  it('页头与时间范围在同一工具行，窄屏整行换行不挤压', async () => {
    const fake = setup()
    renderPage(fake)
    expect(await screen.findByText('读数')).toBeInTheDocument()
    const heading = screen.getByRole('heading', { name: '监控' })
    const header = heading.closest('header')
    expect(header).not.toBeNull()
    expect(header?.className).toContain('flex-col')
    expect(header?.className).toContain('min-[800px]:flex-row')
    const group = screen.getByLabelText('时间范围')
    const refresh = screen.getByRole('button', { name: '刷新' })
    expect(header?.contains(group)).toBe(true)
    expect(header?.contains(refresh)).toBe(true)
    expect(group.className).toContain('max-[639px]:flex-1')
    const actions = group.parentElement
    expect(actions?.className).toContain('flex-wrap')
    expect(actions?.className).toContain('w-full')
    expect(actions?.className).toContain('min-[800px]:w-auto')
  })

  it('读数四张卡与两张图表卡同壳，宽屏四列', async () => {
    const fake = setup()
    renderPage(fake)
    expect(await screen.findByText('读数')).toBeInTheDocument()
    await waitFor(() =>
      expect(document.querySelectorAll('[data-slot=card]').length).toBeGreaterThanOrEqual(6),
    )
    const grid = screen.getAllByText('CPU 平均')[0].closest('[data-slot=card]')?.parentElement
    expect(grid?.className).toContain('grid-cols-2')
    expect(grid?.className).toContain('min-[1024px]:grid-cols-4')
    for (const label of ['CPU 平均', 'CPU 峰值', '内存', '磁盘']) {
      expect(screen.getAllByText(label).length).toBeGreaterThan(0)
    }
  })
})

describe('范围、地址与回声', () => {
  it('带 ?range=24h 进入直接取 24h，选中态同步', async () => {
    const fake = setup()
    renderPage(fake, '/metrics?range=24h')
    expect(await screen.findByText('读数')).toBeInTheDocument()
    expect(rangeOf(fake.calls[0])).toBe('24h')
    expect(screen.getByText('24 小时').closest('button')).toHaveAttribute('data-state', 'on')
  })

  it('非法 ?range=abc 回落到 1h，并把地址 replace 成合法值', async () => {
    const fake = setup()
    renderPage(fake, '/metrics?range=abc')
    expect(await screen.findByText('读数')).toBeInTheDocument()
    expect(rangeOf(fake.calls[0])).toBe('1h')
    await waitFor(() => expect(locationText()).toBe('/metrics?range=1h'))
    expect(screen.getByText('1 小时').closest('button')).toHaveAttribute('data-state', 'on')
  })

  it('地址里的字符串不会变成 HTML：非法 range 被归一化，没有 img', async () => {
    const fake = setup()
    renderPage(fake, '/metrics?range=<img src=x onerror=alert(1)>')
    expect(await screen.findByText('读数')).toBeInTheDocument()
    expect(document.querySelectorAll('img')).toHaveLength(0)
    expect(rangeOf(fake.calls[0])).toBe('1h')
  })

  it('切范围立刻改地址与选中态，旧图留在原地，回来后替换', async () => {
    let release: (() => void) | null = null
    const fake = setup({
      'GET /metrics': (call) => {
        const range = rangeOf(call)
        if (range === '6h') {
          return new Promise((resolve) => {
            release = () => {
              const data = metrics('6h', 5)
              data.summary = { ...data.summary, cpu_avg: 9.9 }
              resolve(data)
            }
          })
        }
        return metrics(range)
      },
    })
    renderPage(fake)
    expect(await screen.findByText('4.2')).toBeInTheDocument()

    await userEvent.click(screen.getByText('6 小时'))
    await waitFor(() => expect(locationText()).toBe('/metrics?range=6h'))
    expect(screen.getByText('6 小时').closest('button')).toHaveAttribute('data-state', 'on')
    expect(screen.getByText('4.2')).toBeInTheDocument()
    await waitFor(() => expect(document.querySelectorAll('[data-slot=chart]')).toHaveLength(2))
    expect(screen.getByText('旧数据 · 1 小时')).toBeInTheDocument()
    expect(fake.calls.map(rangeOf)).toEqual(['1h', '6h'])

    await act(async () => {
      release?.()
    })
    await waitFor(() => expect(screen.queryByText('旧数据 · 1 小时')).not.toBeInTheDocument())
    expect(screen.getByText('过去 6 小时的 CPU、内存、磁盘占用')).toBeInTheDocument()
    expect(screen.getByText('9.9')).toBeInTheDocument()
    expect(screen.queryByText('4.2')).not.toBeInTheDocument()
  })

  it('浏览器后退/前进跟随 ?range=', async () => {
    const fake = setup()
    renderPage(fake, { entries: ['/metrics?range=1h', '/metrics?range=6h'], index: 1 })
    expect(await screen.findByText('过去 6 小时的 CPU、内存、磁盘占用')).toBeInTheDocument()
    expect(fake.calls.map(rangeOf)).toEqual(['6h'])

    await userEvent.click(screen.getByRole('button', { name: '后退' }))
    await waitFor(() => expect(locationText()).toBe('/metrics?range=1h'))
    expect(await screen.findByText('过去 1 小时的 CPU、内存、磁盘占用')).toBeInTheDocument()
    await waitFor(() => expect(fake.calls.map(rangeOf)).toEqual(['6h', '1h']))

    await userEvent.click(screen.getByRole('button', { name: '前进' }))
    await waitFor(() => expect(locationText()).toBe('/metrics?range=6h'))
    expect(await screen.findByText('过去 6 小时的 CPU、内存、磁盘占用')).toBeInTheDocument()
  })

  it('响应范围与请求不一致：标旧数据并给出实际覆盖范围', async () => {
    const fake = setup({
      'GET /metrics': () => {
        const data = metrics('1h')
        data.now = NOW
        return data
      },
    })
    renderPage(fake, '/metrics?range=6h')
    expect(await screen.findByText('读数')).toBeInTheDocument()
    expect(screen.getByText('旧数据 · 1 小时')).toBeInTheDocument()
    expect(screen.getAllByText(/覆盖 \d{2}:\d{2} – \d{2}:\d{2}/).length).toBeGreaterThan(0)
  })

  it('最后一个桶落后 now：同样标旧数据', async () => {
    const fake = setup({
      'GET /metrics': () => {
        const data = metrics('1h')
        data.now = NOW + 600
        return data
      },
    })
    renderPage(fake)
    expect(await screen.findByText('读数')).toBeInTheDocument()
    expect(screen.getByText('旧数据 · 1 小时')).toBeInTheDocument()
  })

  it('监控路由已就绪', () => {
    const route = ROUTES.find((item) => item.path === '/metrics')
    expect(route).toBeDefined()
  })
})

describe('自动刷新', () => {
  it('可见时每 30 秒取一次当前范围', async () => {
    vi.useFakeTimers()
    const fake = setup()
    renderPage(fake)
    await flush()
    expect(fake.calls).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(29999)
    })
    expect(fake.calls).toHaveLength(1)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(fake.calls.length).toBe(2)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30000)
    })
    expect(fake.calls.length).toBe(3)
  })

  it('标签页隐藏时不发，回到可见立即补拉一次', async () => {
    vi.useFakeTimers()
    setVisibility('hidden')
    const fake = setup()
    renderPage(fake)
    await flush()
    expect(fake.calls).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60000)
    })
    expect(fake.calls).toHaveLength(1)

    setVisibility('visible')
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await flush()
    expect(fake.calls.length).toBe(2)
  })
})

describe('样式来源', () => {
  it('页面只使用既有 token，不写死颜色（源码里没有 #hex）', () => {
    const page = readFileSync(path.join(process.cwd(), 'src/pages/metrics/index.tsx'), 'utf8')
    const charts = readFileSync(path.join(process.cwd(), 'src/pages/metrics/metrics-charts.tsx'), 'utf8')
    for (const source of [page, charts]) {
      expect(source).not.toMatch(/#[0-9a-fA-F]{3,8}\b/)
    }
    expect(charts).toContain('var(--chart-1)')
    expect(charts).toContain('ChartContainer')
    expect(charts).toContain('ChartTooltip')
  })
})