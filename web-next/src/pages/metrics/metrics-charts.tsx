/* 监控页的两张图（shadcn Chart = Recharts 封装）。
 *
 * - 主图：CPU 平均（Area）+ CPU 峰值（虚线）+ 内存（Area，已用/总量）+ 磁盘（Line）。
 *   颜色只用 --chart-1/2/3；不出现红绿。
 * - 负载图：三条线同色（--chart-1），靠线宽、透明度、虚线区分；纵轴上限由
 *   `loadTop` 计算且最低为 1（全 0 不画成 0–0）。
 * - 图例是自绘的 flex-wrap 行：Recharts 自带 Legend 在 375 下会竖排。
 * - 每个图都有 aria-label 与 sr-only 的 figcaption；数值另有读数带（文字）。
 */

import { useId } from 'react'
import {
  Area,
  CartesianGrid,
  ComposedChart,
  Line,
  LineChart,
  XAxis,
  YAxis,
} from 'recharts'
import {
  ChartContainer,
  ChartTooltip,
  type ChartConfig,
} from '@/components/ui/chart'
import {
  clock,
  formatLoadTick,
  loadTicks,
  loadTop,
  percentText,
  type LoadRow,
  type MainRow,
} from '@/lib/metrics'

const MAIN_CONFIG = {
  cpu: { label: 'CPU 平均', color: 'var(--chart-1)' },
  cpu_max: { label: 'CPU 峰值', color: 'var(--chart-1)' },
  mem: { label: '内存', color: 'var(--chart-2)' },
  disk: { label: '磁盘', color: 'var(--chart-3)' },
} satisfies ChartConfig

const LOAD_CONFIG = {
  load1: { label: '1 分钟', color: 'var(--chart-1)' },
  load5: { label: '5 分钟', color: 'var(--chart-1)' },
  load15: { label: '15 分钟', color: 'var(--chart-1)' },
} satisfies ChartConfig

const AXIS_MARGIN = { left: 0, right: 12, top: 8, bottom: 0 }

/**
 * 三条时间刻度落在 1/6、1/2、5/6 处。Recharts 在数值轴上自动挑刻度会让
 * 7 天只剩一个（数据很少时更糟）；显式给刻度，并把首尾往里收，避免标签
 * 被图的左右边缘裁掉。
 */
function axisTicks(domain?: [number, number]): number[] | undefined {
  if (!domain || domain[1] <= domain[0]) return undefined
  const span = domain[1] - domain[0]
  return [domain[0] + span / 6, domain[0] + span / 2, domain[0] + (span * 5) / 6].map((value) => Math.round(value))
}

/** 悬停读数用两位小数；刻度用 formatLoadTick（≥10 取整）。 */
function formatLoadValue(value: unknown): string {
  const number = Number(value)
  return Number.isFinite(number) ? number.toFixed(2) : '—'
}

const MAIN_STYLES: Record<string, string> = {
  'CPU 平均': 'var(--chart-1)',
  'CPU 峰值': 'var(--chart-1)',
  '内存（已用 / 总量）': 'var(--chart-2)',
  '磁盘': 'var(--chart-3)',
}

interface ReadoutItem {
  name?: string
  value?: unknown
  type?: string
  color?: string
  payload?: { ts?: number }
}

/**
 * 悬停读数。ChartTooltipContent 在数值 X 轴下把系列名当作 label 交给
 * labelFormatter，拿不到时间戳；这里用 Recharts 交给 content 的 payload
 * 直接取 `payload[0].payload.ts`，保证时间与数值一起出现。
 * 外观与 ChartTooltipContent 保持一致（边框、底色、tabular-nums）。
 */
