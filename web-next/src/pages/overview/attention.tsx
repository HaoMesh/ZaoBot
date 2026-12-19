/* 总览「需要处理」：后端聚合的服务/证书/备份/模型/磁盘事实。
 *
 * 不在这里发额外请求；attention 为旧后端缺失时整卡不渲染，避免老接口被误报成
 * 「一切正常」。空数组显示正向空态，未知 severity 按提示处理。 */

import { Link } from 'react-router'
import { AlertTriangleIcon, ArrowRightIcon, CheckCircle2Icon } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import type { AttentionItem, OverviewResponse } from '@/lib/overview'

function severityOf(item: AttentionItem): 'danger' | 'warn' {
  return item.severity === 'danger' ? 'danger' : 'warn'
}

function safeHref(item: AttentionItem): string | null {
  const href = typeof item.href === 'string' ? item.href : ''
  if (!href.startsWith('/') || href.startsWith('//') || href.includes('\\')) return null
  // 浏览器把反斜杠当斜杠：`/\evil.com` 会解析成协议相对地址。按 origin 再判一次。
  try {
    const url = new URL(href, window.location.origin)
    return url.origin === window.location.origin ? url.pathname + url.search + url.hash : null
  } catch {
    return null
  }
}

export function AttentionCard({ overview }: { overview?: OverviewResponse }) {
  const items = overview?.attention
  if (!Array.isArray(items)) return null
  return (
    <Card className="gap-0 py-0" data-testid="overview-attention">
      <CardHeader className="border-b p-4">
        <CardTitle className="flex flex-wrap items-center gap-2">
          <AlertTriangleIcon className="size-4 text-warn" aria-hidden="true" />
          需要处理
          {items.length > 0 ? <Badge variant="warn">{items.length} 项</Badge> : null}
        </CardTitle>
      </CardHeader>
      <CardContent className={items.length ? 'divide-y divide-border p-0' : 'p-4'}>
        {items.length === 0 ? (
          <div className="flex items-center gap-2 text-sm text-ink-2">
            <CheckCircle2Icon className="size-4 text-ok" aria-hidden="true" />
            没有需要处理的事项。纳管组件、systemd 失败单元、证书、备份、模型与磁盘检查正常。
          </div>
        ) : (
          items.map((item, index) => {
            const href = safeHref(item)
            const row = (
              <div className="flex min-w-0 items-start gap-3 p-3">
                <Badge variant={severityOf(item) === 'danger' ? 'danger' : 'warn'} className="mt-0.5 shrink-0">
                  {severityOf(item) === 'danger' ? '高危' : '注意'}
                </Badge>
                <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <span className="min-w-0 break-words text-sm font-medium">{item.title || '未命名事项'}</span>
                  {item.detail ? (
                    <span className="min-w-0 break-words text-xs text-ink-3">{item.detail}</span>
                  ) : null}
                </div>
                {href ? <ArrowRightIcon className="mt-1 size-4 shrink-0 text-ink-3" aria-hidden="true" /> : null}
              </div>
            )
            if (!href) return <div key={item.id || index}>{row}</div>
            return (
              <Link
                key={item.id || index}
                to={href}
                className="block text-foreground no-underline transition-colors hover:bg-muted/60 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
              >
                {row}
              </Link>
            )
          })
        )}
      </CardContent>
    </Card>
  )
}
