/* 列表页脚：页码 / 总数 + 上一页 / 下一页。
 *
 * 只在 pageCount > 1 时渲染；空态与短列表不出现页脚。
 * 视觉对齐审计页页脚（一条 border-t、text-xs、icon 按钮），
 * 并允许把自动刷新说明放在同一行的右侧，避免上下叠两个 footer。
 */

import type { ReactNode } from 'react'
import { ChevronLeftIcon, ChevronRightIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'

export interface ListPagerProps {
  page: number
  pageCount: number
  total: number
  onPageChange: (page: number) => void
  /** 自动刷新 / 截断说明；窄屏隐藏，保证页脚单行不溢出。 */
  note?: ReactNode
  className?: string
}

export function ListPager({
  page,
  pageCount,
  total,
  onPageChange,
  note,
  className,
}: ListPagerProps) {
  if (pageCount <= 1) return null

  return (
    <div
      data-slot="list-pager"
      className={cn(
        'flex min-h-11 min-w-0 flex-wrap items-center justify-between gap-2 border-t px-4 py-2 text-xs text-ink-3',
        className,
      )}
    >
      <p className="num min-w-0" aria-live="polite">
        第 {page} / {pageCount} 页 · 共 {total} 条
      </p>
      <div className="flex min-w-0 items-center justify-end gap-2">
        {note ? (
          <span className="hidden min-w-0 max-w-[52ch] truncate text-xs text-ink-3 min-[640px]:inline">
            {note}
          </span>
        ) : null}
        <Button
          type="button"
          size="icon-sm"
          variant="outline"
          aria-label="上一页"
          disabled={page <= 1}
          className="max-[959px]:size-10"
          onClick={() => onPageChange(page - 1)}
        >
          <ChevronLeftIcon />
        </Button>
        <Button
          type="button"
          size="icon-sm"
          variant="outline"
          aria-label="下一页"
          disabled={page >= pageCount}
          className="max-[959px]:size-10"
          onClick={() => onPageChange(page + 1)}
        >
          <ChevronRightIcon />
        </Button>
      </div>
    </div>
  )
}
