/* 系统服务页（M22-02）。
 *
 * - 列表：单位名、描述、active/sub；搜索与状态筛选；30 秒可见轮询。
 * - 抽屉：状态字段、最近 200 行 journal，以及六个受控动作（启动/停止/重启/
 *   重载/设置或取消开机自启）。
 * - 写入只走剧本执行（POST /playbooks/{id}/run）；这里没有 `/services/...`
 *   写请求。受保护单元由后端 service_policy 判定，页面只消费 protected。
 * - 非 systemd：后端 200 + note，这里原样展示，不伪造 0 个服务。
 *
 * 版式：PageHeader 与总览/监控共用；搜索与状态筛选放进列表卡片的工具行。
 * 桌面是单位/用途/状态/子状态/操作五列表格，行尾只留一个 icon 查看按钮；
 * <960 同一份 DOM 收成三行卡片，不横向溢出。
 *
 * 深链：`/services?state=all|running|failed&tab=services|processes`，非法值
 * 分别回落「全部」与「服务」页签。服务筛选用 replace 同步；切换页签写历史，
 * 保留服务深链参数，便于在两种资源间往返。 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useCallback, useEffect, useState } from 'react'
import { useSearchParams } from 'react-router'
import { ChevronRightIcon, LockIcon, RefreshCwIcon, SearchIcon, ServerCogIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { EmptyState } from '@/components/empty-state'
import { ListCard, ListToolbar } from '@/components/list-card'
import { ListPager } from '@/components/list-pager'
import { PageHeader } from '@/components/page-header'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import { useClientPage } from '@/lib/pagination'
import { useServices } from '@/lib/services'
import { ProcessesPanel } from '@/components/system/processes-zaobot'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import {
  SERVICE_FILTERS,
  SERVICE_LIMIT,
  SERVICE_POLL_MS,
  SERVICE_QUERY_KEYS,
  compactUnit,
  filterServices,
  hasNote,
  normalizeFilter,
  statusInfo,
  type ServiceFilter,
  type ServiceListItem,
  type ServiceListResponse,
  type ServiceTone,
} from '@/lib/system-services'
import { serviceLabel, servicePurpose } from '@/lib/service-labels'
import { ServiceDrawer } from './service-drawer'

type SystemServicesTab = 'services' | 'processes'

export function normalizeSystemServicesTab(value: unknown): SystemServicesTab {
  return value === 'processes' ? 'processes' : 'services'
}

/** 服务页签隐藏时完全不启动查询与轮询；筛选只由当前页签持有。 */
function useMergedServiceList(filter: ServiceFilter | null) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(SERVICE_POLL_MS)
  const query = useQuery({
    queryKey: SERVICE_QUERY_KEYS.list(filter ?? 'all'),
    queryFn: () =>
      api.get<ServiceListResponse>('/services', {
        query: { state: filter ?? 'all', limit: SERVICE_LIMIT },
      }),
    enabled: status === 'authed' && filter !== null,
    refetchInterval: filter === null ? false : interval,
    placeholderData: keepPreviousData,
    staleTime: 0,
    retry: false,
  })
  useVisibilityRefetch(useCallback(() => {
    if (filter !== null) void query.refetch()
  }, [filter, query.refetch]))
  return query
}

type BadgeVariant = 'ok' | 'warn' | 'danger' | 'muted' | 'neutral'
type ServiceListQuery = ReturnType<typeof useMergedServiceList>

function badgeVariant(tone: ServiceTone): BadgeVariant {
  if (tone === 'ok' || tone === 'warn' || tone === 'danger' || tone === 'muted') return tone
  return 'neutral'
}

const ACTIONS_NOTE = '受控动作需要当前密码'

const HEAD_CELL =
  'h-9 border-b border-border/60 bg-muted/60 px-3.5 py-2 text-xs font-semibold whitespace-nowrap text-ink-2'
const CELL =
  'h-[46px] border-b border-border/60 px-3.5 py-2 align-middle whitespace-nowrap'
const MOBILE_CELL =
  'max-[959px]:block max-[959px]:h-auto max-[959px]:w-auto max-[959px]:border-0 max-[959px]:p-0 max-[959px]:align-top max-[959px]:whitespace-normal'

function ListSkeleton() {
  return (
    <Card className="gap-0 py-0" role="status" aria-label="正在读取服务列表">
      <div className="flex flex-col gap-2 p-3">
        {Array.from({ length: 6 }).map((_, index) => <Skeleton key={index} className="h-9 w-full" />)}
      </div>
    </Card>
  )
}

