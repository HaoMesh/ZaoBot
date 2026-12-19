/* 数据库分段（F-17）：库清单 / 新建 / 删除 / 备份。
 *
 * 写操作全部走内置剧本：db_create、db_drop（runDirect），db_dump（dryThenRun）。
 * 没有「执行 SQL」入口（ADR-018 决策六）。删除要手打库名；备份成功后切到
 * 备份分段，由页面记下库与文件名并高亮。 */

import { useEffect, useId, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { DatabaseIcon, PlusIcon, RefreshCwIcon } from 'lucide-react'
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
import { EmptyState } from '@/components/empty-state'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/components/resource-view'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  backupFileError,
  backupFileName,
  backupFormatHelp,
  bindingConflictText,
  dbNameError,
  dbSizeText,
  useDbDatabases,
  type DbDatabase,
  type DbEngine,
  type DbSourceOrigin,
} from '@/lib/db'

const CHARSETS = [
  { value: 'utf8mb4', label: 'utf8mb4（推荐）' },
  { value: 'utf8mb4_unicode_ci', label: 'utf8mb4_unicode_ci' },
]

export interface DatabasesSectionProps {
  connection: string
  engine: DbEngine
  /** 当前来源是本机/Docker 应用/远程保存的连接。 */
  origin: DbSourceOrigin
  /** 「位置」列的细节：本机引擎名，或远程/Docker 连接名 + 引擎。 */
  location: string
  onReport: (run: RunRecord | null) => void
  onBackedUp: (info: { database: string; file: string }) => void
  onOpenConnections: () => void
  onOpenUsers: () => void
  onOpenBackups: () => void
  onOpenBindings: () => void
}

interface CreateState {
  name: string
  charset: string
  error: string | null
  nameError: string | null
}

interface BackupState {
  database: string
  file: string
  fileError: string | null
  phase: 'dry' | 'run' | null
  error: string | null
}

