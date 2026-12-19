/* 执行报告（F-08a 起为公共组件）：剧本页运行对话框、待批准详情与旧的
 * 容器/应用页报告共用一份呈现。
 *
 * 覆盖：预演/真实两套措辞、步骤轨与状态、失败/跳过/回滚、耗时、复制报告。
 * 敏感值不在渲染层清洗——后端在 runs.params / report / SSE 里已替换为
 * <redacted>；本组件只显示拿到的数据，绝不用本地参数重建报告。 */

import { CopyIcon } from 'lucide-react'
import { Link } from 'react-router'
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
import { StatusLamp, type LampTone } from '@/components/status-lamp'
import {
  durationText,
  formatDateTime,
  reportCounts,
  reportDurationMs,
  reportText,
  stepStatusMeta,
  triggerLabel,
} from '@/lib/automation'
import { reportOf, statusLabel, type RunRecord, type RunStep, composeRepairHint } from '@/lib/runs'
import { toast } from '@/lib/toast'
import { cn } from '@/lib/utils'

const RUN_TONES: Record<string, LampTone> = {
  ok: 'ok',
  failed: 'danger',
  dry_run: 'off',
  running: 'running',
  queued: 'pending',
  skipped: 'skipped',
  cancelled: 'warn',
  interrupted: 'danger',
}

export function runTone(status: string | null | undefined): LampTone {
  return RUN_TONES[status || ''] || 'unknown'
}

export interface RunReportProps {
  run?: RunRecord | null
  /** 草稿详情的 dry_report 直接是步骤数组；传 run 时忽略。 */
  steps?: RunStep[] | null
  /** 覆盖措辞；不传时按 run.dry_run 判断。 */
  dry?: boolean
  className?: string
  /** 紧凑模式去掉外框留白（抽屉里用）。 */
  compact?: boolean
  /** 是否渲染内部标题。旧报告对话框的标题已在 DialogTitle，避免同名节点重复。 */
  heading?: boolean
}

function isRollback(step: RunStep): boolean {
  return (
    step.status === 'rolled_back' ||
    step.status === 'rollback_failed' ||
    String(step.id || '').startsWith('undo_') ||
    step.action === 'rollback'
  )
}

function stepTone(step: RunStep): LampTone {
  return stepStatusMeta(step.status).tone
}

function StatusText({ status, dry }: { status: string | null | undefined; dry: boolean }) {
  const text = statusLabel(status)
  return (
    <span className="text-sm text-ink-2">
      {text}
      {dry ? '（未改动系统）' : ''}
    </span>
  )
}

