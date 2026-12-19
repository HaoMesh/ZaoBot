/* 磁盘与挂载页（M22-05 / 磁盘管理）。
 *
 * - 顶部「未挂载设备」来自 `GET /api/disks/devices`（固定 argv 的 lsblk），
 *   可挂载 part / lvm / crypt；已有挂载点仍用 `GET /api/disks` 的容量与 inode。
 * - 挂载 / 卸载 / 更改挂载点全部走内置剧本（`disk_mount` / `disk_unmount` /
 *   `disk_remount`）：页面直接执行（后端自动只读预检），执行需要当前密码，审计由服务端
 *   统一记录。本页没有格式化 / 分区 / fsck 按钮，也不拼任何 shell 命令。
 * - 搜索、排序与过滤仍在前端完成；接口不接受查询参数。
 * - 版式：桌面是两张列表卡片（未挂载设备 / 挂载点），容量、使用率、inode 各压到
 *   1–2 行；<960 同一份 DOM 收成卡片式行，不横向挤压。
 */

import { useMemo, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { HardDriveIcon, LockIcon, RefreshCwIcon, SearchIcon, SparklesIcon } from 'lucide-react'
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
import { PageHeader } from '@/components/page-header'
import { Meter } from '@/components/overview/meter'
import { RunReportDialog } from '@/components/run-report-dialog'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import {
  blockDeviceTypeLabel,
  DISK_FILTERS,
  DISK_HEALTH_QUERY_KEY,
  DISK_SORTS,
  diskDeviceStatusLabel,
  filterDisks,
  filterUnmountedDevices,
  formatDiskBytes,
  formatDiskPercent,
  formatInodeCount,
  formatInodeCountFull,
  formatMountOptions,
  inodeAvailable,
  inodePercentOf,
  mountActionBlockedReason,
  normalizeFilter,
  normalizeSort,
  pseudoFsNote,
  readOnlyLabel,
  removableLabel,
  searchDisks,
  sortDisks,
  totalMounts,
  usagePercentOf,
  useDiskDevices,
  useDisks,
  type DiskDevice,
  type DiskFilter,
  type DiskItem,
  type DiskSort,
} from '@/lib/disks'
import type { RunRecord } from '@/lib/runs'
import { CleanupDialog } from './cleanup-dialog'
import { DiskMountDialog, DiskRemountDialog, DiskUnmountDialog } from './dialogs'
import { DiskHealthCard } from './health'
import { CELL, HEAD_CELL, MOBILE_CELL } from './table-styles'

function ListSkeleton() {
  return (
    <div className="flex flex-col gap-2 p-3" role="status" aria-label="正在读取磁盘列表">
      {Array.from({ length: 4 }).map((_, index) => (
        <Skeleton key={index} className="h-14 w-full" />
      ))}
    </div>
  )
}

function DiskRow({
  item,
  onUnmount,
  onRemount,
}: {
  item: DiskItem
  onUnmount: (item: DiskItem) => void
  onRemount: (item: DiskItem) => void
}) {
  const mount = String(item.mount ?? '').trim() || '—'
  const device = String(item.device ?? '').trim() || '—'
  const fs = String(item.fs ?? '').trim() || '—'
  const options = String(item.options ?? '')
  const usage = usagePercentOf(item)
  const inodePercent = inodePercentOf(item)
  const removable = removableLabel(item)
  const blocked = mountActionBlockedReason(item)
  const canRemount = !blocked && String(item.device ?? '').trim().startsWith('/dev/')
  const used = formatDiskBytes(item.used_bytes)
  const total = formatDiskBytes(item.total_bytes)
  const available = formatDiskBytes(item.available_bytes)
  const capacityText = used === '—' || total === '—'
    ? '未知'
    : used.replace(/ [A-Za-z]+$/, '') + ' / ' + total

  return (
    <TableRow className="min-w-0 h-[52px] border-border/60 hover:bg-muted/40 max-[959px]:block max-[959px]:h-auto max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3">
      <TableCell className={cn(CELL, MOBILE_CELL, 'max-[959px]:pb-1')}>
        <div className="flex min-w-0 items-center gap-2 max-[959px]:flex-wrap">
          <span className="mono min-w-0 truncate text-sm font-medium max-[959px]:break-all" title={mount}>
            {mount}
          </span>
          <span className="flex shrink-0 flex-wrap items-center gap-1">
            <Badge variant={item.read_only === true ? 'warn' : item.read_only === false ? 'neutral' : 'muted'}>
              {readOnlyLabel(item)}
            </Badge>
            {removable ? <Badge variant="secondary">{removable}</Badge> : null}
          </span>
        </div>
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="mono block min-w-0 truncate text-sm" title={device}>{device}</span>
        <span className="block min-w-0 truncate text-xs text-ink-3">
          <span>文件系统 {fs} · 选项 </span>
          <span
            className="mono max-[959px]:break-all"
            title={options.trim() || undefined}
          >
            {formatMountOptions(options)}
          </span>
        </span>
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'num text-right')}>
        <span className="block text-xs text-ink-2" title={'已用 ' + used + ' / 总量 ' + total}>
          {capacityText}
        </span>
        <span className="block text-xs text-ink-3" title={'可用 ' + available}>可用 {available}</span>
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL)}>
        {usage === null ? (
          <span className="text-xs text-ink-3" title="使用率不可用（未从 statvfs 读到容量）">未知</span>
        ) : (
          <div className="flex min-w-0 items-center gap-2">
            <Meter percent={usage} label={'使用率 ' + mount} className="min-w-0 flex-1" />
            <span className="mono w-[52px] shrink-0 text-right text-xs text-ink-2">
              {formatDiskPercent(usage)}
            </span>
          </div>
        )}
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL)}>
        {inodeAvailable(item) && inodePercent !== null ? (
          <div className="flex min-w-0 flex-col gap-1">
            <div className="flex min-w-0 items-center gap-2">
              <Meter percent={inodePercent} label={'inode 使用率 ' + mount} className="min-w-0 flex-1" />
              <span className="mono w-[52px] shrink-0 text-right text-xs text-ink-2">
                {formatDiskPercent(inodePercent)}
              </span>
            </div>
            <span
              className="mono block min-w-0 whitespace-normal text-right text-xs text-ink-3"
              title={'已用 ' + formatInodeCountFull(item.inodes_used) + ' / 总量 ' + formatInodeCountFull(item.inodes_total)}
            >
              {formatInodeCount(item.inodes_used)} / {formatInodeCount(item.inodes_total)}
            </span>
          </div>
        ) : (
          <span className="text-xs text-ink-3" title="inode 用量不可用">未知</span>
        )}
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'px-2 max-[959px]:pt-2')}>
        <div className="flex flex-col items-stretch gap-1 max-[959px]:flex-row max-[959px]:flex-wrap">
          <Button
            size="xs"
            variant="outline"
            className="max-[959px]:h-[36px]"
            disabled={Boolean(blocked)}
            title={blocked || `卸载 ${mount}（不会格式化或删除数据）`}
            onClick={() => onUnmount(item)}
          >
            卸载
          </Button>
          <Button
            size="xs"
            variant="ghost"
            className="max-[959px]:h-[36px]"
            disabled={!canRemount}
            title={
              blocked
                ? blocked
                : canRemount
                  ? `把 ${device} 从 ${mount} 更改到新的空目录`
                  : '设备路径未知或不是 /dev/ 块设备，无法更改挂载点'
            }
            onClick={() => onRemount(item)}
          >
            更改挂载点
          </Button>
        </div>
      </TableCell>
    </TableRow>
  )
}

