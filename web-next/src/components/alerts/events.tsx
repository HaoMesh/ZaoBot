/* 最近发送（M19-04）：`GET /api/alerts/events?limit=50` 的后 50 条。
 *
 * 四类事件：触发 / 恢复 / 停用 / 错误；未知 kind 原样显示为 neutral。
 * 值没有 metric 可推断，只按两位小数展示，不臆造 % 或倍。
 * 详情是错误响应片段或发送失败原因：等宽、单行截断，点击展开/收起。 */

import { useState } from 'react'
import { InboxIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import {
  eventKey,
  eventKindInfo,
  eventValueText,
  formatAbsolute,
  relativeTime,
  useAlertEvents,
  type AlertEvent,
} from '@/lib/alerts'

export function EventsSection({ active }: { active: boolean }) {
  const query = useAlertEvents(active)
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set())

  const items = query.data && Array.isArray(query.data.items) ? query.data.items : []

  function toggle(key: string) {
    setExpanded((current) => {
      const next = new Set(current)
      if (next.has(key)) next.delete(key)
      else next.add(key)
      return next
    })
  }

  const columns: Array<DataColumn<AlertEvent>> = [
    {
      key: 'ts',
      title: '时间',
      className: 'w-[104px]',
      render: (event) => (
        <span title={formatAbsolute(event.ts)}>{relativeTime(event.ts)}</span>
      ),
      titleValue: (event) => formatAbsolute(event.ts),
    },
    {
      key: 'rule_name',
      title: '规则',
      flex: 20,
      truncate: 'mid',
      render: (event) => event.rule_name || event.rule_id || '—',
      titleValue: (event) => event.rule_name || event.rule_id || undefined,
    },
    {
      key: 'kind',
      title: '类型',
      className: 'w-[76px]',
      render: (event) => {
        const kind = eventKindInfo(event.kind)
        return <Badge variant={kind.variant}>{kind.label}</Badge>
      },
    },
    {
      key: 'value',
      title: '值',
      num: true,
      className: 'w-[76px]',
      render: (event) => (
        <span className="num text-right">{eventValueText(event.value)}</span>
      ),
    },
    {
      key: 'detail',
      title: '详情',
      flex: 45,
      render: (event) => {
        const key = event.id !== null && event.id !== undefined
          ? 'e-' + String(event.id)
          : [event.ts, event.rule_id || '', event.kind, event.value ?? '', event.detail || ''].join('|')
        const isOpen = expanded.has(key)
        if (!event.detail) return <span className="text-ink-3">—</span>
        return (
          <button
            type="button"
            aria-expanded={isOpen}
            aria-label={(isOpen ? '收起' : '展开') + '详情'}
            data-expanded={isOpen ? 'true' : 'false'}
            title={isOpen ? undefined : event.detail}
            className={cn(
              'mono block max-w-[36ch] truncate text-left text-xs leading-tight text-ink-2',
              'hover:text-ink focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary',
              isOpen && 'max-w-[min(52ch,60vw)] whitespace-pre-wrap break-all',
            )}
            onClick={() => toggle(key)}
          >
            {event.detail}
          </button>
        )
      },
      titleValue: (event) => event.detail || undefined,
    },
  ]

  if (query.isPending && !query.data) {
    return (
      <Card className="gap-0 py-0">
        <div className="flex min-h-10 flex-wrap items-baseline gap-2 border-b px-4 py-2">
          <h2>最近发送</h2>
          <span className="text-xs text-ink-3">正在读取…</span>
        </div>
        <div className="flex flex-col gap-2 p-4" role="status" aria-label="正在读取发送记录">
          <Skeleton className="h-5 w-40" />
          <Skeleton className="h-9 w-full" />
          <Skeleton className="h-9 w-full" />
        </div>
      </Card>
    )
  }

  if (query.isError && !query.data) {
    return (
      <Alert variant="destructive">
        <AlertTitle>读取发送记录失败</AlertTitle>
        <AlertDescription>{errorText(query.error)}</AlertDescription>
        <AlertAction>
          <Button size="sm" variant="outline" onClick={() => void query.refetch()}>重试</Button>
        </AlertAction>
      </Alert>
    )
  }

  return (
    <div className="flex flex-col gap-3">
      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的记录</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
        </Alert>
      ) : null}

      <Card className="gap-0 py-0">
        <div className="flex min-h-10 flex-wrap items-center justify-between gap-x-3 gap-y-1 border-b px-4 py-2">
          <div className="flex min-w-0 items-baseline gap-2">
            <h2>最近发送</h2>
            <span className="text-xs text-ink-3">共 {items.length} 条</span>
          </div>
          <span className="text-xs text-ink-3">
            最近 50 条；保留 90 天。触发、恢复、停用与发送失败都记录在这里。
          </span>
        </div>
        <DataTable
          columns={columns}
          rows={items}
          rowKey={(event, index) => eventKey(event, index)}
          minWidth={items.length ? 620 : undefined}
          caption="最近发送记录"
          empty={
            <EmptyState
              icon={InboxIcon}
              title="还没有发送记录"
              body="触发、恢复、停用与发送失败都会记录在这里。"
              className="border-0 bg-transparent whitespace-normal"
            />
          }
          refreshing={query.isFetching && Boolean(query.data)}
        />
      </Card>
    </div>
  )
}