/* 首页区块的公共外壳：每块都有独立的三态（首载骨架 / 首载失败重试 / 刷新失败
 * 保留旧值并给 warn）。聚合接口自己把拿不到的块降级为 null + notes，外壳不
 * 替它编造数值。 */

import type { ReactNode } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'

export function LoadError({
  query,
  title = '加载失败',
  className,
}: {
  query: UseQueryResult<unknown>
  title?: string
  className?: string
}) {
  return (
    <Alert variant="destructive" className={className}>
      <AlertTitle>{title}</AlertTitle>
      <AlertDescription>{errorText(query.error)}</AlertDescription>
      <AlertAction>
        <Button size="xs" variant="outline" onClick={() => void query.refetch()}>
          重试
        </Button>
      </AlertAction>
    </Alert>
  )
}

/** 刷新失败但还有旧数据：保留内容，只在上方提示。 */
export function StaleNotice({
  query,
  className,
}: {
  query: UseQueryResult<unknown>
  className?: string
}) {
  if (!query.isError || query.data === undefined) return null
  return (
    <Alert variant="warning" className={className}>
      <AlertTitle>刷新失败，显示的是上次的数据</AlertTitle>
      <AlertDescription>{errorText(query.error)}</AlertDescription>
      <AlertAction>
        <Button size="xs" variant="outline" onClick={() => void query.refetch()}>
          重试
        </Button>
      </AlertAction>
    </Alert>
  )
}

/** 卡片内的空态：与指标页等「一句话」空态同一副样子，不画多余图形。 */
export function EmptyHint({ children, className }: { children: ReactNode; className?: string }) {
  return <p className={cn('py-6 text-center text-sm text-ink-3', className)}>{children}</p>
}

/** 单块降级（聚合响应里这一项是 null）：把后端 notes 的原因原样展示。 */
export function UnavailableBlock({
  query,
  note,
  title = '这项读数暂不可用',
}: {
  query: UseQueryResult<unknown>
  note?: string | null
  title?: string
}) {
  return (
    <Alert variant="warning">
      <AlertTitle>{title}</AlertTitle>
      <AlertDescription>{note || '后端没有给出原因'}</AlertDescription>
      <AlertAction>
        <Button size="xs" variant="outline" onClick={() => void query.refetch()}>
          重试
        </Button>
      </AlertAction>
    </Alert>
  )
}

export function SectionCard<T>({
  query,
  title,
  description,
  action,
  skeleton,
  className,
  contentClassName,
  flush = false,
  children,
}: {
  query: UseQueryResult<T>
  title: ReactNode
  description?: ReactNode
  action?: ReactNode
  skeleton?: ReactNode
  className?: string
  contentClassName?: string
  /** 表格类卡片：内容贴边（表格自己处理横向滚动），状态提示仍留内边距。 */
  flush?: boolean
  children: (data: T) => ReactNode
}) {
  const initial = query.data === undefined && query.isPending
  const failed = query.data === undefined && query.isError
  const data = query.data as T | undefined

  return (
    <Card className={cn('h-full', className)}>
      <CardHeader>
        <CardTitle>{title}</CardTitle>
        {description ? <CardDescription>{description}</CardDescription> : null}
        {action ? <CardAction>{action}</CardAction> : null}
      </CardHeader>
      <CardContent
        className={cn('flex flex-1 flex-col gap-3', flush && 'px-0', contentClassName)}
      >
        {initial ? (skeleton ?? <Skeleton className="h-24 w-full" />) : null}
        {failed ? <LoadError query={query} className={flush ? 'mx-4' : undefined} /> : null}
        {!initial && !failed && data !== undefined ? children(data) : null}
        <StaleNotice query={query} className={flush ? 'mx-4' : undefined} />
      </CardContent>
    </Card>
  )
}