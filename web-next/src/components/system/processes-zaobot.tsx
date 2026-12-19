/* 进程与资源页（M22-03 / M22-04）。
 *
 * - 列表：PID、名称、CPU%、MEM%、RSS、运行时长、命令行（截断 + title）。
 * - 排序：CPU / 内存 / PID / 名称；名称子串过滤；刷新；10 秒可见轮询。
 * - 受控动作：终止（SIGTERM）/ 强制结束（SIGKILL）/ 降低优先级（nice +1..19）。
 *   三个动作都只走 `POST /api/playbooks/{id}/run`，真实执行需要当前密码；
 *   本页**没有** `/processes` 写请求，也没有 kill/renice/信号直连接口。
 * - 受保护/内核线程/PID1/自身/无身份：动作禁用，原因来自 `/api/processes`
 *   的 `protected_reason` / `actions_reason`，页面不复制保护名单。
 * - 版式：桌面操作列收成一个「操作」菜单（危险项在最后并加分隔线），原因用小锁
 *   icon 的 title 展示；<960 保留三按钮网格，触摸目标足够。 */

import { useMemo, useState } from 'react'
import {
  ArrowDownIcon,
  ArrowUpIcon,
  ArrowUpDownIcon,
  ChevronDownIcon,
  CpuIcon,
  LockIcon,
  RefreshCwIcon,
  SearchIcon,
  ShieldCheckIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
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
import { ListPager } from '@/components/list-pager'
import { NativeSelect } from '@/components/ui/native-select'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import { useClientPage } from '@/lib/pagination'
import {
  PROCESS_ACTIONS,
  processActionAvailability,
  processIdentity,
  type ProcessActionDef,
  type ProcessActionOp,
} from '@/lib/process-actions'
import {
  PROCESS_NAME_MAX,
  PROCESS_SORTS,
  commandText,
  formatBytes,
  formatCpuPercent,
  formatMemPercent,
  formatRunTime,
  normalizeNameContains,
  normalizeSort,
  processSortAriaLabel,
  sortProcesses,
  totalMemoryBytes,
  useProcessList,
  type ProcessItem,
  type ProcessSort,
  type ProcessSortDirection,
} from '@/lib/processes'
import { processPurpose } from '@/lib/process-labels'
import { ProcessActionDialog } from './process-action-dialog'

const SORTABLE_COLUMNS: ReadonlyArray<{
  id: ProcessSort
  label: string
  defaultDirection: ProcessSortDirection
}> = [
  { id: 'pid', label: 'PID', defaultDirection: 'asc' },
  { id: 'name', label: '进程', defaultDirection: 'asc' },
  { id: 'cpu', label: 'CPU', defaultDirection: 'desc' },
  { id: 'mem', label: 'MEM', defaultDirection: 'desc' },
]

const MOBILE_CELL =
  'whitespace-normal max-[959px]:flex max-[959px]:h-auto max-[959px]:w-full max-[959px]:items-start max-[959px]:justify-between max-[959px]:gap-3 '
  + 'max-[959px]:whitespace-normal max-[959px]:px-0 max-[959px]:py-1'
const MOBILE_VALUE = 'min-w-0 max-[959px]:flex-1 max-[959px]:text-right'
const HEAD_CELL =
  'h-9 border-b border-border/60 bg-muted/60 px-3.5 py-2 text-xs font-semibold whitespace-nowrap text-ink-2'
const CELL =
  'h-[54px] border-b border-border/60 px-3.5 py-2 align-middle whitespace-nowrap'

function MobileLabel({ children }: { children: string }) {
  return <span className="shrink-0 pt-0.5 text-xs text-ink-3 min-[960px]:hidden">{children}</span>
}

function SortHead({
  column,
  sort,
  direction,
  onSort,
  className,
}: {
  column: (typeof SORTABLE_COLUMNS)[number]
  sort: ProcessSort
  direction: ProcessSortDirection
  onSort: (column: (typeof SORTABLE_COLUMNS)[number]) => void
  className?: string
}) {
  const active = sort === column.id
  const Icon = active ? (direction === 'asc' ? ArrowUpIcon : ArrowDownIcon) : ArrowUpDownIcon
  return (
    <TableHead className={cn(HEAD_CELL, className)} aria-sort={active ? (direction === 'asc' ? 'ascending' : 'descending') : 'none'}>
      <button
        type="button"
        className="inline-flex min-h-11 w-full items-center gap-1 rounded-sm py-1 hover:text-ink focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
        aria-label={processSortAriaLabel(column.label, active, direction)}
        title={processSortAriaLabel(column.label, active, direction)}
        onClick={() => onSort(column)}
      >
        {column.label}
        <Icon className="size-3.5" aria-hidden="true" />
      </button>
    </TableHead>
  )
}

function ListSkeleton() {
  return (
    <Card className="gap-0 py-0" role="status" aria-label="正在读取进程列表">
      <div className="flex flex-col gap-2 p-3">
        {Array.from({ length: 6 }).map((_, index) => <Skeleton key={index} className="h-14 w-full" />)}
      </div>
    </Card>
  )
}

/** 行内原因：优先显示接口返回的保护/身份原因，页面不自己判断名单。 */
function actionReason(item: ProcessItem): string {
  if (item.protected) return item.protected_reason || '该进程受保护，面板不允许操作'
  if (!processIdentity(item)) {
    return item.actions_reason || '进程身份不完整（可能已退出），请刷新进程列表'
  }
  if (item.state === 'Z') return '进程是僵尸（Z），不能执行受控动作'
  const available = Array.isArray(item.actions_available) ? item.actions_available : []
  if (available.length === 0) return item.actions_reason || '当前进程不支持受控动作'
  return ''
}

function actionOf(op: ProcessActionOp): ProcessActionDef {
  const found = PROCESS_ACTIONS.find((action) => action.op === op)
  if (!found) throw new Error('未知进程动作：' + op)
  return found
}

function ProcessRow({ item, onAction }: { item: ProcessItem; onAction: (op: ProcessActionOp) => void }) {
  const name = typeof item.name === 'string' && item.name.length > 0 ? item.name : '—'
  const cmd = typeof item.cmd === 'string' ? item.cmd : ''
  const purpose = processPurpose(item.name)
  const pid = item.pid ?? '—'
  const reason = actionReason(item)

  const menuItem = (op: ProcessActionOp, destructive = false) => {
    const action = actionOf(op)
    const availability = processActionAvailability(op, item)
    return (
      <DropdownMenuItem
        key={op}
        disabled={!availability.enabled}
        title={availability.enabled ? undefined : availability.reason}
        variant={destructive ? 'destructive' : 'default'}
        onSelect={() => {
          if (availability.enabled) onAction(op)
        }}
      >
        {action.label}
      </DropdownMenuItem>
    )
  }

  return (
    <TableRow className="min-w-0 border-border/60 hover:bg-muted/40 max-[959px]:block max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3.5">
      <TableCell className={cn(CELL, 'max-[959px]:hidden')}>
        <MobileLabel>PID</MobileLabel>
        <span className="mono text-xs text-ink-3" data-process-pid={pid}>{pid}</span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <MobileLabel>名称</MobileLabel>
        <span className={`flex min-w-0 flex-col gap-0.5 max-[959px]:items-end ${MOBILE_VALUE}`}>
          <span className="flex min-w-0 max-w-full items-center gap-1.5">
            <span className="mono min-w-0 truncate text-sm font-medium" data-process-name={name} title={name}>
              {name}
            </span>
            {purpose ? <span className="min-w-0 truncate text-xs text-ink-2">{purpose}</span> : null}
            {reason ? (
              <span
                role="img"
                aria-label={'不可操作：' + reason}
                title={reason}
                className="shrink-0 text-ink-3"
              >
                <LockIcon className="size-3" aria-hidden="true" />
              </span>
            ) : null}
          </span>
          {item.comm && item.comm !== name ? (
            <span className="mono min-w-0 max-w-full truncate text-xs text-ink-3 max-[959px]:hidden" title={item.comm}>
              comm {item.comm}
            </span>
          ) : null}
          <span
            className="mono line-clamp-1 min-w-0 max-w-full break-all text-xs text-ink-3"
            title={cmd || undefined}
          >
            {commandText(cmd)}
          </span>
          {/* 窄屏把五个数值列合成一行 meta，卡片高度可控；桌面仍用独立列。 */}
          <span
            data-slot="process-mobile-meta"
            className="mono w-full text-right text-xs whitespace-normal text-ink-3 min-[960px]:hidden"
          >
            PID {pid} · CPU {formatCpuPercent(item.cpu_percent)} · MEM {formatMemPercent(item.mem_percent)}
            {' · '}RSS {formatBytes(item.rss_bytes)} · 运行时长 {formatRunTime(item.run_time_secs)}
          </span>
        </span>
      </TableCell>
      <TableCell className={cn(CELL, 'max-[959px]:hidden')}>
        <MobileLabel>CPU</MobileLabel>
        <span className={`mono text-right text-xs text-ink-2 tabular-nums ${MOBILE_VALUE}`}>
          {formatCpuPercent(item.cpu_percent)}
        </span>
      </TableCell>
      <TableCell className={cn(CELL, 'max-[959px]:hidden')}>
        <MobileLabel>MEM</MobileLabel>
        <span className={`mono text-right text-xs text-ink-2 tabular-nums ${MOBILE_VALUE}`}>
          {formatMemPercent(item.mem_percent)}
        </span>
      </TableCell>
      <TableCell className={cn(CELL, 'max-[959px]:hidden')}>
        <MobileLabel>RSS</MobileLabel>
        <span className={`mono text-right text-xs text-ink-2 tabular-nums ${MOBILE_VALUE}`}>
          {formatBytes(item.rss_bytes)}
        </span>
      </TableCell>
      <TableCell className={cn(CELL, 'max-[959px]:hidden')}>
        <MobileLabel>运行时长</MobileLabel>
        <span className={`text-right text-xs text-ink-2 ${MOBILE_VALUE}`}>
          {formatRunTime(item.run_time_secs)}
        </span>
      </TableCell>
      <TableCell className={cn(CELL, 'px-2', MOBILE_CELL)}>
        <MobileLabel>操作</MobileLabel>
        <div className="flex min-w-0 flex-col items-end gap-1 max-[959px]:flex-1">
          <div className="hidden min-w-0 justify-end min-[960px]:flex">
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  type="button"
                  size="xs"
                  variant="outline"
                  aria-label={'进程 ' + pid + ' 操作'}
                >
                  操作
                  <ChevronDownIcon className="size-3" data-icon="inline-end" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="min-w-32">
                {menuItem('terminate')}
                {menuItem('renice')}
                <DropdownMenuSeparator />
                {menuItem('kill', true)}
              </DropdownMenuContent>
            </DropdownMenu>
          </div>

          {/* 窄屏保留三按钮网格，触摸目标足够。 */}
          <div
            role="group"
            aria-label={'进程 ' + pid + ' 受控动作'}
            className="grid min-w-0 grid-cols-3 gap-1.5 max-[959px]:w-full min-[960px]:hidden"
          >
            {PROCESS_ACTIONS.map((action) => {
              const availability = processActionAvailability(action.op, item)
              return (
                <Button
                  key={action.op}
                  type="button"
                  size="xs"
                  className="max-[959px]:h-[36px]"
                  variant={action.op === 'kill' ? 'danger' : 'outline'}
                  disabled={!availability.enabled}
                  title={availability.enabled ? undefined : availability.reason}
                  aria-label={action.label + ' PID ' + pid}
                  onClick={() => onAction(action.op)}
                >
                  {action.label}
                </Button>
              )
            })}
          </div>
        </div>
      </TableCell>
    </TableRow>
  )
}

export function ProcessesPanel() {
  const [sort, setSort] = useState<ProcessSort>('cpu')
  const [direction, setDirection] = useState<ProcessSortDirection>('desc')
  const [nameContains, setNameContains] = useState('')
  const [action, setAction] = useState<{ item: ProcessItem; op: ProcessActionOp } | null>(null)
  const query = useProcessList(sort, nameContains)

  function changeSort(next: ProcessSort) {
    setSort(next)
    setDirection(next === 'cpu' || next === 'mem' ? 'desc' : 'asc')
  }

  function toggleSort(column: (typeof SORTABLE_COLUMNS)[number]) {
    if (sort === column.id) {
      setDirection((current) => current === 'asc' ? 'desc' : 'asc')
      return
    }
    setSort(column.id)
    setDirection(column.defaultDirection)
  }

  const data = query.data
  const items = useMemo(
    () => sortProcesses(data?.items, sort, direction),
    [data?.items, sort, direction],
  )
  const needle = normalizeNameContains(nameContains)
  const paged = useClientPage(items, sort + '|' + direction + '|' + needle)
  const total = typeof data?.total_processes === 'number' ? data.total_processes : items.length
  const memoryTotal = totalMemoryBytes(data)
  const narrowed = needle.length > 0
  const countText = data
    ? '共 ' + total + ' 个进程' + (narrowed ? ' · 当前显示 ' + items.length + ' 个' : '')
      + (!narrowed && total > items.length ? ' · 仅显示前 ' + items.length + ' 个' : '')
      + ' · 内存总量 ' + formatBytes(memoryTotal)
    : undefined

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-3">
        <p className="text-sm text-ink-3">受控动作需要当前密码</p>
        <Button
          size="sm"
          variant="outline"
          aria-label="刷新进程列表"
          disabled={query.isFetching && !query.isPending}
          onClick={() => void query.refetch()}
        >
          <RefreshCwIcon data-icon="inline-start" className={query.isFetching && !query.isPending ? 'animate-spin' : undefined} />
          刷新
        </Button>
      </div>

      <Alert>
        <ShieldCheckIcon />
        <AlertTitle>受控动作：只走剧本，受保护进程硬拒绝</AlertTitle>
        <AlertDescription>
          终止 / 强制结束 / 降低优先级都是受控动作：真实执行需要当前密码，PID 与启动时间
          在执行前会从 /proc 重新核对。PID 1、面板自身与祖先、内核线程、SSH、systemd、
          数据库、Web 服务器与容器运行时等受保护进程由后端拒绝。本页没有直接进程写接口，
          也不读取环境变量、进程打开的文件或网络连接。
        </AlertDescription>
      </Alert>

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>进程列表加载失败</AlertTitle>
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
        <ListCard
          title="进程列表"
          meta={countText}
          hint={
            <span className="flex items-center gap-1">
              <LockIcon className="size-3" aria-hidden="true" />
              每 10 秒自动刷新，页面不可见时暂停
            </span>
          }
          toolbar={
            <ListToolbar>
              <div className="relative w-full min-w-[180px] sm:max-w-xs">
                <SearchIcon
                  className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-ink-3"
                  aria-hidden="true"
                />
                <Input
                  aria-label="按名称过滤进程"
                  className="pl-8"
                  placeholder="进程名包含…"
                  maxLength={PROCESS_NAME_MAX}
                  value={nameContains}
                  onChange={(event) => setNameContains(event.target.value)}
                />
              </div>
              <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                <span>排序</span>
                <NativeSelect
                  aria-label="排序方式"
                  className="w-full max-[959px]:h-10"
                  wrapperClassName="w-[112px] shrink-0"
                  value={sort}
                  onChange={(event) => changeSort(normalizeSort(event.target.value))}
                >
                  {PROCESS_SORTS.map((option) => (
                    <option key={option.id} value={option.id}>{option.label}</option>
                  ))}
                </NativeSelect>
              </label>
            </ListToolbar>
          }
        >
          {items.length > 0 ? (
            <>
              <Table
                aria-label="进程列表"
                className="min-w-0 [table-layout:fixed] max-[959px]:block"
              >
                <TableHeader className="max-[959px]:hidden">
                  <TableRow className="hover:bg-transparent">
                    {SORTABLE_COLUMNS.map((column) => (
                      <SortHead
                        key={column.id}
                        column={column}
                        sort={sort}
                        direction={direction}
                        onSort={toggleSort}
                        className={cn(
                          column.id === 'pid' || column.id === 'cpu' || column.id === 'mem' ? 'w-[56px] text-right' : undefined,
                          column.id === 'name' && '[&_button]:justify-start',
                        )}
                      />
                    ))}
                    <TableHead className={cn(HEAD_CELL, 'w-[76px] text-right')}>RSS</TableHead>
                    <TableHead className={cn(HEAD_CELL, 'w-[92px] text-right')}>运行时长</TableHead>
                    <TableHead className={cn(HEAD_CELL, 'w-[72px] px-2')}>操作</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                  {paged.pageItems.map((item, index) => (
                    <ProcessRow
                      key={(item.pid ?? 'pid') + '-' + (item.name ?? '') + '-' + index}
                      item={item}
                      onAction={(op) => setAction({ item, op })}
                    />
                  ))}
                </TableBody>
              </Table>
              <ListPager
                page={paged.page}
                pageCount={paged.pageCount}
                total={paged.total}
                onPageChange={paged.setPage}
              />
            </>
          ) : (
            <EmptyState
              icon={CpuIcon}
              title={narrowed ? '没有匹配的进程' : '没有可显示的进程'}
              body={narrowed
                ? '换个名称子串试试，或清空过滤框。'
                : '进程表里没有返回任何进程。可以点「刷新」重新读取。'}
              className="min-h-52 border-0 bg-transparent whitespace-normal"
            />
          )}
        </ListCard>
      ) : null}

      <ProcessActionDialog
        open={action !== null}
        item={action?.item ?? null}
        op={action?.op ?? null}
        onOpenChange={(open) => { if (!open) setAction(null) }}
        onFinished={() => { void query.refetch() }}
      />
    </div>
  )
}
