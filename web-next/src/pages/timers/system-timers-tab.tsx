/* 系统定时器只读页签（原「定时任务」页，M22-08）。
 *
 * - systemd timers：unit、activates、next、last、left、passed；来自固定 argv 的
 *   `systemctl list-timers --all --no-pager --plain --no-legend`，不读 timer
 *   unit 文件或 ExecStart，也不读 journal。
 * - cron：来源（系统 crontab / cron.d / 用户 crontab / run-parts）、路径、
 *   用户、schedule（5 段或 `@reboot` / `@daily` 等宏原样展示）、脱敏后的命令；
 *   run-parts 目录只显示文件名 / 周期 / mode / 可执行位，不显示脚本内容。
 * - 搜索、过滤、排序、刷新全部在前端完成；`GET /api/timers` 固定无参数。
 * - **只读**：本页签没有创建 / 编辑 / 删除 cron、启停 timer 或立即执行按钮，
 *   也不发任何写请求；不执行 cron 命令，不调用 crontab 或
 *   systemctl start|stop|enable|disable。
 * - 命令由后端先脱敏再截断到 400 字符；页面提示仍可能含敏感信息。
 * - 版式：两块各自是带标题条的列表卡片，过滤 / 排序放在标题条右侧，全局只保留
 *   一条搜索工具行；桌面时间列用紧凑格式、title 保留原文，<960 收成三行卡片。 */

