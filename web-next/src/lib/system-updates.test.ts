/* C29-02 系统更新数据层：语义分支与「重新检查」查询行为。
 * 不连真实面板；useQuery 与 api 均为假实现。 */

import { act, renderHook } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const mocks = vi.hoisted(() => ({
  useQuery: vi.fn(),
  get: vi.fn(async () => ({})),
}))

vi.mock('@tanstack/react-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@tanstack/react-query')>()
  return { ...actual, useQuery: mocks.useQuery }
})

vi.mock('@/lib/services', () => ({
  useServices: () => ({ api: { get: mocks.get }, status: 'authed' }),
}))

import {
  SYSTEM_UPDATES_STALE_TIME,
  SYSTEM_UPDATES_TIMEOUT_MS,
  formatCheckedAt,
  formatListAge,
  updatesDetail,
  updatesHeadline,
  updatesTone,
  useSystemUpdates,
  type SystemUpdates,
} from './system-updates'

function data(overrides: Partial<SystemUpdates> = {}): SystemUpdates {
  return {
    available: true,
    checked_at: 1765000000,
    container: false,
    reboot: { required: false, packages: [], note: '未检测到重启标记' },
    lists: { updated_at: 1764900000, age_secs: 3600, stale: false, empty: false },
    packages: {
      upgradable: 0,
      security: 0,
      security_known: true,
      new_installs: 0,
      removals: 0,
      kept_back: [],
      phased: [],
      items: [],
      items_truncated: false,
    },
    ...overrides,
  }
}

function withPackages(
  overrides: Partial<NonNullable<SystemUpdates['packages']>> = {},
): SystemUpdates {
  return data({
    packages: {
      upgradable: 0,
      security: 0,
      security_known: true,
      new_installs: 0,
      removals: 0,
      kept_back: [],
      phased: [],
      items: [],
      items_truncated: false,
      ...overrides,
    },
  })
}

beforeEach(() => {
  mocks.useQuery.mockReset()
  mocks.get.mockReset()
  mocks.get.mockResolvedValue({})
})

describe('updatesTone', () => {
  it('不可检查 → muted', () => {
    expect(updatesTone(data({ available: false, note: '容器内不检查' }))).toBe('muted')
  })

  it('需重启 → danger，即使没有可升级包', () => {
    expect(
      updatesTone(
        data({ reboot: { required: true, packages: ['linux-image-amd64'] } }),
      ),
    ).toBe('danger')
  })

  it('安全更新 > 0 → danger（优先于普通可升级）', () => {
    expect(updatesTone(withPackages({ upgradable: 10, security: 3 }))).toBe('danger')
  })

  it('普通可升级 > 0 → warn', () => {
    expect(updatesTone(withPackages({ upgradable: 2, security: 0 }))).toBe('warn')
  })

  it('列表陈旧或为空、零更新 → warn，不是 ok', () => {
    expect(
      updatesTone(data({ lists: { updated_at: null, age_secs: 200000, stale: true, empty: false } })),
    ).toBe('warn')
    expect(
      updatesTone(data({ lists: { updated_at: null, age_secs: null, stale: true, empty: true } })),
    ).toBe('warn')
  })

  it('列表新鲜且无更新 → ok', () => {
    expect(updatesTone(data())).toBe('ok')
  })
})

describe('updatesHeadline', () => {
  it('不可检查 → 无法检查（不显示已是最新）', () => {
    expect(updatesHeadline(data({ available: false, note: '容器内不检查' }))).toBe('无法检查')
  })

  it('需重启 → 系统需要重启', () => {
    expect(
      updatesHeadline(data({ reboot: { required: true, packages: ['linux-image-amd64'] } })),
    ).toBe('系统需要重启')
  })

  it('安全更新优先于普通可升级：有 N 个安全更新', () => {
    expect(updatesHeadline(withPackages({ upgradable: 97, security: 94 }))).toBe(
      '有 94 个安全更新',
    )
  })

  it('普通可升级：有 N 个包可升级', () => {
    expect(updatesHeadline(withPackages({ upgradable: 7, security: 0 }))).toBe(
      '有 7 个包可升级',
    )
  })

  it('stale 零更新：列表可能不完整，无法确认，绝不显示已是最新', () => {
    const headline = updatesHeadline(
      data({ lists: { updated_at: 1764900000, age_secs: 200000, stale: true, empty: false } }),
    )
    expect(headline).toBe('列表可能不完整，无法确认')
    expect(headline).not.toBe('已是最新')
  })

  it('空列表零更新：列表可能不完整，无法确认', () => {
    expect(
      updatesHeadline(
        data({ lists: { updated_at: null, age_secs: null, stale: true, empty: true } }),
      ),
    ).toBe('列表可能不完整，无法确认')
  })

  it('列表新鲜且无更新 → 已是最新', () => {
    expect(updatesHeadline(data())).toBe('已是最新')
  })
})