export function RunReport({ run, steps: stepList, dry, className, compact = false, heading = true }: RunReportProps) {
  const steps = run ? reportOf(run) : Array.isArray(stepList) ? stepList : []
  const isDry = dry ?? Boolean(run && run.dry_run)
  const counts = reportCounts(run || { report: steps })
  const durationMs = run ? reportDurationMs(run) : steps.reduce((sum, step) => sum + (Number(step.duration_ms) || 0), 0)
  const copyTarget = run || { playbook_name: '', playbook_id: '', dry_run: isDry, report: steps, status: isDry ? 'dry_run' : undefined }

  async function copy() {
    const text = reportText(copyTarget as RunRecord)
    try {
      if (!navigator.clipboard || typeof navigator.clipboard.writeText !== 'function') {
        toast.error('这个浏览器不支持复制；请手动选择文本。')
        return
      }
      await navigator.clipboard.writeText(text)
      toast.success('报告已复制')
    } catch {
      toast.error('复制失败；请手动选择文本。')
    }
  }

  return (
    <div className={cn('flex min-w-0 flex-col gap-3', !compact && 'rounded-lg border border-border bg-card p-4', className)}>
      <div className="flex flex-wrap items-start justify-between gap-2">
        {heading ? (
          <div className="flex min-w-0 flex-col gap-1">
            <h3 className="flex items-center gap-2 text-sm font-semibold">
              {isDry ? '预演结果' : '执行结果'}
              <StatusLamp tone={runTone(run?.status || (isDry ? 'dry_run' : undefined))} label={statusLabel(run?.status || (isDry ? 'dry_run' : undefined))} />
            </h3>
            <p className="text-xs text-ink-3">
              {isDry ? '只出计划，不改动系统。' : '已经真实执行；失败步骤与回滚见下。'}
              {run ? <span> · {run.playbook_name || run.playbook_id || '—'}</span> : null}
            </p>
          </div>
        ) : (
          <span className="text-xs text-ink-3">{isDry ? '预演，未改动系统' : '真实执行'}</span>
        )}
        <Button type="button" variant="outline" size="xs" onClick={() => void copy()} aria-label="复制报告">
          <CopyIcon data-icon="inline-start" />
          复制报告
        </Button>
      </div>

      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-ink-3">
        <StatusText status={run?.status || (isDry ? 'dry_run' : undefined)} dry={isDry} />
        <span>用时 {durationText(durationMs)}</span>
        {run?.started_at != null ? <span>开始 {formatDateTime(Number(run.started_at))}</span> : null}
        {run?.trigger ? <span>触发 {triggerLabel(run.trigger)}</span> : null}
        {run?.username ? <span>执行人 {run.username}</span> : null}
        <span>
          共 {counts.total} 步 · 成功 {counts.ok} · 失败 {counts.failed} · 跳过 {counts.skipped} · 回滚 {counts.rollbacks}
        </span>
      </div>

      {steps.length === 0 ? (
        <p className="text-sm text-ink-3">这份执行记录没有步骤。</p>
      ) : (
        <ol className="flex max-h-[420px] flex-col overflow-y-auto" aria-label="步骤轨">
          {steps.map((step, index) => {
            const meta = stepStatusMeta(step.status)
            const rollback = isRollback(step)
            const failed = step.status === 'failed' || step.status === 'rollback_failed'
            const duration = Number(step.duration_ms)
            return (
              <li key={(step.id || 'step') + '-' + index} className="relative flex gap-2.5 pb-2 last:pb-0">
                <div className="flex w-5 shrink-0 flex-col items-center">
                  <span
                    className="relative z-[1] grid size-5 place-items-center rounded-full border border-border bg-card text-[10px] font-semibold text-ink-3"
                    aria-hidden="true"
                  >
                    {rollback ? '↺' : index + 1}
                  </span>
                  {index < steps.length - 1 ? (
                    <span className="mt-0.5 w-px flex-1 bg-border" aria-hidden="true" />
                  ) : null}
                </div>
                <div
                  className={cn(
                    'flex min-w-0 flex-1 flex-col gap-1 rounded-md border border-border bg-card px-2.5 py-2',
                    failed && 'border-danger/40 bg-danger-soft/40',
                    step.status === 'skipped' && 'opacity-70',
                  )}
                >
                  <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-sm">
                    <StatusLamp tone={stepTone(step)} label={meta.label} />
                    <span className="min-w-0 font-medium">
                      {rollback ? '回滚：' : ''}
                      {step.name || step.id || '步骤'}
                    </span>
                    {step.action ? <span className="mono text-xs text-ink-3">{step.action}</span> : null}
                    {step.deferred ? <Badge variant="outline">预演未验</Badge> : null}
                    {rollback && step.status === 'rollback_failed' ? <Badge variant="danger">需要人处理</Badge> : null}
                    {Number.isFinite(duration) && duration > 0 ? (
                      <span className="num ml-auto text-xs text-ink-3">{durationText(duration)}</span>
                    ) : null}
                  </div>
                  {step.text ? <p className="text-xs break-words text-ink-2">{step.text}</p> : null}
                  {step.error ? <p className="text-xs break-words font-medium text-danger">{step.error}</p> : null}
                  {Array.isArray(step.plan) && step.plan.length ? (
                    <div className="flex flex-col gap-0.5">
                      <span className="text-[11px] text-ink-3">计划</span>
                      <code className="mono flex flex-col gap-0.5 rounded bg-muted/50 p-1.5 text-[11px] break-all">
                        {step.plan.map((line, planIndex) => (
                          <span key={planIndex}>{line}</span>
                        ))}
                      </code>
                    </div>
                  ) : null}
                </div>
              </li>
            )
          })}
        </ol>
      )}
    </div>
  )
}

export interface RunReportDialogProps {
  run: RunRecord | null
  onClose: () => void
}

/** 旧入口保留：容器页与应用页按 run | null 打开；标题仍是「执行结果」。 */
export function RunReportDialog({ run, onClose }: RunReportDialogProps) {
  const dry = Boolean(run && run.dry_run)
  const repair = composeRepairHint(run)
  return (
    <Dialog open={run != null} onOpenChange={(value) => { if (!value) onClose() }}>
      <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-2xl" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle className="flex flex-wrap items-center gap-2">
            执行结果
            <Badge variant={dry ? 'outline' : 'neutral'}>{dry ? '预演' : '真实执行'}</Badge>
            <StatusLamp tone={runTone(run?.status)} label={statusLabel(run?.status)} />
          </DialogTitle>
          <DialogDescription className="mono">
            {run?.playbook_name || run?.playbook_id || '—'}
          </DialogDescription>
        </DialogHeader>
        {repair ? (
          <div className="flex flex-col gap-1 rounded-md border border-danger/40 bg-danger-soft/40 p-3">
            <p className="text-xs font-medium break-words text-danger">{repair.text}</p>
            {repair.dir ? (
              <Link
                to={'/files?path=' + encodeURIComponent(repair.dir)}
                className="w-fit text-xs font-medium underline underline-offset-4"
              >
                去文件页修复
              </Link>
            ) : null}
          </div>
        ) : null}
        <RunReport run={run} compact heading={false} />
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>关闭</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}