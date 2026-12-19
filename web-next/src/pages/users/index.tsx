/* 用户与权限只读页（M22-06）。
 *
 * - 列表：用户名、UID / GID、主组、shell、家目录、所属组、系统 / 人类、
 *   sudo/wheel 组成员标记、UID 0 与重复用户名 / UID 标记。
 * - 搜索（用户名 / GECOS / 组 / shell / 家目录 / UID）、过滤（全部 / 人类 /
 *   系统 / sudo）、排序（用户名 / UID / GID）全部在前端完成；接口
 *   `GET /api/users` 不接受任何查询参数。
 * - **只读**：本页没有创建 / 删除用户、改密、改组、改 sudoers 按钮，也不发
 *   任何写请求。数据只来自本机 /etc/passwd 与 /etc/group；不读 shadow /
 *   sudoers / authorized_keys / 私钥。sudo/wheel 只表示组成员。
 * - 版式：PageHeader 与总览 / 监控 / 服务共用；搜索与过滤 / 排序放进列表卡片的
 *   工具行。桌面是五列固定比例表格：用户名与 UID/GID 同行、shell / 家目录 /
 *   所属组各一行；<960 同一份 DOM 收成三行卡片，家目录收进详情抽屉。
 */

import { useMemo, useState } from 'react'
import { LockIcon, RefreshCwIcon, SearchIcon, UsersIcon } from 'lucide-react'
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
import { EmptyState } from '@/components/empty-state'
import { ListCard, ListToolbar } from '@/components/list-card'
import { PageHeader } from '@/components/page-header'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import {
  USER_FILTERS,
  USER_SORTS,
  filterUsers,
  formatGroups,
  formatHome,
  formatId,
  formatShell,
  formatUserType,
  homeStatusLabel,
  normalizeFilter,
  normalizeSort,
  searchUsers,
  sortUsers,
  totalUsers,
  useUsers,
  userFlags,
  userName,
  type UserFilter,
  type UserItem,
  type UserSort,
} from '@/lib/users'
import { UserDrawer } from './user-drawer'

const READ_ONLY_TITLE = '只读：不提供创建、删除、改密或改 sudoers'

const HEAD_CELL =
  'h-9 border-b border-border/60 bg-muted/60 px-3.5 py-2 text-xs font-semibold whitespace-nowrap text-ink-2'
const CELL =
  'h-[46px] border-b border-border/60 px-3.5 py-2 align-middle whitespace-nowrap'
const MOBILE_CELL =
  'max-[959px]:h-auto max-[959px]:w-auto max-[959px]:border-0 max-[959px]:p-0 max-[959px]:align-top max-[959px]:whitespace-normal'

function ListSkeleton() {
  return (
    <Card className="gap-0 py-0" role="status" aria-label="正在读取用户列表">
      <div className="flex flex-col gap-2 p-3">
        {Array.from({ length: 5 }).map((_, index) => (
          <Skeleton key={index} className="h-28 w-full" />
        ))}
      </div>
    </Card>
  )
}

/** 家目录状态徽标：目录是常态，不占地方；其余状态用短标签 + 完整 title。 */
function HomeStatusBadge({ item }: { item: UserItem }) {
  const label = homeStatusLabel(item)
  if (label === '目录') return null
  const short = label.startsWith('符号链接')
    ? '符号链接'
    : label.startsWith('未知')
      ? '未知'
      : label
  return (
    <Badge variant="muted" className="max-w-[12ch] shrink-0" title={label}>
      <span className="truncate">{short}</span>
    </Badge>
  )
}