export function DatabasesSection({
  connection,
  engine,
  origin,
  location,
  onReport,
  onBackedUp,
  onOpenConnections,
  onOpenUsers,
  onOpenBackups,
  onOpenBindings,
}: DatabasesSectionProps) {
  const { runs } = useServices()
  const queryClient = useQueryClient()
  const query = useDbDatabases(connection, engine, { sizes: true })
  const { confirm, dialog: confirmDialog } = useConfirm()
  const formId = useId()

  const [create, setCreate] = useState<CreateState | null>(null)
  const [backup, setBackup] = useState<BackupState | null>(null)
  const [busy, setBusy] = useState<null | 'create' | 'delete'>(null)
  const [bindingError, setBindingError] = useState<string | null>(null)

  useEffect(() => {
    setCreate(null)
    setBackup(null)
    setBusy(null)
    setBindingError(null)
  }, [connection, engine])

  const items = query.data && Array.isArray(query.data.items) ? query.data.items : []
  const creating = busy === 'create'
  const deleting = busy === 'delete'
  const originBadge =
    origin === 'docker'
      ? { label: 'Docker 应用', variant: 'outline' as const }
      : origin === 'remote'
        ? { label: '远程', variant: 'outline' as const }
        : { label: '本机', variant: 'neutral' as const }

  async function refresh() {
    await queryClient.invalidateQueries({ queryKey: ['db', 'databases', connection, engine], refetchType: 'all' })
  }

  function openCreate() {
    setCreate({ name: '', charset: 'utf8mb4', error: null, nameError: null })
  }

  async function submitCreate() {
    if (!create || creating) return
    const nameError = dbNameError(engine, create.name)
    if (nameError) {
      setCreate((current) => (current ? { ...current, nameError } : current))
      return
    }
    const database = create.name.trim()
    setBusy('create')
    setCreate((current) => (current ? { ...current, error: null, nameError: null } : current))
    try {
      const result = await runs.runDirect('db_create', {
        engine,
        connection,
        database,
        ...(engine === 'mysql' ? { charset: create.charset } : {}),
      })
      if (!result.ok) {
        onReport(result.run)
        setCreate((current) =>
          current ? { ...current, error: '创建失败。' + failureText(result.run) } : current,
        )
        return
      }
      toast.success('数据库 ' + database + ' 已创建')
      setCreate(null)
      await refresh()
    } catch (error) {
      setCreate((current) => (current ? { ...current, error: errorText(error) } : current))
    } finally {
      setBusy(null)
    }
  }

  async function drop(database: DbDatabase) {
    if (busy) return
    const name = database.name
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除数据库 ' + name,
      body: '库内数据会一并删除，不可恢复。需要的话先用「备份」导出。',
      confirmLabel: '删除数据库',
      requireText: name,
    })
    if (!confirmed) return
    setBusy('delete')
    setBindingError(null)
    try {
      const result = await runs.runDirect('db_drop', { engine, connection, database: name })
      if (!result.ok) {
        onReport(result.run)
        toast.error('删除失败，数据库可能还在。' + failureText(result.run))
        return
      }
      toast.success('数据库 ' + name + ' 已删除')
      await refresh()
    } catch (error) {
      const conflict = bindingConflictText(error)
      if (conflict) {
        setBindingError(conflict)
        toast.error(conflict)
        return
      }
      toast.error('删除失败，数据库可能还在。' + errorText(error))
    } finally {
      setBusy(null)
    }
  }

  function openBackup(database: DbDatabase) {
    if (busy) return
    setBackup({
      database: database.name,
      file: backupFileName(engine, database.name),
      fileError: null,
      phase: null,
      error: null,
    })
  }

  async function submitBackup() {
    if (!backup || backup.phase) return
    const fileError = backupFileError(engine, backup.file)
    if (fileError) {
      setBackup((current) => (current ? { ...current, fileError } : current))
      return
    }
    const file = backup.file.trim()
    const database = backup.database
    setBackup((current) => (current ? { ...current, fileError: null, error: null, phase: 'dry' } : current))
    try {
      /* 大库导出可能跑几十分钟（剧本 timeout_secs: 3600）；不设客户端上限，
       * 否则前端先 abort、后端继续跑，用户看到假失败。 */
      const outcome = await runs.dryThenRun(
        'db_dump',
        { engine, connection, database, dump_file: file },
        {
          onStage: (stage) => setBackup((current) => (current ? { ...current, phase: stage } : current)),
          timeoutMs: 0,
        },
      )
      if (!outcome.ok) {
        const prefix = outcome.stage === 'dry' ? '预演没有通过，未改动系统。' : '导出失败。'
        setBackup((current) =>
          current ? { ...current, phase: null, error: prefix + failureText(outcome.run) } : current,
        )
        onReport(outcome.run)
        return
      }
      toast.success('已导出数据库 ' + database)
      setBackup(null)
      await refresh()
      await queryClient.invalidateQueries({ queryKey: ['db', 'backups'], refetchType: 'all' })
      onBackedUp({ database, file })
    } catch (error) {
      setBackup((current) => (current ? { ...current, phase: null, error: errorText(error) } : current))
    }
  }

  const columns: Array<DataColumn<DbDatabase>> = [
    {
      key: 'name',
      title: '数据库名',
      mono: true,
      truncate: 'short',
      flex: 40,
      render: (row) => row.name,
      titleValue: (row) => row.name,
    },
    {
      key: 'size',
      title: '大小',
      num: true,
      render: (row) => dbSizeText(row.bytes),
      titleValue: (row) => dbSizeText(row.bytes),
    },
    {
      key: 'location',
      title: '位置',
      truncate: 'mid',
      render: () => (
        <span className="flex items-center gap-1.5">
          <Badge variant={originBadge.variant}>{originBadge.label}</Badge>
          <span className="truncate text-ink-2">{location}</span>
        </span>
      ),
      titleValue: () => originBadge.label + ' ' + location,
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[136px]',
      render: (row) => (
        <span className="flex flex-wrap items-center gap-1">
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={Boolean(busy)}
            onClick={() => openBackup(row)}
          >
            备份
          </Button>
          <Button
            type="button"
            size="xs"
            variant="destructive"
            disabled={Boolean(busy)}
            onClick={() => void drop(row)}
          >
            删除
          </Button>
        </span>
      ),
    },
  ]

  const ids = {
    name: formId + '-name',
    charset: formId + '-charset',
    file: formId + '-file',
  }

  return (
    <section className="flex flex-col gap-3" aria-label="数据库">
      <div className="flex flex-wrap items-center gap-2" role="group" aria-label="数据库操作">
        <Button size="sm" disabled={Boolean(busy)} onClick={openCreate}>
          <PlusIcon data-icon="inline-start" />
          添加数据库
        </Button>
        <Button size="sm" variant="outline" onClick={onOpenUsers}>
          管理员密码
        </Button>
        <Button size="sm" variant="outline" onClick={onOpenConnections}>
          远程数据库
        </Button>
        <Button
          size="sm"
          variant="outline"
          disabled={query.isFetching}
          onClick={() => void query.refetch()}
        >
          <RefreshCwIcon data-icon="inline-start" />
          {query.isFetching ? '同步中…' : '同步数据库'}
        </Button>
        <Button size="sm" variant="outline" onClick={onOpenBackups}>
          备份管理
        </Button>
      </div>

      {bindingError ? (
        <Alert variant="warning">
          <AlertTitle>数据库被应用绑定引用</AlertTitle>
          <AlertDescription>
            <p>{bindingError}</p>
            <Button size="sm" variant="outline" className="mt-2" onClick={onOpenBindings}>
              查看应用绑定
            </Button>
          </AlertDescription>
        </Alert>
      ) : null}

      <p className="text-sm text-ink-3">
        库清单来自当前连接；删除与备份都走内置剧本，没有任意 SQL 入口。口令不回显，用户管理见「用户」分段。
      </p>

      {query.isPending && !query.data ? (
        <Skeleton className="h-40 w-full" />
      ) : query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>读取数据库失败</AlertTitle>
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
        items.length === 0 ? (
          <EmptyState
            icon={DatabaseIcon}
            title="暂无数据"
            body="这个连接还没有数据库。"
            action={
              <Button size="sm" onClick={openCreate}>
                <PlusIcon data-icon="inline-start" />
                添加数据库
              </Button>
            }
          />
        ) : (
          <>
            <DataTable
              className="max-[959px]:hidden"
              columns={columns}
              rows={items}
              rowKey={(row) => row.name}
              minWidth={560}
              empty="暂无数据"
            />
            <div
              className="hidden max-[959px]:flex flex-col gap-2"
              aria-label="数据库列表"
            >
              {items.map((row) => (
                <div
                  key={row.name}
                  className="flex flex-col gap-2 rounded-lg border border-border bg-card p-3"
                >
                  <div className="flex min-w-0 items-start justify-between gap-3">
                    <span className="mono min-w-0 truncate font-medium" title={row.name}>
                      {row.name}
                    </span>
                    <span className="num shrink-0 text-sm text-ink-2">{dbSizeText(row.bytes)}</span>
                  </div>
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span className="flex min-w-0 items-center gap-1.5 text-xs text-ink-3">
                      <Badge variant={originBadge.variant}>{originBadge.label}</Badge>
                      <span className="truncate">{location}</span>
                    </span>
                    <span className="flex items-center gap-1">
                      <Button
                        type="button"
                        size="xs"
                        variant="outline"
                        disabled={Boolean(busy)}
                        onClick={() => openBackup(row)}
                      >
                        备份
                      </Button>
                      <Button
                        type="button"
                        size="xs"
                        variant="destructive"
                        disabled={Boolean(busy)}
                        onClick={() => void drop(row)}
                      >
                        删除
                      </Button>
                    </span>
                  </div>
                </div>
              ))}
            </div>
          </>
        )
      ) : null}

      {deleting ? <p className="text-xs text-ink-3" role="status">正在删除…</p> : null}

      <Dialog open={create != null} onOpenChange={(value) => { if (!value && !creating) setCreate(null) }}>
        <DialogContent className="sm:max-w-md" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>新建数据库</DialogTitle>
            <DialogDescription>
              {engine === 'mysql'
                ? '库名只允许字母、数字与下划线；字符集缺省 utf8mb4。'
                : 'PostgreSQL 没有字符集概念；库名只允许小写字母、数字与下划线。'}
            </DialogDescription>
          </DialogHeader>
          {create ? (
            <div className="flex flex-col gap-4">
              <FieldGroup className="gap-3">
                <Field data-invalid={create.nameError ? true : undefined}>
                  <FieldLabel htmlFor={ids.name}>库名</FieldLabel>
                  <Input
                    id={ids.name}
                    className="mono"
                    value={create.name}
                    disabled={creating}
                    autoComplete="off"
                    spellCheck={false}
                    aria-invalid={create.nameError ? true : undefined}
                    aria-describedby={create.nameError ? ids.name + '-error' : undefined}
                    placeholder={engine === 'postgres' ? 'mydb' : 'mydb'}
                    onChange={(event) =>
                      setCreate((current) =>
                        current ? { ...current, name: event.target.value, nameError: null } : current,
                      )
                    }
                  />
                  {create.nameError ? <FieldError id={ids.name + '-error'}>{create.nameError}</FieldError> : null}
                </Field>

                {engine === 'mysql' ? (
                  <Field>
                    <FieldLabel htmlFor={ids.charset}>字符集</FieldLabel>
                    <NativeSelect
                      id={ids.charset}
                      className="w-full max-[959px]:h-10"
                      value={create.charset}
                      disabled={creating}
                      onChange={(event) =>
                        setCreate((current) =>
                          current ? { ...current, charset: event.target.value } : current,
                        )
                      }
                    >
                      {CHARSETS.map((charset) => (
                        <option key={charset.value} value={charset.value}>{charset.label}</option>
                      ))}
                    </NativeSelect>
                    <FieldDescription>PostgreSQL 没有字符集概念，该字段只在 MySQL 下出现。</FieldDescription>
                  </Field>
                ) : (
                  <FieldDescription>
                    PostgreSQL 没有字符集概念，创建时不会发送 charset 参数。
                  </FieldDescription>
                )}
              </FieldGroup>

              {create.error ? (
                <Alert variant="destructive">
                  <AlertTitle>创建失败</AlertTitle>
                  <AlertDescription>{create.error}</AlertDescription>
                </Alert>
              ) : null}

              <DialogFooter>
                <Button variant="outline" disabled={creating} onClick={() => setCreate(null)}>取消</Button>
                <Button disabled={creating} onClick={() => void submitCreate()}>
                  {creating ? '创建中…' : '创建'}
                </Button>
              </DialogFooter>
            </div>
          ) : null}
        </DialogContent>
      </Dialog>

      <Dialog open={backup != null} onOpenChange={(value) => { if (!value && !backup?.phase) setBackup(null) }}>
        <DialogContent className="sm:max-w-md" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>备份数据库 {backup?.database || ''}</DialogTitle>
            <DialogDescription>
              文件名只能是 basename，落在面板固定的备份目录（{engine === 'postgres' ? 'postgres' : 'mysql'} 子目录）。
              {backupFormatHelp(engine)}执行前自动做只读预检。
            </DialogDescription>
          </DialogHeader>
          {backup ? (
            <div className="flex flex-col gap-4">
              <Field data-invalid={backup.fileError ? true : undefined}>
                <FieldLabel htmlFor={ids.file}>文件名</FieldLabel>
                <Input
                  id={ids.file}
                  className="mono"
                  value={backup.file}
                  disabled={Boolean(backup.phase)}
                  autoComplete="off"
                  spellCheck={false}
                  aria-invalid={backup.fileError ? true : undefined}
                  aria-describedby={backup.fileError ? ids.file + '-error' : undefined}
                  onChange={(event) =>
                    setBackup((current) =>
                      current ? { ...current, file: event.target.value, fileError: null } : current,
                    )
                  }
                />
                {backup.fileError ? <FieldError id={ids.file + '-error'}>{backup.fileError}</FieldError> : null}
              </Field>

              {backup.error ? (
                <Alert variant="destructive">
                  <AlertTitle>导出失败</AlertTitle>
                  <AlertDescription>{backup.error}</AlertDescription>
                </Alert>
              ) : null}

              <DialogFooter>
                <Button variant="outline" disabled={Boolean(backup.phase)} onClick={() => setBackup(null)}>
                  取消
                </Button>
                <Button disabled={Boolean(backup.phase)} onClick={() => void submitBackup()}>
                  {backup.phase === 'dry' ? '预演中…' : backup.phase === 'run' ? '导出中…' : '备份'}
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