function DeviceRow({ device, onMount }: { device: DiskDevice; onMount: (device: DiskDevice) => void }) {
  const name = String(device.name ?? '').trim() || '—'
  const path = String(device.path ?? '').trim() || '—'
  const fstype = String(device.fstype ?? '').trim() || '—'
  const uuid = String(device.uuid ?? '').trim() || '—'
  const size = String(device.size ?? '').trim() || '—'
  const mount = String(device.mountpoint ?? '').trim()
  const unavailable = !path.startsWith('/dev/')

  return (
    <TableRow className="min-w-0 border-border/60 hover:bg-muted/40 max-[959px]:block max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3">
      <TableCell className={cn(CELL, MOBILE_CELL, 'max-[959px]:pb-1')}>
        <div className="flex min-w-0 flex-col gap-1">
          <span className="mono min-w-0 break-all text-sm font-medium">{name}</span>
          <span className="flex flex-wrap items-center gap-1">
            <Badge variant="secondary">{blockDeviceTypeLabel(device.type)}</Badge>
            <Badge variant={device.read_only === true ? 'warn' : 'muted'}>
              {device.read_only === true ? '只读' : device.read_only === false ? '可写' : '只读状态未知'}
            </Badge>
            <Badge variant="muted">{diskDeviceStatusLabel(device)}</Badge>
          </span>
        </div>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="mono block min-w-0 break-all text-xs text-ink-3">{path}</span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="mono block text-xs text-ink-2">{size}</span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="block text-xs text-ink-3">{fstype}</span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="mono block min-w-0 break-all text-xs text-ink-3">{uuid}</span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL)}>
        <span className="block text-xs text-ink-3">{mount || '未挂载'}</span>
      </TableCell>
      <TableCell className={cn(CELL, MOBILE_CELL, 'max-[959px]:pt-2')}>
        <Button
          size="xs"
          variant="outline"
          disabled={unavailable}
          title={unavailable ? '设备路径不是 /dev/ 块设备，无法挂载' : `挂载 ${path} 到空目录`}
          onClick={() => onMount(device)}
        >
          挂载
        </Button>
      </TableCell>
    </TableRow>
  )
}

