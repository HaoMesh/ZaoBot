/* F-05 监控页 v2：四个范围 / `?range=` / 30 秒刷新 / 两张图 / 三态 / 范围回声。
 *
 * 数据层：`useMetrics(range)`（lib/queries）—— 与采样器同为 30 秒，标签页隐藏时停、
 * 回到可见立即补拉；keepPreviousData 保证切范围时旧图还在。
 * 纯函数：lib/metrics.ts（范围、读数、图形行、负载上限、回声与降采样说明）。
 *
 * 版式：页头与总览共用，范围切换和刷新放在同一工具行；读数四张卡与两张图表
 * 卡片同壳。空数据只给一句话，不画空网格；刷新失败保留旧图并在上方 warn。
 */

import { Suspense, lazy, useEffect } from 'react'
import { useNavigate, useSearchParams } from 'react-router'
import { ActivityIcon, RefreshCwIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { errorText } from '@/components/resource-view'
import { useMetrics } from '@/lib/queries'
import {
  EMPTY_SENTENCE,
  LOAD_NOTE,
  RANGES,
  bucketNote,
  countOf,
  hasSamples,
  loadRows,
  loadSummary,
  mainRows,
  mainSummary,
  normalizeRange,
  rangeEcho,
  rangeLabel,
  readoutItems,
  usesDate,
  xDomainOf,
} from '@/lib/metrics'
import type { MetricsResponse } from '@/lib/overview'
import { PageHeader } from '@/components/page-header'

/* F-07c：两张图（Recharts）按需加载；数据到达渲染图表时才请求 charts chunk，
 * 骨架保持与图同高，切范围时组件已挂载不会重新加载。 */
const MainChart = lazy(() =>
  import('./metrics-charts').then((module) => ({ default: module.MainChart })),
)
const LoadChart = lazy(() =>
  import('./metrics-charts').then((module) => ({ default: module.LoadChart })),
)

function MetricsSkeleton() {
  return (
    <div className="flex flex-col gap-4" aria-busy="true" aria-label="正在加载指标">
      <div className="flex flex-col gap-3">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <Skeleton className="h-5 w-10" />
          <Skeleton className="h-3 w-48" />
        </div>
        <div className="grid grid-cols-2 gap-3 min-[1024px]:grid-cols-4">
          {[0, 1, 2, 3].map((index) => (
            <Skeleton key={index} className="h-[118px] w-full" />
          ))}
        </div>
      </div>
      <Skeleton className="h-[320px] w-full" />
      <Skeleton className="h-[260px] w-full" />
    </div>
  )
}

function LoadError({ query }: { query: ReturnType<typeof useMetrics> }) {
  return (
    <Alert variant="destructive">
      <AlertTitle>加载失败</AlertTitle>
      <AlertDescription>{errorText(query.error)}</AlertDescription>
      <AlertAction>
        <Button size="sm" variant="outline" onClick={() => void query.refetch()}>
          重试
        </Button>
      </AlertAction>
    </Alert>
  )
}

function StaleNotice({ query }: { query: ReturnType<typeof useMetrics> }) {
  return (
    <Alert variant="warning">
      <AlertTitle>刷新失败，显示的是上次的数据</AlertTitle>
      <AlertDescription>{errorText(query.error)}</AlertDescription>
      <AlertAction>
        <Button size="sm" variant="outline" onClick={() => void query.refetch()}>
          重试
        </Button>
      </AlertAction>
    </Alert>
  )
}

/** 读数：四张卡与总览读数同壳，宽屏一行四张、窄屏两列。 */
function Readouts({ data, shownRange }: { data: MetricsResponse; shownRange: string }) {
  const items = readoutItems(data, shownRange)
  return (
    <section className="flex min-w-0 flex-col gap-3" aria-labelledby="metrics-readouts-title">
      <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
        <h2 id="metrics-readouts-title">读数</h2>
        <p className="text-xs text-ink-3">
          {`过去 ${rangeLabel(shownRange)} · 采样每 30 秒一次 · 共 ${countOf(data)} 个桶`}
        </p>
      </div>
      <div className="grid grid-cols-2 items-stretch gap-3 min-[1024px]:grid-cols-4">
        {items.map((item) => (
          <Card key={item.id} className="h-full">
            <CardHeader className="pb-1">
              <CardTitle>{item.label}</CardTitle>
            </CardHeader>
            <CardContent className="flex flex-1 flex-col gap-1">
              <span className="num text-[26px] leading-none font-bold">
                {item.value}
                {item.unit ? (
                  <span className="ml-0.5 text-xs font-normal text-ink-3">{item.unit}</span>
                ) : null}
              </span>
              <p className="mt-auto text-xs text-balance text-ink-3">{item.sub}</p>
            </CardContent>
          </Card>
        ))}
      </div>
    </section>
  )
}

function MetricsContent({ data, requestedRange }: { data: MetricsResponse; requestedRange: string }) {
  const echo = rangeEcho(data, requestedRange)
  const shown = echo.actual ?? normalizeRange(requestedRange)
  const withDate = usesDate(shown)
  const xDomain = xDomainOf(data)
  const note = bucketNote(data)
  const coverage = echo.coverageText
  const footnote = [coverage, note].filter(Boolean).join(' · ')

  return (
    <div className="flex flex-col gap-4">
      <Readouts data={data} shownRange={shown} />

      <Card>
        <CardHeader>
          <CardTitle>资源占用</CardTitle>
          <CardDescription>
            {mainSummary(shown)}
            {echo.stale ? ' · 当前显示旧数据' : ''}
          </CardDescription>
          {echo.label ? (
            <CardAction>
              <Badge variant="warn" aria-live="polite">
                {echo.label}
              </Badge>
            </CardAction>
          ) : null}
        </CardHeader>
        <CardContent className="flex flex-col gap-2">
          <Suspense fallback={<Skeleton className="h-[240px] w-full" />}>
            <MainChart
              rows={mainRows(data)}
              summary={mainSummary(shown)}
              coverage={coverage}
              withDate={withDate}
              xDomain={xDomain}
            />
          </Suspense>
          {footnote ? <p className="text-xs text-ink-3">{footnote}</p> : null}
          <p className="text-xs text-ink-3">
            磁盘是根分区占用率（每个桶的平均）；接口没有磁盘 IO，M19 之前不画读写速率。
          </p>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>负载</CardTitle>
          <CardDescription>{LOAD_NOTE}</CardDescription>
        </CardHeader>
        <CardContent className="flex flex-col gap-2">
          <Suspense fallback={<Skeleton className="h-[170px] w-full" />}>
            <LoadChart
              rows={loadRows(data)}
              summary={loadSummary(shown)}
              coverage={coverage}
              withDate={withDate}
              xDomain={xDomain}
            />
          </Suspense>
          {footnote ? <p className="text-xs text-ink-3">{footnote}</p> : null}
        </CardContent>
      </Card>
    </div>
  )
}

export function MetricsPage() {
  const [searchParams] = useSearchParams()
  const navigate = useNavigate()
  const raw = searchParams.get('range')
  const range = normalizeRange(raw)
  const metrics = useMetrics(range)

  useEffect(() => {
    document.title = '监控 · ZaoBot'
  }, [])

  /* 非法 ?range= 回落到 1h，并把地址改成回落后的值（replace，不添历史）。 */
  useEffect(() => {
    if (raw === null) return
    if (raw === range) return
    navigate('/metrics?range=' + range, { replace: true })
  }, [raw, range, navigate])

  function changeRange(value: string) {
    if (!value) return
    const next = normalizeRange(value)
    if (next === range) return
    navigate('/metrics?range=' + next)
  }

  const data = metrics.data
  const initialLoading = data === undefined && metrics.isPending
  const initialError = data === undefined && metrics.isError
  const empty = data !== undefined && !hasSamples(data)

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="监控"
        icon={ActivityIcon}
        description="CPU、内存、磁盘与负载；每 30 秒自动刷新，页面不可见时暂停"
        actions={
          <>
            <ToggleGroup
              type="single"
              value={range}
              onValueChange={changeRange}
              aria-label="时间范围"
              className="max-[639px]:flex-1"
            >
              {RANGES.map((item) => (
                <ToggleGroupItem
                  key={item.id}
                  value={item.id}
                  className="max-[639px]:flex-1 max-[639px]:px-1.5 max-[639px]:text-xs"
                >
                  {item.label}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
            <Button
              variant="outline"
              size="sm"
              aria-label="刷新"
              onClick={() => void metrics.refetch()}
            >
              <RefreshCwIcon data-icon="inline-start" />
              <span className="max-[639px]:hidden">刷新</span>
            </Button>
          </>
        }
      />

      {initialLoading ? <MetricsSkeleton /> : null}
      {initialError ? <LoadError query={metrics} /> : null}
      {data !== undefined && metrics.isError ? <StaleNotice query={metrics} /> : null}

      {empty ? (
        <Card>
          <CardContent className="flex min-h-[180px] items-center justify-center py-10">
            <p role="status" className="text-center text-sm text-ink-3">
              {EMPTY_SENTENCE}
            </p>
          </CardContent>
        </Card>
      ) : null}

      {data !== undefined && !empty ? <MetricsContent data={data} requestedRange={range} /> : null}
    </div>
  )
}
