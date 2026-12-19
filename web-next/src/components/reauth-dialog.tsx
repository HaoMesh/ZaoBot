/* 当前密码再认证（C2b）：全局密码框。
 *
 * 两种用法：
 *   1. 命令式钩子：const { ask, dialog } = useReauth();
 *      const password = await ask({ title, description });  // 取消 → null
 *   2. ServicesProvider 注入 createRuns 中央兜底：真实执行收到 400
 *      reauth_required 时自动弹一次，带密码重试；reauth_failed 继续提示。
 *
 * 红线：密码只存在于不受控 input 的 DOM 值里，提交后立刻清空；
 * 不放进 React state、不进 URL/缓存/日志/toast。 */

import { useCallback, useEffect, useId, useRef, useState } from 'react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import type { ReauthPromptOptions } from '@/lib/runs'

export interface ReauthDialogProps {
  open: boolean
  title?: string
  description?: string
  error?: string
  onCancel: () => void
  onSubmit: (password: string) => void
}

export function ReauthDialog({
  open,
  title = '需要当前密码',
  description = '这个操作会改动系统关键配置，执行前需要重新验证当前密码。密码只用于本次请求。',
  error,
  onCancel,
  onSubmit,
}: ReauthDialogProps) {
  const inputRef = useRef<HTMLInputElement>(null)
  const inputId = useId()
  const [localError, setLocalError] = useState<string | null>(null)

  /* 每次打开都从空白开始；关闭时也清掉 DOM 里的口令。 */
  useEffect(() => {
    if (!open) {
      if (inputRef.current) inputRef.current.value = ''
      return
    }
    setLocalError(null)
    if (inputRef.current) inputRef.current.value = ''
    const timer = window.setTimeout(() => inputRef.current?.focus(), 0)
    return () => window.clearTimeout(timer)
  }, [open, error])

  function submit() {
    const value = inputRef.current ? inputRef.current.value : ''
    if (value === '') {
      setLocalError('请输入当前密码')
      return
    }
    setLocalError(null)
    onSubmit(value)
  }

  function cancel() {
    if (inputRef.current) inputRef.current.value = ''
    setLocalError(null)
    onCancel()
  }

  const shownError = localError || error || null

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value) cancel() }}>
      <DialogContent className="sm:max-w-sm" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription className="sr-only">{title}</DialogDescription>
        </DialogHeader>
        <p className="text-sm text-ink-2">{description}</p>
        <Field data-invalid={shownError ? true : undefined}>
          <FieldLabel htmlFor={inputId}>当前密码</FieldLabel>
          <Input
            id={inputId}
            ref={inputRef}
            type="password"
            autoComplete="off"
            spellCheck={false}
            aria-invalid={shownError ? true : undefined}
            defaultValue=""
            onChange={() => {
              if (localError) setLocalError(null)
            }}
            onKeyDown={(event) => {
              if (event.key !== 'Enter') return
              event.preventDefault()
              submit()
            }}
          />
          <FieldDescription>密码只用于这一次请求，提交后清空，不写入日志。</FieldDescription>
        </Field>
        {shownError ? (
          <Alert variant="destructive">
            <AlertTitle>需要当前密码</AlertTitle>
            <AlertDescription>{shownError}</AlertDescription>
          </Alert>
        ) : null}
        <DialogFooter>
          <Button variant="outline" onClick={cancel}>取消</Button>
          <Button type="button" onClick={submit}>继续执行</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

export interface ReauthHook {
  ask: (options?: ReauthPromptOptions) => Promise<string | null>
  dialog: React.ReactNode
}

/** 页面/Provider 级密码框。同一时间只有一个；上一个未结束时按取消结束。 */
export function useReauth(): ReauthHook {
  const [options, setOptions] = useState<ReauthPromptOptions | null>(null)
  const resolver = useRef<((value: string | null) => void) | null>(null)

  const ask = useCallback((next: ReauthPromptOptions = {}) => {
    return new Promise<string | null>((resolve) => {
      resolver.current?.(null)
      resolver.current = resolve
      setOptions(next)
    })
  }, [])

  const finish = useCallback((value: string | null) => {
    const resolve = resolver.current
    resolver.current = null
    setOptions(null)
    resolve?.(value)
  }, [])

  const dialog = (
    <ReauthDialog
      open={options != null}
      title={options?.title}
      description={options?.description}
      error={options?.error}
      onSubmit={(password) => finish(password)}
      onCancel={() => finish(null)}
    />
  )

  return { ask, dialog }
}
