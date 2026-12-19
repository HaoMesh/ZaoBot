/* 上下文卡片：显示当前页面与手动挂载的对象（最多 2 个），
 * 用 shadcn HoverCard + Progress 呈现，不伪造 token 用量。
 * 输入框内的紧凑形态只显示数量，完整页面名在 HoverCard 里。 */

import { LayersIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { HoverCard, HoverCardContent, HoverCardTrigger } from '@/components/ui/hover-card'
import { Progress } from '@/components/ui/progress'
import { Separator } from '@/components/ui/separator'
import { defaultSelectionLabel, MAX_CONTEXT_SELECTIONS, useContextSelections } from '@/lib/context'
import { useAgentState } from '@/lib/agent/store'

export function AgentContextCard({ compact = false }: { compact?: boolean }) {
  const selections = useContextSelections()
  const state = useAgentState()
  const count = selections.length
  const label = state.page ? `上下文 · ${state.page}` : '上下文'

  return (
    <HoverCard openDelay={120} closeDelay={80}>
      <HoverCardTrigger asChild>
        <Button
          type="button"
          variant={compact ? 'ghost' : 'outline'}
          size="sm"
          className={compact
            ? 'gap-1 rounded-full px-2 text-xs text-ink-2'
            : 'gap-1.5 text-xs'}
          aria-label={`上下文 ${count}/${MAX_CONTEXT_SELECTIONS}`}
          title={label}
        >
          <LayersIcon data-icon="inline-start" />
          {compact ? null : <span className="max-w-[9rem] truncate">{label}</span>}
          <span className="text-ink-3">{count}/{MAX_CONTEXT_SELECTIONS}</span>
        </Button>
      </HoverCardTrigger>
      <HoverCardContent align="end" side={compact ? 'top' : 'bottom'} className="w-72">
        <div className="flex flex-col gap-2">
          <div className="flex items-center justify-between gap-2">
            <h3 className="text-sm font-semibold">本次对话上下文</h3>
            <span className="text-xs text-ink-3">{count}/{MAX_CONTEXT_SELECTIONS}</span>
          </div>
          <p className="text-xs leading-relaxed text-ink-3">
            当前页面会随请求发送；手动挂载的站点、运行、提案或容器最多 {MAX_CONTEXT_SELECTIONS} 个。
          </p>
          <Progress value={(count / MAX_CONTEXT_SELECTIONS) * 100} aria-label="上下文对象数量" />
          <Separator />
          <div className="flex flex-col gap-1 text-sm">
            <span className="text-ink-3">当前页面</span>
            <span className="break-words">{state.page || '未标记页面'}</span>
          </div>
          <div className="flex flex-col gap-1 text-sm">
            <span className="text-ink-3">挂载对象</span>
            {count ? (
              <ul className="flex flex-col gap-1">
                {selections.map((selection) => (
                  <li key={selection.kind + ':' + selection.id} className="min-w-0 break-words">
                    {selection.label || defaultSelectionLabel(selection)}
                  </li>
                ))}
              </ul>
            ) : (
              <span className="text-ink-3">没有手动挂载的对象</span>
            )}
          </div>
        </div>
      </HoverCardContent>
    </HoverCard>
  )
}
