import { act, renderHook } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { useVisibilityRefetch, useVisiblePolling } from './use-visible-polling'

function setVisibility(value: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', {
    configurable: true,
    get: () => value,
  })
}

describe('可见时轮询', () => {
  it('可见返回 10 秒；隐藏返回 false（停止）', () => {
    setVisibility('visible')
    const { result } = renderHook(() => useVisiblePolling(10000))
    expect(result.current).toBe(10000)

    act(() => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    expect(result.current).toBe(false)

    act(() => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    expect(result.current).toBe(10000)
  })

  it('hidden → visible 立即补拉一次，持续可见不重复', () => {
    setVisibility('hidden')
    const refetch = vi.fn()
    renderHook(() => useVisibilityRefetch(refetch))
    expect(refetch).not.toHaveBeenCalled()

    act(() => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    expect(refetch).toHaveBeenCalledTimes(1)

    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    expect(refetch).toHaveBeenCalledTimes(1)

    act(() => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    act(() => {
      setVisibility('visible')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    expect(refetch).toHaveBeenCalledTimes(2)
  })
})
describe('可见性 hook 的清理（D1）', () => {
  it('ms 可指定；卸载后移除 visibility 监听，不再更新返回值', () => {
    setVisibility('visible')
    const remove = vi.spyOn(document, 'removeEventListener')
    const { result, unmount } = renderHook(() => useVisiblePolling(3000))
    expect(result.current).toBe(3000)

    unmount()
    expect(remove.mock.calls.some((call) => call[0] === 'visibilitychange')).toBe(true)
    act(() => {
      setVisibility('hidden')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    expect(result.current).toBe(3000)
    remove.mockRestore()
  })
})
