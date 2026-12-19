import { beforeEach, describe, expect, it, vi } from 'vitest'

const mocks = vi.hoisted(() => ({
  useQuery: vi.fn(),
  useVisibilityRefetch: vi.fn(),
  get: vi.fn(async () => ({})),
}))

vi.mock('@tanstack/react-query', () => ({
  useQuery: (...args: unknown[]) => mocks.useQuery(...args),
  keepPreviousData: Symbol('keepPreviousData'),
}))

vi.mock('@/hooks/use-visible-polling', () => ({
  useVisiblePolling: (ms: number) => ms,
  useVisibilityRefetch: (...args: unknown[]) => mocks.useVisibilityRefetch(...args),
}))

vi.mock('@/lib/services', () => ({
  useServices: () => ({ api: { get: mocks.get }, status: 'authed' }),
}))

import { QUERY_CLIENT_DEFAULTS, QUERY_RETRY_DELAY, useAudit, useMetrics, useOverview, useSystemInfo, putOverviewShortcuts } from './queries'
import type { Api } from './api'

describe('全局重试配置（F-15b）', () => {
  it('查询最多重试 2 次，mutation 不重试；退避指数增长且封顶 2 秒', () => {
    expect(QUERY_CLIENT_DEFAULTS.queries.retry).toBe(2)
    expect(QUERY_CLIENT_DEFAULTS.mutations.retry).toBe(0)
    expect(QUERY_RETRY_DELAY(0)).toBe(1000)
    expect(QUERY_RETRY_DELAY(1)).toBe(2000)
    expect(QUERY_RETRY_DELAY(2)).toBe(2000)
    expect(QUERY_RETRY_DELAY(10)).toBe(2000)
  })

  it('查询定义不再各自覆盖 retry，继承全局策略', () => {
    const result = { refetch: vi.fn(), data: undefined }
    mocks.useQuery.mockReturnValue(result)
    useSystemInfo()
    useAudit(30)
    useMetrics('1h')
    useOverview()
    for (const call of mocks.useQuery.mock.calls) {
      expect(call[0]).not.toHaveProperty('retry')
    }
  })
})

describe('概览查询的轮询配置', () => {
  beforeEach(() => {
    mocks.useQuery.mockReset()
    mocks.useVisibilityRefetch.mockReset()
    mocks.get.mockClear()
  })

  it('信息/审计/总览 10 秒，指标 30 秒；查询都接可见时补拉', () => {
    const result = { refetch: vi.fn(), data: undefined }
    mocks.useQuery.mockReturnValue(result)

    useSystemInfo()
    useAudit(30)
    useMetrics('1h')
    useOverview()

    const options = mocks.useQuery.mock.calls.map((call) => call[0] as { refetchInterval: number })
    expect(options.map((option) => option.refetchInterval)).toEqual([10000, 10000, 30000, 10000])
    expect(mocks.useVisibilityRefetch).toHaveBeenCalledTimes(4)
    expect(mocks.useVisibilityRefetch).toHaveBeenCalledWith(result.refetch)
  })

  it('总览轻量读数可独立设为 5 秒，仍复用 system-info 查询键与接口', async () => {
    const result = { refetch: vi.fn(), data: undefined }
    mocks.useQuery.mockReturnValue(result)

    useSystemInfo(5000)
    const option = mocks.useQuery.mock.calls[0][0] as {
      queryKey: string[]
      refetchInterval: number
      queryFn: () => Promise<unknown>
    }
    expect(option.queryKey).toEqual(['system-info'])
    expect(option.refetchInterval).toBe(5000)
    expect(mocks.useVisibilityRefetch).toHaveBeenCalledWith(result.refetch)

    await option.queryFn()
    expect(mocks.get.mock.calls.at(-1)).toEqual(['/system/info'])
  })
})

describe('长读请求超时', () => {
  it('/overview 不限时；/system/info、/audit、/metrics 保持默认超时', async () => {
    mocks.useQuery.mockReturnValue({ refetch: vi.fn(), data: undefined })

    useSystemInfo()
    useAudit(30)
    useMetrics('1h')
    useOverview()

    const options = mocks.useQuery.mock.calls.map((call) => call[0] as {
      queryKey: string[]
      queryFn: () => Promise<unknown>
    })
    const byKey = new Map(options.map((option) => [option.queryKey[0], option]))

    await byKey.get('system-info')!.queryFn()
    expect(mocks.get.mock.calls.at(-1)).toEqual(['/system/info'])

    await byKey.get('audit')!.queryFn()
    expect(mocks.get.mock.calls.at(-1)).toEqual(['/audit', { query: { limit: 30 } }])

    await byKey.get('metrics')!.queryFn()
    expect(mocks.get.mock.calls.at(-1)).toEqual(['/metrics', { query: { range: '1h' } }])

    await byKey.get('overview')!.queryFn()
    expect(mocks.get.mock.calls.at(-1)).toEqual(['/overview', { timeoutMs: 0 }])
  })
})

describe('保存快捷入口', () => {
  it('PUT /overview/shortcuts，请求体是 {shortcuts}，并返回落库结果', async () => {
    const items = [
      { path: '/sites', label: '网站' },
      { path: '/containers', label: '容器' },
    ]
    const saved = [{ path: '/containers', label: '容器' }]
    const put = vi.fn(async () => ({ shortcuts: saved }))
    const api = { put } as unknown as Api

    await expect(putOverviewShortcuts(api, items)).resolves.toEqual(saved)
    expect(put).toHaveBeenCalledWith('/overview/shortcuts', { shortcuts: items })
  })

  it('后端没有返回 shortcuts 时保留提交的数组', async () => {
    const items = [{ path: '/sites', label: '网站' }]
    const put = vi.fn(async () => null)
    const api = { put } as unknown as Api
    await expect(putOverviewShortcuts(api, items)).resolves.toEqual(items)
  })
})