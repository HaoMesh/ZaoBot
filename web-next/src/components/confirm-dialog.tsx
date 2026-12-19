/* 确认门：危险操作的一步确认。
 *
 * 两种用法：
 *   1. 受控组件 <ConfirmDialog open ... onConfirm onCancel />。
 *   2. 命令式钩子 const { confirm, dialog } = useConfirm(); await confirm({...})。
 *      hook 把 dialog 渲染在页面里（每个页面一份），Promise<boolean> 与 v1 的
 *      services.confirm 形状一致。
 *
 * requireText：必须逐字输入指定文本才能提交；tone='danger' 用危险按钮。
 * Esc / 取消 / 点关闭都 resolve(false)。 */

import { useCallback, useEffect, useId, useRef, useState } from 'react'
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

export interface ConfirmOptions {
  title: string
  body?: React.ReactNode
  confirmLabel?: string
  cancelLabel?: string
  tone?: 'default' | 'danger'
  requireText?: string
}

export interface ConfirmDialogProps extends ConfirmOptions {
  open: boolean
  busy?: boolean
  onConfirm: () => void
  onCancel: () => void
  /**
   * 确认时把用户键入的文本交给调用方（`useConfirmText` 用）。
   * 不传时行为与原来完全一致：只调用 `onConfirm`。
   */
  onConfirmText?: (text: string) => void
}

export function ConfirmDialog({
  open,
  title,
  body,
  confirmLabel = '确认',
  cancelLabel = '取消',
  tone = 'default',
  requireText,
  busy = false,
  onConfirm,
  onCancel,
  onConfirmText,
}: ConfirmDialogProps) {
  const [text, setText] = useState('')
  const inputRef = useRef<HTMLInputElement>(null)
  const inputId = useId()

  useEffect(() => {
    if (open) setText('')
  }, [open, requireText, title])

  useEffect(() => {
    if (open && requireText) {
      const timer = window.setTimeout(() => inputRef.current?.focus(), 0)
      return () => window.clearTimeout(timer)
    }
    return undefined
  }, [open, requireText])

  const matched = !requireText || text === requireText

  function submit() {
    if (busy || !matched) return
    onConfirm()
    onConfirmText?.(text)
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (!value) onCancel()
      }}
    >
      <DialogContent className="sm:max-w-sm" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription className="sr-only">{title}</DialogDescription>
        </DialogHeader>
        {body != null ? <div className="min-w-0 break-words text-sm text-ink-2">{body}</div> : null}
        {requireText ? (
          <Field data-invalid={!matched ? true : undefined}>
            <FieldLabel htmlFor={inputId}>输入确认</FieldLabel>
            <FieldDescription className="min-w-0">
              请输入{' '}
              <code className="mono inline-block max-w-full break-all whitespace-normal rounded bg-muted px-1">
                {requireText}
              </code>{' '}
              以确认
            </FieldDescription>
            <Input
              id={inputId}
              ref={inputRef}
              className="mono"
              autoComplete="off"
              value={text}
              aria-invalid={!matched}
              onChange={(event) => setText(event.target.value)}
              onKeyDown={(event) => {
                if (event.key !== 'Enter') return
                event.preventDefault()
                submit()
              }}
            />
          </Field>
        ) : null}
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onCancel}>
            {cancelLabel}
          </Button>
          <Button variant={tone === 'danger' ? 'danger' : 'default'} disabled={busy || !matched} onClick={submit}>
            {busy ? '执行中…' : confirmLabel}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

export interface ConfirmHook {
  confirm: (options: ConfirmOptions) => Promise<boolean>
  dialog: React.ReactNode
}

/** 页面级确认门。同一时间只有一个；上一个未结束时按「取消」结束。 */
export function useConfirm(): ConfirmHook {
  const [options, setOptions] = useState<ConfirmOptions | null>(null)
  const resolver = useRef<((value: boolean) => void) | null>(null)

  const confirm = useCallback((next: ConfirmOptions) => {
    return new Promise<boolean>((resolve) => {
      resolver.current?.(false)
      resolver.current = resolve
      setOptions(next)
    })
  }, [])

  const finish = useCallback((value: boolean) => {
    const resolve = resolver.current
    resolver.current = null
    setOptions(null)
    resolve?.(value)
  }, [])

  const dialog = (
    <ConfirmDialog
      open={options != null}
      title={options?.title ?? ''}
      body={options?.body}
      confirmLabel={options?.confirmLabel}
      cancelLabel={options?.cancelLabel}
      tone={options?.tone}
      requireText={options?.requireText}
      onConfirm={() => finish(true)}
      onCancel={() => finish(false)}
    />
  )

  return { confirm, dialog }
}
export interface ConfirmTextHook {
  /**
   * 与 `confirm` 相同的确认门，但把用户键入的文本交回调用方：
   * 取消（Esc / 取消 / 关闭）返回 `false`；确认返回键入的字符串
   * （没有 `requireText` 时为空串 `''`）。服务端 `confirm` 校验用它。
   */
  confirmText: (options: ConfirmOptions) => Promise<string | false>
  dialog: React.ReactNode
}

/** 页面级确认门（返回键入文本）。与 `useConfirm` 互不干扰，各渲染一份 dialog。 */
export function useConfirmText(): ConfirmTextHook {
  const [options, setOptions] = useState<ConfirmOptions | null>(null)
  const resolver = useRef<((value: string | false) => void) | null>(null)

  const confirmText = useCallback((next: ConfirmOptions) => {
    return new Promise<string | false>((resolve) => {
      resolver.current?.(false)
      resolver.current = resolve
      setOptions(next)
    })
  }, [])

  const finish = useCallback((value: string | false) => {
    const resolve = resolver.current
    resolver.current = null
    setOptions(null)
    resolve?.(value)
  }, [])

  const dialog = (
    <ConfirmDialog
      open={options != null}
      title={options?.title ?? ''}
      body={options?.body}
      confirmLabel={options?.confirmLabel}
      cancelLabel={options?.cancelLabel}
      tone={options?.tone}
      requireText={options?.requireText}
      onConfirm={() => {}}
      onConfirmText={(text) => finish(text)}
      onCancel={() => finish(false)}
    />
  )

  return { confirmText, dialog }
}
