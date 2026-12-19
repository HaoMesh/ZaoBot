/* 拒绝提案：可选备注，成功后刷新列表。
 *
 * 拒绝是不可逆的（状态只允许从 draft 迁出一次），但没有执行副作用；
 * 备注会写进审计 detail，因此留空也可以。 */

import { useEffect, useId, useState } from 'react'
import { Loader2Icon } from 'lucide-react'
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
import { Textarea } from '@/components/ui/textarea'
import { draftTitle, type DraftItem } from '@/lib/automation'
import { draftsErrorText, rejectDraft } from '@/lib/drafts'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

export interface RejectDraftDialogProps {
  draft: DraftItem | null
  onOpenChange: (open: boolean) => void
  onRejected: () => void
}

export function RejectDraftDialog({ draft, onOpenChange, onRejected }: RejectDraftDialogProps) {
  const { api } = useServices()
  const noteId = useId()
  const [note, setNote] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (draft) {
      setNote('')
      setError(null)
      setBusy(false)
    }
  }, [draft])

  async function submit() {
    if (!draft || busy) return
    setBusy(true)
    setError(null)
    try {
      await rejectDraft(api, draft.id, note.trim())
      toast.success('已拒绝提案')
      onRejected()
    } catch (reason) {
      setError(draftsErrorText(reason))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open={draft != null}
      onOpenChange={(open) => {
        if (!open && busy) return
        if (!open) setNote('')
        onOpenChange(open)
      }}
    >
      <DialogContent className="sm:max-w-md" showCloseButton={!busy}>
        <DialogHeader>
          <DialogTitle>拒绝提案</DialogTitle>
          <DialogDescription className="break-words">
            {draft ? '「' + draftTitle(draft) + '」将被标记为已拒绝，不会执行。' : null}
          </DialogDescription>
        </DialogHeader>

        <Field>
          <FieldLabel htmlFor={noteId}>备注（可选）</FieldLabel>
          <Textarea
            id={noteId}
            value={note}
            disabled={busy}
            rows={3}
            maxLength={500}
            placeholder="例如：参数不对，请重新提议"
            onChange={(event) => {
              setNote(event.target.value)
              if (error) setError(null)
            }}
          />
          <FieldDescription>备注会写进审计；留空也可以拒绝。</FieldDescription>
        </Field>

        {error ? (
          <Alert variant="destructive">
            <AlertTitle>拒绝失败</AlertTitle>
            <AlertDescription className="break-words">{error}</AlertDescription>
          </Alert>
        ) : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button variant="danger" disabled={busy} onClick={() => void submit()}>
            {busy ? (
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
            ) : null}
            {busy ? '拒绝中…' : '拒绝'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}