function ChartReadout({
  active,
  payload,
  format,
  styles,
  order,
}: {
  active?: boolean
  payload?: ReadoutItem[]
  format: (value: unknown) => string
  styles: Record<string, string>
  order?: string[]
}) {
  if (!active || !payload || payload.length === 0) return null
  const rows = payload.filter((item) => item.type !== 'none')
  if (rows.length === 0) return null
  const time = rows[0].payload && rows[0].payload.ts
  const ordered = order
    ? [...rows].sort((a, b) => order.indexOf(String(a.name)) - order.indexOf(String(b.name)))
    : rows

  return (
    <div className="grid min-w-36 gap-1.5 rounded-lg border border-border/50 bg-background px-2.5 py-1.5 text-xs shadow-xl">
      <div className="font-medium">{clock(time, true)}</div>
      <div className="grid gap-1.5">
        {ordered.map((item, index) => (
          <div key={index} className="flex w-full items-center justify-between gap-3">
            <span className="flex items-center gap-1.5 text-muted-foreground">
              <span
                className="h-2.5 w-2.5 shrink-0 rounded-[2px]"
                style={{ backgroundColor: styles[String(item.name)] ?? item.color }}
                aria-hidden="true"
              />
              {item.name}
            </span>
            <span className="font-mono font-medium text-foreground tabular-nums">{format(item.value)}</span>
          </div>
        ))}
      </div>
    </div>
  )
}

interface LegendItem {
  key: string
  label: string
  color: string
  width: number
  opacity?: number
  dashed?: boolean
}

function Legend({ items, label }: { items: LegendItem[]; label: string }) {
  return (
    <ul className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-ink-3" aria-label={label}>
      {items.map((item) => (
        <li key={item.key} className="flex items-center gap-1.5">
          <svg width="18" height="6" viewBox="0 0 18 6" aria-hidden="true" className="shrink-0">
            <line
              x1="1"
              y1="3"
              x2="17"
              y2="3"
              stroke={item.color}
              strokeWidth={item.width}
              strokeOpacity={item.opacity ?? 1}
              strokeDasharray={item.dashed ? '4 3' : undefined}
              strokeLinecap="round"
            />
          </svg>
          <span className="whitespace-nowrap">{item.label}</span>
        </li>
      ))}
    </ul>
  )
}

export function MainChart({
  rows,
  summary,
  coverage,
  withDate,
  xDomain,
}: {
  rows: MainRow[]
  summary: string
  coverage: string
  withDate: boolean
  xDomain?: [number, number]
}) {
  const captionId = useId()
  const describe = coverage ? `${summary}。${coverage}` : summary
  const domain = xDomain ?? (['dataMin', 'dataMax'] as const)
  /* 宽范围 + 新实例常常只有 1~2 个桶：没有点就没有线，用圆点把真实数据露出来。 */
  const sparse = rows.length <= 2
  const xTicks = axisTicks(xDomain)

  return (
    <figure className="flex min-w-0 flex-col gap-2" aria-labelledby={captionId}>
      <figcaption id={captionId} className="sr-only">
        {describe}
      </figcaption>
      <ChartContainer
        config={MAIN_CONFIG}
        role="img"
        aria-label={describe}
        className="aspect-auto h-[240px] w-full min-w-0"
      >
        <ComposedChart accessibilityLayer data={rows} margin={AXIS_MARGIN}>
          <CartesianGrid vertical={false} />
          <XAxis
            dataKey="ts"
            type="number"
            scale="time"
            domain={domain as [number | string, number | string]}
            tickLine={false}
            axisLine={false}
            tickMargin={6}
            ticks={xTicks}
            minTickGap={48}
            tickFormatter={(value) => clock(value, withDate)}
          />
          <YAxis
            domain={[0, 100]}
            ticks={[0, 25, 50, 75, 100]}
            tickLine={false}
            axisLine={false}
            width={34}
            tickMargin={4}
            tickFormatter={(value) => `${value}%`}
          />
          <ChartTooltip
            cursor={false}
            content={<ChartReadout format={percentText} styles={MAIN_STYLES} />}
          />
          <Area
            dataKey="cpu"
            name="CPU 平均"
            type="monotone"
            fill="var(--chart-1)"
            stroke="var(--chart-1)"
            fillOpacity={0.16}
            strokeWidth={1.6}
            dot={sparse}
            isAnimationActive={false}
          />
          <Line
            dataKey="cpu_max"
            name="CPU 峰值"
            type="monotone"
            stroke="var(--chart-1)"
            strokeWidth={1}
            strokeDasharray="4 4"
            dot={sparse}
            isAnimationActive={false}
          />
          <Area
            dataKey="mem"
            name="内存（已用 / 总量）"
            type="monotone"
            fill="var(--chart-2)"
            stroke="var(--chart-2)"
            fillOpacity={0.1}
            strokeWidth={1.6}
            dot={sparse}
            isAnimationActive={false}
          />
          <Line
            dataKey="disk"
            name="磁盘"
            type="monotone"
            stroke="var(--chart-3)"
            strokeWidth={1.6}
            dot={sparse}
            isAnimationActive={false}
          />
        </ComposedChart>
      </ChartContainer>
      <Legend
        label="资源占用图例"
        items={[
          { key: 'cpu', label: 'CPU 平均', color: 'var(--chart-1)', width: 2 },
          { key: 'cpu_max', label: 'CPU 峰值', color: 'var(--chart-1)', width: 1, dashed: true },
          { key: 'mem', label: '内存（已用 / 总量）', color: 'var(--chart-2)', width: 2 },
          { key: 'disk', label: '磁盘', color: 'var(--chart-3)', width: 2 },
        ]}
      />
    </figure>
  )
}

