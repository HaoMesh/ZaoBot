/* 全局知识库：手写 Markdown 文档的 CRUD 与启用开关。
 *
 * 知识库不绑定任何一个 Bot，所有 Bot 共用同一份文档；文档只作为不可信
 * 上下文注入对话，不是系统指令，也不会扩大权限。 */

import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  BookOpenIcon,
  FileTextIcon,
  Loader2Icon,
  PencilIcon,
  PlusIcon,
  RefreshCwIcon,
  Trash2Icon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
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
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from '@/components/ui/item'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import {
  Trace,
  TraceCollapsible,
  TraceCollapsibleContent,
  TraceCollapsibleTrigger,
  TraceIcon,
  TraceLine,
  TraceTitle,
} from '@/components/ui/trace'
import { Markdown } from '@/components/agent/markdown'
import { useConfirm } from '@/components/confirm-dialog'
import { EmptyState } from '@/components/empty-state'
import { PageHeader } from '@/components/page-header'
import { ApiError } from '@/lib/api'
import { formatTimestamp } from '@/lib/env'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  BOT_KNOWLEDGE_CONTENT_MAX,
  BOT_KNOWLEDGE_TITLE_MAX,
  createBotApi,
  safeBotError,
  type KnowledgeDocument,
  type KnowledgeInput,
} from '@/lib/agent/bots'

const EMPTY: KnowledgeInput = { title: '', content: '', enabled: true }

interface KnowledgeResponse {
  items: KnowledgeDocument[]
}

const KNOWLEDGE_KEY = ['agent', 'knowledge'] as const

