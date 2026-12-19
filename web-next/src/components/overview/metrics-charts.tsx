import { Area, AreaChart, CartesianGrid, XAxis, YAxis } from 'recharts'
import { ChartContainer, ChartTooltip, ChartTooltipContent, type ChartConfig } from '@/components/ui/chart'
import { Empty, EmptyHeader, EmptyTitle } from '@/components/ui/empty'
import type { MetricPoint } from '@/lib/overview'

const CONFIG = {
  cpu: { label: 'CPU', color: 'var(--chart-1)' },
  mem: { label: '内存', color: 'var(--chart-2)' },
} satisfies ChartConfig

function clockOf(ts: number): string {
  const d = new Date(ts * 1000)
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
}

function MiniArea({ points }: { points: MetricPoint[] }) {
  return (
    <ChartContainer config={CONFIG} className="aspect-auto h-32 w-full">
      <AreaChart accessibilityLayer data={points} margin={{ left: 4, right: 8, top: 4, bottom: 0 }}>
        <CartesianGrid vertical={false} />
        <XAxis
          dataKey="ts"
          tickLine={false}
          axisLine={false}
          tickMargin={6}
          minTickGap={32}
          tickFormatter={clockOf}
        />
        <YAxis domain={[0, 100]} hide />
        <ChartTooltip
          cursor={false}
          content={<ChartTooltipContent indicator="line" labelFormatter={(value) => clockOf(Number(value))} />}
        />
        <Area dataKey="cpu" type="monotone" fill="var(--chart-1)" stroke="var(--chart-1)" fillOpacity={0.22} strokeWidth={1.5} />
        <Area dataKey="mem" type="monotone" fill="var(--chart-2)" stroke="var(--chart-2)" fillOpacity={0.16} strokeWidth={1.5} />
      </AreaChart>
    </ChartContainer>
  )
}

export function MetricsCharts({ points }: { points: MetricPoint[] }) {
  if (!points.length) {
    return (
      <Empty className="py-4">
        <EmptyHeader>
          <EmptyTitle>还没有指标数据</EmptyTitle>
        </EmptyHeader>
      </Empty>
    )
  }

  return (
    <div className="@container">
      <div className="grid gap-4 @min-[480px]:grid-cols-2">
        <figure className="flex flex-col gap-1">
          <figcaption className="flex items-center gap-2 text-xs text-ink-3">
            <span className="inline-block size-2 rounded-full bg-primary" aria-hidden="true" />
            CPU
          </figcaption>
          <MiniArea points={points} />
        </figure>
        <figure className="flex flex-col gap-1">
          <figcaption className="flex items-center gap-2 text-xs text-ink-3">
            <span className="inline-block size-2 rounded-full bg-muted-tone" aria-hidden="true" />
            内存
          </figcaption>
          <MiniArea points={points} />
        </figure>
      </div>
    </div>
  )
}