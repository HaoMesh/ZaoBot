/* 抽屉：shadcn Sheet 的右侧面板封装。
 * Strict CSP 下遮罩用普通 div（sheet.tsx 已处理），这里只补标题/动作/关闭按钮。
 * Dialog/Sheet 必须始终有 Title；没有 description 时给一个 sr-only。 */

import type { ReactNode } from 'react'
import { XIcon } from 'lucide-react'
import { cn } from '@/lib/utils'
import { Button } from '@/components/ui/button'
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@/components/ui/sheet'

export interface SheetDrawerProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: ReactNode
  description?: ReactNode
  meta?: ReactNode
  actions?: ReactNode
  footer?: ReactNode
  children: ReactNode
  /** 宽度类名。只接受静态类（CSP；不要传 style）。 */
  widthClass?: string
  bodyClassName?: string
  contentClassName?: string
}

export function SheetDrawer({
  open,
  onOpenChange,
  title,
  description,
  meta,
  actions,
  footer,
  children,
  widthClass = 'w-[520px] data-[side=right]:w-[520px]',
  bodyClassName,
  contentClassName,
}: SheetDrawerProps) {
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent
        side="right"
        showCloseButton={false}
        className={cn(
          'flex flex-col gap-0 p-0',
          widthClass,
          'max-w-[92vw] sm:max-w-none data-[side=right]:sm:max-w-none',
          contentClassName,
        )}
      >
        <SheetHeader className="flex-row items-start justify-between gap-2 border-b p-4">
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <SheetTitle className="min-w-0">{title}</SheetTitle>
            {meta ? <div className="text-xs text-ink-3">{meta}</div> : null}
            <SheetDescription className="sr-only">
              {description ?? (typeof title === 'string' ? title : '抽屉内容')}
            </SheetDescription>
          </div>
          <div className="flex shrink-0 items-center gap-1">
            {actions}
            <Button
              variant="ghost"
              size="icon-sm"
              className="size-[28px] max-[959px]:size-[36px]"
              aria-label="关闭"
              onClick={() => onOpenChange(false)}
            >
              <XIcon />
            </Button>
          </div>
        </SheetHeader>
        <div className={cn('flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4', bodyClassName)}>
          {children}
        </div>
        {footer ? <div className="mt-auto border-t p-4">{footer}</div> : null}
      </SheetContent>
    </Sheet>
  )
}