import { useMemo, useState } from 'react'
import {
  ClockIcon,
  LockIcon,
  SearchIcon,
  TimerIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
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
import { EmptyState } from '@/components/empty-state'
import { ListCard, ListToolbar } from '@/components/list-card'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import {
  COMMAND_DISPLAY_LIMIT,
  CRON_FILTERS,
  CRON_SORTS,
  TIMER_FILTERS,
  TIMER_SORTS,
  blockNote,
  cronIsScript,
  cronSourceLabel,
  filterCron,
  filterTimers,
  formatCronCommand,
  formatCronExecutable,
  formatCronMode,
  formatCronName,
  formatCronPeriod,
  formatCronSchedule,
  formatCronUser,
  formatTimerActivates,
  formatTimerLeft,
  formatTimerPassed,
  formatTimerUnit,
  formatTimerWhen,
  normalizeCronFilter,
  normalizeCronSort,
  normalizeTimerFilter,
  normalizeTimerSort,
  searchCron,
  searchTimers,
  skippedTotal,
  sortCron,
  sortTimers,
  totalCron,
  totalTimers,
  truncatedTotal,
  type CronEntry,
  type CronFilter,
  type CronSort,
  type SystemdTimer,
  type TimerFilter,
  type TimerSort,
  type TimersQuery,
} from '@/lib/timers'

const READ_ONLY_TITLE = '只读：不提供创建、编辑、删除或执行'

const HEAD_CELL =
  'h-9 border-b border-border/60 bg-muted/60 px-3.5 py-2 text-xs font-semibold whitespace-nowrap text-ink-2'
const CELL =
  'h-[48px] border-b border-border/60 px-3.5 py-2 align-middle whitespace-nowrap'
const MOBILE_CELL =
  'max-[959px]:block max-[959px]:h-auto max-[959px]:w-auto max-[959px]:border-0 max-[959px]:p-0 max-[959px]:align-top max-[959px]:whitespace-normal'

function ListSkeleton() {
  return (
    <div className="flex min-w-0 flex-col gap-3" role="status" aria-label="正在读取定时任务">
      <Skeleton className="h-40 w-full" />
      <Skeleton className="h-40 w-full" />
    </div>
  )
}

function isMissing(value: unknown): boolean {
  const text = typeof value === 'string' ? value.trim() : ''
  return !text || text.toLowerCase() === 'n/a'
}

function TimerRow({ item }: { item: SystemdTimer }) {
  const unit = formatTimerUnit(item)
  const activates = formatTimerActivates(item)
  const nextRaw = typeof item.next === 'string' ? item.next.trim() : ''
  const lastRaw = typeof item.last === 'string' ? item.last.trim() : ''
  const nextMissing = isMissing(nextRaw)
  const lastMissing = isMissing(lastRaw)
  const left = formatTimerLeft(item)
  const passed = formatTimerPassed(item)
  return (
    <TableRow className="min-w-0 h-[48px] border-border/60 hover:bg-muted/40 max-[959px]:grid max-[959px]:h-auto max-[959px]:grid-cols-[minmax(0,1fr)_auto] max-[959px]:items-center max-[959px]:gap-x-3 max-[959px]:gap-y-1 max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3.5">
      <TableCell className={cn(
        CELL,
        MOBILE_CELL,
        'max-[959px]:col-span-2 max-[959px]:row-start-1 max-[959px]:pb-0',
      )}>
        <span className="flex min-w-0 items-center gap-2 max-[959px]:inline-flex">
          <Badge variant="neutral" className="shrink-0">systemd</Badge>
          <span className="mono min-w-0 truncate text-sm font-medium max-[959px]:break-all" title={unit}>
            {unit}
          </span>
        </span>
        <span className="block min-w-0 truncate text-xs text-ink-3 max-[959px]:inline max-[959px]:ms-2" title={activates}>
          → {activates}
        </span>
      </TableCell>

      <TableCell className={cn(
        CELL,
        MOBILE_CELL,
        'max-[959px]:col-span-2 max-[959px]:row-start-2',
      )}>
        {nextMissing ? (
          <span className="text-xs text-ink-3">无计划</span>
        ) : (
          <span className="flex min-w-0 flex-col gap-0.5 max-[959px]:flex-row max-[959px]:flex-wrap max-[959px]:items-baseline max-[959px]:gap-x-2">
            <span className="hidden shrink-0 text-xs text-ink-3 max-[959px]:inline">下次</span>
            <span className="mono min-w-0 truncate text-xs text-ink-2" title={nextRaw}>
              {formatTimerWhen(nextRaw)}
            </span>
            {left !== '—' ? (
              <span className="block text-xs text-ink-3 max-[959px]:inline">剩余 {left}</span>
            ) : null}
          </span>
        )}
      </TableCell>

      <TableCell className={cn(
        CELL,
        MOBILE_CELL,
        'max-[959px]:col-span-2 max-[959px]:row-start-3',
      )}>
        {lastMissing ? (
          <span className="text-xs text-ink-3">从未运行</span>
        ) : (
          <span className="flex min-w-0 flex-col gap-0.5 max-[959px]:flex-row max-[959px]:flex-wrap max-[959px]:items-baseline max-[959px]:gap-x-2">
            <span className="hidden shrink-0 text-xs text-ink-3 max-[959px]:inline">上次</span>
            <span className="mono min-w-0 truncate text-xs text-ink-2" title={lastRaw}>
              {formatTimerWhen(lastRaw)}
            </span>
            {passed !== '—' ? (
              <span className="block text-xs text-ink-3 max-[959px]:inline">已过 {passed}</span>
            ) : null}
          </span>
        )}
      </TableCell>
    </TableRow>
  )
}

function CronRow({ item }: { item: CronEntry }) {
  const source = cronSourceLabel(item.source)
  const script = cronIsScript(item)
  const path = item.path ?? ''
  return (
    <TableRow className="min-w-0 border-border/60 hover:bg-muted/40 max-[959px]:block max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3.5">
      <TableCell className={cn(CELL, MOBILE_CELL, 'h-auto whitespace-normal align-top', 'max-[959px]:pb-1')}>
        <span className="flex min-w-0 flex-wrap items-center gap-1">
          <Badge variant={script ? 'muted' : 'neutral'}>{source}</Badge>
          {script ? <Badge variant="secondary">{formatCronPeriod(item)}</Badge> : null}
        </span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL, 'h-auto whitespace-normal align-top')}>
        <span className="mono min-w-0 break-all text-sm" title={path}>
          {path || '—'}
        </span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL, 'h-auto whitespace-normal align-top')}>
        {script ? (
          <span className="flex min-w-0 flex-col gap-0.5 text-xs text-ink-3">
            <span className="mono min-w-0 break-all"><span data-slot="cron-prefix" className="hidden max-[959px]:inline">名称 </span>{formatCronName(item)}</span>
            <span className="mono"><span data-slot="cron-prefix" className="hidden max-[959px]:inline">mode </span>{formatCronMode(item)}</span>
          </span>
        ) : (
          <span className="flex min-w-0 flex-col gap-0.5 text-xs text-ink-3">
            <span className="mono min-w-0 break-all"><span data-slot="cron-prefix" className="hidden max-[959px]:inline">计划 </span>{formatCronSchedule(item)}</span>
            <span className="mono min-w-0 break-all"><span data-slot="cron-prefix" className="hidden max-[959px]:inline">用户 </span>{formatCronUser(item)}</span>
          </span>
        )}
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL, 'h-auto whitespace-normal align-top')}>
        {script ? (
          <span className="flex min-w-0 flex-col gap-0.5 text-xs text-ink-3">
            <span>{formatCronExecutable(item)}</span>
            <span>不读取脚本内容</span>
          </span>
        ) : (
          <span className="mono min-w-0 break-all text-xs text-ink-2" title={formatCronCommand(item)}>
            <span data-slot="cron-prefix" className="hidden max-[959px]:inline">命令 </span>{formatCronCommand(item)}
          </span>
        )}
      </TableCell>
    </TableRow>
  )
}

