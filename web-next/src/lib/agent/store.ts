/* Bot 对话状态与动作（v2）。
 *
 * 状态放在模块级单例里，而不是页面组件的 state：切页、收起再展开、组件卸载
 * 都不能让进行中的回答和历史消失；整页与 Dock 读的是同一份状态。
 *
 * 协议：新协议 `POST /api/bot/chat`，body `{ session_id?, message, context? }`；
 * SSE 首帧 `{"type":"session","id":"s_…","chat_id":"c_…","title":"…"}`，随后
 * `step` / `delta` / `tool_call` / `tool_result` / `done` / `failed`。
 * 会话 id 失效（404）时丢弃旧 session_id 并新建会话重发；非 SSE 的 JSON
 * 响应按一条最终回答收尾。
 *
 * 停止：先记 `stopRequested`，拿到首帧的 chat_id 后 POST cancel；半截文本保留，
 * 收尾标「已停止」。重试：重发错误条目前最后一条用户原话，不追加第二个用户气泡，
 * 也不往 history 里重复写。
 */

import { useSyncExternalStore } from 'react'
import { ApiError, type Api } from '@/lib/api'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import {
  clearContextSelections,
  contextPayload,
  type ContextKind,
} from '@/lib/context'
import {
  AGENT_PERMISSION_KEY,
  CONTINUE_TEXT,
  DOCK_DEFAULT_WIDTH,
  DOCK_MAX_WIDTH,
  DOCK_MIN_WIDTH,
  DOCK_NARROW_BREAKPOINT,
  DOCK_STORAGE_KEY,
  DOCK_WIDTH_KEY,
  DOCK_FOOT,
  SESSION_LIMIT,
  normalizeAgentPermission,
  storedAgentPermission,
  type AgentPermission,
} from './constants'
import { readAgentStream, readNonStreamAnswer, type AgentEvent } from './sse'
import { createBotApi, safeBotError, type Bot } from './bots'

export interface ChatMessage {
  role: 'user' | 'assistant'
  content: string
}

export interface AgentRef {
  kind: ContextKind
  id: string
  label: string
}

export interface ChatUserItem {
  kind: 'user'
  text: string
  raw: string
}
export interface ChatAssistantItem {
  kind: 'assistant'
  text: string
  streaming?: boolean
  stopped?: boolean
  interrupted?: boolean
  canContinue?: boolean
  refs?: AgentRef[]
}
export interface ChatErrorItem {
  kind: 'error'
  text: string
  canRetry?: boolean
}
export interface ChatToolItem {
  kind: 'tool'
  id: string
  name: string
  args: string
  preview?: string
  status: 'running' | 'ok' | 'failed'
  elapsed: number | null
}
export type ApprovalRisk = 'write' | 'unknown'
export type ApprovalStatus = 'pending' | 'sending' | 'approved' | 'denied' | 'expired' | 'cancelled'
export interface ChatApprovalItem {
  kind: 'approval'
  id: string
  /** 模型看到的工具规格名（mcp_…）。 */
  tool: string
  /** MCP 原始工具名（如 create_issue）。 */
  name: string
  connector: string
  risk: ApprovalRisk
  args: string
  expiresIn: number
  status: ApprovalStatus
  error?: string
}
export interface ChatDraftItem {
  kind: 'draft'
  draftId: string
}
export interface ChatRunItem {
  kind: 'run'
  runId: string
}
export type ChatItem =
  | ChatUserItem
  | ChatAssistantItem
  | ChatErrorItem
  | ChatToolItem
  | ChatApprovalItem
  | ChatDraftItem
  | ChatRunItem

export interface AgentChat {
  botId: string | null
  fallbackBotId?: string | null
  sessionId: string | null
  chatId: string | null
  history: ChatMessage[]
  busy: boolean
  foot: string
  tone: '' | 'warn'
  items: ChatItem[]
  noModel: boolean
  stopRequested: boolean
  lastUser: string | null
  canContinue: boolean
}

export interface AgentSession {
  id: string
  bot_id?: string | null
  title?: string
  created_at?: number
  updated_at?: number
  message_count?: number
}

export interface AgentSessions {
  status: 'idle' | 'loading' | 'ready' | 'error'
  items: AgentSession[]
  error: string | null
}

export interface AgentBots {
  status: 'idle' | 'loading' | 'ready' | 'error'
  items: Bot[]
  currentBotId: string | null
  error: string | null
}

export interface AgentState {
  open: boolean
  width: number
  page: string | null
  bots: AgentBots
  /** Bot 请求权限上限；缺省计划，实际能力由后端与 Bot 上限求交。 */
  permission: AgentPermission
  chat: AgentChat
  sessions: AgentSessions
}

export interface AgentApi {
  get: Api['get']
  post: Api['post']
  del: Api['del']
  stream: Api['stream']
}

export interface AgentStoreOptions {
  api: AgentApi
  storage?: Storage | null
  viewportWidth?: number
  now?: () => number
  /** 测试可注入；默认真 fetch 的 SSE 读法。 */
  readStream?: typeof readAgentStream
}

export interface AgentStore {
  subscribe: (listener: () => void) => () => void
  get: () => AgentState
  send: (text: string) => Promise<boolean>
  retry: (index?: number) => Promise<boolean>
  continueChat: () => Promise<boolean>
  cancel: () => Promise<boolean>
  decideApproval: (id: string, decision: 'approve' | 'deny') => Promise<boolean>
  newChat: () => boolean
  loadBots: (preferredId?: string, options?: { force?: boolean }) => Promise<Bot | null>
  selectBot: (id: string) => Promise<boolean>
  refreshBots: (updatedBot?: Bot) => Promise<Bot[]>
  loadSessions: (options?: { limit?: number }) => Promise<AgentSession[]>
  openSession: (id: string) => Promise<boolean>
  deleteSession: (id: string) => Promise<{ ok: boolean; error?: string }>
  setOpen: (open: boolean) => boolean
  toggle: () => boolean
  setWidth: (width: number) => number
  setPage: (page: string | null) => void
  setPermission: (permission: AgentPermission | string) => AgentPermission
  checkModels: (options?: { force?: boolean }) => Promise<unknown[] | null>
}

