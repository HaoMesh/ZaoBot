/* 对话本体：整页与 Dock 共用同一份 store 状态，只差发送键的形态与顶部工具行。
 *
 * 聊天原语来自 shadcn：MessageScroller（滚动跟随/锚定/跳到最新）、Message、Bubble、
 * Trace（工具行/思考态）、Marker（已停止等系统注记）、InputGroup（语音+输入+发送）、
 * Item（待批准确认）。不自己写 useStickToBottom 或输入框外壳。
 * 消息内的 Markdown 由本地 AST 解析器渲染（表格/代码/链接/粗体），流式期间
 * 每帧重新解析。 */

import { useEffect, useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router'
import {
  ActivityIcon,
  AlertCircleIcon,
  ArrowUpIcon,
  ArrowUpRightIcon,
  BotIcon,
  CheckIcon,
  CopyIcon,
  HardDriveIcon,
  Loader2Icon,
  MemoryStickIcon,
  MicIcon,
  RefreshCwIcon,
  ServerCrashIcon,
  ShieldAlertIcon,
  ShieldCheckIcon,
  SparklesIcon,
  SquareIcon,
  Volume2Icon,
  XIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Bubble,
  BubbleContent,
} from '@/components/ui/bubble'
import {
  Message,
  MessageContent,
} from '@/components/ui/message'
import {
  MessageScroller,
  MessageScrollerButton,
  MessageScrollerContent,
  MessageScrollerItem,
  MessageScrollerProvider,
  MessageScrollerViewport,
} from '@/components/ui/message-scroller'
import { Marker, MarkerContent } from '@/components/ui/marker'
import {
  Trace,
  TraceCollapsible,
  TraceCollapsibleContent,
  TraceCollapsibleTrigger,
  TraceDescription,
  TraceIcon,
  TraceLine,
  TraceTitle,
} from '@/components/ui/trace'
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupTextarea,
} from '@/components/ui/input-group'
import { AgentContextCard } from './context-card'
import { AgentModelSelector } from './model-selector'
import { AgentPermissionSelect } from './permission-select'
import {
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemMedia,
  ItemTitle,
} from '@/components/ui/item'
import { CodeBlock, CodeBlockContent } from '@/components/ui/code-block'
import { EmptyState } from '@/components/empty-state'
import { RunReportDialog } from '@/components/run-report-dialog'
import {
  defaultSelectionLabel,
  removeContextSelection,
  useContextSelections,
} from '@/lib/context'
import { unwrapRun } from '@/lib/run-queries'
import { statusLabel, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { cn } from '@/lib/utils'
import {
  EMPTY_BODY,
  EMPTY_TITLE,
  EXTRA_SCENARIOS,
  NO_MODEL_BODY,
  NO_MODEL_TITLE,
  SUGGESTIONS,
  STOPPED_NOTE,
  INTERRUPTED_NOTE,
} from '@/lib/agent/constants'
import {
  refHref,
  sessionTitle,
  useAgentState,
  useAgentStore,
  type AgentRef,
  type ChatApprovalItem,
  type ChatAssistantItem,
  type ChatErrorItem,
  type ChatItem,
  type ChatRunItem,
  type ChatToolItem,
} from '@/lib/agent/store'
import { Markdown } from './markdown'

function toolStatusText(item: ChatToolItem): string {
  if (item.status === 'ok') return `完成 · ${item.elapsed ?? 0}ms`
  if (item.status === 'failed') return `失败 · ${item.elapsed ?? 0}ms`
  return '运行中…'
}

function clip(text: string, max: number): string {
  const chars = Array.from(text)
  return chars.length > max ? chars.slice(0, max).join('') + '…' : text
}

/* ---------- 语音：浏览器原生能力，不经过面板服务器 ---------- */

interface SpeechResultLike { transcript: string }
interface SpeechEventLike { results: ArrayLike<ArrayLike<SpeechResultLike>> }
interface SpeechRecognitionLike {
  lang: string
  interimResults: boolean
  continuous: boolean
  onresult: ((event: SpeechEventLike) => void) | null
  onerror: ((event: { error?: string }) => void) | null
  onend: (() => void) | null
  start(): void
  stop(): void
  abort(): void
}
type SpeechRecognitionCtor = new () => SpeechRecognitionLike

function speechRecognitionCtor(): SpeechRecognitionCtor | null {
  if (typeof window === 'undefined') return null
  const w = window as unknown as {
    SpeechRecognition?: SpeechRecognitionCtor
    webkitSpeechRecognition?: SpeechRecognitionCtor
  }
  return w.SpeechRecognition || w.webkitSpeechRecognition || null
}

/** 朗读前去掉代码块、链接目标与 Markdown 符号；代码不朗读。 */
function speakableText(text: string): string {
  return text
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/`([^`]*)`/g, '$1')
    .replace(/!\[[^\]]*\]\([^)]*\)/g, ' ')
    .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/^[#>\-*+\s]+/gm, '')
    .replace(/[*_~]/g, '')
    .trim()
}

function VoiceInputButton({ onText, onError }: { onText: (text: string) => void; onError: (text: string | null) => void }) {
  const [Ctor] = useState(speechRecognitionCtor)
  const [listening, setListening] = useState(false)
  const recognition = useRef<SpeechRecognitionLike | null>(null)

  useEffect(() => () => recognition.current?.abort(), [])
  if (!Ctor) return null
  const Recognition = Ctor

  function toggle() {
    if (listening) {
      recognition.current?.stop()
      setListening(false)
      return
    }
    const next = new Recognition()
    next.lang = document.documentElement.lang || navigator.language || 'zh-CN'
    next.interimResults = false
    next.continuous = false
    next.onresult = (event) => {
      let text = ''
      for (let i = 0; i < event.results.length; i += 1) {
        const alternatives = event.results[i]
        if (alternatives?.[0]?.transcript) text += alternatives[0].transcript
      }
      if (text.trim()) onText(text.trim())
    }
    next.onerror = (event) => {
      setListening(false)
      onError(event.error ? `语音输入失败：${event.error}` : '语音输入失败')
    }
    next.onend = () => setListening(false)
    recognition.current = next
    onError(null)
    setListening(true)
    next.start()
  }

  return (
    <Button
      type="button"
      variant={listening ? 'destructive' : 'ghost'}
      size="icon-sm"
      className="agent-voice shrink-0 rounded-full"
      aria-label={listening ? '停止语音输入' : '语音输入'}
      title={listening ? '停止语音输入' : '语音输入（使用浏览器语音服务）'}
      onClick={toggle}
    >
      {listening ? <SquareIcon /> : <MicIcon />}
    </Button>
  )
}

function ReadAloudButton({ text }: { text: string }) {
  const [env] = useState(() => {
    if (typeof window === 'undefined') return null
    const synth = (window as unknown as { speechSynthesis?: SpeechSynthesis }).speechSynthesis
    const Utterance = (window as unknown as { SpeechSynthesisUtterance?: typeof SpeechSynthesisUtterance }).SpeechSynthesisUtterance
    return synth && Utterance ? { synth, Utterance } : null
  })
  const [speaking, setSpeaking] = useState(false)
  useEffect(() => () => env?.synth.cancel(), [env])
  const readable = speakableText(text)
  if (!env || !readable) return null

  function toggle() {
    if (!env) return
    if (speaking) {
      env.synth.cancel()
      setSpeaking(false)
      return
    }
    env.synth.cancel()
    const utterance = new env.Utterance(readable)
    utterance.lang = document.documentElement.lang || navigator.language || 'zh-CN'
    utterance.onend = () => setSpeaking(false)
    utterance.onerror = () => setSpeaking(false)
    env.synth.speak(utterance)
    setSpeaking(true)
  }

  return (
    <Button
      type="button"
      variant="ghost"
      size="xs"
      className="h-6 gap-1 px-1.5 text-xs text-ink-3 opacity-70 transition-opacity hover:text-foreground hover:opacity-100"
      aria-label={speaking ? '停止朗读' : '朗读回答'}
      onClick={toggle}
    >
      {speaking ? <SquareIcon className="size-3 text-primary" /> : <Volume2Icon className="size-3" />}
      {speaking ? '停止' : '朗读'}
    </Button>
  )
}

function ToolRow({ item }: { item: ChatToolItem }) {
  const status = item.status === 'failed' ? 'error' : item.status === 'running' ? 'running' : undefined
  const summary = item.preview || item.args
  const line = (
    <TraceLine status={status} className="agent-tool" data-tool-id={item.id} data-status={item.status}>
      <TraceIcon>
        {item.status === 'running' ? (
          <Loader2Icon className="animate-spin" aria-hidden="true" />
        ) : item.status === 'ok' ? (
          <CheckIcon aria-hidden="true" />
        ) : (
          <AlertCircleIcon aria-hidden="true" />
        )}
      </TraceIcon>
      <TraceTitle className="agent-tool__name">{item.name}</TraceTitle>
      <TraceDescription className="agent-tool__state max-w-[52ch] truncate">
        {toolStatusText(item)}
        {summary ? ` · ${clip(summary, 64)}` : ''}
      </TraceDescription>
    </TraceLine>
  )

  if (!item.preview && !item.args) return line
  return (
    <TraceCollapsible>
      <TraceCollapsibleTrigger>{line}</TraceCollapsibleTrigger>
      <TraceCollapsibleContent>
        <div className="flex flex-col gap-1.5">
          <p className="agent-tool__args mono text-xs text-ink-3">{item.args}</p>
          {item.preview && item.preview !== item.args ? (
            <CodeBlock size="sm">
              <CodeBlockContent wrap className="max-h-64">
                {item.preview}
              </CodeBlockContent>
            </CodeBlock>
          ) : null}
        </div>
      </TraceCollapsibleContent>
    </TraceCollapsible>
  )
}

function ToolTrace({ items }: { items: ChatToolItem[] }) {
  return (
    <Message align="start">
      <MessageContent>
        <Trace aria-label="工具调用">
          {items.map((item) => (
            <ToolRow key={item.id + ':' + item.name} item={item} />
          ))}
        </Trace>
      </MessageContent>
    </Message>
  )
}

/** 首个 token 到达前的等待态；Text 一来就由 AssistantBody 接管。 */
function ThinkingTrace() {
  return (
    <Message align="start">
      <MessageContent>
        <Trace aria-label="助手状态">
          <TraceLine status="running" className="agent-thinking">
            <TraceIcon>
              <SparklesIcon aria-hidden="true" />
            </TraceIcon>
            <TraceTitle>正在思考</TraceTitle>
          </TraceLine>
        </Trace>
      </MessageContent>
    </Message>
  )
}

function approvalStatusText(status: ChatApprovalItem['status']): string {
  if (status === 'approved') return '已批准'
  if (status === 'denied') return '已拒绝，工具未执行'
  if (status === 'expired') return '已过期，工具未执行'
  if (status === 'cancelled') return '已取消'
  return ''
}

function ApprovalBody({
  item,
  onDecide,
}: {
  item: ChatApprovalItem
  onDecide: (id: string, decision: 'approve' | 'deny') => void
}) {
  const name = item.name
  const risk = item.risk === 'write' ? '可写入' : '未知风险'
  const pending = item.status === 'pending'
  const sending = item.status === 'sending'
  const minutes = Math.max(1, Math.round(item.expiresIn / 60))
  return (
    <Item
      role="group"
      aria-label={`工具调用审批 ${name}`}
      variant="outline"
      className="agent-approval w-full rounded-xl border-warn/40 bg-warn-soft p-3.5"
      data-approval-id={item.id}
      data-status={item.status}
    >
      <ItemMedia
        variant="icon"
        aria-hidden="true"
        className="mt-0.5 grid size-7 shrink-0 place-items-center self-start rounded-lg bg-warn/10 text-warn"
      >
        <ShieldAlertIcon className="size-4" />
      </ItemMedia>
      <ItemContent className="min-w-0 gap-0">
        <ItemTitle className="line-clamp-none flex-wrap text-sm font-semibold text-foreground">
          需要批准：<span className="mono break-all">{name}</span>
        </ItemTitle>
        <ItemDescription className="mt-0.5 text-xs text-ink-2">
          {item.connector ? `${item.connector} · ` : ''}{risk}
        </ItemDescription>
        {item.args ? (
          <p className="mono mt-1.5 break-all rounded-md bg-card/60 px-2 py-1.5 text-xs text-ink-2">
            {clip(item.args, 160)}
          </p>
        ) : null}
        <p className="mt-1.5 text-xs leading-relaxed text-ink-3">
          只对这一次调用有效，{minutes} 分钟内有效
        </p>
        {item.error ? (
          <p role="alert" className="mt-1 text-xs text-danger">{item.error}</p>
        ) : null}
        <ItemActions className="mt-2.5 flex flex-wrap gap-2">
          {pending || sending ? (
            <>
              <Button
                type="button"
                size="sm"
                disabled={sending}
                aria-label={`批准工具调用 ${name}`}
                onClick={() => onDecide(item.id, 'approve')}
              >
                批准执行
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={sending}
                aria-label={`拒绝工具调用 ${name}`}
                onClick={() => onDecide(item.id, 'deny')}
              >
                拒绝
              </Button>
              {sending ? (
                <span className="flex items-center gap-1 text-xs text-ink-3">
                  <Loader2Icon className="size-3 animate-spin" aria-hidden="true" />
                  正在提交…
                </span>
              ) : null}
            </>
          ) : (
            <span className={cn('text-xs font-medium', item.status === 'approved' ? 'text-ok' : 'text-ink-3')}>
              {approvalStatusText(item.status)}
            </span>
          )}
        </ItemActions>
      </ItemContent>
    </Item>
  )
}

function RefTrace({ refs }: { refs: AgentRef[] }) {
  if (!refs.length) return null
  return (
    <Trace aria-label="相关对象" className="agent-refs mt-1">
      {refs.map((ref) => {
        const href = refHref(ref)
        if (!href) return null
        const line = (
          <TraceLine>
            <TraceIcon>
              <ArrowUpRightIcon aria-hidden="true" />
            </TraceIcon>
            <TraceTitle>{ref.label}</TraceTitle>
          </TraceLine>
        )
        return (
          <Link key={ref.kind + ':' + ref.id} to={href} className="no-underline">
            {line}
          </Link>
        )
      })}
    </Trace>
  )
}

function CopyAnswerButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false)
  if (!text.trim()) return null

  async function handleCopy() {
    try {
      await navigator.clipboard?.writeText(text)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1800)
    } catch {
      /* 忽略无剪贴板权限时的降级 */
    }
  }

  return (
    <Button
      type="button"
      variant="ghost"
      size="xs"
      className="h-6 gap-1 px-1.5 text-xs text-ink-3 opacity-70 transition-opacity hover:text-foreground hover:opacity-100"
      aria-label="复制回答"
      onClick={() => void handleCopy()}
    >
      {copied ? <CheckIcon className="size-3 text-ok" /> : <CopyIcon className="size-3" />}
      {copied ? '已复制' : '复制'}
    </Button>
  )
}

function AssistantBody({ item }: { item: ChatAssistantItem }) {
  return (
    <div className="zaobot-enter flex flex-col gap-1">
      <Bubble variant="ghost" align="start" className="max-w-full">
        <BubbleContent className="agent-bubble agent-bubble--md px-0 py-0">
          <Markdown text={item.text} />
        </BubbleContent>
      </Bubble>
      <div className="flex items-center gap-2">
        <CopyAnswerButton text={item.text} />
        <ReadAloudButton text={item.text} />
      </div>
      <RefTrace refs={item.refs || []} />
      {item.stopped ? (
        <Marker variant="separator" className="agent-stopped">
          <MarkerContent>{STOPPED_NOTE}</MarkerContent>
        </Marker>
      ) : null}
      {item.interrupted && !item.stopped ? (
        <Marker variant="separator" className="agent-interrupted">
          <MarkerContent>{INTERRUPTED_NOTE}</MarkerContent>
        </Marker>
      ) : null}
    </div>
  )
}

function ErrorBody({
  item,
  index,
  onRetry,
}: {
  item: ChatErrorItem
  index: number
  onRetry: (index: number) => void
}) {
  return (
    <div role="alert" className="agent-msg--error">
      <Bubble variant="destructive" align="start">
        <BubbleContent className="agent-bubble flex flex-col gap-1.5">
          <span className="agent-error__text whitespace-pre-wrap">{item.text}</span>
          {item.canRetry ? (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="agent-retry w-fit"
              onClick={() => onRetry(index)}
            >
              <RefreshCwIcon data-icon="inline-start" />
              重试
            </Button>
          ) : null}
        </BubbleContent>
      </Bubble>
    </div>
  )
}

function DraftBody({ draftId }: { draftId: string }) {
  return (
    <Alert>
      <AlertTitle>待批准提案</AlertTitle>
      <AlertDescription>
        <span className="mono agent-draft__id">{draftId}</span>
        <span className="mt-1 block text-xs text-ink-3">
          提案等待人工批准，批准前不会执行。打开
          <Link to="/approvals" className="underline underline-offset-2 hover:text-foreground">
            待批准页
          </Link>
          查看预演结果并批准或拒绝。
        </span>
      </AlertDescription>
    </Alert>
  )
}

function RunBody({ runId }: { runId: string }) {
  const { api } = useServices()
  const [open, setOpen] = useState(false)
  const query = useQuery({
    queryKey: ['runs', 'detail', runId],
    queryFn: () => api.get<{ run?: RunRecord } | RunRecord>('/runs/' + encodeURIComponent(runId)),
    staleTime: 0,
    retry: false,
  })
  const run = unwrapRun(query.data)
  const tone =
    run?.status === 'ok' ? 'ok' : run?.status === 'failed' ? 'danger' : 'pending'
  return (
    <>
      <Alert>
        <AlertTitle className="flex flex-wrap items-center gap-2">
          执行结果
          <Badge variant={tone === 'ok' ? 'ok' : tone === 'danger' ? 'danger' : 'neutral'}>
            {query.isPending ? '读取中…' : statusLabel(run?.status)}
          </Badge>
          <span className="mono text-xs text-ink-3">{runId}</span>
        </AlertTitle>
        <AlertDescription>
          {run?.playbook_name || run?.playbook_id || '剧本执行'}
          {run?.finished_at != null ? ' 已结束，完整报告在对话框里。' : ''}
        </AlertDescription>
        <AlertAction>
          <Button variant="outline" size="sm" disabled={!run} onClick={() => setOpen(true)}>
            查看报告
          </Button>
        </AlertAction>
      </Alert>
      {open && run ? <RunReportDialog run={run} onClose={() => setOpen(false)} /> : null}
    </>
  )
}

function ItemAvatar({ children, tone }: { children: React.ReactNode; tone?: 'error' }) {
  return (
    <span
      aria-hidden="true"
      className={cn(
        'grid size-8 shrink-0 place-items-center self-end rounded-full bg-muted text-xs font-semibold text-ink-2',
        tone === 'error' && 'bg-danger-soft text-danger',
      )}
    >
      {children}
    </span>
  )
}

/** Bot 头像：配置了 avatar 字母就用它，否则用机器人图标。 */
function BotAvatar({ avatar, tone }: { avatar?: string | null; tone?: 'error' }) {
  return <ItemAvatar tone={tone}>{avatar ? avatar.slice(0, 1) : <BotIcon className="size-4" />}</ItemAvatar>
}

interface TimelineRow {
  key: string
  node: React.ReactNode
  anchor: boolean
}

interface TimelineActions {
  continueChat: () => void
  retry: (index: number) => void
  decideApproval: (id: string, decision: 'approve' | 'deny') => void
  botAvatar: string | null
}

function timeline(items: ChatItem[], actions: TimelineActions): TimelineRow[] {
  const rows: TimelineRow[] = []
  let index = 0
  while (index < items.length) {
    const item = items[index]
    if (item.kind === 'tool') {
      const tools: ChatToolItem[] = []
      const start = index
      while (index < items.length && items[index].kind === 'tool') {
        tools.push(items[index] as ChatToolItem)
        index++
      }
      rows.push({
        key: `tools-${start}`,
        node: <ToolTrace items={tools} />,
        anchor: false,
      })
      continue
    }
    const key = `${item.kind}-${index}`
    if (item.kind === 'user') {
      rows.push({
        key,
        anchor: true,
        node: (
          <Message align="end">
            <ItemAvatar>你</ItemAvatar>
            <MessageContent className="items-end">
              <Bubble align="end">
                <BubbleContent className="agent-bubble whitespace-pre-wrap">{item.text}</BubbleContent>
              </Bubble>
            </MessageContent>
          </Message>
        ),
      })
    } else if (item.kind === 'assistant') {
      rows.push({
        key,
        anchor: false,
        node: (
          <Message key={key} align="start">
            <BotAvatar avatar={actions.botAvatar} />
            <MessageContent>
              <AssistantBody item={item} />
              {item.canContinue ? (
                <div className="flex justify-start">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    className="agent-continue w-fit"
                    onClick={actions.continueChat}
                  >
                    继续
                  </Button>
                </div>
              ) : null}
            </MessageContent>
          </Message>
        ),
      })
    } else if (item.kind === 'error') {
      rows.push({
        key,
        anchor: false,
        node: (
          <Message align="start">
            <ItemAvatar tone="error">!</ItemAvatar>
            <MessageContent>
              <ErrorBody item={item} index={index} onRetry={actions.retry} />
            </MessageContent>
          </Message>
        ),
      })
    } else if (item.kind === 'approval') {
      rows.push({
        key,
        anchor: false,
        node: (
          <Message align="start">
            <BotAvatar avatar={actions.botAvatar} />
            <MessageContent>
              <ApprovalBody item={item} onDecide={actions.decideApproval} />
            </MessageContent>
          </Message>
        ),
      })
    } else if (item.kind === 'draft') {
      rows.push({
        key,
        anchor: false,
        node: (
          <Message align="start">
            <BotAvatar avatar={actions.botAvatar} />
            <MessageContent>
              <DraftBody draftId={item.draftId} />
            </MessageContent>
          </Message>
        ),
      })
    } else if (item.kind === 'run') {
      rows.push({
        key,
        anchor: false,
        node: (
          <Message align="start">
            <BotAvatar avatar={actions.botAvatar} />
            <MessageContent>
              <RunBody runId={(item as ChatRunItem).runId} />
            </MessageContent>
          </Message>
        ),
      })
    }
    index++
  }
  return rows
}

/* ---------- 上下文 chip ---------- */

function ContextChips() {
  const selections = useContextSelections()
  if (!selections.length) return null
  return (
    <div className="agent-context flex flex-wrap gap-1.5" role="group" aria-label="对话上下文">
      {selections.map((selection) => {
        const label = selection.label || defaultSelectionLabel(selection)
        return (
          <Badge
            key={selection.kind + ':' + selection.id}
            variant="secondary"
            className="agent-context__chip gap-1 pr-1"
            data-kind={selection.kind}
            data-id={selection.id}
          >
            <span className="agent-context__label">{label}</span>
            <button
              type="button"
              className="agent-context__remove grid size-4 place-items-center rounded text-ink-3 hover:bg-muted hover:text-foreground"
              aria-label={`移除上下文：${label}`}
              title="本次发送不再带它"
              onClick={() => removeContextSelection(selection.kind)}
            >
              <XIcon className="size-3" aria-hidden="true" />
            </button>
          </Badge>
        )
      })}
    </div>
  )
}

const SUGGESTION_ICONS = [ActivityIcon, HardDriveIcon, ServerCrashIcon, MemoryStickIcon]

function EmptyChat({ noModel }: { noModel: boolean }) {
  const store = useAgentStore()
  if (noModel) {
    return (
      <EmptyState
        icon={BotIcon}
        className="agent-empty agent-empty--no-model"
        title={NO_MODEL_TITLE}
        body={NO_MODEL_BODY}
        action={
          <Button variant="outline" size="sm" asChild>
            <Link to="/bot?tab=settings">去配置模型</Link>
          </Button>
        }
      />
    )
  }
  return (
    <div className="agent-empty zaobot-enter mx-auto flex w-full max-w-[720px] flex-col items-center gap-6 py-6 text-center">
      <div className="flex flex-col items-center gap-3">
        <span className="grid size-11 place-items-center rounded-2xl bg-primary/10 text-primary" aria-hidden="true">
          <BotIcon className="size-5" />
        </span>
        <h2 className="text-xl font-semibold tracking-tight text-foreground">{EMPTY_TITLE}</h2>
        <p className="max-w-[52ch] text-sm leading-relaxed text-ink-3">{EMPTY_BODY}</p>
      </div>

      <div className="agent-suggestions flex flex-wrap justify-center gap-1.5">
        {SUGGESTIONS.map((item, idx) => {
          const Icon = SUGGESTION_ICONS[idx] ?? SparklesIcon
          return (
            <Button
              key={item.label}
              type="button"
              variant="outline"
              size="sm"
              className="agent-suggest zaobot-pill gap-1.5"
              data-q={item.q}
              onClick={() => void store.send(item.q)}
            >
              <Icon className="size-3.5 text-primary" aria-hidden="true" />
              {item.label}
            </Button>
          )
        })}
      </div>

      <div className="grid w-full grid-cols-1 gap-2 sm:grid-cols-3">
        {EXTRA_SCENARIOS.map((item) => (
          <button
            key={item.label}
            type="button"
            className="zaobot-card-interactive flex flex-col items-start gap-1.5 rounded-xl border border-border bg-card p-3.5 text-left"
            data-scenario={item.label}
            onClick={() => void store.send(item.q)}
          >
            <span className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
              <ShieldCheckIcon className="size-3.5 shrink-0 text-primary" aria-hidden="true" />
              {item.label}
            </span>
            <span className="line-clamp-2 text-xs leading-relaxed text-ink-3">{item.hint}</span>
          </button>
        ))}
      </div>
    </div>
  )
}

export interface AgentChatProps {
  full?: boolean
  className?: string
  inputId?: string
}

export function AgentChat({ full = false, className, inputId }: AgentChatProps) {
  const store = useAgentStore()
  const state = useAgentState()
  const chat = state.chat
  const selections = useContextSelections()
  const [value, setValue] = useState('')
  const [voiceError, setVoiceError] = useState<string | null>(null)
  const inputRef = useRef<HTMLTextAreaElement>(null)
  const wasBusy = useRef(false)

  function appendVoice(text: string) {
    setValue((current) => (current.trim() ? current.replace(/\s+$/, '') + ' ' + text : text))
  }

  useEffect(() => {
    const element = inputRef.current
    if (!element) return
    element.style.height = 'auto'
    element.style.height = Math.min(element.scrollHeight || 0, 160) + 'px'
  }, [value])

  useEffect(() => {
    if (wasBusy.current && !chat.busy && inputRef.current) inputRef.current.focus()
    wasBusy.current = chat.busy
  }, [chat.busy])

  // 整页对话打开即聚焦输入框；Dock 里不抢页面焦点。
  useEffect(() => {
    if (full) inputRef.current?.focus()
  }, [full])

  function submit() {
    const text = value.trim()
    // 回答中不发送：清空输入框会丢掉用户正在写的下一句。
    if (!text || chat.busy) return
    setValue('')
    if (inputRef.current) inputRef.current.style.height = ''
    void store.send(text)
  }

  function handleKeyDown(event: React.KeyboardEvent<HTMLTextAreaElement>) {
    const composing = event.nativeEvent.isComposing || event.keyCode === 229
    if (event.key === 'Enter' && !event.shiftKey && !composing) {
      event.preventDefault()
      submit()
    }
  }

  const currentBot = state.bots.items.find((item) => item.id === state.bots.currentBotId)
  const activeSession = chat.sessionId ? state.sessions.items.find((item) => item?.id === chat.sessionId) : undefined
  const rows = timeline(chat.items, {
    continueChat: () => {
      void store.continueChat()
    },
    retry: (index: number) => {
      void store.retry(index)
    },
    decideApproval: (id, decision) => {
      void store.decideApproval(id, decision)
    },
    botAvatar: currentBot?.avatar ?? null,
  })
  const resolvedInputId = inputId || (full ? 'agent-input' : 'dock-input')

  return (
    <div className={cn('agent-chat flex h-full min-h-0 flex-col', full && 'agent-chat--full', className)}>
      {!full ? (
        <div className="agent-chat__tools flex justify-end px-3 pt-2">
          <Button variant="ghost" size="icon-sm" aria-label="展开到整页" asChild>
            <Link to={(() => {
              const params = new URLSearchParams()
              const botId = state.bots.currentBotId
              if (botId) params.set('bot', botId)
              if (chat.sessionId) params.set('session', chat.sessionId)
              const query = params.toString()
              return '/bot' + (query ? '?' + query : '')
            })()}>
              <ArrowUpRightIcon />
            </Link>
          </Button>
        </div>
      ) : null}

      <MessageScrollerProvider autoScroll>
        <MessageScroller className="min-h-0 flex-1">
          <MessageScrollerViewport aria-label="对话记录" className="px-4 py-4">
            <MessageScrollerContent className="mx-auto w-full max-w-[820px] gap-4">
              {chat.items.length === 0 ? (
                <MessageScrollerItem>
                  <EmptyChat noModel={chat.noModel} />
                </MessageScrollerItem>
              ) : (
                <>
                  {rows.map((row) => (
                    <MessageScrollerItem key={row.key} messageId={row.key} scrollAnchor={row.anchor}>
                      {row.node}
                    </MessageScrollerItem>
                  ))}
                  {chat.busy && chat.items.at(-1)?.kind === 'user' ? (
                    <MessageScrollerItem key="thinking" messageId="thinking">
                      <ThinkingTrace />
                    </MessageScrollerItem>
                  ) : null}
                </>
              )}
            </MessageScrollerContent>
          </MessageScrollerViewport>
          <MessageScrollerButton aria-label="跳到最新" />
        </MessageScroller>
      </MessageScrollerProvider>

      <div className="agent-chat__composer mx-auto flex w-full max-w-[820px] flex-col gap-2 border-t border-border bg-card px-3 py-2.5">
        {selections.length ? <ContextChips /> : null}
        <form
          className="agent-chat__form flex flex-col gap-2"
          onSubmit={(event) => {
            event.preventDefault()
            submit()
          }}
        >
          <InputGroup className="agent-chat__input-group rounded-2xl">
            <InputGroupTextarea
              id={resolvedInputId}
              ref={inputRef}
              className="agent-chat__input max-h-40 min-h-[56px] px-3 pt-3"
              rows={2}
              placeholder={
                chat.busy
                  ? '回答中，可先写下一条；Enter 等回答结束再发送'
                  : 'Enter 发送，Shift+Enter 换行'
              }
              value={value}
              onChange={(event) => setValue(event.target.value)}
              onKeyDown={handleKeyDown}
            />
            {/* 模型 / 上下文 / 权限与发送同住在输入框底栏：语音在左，
                三个选择器和圆形发送键靠右；窄屏整组换行，不挡输入区。 */}
            <InputGroupAddon align="block-end" className="agent-chat__tools flex-wrap items-center gap-1 px-2 pb-2">
              <VoiceInputButton onText={appendVoice} onError={setVoiceError} />
              <div className="ml-auto flex min-w-0 flex-wrap items-center gap-1">
                <AgentModelSelector compact />
                <AgentContextCard compact />
                <AgentPermissionSelect compact note={false} />
                {chat.busy ? (
                  <InputGroupButton
                    variant="destructive"
                    size="icon-sm"
                    className="agent-send agent-send--stop rounded-full"
                    aria-label="停止"
                    title="停止这一轮回答"
                    onClick={() => void store.cancel()}
                  >
                    <SquareIcon />
                  </InputGroupButton>
                ) : (
                  <InputGroupButton
                    type="submit"
                    variant="default"
                    size="icon-sm"
                    className={cn('agent-send rounded-full', !value.trim() && 'opacity-50')}
                    aria-label="发送"
                    title={value.trim() ? '发送（Enter）' : '先输入内容'}
                    disabled={state.bots.status === 'loading' || state.bots.status === 'error'}
                    aria-disabled={!value.trim() || undefined}
                  >
                    <ArrowUpIcon />
                  </InputGroupButton>
                )}
              </div>
            </InputGroupAddon>
          </InputGroup>
        </form>
        <div
          className={cn(
            'agent-chat__status flex flex-wrap items-center gap-x-2 gap-y-1 text-xs',
            chat.tone === 'warn' ? 'text-warn' : 'text-ink-3',
          )}
          role="status"
        >
          {chat.busy ? (
            <span className="lamp lamp-ok lamp-live" aria-hidden="true" />
          ) : null}
          <span className="min-w-0">{chat.foot}</span>
          {!full && chat.sessionId ? (
            <span className="max-w-[16rem] shrink-0 truncate text-[11px] text-ink-3 opacity-70" title={chat.sessionId}>
              会话 · {activeSession ? sessionTitle(activeSession) : chat.sessionId.slice(0, 10)}
            </span>
          ) : null}
          {voiceError ? <span className="shrink-0 text-danger">{voiceError}</span> : null}
          {state.bots.error ? <span className="text-danger">{state.bots.error}</span> : null}
        </div>
      </div>
    </div>
  )
}