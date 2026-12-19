/* 顶部读数：负载 / CPU / 内存 / 磁盘。窄屏两列，≥1024 四列一行。
 * 主机读数走独立的 `/system/info` 5 秒轮询；旧后端或轻量接口不可用时回退
 * 到 `/overview` 的同一份快照，不把降级数据伪装成实时值。
 * 单位来自 B-02：内存 MB、磁盘 GB、CPU 百分比。 */

import type { ReactNode } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import {
  CpuIcon,
  GaugeIcon,
  HardDriveIcon,
  MemoryStickIcon,
  type LucideIcon,
} from 'lucide-react'
import { Meter } from '@/components/overview/meter'
import { Skeleton } from '@/components/ui/skeleton'
import {
  cpuReading,
  dateTime,
  finiteLoad,
  liveReadouts,
  mbText,
  sortedDisks,
  type LiveReadouts,
  type OverviewResponse,
  type SystemInfo,
} from '@/lib/overview'
import { EmptyHint, SectionCard, UnavailableBlock } from './section'

type ReadoutData = LiveReadouts & { notes?: OverviewResponse['notes'] }

const SKELETON = (
  <div className="flex flex-1 flex-col gap-2">
    <Skeleton className="h-7 w-24" />
    <Skeleton className="h-1.5 w-full" />
    <Skeleton className="h-3 w-20" />
  </div>
)

/** sysinfo 初始化失败时两个计数字段同时为 0；此时不能把降级快照当实时读数。 */
function usableLiveInfo(info?: SystemInfo | null): info is SystemInfo {
  return Boolean(info && Number(info.cpu_count) > 0 && Number(info.mem_total) > 0)
}

function sampledTime(info?: { sampled_at?: number } | null): { text: string; full: string } | null {
  const ts = Number(info?.sampled_at)
  if (!Number.isFinite(ts) || ts <= 0) return null
  const full = dateTime(ts)
  return { text: full.slice(11), full }
}

/** 读数卡标题：图标 + 名称，与资源计数/服务状态卡的信息层级保持一致。 */
function ReadoutTitle({ icon: Icon, children }: { icon: LucideIcon; children: ReactNode }) {
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <Icon className="size-4 shrink-0 text-ink-3" aria-hidden="true" />
      <span className="min-w-0 truncate">{children}</span>
    </span>
  )
}

function ReadoutCard({
  query,
  label,
  icon,
  block,
  render,
}: {
  query: UseQueryResult<ReadoutData>
  label: string
  icon: LucideIcon
  block: 'load' | 'cpu' | 'memory' | 'disk'
  render: (data: ReadoutData) => React.ReactNode
}) {
  return (
    <SectionCard
      query={query}
      title={<ReadoutTitle icon={icon}>{label}</ReadoutTitle>}
      skeleton={SKELETON}
      className="zaobot-card-interactive"
      contentClassName="gap-2"
    >
      {(data) => {
        if (data[block] == null) {
          return <UnavailableBlock query={query} note={data.notes?.[block]} />
        }
        return render(data)
      }}
    </SectionCard>
  )
}

function LoadReadout({ data }: { data: ReadoutData }) {
  const load = data.load
  return (
    <div className="flex h-full flex-col gap-2">
      <div className="flex flex-col gap-1">
        <span className="num text-[26px] leading-none font-bold">{finiteLoad(load?.one).toFixed(2)}</span>
        <p className="text-xs text-ink-3">1 分钟平均</p>
      </div>
      <p className="mt-auto flex flex-wrap gap-x-3 gap-y-0.5 text-xs text-ink-3">
        <span>5 分钟 <span className="num text-ink-2">{finiteLoad(load?.five).toFixed(2)}</span></span>
        <span>15 分钟 <span className="num text-ink-2">{finiteLoad(load?.fifteen).toFixed(2)}</span></span>
      </p>
    </div>
  )
}

function CpuReadout({ data }: { data: ReadoutData }) {
  const cpu = data.cpu
  const percent = finiteLoad(cpu?.usage_percent)
  return (
    <div className="flex h-full flex-col gap-2">
      <div className="flex flex-col gap-2">
        <span className="num text-[26px] leading-none font-bold">
          {cpuReading(percent)}
          <span className="ml-0.5 text-xs font-normal text-ink-3">%</span>
        </span>
        <Meter percent={percent} label="CPU 使用率" />
      </div>
      <p className="mt-auto text-xs text-ink-3">
        {cpu?.cores == null ? '—' : `${cpu.cores} 核`}
      </p>
    </div>
  )
}

