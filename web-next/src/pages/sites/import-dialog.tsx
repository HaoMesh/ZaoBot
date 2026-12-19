/* 导入宿主上已有的站点。
 *
 * 这个对话框的责任不是「选一个站、点导入」，是**在用户动手之前把「这次导入
 * 不彻底」说清楚**（ADR-011）：摘要 → 依赖 → 警告 → 下一步，缺一不可。
 * 预览读不到时确认按钮退回禁用——说不清不彻底在哪，就不让导入。
 *
 * 三条硬边界文案逐字保留：
 * 1. 只复制配置文件。证书、站点文件、include 的 snippet 留在宿主原地。
 * 2. 这些不会复制，导入后仍指向宿主原地。
 * 3. 导入后是「已导入、未启用」——合法状态（由后端 next_steps 给出）。
 */

import { useEffect, useRef, useState } from 'react'
import { CheckIcon, CopyIcon, Loader2Icon } from 'lucide-react'
import { Alert, AlertTitle } from '@/components/ui/alert'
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
import { KeyValue } from '@/components/key-value'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import {
  aliasCount,
  errorText,
  groupDeps,
  useImportable,
  type ImportDep,
  type ImportPreview,
  type ImportableItem,
} from '@/lib/sites'

const EMPTY_FALLBACK = '宿主上没有可导入的站点。'

/* eslint-disable-next-line react-refresh/only-export-components */
function ConflictRow({
  item,
  selected,
  disabledAll,
  onPick,
}: {
  item: ImportableItem
  selected: boolean
  disabledAll: boolean
  onPick: (item: ImportableItem) => void
}) {
  const disabled = !item.importable || disabledAll
  const aliases = aliasCount(item)
  const generator = item.generator
  const conflict = item.conflict || 'ZaoBot 里已有同名站点 ' + item.domain

  return (
    <button
      type="button"
      className={
        'flex w-full flex-col gap-1 rounded-md border bg-card p-2 text-left transition-colors hover:bg-muted disabled:cursor-not-allowed disabled:opacity-60 ' +
        (selected ? 'border-primary ring-2 ring-primary/30' : 'border-border')
      }
      disabled={disabled}
      title={!item.importable ? conflict : undefined}
      aria-pressed={selected ? 'true' : 'false'}
      onClick={() => onPick(item)}
    >
      <span className="mono min-w-0 truncate text-sm" title={item.domain}>{item.domain}</span>
      <span className="flex flex-wrap items-center gap-2 text-xs text-ink-3">
        {aliases ? <span>{aliases} 个别名</span> : null}
        <span className="num">{item.bytes == null ? '—' : item.bytes + ' 字节'}</span>
        {generator && generator.conflicts ? (
          <Badge variant="warn">{generator.label || '第三方面板'}</Badge>
        ) : null}
        {!item.importable ? <Badge variant="muted">已存在</Badge> : null}
      </span>
    </button>
  )
}

function CopyBlock({ text }: { text: string }) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle')

  async function copy() {
    try {
      if (!navigator.clipboard || typeof navigator.clipboard.writeText !== 'function') {
        throw new Error('剪贴板不可用')
      }
      await navigator.clipboard.writeText(text)
      setState('copied')
    } catch {
      setState('failed')
    }
  }

  return (
    <div className="flex flex-col gap-0 overflow-hidden rounded-md border bg-muted">
      <pre className="overflow-x-auto p-2 font-mono text-xs whitespace-pre-wrap break-all">{text}</pre>
      <div className="flex justify-end border-t p-1">
        <Button variant="ghost" size="xs" onClick={() => void copy()}>
          {state === 'copied' ? <CheckIcon data-icon="inline-start" /> : <CopyIcon data-icon="inline-start" />}
          {state === 'copied' ? '已复制' : state === 'failed' ? '复制失败' : '复制'}
        </Button>
      </div>
    </div>
  )
}

