/* Compose 创建/编辑对话框。
 *
 * 与文件页同一个 CodeMirror 内核：compose.yaml 用 YAML 高亮，.env 用纯文本。
 * 保存仍走 compose_apply（写文件 + up -d），.env 作为 sensitive 参数传递；
 * 确认框、toast 与执行报告都不展示 .env 内容。
 *
 * 编辑模式复用同一表单：项目名只读，初始内容来自 compose 配置接口。
 * 暂不支持在面板里“清空并删除” .env：留空不会覆盖已有文件，避免静默保留旧值。 */

import { useEffect, useId, useMemo, useRef, useState } from 'react'
import type { Api } from '@/lib/api'
import type { Runs, RunRecord } from '@/lib/runs'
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
import {
  Field,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { RunActionError } from '@/components/run-action'
import type { ConfirmOptions } from '@/components/confirm-dialog'
import { CodeMirrorEditor } from '@/components/editor/codemirror-editor'
import { loadEditorSettings } from '@/components/editor/editor-settings'
import {
  composeBackendNameTakenError,
  composeDeployParams,
  composeNameTaken,
  composeProjectError,
  envContentError,
  errorText,
  volumeSections,
  type ComposeProject,
} from '@/lib/containers'
import { cn } from '@/lib/utils'

type Mode = 'create' | 'edit'

interface ComposeValidation {
  services: string[]
  warnings: string[]
  volumes: string[]
}

export interface ComposeProjectDialogProps {
  open: boolean
  mode: Mode
  /** 编辑模式必填；创建模式忽略。 */
  projectName?: string
  initialYaml?: string
  initialEnv?: string
  projects: ComposeProject[]
  api: Api
  runs: Runs
  confirm: (options: ConfirmOptions) => Promise<boolean>
  onClose: () => void
  onDone: (project: string) => void
  onRun: (run: RunRecord | null) => void
}

function useDarkEditor() {
  const [dark, setDark] = useState(() => typeof document !== 'undefined' && document.documentElement.classList.contains('dark'))
  useEffect(() => {
    if (typeof MutationObserver === 'undefined') return undefined
    const observer = new MutationObserver(() => setDark(document.documentElement.classList.contains('dark')))
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] })
    return () => observer.disconnect()
  }, [])
  return dark
}

function ComposeCodeEditor({
  id,
  label,
  hint,
  value,
  language,
  onChange,
  disabled,
  className,
}: {
  id: string
  label: string
  hint: string
  value: string
  language: 'yaml' | 'plaintext'
  onChange: (value: string) => void
  disabled: boolean
  className?: string
}) {
  const dark = useDarkEditor()
  const settings = useMemo(() => loadEditorSettings(), [])
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2">
        <span id={id + '-label'} className="text-sm font-medium">{label}</span>
        <span className="text-xs text-ink-3">{hint}</span>
      </div>
      <div
        id={id}
        role="group"
        aria-labelledby={id + '-label'}
        data-testid={id}
        className={cn('min-w-0 overflow-hidden rounded-md border border-border bg-card', className)}
      >
        <CodeMirrorEditor
          value={value}
          language={language}
          readOnly={disabled}
          active={false}
          dark={dark}
          settings={settings}
          onChange={onChange}
          onCursor={() => {}}
        />
      </div>
    </div>
  )
}

