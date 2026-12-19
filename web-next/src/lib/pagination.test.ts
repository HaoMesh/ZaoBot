/* 客户端分页 hook：页数、切片、resetKey 回第 1 页与夹页。 */

import { act, renderHook } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { LIST_PAGE_SIZE, useClientPage } from './pagination'

function items(count: number): number[] {
  return Array.from({ length: count }, (_, index) => index + 1)
}

function renderPages(initialItems: number[], initialKey = '') {
  return renderHook(
    ({ rows, resetKey }: { rows: number[]; resetKey: string }) => useClientPage(rows, resetKey),
    { initialProps: { rows: initialItems, resetKey: initialKey } },
  )
}

describe('useClientPage', () => {
  it('默认页大小是 50', () => {
    expect(LIST_PAGE_SIZE).toBe(50)
  })

  it('0 条：仍算第 1 页，切片为空', () => {
    const { result } = renderPages([])
    expect(result.current.page).toBe(1)
    expect(result.current.pageCount).toBe(1)
    expect(result.current.total).toBe(0)
    expect(result.current.pageItems).toEqual([])
  })

  it('1 条：只有 1 页', () => {
    const { result } = renderPages(items(1))
    expect(result.current.pageCount).toBe(1)
    expect(result.current.pageItems).toEqual([1])
  })

  it('50 条：正好 1 页，不出现第 2 页', () => {
    const { result } = renderPages(items(50))
    expect(result.current.pageCount).toBe(1)
    expect(result.current.pageItems).toHaveLength(50)
    act(() => result.current.setPage(2))
    expect(result.current.page).toBe(1)
    expect(result.current.pageItems).toHaveLength(50)
  })

  it('51 条：第 2 页只有第 51 条', () => {
    const { result } = renderPages(items(51))
    expect(result.current.pageCount).toBe(2)
    expect(result.current.pageItems).toHaveLength(50)
    act(() => result.current.setPage(2))
    expect(result.current.page).toBe(2)
    expect(result.current.pageItems).toEqual([51])
  })

  it('120 条：3 页，末页 20 条', () => {
    const { result } = renderPages(items(120))
    expect(result.current.pageCount).toBe(3)
    act(() => result.current.setPage(3))
    expect(result.current.page).toBe(3)
    expect(result.current.pageItems).toHaveLength(20)
    expect(result.current.pageItems[0]).toBe(101)
    expect(result.current.pageItems[19]).toBe(120)
  })

  it('resetKey 变化回到第 1 页', () => {
    const { result, rerender } = renderPages(items(120), 'all')
    act(() => result.current.setPage(3))
    expect(result.current.page).toBe(3)

    rerender({ rows: items(120), resetKey: 'search' })
    expect(result.current.page).toBe(1)
    expect(result.current.pageItems[0]).toBe(1)
  })

  it('items 变少时把页码夹到最后一页', () => {
    const { result, rerender } = renderPages(items(120), 'all')
    act(() => result.current.setPage(3))
    expect(result.current.page).toBe(3)

    rerender({ rows: items(51), resetKey: 'all' })
    expect(result.current.page).toBe(2)
    expect(result.current.pageItems).toEqual([51])

    rerender({ rows: items(10), resetKey: 'all' })
    expect(result.current.page).toBe(1)
    expect(result.current.pageItems).toHaveLength(10)
  })

  it('setPage 越界会夹在 1..pageCount', () => {
    const { result } = renderPages(items(120))
    act(() => result.current.setPage(99))
    expect(result.current.page).toBe(3)
    act(() => result.current.setPage(0))
    expect(result.current.page).toBe(1)
    act(() => result.current.setPage(-4))
    expect(result.current.page).toBe(1)
    act(() => result.current.setPage(Number.NaN))
    expect(result.current.page).toBe(1)
  })

  it('resetKey 变化与 items 同时变少也只回到新列表第 1 页', () => {
    const { result, rerender } = renderPages(items(120), 'all')
    act(() => result.current.setPage(3))
    rerender({ rows: items(3), resetKey: 'filtered' })
    expect(result.current.page).toBe(1)
    expect(result.current.pageCount).toBe(1)
    expect(result.current.pageItems).toEqual([1, 2, 3])
  })

  it('自定义页大小', () => {
    const { result } = renderHook(({ rows }) => useClientPage(rows, '', 10), {
      initialProps: { rows: items(25) },
    })
    expect(result.current.pageCount).toBe(3)
    expect(result.current.pageItems).toHaveLength(10)
  })

  it('空数组配非首页存储值：重置后仍为第 1 页、空切片', () => {
    const { result, rerender } = renderPages(items(120), 'all')
    act(() => result.current.setPage(2))
    rerender({ rows: [], resetKey: 'all' })
    expect(result.current.page).toBe(1)
    expect(result.current.pageCount).toBe(1)
    expect(result.current.pageItems).toEqual([])
  })
})
