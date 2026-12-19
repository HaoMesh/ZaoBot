/* WAF 页签共用的小块：错误 Banner、能力边界、加载骨架、复制按钮。 */

import { useState } from 'react'
import { CheckIcon, CopyIcon, XIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { WAF_BOUNDARY_TEXT } from '@/lib/waf'

export interface WafActionError {
  title: string
  message: string
  hint?: string | null
}

export function ActionErrorBanner({
  error,
  onDismiss,
}: {
  error: WafActionError | null
  onDismiss: () => void
}) {
  if (!error) return null
  return (
    <Alert variant="destructive">
      <AlertTitle>{error.title}</AlertTitle>
      <AlertDescription>
        <span className="block">{error.message}</span>
        {error.hint ? <span className="block">{error.hint}</span> : null}
      </AlertDescription>
      <AlertAction>
        <Button variant="ghost" size="icon-sm" aria-label="关闭错误提示" onClick={onDismiss}>
          <XIcon />
        </Button>
      </AlertAction>
    </Alert>
  )
}

export function SettingsErrorBanner({ text }: { text: string | null | undefined }) {
  if (!text) return null
  return (
    <Alert variant="warning">
      <AlertTitle>WAF 设置无法读取</AlertTitle>
      <AlertDescription>{text}</AlertDescription>
    </Alert>
  )
}

/** 能力边界：固定可见，不藏进 tooltip。 */
export function CapabilityNote({ className }: { className?: string }) {
  return (
    <div className={className ?? 'rounded-md border border-border bg-muted/40 p-2.5 text-xs text-ink-2'}>
      <span className="font-medium text-ink">能力边界：</span>
      {WAF_BOUNDARY_TEXT}
    </div>
  )
}

export function LoadingCard({ title = '正在读取 WAF 状态…' }: { title?: string }) {
  return (
    <Card className="gap-0 py-0">
      <div className="flex flex-col gap-2 p-4" role="status">
        <span className="text-sm text-ink-3">{title}</span>
        <Skeleton className="h-5 w-40" />
        <Skeleton className="h-9 w-full" />
      </div>
    </Card>
  )
}

/** 复制 include 行。CSP 不允许内联脚本；只调 navigator.clipboard。 */
export function CopyTextButton({ text, label = '复制' }: { text: string; label?: string }) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle')

  async function copy() {
    try {
      if (!navigator.clipboard || typeof navigator.clipboard.writeText !== 'function') {
        setState('failed')
        return
      }
      await navigator.clipboard.writeText(text)
      setState('copied')
      window.setTimeout(() => setState('idle'), 2000)
    } catch {
      setState('failed')
    }
  }

  return (
    <Button
      type="button"
      variant="ghost"
      size="sm"
      aria-label={label}
      title={text}
      onClick={() => void copy()}
    >
      {state === 'copied' ? <CheckIcon data-icon="inline-start" /> : <CopyIcon data-icon="inline-start" />}
      {state === 'copied' ? '已复制' : state === 'failed' ? '复制失败' : label}
    </Button>
  )
}