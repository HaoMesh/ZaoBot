/* 应用绑定（ADR-041 §2.3 / C41-03）：来源固定、库/用户/目标与连接信息模板。
 *
 * 绑定只是面板元数据：不复制库、不改站点配置，也不保存口令。列表与复制文本
 * 里的口令位置固定是占位符 __PASSWORD__；真正的口令只在创建/改密用户时设置。
 * 删除用户/库被后端绑定守卫拦住时，页面会引导到这里解除绑定。 */

import { useId, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { LinkIcon, PlusIcon, RefreshCwIcon } from 'lucide-react'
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
import { Textarea } from '@/components/ui/textarea'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/components/resource-view'
import { ApiError } from '@/lib/api'
import { useServices } from '@/lib/services'
import { useSitesList, type Site } from '@/lib/sites'
import type { AppInstancesResponse } from '@/lib/apps'
import { toast } from '@/lib/toast'
import { backupTimeText } from '@/lib/db'
import {
  BINDING_PASSWORD_PLACEHOLDER,
  bindingEnvTemplate,
  bindingTargetLabel,
  bindingTargetText,
  createDbBinding,
  dbNameError,
  dbUserError,
  deleteDbBinding,
  engineLabel,
  sourceDisplay,
  sourceOriginLabel,
  updateDbBinding,
  useDbBindings,
  useDbDatabases,
  useDbUsers,
  type DbBinding,
  type DbBindingTargetKind,
  type DbEngine,
  type DbSource,
  type DbSourceOrigin,
} from '@/lib/db'

/** 目标站点/应用列表只在对应类型被选中时拉取，避免无关请求。 */
function useAppInstanceOptions(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery<AppInstancesResponse>({
    queryKey: ['apps', 'instances'],
    queryFn: () => api.get<AppInstancesResponse>('/apps/instances'),
    enabled: status === 'authed' && enabled,
    staleTime: 10_000,
  })
}

/** 390 触控目标：根字号可能让 h-10 只有 35px，这里显式保证 ≥36px。 */
const TOUCH_BUTTON = 'max-[959px]:min-h-[36px]'

interface CreateDraft {
  database: string
  username: string
  target_kind: DbBindingTargetKind
  target_id: string
  note: string
  error: string | null
  databaseError: string | null
  usernameError: string | null
  targetError: string | null
  busy: boolean
}

interface EditDraft {
  binding: DbBinding
  target_kind: DbBindingTargetKind
  target_id: string
  note: string
  error: string | null
  targetError: string | null
  busy: boolean
}

function emptyDraft(): CreateDraft {
  return {
    database: '',
    username: '',
    target_kind: 'site',
    target_id: '',
    note: '',
    error: null,
    databaseError: null,
    usernameError: null,
    targetError: null,
    busy: false,
  }
}

export interface BindingsSectionProps {
  /** 规范来源 id：local:<engine> / app:<instance> / conn:<id>。 */
  sourceId: string | null
  source: DbSource | null
  connection: string
  engine: DbEngine
  origin: DbSourceOrigin
}

interface TargetPickerProps {
  id: string
  kind: DbBindingTargetKind
  value: string
  disabled: boolean
  loading: boolean
  error: string | null
  sites: Site[]
  apps: string[]
  onChange: (value: string) => void
}

/** 站点/应用用下拉；清单没取到时退化为手填，并说明原因。 */
function TargetPicker({
  id,
  kind,
  value,
  disabled,
  loading,
  error,
  sites,
  apps,
  onChange,
}: TargetPickerProps) {
  if (kind === 'manual') {
    return (
      <Field>
        <FieldLabel htmlFor={id}>目标</FieldLabel>
        <Input
          id={id}
          value={value}
          disabled={disabled}
          autoComplete="off"
          placeholder="例如 报表任务 / 临时脚本"
          onChange={(event) => onChange(event.target.value)}
        />
        <FieldDescription>手动目标只存一段备注，不会写入任何站点或应用配置。</FieldDescription>
      </Field>
    )
  }
  const options = kind === 'site' ? sites.map((site) => site.domain) : apps
  const label = kind === 'site' ? '目标站点' : '目标应用'
  if (loading && options.length === 0) {
    return (
      <Field>
        <FieldLabel htmlFor={id}>{label}</FieldLabel>
        <NativeSelect id={id} className="w-full max-[959px]:h-10" disabled>
          <option value="">读取中…</option>
        </NativeSelect>
      </Field>
    )
  }
  if (options.length === 0) {
    return (
      <Field>
        <FieldLabel htmlFor={id}>{label}</FieldLabel>
        <Input
          id={id}
          value={value}
          disabled={disabled}
          autoComplete="off"
          placeholder={error ? '读取清单失败，可手动填写' : '手动填写目标'}
          onChange={(event) => onChange(event.target.value)}
        />
        {error ? <FieldError>{error}</FieldError> : null}
      </Field>
    )
  }
  return (
    <Field>
      <FieldLabel htmlFor={id}>{label}</FieldLabel>
      <NativeSelect
        id={id}
        className="w-full max-[959px]:h-10"
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value)}
      >
        <option value="">选择{label.replace('目标', '')}</option>
        {options.map((option) => (
          <option key={option} value={option}>
            {option}
          </option>
        ))}
      </NativeSelect>
    </Field>
  )
}

