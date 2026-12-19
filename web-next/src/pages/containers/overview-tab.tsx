/* Docker 总览：daemon 状态与版本、容器/镜像/卷/网络计数、docker system df。
 * 只读；不画图表（daemon 不可用时整页已被状态门接管，这里不制造空图）。
 * 计数来自各列表接口，df 只在进总览时用 ?df=1 取一次。 */

import type { UseQueryResult } from '@tanstack/react-query'
import { ContainerIcon, DatabaseZapIcon, HardDriveIcon, LayersIcon, NetworkIcon, PackageIcon, ServerIcon } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { ResourceView } from '@/components/resource-view'
import { StatusLamp } from '@/components/status-lamp'
import {
  containerSummary,
  dfEntries,
  listCount,
  type ContainersListResponse,
  type ContainersStatus,
  type DfEntry,
  type ImageItem,
  type ItemsResponse,
  type NetworkItem,
  type VolumeItem,
} from '@/lib/containers'
import { SectionCard } from './sections'

const DF_COLUMNS: Array<DataColumn<DfEntry>> = [
  {
    key: 'kind',
    title: '类型',
    mono: true,
    truncate: 'mid',
    render: (entry) => entry.kind || null,
    titleValue: (entry) => entry.kind || undefined,
  },
  {
    key: 'total',
    title: '总数',
    num: true,
    render: (entry) => (entry.total_count == null ? null : String(entry.total_count)),
  },
  {
    key: 'active',
    title: '活跃',
    num: true,
    render: (entry) => (entry.active == null ? '—' : String(entry.active)),
  },
  {
    key: 'size',
    title: '大小',
    num: true,
    render: (entry) => entry.size_text || null,
  },
  {
    key: 'reclaimable',
    title: '可回收',
    num: true,
    render: (entry) => entry.reclaimable_text || null,
  },
]

function StatCard({
  title,
  icon: Icon,
  description,
  children,
}: {
  title: string
  icon: typeof ContainerIcon
  description: string
  children: React.ReactNode
}) {
  return (
    <Card size="sm">
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Icon className="size-4 text-ink-3" aria-hidden="true" />
          {title}
        </CardTitle>
        <CardDescription>{description}</CardDescription>
      </CardHeader>
      <CardContent>{children}</CardContent>
    </Card>
  )
}

function CountPair({ label, value }: { label: string; value: number | null }) {
  return (
    <div className="flex items-baseline justify-between gap-2">
      <span className="text-ink-3">{label}</span>
      <span className="num text-lg font-semibold">{value == null ? '—' : value}</span>
    </div>
  )
}

export function OverviewTab({
  status,
  containers,
  images,
  volumes,
  networks,
  onCleanup,
}: {
  status: UseQueryResult<ContainersStatus>
  containers: UseQueryResult<ContainersListResponse>
  images: UseQueryResult<ItemsResponse<ImageItem>>
  volumes: UseQueryResult<ItemsResponse<VolumeItem>>
  networks: UseQueryResult<ItemsResponse<NetworkItem>>
  /** 总览的通用清理：范围不受页签限制，用户自己选。 */
  onCleanup: () => void
}) {
  const summary = containerSummary(containers.data?.items)
  const entries = dfEntries(containers.data?.df)
  const imageCount = listCount(images.data)
  const volumeCount = listCount(volumes.data)
  const networkCount = listCount(networks.data)
  const version = status.data?.version || null

  return (
    <div className="flex flex-col gap-4">
      <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
        <StatCard title="Docker daemon" icon={ServerIcon} description="本机 Docker 服务">
          <div className="flex flex-col gap-1.5">
            <StatusLamp tone={status.data?.daemon ? 'ok' : 'danger'} label={status.data?.daemon ? '运行中' : '不可用'} />
            <span className="text-sm text-ink-3">
              版本 <span className="mono text-ink-2">{version || '—'}</span>
            </span>
          </div>
        </StatCard>

        <StatCard title="容器" icon={ContainerIcon} description="总数 / 运行 / 停止">
          <div className="flex flex-col gap-0.5">
            <CountPair label="总数" value={containers.data ? summary.total : null} />
            <CountPair label="运行中" value={containers.data ? summary.running : null} />
            <CountPair label="已停止" value={containers.data ? summary.stopped : null} />
          </div>
        </StatCard>

        <StatCard title="本地镜像" icon={PackageIcon} description="docker image ls">
          <CountPair label="镜像数" value={imageCount === undefined ? null : imageCount} />
        </StatCard>

        <StatCard title="存储卷" icon={HardDriveIcon} description="docker volume ls">
          <CountPair label="卷数" value={volumeCount === undefined ? null : volumeCount} />
        </StatCard>

        <StatCard title="网络" icon={NetworkIcon} description="docker network ls">
          <CountPair label="网络数" value={networkCount === undefined ? null : networkCount} />
        </StatCard>
      </div>

      <SectionCard
        title="磁盘占用"
        meta="docker system df · 进总览时取一次"
        hint="通用清理：范围可选，默认悬空镜像"
        actions={
          <Button variant="outline" size="sm" onClick={onCleanup}>
            <LayersIcon data-icon="inline-start" />
            清理…
          </Button>
        }
      >
        <ResourceView query={containers} skeleton={
          <div className="flex flex-col gap-2 p-4">
            {Array.from({ length: 4 }).map((_, index) => <Skeleton key={index} className="h-7 w-full" />)}
          </div>
        }>
          {() => (entries.length === 0 ? (
            <div className="p-4">
              <EmptyState
                icon={DatabaseZapIcon}
                title="没有读到磁盘占用"
                body="daemon 可用但 docker system df 没有返回条目；这不影响容器操作。"
              />
            </div>
          ) : (
            <DataTable
              columns={DF_COLUMNS}
              rows={entries}
              rowKey={(entry) => entry.kind}
              empty="没有读到磁盘占用。"
              caption="Docker 磁盘占用"
              minWidth={560}
            />
          ))}
        </ResourceView>
      </SectionCard>

      <div className="flex flex-wrap items-center gap-2 text-xs text-ink-3">
        <Badge variant="neutral">只读</Badge>
        总览只展示 daemon 读数；启停、删除与清理都在对应页签里，并统一走内置剧本。右上「清理…」可一次选择任意范围。
      </div>
    </div>
  )
}