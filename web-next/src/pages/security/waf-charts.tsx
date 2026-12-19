/* WAF 总览的两张图（shadcn Chart = Recharts 封装）。
 *
 * - 24 小时趋势：固定 24 根柱，末尾是当前小时；无记录也画 24 个 0 槽，
 *   不把「今天没有攻击」画成一张空图。
 * - 攻击类型分布：按规则的水平条；空数据只有一句话。
 * - 图与 sr-only figcaption 都写清总量/峰值；颜色只用 --chart-1。 */

import { useId } from 'react'
import { Bar, BarChart, CartesianGrid, LabelList, XAxis, YAxis } from 'recharts'
import {
  ChartContainer,
  ChartTooltip,
  type ChartConfig,
} from '@/components/ui/chart'
import { wafRuleDist, wafTrendRows, type WafStats } from '@/lib/waf'

const TREND_CONFIG = {
  count: { label: '拦截次数', color: 'var(--chart-1)' },
} satisfies ChartConfig

const DIST_CONFIG = {
  count: { label: '拦截次数', color: 'var(--chart-1)' },
} satisfies ChartConfig

interface TrendTooltipProps {
  active?: boolean
  payload?: Array<{ payload?: { label?: string; count?: number } }>
}

function TrendTooltip({ active, payload }: TrendTooltipProps) {
  const row = active && payload && payload.length ? payload[0].payload : null
  if (!row) return null
  return (
    <div className="grid gap-1 rounded-lg border border-border/50 bg-background px-2.5 py-1.5 text-xs shadow-xl">
      <div className="font-medium">{row.label || '—'}</div>
      <div className="flex items-center justify-between gap-3">
        <span className="flex items-center gap-1.5 text-muted-foreground">
          <span className="size-2.5 rounded-[2px]" style={{ backgroundColor: 'var(--chart-1)' }} aria-hidden="true" />
          拦截次数
        </span>
        <span className="mono font-medium tabular-nums">{row.count ?? 0}</span>
      </div>
    </div>
  )
}

interface DistTooltipProps {
  active?: boolean
  payload?: Array<{ payload?: { label?: string; count?: number } }>
}

function DistTooltip({ active, payload }: DistTooltipProps) {
  const row = active && payload && payload.length ? payload[0].payload : null
  if (!row) return null
  return (
    <div className="grid gap-1 rounded-lg border border-border/50 bg-background px-2.5 py-1.5 text-xs shadow-xl">
      <div className="font-medium">{row.label || '—'}</div>
      <div className="flex items-center justify-between gap-3">
        <span className="flex items-center gap-1.5 text-muted-foreground">
          <span className="size-2.5 rounded-[2px]" style={{ backgroundColor: 'var(--chart-1)' }} aria-hidden="true" />
          拦截次数
        </span>
        <span className="mono font-medium tabular-nums">{row.count ?? 0}</span>
      </div>
    </div>
  )
}

export function WafTrendChart({ stats }: { stats: WafStats | null | undefined }) {
  const captionId = useId()
  const rows = wafTrendRows(stats)
  const total = rows.reduce((sum, row) => sum + row.count, 0)
  const peak = rows.reduce((best, row) => (row.count > best ? row.count : best), 0)
  const describe = '24 小时拦截趋势：共 ' + total + ' 次，峰值 ' + peak + ' 次'

  return (
    <figure className="flex min-w-0 flex-col gap-2" aria-labelledby={captionId}>
      <figcaption id={captionId} className="sr-only">{describe}</figcaption>
      <ChartContainer
        config={TREND_CONFIG}
        role="img"
        aria-label={describe}
        className="aspect-auto h-[190px] w-full min-w-0"
      >
        <BarChart accessibilityLayer data={rows} margin={{ left: 0, right: 8, top: 8, bottom: 0 }} barCategoryGap={2}>
          <CartesianGrid vertical={false} />
          <XAxis
            dataKey="short"
            tickLine={false}
            axisLine={false}
            tickMargin={6}
            interval={5}
            minTickGap={18}
            tick={{ fontSize: 10 }}
          />
          <YAxis
            width={30}
            domain={[0, peak > 0 ? peak : 1]}
            allowDecimals={false}
            tickLine={false}
            axisLine={false}
            tickMargin={4}
            tick={{ fontSize: 10 }}
          />
          <ChartTooltip cursor={false} content={<TrendTooltip />} />
          <Bar
            dataKey="count"
            name="拦截次数"
            fill="var(--chart-1)"
            radius={[2, 2, 0, 0]}
            isAnimationActive={false}
          />
        </BarChart>
      </ChartContainer>
    </figure>
  )
}

export function WafDistributionChart({ stats }: { stats: WafStats | null | undefined }) {
  const captionId = useId()
  const rows = wafRuleDist(stats)
  if (rows.length === 0) {
    return <p className="text-sm text-ink-3">还没有拦截记录。</p>
  }
  const describe = '攻击类型分布：' + rows.map((row) => row.label + ' ' + row.count + ' 次').join('、')
  const top = rows.reduce((best, row) => (row.count > best ? row.count : best), 0)

  return (
    <figure className="flex min-w-0 flex-col gap-2" aria-labelledby={captionId}>
      <figcaption id={captionId} className="sr-only">{describe}</figcaption>
      <ChartContainer
        config={DIST_CONFIG}
        role="img"
        aria-label={describe}
        className="aspect-auto h-[190px] w-full min-w-0"
      >
        <BarChart
          accessibilityLayer
          data={rows}
          layout="vertical"
          margin={{ left: 0, right: 28, top: 4, bottom: 0 }}
        >
          <CartesianGrid horizontal={false} />
          <XAxis type="number" domain={[0, top > 0 ? top : 1]} hide />
          <YAxis
            type="category"
            dataKey="label"
            width={88}
            tickLine={false}
            axisLine={false}
            tickMargin={4}
            tick={{ fontSize: 11 }}
          />
          <ChartTooltip cursor={false} content={<DistTooltip />} />
          <Bar
            dataKey="count"
            name="拦截次数"
            fill="var(--chart-1)"
            radius={[0, 2, 2, 0]}
            barSize={14}
            isAnimationActive={false}
          >
            <LabelList
              dataKey="count"
              position="right"
              className="fill-foreground text-[10px] tabular-nums"
            />
          </Bar>
        </BarChart>
      </ChartContainer>
    </figure>
  )
}