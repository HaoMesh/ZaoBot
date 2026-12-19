/* 站点日志（M16-05）：访问 / 错误两类日志的末 200 行。
 *
 * 只读文本，不跟踪；切换 kind 重新请求（queryKey 带 kind），刷新按钮强制 refetch。
 * 清空要输入域名；成功后重新拉取，空文本显示「日志为空」。轮转大小非 0 显示 Badge。 */

import { useState } from 'react'
import { Loader2Icon, RefreshCwIcon, Trash2Icon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { useConfirm } from '@/components/confirm-dialog'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import { errorText } from '@/lib/sites'
import {
  LOG_EMPTY_TEXT,
  LOG_KIND_LABELS,
  formatBytes,
  useSiteLogs,
  type LogKind,
} from '@/lib/site-ext'
import { cn } from '@/lib/utils'

export interface DetailLogsProps {
  domain: string
}

export function DetailLogs({ domain }: DetailLogsProps) {
  const { api } = useServices()
  const { confirm, dialog } = useConfirm()
  const [kind, setKind] = useState<LogKind>('access')
  const [clearing, setClearing] = useState(false)
  const logs = useSiteLogs(domain, kind, true)
  const data = logs.data
  const text = data && typeof data.text === 'string' ? data.text : ''
  const size = data ? Number(data.size) || 0 : 0
  const rotated = data ? Number(data.rotated_size) || 0 : 0
  const refreshing = logs.isFetching && Boolean(data)

  async function clear() {
    const confirmed = await confirm({
      tone: 'danger',
      title: '清空' + LOG_KIND_LABELS[kind],
      body: '会直接截断文件，不能恢复。请输入域名确认。',
      requireText: domain,
      confirmLabel: '清空',
    })
    if (!confirmed) return
    setClearing(true)
    try {
      await api.post('/sites/' + encodeURIComponent(domain) + '/logs/clear', {
        kind,
        confirm: domain,
      })
      toast.success('日志已清空')
      await logs.refetch()
    } catch (caught) {
      toast.error('清空失败：' + errorText(caught))
    } finally {
      setClearing(false)
    }
  }

  return (
    <Card className="gap-0 py-0">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <div className="inline-flex items-center rounded-lg bg-muted p-[3px]" role="group" aria-label="日志类型">
            {(['access', 'error'] as LogKind[]).map((item) => (
              <Button
                key={item}
                size="sm"
                variant={kind === item ? 'default' : 'ghost'}
                aria-pressed={kind === item}
                className={cn(
                  'h-[26px] rounded-md px-2.5 max-[959px]:h-[34px]',
                  kind !== item && 'text-ink-2 hover:bg-transparent',
                )}
                onClick={() => setKind(item)}
              >
                {LOG_KIND_LABELS[item]}
              </Button>
            ))}
          </div>
          <Button
            variant="outline"
            size="sm"
            disabled={refreshing}
            onClick={() => void logs.refetch()}
          >
            {refreshing ? (
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
            ) : (
              <RefreshCwIcon data-icon="inline-start" />
            )}
            刷新
          </Button>
          <Button variant="outline" size="sm" disabled={clearing || !data} onClick={() => void clear()}>
            <Trash2Icon data-icon="inline-start" />
            清空…
          </Button>
        </div>
        <div className="flex min-w-0 items-center gap-2 text-xs text-ink-3">
          <span className="num">{formatBytes(size)}</span>
          {rotated > 0 ? <Badge variant="neutral">已轮转 {formatBytes(rotated)}</Badge> : null}
          <span>最近 200 行</span>
        </div>
      </div>

      {logs.isError && !data ? (
        <div className="p-4">
          <Alert variant="destructive">
            <AlertTitle>日志读取失败</AlertTitle>
            <AlertDescription>{errorText(logs.error)}</AlertDescription>
          </Alert>
        </div>
      ) : null}

      {!data && logs.isPending ? (
        <div className="p-4"><Skeleton className="h-64 w-full" /></div>
      ) : (
        <pre
          aria-label={LOG_KIND_LABELS[kind]}
          className="m-0 max-h-[60vh] overflow-auto p-4 font-mono text-xs whitespace-pre-wrap break-words"
        >
          {text ? text : LOG_EMPTY_TEXT}
        </pre>
      )}

      {dialog}
    </Card>
  )
}
