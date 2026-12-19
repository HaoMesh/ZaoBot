/* 数据库诊断分段（F-17）：只读运行态与会话快照。
 *
 * 两个接口都是只读：
 *   GET /api/db/{connection}/diagnostics → 版本 / 运行时长 / 连接 / 缓存 / 慢查询…
 *   GET /api/db/{connection}/processes?limit= → 会话快照（≤200 条）
 *
 * 没有任意 SQL、没有 kill、没有改配置；进程 query 由后端截断到 2000 字符，
 * 表格里再省略显示，完整值放 title。空值显示「—」，不伪造 0。
 * 诊断与进程接口在服务端「长」组，客户端不设 30 秒上限（timeoutMs: 0）。 */

import { ActivityIcon, RefreshCwIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { errorText } from '@/components/resource-view'
import {
  DB_PROCESS_LIMIT,
  dbCountText,
  dbDurationText,
  dbProcessStateText,
  dbQpsText,
  dbQueryPreview,
  dbRatioText,
  useDbDiagnostics,
  useDbProcesses,
  type DbEngine,
  type DbProcess,
} from '@/lib/db'

export interface DiagnosticsSectionProps {
  connection: string
  engine: DbEngine
  onOpenConnections: () => void
}

function Stat({
  label,
  value,
  hint,
  title,
}: {
  label: string
  value: string
  hint?: string
  title?: string
}) {
  return (
    <div className="min-w-0 rounded-lg border border-border bg-card p-3">
      <div className="text-xs text-ink-3">{label}</div>
      <div className="num mt-1 truncate text-lg font-medium" title={title ?? value}>
        {value}
      </div>
      {hint ? <div className="mt-0.5 truncate text-xs text-ink-3">{hint}</div> : null}
    </div>
  )
}

export function DiagnosticsSection({ connection, engine, onOpenConnections }: DiagnosticsSectionProps) {
  const diagnostics = useDbDiagnostics(connection, engine)
  const processes = useDbProcesses(connection, engine, DB_PROCESS_LIMIT)
  const d = diagnostics.data ?? null
  const items = processes.data && Array.isArray(processes.data.items) ? processes.data.items : []
  const busy = diagnostics.isFetching || processes.isFetching

  async function refresh() {
    await Promise.all([diagnostics.refetch(), processes.refetch()])
  }

  const mysql = engine === 'mysql'
  const activityLabel = mysql ? '活跃线程' : '活跃会话'
  const failureLabel = mysql ? '慢查询' : '死锁'
  const transactionLabel = mysql ? 'QPS' : '提交 / 回滚'
  const transactionValue = mysql
    ? dbQpsText(d?.qps)
    : dbCountText(d?.commits) + ' / ' + dbCountText(d?.rollbacks)
  const transactionHint = mysql
    ? 'Questions ' + dbCountText(d?.counters?.questions)
    : '事务提交 / 回滚'
  const cacheHint = mysql
    ? '逻辑读 ' +
      dbCountText(d?.counters?.buffer_pool_read_requests) +
      ' / 磁盘读 ' +
      dbCountText(d?.counters?.buffer_pool_reads)
    : '块命中 ' + dbCountText(d?.counters?.blks_hit) + ' / 磁盘读 ' + dbCountText(d?.counters?.blks_read)

  const columns: Array<DataColumn<DbProcess>> = [
    {
      key: 'id',
      title: 'Id',
      mono: true,
      truncate: 'short',
      render: (row) => row.id,
      titleValue: (row) => row.id,
    },
    {
      key: 'user',
      title: '用户',
      truncate: 'short',
      render: (row) => row.user || '—',
      titleValue: (row) => row.user,
    },
    {
      key: 'host',
      title: '来源',
      mono: true,
      truncate: 'short',
      render: (row) => row.host || '—',
      titleValue: (row) => row.host || undefined,
    },
    {
      key: 'database',
      title: '数据库',
      truncate: 'short',
      render: (row) => row.database || '—',
      titleValue: (row) => row.database || undefined,
    },
    {
      key: 'state',
      title: '状态',
      truncate: 'short',
      render: (row) => dbProcessStateText(row),
      titleValue: (row) => dbProcessStateText(row),
    },
    {
      key: 'time',
      title: '持续(秒)',
      num: true,
      render: (row) => dbCountText(row.time_secs),
      titleValue: (row) => dbCountText(row.time_secs),
    },
    {
      key: 'query',
      title: '查询',
      mono: true,
      flex: 50,
      truncate: 'long',
      render: (row) => dbQueryPreview(row.query),
      titleValue: (row) => (row.query == null ? undefined : String(row.query)),
    },
  ]

  return (
    <section className="flex min-w-0 flex-col gap-3" aria-label="数据库诊断">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <p className="max-w-[75ch] text-sm text-ink-3">
          运行态与进程都是只读快照：没有任意 SQL、没有终止进程。查询内容由服务端截断到 2000 字符，
          表格里再省略显示，悬停可看完整内容。空值显示「—」，不伪造 0。
        </p>
        <Button size="sm" variant="outline" disabled={busy} onClick={() => void refresh()}>
          <RefreshCwIcon data-icon="inline-start" />
          {busy ? '刷新中…' : '刷新'}
        </Button>
      </div>

      {diagnostics.isPending && !diagnostics.data ? (
        <Skeleton className="h-40 w-full" />
      ) : (
        <>
          {diagnostics.isError && !diagnostics.data ? (
            <Alert variant="destructive">
              <AlertTitle>读取数据库诊断失败</AlertTitle>
              <AlertDescription>{errorText(diagnostics.error)}</AlertDescription>
              <div className="mt-2 flex flex-wrap gap-2">
                <Button size="sm" variant="outline" onClick={() => void diagnostics.refetch()}>
                  重试
                </Button>
                <Button size="sm" variant="outline" onClick={onOpenConnections}>
                  连接设置
                </Button>
              </div>
            </Alert>
          ) : diagnostics.isError && diagnostics.data ? (
            <Alert variant="warning">
              <AlertTitle>诊断刷新失败，显示的是上次的数据</AlertTitle>
              <AlertDescription>{errorText(diagnostics.error)}</AlertDescription>
            </Alert>
          ) : null}

          <div className="grid min-w-0 grid-cols-2 gap-2 min-[640px]:grid-cols-3 min-[1200px]:grid-cols-4">
            <Stat label="版本" value={d?.version || '—'} />
            <Stat label="运行时长" value={dbDurationText(d?.uptime_secs)} />
            <Stat
              label="连接 / 上限"
              value={dbCountText(d?.connections) + ' / ' + dbCountText(d?.max_connections)}
            />
            <Stat label={activityLabel} value={dbCountText(d?.active_sessions)} />
            <Stat label={transactionLabel} value={transactionValue} hint={transactionHint} />
            <Stat
              label={failureLabel}
              value={dbCountText(mysql ? d?.slow_queries : d?.deadlocks)}
            />
            <Stat
              label="缓存命中率"
              value={dbRatioText(d?.cache_hit_ratio)}
              hint={cacheHint}
            />
            <Stat label="引擎" value={mysql ? 'MySQL' : 'PostgreSQL'} />
          </div>
        </>
      )}

      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-sm font-medium">进程 / 会话</h2>
        <span className="text-xs text-ink-3">
          最多显示 {DB_PROCESS_LIMIT} 条；本次返回 {items.length} 条
        </span>
      </div>

      {processes.isError && !processes.data ? (
        <Alert variant="destructive">
          <AlertTitle>读取进程列表失败</AlertTitle>
          <AlertDescription>{errorText(processes.error)}</AlertDescription>
          <div className="mt-2 flex flex-wrap gap-2">
            <Button size="sm" variant="outline" onClick={() => void processes.refetch()}>
              重试
            </Button>
            <Button size="sm" variant="outline" onClick={onOpenConnections}>
              连接设置
            </Button>
          </div>
        </Alert>
      ) : processes.isError && processes.data ? (
        <Alert variant="warning">
          <AlertTitle>进程刷新失败，显示的是上次的数据</AlertTitle>
          <AlertDescription>{errorText(processes.error)}</AlertDescription>
        </Alert>
      ) : null}

      {processes.isPending && !processes.data ? (
        <Skeleton className="h-40 w-full" />
      ) : items.length === 0 ? (
        <EmptyState
          icon={ActivityIcon}
          title="没有可见的会话"
          body="当前连接没有活动会话，或权限不允许查看 pg_stat_activity / PROCESSLIST。"
        />
      ) : (
        <>
          <DataTable
            className="max-[959px]:hidden"
            columns={columns}
            rows={items}
            rowKey={(row) => row.id}
            minWidth={820}
            refreshing={processes.isFetching}
            empty="没有可见的会话"
          />
          <div className="hidden min-w-0 flex-col gap-2 max-[959px]:flex" aria-label="数据库进程">
            {items.map((row) => {
              const state = dbProcessStateText(row)
              return (
                <div
                  key={row.id}
                  className="flex min-w-0 flex-col gap-1.5 rounded-lg border border-border bg-card p-3"
                >
                  <div className="flex min-w-0 items-start justify-between gap-2">
                    <span className="mono min-w-0 truncate text-sm font-medium" title={row.id}>
                      #{row.id}
                    </span>
                    <span className="shrink-0 text-xs text-ink-3">
                      {dbCountText(row.time_secs)} 秒
                    </span>
                  </div>
                  <div className="flex min-w-0 flex-wrap gap-x-3 gap-y-0.5 text-xs text-ink-3">
                    <span className="truncate" title={row.user || undefined}>
                      用户 {row.user || '—'}
                    </span>
                    <span className="mono truncate" title={row.host || undefined}>
                      来源 {row.host || '—'}
                    </span>
                    <span className="truncate" title={row.database || undefined}>
                      库 {row.database || '—'}
                    </span>
                    <span className="truncate" title={state}>
                      {state}
                    </span>
                  </div>
                  <span
                    className="mono line-clamp-2 min-w-0 max-w-full text-xs break-all text-ink-2"
                    title={row.query == null ? undefined : String(row.query)}
                  >
                    {row.query ? dbQueryPreview(row.query) : '—'}
                  </span>
                </div>
              )
            })}
          </div>
        </>
      )}
    </section>
  )
}