function DepList({ groups }: { groups: ReturnType<typeof groupDeps> }) {
  if (groups.length === 0) {
    return <p className="text-sm text-ink-3">这份配置没有引用宿主上的其他路径。</p>
  }
  return (
    <div className="flex flex-col gap-2">
      {groups.map((group) => (
        <section key={group.kind} className="flex flex-col gap-1">
          <h4 className="flex items-baseline gap-2 text-sm font-medium">
            <span>{group.title}</span>{' '}
            <span className="num text-xs text-ink-3">{group.items.length}</span>
          </h4>
          <ul className="flex flex-col gap-1">
            {group.items.map((dep: ImportDep, index) => (
              <li key={index} className="flex min-w-0 flex-col gap-0.5 text-xs">
                <code className="mono truncate rounded bg-muted px-1 py-0.5" title={dep.value == null ? undefined : String(dep.value)}>
                  {String(dep.value == null ? '' : dep.value)}
                </code>
                {dep.note ? <span className="text-ink-3">{dep.note}</span> : null}
              </li>
            ))}
          </ul>
        </section>
      ))}
      <p className="text-xs text-ink-3">这些不会复制，导入后仍指向宿主原地。</p>
    </div>
  )
}

function PreviewBody({
  preview,
  picked,
  itemsEmpty,
  message,
  loading,
  previewLoading,
  previewError,
}: {
  preview: ImportPreview | null
  picked: ImportableItem | null
  itemsEmpty: boolean
  message: string | null
  loading: boolean
  previewLoading: boolean
  previewError: string | null
}) {
  if (loading) return <p className="text-sm text-ink-3">正在读取宿主上的站点…</p>
  if (previewLoading) return <p className="text-sm text-ink-3">正在读取依赖…</p>
  if (previewError) return <p className="text-sm text-danger">{previewError}</p>
  if (!picked) {
    if (itemsEmpty) return <p className="text-sm text-ink-3">{message || EMPTY_FALLBACK}</p>
    return <p className="text-sm text-ink-3">从左边选一个站点</p>
  }
  if (!preview) return <p className="text-sm text-ink-3">从左边选一个站点</p>

  const deps = Array.isArray(preview.deps) ? preview.deps : []
  const warnings = Array.isArray(preview.warnings) ? preview.warnings : []
  const steps = Array.isArray(preview.next_steps) ? preview.next_steps : []
  const groups = groupDeps(deps)
  const source = preview.source || picked.config_path
  const generator = preview.generator

  const summary = [
    { k: '域名', v: preview.domain || picked.domain, mono: true },
    { k: '大小', v: preview.bytes == null ? '—' : preview.bytes + ' 字节' },
    { k: '源路径', v: source, mono: true },
  ]
  if (generator && generator.label) summary.push({ k: '生成者', v: generator.label })

  return (
    <div className="flex min-w-0 flex-col gap-3">
      <KeyValue items={summary} />

      <DepList groups={groups} />

      {warnings.length ? (
        <section className="flex flex-col gap-1">
          <h4 className="text-sm font-medium">要注意</h4>
          <ul className="flex flex-col gap-1">
            {warnings.map((warning, index) => (
              <li key={index}>
                <Alert variant="warning">
                  <AlertTitle>{warning}</AlertTitle>
                </Alert>
              </li>
            ))}
          </ul>
        </section>
      ) : null}

      {steps.length ? (
        <section className="flex flex-col gap-1">
          <h4 className="text-sm font-medium">导入之后</h4>
          <ul className="flex flex-col gap-1">
            {steps.map((step, index) => (
              <li key={index}>
                <CopyBlock text={String(step)} />
              </li>
            ))}
          </ul>
        </section>
      ) : null}
    </div>
  )
}

export interface ImportDialogProps {
  open: boolean
  listRoot: string
  onClose: () => void
  onImported: (domain: string, run: RunRecord | null) => void
}