export function ComposeProjectDialog({
  open,
  mode,
  projectName,
  initialYaml,
  initialEnv,
  projects,
  api,
  runs,
  confirm,
  onClose,
  onDone,
  onRun,
}: ComposeProjectDialogProps) {
  const [project, setProject] = useState('')
  const [yaml, setYaml] = useState('')
  const [env, setEnv] = useState('')
  const [phase, setPhase] = useState<'validate' | 'run' | null>(null)
  const [fieldError, setFieldError] = useState<string | null>(null)
  const [envError, setEnvError] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [validation, setValidation] = useState<ComposeValidation | null>(null)
  const [focusToken, setFocusToken] = useState(0)
  const nameRef = useRef<HTMLInputElement>(null)
  const fieldErrorId = useId()
  const envErrorId = useId()
  const editing = mode === 'edit'

  useEffect(() => {
    if (!open) return
    setProject(editing ? (projectName ?? '') : '')
    setYaml(editing ? (initialYaml ?? '') : '')
    setEnv(editing ? (initialEnv ?? '') : '')
    setPhase(null)
    setFieldError(null)
    setEnvError(null)
    setError(null)
    setValidation(null)
    setFocusToken(0)
  }, [open, editing, projectName, initialYaml, initialEnv])

  useEffect(() => {
    if (focusToken > 0) nameRef.current?.focus()
  }, [focusToken])

  const busy = phase != null

  function updateProject(value: string) {
    if (busy || editing) return
    setProject(value)
    setFieldError(null)
    setError(null)
    setValidation(null)
  }

  function updateYaml(value: string) {
    if (busy) return
    setYaml(value)
    setError(null)
    setValidation(null)
  }

  function updateEnv(value: string) {
    if (busy) return
    setEnv(value)
    setEnvError(null)
    setError(null)
  }

  async function validate(): Promise<ComposeValidation | null> {
    const name = editing ? (projectName ?? '') : project.trim()
    if (!editing) {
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
    }
    if (!yaml.trim()) {
      setFieldError(null)
      setError('compose 内容不能为空。')
      return null
    }
    const envInvalid = envContentError(env)
    if (envInvalid) {
      setFieldError(null)
      setEnvError(envInvalid)
      return null
    }
    if (editing && (initialEnv ?? '').trim() !== '' && env.trim() === '') {
      setFieldError(null)
      setEnvError('清空 .env 暂不支持：请保留内容，或到文件页删除该文件。')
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
        const next: ComposeValidation = {
          services: Array.isArray(data.services) ? data.services : [],
          warnings: Array.isArray(data.warnings) ? data.warnings : [],
          volumes: volumeSections(yaml),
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
    const name = editing ? (projectName ?? '') : project.trim()
    const count = checked.services.length
    const names = checked.services.length ? '（' + checked.services.join('、') + '）' : ''
    const envNote = env.trim() === '' ? '不写 .env。' : '同时写入 .env（内容不展示）。'
    const confirmed = await confirm({
      tone: 'danger',
      title: (editing ? '保存并重启 Compose 项目 ' : '创建 Compose 项目 ') + name,
      body:
        '项目 ' + name + ' 将启动 ' + count + ' 个服务' + names +
        '。保存后会拉取镜像并启动容器；YAML 里的宿主挂载会按原文生效。' + envNote,
      confirmLabel: editing ? '保存并重启' : '保存并启动',
    })
    if (!confirmed) return

    setPhase('run')
    setError(null)
    try {
      const result = await runs.runDirect('compose_apply', composeDeployParams(name, yaml, env))
      if (!result.ok) {
        /* 创建时后端以「已有同名的 Compose 项目」拒绝，错误放到项目名字段下；
         * 编辑模式项目名固定，不存在这个分支。 */
        const nameTaken = editing ? null : composeBackendNameTakenError(result.run)
        setFieldError(nameTaken)
        setError(nameTaken ? null : '执行失败。' + failureText(result.run))
        if (nameTaken) setFocusToken((value) => value + 1)
        if (!nameTaken) onRun(result.run)
        return
      }
      toast.success((editing ? '已保存并重启 Compose 项目 ' : '已启动 Compose 项目 ') + name)
      onRun(result.run)
      onDone(name)
    } catch (caught) {
      setError(errorText(caught))
    } finally {
      setPhase(null)
    }
  }

  const services = validation?.services ?? []
  const warnings = validation?.warnings ?? []
  const volumes = validation?.volumes ?? []

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !busy) onClose() }}>
      <DialogContent className="max-h-[92vh] overflow-y-auto sm:max-w-4xl" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{editing ? '编辑 Compose 项目 ' + (projectName ?? '') : '新建 Compose 项目'}</DialogTitle>
          <DialogDescription className="sr-only">
            {editing ? '项目名固定；compose.yaml 与 .env 保存后执行 up -d' : '项目名、compose.yaml 与 .env，先校验再保存'}
          </DialogDescription>
        </DialogHeader>

        <FieldGroup>
          {editing ? null : (
            <Field data-invalid={fieldError ? true : undefined}>
              <FieldLabel htmlFor="compose-new-name">
                项目名 <span className="text-danger" aria-hidden="true">*</span>
              </FieldLabel>
              <FieldDescription>
                只许小写字母、数字、下划线、连字符；首字符必须是字母或数字。
              </FieldDescription>
              <Input
                id="compose-new-name"
                ref={nameRef}
                className="mono"
                autoFocus
                value={project}
                placeholder="myapp"
                disabled={busy}
                aria-invalid={Boolean(fieldError)}
                aria-describedby={fieldError ? fieldErrorId : undefined}
                onChange={(event) => updateProject(event.target.value)}
              />
              {fieldError ? <FieldError id={fieldErrorId}>{fieldError}</FieldError> : null}
            </Field>
          )}

          <ComposeCodeEditor
            id="compose-yaml-editor"
            label="compose.yaml"
            hint="YAML · 原样写入并执行 up -d"
            value={yaml}
            language="yaml"
            onChange={updateYaml}
            disabled={busy}
            className="h-72"
          />

          <ComposeCodeEditor
            id="compose-env-editor"
            label=".env（可选）"
            hint="每行 KEY=值 或注释"
            value={env}
            language="plaintext"
            onChange={updateEnv}
            disabled={busy}
            className="h-40"
          />
          <div className="-mt-2 flex min-w-0 flex-col gap-1">
            <FieldDescription>
              {editing
                ? '留空不会覆盖现有 .env；需要删除请到文件页。'
                : '留空不创建 .env。保存时内容不会出现在确认框、报告或审计里。'}
            </FieldDescription>
            {envError ? <FieldError id={envErrorId}>{envError}</FieldError> : null}
          </div>
        </FieldGroup>

        <div className="flex items-center gap-2">
          <Button variant="outline" size="sm" disabled={busy} onClick={() => void validate()}>
            {phase === 'validate' ? '校验中…' : '校验'}
          </Button>
          {validation ? <span className="text-xs text-ok">校验通过</span> : null}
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
            <div className="flex flex-col gap-1">
              <h4>宿主挂载</h4>
              {volumes.length ? (
                <>
                  <p className="text-xs text-ink-3">以下是 YAML 里 volumes 段的原文：</p>
                  <pre className="max-h-[160px] overflow-auto rounded border bg-card p-2 font-mono text-xs whitespace-pre">
                    {volumes.join('\n\n')}
                  </pre>
                </>
              ) : (
                <p className="text-xs text-ink-3">没有宿主挂载</p>
              )}
            </div>
          </div>
        ) : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
          <Button disabled={busy} onClick={() => void submit()}>
            {phase === 'run' ? '执行中…' : editing ? '保存并重启' : '保存并启动'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