export function KnowledgePage() {
  const { api, status } = useServices()
  const client = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [editing, setEditing] = useState<KnowledgeDocument | 'new' | null>(null)
  const [form, setForm] = useState<KnowledgeInput>(EMPTY)
  const [error, setError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [toggling, setToggling] = useState<Record<string, boolean>>({})

  const query = useQuery({
    queryKey: KNOWLEDGE_KEY,
    queryFn: () => createBotApi(api).knowledge(),
    enabled: status === 'authed',
  })

  function begin(item?: KnowledgeDocument) {
    setForm(item ? { title: item.title, content: item.content, enabled: item.enabled } : EMPTY)
    setError(null)
    setEditing(item || 'new')
  }

  async function save() {
    if (!editing || saving) return
    if (!form.title.trim() || !form.content.trim()) {
      setError('请填写文档标题和内容。')
      return
    }
    setSaving(true)
    setError(null)
    try {
      if (editing === 'new') {
        await createBotApi(api).createKnowledge(form)
      } else {
        const input: Partial<KnowledgeInput> = {
          ...(form.title !== editing.title ? { title: form.title } : {}),
          ...(form.content !== editing.content ? { content: form.content } : {}),
        }
        await createBotApi(api).updateKnowledge(editing.id, input)
      }
      setEditing(null)
      await client.invalidateQueries({ queryKey: KNOWLEDGE_KEY })
    } catch (reason) {
      setError(safeBotError(reason, '保存文档失败，请重试。'))
      // 被拒绝的输入可能含密钥：显示安全文案后清空表单，不回显原文。
      if (reason instanceof ApiError && reason.code === 'invalid_knowledge') setForm(EMPTY)
    } finally {
      setSaving(false)
    }
  }

  async function toggleEnabled(item: KnowledgeDocument, enabled: boolean) {
    if (toggling[item.id]) return
    const key = KNOWLEDGE_KEY
    const previous = client.getQueryData<KnowledgeResponse>(key)
    setToggling((current) => ({ ...current, [item.id]: true }))
    setError(null)
    client.setQueryData<KnowledgeResponse>(key, (current) => current && Array.isArray(current.items)
      ? { ...current, items: current.items.map((entry) => (entry.id === item.id ? { ...entry, enabled } : entry)) }
      : current)
    try {
      const data = await createBotApi(api).updateKnowledge(item.id, { enabled })
      client.setQueryData<KnowledgeResponse>(key, (current) => current && Array.isArray(current.items)
        ? { ...current, items: current.items.map((entry) => (entry.id === item.id ? data.item : entry)) }
        : current)
    } catch (reason) {
      client.setQueryData(key, previous)
      toast.error(safeBotError(reason, '切换知识启用状态失败，请重试。'))
    } finally {
      setToggling((current) => {
        const next = { ...current }
        delete next[item.id]
        return next
      })
    }
  }

  async function remove(item: KnowledgeDocument) {
    const ok = await confirm({
      title: `删除文档「${item.title}」`,
      body: '删除后，所有 Bot 后续的对话都不再注入这篇文档。此操作无法撤销。',
      confirmLabel: '删除文档',
      tone: 'danger',
    })
    if (!ok) return
    setError(null)
    try {
      await createBotApi(api).deleteKnowledge(item.id)
      await client.invalidateQueries({ queryKey: KNOWLEDGE_KEY })
    } catch (reason) {
      setError(safeBotError(reason, '删除文档失败，请重试。'))
    }
  }

  const items = Array.isArray(query.data?.items) ? query.data.items : []
  const enabledDocs = items.filter((item) => item.enabled)

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="知识库"
        icon={BookOpenIcon}
        description="文档是你手写的 Markdown，所有 Bot 共用同一份知识库。它会作为不可信上下文注入对话，不会扩大权限。每篇最多 5000 字；对话时按更新时间最多注入 10 篇、共 15000 字。"
        actions={
          <Button size="sm" onClick={() => begin()}>
            <PlusIcon data-icon="inline-start" />新建文档
          </Button>
        }
      />

      <section className="flex min-w-0 flex-col gap-3 rounded-xl border border-border bg-card p-3 sm:p-4" aria-label="知识库文档">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="min-w-0">
              <h2 className="text-base font-semibold">文档</h2>
              <p className="text-sm text-ink-3">全局共用：所有 Bot 读取同一份知识库，不按 Bot 隔离。请勿填写密码、私钥或 API Key。</p>
            </div>
            <Button variant="outline" size="sm" disabled={query.isFetching} onClick={() => void query.refetch()}>
              <RefreshCwIcon data-icon="inline-start" />刷新
            </Button>
          </div>

          {error ? (
            <Alert variant="destructive">
              <AlertTitle>操作未完成</AlertTitle>
              <AlertDescription role="alert">{error}</AlertDescription>
            </Alert>
          ) : null}

          {query.isError ? (
            <Alert variant="destructive">
              <AlertTitle>知识文档加载失败</AlertTitle>
              <AlertDescription>{safeBotError(query.error, '知识文档加载失败，请重试。')}</AlertDescription>
              <AlertAction><Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button></AlertAction>
            </Alert>
          ) : null}

          {query.isPending ? (
            <p role="status" className="flex items-center gap-2 text-sm text-ink-3">
              <Loader2Icon className="size-4 animate-spin" />正在加载知识文档…
            </p>
          ) : null}

          {query.data && !items.length ? (
            <EmptyState
              icon={BookOpenIcon}
              title="还没有知识文档"
              body="把需要长期参考的操作笔记写成 Markdown。文档作为不可信上下文注入，不会提高 Bot 的权限；不要填写密码、私钥或 API Key。"
              action={<Button onClick={() => begin()}>新建第一篇文档</Button>}
            />
          ) : null}

          {enabledDocs.length ? (
            <TraceCollapsible className="rounded-lg border border-border bg-muted/20 px-3 py-2">
              <TraceCollapsibleTrigger className="w-full" aria-label={`对话时注入的文档（${enabledDocs.length}）`}>
                <TraceLine className="min-w-0 flex-1">
                  <TraceIcon><BookOpenIcon /></TraceIcon>
                  <TraceTitle className="font-medium text-foreground">对话时注入的文档（{enabledDocs.length}）</TraceTitle>
                </TraceLine>
              </TraceCollapsibleTrigger>
              <TraceCollapsibleContent>
                <Trace role="list" aria-label="对话时注入的文档标题">
                  {enabledDocs.map((doc) => (
                    <TraceLine key={doc.id} data-doc-id={doc.id}>
                      <TraceIcon><FileTextIcon /></TraceIcon>
                      <TraceTitle>{doc.title}</TraceTitle>
                    </TraceLine>
                  ))}
                </Trace>
              </TraceCollapsibleContent>
            </TraceCollapsible>
          ) : null}

          {items.length ? (
            <ul className="grid min-w-0 gap-2 md:grid-cols-2" aria-label="知识文档列表">
              {items.map((item) => (
                <Item asChild key={item.id} variant="outline" className="flex-col items-stretch gap-2.5 rounded-lg p-3">
                  <li className="min-w-0" data-knowledge-id={item.id}>
                    <div className="flex min-w-0 items-start gap-2.5">
                      <ItemMedia variant="icon" className="mt-0.5 grid size-8 shrink-0 place-items-center rounded-lg bg-primary/10 text-primary">
                        <FileTextIcon aria-hidden="true" />
                      </ItemMedia>
                      <ItemContent className="min-w-0 gap-0.5">
                        <div className="flex min-w-0 items-start justify-between gap-2">
                          <ItemTitle className="line-clamp-none w-full break-words">{item.title}</ItemTitle>
                          <Badge variant={item.enabled ? 'ok' : 'muted'}>{item.enabled ? '已启用' : '已停用'}</Badge>
                        </div>
                        <ItemDescription className="text-xs">更新于 {formatTimestamp(item.updated_at)}</ItemDescription>
                      </ItemContent>
                    </div>
                    <ItemDescription className="line-clamp-3 whitespace-pre-wrap text-sm text-ink-2">{item.content}</ItemDescription>
                    <ItemActions className="mt-auto flex-wrap gap-2">
                      <Button variant="outline" size="sm" aria-label={`编辑知识 ${item.title}`} onClick={() => begin(item)}>
                        <PencilIcon />编辑
                      </Button>
                      <Button variant="ghost" size="sm" className="text-danger" aria-label={`删除知识 ${item.title}`} onClick={() => void remove(item)}>
                        <Trash2Icon />删除
                      </Button>
                      <Switch
                        className="ml-auto"
                        checked={item.enabled}
                        disabled={Boolean(toggling[item.id])}
                        aria-label={`启用知识 ${item.title}`}
                        onCheckedChange={(checked) => void toggleEnabled(item, checked === true)}
                      />
                    </ItemActions>
                  </li>
                </Item>
              ))}
            </ul>
          ) : null}
      </section>

      {editing ? (
        <Dialog open onOpenChange={(next) => { if (!next && !saving) setEditing(null) }}>
          <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-3xl">
            <DialogHeader>
              <DialogTitle>{editing === 'new' ? '新建知识文档' : '编辑知识文档'}</DialogTitle>
              <DialogDescription>文档会作为不可信上下文注入所有 Bot 的对话，不会扩大权限；对话时按更新时间最多注入 10 篇、共 15000 字。</DialogDescription>
            </DialogHeader>
            <div className="flex min-w-0 flex-col gap-3">
              <Field>
                <FieldLabel htmlFor="knowledge-title">标题</FieldLabel>
                <Input
                  id="knowledge-title"
                  maxLength={BOT_KNOWLEDGE_TITLE_MAX}
                  value={form.title}
                  onChange={(event) => setForm({ ...form, title: event.target.value })}
                />
                <FieldDescription>{form.title.length}/{BOT_KNOWLEDGE_TITLE_MAX}</FieldDescription>
              </Field>
              <div className="grid min-w-0 gap-3 md:grid-cols-2">
                <Field className="min-w-0">
                  <FieldLabel htmlFor="knowledge-content">内容</FieldLabel>
                  <Textarea
                    id="knowledge-content"
                    className="mono max-h-72 min-h-48 resize-y"
                    maxLength={BOT_KNOWLEDGE_CONTENT_MAX}
                    value={form.content}
                    onChange={(event) => setForm({ ...form, content: event.target.value })}
                  />
                  <FieldDescription>{form.content.length}/{BOT_KNOWLEDGE_CONTENT_MAX}</FieldDescription>
                </Field>
                <div className="flex min-w-0 flex-col gap-2">
                  <span id="knowledge-preview-label" className="text-sm font-medium leading-snug">Markdown 预览</span>
                  <div
                    aria-labelledby="knowledge-preview-label"
                    className="max-h-72 min-h-48 overflow-y-auto rounded-lg border border-border bg-muted/20 p-3"
                    data-testid="knowledge-preview"
                  >
                    {form.content.trim()
                      ? <Markdown text={form.content} />
                      : <p className="text-sm text-ink-3">输入内容后在这里预览。</p>}
                  </div>
                </div>
              </div>
              <p className="text-xs text-ink-3">请勿填写密码、私钥、API Key 或 root 凭据。疑似密钥内容会被安全拒绝。</p>
              {error ? <Alert variant="destructive"><AlertDescription role="alert">{error}</AlertDescription></Alert> : null}
            </div>
            <DialogFooter>
              <Button variant="outline" disabled={saving} onClick={() => setEditing(null)}>取消</Button>
              <Button disabled={saving} onClick={() => void save()}>{saving ? '保存中…' : '保存文档'}</Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      ) : null}
      {confirmDialog}
    </div>
  )
}