function UserRow({ item, onOpen }: { item: UserItem; onOpen: () => void }) {
  const name = userName(item) || '—'
  const flags = userFlags(item)
  const shell = formatShell(item)
  const home = formatHome(item)
  const groups = formatGroups(item)
  return (
    <TableRow className="min-w-0 h-[46px] border-border/60 hover:bg-muted/40 max-[959px]:grid max-[959px]:h-auto max-[959px]:grid-cols-[minmax(0,1fr)_auto] max-[959px]:items-center max-[959px]:gap-x-3 max-[959px]:gap-y-0.5 max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-2">
      {/* 用户：桌面一行用户名 + UID/GID；窄屏拆成标题行与副行。 */}
      <TableCell className={cn(CELL, 'max-[959px]:contents')}>
        <span className="flex min-w-0 flex-wrap items-baseline gap-x-2 max-[959px]:contents">
          <button
            type="button"
            className="mono inline-block max-w-[18ch] min-w-0 truncate align-baseline text-left text-sm font-medium hover:underline focus-visible:underline max-[959px]:col-start-1 max-[959px]:row-start-1 max-[959px]:block max-[959px]:max-w-full max-[959px]:break-all max-[959px]:whitespace-normal"
            aria-label={'查看用户 ' + name + ' 详情'}
            title={name}
            onClick={onOpen}
          >
            {name}
          </button>
          <span className="mono inline-block min-w-0 align-baseline text-xs whitespace-normal break-words text-ink-3 max-[959px]:col-span-2 max-[959px]:row-start-2 max-[959px]:block">
            UID {formatId(item.uid)} · GID {formatId(item.gid)}
          </span>
        </span>
      </TableCell>

      {/* 类型与标记：只放徽标，允许最多两行。 */}
      <TableCell className={cn(
        CELL,
        MOBILE_CELL,
        'max-[959px]:col-start-2 max-[959px]:row-start-1 max-[959px]:block max-[959px]:max-w-[45%] max-[959px]:justify-self-end',
      )}>
        <span className="flex min-w-0 flex-wrap items-center gap-1 max-[959px]:justify-end">
          <Badge variant={item.is_system === true ? 'muted' : 'neutral'}>
            {formatUserType(item)}
          </Badge>
          {item.sudo_member === true ? <Badge variant="warn">sudo/wheel</Badge> : null}
          {flags.map((flag) => (
            <Badge key={flag} variant={flag === 'UID 0' ? 'danger' : 'warn'}>{flag}</Badge>
          ))}
        </span>
      </TableCell>

      {/* Shell：桌面去 `shell ` 前缀，单行截断；窄屏显示标签并允许断行。 */}
      <TableCell className={cn(
        CELL,
        MOBILE_CELL,
        'max-[959px]:col-span-2 max-[959px]:row-start-3 max-[959px]:block',
      )}>
        <span className="mono block min-w-0 truncate text-xs text-ink-3" title={shell}>
          <span className="hidden max-[959px]:inline">shell </span>
          <span className="max-[959px]:break-all">{shell}</span>
        </span>
      </TableCell>

      {/* 家目录：桌面一行；窄屏移入详情抽屉。 */}
      <TableCell className={cn(CELL, 'max-[959px]:hidden')}>
        <span className="flex min-w-0 items-center gap-2">
          <span className="mono min-w-0 truncate text-xs text-ink-3" title={home}>{home}</span>
          <HomeStatusBadge item={item} />
        </span>
      </TableCell>

      {/* 所属组：桌面一行截断；窄屏隐藏，组信息在用户抽屉里。 */}
      <TableCell className={cn(CELL, 'max-[959px]:hidden')}>
        <span className="block min-w-0 truncate text-xs text-ink-3" title={groups}>
          {groups}
        </span>
      </TableCell>
    </TableRow>
  )
}