function ServiceRow({ item, onOpen }: { item: ServiceListItem; onOpen: () => void }) {
  const info = statusInfo(item)
  const unit = item.unit || '—'
  const protectedReason = item.protected_reason || '受保护单元'
  return (
    <TableRow className="min-w-0 h-[46px] border-border/60 hover:bg-muted/40 max-[959px]:grid max-[959px]:h-auto max-[959px]:grid-cols-[minmax(0,1fr)_auto] max-[959px]:items-center max-[959px]:gap-x-3 max-[959px]:gap-y-1 max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3.5">
      <TableCell className={cn(
        CELL,
        MOBILE_CELL,
        'max-[959px]:col-start-1 max-[959px]:row-start-1 max-[959px]:pb-0',
      )}>
        <span className="mono block min-w-0 truncate text-sm font-medium" title={item.unit}>
          {compactUnit(unit)}
        </span>
        {serviceLabel(item.unit) ? (
          <span className="block truncate text-xs text-ink-3 max-[959px]:hidden">
            {serviceLabel(item.unit)?.title}
          </span>
        ) : null}
      </TableCell>

      <TableCell className={cn(
        CELL,
        MOBILE_CELL,
        'max-[959px]:col-span-2 max-[959px]:row-start-2',
      )}>
        <span
          className="block min-w-0 truncate text-sm text-ink-2"
          title={item.description || undefined}
        >
          {servicePurpose(item.unit, item.description)}
        </span>
      </TableCell>

      <TableCell className={cn(
        CELL,
        MOBILE_CELL,
        'max-[959px]:col-start-2 max-[959px]:row-start-1 max-[959px]:justify-self-end',
      )}>
        <Badge variant={badgeVariant(info.tone)}>{info.label}</Badge>
      </TableCell>

      <TableCell className={cn(
        CELL,
        MOBILE_CELL,
        'max-[959px]:col-start-1 max-[959px]:row-start-3',
      )}>
        <span className="flex min-w-0 items-center gap-2">
          <span className="mono min-w-0 truncate text-xs text-ink-3" title={item.sub}>
            {item.sub || '—'}
          </span>
          {item.protected ? (
            <Badge variant="neutral" className="shrink-0 gap-1" title={protectedReason}>
              <LockIcon aria-hidden="true" />
              受保护
            </Badge>
          ) : null}
        </span>
      </TableCell>

      <TableCell className={cn(
        CELL,
        'px-2.5',
        MOBILE_CELL,
        'max-[959px]:col-start-2 max-[959px]:row-start-3 max-[959px]:justify-self-end',
      )}>
        <Button
          type="button"
          size="icon-sm"
          variant="outline"
          aria-label={'查看 ' + (item.unit || '服务')}
          title={'查看 ' + (item.unit || '服务')}
          onClick={onOpen}
        >
          <ChevronRightIcon />
        </Button>
      </TableCell>
    </TableRow>
  )
}

