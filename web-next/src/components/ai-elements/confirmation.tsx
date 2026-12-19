/* AI Elements 风格的确认条：Item + ItemContent/Title/Description/Actions。
 *
 * 只负责版式与视觉语气；批准/拒绝的决策逻辑、禁用条件与 busy 文案仍由调用方持有，
 * 避免把安全边界藏进展示组件。用于待批准详情底部等需要人确认的位置。 */

import * as React from 'react'
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle } from '@/components/ui/item'
import { cn } from '@/lib/utils'

const CONFIRMATION_TONES = {
  default: 'border-border',
  warn: 'border-warn/40 bg-warn-soft',
  danger: 'border-danger/40 bg-danger-soft',
} as const

export type ConfirmationTone = keyof typeof CONFIRMATION_TONES

function Confirmation({
  className,
  tone = 'default',
  ...props
}: React.ComponentProps<typeof Item> & { tone?: ConfirmationTone }) {
  return (
    <Item
      role="group"
      variant="outline"
      data-tone={tone}
      className={cn(
        'w-full min-w-0 flex-col items-stretch gap-2.5 rounded-lg p-3',
        CONFIRMATION_TONES[tone],
        className,
      )}
      {...props}
    />
  )
}

function ConfirmationContent({ className, ...props }: React.ComponentProps<typeof ItemContent>) {
  return <ItemContent className={cn('min-w-0 gap-0.5', className)} {...props} />
}

function ConfirmationTitle({ className, ...props }: React.ComponentProps<typeof ItemTitle>) {
  return <ItemTitle className={cn('line-clamp-none flex-wrap break-words', className)} {...props} />
}

function ConfirmationDescription({
  className,
  ...props
}: React.ComponentProps<typeof ItemDescription>) {
  return (
    <ItemDescription
      className={cn('line-clamp-none break-words text-xs leading-relaxed', className)}
      {...props}
    />
  )
}

function ConfirmationActions({ className, ...props }: React.ComponentProps<typeof ItemActions>) {
  return <ItemActions className={cn('mt-0.5 flex-wrap gap-2', className)} {...props} />
}

export {
  Confirmation,
  ConfirmationContent,
  ConfirmationTitle,
  ConfirmationDescription,
  ConfirmationActions,
}
