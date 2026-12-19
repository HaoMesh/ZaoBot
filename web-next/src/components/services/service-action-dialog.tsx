/* 系统服务受控动作对话框（M22-02）。
 *
 * 六个动作（start/stop/restart/reload/enable/disable）全部映射到 per-op 内置
 * 剧本，真实执行只走 services.runs.dryThenRun（POST /playbooks/{id}/run）。
 * 本组件不直接调 api.post，也没有任何 `/services/...` 写请求。
 *
 * 安全契约：
 * - 当前密码只存在于不受控 input 的 DOM 值里（ref），提交后清空；
 * - enable/disable 还必须再输入完整 unit 名，后端动作层同样校验 confirm_unit；
 * - 预演不需要密码，预演失败不会触发真实执行；
 * - 所有六个动作在执行前都弹 danger 确认门。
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
import { useConfirm } from '@/components/confirm-dialog'
import { RunReport } from '@/components/run-report-dialog'
import { apiErrorCode } from '@/lib/api'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import {
  serviceActionCommand,
  serviceActionDef,
  serviceActionNeedsConfirmUnit,
  statusInfo,
  type ServiceActionOp,
  type ServiceDetail,
} from '@/lib/system-services'
import { toast } from '@/lib/toast'

const SERVICE_RUN_TIMEOUT_MS = 120_000

export interface ServiceActionDialogProps {
  open: boolean
  unit: string
  op: ServiceActionOp | null
  detail?: ServiceDetail | null
  onOpenChange: (open: boolean) => void
  onFinished?: (run: RunRecord | null) => void
}

export function ServiceActionDialog({
  open,
  unit,
  op,
  detail,
  onOpenChange,
  onFinished,
}: ServiceActionDialogProps) {
  const { runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()

  const def = op ? serviceActionDef(op) : null
  const needsConfirmUnit = op ? serviceActionNeedsConfirmUnit(op) : false
  const current = statusInfo({
    active: detail?.active_state,
    sub: detail?.sub_state,
    load: detail?.load_state,
  })

  const [confirmUnit, setConfirmUnit] = useState('')
  const [confirmError, setConfirmError] = useState<string | null>(null)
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
    setConfirmUnit('')
    setConfirmError(null)
    setPasswordError(null)
    setActionError(null)
    setFailure(null)
    setResult(null)
    setBusy(null)
    if (passwordRef.current) passwordRef.current.value = ''
    // 只在打开或换动作/单元时重置。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, op, unit])

  const isBusy = busy !== null
  const params = (): Record<string, string> => {
    const payload: Record<string, string> = { unit }
    if (needsConfirmUnit) payload.confirm_unit = confirmUnit
    return payload
  }

  function validateConfirmUnit(): boolean {
    if (!needsConfirmUnit) return true
    if (confirmUnit.trim() !== unit) {
      setConfirmError('请再次输入完整服务名 `' + unit + '`，必须完全一致')
      return false
    }
    setConfirmError(null)
    return true
  }

  async function submit(kind: 'dry' | 'run') {
    if (!def || !op || isBusy) return
    setActionError(null)
    setFailure(null)
    setResult(null)
    setPasswordError(null)

    if (!validateConfirmUnit()) return

    if (kind === 'run') {
      // 危险确认在前，密码读取在后（与 PlaybookRunDialog 一致）。
      const approved = await confirm({
        tone: 'danger',
        title: '确认' + def.label + '：' + unit,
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

    const body = params()
    try {
      if (kind === 'dry') {
        setBusy('dry')
        const run = await runs.execute(def.playbook, body, {
          dry: true,
          timeoutMs: SERVICE_RUN_TIMEOUT_MS,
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
        const outcome = await runs.dryThenRun(def.playbook, body, {
          timeoutMs: SERVICE_RUN_TIMEOUT_MS,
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
          toast.success(def.label + '完成：' + unit)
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

  const command = op ? serviceActionCommand(op, unit) : ''

  return (
    <>
      <Dialog open={open && def !== null} onOpenChange={(value) => { if (!value) close() }}>
        <DialogContent
          className="max-h-[88vh] w-[calc(100vw-2rem)] overflow-y-auto sm:max-w-lg"
          showCloseButton={false}
        >
          <DialogHeader>
            <DialogTitle className="flex flex-wrap items-center gap-2 break-all">
              {def ? def.label : '服务动作'}：<span className="mono">{unit}</span>
              {detail?.protected ? <Badge variant="neutral">受保护</Badge> : null}
            </DialogTitle>
            <DialogDescription className="break-words">
              {def?.consequence}
            </DialogDescription>
          </DialogHeader>

          <div className="flex min-w-0 flex-col gap-4">
            <div className="flex min-w-0 flex-col gap-2 rounded-md border bg-muted/30 p-3">
              <div className="flex flex-wrap items-center gap-2 text-xs text-ink-3">
                <span>当前状态</span>
                <Badge variant={current.tone === 'unknown' ? 'neutral' : current.tone}>
                  {current.label}
                </Badge>
              </div>
              <div className="flex min-w-0 flex-col gap-1 text-xs text-ink-3">
                <span>将执行</span>
                <code className="mono block break-all rounded bg-muted px-2 py-1 text-xs text-ink">
                  {command}
                </code>
              </div>
            </div>

            <Alert variant="warning">
              <TriangleAlertIcon />
              <AlertTitle>执行后果</AlertTitle>
              <AlertDescription className="break-words">
                {def?.consequence}
              </AlertDescription>
            </Alert>

            {needsConfirmUnit ? (
              <Field data-invalid={confirmError ? true : undefined}>
                <FieldLabel htmlFor="service-confirm-unit">再次输入完整服务名</FieldLabel>
                <Input
                  id="service-confirm-unit"
                  className="mono"
                  autoComplete="off"
                  spellCheck={false}
                  disabled={isBusy}
                  value={confirmUnit}
                  placeholder={unit}
                  aria-invalid={confirmError ? true : undefined}
                  onChange={(event) => {
                    setConfirmUnit(event.target.value)
                    if (confirmError) setConfirmError(null)
                  }}
                />
                <FieldDescription>
                  为避免误操作，请输入 <code className="mono rounded bg-muted px-1">{unit}</code>；
                  后端也会校验它与目标单元一致。
                </FieldDescription>
                {confirmError ? <p role="alert" className="text-sm text-danger">{confirmError}</p> : null}
              </Field>
            ) : null}

            <Field data-invalid={passwordError ? true : undefined}>
              <FieldLabel htmlFor="service-action-password">当前密码</FieldLabel>
              <Input
                id="service-action-password"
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
                六个服务动作真实执行前都需要重新验证当前密码；密码只用于本次请求，预演不需要。
              </FieldDescription>
              {passwordError ? <p role="alert" className="text-sm text-danger">{passwordError}</p> : null}
            </Field>

            <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-3">
              <p className="text-xs text-ink-3" aria-live="polite">
                {busy === 'dry'
                  ? '正在预演…'
                  : busy === 'run'
                    ? '预演通过，正在执行…'
                    : '预演只出命令计划；执行会真的动这台机器，并要求当前密码。'}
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
              disabled={isBusy}
              onClick={() => void submit('dry')}
            >
              <PlayIcon data-icon="inline-start" />
              {busy === 'dry' ? '预演中…' : '预演'}
            </Button>
            <Button
              type="button"
              variant="danger"
              disabled={isBusy}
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