export function UsersPage() {
  const [search, setSearch] = useState('')
  const [filter, setFilter] = useState<UserFilter>('all')
  const [sort, setSort] = useState<UserSort>('name')
  const [selected, setSelected] = useState<string | null>(null)
  const query = useUsers()

  const all = useMemo(
    () => (Array.isArray(query.data?.items) ? query.data.items : []),
    [query.data?.items],
  )
  const filtered = useMemo(
    () => filterUsers(searchUsers(all, search), filter),
    [all, search, filter],
  )
  const items = useMemo(() => sortUsers(filtered, sort), [filtered, sort])
  const selectedItem = useMemo(
    () => (selected === null ? null : all.find((item) => userName(item) === selected) ?? null),
    [all, selected],
  )
  const total = totalUsers(query.data)
  const summary = query.data?.summary
  const note = typeof query.data?.note === 'string' ? query.data.note.trim() : ''
  const narrowed = filter !== 'all' || search.trim().length > 0
  const refreshing = query.isFetching && !query.isPending

  const breakdown =
    summary && typeof summary.system === 'number' && typeof summary.human === 'number' && typeof summary.sudo === 'number'
      ? '系统 ' + summary.system + ' · 人类 ' + summary.human + ' · sudo/wheel ' + summary.sudo
      : ''

  const countText = query.data
    ? '共 ' + total + ' 个账户' + (narrowed ? ' · 当前显示 ' + items.length + ' 个' : '') + (breakdown ? ' · ' + breakdown : '')
    : undefined

  const emptyTitle = narrowed && all.length > 0 ? '没有匹配的用户' : '没有可显示的用户'
  const emptyBody = narrowed && all.length > 0
    ? '换个搜索词或过滤条件，或切回「全部」。'
    : '没有从本机 /etc/passwd 读到任何账户；非 Linux 主机或受限容器可能没有该文件。'

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="用户"
        icon={UsersIcon}
        description="本机账户、UID / GID、shell、家目录与组成员关系，只读展示。数据只来自 /etc/passwd 与 /etc/group；sudo/wheel 只表示组成员，不代表完整 sudo 权限。"
        actions={
          <Button
            size="sm"
            variant="outline"
            aria-label="刷新用户列表"
            disabled={refreshing}
            onClick={() => void query.refetch()}
          >
            <RefreshCwIcon data-icon="inline-start" className={refreshing ? 'animate-spin' : undefined} />
            刷新
          </Button>
        }
      />

      <Alert>
        <LockIcon />
        <AlertTitle>{READ_ONLY_TITLE}</AlertTitle>
        <AlertDescription>
          本页只读取本机 /etc/passwd 与 /etc/group，家目录仅做 metadata 判断；不读
          /etc/shadow、/etc/gshadow、/etc/sudoers、authorized_keys 或任何私钥，也不调用
          useradd / usermod / userdel / passwd / chpasswd / getent / id。sudo/wheel 仅表示组成员；
          系统 / 人类按 UID &lt; 1000 或 nologin/false 启发式，仅供参考。只覆盖这两个本地文件：
          NIS / LDAP / SSSD 账户不在列表里，容器中只看到容器自己的账户文件。
        </AlertDescription>
      </Alert>

      {note ? (
        <p className="min-w-0 break-words rounded-md border border-border bg-muted/40 px-2 py-1 text-xs text-ink-3">
          账户附注：{note}
        </p>
      ) : null}

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>用户列表加载失败</AlertTitle>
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
          title="本机账户"
          meta={countText}
          toolbar={
            <ListToolbar>
              <div className="relative w-full min-w-[180px] sm:max-w-xs">
                <SearchIcon
                  className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-ink-3"
                  aria-hidden="true"
                />
                <Input
                  aria-label="搜索用户"
                  className="pl-8"
                  placeholder="用户名 / GECOS / 组 / UID"
                  value={search}
                  onChange={(event) => setSearch(event.target.value)}
                />
              </div>
              <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                <span>过滤</span>
                <NativeSelect
                  aria-label="过滤用户"
                  className="w-[112px] max-[959px]:h-10"
                  value={filter}
                  onChange={(event) => setFilter(normalizeFilter(event.target.value))}
                >
                  {USER_FILTERS.map((option) => (
                    <option key={option.id} value={option.id}>{option.label}</option>
                  ))}
                </NativeSelect>
              </label>
              <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                <span>排序</span>
                <NativeSelect
                  aria-label="排序方式"
                  className="w-[112px] max-[959px]:h-10"
                  value={sort}
                  onChange={(event) => setSort(normalizeSort(event.target.value))}
                >
                  {USER_SORTS.map((option) => (
                    <option key={option.id} value={option.id}>{option.label}</option>
                  ))}
                </NativeSelect>
              </label>
            </ListToolbar>
          }
          footer={
            <p className="flex items-center gap-1 text-xs text-ink-3">
              <LockIcon className="size-3" aria-hidden="true" />
              每 30 秒自动刷新，页面不可见时暂停
            </p>
          }
        >
          {items.length > 0 ? (
            <Table
              aria-label="用户列表"
              className="min-w-0 [table-layout:fixed] max-[959px]:block"
            >
              <TableHeader className="max-[959px]:hidden">
                <TableRow className="hover:bg-transparent">
                  <TableHead className={cn(HEAD_CELL, 'w-[30%]')}>用户</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[14%]')}>类型与标记</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[18%]')}>shell</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[22%]')}>家目录</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[16%]')}>所属组</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                {items.map((item, index) => {
                  const name = userName(item)
                  return (
                    <UserRow
                      key={name + '-' + index}
                      item={item}
                      onOpen={() => setSelected(name)}
                    />
                  )
                })}
              </TableBody>
            </Table>
          ) : (
            <EmptyState
              icon={UsersIcon}
              title={emptyTitle}
              body={emptyBody}
              className="min-h-52 border-0 bg-transparent whitespace-normal"
            />
          )}
        </ListCard>
      ) : null}

      <UserDrawer
        name={selected}
        fallback={selectedItem}
        onClose={() => setSelected(null)}
      />
    </div>
  )
}
