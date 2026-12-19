/* 容器页的对话框：拉取镜像 / 创建网络与数据卷 / 停止 Compose / 编排编辑 /
 * 清理 / 执行报告。危险操作都先走确认门；预演+执行统一走 services.runs（lib/runs.ts）。 */

import { useEffect, useId, useMemo, useState } from 'react'
import type { Api } from '@/lib/api'
import type { Runs, RunRecord } from '@/lib/runs'
import { failureText } from '@/lib/runs'
import { toast } from '@/lib/toast'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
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
import { NativeSelect } from '@/components/ui/native-select'
import { useRunAction, RunActionError } from '@/components/run-action'
import type { ConfirmOptions } from '@/components/confirm-dialog'
import {
  COMPOSE_FILE_BLOCKED_HINT,
  composeExternal,
  composeFile,
  composeFileMissing,
  composeFileSymlink,
  errorText,
  isImageRef,
  resourceNameError,
  type ComposeProject,
} from '@/lib/containers'

/* ============================================================
 * 拉取镜像
 * ============================================================ */

export function ImagePullDialog({
  open,
  onClose,
  runs,
  onDone,
  onRun,
}: {
  open: boolean
  onClose: () => void
  runs: Runs
  onDone: (image: string) => void
  onRun: (run: RunRecord | null) => void
}) {
  const [image, setImage] = useState('')
  const [fieldError, setFieldError] = useState<string | null>(null)
  const action = useRunAction()
  const errorId = useId()

  useEffect(() => {
    if (!open) return
    setImage('')
    setFieldError(null)
    action.reset()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open])

  async function submit() {
    if (action.state.pending) return
    const invalid = isImageRef(image)
    if (invalid) {
      setFieldError(invalid)
      return
    }
    const reference = image.trim()
    const result = await action.run(() => runs.dryThenRun('image_pull', { image: reference }))
    if (!result) return
    if (result.ok) {
      setFieldError(null)
      onDone(reference)
      onRun(result.run)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !action.state.pending) onClose() }}>
      <DialogContent className="sm:max-w-sm" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>拉取镜像</DialogTitle>
          <DialogDescription className="sr-only">从一个镜像引用拉取到本机</DialogDescription>
        </DialogHeader>
        <Field data-invalid={fieldError ? true : undefined}>
          <FieldLabel htmlFor="image-pull-ref">镜像引用</FieldLabel>
          <FieldDescription>
            name[:tag][@sha256:…]，例如 nginx:1.27；不写标签时 docker 取 latest。
          </FieldDescription>
          <Input
            id="image-pull-ref"
            className="mono"
            autoFocus
            value={image}
            placeholder="nginx:1.27"
            aria-invalid={Boolean(fieldError)}
            aria-describedby={fieldError ? errorId : undefined}
            onChange={(event) => {
              setImage(event.target.value)
              setFieldError(null)
              action.setError(null)
            }}
            onKeyDown={(event) => {
              if (event.key !== 'Enter') return
              event.preventDefault()
              void submit()
            }}
          />
          {fieldError ? <FieldError id={errorId}>{fieldError}</FieldError> : null}
        </Field>
        <RunActionError message={action.state.error} />
        <DialogFooter>
          <Button variant="outline" disabled={action.state.pending} onClick={onClose}>取消</Button>
          <Button disabled={action.state.pending} onClick={() => void submit()}>
            {action.state.pending ? '拉取中…' : '拉取'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ============================================================
 * 添加网络 / 数据卷
 * ============================================================ */

/**
 * 创建网络 / 数据卷：名字在前端按 Docker 规则校验，直接执行对应剧本
 * （不是危险操作，不需要当前密码再认证，也不预演）。
 */
export function ResourceCreateDialog({
  open,
  kind,
  onClose,
  runs,
  onCreated,
  onRun,
}: {
  open: boolean
  kind: 'network' | 'volume'
  onClose: () => void
  runs: Runs
  onCreated: () => void
  onRun: (run: RunRecord | null) => void
}) {
  const [name, setName] = useState('')
  const [fieldError, setFieldError] = useState<string | null>(null)
  const action = useRunAction()
  const errorId = useId()
  const isNetwork = kind === 'network'
  const noun = isNetwork ? '网络' : '数据卷'

  useEffect(() => {
    if (!open) return
    setName('')
    setFieldError(null)
    action.reset()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, kind])

  async function submit() {
    if (action.state.pending) return
    const invalid = resourceNameError(name)
    if (invalid) {
      setFieldError(invalid)
      return
    }
    const clean = name.trim()
    const result = await action.run(() =>
      runs.runDirect(isNetwork ? 'network_create' : 'volume_create', { name: clean }),
    )
    if (!result || !result.ok) return
    setFieldError(null)
    toast.success('已创建' + noun + ' ' + clean)
    onRun(result.run)
    onCreated()
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !action.state.pending) onClose() }}>
      <DialogContent className="sm:max-w-sm" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{'添加' + noun}</DialogTitle>
          <DialogDescription className="sr-only">创建一个 Docker {noun}</DialogDescription>
        </DialogHeader>
        <Field data-invalid={fieldError ? true : undefined}>
          <FieldLabel htmlFor="resource-create-name">名称</FieldLabel>
          <FieldDescription>
            字母或数字开头，只含字母、数字、下划线、点、连字符；例如 {isNetwork ? 'app_net' : 'app_data'}。
          </FieldDescription>
          <Input
            id="resource-create-name"
            className="mono"
            autoFocus
            value={name}
            placeholder={isNetwork ? 'app_net' : 'app_data'}
            aria-invalid={Boolean(fieldError)}
            aria-describedby={fieldError ? errorId : undefined}
            onChange={(event) => {
              setName(event.target.value)
              setFieldError(null)
              action.setError(null)
            }}
            onKeyDown={(event) => {
              if (event.key !== 'Enter') return
              event.preventDefault()
              void submit()
            }}
          />
          {fieldError ? <FieldError id={errorId}>{fieldError}</FieldError> : null}
        </Field>
        <RunActionError message={action.state.error} />
        <DialogFooter>
          <Button variant="outline" disabled={action.state.pending} onClick={onClose}>取消</Button>
          <Button disabled={action.state.pending} onClick={() => void submit()}>
            {action.state.pending ? '创建中…' : '创建'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ============================================================
 * 停止 Compose 项目
 * ============================================================ */

export function ComposeStopDialog({
  open,
  project,
  onClose,
  runs,
  onDone,
  onRun,
}: {
  open: boolean
  project: ComposeProject | null
  onClose: () => void
  runs: Runs
  onDone: (project: ComposeProject, removeVolumes: boolean) => void
  onRun: (run: RunRecord | null) => void
}) {
  const [removeVolumes, setRemoveVolumes] = useState(false)
  const [text, setText] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [pending, setPending] = useState(false)
  const name = project?.name || ''

  useEffect(() => {
    if (!open) return
    setRemoveVolumes(false)
    setText('')
    setError(null)
    setPending(false)
  }, [open, name])

  const needsName = removeVolumes
  const matched = !needsName || text === name
  const external = composeExternal(project)
  const externalFile = external ? composeFile(project) : null
  const fileMissing = external && composeFileMissing(project)
  const fileSymlink = external && composeFileSymlink(project)
  /* 外部项目原地停止依赖接口给的真实路径；缺失/软链时 engine 会拒绝，
   * 与列表里的只读状态保持一致，提前禁用。 */
  const blocked = external && (!externalFile || fileMissing || fileSymlink)
  const blockedReason = !blocked
    ? undefined
    : fileMissing
      ? '配置文件不存在：' + COMPOSE_FILE_BLOCKED_HINT
      : fileSymlink
        ? '配置文件是软链：' + COMPOSE_FILE_BLOCKED_HINT
        : '接口没有给出这个项目的配置文件路径，无法原地停止'

  async function submit() {
    if (!project || pending || !matched || blocked) return
    setPending(true)
    setError(null)
    try {
      // 外部项目原地操作：file 用接口给的真实配置路径，不让面板拼 compose.yaml；
      // 内部项目继续走原 compose_down（路径由 zaobot.compose_root 生成）。
      const result = external
        ? await runs.runDirect('compose_host_down', {
            project: project.name,
            file: externalFile,
            remove_volumes: Boolean(removeVolumes),
          })
        : await runs.runDirect('compose_down', {
            project: project.name,
            remove_volumes: Boolean(removeVolumes),
          })
      if (!result.ok) {
        setError('执行失败。' + failureText(result.run))
        onRun(result.run)
        return
      }
      onDone(project, Boolean(removeVolumes))
      onRun(result.run)
    } catch (caught) {
      setError(errorText(caught))
    } finally {
      setPending(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !pending) onClose() }}>
      <DialogContent className="sm:max-w-sm" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{'停止 Compose 项目 ' + name}</DialogTitle>
          <DialogDescription>
            {external
              ? '会原地停止并移除这个外部项目的容器；compose 文件与项目目录留在原处，不迁移、不改写。默认保留命名卷。'
              : '会停止并移除项目的容器。项目目录与 compose.yaml 保留，需要时可以重新启动。'}
          </DialogDescription>
        </DialogHeader>
        {external ? (
          <p
            role="status"
            className="rounded-md border border-danger/40 bg-danger-soft/40 p-2 text-xs text-danger"
          >
            外部项目不由面板管理：面板只做原地启停/拉取，不会删除、移动或改写它的文件。
            如果不在这里停止，卸载 ZaoBot 也不会停止这些容器；勾选删除命名卷会丢失数据。
          </p>
        ) : null}
        <FieldGroup>
          <Field orientation="horizontal">
            <Checkbox
              id="compose-stop-volumes"
              checked={removeVolumes}
              disabled={pending}
              onCheckedChange={(value) => {
                setRemoveVolumes(value === true)
                setText('')
                setError(null)
              }}
            />
            <FieldLabel htmlFor="compose-stop-volumes" className="font-normal">
              同时删除命名卷（卷里的数据不可恢复）
            </FieldLabel>
          </Field>
          {needsName ? (
            <Field>
              <FieldLabel htmlFor="compose-stop-name">输入项目名确认</FieldLabel>
              <FieldDescription>{'输入 ' + name + ' 以确认删除命名卷'}</FieldDescription>
              <Input
                id="compose-stop-name"
                className="mono"
                autoFocus
                value={text}
                placeholder={name}
                aria-invalid={!matched}
                onChange={(event) => {
                  setText(event.target.value)
                  setError(null)
                }}
              />
            </Field>
          ) : null}
        </FieldGroup>
        <RunActionError message={error} />
        <DialogFooter>
          <Button variant="outline" disabled={pending} onClick={onClose}>取消</Button>
          <Button
            variant="danger"
            disabled={pending || !matched || blocked}
            title={
              blocked
                ? blockedReason
                : !matched
                  ? '请输入项目名 ' + name
                  : undefined
            }
            onClick={() => void submit()}
          >
            {pending ? '停止中…' : removeVolumes ? '停止并删除卷' : '停止'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ============================================================
 * 清理剧本（docker_cleanup）
 * ============================================================ */

interface PlaybookDefinition {
  id?: string
  name?: string
  description?: string
  params?: Array<{ name: string; label?: string; help?: string; required?: boolean }>
}

const CLEANUP_SCOPES: Array<[string, string]> = [
  ['dangling_images', '悬空镜像'],
  ['stopped_containers', '已停止容器'],
  ['unused_networks', '未使用网络'],
  ['build_cache', '构建缓存'],
  ['unused_volumes', '未使用数据卷（不可恢复）'],
]

export function CleanupDialog({
  open,
  onClose,
  api,
  runs,
  confirm,
  onRun,
  onCompleted,
  initialScope,
  scopes,
}: {
  open: boolean
  onClose: () => void
  api: Api
  runs: Runs
  confirm: (options: ConfirmOptions) => Promise<boolean>
  onRun: (run: RunRecord | null) => void
  /** 清理成功后先刷新页面数据再关框（可选；刷新失败不影响清理结果）。 */
  onCompleted?: () => void | Promise<void>
  initialScope?: string
  /** 允许的清理范围；不传表示全部。给出的顺序不生效，始终按 CLEANUP_SCOPES 的固定顺序展示。 */
  scopes?: string[]
}) {
  /* 数组 prop 每次渲染都可能换引用：按内容拼 key，避免把 effect 每帧重跑。 */
  const scopesKey = scopes ? scopes.join('|') : ''
  const allowedScopes = useMemo(() => {
    if (!scopesKey) return CLEANUP_SCOPES
    const wanted = new Set(scopesKey.split('|'))
    const filtered = CLEANUP_SCOPES.filter(([value]) => wanted.has(value))
    /* 只给未知值时不至于渲染空 select；按“未限制”兜底。 */
    return filtered.length ? filtered : CLEANUP_SCOPES
  }, [scopesKey])
  const [playbook, setPlaybook] = useState<PlaybookDefinition | null>(null)
  const [scope, setScope] = useState(allowedScopes[0][0])
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const [pending, setPending] = useState(false)

  useEffect(() => {
    if (!open) return
    let alive = true
    setLoading(true)
    setError(null)
    setPending(false)
    /* 初始范围优先用调用方给的 initialScope（必须在允许列表里），否则取第一个允许范围。 */
    setScope(
      initialScope && allowedScopes.some(([value]) => value === initialScope)
        ? initialScope
        : allowedScopes[0][0],
    )
    api.get<{ playbook?: PlaybookDefinition } | PlaybookDefinition>('/playbooks/docker_cleanup')
      .then((data) => {
        if (!alive) return
        const value = data && typeof data === 'object' && 'playbook' in data
          ? (data as { playbook?: PlaybookDefinition }).playbook
          : (data as PlaybookDefinition)
        if (!value || !value.id) throw new Error('清理剧本的定义不完整')
        setPlaybook(value)
      })
      .catch((caught) => {
        if (alive) setError(errorText(caught))
      })
      .finally(() => {
        if (alive) setLoading(false)
      })
    return () => {
      alive = false
    }
  }, [open, api, initialScope, allowedScopes])

  async function submit() {
    if (pending || loading) return
    const label = CLEANUP_SCOPES.find(([value]) => value === scope)?.[1] || scope
    /* 卷清理是不可恢复的破坏性操作：二次确认必须输入固定文本，且明确说明
     * 连卸载应用后保留的命名卷也会被删除（docker volume prune -a）。 */
    const confirmed = scope === 'unused_volumes'
      ? await confirm({
          tone: 'danger',
          title: '清理未使用数据卷',
          body:
            '所有未被任何容器使用的数据卷都会被永久删除，包括卸载应用后保留下来的命名数据卷。' +
            '删除后无法恢复，建议先备份。',
          confirmLabel: '永久删除数据卷',
          requireText: '清理未使用卷',
        })
      : await confirm({
          tone: 'danger',
          title: '执行清理剧本',
          body: '按范围「' + label + '」清理未使用对象。清理不会删除任何卷；这一步不可恢复。',
          confirmLabel: '执行清理',
        })
    if (!confirmed) return
    setPending(true)
    setError(null)
    try {
      const result = await runs.dryThenRun('docker_cleanup', { scope })
      if (!result.ok) {
        setError(result.stage === 'dry' ? '预演没有通过，未改动系统。' + failureText(result.run) : '执行失败。' + failureText(result.run))
        onRun(result.run)
        return
      }
      toast.success('清理完成')
      onRun(result.run)
      /* 清理会改动容器/镜像/卷/网络/缓存：先让页面失效并重取相关查询，再关框，
       * 避免列表、计数在用户看到「清理完成」后仍是旧数据。刷新失败不回滚清理结果。 */
      try {
        await onCompleted?.()
      } catch {
        /* 清理已经成功；刷新失败只影响数据的新鲜度，由轮询/手动刷新兜底。 */
      }
      onClose()
    } catch (caught) {
      setError(errorText(caught))
    } finally {
      setPending(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !pending) onClose() }}>
      <DialogContent className="sm:max-w-sm" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>清理未使用对象</DialogTitle>
          <DialogDescription>
            {scopesKey
              ? '本次只清理' + allowedScopes.map(([, label]) => label).join(' / ') + '；后端会先做只读预检。'
              : (playbook?.description || '按范围清理悬空镜像 / 已停止容器 / 未使用网络 / 构建缓存 / 未使用数据卷。')}
          </DialogDescription>
        </DialogHeader>
        <Field>
          <FieldLabel htmlFor="cleanup-scope">清理范围</FieldLabel>
          <FieldDescription>
            {scope === 'unused_volumes'
              ? '只清理未被任何容器使用的数据卷；删除后不可恢复，建议先备份。后端会先做只读预检。'
              : '清理永不含卷（ADR-015）；后端会先做只读预检。'}
          </FieldDescription>
          {/* NativeSelect 底层仍是原生 select：只用于固定枚举值，避免再引入
           * Radix Select 的浮层。scopes 收窄时仍保留 select（即使只剩一项），
           * 标签与说明不消失。 */}
          <NativeSelect
            id="cleanup-scope"
            className="w-full max-[959px]:h-[40px]"
            value={scope}
            disabled={pending || loading}
            onChange={(event) => setScope(event.target.value)}
          >
            {allowedScopes.map(([value, label]) => (
              <option key={value} value={value}>{label}（{value}）</option>
            ))}
          </NativeSelect>
        </Field>
        <RunActionError message={error} />
        <DialogFooter>
          <Button variant="outline" disabled={pending} onClick={onClose}>取消</Button>
          <Button variant="danger" disabled={pending || loading || !playbook} onClick={() => void submit()}>
            {pending ? '执行中…' : loading ? '读取剧本…' : '执行清理'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* 执行报告的呈现统一在 components/run-report-dialog.tsx（F-03b）。 */