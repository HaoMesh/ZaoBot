/* Bot 栏（Dock）：与整页共享 lib/agent/store 的单例。
 *
 * ≥1280：三栏里的一列，宽度可拖（280~480，默认 380，记住在 localStorage）；
 * 960~1279：右侧抽屉（Esc / 遮罩关闭）；
 * <960：默认收起，从右下角的「A」按钮唤起；有进行中的回答时灯亮。
 *
 * 收起不等于停：流在 store 里继续，重新展开仍能看到后续事件。
 * 整页 /agent 时外壳不渲染本栏（由 app-shell 判断）。 */

import { useEffect } from 'react'
import { BotIcon, XIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@/components/ui/sheet'
import { useMediaQuery } from '@/hooks/use-media-query'
import { cn } from '@/lib/utils'
import { useAgentState, useAgentStore } from '@/lib/agent/store'
import { AgentChat } from './agent-chat'

function BusyLamp({ busy }: { busy: boolean }) {
  return (
    <span
      className={cn('dock-strip__lamp size-2 rounded-full', busy ? 'is-lit bg-ok' : 'bg-line-strong')}
      data-busy={busy ? 'true' : 'false'}
      aria-hidden="true"
    />
  )
}

export function AgentDock({ focusRef }: { focusRef?: React.Ref<HTMLDivElement> }) {
  const store = useAgentStore()
  const state = useAgentState()
  const wide = useMediaQuery('(min-width: 1280px)')
  const open = state.open
  const busy = Boolean(state.chat.busy)

  useEffect(() => {
    if (open) {
      void store.checkModels({ force: true })
      void store.loadBots()
    }
  }, [open, store])

  function close() {
    store.setOpen(false)
  }

  function startResize(event: React.PointerEvent<HTMLDivElement>) {
    const startX = Number(event.clientX) || 0
    const startWidth = store.get().width
    const doc = typeof document !== 'undefined' ? document : null
    if (!doc) return
    event.preventDefault()
    const move = (moveEvent: PointerEvent) => {
      store.setWidth(startWidth + ((Number(moveEvent.clientX) || 0) - startX))
    }
    const stop = () => {
      doc.removeEventListener('pointermove', move)
      doc.removeEventListener('pointerup', stop)
      doc.removeEventListener('pointercancel', stop)
    }
    doc.addEventListener('pointermove', move)
    doc.addEventListener('pointerup', stop)
    doc.addEventListener('pointercancel', stop)
  }

  const content = (
    <div
      ref={(node) => {
        if (typeof focusRef === 'function') focusRef(node)
        else if (focusRef && 'current' in focusRef) (focusRef as React.MutableRefObject<HTMLDivElement | null>).current = node
      }}
      tabIndex={-1}
      className="flex h-full min-h-0 flex-col outline-none"
    >
      <AgentChat inputId="dock-input" />
    </div>
  )

  if (!open) {
    return (
      <Button
        variant="outline"
        size="icon"
        className={cn(
          'dock-strip zaobot-card-interactive fixed right-5 bottom-5 z-40 size-11 rounded-full border-primary/30 bg-card shadow-[var(--shadow-overlay)]',
          busy && 'dock-strip--busy border-ok/60',
        )}
        aria-label="打开 Bot 栏"
        aria-expanded="false"
        onClick={() => store.setOpen(true)}
      >
        <span className="dock-strip__letter text-sm font-bold text-primary" aria-hidden="true">A</span>
        <BusyLamp busy={busy} />
      </Button>
    )
  }

  if (!wide) {
    return (
      <Sheet open onOpenChange={(value) => { if (!value) close() }}>
        <SheetContent side="right" className="flex w-[380px]! max-w-[92vw]! flex-col p-0">
          <SheetHeader className="border-b border-border px-3 py-2">
            <SheetTitle className="flex items-center gap-2">
              <BotIcon className="size-4 text-ink-3" aria-hidden="true" />
              Bot
            </SheetTitle>
            <SheetDescription className="sr-only">Bot 对话栏；按 Esc 收起</SheetDescription>
          </SheetHeader>
          <div className="min-h-0 flex-1">{content}</div>
        </SheetContent>
      </Sheet>
    )
  }

  return (
    <aside
      className="dock app-dock relative"
      aria-label="Bot 栏"
      style={{ width: state.width + 'px', flexBasis: state.width + 'px' }}
      onKeyDown={(event) => {
        if (event.key === 'Escape' && !event.defaultPrevented) {
          event.stopPropagation()
          close()
        }
      }}
    >
      <header className="dock__head flex items-center justify-between border-b border-border px-3 py-2">
        <span className="dock__title flex items-center gap-2 text-sm font-semibold">
          <BotIcon className="size-4 text-ink-3" aria-hidden="true" />
          Bot
        </span>
        <div className="flex items-center gap-1.5">
          <Button variant="ghost" size="icon-sm" aria-label="收起 Bot 栏" onClick={close}>
            <XIcon />
          </Button>
        </div>
      </header>
      <div className="dock__body min-h-0 flex-1">{content}</div>
      <div
        className="dock__resize absolute top-0 left-0 h-full w-1 cursor-col-resize"
        role="separator"
        aria-orientation="vertical"
        aria-label="调整 Bot 栏宽度"
        onPointerDown={startResize}
      />
    </aside>
  )
}