/* ---------- 纯函数 ---------- */

export function initialChat(noModel = false, botId: string | null = null): AgentChat {
  return {
    botId,
    sessionId: null,
    chatId: null,
    history: [],
    busy: false,
    foot: DOCK_FOOT,
    tone: '',
    items: [],
    noModel: Boolean(noModel),
    stopRequested: false,
    lastUser: null,
    canContinue: false,
  }
}

export function sessionTitle(item: { title?: unknown } | null | undefined): string {
  const text = String(item && item.title != null ? item.title : '').trim()
  return text || '未命名会话'
}

export function groupSessions(
  items: AgentSession[],
  nowSecondsValue?: number,
): Array<{ id: string; label: string; items: AgentSession[] }> {
  const list = Array.isArray(items) ? items : []
  const now = Number.isFinite(Number(nowSecondsValue)) ? Math.floor(Number(nowSecondsValue)) : Math.floor(Date.now() / 1000)
  const start = new Date(now * 1000)
  start.setHours(0, 0, 0, 0)
  const today = Math.floor(start.getTime() / 1000)
  const yesterday = today - 86400

  const buckets: { today: AgentSession[]; yesterday: AgentSession[]; earlier: AgentSession[] } = {
    today: [],
    yesterday: [],
    earlier: [],
  }
  for (const item of list) {
    const ts = Number(item && item.updated_at)
    if (!Number.isFinite(ts) || ts < yesterday) buckets.earlier.push(item)
    else if (ts >= today) buckets.today.push(item)
    else buckets.yesterday.push(item)
  }

  return [
    { id: 'today', label: '今天', items: buckets.today },
    { id: 'yesterday', label: '昨天', items: buckets.yesterday },
    { id: 'earlier', label: '更早', items: buckets.earlier },
  ].filter((group) => group.items.length > 0)
}

export function chatFromMessages(messages: unknown): { items: ChatItem[]; history: ChatMessage[] } {
  const items: ChatItem[] = []
  const history: ChatMessage[] = []
  for (const message of Array.isArray(messages) ? messages : []) {
    if (!message || typeof message !== 'object') continue
    const record = message as { role?: unknown; content?: unknown }
    if (record.role !== 'user' && record.role !== 'assistant') continue
    const text = String(record.content == null ? '' : record.content)
    if (record.role === 'user') items.push({ kind: 'user', text, raw: text })
    else items.push({ kind: 'assistant', text })
    history.push({ role: record.role, content: text })
  }
  return { items, history }
}

export function compressArgs(args: unknown): string {
  return String(args == null ? '' : args)
    .replace(/\s+/g, ' ')
    .slice(0, 140)
}

export function errorText(error: unknown): string {
  if (error instanceof ApiError) return error.display
  if (error instanceof Error) return error.message || '请求失败'
  return error ? String(error) : '请求失败'
}

const REF_KINDS: ContextKind[] = ['site', 'run', 'draft', 'container']
const REF_KIND_LABELS: Record<ContextKind, string> = {
  site: '站点',
  run: '执行记录',
  draft: '提案',
  container: '容器',
}
const REF_FIELDS: Record<ContextKind, string> = {
  site: 'domain',
  run: 'run',
  draft: 'draft',
  container: 'container',
}

export function normalizeRefs(value: unknown): AgentRef[] {
  if (!Array.isArray(value)) return []
  const seen = new Set<string>()
  const out: AgentRef[] = []
  for (const entry of value) {
    if (!entry || typeof entry !== 'object') continue
    const record = entry as { kind?: unknown; id?: unknown; label?: unknown }
    const kind = record.kind == null ? '' : String(record.kind)
    const id = record.id == null ? '' : String(record.id).trim()
    if (!REF_KINDS.includes(kind as ContextKind) || !id) continue
    const key = kind + ':' + id
    if (seen.has(key)) continue
    seen.add(key)
    const label = record.label != null && String(record.label).trim()
      ? String(record.label).trim()
      : `${REF_KIND_LABELS[kind as ContextKind]} ${id}`
    out.push({ kind: kind as ContextKind, id, label })
  }
  return out
}

export function mergeRefs(current: AgentRef[], incoming: AgentRef[]): AgentRef[] {
  const out = Array.isArray(current) ? current.slice() : []
  const seen = new Set(out.map((ref) => ref.kind + ':' + ref.id))
  for (const ref of Array.isArray(incoming) ? incoming : []) {
    const key = ref.kind + ':' + ref.id
    if (seen.has(key)) continue
    seen.add(key)
    out.push(ref)
  }
  return out
}

export function refHref(ref: AgentRef): string | null {
  if (ref.kind === 'site') return `/sites/${encodeURIComponent(ref.id)}`
  if (ref.kind === 'container') return `/containers?name=${encodeURIComponent(ref.id)}`
  // 待批准页已恢复：提案引用可跳转；执行记录页仍未恢复，只作为文字引用。
  if (ref.kind === 'draft') return '/approvals'
  return null
}

export function clampWidth(value: unknown): number {
  const number = Math.round(Number(value))
  if (!Number.isFinite(number)) return DOCK_DEFAULT_WIDTH
  return Math.min(DOCK_MAX_WIDTH, Math.max(DOCK_MIN_WIDTH, number))
}

function storageGet(storage: Storage | null | undefined, key: string): string | null {
  try {
    return storage && typeof storage.getItem === 'function' ? storage.getItem(key) : null
  } catch {
    return null
  }
}

function storageSet(storage: Storage | null | undefined, key: string, value: string): void {
  try {
    if (storage && typeof storage.setItem === 'function') storage.setItem(key, value)
  } catch {
    /* 隐私模式 */
  }
}

function readStoredOpen(storage: Storage | null | undefined): boolean | null {
  const direct = storageGet(storage, DOCK_STORAGE_KEY)
  if (direct === '1' || direct === 'open') return true
  if (direct === '0' || direct === 'closed') return false
  return null
}

