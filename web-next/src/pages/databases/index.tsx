/* 数据库页 v4：引擎标签 + 统一来源选择器 + 数据库 / 用户 / 备份 / 诊断 / 应用绑定。
 *
 * 地址即状态：/databases?connection=local|<id>&engine=postgres&tab=databases。
 * 缺省 local + databases；非法 tab 回退数据库分段；切换来源/页签用 replace。
 *
 * 选择器数据来自 `GET /api/db/sources`（ADR-041）：本机、Docker 应用、远程连接
 * 分组展示。地址落回 `connection=<connection_id>&engine=`。Docker 的 stopped/missing 只如实显示状态与提示，
 * 不伪造 running；Docker 应用实例链接只跳转 Docker 页的「应用」页签。
 */

import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router'
import { DatabaseIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { EmptyState } from '@/components/empty-state'
import { RunReportDialog } from '@/components/run-report-dialog'
import { errorText } from '@/components/resource-view'
import type { RunRecord } from '@/lib/runs'
import {
  DB_ENGINE_TABS,
  DB_TABS,
  SOURCE_ORIGIN_LABELS,
  SOURCE_ORIGIN_ORDER,
  choiceForEngine,
  dbPageQuery,
  engineLabel,
  engineTabLabel,
  isSupportedEngineTab,
  normalizeDbTab,
  normalizeConnectionParam,
  resolveSelection,
  selectionKey,
  sourceDisplay,
  sourceForSelection,
  sourceIdForSelection,
  sourceStatusLabel,
  sourceStatusTone,
  sourceChoices,
  useDbSources,
  type DbEngine,
  type DbEngineTab,
  type DbSelection,
  type DbSourceOrigin,
  type DbSourceStatus,
  type DbTab,
} from '@/lib/db'
import { ConnectionsDialog } from './connections'
import { DatabasesSection } from './databases'
import { DiagnosticsSection } from './diagnostics'
import { UsersSection } from './users'
import { BackupsSection } from './backups'
import { BindingsSection } from './bindings'

interface BackupFocus {
  database: string
  file: string
}

const STATUS_DOT: Record<ReturnType<typeof sourceStatusTone>, string> = {
  ok: 'bg-ok',
  off: 'bg-ink-3',
  warn: 'bg-warn',
  danger: 'bg-danger',
}

function SourceStatus({ status }: { status: DbSourceStatus }) {
  const tone = sourceStatusTone(status)
  return (
    <span className="inline-flex items-center gap-1.5 whitespace-nowrap">
      <span className={'inline-block size-2 rounded-full ' + STATUS_DOT[tone]} aria-hidden="true" />
      <span>{sourceStatusLabel(status)}</span>
    </span>
  )
}

function originBadgeVariant(origin: DbSourceOrigin): 'neutral' | 'outline' {
  return origin === 'local' ? 'neutral' : 'outline'
}

/** 该引擎既没有可用本机实例也没有 Docker/远程来源时的宝塔式提示条。
 * PostgreSQL 可去 Docker 页的「应用」页签安装 Docker 应用；MySQL 在内置 catalog
 * 里没有 Docker 应用，只能添加远程连接（或在本机单独安装服务），不新增安装接口。 */
function EngineMissing({
  engine,
  onAddRemote,
}: {
  engine: DbEngine
  onAddRemote: () => void
}) {
  const label = engineTabLabel(engine)
  const instance = engine === 'postgres' ? 'PostgreSQL' : 'MySQL/MariaDB'
  const hasDockerApp = engine === 'postgres'
  return (
    <EmptyState
      icon={DatabaseIcon}
      title={'当前未安装 ' + label + ' 环境或远程数据库'}
      body={
        '本机没有检测到运行中的 ' + instance + '，也没有可用的 Docker/远程 ' + label + ' 来源。'
        + '只装了客户端或服务没启动都不会出现在这里。'
        + (hasDockerApp
          ? '可以安装 PostgreSQL Docker 应用，或添加一个已有的远程数据库连接。'
          : '内置 Docker 应用目录没有 MySQL；请添加一个已有的远程数据库连接，或在本机单独安装 MySQL/MariaDB。')
      }
      action={
        <div className="flex flex-wrap justify-center gap-2">
          <Button size="sm" onClick={onAddRemote}>
            添加远程数据库
          </Button>
          {hasDockerApp ? (
            <Button size="sm" variant="outline" asChild>
              <Link to="/containers?tab=apps">安装 PostgreSQL（Docker 应用）</Link>
            </Button>
          ) : null}
        </div>
      }
    />
  )
}

export function DatabasesPage() {
  const [searchParams, setSearchParams] = useSearchParams()
  const sourcesQuery = useDbSources()

  const [connectionsOpen, setConnectionsOpen] = useState(false)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)
  const [focus, setFocus] = useState<BackupFocus | null>(null)
  /* 用户点了「暂无该引擎来源」的标签：记住标签，而不是把地址写成不存在的连接。
   * 选择来源或该引擎有货时清空。 */
  const [engineTab, setEngineTab] = useState<DbEngineTab | null>(null)

  const rawTab = searchParams.get('tab')
  const tab = normalizeDbTab(rawTab)
  const requestedConnection = normalizeConnectionParam(searchParams.get('connection'))
  const requestedEngine = searchParams.get('engine')

  const sources =
    sourcesQuery.data && Array.isArray(sourcesQuery.data.items) ? sourcesQuery.data.items : []
  const choices = sourceChoices(sources)
  const { selection, fellBack } = resolveSelection(choices, requestedConnection, requestedEngine)

  const loading = sourcesQuery.isPending && !sourcesQuery.data
  const loadError = !choices.length && !loading && Boolean(sourcesQuery.error)

  const activeEngine: DbEngineTab = engineTab ?? selection?.engine ?? 'mysql'
  const activeSupported = isSupportedEngineTab(activeEngine)
  /* 只有地址里的选择与当前标签是同一引擎时才渲染分段；否则显示该引擎的提示条。 */
  const activeSelection: DbSelection | null =
    activeSupported && selection && selection.engine === activeEngine ? selection : null
  const activeChoices = activeSupported
    ? choices.filter((choice) => choice.engine === activeEngine)
    : []
  const selectedSource = activeSelection
    ? sourceForSelection(choices, activeSelection)
    : null
  const selectedDisplay = sourceDisplay(selectedSource ? selectedSource.source : null)
  const activeSourceId = sourceIdForSelection(activeSelection, selectedSource)
  const sourceGroupsView = SOURCE_ORIGIN_ORDER.map((origin) => ({
    origin,
    label: SOURCE_ORIGIN_LABELS[origin],
    items: activeChoices.filter((choice) => choice.origin === origin),
  })).filter((group) => group.items.length > 0)

  useEffect(() => {
    queueMicrotask(() => {
      document.title = '数据库 · ZaoBot'
    })
  }, [])

  /*
   * 修正地址：非法 tab、找不到的连接 id、local 引擎不存在时，都用 replace
   * 换成真实可用的值，避免刷新后停在一个死链上。只在确有差异时写地址。
   */
  useEffect(() => {
    if (!selection) return
    const current = searchParams.toString()
    const next = new URLSearchParams(
      dbPageQuery(selection, tab, {
        keepConnection:
          fellBack || searchParams.has('connection') || requestedEngine != null,
      }),
    ).toString()
    const tabBad = rawTab != null && normalizeDbTab(rawTab) !== rawTab
    if ((fellBack || tabBad) && next !== current) {
      setSearchParams(new URLSearchParams(next), { replace: true })
    }
  }, [selection, tab, fellBack, rawTab, requestedEngine, searchParams, setSearchParams])

  function selectSource(key: string) {
    const choice = choices.find((item) => item.key === key)
    if (!choice) return
    const next: DbSelection = {
      connection: choice.connection,
      engine: choice.engine,
      label: choice.label,
      isLocal: choice.isLocal,
    }
    setEngineTab(null)
    setFocus(null)
    setSearchParams(new URLSearchParams(dbPageQuery(next, tab, { keepConnection: true })), {
      replace: true,
    })
  }

  /* 点引擎标签：有该引擎的来源就选中第一条（本机优先），没有就只切标签并给提示条。 */
  function selectEngineTab(value: string) {
    const id = value as DbEngineTab
    if (!isSupportedEngineTab(id)) {
      setEngineTab(id)
      return
    }
    const choice = choiceForEngine(choices, id)
    if (!choice) {
      setEngineTab(id)
      return
    }
    const next: DbSelection = {
      connection: choice.connection,
      engine: choice.engine,
      label: choice.label,
      isLocal: choice.isLocal,
    }
    setEngineTab(null)
    setFocus(null)
    setSearchParams(new URLSearchParams(dbPageQuery(next, tab)), { replace: true })
  }

  function changeTab(next: DbTab) {
    if (next === tab) return
    setSearchParams(
      new URLSearchParams(
        dbPageQuery(selection, next, {
          keepConnection: searchParams.has('connection') || requestedEngine != null,
        }),
      ),
      { replace: true },
    )
  }

  function backedUp(info: BackupFocus) {
    setFocus(info)
    changeTab('backups')
  }

  const selectorValue = selectionKey(selection)
  const sourceHints =
    sourcesQuery.data && Array.isArray(sourcesQuery.data.hints)
      ? sourcesQuery.data.hints.filter((hint) => Boolean(hint && hint.trim()))
      : []
  const dockerDegraded =
    selectedSource &&
    selectedSource.origin === 'docker' &&
    selectedSource.status !== 'running'

  return (
    <div className="flex flex-col gap-4">
      <header className="min-w-0">
        <h1 className="flex items-center gap-2">
          <DatabaseIcon className="size-5 text-ink-3" aria-hidden="true" />
          数据库
        </h1>
        <p className="mt-1 max-w-[75ch] text-sm text-ink-3">
          按引擎管理数据库、用户、备份与运行诊断。建库/建用户/授权/导入导出都走内置剧本，没有任意 SQL 入口；
          口令只在执行时使用，不会回显。来源统一列在本机、Docker 应用与远程连接三组下，
          应用绑定只记录元数据，不改宿主数据库对象。
        </p>
      </header>

      <Tabs value={activeEngine} onValueChange={selectEngineTab}>
        <TabsList
          aria-label="数据库引擎"
          className="w-fit max-w-full justify-start overflow-x-auto [scrollbar-width:none] max-[959px]:h-[40px] max-[959px]:min-h-[40px] max-[959px]:p-0"
        >
          {DB_ENGINE_TABS.map((item) => (
            <TabsTrigger
              key={item.id}
              value={item.id}
              className="shrink-0 whitespace-nowrap max-[959px]:h-[40px]"
            >
              {item.label}
            </TabsTrigger>
          ))}
        </TabsList>
      </Tabs>

      {loading ? (
        <Skeleton className="h-56 w-full" />
      ) : loadError ? (
        <Alert variant="destructive">
          <AlertTitle>读取数据库来源失败</AlertTitle>
          <AlertDescription>{errorText(sourcesQuery.error)}</AlertDescription>
          <div className="mt-2 flex flex-wrap gap-2">
            <Button size="sm" variant="outline" onClick={() => void sourcesQuery.refetch()}>
              重试
            </Button>
            <Button size="sm" variant="outline" onClick={() => setConnectionsOpen(true)}>
              管理连接…
            </Button>
          </div>
        </Alert>
      ) : !activeSupported ? (
        <EmptyState
          icon={DatabaseIcon}
          title={'当前版本暂不支持 ' + engineTabLabel(activeEngine) + ' 引擎管理'}
          body="数据库管理目前只覆盖 MySQL（含 MariaDB）与 PgSQL。这里不调用未接入的后端接口，也不会伪造连接、库表或操作。"
        />
      ) : !activeSelection ? (
        <EngineMissing engine={activeEngine} onAddRemote={() => setConnectionsOpen(true)} />
      ) : (
        <>
          <div className="flex min-w-0 flex-col gap-2">
            <div className="flex min-w-0 flex-wrap items-center gap-2">
              <label className="flex min-w-0 max-w-full flex-wrap items-center gap-2 text-sm text-ink-3">
                来源
                <NativeSelect
                  aria-label="数据库连接"
                  className="w-full max-[959px]:h-10 min-w-[10rem] max-w-full"
                  value={selectorValue}
                  onChange={(event) => selectSource(event.target.value)}
                >
                  {sourceGroupsView.map((group) => (
                    <optgroup key={group.origin} label={group.label}>
                      {group.items.map((choice) => (
                        <option key={choice.key} value={choice.key}>
                          {choice.label}
                        </option>
                      ))}
                    </optgroup>
                  ))}
                </NativeSelect>
              </label>
              {selectedSource && selectedDisplay ? (
                <span className="flex min-w-0 max-w-full flex-wrap items-center gap-2 text-xs text-ink-3">
                  <Badge variant={originBadgeVariant(selectedSource.origin)}>
                    {SOURCE_ORIGIN_LABELS[selectedSource.origin]}
                  </Badge>
                  <SourceStatus status={selectedSource.status} />
                  <span className="mono max-w-full truncate" title={selectedDisplay.address}>
                    {selectedDisplay.address}
                  </span>
                  {selectedSource.origin === 'docker' ? (
                    <Link className="underline" to="/containers?tab=apps">
                      Docker 应用 {selectedSource.instance || selectedSource.connection}
                    </Link>
                  ) : null}
                </span>
              ) : null}
            </div>
            <span className="text-xs text-ink-3">
              当前引擎：{engineTabLabel(activeEngine)}；切换来源后地址栏会记住 connection/engine 选择。
            </span>
          </div>

          {dockerDegraded ? (
            <Alert variant="warning">
              <AlertTitle>
                Docker 应用「{selectedSource.instance || selectedSource.connection}」当前
                {sourceStatusLabel(selectedSource.status)}
              </AlertTitle>
              <AlertDescription>
                {selectedSource.status === 'missing'
                  ? '应用实例登记已不存在，连接可能已经不可用；请到 Docker 应用页确认后清理，或先解除相关应用绑定。'
                  : selectedSource.status === 'stopped'
                    ? '容器没有运行，数据库操作会失败；请先到 Docker 应用页启动实例。这里不会把状态伪装成运行中。'
                    : '应用实例状态未知，数据库操作可能失败；请到 Docker 应用页确认实例状态。这里不会把状态伪装成运行中。'}
                <Link to="/containers?tab=apps" className="ml-1 underline">
                  打开 Docker 应用
                </Link>
              </AlertDescription>
            </Alert>
          ) : null}

          {sourceHints.length ? (
            <Alert variant="warning">
              <AlertTitle>来源提示</AlertTitle>
              <AlertDescription>
                <ul className="list-disc pl-4">
                  {sourceHints.map((hint) => (
                    <li key={hint}>{hint}</li>
                  ))}
                </ul>
              </AlertDescription>
            </Alert>
          ) : null}

          <Tabs value={tab} onValueChange={(value) => changeTab(normalizeDbTab(value))}>
            <TabsList
              aria-label="数据库分段"
              className="w-fit max-w-full justify-start overflow-x-auto [scrollbar-width:none] max-[959px]:h-[40px] max-[959px]:min-h-[40px] max-[959px]:p-0"
            >
              {DB_TABS.map((item) => (
                <TabsTrigger
                  key={item.id}
                  value={item.id}
                  className="shrink-0 whitespace-nowrap max-[959px]:h-[40px]"
                >
                  {item.label}
                </TabsTrigger>
              ))}
            </TabsList>
          </Tabs>

          {tab === 'databases' ? (
            <DatabasesSection
              key={activeSelection.connection + '|' + activeSelection.engine}
              connection={activeSelection.connection}
              engine={activeSelection.engine}
              origin={selectedSource?.origin || (activeSelection.isLocal ? 'local' : 'remote')}
              location={
                activeSelection.isLocal
                  ? engineLabel(activeSelection.engine)
                  : (selectedSource?.source.name || activeSelection.label) +
                    '（' + engineLabel(activeSelection.engine) + '）'
              }
              onReport={setRunReport}
              onBackedUp={backedUp}
              onOpenConnections={() => setConnectionsOpen(true)}
              onOpenUsers={() => changeTab('users')}
              onOpenBackups={() => changeTab('backups')}
              onOpenBindings={() => changeTab('bindings')}
            />
          ) : tab === 'users' ? (
            <UsersSection
              key={activeSelection.connection + '|' + activeSelection.engine}
              connection={activeSelection.connection}
              engine={activeSelection.engine}
              onReport={setRunReport}
              onOpenBindings={() => changeTab('bindings')}
            />
          ) : tab === 'backups' ? (
            <BackupsSection
              key={activeSelection.connection + '|' + activeSelection.engine}
              connection={activeSelection.connection}
              engine={activeSelection.engine}
              focus={focus}
              onReport={setRunReport}
              onGoBackup={() => changeTab('databases')}
            />
          ) : tab === 'bindings' ? (
            <BindingsSection
              key={(activeSourceId || activeSelection.connection) + '|' + activeSelection.engine}
              sourceId={activeSourceId}
              source={selectedSource ? selectedSource.source : null}
              connection={activeSelection.connection}
              engine={activeSelection.engine}
              origin={selectedSource?.origin || (activeSelection.isLocal ? 'local' : 'remote')}
            />
          ) : (
            <DiagnosticsSection
              key={activeSelection.connection + '|' + activeSelection.engine}
              connection={activeSelection.connection}
              engine={activeSelection.engine}
              onOpenConnections={() => setConnectionsOpen(true)}
            />
          )}
        </>
      )}

      <ConnectionsDialog
        open={connectionsOpen}
        onOpenChange={setConnectionsOpen}
        onChanged={() => {
          void sourcesQuery.refetch()
        }}
      />
      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
    </div>
  )
}
