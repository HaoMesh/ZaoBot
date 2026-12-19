/* 客户端分页：数据已经一次取回，列表页只在本地切片。
 *
 * 规则（C24-03）：
 * - 每页 50 条；pageCount 至少为 1（空列表也算第 1 页，方便页脚计算）。
 * - resetKey（搜索 / 过滤 / 排序）变化时回到第 1 页。
 * - items 变少时把页码夹到最后一页，刷新后不会停在空白页。
 */

import { useCallback, useEffect, useMemo, useState } from 'react'

export const LIST_PAGE_SIZE = 50

export interface ClientPage<T> {
  page: number
  setPage: (page: number) => void
  pageCount: number
  total: number
  pageItems: T[]
}

function normalizeSize(size: number): number {
  if (!Number.isFinite(size)) return LIST_PAGE_SIZE
  return Math.max(1, Math.floor(size))
}

function clampPage(value: number, pageCount: number): number {
  if (!Number.isFinite(value)) return 1
  return Math.min(Math.max(1, Math.floor(value)), pageCount)
}

export function useClientPage<T>(
  items: T[],
  resetKey: string,
  size = LIST_PAGE_SIZE,
): ClientPage<T> {
  const pageSize = normalizeSize(size)
  const total = items.length
  const pageCount = Math.max(1, Math.ceil(total / pageSize))

  const [state, setState] = useState({ key: resetKey, page: 1 })

  /* resetKey 变化后立即按第 1 页渲染，再在 effect 里同步存储值；
   * 这样搜索 / 过滤后的首帧不会闪一下旧页码。 */
  const page = state.key === resetKey ? clampPage(state.page, pageCount) : 1

  useEffect(() => {
    if (state.key !== resetKey) {
      setState({ key: resetKey, page: 1 })
      return
    }
    if (state.page !== page) setState({ key: resetKey, page })
  }, [state.key, state.page, resetKey, page])

  const setPage = useCallback(
    (next: number) => {
      setState({ key: resetKey, page: clampPage(next, pageCount) })
    },
    [resetKey, pageCount],
  )

  const pageItems = useMemo(() => {
    const start = (page - 1) * pageSize
    return items.slice(start, start + pageSize)
  }, [items, page, pageSize])

  return { page, setPage, pageCount, total, pageItems }
}
