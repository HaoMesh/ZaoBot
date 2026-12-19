/* Bot 整页（/agent）：对话 / 能做什么 / 设置。
 *
 * 对话状态在 lib/agent/store 的单例里，与 Dock 完全共享；本页只负责几何、
 * 会话列表与地址栏同步。`?session=<id>` 只在对话页签使用并在刷新后恢复。
 * 模型与 Bot 设置从系统设置页并入这里（`?tab=settings`）。
 * `?tab=chat|abilities|memory|routines|settings`，缺省是对话。
 * <960 时会话列表收进左侧抽屉；≥960 是常驻列。 */

import { useEffect, useRef, useState } from 'react'
import { useNavigate, useSearchParams } from 'react-router'
import { ChevronLeftIcon, MenuIcon, PlusIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@/components/ui/sheet'
import { useConfirm } from '@/components/confirm-dialog'
import { AgentChat } from '@/components/agent/agent-chat'
import { SessionList } from '@/components/agent/session-list'
import { useMediaQuery } from '@/hooks/use-media-query'
import { toast } from '@/lib/toast'
import { useAgentState, useAgentStore, sessionTitle, type AgentSession } from '@/lib/agent/store'
import { AgentAbilities } from './abilities'
import { AgentSettingsTab } from './settings-tab'
import { MemoryPage } from '@/components/agent/memory-page'
import { BotRoutines } from '@/components/agent/bot-routines'

export type AgentTab = 'chat' | 'abilities' | 'memory' | 'routines' | 'settings'

/** 页签只认 chat/abilities/memory/routines/settings，缺省是对话。 */
export function agentTabOf(value: string | null | undefined): AgentTab {
  if (value === 'abilities') return 'abilities'
  if (value === 'settings') return 'settings'
  if (value === 'memory') return 'memory'
  if (value === 'routines') return 'routines'
  return 'chat'
}

const TAB_TITLES: Record<AgentTab, string> = {
  chat: '对话',
  abilities: '能做什么',
  memory: 'Bot 记忆',
  routines: '例行任务',
  settings: 'Bot 设置',
}

const TAB_SUBTITLES: Record<AgentTab, string> = {
  chat: '实际能力 = 请求模式 ∩ Bot 上限；默认 Bot 只观测与提案。',
  abilities: '工具清单、权限边界、数据去向与预算。数字都来自后端当前值。',
  memory: 'Bot 的显式记忆；单 Bot 模式下没有按 Bot 隔离的列表。',
  routines: '按固定计划只读采集或写固定备份目录；不调用模型、不执行命令，失败不重试、停机不补跑。',
  settings: '模型账号与预算；保存后下一次对话生效。',
}

export function AgentPage() {
  const store = useAgentStore()
  const state = useAgentState()
  const chat = state.chat
  const sessions = state.sessions
  const navigate = useNavigate()
  const [searchParams, setSearchParams] = useSearchParams()
  const rawTab = searchParams.get('tab')
  const tab = agentTabOf(rawTab)
  const querySession = searchParams.get('session') || ''
  const queryBot = searchParams.get('bot') || ''
  const wide = useMediaQuery('(min-width: 960px)')
  const [drawerOpen, setDrawerOpen] = useState(false)
  const { confirm, dialog: confirmDialog } = useConfirm()

  useEffect(() => {
    queueMicrotask(() => {
      document.title = TAB_TITLES[tab] + ' · ZaoBot'
    })
  }, [tab])

  useEffect(() => {
    void store.loadBots(queryBot || undefined)
  }, [store, queryBot])

  /* 地址栏中的 Bot 变化：先加载列表（含 URL 指定 Bot），切换时拒绝忙态。 */
  useEffect(() => {
    if (!queryBot || queryBot === store.get().bots.currentBotId) return
    void store.loadBots(queryBot).then((bot) => {
      if (bot?.id === queryBot && store.get().bots.currentBotId !== queryBot) void store.selectBot(queryBot)
    })
  }, [store, queryBot])

  /* 默认模型只影响对话；直接落在设置/能做什么页签时不必额外探测。 */
  useEffect(() => {
    if (tab === 'chat') void store.checkModels({ force: true })
  }, [store, tab])

  useEffect(() => {
    if (tab === 'chat' && state.bots.currentBotId) void store.loadSessions()
  }, [store, tab, state.bots.currentBotId])

  const lastSessionBot = useRef<string | null>(null)
  /* 多余参数就地归一：?session= 只保留在对话页签；bot 参数同步当前 Bot。 */
  useEffect(() => {
    const dropSession = tab !== 'chat' && searchParams.has('session')
    const sessionBotChanged = Boolean(querySession && lastSessionBot.current && lastSessionBot.current !== queryBot)
    const normalizeBot = !sessionBotChanged && state.bots.status === 'ready' && state.bots.currentBotId && queryBot !== state.bots.currentBotId
    if (!dropSession && !normalizeBot && !sessionBotChanged) return
    const next = new URLSearchParams(searchParams)
    if (dropSession || sessionBotChanged) next.delete('session')
    if (normalizeBot) next.set('bot', state.bots.currentBotId!)
    setSearchParams(next, { replace: true })
    if (sessionBotChanged) lastSessionBot.current = null
  }, [rawTab, tab, searchParams, setSearchParams, state.bots.status, state.bots.currentBotId, queryBot, querySession])

  /* ?session= 直达：只在地址变化/挂载时取一次，避免新建对话被旧参数拉回。 */
  useEffect(() => {
    if (tab !== 'chat' || !querySession || !state.bots.currentBotId) return
    if (lastSessionBot.current !== queryBot) {
      if (state.bots.currentBotId === queryBot) lastSessionBot.current = queryBot
      else return
    }
    const current = store.get().chat
    if (current.sessionId === querySession || current.busy) return
    if (current.sessionId && current.sessionId !== querySession && current.botId === state.bots.currentBotId) void store.newChat()
    void store.openSession(querySession)
  }, [store, tab, querySession, state.bots.currentBotId, queryBot])

  /* 当前会话确立后地址跟着走：在 Dock 里聊过、再打开整页也能直达。 */
  useEffect(() => {
    if (tab !== 'chat') return
    const id = state.chat.sessionId
    if (!id || id === querySession) return
    const next = new URLSearchParams(searchParams)
    next.set('session', id)
    setSearchParams(next, { replace: true })
  }, [state.chat.sessionId, querySession, tab, searchParams, setSearchParams])

  function newChat() {
    if (!store.newChat()) return
    setDrawerOpen(false)
    setSearchParams((params) => {
      const next = new URLSearchParams(params)
      next.delete('session')
      return next
    })
  }

  async function selectSession(id: string) {
    const ok = await store.openSession(id)
    if (ok) {
      setDrawerOpen(false)
      setSearchParams((params) => {
        const next = new URLSearchParams(params)
        next.set('session', id)
        return next
      })
    }
  }

  async function removeSession(item: AgentSession) {
    const ok = await confirm({
      title: `删除会话「${sessionTitle(item)}」`,
      body: '对话记录会一起删除，无法恢复。',
      confirmLabel: '删除',
      tone: 'danger',
    })
    if (!ok) return
    const result = await store.deleteSession(item.id)
    if (result.ok) {
      toast.success('已删除会话')
      setDrawerOpen(false)
      if (!store.get().chat.sessionId && querySession === item.id) {
        setSearchParams((params) => {
          const next = new URLSearchParams(params)
          next.delete('session')
          return next
        })
      }
    } else if (result.error) {
      toast.error(result.error)
    }
  }

  function refresh() {
    void store.loadSessions()
  }

  function collapseToDock() {
    store.setOpen(true)
    if (typeof window !== 'undefined' && window.history.length > 1) navigate(-1)
    else navigate('/')
  }

  const canCreate = !chat.busy
  const createTitle = chat.busy ? '正在回答，先停止或等它结束' : '新建对话'

  const list = (
    <SessionList
      sessions={sessions}
      activeId={chat.sessionId}
      onSelect={(id) => void selectSession(id)}
      onDelete={(item) => void removeSession(item)}
      onRefresh={refresh}
      onCreate={newChat}
      createDisabled={!canCreate}
      createTitle={createTitle}
      idPrefix="page"
    />
  )

  const activeSession = chat.sessionId ? sessions.items.find((item) => item?.id === chat.sessionId) : undefined
  // 对话页只在有会话时显示会话标题；能力说明在输入框底栏，不再重复。
  const subtitle = tab === 'chat'
    ? (activeSession ? `会话 · ${sessionTitle(activeSession)}` : '')
    : TAB_SUBTITLES[tab]

  return (
    <div
      className={
        tab === 'chat'
          ? 'page-agent flex h-[calc(100vh-96px)] min-h-[520px] flex-col gap-3 max-[959px]:h-[calc(100vh-80px)]'
          : 'page-agent flex flex-col gap-3'
      }
    >
      <header className="page-agent__header grid min-w-0 grid-cols-1 items-center gap-3 lg:grid-cols-[minmax(0,1fr)_auto]">
        <div className="min-w-0">
          <h1 className="truncate">{TAB_TITLES[tab]}</h1>
          {subtitle ? (
            <p className="mt-0.5 hidden truncate text-sm text-ink-3 min-[960px]:block">{subtitle}</p>
          ) : null}
        </div>
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-3 lg:justify-end">
          <div className="page-agent__header-actions flex min-w-0 flex-wrap items-center justify-end gap-2">
            {tab === 'chat' ? (
              <div className="page-agent__actions flex flex-wrap items-center gap-2">
                <Button variant="outline" size="sm" className="agent-collapse" onClick={collapseToDock} aria-label="收起为侧栏">
                  <ChevronLeftIcon data-icon="inline-start" />
                  <span className="max-[959px]:sr-only">收起为侧栏</span>
                </Button>
                {!wide ? (
                  <Button variant="outline" size="sm" onClick={() => setDrawerOpen(true)}>
                    <MenuIcon data-icon="inline-start" />
                    会话
                  </Button>
                ) : null}
                {!wide ? (
                  <Button
                    variant="default"
                    size="sm"
                    disabled={!canCreate}
                    title={createTitle}
                    onClick={newChat}
                  >
                    <PlusIcon data-icon="inline-start" />
                    新建对话
                  </Button>
                ) : null}
              </div>
            ) : null}
          </div>
        </div>
      </header>

      {tab === 'chat' ? (        <div className="agent-layout flex min-h-0 flex-1 gap-3">
          {wide ? (
            <aside className="agent-sessions w-[260px] shrink-0 overflow-hidden rounded-xl border border-border bg-card" aria-label="会话列表">
              {list}
            </aside>
          ) : null}
          <section className="agent-main flex min-h-0 flex-1 flex-col overflow-hidden rounded-xl border border-border bg-card" aria-label="对话">
            <AgentChat full inputId="agent-input" />
          </section>
        </div>
      ) : tab === 'abilities' ? (
        <AgentAbilities />
      ) : tab === 'memory' ? (
        <MemoryPage />
      ) : tab === 'routines' ? (
        <BotRoutines />
      ) : (
        <AgentSettingsTab />
      )}

      {!wide && tab === 'chat' ? (
        <Sheet open={drawerOpen} onOpenChange={setDrawerOpen}>
          <SheetContent side="left" className="flex w-[300px]! max-w-[92vw]! flex-col p-0">
            <SheetHeader className="border-b border-border px-3 py-2">
              <SheetTitle>会话</SheetTitle>
              <SheetDescription className="sr-only">选择或删除会话</SheetDescription>
            </SheetHeader>
            <div className="min-h-0 flex-1">{list}</div>
          </SheetContent>
        </Sheet>
      ) : null}

      {confirmDialog}
    </div>
  )
}

export default AgentPage