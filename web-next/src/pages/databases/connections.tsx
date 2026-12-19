/* 连接管理（F-17）：列表 / 新建 / 编辑 / 删除 / 探测。
 *
 * 连接只决定「剧本连哪个库」，不是数据库本身。删除连接的确认文案必须写明
 * 这一点。口令只在新建/编辑的请求体里出现，响应只有 has_password；探测失败按
 * 后端的 kind（auth / unavailable）给出不同的话。 */

import { useEffect, useId, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { Link } from 'react-router'
import { PlusIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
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
import {
  Field,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { DataTable, type DataColumn } from '@/components/data-table'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import {
  DB_ENGINES,
  ENGINE_DEFAULT_PORT,
  connectionAddress,
  connectionBody,
  connectionDraftFrom,
  connectionErrors,
  connectionPassText,
  emptyConnectionDraft,
  engineLabel,
  hasErrors,
  isManagedConnection,
  normalizeEngine,
  probeErrorInfo,
  useDbConnections,
  type ConnectionDraft,
  type ConnectionErrors,
  type DbConnection,
  type DbEngine,
} from '@/lib/db'
import { DbPasswordInput } from './fields'

interface ProbeResult {
  tone: 'ok' | 'error'
  text: string
}

export interface ConnectionsDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** 新建/编辑/删除后通知页面刷新选择器。 */
  onChanged?: () => void
}

export function ConnectionsDialog({ open, onOpenChange, onChanged }: ConnectionsDialogProps) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const query = useDbConnections(open)
  const { confirm, dialog: confirmDialog } = useConfirm()
  const formId = useId()

  const [draft, setDraft] = useState<ConnectionDraft | null>(null)
  const [editing, setEditing] = useState<DbConnection | null>(null)
  const [errors, setErrors] = useState<ConnectionErrors>({})
  const [actionError, setActionError] = useState<string | null>(null)
  const [busy, setBusy] = useState<null | 'save'>(null)
  const [probing, setProbing] = useState<string | null>(null)
  const [probes, setProbes] = useState<Record<string, ProbeResult>>({})

  useEffect(() => {
    if (open) return
    setDraft(null)
    setEditing(null)
    setErrors({})
    setActionError(null)
    setBusy(null)
    setProbing(null)
    setProbes({})
  }, [open])

  const connections = query.data && Array.isArray(query.data.items) ? query.data.items : []
  const saving = busy === 'save'

  async function refresh() {
    await queryClient.invalidateQueries({ queryKey: ['db', 'connections'], refetchType: 'all' })
    onChanged?.()
  }

  function startCreate() {
    setEditing(null)
    setDraft(emptyConnectionDraft('mysql'))
    setErrors({})
    setActionError(null)
  }

  function startEdit(connection: DbConnection) {
    setEditing(connection)
    setDraft(connectionDraftFrom(connection))
    setErrors({})
    setActionError(null)
  }

  function changeEngine(engine: DbEngine) {
    setDraft((current) => {
      if (!current) return current
      const previousDefault = String(ENGINE_DEFAULT_PORT[current.engine])
      const next = { ...current, engine }
      if (!current.port.trim() || current.port.trim() === previousDefault) {
        next.port = String(ENGINE_DEFAULT_PORT[engine])
      }
      return next
    })
  }

  function update(patch: Partial<ConnectionDraft>) {
    setDraft((current) => (current ? { ...current, ...patch } : current))
  }

  async function save() {
    if (!draft || saving) return
    const nextErrors = connectionErrors(draft)
    setErrors(nextErrors)
    if (hasErrors(nextErrors)) return
    setActionError(null)
    setBusy('save')
    try {
      const body = connectionBody(draft, { editing: Boolean(editing) })
      if (editing) {
        await api.put(`/db/connections/${encodeURIComponent(editing.id)}`, body)
        toast.success('连接已更新')
      } else {
        await api.post('/db/connections', body)
        toast.success('连接已创建')
      }
      setDraft(null)
      setEditing(null)
      await refresh()
    } catch (error) {
      setActionError(errorText(error))
    } finally {
      setBusy(null)
    }
  }

  async function probe(connection: DbConnection) {
    if (!connection || probing) return
    setProbing(connection.id)
    try {
      const data = await api.post<{ version?: string }>(
        `/db/connections/${encodeURIComponent(connection.id)}/probe`,
        undefined,
        { timeoutMs: 0 },
      )
      const version = data && data.version ? String(data.version) : '未知版本'
      setProbes((current) => ({ ...current, [connection.id]: { tone: 'ok', text: '版本 ' + version } }))
      toast.success('连接可用：' + version)
    } catch (error) {
      const info = probeErrorInfo(error)
      setProbes((current) => ({ ...current, [connection.id]: { tone: 'error', text: info.text } }))
      toast.error(info.text)
    } finally {
      setProbing(null)
    }
  }

  async function remove(connection: DbConnection) {
    if (!connection) return
    const name = connection.name || connection.id
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除连接 ' + name,
      body: '只删除面板里保存的连接，不影响数据库本身。数据库、用户与数据都不会被改动。',
      confirmLabel: '删除连接',
    })
    if (!confirmed) return
    try {
      await api.del(`/db/connections/${encodeURIComponent(connection.id)}`)
      toast.success('连接已删除')
      setProbes((current) => {
        const next = { ...current }
        delete next[connection.id]
        return next
      })
      await refresh()
    } catch (error) {
      toast.error('删除连接失败：' + errorText(error))
    }
  }

  const columns: Array<DataColumn<DbConnection>> = [
    {
      key: 'name',
      title: '名称',
      truncate: 'short',
      render: (connection) => (
        <span className="flex min-w-0 items-center gap-1.5">
          <span className="truncate">{connection.name || connection.id}</span>
          {isManagedConnection(connection) ? (
            <Badge variant="outline" className="shrink-0">Docker 应用</Badge>
          ) : null}
        </span>
      ),
      titleValue: (connection) => connection.name || connection.id,
    },
    { key: 'engine', title: '引擎', render: (connection) => engineLabel(connection.engine) },
    {
      key: 'address',
      title: '地址',
      mono: true,
      truncate: 'mid',
      render: (connection) => connectionAddress(connection),
      titleValue: (connection) => connectionAddress(connection),
    },
    {
      key: 'username',
      title: '用户',
      mono: true,
      truncate: 'short',
      render: (connection) => connection.username || '—',
    },
    {
      key: 'pass',
      title: '口令',
      render: (connection) => connectionPassText(connection),
    },
    {
      key: 'probe',
      title: '探测',
      truncate: 'mid',
      render: (connection) => {
        const result = probes[connection.id]
        if (!result) return <span className="text-ink-3">—</span>
        return (
          <span className={result.tone === 'ok' ? 'text-ok' : 'text-danger'} title={result.text}>
            {result.text}
          </span>
        )
      },
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[168px]',
      render: (connection) => {
        const managed = isManagedConnection(connection)
        const managedHint =
          'Docker 受管连接来自应用实例，名称、地址与口令由应用维护；请到 Docker 应用页启动/停止或删除实例。'
        return (
          <span className="flex flex-wrap items-center gap-1">
            <Button
              type="button"
              size="xs"
              variant="outline"
              disabled={probing != null}
              onClick={() => void probe(connection)}
            >
              {probing === connection.id ? '探测中…' : '探测'}
            </Button>
            <span className="inline-flex items-center gap-1" title={managed ? managedHint : undefined}>
              <Button
                type="button"
                size="xs"
                variant="ghost"
                disabled={managed}
                aria-disabled={managed || undefined}
                onClick={() => startEdit(connection)}
              >
                编辑
              </Button>
              <Button
                type="button"
                size="xs"
                variant="destructive"
                disabled={managed}
                aria-disabled={managed || undefined}
                onClick={() => void remove(connection)}
              >
                删除
              </Button>
            </span>
          </span>
        )
      },
    },
  ]

  const fieldIds = {
    engine: formId + '-engine',
    name: formId + '-name',
    socket: formId + '-socket',
    host: formId + '-host',
    port: formId + '-port',
    username: formId + '-username',
    pass: formId + '-pass',
  }

  return (
    <>
      <Dialog open={open} onOpenChange={(value) => { if (!saving) onOpenChange(value) }}>
        <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-3xl" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>{draft ? (editing ? '编辑连接' : '新建连接') : '数据库连接'}</DialogTitle>
            <DialogDescription>
              连接只决定剧本连哪个数据库；口令只用于连接，不会回显，也不写进执行记录。
            </DialogDescription>
          </DialogHeader>

          {draft ? (
            <div className="flex flex-col gap-4">
              <FieldGroup className="gap-3">
                <Field>
                  <FieldLabel htmlFor={fieldIds.engine}>引擎</FieldLabel>
                  <NativeSelect
                    id={fieldIds.engine}
                    className="w-full max-[959px]:h-10"
                    value={draft.engine}
                    disabled={saving}
                    onChange={(event) => {
                      const engine = normalizeEngine(event.target.value)
                      if (engine) changeEngine(engine)
                    }}
                  >
                    {DB_ENGINES.map((engine) => (
                      <option key={engine.id} value={engine.id}>{engine.label}</option>
                    ))}
                  </NativeSelect>
                </Field>

                <Field data-invalid={errors.name ? true : undefined}>
                  <FieldLabel htmlFor={fieldIds.name}>名称</FieldLabel>
                  <Input
                    id={fieldIds.name}
                    value={draft.name}
                    disabled={saving}
                    autoComplete="off"
                    aria-invalid={errors.name ? true : undefined}
                    aria-describedby={errors.name ? fieldIds.name + '-error' : undefined}
                    placeholder="例如 生产库"
                    onChange={(event) => update({ name: event.target.value })}
                  />
                  {errors.name ? <FieldError id={fieldIds.name + '-error'}>{errors.name}</FieldError> : null}
                </Field>

                {draft.engine === 'mysql' ? (
                  <Field data-invalid={errors.socket ? true : undefined}>
                    <FieldLabel htmlFor={fieldIds.socket}>socket（可选）</FieldLabel>
                    <Input
                      id={fieldIds.socket}
                      className="mono"
                      value={draft.socket}
                      disabled={saving}
                      autoComplete="off"
                      aria-invalid={errors.socket ? true : undefined}
                      aria-describedby={errors.socket ? fieldIds.socket + '-error' : fieldIds.socket + '-help'}
                      placeholder="/run/mysqld/mysqld.sock"
                      onChange={(event) => update({ socket: event.target.value })}
                    />
                    <FieldDescription id={fieldIds.socket + '-help'}>
                      给了 socket 就优先于 host/port；本机 MySQL 通常用它。
                    </FieldDescription>
                    {errors.socket ? <FieldError id={fieldIds.socket + '-error'}>{errors.socket}</FieldError> : null}
                  </Field>
                ) : null}

                <Field data-invalid={errors.host ? true : undefined}>
                  <FieldLabel htmlFor={fieldIds.host}>主机</FieldLabel>
                  <Input
                    id={fieldIds.host}
                    className="mono"
                    value={draft.host}
                    disabled={saving}
                    autoComplete="off"
                    aria-invalid={errors.host ? true : undefined}
                    aria-describedby={errors.host ? fieldIds.host + '-error' : undefined}
                    placeholder="127.0.0.1"
                    onChange={(event) => update({ host: event.target.value })}
                  />
                  {errors.host ? <FieldError id={fieldIds.host + '-error'}>{errors.host}</FieldError> : null}
                </Field>

                <Field data-invalid={errors.port ? true : undefined}>
                  <FieldLabel htmlFor={fieldIds.port}>端口</FieldLabel>
                  <Input
                    id={fieldIds.port}
                    type="number"
                    inputMode="numeric"
                    min={1}
                    max={65535}
                    className="num"
                    value={draft.port}
                    disabled={saving}
                    aria-invalid={errors.port ? true : undefined}
                    aria-describedby={errors.port ? fieldIds.port + '-error' : undefined}
                    onChange={(event) => update({ port: event.target.value })}
                  />
                  {errors.port ? <FieldError id={fieldIds.port + '-error'}>{errors.port}</FieldError> : null}
                </Field>

                <Field data-invalid={errors.username ? true : undefined}>
                  <FieldLabel htmlFor={fieldIds.username}>用户名</FieldLabel>
                  <Input
                    id={fieldIds.username}
                    className="mono"
                    value={draft.username}
                    disabled={saving}
                    autoComplete="off"
                    aria-invalid={errors.username ? true : undefined}
                    aria-describedby={errors.username ? fieldIds.username + '-error' : undefined}
                    placeholder={draft.engine === 'postgres' ? 'postgres' : 'root'}
                    onChange={(event) => update({ username: event.target.value })}
                  />
                  {errors.username ? <FieldError id={fieldIds.username + '-error'}>{errors.username}</FieldError> : null}
                </Field>

                <Field data-invalid={errors.pass ? true : undefined}>
                  <FieldLabel htmlFor={fieldIds.pass}>口令</FieldLabel>
                  <DbPasswordInput
                    id={fieldIds.pass}
                    value={draft.pass}
                    disabled={saving}
                    invalid={Boolean(errors.pass)}
                    describedBy={errors.pass ? fieldIds.pass + '-error' : fieldIds.pass + '-help'}
                    placeholder={editing && editing.has_password ? '留空沿用已保存的口令' : '可留空（免密连接）'}
                    onChange={(value) => update({ pass: value })}
                  />
                  <FieldDescription id={fieldIds.pass + '-help'}>
                    {editing && editing.has_password
                      ? '口令不会回显；留空表示沿用当前口令。'
                      : '只用于连接数据库；面板不会把口令写进列表、审计或执行记录。'}
                  </FieldDescription>
                  {errors.pass ? <FieldError id={fieldIds.pass + '-error'}>{errors.pass}</FieldError> : null}
                </Field>
              </FieldGroup>

              {actionError ? (
                <Alert variant="destructive">
                  <AlertTitle>保存失败</AlertTitle>
                  <AlertDescription>{actionError}</AlertDescription>
                </Alert>
              ) : null}

              <DialogFooter>
                <Button
                  variant="outline"
                  disabled={saving}
                  onClick={() => {
                    setDraft(null)
                    setEditing(null)
                    setErrors({})
                    setActionError(null)
                  }}
                >
                  返回列表
                </Button>
                <Button disabled={saving} onClick={() => void save()}>
                  {saving ? '保存中…' : editing ? '保存修改' : '创建连接'}
                </Button>
              </DialogFooter>
            </div>
          ) : (
            <div className="flex flex-col gap-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <p className="max-w-[58ch] text-sm text-ink-3">
                  本机默认连接不在这里；这里管理远程/显式保存的连接。
                  Docker 应用连接是只读的，请到{' '}
                  <Link to="/containers?tab=apps" className="underline">Docker 应用页</Link>
                  {' '}处理实例。
                </p>
                <Button size="sm" onClick={startCreate}>
                  <PlusIcon data-icon="inline-start" />
                  新建连接
                </Button>
              </div>

              {query.isPending && !query.data ? (
                <Skeleton className="h-36 w-full" />
              ) : query.isError && !query.data ? (
                <Alert variant="destructive">
                  <AlertTitle>读取连接失败</AlertTitle>
                  <AlertDescription>{errorText(query.error)}</AlertDescription>
                  <Button size="sm" variant="outline" className="mt-2" onClick={() => void query.refetch()}>
                    重试
                  </Button>
                </Alert>
              ) : (
                <DataTable
                  columns={columns}
                  rows={connections}
                  rowKey={(connection) => connection.id}
                  minWidth={760}
                  empty="还没有保存的连接。"
                />
              )}
            </div>
          )}
        </DialogContent>
      </Dialog>
      {confirmDialog}
    </>
  )
}