function ServiceTabContent({
  query,
  filter,
  search,
  onSearch,
  onFilter,
}: {
  query: ServiceListQuery
  filter: ServiceFilter
  search: string
  onSearch: (value: string) => void
  onFilter: (value: ServiceFilter) => void
}) {
  const [selected, setSelected] = useState<string | null>(null)
  const allItems = Array.isArray(query.data?.items) ? query.data.items : []
  const items = filterServices(allItems, filter, search)
  const paged = useClientPage(items, filter + '|' + search)
  const note = query.data?.note
  const noteText = hasNote(note) ? note : ''
  const total = typeof query.data?.returned === 'number' ? query.data.returned : allItems.length
  const narrowed = filter !== 'all' || search.trim().length > 0
  const refreshing = query.isFetching && !query.isPending
  const countText = query.data
    ? '共 ' + total + ' 个服务' + (narrowed ? ' · 当前显示 ' + items.length + ' 个' : '')
    : undefined

  return (
    <>
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-3">
        <p className="text-sm text-ink-3">{ACTIONS_NOTE}</p>
        <Button
          size="sm"
          variant="outline"
          aria-label="刷新服务列表"
          disabled={refreshing}
          onClick={() => void query.refetch()}
        >
          <RefreshCwIcon data-icon="inline-start" className={refreshing ? 'animate-spin' : undefined} />
          刷新
        </Button>
      </div>

      <Alert>
        <LockIcon />
        <AlertTitle>{ACTIONS_NOTE}</AlertTitle>
        <AlertDescription>
          服务写入只走剧本执行（POST /playbooks/…/run），没有直连 systemctl 的写接口；
          受保护或状态不适用的单元会在界面上禁用，后端动作层也会再次拒绝。
        </AlertDescription>
      </Alert>

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>服务列表加载失败</AlertTitle>
          <AlertDescription className="break-words">{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次读取的结果</AlertTitle>
          <AlertDescription className="break-words">{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {noteText ? (
        <Alert variant="warning">
          <AlertTitle>服务列表附注</AlertTitle>
          <AlertDescription className="break-words">{noteText}</AlertDescription>
        </Alert>
      ) : null}

      {query.isPending ? <ListSkeleton /> : null}

      {query.data ? (
        <ListCard
          title="服务列表"
          meta={countText}
          toolbar={
            <ListToolbar>
              <div className="relative w-full min-w-[180px] sm:max-w-xs">
                <SearchIcon
                  className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-ink-3"
                  aria-hidden="true"
                />
                <Input
                  aria-label="搜索服务"
                  className="pl-8"
                  placeholder="搜索单位名或中文用途"
                  value={search}
                  onChange={(event) => onSearch(event.target.value)}
                />
              </div>
              <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                <span>状态</span>
                <NativeSelect
                  aria-label="状态筛选"
                  className="w-[112px] max-[959px]:h-10"
                  value={filter}
                  onChange={(event) => onFilter(normalizeFilter(event.target.value))}
                >
                  {SERVICE_FILTERS.map((option) => (
                    <option key={option.id} value={option.id}>{option.label}</option>
                  ))}
                </NativeSelect>
              </label>
            </ListToolbar>
          }
          footer={paged.pageCount > 1 ? undefined : (
            <p className="text-xs text-ink-3">每 30 秒自动刷新，页面不可见时暂停</p>
          )}
        >
          {items.length > 0 ? (
            <>
              <Table
                aria-label="服务列表"
                className="min-w-0 [table-layout:fixed] max-[959px]:block"
              >
                <TableHeader className="max-[959px]:hidden">
                  <TableRow className="hover:bg-transparent">
                    <TableHead className={cn(HEAD_CELL, 'w-[28%]')}>单位</TableHead>
                    <TableHead className={HEAD_CELL}>用途</TableHead>
                    <TableHead className={cn(HEAD_CELL, 'w-[88px]')}>状态</TableHead>
                    <TableHead className={cn(HEAD_CELL, 'w-[14%]')}>子状态</TableHead>
                    <TableHead className={cn(HEAD_CELL, 'w-[48px] px-2')}>操作</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                  {paged.pageItems.map((item: ServiceListItem, index) => (
                    <ServiceRow
                      key={(item.unit || 'unit') + '-' + index}
                      item={item}
                      onOpen={() => {
                        if (item.unit) setSelected(item.unit)
                      }}
                    />
                  ))}
                </TableBody>
              </Table>
              <ListPager
                page={paged.page}
                pageCount={paged.pageCount}
                total={paged.total}
                onPageChange={paged.setPage}
                note="每 30 秒自动刷新，页面不可见时暂停"
              />
            </>
          ) : items.length === 0 && !noteText ? (
            <EmptyState
              icon={ServerCogIcon}
              title={narrowed ? '没有匹配的服务' : '没有可显示的服务'}
              body={narrowed
                ? '换个搜索词，或把状态筛选改回「全部」。'
                : 'systemd 没有返回任何服务单元。若这台机器是容器或没有 systemd，会在这里给出说明而不是空列表。'}
              className="min-h-52 border-0 bg-transparent whitespace-normal"
            />
          ) : (
            <p className="px-4 py-6 text-sm text-ink-3">列表为空，原因见上方附注。</p>
          )}
        </ListCard>
      ) : null}

      <ServiceDrawer unit={selected} onClose={() => setSelected(null)} />
    </>
  )
}

export function ServicesPage() {
  const [searchParams, setSearchParams] = useSearchParams()
  const tab = normalizeSystemServicesTab(searchParams.get('tab'))
  const urlFilter = normalizeFilter(searchParams.get('state'))
  const [filter, setFilter] = useState<ServiceFilter>(urlFilter)
  const [search, setSearch] = useState('')
  const query = useMergedServiceList(tab === 'services' ? filter : null)

  /* 深链或从总览再次点击同一链接时，URL 的 state 变化要反映到筛选框。 */
  useEffect(() => {
    setFilter(urlFilter)
  }, [urlFilter])

  function changeFilter(next: ServiceFilter) {
    setFilter(next)
    const nextParams = new URLSearchParams(searchParams)
    nextParams.set('state', next)
    setSearchParams(nextParams, { replace: true })
  }

  function changeTab(next: SystemServicesTab) {
    if (next === tab) return
    const nextParams = new URLSearchParams(searchParams)
    if (next === 'processes') nextParams.set('tab', 'processes')
    else nextParams.delete('tab')
    setSearchParams(nextParams)
  }

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="服务与进程"
        icon={ServerCogIcon}
        description="集中查看 systemd 服务状态、journal 日志与主机进程资源。服务启停、开机自启以及进程终止、强制结束、降低优先级均走受控剧本，真实执行需要当前密码；受保护目标由后端拒绝。"
        actions={null}
      />

      <Tabs
        value={tab}
        onValueChange={(value) => changeTab(normalizeSystemServicesTab(value))}
        className="min-w-0 gap-3"
      >
        <TabsList aria-label="服务与进程页签" className="max-w-full">
          <TabsTrigger value="services">服务</TabsTrigger>
          <TabsTrigger value="processes">进程</TabsTrigger>
        </TabsList>

        <TabsContent value="services" className="flex min-w-0 flex-col gap-4">
          <ServiceTabContent
            query={query}
            filter={filter}
            search={search}
            onSearch={setSearch}
            onFilter={changeFilter}
          />
        </TabsContent>
        <TabsContent value="processes" className="flex min-w-0 flex-col gap-4">
          <ProcessesPanel />
        </TabsContent>
      </Tabs>
    </div>
  )
}
