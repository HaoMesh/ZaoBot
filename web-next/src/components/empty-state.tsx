/* 空状态：shadcn Empty 的语义封装。标题/说明/动作/图标四件套。 */

import type { LucideIcon } from 'lucide-react'
import { cn } from '@/lib/utils'
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from '@/components/ui/empty'

export interface EmptyStateProps {
  title: React.ReactNode
  body?: React.ReactNode
  action?: React.ReactNode
  icon?: LucideIcon
  className?: string
}

export function EmptyState({ title, body, action, icon: Icon, className }: EmptyStateProps) {
  return (
    <Empty className={cn('border border-dashed border-border bg-card/40', className)}>
      <EmptyHeader>
        {Icon ? (
          <EmptyMedia variant="icon">
            <Icon aria-hidden="true" />
          </EmptyMedia>
        ) : null}
        <EmptyTitle>{title}</EmptyTitle>
        {body ? <EmptyDescription>{body}</EmptyDescription> : null}
      </EmptyHeader>
      {action ? <EmptyContent>{action}</EmptyContent> : null}
    </Empty>
  )
}