function readStoredWidth(storage: Storage | null | undefined): number {
  const raw = storageGet(storage, DOCK_WIDTH_KEY)
  return raw === null || raw === '' ? DOCK_DEFAULT_WIDTH : clampWidth(raw)
}

function readStoredPermission(storage: Storage | null | undefined): AgentPermission {
  return storedAgentPermission(storageGet(storage, AGENT_PERMISSION_KEY))
}

function viewportWidthOf(value: number | undefined): number {
  if (Number.isFinite(Number(value)) && Number(value) > 0) return Number(value)
  if (typeof window !== 'undefined' && Number.isFinite(window.innerWidth) && window.innerWidth > 0) return window.innerWidth
  return 1440
}

/* ---------- store ---------- */

export function createAgentStore({
  api,
  storage = typeof window !== 'undefined' ? window.localStorage : null,
  viewportWidth,
  now = () => Math.floor(Date.now() / 1000),
  readStream = readAgentStream,
}: AgentStoreOptions): AgentStore {
  const width = viewportWidthOf(viewportWidth)
  const storedOpen = readStoredOpen(storage)
  let state: AgentState = {
    open: storedOpen === null ? width >= DOCK_NARROW_BREAKPOINT : storedOpen,
    width: readStoredWidth(storage),
    page: null,
    permission: readStoredPermission(storage),
    bots: { status: 'idle', items: [], currentBotId: null, error: null },
    chat: initialChat(false),
    sessions: { status: 'idle', items: [], error: null },
  }

  const botApi = createBotApi(api as Parameters<typeof createBotApi>[0])
  const listeners = new Set<() => void>()
  let cancelInFlight = false
  let checkedModels = false
  let loadingBots: Promise<Bot | null> | null = null
  let loadingPreferredBot: string | undefined
  let botsRequest = 0
  let latestPreferredBot: string | undefined
  let activeRound = 0
  let sessionsRequest = 0

  function emit() {
    for (const listener of listeners) listener()
  }

  function set(patch: Partial<AgentState> | ((current: AgentState) => Partial<AgentState>)): void {
    const next = typeof patch === 'function' ? patch(state) : patch
    state = { ...state, ...next }
    emit()
  }

  function updateChat(patch: Partial<AgentChat> | ((current: AgentChat) => Partial<AgentChat>)): void {
    set((current) => ({
      chat: { ...current.chat, ...(typeof patch === 'function' ? patch(current.chat) : patch) },
    }))
  }

  function updateSessions(patch: Partial<AgentSessions> | ((current: AgentSessions) => Partial<AgentSessions>)): void {
    set((current) => ({
      sessions: { ...current.sessions, ...(typeof patch === 'function' ? patch(current.sessions) : patch) },
    }))
  }

  function setOpen(open: boolean): boolean {
    const next = Boolean(open)
    set({ open: next })
    storageSet(storage, DOCK_STORAGE_KEY, next ? '1' : '0')
    return next
  }

  function toggle(): boolean {
    return setOpen(!state.open)
  }

  function setWidth(value: number): number {
    const next = clampWidth(value)
    set({ width: next })
    storageSet(storage, DOCK_WIDTH_KEY, String(next))
    return next
  }

  function setPage(page: string | null): void {
    const previous = state.page
    if (previous === page) return
    if (previous !== null) clearContextSelections()
    set({ page })
  }

  function setPermission(permission: AgentPermission | string): AgentPermission {
    const next = normalizeAgentPermission(permission)
    set({ permission: next })
    storageSet(storage, AGENT_PERMISSION_KEY, next)
    return next
  }

  function touchSession(id: string | null, delta: number, title?: string | null): void {
    if (!id) return
    set((current) => {
      const items = Array.isArray(current.sessions.items) ? current.sessions.items.slice() : []
      const index = items.findIndex((item) => item && item.id === id)
      const timestamp = now()
      if (index === -1) {
        items.unshift({
          bot_id: state.bots.currentBotId,
          id,
          title: title || '新会话',
          message_count: Math.max(0, Number(delta) || 0),
          created_at: timestamp,
          updated_at: timestamp,
        })
      } else {
        const existing = items[index]
        items[index] = {
          ...existing,
          title: title || existing.title,
          message_count: Math.max(0, Number(existing.message_count || 0) + (Number(delta) || 0)),
          updated_at: timestamp,
        }
      }
      return { sessions: { ...current.sessions, items } }
    })
  }

  function lastIndexWhere(items: ChatItem[], predicate: (item: ChatItem) => boolean): number {
    for (let index = items.length - 1; index >= 0; index--) {
      if (predicate(items[index])) return index
    }
    return -1
  }

  function withStreaming(items: ChatItem[], text: string): ChatItem[] {
    const index = lastIndexWhere(items, (item) => item.kind === 'assistant' && item.streaming === true)
    if (index === -1) return [...items, { kind: 'assistant', text, streaming: true }]
    return items.map((item, at) => (at === index ? { ...(item as ChatAssistantItem), text } : item))
  }

  function finalizeAssistant(
    items: ChatItem[],
    text: string,
    options: { stopped?: boolean; interrupted?: boolean; canContinue?: boolean; refs?: AgentRef[] } = {},
  ): ChatItem[] {
    const extra: Partial<ChatAssistantItem> = {
      ...(options.refs && options.refs.length ? { refs: options.refs } : {}),
    }
    const index = lastIndexWhere(items, (item) => item.kind === 'assistant' && item.streaming === true)
    if (index === -1) {
      return [
        ...items,
        {
          kind: 'assistant',
          text,
          streaming: false,
          stopped: Boolean(options.stopped),
          interrupted: Boolean(options.interrupted),
          canContinue: Boolean(options.canContinue),
          ...extra,
        },
      ]
    }
    return items.map((item, at) =>
      at === index
        ? {
            kind: 'assistant' as const,
            text,
            streaming: false,
            stopped: Boolean(options.stopped),
            interrupted: Boolean(options.interrupted),
            canContinue: Boolean(options.canContinue),
            ...extra,
          }
        : item,
    )
  }

  function stripStreaming(items: ChatItem[]): ChatItem[] {
    return items.filter((item) => !(item.kind === 'assistant' && item.streaming === true))
  }

  /** 流结束（done/failed/取消）时防御性收尾：没等到 resolved 的审批一律过期。 */
  function expireApprovals(items: ChatItem[]): ChatItem[] {
    return items.map((item) =>
      item.kind === 'approval' && (item.status === 'pending' || item.status === 'sending')
        ? { ...item, status: 'expired' as const }
        : item,
    )
  }

  function stripContinue(items: ChatItem[]): ChatItem[] {
    return items.map((item) =>
      item.kind === 'assistant' && item.canContinue ? { ...item, canContinue: false } : item,
    )
  }

  function errorItem(text: string, canRetry: boolean): ChatItem {
    return { kind: 'error', text, canRetry }
  }

  /** 错误条目里是否还有可重发的用户消息（用于显示「重试」）。 */
  function hasUserBefore(items: ChatItem[], index: number): boolean {
    for (let at = index - 1; at >= 0; at--) {
      if (items[at].kind === 'user') return true
    }
    return false
  }

  function upsertSessionItem(items: AgentSession[], incoming: AgentSession): AgentSession[] {
    if (!incoming || !incoming.id) return items
    const index = items.findIndex((item) => item && item.id === incoming.id)
    if (index === -1) return [incoming, ...items]
    const next = items.slice()
    next[index] = { ...next[index], ...incoming }
    return next
  }

  async function requestCancel(chatId: string | null): Promise<boolean> {
    if (!chatId || cancelInFlight) return false
    cancelInFlight = true
    try {
      await api.post('/bot/chat/' + encodeURIComponent(chatId) + '/cancel', {
        ...(state.bots.currentBotId ? { bot_id: state.bots.currentBotId } : {}),
      })
      return true
    } catch {
      updateChat({ foot: '停止失败', tone: 'warn' })
      return false
    } finally {
      cancelInFlight = false
    }
  }

  function eventType(event: AgentEvent): string {
    return typeof event.type === 'string' ? event.type : ''
  }

  function applyFallbackAfterRound(): AgentChat {
    const targetChat = state.chat
    if (state.chat.busy || state.chat.botId !== targetChat.botId) return targetChat
    const fallbackId = targetChat.fallbackBotId
    if (!fallbackId) return targetChat
    const fallback = state.bots.items.find((item) => item.id === fallbackId)
    if (!fallback) return { ...targetChat, fallbackBotId: null }
    const previousId = state.bots.currentBotId
    if (previousId === fallbackId) return targetChat
    activeRound += 1
    sessionsRequest += 1
    set({
      bots: {
        ...state.bots,
        currentBotId: fallbackId,
        error: `原 Bot 已不可用，已切换到「${fallback.name}」。上一轮回答已保留在对话记录中，不会使用原 Bot 继续发送。`,
      },
      sessions: { status: 'idle', items: [], error: null },
    })
    return { ...initialChat(state.chat.noModel, fallbackId), foot: targetChat.foot, tone: 'warn' }
  }

  async function runRound({
    text,
    appendUser = true,
    items: itemsOverride = null,
  }: {
    text: string
    appendUser?: boolean
    items?: ChatItem[] | null
  }): Promise<boolean> {
    if (state.bots.status === 'loading' && loadingBots) await loadingBots
    const before = state.chat
    if (before.busy) return false
    const botId = state.bots.currentBotId
    const currentBot = state.bots.items.find((item) => item.id === botId)
    if (!currentBot) {
      updateChat({ canContinue: false })
      set({ bots: { ...state.bots, error: '当前 Bot 已不可用，未发送消息；请先选择可用 Bot。' } })
      return false
    }
    if (state.bots.status === 'error' && !botId) return false
    const round = ++activeRound
    const currentChat = () => round === activeRound ? state.chat : null
    const visible = String(text == null ? '' : text).trim()
    if (!visible) return false

    const historyBefore = before.history
    const sessionBefore = before.sessionId
    const baseItems = stripContinue(Array.isArray(itemsOverride) ? itemsOverride : before.items)
    const historyNext = appendUser ? [...historyBefore, { role: 'user' as const, content: visible }] : historyBefore
    const itemsNext = appendUser ? [...baseItems, { kind: 'user' as const, text: visible, raw: visible }] : baseItems

    updateChat({
      history: historyNext,
      busy: true,
      foot: '连接模型…',
      tone: '',
      items: itemsNext,
      stopRequested: false,
      chatId: null,
      lastUser: visible,
      canContinue: false,
      botId,
    })

    const page = state.page
    const context = contextPayload(page)
    const newBody = {
      ...(botId ? { bot_id: botId } : {}),
      ...(sessionBefore ? { session_id: sessionBefore } : {}),
      message: visible,
      ...(context ? { context } : {}),
      permission: state.permission,
    }

    let final = ''
    let stop = 'completed'
    let streamed = ''
    let refs: AgentRef[] = []
    let sawDone = false

    try {
      let response: Response
      try {
        response = await api.stream('/bot/chat', { method: 'POST', body: newBody })
      } catch (error) {
        /* 会话过期/被删：丢掉旧 session_id，新建会话再发一次。 */
        const status = error instanceof ApiError ? error.status : undefined
        if (sessionBefore && status === 404 && !(error instanceof ApiError && error.code === 'bot_mismatch')) {
          updateChat({ sessionId: null, chatId: null })
          const { session_id: _expired, ...retryBody } = newBody
          response = await api.stream('/bot/chat', { method: 'POST', body: retryBody })
        } else {
          throw error
        }
      }

      const contentType = response.headers?.get('content-type') || ''
      if (contentType.includes('application/json')) {
        const answer = await readNonStreamAnswer(response)
        final = answer.content
        stop = answer.stop
        sawDone = true
      } else {
        await readStream(response, async (event: AgentEvent) => {
          if (!currentChat()) return
          const type = eventType(event)
          if (type === 'session') {
            const id = typeof event.id === 'string' ? event.id : ''
            const chatId = typeof event.chat_id === 'string' ? event.chat_id : null
            const eventBot = typeof event.bot_id === 'string' ? event.bot_id : botId
            if (!id || (eventBot && state.bots.currentBotId !== eventBot)) {
              throw new Error('会话与当前 Bot 不一致，已停止接收。')
            }
            updateChat({ sessionId: id, chatId, botId })
            touchSession(id, 1, typeof event.title === 'string' ? event.title : visible.slice(0, 60))
            const current = state.chat
            if (current.stopRequested && current.chatId) void requestCancel(current.chatId)
            return
          }
          if (type === 'delta') {
            streamed += String(event.text == null ? '' : event.text)
            updateChat((chat) => ({
              items: withStreaming(chat.items, streamed),
              foot: /^第 \d+\/\d+ 步/.test(chat.foot || '') ? chat.foot : '正在回答…',
            }))
            return
          }
          if (type === 'step') {
            const index = Number(event.index)
            const max = Number(event.max)
            updateChat({ foot: `第 ${index}/${max} 步 · 想下一步做什么` })
            return
          }
          if (type === 'retry') {
            const attempt = Number(event.attempt)
            const max = Number(event.max)
            const delay = Math.max(1, Math.round(Number(event.delay_ms) / 1000))
            updateChat({ foot: `模型服务暂时不可用，${delay} 秒后重试（${attempt}/${max}）…`, tone: 'warn' })
            return
          }
          if (type === 'fallback') {
      const to = typeof event.to === 'string' ? event.to : '备用模型'
      updateChat({ foot: `主模型暂时不可用，切换到「${to}」…`, tone: 'warn' })
      return
    }

    if (type === 'tool_call') {
            const id = String(event.id == null ? '' : event.id)
            const name = String(event.name == null ? '' : event.name)
            updateChat((chat) => ({
              foot: `调用 ${name}…`,
              items: [
                ...chat.items,
                {
                  kind: 'tool',
                  id,
                  name,
                  args: compressArgs(event.args),
                  status: 'running',
                  elapsed: null,
                },
              ],
            }))
            return
          }
          if (type === 'tool_result') {
            const id = String(event.id == null ? '' : event.id)
            refs = mergeRefs(refs, normalizeRefs(event.refs))
            const artifact = typeof event.artifact === 'string' ? event.artifact : ''
            if (artifact.startsWith('draft:')) {
              updateChat((chat) => ({
                items: [...chat.items, { kind: 'draft', draftId: artifact.slice(6) }],
              }))
            }
            if (artifact.startsWith('run:')) {
              updateChat((chat) => ({
                items: [...chat.items, { kind: 'run', runId: artifact.slice(4) }],
              }))
            }
            const preview = typeof event.preview === 'string' ? event.preview : ''
            updateChat((chat) => ({
              items: chat.items.map((item) => {
                if (item.kind !== 'tool' || item.id !== id) return item
                return {
                  ...item,
                  status: event.ok === true ? 'ok' : 'failed',
                  elapsed: Number.isFinite(Number(event.elapsed_ms)) ? Number(event.elapsed_ms) : null,
                  preview,
                  args: preview || item.args,
                }
              }),
            }))
            return
          }
          if (type === 'done') {
            final = typeof event.content === 'string' ? event.content : ''
            stop = typeof event.stop === 'string' ? event.stop : 'completed'
            sawDone = true
            return
          }
          if (type === 'approval_request') {
            const id = String(event.id == null ? '' : event.id)
            if (!id) return
            const tool = String(event.tool == null ? '' : event.tool)
            const displayName = typeof event.name === 'string' && event.name.trim() ? event.name.trim() : tool
            const connector = String(event.connector == null ? '' : event.connector)
            const risk: ApprovalRisk = event.risk === 'write' ? 'write' : 'unknown'
            const args = compressArgs(event.args)
            const expiresIn = Number.isFinite(Number(event.expires_in)) && Number(event.expires_in) > 0
              ? Math.floor(Number(event.expires_in))
              : 120
            updateChat((chat) => ({
              foot: `等待批准：${displayName}`,
              tone: 'warn',
              items: chat.items.some((item) => item.kind === 'approval' && item.id === id)
                ? chat.items
                : [
                    ...chat.items,
                    {
                      kind: 'approval',
                      id,
                      tool,
                      name: displayName,
                      connector,
                      risk,
                      args,
                      expiresIn,
                      status: 'pending',
                    },
                  ],
            }))
            return
          }
          if (type === 'approval_resolved') {
            const id = String(event.id == null ? '' : event.id)
            if (!id) return
            const decision = event.decision
            const status: ApprovalStatus =
              decision === 'approved' || decision === 'denied' || decision === 'cancelled'
                ? decision
                : 'expired'
            updateChat((chat) => ({
              foot: status === 'approved' ? '已批准，执行中…' : '工具调用未获批准',
              tone: status === 'approved' ? '' : 'warn',
              items: chat.items.map((item) =>
                item.kind === 'approval' && item.id === id
                  ? { ...item, status, error: undefined }
                  : item,
              ),
            }))
            return
          }
          if (type === 'failed') {
            throw new Error(typeof event.message === 'string' ? event.message : '模型调用失败')
          }
          /* assistant 事件忽略：最终文本以 done.content 为准。 */
        })
      }

      const stopped = stop === 'cancelled' || Boolean(state.chat.stopRequested)
      if (!currentChat()) return false
      const stepLimit = stop === 'step_limit'
      const textOut = final || (stopped ? streamed : '')
      const sessionId = state.chat.sessionId

      if (!sawDone && !stopped) {
        if (streamed.trim()) {
          updateChat((chat) => ({
            history: [...chat.history, { role: 'assistant', content: streamed }],
            items: [
              ...expireApprovals(finalizeAssistant(chat.items, streamed, { interrupted: true, refs })),
              errorItem('连接中断，回答可能不完整。可以重试。', true),
            ],
            foot: '连接中断',
            tone: 'warn',
            stopRequested: false,
            chatId: null,
            canContinue: false,
          }))
          touchSession(sessionId, 1, null)
        } else {
          updateChat((chat) => ({
            items: expireApprovals([
              ...stripStreaming(chat.items),
              errorItem('连接中断，没有收到回答。可以重试。', true),
            ]),
            foot: '连接中断',
            tone: 'warn',
            stopRequested: false,
            chatId: null,
            canContinue: false,
          }))
        }
        return false
      }

      if (textOut) {
        updateChat((chat) => ({
          history: [...chat.history, { role: 'assistant', content: textOut }],
          items: expireApprovals(finalizeAssistant(chat.items, textOut, {
            stopped,
            canContinue: stepLimit && !stopped,
            refs,
          })),
          foot: stopped ? '已停止' : stepLimit ? '已用完步数预算' : '完成',
          tone: stopped || stepLimit ? 'warn' : '',
          canContinue: stepLimit && !stopped,
          stopRequested: false,
          chatId: null,
        }))
        touchSession(sessionId, 1, null)
      } else {
        updateChat({
          items: expireApprovals(stripStreaming(state.chat.items)),
          foot: stopped ? '已停止' : stepLimit ? '已用完步数预算' : '完成',
          tone: stopped || stepLimit ? 'warn' : '',
          canContinue: stepLimit && !stopped,
          stopRequested: false,
          chatId: null,
        })
      }
      return true
    } catch (error) {
      if (!currentChat()) return false
      const stopped = Boolean(state.chat.stopRequested)
      if (stopped && streamed.trim()) {
        /* 用户已经点了停止，后续网络错误不应把半截回答变成错误条。 */
        updateChat((chat) => ({
          history: [...chat.history, { role: 'assistant', content: streamed }],
          items: expireApprovals(finalizeAssistant(chat.items, streamed, { stopped: true, refs })),
          foot: '已停止',
          tone: 'warn',
          stopRequested: false,
          chatId: null,
          canContinue: false,
        }))
        touchSession(state.chat.sessionId, 1, null)
        return false
      }
      updateChat((chat) => {
        const keptBase = streamed.trim()
          ? finalizeAssistant(chat.items, streamed, { interrupted: true, refs })
          : stripStreaming(chat.items)
        return {
          history: chat.history,
          foot: '出错',
          tone: 'warn',
          items: expireApprovals([...keptBase, errorItem(errorText(error), hasUserBefore(keptBase, keptBase.length))]),
          stopRequested: false,
          chatId: null,
          canContinue: false,
        }
      })
      return false
    } finally {
      if (currentChat()) {
        updateChat({ busy: false })
        updateChat(() => applyFallbackAfterRound())
      }
    }
  }

  function send(text: string): Promise<boolean> {
    return runRound({ text, appendUser: true })
  }

  async function retry(index?: number): Promise<boolean> {
    const chat = state.chat
    if (chat.busy) return false
    const errorIndex = Number.isInteger(index)
      ? Number(index)
      : lastIndexWhere(chat.items, (item) => item.kind === 'error')
    const errorAt = chat.items[errorIndex]
    if (errorIndex < 0 || !errorAt || errorAt.kind !== 'error') return false

    let userIndex = -1
    for (let at = errorIndex - 1; at >= 0; at--) {
      if (chat.items[at].kind === 'user') {
        userIndex = at
        break
      }
    }
    if (userIndex < 0) return false

    const item = chat.items[userIndex] as ChatUserItem
    const text = item.raw || item.text
    const cleaned = chat.items.filter((_entry, at) => at !== errorIndex)
    return runRound({ text, appendUser: false, items: cleaned })
  }

  async function continueChat(): Promise<boolean> {
    const chat = state.chat
    if (chat.busy) return false
    const last = lastIndexWhere(chat.items, (item) => item.kind === 'assistant')
    if (last < 0) return false
    const assistant = chat.items[last] as ChatAssistantItem
    if (!assistant.canContinue) return false
    return runRound({ text: CONTINUE_TEXT, appendUser: true })
  }

  async function cancel(): Promise<boolean> {
    const chat = state.chat
    if (!chat.busy) return false
    updateChat({ stopRequested: true, foot: '正在停止…' })
    if (chat.chatId) return requestCancel(chat.chatId)
    return true
  }

  /** 批准/拒绝一次工具调用；成功保持 sending，等 SSE 的 approval_resolved 收尾。 */
  async function decideApproval(id: string, decision: 'approve' | 'deny'): Promise<boolean> {
    const approvalId = String(id == null ? '' : id)
    const chatId = state.chat.chatId
    if (!approvalId || !chatId) return false
    const target = state.chat.items.find((item) => item.kind === 'approval' && item.id === approvalId)
    if (!target || target.kind !== 'approval' || target.status !== 'pending') return false
    updateChat((chat) => ({
      items: chat.items.map((item) =>
        item.kind === 'approval' && item.id === approvalId
          ? { ...item, status: 'sending' as const, error: undefined }
          : item,
      ),
    }))
    try {
      await api.post('/bot/chat/' + encodeURIComponent(chatId) + '/approve', {
        approval_id: approvalId,
        decision,
      })
      return true
    } catch (error) {
      const message = errorText(error)
      updateChat((chat) => ({
        foot: '批准请求发送失败',
        tone: 'warn',
        items: chat.items.map((item) =>
          item.kind === 'approval' && item.id === approvalId
            ? { ...item, status: 'pending' as const, error: message }
            : item,
        ),
      }))
      toast.error('批准请求发送失败，请重试。')
      return false
    }
  }

  function newChat(): boolean {
    const chat = state.chat
    if (chat.busy) return false
    const currentBot = state.bots.items.find((item) => item.id === state.bots.currentBotId)
    if (!currentBot) {
      set({ bots: { ...state.bots, error: '当前 Bot 已不可用，请先选择可用 Bot。' } })
      return false
    }
    sessionsRequest += 1
    updateChat(initialChat(chat.noModel, state.bots.currentBotId))
    return true
  }

  async function loadBots(preferredId?: string, options: { force?: boolean } = {}): Promise<Bot | null> {
    if (loadingBots && preferredId === loadingPreferredBot) return loadingBots
    const request = ++botsRequest
    latestPreferredBot = preferredId
    if (loadingBots) return loadingBots
    if (!options.force && state.bots.status === 'ready') {
      const selected = state.bots.items.find((item) => item.id === preferredId)
        || state.bots.items.find((item) => item.id === state.bots.currentBotId)
        || state.bots.items[0] || null
      if (selected && selected.id !== state.bots.currentBotId) {
        if (state.chat.busy) {
          set({ bots: { ...state.bots, error: '对话进行中，请先停止并等待结束，再切换 Bot。' } })
          return null
        }
        activeRound += 1
        sessionsRequest += 1
        set({
          bots: { ...state.bots, currentBotId: selected.id, error: null },
          chat: initialChat(state.chat.noModel, selected.id),
          sessions: { status: 'idle', items: [], error: null },
        })
      }
      return selected
    }
    set({ bots: { ...state.bots, status: 'loading', error: null } })
    loadingPreferredBot = preferredId
    loadingBots = (async () => {
      try {
        const data = await botApi.list()
        const items = Array.isArray(data?.items) ? data.items.filter((item) => item && item.id) : []
        if (request !== botsRequest) {
          // A newer URL preference arrived while this request was in flight.
          if (latestPreferredBot) {
            const next = items.find((item) => item.id === latestPreferredBot) || null
            if (next && next.id !== state.bots.currentBotId && !state.chat.busy) {
              activeRound += 1
              sessionsRequest += 1
              set({
                bots: { status: 'ready', items, currentBotId: next.id, error: null },
                chat: initialChat(state.chat.noModel, next.id),
                sessions: { status: 'idle', items: [], error: null },
              })
            }
            return next
          }
          return state.bots.items.find((item) => item.id === state.bots.currentBotId) || null
        }
        const wanted = latestPreferredBot ?? state.bots.currentBotId
        const selected = items.find((item) => item.id === wanted)
          || items.find((item) => item.is_default)
          || items[0] || null
        const changed = Boolean(state.bots.currentBotId) && selected?.id !== state.bots.currentBotId
        if (changed && state.chat.busy) {
          const unavailable = items.length === 0 || !items.some((item) => item.id === state.bots.currentBotId)
          set({ bots: { ...state.bots, status: 'ready', items, error: unavailable ? '当前 Bot 已不可用，但对话仍在进行；请先停止并等待结束。' : '对话进行中，请先停止并等待结束，再切换 Bot。' } })
          return state.bots.items.find((item) => item.id === state.bots.currentBotId) || null
        }
        if (changed) {
          activeRound += 1
          sessionsRequest += 1
        }
        set({
          bots: { status: 'ready', items, currentBotId: selected?.id || null, error: null },
          chat: state.chat.botId ? (changed ? initialChat(state.chat.noModel, selected?.id || null) : state.chat) : { ...state.chat, botId: selected?.id || null },
          sessions: changed ? { status: 'idle', items: [], error: null } : state.sessions,
        })
        return selected
      } catch (error) {
        if (request === botsRequest) set({ bots: { ...state.bots, status: 'error', error: safeBotError(error, 'Bot 列表加载失败') } })
        return null
      } finally {
        loadingBots = null
      }
    })()
    return loadingBots
  }

  async function selectBot(id: string): Promise<boolean> {
    const nextId = String(id || '')
    if (!nextId || state.bots.currentBotId === nextId) return true
    if (state.chat.busy) {
      set({ bots: { ...state.bots, error: '对话进行中，请先停止并等待结束，再切换 Bot。' } })
      return false
    }
    const bot = state.bots.items.find((item) => item.id === nextId)
    if (!bot) return false
    botsRequest += 1
    latestPreferredBot = nextId
    activeRound += 1
    sessionsRequest += 1
    set({
      bots: { ...state.bots, currentBotId: nextId, error: null },
      chat: initialChat(state.chat.noModel, nextId),
      sessions: { status: 'idle', items: [], error: null },
    })
    return true
  }

  async function refreshBots(updatedBot?: Bot): Promise<Bot[]> {
    const request = ++botsRequest
    latestPreferredBot = state.bots.currentBotId || undefined
    const data = await botApi.list()
    if (request !== botsRequest) return state.bots.items
    let items = Array.isArray(data?.items) ? data.items.filter((item) => item && item.id) : []
    if (updatedBot?.id) {
      items = items.filter((item) => item.id !== updatedBot.id)
      items = [...items, updatedBot]
    }
    const previousId = state.bots.currentBotId
    const previousBot = state.bots.items.find((item) => item.id === previousId)
      || (updatedBot?.id === previousId ? updatedBot : undefined)
    // Keep the current Bot object so an in-flight view/history survives the refresh.
    const retained = previousBot && !items.some((item) => item.id === previousId)
      ? [...items, updatedBot?.id === previousId ? updatedBot : previousBot]
      : items
    const nextId = previousId || items.find((item) => item.is_default)?.id || items[0]?.id || null
    const changed = nextId !== previousId
    if (state.chat.busy && previousBot && !items.some((item) => item.id === previousId)) {
      const fallback = items.find((item) => item.is_default) || items[0] || null
      set({
        bots: { ...state.bots, status: 'ready', items, currentBotId: previousId, error: '当前 Bot 已不可用，但对话仍在进行；请先停止并等待结束。' },
        chat: { ...state.chat, fallbackBotId: fallback?.id || null },
      })
      return items
    }
    if (!state.chat.busy && previousBot && !items.some((item) => item.id === previousId)) {
      const fallback = items.find((item) => item.is_default) || items[0] || null
      activeRound += 1
      sessionsRequest += 1
      set({
        bots: { ...state.bots, status: 'ready', items, currentBotId: fallback?.id || null, error: '当前 Bot 已不可用，请重新选择。' },
        chat: initialChat(state.chat.noModel, fallback?.id || null),
        sessions: { status: 'idle', items: [], error: null },
      })
      return items
    }
    if (changed && state.chat.busy) {
      // Never replace a streaming A conversation with B (or clear A) during refresh.
      const unavailable = !items.some((item) => item.id === previousId)
      set({ bots: { ...state.bots, status: 'ready', items: retained, error: unavailable ? '当前 Bot 已不可用，但对话仍在进行；请先停止并等待结束。' : '对话进行中，请先停止并等待结束，再切换 Bot。' } })
      return retained
    }
    if (changed) {
      activeRound += 1
      sessionsRequest += 1
    }
    set((current) => ({
      bots: { ...current.bots, status: 'ready', items: retained, currentBotId: nextId },
      ...(changed ? {
        chat: initialChat(current.chat.noModel, nextId),
        sessions: { status: 'idle', items: [], error: null },
      } : {}),
    }))
    return retained
  }

  async function loadSessions(options: { limit?: number } = {}): Promise<AgentSession[]> {
    if (state.sessions.status === 'loading') return state.sessions.items
    const botId = state.bots.currentBotId || 'bot_default_1'
    const request = ++sessionsRequest
    const limit = Number.isFinite(Number(options.limit))
      ? Math.max(1, Math.floor(Number(options.limit)))
      : SESSION_LIMIT
    updateSessions({ status: 'loading', error: null })
    try {
      const data = await api.get<{ items?: AgentSession[] }>('/bot/sessions', { query: { bot_id: botId, limit } })
      const items = data && Array.isArray(data.items)
        ? data.items.filter((item) => item && item.id && (!item.bot_id || item.bot_id === botId))
        : []
      if (request !== sessionsRequest || state.bots.currentBotId !== botId) return []
      updateSessions({ status: 'ready', items, error: null })
      return items
    } catch (error) {
      if (request === sessionsRequest && state.bots.currentBotId === botId) {
        updateSessions({ status: 'error', error: errorText(error) })
      }
      return []
    }
  }

  async function openSession(id: string): Promise<boolean> {
    const sessionId = String(id == null ? '' : id)
    const botId = state.bots.currentBotId || 'bot_default_1'
    if (!sessionId || !botId) return false
    if (state.chat.busy) return false
    const request = ++sessionsRequest
    try {
      const data = await api.get<{ item?: AgentSession; messages?: unknown }>(
        '/bot/sessions/' + encodeURIComponent(sessionId),
        { query: { bot_id: botId } },
      )
      if (!data || !data.item || request !== sessionsRequest || state.bots.currentBotId !== botId) return false
      if (data.item.bot_id && data.item.bot_id !== botId) throw new ApiError({ kind: 'http', status: 404, code: 'bot_mismatch', message: '会话不属于当前 Bot' })
      const mapped = chatFromMessages(data.messages)
      const lastUserIndex = lastIndexWhere(mapped.items, (item) => item.kind === 'user')
      const lastUser = lastUserIndex >= 0 ? (mapped.items[lastUserIndex] as ChatUserItem).text : null
      const current = state.chat
      updateChat({
        ...initialChat(current.noModel),
        botId,
        sessionId: data.item.id,
        history: mapped.history,
        items: mapped.items,
        foot: '已载入会话',
        lastUser,
      })
      updateSessions((sessions) => ({
        items: upsertSessionItem(sessions.items.filter((item) => !item.bot_id || item.bot_id === botId), data.item as AgentSession),
        error: null,
      }))
      return true
    } catch (error) {
      if (request === sessionsRequest && state.bots.currentBotId === botId) {
        updateChat((chat) => ({
          foot: '载入会话失败',
          tone: 'warn',
          items: [...chat.items, errorItem(safeBotError(error, '会话载入失败'), false)],
        }))
      }
      return false
    }
  }

  async function deleteSession(id: string): Promise<{ ok: boolean; error?: string }> {
    const sessionId = String(id == null ? '' : id)
    const botId = state.bots.currentBotId || 'bot_default_1'
    if (!sessionId || !botId) return { ok: false, error: '缺少会话 id' }
    const current = state.chat
    if (current.sessionId === sessionId && current.busy) {
      const message = '正在回答，先停止再删除'
      updateSessions({ error: message })
      return { ok: false, error: message }
    }
    try {
      await api.del('/bot/sessions/' + encodeURIComponent(sessionId), { query: { bot_id: botId } })
    } catch (error) {
      const message = safeBotError(error, '删除会话失败')
      updateSessions({ error: message })
      return { ok: false, error: message }
    }
    if (state.bots.currentBotId !== botId) return { ok: false, error: 'Bot 已切换，请刷新会话列表' }
    const wasCurrent = state.chat.sessionId === sessionId
    updateSessions((sessions) => ({
      items: sessions.items.filter((item) => !item || item.id !== sessionId),
      error: null,
    }))
    if (wasCurrent) updateChat(initialChat(state.chat.noModel, botId))
    return { ok: true }
  }

  async function checkModels(options: { force?: boolean } = {}): Promise<unknown[] | null> {
    if (checkedModels && options.force !== true) return null
    try {
      const data = await api.get<{ items?: unknown[] }>('/providers')
      const items = data && Array.isArray(data.items) ? data.items : []
      checkedModels = true
      updateChat({ noModel: items.length === 0 })
      return items
    } catch {
      /* 网络或 500：这次不换文案，下次展开再试 */
      return null
    }
  }

  return {
    subscribe(listener: () => void) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    get: () => state,
    send,
    retry,
    continueChat,
    cancel,
    decideApproval,
    newChat,
    loadBots,
    selectBot,
    refreshBots,
    loadSessions,
    openSession,
    deleteSession,
    setOpen,
    toggle,
    setWidth,
    setPage,
    setPermission,
    checkModels,
  }
}

/* ---------- 单例与 React 绑定 ---------- */

let current: AgentStore | null = null

export function configureAgentStore(options: AgentStoreOptions): AgentStore {
  current = createAgentStore(options)
  return current
}

export function getAgentStore(): AgentStore {
  if (!current) throw new Error('Bot store 尚未配置')
  return current
}

export function resetAgentStore(): void {
  current = null
}

export function useAgentStore(): AgentStore {
  const { api } = useServices()
  if (!current) current = createAgentStore({ api })
  return current
}

export function useAgentState(): AgentState {
  const store = useAgentStore()
  return useSyncExternalStore(store.subscribe, store.get, store.get)
}

export { REF_FIELDS }