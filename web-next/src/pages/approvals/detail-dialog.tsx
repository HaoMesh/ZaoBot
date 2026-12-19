/* 待批准详情对话框：理由、参数、预演计划/报告与批准/拒绝。
 *
 * 不编辑参数、不提供任意执行：这里处理的是 Bot/API Key 已经写好的草稿。
 * 批准时：
 * - danger 剧本发送 confirm=true；
 * - detach=true，长执行在后台继续，响应带回 run id；
 * - requires_reauth 时先要求当前密码，取消则一个请求都不发。 */

import { useEffect, useState } from 'react'
import { AlertTriangleIcon, Loader2Icon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  CodeBlock,
  CodeBlockActions,
  CodeBlockContent,
  CodeBlockCopyButton,
  CodeBlockHeader,
  CodeBlockTitle,
} from '@/components/ui/code-block'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Skeleton } from '@/components/ui/skeleton'
import {
  Confirmation,
  ConfirmationActions,
  ConfirmationContent,
  ConfirmationDescription,
  ConfirmationTitle,
} from '@/components/ai-elements/confirmation'
import { errorText } from '@/components/resource-view'
import {
  draftStatusMeta,
  draftTitle,
  flattenPlan,
  isExpired,
  ttlText,
  type DraftItem,
} from '@/lib/automation'
import {
  approveDraft,
  draftStatusVariant,
  draftsErrorText,
  unwrapDraft,
  useDraftDetailQuery,
  type ApproveDraftResult,
} from '@/lib/drafts'
import { formatTimestamp } from '@/lib/env'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

function prettyJson(value: unknown): string {
  if (value == null) return '—'
  if (typeof value === 'string') {
    try {
      return JSON.stringify(JSON.parse(value), null, 2)
    } catch {
      return value
    }
  }
  try {
    return JSON.stringify(value, null, 2)
  } catch {
    return String(value)
  }
}

export interface DraftDetailDialogProps {
  draftId: string | null
  onClose: () => void
  onApproved: (result: ApproveDraftResult) => void
  onReject: (draft: DraftItem) => void
}

