/* 备份分段（F-17）：先选库，再列 GET /api/db/{connection}/backups。
 *
 * 备份文件由后端放在 `<data_dir>/backups/db/<engine>/` 下；清单只由后端读，
 * 前端不扫目录、也不拼路径。MySQL 只有 `.sql`，PostgreSQL 只有 `.dump`。恢复走 dryThenRun('db_restore')：
 * 只替换备份归档里已有的对象，不会清空备份之外的表（MySQL 不支持 clean），失败不会自动还原。删除输入文件名，调用后端
 * `DELETE .../backups/{file}`（M17-04b）；自定义数据目录无需前端参与。 */

import { useEffect, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { Loader2Icon, RefreshCwIcon, ShieldCheckIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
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
  backupTimeText,
  deleteDbBackup,
  formatBytes,
  useDbBackups,
  useDbDatabases,
  verifyDbBackup,
  type DbBackup,
  type DbEngine,
} from '@/lib/db'

export interface BackupsSectionProps {
  connection: string
  engine: DbEngine
  /** 刚导出的库/文件：切到本分段时自动选库并高亮。 */
  focus: { database: string; file: string } | null
  onReport: (run: RunRecord | null) => void
  onGoBackup: () => void
}

interface RestoreState {
  file: string
  phase: 'dry' | 'run' | null
  error: string | null
}

interface DbVerifyState {
  file: string
  ok: boolean
  note: string
}

/** 成功时优先展示后端 note（MySQL「仅校验非空」/ PG「pg_restore --list」）。 */
function verifyTitle(state: DbVerifyState): string {
  if (!state.ok) return state.note || '归档不可读。'
  return state.note ? '已校验：' + state.note : '已校验'
}

export function BackupsSection({ connection, engine, focus, onReport, onGoBackup }: BackupsSectionProps) {
  const { api, runs } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()

  const databasesQuery = useDbDatabases(connection, engine, { sizes: false })
  const databases =
    databasesQuery.data && Array.isArray(databasesQuery.data.items)
      ? databasesQuery.data.items.map((item) => item.name)
      : []

  const [database, setDatabase] = useState(focus ? focus.database : '')
  const [highlight, setHighlight] = useState<string | null>(focus ? focus.file : null)
  const [restore, setRestore] = useState<RestoreState | null>(null)
  const [deleting, setDeleting] = useState<string | null>(null)
  const [verifying, setVerifying] = useState<string | null>(null)
  const [verifyResult, setVerifyResult] = useState<DbVerifyState | null>(null)
  const verifyRequest = useRef(0)

  const query = useDbBackups(connection, engine, database || null)
  const items = query.data && Array.isArray(query.data.items) ? query.data.items : []

  useEffect(() => {
    if (!focus) return
    setDatabase(focus.database)
    setHighlight(focus.file)
  }, [focus])

  useEffect(() => {
    verifyRequest.current += 1
    setRestore(null)
    setDeleting(null)
    setVerifying(null)
    setVerifyResult(null)
  }, [connection, engine, database])

  /* 库清单回来后，之前记住的库可能已经被删；只保留仍在清单里的选择。 */
  useEffect(() => {
    if (!database || !databases.length) return
    if (!databases.includes(database)) setDatabase('')
  }, [database, databases])

  async function refresh() {
    await queryClient.invalidateQueries({
      queryKey: ['db', 'backups', connection, engine, database],
      refetchType: 'all',
    })
  }

  async function runRestore(row: DbBackup) {
    if (!database || restore?.phase) return
    /*
     * clean 的真实语义（crates/playbook/playbooks/db_restore.yaml）：只对备份归档里
     * 已有的对象做 DROP/CREATE，不会清空目标库，也不会删除备份之外的表。
     * 本页恢复固定 clean:false；MySQL 剧本不支持 clean，恢复前不会先删除已有对象。
     */
    const confirmed = await confirm({
      tone: 'danger',
      title: '恢复 ' + database + ' ← ' + row.file,
      body:
        '只替换备份归档里已有的对象，不会清空备份之外的表。' +
        (engine === 'mysql'
          ? 'MySQL 不支持 clean：恢复前不会先删除已有对象。'
          : 'PostgreSQL 的 clean 只对归档内对象做 DROP/CREATE；本页恢复默认不启用 clean。') +
        '中途失败不会自动还原。需要保留当前数据的话，先回数据库分段做一次备份。',
      confirmLabel: '恢复',
    })
    if (!confirmed) return
    setRestore({ file: row.file, phase: 'dry', error: null })
    try {
      /* 大库恢复同样可能跑很久（剧本 timeout_secs: 3600）；不设客户端上限，
       * 否则前端先 abort、后端继续跑，用户看到假失败。 */
      const outcome = await runs.dryThenRun(
        'db_restore',
        { engine, connection, database, dump_file: row.file, clean: false },
        {
          onStage: (stage) => setRestore((current) => (current ? { ...current, phase: stage } : current)),
          timeoutMs: 0,
        },
      )
      if (!outcome.ok) {
        const prefix = outcome.stage === 'dry' ? '预演没有通过，未改动系统。' : '恢复失败。'
        setRestore({ file: row.file, phase: null, error: prefix + failureText(outcome.run) })
        onReport(outcome.run)
        return
      }
      toast.success('已从 ' + row.file + ' 恢复 ' + database)
      setRestore(null)
      await refresh()
    } catch (error) {
      setRestore({ file: row.file, phase: null, error: errorText(error) })
    }
  }

  async function removeBackup(row: DbBackup) {
    if (deleting || !database) return
    const file = row.file
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除备份 ' + file,
      body: '只删除这个备份文件；数据库本身与现有数据不受影响。',
      confirmLabel: '删除备份',
      requireText: file,
    })
    if (!confirmed) return
    setDeleting(file)
    try {
      await deleteDbBackup(api, connection, engine, database, file)
      toast.success('备份 ' + file + ' 已删除')
      if (highlight === file) setHighlight(null)
      await refresh()
    } catch (error) {
      toast.error('删除备份失败：' + errorText(error))
    } finally {
      setDeleting(null)
    }
  }

  async function verifyBackup(row: DbBackup) {
    /* 只读校验：不连接数据库、不恢复、不删除文件。 */
    if (!database || restore?.phase || deleting || verifying) return
    const file = row.file
    const request = ++verifyRequest.current
    setVerifying(file)
    setVerifyResult(null)
    try {
      const result = await verifyDbBackup(api, connection, engine, database, file)
      if (request !== verifyRequest.current) return
      setVerifyResult({
        file,
        ok: result?.ok === true,
        note: typeof result?.note === 'string' ? result.note : '',
      })
    } catch (error) {
      if (request !== verifyRequest.current) return
      setVerifyResult({ file, ok: false, note: errorText(error) })
    } finally {
      if (request === verifyRequest.current) setVerifying(null)
    }
  }

  const columns: Array<DataColumn<DbBackup>> = [
    {
      key: 'file',
      title: '文件',
      mono: true,
      truncate: 'mid',
      render: (row) => {
        const result = verifyResult && verifyResult.file === row.file ? verifyResult : null
        return (
          <span className="flex items-center gap-2">
            <span className="min-w-0 truncate">{row.file}</span>
            {highlight === row.file ? <Badge variant="ok">刚导出</Badge> : null}
            {result ? (
              <Badge
                variant={result.ok ? 'ok' : 'danger'}
                className="shrink-0"
                title={verifyTitle(result)}
              >
                {result.ok ? '已校验' : '校验失败'}
              </Badge>
            ) : null}
          </span>
        )
      },
      titleValue: (row) => row.file,
    },
    { key: 'size', title: '大小', num: true, render: (row) => formatBytes(row.bytes) },
    { key: 'time', title: '时间', render: (row) => backupTimeText(row.created_at) },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[136px]',
      render: (row) => (
        <span className="flex flex-wrap items-center gap-1">
          <Button
            type="button"
            size="icon-xs"
            variant="outline"
            className="shrink-0"
            aria-label={'校验 ' + row.file}
            aria-busy={verifying === row.file || undefined}
            title="校验备份完整性（只读）"
            disabled={Boolean(restore?.phase) || Boolean(deleting) || verifying != null}
            onClick={() => void verifyBackup(row)}
          >
            {verifying === row.file ? (
              <Loader2Icon className="animate-spin" />
            ) : (
              <ShieldCheckIcon />
            )}
          </Button>
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={Boolean(restore?.phase) || Boolean(deleting) || verifying != null}
            onClick={() => void runRestore(row)}
          >
            {restore?.file === row.file && restore.phase
              ? restore.phase === 'dry'
                ? '预演中…'
                : '恢复中…'
              : '恢复'}
          </Button>
          <Button
            type="button"
            size="xs"
            variant="destructive"
            disabled={Boolean(restore?.phase) || Boolean(deleting) || verifying != null}
            onClick={() => void removeBackup(row)}
          >
            {deleting === row.file ? '删除中…' : '删除'}
          </Button>
        </span>
      ),
    },
  ]

  const restoring = restore?.phase != null

  return (
    <section className="flex flex-col gap-3" aria-label="备份">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <label className="flex flex-col gap-1 text-sm text-ink-3">
          数据库
          <NativeSelect
            aria-label="备份数据库"
            className="w-full max-[959px]:h-10 min-w-[12rem]"
            value={database}
            onChange={(event) => {
              setDatabase(event.target.value)
              setHighlight(null)
            }}
          >
            <option value="">选择数据库</option>
            {databases.map((name) => (
              <option key={name} value={name}>{name}</option>
            ))}
          </NativeSelect>
        </label>
        <Button
          size="sm"
          variant="outline"
          disabled={!database || query.isFetching}
          onClick={() => void query.refetch()}
        >
          <RefreshCwIcon data-icon="inline-start" />
          {query.isFetching ? '刷新中…' : '刷新'}
        </Button>
      </div>

      <p className="text-xs text-ink-3">
        {engine === 'mysql'
          ? 'MySQL .sql 备份仅校验非空，不连接数据库。'
          : 'PostgreSQL .dump 用 pg_restore --list 只读校验归档结构，不连接数据库。'}
      </p>

      {databasesQuery.isError && !databasesQuery.data ? (
        <Alert variant="warning">
          <AlertTitle>读取库清单失败</AlertTitle>
          <AlertDescription>{errorText(databasesQuery.error)}</AlertDescription>
        </Alert>
      ) : null}

      {restore?.error ? (
        <Alert variant="destructive">
          <AlertTitle>恢复失败</AlertTitle>
          <AlertDescription>{restore.error}</AlertDescription>
        </Alert>
      ) : null}

      {verifyResult && !verifyResult.ok ? (
        <Alert variant="destructive">
          <AlertTitle>备份校验未通过</AlertTitle>
          <AlertDescription>
            <span className="mono break-all">{verifyResult.file}</span>
            <span className="mt-1 block">{verifyResult.note || '归档不可读。'}</span>
          </AlertDescription>
        </Alert>
      ) : null}

      {!database ? (
        <EmptyState
          icon={RefreshCwIcon}
          title="先选一个数据库"
          body="备份清单按库名过滤；库清单来自当前连接，不在 URL 里猜。"
        />
      ) : query.isPending && !query.data ? (
        <Skeleton className="h-40 w-full" />
      ) : query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>读取备份失败</AlertTitle>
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

      {database && query.data ? (
        items.length ? (
          <DataTable
            columns={columns}
            rows={items}
            rowKey={(row) => row.file}
            minWidth={680}
            rowClassName={(row) => (highlight === row.file ? 'bg-muted/60' : undefined)}
            refreshing={restoring}
            empty="还没有备份"
          />
        ) : (
          <EmptyState
            icon={RefreshCwIcon}
            title="还没有备份"
            body={'数据库 ' + database + ' 在面板的备份目录里还没有文件。'}
            action={<Button variant="outline" onClick={onGoBackup}>去数据库分段备份</Button>}
          />
        )
      ) : null}

      {confirmDialog}
    </section>
  )
}