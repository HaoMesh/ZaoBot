import { Empty, EmptyHeader, EmptyTitle } from '@/components/ui/empty'
import { Meter } from './meter'
import type { diskRows } from '@/lib/overview'

export function DiskList({ disks }: { disks: ReturnType<typeof diskRows> }) {
  if (!disks.length) {
    return (
      <Empty className="py-4">
        <EmptyHeader>
          <EmptyTitle>未检测到磁盘</EmptyTitle>
        </EmptyHeader>
      </Empty>
    )
  }

  return (
    <ul className="flex flex-col">
      {disks.map((disk, index) => (
        <li
          key={`${disk.mount}-${index}`}
          className="grid grid-cols-[minmax(0,1fr)_auto] gap-x-4 gap-y-1 border-t border-border py-3 first:border-t-0 first:pt-0 last:pb-0 max-[639px]:grid-cols-1"
        >
          <div className="flex min-w-0 flex-wrap items-baseline gap-2">
            <span className="font-semibold break-words">{disk.mount}</span>
            <span className="flex flex-wrap gap-2 text-xs text-ink-3">
              <span>{disk.fs}</span>
              <span className="mono">{disk.name}</span>
            </span>
          </div>
          <div className="flex gap-3 text-xs text-ink-2 max-[639px]:justify-between">
            <span className="num">{disk.usedTotal}</span>
            <span className="num">{disk.percentText}</span>
          </div>
          <Meter percent={disk.percent} label={`${disk.mount} 占用`} className="col-span-full" />
        </li>
      ))}
    </ul>
  )
}