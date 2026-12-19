/* 定义列表：站点详情与容器抽屉共用（F-03 原有实现抽到公共组件）。 */

import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'

export interface KeyValueItem {
  k: string
  v: ReactNode
  mono?: boolean
}

export function KeyValue({ items, className, columns = 1 }: { items: KeyValueItem[]; className?: string; columns?: 1 | 2 }) {
  return (
    <dl
      className={cn(
        'grid gap-x-6 gap-y-1.5 text-sm',
        columns === 2 ? 'grid-cols-[auto_minmax(0,1fr)] sm:grid-cols-[auto_minmax(0,1fr)_auto_minmax(0,1fr)]' : 'grid-cols-[auto_minmax(0,1fr)]',
        className,
      )}
    >
      {items.map((item) => {
        const empty = item.v == null || item.v === ''
        return (
          <div key={item.k} className="contents">
            <dt className="text-ink-3">{item.k}</dt>
            <dd
              className={cn('min-w-0 truncate', item.mono && 'mono')}
              title={typeof item.v === 'string' ? item.v : undefined}
            >
              {empty ? '—' : item.v}
            </dd>
          </div>
        )
      })}
    </dl>
  )
}