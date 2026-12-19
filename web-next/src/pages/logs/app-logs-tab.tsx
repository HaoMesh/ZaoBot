/* 应用日志页签（/logs?tab=app）：所有 systemd 服务 + Docker 容器的日志。
 *
 * 数据：
 *   - GET /api/logs/apps 列表；id（app-unit:xxx / app-docker:xxx）直接作为 tail source；
 *   - GET /api/logs/tail 沿用现有尾读；下载沿用 /api/logs/download；
 *   - POST /api/logs/clear：Docker 需容器名 + 当前密码，journal-all 只保留最近 7 天。
 *
 * 红线：
 *   - 日志行只经 React 文本节点进入 <pre>，不做 innerHTML；
 *   - systemd 单元不提供“按单元清空”，只显示 note 并引导到“清理系统日志”；
 *   - 取消确认或密码框时不发任何写请求；
 *   - Docker 未安装 / daemon 不可用 / 来源不可读时给如实提示，不显示伪造日志。 */

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { MouseEvent } from 'react'
import { DownloadIcon, RefreshCwIcon, Trash2Icon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { EmptyState } from '@/components/empty-state'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/lib/security'
import { toast } from '@/lib/toast'
import {
  APP_DOCKER_CLEAR_BODY,
  APP_UNIT_CLEAR_NOTE,
  JOURNAL_ALL_SOURCE,
  JOURNAL_CLEAR_BODY,
  JOURNAL_CLEAR_CONFIRM,
  JOURNAL_CLEAR_KEEP_DAYS,
  LOG_AUTO_REFRESH_MS,
  LOG_DEFAULT_LINES,
  LOG_EMPTY_TEXT,
  LOG_FILTER_DEBOUNCE_MS,
  LOG_FILTER_MAX,
  LOG_LEVEL_HINT,
  LOG_LEVELS,
  LOG_LINE_OPTIONS,
  LOG_UNAVAILABLE_BODY,
  LOG_UNAVAILABLE_TITLE,
  appLogConfirmText,
  defaultAppLogId,
  filterAppLogs,
  groupAppLogs,
  logDownloadName,
  logDownloadUrl,
  logFilterValue,
  logSourceAvailable,
  logSourceLevelCapable,
  normalizeLogLevel,
  useAppLogs,
  useLogTail,
  type AppLogItem,
  type LogClearResult,
} from '@/lib/logs'
import { useServices } from '@/lib/services'
import { cn } from '@/lib/utils'

function AppSourceButton({
  item,
  active,
  onSelect,
}: {
  item: AppLogItem
  active: boolean
  onSelect: (id: string) => void
}) {
  const available = logSourceAvailable(item)
  const reason = available ? (item.note || item.description || undefined) : (item.note || '这个应用现在不可用')

  return (
    <li>
      <button
        type="button"
        data-app-id={item.id}
        aria-pressed={active}
        aria-disabled={available ? undefined : true}
        title={reason}
        className={cn(
          'flex w-full min-w-0 flex-col gap-0.5 rounded-md px-2 py-1.5 text-left text-sm transition-colors',
          active ? 'bg-muted font-medium text-ink' : 'text-ink-2 hover:bg-muted/60',
          !available && 'cursor-not-allowed opacity-55 hover:bg-transparent',
        )}
        onClick={() => {
          if (available) onSelect(item.id)
        }}
      >
        <span className="flex min-w-0 items-center gap-2">
          <span className="truncate">{item.name || item.id}</span>
          {item.state ? (
            <span className="ml-auto shrink-0 text-[11px] font-normal text-ink-3">{item.state}</span>
          ) : null}
        </span>
        {item.description ? (
          <span className="line-clamp-2 w-full break-words text-[11px] font-normal text-ink-3">
            {item.description}
          </span>
        ) : null}
      </button>
    </li>
  )
}

function AppSourceList({
  groups,
  selected,
  onSelect,
}: {
  groups: ReturnType<typeof groupAppLogs>
  selected: string
  onSelect: (id: string) => void
}) {
  return (
    <aside aria-label="应用列表" className="hidden min-[960px]:block">
      <div className="flex max-h-[560px] flex-col gap-4 overflow-y-auto rounded-xl border border-border bg-card p-3">
        {groups.map((group) => (
          <div key={group.id} className="flex flex-col gap-1">
            <h2 className="px-2 text-xs font-medium text-ink-3">{group.label}</h2>
            {group.items.length ? (
              <ul className="flex flex-col gap-0.5">
                {group.items.map((item) => (
                  <AppSourceButton
                    key={item.id}
                    item={item}
                    active={item.id === selected}
                    onSelect={onSelect}
                  />
                ))}
              </ul>
            ) : (
              <p className="px-2 text-xs text-ink-3">没有</p>
            )}
          </div>
        ))}
      </div>
    </aside>
  )
}

function AppSourcePicker({
  groups,
  selected,
  onSelect,
}: {
  groups: ReturnType<typeof groupAppLogs>
  selected: string
  onSelect: (id: string) => void
}) {
  return (
    <div className="min-[960px]:hidden">
      <Field>
        <FieldLabel htmlFor="app-logs-source-mobile">应用</FieldLabel>
        <NativeSelect
          id="app-logs-source-mobile"
          name="app-logs-source-mobile"
          className="w-full max-[959px]:h-10"
          value={selected}
          onChange={(event) => onSelect(event.target.value)}
        >
          {groups.map((group) =>
            group.items.length ? (
              <optgroup key={group.id} label={group.label}>
                {group.items.map((item) => (
                  <option key={item.id} value={item.id} disabled={!logSourceAvailable(item)}>
                    {(item.name || item.id) + (logSourceAvailable(item) ? '' : '（不可用）')}
                  </option>
                ))}
              </optgroup>
            ) : null,
          )}
        </NativeSelect>
      </Field>
    </div>
  )
}

function LoadingCard({ text }: { text: string }) {
  return (
    <Card className="gap-0 py-0">
      <div className="flex flex-col gap-2 p-4" role="status">
        <span className="text-sm text-ink-3">{text}</span>
        <Skeleton className="h-5 w-48" />
        <Skeleton className="h-36 w-full" />
      </div>
    </Card>
  )
}

export function AppLogsTab({ active = false }: { active?: boolean }) {
  const { api, reauth } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const appsQuery = useAppLogs(active)

  const docker = appsQuery.data?.docker
  const dockerInstalled = !docker || docker.installed !== false
  /* installed=true 但 daemon/list 失败时后端也给 reason；有原因就展示，不静默。 */
  const rawDockerReason = docker && typeof docker.reason === 'string' && docker.reason.trim()
    ? docker.reason
    : null
  const dockerReason = rawDockerReason
    || (docker && docker.installed === false ? '这台机器没有安装 Docker。' : null)
  const dockerAlertTitle = docker && docker.installed === false ? 'Docker 未安装' : 'Docker 不可用'

  const items = useMemo(() => {
    const list = appsQuery.data && Array.isArray(appsQuery.data.items)
      ? appsQuery.data.items
      : []
    return list
      .filter((item) => item && item.id)
      /* Docker 未安装时后端仍可能返回缓存项；不把不存在的容器当成可读来源。 */
      .filter((item) => dockerInstalled || !String(item.id).startsWith('app-docker:'))
  }, [appsQuery.data, dockerInstalled])

  const [selected, setSelected] = useState('')
  const [lines, setLines] = useState(LOG_DEFAULT_LINES)
  const [filterInput, setFilterInput] = useState('')
  const [committedFilter, setCommittedFilter] = useState('')
  const [level, setLevel] = useState('all')
  const [auto, setAuto] = useState(false)
  const [search, setSearch] = useState('')
  const [downloading, setDownloading] = useState(false)
  const [clearing, setClearing] = useState(false)
  const [journalClearing, setJournalClearing] = useState(false)
  const filterTimer = useRef<number | null>(null)

  /** 列表刷新后：保留仍可用的当前应用，否则回分组顺序里的第一个可用项。 */
  useEffect(() => {
    if (!items.length) {
      if (selected) setSelected('')
      return
    }
    const keep = selected
      && items.some((item) => item.id === selected && logSourceAvailable(item))
    if (keep) return
    const next = defaultAppLogId(items)
    if (next && next !== selected) {
      setSelected(next)
      setCommittedFilter(filterInput)
    }
    // filterInput 只作为切换来源时的快照，不参与触发
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [items, selected])

  const clearFilterTimer = useCallback(() => {
    if (filterTimer.current != null) {
      window.clearTimeout(filterTimer.current)
      filterTimer.current = null
    }
  }, [])

  useEffect(() => clearFilterTimer, [clearFilterTimer])

  useEffect(() => {
    if (!active) clearFilterTimer()
  }, [active, clearFilterTimer])

  const visibleItems = useMemo(() => filterAppLogs(items, search), [items, search])
  const groups = useMemo(() => groupAppLogs(visibleItems), [visibleItems])

  const current = useMemo(
    () => items.find((item) => item.id === selected) || null,
    [items, selected],
  )
  const levelHint = level !== 'all' && Boolean(current) && !logSourceLevelCapable(current)

  const tail = useLogTail({
    source: selected,
    lines,
    filter: committedFilter,
    level,
    auto,
    active,
    enabled: Boolean(current) && logSourceAvailable(current),
  })
  const tailData = tail.data
  const tailLines = tailData && Array.isArray(tailData.lines) ? tailData.lines : []
  const meta = tailData
    ? tailLines.length + ' 行' + (tailData.truncated ? '（已截断）' : '')
    : ''

  function selectSource(id: string) {
    const item = items.find((entry) => entry.id === id)
    if (!item || !logSourceAvailable(item) || id === selected) return
    clearFilterTimer()
    setCommittedFilter(filterInput)
    setSelected(id)
  }

  function commitFilter() {
    clearFilterTimer()
    setCommittedFilter(filterInput)
  }

  function onFilterInput(value: string) {
    setFilterInput(logFilterValue(value))
    clearFilterTimer()
    filterTimer.current = window.setTimeout(() => {
      filterTimer.current = null
      setCommittedFilter(logFilterValue(value))
    }, LOG_FILTER_DEBOUNCE_MS)
  }

  async function download(event: MouseEvent<HTMLAnchorElement>) {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
    event.preventDefault()
    if (downloading || !current || !logSourceAvailable(current)) return

    setDownloading(true)
    try {
      const response = await api.raw('/logs/download', { query: { source: current.id } })
      const text = await response.text()
      const canBlob = typeof Blob === 'function' && typeof URL.createObjectURL === 'function'
      if (canBlob && document.body) {
        const url = URL.createObjectURL(new Blob([text], { type: 'text/plain;charset=utf-8' }))
        const link = document.createElement('a')
        link.href = url
        link.setAttribute('download', logDownloadName(current.id))
        document.body.appendChild(link)
        link.click()
        document.body.removeChild(link)
        URL.revokeObjectURL(url)
      }
    } catch (error) {
      toast.error('下载失败：' + errorText(error))
    } finally {
      setDownloading(false)
    }
  }

  /** Docker：确认容器名 → 当前密码 → POST /logs/clear。任一取消都不发请求。 */
  async function clearDocker() {
    if (clearing || !current || current.clearable !== true) return
    const name = appLogConfirmText(current)
    if (!name) return

    const approved = await confirm({
      tone: 'danger',
      title: '清空容器日志',
      body: (
        <span>
          将直接截断容器 <code className="mono break-all">{name}</code> 的日志文件。
          {APP_DOCKER_CLEAR_BODY}
        </span>
      ),
      requireText: name,
      confirmLabel: '继续',
    })
    if (!approved) return

    const password = await reauth.ask({
      title: '需要当前密码',
      description: APP_DOCKER_CLEAR_BODY,
    })
    if (password == null) return

    setClearing(true)
    try {
      const result = await api.post<LogClearResult>('/logs/clear', {
        source: current.id,
        confirm: name,
        password,
      })
      toast.success(
        result && typeof result.cleared_bytes === 'number' && result.cleared_bytes > 0
          ? `容器日志已清空（${result.cleared_bytes} 字节）`
          : '容器日志已清空',
      )
      await tail.refetch()
    } catch (error) {
      toast.error('清空日志失败：' + errorText(error))
    } finally {
      setClearing(false)
    }
  }

  /** 系统日志整体清理：确认文字 + 当前密码；只保留最近 7 天，影响所有单元。 */
  async function clearJournal() {
    if (journalClearing) return

    const approved = await confirm({
      tone: 'danger',
      title: JOURNAL_CLEAR_CONFIRM,
      body: JOURNAL_CLEAR_BODY,
      requireText: JOURNAL_CLEAR_CONFIRM,
      confirmLabel: '继续',
    })
    if (!approved) return

    const password = await reauth.ask({
      title: '需要当前密码',
      description: JOURNAL_CLEAR_BODY,
    })
    if (password == null) return

    setJournalClearing(true)
    try {
      await api.post<LogClearResult>('/logs/clear', {
        source: JOURNAL_ALL_SOURCE,
        confirm: JOURNAL_ALL_SOURCE,
        password,
        keep_days: JOURNAL_CLEAR_KEEP_DAYS,
      })
      toast.success(`系统日志已清理，只保留最近 ${JOURNAL_CLEAR_KEEP_DAYS} 天`)
      await appsQuery.refetch()
      void tail.refetch()
    } catch (error) {
      toast.error('清理系统日志失败：' + errorText(error))
    } finally {
      setJournalClearing(false)
    }
  }

  if (appsQuery.error && !appsQuery.data) {
    return (
      <Card className="gap-0 py-0">
        <div className="p-4">
          <Alert variant="destructive">
            <AlertTitle>读取应用日志来源失败</AlertTitle>
            <AlertDescription>{errorText(appsQuery.error)}</AlertDescription>
            <AlertAction>
              <Button size="sm" variant="outline" onClick={() => void appsQuery.refetch()}>
                重试
              </Button>
            </AlertAction>
          </Alert>
        </div>
      </Card>
    )
  }

  if (!appsQuery.data) return <LoadingCard text="正在读取应用日志来源…" />

  if (!current) {
    return (
      <Card className="gap-0 py-0">
        <div className="flex flex-col gap-3 p-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-sm font-medium">应用日志</p>
            <Button
              size="sm"
              variant="outline"
              disabled={journalClearing}
              onClick={() => void clearJournal()}
            >
              <Trash2Icon data-icon="inline-start" />
              {journalClearing ? '清理中…' : '清理系统日志'}
            </Button>
          </div>
          {dockerReason ? (
            <Alert variant="warning">
              <AlertTitle>{dockerAlertTitle}</AlertTitle>
              <AlertDescription>{dockerReason}</AlertDescription>
            </Alert>
          ) : null}
          <EmptyState
            title="没有可读取的应用日志"
            body="面板没有返回任何可读的 systemd 服务或 Docker 容器。等应用开始写日志后再刷新。"
            action={
              <Button size="sm" variant="outline" onClick={() => void appsQuery.refetch()}>
                <RefreshCwIcon data-icon="inline-start" />
                刷新来源
              </Button>
            }
          />
        </div>
        {confirmDialog}
      </Card>
    )
  }

  const unavailable = !logSourceAvailable(current)
  const sourceName = current.name || current.id
  const showClear = current.clearable === true && !unavailable
  const note = current.note || (current.kind === 'systemd' || current.id.startsWith('app-unit:')
    ? APP_UNIT_CLEAR_NOTE
    : '')

  return (
    <div className="flex flex-col gap-4">
      <div className="flex min-w-0 flex-col gap-3 rounded-xl border border-border bg-card p-3 min-[720px]:flex-row min-[720px]:items-center min-[720px]:justify-between">
        <div className="min-w-0">
          <p className="text-sm font-medium">应用日志</p>
          <p className="text-xs text-ink-3">
            按应用尾读原始日志；systemd 单元不支持按单元删除，Docker 容器日志可单独清空。
          </p>
        </div>
        <Button
          size="sm"
          variant="outline"
          disabled={journalClearing}
          onClick={() => void clearJournal()}
        >
          <Trash2Icon data-icon="inline-start" />
          {journalClearing ? '清理中…' : '清理系统日志'}
        </Button>
      </div>

      {dockerReason ? (
        <Alert variant="warning">
          <AlertTitle>{dockerAlertTitle}</AlertTitle>
          <AlertDescription>{dockerReason}</AlertDescription>
        </Alert>
      ) : null}

      {appsQuery.data.note ? (
        <p className="break-words text-xs text-ink-3">{appsQuery.data.note}</p>
      ) : null}

      <Field className="max-w-md">
        <FieldLabel htmlFor="app-logs-search">搜索应用</FieldLabel>
        <Input
          id="app-logs-search"
          name="app-logs-search"
          placeholder="按名称或描述筛选"
          value={search}
          onChange={(event) => setSearch(event.target.value)}
        />
      </Field>

      <AppSourcePicker groups={groups} selected={selected} onSelect={selectSource} />

      <div className="grid grid-cols-1 items-start gap-4 min-[960px]:grid-cols-[240px_minmax(0,1fr)]">
        <AppSourceList groups={groups} selected={selected} onSelect={selectSource} />

        <Card className="min-w-0 gap-0 py-0" role="region" aria-label="应用日志视图">
          <CardHeader className="gap-3 border-b p-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <CardTitle className="flex min-w-0 flex-wrap items-baseline gap-2">
                <span className="mono truncate text-sm" data-source-id={current.id}>{sourceName}</span>
                {current.state ? <Badge variant="outline">{current.state}</Badge> : null}
                <span className="text-xs font-normal text-ink-3" role="status">
                  {tail.isFetching && tailData ? '刷新中…' : meta}
                </span>
              </CardTitle>
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  size="sm"
                  variant="outline"
                  disabled={unavailable}
                  title={unavailable ? '这个应用现在不可用' : undefined}
                  onClick={() => {
                    commitFilter()
                    void tail.refetch()
                  }}
                >
                  <RefreshCwIcon data-icon="inline-start" className={tail.isFetching ? 'animate-spin' : undefined} />
                  刷新
                </Button>
                <label className="flex items-center gap-2 text-xs text-ink-2">
                  <Switch
                    size="sm"
                    checked={auto}
                    disabled={unavailable}
                    onCheckedChange={(value) => setAuto(Boolean(value))}
                    aria-label={'自动刷新 ' + LOG_AUTO_REFRESH_MS / 1000 + ' 秒'}
                  />
                  自动刷新 {LOG_AUTO_REFRESH_MS / 1000}s
                </label>
                <Button size="sm" variant="outline" asChild disabled={unavailable || downloading}>
                  <a
                    href={logDownloadUrl(current.id)}
                    download={logDownloadName(current.id)}
                    aria-disabled={unavailable ? true : undefined}
                    onClick={(event) => void download(event)}
                  >
                    <DownloadIcon data-icon="inline-start" />
                    {downloading ? '下载中…' : '下载'}
                  </a>
                </Button>
                {showClear ? (
                  <Button
                    size="sm"
                    variant="outline"
                    className="text-destructive hover:text-destructive"
                    disabled={clearing}
                    onClick={() => void clearDocker()}
                  >
                    <Trash2Icon data-icon="inline-start" />
                    {clearing ? '清空中…' : '清空'}
                  </Button>
                ) : null}
              </div>
            </div>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-[120px_minmax(0,1fr)_120px]">
              <Field>
                <FieldLabel htmlFor="app-logs-lines">行数</FieldLabel>
                <NativeSelect
                  id="app-logs-lines"
                  name="app-logs-lines"
                  className="w-full max-[959px]:h-10"
                  value={lines}
                  onChange={(event) => setLines(event.target.value)}
                >
                  {LOG_LINE_OPTIONS.map((option) => (
                    <option key={option.value} value={option.value}>{option.label}</option>
                  ))}
                </NativeSelect>
              </Field>
              <Field>
                <FieldLabel htmlFor="app-logs-filter">过滤</FieldLabel>
                <Input
                  id="app-logs-filter"
                  name="app-logs-filter"
                  maxLength={LOG_FILTER_MAX}
                  placeholder="子串，不区分大小写；回车立即生效"
                  value={filterInput}
                  onChange={(event) => onFilterInput(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault()
                      commitFilter()
                    }
                  }}
                />
              </Field>
              <Field>
                <FieldLabel htmlFor="app-logs-level">级别</FieldLabel>
                <NativeSelect
                  id="app-logs-level"
                  name="app-logs-level"
                  className="w-full max-[959px]:h-10"
                  value={normalizeLogLevel(level)}
                  onChange={(event) => setLevel(event.target.value)}
                >
                  {LOG_LEVELS.map((option) => (
                    <option key={option.value} value={option.value}>{option.label}</option>
                  ))}
                </NativeSelect>
              </Field>
            </div>

            {note ? (
              <p className="rounded-md bg-muted/40 px-2 py-1.5 text-xs text-ink-3">{note}</p>
            ) : null}
            {levelHint ? (
              <p className="text-xs text-ink-3">{LOG_LEVEL_HINT}</p>
            ) : null}
          </CardHeader>

          <CardContent className="flex flex-col gap-0 p-0">
            {tail.error && tailData ? (
              <div className="p-4 pb-0">
                <Alert variant="warning">
                  <AlertTitle>刷新失败，下面是上一次的内容</AlertTitle>
                  <AlertDescription>{errorText(tail.error)}</AlertDescription>
                  <AlertAction>
                    <Button size="sm" variant="outline" onClick={() => void tail.refetch()}>
                      重试
                    </Button>
                  </AlertAction>
                </Alert>
              </div>
            ) : null}

            {unavailable ? (
              <div className="p-4">
                <EmptyState title={LOG_UNAVAILABLE_TITLE} body={current.note || LOG_UNAVAILABLE_BODY} />
              </div>
            ) : tail.error && !tailData ? (
              <div className="p-4">
                <Alert variant="destructive">
                  <AlertTitle>读取日志失败</AlertTitle>
                  <AlertDescription>{errorText(tail.error)}</AlertDescription>
                  <AlertAction>
                    <Button size="sm" variant="outline" onClick={() => void tail.refetch()}>
                      重试
                    </Button>
                  </AlertAction>
                </Alert>
              </div>
            ) : !tailData ? (
              <div className="p-4 text-sm text-ink-3" role="status">
                正在读取日志…
              </div>
            ) : tailData.available === false ? (
              <div className="p-4">
                <EmptyState title={LOG_UNAVAILABLE_TITLE} body={current.note || LOG_UNAVAILABLE_BODY} />
              </div>
            ) : !tailLines.length ? (
              <div className="p-4">
                <EmptyState title={LOG_EMPTY_TEXT} body="这个应用还没有写入日志，或刚被清空。" />
              </div>
            ) : (
              <pre
                className="max-h-[560px] overflow-auto border-t border-border bg-muted/25 p-3 font-mono text-xs leading-5 whitespace-pre"
                aria-label={'日志内容：' + sourceName}
                data-source-id={current.id}
              >
                {tailLines.join('\n')}
              </pre>
            )}
          </CardContent>
        </Card>
      </div>

      {confirmDialog}
    </div>
  )
}
