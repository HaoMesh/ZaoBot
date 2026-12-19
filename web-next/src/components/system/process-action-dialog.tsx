/* 进程受控动作对话框（M22-04）。
 *
 * 三个动作（terminate/kill/renice）全部映射到 per-op 内置剧本，真实执行只走
 * `useServices().runs.dryThenRun`（POST /playbooks/{id}/run）。本组件不直接
 * 调 api.post，也没有任何 `/processes/...` 写请求。
 *
 * 安全契约：
 * - 当前密码只存在于不受控 input 的 DOM 值里（ref），提交后清空；
 * - 必须精确输入 `PID:comm`，后端动作层同样校验 confirm；
 * - renice 只接受 1..19 的增量，动作层再按当前 nice 封顶 19；
 * - 预演不需要密码；预演失败不会触发真实执行；
 * - 可用性来自 `/api/processes` 的 protected/actions_available，页面不复制
 *   保护名单；受保护/无身份/僵尸在界面上禁用并显示接口原因。
 */

import { useEffect, useRef, useState } from 'react'
import { PlayIcon, TriangleAlertIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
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
import { NativeSelect } from '@/components/ui/native-select'
import { useConfirm } from '@/components/confirm-dialog'
import { RunReport } from '@/components/run-report-dialog'
import { apiErrorCode } from '@/lib/api'
import {
  normalizeNice,
  processActionAvailability,
  processActionDef,
  processActionNeedsNice,
  processActionParams,
  processActionPreview,
  processConfirmText,
  processIdentity,
  PROCESS_ACTIONS,
  type ProcessActionOp,
} from '@/lib/process-actions'
import { formatStartTime, type ProcessItem } from '@/lib/processes'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

const PROCESS_RUN_TIMEOUT_MS = 30_000

export interface ProcessActionDialogProps {
  open: boolean
  item: ProcessItem | null
  op: ProcessActionOp | null
  onOpenChange: (open: boolean) => void
  onFinished?: (run: RunRecord | null) => void
}

export function ProcessActionDialog({
  open,
  item,
  op,
  onOpenChange,
  onFinished,
}: ProcessActionDialogProps) {
  const { runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()

  const [selectedOp, setSelectedOp] = useState<ProcessActionOp>(op ?? 'terminate')
  const [confirmText, setConfirmText] = useState('')
  const [niceText, setNiceText] = useState('5')
  const [confirmError, setConfirmError] = useState<string | null>(null)
  const [niceError, setNiceError] = useState<string | null>(null)
  const [passwordError, setPasswordError] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [result, setResult] = useState<RunRecord | null>(null)
  const [busy, setBusy] = useState<'dry' | 'run' | null>(null)
  const passwordRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (!open) {
      if (passwordRef.current) passwordRef.current.value = ''
      return
    }
    setSelectedOp(op ?? 'terminate')
    setConfirmText('')
    setNiceText('5')
    setConfirmError(null)
    setNiceError(null)
    setPasswordError(null)
    setActionError(null)
    setFailure(null)
    setResult(null)
    setBusy(null)
    if (passwordRef.current) passwordRef.current.value = ''
    // 只在打开或换目标/动作时重置。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, op, item?.pid, item?.start_ticks])

  const def = processActionDef(selectedOp)
  const identity = processIdentity(item)
  const expectedConfirm = processConfirmText(item)
  const availability = processActionAvailability(selectedOp, item)
  const needsNice = processActionNeedsNice(selectedOp)
  const isBusy = busy !== null
  const targetLabel = identity
    ? 'PID ' + identity.pid + '（' + identity.comm + '）'
    : item?.pid
      ? 'PID ' + item.pid
      : '进程'

  function validate(): number | null {
    let ok = true
    if (confirmText !== expectedConfirm) {
      setConfirmError('请精确输入 `' + expectedConfirm + '`（含冒号与进程名，大小写敏感）')
      ok = false
    } else {
      setConfirmError(null)
    }
    let delta: number | null = null
    if (needsNice) {
      delta = normalizeNice(niceText)
      if (delta === null) {
        setNiceError('nice 增量必须是 1-19 的整数')
        ok = false
      } else {
        setNiceError(null)
      }
    }
    return ok ? (needsNice ? delta : 0) : null
  }

  async function submit(kind: 'dry' | 'run') {
    if (isBusy || !op) return
    setActionError(null)
    setFailure(null)
    setResult(null)
    setPasswordError(null)

    if (!availability.enabled) {
      setActionError(availability.reason || '当前进程不支持该动作')
      return
    }
    const nice = validate()
    if (nice === null) return
    const params = processActionParams(selectedOp, item, confirmText, nice)
    if (!params) {
      setActionError('进程身份不完整（可能已退出），请关闭对话框并刷新进程列表')
      return
    }

    if (kind === 'run') {
      // 危险确认在前，密码读取在后（与 PlaybookRunDialog / ServiceActionDialog 一致）。
      const approved = await confirm({
        tone: 'danger',
        title: '确认' + def.label + '：' + targetLabel,
        body: (
          <span>
            {def.consequence}
            <br />
            执行会真的改动这台机器；预演不能替代确认。本次执行需要输入当前密码。
          </span>
        ),
        confirmLabel: '确认' + def.label,
      })
      if (!approved) return
    }

    let password: string | undefined
    if (kind === 'run') {
      const value = passwordRef.current ? passwordRef.current.value : ''
      if (value === '') {
        setPasswordError('请输入当前密码')
        queueMicrotask(() => passwordRef.current?.focus())
        return
      }
      password = value
    }

    try {
      if (kind === 'dry') {
        setBusy('dry')
        const run = await runs.execute(def.playbook, params, {
          dry: true,
          timeoutMs: PROCESS_RUN_TIMEOUT_MS,
        })
        setResult(run)
        if (!run || run.status !== 'dry_run') {
          setFailure('预演没有通过，未改动系统。' + failureText(run))
        } else {
          toast.success('预演完成')
        }
        onFinished?.(run)
      } else {
        setBusy('dry')
        const outcome = await runs.dryThenRun(def.playbook, params, {
          timeoutMs: PROCESS_RUN_TIMEOUT_MS,
          password,
          onStage: (stage) => setBusy(stage),
        })
        setResult(outcome.run)
        if (!outcome.ok) {
          setFailure(
            (outcome.stage === 'dry' ? '预演没有通过，未改动系统。' : '执行失败。') +
              failureText(outcome.run),
          )
          onFinished?.(outcome.run)
        } else {
          toast.success(def.label + '完成：' + targetLabel)
          onFinished?.(outcome.run)
          onOpenChange(false)
        }
      }
    } catch (error) {
      if (apiErrorCode(error) === 'reauth_failed') setPasswordError('当前密码不正确')
      if (apiErrorCode(error) === 'reauth_required') setPasswordError('请输入当前密码')
      setActionError(error instanceof Error ? error.message : String(error))
      onFinished?.(null)
    } finally {
      if (passwordRef.current) passwordRef.current.value = ''
      setBusy(null)
    }
  }

  function close() {
    if (!isBusy) onOpenChange(false)
  }

  const command = processActionPreview(selectedOp, item, needsNice ? Number(niceText) : 0)
  const stateText = typeof item?.state === 'string' && item.state.length > 0 ? item.state : '—'

  return (
    <>
      <Dialog open={open && op !== null} onOpenChange={(value) => { if (!value) close() }}>
        <DialogContent
          className="max-h-[88vh] w-[calc(100vw-2rem)] overflow-y-auto sm:max-w-lg"
          showCloseButton={false}
        >
          <DialogHeader>
            <DialogTitle className="flex flex-wrap items-center gap-2 break-all">
              {def.label}：<span className="mono">{targetLabel}</span>
              {item?.protected ? <Badge variant="neutral">受保护</Badge> : null}
            </DialogTitle>
            <DialogDescription className="break-words">{def.consequence}</DialogDescription>
          </DialogHeader>

          <div className="flex min-w-0 flex-col gap-4">
            <div className="flex min-w-0 flex-col gap-2 rounded-md border bg-muted/30 p-3">
              <label className="flex min-w-0 flex-col gap-1 text-xs text-ink-3">
                动作
                <NativeSelect
                  aria-label="进程动作"
                  className="w-full max-[959px]:h-10"
                  value={selectedOp}
                  disabled={isBusy}
                  onChange={(event) => {
                    const next = event.target.value as ProcessActionOp
                    setSelectedOp(next)
                    setActionError(null)
                    setFailure(null)
                    setResult(null)
                  }}
                >
                  {PROCESS_ACTIONS.map((action) => (
                    <option key={action.op} value={action.op}>{action.label}</option>
                  ))}
                </NativeSelect>
              </label>

              <dl className="grid min-w-0 grid-cols-2 gap-x-3 gap-y-1 text-xs text-ink-3">
                <dt>PID</dt>
                <dd className="mono min-w-0 break-all text-ink">{identity?.pid ?? item?.pid ?? '—'}</dd>
                <dt>进程名（comm）</dt>
                <dd className="mono min-w-0 break-all text-ink">{identity?.comm ?? '—'}</dd>
                <dt>启动时间</dt>
                <dd className="mono min-w-0 break-all text-ink">
                  {formatStartTime(item?.start_time)}
                </dd>
                <dt>启动 tick</dt>
                <dd className="mono min-w-0 break-all text-ink">{identity?.start_ticks ?? '—'}</dd>
                <dt>状态</dt>
                <dd className="mono min-w-0 break-all text-ink">{stateText}</dd>
              </dl>

              <div className="flex min-w-0 flex-col gap-1 text-xs text-ink-3">
                <span>将执行</span>
                <code className="mono block break-all rounded bg-muted px-2 py-1 text-xs text-ink">
                  {command || '—'}
                </code>
              </div>
            </div>

            {!availability.enabled ? (
              <Alert variant="destructive">
                <TriangleAlertIcon />
                <AlertTitle>该进程不能执行此动作</AlertTitle>
                <AlertDescription className="break-words">
                  {availability.reason || '接口没有返回可用原因，请刷新进程列表'}
                </AlertDescription>
              </Alert>
            ) : null}

            <Alert variant="warning">
              <TriangleAlertIcon />
              <AlertTitle>执行后果</AlertTitle>
              <AlertDescription className="break-words">{def.consequence}</AlertDescription>
            </Alert>

            {needsNice ? (
              <Field data-invalid={niceError ? true : undefined}>
                <FieldLabel htmlFor="process-action-nice">nice 增量（1-19）</FieldLabel>
                <Input
                  id="process-action-nice"
                  type="number"
                  min={1}
                  max={19}
                  step={1}
                  disabled={isBusy}
                  value={niceText}
                  aria-invalid={niceError ? true : undefined}
                  onChange={(event) => {
                    setNiceText(event.target.value)
                    if (niceError) setNiceError(null)
                  }}
                />
                <FieldDescription>
                  只降低优先级：当前 nice 加上该增量并封顶 19；不会结束进程，也无法撤销。
                </FieldDescription>
                {niceError ? <p role="alert" className="text-sm text-danger">{niceError}</p> : null}
              </Field>
            ) : null}

            <Field data-invalid={confirmError ? true : undefined}>
              <FieldLabel htmlFor="process-confirm">确认（PID:comm）</FieldLabel>
              <Input
                id="process-confirm"
                className="mono"
                autoComplete="off"
                spellCheck={false}
                disabled={isBusy}
                value={confirmText}
                placeholder={expectedConfirm || 'PID:进程名'}
                aria-invalid={confirmError ? true : undefined}
                onChange={(event) => {
                  setConfirmText(event.target.value)
                  if (confirmError) setConfirmError(null)
                }}
              />
              <FieldDescription>
                为避免 PID 复用误操作，请精确输入{' '}
                <code className="mono rounded bg-muted px-1">{expectedConfirm || 'PID:comm'}</code>
                ；后端会重新读取 /proc 并逐项核对身份。
              </FieldDescription>
              {confirmError ? <p role="alert" className="text-sm text-danger">{confirmError}</p> : null}
            </Field>

            <Field data-invalid={passwordError ? true : undefined}>
              <FieldLabel htmlFor="process-action-password">当前密码</FieldLabel>
              <Input
                id="process-action-password"
                ref={passwordRef}
                type="password"
                autoComplete="off"
                spellCheck={false}
                disabled={isBusy}
                aria-invalid={passwordError ? true : undefined}
                defaultValue=""
                onChange={() => { if (passwordError) setPasswordError(null) }}
              />
              <FieldDescription>
                三个进程动作真实执行前都需要重新验证当前密码；密码只用于本次请求，预演不需要。
              </FieldDescription>
              {passwordError ? <p role="alert" className="text-sm text-danger">{passwordError}</p> : null}
            </Field>

            <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-3">
              <p className="text-xs text-ink-3" aria-live="polite">
                {busy === 'dry'
                  ? '正在预演…'
                  : busy === 'run'
                    ? '预演通过，正在执行…'
                    : '预演只出计划；执行会真的动这台机器，并要求当前密码。'}
              </p>
            </div>

            {actionError ? (
              <Alert variant="destructive">
                <AlertTitle>请求被拒绝</AlertTitle>
                <AlertDescription className="break-words">{actionError}</AlertDescription>
              </Alert>
            ) : null}

            {failure ? (
              <Alert variant="destructive">
                <AlertTitle>未完成</AlertTitle>
                <AlertDescription className="break-words">{failure}</AlertDescription>
                <AlertAction>
                  <span className="text-xs text-ink-3">失败步骤与完整报告在下方；可修改后重试。</span>
                </AlertAction>
              </Alert>
            ) : null}

            {result ? (
              <RunReport run={result} compact className="border border-border bg-muted/20 p-3" />
            ) : null}
          </div>

          <DialogFooter className="flex-wrap gap-2">
            <Button variant="outline" disabled={isBusy} onClick={close}>取消</Button>
            <Button
              type="button"
              variant="outline"
              disabled={isBusy || !availability.enabled}
              onClick={() => void submit('dry')}
            >
              <PlayIcon data-icon="inline-start" />
              {busy === 'dry' ? '预演中…' : '预演'}
            </Button>
            <Button
              type="button"
              variant="danger"
              disabled={isBusy || !availability.enabled}
              onClick={() => void submit('run')}
            >
              {busy === 'run' ? '执行中…' : '执行'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      {confirmDialog}
    </>
  )
}
