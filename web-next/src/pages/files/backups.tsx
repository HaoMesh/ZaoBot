/* 文件历史版本（M15-09）：查看保存时自动生成的历史备份并恢复。
 *
 * - 列表来自 GET /files/backups（只读，不需要密码）；点击条目再按需
 *   GET /files/backups/read 预览，>2 MB / 二进制 / 非 UTF-8 显示服务端错误。
 * - 恢复是覆盖写：二次确认里说明「恢复前会先备份当前文件」；敏感宿主路径
 *   由 useFileReauth 处理 400 reauth_required → 密码 → 一次性 token 重试。
 * - 密码与 token 只存在于 useFileReauth 的调用闭包里，不进 state/URL/缓存/DOM。
 * - 恢复成功后关闭对话框，编辑器重新 GET read（onRestored），避免信任
 *   任何本地拼接的内容；列表由文件页刷新。
 *
 * 列表/预览/恢复的一部分抽成 BackupHistoryPanel：属性对话框的历史版本 tab
 * 直接嵌入；BackupHistoryDialog 仍保持原来的 Dialog 包装与 85dvh 滚动布局。 */

import { useEffect, useRef, useState } from 'react'
import { Loader2Icon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import {
  BACKUP_KEEP,
  backupItems,
  fileErrorInfo,
  formatMtime,
  formatSize,
  isBinaryOrEncoding,
  isTooLarge,
  readBackup,
  restoreBackup,
  useFileBackups,
  useFileReauth,
  type BackupEntry,
  type RestoreOutcome,
  type TextFile,
} from '@/lib/files'
import { FileErrorAlert } from './dialogs'

export interface BackupHistoryDialogProps {
  open: boolean
  path: string
  onOpenChange: (open: boolean) => void
  /** 恢复成功：编辑器重新读取文件，页面刷新目录列表。 */
  onRestored: (outcome: RestoreOutcome) => void
}

export interface BackupHistoryPanelProps {
  path: string
  /** 是否启用列表请求：属性页只有切到历史版本 tab 时才传 true。 */
  active: boolean
  onRestored: (outcome: RestoreOutcome) => void
  /** 恢复成功后关闭宿主（Dialog 包装传 onOpenChange(false)）。
   * 属性页不传：恢复后保持打开并刷新列表。 */
  onRequestClose?: () => void
  /** 把恢复中的忙碌状态回传给宿主，用于阻止恢复期间关闭对话框。 */
  onBusyChange?: (busy: boolean) => void
}

interface PreviewState {
  phase: 'idle' | 'loading' | 'ready' | 'error'
  file: TextFile | null
  error: unknown
}

const IDLE_PREVIEW: PreviewState = { phase: 'idle', file: null, error: null }

function previewErrorTitle(error: unknown): string {
  if (isTooLarge(error)) return '备份超过 2 MB，不能预览'
  if (isBinaryOrEncoding(error)) return '备份不是 UTF-8 文本'
  if (fileErrorInfo(error).status === 403) return '无法读取备份：路径受保护'
  return '无法读取备份'
}

/** 可嵌入的历史备份面板：列表、只读预览与恢复按钮。不管 Dialog 布局，
 * 宿主负责标题与关闭方式。 */
export function BackupHistoryPanel({
  path,
  active,
  onRestored,
  onRequestClose,
  onBusyChange,
}: BackupHistoryPanelProps) {
  const { api } = useServices()
  const withReauth = useFileReauth()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const backupsQuery = useFileBackups(path, active)
  const [selected, setSelected] = useState<BackupEntry | null>(null)
  const [preview, setPreview] = useState<PreviewState>(IDLE_PREVIEW)
  const [restoring, setRestoring] = useState(false)
  const [restoreError, setRestoreError] = useState<unknown>(null)
  /* 快速连点条目时，只让最后一次读取的结果落地。 */
  const previewGeneration = useRef(0)

  /* 每次启用/换路径都从干净状态开始；停用时也取消未完成的预览。 */
  useEffect(() => {
    previewGeneration.current += 1
    setSelected(null)
    setPreview(IDLE_PREVIEW)
    setRestoring(false)
    setRestoreError(null)
    onBusyChange?.(false)
    // onBusyChange 只用于回传同一个 busy 状态；不要因它换引用而清空输入。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, path])

  const items = backupItems(backupsQuery.data)

  function selectEntry(entry: BackupEntry) {
    if (selected?.name === entry.name) {
      previewGeneration.current += 1
      setSelected(null)
      setPreview(IDLE_PREVIEW)
      return
    }
    setSelected(entry)
    setRestoreError(null)
    const generation = previewGeneration.current + 1
    previewGeneration.current = generation
    setPreview({ phase: 'loading', file: null, error: null })
    void readBackup(api, path, entry.name)
      .then((file) => {
        if (previewGeneration.current !== generation) return
        setPreview({ phase: 'ready', file, error: null })
      })
      .catch((error) => {
        if (previewGeneration.current !== generation) return
        setPreview({ phase: 'error', file: null, error })
      })
  }

  async function restore(entry: BackupEntry) {
    if (restoring) return
    const approved = await confirm({
      title: '恢复到这个历史版本？',
      body: (
        <div className="flex flex-col gap-2">
          <span className="mono break-all">{entry.name}</span>
          <span>
            {formatMtime(entry.mtime)} 的版本会覆盖磁盘上的当前文件；恢复前会先备份当前文件。
          </span>
          <span>恢复后编辑器会重新读取磁盘内容，编辑器里未保存的修改会丢失。</span>
        </div>
      ),
      confirmLabel: '恢复',
      cancelLabel: '取消',
    })
    if (!approved) return
    setRestoring(true)
    onBusyChange?.(true)
    setRestoreError(null)
    try {
      const outcome = await withReauth(
        (options) => restoreBackup(api, path, entry.name, options),
        'restore',
      )
      toast.success(
        outcome.backup ? '已恢复，恢复前的文件已备份' : `已恢复（${formatSize(outcome.bytes)}）`,
      )
      onRequestClose?.()
      onRestored(outcome)
      if (!onRequestClose) {
        /* 属性页恢复后保持打开：清掉选中的旧预览并重新取备份列表。 */
        setSelected(null)
        setPreview(IDLE_PREVIEW)
        void backupsQuery.refetch()
      }
    } catch (error) {
      /* 取消再认证/403/413 都就地显示，对话框保持打开，不写任何内容。 */
      setRestoreError(error)
    } finally {
      setRestoring(false)
      onBusyChange?.(false)
    }
  }

  return (
    <>
      {backupsQuery.isPending ? (
        <div className="flex items-center gap-2 py-4 text-sm text-ink-3" role="status">
          <Loader2Icon className="size-4 animate-spin" />
          正在读取历史备份…
        </div>
      ) : null}

      {backupsQuery.isError ? (
        <Alert variant="destructive">
          <AlertTitle>无法读取历史备份</AlertTitle>
          <AlertDescription className="flex flex-col items-start gap-2">
            <span>{errorText(backupsQuery.error)}</span>
            <Button
              size="sm"
              variant="outline"
              disabled={backupsQuery.isFetching}
              onClick={() => void backupsQuery.refetch()}
            >
              重试
            </Button>
          </AlertDescription>
        </Alert>
      ) : null}

      {!backupsQuery.isPending && !backupsQuery.isError && items.length === 0 ? (
        <div className="rounded-lg border border-dashed p-4 text-sm text-ink-3">
          <p>还没有历史备份</p>
          <p className="mt-1 text-xs break-all">
            保存这个文件后，面板会在改动前自动备份；普通文件不会自动备份。
          </p>
        </div>
      ) : null}

      {items.length > 0 ? (
        <div
          data-testid="backup-list"
          className="max-h-56 min-w-0 overflow-y-auto rounded-lg border"
        >
          {items.map((entry) => {
            const activeItem = selected?.name === entry.name
            return (
              <button
                key={entry.name}
                type="button"
                aria-pressed={activeItem}
                aria-label={'预览备份 ' + entry.name}
                className={cn(
                  'flex w-full min-w-0 flex-wrap items-baseline gap-x-3 gap-y-0.5 border-b px-3 py-2 text-left last:border-b-0 hover:bg-muted/60',
                  activeItem && 'bg-muted',
                )}
                onClick={() => selectEntry(entry)}
              >
                <span className="num text-sm">{formatMtime(entry.mtime)}</span>
                <span className="text-xs text-ink-3">{formatSize(entry.bytes)}</span>
                <span className="mono w-full truncate text-[11px] text-ink-3" title={entry.name}>
                  {entry.name}
                </span>
              </button>
            )
          })}
        </div>
      ) : null}

      {preview.phase === 'loading' ? (
        <div className="flex items-center gap-2 py-2 text-sm text-ink-3" role="status">
          <Loader2Icon className="size-4 animate-spin" />
          正在读取备份内容…
        </div>
      ) : null}

      {preview.phase === 'error' && preview.error ? (
        <Alert variant="destructive">
          <AlertTitle>{previewErrorTitle(preview.error)}</AlertTitle>
          <AlertDescription>{errorText(preview.error)}</AlertDescription>
        </Alert>
      ) : null}

      {preview.phase === 'ready' && preview.file ? (
        <div className="flex min-w-0 flex-col gap-1">
          <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2 text-xs text-ink-3">
            <span className="mono min-w-0 break-all">{selected?.name}</span>
            <span>
              {formatSize(preview.file.size)} · {formatMtime(preview.file.mtime)}
            </span>
          </div>
          <pre
            data-testid="backup-preview"
            className="max-h-56 max-w-full overflow-auto rounded-lg border bg-muted/30 p-2 font-mono text-xs whitespace-pre"
          >
            {preview.file.content}
          </pre>
          <p className="text-xs text-ink-3">只读预览；备份最大 2 MB，恢复不会改变目标文件权限。</p>
        </div>
      ) : null}

      {restoreError ? <FileErrorAlert error={restoreError} /> : null}

      <div className="flex justify-end">
        <Button
          disabled={!selected || restoring}
          onClick={() => {
            if (selected) void restore(selected)
          }}
        >
          {restoring ? (
            <>
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
              恢复中…
            </>
          ) : '恢复此版本'}
        </Button>
      </div>
      {confirmDialog}
    </>
  )
}

/** 编辑器使用的 Dialog 包装：标题/说明/关闭按钮与 85dvh 滚动布局保持不变。 */
export function BackupHistoryDialog({
  open,
  path,
  onOpenChange,
  onRestored,
}: BackupHistoryDialogProps) {
  const [restoring, setRestoring] = useState(false)

  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (!restoring) onOpenChange(value)
      }}
    >
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>历史版本</DialogTitle>
          <DialogDescription className="break-all">
            保存时面板会自动备份原文件，仅保留最近 {BACKUP_KEEP} 份。读取备份不需要密码；
            恢复敏感宿主路径时会要求当前密码。
          </DialogDescription>
        </DialogHeader>

        <BackupHistoryPanel
          path={path}
          active={open}
          onRestored={onRestored}
          onRequestClose={() => onOpenChange(false)}
          onBusyChange={setRestoring}
        />

        <DialogFooter>
          <Button variant="outline" disabled={restoring} onClick={() => onOpenChange(false)}>
            关闭
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