export function LoadChart({
  rows,
  summary,
  coverage,
  withDate,
  xDomain,
}: {
  rows: LoadRow[]
  summary: string
  coverage: string
  withDate: boolean
  xDomain?: [number, number]
}) {
  const captionId = useId()
  const describe = coverage ? `${summary}。${coverage}` : summary
  const domain = xDomain ?? (['dataMin', 'dataMax'] as const)
  const top = loadTop({ points: rows })
  const ticks = loadTicks({ points: rows })
  const sparse = rows.length <= 2
  const xTicks = axisTicks(xDomain)

  return (
    <figure className="flex min-w-0 flex-col gap-2" aria-labelledby={captionId}>
      <figcaption id={captionId} className="sr-only">
        {describe}
      </figcaption>
      <ChartContainer
        config={LOAD_CONFIG}
        role="img"
        aria-label={describe}
        className="aspect-auto h-[170px] w-full min-w-0"
      >
        <LineChart accessibilityLayer data={rows} margin={{ left: 0, right: 12, top: 8, bottom: 0 }}>
          <CartesianGrid vertical={false} />
          <XAxis
            dataKey="ts"
            type="number"
            scale="time"
            domain={domain as [number | string, number | string]}
            tickLine={false}
            axisLine={false}
            tickMargin={6}
            ticks={xTicks}
            minTickGap={48}
            tickFormatter={(value) => clock(value, withDate)}
          />
          <YAxis
            domain={[0, top]}
            ticks={ticks}
            tickLine={false}
            axisLine={false}
            width={38}
            tickMargin={4}
            tickFormatter={(value) => formatLoadTick(value)}
          />
          <ChartTooltip
            cursor={false}
            content={
              <ChartReadout
                format={formatLoadValue}
                styles={{ '1 分钟': 'var(--chart-1)', '5 分钟': 'var(--chart-1)', '15 分钟': 'var(--chart-1)' }}
                order={['1 分钟', '5 分钟', '15 分钟']}
              />
            }
          />
          {/* 先画 15 分钟、再 5 分钟、最后 1 分钟：最吵的线压在最上面。 */}
          <Line
            dataKey="load15"
            name="15 分钟"
            type="monotone"
            stroke="var(--chart-1)"
            strokeWidth={1}
            strokeOpacity={0.75}
            strokeDasharray="4 3"
            dot={sparse}
            isAnimationActive={false}
          />
          <Line
            dataKey="load5"
            name="5 分钟"
            type="monotone"
            stroke="var(--chart-1)"
            strokeWidth={1.5}
            strokeOpacity={0.9}
            dot={sparse}
            isAnimationActive={false}
          />
          <Line
            dataKey="load1"
            name="1 分钟"
            type="monotone"
            stroke="var(--chart-1)"
            strokeWidth={2.25}
            dot={sparse}
            isAnimationActive={false}
          />
        </LineChart>
      </ChartContainer>
      <Legend
        label="负载图例"
        items={[
          { key: 'load1', label: '1 分钟', color: 'var(--chart-1)', width: 2.25 },
          { key: 'load5', label: '5 分钟', color: 'var(--chart-1)', width: 1.5, opacity: 0.9 },
          { key: 'load15', label: '15 分钟', color: 'var(--chart-1)', width: 1, opacity: 0.75, dashed: true },
        ]}
      />
    </figure>
  )
}