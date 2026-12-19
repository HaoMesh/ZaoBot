/* 文件页的操作对话框（F-16）：复制、移动、权限、压缩、解压、新建、上传队列。
 *
 * 复制/移动/权限仍同步等待并就地展示错误；压缩/解压只做参数校验，提交后
 * 交给 App 级 ArchiveTaskProvider 在右下角后台执行，结果/跳过清单/日志都在
 * 任务 Dock 里看。错误原样展示后端 `{error,hint}`：403 受保护、409 冲突、
 * 413、503 未安装 unzip 都在这里或任务日志落地。 */

import { useEffect, useState } from 'react'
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
import {
  Field,
  FieldDescription,
  FieldGroup,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import { useArchiveTasks } from '@/components/archive-task-queue'
import { errorText } from '@/components/resource-view'
import {
  chmodPath,
  copyPath,
  defaultArchiveName,
  fileErrorInfo,
  formatMode,
  formatSize,
  invalidAbsolutePath,
  invalidEntryName,
  joinPath,
  normalizePath,
  renamePath,
  useFileReauth,
  validMode,
  writeTextFile,
  type ArchiveFormat,
  type FileEntry,
} from '@/lib/files'

export function FileErrorAlert({ error }: { error: unknown }) {
  const info = fileErrorInfo(error)
  return (
    <Alert variant="destructive">
      <AlertTitle>{info.message}</AlertTitle>
      {info.hint ? <AlertDescription>{info.hint}</AlertDescription> : null}
    </Alert>
  )
}

function useResetOnOpen(open: boolean, reset: () => void) {
  useEffect(() => {
    if (open) reset()
    // reset 是调用方每次渲染新建的函数；只在打开时执行，避免输入被清空。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open])
}

/** 批量操作逐项执行后的失败清单：对话框保留在打开状态，方便核对后重试。 */
interface BatchFailure {
  name: string
  message: string
}

function BatchFailureAlert({ failures }: { failures: BatchFailure[] }) {
  if (!failures.length) return null
  return (
    <Alert variant="warning">
      <AlertTitle>有 {failures.length} 项失败</AlertTitle>
      <AlertDescription>
        <ul className="mono max-h-40 overflow-y-auto rounded border bg-card p-2 text-xs">
          {failures.slice(0, 50).map((item) => (
            <li key={item.name} className="break-all">{item.name}：{item.message}</li>
          ))}
        </ul>
        {failures.length > 50 ? <span>…还有 {failures.length - 50} 项未列出。</span> : null}
      </AlertDescription>
    </Alert>
  )
}

/** 批量失败的 toast 摘要：最多三项，完整清单仍在对话框里。 */
function batchFailureToast(action: string, failures: BatchFailure[]) {
  const preview = failures.slice(0, 3).map((item) => `${item.name}：${item.message}`).join('；')
  toast.error(`有 ${failures.length} 项${action}失败：${preview}`)
}

/* ---------------- 复制到 ---------------- */

export interface CopyDialogProps {
  open: boolean
  mode: 'single' | 'batch'
  currentPath: string
  entries: FileEntry[]
  onOpenChange: (open: boolean) => void
  onDone: () => void
}

export function CopyDialog({
  open,
  mode,
  currentPath,
  entries,
  onOpenChange,
  onDone,
}: CopyDialogProps) {
  const { api } = useServices()
  const withReauth = useFileReauth()
  const [target, setTarget] = useState('')
  const [overwrite, setOverwrite] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [failures, setFailures] = useState<BatchFailure[]>([])

  useResetOnOpen(open, () => {
    const first = entries[0]
    setTarget(mode === 'batch' ? currentPath : first ? joinPath(currentPath, first.name) : currentPath)
    setOverwrite(false)
    setBusy(false)
    setError(null)
    setFailures([])
  })

  const destHint = mode === 'batch'
    ? '目标必须是已存在的目录；每一项会复制成「目标目录/原名」。'
    : '输入完整目标路径（含新名称）。目标已存在时需要显式勾选覆盖。'

  async function submit() {
    if (busy) return
    const invalid = invalidAbsolutePath(target)
    if (invalid) {
      setError(new Error(invalid))
      return
    }
    setBusy(true)
    setError(null)
    setFailures([])
    const dest = normalizePath(target)
    if (mode === 'single') {
      /* 单文件行为保持不变：一次请求，失败就地显示。 */
      try {
        const entry = entries[0]
        await withReauth(
          (options) => copyPath(api, joinPath(currentPath, entry.name), dest, overwrite, options),
          'copy',
        )
        toast.success('已复制 1 项')
        onDone()
        onOpenChange(false)
      } catch (caught) {
        setError(caught)
      } finally {
        setBusy(false)
      }
      return
    }
    /* 批量：逐项执行，成功项刷新，失败项保留清单并保持对话框打开。 */
    let ok = 0
    const failed: BatchFailure[] = []
    for (const entry of entries) {
      try {
        await withReauth(
          (options) =>
            copyPath(api, joinPath(currentPath, entry.name), joinPath(dest, entry.name), overwrite, options),
          'copy',
        )
        ok += 1
      } catch (caught) {
        failed.push({ name: entry.name, message: errorText(caught) })
      }
    }
    if (ok) {
      toast.success(`已复制 ${ok} 项`)
      onDone()
    }
    if (failed.length) {
      batchFailureToast('复制', failed)
      setFailures(failed)
    } else {
      onOpenChange(false)
    }
    setBusy(false)
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!busy) onOpenChange(value) }}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>复制到</DialogTitle>
          <DialogDescription>
            {entries.length === 1 ? entries[0].name : `${entries.length} 项`} → 新位置。复制不改动源。
          </DialogDescription>
        </DialogHeader>
        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="files-copy-target">目标路径</FieldLabel>
            <Input
              id="files-copy-target"
              className="mono"
              value={target}
              autoComplete="off"
              onChange={(event) => setTarget(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault()
                  void submit()
                }
              }}
            />
            <FieldDescription>{destHint}</FieldDescription>
          </Field>
          <Field orientation="horizontal">
            <Switch
              id="files-copy-overwrite"
              checked={overwrite}
              onCheckedChange={setOverwrite}
            />
            <FieldLabel htmlFor="files-copy-overwrite">覆盖已存在的目标</FieldLabel>
          </Field>
        </FieldGroup>
        {error ? <FileErrorAlert error={error} /> : null}
        <BatchFailureAlert failures={failures} />
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>取消</Button>
          <Button disabled={busy} onClick={() => void submit()}>{busy ? '复制中…' : '复制'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 移动到 ---------------- */

export interface MoveDialogProps {
  open: boolean
  currentPath: string
  entries: FileEntry[]
  onOpenChange: (open: boolean) => void
  onDone: () => void
}

/** 批量移动：对每个选中项调用 /files/rename（同盘移动）。目标已存在时由
 * 后端报错，这里没有覆盖开关；逐项执行，部分失败保留清单并刷新成功项。 */
export function MoveDialog({
  open,
  currentPath,
  entries,
  onOpenChange,
  onDone,
}: MoveDialogProps) {
  const { api } = useServices()
  const withReauth = useFileReauth()
  const [target, setTarget] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [failures, setFailures] = useState<BatchFailure[]>([])

  useResetOnOpen(open, () => {
    setTarget('')
    setBusy(false)
    setError(null)
    setFailures([])
  })

  const source = normalizePath(currentPath)
  const typed = target.trim()
  const sameAsSource = typed.startsWith('/') && normalizePath(typed) === source

  async function submit() {
    if (busy) return
    const invalid = invalidAbsolutePath(target)
    if (invalid) {
      setError(new Error(invalid))
      return
    }
    const dest = normalizePath(target)
    if (dest === source) {
      setError(new Error('目标目录与当前目录相同，没有可移动的位置'))
      return
    }
    setBusy(true)
    setError(null)
    setFailures([])
    let ok = 0
    const failed: BatchFailure[] = []
    for (const entry of entries) {
      try {
        await withReauth((options) =>
          renamePath(api, joinPath(currentPath, entry.name), joinPath(dest, entry.name), options),
          'rename',
        )
        ok += 1
      } catch (caught) {
        failed.push({ name: entry.name, message: errorText(caught) })
      }
    }
    if (ok) {
      toast.success(`已移动 ${ok} 项`)
      onDone()
    }
    if (failed.length) {
      batchFailureToast('移动', failed)
      setFailures(failed)
    } else {
      onOpenChange(false)
    }
    setBusy(false)
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!busy) onOpenChange(value) }}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>移动到</DialogTitle>
          <DialogDescription>
            {entries.length === 1 ? entries[0].name : `${entries.length} 项`} → 目标目录。每一项保持原名；目标已存在同名条目时后端报错，绝不覆盖。
          </DialogDescription>
        </DialogHeader>
        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="files-move-target">目标目录</FieldLabel>
            <Input
              id="files-move-target"
              className="mono"
              placeholder="/var/www/archive"
              autoComplete="off"
              autoFocus
              value={target}
              disabled={busy}
              onChange={(event) => setTarget(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault()
                  void submit()
                }
              }}
            />
            <FieldDescription>
              {sameAsSource
                ? '目标目录与当前目录相同，请输入其他绝对路径。'
                : '必须是已存在的绝对路径目录；每一项会移动成「目标目录/原名」。'}
            </FieldDescription>
          </Field>
        </FieldGroup>
        {error ? <FileErrorAlert error={error} /> : null}
        <BatchFailureAlert failures={failures} />
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>取消</Button>
          <Button
            disabled={busy || typed === '' || sameAsSource}
            onClick={() => void submit()}
          >
            {busy ? '移动中…' : '移动'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 权限 ---------------- */

export interface ChmodDialogProps {
  open: boolean
  currentPath: string
  /** 单行权限传长度为 1 的数组；批量权限传所有选中项。 */
  entries: FileEntry[]
  onOpenChange: (open: boolean) => void
  onDone: () => void
}

export function ChmodDialog({
  open,
  currentPath,
  entries,
  onOpenChange,
  onDone,
}: ChmodDialogProps) {
  const { api } = useServices()
  const withReauth = useFileReauth()
  const [mode, setMode] = useState('0644')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [failures, setFailures] = useState<BatchFailure[]>([])

  const single = entries.length === 1 ? entries[0] : null
  /* 批量时所有条目权限一致就用它做默认值，否则回到 0644。 */
  const defaultMode = entries.length && entries.every((entry) => entry.mode === entries[0].mode)
    ? formatMode(entries[0].mode)
    : '0644'

  useResetOnOpen(open, () => {
    setMode(defaultMode)
    setBusy(false)
    setError(null)
    setFailures([])
  })

  if (!entries.length) return null
  const singlePath = single ? joinPath(currentPath, single.name) : ''

  async function submit() {
    if (busy) return
    const invalid = validMode(mode)
    if (invalid) {
      setError(new Error(invalid))
      return
    }
    const value = mode.trim()
    setBusy(true)
    setError(null)
    setFailures([])
    if (single) {
      try {
        const out = await withReauth((options) => chmodPath(api, singlePath, value, options), 'chmod')
        toast.success(`${single.name} 的权限改为 ${out.mode}`)
        onDone()
        onOpenChange(false)
      } catch (caught) {
        setError(caught)
      } finally {
        setBusy(false)
      }
      return
    }
    let ok = 0
    const failed: BatchFailure[] = []
    for (const entry of entries) {
      try {
        await withReauth(
          (options) => chmodPath(api, joinPath(currentPath, entry.name), value, options),
          'chmod',
        )
        ok += 1
      } catch (caught) {
        failed.push({ name: entry.name, message: errorText(caught) })
      }
    }
    if (ok) {
      toast.success(`已修改 ${ok} 项权限`)
      onDone()
    }
    if (failed.length) {
      batchFailureToast('权限修改', failed)
      setFailures(failed)
    } else {
      onOpenChange(false)
    }
    setBusy(false)
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!busy) onOpenChange(value) }}>
      <DialogContent className="sm:max-w-sm">
        <DialogHeader>
          <DialogTitle>{single ? '修改权限' : '批量修改权限'}</DialogTitle>
          <DialogDescription className={single ? 'mono break-all' : undefined}>
            {single ? singlePath : `将对 ${entries.length} 项分别执行 chmod，逐项进行。`}
          </DialogDescription>
        </DialogHeader>
        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="files-chmod-mode">权限（八进制）</FieldLabel>
            <Input
              id="files-chmod-mode"
              className="mono"
              value={mode}
              autoComplete="off"
              inputMode="numeric"
              onChange={(event) => setMode(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault()
                  void submit()
                }
              }}
            />
            <FieldDescription>
              {single ? `当前 ${formatMode(single.mode)}。` : `将分别设置 ${entries.length} 项的权限。`}
              4 位，例如 0644 / 0600 / 0755。
            </FieldDescription>
          </Field>
        </FieldGroup>
        {error ? <FileErrorAlert error={error} /> : null}
        <BatchFailureAlert failures={failures} />
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>取消</Button>
          <Button disabled={busy} onClick={() => void submit()}>{busy ? '保存中…' : '保存'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 压缩 ---------------- */

/** 规范格式名及展示顺序；服务端也收别名，但前端只发这些规范名。 */
const COMPRESS_FORMATS: ArchiveFormat[] = [
  'tar',
  'tar.gz',
  'tar.bz2',
  'tar.xz',
  'tar.zst',
  'gz',
  'zip',
  '7z',
]

export interface CompressDialogProps {
  open: boolean
  currentPath: string
  entries: FileEntry[]
  onOpenChange: (open: boolean) => void
}

export function CompressDialog({
  open,
  currentPath,
  entries,
  onOpenChange,
}: CompressDialogProps) {
  const { enqueueCompress } = useArchiveTasks()
  const [format, setFormat] = useState<ArchiveFormat>('tar.gz')
  const [name, setName] = useState('')
  const [edited, setEdited] = useState(false)
  const [error, setError] = useState<unknown>(null)

  useResetOnOpen(open, () => {
    setFormat('tar.gz')
    setName('')
    setEdited(false)
    setError(null)
  })

  const sources = entries.map((entry) => joinPath(currentPath, entry.name))
  const autoName = defaultArchiveName(sources, format)
  const shown = edited ? name : autoName
  const dest = shown.startsWith('/') ? normalizePath(shown) : joinPath(currentPath, shown)
  /* .gz 是单文件 gzip：只允许一个普通文件。目录/软链/特殊文件一律按
   * FileEntry.kind 判断，不拿名字猜。 */
  const gzBlocked = format === 'gz' && (entries.length !== 1 || entries[0].kind !== 'file')

  function submit() {
    if (gzBlocked) return
    const invalid = invalidAbsolutePath(dest)
    if (invalid) {
      setError(new Error(invalid))
      return
    }
    setError(null)
    const label = entries.length === 1
      ? `压缩 ${entries[0].name}`
      : `压缩 ${entries.length} 项`
    const id = enqueueCompress({
      sources,
      dest,
      format,
      label,
      detail: `${format} · ${entries.length} 项 → ${dest}`,
    })
    if (!id) {
      setError(new Error('任务队列已满，请先在右下角任务栏清理已完成任务'))
      return
    }
    onOpenChange(false)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>压缩</DialogTitle>
          <DialogDescription>
            {entries.length === 1 ? entries[0].name : `${entries.length} 项`} 会打包成一个归档文件。
            提交后在右下角任务队列后台执行，切换页面不中断；刷新或关闭浏览器会丢失任务与日志。
          </DialogDescription>
        </DialogHeader>
        <FieldGroup>
          <Field>
            <FieldLabel>格式</FieldLabel>
            <ToggleGroup
              type="single"
              value={format}
              aria-label="压缩格式"
              className="grid w-full grid-cols-2 gap-1 sm:grid-cols-4"
              onValueChange={(value) => {
                if (COMPRESS_FORMATS.includes(value as ArchiveFormat)) {
                  setFormat(value as ArchiveFormat)
                }
              }}
            >
              {COMPRESS_FORMATS.map((item) => (
                <ToggleGroupItem key={item} value={item} className="justify-center">
                  {item}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
            {format === 'gz' && gzBlocked ? (
              <p className="text-xs text-ink-3">gz 只支持单个普通文件</p>
            ) : null}
          </Field>
          <Field>
            <FieldLabel htmlFor="files-compress-name">目标文件名或路径</FieldLabel>
            <Input
              id="files-compress-name"
              className="mono"
              value={shown}
              autoComplete="off"
              onChange={(event) => {
                setEdited(true)
                setName(event.target.value)
              }}
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault()
                  submit()
                }
              }}
            />
            <FieldDescription className="mono break-all">将写入 {dest}</FieldDescription>
          </Field>
        </FieldGroup>
        {error ? <FileErrorAlert error={error} /> : null}
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>取消</Button>
          <Button disabled={gzBlocked} onClick={submit}>加入队列</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 解压 ---------------- */

export interface ExtractDialogProps {
  open: boolean
  currentPath: string
  entry: FileEntry | null
  onOpenChange: (open: boolean) => void
}

export function ExtractDialog({
  open,
  currentPath,
  entry,
  onOpenChange,
}: ExtractDialogProps) {
  const { enqueueExtract } = useArchiveTasks()
  const [dest, setDest] = useState('')
  const [overwrite, setOverwrite] = useState(false)
  const [error, setError] = useState<unknown>(null)

  useResetOnOpen(open, () => {
    setDest(currentPath)
    setOverwrite(false)
    setError(null)
  })

  if (!entry) return null
  const archiveName = entry.name
  const archive = joinPath(currentPath, archiveName)

  function submit() {
    const invalid = invalidAbsolutePath(dest)
    if (invalid) {
      setError(new Error(invalid))
      return
    }
    setError(null)
    const target = normalizePath(dest)
    const id = enqueueExtract({
      archive,
      dest: target,
      overwrite,
      label: `解压 ${archiveName}`,
      detail: `${archive} → ${target}${overwrite ? '（覆盖已存在的文件）' : ''}`,
    })
    if (!id) {
      setError(new Error('任务队列已满，请先在右下角任务栏清理已完成任务'))
      return
    }
    onOpenChange(false)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>解压 {entry.name}</DialogTitle>
          <DialogDescription className="mono break-all">{archive}</DialogDescription>
        </DialogHeader>
        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="files-extract-dest">解压到</FieldLabel>
            <Input
              id="files-extract-dest"
              className="mono"
              value={dest}
              autoComplete="off"
              onChange={(event) => setDest(event.target.value)}
            />
            <FieldDescription>
              目标目录不存在会创建。默认遇到同名文件跳过；跳过的清单与报告会写进右下角任务详情。
              提交后在任务队列后台执行，切换页面不中断；刷新或关闭浏览器会丢失任务与日志。
            </FieldDescription>
          </Field>
          <Field orientation="horizontal">
            <Switch
              id="files-extract-overwrite"
              checked={overwrite}
              onCheckedChange={setOverwrite}
            />
            <FieldLabel htmlFor="files-extract-overwrite">覆盖已存在的文件</FieldLabel>
          </Field>
        </FieldGroup>

        {error ? <FileErrorAlert error={error} /> : null}

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>取消</Button>
          <Button onClick={submit}>加入队列</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 新建文件 ---------------- */

export interface NewFileDialogProps {
  open: boolean
  currentPath: string
  onOpenChange: (open: boolean) => void
  onDone: () => void
}

/** 新建空文件（资源管理器式）。名称只允许单段文件名；写接口用现有
 * /files/write，expect=null 表示「必须是新文件」。 */
export function NewFileDialog({
  open,
  currentPath,
  onOpenChange,
  onDone,
}: NewFileDialogProps) {
  const { api } = useServices()
  const withReauth = useFileReauth()
  const [name, setName] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)

  useResetOnOpen(open, () => {
    setName('')
    setBusy(false)
    setError(null)
  })

  async function submit() {
    if (busy) return
    const value = name.trim()
    const invalid = invalidEntryName(value)
    if (invalid) {
      setError(new Error(invalid))
      return
    }
    setBusy(true)
    setError(null)
    try {
      await withReauth(
        (options) => writeTextFile(api, joinPath(currentPath, value), '', null, options),
        'write',
      )
      toast.success(`已新建文件 ${value}`)
      onDone()
      onOpenChange(false)
    } catch (caught) {
      setError(caught)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!busy) onOpenChange(value) }}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>新建文件</DialogTitle>
          <DialogDescription className="mono break-all">{currentPath}</DialogDescription>
        </DialogHeader>
        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="files-new-file-name">文件名</FieldLabel>
            <Input
              id="files-new-file-name"
              className="mono"
              placeholder="例如 notes.txt"
              autoComplete="off"
              autoFocus
              value={name}
              disabled={busy}
              onChange={(event) => setName(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault()
                  void submit()
                } else if (event.key === 'Escape') {
                  event.preventDefault()
                  if (!busy) onOpenChange(false)
                }
              }}
            />
            <FieldDescription>创建一个空文件；已存在同名文件时不会覆盖。</FieldDescription>
          </Field>
        </FieldGroup>
        {error ? <FileErrorAlert error={error} /> : null}
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>取消</Button>
          <Button disabled={busy} onClick={() => void submit()}>{busy ? '创建中…' : '创建'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 上传队列 ---------------- */

export type UploadState =
  | 'queued'
  | 'uploading'
  | 'paused'
  | 'done'
  | 'conflict'
  | 'error'
  | 'skipped'

export interface UploadTask {
  id: number
  name: string
  file: File
  state: UploadState
  progress?: { loaded: number; total: number }
  message?: string
  /** 冲突后重命名重试的目标文件名；未改名时用 name。 */
  targetName?: string
  /** 用户点过「覆盖」；重命名后重置为 false。 */
  overwrite?: boolean
}

export interface UploadQueueProps {
  tasks: UploadTask[]
  onPause: (id: number) => void
  onResume: (id: number) => void
  onRetry: (id: number) => void
  onPrioritize: (id: number) => void
  onCancel: (id: number) => void
  onRemove: (id: number) => void
  onOverwrite: (id: number) => void
  onSkip: (id: number) => void
  onRename: (id: number, newName: string) => string | null
  onClearFinished: () => void
}

const UPLOAD_STATE_TEXT: Record<UploadState, string> = {
  queued: '等待上传',
  uploading: '上传中…',
  paused: '已暂停',
  done: '已上传',
  conflict: '同名文件已存在',
  error: '上传失败',
  skipped: '已跳过',
}

/** 一行操作按钮的 375px 触控高度：Button 的 sm 在窄屏已是 40px，这里兜底 36px。 */
const UPLOAD_ACTION_CLASS = 'min-h-9 px-2'

function uploadPercent(task: UploadTask): number {
  if (task.state === 'done') return 100
  const total = task.progress?.total ?? task.file.size
  const loaded = task.progress?.loaded ?? 0
  if (total <= 0) return loaded > 0 ? 100 : 0
  return Math.max(0, Math.min(100, Math.round((loaded / total) * 100)))
}

export function UploadQueue({
  tasks,
  onPause,
  onResume,
  onRetry,
  onPrioritize,
  onCancel,
  onRemove,
  onOverwrite,
  onSkip,
  onRename,
  onClearFinished,
}: UploadQueueProps) {
  const [renamingId, setRenamingId] = useState<number | null>(null)
  const [renameValue, setRenameValue] = useState('')
  const [renameError, setRenameError] = useState<string | null>(null)

  if (!tasks.length) return null

  const doneCount = tasks.filter((task) => task.state === 'done').length
  const hasFinished = tasks.some((task) => task.state === 'done' || task.state === 'skipped')

  function startRename(task: UploadTask) {
    setRenamingId(task.id)
    setRenameValue(task.targetName ?? task.name)
    setRenameError(null)
  }

  function closeRename() {
    setRenamingId(null)
    setRenameError(null)
  }

  function submitRename(task: UploadTask) {
    const error = onRename(task.id, renameValue)
    if (error) {
      setRenameError(error)
      return
    }
    closeRename()
  }

  return (
    <div className="surface flex flex-col gap-2 p-2 text-sm" aria-label="上传队列">
      <div className="flex flex-wrap items-center justify-between gap-2 px-1">
        <span className="text-ink-2">
          上传 {tasks.length} 个文件 · 完成 {doneCount}/{tasks.length}
        </span>
        {hasFinished ? (
          <Button
            variant="ghost"
            size="sm"
            className={UPLOAD_ACTION_CLASS}
            aria-label="清除已完成"
            onClick={onClearFinished}
          >
            清除已完成
          </Button>
        ) : null}
      </div>
      {tasks.map((task) => {
        const target = task.targetName && task.targetName !== task.name
          ? `${task.name} → ${task.targetName}`
          : task.name
        const bad = task.state === 'error' || task.state === 'conflict'
        const showProgress = task.state === 'uploading' || task.state === 'paused'
        const percent = uploadPercent(task)
        const loaded = task.progress?.loaded ?? 0
        const total = task.progress?.total ?? task.file.size
        return (
          <div
            key={task.id}
            data-testid="upload-task"
            data-name={task.name}
            className="flex flex-col gap-1 rounded-md px-1 py-1"
          >
            <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span className="mono min-w-0 flex-1 break-all" title={target}>{target}</span>
              <span className="text-xs text-ink-3">{formatSize(task.file.size)}</span>
              <span
                className={bad ? 'text-danger' : 'text-ink-3'}
                aria-label={'状态：' + UPLOAD_STATE_TEXT[task.state]}
              >
                {UPLOAD_STATE_TEXT[task.state]}
              </span>
            </div>

            {showProgress ? (
              <div className="flex flex-wrap items-center gap-2">
                <div
                  role="progressbar"
                  aria-label={'上传进度 ' + task.name}
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={percent}
                  className="h-1.5 min-w-24 flex-1 overflow-hidden rounded-full bg-muted"
                >
                  <div
                    className={task.state === 'paused' ? 'h-full rounded-full bg-ink-3/60' : 'h-full rounded-full bg-primary'}
                    style={{ width: `${percent}%` }}
                  />
                </div>
                <span className="mono text-xs text-ink-3">
                  {formatSize(loaded)} / {formatSize(total)} · {percent}%
                </span>
              </div>
            ) : null}

            {task.message ? (
              <span className={bad ? 'text-xs text-danger' : 'text-xs text-ink-3'}>{task.message}</span>
            ) : null}

            {renamingId === task.id ? (
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  aria-label="新文件名"
                  className="mono h-9 min-w-0 flex-1"
                  value={renameValue}
                  autoFocus
                  autoComplete="off"
                  onChange={(event) => {
                    setRenameValue(event.target.value)
                    setRenameError(null)
                  }}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault()
                      submitRename(task)
                    } else if (event.key === 'Escape') {
                      event.preventDefault()
                      closeRename()
                    }
                  }}
                />
                <Button
                  size="sm"
                  className={UPLOAD_ACTION_CLASS}
                  aria-label={'确认重命名 ' + task.name}
                  onClick={() => submitRename(task)}
                >
                  确定
                </Button>
                <Button
                  variant="ghost"
                  size="sm"
                  className={UPLOAD_ACTION_CLASS}
                  aria-label={'取消重命名 ' + task.name}
                  onClick={closeRename}
                >
                  取消
                </Button>
                {renameError ? (
                  <span className="w-full text-xs text-danger" role="alert">{renameError}</span>
                ) : null}
              </div>
            ) : null}

            <div className="flex flex-wrap items-center gap-1">
              {task.state === 'uploading' ? (
                <>
                  <Button
                    variant="outline"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'暂停 ' + task.name}
                    onClick={() => onPause(task.id)}
                  >
                    暂停
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'取消 ' + task.name}
                    onClick={() => onCancel(task.id)}
                  >
                    取消
                  </Button>
                </>
              ) : null}

              {task.state === 'paused' ? (
                <>
                  <Button
                    variant="outline"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'继续 ' + task.name + '（会重新上传）'}
                    onClick={() => onResume(task.id)}
                  >
                    继续
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'移除 ' + task.name}
                    onClick={() => onRemove(task.id)}
                  >
                    移除
                  </Button>
                </>
              ) : null}

              {task.state === 'queued' ? (
                <>
                  <Button
                    variant="outline"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'优先 ' + task.name}
                    onClick={() => onPrioritize(task.id)}
                  >
                    优先
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'移除 ' + task.name}
                    onClick={() => onRemove(task.id)}
                  >
                    移除
                  </Button>
                </>
              ) : null}

              {task.state === 'error' ? (
                <>
                  <Button
                    variant="outline"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'重试 ' + task.name}
                    onClick={() => onRetry(task.id)}
                  >
                    重试
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'移除 ' + task.name}
                    onClick={() => onRemove(task.id)}
                  >
                    移除
                  </Button>
                </>
              ) : null}

              {task.state === 'conflict' ? (
                <>
                  <Button
                    variant="outline"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'覆盖 ' + task.name}
                    onClick={() => onOverwrite(task.id)}
                  >
                    覆盖
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'重命名 ' + task.name}
                    onClick={() => startRename(task)}
                  >
                    重命名
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'跳过 ' + task.name}
                    onClick={() => onSkip(task.id)}
                  >
                    跳过
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    className={UPLOAD_ACTION_CLASS}
                    aria-label={'移除 ' + task.name}
                    onClick={() => onRemove(task.id)}
                  >
                    移除
                  </Button>
                </>
              ) : null}

              {task.state === 'done' || task.state === 'skipped' ? (
                <Button
                  variant="ghost"
                  size="sm"
                  className={UPLOAD_ACTION_CLASS}
                  aria-label={'移除 ' + task.name}
                  onClick={() => onRemove(task.id)}
                >
                  移除
                </Button>
              ) : null}
            </div>
          </div>
        )
      })}
    </div>
  )
}

/** 供驱动/测试使用的一行错误文本。 */
export function uploadFailureText(error: unknown): string {
  return errorText(error)
}
