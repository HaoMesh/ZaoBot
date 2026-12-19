/* 通用剧本运行对话框（F-08a）。
 *
 * 用途：剧本库的「预演 / 执行」与后续任何页面（容器页目前仍是页面专用表单，
 * F-03；替换建议见任务回复）。API：
 *
 *   <PlaybookRunDialog
 *     open={open}
 *     playbook={playbook}              // 需要 params/steps? 只用 params 与 danger
 *     mode="dry" | "run"               // 打开时的按钮强调
 *     preset={record}                  // 可选初值；敏感参数永远忽略
 *     onOpenChange={setOpen}
 *     onFinished={(run) => refresh()}   // 每次预演/执行结束都回调（含失败）
 *     timeoutMs={600000}                // 长剧本
 *   />
 *
 * 流程：
 * - 预演：POST /playbooks/{id}/run {dry_run:true}；失败停在对话框并显示报告。
 * - 执行：danger 先过确认门，再 dryThenRun（先预演后执行）；预演失败不会真跑。
 * - 失败：对话框不关，显示失败步骤、原因与完整报告；参数保留（敏感值清空）。
 * - 敏感参数：SecretField，初值空、执行后清空、从不进摘要/报告/复制文本。 */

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
import { Field, FieldDescription, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { useConfirm } from '@/components/confirm-dialog'
import { PlaybookParamFields } from '@/components/playbook-params'
import { RunReport } from '@/components/run-report-dialog'
import {
  fieldErrorFromApiError,
  initialValues,
  isSensitiveParam,
  requestParams,
  sensitiveNames,
  validateValues,
  type Playbook,
} from '@/lib/automation'
import { apiErrorCode } from '@/lib/api'
import { failureText, type RunRecord, type RunResult } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

export interface PlaybookRunDialogProps {
  open: boolean
  playbook: Playbook | null
  mode?: 'dry' | 'run'
  preset?: Record<string, unknown>
  onOpenChange: (open: boolean) => void
  /** 每次结束（成功或失败）都回调，页面用它刷新 last_run。 */
  onFinished?: (run: RunRecord | null) => void
  /** 同步等待上限；不传则交给 `runs` 的长剧本/默认超时规则。 */
  timeoutMs?: number
}

export function runFailureMessage(result: RunResult): string {
  const prefix = result.stage === 'dry' ? '预演没有通过，未改动系统。' : '执行失败。'
  return prefix + failureText(result.run)
}

export function PlaybookRunDialog({
  open,
  playbook,
  mode = 'dry',
  preset,
  onOpenChange,
  onFinished,
  timeoutMs,
}: PlaybookRunDialogProps) {
  const { runs } = useServices()
  const confirm = useConfirm()
  const params = playbook && Array.isArray(playbook.params) ? playbook.params : []
  const secrets = sensitiveNames(params)
  const [values, setValues] = useState<Record<string, string>>({})
  const [errors, setErrors] = useState<Record<string, string>>({})
  const [busy, setBusy] = useState<'dry' | 'run' | null>(null)
  const [result, setResult] = useState<RunRecord | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [passwordError, setPasswordError] = useState<string | null>(null)
  const bodyRef = useRef<HTMLDivElement>(null)
  /* 当前密码：不受控 input + ref，不进入 values/state。 */
  const passwordRef = useRef<HTMLInputElement>(null)
  const needsPassword = Boolean(playbook?.requires_reauth)

  /* 每次打开/换剧本都重置：敏感参数回到空，报告与错误清掉。 */
  useEffect(() => {
    if (!open) {
      if (passwordRef.current) passwordRef.current.value = ''
      return
    }
    setValues(initialValues(params, preset || {}))
    setErrors({})
    setBusy(null)
    setResult(null)
    setFailure(null)
    setActionError(null)
    setPasswordError(null)
    if (passwordRef.current) passwordRef.current.value = ''
    // 只在打开或换剧本时初始化；params 是派生值。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, playbook ? playbook.id : null])

  const isBusy = busy !== null

  function update(name: string, next: string) {
    setValues((current) => ({ ...current, [name]: next }))
    setErrors((current) => {
      if (!current[name]) return current
      const copy = { ...current }
      delete copy[name]
      return copy
    })
  }

  function focusFirstInvalid(nextErrors: Record<string, string>) {
    const name = Object.keys(nextErrors)[0]
    queueMicrotask(() => {
      const root = bodyRef.current
      if (!root) return
      const invalid = name
        ? root.querySelector<HTMLElement>(`[data-param=${JSON.stringify(name)}] [aria-invalid="true"]`)
        : null
      ;(invalid || root.querySelector<HTMLElement>('[aria-invalid="true"]'))?.focus()
    })
  }

  async function submit(kind: 'dry' | 'run') {
    if (!playbook || isBusy) return
    const nextErrors = validateValues(params, values)
    setErrors(nextErrors)
    setPasswordError(null)
    if (Object.keys(nextErrors).length) {
      focusFirstInvalid(nextErrors)
      return
    }
    if (kind === 'run' && (playbook.danger || needsPassword)) {
      const approved = await confirm.confirm({
        tone: 'danger',
        title: '执行「' + playbook.name + '」',
        body: (
          <span>
            {playbook.description || '这个剧本被标记为谨慎。'}
            <br />
            执行会真的改动这台机器；预演不能替代确认。
            {needsPassword ? <><br />本次执行需要输入当前密码。</> : null}
          </span>
        ),
        confirmLabel: '确认执行',
      })
      if (!approved) return
    }

    /* 密码在确认门之后读取；空密码不发真实执行请求。预演永远不需要。 */
    let password: string | undefined
    if (kind === 'run' && needsPassword) {
      const value = passwordRef.current ? passwordRef.current.value : ''
      if (value === '') {
        setPasswordError('请输入当前密码')
        queueMicrotask(() => passwordRef.current?.focus())
        return
      }
      password = value
    }

    setActionError(null)
    setFailure(null)
    setResult(null)
    const payload = requestParams(values)
    try {
      if (kind === 'dry') {
        setBusy('dry')
        const run = await runs.execute(playbook.id, payload, { dry: true, timeoutMs })
        setResult(run)
        if (!run || run.status !== 'dry_run') {
          setFailure('预演没有通过，未改动系统。' + failureText(run))
        } else {
          toast.success('预演完成')
        }
        onFinished?.(run)
      } else {
        setBusy('dry')
        const outcome = await runs.dryThenRun(playbook.id, payload, {
          timeoutMs,
          password,
          onStage: (stage) => setBusy(stage),
        })
        setResult(outcome.run)
        if (!outcome.ok) setFailure(runFailureMessage(outcome))
        else toast.success('执行完成')
        onFinished?.(outcome.run)
      }
    } catch (error) {
      const parsed = fieldErrorFromApiError(error, params)
      if (parsed.field) {
        setErrors((current) => ({ ...current, [parsed.field as string]: parsed.message }))
        focusFirstInvalid({ [parsed.field]: parsed.message })
      }
      if (apiErrorCode(error) === 'reauth_failed') setPasswordError('当前密码不正确')
      if (apiErrorCode(error) === 'reauth_required') setPasswordError('请输入当前密码')
      setActionError(parsed.message)
      onFinished?.(null)
    } finally {
      /*
       * 任何一次提交结束（预演/执行、成功/失败）都把敏感值从表单清掉：
       * 口令只属于这一次请求，不留在界面里供人再看。
       */
      if (secrets.length) {
        setValues((current) => {
          const next = { ...current }
          for (const name of secrets) next[name] = ''
          return next
        })
      }
      /* 当前密码同样只属于这一次提交；失败重试时由用户重新输入。 */
      if (passwordRef.current) passwordRef.current.value = ''
      setBusy(null)
    }
  }

  function close() {
    if (!isBusy) onOpenChange(false)
  }

  const requires = playbook && playbook.requires && playbook.requires.adopted
  const resultDry = Boolean(result && result.dry_run)

  return (
    <>
      <Dialog open={open} onOpenChange={(value) => { if (!value) close() }}>
        <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-2xl" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle className="flex flex-wrap items-center gap-2">
              {mode === 'dry' ? '预演' : '执行'}：{playbook?.name || '剧本'}
              {playbook?.builtin === false ? <Badge>自定义</Badge> : <Badge>内置</Badge>}
              {playbook?.danger ? <Badge variant="danger">谨慎</Badge> : null}
              {needsPassword && !playbook?.danger ? <Badge variant="outline">需再认证</Badge> : null}
            </DialogTitle>
            <DialogDescription>
              {playbook?.description || '填写参数后先预演；预演只出计划，不改动系统。'}
            </DialogDescription>
          </DialogHeader>

          <div ref={bodyRef} className="flex flex-col gap-4">
            {requires ? (
              <Alert variant="warning">
                <TriangleAlertIcon />
                <AlertTitle>需要先纳管 {requires}</AlertTitle>
                <AlertDescription>
                  这个剧本要求 {requires} 已在「环境」页纳管；否则配置会写到一个根本没被读取的目录。
                </AlertDescription>
              </Alert>
            ) : null}

            {params.length ? (
              <FieldGroup>
                <PlaybookParamFields
                  params={params}
                  values={values}
                  errors={errors}
                  disabled={isBusy}
                  onChange={update}
                />
              </FieldGroup>
            ) : (
              <p className="text-sm text-ink-3">这个剧本没有参数，可以直接预演。</p>
            )}

            {params.some(isSensitiveParam) ? (
              <p className="text-xs text-ink-3">
                标为「敏感」的参数只用于本次执行；后端会在落库、审计、报告与事件流里替换成
                <code className="mono mx-1 rounded bg-muted px-1">&lt;redacted&gt;</code>。
              </p>
            ) : null}

            {needsPassword ? (
              <Field data-invalid={passwordError ? true : undefined}>
                <FieldLabel htmlFor="playbook-run-password">当前密码</FieldLabel>
                <Input
                  id="playbook-run-password"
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
                  危险剧本执行前需要重新验证当前密码；密码只用于本次请求，预演不需要。
                </FieldDescription>
                {passwordError ? (
                  <p role="alert" className="text-sm text-danger">{passwordError}</p>
                ) : null}
              </Field>
            ) : null}

            <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-3">
              <p className="text-xs text-ink-3" aria-live="polite">
                {busy === 'dry'
                  ? '正在预演…'
                  : busy === 'run'
                    ? '预演通过，正在执行…'
                    : '预演只出命令计划；执行会真的动这台机器。'}
              </p>
            </div>

            {actionError ? (
              <Alert variant="destructive">
                <AlertTitle>请求被拒绝</AlertTitle>
                <AlertDescription>{actionError}</AlertDescription>
              </Alert>
            ) : null}

            {failure ? (
              <Alert variant="destructive">
                <AlertTitle>{resultDry || !result ? '预演没有通过' : '执行失败'}</AlertTitle>
                <AlertDescription>{failure}</AlertDescription>
                <AlertAction>
                  <span className="text-xs text-ink-3">失败步骤与完整报告在下方；参数仍可修改后重试。</span>
                </AlertAction>
              </Alert>
            ) : null}

            {result ? (
              <RunReport run={result} compact className="border border-border bg-muted/20 p-3" />
            ) : null}
          </div>

          <DialogFooter>
            <Button variant="outline" disabled={isBusy} onClick={close}>关闭</Button>
            <Button
              type="button"
              variant={mode === 'dry' ? 'default' : 'outline'}
              disabled={isBusy}
              onClick={() => void submit('dry')}
            >
              <PlayIcon data-icon="inline-start" />
              {busy === 'dry' ? '预演中…' : '预演'}
            </Button>
            <Button
              type="button"
              variant={playbook?.danger ? 'danger' : 'default'}
              disabled={isBusy}
              onClick={() => void submit('run')}
            >
              {busy === 'run' ? '执行中…' : '执行'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      {confirm.dialog}
    </>
  )
}