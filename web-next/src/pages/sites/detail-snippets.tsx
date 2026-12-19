/* 站点片段（M16-05）：GET/PUT/DELETE /api/snippets 的受控编辑。
 *
 * 片段文件在 <site_root>/snippets/；保存不会自动重载 nginx——页签与对话框都常驻
 * 这句提示。删除被引用的片段后端回 400 并列出站点，前端原样显示。
 * 保存后刷新列表并让当前站点的规格预览失效（概览里的片段多选随即更新）。 */

import { useEffect, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { FileCodeIcon, Loader2Icon, PlusIcon, RefreshCwIcon, Trash2Icon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { ResourceView } from '@/components/resource-view'
import { Skeleton } from '@/components/ui/skeleton'
import { Textarea } from '@/components/ui/textarea'
import { useConfirm } from '@/components/confirm-dialog'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import { errorText } from '@/lib/sites'
import {
  formatBytes,
  snippetNameError,
  useSnippetDetail,
  useSnippets,
  type Snippet,
} from '@/lib/site-ext'
import { DomainChips } from './chips'

const NO_RELOAD_HINT = '保存片段不会自动重载 nginx，需在该站点重新保存配置。'

export interface DetailSnippetsProps {
  domain: string
}

interface EditorState {
  mode: 'create' | 'edit'
  name: string
  content: string
}

function SnippetDialog({
  editor,
  onClose,
  onSaved,
}: {
  editor: EditorState | null
  onClose: () => void
  onSaved: () => void
}) {
  const { api, reauth } = useServices()
  const open = editor != null
  const editing = Boolean(editor && editor.mode === 'edit')
  const detail = useSnippetDetail(editor && editing ? editor.name : null, open && editing)
  const [name, setName] = useState('')
  const [content, setContent] = useState('')
  const [loaded, setLoaded] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!editor) return
    setName(editor.name)
    setContent(editor.mode === 'create' ? '' : editor.content)
    setLoaded(editor.mode === 'create')
    setError(null)
    setBusy(false)
  }, [editor])

  useEffect(() => {
    if (!editor || editor.mode !== 'edit' || loaded || !detail.data) return
    setContent(detail.data.content || '')
    setLoaded(true)
  }, [editor, loaded, detail.data])

  if (!editor) return null

  async function submit() {
    if (busy || !editor) return
    const target = (editor.mode === 'create' ? name : editor.name).trim()
    const nameError = editor.mode === 'create' ? snippetNameError(target) : null
    if (nameError) {
      setError(nameError)
      return
    }
    const password = await reauth.ask({
      title: '保存 nginx 片段？',
      description: '片段会以 root 级 nginx 配置写入，保存前需要验证当前密码。',
    })
    if (password == null) return
    setBusy(true)
    setError(null)
    try {
      await api.put('/snippets/' + encodeURIComponent(target), { content, password })
      toast.success(editor.mode === 'create' ? '片段已创建' : '片段已保存')
      onSaved()
      onClose()
    } catch (caught) {
      setError(errorText(caught))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !busy) onClose() }}>
      <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-xl" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{editing ? '编辑片段 ' + editor.name : '新建片段'}</DialogTitle>
          <DialogDescription>{NO_RELOAD_HINT}</DialogDescription>
        </DialogHeader>

        <p className="rounded-md border border-warn/40 bg-warn-soft px-2 py-1.5 text-sm text-warn">
          {NO_RELOAD_HINT}
        </p>

        <FieldGroup>
          {editing ? null : (
            <Field>
              <FieldLabel htmlFor="snippet-name">名称</FieldLabel>
              <Input
                id="snippet-name"
                className="mono"
                value={name}
                disabled={busy}
                autoComplete="off"
                placeholder="proxy-headers"
                onChange={(event) => setName(event.target.value)}
              />
              <FieldDescription>
                只允许小写字母、数字、下划线与连字符；文件保存为 &lt;名称&gt;.conf。
              </FieldDescription>
            </Field>
          )}
          <Field>
            <FieldLabel htmlFor="snippet-content">内容</FieldLabel>
            <Textarea
              id="snippet-content"
              className="min-h-64 font-mono text-xs"
              value={loaded ? content : ''}
              disabled={busy || !loaded}
              spellCheck={false}
              placeholder="# nginx 指令"
              onChange={(event) => setContent(event.target.value)}
            />
            {!loaded && editing ? <FieldDescription>正在读取片段内容…</FieldDescription> : null}
          </Field>
        </FieldGroup>

        {detail.isError && editing ? (
          <p role="alert" className="text-sm text-danger">读取内容失败：{errorText(detail.error)}</p>
        ) : null}
        {error ? <FieldError>{error}</FieldError> : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
          <Button disabled={busy || (editing && !loaded)} onClick={() => void submit()}>
            {busy ? (
              <>
                <Loader2Icon data-icon="inline-start" className="animate-spin" />
                保存中…
              </>
            ) : '保存'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

export function DetailSnippets({ domain }: DetailSnippetsProps) {
  const { api, reauth } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog } = useConfirm()
  const snippets = useSnippets(true)
  const [editor, setEditor] = useState<EditorState | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [deleting, setDeleting] = useState<string | null>(null)

  const items = snippets.data && Array.isArray(snippets.data.items) ? snippets.data.items : []
  const refreshing = snippets.isFetching && Boolean(snippets.data)

  async function refreshAfterSave() {
    await Promise.allSettled([
      queryClient.invalidateQueries({ queryKey: ['snippets'] }),
      queryClient.invalidateQueries({ queryKey: ['sites', 'preview', domain] }),
      queryClient.invalidateQueries({ queryKey: ['sites', 'detail', domain] }),
    ])
  }

  async function remove(snippet: Snippet) {
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除片段 ' + snippet.name,
      body: '删除立刻生效，但不能撤销；被站点引用的片段会先被后端拒绝。',
      requireText: snippet.name,
      confirmLabel: '删除',
    })
    if (!confirmed) return
    const password = await reauth.ask({
      title: '删除 nginx 片段？',
      description: '删除会立即生效，需要验证当前密码。',
    })
    if (password == null) return
    setDeleting(snippet.name)
    setActionError(null)
    try {
      await api.del('/snippets/' + encodeURIComponent(snippet.name), {
        confirm: snippet.name,
        password,
      })
      toast.success('片段已删除')
      await refreshAfterSave()
    } catch (caught) {
      /* 被引用时后端回 400，正文列出站点——原样显示，不自己编原因。 */
      setActionError('删除失败：' + errorText(caught))
    } finally {
      setDeleting(null)
    }
  }

  const columns: Array<DataColumn<Snippet>> = [
    {
      key: 'name',
      title: '名称',
      truncate: 'short',
      titleValue: (snippet) => snippet.name,
      render: (snippet) => <span className="mono">{snippet.name}</span>,
    },
    {
      key: 'bytes',
      title: '大小',
      num: true,
      truncate: 'short',
      render: (snippet) => formatBytes(snippet.bytes),
    },
    {
      key: 'used_by',
      title: '被引用',
      truncate: false,
      render: (snippet) => <DomainChips items={snippet.used_by} />,
    },
    {
      key: 'actions',
      title: '操作',
      truncate: false,
      className: 'w-36',
      render: (snippet) => (
        <span className="flex items-center gap-1">
          <Button
            size="sm"
            variant="outline"
            className="h-[28px] max-[959px]:h-[36px]"
            onClick={() => setEditor({ mode: 'edit', name: snippet.name, content: '' })}
          >
            编辑
          </Button>
          <Button
            size="sm"
            variant="outline"
            className="h-[28px] max-[959px]:h-[36px]"
            disabled={deleting != null}
            onClick={() => void remove(snippet)}
          >
            {deleting === snippet.name ? (
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
            ) : (
              <Trash2Icon data-icon="inline-start" />
            )}
            删除
          </Button>
        </span>
      ),
    },
  ]

  return (
    <Card className="gap-0 py-0">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2">
        <div className="flex min-w-0 items-baseline gap-2">
          <h2>片段</h2>
          {snippets.data ? <span className="text-xs text-ink-3">{items.length} 个</span> : null}
        </div>
        <div className="flex items-center gap-2">
          <Button variant="outline" size="sm" disabled={refreshing} onClick={() => void snippets.refetch()}>
            {refreshing ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : <RefreshCwIcon data-icon="inline-start" />}
            刷新
          </Button>
          <Button
            variant="default"
            size="sm"
            onClick={() => setEditor({ mode: 'create', name: '', content: '' })}
          >
            <PlusIcon data-icon="inline-start" />
            新建片段
          </Button>
        </div>
      </div>

      <p className="border-b px-4 py-2 text-xs text-ink-3">
        {NO_RELOAD_HINT} 站点在概览的编辑表单里勾选片段。
      </p>

      {actionError ? (
        <div className="px-4 pt-3">
          <Alert variant="destructive">
            <AlertTitle>操作没有完成</AlertTitle>
            <AlertDescription>{actionError}</AlertDescription>
          </Alert>
        </div>
      ) : null}

      <ResourceView query={snippets} skeleton={<div className="p-4"><Skeleton className="h-32 w-full" /></div>}>
        {() =>
          items.length === 0 ? (
            <div className="p-4">
              <EmptyState
                icon={FileCodeIcon}
                title="还没有片段"
                body="片段是 <site_root>/snippets/ 下的 nginx 配置文件；站点在概览表单里勾选后才会 include。"
              />
            </div>
          ) : (
            <DataTable
              columns={columns}
              rows={items}
              rowKey={(snippet) => snippet.name}
              caption="站点片段"
              minWidth={560}
              refreshing={refreshing}
            />
          )
        }
      </ResourceView>

      <SnippetDialog editor={editor} onClose={() => setEditor(null)} onSaved={() => void refreshAfterSave()} />
      {dialog}
    </Card>
  )
}