export function ImportDialog({ open, listRoot, onClose, onImported }: ImportDialogProps) {
  const { api, runs } = useServices()
  const list = useImportable(open)
  const [picked, setPicked] = useState<ImportableItem | null>(null)
  const [preview, setPreview] = useState<ImportPreview | null>(null)
  const [previewLoading, setPreviewLoading] = useState(false)
  const [previewError, setPreviewError] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [phase, setPhase] = useState<'dry' | null>(null)
  const pickSeq = useRef(0)

  /* 每次重新打开都从「未选」开始。 */
  useEffect(() => {
    if (!open) return
    pickSeq.current += 1
    setPicked(null)
    setPreview(null)
    setPreviewLoading(false)
    setPreviewError(null)
    setError(null)
    setPhase(null)
  }, [open])

  const loading = list.isPending
  const items = Array.isArray(list.data?.items) ? list.data!.items! : []
  const message = list.isError ? '没有读到宿主上的站点。' : list.data?.message || null
  const loadError = list.isError ? '读取宿主站点失败：' + errorText(list.error) : null
  const hostRoot = list.data?.host_root || ''
  const panelRoot = list.data?.zaobot_root || listRoot || ''
  const busy = Boolean(phase)

  async function pick(item: ImportableItem) {
    if (!item || !item.importable || phase) return
    const token = ++pickSeq.current
    setPicked(item)
    setPreview(null)
    setPreviewLoading(true)
    setPreviewError(null)
    setError(null)

    try {
      const data = await api.get<ImportPreview>('/sites/import/preview', {
        query: { source: item.config_path },
      })
      if (token !== pickSeq.current) return
      setPreviewLoading(false)
      setPreview(data)
      setPreviewError(null)
    } catch (caught) {
      if (token !== pickSeq.current) return
      /* 预览读不出来，就说不出「这次导入不彻底」——确认按钮退回禁用。 */
      setPreviewLoading(false)
      setPreview(null)
      setPreviewError('预览读取失败，换一个站点或稍后再试。')
      setError('读不了 ' + item.domain + ' 的预览：' + errorText(caught))
    }
  }

  async function confirm() {
    if (!open || phase) return
    if (!picked || !preview || previewError) return
    const params = {
      domain: picked.domain,
      source: picked.config_path,
      site_root: panelRoot || listRoot,
    }
    setPhase('dry')
    setError(null)
    try {
      const result = await runs.dryThenRun('site_import', params)
      if (!result.ok) {
        const prefix = result.stage === 'dry' ? '预演没有通过，未改动系统。' : '执行失败。'
        setPhase(null)
        setError(prefix + failureText(result.run))
        return
      }
      setPhase(null)
      onImported(picked.domain, result.run)
    } catch (caught) {
      setPhase(null)
      setError(errorText(caught))
    }
  }

  const confirmReason = phase
    ? undefined
    : !picked
      ? '先在左边选一个站点'
      : previewLoading
        ? '正在读取预览。'
        : previewError || (!preview ? '预览还没读出来。' : undefined)

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !busy) onClose() }}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-3xl" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>导入宿主上已有的站点</DialogTitle>
          <DialogDescription>
            只复制配置文件。证书、站点文件、include 的 snippet 留在宿主原地。
          </DialogDescription>
        </DialogHeader>

        <div className="grid gap-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,1.25fr)]">
          <div className="flex min-w-0 flex-col gap-2">
            {items.length > 0 && !loading ? (
              <div className="flex min-w-0 items-center justify-between gap-2 text-xs text-ink-3">
                <span>{items.length} 个站点</span>
                <code className="mono min-w-0 truncate rounded bg-muted px-1 py-0.5" title={hostRoot || '宿主'}>
                  {hostRoot || '宿主'}
                </code>
              </div>
            ) : null}
            <div className="flex max-h-[320px] flex-col gap-1 overflow-y-auto">
              {loading ? (
                <p className="text-sm text-ink-3">正在读取宿主上的站点…</p>
              ) : items.length === 0 ? (
                <p className="text-sm text-ink-3">{message || EMPTY_FALLBACK}</p>
              ) : (
                items.map((item, index) => (
                  <ConflictRow
                    key={item.config_path || index}
                    item={item}
                    selected={picked === item}
                    disabledAll={busy}
                    onPick={(value) => void pick(value)}
                  />
                ))
              )}
            </div>
          </div>

          <div className="min-w-0 rounded-md border bg-card p-3">
            <PreviewBody
              preview={preview}
              picked={picked}
              itemsEmpty={items.length === 0}
              message={message}
              loading={loading}
              previewLoading={previewLoading}
              previewError={previewError}
            />
          </div>
        </div>

        {error || loadError ? (
          <p role="alert" className="text-sm text-danger">{error || loadError}</p>
        ) : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
          <Button
            disabled={busy || Boolean(confirmReason)}
            title={confirmReason}
            onClick={() => void confirm()}
          >
            {busy ? (
              <>
                <Loader2Icon data-icon="inline-start" className="animate-spin" />
                {phase === 'dry' ? '预演中…' : '导入中…'}
              </>
            ) : '确认导入'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}