/* 资源计数：网站 / 容器 / 数据库。数字来自 B-02 的 counts；容器的失败原因与
 * 数据库的说明都原样展示（数据库 note 是后端 DB_NOTE 的原文）。 */

import type { UseQueryResult } from '@tanstack/react-query'
import { Link } from 'react-router'
import {
  ChevronRightIcon,
  ContainerIcon,
  DatabaseIcon,
  GlobeIcon,
} from 'lucide-react'
import { Separator } from '@/components/ui/separator'
import { Skeleton } from '@/components/ui/skeleton'
import type { OverviewResponse } from '@/lib/overview'
import { SectionCard } from './section'

const SKELETON = (
  <div className="flex flex-col gap-3">
    {Array.from({ length: 3 }).map((_, index) => (
      <div key={index} className="flex items-center gap-3">
        <Skeleton className="size-8 rounded-md" />
        <div className="flex flex-1 flex-col gap-1.5">
          <Skeleton className="h-3 w-16" />
          <Skeleton className="h-5 w-24" />
        </div>
      </div>
    ))}
  </div>
)

function CountRow({
  to,
  icon: Icon,
  label,
  value,
  sub,
  note,
}: {
  to: string
  icon: typeof GlobeIcon
  label: string
  value: React.ReactNode
  sub?: React.ReactNode
  note?: string | null
}) {
  return (
    <Link
      to={to}
      className="group flex items-center gap-3 rounded-lg px-1 py-2 no-underline hover:bg-muted focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
    >
      <span className="grid size-8 shrink-0 place-items-center rounded-md bg-muted text-ink-2">
        <Icon className="size-4" aria-hidden="true" />
      </span>
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="text-xs text-ink-3">{label}</span>
        <span className="num text-[20px] leading-tight font-semibold text-ink">{value}</span>
        {sub ? <span className="text-xs text-ink-3">{sub}</span> : null}
        {note ? <span className="text-xs text-ink-3">{note}</span> : null}
      </span>
      <ChevronRightIcon className="ml-auto size-4 shrink-0 text-ink-3 transition-colors group-hover:text-ink-2" aria-hidden="true" />
    </Link>
  )
}

export function CountsCard({ query }: { query: UseQueryResult<OverviewResponse> }) {
  return (
    <SectionCard
      query={query}
      title="资源计数"
      description="点击进入对应页面"
      skeleton={SKELETON}
      contentClassName="gap-0"
    >
      {(data) => {
        const counts = data.counts ?? {}
        const containers = counts.containers
        const db = counts.db_engines
        return (
          <div className="flex flex-col">
            <CountRow
              to="/sites"
              icon={GlobeIcon}
              label="网站"
              value={`${counts.sites ?? 0} 个`}
              sub={`${counts.sites_enabled ?? 0} 个已启用`}
              note={data.notes?.sites}
            />
            <Separator />
            <CountRow
              to="/containers"
              icon={ContainerIcon}
              label="容器"
              value={containers == null ? '暂不可用' : `${containers} 个`}
              sub={containers == null ? null : `${counts.containers_running ?? 0} 个运行中`}
              note={counts.containers_note}
            />
            <Separator />
            <CountRow
              to="/env"
              icon={DatabaseIcon}
              label="数据库"
              value={db == null ? '待探测' : `已识别 ${db} 个`}
              note={counts.db_engines_note}
            />
          </div>
        )
      }}
    </SectionCard>
  )
}