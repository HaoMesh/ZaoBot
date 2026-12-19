/* 日志页签（F-06c）：固定来源分组 + tail 视图 + 5 秒可见自动刷新。
 *
 * 只读。来源 id 全部来自 GET /api/logs/sources；页面不拼路径、不提供清空/删除。
 * 日志行只经 React 文本节点进入 <pre>：任何 innerHTML / dangerouslySetInnerHTML
 * 都会把一行 `</pre><script>` 变成结构。
 *
 * 竞态：tail 的 query key 带来源与筛选；切来源时旧响应属于旧 key，不会覆盖新
 * 来源。同一 key 的自动/手动刷新由 TanStack 取消上一请求（queryFn 接 signal）。 */

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { MouseEvent } from 'react'
import { DownloadIcon, RefreshCwIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { EmptyState } from '@/components/empty-state'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Switch } from '@/components/ui/switch'
import { Skeleton } from '@/components/ui/skeleton'
import { errorText } from '@/lib/security'
import { toast } from '@/lib/toast'
import {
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
  defaultLogSourceId,
  groupLogSources,
  logDownloadName,
  logDownloadUrl,
  logFilterValue,
  logSourceAvailable,
  logSourceLevelCapable,
  normalizeLogLevel,
  useLogSources,
  useLogTail,
  type LogSource,
} from '@/lib/logs'
import { useServices } from '@/lib/services'
import { cn } from '@/lib/utils'

function SourceButton({
  item,
  active,
  onSelect,
}: {
  item: LogSource
  active: boolean
  onSelect: (id: string) => void
}) {
  const available = logSourceAvailable(item)
  const reason = available ? (item.note || undefined) : (item.note || '这个来源现在不可用')

  return (
    <li>
      <button
        type="button"
        data-source-id={item.id}
        aria-pressed={active}
        aria-disabled={available ? undefined : true}
        title={reason}
        className={cn(
          'w-full rounded-md px-2 py-1.5 text-left text-sm transition-colors',
          active ? 'bg-muted font-medium text-ink' : 'text-ink-2 hover:bg-muted/60',
          !available && 'cursor-not-allowed opacity-55 hover:bg-transparent',
        )}
        onClick={() => {
          if (available) onSelect(item.id)
        }}
      >
        {item.name || item.id}
      </button>
    </li>
  )
}

