import { cn } from '@/lib/utils'

/** v1 Meter 的 v2 实现：宽度用 CSSOM，颜色只用语义 token。 */
export function Meter({
  percent,
  label,
  className,
}: {
  percent: number
  label: string
  className?: string
}) {
  const clamped = Math.max(0, Math.min(100, Number.isFinite(percent) ? percent : 0))
  const tone = percent > 90 ? 'bg-danger' : percent > 75 ? 'bg-warn' : 'bg-primary'
  return (
    <div
      role="progressbar"
      aria-valuenow={Math.round(clamped)}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-label={label}
      className={cn('h-1.5 w-full overflow-hidden rounded-full bg-muted', className)}
    >
      <div
        className={cn('h-full rounded-full transition-all duration-500 ease-out', tone)}
        style={{ width: `${clamped}%` }}
      />
    </div>
  )
}