export function BindingsSection({
  sourceId,
  source,
  connection,
  engine,
  origin,
}: BindingsSectionProps) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const query = useDbBindings(sourceId)
  const { confirm, dialog: confirmDialog } = useConfirm()
  const formId = useId()

  const [create, setCreate] = useState<CreateDraft | null>(null)
  const [edit, setEdit] = useState<EditDraft | null>(null)
  const [info, setInfo] = useState<DbBinding | null>(null)
  const [unbinding, setUnbinding] = useState<string | null>(null)

  const creating = create != null
  const databasesQuery = useDbDatabases(connection, engine, {
    sizes: false,
    enabled: creating,
  })
  const usersQuery = useDbUsers(connection, engine, creating)
  const wantSites = Boolean((create && create.target_kind === 'site') || (edit && edit.target_kind === 'site'))
  const wantApps = Boolean((create && create.target_kind === 'app') || (edit && edit.target_kind === 'app'))
  const sitesQuery = useSitesList(wantSites)
  const appsQuery = useAppInstanceOptions(wantApps)

  const sites = sitesQuery.data && Array.isArray(sitesQuery.data.items) ? sitesQuery.data.items : []
  const apps =
    appsQuery.data && Array.isArray(appsQuery.data.items)
      ? appsQuery.data.items.map((item) => item.id)
      : []
  const databaseOptions =
    databasesQuery.data && Array.isArray(databasesQuery.data.items)
      ? databasesQuery.data.items.map((item) => item.name)
      : []
  const userOptions =
    usersQuery.data && Array.isArray(usersQuery.data.items)
      ? usersQuery.data.items.map((item) => item.name)
      : []

  const items = query.data && Array.isArray(query.data.items) ? query.data.items : []
  const display = sourceDisplay(source)

  async function refresh() {
    await queryClient.invalidateQueries({ queryKey: ['db', 'bindings'], refetchType: 'all' })
  }

  function openCreate() {
    setCreate(emptyDraft())
  }

  function openEdit(binding: DbBinding) {
    setEdit({
      binding,
      target_kind: (binding.target_kind as DbBindingTargetKind) || 'manual',
      target_id: binding.target_id || '',
      note: binding.note || '',
      error: null,
      targetError: null,
      busy: false,
    })
  }

  function updateCreate(patch: Partial<CreateDraft>) {
    setCreate((current) => (current ? { ...current, ...patch } : current))
  }

  function updateEdit(patch: Partial<EditDraft>) {
    setEdit((current) => (current ? { ...current, ...patch } : current))
  }

  async function submitCreate() {
    if (!create || create.busy) return
    if (!sourceId) {
      updateCreate({ error: '当前来源没有规范 id，无法创建绑定' })
      return
    }
    const databaseError = dbNameError(engine, create.database)
    const usernameError = dbUserError(engine, create.username)
    const targetError = create.target_id.trim() ? null : '目标不能为空'
    if (databaseError || usernameError || targetError) {
      updateCreate({ databaseError, usernameError, targetError, error: null })
      return
    }
    updateCreate({
      busy: true,
      error: null,
      databaseError: null,
      usernameError: null,
      targetError: null,
    })
    try {
      await createDbBinding(api, {
        source_id: sourceId,
        database: create.database.trim(),
        username: create.username.trim(),
        target_kind: create.target_kind,
        target_id: create.target_id.trim(),
        note: create.note.trim() || null,
      })
      toast.success('应用绑定已创建')
      setCreate(null)
      await refresh()
    } catch (error) {
      const conflict =
        error instanceof ApiError && (error.status === 409 || (error.body as { kind?: unknown } | null)?.kind === 'conflict')
      updateCreate({
        busy: false,
        error: conflict
          ? '该绑定已存在（来源、库、用户与目标都相同）。可在列表中编辑目标或备注。'
          : errorText(error),
      })
    }
  }

  async function submitEdit() {
    if (!edit || edit.busy) return
    const targetError = edit.target_id.trim() ? null : '目标不能为空'
    if (targetError) {
      updateEdit({ targetError, error: null })
      return
    }
    updateEdit({ busy: true, error: null, targetError: null })
    try {
      await updateDbBinding(api, edit.binding.id, {
        target_kind: edit.target_kind,
        target_id: edit.target_id.trim(),
        /* 后端把空串当作“清除备注”；null 会被视为未提供而保留旧值。 */
        note: edit.note.trim(),
      })
      toast.success('绑定已更新')
      setEdit(null)
      await refresh()
    } catch (error) {
      const conflict =
        error instanceof ApiError && (error.status === 409 || (error.body as { kind?: unknown } | null)?.kind === 'conflict')
      updateEdit({
        busy: false,
        error: conflict
          ? '该绑定已存在（来源、库、用户与目标都相同）。'
          : errorText(error),
      })
    }
  }

  async function unbind(binding: DbBinding) {
    if (unbinding) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '解除绑定 ' + binding.database,
      body:
        '只删除这条应用绑定元数据，不会改动数据库、用户或站点配置。'
        + (binding.note ? ' 备注：' + binding.note : ''),
      confirmLabel: '解除绑定',
    })
    if (!confirmed) return
    setUnbinding(binding.id)
    try {
      await deleteDbBinding(api, binding.id)
      toast.success('绑定已解除')
      await refresh()
    } catch (error) {
      toast.error('解除绑定失败：' + errorText(error))
    } finally {
      setUnbinding(null)
    }
  }

  async function copyTemplate(binding: DbBinding) {
    const text = bindingEnvTemplate(binding, source)
    try {
      await navigator.clipboard.writeText(text)
      toast.success('连接信息已复制（口令为占位符）')
    } catch {
      toast.error('复制失败，请在连接信息对话框中手动选择复制')
    }
  }

  const columns: Array<DataColumn<DbBinding>> = [
    {
      key: 'database',
      title: '数据库',
      mono: true,
      truncate: 'short',
      render: (row) => row.database,
      titleValue: (row) => row.database,
    },
    {
      key: 'username',
      title: '用户',
      mono: true,
      truncate: 'short',
      render: (row) => row.username,
    },
    {
      key: 'target',
      title: '目标',
      truncate: 'mid',
      render: (row) => (
        <span className="flex min-w-0 flex-col">
          <span className="truncate" title={bindingTargetText(row)}>
            <Badge variant="outline" className="mr-1">
              {bindingTargetLabel(row.target_kind)}
            </Badge>
            {row.target_id || '—'}
          </span>
          {row.note ? (
            <span className="truncate text-xs text-ink-3" title={row.note}>
              {row.note}
            </span>
          ) : null}
        </span>
      ),
      titleValue: (row) => bindingTargetText(row) + (row.note ? ' · ' + row.note : ''),
    },
    {
      key: 'source',
      title: '来源',
      truncate: 'short',
      render: () => (
        <span className="flex min-w-0 items-center gap-1.5">
          <Badge variant={origin === 'local' ? 'neutral' : 'outline'}>
            {sourceOriginLabel(origin)}
          </Badge>
          <span className="truncate" title={display?.name}>
            {display?.name || sourceId || '—'}
          </span>
        </span>
      ),
      titleValue: () => (display?.name || sourceId || '—') + ' · ' + sourceOriginLabel(origin),
    },
    {
      key: 'updated',
      title: '更新时间',
      mono: true,
      render: (row) => backupTimeText(row.updated_at),
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[200px]',
      render: (row) => (
        <span className="flex flex-nowrap items-center gap-1 whitespace-nowrap">
          <Button
            type="button"
            size="xs"
            variant="outline"
            className={TOUCH_BUTTON}
            onClick={() => setInfo(row)}
          >
            <LinkIcon data-icon="inline-start" />
            连接信息
          </Button>
          <Button
            type="button"
            size="xs"
            variant="ghost"
            className={TOUCH_BUTTON}
            onClick={() => openEdit(row)}
          >
            编辑
          </Button>
          <Button
            type="button"
            size="xs"
            variant="destructive"
            className={TOUCH_BUTTON}
            disabled={unbinding === row.id}
            onClick={() => void unbind(row)}
          >
            {unbinding === row.id ? '解除中…' : '解除绑定'}
          </Button>
        </span>
      ),
    },
  ]

  const ids = {
    database: formId + '-database',
    username: formId + '-username',
    targetKind: formId + '-target-kind',
    target: formId + '-target',
    note: formId + '-note',
    editTargetKind: formId + '-edit-target-kind',
    editTarget: formId + '-edit-target',
    editNote: formId + '-edit-note',
    template: formId + '-template',
  }

  const sourceTitle = display?.name || sourceId || '当前来源'
  const template = info ? bindingEnvTemplate(info, source) : ''

  function databaseField(draft: CreateDraft) {
    const error = draft.databaseError
    return (
      <Field data-invalid={error ? true : undefined}>
        <FieldLabel htmlFor={ids.database}>数据库</FieldLabel>
        {databaseOptions.length > 0 ? (
          <NativeSelect
            id={ids.database}
            className="w-full max-[959px]:h-10"
            value={draft.database}
            disabled={draft.busy}
            onChange={(event) => updateCreate({ database: event.target.value, databaseError: null })}
          >
            <option value="">选择数据库</option>
            {databaseOptions.map((name) => (
              <option key={name} value={name}>{name}</option>
            ))}
          </NativeSelect>
        ) : (
          <Input
            id={ids.database}
            className="mono"
            value={draft.database}
            disabled={draft.busy}
            autoComplete="off"
            spellCheck={false}
            placeholder={
              databasesQuery.isError ? '读取库清单失败，可手动填写库名' : '数据库名'
            }
            onChange={(event) => updateCreate({ database: event.target.value, databaseError: null })}
          />
        )}
        <FieldDescription>
          {databasesQuery.isError
            ? '读取库清单失败：' + errorText(databasesQuery.error) + '；可以手动填写。'
            : '库清单来自当前来源；绑定不会创建数据库。'}
        </FieldDescription>
        {error ? <FieldError id={ids.database + '-error'}>{error}</FieldError> : null}
      </Field>
    )
  }

  function userField(draft: CreateDraft) {
    const error = draft.usernameError
    return (
      <Field data-invalid={error ? true : undefined}>
        <FieldLabel htmlFor={ids.username}>用户</FieldLabel>
        {userOptions.length > 0 ? (
          <NativeSelect
            id={ids.username}
            className="w-full max-[959px]:h-10"
            value={draft.username}
            disabled={draft.busy}
            onChange={(event) => updateCreate({ username: event.target.value, usernameError: null })}
          >
            <option value="">选择用户</option>
            {userOptions.map((name) => (
              <option key={name} value={name}>{name}</option>
            ))}
          </NativeSelect>
        ) : (
          <Input
            id={ids.username}
            className="mono"
            value={draft.username}
            disabled={draft.busy}
            autoComplete="off"
            spellCheck={false}
            placeholder={usersQuery.isError ? '读取用户失败，可手动填写' : '用户名'}
            onChange={(event) => updateCreate({ username: event.target.value, usernameError: null })}
          />
        )}
        <FieldDescription>
          {usersQuery.isError
            ? '读取用户清单失败：' + errorText(usersQuery.error) + '；可以手动填写。'
            : '绑定只引用已有用户；口令请用「用户」页签的创建/改密流程保存。'}
        </FieldDescription>
        {error ? <FieldError id={ids.username + '-error'}>{error}</FieldError> : null}
      </Field>
    )
  }

  return (
    <section className="flex min-w-0 flex-col gap-3" aria-label="应用绑定">
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
        <p className="min-w-0 text-sm text-ink-3">
          绑定记录哪个站点/应用使用当前来源的哪个库和用户；只是元数据，不改站点配置。
          口令不保存在绑定里。
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <Button size="sm" variant="outline" className={TOUCH_BUTTON} disabled={query.isFetching} onClick={() => void query.refetch()}>
            <RefreshCwIcon data-icon="inline-start" />
            {query.isFetching ? '刷新中…' : '刷新'}
          </Button>
          <Button size="sm" className={TOUCH_BUTTON} onClick={openCreate}>
            <PlusIcon data-icon="inline-start" />
            新建绑定
          </Button>
        </div>
      </div>

      <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs text-ink-3">
        <span>当前来源：</span>
        <Badge variant={origin === 'local' ? 'neutral' : 'outline'}>{sourceOriginLabel(origin)}</Badge>
        <span className="mono max-w-full truncate" title={sourceTitle}>{sourceTitle}</span>
        <span>· {engineLabel(engine)}</span>
      </div>

      {query.isPending && !query.data ? (
        <Skeleton className="h-40 w-full" />
      ) : query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>读取应用绑定失败</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <Button size="sm" variant="outline" className={TOUCH_BUTTON + ' mt-2'} onClick={() => void query.refetch()}>
            重试
          </Button>
        </Alert>
      ) : query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的数据</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
        </Alert>
      ) : null}

      {query.data ? (
        items.length === 0 ? (
          <EmptyState
            icon={LinkIcon}
            title="暂无应用绑定"
            body="为当前来源创建绑定后，这里会显示哪个站点/应用在使用哪个库和用户。"
            action={
              <Button size="sm" className={TOUCH_BUTTON} onClick={openCreate}>
                <PlusIcon data-icon="inline-start" />
                新建绑定
              </Button>
            }
          />
        ) : (
          <>
            <DataTable
              className="table-fixed max-[959px]:hidden"
              columns={columns}
              rows={items}
              rowKey={(row) => row.id}
              minWidth={760}
              empty="暂无应用绑定"
            />
            <div
              className="hidden max-[959px]:flex flex-col gap-2"
              aria-label="应用绑定列表"
            >
              {items.map((row) => (
                <div
                  key={row.id}
                  className="flex min-w-0 flex-col gap-2 rounded-lg border border-border bg-card p-3"
                >
                  <div className="flex min-w-0 items-start justify-between gap-3">
                    <span className="mono min-w-0 truncate font-medium" title={row.database}>
                      {row.database}
                    </span>
                    <Badge variant="outline" className="shrink-0">
                      {bindingTargetLabel(row.target_kind)}
                    </Badge>
                  </div>
                  <div className="flex min-w-0 flex-col gap-1 text-xs text-ink-3">
                    <span className="min-w-0 truncate" title={row.username}>
                      用户 <span className="mono text-ink-2">{row.username}</span>
                    </span>
                    <span className="min-w-0 truncate" title={row.target_id}>
                      目标 {row.target_id || '—'}
                    </span>
                    {row.note ? (
                      <span className="min-w-0 break-words" title={row.note}>
                        备注 {row.note}
                      </span>
                    ) : null}
                    <span>更新 {backupTimeText(row.updated_at)}</span>
                  </div>
                  <div className="flex flex-wrap items-center gap-1">
                    <Button type="button" size="sm" variant="outline" className={TOUCH_BUTTON} onClick={() => setInfo(row)}>
                      连接信息
                    </Button>
                    <Button type="button" size="sm" variant="ghost" className={TOUCH_BUTTON} onClick={() => openEdit(row)}>
                      编辑
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="destructive"
                      className={TOUCH_BUTTON}
                      disabled={unbinding === row.id}
                      onClick={() => void unbind(row)}
                    >
                      {unbinding === row.id ? '解除中…' : '解除绑定'}
                    </Button>
                  </div>
                </div>
              ))}
            </div>
          </>
        )
      ) : null}

      {/* 新建绑定：来源固定当前选择 */}
      <Dialog open={create != null} onOpenChange={(value) => { if (!value && !create?.busy) setCreate(null) }}>
        <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-lg" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>新建绑定</DialogTitle>
            <DialogDescription>
              来源固定为当前选择；绑定只记录目标关系，不创建库或用户，也不保存口令。
            </DialogDescription>
          </DialogHeader>
          {create ? (
            <div className="flex min-w-0 flex-col gap-4">
              <FieldGroup className="gap-3">
                <Field>
                  <FieldLabel htmlFor={ids.database + '-source'}>来源</FieldLabel>
                  <div
                    id={ids.database + '-source'}
                    className="flex min-w-0 flex-wrap items-center gap-2 rounded-md border border-border px-3 py-2 text-sm"
                  >
                    <Badge variant={origin === 'local' ? 'neutral' : 'outline'}>
                      {sourceOriginLabel(origin)}
                    </Badge>
                    <span className="mono min-w-0 truncate" title={sourceTitle}>{sourceTitle}</span>
                    <span className="text-xs text-ink-3">{engineLabel(engine)}</span>
                  </div>
                </Field>
                {databaseField(create)}
                {userField(create)}
                <Field>
                  <FieldLabel htmlFor={ids.targetKind}>目标类型</FieldLabel>
                  <NativeSelect
                    id={ids.targetKind}
                    className="w-full max-[959px]:h-10"
                    value={create.target_kind}
                    disabled={create.busy}
                    onChange={(event) =>
                      updateCreate({
                        target_kind: event.target.value as DbBindingTargetKind,
                        target_id: '',
                        targetError: null,
                      })
                    }
                  >
                    <option value="site">站点</option>
                    <option value="app">应用</option>
                    <option value="manual">手动</option>
                  </NativeSelect>
                </Field>
                <TargetPicker
                  id={ids.target}
                  kind={create.target_kind}
                  value={create.target_id}
                  disabled={create.busy}
                  loading={sitesQuery.isPending || appsQuery.isPending}
                  error={
                    create.target_kind === 'site'
                      ? sitesQuery.error
                        ? errorText(sitesQuery.error)
                        : null
                      : create.target_kind === 'app'
                        ? appsQuery.error
                          ? errorText(appsQuery.error)
                          : null
                        : null
                  }
                  sites={sites}
                  apps={apps}
                  onChange={(value) => updateCreate({ target_id: value, targetError: null })}
                />
                {create.targetError ? <FieldError>{create.targetError}</FieldError> : null}
                <Field>
                  <FieldLabel htmlFor={ids.note}>备注（可选）</FieldLabel>
                  <Textarea
                    id={ids.note}
                    value={create.note}
                    disabled={create.busy}
                    maxLength={500}
                    placeholder="例如 主站订单库"
                    onChange={(event) => updateCreate({ note: event.target.value })}
                  />
                </Field>
              </FieldGroup>

              <p className="text-xs text-ink-3">
                口令不在绑定里保存；复制连接信息时口令位置是占位符 {BINDING_PASSWORD_PLACEHOLDER}。
              </p>

              {create.error ? (
                <Alert variant="destructive">
                  <AlertTitle>创建失败</AlertTitle>
                  <AlertDescription>{create.error}</AlertDescription>
                </Alert>
              ) : null}

              <DialogFooter>
                <Button variant="outline" className={TOUCH_BUTTON} disabled={create.busy} onClick={() => setCreate(null)}>
                  取消
                </Button>
                <Button className={TOUCH_BUTTON} disabled={create.busy} onClick={() => void submitCreate()}>
                  {create.busy ? '创建中…' : '创建绑定'}
                </Button>
              </DialogFooter>
            </div>
          ) : null}
        </DialogContent>
      </Dialog>

      {/* 编辑目标/备注；来源、库、用户不可改（要换就删旧建新） */}
      <Dialog open={edit != null} onOpenChange={(value) => { if (!value && !edit?.busy) setEdit(null) }}>
        <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-lg" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>编辑绑定</DialogTitle>
            <DialogDescription>
              只能修改目标与备注。要更换来源、数据库或用户，请解除旧绑定后重新创建。
            </DialogDescription>
          </DialogHeader>
          {edit ? (
            <div className="flex min-w-0 flex-col gap-4">
              <div className="flex min-w-0 flex-wrap items-center gap-2 rounded-md border border-border px-3 py-2 text-sm">
                <span className="mono">{edit.binding.database}</span>
                <span className="text-ink-3">/</span>
                <span className="mono">{edit.binding.username}</span>
              </div>
              <FieldGroup className="gap-3">
                <Field>
                  <FieldLabel htmlFor={ids.editTargetKind}>目标类型</FieldLabel>
                  <NativeSelect
                    id={ids.editTargetKind}
                    className="w-full max-[959px]:h-10"
                    value={edit.target_kind}
                    disabled={edit.busy}
                    onChange={(event) =>
                      updateEdit({
                        target_kind: event.target.value as DbBindingTargetKind,
                        target_id: '',
                        targetError: null,
                      })
                    }
                  >
                    <option value="site">站点</option>
                    <option value="app">应用</option>
                    <option value="manual">手动</option>
                  </NativeSelect>
                </Field>
                <TargetPicker
                  id={ids.editTarget}
                  kind={edit.target_kind}
                  value={edit.target_id}
                  disabled={edit.busy}
                  loading={sitesQuery.isPending || appsQuery.isPending}
                  error={
                    edit.target_kind === 'site'
                      ? sitesQuery.error
                        ? errorText(sitesQuery.error)
                        : null
                      : edit.target_kind === 'app'
                        ? appsQuery.error
                          ? errorText(appsQuery.error)
                          : null
                        : null
                  }
                  sites={sites}
                  apps={apps}
                  onChange={(value) => updateEdit({ target_id: value, targetError: null })}
                />
                {edit.targetError ? <FieldError>{edit.targetError}</FieldError> : null}
                <Field>
                  <FieldLabel htmlFor={ids.editNote}>备注（可选）</FieldLabel>
                  <Textarea
                    id={ids.editNote}
                    value={edit.note}
                    disabled={edit.busy}
                    maxLength={500}
                    onChange={(event) => updateEdit({ note: event.target.value })}
                  />
                </Field>
              </FieldGroup>

              {edit.error ? (
                <Alert variant="destructive">
                  <AlertTitle>保存失败</AlertTitle>
                  <AlertDescription>{edit.error}</AlertDescription>
                </Alert>
              ) : null}

              <DialogFooter>
                <Button variant="outline" className={TOUCH_BUTTON} disabled={edit.busy} onClick={() => setEdit(null)}>
                  取消
                </Button>
                <Button className={TOUCH_BUTTON} disabled={edit.busy} onClick={() => void submitEdit()}>
                  {edit.busy ? '保存中…' : '保存'}
                </Button>
              </DialogFooter>
            </div>
          ) : null}
        </DialogContent>
      </Dialog>

      {/* 连接信息：只显示 env 模板，口令位置是占位符 */}
      <Dialog open={info != null} onOpenChange={(value) => { if (!value) setInfo(null) }}>
        <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-lg" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>连接信息</DialogTitle>
            <DialogDescription>
              复制到应用的环境变量模板。绑定不保存口令；
              {' '}
              {BINDING_PASSWORD_PLACEHOLDER} 是占位符，请在创建/改密用户时设置并自行填入。
            </DialogDescription>
          </DialogHeader>
          {info ? (
            <div className="flex min-w-0 flex-col gap-3">
              <Textarea
                id={ids.template}
                aria-label="环境变量模板"
                className="mono min-h-40"
                readOnly
                value={template}
                spellCheck={false}
              />
              <p className="text-xs text-ink-3">
                来源：{sourceTitle} · {info.database} / {info.username}
              </p>
              <DialogFooter>
                <Button variant="outline" className={TOUCH_BUTTON} onClick={() => setInfo(null)}>
                  关闭
                </Button>
                <Button className={TOUCH_BUTTON} onClick={() => void copyTemplate(info)}>复制</Button>
              </DialogFooter>
            </div>
          ) : null}
        </DialogContent>
      </Dialog>

      {confirmDialog}
    </section>
  )
}
