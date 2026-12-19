/* 指标迷你图：保留 F-01 的 CPU/内存 1 小时、30 秒刷新；空数据只有一句话。
 * F-07c：图表模块（Recharts）改为按需加载，数据到达后才拉 charts chunk，
 * 加载间隙用与图表同高的骨架接住。 */

import { Suspense, lazy } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { Skeleton } from '@/components/ui/skeleton'
import type { MetricsResponse } from '@/lib/overview'
import { SectionCard } from './section'

const MetricsCharts = lazy(() =>
  import('@/components/overview/metrics-charts').then((module) => ({ default: module.MetricsCharts })),
)

export function MetricsCard({
  query,
  className,
}: {
  query: UseQueryResult<MetricsResponse>
  className?: string
}) {
  return (
    <SectionCard
      query={query}
      title="指标"
      description="最近 1 小时，每 30 秒一个采样点"
      skeleton={<Skeleton className="h-48 w-full" />}
      className={className}
    >
      {(data) => (
        <Suspense fallback={<Skeleton className="h-48 w-full" />}>
          <MetricsCharts points={Array.isArray(data?.points) ? data.points : []} />
        </Suspense>
      )}
    </SectionCard>
  )
}
