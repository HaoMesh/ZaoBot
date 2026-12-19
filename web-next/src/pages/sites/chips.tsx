/* 被引用域名 chip：证书库与片段页签共用。最多显示 2 个 + 「+N」，title 给全量。 */

import { Badge } from '@/components/ui/badge'

export function DomainChips({ items }: { items?: string[] | null }) {
  const list = Array.isArray(items) ? items.filter((item) => item) : []
  if (!list.length) return <span className="text-ink-3">—</span>
  const shown = list.slice(0, 2)
  const rest = list.length - shown.length
  return (
    <span className="flex min-w-0 flex-wrap items-center gap-1 overflow-hidden" title={list.join('、')}>
      {shown.map((domain) => (
        <Badge key={domain} variant="neutral" className="mono max-w-[10rem] truncate">
          {domain}
        </Badge>
      ))}
      {rest > 0 ? (
        <Badge variant="neutral" className="shrink-0">
          +{rest}
        </Badge>
      ) : null}
    </span>
  )
}
