/* 状态灯：形态 + 颜色 + 文字，三者齐全（设计系统 v1 §6 / v2 §12.1）。
 * 灯的 CSS 在 globals.css 的 .lamp / .lamp-*；这里只负责语义与文字。 */

import { cn } from '@/lib/utils'

export type LampTone =
  | 'ok'
  | 'off'
  | 'muted'
  | 'warn'
  | 'danger'
  | 'unknown'
  | 'failed'
  | 'running'
  | 'pending'
  | 'skipped'
  | 'deferred'
  | 'rolled_back'
  | 'rollback_failed'

export interface StatusLampProps {
  tone: LampTone
  label?: string
  className?: string
}

export function StatusLamp({ tone, label, className }: StatusLampProps) {
  const live = tone === 'ok' || tone === 'running'
  return (
    <span className={cn('inline-flex min-w-0 items-center gap-1.5', className)} data-tone={tone}>
      <span className={cn('lamp', 'lamp-' + tone, live && 'lamp-live')} aria-hidden="true" />
      {label ? <span className="truncate">{label}</span> : null}
      {!label ? <span className="sr-only">{tone}</span> : null}
    </span>
  )
}