/* 磁盘健康卡片（C25-02）：只读展示 `GET /disks/health`。
 *
 * - 有 smartctl：设备 / 型号、健康徽标、温度、通电小时、ATA 坏扇区或 NVMe 已用 / 媒体错误；
 * - 没有 smartctl：Warning 提示安装命令（纯文本，可复制），设备仍列出、健康标记为未知；
 * - 不提供自检、修复或安装按钮，也不拼接任何 shell 命令。
 * - <960：每盘三组（设备/型号 + 健康；温度 + 通电；SMART + 说明），不横向溢出。
 */

import { HardDriveIcon, LockIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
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
import { ListCard } from '@/components/list-card'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import {
  diskHealthLabel,
  diskHealthTone,
  formatDiskTemperature,
  formatPowerOnHours,
  normalizeDiskHealth,
  smartHealthSummary,
  useDiskHealth,
  type DiskHealthDevice,
} from '@/lib/disks'
import { CELL, HEAD_CELL, MOBILE_CELL } from './table-styles'

function HealthSkeleton() {
  return (
    <div className="flex flex-col gap-2 p-3" role="status" aria-label="正在读取磁盘健康">
      {Array.from({ length: 3 }).map((_, index) => (
        <Skeleton key={index} className="h-12 w-full" />
      ))}
    </div>
  )
}

function HealthRow({ device, suppressNote }: { device: DiskHealthDevice; suppressNote?: boolean }) {
  const health = normalizeDiskHealth(device.health)
  const path = String(device.path ?? '').trim()
  const name = String(device.name ?? '').trim() || path || '—'
  const model = String(device.model ?? '').trim()
  const note = String(device.note ?? '').trim()

  return (
    <TableRow className="min-w-0 border-border/60 hover:bg-muted/40 max-[959px]:grid max-[959px]:grid-cols-2 max-[959px]:gap-x-3 max-[959px]:gap-y-1 max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3">
      <TableCell className={cn(CELL, MOBILE_CELL, 'min-w-0')}>
        <span
          className="mono block min-w-0 truncate text-sm font-medium"
          title={path || undefined}
        >
          {name}
        </span>
        {model ? (
          <span className="block min-w-0 truncate text-xs text-ink-3" title={model}>
            {model}
          </span>
        ) : null}
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'min-w-0')}>
        <Badge variant={diskHealthTone(health)} title={note || undefined}>
          {diskHealthLabel(health)}
        </Badge>
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'min-w-0')}>
        <span className="mono block text-sm text-ink-2">{formatDiskTemperature(device.temperature_c)}</span>
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'min-w-0')}>
        <span className="mono block text-sm text-ink-2">{formatPowerOnHours(device.power_on_hours)}</span>
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'min-w-0 max-[959px]:col-span-2')}>
        <span className="mono block min-w-0 whitespace-normal break-words text-xs text-ink-2">
          {smartHealthSummary(device)}
        </span>
        {note && !suppressNote ? (
          <span className="mt-0.5 hidden min-w-0 whitespace-normal break-words text-xs text-ink-3 max-[959px]:block">
            {note}
          </span>
        ) : null}
      </TableCell>
    </TableRow>
  )
}

