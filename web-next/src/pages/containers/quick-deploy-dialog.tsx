/* 快速部署：项目名 + compose 原文 + .env 原文（两栏）→ /compose/validate →
 * compose_apply（env_content）预演 → 执行。
 *
 * .env 是 sensitive 参数（后端在 runs.params / 审计 / 报告 / SSE 里打码）；
 * 这里额外保证：确认框、toast 与执行报告都不出现 .env 的内容。留空不传
 * env_content，剧本会跳过写 .env。 */

import { useEffect, useId, useRef, useState } from 'react'
import type { Api } from '@/lib/api'
import type { ConfirmOptions } from '@/components/confirm-dialog'
import type { RunRecord, Runs } from '@/lib/runs'
import { failureText } from '@/lib/runs'
import { toast } from '@/lib/toast'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import { RunActionError } from '@/components/run-action'
import {
  composeBackendNameTakenError,
  composeDeployParams,
  composeNameTaken,
  composeProjectError,
  envContentError,
  errorText,
  type ComposeProject,
} from '@/lib/containers'

interface Validation {
  services: string[]
  warnings: string[]
}

export function QuickDeployDialog({
  open,
  onClose,
  projects,
  api,
  runs,
  confirm,
  onCreated,
  onRun,
}: {
  open: boolean
  onClose: () => void
  projects: ComposeProject[]
  api: Api
  runs: Runs
  confirm: (options: ConfirmOptions) => Promise<boolean>
  onCreated: (project: string) => void
  onRun: (run: RunRecord | null) => void
}) {
  const [project, setProject] = useState('')
  const [yaml, setYaml] = useState('')
  const [env, setEnv] = useState('')
  const [phase, setPhase] = useState<'validate' | 'run' | null>(null)
  const [fieldError, setFieldError] = useState<string | null>(null)
  const [envError, setEnvError] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [validation, setValidation] = useState<Validation | null>(null)
  const [focusToken, setFocusToken] = useState(0)
  const nameRef = useRef<HTMLInputElement>(null)
  const fieldErrorId = useId()
  const envErrorId = useId()

  useEffect(() => {
    if (!open) return
    setProject('')
    setYaml('')
    setEnv('')
    setPhase(null)
    setFieldError(null)
    setEnvError(null)
    setError(null)
    setValidation(null)
    setFocusToken(0)
  }, [open])

  useEffect(() => {
    if (focusToken > 0) nameRef.current?.focus()
  }, [focusToken])

  const busy = phase != null

  function update(value: string, set: (next: string) => void) {
    if (busy) return
    set(value)
    setError(null)
    setValidation(null)
  }

  async function validate(): Promise<Validation | null> {
    const name = project.trim()
    const invalid = composeProjectError(name)
    if (invalid) {
      setFieldError(invalid)
      setError(null)
      setFocusToken((value) => value + 1)
      return null
    }
    if (composeNameTaken(projects, name)) {
      setFieldError('项目 ' + name + ' 已存在，换一个名字。')
      setError(null)
      setFocusToken((value) => value + 1)
      return null
    }
    if (!yaml.trim()) {
      setFieldError(null)
      setError('compose 内容不能为空。')
      return null
    }
    const envInvalid = envContentError(env)
    if (envInvalid) {
      setEnvError(envInvalid)
      setError(null)
      return null
    }

    setPhase('validate')
    setFieldError(null)
    setEnvError(null)
    setError(null)
    try {
      const data = await api.post<{ valid?: boolean; services?: string[]; warnings?: string[]; error?: string }>(
        '/compose/validate',
        { project: name, yaml },
      )
      if (data && data.valid === true) {
        const next: Validation = {
          services: Array.isArray(data.services) ? data.services : [],
          warnings: Array.isArray(data.warnings) ? data.warnings : [],
        }
        setValidation(next)
        return next
      }
      setValidation(null)
      setError(data && data.error ? String(data.error) : '校验没有通过。')
      return null
    } catch (caught) {
      setValidation(null)
      setError(errorText(caught))
      return null
    } finally {
      setPhase(null)
    }
  }

  async function submit() {
    if (busy) return
    const checked = await validate()
    if (!checked) return
    const name = project.trim()
    const count = checked.services.length
    const names = checked.services.length ? '（' + checked.services.join('、') + '）' : ''
    const envNote = env.trim() === '' ? '不写 .env。' : '同时写入 .env（内容不展示）。'
    const confirmed = await confirm({
      tone: 'danger',
      title: '快速部署 Compose 项目 ' + name,
      body:
        '项目 ' + name + ' 将启动 ' + count + ' 个服务' + names +
        '。确认后会直接拉取镜像并启动容器；后端先做只读预检。' + envNote,
      confirmLabel: '确认部署',
    })
    if (!confirmed) return

    setPhase('run')
    setError(null)
    try {
      const result = await runs.dryThenRun('compose_apply', composeDeployParams(name, yaml, env))
      if (!result.ok) {
        const nameTaken = composeBackendNameTakenError(result.run)
        const prefix = result.stage === 'dry' ? '预演没有通过，未改动系统。' : '执行失败。'
        setFieldError(nameTaken)
        setError(nameTaken ? null : prefix + failureText(result.run))
        if (nameTaken) setFocusToken((value) => value + 1)
        if (!nameTaken) onRun(result.run)
        return
      }
      toast.success('已启动 Compose 项目 ' + name)
      onRun(result.run)
      onCreated(name)
    } catch (caught) {
      setError(errorText(caught))
    } finally {
      setPhase(null)
    }
  }

  const services = validation?.services ?? []
  const warnings = validation?.warnings ?? []

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !busy) onClose() }}>
      <DialogContent className="sm:max-w-3xl" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>快速部署</DialogTitle>
          <DialogDescription>
            粘贴 compose.yaml 与 .env，校验后直接写入并启动；后端先做只读预检。
          </DialogDescription>
        </DialogHeader>

        <FieldGroup>
          <Field data-invalid={fieldError ? true : undefined}>
            <FieldLabel htmlFor="quick-deploy-name">
              项目名 <span className="text-danger" aria-hidden="true">*</span>
            </FieldLabel>
            <FieldDescription>
              只许小写字母、数字、下划线、连字符；首字符必须是字母或数字。
            </FieldDescription>
            <Input
              id="quick-deploy-name"
              ref={nameRef}
              className="mono"
              autoFocus
              value={project}
              placeholder="myapp"
              disabled={busy}
              aria-invalid={Boolean(fieldError)}
              aria-describedby={fieldError ? fieldErrorId : undefined}
              onChange={(event) => {
                setProject(event.target.value)
                setFieldError(null)
                setError(null)
                setValidation(null)
              }}
            />
            {fieldError ? <FieldError id={fieldErrorId}>{fieldError}</FieldError> : null}
          </Field>

          <div className="grid gap-4 md:grid-cols-2">
            <Field>
              <FieldLabel htmlFor="quick-deploy-yaml">
                compose.yaml <span className="text-danger" aria-hidden="true">*</span>
              </FieldLabel>
              <FieldDescription>YAML 原样写入项目目录并执行 up -d。</FieldDescription>
              <Textarea
                id="quick-deploy-yaml"
                className="mono"
                rows={12}
                value={yaml}
                placeholder={'services:\n  web:\n    image: nginx:1.27\n    env_file: .env'}
                disabled={busy}
                onChange={(event) => update(event.target.value, setYaml)}
              />
            </Field>

            <Field data-invalid={envError ? true : undefined}>
              <FieldLabel htmlFor="quick-deploy-env">.env（可选）</FieldLabel>
              <FieldDescription>
                写成 KEY=值；与 compose.yaml 一起写入项目目录（0600）。内容不进报告与提示。
              </FieldDescription>
              <Textarea
                id="quick-deploy-env"
                className="mono"
                rows={12}
                value={env}
                placeholder={'# 可选\nTOKEN=change-me'}
                disabled={busy}
                aria-invalid={Boolean(envError)}
                aria-describedby={envError ? envErrorId : undefined}
                onChange={(event) => update(event.target.value, setEnv)}
              />
              {envError ? <FieldError id={envErrorId}>{envError}</FieldError> : null}
            </Field>
          </div>
        </FieldGroup>

        <div className="flex flex-wrap items-center gap-2">
          <Button variant="outline" size="sm" disabled={busy} onClick={() => void validate()}>
            {phase === 'validate' ? '校验中…' : '校验'}
          </Button>
          {validation ? <span className="text-xs text-ok">校验通过</span> : null}
          {env.trim() ? <span className="text-xs text-ink-3">将写入 .env（内容不展示）</span> : null}
        </div>

        <RunActionError message={error} />

        {validation ? (
          <div className="flex flex-col gap-2 rounded-md border bg-muted/50 p-3">
            <p className="text-sm">
              {'将启动 ' + services.length + ' 个服务' + (services.length ? '：' + services.join('、') : '。')}
            </p>
            {warnings.length ? (
              <ul className="ml-4 list-disc text-xs text-warn">
                {warnings.map((warning, index) => <li key={index}>{warning}</li>)}
              </ul>
            ) : null}
            <p className="text-xs text-ink-3">
              .env 内容不会出现在执行确认、toast 与执行报告里。
            </p>
          </div>
        ) : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
          <Button disabled={busy} onClick={() => void submit()}>
            {phase === 'run' ? '部署中…' : '部署'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}