export function DraftDetailDialog({
  draftId,
  onClose,
  onApproved,
  onReject,
}: DraftDetailDialogProps) {
  const { api, reauth } = useServices()
  const query = useDraftDetailQuery(draftId)
  const draft = unwrapDraft(query.data)
  const meta = draftStatusMeta(draft)
  const [busy, setBusy] = useState<'approve' | null>(null)
  const [error, setError] = useState<string | null>(null)

  /* 换一条提案或重新打开时清掉上一次的动作错误。 */
  useEffect(() => {
    setError(null)
    setBusy(null)
  }, [draftId])

  const expired = Boolean(draft && draft.status === 'draft' && isExpired(draft))
  const canAct = Boolean(draft) && meta.actionable && !busy
  const plan = flattenPlan(draft?.dry_report)
  const paramsText = prettyJson(draft?.params)
  const planText = plan.map((line) => '$ ' + line).join('\n')
  const reportText = prettyJson(draft?.dry_report)

  async function approve() {
    if (!draft || !canAct) return
    let password: string | undefined
    if (draft.requires_reauth) {
      const value = await reauth.ask({
        title: '批准提案',
        description: '该剧本需要当前密码。',
      })
      if (value == null) return
      password = value
    }
    setBusy('approve')
    setError(null)
    try {
      const result = await approveDraft(api, draft.id, {
        danger: Boolean(draft.danger),
        detach: true,
        password,
      })
      toast.success('已批准并开始执行')
      onApproved(result)
    } catch (reason) {
      setError(draftsErrorText(reason))
      /* 典型失败是刚好过期或已被别人处理：立即重取详情与列表。 */
      void query.refetch()
    } finally {
      setBusy(null)
    }
  }

  return (
    <Dialog open={draftId != null} onOpenChange={(open) => { if (!open && !busy) onClose() }}>
      <DialogContent className="max-h-[88dvh] overflow-y-auto sm:max-w-2xl" showCloseButton={!busy}>
        <DialogHeader>
          <DialogTitle className="flex flex-wrap items-center gap-2">
            <span className="min-w-0 break-words">{draftTitle(draft)}</span>
            {draft ? <Badge variant={draftStatusVariant(draft)}>{meta.label}</Badge> : null}
            {draft?.danger ? <Badge variant="danger">谨慎</Badge> : null}
            {draft?.requires_reauth ? <Badge variant="warn">需密码</Badge> : null}
          </DialogTitle>
          <DialogDescription className="sr-only">提案详情</DialogDescription>
        </DialogHeader>

        {query.isPending && !draft ? (
          <div className="flex flex-col gap-2" role="status" aria-label="正在读取提案详情">
            <Skeleton className="h-5 w-48" />
            <Skeleton className="h-24 w-full" />
          </div>
        ) : null}

        {query.isError && !draft ? (
          <Alert variant="destructive">
            <AlertTitle>读取提案详情失败</AlertTitle>
            <AlertDescription>{errorText(query.error)}</AlertDescription>
            <AlertAction>
              <Button size="sm" variant="outline" onClick={() => void query.refetch()}>
                重试
              </Button>
            </AlertAction>
          </Alert>
        ) : null}

        {draft ? (
          <div className="flex min-w-0 flex-col gap-4">
            <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-ink-3">
              <span>
                剧本 <span className="mono text-ink-2">{draft.playbook_name || draft.playbook_id || '—'}</span>
                {draft.playbook_id && draft.playbook_name ? (
                  <span className="mono"> ({draft.playbook_id})</span>
                ) : null}
              </span>
              <span>提议人 {draft.created_by || '—'}</span>
              <span>创建 {formatTimestamp(draft.created_at)}</span>
              <span className={expired ? 'font-medium text-warn' : undefined}>
                {ttlText(draft.expires_in_secs)}
              </span>
            </div>

            {expired ? (
              <Alert variant="warning">
                <AlertTriangleIcon />
                <AlertTitle>提案已过期</AlertTitle>
                <AlertDescription>
                  30 分钟内未处理，提案不能再批准或拒绝。请让 Bot 重新提议。
                </AlertDescription>
              </Alert>
            ) : !meta.actionable ? (
              <Alert variant="warning">
                <AlertTitle>该提案已处理</AlertTitle>
                <AlertDescription>
                  当前状态为「{meta.label}」，不能再批准或拒绝。
                </AlertDescription>
              </Alert>
            ) : null}

            <section className="flex min-w-0 flex-col gap-1.5">
              <h3 className="text-sm font-semibold">理由</h3>
              <p className="text-sm whitespace-pre-wrap break-words text-ink-2">
                {draft.reason?.trim() || '（提议方未给理由）'}
              </p>
            </section>

            <section className="flex min-w-0 flex-col gap-1.5">
              <CodeBlock>
                <CodeBlockHeader>
                  <CodeBlockTitle role="heading" aria-level={3}>
                    参数
                  </CodeBlockTitle>
                  <CodeBlockActions>
                    <CodeBlockCopyButton value={paramsText} aria-label="复制参数" />
                  </CodeBlockActions>
                </CodeBlockHeader>
                <CodeBlockContent wrap className="max-h-48">
                  {paramsText}
                </CodeBlockContent>
              </CodeBlock>
              <p className="text-xs text-ink-3">参数由提议方填写，本页不能编辑。</p>
            </section>

            <section className="flex min-w-0 flex-col gap-1.5">
              {plan.length ? (
                <CodeBlock>
                  <CodeBlockHeader>
                    <CodeBlockTitle role="heading" aria-level={3}>
                      预演计划
                    </CodeBlockTitle>
                    <CodeBlockActions>
                      <CodeBlockCopyButton value={planText} aria-label="复制预演计划" />
                    </CodeBlockActions>
                  </CodeBlockHeader>
                  <CodeBlockContent wrap className="max-h-48">
                    {planText}
                  </CodeBlockContent>
                </CodeBlock>
              ) : (
                <>
                  <h3 className="text-sm font-semibold">预演计划</h3>
                  <p className="text-sm text-ink-3">预演报告没有计划行。</p>
                </>
              )}
            </section>

            <section className="flex min-w-0 flex-col gap-1.5">
              <CodeBlock>
                <CodeBlockHeader>
                  <CodeBlockTitle role="heading" aria-level={3}>
                    预演报告
                  </CodeBlockTitle>
                  <CodeBlockActions>
                    <CodeBlockCopyButton value={reportText} aria-label="复制预演报告" />
                  </CodeBlockActions>
                </CodeBlockHeader>
                <CodeBlockContent wrap className="max-h-64">
                  {reportText}
                </CodeBlockContent>
              </CodeBlock>
            </section>

            {error ? (
              <Alert variant="destructive">
                <AlertTitle>操作失败</AlertTitle>
                <AlertDescription className="break-words">{error}</AlertDescription>
              </Alert>
            ) : null}
          </div>
        ) : null}

        <DialogFooter className="sm:justify-stretch">
          <Confirmation
            aria-label="提案操作"
            tone={draft?.danger ? 'danger' : draft ? 'warn' : 'default'}
          >
            <ConfirmationContent>
              <ConfirmationTitle>操作</ConfirmationTitle>
              <ConfirmationDescription>
                {draft ? (
                  <>
                    <span className={draft.danger ? 'font-medium text-danger' : undefined}>
                      风险：{draft.danger ? '谨慎剧本，批准时会附带确认执行' : '常规剧本，批准后立即执行'}
                    </span>
                    {draft.requires_reauth ? <span> · 需当前密码</span> : null}
                    <span> · 有效期：{ttlText(draft.expires_in_secs)}</span>
                  </>
                ) : (
                  '读取提案后显示风险与有效期。'
                )}
              </ConfirmationDescription>
            </ConfirmationContent>
            <ConfirmationActions className="justify-end">
              <Button variant="outline" disabled={Boolean(busy)} onClick={onClose}>
                关闭
              </Button>
              <Button
                variant="outline"
                disabled={!canAct}
                onClick={() => {
                  if (draft && canAct) onReject(draft)
                }}
              >
                拒绝
              </Button>
              <Button
                variant={draft?.danger ? 'danger' : 'default'}
                disabled={!canAct}
                onClick={() => void approve()}
              >
                {busy === 'approve' ? (
                  <Loader2Icon data-icon="inline-start" className="animate-spin" />
                ) : null}
                {busy === 'approve' ? '批准中…' : '批准'}
              </Button>
            </ConfirmationActions>
          </Confirmation>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}