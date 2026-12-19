/* 总览与监控共用的页头：标题 / 说明 / 右侧工具行。
 *
 * 版式与磁盘、安全等页面一致：宽屏标题在左、工具在右一行对齐；窄屏上下两行，
 * 工具行占满宽度并允许换行，避免把范围切换和刷新挤成一团。
 * 这里只负责摆放，具体按钮/切换由调用方通过 actions 传入。 */

import type { ReactNode } from 'react'
import type { LucideIcon } from 'lucide-react'
import { cn } from '@/lib/utils'

export function PageHeader({
  title,
  icon: Icon,
  description,
  actions,
  className,
}: {
  title: string
  icon?: LucideIcon
  description: ReactNode
  actions?: ReactNode
  className?: string
}) {
  return (
    <header
      className={cn(
        'flex min-w-0 flex-col gap-3 min-[800px]:flex-row min-[800px]:items-end min-[800px]:justify-between',
        className,
      )}
    >
      <div className="min-w-0">
        <h1 className="flex min-w-0 items-center gap-2">
          {Icon ? <Icon className="size-5 shrink-0 text-ink-3" aria-hidden="true" /> : null}
          <span className="min-w-0">{title}</span>
        </h1>
        <p className="mt-1 max-w-[75ch] text-sm text-ink-3">{description}</p>
      </div>
      <div className="flex w-full min-w-0 flex-wrap items-center gap-2 min-[800px]:w-auto min-[800px]:shrink-0 min-[800px]:justify-end">
        {actions}
      </div>
    </header>
  )
}
