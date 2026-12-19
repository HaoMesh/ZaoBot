/* 设置 → 备份：面板完整备份的创建、列表、校验、下载、删除与停机恢复说明。
 *
 * 红线：
 * - 恢复没有 Web 入口。恢复会整体替换数据目录，必须停面板后走 CLI；
 *   这里只展示命令，绝不调用恢复 API。
 * - 创建/下载/删除都先用全局密码框验证当前密码；备份口令只存在于
 *   不受控 input 的 DOM 值里，提交后清空，不进 React state/toast/日志。
 * - 所有文件都来自后端清单；前端不拼任意路径。 */

import { useEffect, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  AlertTriangleIcon,
  DownloadIcon,
  HardDriveDownloadIcon,
  Loader2Icon,
  RefreshCwIcon,
  ShieldCheckIcon,
  Trash2Icon,
} from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { CodeBlock, CodeBlockContent, CodeBlockCopyButton, CodeBlockHeader, CodeBlockTitle } from '@/components/ui/code-block'
import { DataTable, type DataColumn } from '@/components/data-table'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { EmptyState } from '@/components/empty-state'
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import {
  Table,
  TableBody,
  TableCaption,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { errorText } from '@/components/resource-view'
import { useConfirm } from '@/components/confirm-dialog'
import {
  backupSizeText,
  backupTimeText,
  createPanelBackup,
  deletePanelBackup,
  latestBackupHint,
  requestBackupDownload,
  restoreCommands,
  startBackupDownload,
  usePanelBackups,
  verifyPanelBackup,
  ZAOBOT_BACKUPS_QUERY_KEY,
  type ZaoBotBackup,
  type ZaoBotBackupCreateResult,
  type ZaoBotBackupInspection,
} from '@/lib/backups'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

const KEY_WARNING = '备份包含主密钥，泄露等于泄露全部凭证。请把归档当作 root 密码同等对待。'

function passphraseBytes(value: string): number {
  return new TextEncoder().encode(value).length
}

function invalidateBackups(queryClient: ReturnType<typeof useQueryClient>) {
  return queryClient.invalidateQueries({ queryKey: ZAOBOT_BACKUPS_QUERY_KEY })
}

/* ---------------- 创建 ---------------- */

function CreateBackupDialog({
  open,
  onOpenChange,
  onCreated,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onCreated: (result: ZaoBotBackupCreateResult) => void
}) {
  const { api, reauth } = useServices()
  const passRef = useRef<HTMLInputElement>(null)
  const confirmRef = useRef<HTMLInputElement>(null)
  const [error, setError] = useState<string | null>(null)
  const [fieldError, setFieldError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [startedAt, setStartedAt] = useState<number | null>(null)
  const [elapsed, setElapsed] = useState(0)

  useEffect(() => {
    if (!open) {
      if (passRef.current) passRef.current.value = ''
      if (confirmRef.current) confirmRef.current.value = ''
      setError(null)
      setFieldError(null)
      setBusy(false)
      setStartedAt(null)
      setElapsed(0)
    }
  }, [open])

  useEffect(() => {
    if (startedAt == null) return
    const timer = window.setInterval(() => {
      setElapsed(Math.max(0, Math.floor((Date.now() - startedAt) / 1000)))
    }, 1000)
    return () => window.clearInterval(timer)
  }, [startedAt])

  async function submit() {
    if (busy) return
    const passphrase = passRef.current?.value ?? ''
    const confirmation = confirmRef.current?.value ?? ''
    if (passphraseBytes(passphrase) < 8) {
      setFieldError('口令至少 8 字节；建议 16 字节以上。')
      return
    }
    if (passphrase !== confirmation) {
      setFieldError('两次输入的口令不一致。')
      return
    }
    setFieldError(null)
    setError(null)
    const password = await reauth.ask({
      title: '创建面板完整备份？',
      description:
        '备份包含 master.key、数据库、证书私钥与全部加密凭证。创建前需要验证当前密码；密码只用于这一次请求。',
    })
    if (password == null) return
    setBusy(true)
    setStartedAt(Date.now())
    try {
      const result = await createPanelBackup(api, password, passphrase)
      if (passRef.current) passRef.current.value = ''
      if (confirmRef.current) confirmRef.current.value = ''
      onCreated(result)
      onOpenChange(false)
    } catch (reason) {
      setError(errorText(reason))
    } finally {
      setBusy(false)
      setStartedAt(null)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (!value && busy) return
        onOpenChange(value)
      }}
    >
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!busy}>
        <DialogHeader>
          <DialogTitle>创建面板完整备份</DialogTitle>
          <DialogDescription>
            打包数据库一致快照、master.key、证书、Compose、站点与宿主配置备份、面板 TLS；
            不包含日志和数据库导出（backups/db）。
          </DialogDescription>
        </DialogHeader>

        <Alert variant="warning">
          <AlertTitle>口令丢失后备份无法恢复</AlertTitle>
          <AlertDescription>
            备份会加密保存，面板不保存口令。请使用长口令，并把下载后的归档与口令分开保存。
          </AlertDescription>
        </Alert>

        {busy ? (
          <p className="flex items-center gap-2 text-sm text-ink-2" aria-live="polite">
            <Loader2Icon className="size-4 animate-spin" />
            正在打包并加密…已用 {elapsed} 秒。站点备份较大时可能需要几分钟，请不要关闭面板。
          </p>
        ) : null}

        <FieldGroup className="gap-4">
          <Field data-invalid={fieldError ? true : undefined}>
            <FieldLabel htmlFor="zaobot-backup-passphrase">备份口令</FieldLabel>
            <Input
              id="zaobot-backup-passphrase"
              ref={passRef}
              type="password"
              autoComplete="new-password"
              spellCheck={false}
              disabled={busy}
              aria-invalid={fieldError ? true : undefined}
            />
            <FieldDescription>至少 8 字节；建议 16 字节以上。口令只用于本次加密。</FieldDescription>
          </Field>
          <Field data-invalid={fieldError ? true : undefined}>
            <FieldLabel htmlFor="zaobot-backup-passphrase-confirm">再次输入口令</FieldLabel>
            <Input
              id="zaobot-backup-passphrase-confirm"
              ref={confirmRef}
              type="password"
              autoComplete="new-password"
              spellCheck={false}
              disabled={busy}
              aria-invalid={fieldError ? true : undefined}
              onKeyDown={(event) => {
                if (event.key !== 'Enter') return
                event.preventDefault()
                void submit()
              }}
            />
            {fieldError ? <FieldError>{fieldError}</FieldError> : null}
          </Field>
        </FieldGroup>

        {error ? (
          <Alert variant="destructive">
            <AlertTitle>创建失败</AlertTitle>
            <AlertDescription className="break-words">{error}</AlertDescription>
          </Alert>
        ) : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button type="button" disabled={busy} onClick={() => void submit()}>
            {busy ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : <HardDriveDownloadIcon data-icon="inline-start" />}
            {busy ? '创建中…' : '创建并加密'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 校验 ---------------- */

function VerifyBackupDialog({
  target,
  open,
  onOpenChange,
}: {
  target: ZaoBotBackup | null
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const { api, reauth } = useServices()
  const passRef = useRef<HTMLInputElement>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [inspection, setInspection] = useState<ZaoBotBackupInspection | null>(null)
  // 校验是只读操作：请求进行中允许关闭。关闭后让旧请求的结果失效，
  // 不再对已关闭/已卸载的对话框 setState。
  const requestId = useRef(0)
  const mounted = useRef(true)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  useEffect(() => {
    if (!open) {
      requestId.current += 1
      if (passRef.current) passRef.current.value = ''
      setBusy(false)
      setError(null)
      setInspection(null)
    }
  }, [open, target?.file])

  async function submit() {
    if (!target || busy) return
    const file = target.file
    const passphrase = passRef.current?.value ?? ''
    if (passphraseBytes(passphrase) < 8) {
      setError('口令至少 8 字节。')
      return
    }
    const id = ++requestId.current
    const password = await reauth.ask({
      title: '校验面板完整备份？',
      description: '校验会解密归档、解包到临时目录并运行数据库检查，需要验证当前密码。',
    })
    if (password == null || !mounted.current || id !== requestId.current) return
    setBusy(true)
    setError(null)
    setInspection(null)
    try {
      const result = await verifyPanelBackup(api, file, passphrase, password)
      if (!mounted.current || id !== requestId.current) return
      setInspection(result)
      if (passRef.current) passRef.current.value = ''
    } catch (reason) {
      if (!mounted.current || id !== requestId.current) return
      setError(errorText(reason))
    } finally {
      if (mounted.current && id === requestId.current) setBusy(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>校验备份</DialogTitle>
          <DialogDescription>
            只读校验 <span className="mono break-all">{target?.file ?? ''}</span>：
            解密、检查 MANIFEST/schema、解包到临时目录并跑数据库
            quick_check。不会改动当前数据目录；需要与归档大小相当的临时空间。
          </DialogDescription>
        </DialogHeader>

        {!inspection ? (
          <div className="flex flex-col gap-3">
            <Field>
              <FieldLabel htmlFor="zaobot-backup-verify-passphrase">备份口令</FieldLabel>
              <Input
                id="zaobot-backup-verify-passphrase"
                ref={passRef}
                type="password"
                autoComplete="off"
                spellCheck={false}
                disabled={busy}
                onKeyDown={(event) => {
                  if (event.key !== 'Enter') return
                  event.preventDefault()
                  void submit()
                }}
              />
              <FieldDescription>至少 8 字节；口令不会被保存。</FieldDescription>
            </Field>
            {busy ? (
              <p className="flex items-center gap-2 text-sm text-ink-2" aria-live="polite">
                <Loader2Icon className="size-4 animate-spin" />
                正在解密并校验，可能需要几分钟…
              </p>
            ) : null}
            {error ? (
              <Alert variant="destructive">
                <AlertTitle>校验没有通过</AlertTitle>
                <AlertDescription className="break-words">{error}</AlertDescription>
              </Alert>
            ) : null}
          </div>
        ) : (
          <div className="flex flex-col gap-3" data-testid="backup-inspection">
            <Alert variant="default">
              <ShieldCheckIcon />
              <AlertTitle>归档完整，可以用于停机恢复</AlertTitle>
              <AlertDescription>
                schema v{inspection.schema_version} · {inspection.total_files} 个文件 · ZAOBOTENC 加密
              </AlertDescription>
            </Alert>
            <dl className="grid grid-cols-1 gap-2 text-sm sm:grid-cols-2">
              <div>
                <dt className="text-ink-3">创建时间</dt>
                <dd className="mono break-all">{inspection.created_at || '—'}</dd>
              </div>
              <div>
                <dt className="text-ink-3">主机 / 面板版本</dt>
                <dd className="mono break-all">
                  {(inspection.hostname || '—') + ' / ' + (inspection.zaobot_version || '—')}
                </dd>
              </div>
              <div>
                <dt className="text-ink-3">大小</dt>
                <dd className="mono">{backupSizeText(inspection.bytes)}</dd>
              </div>
              <div>
                <dt className="text-ink-3">SHA-256</dt>
                <dd className="mono break-all text-xs">{inspection.sha256 || '—'}</dd>
              </div>
            </dl>
            <div className="overflow-hidden rounded-lg border">
              <Table className="text-sm">
                <TableCaption className="sr-only">备份内容文件数</TableCaption>
                <TableHeader className="bg-muted/50 text-left text-ink-3">
                  <TableRow>
                    <TableHead className="px-3 py-2 font-medium">内容</TableHead>
                    <TableHead className="px-3 py-2 text-right font-medium">文件数</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {inspection.counts.map((item) => (
                    <TableRow key={item.name} className="border-t">
                      <TableCell className="mono px-3 py-2">{item.name}</TableCell>
                      <TableCell className="px-3 py-2 text-right tabular-nums">{item.count}</TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            </div>
            <p className="text-xs text-ink-3">
              真正恢复仍需停机执行 CLI；面板运行中会因数据目录锁拒绝恢复。
            </p>
          </div>
        )}

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            关闭
          </Button>
          {!inspection ? (
            <Button type="button" disabled={busy} onClick={() => void submit()}>
              {busy ? '校验中…' : '开始校验'}
            </Button>
          ) : null}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 恢复说明 ---------------- */

function RestoreDialog({
  target,
  dir,
  dataDir,
  open,
  onOpenChange,
  onVerify,
}: {
  target: ZaoBotBackup | null
  dir: string
  dataDir: string
  open: boolean
  onOpenChange: (open: boolean) => void
  onVerify: (item: ZaoBotBackup) => void
}) {
  if (!target) return null
  const commands = dir && dataDir
    ? restoreCommands(dataDir, dir, target.file)
    : []
  const commandText = commands.join('\n')

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>停机恢复说明</DialogTitle>
          <DialogDescription>
            从 <span className="mono break-all">{target.file}</span> 恢复会整体替换面板数据目录。
            Web 面板不能在自己运行时恢复自己。
          </DialogDescription>
        </DialogHeader>
        <Alert variant="warning">
          <AlertTriangleIcon />
          <AlertTitle>恢复前先停止面板</AlertTitle>
          <AlertDescription>
            恢复器会先拿数据目录锁；面板仍在运行时直接拒绝。恢复会把当前数据目录整体改名为
            <code className="mono mx-1">.pre-restore-&lt;时间戳&gt;</code>
            保留，解包校验失败会自动移回。成功前请确认归档与口令都可用。
          </AlertDescription>
        </Alert>
        <ol className="list-decimal space-y-1 ps-5 text-sm text-ink-2">
          <li>先创建一份当前状态的完整备份，并下载到另一台机器。</li>
          <li>用「校验」确认归档完整、schema 不高于当前面板、口令正确。</li>
          <li>在服务器终端执行下面的命令；恢复时按提示输入备份口令。</li>
          <li>启动后核对站点、证书、数据库连接与登录密码；确认无误再删除 .pre-restore 目录。</li>
        </ol>
        {commands.length ? (
          <CodeBlock>
            <CodeBlockHeader>
              <CodeBlockTitle>终端命令</CodeBlockTitle>
              <CodeBlockCopyButton value={commandText} />
            </CodeBlockHeader>
            <CodeBlockContent wrap>{commandText + '\n'}</CodeBlockContent>
          </CodeBlock>
        ) : (
          <Alert variant="warning">
            <AlertTitle>备份目录未知</AlertTitle>
            <AlertDescription>请先刷新备份列表，再打开恢复说明。</AlertDescription>
          </Alert>
        )}
        <p className="text-xs text-ink-3">
          以上假设二进制是 /usr/local/bin/zaobot、服务名是 zaobot；自定义安装请按实际路径替换。
          恢复成功后旧目录仍保留，磁盘空间不足时不要提前删除。
        </p>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>关闭</Button>
          <Button
            type="button"
            onClick={() => {
              onOpenChange(false)
              onVerify(target)
            }}
          >
            先校验这份备份
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 页面 ---------------- */

export function BackupSection() {
  const { api, reauth } = useServices()
  const queryClient = useQueryClient()
  const query = usePanelBackups()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [createOpen, setCreateOpen] = useState(false)
  const [verifyTarget, setVerifyTarget] = useState<ZaoBotBackup | null>(null)
  const [restoreTarget, setRestoreTarget] = useState<ZaoBotBackup | null>(null)
  const [created, setCreated] = useState<ZaoBotBackupCreateResult | null>(null)
  const [busyFile, setBusyFile] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)

  const items = query.data?.items ?? []

  async function refresh() {
    await query.refetch()
  }

  async function download(item: ZaoBotBackup) {
    if (busyFile) return
    setActionError(null)
    const password = await reauth.ask({
      title: '下载完整备份？',
      description:
        '归档包含 master.key、数据库与证书私钥，下载前需要验证当前密码。下载后请把它当作 root 凭证保管。',
    })
    if (password == null) return
    setBusyFile(item.file)
    try {
      const ticket = await requestBackupDownload(api, item.file, password)
      startBackupDownload(ticket.url)
    } catch (reason) {
      setActionError(errorText(reason))
    } finally {
      setBusyFile(null)
    }
  }

  async function remove(item: ZaoBotBackup) {
    if (busyFile) return
    setActionError(null)
    const approved = await confirm({
      tone: 'danger',
      title: '删除备份 ' + item.file,
      body:
        '只删除这一个归档文件；面板当前数据不受影响。如果这是唯一一份可用备份，删除后将无法用它恢复。',
      confirmLabel: '删除备份',
      requireText: item.file,
    })
    if (!approved) return
    const password = await reauth.ask({
      title: '删除面板备份？',
      description: '删除前需要验证当前密码。这个操作不可撤销。',
    })
    if (password == null) return
    setBusyFile(item.file)
    try {
      await deletePanelBackup(api, item.file, password)
      toast.success('已删除备份 ' + item.file)
      if (verifyTarget?.file === item.file) setVerifyTarget(null)
      if (restoreTarget?.file === item.file) setRestoreTarget(null)
      await invalidateBackups(queryClient)
    } catch (reason) {
      setActionError(errorText(reason))
    } finally {
      setBusyFile(null)
    }
  }

  const columns: Array<DataColumn<ZaoBotBackup>> = [
    {
      key: 'file',
      title: '文件',
      mono: true,
      truncate: 'mid',
      render: (row) => (
        <span className="flex min-w-0 items-center gap-2">
          <span className="truncate">{row.file}</span>
          <Badge variant="ok">加密</Badge>
        </span>
      ),
      titleValue: (row) => row.file,
    },
    { key: 'size', title: '大小', num: true, render: (row) => backupSizeText(row.bytes) },
    { key: 'time', title: '备份时间', render: (row) => backupTimeText(row.modified_at) },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[300px]',
      render: (row) => (
        <span className="flex flex-wrap items-center gap-1">
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={Boolean(busyFile)}
            onClick={() => void download(row)}
          >
            <DownloadIcon data-icon="inline-start" />
            {busyFile === row.file ? '处理中…' : '下载'}
          </Button>
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={Boolean(busyFile)}
            onClick={() => setVerifyTarget(row)}
          >
            校验
          </Button>
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={Boolean(busyFile)}
            onClick={() => setRestoreTarget(row)}
          >
            恢复说明
          </Button>
          <Button
            type="button"
            size="xs"
            variant="ghost"
            disabled={Boolean(busyFile)}
            onClick={() => void remove(row)}
            aria-label={'删除 ' + row.file}
          >
            <Trash2Icon />
          </Button>
        </span>
      ),
    },
  ]

  return (
    <div className="flex flex-col gap-4">
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle className="flex flex-wrap items-center justify-between gap-2">
            <span>面板完整备份</span>
            <span className="flex flex-wrap gap-2">
              <Button
                size="sm"
                variant="outline"
                disabled={query.isFetching || Boolean(busyFile)}
                onClick={() => void refresh()}
              >
                <RefreshCwIcon data-icon="inline-start" className={query.isFetching ? 'animate-spin' : undefined} />
                刷新
              </Button>
              <Button size="sm" onClick={() => setCreateOpen(true)}>
                <HardDriveDownloadIcon data-icon="inline-start" />
                创建备份
              </Button>
            </span>
          </CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <p className="text-sm text-ink-2">
            备份数据库一致快照、master.key、证书、Compose、站点/宿主配置与面板 TLS；
            排除日志和数据库导出。{latestBackupHint(items)}
          </p>
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-ink-3">
            <span>保存目录</span>
            <code className="mono break-all rounded bg-muted px-1.5 py-0.5">{query.data?.dir || '—'}</code>
            {query.data?.truncated ? <Badge variant="warn">只显示最近 500 份</Badge> : null}
          </div>
          <Alert variant="warning">
            <AlertTitle>恢复只能停机执行</AlertTitle>
            <AlertDescription>
              归档含主密钥与全部凭据，创建/下载/删除都要当前密码。恢复会整体替换数据目录，
              Web 端只提供只读校验与 CLI 命令，不在面板运行时恢复自己。
            </AlertDescription>
          </Alert>
          {actionError ? (
            <Alert variant="destructive">
              <AlertTitle>操作失败</AlertTitle>
              <AlertDescription className="break-words">{actionError}</AlertDescription>
            </Alert>
          ) : null}
          {created ? (
            <Alert variant="default">
              <ShieldCheckIcon />
              <AlertTitle>已创建 {created.file}</AlertTitle>
              <AlertDescription>
                {backupSizeText(created.bytes)} · {created.total_files} 个文件 · schema v
                {created.schema_version}
                {created.weak_passphrase ? ' · 口令偏短，建议下次使用 16 字节以上' : ''}
                {created.checkpoint_waited ? ' · WAL 未截断，但快照一致' : ''}
                。请立即下载并异地保存。
              </AlertDescription>
              <Button size="xs" variant="outline" className="mt-2" onClick={() => setCreated(null)}>
                知道了
              </Button>
            </Alert>
          ) : null}
        </CardContent>
      </Card>

      {query.isPending && !query.data ? <Skeleton className="h-48 w-full" /> : null}

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>读取备份列表失败</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <Button size="sm" variant="outline" className="mt-2" onClick={() => void query.refetch()}>
            重试
          </Button>
        </Alert>
      ) : null}

      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次清单</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
        </Alert>
      ) : null}

      {query.data ? (
        items.length ? (
          <DataTable
            columns={columns}
            rows={items}
            rowKey={(row) => row.file}
            minWidth={820}
            refreshing={query.isFetching || Boolean(busyFile)}
            empty="还没有备份"
          />
        ) : (
          <EmptyState
            icon={HardDriveDownloadIcon}
            title="还没有面板完整备份"
            body="创建一份加密归档，下载到另一台机器；这样即使服务器磁盘损坏，也能按 CLI 步骤恢复。"
            action={<Button onClick={() => setCreateOpen(true)}>创建第一份备份</Button>}
          />
        )
      ) : null}

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>备份边界</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 p-4 text-sm text-ink-2">
          <p>{KEY_WARNING}</p>
          <p>不包含：nginx 日志、backups/db 数据库导出。恢复后请重新确认外部服务与凭据。</p>
          <p>数据库导出请到「数据库 → 备份」单独管理；站点文件另行备份。</p>
        </CardContent>
      </Card>

      <CreateBackupDialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        onCreated={(result) => {
          setCreated(result)
          toast.success('已创建加密备份 ' + result.file)
          void invalidateBackups(queryClient)
        }}
      />
      <VerifyBackupDialog
        target={verifyTarget}
        open={verifyTarget != null}
        onOpenChange={(open) => {
          if (!open) setVerifyTarget(null)
        }}
      />
      <RestoreDialog
        target={restoreTarget}
        dir={query.data?.dir ?? ''}
        dataDir={query.data?.data_dir ?? ''}
        open={restoreTarget != null}
        onOpenChange={(open) => {
          if (!open) setRestoreTarget(null)
        }}
        onVerify={setVerifyTarget}
      />
      {confirmDialog}
    </div>
  )
}
