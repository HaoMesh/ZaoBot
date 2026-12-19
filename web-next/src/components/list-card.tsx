/* 列表外壳：系统列表页与容器页共用。
 *
 * 结构固定为「标题条（标题 + 计数 + 右侧提示/动作）→ 可选工具行 → 内容（表格贴边）
 * → 可选页脚」。表格自身不再包第二层边框，卡片是唯一外框。
 */

import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'
import { Card } from '@/components/ui/card'

export interface ListCardProps {
  title: ReactNode
  meta?: ReactNode
  hint?: ReactNode
  actions?: ReactNode
  toolbar?: ReactNode
  footer?: ReactNode
  children: ReactNode
  className?: string
  titleId?: string
}

export function ListCard({
  title,
  meta,
  hint,
  actions,
  toolbar,
  footer,
  children,
  className,
  titleId,
}: ListCardProps) {
  return (
    <Card className={cn('min-w-0 gap-0 overflow-hidden py-0', className)}>
      <div className="flex min-h-12 flex-wrap items-center justify-between gap-2 border-b px-4 py-3">
        <div className="flex min-w-0 items-baseline gap-2">
          <h2 id={titleId}>{title}</h2>
          {meta ? <span className="text-xs text-ink-3">{meta}</span> : null}
        </div>
        <div className="flex flex-wrap items-center justify-end gap-2">
          {hint ? <span className="text-xs text-ink-3">{hint}</span> : null}
          {actions}
        </div>
      </div>
      {toolbar ? (
        <div data-slot="list-toolbar" className="border-b px-4 py-2.5">
          {toolbar}
        </div>
      ) : null}
      {children}
      {footer ? <div className="border-t px-4 py-3">{footer}</div> : null}
    </Card>
  )
}

export function ListToolbar({
  children,
  className,
}: {
  children: ReactNode
  className?: string
}) {
  return (
    <div
      data-slot="list-toolbar-row"
      className={cn('flex flex-wrap items-center gap-2', className)}
    >
      {children}
    </div>
  )
}
