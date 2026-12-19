/* 安全清理对话框：只清理四类固定缓存，不接收路径。
 *
 * 流程：扫描 → 选择 → 危险确认 → 执行（后端自动只读预检；预演可选）。
 * 真实执行只走 `system_cleanup` 内置剧本；页面不拼 apt/journal/docker 命令。 */

import { useEffect, useState } from 'react'
import { SparklesIcon, TriangleAlertIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Skeleton } from '@/components/ui/skeleton'
import { useConfirm } from '@/components/confirm-dialog'
import {
  cleanupDefaultSelection,
  cleanupItems,
  cleanupParams,
  cleanupSelectedCount,
  useCleanupScan,
  type CleanupId,
} from '@/lib/cleanup'
import { formatDiskBytes } from '@/lib/disks'
import { failureText, reportOf, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

const CLEANUP_TIMEOUT_MS = 0

export interface CleanupDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  onDone: () => void
  onShowReport: (run: RunRecord) => void
}

export function CleanupDialog({ open, onOpenChange, onDone, onShowReport }: CleanupDialogProps) {
  const { runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const scan = useCleanupScan(open)
  const [selected, setSelected] = useState<Record<CleanupId, boolean>>({
    apt_cache: false,
    journal: false,
    docker_images: false,
    docker_build_cache: false,
  })
  const [stage, setStage] = useState<'form' | 'preview'>('form')
  const [dryRun, setDryRun] = useState<RunRecord | null>(null)
  const [failure, setFailure] = useState<{ run: RunRecord | null; text: string } | null>(null)
  const [busy, setBusy] = useState<'dry' | 'run' | null>(null)

  useEffect(() => {
    if (!open) return
    setSelected(cleanupDefaultSelection(scan.data))
    setStage('form')
    setDryRun(null)
    setFailure(null)
    setBusy(null)
    // 打开时按扫描结果默认全选；扫描完成后如果还停在表单且没有手动改过，再补一次。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, scan.data])

  const items = cleanupItems(scan.data)
  const chosen = cleanupSelectedCount(selected)
  const totalBytes = items.reduce(
    (sum, item) => (selected[item.id] && item.bytes ? sum + item.bytes : sum),
    0,
  )
  const primaryBusy = busy !== null

  function toggle(id: CleanupId, next: boolean) {
    setSelected((current) => ({ ...current, [id]: next }))
  }

  async function preview() {
    if (primaryBusy || chosen === 0) return
    setBusy('dry')
    setFailure(null)
    try {
      const run = await runs.execute('system_cleanup', cleanupParams(selected), {
        dry: true,
        timeoutMs: CLEANUP_TIMEOUT_MS,
      })
      if (!run || run.status !== 'dry_run') {
        setFailure({ run, text: failureText(run) })
        return
      }
      setDryRun(run)
      setStage('preview')
    } catch (error) {
      setFailure({ run: null, text: error instanceof Error ? error.message : String(error) })
    } finally {
      setBusy(null)
    }
  }

  async function execute() {
    if (primaryBusy || chosen === 0) return
    const approved = await confirm({
      tone: 'danger',
      title: '确认清理缓存',
      body: (
        <span>
          将清理 APT 下载缓存、7 天前系统日志、Docker 悬空镜像和 7 天前构建缓存。
          不会删除用户文件、数据库、站点、容器、命名卷或网络；清理本身不可回滚。
        </span>
      ),
      confirmLabel: '确认清理',
    })
    if (!approved) return

    setBusy('run')
    setFailure(null)
    try {
      // 直接执行；后端仍先做只读预检。当前密码由全局再认证框收集。
      const result = await runs.dryThenRun('system_cleanup', cleanupParams(selected), {
        timeoutMs: CLEANUP_TIMEOUT_MS,
        onStage: (next) => setBusy(next),
      })
      if (!result.ok) {
        setFailure({ run: result.run, text: failureText(result.run) })
        return
      }
      toast.success('缓存清理完成')
      onDone()
      onOpenChange(false)
    } catch (error) {
      setFailure({ run: null, text: error instanceof Error ? error.message : String(error) })
    } finally {
      setBusy(null)
    }
  }

  const previewStep = reportOf(dryRun)[0]
  const previewText = previewStep?.text || '后端没有返回预演摘要。'
  const previewPlan = Array.isArray(previewStep?.plan) ? previewStep.plan : []

  return (
    <>
      <Dialog open={open} onOpenChange={(next) => { if (!primaryBusy) onOpenChange(next) }}>
        <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-2xl" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle className="flex items-center gap-2">
              <SparklesIcon className="size-4" aria-hidden="true" />
              一键清理垃圾
            </DialogTitle>
            <DialogDescription>
              只清理固定缓存，不接收路径；清理不可回滚。点击清理后确认，当前密码由安全验证框收集。
            </DialogDescription>
          </DialogHeader>

          {scan.isError ? (
            <Alert variant="destructive">
              <AlertTitle>清理扫描失败</AlertTitle>
              <AlertDescription className="break-words">
                {scan.error instanceof Error ? scan.error.message : String(scan.error)}
              </AlertDescription>
              <AlertAction>
                <Button size="xs" variant="outline" onClick={() => void scan.refetch()}>重试</Button>
              </AlertAction>
            </Alert>
          ) : null}

          {scan.isPending ? (
            <div className="flex flex-col gap-2" role="status" aria-label="正在扫描可清理缓存">
              <Skeleton className="h-14 w-full" />
              <Skeleton className="h-14 w-full" />
              <Skeleton className="h-14 w-full" />
              <Skeleton className="h-14 w-full" />
            </div>
          ) : null}

          {stage === 'form' && !scan.isPending ? (
            <div className="flex flex-col gap-3">
              <Alert>
                <TriangleAlertIcon />
                <AlertTitle>只清理缓存，不动业务数据</AlertTitle>
                <AlertDescription>
                  APT 只删下载缓存；日志保留最近 7 天；Docker 只删悬空镜像和 7 天前构建缓存，
                  不删容器、卷、网络或正在使用的镜像。
                </AlertDescription>
              </Alert>

              <div className="flex flex-col gap-2">
                {items.map((item) => (
                  <label
                    key={item.id}
                    className="flex min-w-0 items-start gap-3 rounded-md border border-border p-3"
                  >
                    <Checkbox
                      className="mt-0.5"
                      checked={selected[item.id]}
                      onCheckedChange={(next) => toggle(item.id, next === true)}
                    />
                    <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                      <span className="flex flex-wrap items-baseline justify-between gap-2">
                        <span className="text-sm font-medium">{item.label}</span>
                        <span className="mono text-xs text-ink-3">
                          {item.bytes == null ? '大小未知' : formatDiskBytes(item.bytes)}
                        </span>
                      </span>
                      <span className="text-xs text-ink-3">{item.description}</span>
                    </span>
                  </label>
                ))}
              </div>

              {scan.data?.notes?.length ? (
                <Alert variant="warning">
                  <AlertTitle>部分大小未能读取</AlertTitle>
                  <AlertDescription>
                    <ul className="flex list-disc flex-col gap-1 pl-4">
                      {scan.data.notes.map((note, index) => <li key={index}>{note}</li>)}
                    </ul>
                  </AlertDescription>
                </Alert>
              ) : null}

              <p className="text-xs text-ink-3">
                已选 {chosen} 类，可回收约 {formatDiskBytes(totalBytes)}（大小未知的类别不计入估算）。
              </p>
            </div>
          ) : null}

          {stage === 'preview' ? (
            <div className="flex flex-col gap-3">
              <p className="text-sm text-ink-2">{previewText}</p>
              {previewPlan.length ? (
                <div className="flex flex-col gap-1.5">
                  <p className="text-xs font-medium text-ink-2">将执行的步骤</p>
                  <ol className="mono flex max-h-[240px] flex-col gap-1 overflow-y-auto rounded-md border border-border bg-muted/40 p-2 text-xs">
                    {previewPlan.map((line, index) => (
                      <li key={index} className="break-all">{line}</li>
                    ))}
                  </ol>
                </div>
              ) : null}
            </div>
          ) : null}

          {failure ? (
            <Alert variant="destructive">
              <AlertTitle>清理失败</AlertTitle>
              <AlertDescription>{failure.text}</AlertDescription>
              <AlertAction>
                <Button
                  size="xs"
                  variant="outline"
                  disabled={!failure.run}
                  onClick={() => { if (failure.run) onShowReport(failure.run) }}
                >
                  打开报告
                </Button>
              </AlertAction>
            </Alert>
          ) : null}

          <DialogFooter>
            {stage === 'form' ? (
              <>
                <Button variant="outline" disabled={primaryBusy} onClick={() => onOpenChange(false)}>取消</Button>
                <Button
                  variant="ghost"
                  disabled={primaryBusy || chosen === 0 || scan.isPending}
                  onClick={() => void preview()}
                >
                  {busy === 'dry' ? '生成中…' : '查看预演'}
                </Button>
                <Button
                  variant="danger"
                  disabled={primaryBusy || chosen === 0 || scan.isPending}
                  onClick={() => void execute()}
                >
                  {busy === 'run' ? '清理中…' : '清理'}
                </Button>
              </>
            ) : (
              <>
                <Button
                  variant="outline"
                  disabled={primaryBusy}
                  onClick={() => { setStage('form'); setDryRun(null); setFailure(null) }}
                >
                  返回修改
                </Button>
                <Button variant="danger" disabled={primaryBusy} onClick={() => void execute()}>
                  {primaryBusy ? '清理中…' : '确认清理'}
                </Button>
              </>
            )}
          </DialogFooter>
        </DialogContent>
      </Dialog>
      {confirmDialog}
    </>
  )
}
