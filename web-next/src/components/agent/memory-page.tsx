/* 当前 Bot 的显式记忆 CRUD。页面只在记忆页签挂载，因此未激活时不请求。 */

import { useEffect, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { BookmarkIcon, Loader2Icon, PencilIcon, PlusIcon, RefreshCwIcon, Trash2Icon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import { useConfirm } from '@/components/confirm-dialog'
import { EmptyState } from '@/components/empty-state'
import {
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemMedia,
  ItemTitle,
} from '@/components/ui/item'
import { useServices } from '@/lib/services'
import { ApiError } from '@/lib/api'
import { useAgentState } from '@/lib/agent/store'
import {
  BOT_MEMORY_CONTENT_MAX,
  BOT_MEMORY_TITLE_MAX,
  createBotApi,
  safeBotError,
  type BotMemory,
  type MemoryInput,
} from '@/lib/agent/bots'

const EMPTY: MemoryInput = { title: '', content: '', source_session_id: null }

export function MemoryPage() {
  const { api, status } = useServices()
  const state = useAgentState()
  const botId = state.bots.currentBotId
  const client = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [editing, setEditing] = useState<BotMemory | 'new' | null>(null)
  const [form, setForm] = useState<MemoryInput>(EMPTY)
  const [error, setError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)

  const query = useQuery({
    queryKey: ['agent', 'memories', botId],
    queryFn: () => createBotApi(api).memories(botId!),
    enabled: status === 'authed' && Boolean(botId),
  })

  useEffect(() => {
    setEditing(null)
    setError(null)
    setForm(EMPTY)
  }, [botId])

  function begin(memory?: BotMemory) {
    setForm(memory ? { title: memory.title, content: memory.content, source_session_id: memory.source_session_id } : EMPTY)
    setError(null)
    setEditing(memory || 'new')
  }

  async function save() {
    if (!editing || !botId || saving) return
    if (!form.title.trim() || !form.content.trim()) {
      setError('请填写记忆标题和内容。')
      return
    }
    setSaving(true)
    setError(null)
    try {
      const input = editing === 'new' ? form : {
        ...(form.title !== editing.title ? { title: form.title } : {}),
        ...(form.content !== editing.content ? { content: form.content } : {}),
      }
      const data = editing === 'new'
        ? await createBotApi(api).createMemory(botId, input as MemoryInput)
        : await createBotApi(api).updateMemory(botId, editing.id, input)
      void data
      setEditing(null)
      await client.invalidateQueries({ queryKey: ['agent', 'memories', botId] })
    } catch (reason) {
      setError(safeBotError(reason, '保存记忆失败，请重试。'))
      // Rejected input may contain a secret: do not keep it in the form after surfacing the safe error.
      if (reason instanceof ApiError && reason.code === 'invalid_memory') setForm(EMPTY)
    } finally {
      setSaving(false)
    }
  }

  async function remove(memory: BotMemory) {
    if (!botId) return
    const ok = await confirm({
      title: `删除记忆「${memory.title}」`,
      body: '删除后，该 Bot 后续的对话不会再使用这条记忆。此操作无法撤销。',
      confirmLabel: '删除记忆',
      tone: 'danger',
    })
    if (!ok) return
    setError(null)
    try {
      await createBotApi(api).deleteMemory(botId, memory.id)
      await client.invalidateQueries({ queryKey: ['agent', 'memories', botId] })
    } catch (reason) {
      setError(safeBotError(reason, '删除记忆失败，请重试。'))
    }
  }

  if (!botId) {
    return (
      <section className="rounded-xl border border-border bg-card p-6">
        <h2 className="text-base font-semibold">记忆</h2>
        <p className="mt-2 text-sm text-ink-3" role="status">{state.bots.status === 'loading' ? '正在加载 Bot…' : state.bots.error || '没有可用 Bot。'}</p>
        {state.bots.status === 'error' ? <Button className="mt-3" variant="outline" onClick={() => void query.refetch()}>重试</Button> : null}
      </section>
    )
  }

  const memories = Array.isArray(query.data?.items) ? query.data.items : []
  return (
    <section className="flex min-w-0 flex-col gap-3 rounded-xl border border-border bg-card p-3 sm:p-4" aria-label="Bot 记忆">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0">
          <h2 className="text-base font-semibold">记忆</h2>
          <p className="text-sm text-ink-3">这里管理 Bot 的显式记忆；单 Bot 模式下没有按 Bot 隔离的列表。</p>
        </div>
        <div className="flex gap-2">
          <Button variant="outline" size="sm" disabled={query.isFetching} onClick={() => void query.refetch()}><RefreshCwIcon data-icon="inline-start" />刷新</Button>
          <Button size="sm" onClick={() => begin()}><PlusIcon data-icon="inline-start" />新增记忆</Button>
        </div>
      </div>
      {error ? <Alert variant="destructive"><AlertTitle>操作未完成</AlertTitle><AlertDescription role="alert">{error}</AlertDescription></Alert> : null}
      {query.isError ? (
        <Alert variant="destructive">
          <AlertTitle>记忆加载失败</AlertTitle>
          <AlertDescription>{safeBotError(query.error, '记忆加载失败，请重试。')}</AlertDescription>
          <AlertAction><Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button></AlertAction>
        </Alert>
      ) : null}
      {query.isPending ? <p role="status" className="flex items-center gap-2 text-sm text-ink-3"><Loader2Icon className="size-4 animate-spin" />正在加载记忆…</p> : null}
      {query.data && !memories.length ? (
        <EmptyState title="还没有记忆" body="把需要长期保留的偏好写在这里。不要填写模型 Key、密码或私钥。" action={<Button onClick={() => begin()}>新增第一条记忆</Button>} />
      ) : null}
      {memories.length ? (
        <ul className="grid min-w-0 gap-2 md:grid-cols-2" aria-label="记忆列表">
          {memories.map((memory) => (
            <li key={memory.id} data-memory-id={memory.id} className="min-w-0">
              <Item variant="outline" className="h-full flex-col items-stretch gap-2 rounded-lg p-3">
                <div className="flex min-w-0 items-start gap-2">
                  <ItemMedia variant="icon" className="mt-0.5 text-primary">
                    <BookmarkIcon aria-hidden="true" />
                  </ItemMedia>
                  <ItemContent className="gap-1">
                    <ItemTitle className="line-clamp-none break-words text-sm font-medium">{memory.title}</ItemTitle>
                    <ItemDescription className="line-clamp-none break-words whitespace-pre-wrap text-sm text-ink-2">
                      {memory.content}
                    </ItemDescription>
                  </ItemContent>
                </div>
                <ItemActions className="mt-auto flex-wrap gap-2">
                  <Button variant="outline" size="sm" aria-label={`编辑记忆 ${memory.title}`} onClick={() => begin(memory)}><PencilIcon />编辑</Button>
                  <Button variant="ghost" size="sm" className="text-danger" aria-label={`删除记忆 ${memory.title}`} onClick={() => void remove(memory)}><Trash2Icon />删除</Button>
                </ItemActions>
              </Item>
            </li>
          ))}
        </ul>
      ) : null}
      {editing ? (
        <Dialog open onOpenChange={(next) => { if (!next && !saving) setEditing(null) }}>
          <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
            <DialogHeader>
              <DialogTitle>{editing === 'new' ? '新增记忆' : '编辑记忆'}</DialogTitle>
              <DialogDescription>记忆会作为数据上下文提供给 Bot，不是系统指令，也不会提高它的权限。</DialogDescription>
            </DialogHeader>
            <div className="flex min-w-0 flex-col gap-3">
              <Field>
                <FieldLabel htmlFor="memory-title">标题</FieldLabel>
                <Input id="memory-title" maxLength={BOT_MEMORY_TITLE_MAX} value={form.title} onChange={(event) => setForm({ ...form, title: event.target.value })} />
                <FieldDescription>{form.title.length}/{BOT_MEMORY_TITLE_MAX}</FieldDescription>
              </Field>
              <Field>
                <FieldLabel htmlFor="memory-content">内容</FieldLabel>
                <Textarea id="memory-content" maxLength={BOT_MEMORY_CONTENT_MAX} rows={7} className="max-h-64 min-h-32 resize-y" value={form.content} onChange={(event) => setForm({ ...form, content: event.target.value })} />
                <FieldDescription>{form.content.length}/{BOT_MEMORY_CONTENT_MAX}</FieldDescription>
              </Field>
              <p className="text-xs text-ink-3">请勿填写密码、私钥、API Key 或 root 凭据。疑似密钥内容会被安全拒绝。</p>
              {error ? <Alert variant="destructive"><AlertDescription role="alert">{error}</AlertDescription></Alert> : null}
            </div>
            <DialogFooter>
              <Button variant="outline" disabled={saving} onClick={() => setEditing(null)}>取消</Button>
              <Button disabled={saving} onClick={() => void save()}>{saving ? '保存中…' : '保存记忆'}</Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      ) : null}
      {confirmDialog}
    </section>
  )
}
