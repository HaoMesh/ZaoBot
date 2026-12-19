/* 最近操作：保留 F-01 的审计表（10 秒轮询）。外壳与其它卡片一致：
 * 标题 / 说明 / 首载骨架 / 首载失败重试 / 刷新失败 warn 都由 SectionCard 提供；
 * 表格贴边，窄屏由 Table 自带容器横向滚动。 */

import type { UseQueryResult } from '@tanstack/react-query'
import { AuditTable } from '@/components/overview/audit-table'
import { Skeleton } from '@/components/ui/skeleton'
import type { AuditResponse } from '@/lib/overview'
import { SectionCard } from './section'

const TABLE_SKELETON = (
  <div className="flex flex-col gap-2 px-4">
    {Array.from({ length: 5 }).map((_, index) => <Skeleton key={index} className="h-7 w-full" />)}
  </div>
)

export function RecentOpsCard({
  query,
  className,
}: {
  query: UseQueryResult<AuditResponse>
  className?: string
}) {
  return (
    <SectionCard
      query={query}
      title="最近操作"
      description="审计日志，10 秒轮询"
      skeleton={TABLE_SKELETON}
      className={className}
      contentClassName="gap-0"
      flush
    >
      {(data) => <AuditTable items={Array.isArray(data?.items) ? data.items : []} />}
    </SectionCard>
  )
}