export function SystemTimersTab({ query }: { query: TimersQuery }) {
  const [search, setSearch] = useState('')
  const [timerFilter, setTimerFilter] = useState<TimerFilter>('all')
  const [timerSort, setTimerSort] = useState<TimerSort>('unit')
  const [cronFilter, setCronFilter] = useState<CronFilter>('all')
  const [cronSort, setCronSort] = useState<CronSort>('source')

  const allTimers = useMemo(
    () => (Array.isArray(query.data?.timers) ? query.data.timers : []),
    [query.data?.timers],
  )
  const allCron = useMemo(
    () => (Array.isArray(query.data?.cron) ? query.data.cron : []),
    [query.data?.cron],
  )

  const timers = useMemo(
    () => sortTimers(searchTimers(filterTimers(allTimers, timerFilter), search), timerSort),
    [allTimers, timerFilter, search, timerSort],
  )
  const cron = useMemo(
    () => sortCron(searchCron(filterCron(allCron, cronFilter), search), cronSort),
    [allCron, cronFilter, search, cronSort],
  )

  const data = query.data
  const totalTimer = totalTimers(data)
  const totalCronItems = totalCron(data)
  const skipped = skippedTotal(data)
  const truncated = truncatedTotal(data)
  const searched = search.trim().length > 0
  const timerNarrowed = timerFilter !== 'all' || searched
  const cronNarrowed = cronFilter !== 'all' || searched

  // 整块读取失败时显示 —，不能把「不可用」展示成真实的 0 条。
  const timerCount = data?.timers === null
    ? '—'
    : '共 ' + totalTimer + ' 个' + (timerNarrowed ? ' · 当前显示 ' + timers.length + ' 个' : '')
  const cronCount = data?.cron === null
    ? '—'
    : '共 ' + totalCronItems + ' 条' + (cronNarrowed ? ' · 当前显示 ' + cron.length + ' 条' : '')

  const timerEmptyTitle = timerNarrowed && allTimers.length > 0
    ? '没有匹配的 systemd timer'
    : '没有读到 systemd timer'
  const timerEmptyBody = timerNarrowed && allTimers.length > 0
    ? '换个搜索词或过滤条件，或切回「全部」。'
    : 'systemctl list-timers 返回了 0 个 timer；非 systemd 主机或受限容器可能没有 timer。'
  const cronEmptyTitle = cronNarrowed && allCron.length > 0
    ? '没有匹配的 cron 任务'
    : '没有读到 cron 任务'
  const cronEmptyBody = cronNarrowed && allCron.length > 0
    ? '换个搜索词或来源过滤，或切回「全部」。'
    : '固定 cron 路径可读，但没有解析出任务记录。'

  const timerNote = data?.timers === null ? undefined : blockNote(data, 'timers') || undefined
  const cronNote = data?.cron === null ? undefined : blockNote(data, 'cron') || undefined

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <Alert>
        <LockIcon />
        <AlertTitle>{READ_ONLY_TITLE}</AlertTitle>
        <AlertDescription>
          本页只调用 GET /api/timers，读取固定 argv 的 systemctl list-timers 与固定
          cron 文件 / run-parts 目录。不创建、修改或删除 cron，不启停或编辑 timer，
          不立即执行任务；不调用 crontab 或 systemctl start|stop|enable|disable，
          不执行 crontab 里的命令，也不读 timer unit 文件、ExecStart、systemd journal、
          at 队列或 anacron spool。命令已脱敏并截断到 {COMMAND_DISPLAY_LIMIT} 字符，
          仍可能含敏感信息，请谨慎对待。
        </AlertDescription>
      </Alert>

      <ListToolbar>
        <div className="relative w-full min-w-[180px] sm:max-w-xs">
          <SearchIcon
            className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-ink-3"
            aria-hidden="true"
          />
          <Input
            aria-label="搜索定时任务"
            className="pl-8"
            placeholder="unit / 路径 / 计划 / 用户"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
          />
        </div>
      </ListToolbar>

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>定时任务加载失败</AlertTitle>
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

      {query.isPending ? <ListSkeleton /> : null}

      {query.data ? (
        <>
          <section className="flex min-w-0 flex-col" role="region" aria-label="systemd 定时器">
            <ListCard
              title="systemd 定时器"
              meta={timerCount}
              hint={timerNote}
              actions={
                <>
                  <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                    <span>过滤</span>
                    <NativeSelect
                      aria-label="过滤定时器"
                      className="w-[104px] max-[959px]:h-10"
                      value={timerFilter}
                      onChange={(event) => setTimerFilter(normalizeTimerFilter(event.target.value))}
                    >
                      {TIMER_FILTERS.map((option) => (
                        <option key={option.id} value={option.id}>{option.label}</option>
                      ))}
                    </NativeSelect>
                  </label>
                  <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                    <span>排序</span>
                    <NativeSelect
                      aria-label="定时器排序"
                      className="w-[92px] max-[959px]:h-10"
                      value={timerSort}
                      onChange={(event) => setTimerSort(normalizeTimerSort(event.target.value))}
                    >
                      {TIMER_SORTS.map((option) => (
                        <option key={option.id} value={option.id}>{option.label}</option>
                      ))}
                    </NativeSelect>
                  </label>
                </>
              }
            >
              {data?.timers === null ? (
                <div className="p-3">
                  <Alert variant="warning">
                    <AlertTitle>无法读取 systemd 定时器</AlertTitle>
                    <AlertDescription className="break-words">
                      {blockNote(data, 'timers') || 'systemctl list-timers 不可用。'}
                    </AlertDescription>
                  </Alert>
                </div>
              ) : timers.length > 0 ? (
                <Table
                  aria-label="systemd 定时器列表"
                  className="min-w-0 [table-layout:fixed] max-[959px]:block"
                >
                  <TableHeader className="max-[959px]:hidden">
                    <TableRow className="hover:bg-transparent">
                      <TableHead className={cn(HEAD_CELL, 'w-[46%]')}>单位</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[24%]')}>下次</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[30%]')}>上次</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                    {timers.map((item, index) => (
                      <TimerRow key={(item.unit ?? 'timer') + '-' + index} item={item} />
                    ))}
                  </TableBody>
                </Table>
              ) : (
                <EmptyState
                  icon={TimerIcon}
                  title={timerEmptyTitle}
                  body={timerEmptyBody}
                  className="min-h-52 border-0 bg-transparent whitespace-normal"
                />
              )}
            </ListCard>
          </section>

          <section className="flex min-w-0 flex-col" role="region" aria-label="cron 任务">
            <ListCard
              title="cron 任务"
              meta={cronCount}
              hint={cronNote}
              actions={
                <>
                  <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                    <span>过滤</span>
                    <NativeSelect
                      aria-label="过滤 cron"
                      className="w-[104px] max-[959px]:h-10"
                      value={cronFilter}
                      onChange={(event) => setCronFilter(normalizeCronFilter(event.target.value))}
                    >
                      {CRON_FILTERS.map((option) => (
                        <option key={option.id} value={option.id}>{option.label}</option>
                      ))}
                    </NativeSelect>
                  </label>
                  <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                    <span>排序</span>
                    <NativeSelect
                      aria-label="cron 排序"
                      className="w-[104px] max-[959px]:h-10"
                      value={cronSort}
                      onChange={(event) => setCronSort(normalizeCronSort(event.target.value))}
                    >
                      {CRON_SORTS.map((option) => (
                        <option key={option.id} value={option.id}>{option.label}</option>
                      ))}
                    </NativeSelect>
                  </label>
                </>
              }
              footer={
                <p className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-xs text-ink-3">
                  <span className="flex items-center gap-1">
                    <LockIcon className="size-3" aria-hidden="true" />
                    每 30 秒自动刷新，页面不可见时暂停
                  </span>
                  <span className="min-w-0 break-words">
                    命令已脱敏并截断到 {COMMAND_DISPLAY_LIMIT} 字符，仍可能含敏感信息
                    {skipped > 0 ? ' · 已跳过 ' + skipped + ' 行无法解析的记录' : ''}
                    {truncated > 0 ? ' · ' + truncated + ' 处因大小上限被截断' : ''}
                  </span>
                </p>
              }
            >
              {data?.cron === null ? (
                <div className="p-3">
                  <Alert variant="warning">
                    <AlertTitle>无法读取 cron 任务</AlertTitle>
                    <AlertDescription className="break-words">
                      {blockNote(data, 'cron') || '固定 cron 路径都不可读。'}
                    </AlertDescription>
                  </Alert>
                </div>
              ) : cron.length > 0 ? (
                <Table
                  aria-label="cron 任务列表"
                  className="min-w-0 [table-layout:fixed] max-[959px]:block"
                >
                  <TableHeader className="max-[959px]:hidden">
                    <TableRow className="hover:bg-transparent">
                      <TableHead className={cn(HEAD_CELL, 'w-[18%]')}>来源</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[30%]')}>路径</TableHead>
                      <TableHead className={cn(HEAD_CELL, 'w-[24%]')}>计划 / 用户</TableHead>
                      <TableHead className={HEAD_CELL}>命令 / 详情</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                    {cron.map((item, index) => (
                      <CronRow key={(item.path ?? 'cron') + '-' + index} item={item} />
                    ))}
                  </TableBody>
                </Table>
              ) : (
                <EmptyState
                  icon={ClockIcon}
                  title={cronEmptyTitle}
                  body={cronEmptyBody}
                  className="min-h-52 border-0 bg-transparent whitespace-normal"
                />
              )}
            </ListCard>
          </section>
        </>
      ) : null}
    </div>
  )
}