describe('updatesDetail', () => {
  it('包含检查时间与列表年龄', () => {
    const detail = updatesDetail(data())
    expect(detail).toContain('检查时间：')
    expect(detail).toContain('列表年龄：1 小时前')
  })

  it('stale 零更新时提示列表可能不完整，且不写已是最新', () => {
    const detail = updatesDetail(
      data({ lists: { updated_at: 1764900000, age_secs: 200000, stale: true, empty: false } }),
    )
    expect(detail).toContain('列表可能不完整')
    expect(detail).not.toContain('已是最新')
  })

  it('摘要列出 phased 与 kept back 包名', () => {
    const detail = updatesDetail(
      withPackages({ phased: ['google-chrome-stable'], kept_back: ['tzdata'] }),
    )
    expect(detail).toContain('暂缓升级 1 个：google-chrome-stable')
    expect(detail).toContain('保持不升级 1 个：tzdata')
  })

  it('不可检查时原样带 note，不写已是最新', () => {
    const detail = updatesDetail(
      data({ available: false, note: '当前运行在容器内，无法读取宿主包状态' }),
    )
    expect(detail).toContain('无法检查：当前运行在容器内，无法读取宿主包状态')
    expect(detail).not.toContain('已是最新')
  })
})

describe('时间格式', () => {
  it('formatCheckedAt：合法时间戳输出本地日期时间，无值/非法值显示 —', () => {
    expect(formatCheckedAt(1765000000)).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    expect(formatCheckedAt(null)).toBe('—')
    expect(formatCheckedAt(undefined)).toBe('—')
    expect(formatCheckedAt(0)).toBe('—')
    expect(formatCheckedAt(Number.NaN)).toBe('—')
  })

  it('formatListAge：刚刚 / 分钟 / 小时 / 天，无值显示 —', () => {
    expect(formatListAge(30)).toBe('刚刚')
    expect(formatListAge(300)).toBe('5 分钟前')
    expect(formatListAge(3600)).toBe('1 小时前')
    expect(formatListAge(3 * 86400)).toBe('3 天前')
    expect(formatListAge(null)).toBe('—')
    expect(formatListAge(undefined)).toBe('—')
    expect(formatListAge(Number.NaN)).toBe('—')
    expect(formatListAge(-1)).toBe('—')
  })
})

describe('useSystemUpdates', () => {
  it('首载 GET /system/updates，带 45 秒超时；重新检查递增 token 并带 refresh=1', async () => {
    mocks.useQuery.mockReturnValue({ data: undefined, refetch: vi.fn() })
    const { result } = renderHook(() => useSystemUpdates())

    const first = mocks.useQuery.mock.calls[0][0] as {
      queryKey: unknown[]
      queryFn: () => Promise<unknown>
      enabled: boolean
      staleTime: number
    }
    expect(first.queryKey).toEqual(['system-updates', 0])
    expect(first.enabled).toBe(true)
    expect(first.staleTime).toBe(SYSTEM_UPDATES_STALE_TIME)
    expect(first).not.toHaveProperty('refetchInterval')

    await first.queryFn()
    expect(mocks.get).toHaveBeenLastCalledWith('/system/updates', {
      timeoutMs: SYSTEM_UPDATES_TIMEOUT_MS,
    })

    act(() => result.current.refresh())

    const second = mocks.useQuery.mock.calls.at(-1)![0] as {
      queryKey: unknown[]
      queryFn: () => Promise<unknown>
    }
    expect(second.queryKey).toEqual(['system-updates', 1])
    await second.queryFn()
    expect(mocks.get).toHaveBeenLastCalledWith('/system/updates', {
      query: { refresh: 1 },
      timeoutMs: SYSTEM_UPDATES_TIMEOUT_MS,
    })
  })
})