export function DiskHealthCard() {
  const query = useDiskHealth()
  const data = query.data
  const devices = Array.isArray(data?.devices) ? data.devices : []
  const unavailable = data?.available === false
  const topNote = String(data?.note ?? '').trim()
  // available=false 可能是缺 smartctl，也可能是 lsblk 失败；只有 note 提到
  // smartmontools 时才给安装命令，避免把「枚举失败」误导成「没装工具」。
  const mentionsSmartmontools = (value: unknown) =>
    String(value ?? '').toLowerCase().includes('smartmontools')
  const missingSmartctl =
    mentionsSmartmontools(topNote) || devices.some((device) => mentionsSmartmontools(device?.note))

  return (
    <section className="flex min-w-0 flex-col" aria-labelledby="disk-health-heading">
      <ListCard
        title="磁盘健康"
        titleId="disk-health-heading"
        meta={data ? devices.length + ' 块' : undefined}
        hint={data?.truncated ? '仅检查前 8 块' : undefined}
        footer={
          <p className="flex items-center gap-1 text-xs text-ink-3">
            <LockIcon className="size-3" aria-hidden="true" />
            只读；不执行自检、不写盘，也不会自动安装工具
          </p>
        }
      >
        {unavailable ? (
          <div className="p-3">
            <Alert variant="warning">
              <AlertTitle>{missingSmartctl ? 'SMART 工具不可用' : '磁盘健康不可用'}</AlertTitle>
              <AlertDescription className="break-words">
                {missingSmartctl ? (
                  <p>
                    未安装 smartmontools 时，可在主机上执行{' '}
                    <code className="mono rounded-sm bg-muted/70 px-1 py-0.5 select-all">
                      apt install smartmontools
                    </code>{' '}
                    后刷新。
                  </p>
                ) : topNote ? (
                  <p>{topNote}</p>
                ) : null}
                {devices.length > 0 ? (
                  <p>下方设备的健康状态为「未知」，不代表健康；只读接口不会安装工具或执行自检。</p>
                ) : null}
              </AlertDescription>
            </Alert>
          </div>
        ) : topNote ? (
          <p className="border-b border-border/60 px-4 py-2 text-xs whitespace-normal break-words text-ink-3">
            {topNote}
          </p>
        ) : null}

        {query.isError && !data ? (
          <div className="p-3">
            <Alert variant="destructive">
              <AlertTitle>磁盘健康读取失败</AlertTitle>
              <AlertDescription className="break-words">{errorText(query.error)}</AlertDescription>
              <AlertAction>
                <Button size="xs" variant="outline" onClick={() => void query.refetch()}>
                  重试
                </Button>
              </AlertAction>
            </Alert>
          </div>
        ) : null}

        {query.isError && data ? (
          <div className="p-3">
            <Alert variant="warning">
              <AlertTitle>刷新失败，显示的是上次读取的结果</AlertTitle>
              <AlertDescription className="break-words">{errorText(query.error)}</AlertDescription>
              <AlertAction>
                <Button size="xs" variant="outline" onClick={() => void query.refetch()}>
                  重试
                </Button>
              </AlertAction>
            </Alert>
          </div>
        ) : null}

        {query.isPending ? <HealthSkeleton /> : null}

        {data && devices.length > 0 ? (
          <Table
            aria-label="磁盘健康列表"
            className="min-w-0 [table-layout:fixed] max-[959px]:block"
          >
            <TableHeader className="max-[959px]:hidden">
              <TableRow className="hover:bg-transparent">
                <TableHead className={cn(HEAD_CELL, 'w-[26%]')}>设备</TableHead>
                <TableHead className={cn(HEAD_CELL, 'w-[14%]')}>健康</TableHead>
                <TableHead className={cn(HEAD_CELL, 'w-[12%]')}>温度</TableHead>
                <TableHead className={cn(HEAD_CELL, 'w-[14%]')}>通电</TableHead>
                <TableHead className={cn(HEAD_CELL, 'w-[34%]')}>SMART</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2 max-[959px]:[&_tr:last-child]:border">
              {devices.map((device, index) => (
                <HealthRow
                  key={String(device.path ?? device.name ?? 'disk') + '-' + index}
                  device={device}
                  suppressNote={missingSmartctl}
                />
              ))}
            </TableBody>
          </Table>
        ) : null}

        {data && devices.length === 0 && !unavailable ? (
          <div className="p-3">
            <EmptyState
              icon={HardDriveIcon}
              title="没有可检查的整盘"
              body="SMART 只检查整盘（disk）；分区、LVM 卷与加密卷不在检查范围内。"
              className="max-h-40 border-0 bg-transparent py-3"
            />
          </div>
        ) : null}
      </ListCard>
    </section>
  )
}