function SourcesSidebar({
  groups,
  selected,
  onSelect,
}: {
  groups: ReturnType<typeof groupLogSources>
  selected: string
  onSelect: (id: string) => void
}) {
  return (
    <aside aria-label="日志来源" className="hidden min-[960px]:block">
      <div className="flex flex-col gap-4 rounded-xl border border-border bg-card p-3">
        {groups.map((group) => (
          <div key={group.id} className="flex flex-col gap-1">
            <h2 className="px-2 text-xs font-medium text-ink-3">{group.label}</h2>
            {group.items.length ? (
              <ul className="flex flex-col gap-0.5">
                {group.items.map((item) => (
                  <SourceButton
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

function MobileSourcePicker({
  items,
  selected,
  onSelect,
}: {
  items: LogSource[]
  selected: string
  onSelect: (id: string) => void
}) {
  return (
    <div className="min-[960px]:hidden">
      <Field>
        <FieldLabel htmlFor="logs-source-mobile">来源</FieldLabel>
        <NativeSelect
          id="logs-source-mobile"
          name="logs-source-mobile"
          className="h-10 w-full text-ink"
          value={selected}
          onChange={(event) => onSelect(event.target.value)}
        >
          {items.map((item) => (
            <option key={item.id} value={item.id} disabled={!logSourceAvailable(item)}>
              {(item.name || item.id) + (logSourceAvailable(item) ? '' : '（不可用）')}
            </option>
          ))}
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

function LogBody({
  current,
  tail,
  tailQuery,
}: {
  current: LogSource
  tail: ReturnType<typeof useLogTail>
  tailQuery: { error: unknown; isPending: boolean; refetch: () => void }
}) {
  const data = tail.data
  const lines = data && Array.isArray(data.lines) ? data.lines : []

  if (!logSourceAvailable(current)) {
    return (
      <div className="p-4">
        <EmptyState title={LOG_UNAVAILABLE_TITLE} body={current.note || LOG_UNAVAILABLE_BODY} />
      </div>
    )
  }
  if (tailQuery.error && !data) {
    return (
      <div className="p-4">
        <Alert variant="destructive">
          <AlertTitle>读取日志失败</AlertTitle>
          <AlertDescription>{errorText(tailQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => tailQuery.refetch()}>
              重试
            </Button>
          </AlertAction>
        </Alert>
      </div>
    )
  }
  if (!data) {
    return (
      <div className="p-4 text-sm text-ink-3" role="status">
        正在读取日志…
      </div>
    )
  }
  if (data.available === false) {
    return (
      <div className="p-4">
        <EmptyState title={LOG_UNAVAILABLE_TITLE} body={current.note || LOG_UNAVAILABLE_BODY} />
      </div>
    )
  }
  if (!lines.length) {
    return (
      <div className="p-4">
        <EmptyState title={LOG_EMPTY_TEXT} body="刷新一次，或确认这个服务正在写日志。" />
      </div>
    )
  }
  return (
    <pre
      className="max-h-[560px] overflow-auto border-t border-border bg-muted/25 p-3 font-mono text-xs leading-5 whitespace-pre"
      aria-label={'日志内容：' + (current.name || current.id)}
      data-source-id={current.id}
    >
      {lines.join('\n')}
    </pre>
  )
}

export function LogsTab({ active = false, sourceIds }: { active?: boolean; sourceIds?: string[] }) {
  const { api } = useServices()
  const sourcesQuery = useLogSources(active)
  const sources = useMemo(() => {
    const items = sourcesQuery.data && Array.isArray(sourcesQuery.data.items)
      ? sourcesQuery.data.items
      : []
    const allowed = Array.isArray(sourceIds) ? new Set(sourceIds) : null
    return items.filter((item) => item && item.id && (!allowed || allowed.has(item.id)))
  }, [sourcesQuery.data, sourceIds])
  const groups = useMemo(() => {
    const all = groupLogSources(sources)
    /* 登录/计划任务等限定来源的页签不显示空分组；运行日志仍保留固定分组，
     * 布局不随这台机器装了哪些服务跳动。 */
    return sourceIds ? all.filter((group) => group.items.length > 0) : all
  }, [sources, sourceIds])

  const [selected, setSelected] = useState('')
  const [lines, setLines] = useState(LOG_DEFAULT_LINES)
  const [filterInput, setFilterInput] = useState('')
  const [committedFilter, setCommittedFilter] = useState('')
  const [level, setLevel] = useState('all')
  const [auto, setAuto] = useState(false)
  const [downloading, setDownloading] = useState(false)
  const filterTimer = useRef<number | null>(null)

  /** 来源列表刷新后：保留仍可用的当前来源，否则回默认。 */
  useEffect(() => {
    if (!sources.length) {
      if (selected) setSelected('')
      return
    }
    const keep = selected
      && sources.some((item) => item.id === selected && logSourceAvailable(item))
    if (keep) return
    const next = defaultLogSourceId(sources)
    if (next && next !== selected) {
      setSelected(next)
      setCommittedFilter(filterInput)
    }
    // filterInput 只作为切换来源时的快照，不参与触发
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sources, selected])

  const clearFilterTimer = useCallback(() => {
    if (filterTimer.current != null) {
      window.clearTimeout(filterTimer.current)
      filterTimer.current = null
    }
  }, [])

  useEffect(() => clearFilterTimer, [clearFilterTimer])

  /* 切走页签时清掉还没到点的防抖：隐藏的面板不该再发请求。 */
  useEffect(() => {
    if (!active) clearFilterTimer()
  }, [active, clearFilterTimer])

  const current = useMemo(
    () => sources.find((item) => item.id === selected) || null,
    [sources, selected],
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
    const item = sources.find((entry) => entry.id === id)
    if (!item || !logSourceAvailable(item) || id === selected) return
    clearFilterTimer()
    /* 切来源时把输入框里的过滤词一并生效：界面与请求保持一致。 */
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
      const response = await api.raw('/logs/download', {
        query: { source: current.id },
      })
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

  if (sourcesQuery.error && !sourcesQuery.data) {
    return (
      <Card className="gap-0 py-0">
        <div className="p-4">
          <Alert variant="destructive">
            <AlertTitle>读取日志来源失败</AlertTitle>
            <AlertDescription>{errorText(sourcesQuery.error)}</AlertDescription>
            <AlertAction>
              <Button size="sm" variant="outline" onClick={() => void sourcesQuery.refetch()}>
                重试
              </Button>
            </AlertAction>
          </Alert>
        </div>
      </Card>
    )
  }

  if (!sourcesQuery.data) return <LoadingCard text="正在读取日志来源…" />

  if (!current) {
    return (
      <Card className="gap-0 py-0">
        <div className="p-4">
          <EmptyState
            title="没有可用的日志来源"
            body="面板没有返回任何可读的日志来源。等日志文件生成后再刷新。"
            action={
              <Button size="sm" variant="outline" onClick={() => void sourcesQuery.refetch()}>
                <RefreshCwIcon data-icon="inline-start" />
                刷新来源
              </Button>
            }
          />
        </div>
      </Card>
    )
  }

  const unavailable = !logSourceAvailable(current)
  const sourceName = current.name || current.id

  return (
    <div className="flex flex-col gap-4">
      <MobileSourcePicker items={sources} selected={selected} onSelect={selectSource} />

      <div className="grid grid-cols-1 items-start gap-4 min-[960px]:grid-cols-[220px_minmax(0,1fr)]">
        <SourcesSidebar groups={groups} selected={selected} onSelect={selectSource} />

        <Card className="min-w-0 gap-0 py-0" role="region" aria-label="日志视图">
          <CardHeader className="gap-3 border-b p-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <CardTitle className="flex min-w-0 flex-wrap items-baseline gap-2">
                <span className="mono truncate text-sm" data-source-id={current.id}>{sourceName}</span>
                <span className="text-xs font-normal text-ink-3" role="status">
                  {tail.isFetching && tailData ? '刷新中…' : meta}
                </span>
              </CardTitle>
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  size="sm"
                  variant="outline"
                  disabled={unavailable}
                  title={unavailable ? '这个来源现在不可用' : undefined}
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
              </div>
            </div>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-[120px_minmax(0,1fr)_120px]">
              <Field>
                <FieldLabel htmlFor="logs-lines">行数</FieldLabel>
                <NativeSelect
                  id="logs-lines"
                  name="logs-lines"
                  className="w-full max-[959px]:h-10 text-ink"
                  value={lines}
                  onChange={(event) => setLines(event.target.value)}
                >
                  {LOG_LINE_OPTIONS.map((option) => (
                    <option key={option.value} value={option.value}>{option.label}</option>
                  ))}
                </NativeSelect>
              </Field>
              <Field>
                <FieldLabel htmlFor="logs-filter">过滤</FieldLabel>
                <Input
                  id="logs-filter"
                  name="logs-filter"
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
                <FieldLabel htmlFor="logs-level">级别</FieldLabel>
                <NativeSelect
                  id="logs-level"
                  name="logs-level"
                  className="w-full max-[959px]:h-10 text-ink"
                  value={normalizeLogLevel(level)}
                  onChange={(event) => setLevel(event.target.value)}
                >
                  {LOG_LEVELS.map((option) => (
                    <option key={option.value} value={option.value}>{option.label}</option>
                  ))}
                </NativeSelect>
              </Field>
            </div>
          </CardHeader>

          <CardContent className="flex flex-col gap-0 p-0">
            {levelHint ? (
              <p className="border-b border-border bg-muted/30 px-4 py-2 text-xs text-ink-3">{LOG_LEVEL_HINT}</p>
            ) : null}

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

            <LogBody current={current} tail={tail} tailQuery={tail} />
          </CardContent>
        </Card>
      </div>
    </div>
  )
}