export function DisksPage() {
  const [search, setSearch] = useState('')
  const [sort, setSort] = useState<DiskSort>('mount')
  const [filter, setFilter] = useState<DiskFilter>('all')
  const [mountDevice, setMountDevice] = useState<DiskDevice | null>(null)
  const [unmountItem, setUnmountItem] = useState<DiskItem | null>(null)
  const [remountItem, setRemountItem] = useState<DiskItem | null>(null)
  const [cleanupOpen, setCleanupOpen] = useState(false)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)
  const queryClient = useQueryClient()
  const query = useDisks()
  const devicesQuery = useDiskDevices()

  const all = useMemo(
    () => (Array.isArray(query.data?.items) ? query.data.items : []),
    [query.data?.items],
  )
  const searched = useMemo(() => searchDisks(all, search), [all, search])
  const filtered = useMemo(() => filterDisks(searched, filter), [searched, filter])
  const items = useMemo(() => sortDisks(filtered, sort), [filtered, sort])
  const total = totalMounts(query.data)
  const skippedNote = pseudoFsNote(query.data?.skipped_pseudo_fs)
  const narrowed = filter !== 'all' || search.trim().length > 0
  const refreshing = (query.isFetching && !query.isPending) || devicesQuery.isFetching
  const unmounted = useMemo(
    () => filterUnmountedDevices(devicesQuery.data?.items),
    [devicesQuery.data?.items],
  )
  const devicesNote = String(devicesQuery.data?.note ?? '').trim()

  const countText = query.data
    ? '共 ' + total + ' 个挂载点' + (narrowed ? ' · 当前显示 ' + items.length + ' 个' : '') + (skippedNote ? ' · ' + skippedNote : '')
    : undefined

  const emptyTitle = narrowed && all.length > 0 ? '没有匹配的挂载点' : '没有可显示的挂载点'
  const emptyBody = narrowed && all.length > 0
    ? '换个搜索词或过滤条件，或切回「全部」。'
    : '没有从系统读到任何带容量的挂载点。伪文件系统（proc / squashfs 等）会被跳过。'

  async function refreshAll() {
    await Promise.all([
      query.refetch(),
      devicesQuery.refetch(),
      queryClient.invalidateQueries({ queryKey: DISK_HEALTH_QUERY_KEY }),
    ])
  }

  async function onChanged() {
    await queryClient.invalidateQueries({ queryKey: ['disks'] })
  }

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="磁盘"
        icon={HardDriveIcon}
        description="查看块设备与挂载点；挂载、卸载、更改挂载点通过内置剧本直接执行，后端自动预检并写入审计。本页不提供格式化、分区或 fsck。"
        actions={
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              variant="outline"
              onClick={() => setCleanupOpen(true)}
            >
              <SparklesIcon data-icon="inline-start" />
              清理垃圾
            </Button>
            <Button
              size="sm"
              variant="outline"
              aria-label="刷新磁盘列表"
              disabled={refreshing}
              onClick={() => void refreshAll()}
            >
              <RefreshCwIcon data-icon="inline-start" className={refreshing ? 'animate-spin' : undefined} />
              刷新
            </Button>
          </div>
        }
      />

      <Alert>
        <LockIcon />
        <AlertTitle>挂载与卸载只走内置剧本</AlertTitle>
        <AlertDescription>
          本页不提供格式化、分区或 fsck，也不拼接任何 shell 命令。挂载 / 卸载 / 更改挂载点会直接执行（后端自动只读预检），
          真实执行需要当前密码并写入审计；写 /etc/fstab 前会先用 findmnt 校验并备份，失败会回滚本次挂载。
          使用率与 inode 读不到时显示「未知」，不会用 0 代替。
        </AlertDescription>
      </Alert>

      <section className="flex min-w-0 flex-col" aria-labelledby="disk-devices-heading">
        <ListCard
          title="未挂载设备"
          titleId="disk-devices-heading"
          meta={devicesQuery.data ? unmounted.length + ' 个' : undefined}
          hint="来自只读 lsblk；只显示可挂载的分区 / LVM 卷 / 加密卷"
        >
          {devicesNote ? (
            <div className="p-3">
              <Alert variant="warning">
                <AlertTitle>设备列表暂不可用</AlertTitle>
                <AlertDescription className="break-words">{devicesNote}</AlertDescription>
              </Alert>
            </div>
          ) : null}

          {devicesQuery.isError && !devicesQuery.data ? (
            <div className="p-3">
              <Alert variant="destructive">
                <AlertTitle>读取设备列表失败</AlertTitle>
                <AlertDescription className="break-words">{errorText(devicesQuery.error)}</AlertDescription>
                <AlertAction>
                  <Button size="xs" variant="outline" onClick={() => void devicesQuery.refetch()}>重试</Button>
                </AlertAction>
              </Alert>
            </div>
          ) : null}

          {devicesQuery.isPending ? (
            <div className="flex flex-col gap-2 p-3">
              {Array.from({ length: 2 }).map((_, index) => (
                <Skeleton key={index} className="h-12 w-full" />
              ))}
            </div>
          ) : null}

          {devicesQuery.data && unmounted.length > 0 ? (
            <Table
              aria-label="未挂载设备列表"
              className="min-w-0 [table-layout:fixed] max-[959px]:block"
            >
              <TableHeader className="max-[959px]:hidden">
                <TableRow className="hover:bg-transparent">
                  <TableHead className={cn(HEAD_CELL, 'w-[18%]')}>设备 / 类型</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[22%]')}>路径</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[8%]')}>大小</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[10%]')}>文件系统</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[20%]')}>UUID</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[10%]')}>挂载点</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[12%]')}>操作</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                {unmounted.map((device, index) => (
                  <DeviceRow key={String(device.path ?? device.name ?? 'device') + '-' + index} device={device} onMount={setMountDevice} />
                ))}
              </TableBody>
            </Table>
          ) : null}

          {devicesQuery.data && devicesNote === '' && unmounted.length === 0 ? (
            <div className="p-3">
              <EmptyState
                icon={HardDriveIcon}
                title="没有检测到未挂载的可挂载块设备。"
                body="分区、LVM 卷或加密卷只有在未挂载时才会出现在这里。"
                className="max-h-40 border-0 bg-transparent py-3"
              />
            </div>
          ) : null}
        </ListCard>
      </section>

      <DiskHealthCard />

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>磁盘列表加载失败</AlertTitle>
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
          title="挂载点"
          meta={countText}
          toolbar={
            <ListToolbar>
              <div className="relative w-full min-w-[180px] sm:max-w-xs">
                <SearchIcon
                  className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-ink-3"
                  aria-hidden="true"
                />
                <Input
                  aria-label="搜索挂载点"
                  className="pl-8"
                  placeholder="搜索挂载点 / 设备 / 文件系统"
                  value={search}
                  onChange={(event) => setSearch(event.target.value)}
                />
              </div>
              <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                <span>过滤</span>
                <NativeSelect
                  aria-label="过滤挂载点"
                  className="w-[112px] max-[959px]:h-10"
                  value={filter}
                  onChange={(event) => setFilter(normalizeFilter(event.target.value))}
                >
                  {DISK_FILTERS.map((option) => (
                    <option key={option.id} value={option.id}>{option.label}</option>
                  ))}
                </NativeSelect>
              </label>
              <label className="flex shrink-0 items-center gap-2 whitespace-nowrap text-xs text-ink-3">
                <span>排序</span>
                <NativeSelect
                  aria-label="排序方式"
                  className="w-[140px] max-[959px]:h-10"
                  value={sort}
                  onChange={(event) => setSort(normalizeSort(event.target.value))}
                >
                  {DISK_SORTS.map((option) => (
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
              aria-label="磁盘挂载列表"
              className="min-w-0 [table-layout:fixed] max-[959px]:block"
            >
              <TableHeader className="max-[959px]:hidden">
                <TableRow className="hover:bg-transparent">
                  <TableHead className={cn(HEAD_CELL, 'w-[17%]')}>挂载点</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[25%]')}>设备 / 文件系统 / 选项</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[17%] text-right')}>容量</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[13%]')}>使用率</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[13%]')}>inode</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[96px] px-2')}>操作</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
                {items.map((item, index) => (
                  <DiskRow
                    key={String(item.mount ?? 'mount') + '-' + index}
                    item={item}
                    onUnmount={setUnmountItem}
                    onRemount={setRemountItem}
                  />
                ))}
              </TableBody>
            </Table>
          ) : (
            <EmptyState
              icon={HardDriveIcon}
              title={emptyTitle}
              body={emptyBody}
              className="min-h-52 border-0 bg-transparent whitespace-normal"
            />
          )}
        </ListCard>
      ) : null}

      <DiskMountDialog
        open={mountDevice !== null}
        device={mountDevice}
        onClose={() => setMountDevice(null)}
        onDone={onChanged}
        onShowReport={setRunReport}
      />
      <DiskUnmountDialog
        open={unmountItem !== null}
        item={unmountItem}
        onClose={() => setUnmountItem(null)}
        onDone={onChanged}
        onShowReport={setRunReport}
      />
      <DiskRemountDialog
        open={remountItem !== null}
        item={remountItem}
        onClose={() => setRemountItem(null)}
        onDone={onChanged}
        onShowReport={setRunReport}
      />
      <CleanupDialog
        open={cleanupOpen}
        onOpenChange={setCleanupOpen}
        onDone={() => void refreshAll()}
        onShowReport={setRunReport}
      />
      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
    </div>
  )
}
