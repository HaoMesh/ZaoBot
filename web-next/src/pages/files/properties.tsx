/* 文件属性对话框（资源管理器式）：常规 / 详细信息 / 历史版本 / 权限。
 *
 * 常规页保留原有只读字段：单条显示完整元数据，多选显示汇总；单个目录打开
 * 时自动请求一次 `GET /files/usage` 递归统计大小（不跟随软链，后端
 * 200,000 条目 / 30 秒上限），普通文件、软链和多选都不发 usage 请求。
 *
 * 权限页是唯一可编辑的页签：后端只支持 chmod mode，不支持改 owner/group，
 * 因此所有者/用户组只读显示 uid:gid；3x3 rwx 复选框与八进制输入双向同步。
 * `initialTab='permissions'` 时标题沿用「修改权限 / 批量修改权限」，供文件页
 * 把原 ChmodDialog 的入口迁移进来。
 *
 * 历史版本页仅对单个普通文件可用，内嵌 BackupHistoryPanel；目录、软链和
 * 多选显示不可用提示。对话框内容 70dvh 内部滚动，375px 下不横向溢出。 */

import { useEffect, useState } from 'react'
import type React from 'react'
import type { JSX } from 'react'
import { Loader2Icon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import {
  BACKUP_KEEP,
  chmodPath,
  fetchUsage,
  fileErrorInfo,
  formatMode,
  formatMtime,
  formatSize,
  isSpecialKind,
  joinPath,
  kindLabel,
  useFileReauth,
  validMode,
  type FileEntry,
  type FileErrorInfo,
  type UsageReport,
} from '@/lib/files'
import { BackupHistoryPanel } from './backups'
import { FileErrorAlert } from './dialogs'

export type PropertiesTab = 'general' | 'details' | 'history' | 'permissions'

export interface PropertiesDialogProps {
  open: boolean
  currentPath: string
  entries: FileEntry[]
  /** 条目自身没带 access 时沿用目录列表的访问等级。 */
  fallbackAccess?: string | null
  /** 打开时默认页签，缺省 general。 */
  initialTab?: PropertiesTab
  onOpenChange: (open: boolean) => void
  /** 权限保存成功、历史版本恢复成功后调用（刷新目录）。 */
  onDone?: () => void
}

/** 权限八进制对应的 rwx 文本（不含 setuid/setgid/sticky 的 s/t 表示）。 */
function modeRwx(mode: number): string {
  const bits = (shift: number) => {
    const value = (mode >> shift) & 0o7
    return `${value & 0o4 ? 'r' : '-'}${value & 0o2 ? 'w' : '-'}${value & 0o1 ? 'x' : '-'}`
  }
  return bits(6) + bits(3) + bits(0)
}

/** 八进制输入解析；非法时返回 null（复选框全未选中，等用户改对）。 */
function parseMode(raw: string): number | null {
  if (validMode(raw)) return null
  return Number.parseInt(raw.trim(), 8)
}

const ACCESS_TEXT: Record<string, string> = {
  free: '自由访问：可以读写。',
  host_config: '宿主配置：可编辑；保存前自动备份，面板不会自动重载服务。',
  readonly: '只读：只能查看，不能写入。',
  forbidden: '禁止访问：当前账号没有权限。',
}

function accessText(access: string | null | undefined, fallback?: string | null): string {
  const level = access ?? fallback
  if (!level) return '未知'
  return ACCESS_TEXT[level] ?? `其他（${level}）`
}

function typeText(entry: FileEntry): string {
  if (entry.kind === 'symlink') {
    return entry.link_kind ? `软链接（目标：${kindLabel(entry.link_kind)}）` : '软链接'
  }
  if (isSpecialKind(entry.kind)) return `${kindLabel(entry.kind)}（特殊）`
  return kindLabel(entry.kind)
}

function sizeText(entry: FileEntry): string {
  if (entry.kind === 'dir') return '—（目录）'
  return `${formatSize(entry.size)}（${entry.size} 字节）`
}

/** toast 目前只有 success/error；部分失败按产品语义优先用 warning（测试替身
 * 或未来版本提供时），没有 warning 时退回 error，不静默失败。 */
function toastWarning(message: string) {
  const warning = (toast as unknown as { warning?: (text: string) => void }).warning
  if (typeof warning === 'function') warning(message)
  else toast.error(message)
}

function Row({
  label,
  mono,
  children,
}: {
  label: string
  mono?: boolean
  children: React.ReactNode
}) {
  return (
    <>
      <dt className="text-ink-3">{label}</dt>
      <dd className={mono ? 'mono break-all' : 'break-words'}>{children}</dd>
    </>
  )
}

interface BatchFailure {
  name: string
  message: string
}

const CONTENT_CLASS = 'max-h-[70dvh] min-w-0 overflow-x-hidden overflow-y-auto pr-1'

const PERMISSION_ROWS = [
  { label: '读取', bit: 0o4 },
  { label: '写入', bit: 0o2 },
  { label: '执行', bit: 0o1 },
] as const

const PERMISSION_COLUMNS = [
  { label: '所有者', shift: 6 },
  { label: '用户组', shift: 3 },
  { label: '公共', shift: 0 },
] as const

export function PropertiesDialog({
  open,
  currentPath,
  entries,
  fallbackAccess,
  initialTab,
  onOpenChange,
  onDone,
}: PropertiesDialogProps): JSX.Element | null {
  /* 单目录的递归统计：只在对话框打开且目标是真目录时请求。请求可被关闭/
   * 换目标取消；失败给出文案和重试，不静默。 */
  const { api } = useServices()
  const withReauth = useFileReauth()
  const [usage, setUsage] = useState<UsageReport | null>(null)
  const [usageError, setUsageError] = useState<FileErrorInfo | null>(null)
  const [usageLoading, setUsageLoading] = useState(false)
  const [usageAttempt, setUsageAttempt] = useState(0)

  const [tab, setTab] = useState<PropertiesTab>(initialTab ?? 'general')
  const [mode, setMode] = useState('0644')
  const [busy, setBusy] = useState(false)
  const [permissionError, setPermissionError] = useState<unknown>(null)
  const [failures, setFailures] = useState<BatchFailure[]>([])

  const single = entries.length === 1 ? entries[0] : null
  const fullPath = single ? joinPath(currentPath, single.name) : currentPath
  const usagePath = single?.kind === 'dir' ? fullPath : null

  const defaultMode =
    entries.length && entries.every((entry) => entry.mode === entries[0].mode)
      ? formatMode(entries[0].mode)
      : '0644'

  /* 打开时回到默认页签并重置权限编辑状态；关闭时保留 state 但下一次打开会重置。 */
  useEffect(() => {
    if (!open) return
    setTab(initialTab ?? 'general')
    setMode(defaultMode)
    setBusy(false)
    setPermissionError(null)
    setFailures([])
    // defaultMode 由本次打开的 entries 决定；entries 引用在打开期间保持稳定。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, initialTab])

  useEffect(() => {
    setUsage(null)
    setUsageError(null)
    if (!open || !usagePath) {
      setUsageLoading(false)
      return
    }
    let alive = true
    const controller = new AbortController()
    setUsageLoading(true)
    fetchUsage(api, usagePath, controller.signal)
      .then((report) => {
        if (alive) setUsage(report)
      })
      .catch((error) => {
        if (alive) setUsageError(fileErrorInfo(error))
      })
      .finally(() => {
        if (alive) setUsageLoading(false)
      })
    return () => {
      alive = false
      controller.abort()
    }
  }, [api, open, usageAttempt, usagePath])

  if (!entries.length) return null

  const totalBytes = entries
    .filter((entry) => entry.kind === 'file')
    .reduce((sum, entry) => sum + entry.size, 0)
  const modes = [...new Set(entries.map((entry) => entry.mode & 0o7777))]
  const owners = [...new Set(entries.map((entry) => `${entry.uid}:${entry.gid}`))]
  const accessLevels = [...new Set(entries.map((entry) => accessText(entry.access, fallbackAccess)))]
  const mtimes = entries.map((entry) => entry.mtime)
  const oldestMtime = Math.min(...mtimes)
  const newestMtime = Math.max(...mtimes)
  const kindCounts = new Map<string, number>()
  for (const entry of entries) {
    const label = kindLabel(entry.kind)
    kindCounts.set(label, (kindCounts.get(label) ?? 0) + 1)
  }
  const modeValue = parseMode(mode)

  const permissionMode = initialTab === 'permissions'
  const title = permissionMode
    ? single
      ? '修改权限'
      : '批量修改权限'
    : single
      ? '属性'
      : `${entries.length} 项属性`

  function sizeContent(entry: FileEntry): React.ReactNode {
    if (entry.kind !== 'dir') return sizeText(entry)
    if (usageLoading) return <span className="text-ink-3">正在统计…</span>
    if (usageError) {
      return (
        <span className="flex flex-wrap items-center gap-2">
          <span className="text-danger">
            统计失败：{usageError.message}
            {usageError.hint ? `（${usageError.hint}）` : ''}
          </span>
          <Button
            size="xs"
            variant="outline"
            onClick={() => setUsageAttempt((value) => value + 1)}
          >
            重试
          </Button>
        </span>
      )
    }
    if (!usage) return '—（目录）'
    return (
      <span className="flex flex-col gap-0.5">
        <span>
          {formatSize(usage.bytes)}
          <span className="text-ink-3">
            （{usage.files} 个文件 / {usage.dirs} 个目录）
          </span>
        </span>
        {usage.errors > 0 ? (
          <span className="text-xs text-ink-3">{usage.errors} 项无法读取</span>
        ) : null}
        {usage.truncated ? (
          <span className="text-xs text-warn">达到统计上限，结果可能不完整</span>
        ) : null}
      </span>
    )
  }

  /** 详细信息页的 usage 展示：单个目录显示文件/目录/错误/截断，其它显示不可用。 */
  function usageContent(entry: FileEntry): React.ReactNode {
    if (entry.kind !== 'dir') return '—（仅目录统计）'
    if (usageLoading) return <span className="text-ink-3">正在统计…</span>
    if (usageError) {
      return (
        <span className="flex flex-wrap items-center gap-2">
          <span className="text-danger">
            统计失败：{usageError.message}
            {usageError.hint ? `（${usageError.hint}）` : ''}
          </span>
          <Button size="xs" variant="outline" onClick={() => setUsageAttempt((value) => value + 1)}>
            重试
          </Button>
        </span>
      )
    }
    if (!usage) return '—（目录）'
    return (
      <span className="flex flex-col gap-0.5">
        <span>
          {formatSize(usage.bytes)}
          <span className="text-ink-3">
            （{usage.files} 个文件 / {usage.dirs} 个目录）
          </span>
        </span>
        <span className="text-xs text-ink-3">{usage.errors} 项无法读取</span>
        {usage.truncated ? (
          <span className="text-xs text-warn">达到统计上限，结果可能不完整</span>
        ) : null}
      </span>
    )
  }

  function togglePermission(shift: number, bit: number, checked: boolean) {
    const current = parseMode(mode) ?? 0
    const mask = bit << shift
    const next = checked ? current | mask : current & ~mask
    setMode(formatMode(next))
  }

  async function savePermissions() {
    if (busy) return
    const invalid = validMode(mode)
    if (invalid) {
      setPermissionError(new Error(invalid))
      return
    }
    const value = mode.trim()
    setBusy(true)
    setPermissionError(null)
    setFailures([])
    if (single) {
      try {
        const out = await withReauth((options) => chmodPath(api, fullPath, value, options), 'chmod')
        toast.success(`${single.name} 的权限改为 ${out.mode}`)
        onDone?.()
        onOpenChange(false)
      } catch (caught) {
        setPermissionError(caught)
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
      onDone?.()
    }
    if (failed.length) {
      const preview = failed.slice(0, 3).map((item) => `${item.name}：${item.message}`).join('；')
      toastWarning(`有 ${failed.length} 项权限修改失败：${preview}`)
      setFailures(failed)
    } else {
      onOpenChange(false)
    }
    setBusy(false)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription className={single ? 'mono break-all' : 'break-all'}>
            {single
              ? fullPath
              : permissionMode
                ? `将对 ${entries.length} 项分别执行 chmod，逐项进行。`
                : '只读汇总；不递归统计目录内容。'}
          </DialogDescription>
        </DialogHeader>

        <Tabs value={tab} onValueChange={(value) => setTab(value as PropertiesTab)}>
          <TabsList className="w-full">
            <TabsTrigger value="general">常规</TabsTrigger>
            <TabsTrigger value="details">详细信息</TabsTrigger>
            <TabsTrigger value="history">历史版本</TabsTrigger>
            <TabsTrigger value="permissions">权限</TabsTrigger>
          </TabsList>

          <TabsContent value="general" className={CONTENT_CLASS}>
            {single ? (
              <dl className="grid grid-cols-[5.5rem_minmax(0,1fr)] gap-x-3 gap-y-2 text-sm">
                <Row label="名称" mono>{single.name}</Row>
                <Row label="完整路径" mono>{fullPath}</Row>
                <Row label="类型">{typeText(single)}</Row>
                <Row label="大小">{sizeContent(single)}</Row>
                <Row label="权限" mono>{formatMode(single.mode)}（{modeRwx(single.mode)}）</Row>
                <Row label="所有者" mono>{single.uid}:{single.gid}</Row>
                <Row label="修改时间">{formatMtime(single.mtime)}</Row>
                {single.link_target ? (
                  <Row label="软链目标" mono>
                    {single.link_target}
                    {single.kind === 'symlink' && single.link_kind === null ? '（失效）' : ''}
                  </Row>
                ) : null}
                <Row label="访问等级">{accessText(single.access, fallbackAccess)}</Row>
              </dl>
            ) : (
              <dl className="grid grid-cols-[5.5rem_minmax(0,1fr)] gap-x-3 gap-y-2 text-sm">
                <Row label="条目数">{entries.length} 项</Row>
                <Row label="总文件大小">
                  {formatSize(totalBytes)}（{totalBytes} 字节；只累加普通文件，目录不递归计算）
                </Row>
                <Row label="共同父目录" mono>{currentPath}</Row>
                <Row label="权限是否一致">
                  {modes.length === 1
                    ? `一致（${formatMode(modes[0])} ${modeRwx(modes[0])}）`
                    : `不一致（${modes.map((mode) => formatMode(mode)).join('、')}）`}
                </Row>
              </dl>
            )}
          </TabsContent>

          <TabsContent value="details" className={CONTENT_CLASS}>
            {single ? (
              <dl className="grid grid-cols-[5.5rem_minmax(0,1fr)] gap-x-3 gap-y-2 text-sm">
                <Row label="名称" mono>{single.name}</Row>
                <Row label="完整路径" mono>{fullPath}</Row>
                <Row label="类型">{typeText(single)}</Row>
                <Row label="大小">{sizeText(single)}</Row>
                <Row label="权限" mono>
                  {`${formatMode(single.mode)}（${modeRwx(single.mode)}）· 0o${(
                    single.mode & 0o7777
                  ).toString(8)}`}
                </Row>
                <Row label="所有者" mono>{single.uid}:{single.gid}</Row>
                <Row label="修改时间">
                  {formatMtime(single.mtime)}（{single.mtime}）
                </Row>
                <Row label="软链目标" mono>
                  {single.link_target ?? '—'}
                  {single.kind === 'symlink' && single.link_kind === null ? '（失效）' : ''}
                </Row>
                <Row label="访问等级">{accessText(single.access, fallbackAccess)}</Row>
                <Row label="目录用量">{usageContent(single)}</Row>
              </dl>
            ) : (
              <dl className="grid grid-cols-[6.5rem_minmax(0,1fr)] gap-x-3 gap-y-2 text-sm">
                <Row label="条目数">{entries.length} 项</Row>
                <Row label="类型分布">
                  {[...kindCounts.entries()].map(([label, count]) => `${label} ${count}`).join('、')}
                </Row>
                <Row label="总文件大小">
                  {formatSize(totalBytes)}（{totalBytes} 字节；只累加普通文件）
                </Row>
                <Row label="共同父目录" mono>{currentPath}</Row>
                <Row label="权限集合">
                  {modes.map((mode) => `${formatMode(mode)}（${modeRwx(mode)}）`).join('、')}
                </Row>
                <Row label="所有者 / 用户组" mono>{owners.join('、')}</Row>
                <Row label="修改时间范围">
                  {oldestMtime === newestMtime
                    ? formatMtime(oldestMtime)
                    : `${formatMtime(oldestMtime)} ~ ${formatMtime(newestMtime)}`}
                </Row>
                <Row label="访问等级">{accessLevels.join('、')}</Row>
                <Row label="目录用量">不递归统计（多选）</Row>
              </dl>
            )}
          </TabsContent>

          <TabsContent value="history" className={CONTENT_CLASS}>
            {single?.kind === 'file' ? (
              <div className="flex min-w-0 flex-col gap-3">
                <p className="text-xs text-ink-3">
                  保存时面板会自动备份原文件，仅保留最近 {BACKUP_KEEP} 份。读取备份不需要密码；
                  恢复敏感宿主路径时会要求当前密码。
                </p>
                <BackupHistoryPanel
                  path={fullPath}
                  active={open && tab === 'history'}
                  onRestored={() => onDone?.()}
                />
              </div>
            ) : (
              <div className="rounded-lg border border-dashed p-4 text-sm text-ink-3">
                <p>只有普通文件有历史版本</p>
                <p className="mt-1 text-xs">
                  {single
                    ? single.kind === 'dir'
                      ? '目录不会自动备份。'
                      : single.kind === 'symlink'
                        ? '软链接本身不保存内容，因此没有历史版本。'
                        : '特殊文件没有历史版本。'
                    : '多选时请逐个打开文件查看历史版本。'}
                </p>
              </div>
            )}
          </TabsContent>

          <TabsContent value="permissions" className={CONTENT_CLASS}>
            <div className="flex min-w-0 flex-col gap-4">
              <dl className="grid grid-cols-[7.5rem_minmax(0,1fr)] gap-x-3 gap-y-2 text-sm">
                <Row label="所有者 / 用户组" mono>
                  {single ? `${single.uid}:${single.gid}` : owners.join('、')}
                </Row>
              </dl>

              <div className="flex min-w-0 flex-col gap-2">
                <div className="grid grid-cols-[4.5rem_repeat(3,minmax(0,1fr))] items-center gap-2 text-sm">
                  <span />
                  {PERMISSION_COLUMNS.map((column) => (
                    <span key={column.label} className="text-center text-xs text-ink-3">
                      {column.label}
                    </span>
                  ))}
                  {PERMISSION_ROWS.map((row) => (
                    <div key={row.label} className="contents">
                      <span>{row.label}</span>
                      {PERMISSION_COLUMNS.map((column) => {
                        const mask = row.bit << column.shift
                        const checked =
                          modeValue !== null ? (modeValue & mask) !== 0 : false
                        return (
                          <span key={column.label} className="flex items-center justify-center">
                            <Checkbox
                              aria-label={`${column.label} ${row.label}`}
                              checked={checked}
                              disabled={busy}
                              onCheckedChange={(value) =>
                                togglePermission(column.shift, row.bit, value === true)
                              }
                            />
                          </span>
                        )
                      })}
                    </div>
                  ))}
                </div>
                <p className="text-xs text-ink-3">
                  面板只支持数字权限（chmod），不能修改所有者或用户组。
                </p>
              </div>

              <Field>
                <FieldLabel htmlFor="files-chmod-mode">权限（八进制）</FieldLabel>
                <Input
                  id="files-chmod-mode"
                  className="mono"
                  value={mode}
                  autoComplete="off"
                  inputMode="numeric"
                  disabled={busy}
                  onChange={(event) => setMode(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault()
                      void savePermissions()
                    }
                  }}
                />
                <FieldDescription>
                  {single ? `当前 ${formatMode(single.mode)}。` : `将分别设置 ${entries.length} 项的权限。`}
                  4 位，例如 0644 / 0600 / 0755。
                </FieldDescription>
              </Field>

              {permissionError ? <FileErrorAlert error={permissionError} /> : null}

              {failures.length ? (
                <Alert variant="warning">
                  <AlertTitle>有 {failures.length} 项失败</AlertTitle>
                  <AlertDescription>
                    <ul className="mono max-h-40 max-w-full overflow-y-auto rounded border bg-card p-2 text-xs">
                      {failures.slice(0, 50).map((item) => (
                        <li key={item.name} className="break-all">{item.name}：{item.message}</li>
                      ))}
                    </ul>
                    {failures.length > 50 ? <span>…还有 {failures.length - 50} 项未列出。</span> : null}
                  </AlertDescription>
                </Alert>
              ) : null}

              <div className="flex justify-end">
                <Button disabled={busy} onClick={() => void savePermissions()}>
                  {busy ? (
                    <>
                      <Loader2Icon data-icon="inline-start" className="animate-spin" />
                      保存中…
                    </>
                  ) : '保存'}
                </Button>
              </div>
            </div>
          </TabsContent>
        </Tabs>
      </DialogContent>
    </Dialog>
  )
}