function MemoryReadout({ data }: { data: ReadoutData }) {
  const memory = data.memory
  const used = finiteLoad(memory?.used)
  const total = finiteLoad(memory?.total)
  const percent = total > 0 ? Math.min(100, (used / total) * 100) : 0
  const swapTotal = finiteLoad(memory?.swap_total)
  return (
    <div className="flex h-full flex-col gap-2">
      <div className="flex flex-col gap-2">
        <span className="num text-[26px] leading-none font-bold">{mbText(used)}</span>
        <Meter percent={percent} label="内存使用率" />
      </div>
      <p className="mt-auto text-xs text-ink-3">
        总量 <span className="num">{mbText(total)}</span>
        <span className="mx-1 text-border" aria-hidden="true">·</span>
        {swapTotal > 0 ? (
          <>交换 <span className="num">{mbText(memory?.swap_used)}</span></>
        ) : (
          '无交换分区'
        )}
      </p>
    </div>
  )
}

function DiskReadout({ data }: { data: ReadoutData }) {
  const disks = sortedDisks(data.disk)
  if (!disks.length) {
    return <EmptyHint className="py-2">未检测到磁盘</EmptyHint>
  }
  const [root, ...others] = disks
  return (
    <div className="flex h-full flex-col gap-2">
      <div className="flex flex-col gap-2">
        <span className="num text-[26px] leading-none font-bold">{root.usedText}</span>
        <Meter percent={root.percent} label={`${root.mount} 占用`} />
        <p className="flex flex-wrap gap-x-2 gap-y-0.5 text-xs text-ink-3">
          <span className="min-w-0 truncate" title={`${root.mount} · ${root.fs}`}>{root.mount}</span>
          <span>总量 <span className="num">{root.totalText}</span></span>
          <span className="num">{root.percentText}</span>
        </p>
      </div>
      {others.length ? (
        <ul className="mt-auto flex flex-col gap-1 border-t border-border pt-2">
          {others.map((disk) => (
            <li key={`${disk.mount}-${disk.fs}`} className="flex flex-wrap items-baseline justify-between gap-x-2 text-xs">
              <span className="min-w-0 truncate text-ink-2" title={`${disk.mount} · ${disk.fs}`}>{disk.mount}</span>
              <span className="num shrink-0 text-ink-3">
                {disk.usedText} / {disk.totalText} · {disk.percentText}
              </span>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  )
}

export function ReadoutGrid({
  query: overviewQuery,
  liveQuery,
}: {
  query: UseQueryResult<OverviewResponse>
  liveQuery: UseQueryResult<SystemInfo>
}) {
  const liveInfo = liveQuery.data
  const liveUsable = usableLiveInfo(liveInfo)
  const hasOverview = overviewQuery.data !== undefined
  const useLive = liveUsable || !hasOverview
  const source = useLive ? liveQuery : overviewQuery

  let data: ReadoutData | undefined
  if (liveUsable) {
    data = { ...liveReadouts(liveInfo), notes: overviewQuery.data?.notes }
  } else if (hasOverview) {
    data = overviewQuery.data
  } else if (liveQuery.data !== undefined) {
    // 轻量接口返回降级快照、聚合接口也还没数据：明确显示不可用，不展示 0。
    const note = '主机指标暂不可用'
    data = {
      load: null,
      cpu: null,
      memory: null,
      disk: null,
      notes: { load: note, cpu: note, memory: note, disk: note },
    }
  }

  // SectionCard 需要同一份 data 与查询状态；保留 source 的 isPending/isError/refetch。
  const query = { ...source, data } as unknown as UseQueryResult<ReadoutData>
  const liveSample = sampledTime(liveQuery.data)
  const overviewSample = sampledTime(overviewQuery.data?.host)
  const sample = liveUsable ? liveSample : overviewSample
  const sampleSuffix = sample ? ` · 采样于 ${sample.text}` : ''
  const freshness = liveUsable
    ? `5 秒轮询${sampleSuffix}`
    : hasOverview
      ? `轻量读数不可用，显示总览快照${sampleSuffix}`
      : '实时读数暂不可用'

  return (
    <div className="flex min-w-0 flex-col gap-2">
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 text-xs text-ink-3">
        <span title={sample?.full}>{freshness}</span>
        <span>负载为 1 / 5 / 15 分钟平均值</span>
      </div>
      <div className="grid grid-cols-2 items-stretch gap-4 min-[1024px]:grid-cols-4">
        <ReadoutCard
          query={query}
          label="负载"
          icon={GaugeIcon}
          block="load"
          render={(data) => <LoadReadout data={data} />}
        />
        <ReadoutCard
          query={query}
          label="CPU"
          icon={CpuIcon}
          block="cpu"
          render={(data) => <CpuReadout data={data} />}
        />
        <ReadoutCard
          query={query}
          label="内存"
          icon={MemoryStickIcon}
          block="memory"
          render={(data) => <MemoryReadout data={data} />}
        />
        <ReadoutCard
          query={query}
          label="磁盘"
          icon={HardDriveIcon}
          block="disk"
          render={(data) => <DiskReadout data={data} />}
        />
      </div>
    </div>
  )
}
