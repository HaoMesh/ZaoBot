/* 用户分段（F-17）：用户清单 / 新建（含授权）/ 改密 / 删除。
 *
 * 新建是两步：db_user_create 成功后接着对每个勾选的库执行 db_grant。
 * 两步都成功才 toast 成功；任一步失败打开执行报告并说明「用户可能已创建」。
 * 口令只在请求体里出现，提交后立刻从表单清空；改密成功后明确告知不会再次显示。
 *
 * 删除/改密 MySQL 用户时，host 必须与该用户在 mysql.user 里的值一致。内置
 * 剧本的 host choice 自 M17-04b 起接受 localhost / loopback / ::1 / any，
 * 四类主机都可用；只有无法映射到这四个值的历史 host（例如任意网段）才禁用
 * 行内操作并给出原因。 */

import { useEffect, useId, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { PlusIcon, RefreshCwIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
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
import { Skeleton } from '@/components/ui/skeleton'
import { DataTable, type DataColumn } from '@/components/data-table'
import { useConfirm } from '@/components/confirm-dialog'
import { SecretField } from '@/components/secret-field'
import { errorText } from '@/components/resource-view'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  PRIVILEGE_TEMPLATES,
  bindingConflictText,
  dbSecretError,
  dbUserError,
  grantHostParam,
  grantHosts,
  useDbDatabases,
  useDbUsers,
  type DbEngine,
  type DbUser,
  type PrivilegeTemplateId,
} from '@/lib/db'
import { DbPasswordInput } from './fields'

interface NewUserState {
  name: string
  host: string
  pass: string
  databases: string[]
  template: PrivilegeTemplateId
  nameError: string | null
  passError: string | null
  databasesError: string | null
  error: string | null
  phase: 'create' | 'grant' | null
}

interface ChangeState {
  user: DbUser
  pass: string
  confirm: string
  passError: string | null
  confirmError: string | null
  error: string | null
  busy: boolean
}

export interface UsersSectionProps {
  connection: string
  engine: DbEngine
  onReport: (run: RunRecord | null) => void
  onOpenBindings: () => void
}

export function UsersSection({ connection, engine, onReport, onOpenBindings }: UsersSectionProps) {
  const { runs } = useServices()
  const queryClient = useQueryClient()
  const query = useDbUsers(connection, engine)
  const { confirm, dialog: confirmDialog } = useConfirm()
  const formId = useId()

  const [newUser, setNewUser] = useState<NewUserState | null>(null)
  const [change, setChange] = useState<ChangeState | null>(null)
  const [deleteBusy, setDeleteBusy] = useState<string | null>(null)
  const [bindingError, setBindingError] = useState<string | null>(null)

  const databasesQuery = useDbDatabases(connection, engine, { sizes: false, enabled: newUser != null })
  const databases =
    databasesQuery.data && Array.isArray(databasesQuery.data.items)
      ? databasesQuery.data.items.map((item) => item.name)
      : []

  useEffect(() => {
    setNewUser(null)
    setChange(null)
    setDeleteBusy(null)
    setBindingError(null)
  }, [connection, engine])

  const items = query.data && Array.isArray(query.data.items) ? query.data.items : []
  const hosts = grantHosts(engine)

  async function refresh() {
    await queryClient.invalidateQueries({ queryKey: ['db', 'users', connection, engine], refetchType: 'all' })
    await queryClient.invalidateQueries({ queryKey: ['db', 'databases', connection, engine], refetchType: 'all' })
  }

  function openNew() {
    setNewUser({
      name: '',
      host: hosts.length ? hosts[0].value : '',
      pass: '',
      databases: [],
      template: 'readwrite',
      nameError: null,
      passError: null,
      databasesError: null,
      error: null,
      phase: null,
    })
  }

  async function submitNew() {
    if (!newUser || newUser.phase) return
    const nameError = dbUserError(engine, newUser.name)
    const passError = dbSecretError(newUser.pass)
    const databasesError = newUser.databases.length ? null : '至少选择一个库：授权要在库上执行'
    if (nameError || passError || databasesError) {
      setNewUser((current) =>
        current ? { ...current, nameError, passError, databasesError, error: null } : current,
      )
      return
    }
    const user = newUser.name.trim()
    const pass = newUser.pass
    const selected = newUser.databases.slice()
    const template = PRIVILEGE_TEMPLATES.find((item) => item.id === newUser.template)
    const privileges = template ? template.privileges : 'all'
    const host = newUser.host

    setNewUser((current) => (current ? { ...current, phase: 'create', error: null } : current))
    try {
      const created = await runs.runDirect('db_user_create', {
        engine,
        connection,
        user,
        ...(engine === 'mysql' ? { host } : {}),
        password: pass,
      })
      /*
       * 口令在请求发出后立刻离开表单：即使创建失败也不留在内存里。
       * 对话框在失败时会关闭，避免用同一个口令再建一次。
       */
      setNewUser((current) => (current ? { ...current, pass: '' } : current))
      if (!created.ok) {
        setNewUser(null)
        onReport(created.run)
        toast.error('创建用户失败：' + failureText(created.run))
        return
      }

      setNewUser((current) => (current ? { ...current, phase: 'grant' } : current))
      let granted = 0
      for (const database of selected) {
        const result = await runs.runDirect('db_grant', {
          engine,
          connection,
          user,
          ...(engine === 'mysql' ? { host } : {}),
          database,
          privileges,
        })
        if (!result.ok) {
          setNewUser(null)
          onReport(result.run)
          toast.error(
            '用户 ' + user + ' 已创建，但授权 ' + database + ' 失败：' + failureText(result.run),
          )
          await refresh()
          return
        }
        granted += 1
      }

      toast.success('用户 ' + user + ' 已创建并授权 ' + granted + ' 个库')
      setNewUser(null)
      await refresh()
    } catch (error) {
      setNewUser(null)
      toast.error('创建用户失败：' + errorText(error))
    }
  }

  function openChange(row: DbUser) {
    setChange({ user: row, pass: '', confirm: '', passError: null, confirmError: null, error: null, busy: false })
  }

  async function submitChange() {
    if (!change || change.busy) return
    const passError = dbSecretError(change.pass)
    const confirmError = change.pass !== change.confirm ? '两次输入的口令不一致' : null
    if (passError || confirmError) {
      setChange((current) => (current ? { ...current, passError, confirmError, error: null } : current))
      return
    }
    const user = change.user.name
    const host = grantHostParam(change.user.host)
    if (engine === 'mysql' && !host) return
    const pass = change.pass
    setChange((current) => (current ? { ...current, busy: true, pass: '', confirm: '', error: null } : current))
    try {
      const result = await runs.runDirect('db_user_password', {
        engine,
        connection,
        user,
        ...(engine === 'mysql' && host ? { host } : {}),
        password: pass,
      })
      if (!result.ok) {
        setChange(null)
        onReport(result.run)
        toast.error('修改口令失败：' + failureText(result.run))
        return
      }
      toast.success('口令已修改；口令不会再次显示。')
      setChange(null)
      await refresh()
    } catch (error) {
      setChange(null)
      toast.error('修改口令失败：' + errorText(error))
    }
  }

  async function dropUser(row: DbUser) {
    if (deleteBusy) return
    const user = row.name
    const host = grantHostParam(row.host)
    if (engine === 'mysql' && !host) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除用户 ' + user,
      body:
        engine === 'postgres'
          ? '会用 DROP ROLE 删除该角色；它已有的权限一并消失，不可恢复。'
          : '会用 DROP USER 删除该用户；它已有的权限一并消失，不可恢复。',
      confirmLabel: '删除用户',
      requireText: user,
    })
    if (!confirmed) return
    setDeleteBusy(user)
    setBindingError(null)
    try {
      const result = await runs.runDirect('db_user_drop', {
        engine,
        connection,
        user,
        ...(engine === 'mysql' && host ? { host } : {}),
      })
      if (!result.ok) {
        onReport(result.run)
        toast.error('删除用户失败：' + failureText(result.run))
        return
      }
      toast.success('用户 ' + user + ' 已删除')
      await refresh()
    } catch (error) {
      const conflict = bindingConflictText(error)
      if (conflict) {
        setBindingError(conflict)
        toast.error(conflict)
        return
      }
      toast.error('删除用户失败：' + errorText(error))
    } finally {
      setDeleteBusy(null)
    }
  }

  const columns: Array<DataColumn<DbUser>> = [
    { key: 'name', title: '用户', mono: true, truncate: 'short', render: (row) => row.name },
    ...(engine === 'mysql'
      ? [
          {
            key: 'host',
            title: '主机',
            mono: true,
            truncate: 'short',
            render: (row: DbUser) => (row.host == null || row.host === '' ? '—' : row.host),
          } as DataColumn<DbUser>,
        ]
      : []),
    {
      key: 'superuser',
      title: '超级用户',
      render: (row) => (row.superuser ? <Badge variant="warn">是</Badge> : <span className="text-ink-3">—</span>),
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[132px]',
      render: (row) => {
        const mapped = engine !== 'mysql' || Boolean(grantHostParam(row.host))
        const disabledTitle = mapped
          ? undefined
          : '该用户的 host 无法映射到剧本允许的 localhost / 127.0.0.1 / ::1 / %；请用数据库客户端处理'
        return (
          <span className="flex flex-wrap items-center gap-1" title={disabledTitle}>
            <Button
              type="button"
              size="xs"
              variant="outline"
              disabled={!mapped}
              onClick={() => openChange(row)}
            >
              改密
            </Button>
            <Button
              type="button"
              size="xs"
              variant="destructive"
              disabled={!mapped || deleteBusy === row.name}
              onClick={() => void dropUser(row)}
            >
              删除
            </Button>
          </span>
        )
      },
    },
  ]

  const ids = {
    name: formId + '-user',
    host: formId + '-host',
    pass: formId + '-pass',
    databases: formId + '-databases',
    changePass: formId + '-change-pass',
    changeConfirm: formId + '-change-confirm',
  }

  const selectedHost = newUser
    ? hosts.find((option) => option.value === newUser.host) || null
    : null

  return (
    <section className="flex flex-col gap-3" aria-label="用户">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-sm text-ink-3">
          用户与授权都走内置剧本；口令只用于本次执行，不会回显。
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <Button size="sm" variant="outline" disabled={query.isFetching} onClick={() => void query.refetch()}>
            <RefreshCwIcon data-icon="inline-start" />
            {query.isFetching ? '刷新中…' : '刷新'}
          </Button>
          <Button size="sm" disabled={newUser != null} onClick={openNew}>
            <PlusIcon data-icon="inline-start" />
            新建用户
          </Button>
        </div>
      </div>

      {bindingError ? (
        <Alert variant="warning">
          <AlertTitle>用户被应用绑定引用</AlertTitle>
          <AlertDescription>
            <p>{bindingError}</p>
            <Button size="sm" variant="outline" className="mt-2" onClick={onOpenBindings}>
              查看应用绑定
            </Button>
          </AlertDescription>
        </Alert>
      ) : null}

      {query.isPending && !query.data ? (
        <Skeleton className="h-40 w-full" />
      ) : query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>读取用户失败</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <Button size="sm" variant="outline" className="mt-2" onClick={() => void query.refetch()}>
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
        <DataTable
          columns={columns}
          rows={items}
          rowKey={(row) => row.name + '@' + (row.host || '')}
          minWidth={engine === 'mysql' ? 640 : 480}
          empty="这个连接还没有用户。"
        />
      ) : null}

      <Dialog
        open={newUser != null}
        onOpenChange={(value) => {
          if (!value && !newUser?.phase) setNewUser(null)
        }}
      >
        <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-lg" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>新建用户</DialogTitle>
            <DialogDescription>
              创建用户后立即对勾选的库授权。两步都成功才算完成；口令提交后即清空。
            </DialogDescription>
          </DialogHeader>
          {newUser ? (
            <div className="flex flex-col gap-4">
              <FieldGroup className="gap-3">
                <Field data-invalid={newUser.nameError ? true : undefined}>
                  <FieldLabel htmlFor={ids.name}>用户名</FieldLabel>
                  <Input
                    id={ids.name}
                    className="mono"
                    value={newUser.name}
                    disabled={Boolean(newUser.phase)}
                    autoComplete="off"
                    spellCheck={false}
                    aria-invalid={newUser.nameError ? true : undefined}
                    aria-describedby={newUser.nameError ? ids.name + '-error' : undefined}
                    placeholder="appuser"
                    onChange={(event) =>
                      setNewUser((current) =>
                        current
                          ? { ...current, name: event.target.value, nameError: null }
                          : current,
                      )
                    }
                  />
                  {newUser.nameError ? <FieldError id={ids.name + '-error'}>{newUser.nameError}</FieldError> : null}
                </Field>

                {engine === 'mysql' ? (
                  <Field>
                    <FieldLabel htmlFor={ids.host}>允许从哪连接</FieldLabel>
                    <NativeSelect
                      id={ids.host}
                      className="w-full max-[959px]:h-10"
                      value={newUser.host}
                      disabled={Boolean(newUser.phase)}
                      onChange={(event) =>
                        setNewUser((current) =>
                          current ? { ...current, host: event.target.value } : current,
                        )
                      }
                    >
                      {hosts.map((option) => (
                        <option key={option.value} value={option.value}>{option.label}</option>
                      ))}
                    </NativeSelect>
                    {selectedHost?.warn ? (
                      <Alert variant="warning">
                        <AlertTitle>允许从任何主机连接</AlertTitle>
                        <AlertDescription>{selectedHost.help}</AlertDescription>
                      </Alert>
                    ) : (
                      <FieldDescription>{selectedHost?.help || 'MySQL 的 user@host 主机部分。'}</FieldDescription>
                    )}
                  </Field>
                ) : null}

                <Field data-invalid={newUser.passError ? true : undefined}>
                  <FieldLabel htmlFor={ids.pass}>初始口令</FieldLabel>
                  <SecretField
                    id={ids.pass}
                    value={newUser.pass}
                    disabled={Boolean(newUser.phase)}
                    invalid={Boolean(newUser.passError)}
                    describedBy={newUser.passError ? ids.pass + '-error' : ids.pass + '-help'}
                    placeholder="8-64 位；字母、数字与 !@#%^&*()_+=-"
                    onChange={(value) =>
                      setNewUser((current) =>
                        current ? { ...current, pass: value, passError: null } : current,
                      )
                    }
                  />
                  <FieldDescription id={ids.pass + '-help'}>
                    提交后立即从表单清空；不会出现在执行记录、摘要或审计里。
                  </FieldDescription>
                  {newUser.passError ? <FieldError id={ids.pass + '-error'}>{newUser.passError}</FieldError> : null}
                </Field>

                <Field data-invalid={newUser.databasesError ? true : undefined}>
                  <FieldLabel htmlFor={ids.databases}>授权的库</FieldLabel>
                  <div
                    id={ids.databases}
                    className="flex max-h-40 flex-col gap-1 overflow-y-auto rounded-md border border-border p-2"
                  >
                    {databasesQuery.isPending ? (
                      <span className="text-xs text-ink-3">正在读取库清单…</span>
                    ) : databasesQuery.isError ? (
                      <span className="text-xs text-danger">
                        读取库清单失败：{errorText(databasesQuery.error)}
                      </span>
                    ) : databases.length === 0 ? (
                      <span className="text-xs text-ink-3">这个连接没有可授权的库。</span>
                    ) : (
                      databases.map((database) => {
                        const checked = newUser.databases.includes(database)
                        return (
                          <label key={database} className="flex items-center gap-2 text-sm">
                            <Checkbox
                              aria-label={database}
                              checked={checked}
                              disabled={Boolean(newUser.phase)}
                              onCheckedChange={(value) =>
                                setNewUser((current) => {
                                  if (!current) return current
                                  const next = new Set(current.databases)
                                  if (value === true) next.add(database)
                                  else next.delete(database)
                                  return {
                                    ...current,
                                    databases: Array.from(next),
                                    databasesError: null,
                                  }
                                })
                              }
                            />
                            <span className="mono">{database}</span>
                          </label>
                        )
                      })
                    )}
                  </div>
                  {newUser.databasesError ? (
                    <FieldError id={ids.databases + '-error'}>{newUser.databasesError}</FieldError>
                  ) : null}
                </Field>

                <Field>
                  <FieldLabel htmlFor={ids.databases + '-template'}>权限模板</FieldLabel>
                  <NativeSelect
                    id={ids.databases + '-template'}
                    className="w-full max-[959px]:h-10"
                    value={newUser.template}
                    disabled={Boolean(newUser.phase)}
                    onChange={(event) =>
                      setNewUser((current) =>
                        current
                          ? { ...current, template: event.target.value as PrivilegeTemplateId }
                          : current,
                      )
                    }
                  >
                    {PRIVILEGE_TEMPLATES.map((template) => (
                      <option key={template.id} value={template.id}>
                        {template.label}（{template.help}）
                      </option>
                    ))}
                  </NativeSelect>
                </Field>
              </FieldGroup>

              {newUser.error ? (
                <Alert variant="destructive">
                  <AlertTitle>创建失败</AlertTitle>
                  <AlertDescription>{newUser.error}</AlertDescription>
                </Alert>
              ) : null}

              <DialogFooter>
                <Button
                  variant="outline"
                  disabled={Boolean(newUser.phase)}
                  onClick={() => setNewUser(null)}
                >
                  取消
                </Button>
                <Button disabled={Boolean(newUser.phase)} onClick={() => void submitNew()}>
                  {newUser.phase === 'create'
                    ? '创建用户中…'
                    : newUser.phase === 'grant'
                      ? '授权中…'
                      : '创建并授权'}
                </Button>
              </DialogFooter>
            </div>
          ) : null}
        </DialogContent>
      </Dialog>

      <Dialog open={change != null} onOpenChange={(value) => { if (!value && !change?.busy) setChange(null) }}>
        <DialogContent className="sm:max-w-md" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>修改口令：{change?.user.name || ''}</DialogTitle>
            <DialogDescription>
              旧口令会立即失效。修改成功后口令不会再次显示。
            </DialogDescription>
          </DialogHeader>
          {change ? (
            <div className="flex flex-col gap-4">
              <Field data-invalid={change.passError ? true : undefined}>
                <FieldLabel htmlFor={ids.changePass}>新口令</FieldLabel>
                <DbPasswordInput
                  id={ids.changePass}
                  value={change.pass}
                  disabled={change.busy}
                  invalid={Boolean(change.passError)}
                  describedBy={change.passError ? ids.changePass + '-error' : undefined}
                  placeholder="8-64 位；字母、数字与 !@#%^&*()_+=-"
                  onChange={(value) =>
                    setChange((current) =>
                      current ? { ...current, pass: value, passError: null } : current,
                    )
                  }
                />
                {change.passError ? (
                  <FieldError id={ids.changePass + '-error'}>{change.passError}</FieldError>
                ) : null}
              </Field>
              <Field data-invalid={change.confirmError ? true : undefined}>
                <FieldLabel htmlFor={ids.changeConfirm}>确认新口令</FieldLabel>
                <DbPasswordInput
                  id={ids.changeConfirm}
                  value={change.confirm}
                  disabled={change.busy}
                  invalid={Boolean(change.confirmError)}
                  describedBy={change.confirmError ? ids.changeConfirm + '-error' : undefined}
                  onChange={(value) =>
                    setChange((current) =>
                      current ? { ...current, confirm: value, confirmError: null } : current,
                    )
                  }
                />
                {change.confirmError ? (
                  <FieldError id={ids.changeConfirm + '-error'}>{change.confirmError}</FieldError>
                ) : null}
              </Field>

              {change.error ? (
                <Alert variant="destructive">
                  <AlertTitle>修改失败</AlertTitle>
                  <AlertDescription>{change.error}</AlertDescription>
                </Alert>
              ) : null}

              <DialogFooter>
                <Button variant="outline" disabled={change.busy} onClick={() => setChange(null)}>
                  取消
                </Button>
                <Button disabled={change.busy} onClick={() => void submitChange()}>
                  {change.busy ? '修改中…' : '修改口令'}
                </Button>
              </DialogFooter>
            </div>
          ) : null}
        </DialogContent>
      </Dialog>

      {confirmDialog}
    </section>
  )
}