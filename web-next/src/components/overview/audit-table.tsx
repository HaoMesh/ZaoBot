import { Badge } from '@/components/ui/badge'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { actionInfo, auditTime, dash, type AuditItem } from '@/lib/overview'

function toneVariant(tone: ReturnType<typeof actionInfo>['tone']) {
  return tone === 'bad' ? 'danger' : tone
}

function Truncated({ value, mono }: { value: unknown; mono?: boolean }) {
  const text = dash(value)
  return (
    <span className={mono ? 'mono block truncate' : 'block truncate'} title={text === '—' ? undefined : text}>
      {text}
    </span>
  )
}

/** 概览的审计表：只展示、不跳转；桌面不横向滚动，窄屏容器内部滚动。 */
export function AuditTable({ items }: { items: AuditItem[] }) {
  return (
    <Table className="table-fixed min-w-[560px]">
      <TableHeader>
        <TableRow className="bg-muted hover:bg-muted">
          <TableHead className="sticky left-0 z-10 h-9 w-[96px] bg-muted px-3 text-xs font-normal text-ink-3">时间</TableHead>
          <TableHead className="h-9 w-[92px] px-3 text-xs font-normal text-ink-3">用户</TableHead>
          <TableHead className="h-9 w-[128px] px-3 text-xs font-normal text-ink-3">来源</TableHead>
          <TableHead className="h-9 w-[88px] px-3 text-xs font-normal text-ink-3">动作</TableHead>
          <TableHead className="h-9 px-3 text-xs font-normal text-ink-3">详情</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {items.length === 0 ? (
          <TableRow className="hover:bg-transparent">
            <TableCell colSpan={5} className="h-16 text-center text-ink-3">暂无记录</TableCell>
          </TableRow>
        ) : (
          items.map((entry, index) => {
            const info = actionInfo(entry.action ?? '')
            return (
              <TableRow key={index} className="hover:bg-transparent">
                <TableCell className="sticky left-0 z-10 h-10 bg-card px-3 py-1.5">
                  <span className="num block truncate" title={auditTime(entry.ts)}>{auditTime(entry.ts)}</span>
                </TableCell>
                <TableCell className="h-10 px-3 py-1.5"><Truncated value={entry.username} /></TableCell>
                <TableCell className="h-10 px-3 py-1.5"><Truncated value={entry.ip} mono /></TableCell>
                <TableCell className="h-10 px-3 py-1.5">
                  <Badge variant={toneVariant(info.tone)}>{info.label}</Badge>
                </TableCell>
                <TableCell className="h-10 px-3 py-1.5"><Truncated value={entry.detail} /></TableCell>
              </TableRow>
            )
          })
        )}
      </TableBody>
    </Table>
  )
}