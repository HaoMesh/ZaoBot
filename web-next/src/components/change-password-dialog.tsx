import { useEffect, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Field, FieldDescription, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { useServices } from '@/lib/services'
import { ApiError } from '@/lib/api'

const LIMIT = 128

function readable(error: unknown): string {
  if (error instanceof ApiError) return error.display
  if (error instanceof Error) return error.message
  return String(error)
}

/** 与后端 core::auth::validate_password_strength 一致的前端检查。 */
export function validatePasswordForm({ current, next, confirm }: { current: string; next: string; confirm: string }) {
  if (!current) return '请输入当前密码'
  if (next.length < 8) return '密码至少 8 位'
  if (next.length > LIMIT) return '密码不能超过 128 位'
  if (next.trim() !== next) return '密码首尾不能有空格'
  if (next === current) return '新密码不能与当前密码相同'
  if (next !== confirm) return '两次输入的新密码不一致'
  return null
}

export function ChangePasswordDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const { changePassword } = useServices()
  const [current, setCurrent] = useState('')
  const [next, setNext] = useState('')
  const [confirm, setConfirm] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!open) return
    setCurrent('')
    setNext('')
    setConfirm('')
    setError(null)
    setBusy(false)
  }, [open])

  async function submit(event: React.FormEvent) {
    event.preventDefault()
    if (busy) return
    const problem = validatePasswordForm({ current, next, confirm })
    if (problem) {
      setError(problem)
      return
    }
    setError(null)
    setBusy(true)
    try {
      await changePassword(current, next)
      setBusy(false)
      onOpenChange(false)
    } catch (reason) {
      setBusy(false)
      setError(readable(reason))
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!busy) onOpenChange(value) }}>
      <DialogContent className="max-w-sm">
        <DialogHeader>
          <DialogTitle>修改密码</DialogTitle>
          <DialogDescription>修改后所有设备的登录状态都会失效。</DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="flex flex-col gap-4">
          <FieldGroup>
            <Field>
              <FieldLabel htmlFor="cpd-current">当前密码</FieldLabel>
              <Input id="cpd-current" type="password" autoComplete="current-password" value={current} onChange={(event) => setCurrent(event.target.value)} />
            </Field>
            <Field>
              <FieldLabel htmlFor="cpd-next">新密码</FieldLabel>
              <Input id="cpd-next" type="password" autoComplete="new-password" value={next} onChange={(event) => setNext(event.target.value)} />
              <FieldDescription>至少 8 位，不能以空格开头或结尾。</FieldDescription>
            </Field>
            <Field>
              <FieldLabel htmlFor="cpd-confirm">确认新密码</FieldLabel>
              <Input id="cpd-confirm" type="password" autoComplete="new-password" value={confirm} onChange={(event) => setConfirm(event.target.value)} />
            </Field>
            {error ? <p className="text-sm text-danger" role="alert">{error}</p> : null}
          </FieldGroup>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>取消</Button>
            <Button type="submit" disabled={busy}>{busy ? '修改中…' : '修改密码'}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}