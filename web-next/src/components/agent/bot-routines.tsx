/* ZAO-02 Bot 例行任务：列表、定义表单、启用/暂停、手动执行与回执历史。
 *
 * 边界：
 * - 只管理当前 Bot 的 routine；tab 未挂载（未激活/离开/未选 Bot）时不发任何请求。
 * - 更新只提交定义字段；启用/暂停只发送 {enabled:true/false}，手动执行 POST 空对象。
 * - 页面不提供路径、命令、SQL、secret 或 dump_file 输入，也不渲染后端原始错误文本。 */

import { useEffect, useState } from 'react'
import { useInfiniteQuery, useQueries, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from 'react-router'
import {
  BellIcon,
  HistoryIcon,
  Loader2Icon,
  PauseIcon,
  PencilIcon,
  PlayIcon,
  PlusIcon,
  RefreshCwIcon,
  Trash2Icon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { CodeBlock, CodeBlockContent } from '@/components/ui/code-block'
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
import { Item, ItemContent } from '@/components/ui/item'
import { Marker, MarkerContent } from '@/components/ui/marker'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import {
  TraceCollapsible,
  TraceCollapsibleContent,
  TraceCollapsibleTrigger,
} from '@/components/ui/trace'
import { useConfirm } from '@/components/confirm-dialog'
import { EmptyState } from '@/components/empty-state'
import { RunReportDialog } from '@/components/run-report-dialog'
import { RoutineNotificationDialog } from '@/components/agent/bot-routine-notification'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { formatDateTime } from '@/lib/automation'
import { dbNameError, engineLabel, normalizeEngine, useDbConnections, type DbEngine } from '@/lib/db'
import { useSitesList } from '@/lib/sites'
import { useServices } from '@/lib/services'
import { useAgentState } from '@/lib/agent/store'
import {
  ROUTINE_SECTIONS,
  ROUTINE_TASK_TYPES,
  createBotApi,
  normalizeRoutineNotification,
  routineBlockedLabel,
  routineDeliveryLabel,
  routineEffectiveEnabled,
  routineErrorText,
  routineIsActive,
  routineNotificationQueryKey,
  routineSafetyText,
  routineStatusLabel,
  routineTaskLabel,
  safeDeliveryError,
  safeRoutineError,
  type BotRoutine,
  type BotRoutineRun,
  type RoutineInput,
  type RoutineNotification,
  type RoutineRunStatus,
  type RoutineSection,
  type RoutineTaskType,
} from '@/lib/agent/bots'
import { unwrapRun } from '@/lib/run-queries'
import type { RunRecord } from '@/lib/runs'
import { toast } from '@/lib/toast'

const ROUTINE_ACTIVE_HINT = '该例行任务仍在排队或执行中，请等待本次结束。'

function paramsOf(routine: BotRoutine): Record<string, unknown> {
  const value = routine.params
  return value && typeof value === 'object' && !Array.isArray(value) ? value : {}
}

function isRoutineSection(value: unknown): value is RoutineSection {
  return ROUTINE_SECTIONS.some((section) => section.id === value)
}

function isRoutineTaskType(value: unknown): value is RoutineTaskType {
  return ROUTINE_TASK_TYPES.some((item) => item.id === value)
}

/** 省略/空数组 = 全选（后端语义）；有效值按固定顺序返回。 */
function sectionsOf(params: Record<string, unknown>): RoutineSection[] {
  const all = ROUTINE_SECTIONS.map((section) => section.id)
  const raw = params.sections
  if (!Array.isArray(raw)) return all
  const chosen = new Set(raw.filter(isRoutineSection))
  const ordered = all.filter((id) => chosen.has(id))
  return ordered.length ? ordered : all
}

function timeText(value: number | null | undefined): string | null {
  if (value == null) return null
  const number = Number(value)
  if (!Number.isFinite(number) || number <= 0) return null
  return formatDateTime(number)
}

function routineStateBadge(routine: BotRoutine) {
  if (!routine.enabled) return <Badge variant="neutral">已暂停</Badge>
  if (routineEffectiveEnabled(routine)) return <Badge variant="ok">已启用</Badge>
  return <Badge variant="warn">已启用但未生效</Badge>
}

/** 通知配置摘要：未知/旧响应（undefined）不显示任何徽标。 */
function routineNotificationBadge(notification?: RoutineNotification) {
  if (!notification) return null
  if (notification.enabled && notification.configured) return <Badge variant="ok">通知已启用</Badge>
  if (notification.enabled) return <Badge variant="warn">通知缺少地址</Badge>
  if (notification.configured) return <Badge variant="neutral">通知已关闭</Badge>
  return null
}

function RoutineNotificationSummary({ notification }: { notification?: RoutineNotification }) {
  if (!notification) return null
  const active = notification.enabled && notification.configured
  const delivered = notification.last_status ? routineDeliveryLabel(notification.last_status) : null
  return (
    <div className="flex min-w-0 flex-col gap-0.5 text-xs text-ink-3">
      {active ? (
        <p className="min-w-0 break-words">
          最近投递：{delivered || '尚无记录'}
        </p>
      ) : notification.enabled ? (
        <p className="min-w-0 break-words text-warn">通知已启用但缺少 Webhook 地址，投递不会发送。</p>
      ) : notification.configured ? (
        <p className="min-w-0 break-words">通知已关闭；地址仍已加密保存。</p>
      ) : null}
      {notification.last_error ? (
        <p className="min-w-0 break-words text-danger">最近通知错误：{notification.last_error}</p>
      ) : null}
    </div>
  )
}

function runBadgeVariant(status: RoutineRunStatus | string): 'ok' | 'danger' | 'warn' | 'neutral' | 'muted' {
  if (status === 'ok') return 'ok'
  if (status === 'failed' || status === 'interrupted') return 'danger'
  if (status === 'running') return 'warn'
  if (status === 'skipped') return 'muted'
  return 'neutral'
}

/* ---------------- 历史回执 ---------------- */

function boundedReport(report: unknown): string | null {
  if (report == null) return null
  try {
    const text = JSON.stringify(report, null, 2)
    if (!text || text === '{}' || text === '[]' || text === 'null') return null
    return text.length > 4000 ? text.slice(0, 4000) + '\n…（报告已截断）' : text
  } catch {
    return null
  }
}

function RoutineRunTimes({ run }: { run: BotRoutineRun }) {
  const start = timeText(run.started_at)
  const finish = timeText(run.finished_at)
  const terminal = run.execution_status === 'ok' || run.execution_status === 'failed' || run.execution_status === 'interrupted'
  /* skipped 没有 finished_at：记录时间用 updated_at，回退 created_at，绝不格式化成 1970。 */
  const recorded = timeText(run.updated_at ?? run.created_at)
  return (
    <dl className="mt-1 grid min-w-0 gap-x-4 gap-y-0.5 text-xs text-ink-3 sm:grid-cols-2">
      <div className="min-w-0"><dt className="inline">计划时间：</dt><dd className="inline">{timeText(run.scheduled_at) || '—'}</dd></div>
      {run.execution_status === 'running' && start ? (
        <div className="min-w-0"><dt className="inline">开始时间：</dt><dd className="inline">{start}</dd></div>
      ) : null}
      {terminal && start ? (
        <div className="min-w-0"><dt className="inline">开始时间：</dt><dd className="inline">{start}</dd></div>
      ) : null}
      {terminal && finish ? (
        <div className="min-w-0"><dt className="inline">结束时间：</dt><dd className="inline">{finish}</dd></div>
      ) : null}
      {run.execution_status === 'skipped' && recorded ? (
        <div className="min-w-0"><dt className="inline">记录时间：</dt><dd className="inline">{recorded}</dd></div>
      ) : null}
    </dl>
  )
}

function RoutineRunLink({ runId }: { runId: string }) {
  const { api } = useServices()
  const [open, setOpen] = useState(false)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [run, setRun] = useState<RunRecord | null>(null)

  async function openRun() {
    if (loading) return
    setLoading(true)
    setError(null)
    try {
      const data = await api.get<{ run?: RunRecord } | RunRecord>('/runs/' + encodeURIComponent(runId))
      const found = unwrapRun(data)
      if (!found) throw new Error('missing run')
      setRun(found)
      setOpen(true)
    } catch {
      setError('运行详情读取失败，可能已超过保留期。')
    } finally {
      setLoading(false)
    }
  }

  return (
    <>
      <div className="mt-1 flex min-w-0 flex-wrap items-center gap-2">
        <Button variant="outline" size="sm" disabled={loading} onClick={() => void openRun()}>
          {loading ? <Loader2Icon className="size-3.5 animate-spin" /> : null}
          查看运行详情
        </Button>
        {error ? <span role="alert" className="text-xs text-danger">{error}</span> : null}
      </div>
      {open && run ? <RunReportDialog run={run} onClose={() => setOpen(false)} /> : null}
    </>
  )
}

function RoutineHistoryDialog({
  botId,
  routine,
  onClose,
}: {
  botId: string
  routine: BotRoutine
  onClose: () => void
}) {
  const { api, status } = useServices()
  const query = useInfiniteQuery({
    queryKey: ['agent', 'routine-runs', botId, routine.id],
    queryFn: ({ pageParam }) => createBotApi(api).routineRuns(botId, routine.id, { limit: 20, cursor: pageParam }),
    initialPageParam: null as string | null,
    getNextPageParam: (lastPage) => lastPage?.next_cursor || lastPage?.next || undefined,
    enabled: status === 'authed' && Boolean(botId && routine.id),
  })
  const runs = (query.data?.pages ?? []).flatMap((page) => (Array.isArray(page?.items) ? page.items : []))

  return (
    <Dialog open onOpenChange={(next) => { if (!next) onClose() }}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle className="break-words">执行历史 · {routine.name}</DialogTitle>
          <DialogDescription>
            按计划时间倒序。排队/跳过的回执没有开始与结束时间；备份任务可打开现有运行详情。
          </DialogDescription>
        </DialogHeader>
        {query.isError ? (
          <Alert variant="destructive">
            <AlertTitle>历史加载失败</AlertTitle>
            <AlertDescription>{safeRoutineError(query.error, '历史加载失败，请重试。')}</AlertDescription>
            <AlertAction><Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button></AlertAction>
          </Alert>
        ) : null}
        {query.isPending ? (
          <p role="status" className="flex items-center gap-2 text-sm text-ink-3">
            <Loader2Icon className="size-4 animate-spin" />正在加载历史…
          </p>
        ) : null}
        {!query.isPending && !query.isError && !runs.length ? (
          <EmptyState title="还没有执行记录" body="启用后按计划执行，或手动执行一次；这里会保留回执。" />
        ) : null}
        {runs.length ? (
          <ul className="flex min-w-0 flex-col gap-2" aria-label="执行历史">
            {runs.map((run) => {
              const report = boundedReport(run.report)
              const error = routineErrorText(run.error_code)
              const running = run.execution_status === 'running'
              /* ZAO-NOTIFY-01：旧回执没有 delivery_error/delivery_attempted_at，保持原样。 */
              const deliveryError = safeDeliveryError(run.delivery_error)
              const deliveryAttempted = timeText(run.delivery_attempted_at)
              return (
                <li key={run.id} data-run-id={run.id} className="min-w-0">
                  <Item variant="outline" className="flex-col items-stretch gap-2 p-3">
                    <ItemContent className="min-w-0 gap-1">
                      <div className="flex min-w-0 flex-wrap items-center gap-2">
                        <Badge variant={runBadgeVariant(run.execution_status)}>{routineStatusLabel(run.execution_status)}</Badge>
                        <Badge variant="neutral">{run.execution_kind === 'manual' ? '手动' : '计划'}</Badge>
                        <span className="mono min-w-0 break-all text-xs text-ink-3">{run.id}</span>
                      </div>
                      <RoutineRunTimes run={run} />
                      {error ? <p className="mt-1 break-words text-xs text-danger">原因：{error}</p> : null}
                      <Marker className="text-xs text-ink-3">
                        <MarkerContent>
                          通知：{routineDeliveryLabel(run.delivery_status)}
                          {deliveryAttempted ? ' · 尝试时间：' + deliveryAttempted : ''}
                        </MarkerContent>
                      </Marker>
                      {deliveryError ? (
                        <p className="mt-1 break-words text-xs text-danger">通知失败原因：{deliveryError}</p>
                      ) : null}
                      {run.playbook_run_id ? <RoutineRunLink runId={run.playbook_run_id} /> : null}
                      {report ? (
                        <TraceCollapsible className="mt-1">
                          <TraceCollapsibleTrigger className="text-xs">
                            报告摘要（有界）
                          </TraceCollapsibleTrigger>
                          <TraceCollapsibleContent>
                            <CodeBlock size="sm">
                              <CodeBlockContent wrap className="max-h-48">{report}</CodeBlockContent>
                            </CodeBlock>
                          </TraceCollapsibleContent>
                        </TraceCollapsible>
                      ) : null}
                      {running ? <p className="mt-1 text-xs text-ink-3">本次仍在执行，结束后自动刷新可再查看。</p> : null}
                    </ItemContent>
                  </Item>
                </li>
              )
            })}
          </ul>
        ) : null}
        <DialogFooter className="flex-wrap justify-between gap-2">
          <Button variant="outline" disabled={query.isFetching} onClick={() => void query.refetch()}>
            <RefreshCwIcon data-icon="inline-start" />刷新
          </Button>
          {query.hasNextPage ? (
            <Button
              variant="outline"
              disabled={query.isFetchingNextPage}
              onClick={() => void query.fetchNextPage()}
            >
              {query.isFetchingNextPage ? <Loader2Icon className="size-3.5 animate-spin" /> : null}
              加载更早
            </Button>
          ) : null}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 定义表单 ---------------- */

interface RoutineFormState {
  name: string
  instruction: string
  task_type: RoutineTaskType
  schedule: string
  sections: RoutineSection[]
  site: string
  connection: string
  database: string
}

function formFrom(routine?: BotRoutine): RoutineFormState {
  if (!routine) {
    return {
      name: '',
      instruction: '',
      task_type: 'host_inspect',
      schedule: '',
      sections: ROUTINE_SECTIONS.map((section) => section.id),
      site: '',
      connection: 'local',
      database: '',
    }
  }
  const params = paramsOf(routine)
  return {
    name: routine.name,
    instruction: routine.instruction || '',
    task_type: isRoutineTaskType(routine.task_type) ? routine.task_type : 'host_inspect',
    schedule: routine.schedule || '',
    sections: sectionsOf(params),
    site: typeof params.site === 'string' ? params.site : '',
    connection: typeof params.connection === 'string' && params.connection.trim() ? params.connection : 'local',
    database: typeof params.database === 'string' ? params.database : '',
  }
}

function builtParams(form: RoutineFormState): Record<string, unknown> {
  if (form.task_type === 'host_inspect') {
    return { sections: form.sections }
  }
  if (form.task_type === 'site_backup') {
    return { site: form.site.trim() }
  }
  return { connection: form.connection || 'local', database: form.database.trim() }
}

function normalizedParams(routine: BotRoutine): Record<string, unknown> {
  return builtParams(formFrom(routine))
}

function sameParams(a: Record<string, unknown>, b: Record<string, unknown>): boolean {
  return JSON.stringify(a) === JSON.stringify(b)
}

function connectionEngine(form: RoutineFormState, connections: Array<{ id: string; engine?: string }>): DbEngine | null {
  if (form.connection === 'local') return 'mysql'
  const found = connections.find((item) => item.id === form.connection)
  return found ? normalizeEngine(found.engine) : null
}

function RoutineFormDialog({
  botId,
  routine,
  onClose,
  onSaved,
}: {
  botId: string
  routine?: BotRoutine
  onClose: () => void
  onSaved: (routineId: string) => void
}) {
  const { api } = useServices()
  const [form, setForm] = useState<RoutineFormState>(() => formFrom(routine))
  const [error, setError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const sitesQuery = useSitesList(form.task_type === 'site_backup')
  const connectionsQuery = useDbConnections(form.task_type === 'db_dump')

  const panelSites = (Array.isArray(sitesQuery.data?.items) ? sitesQuery.data.items : [])
    .filter((site) => site && site.created_by_zaobot === true && site.domain)
  /* 例行导出只接受本机或独立数据库连接；Docker 受管来源（含 app:<instance>）由后端拒绝。 */
  const connections = (Array.isArray(connectionsQuery.data?.items) ? connectionsQuery.data.items : [])
    .filter((item) => item && item.id && item.origin !== 'docker' && !item.id.includes(':'))
  const siteKnown = panelSites.some((site) => site.domain === form.site)
  const connectionKnown = form.connection === 'local' || connections.some((item) => item.id === form.connection)

  function toggleSection(id: RoutineSection, checked: boolean) {
    setForm((current) => {
      const set = new Set(current.sections)
      if (checked) set.add(id)
      else set.delete(id)
      return {
        ...current,
        sections: ROUTINE_SECTIONS.map((section) => section.id).filter((value) => set.has(value)),
      }
    })
  }

  function validate(requireParams: boolean): string | null {
    if (!form.name.trim()) return '请填写例行任务名称。'
    if (form.name.trim().length > 120) return '名称最长 120 个字符。'
    if (form.instruction.length > 4000) return '说明最长 4000 个字符。'
    if (form.schedule.trim().length > 128) return '计划表达式最长 128 个字符。'
    if (!requireParams) return null
    if (form.task_type === 'host_inspect' && !form.sections.length) return '请至少选择一个采集分区。'
    if (form.task_type === 'site_backup' && !form.site) return '请选择要备份的站点。'
    if (form.task_type === 'db_dump') {
      if (!form.database.trim()) return '请填写数据库名。'
      const engine = connectionEngine(form, connections)
      if (engine) {
        const reason = dbNameError(engine, form.database)
        if (reason) return reason
      } else if (!/^[A-Za-z0-9_$]{1,64}$/.test(form.database.trim())) {
        return '数据库名只能包含字母、数字、下划线与 $，最长 64 个字符。'
      }
    }
    return null
  }

  async function save() {
    if (saving) return
    setError(null)
    const params = builtParams(form)
    const schedule = form.schedule.trim() || null
    /* 先算差异：编辑 blocked 的旧定义时，只改名称/说明不应被参数校验挡住。 */
    const patch: Partial<RoutineInput> = {}
    if (routine) {
      if (form.name.trim() !== routine.name) patch.name = form.name.trim()
      if (form.instruction !== (routine.instruction || '')) patch.instruction = form.instruction
      if (form.task_type !== routine.task_type) {
        patch.task_type = form.task_type
        patch.params = params
      } else if (!sameParams(params, normalizedParams(routine))) {
        patch.params = params
      }
      if (schedule !== (routine.schedule ?? null)) patch.schedule = schedule
    }
    const changingParams = !routine || patch.task_type !== undefined || patch.params !== undefined
    const reason = validate(changingParams)
    if (reason) {
      setError(reason)
      return
    }
    if (routine && !Object.keys(patch).length) {
      onClose()
      return
    }
    setSaving(true)
    try {
      if (!routine) {
        const input: RoutineInput = {
          name: form.name.trim(),
          instruction: form.instruction,
          task_type: form.task_type,
          params,
          schedule,
          enabled: false,
        }
        const data = await createBotApi(api).createRoutine(botId, input)
        const saved = data?.item
        if (!saved?.id) throw new Error('保存响应不完整')
        toast.success('已创建例行任务（默认暂停）')
        onSaved(saved.id)
        return
      }
      await createBotApi(api).updateRoutine(botId, routine.id, patch)
      toast.success('已保存例行任务')
      onSaved(routine.id)
    } catch (caught) {
      setError(safeRoutineError(caught, '保存例行任务失败，请重试。'))
    } finally {
      setSaving(false)
    }
  }

  const title = routine ? '编辑例行任务' : '新建例行任务'
  return (
    <Dialog open onOpenChange={(next) => { if (!next && !saving) onClose() }}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>
            例行任务只能执行固定的只读采集或内置备份；不会调用模型，也不能携带命令、路径或密钥。
          </DialogDescription>
        </DialogHeader>
        <div className="flex min-w-0 flex-col gap-3">
          <Field>
            <FieldLabel htmlFor="routine-name">名称</FieldLabel>
            <Input
              id="routine-name"
              maxLength={120}
              value={form.name}
              onChange={(event) => setForm({ ...form, name: event.target.value })}
            />
            <FieldDescription>{form.name.length}/120</FieldDescription>
          </Field>
          <Field>
            <FieldLabel htmlFor="routine-instruction">说明</FieldLabel>
            <Textarea
              id="routine-instruction"
              maxLength={4000}
              rows={3}
              value={form.instruction}
              onChange={(event) => setForm({ ...form, instruction: event.target.value })}
            />
            <FieldDescription>仅供人阅读；不会成为执行授权，也不会进入报告。{form.instruction.length}/4000</FieldDescription>
          </Field>
          <Field>
            <FieldLabel htmlFor="routine-type">任务类型</FieldLabel>
            <NativeSelect
              id="routine-type"
              aria-label="任务类型"
              className="w-full max-[959px]:h-10"
              value={form.task_type}
              onChange={(event) => setForm({ ...form, task_type: event.target.value as RoutineTaskType })}
            >
              {ROUTINE_TASK_TYPES.map((item) => (
                <option key={item.id} value={item.id}>{item.label}</option>
              ))}
            </NativeSelect>
          </Field>
          <Field>
            <FieldLabel htmlFor="routine-schedule">计划（cron）</FieldLabel>
            <Input
              id="routine-schedule"
              className="mono"
              maxLength={128}
              placeholder="例如 0 9 * * *"
              value={form.schedule}
              onChange={(event) => setForm({ ...form, schedule: event.target.value })}
            />
            <FieldDescription>
              5 段 cron；启用时由后端按服务器时区计算下次运行。留空只保存为暂停定义。
              {routine?.schedule_timezone ? ' 当前记录时区：' + routine.schedule_timezone : ''}
            </FieldDescription>
          </Field>

          {form.task_type === 'host_inspect' ? (
            <fieldset className="min-w-0 rounded-lg border border-border p-3">
              <legend className="px-1 text-sm font-medium">采集分区</legend>
              <div className="grid min-w-0 gap-1 sm:grid-cols-2">
                {ROUTINE_SECTIONS.map((section) => (
                  <label key={section.id} className="flex min-w-0 items-center gap-2 py-1 text-sm">
                    <Checkbox
                      checked={form.sections.includes(section.id)}
                      onCheckedChange={(checked) => toggleSection(section.id, checked === true)}
                      aria-label={section.label}
                    />
                    <span className="min-w-0 break-words">{section.label}</span>
                  </label>
                ))}
              </div>
              <p className="mt-1 text-xs text-ink-3">只读采集；报告由服务端裁剪为有界摘要，不包含配置原文。</p>
            </fieldset>
          ) : null}

          {form.task_type === 'site_backup' ? (
            <Field>
              <FieldLabel htmlFor="routine-site">站点</FieldLabel>
              <NativeSelect
                id="routine-site"
                aria-label="站点"
                className="w-full max-[959px]:h-10"
                value={form.site}
                disabled={sitesQuery.isPending}
                onChange={(event) => setForm({ ...form, site: event.target.value })}
              >
                <option value="">{sitesQuery.isPending ? '正在读取站点…' : '选择面板创建的站点…'}</option>
                {!siteKnown && form.site ? <option value={form.site}>{form.site}（当前配置，已不在面板清单）</option> : null}
                {panelSites.map((site) => (
                  <option key={site.domain} value={site.domain}>{site.domain}</option>
                ))}
              </NativeSelect>
              <FieldDescription>
                只列出由面板创建的站点；“仅备份配置与引用片段，不含站点文件”。备份写入固定备份目录。
              </FieldDescription>
              {sitesQuery.isError ? (
                <p className="text-xs text-danger">站点列表读取失败，请关闭后重试。</p>
              ) : !sitesQuery.isPending && !panelSites.length ? (
                <p className="text-xs text-warn">没有由面板创建的站点，暂时无法选择备份目标。</p>
              ) : null}
            </Field>
          ) : null}

          {form.task_type === 'db_dump' ? (
            <>
              <Field>
                <FieldLabel htmlFor="routine-connection">数据库连接</FieldLabel>
                <NativeSelect
                  id="routine-connection"
                  aria-label="数据库连接"
                  className="w-full max-[959px]:h-10"
                  value={form.connection}
                  disabled={connectionsQuery.isPending}
                  onChange={(event) => setForm({ ...form, connection: event.target.value })}
                >
                  <option value="local">本机 MySQL</option>
                  {!connectionKnown && form.connection !== 'local' ? (
                    <option value={form.connection}>{form.connection}（当前配置，连接已不可用）</option>
                  ) : null}
                  {connections.map((connection) => (
                    <option key={connection.id} value={connection.id}>
                      {(connection.name || connection.id) + ' · ' + engineLabel(connection.engine)}
                    </option>
                  ))}
                </NativeSelect>
                <FieldDescription>
                  只使用已保存的连接 id，不需要也不会读取密码；导出文件由服务端命名并写入固定备份目录。Docker 托管连接暂不支持例行导出。
                </FieldDescription>
                {form.connection !== 'local' && !connectionKnown ? (
                  <p className="text-xs text-warn">当前连接为 Docker 托管连接或已不可用；请另选非 Docker 连接后再保存。</p>
                ) : null}
                {!connectionsQuery.isPending && connectionsQuery.isError ? (
                  <p className="text-xs text-danger">连接列表读取失败，只能使用本机或当前配置。</p>
                ) : null}
              </Field>
              <Field>
                <FieldLabel htmlFor="routine-database">数据库名</FieldLabel>
                <Input
                  id="routine-database"
                  className="mono"
                  maxLength={64}
                  autoComplete="off"
                  value={form.database}
                  onChange={(event) => setForm({ ...form, database: event.target.value })}
                />
                <FieldDescription>只填数据库标识；不需要 SQL、文件名或路径（由服务端生成）。</FieldDescription>
              </Field>
            </>
          ) : null}

          <p className="text-xs text-ink-3">
            保存不会自动开始执行；启用需在列表里再次确认。失败不自动重试，停机不补跑。
          </p>
          {error ? <Alert variant="destructive"><AlertDescription role="alert">{error}</AlertDescription></Alert> : null}
        </div>
        <DialogFooter>
          <Button variant="outline" disabled={saving} onClick={onClose}>取消</Button>
          <Button disabled={saving} onClick={() => void save()}>
            {saving ? '保存中…' : routine ? '保存修改' : '创建（保持暂停）'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 主组件 ---------------- */

export function BotRoutines({ onManageBot }: { onManageBot?: () => void }) {
  const { api, status } = useServices()
  const state = useAgentState()
  const botId = state.bots.currentBotId
  const client = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [editing, setEditing] = useState<BotRoutine | 'new' | null>(null)
  const [history, setHistory] = useState<BotRoutine | null>(null)
  const [notify, setNotify] = useState<BotRoutine | null>(null)
  const [busyId, setBusyId] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)

  const pollInterval = useVisiblePolling(30_000)
  const query = useQuery({
    queryKey: ['agent', 'routines', botId],
    queryFn: () => (botId ? createBotApi(api).routines(botId) : Promise.resolve({ items: [] })),
    enabled: status === 'authed' && Boolean(botId),
    refetchInterval: pollInterval,
    refetchIntervalInBackground: false,
  })
  /* 页面隐藏时不排下一轮；重新可见时立即补拉一次。 */
  useVisibilityRefetch(query.refetch)

  const routines = Array.isArray(query.data?.items) ? query.data.items : []
  /* 每条 routine 的通知摘要单独读取；旧后端 404 只隐藏摘要，不影响列表与现有操作。 */
  const notificationQueries = useQueries({
    queries: routines.map((routine) => ({
      queryKey: routineNotificationQueryKey(botId ?? '', routine.id),
      queryFn: () => createBotApi(api).routineNotification(botId ?? '', routine.id),
      enabled: status === 'authed' && Boolean(botId),
      refetchInterval: pollInterval,
      refetchIntervalInBackground: false,
      staleTime: 15_000,
      retry: false,
    })),
  })
  const notifications = new Map<string, RoutineNotification | undefined>()
  routines.forEach((routine, index) => {
    const data = notificationQueries[index]?.data
    notifications.set(routine.id, data ? normalizeRoutineNotification(data.item) : undefined)
  })

  /* 切换 Bot：丢弃旧 Bot 的弹窗与错误；旧查询按 key 隔离，不会被当成新 Bot 的数据。 */
  useEffect(() => {
    setEditing(null)
    setHistory(null)
    setNotify(null)
    setBusyId(null)
    setActionError(null)
  }, [botId])

  async function refresh(routineId?: string) {
    await client.invalidateQueries({ queryKey: ['agent', 'routines', botId] })
    if (routineId) {
      await client.invalidateQueries({ queryKey: ['agent', 'routine-runs', botId, routineId] })
    }
  }

  async function toggle(routine: BotRoutine, enabled: boolean) {
    if (!botId || busyId) return
    /* 暂停在 active 时必须可用；启用/重新启用则要等本次回执结束。 */
    if (enabled && routineIsActive(routine)) return
    const ok = await confirm({
      title: (enabled ? '启用例行任务「' : '暂停例行任务「') + routine.name + '」',
      body: enabled
        ? '将按计划自动执行' + routineTaskLabel(routine.task_type) + '：' + routineSafetyText(routine.task_type) + '。启用只对后续计划生效；要停止请点暂停。'
        : '暂停只阻止后续计划执行，不会取消已经开始的任务；执行中的备份仍会完成并写产物。',
      confirmLabel: enabled ? '启用' : '暂停',
    })
    if (!ok) return
    setBusyId(routine.id)
    setActionError(null)
    try {
      await createBotApi(api).updateRoutine(botId, routine.id, { enabled })
      await refresh(routine.id)
      toast.success(enabled ? '已启用，将按计划执行' : '已暂停后续计划')
    } catch (caught) {
      setActionError(safeRoutineError(caught, enabled ? '启用失败，请重试。' : '暂停失败，请重试。'))
    } finally {
      setBusyId(null)
    }
  }

  async function runNow(routine: BotRoutine) {
    if (!botId || busyId || routineIsActive(routine)) return
    const ok = await confirm({
      title: '立即执行「' + routine.name + '」',
      body: '将立即执行一次已保存的' + routineTaskLabel(routine.task_type) + '：' + routineSafetyText(routine.task_type) + '。手动执行不修改下次计划时间，也不接受额外参数。',
      confirmLabel: '立即执行',
    })
    if (!ok) return
    setBusyId(routine.id)
    setActionError(null)
    try {
      const data = await createBotApi(api).runRoutine(botId, routine.id)
      await refresh(routine.id)
      toast.success(data?.item?.execution_status === 'queued' ? '已提交，排队执行' : '已提交执行')
    } catch (caught) {
      setActionError(safeRoutineError(caught, '手动执行失败，请重试。'))
    } finally {
      setBusyId(null)
    }
  }

  async function remove(routine: BotRoutine) {
    if (!botId || busyId || routineIsActive(routine)) return
    const ok = await confirm({
      title: '删除例行任务「' + routine.name + '」',
      body: '定义删除后历史回执仍保留，但列表与历史入口不再提供；有排队/执行中的回执时不能删除。此操作无法撤销。',
      confirmLabel: '删除',
      tone: 'danger',
    })
    if (!ok) return
    setBusyId(routine.id)
    setActionError(null)
    try {
      await createBotApi(api).deleteRoutine(botId, routine.id)
      if (history?.id === routine.id) setHistory(null)
      if (notify?.id === routine.id) setNotify(null)
      await refresh(routine.id)
      toast.success('已删除例行任务')
    } catch (caught) {
      setActionError(safeRoutineError(caught, '删除失败，请重试。'))
    } finally {
      setBusyId(null)
    }
  }

  if (!botId) {
    return (
      <section className="min-w-0 rounded-xl border border-border bg-card p-6">
        <h2 className="text-base font-semibold">例行任务</h2>
        <p className="mt-2 text-sm text-ink-3" role="status">
          {state.bots.status === 'loading' ? '正在加载 Bot…' : state.bots.error || '没有可用 Bot。'}
        </p>
      </section>
    )
  }

  return (
    <section
      className="flex min-w-0 max-w-full flex-col gap-3 rounded-xl border border-border bg-card p-3 sm:p-4"
      aria-label="Bot 例行任务"
      data-bot-routines
    >
      <div className="flex min-w-0 flex-wrap items-start justify-between gap-2">
        <div className="min-w-0">
          <h2 className="text-base font-semibold">例行任务</h2>
          <p className="text-sm text-ink-3">
            Bot 的固定计划任务；单 Bot 模式下没有按 Bot 隔离的列表。只有本页可见时才会读取。
          </p>
        </div>
        <div className="flex min-w-0 flex-wrap gap-2">
          <Button variant="outline" size="sm" disabled={query.isFetching} onClick={() => void query.refetch()}>
            <RefreshCwIcon data-icon="inline-start" />刷新
          </Button>
          <Button size="sm" onClick={() => setEditing('new')}>
            <PlusIcon data-icon="inline-start" />新建例行任务
          </Button>
        </div>
      </div>

      {actionError ? (
        <Alert variant="destructive">
          <AlertTitle>操作未完成</AlertTitle>
          <AlertDescription role="alert">{actionError}</AlertDescription>
        </Alert>
      ) : null}
      {query.isError ? (
        <Alert variant="destructive">
          <AlertTitle>例行任务加载失败</AlertTitle>
          <AlertDescription>{safeRoutineError(query.error, '例行任务加载失败，请重试。')}</AlertDescription>
          <AlertAction><Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button></AlertAction>
        </Alert>
      ) : null}
      {query.isPending ? (
        <p role="status" className="flex items-center gap-2 text-sm text-ink-3">
          <Loader2Icon className="size-4 animate-spin" />正在加载例行任务…
        </p>
      ) : null}
      {!query.isPending && !query.isError && !routines.length ? (
        <EmptyState
          title="还没有例行任务"
          body="创建后默认暂停；启用前会再次确认执行范围与安全边界。"
          action={<Button onClick={() => setEditing('new')}>新建第一条例行任务</Button>}
        />
      ) : null}

      {routines.length ? (
        <ul className="flex min-w-0 flex-col gap-2" aria-label="例行任务列表">
          {routines.map((routine) => {
            const active = routineIsActive(routine)
            const effective = routineEffectiveEnabled(routine)
            const busy = busyId === routine.id
            const blocked = routineBlockedLabel(routine.blocked_reason)
            /* 只有“已启用且确实生效”才展示下次运行，避免把被阻塞的任务显示成将要执行。 */
            const nextRun = routine.enabled && effective ? timeText(routine.next_run_at) : null
            const lastRun = timeText(routine.last_run_at)
            const lastStatus = routine.last_status ? routineStatusLabel(routine.last_status) : null
            const scheduleText = routine.schedule || '未设置'
            const timezone = routine.schedule_timezone || '跟随服务器'
            const notification = notifications.get(routine.id)
            return (
              <li key={routine.id} data-routine-id={routine.id} className="flex min-w-0 flex-col gap-2 rounded-lg border border-border p-3">
                <div className="flex min-w-0 flex-wrap items-center gap-2">
                  <h3 className="min-w-0 break-words font-medium">{routine.name}</h3>
                  <Badge variant="neutral">{routineTaskLabel(routine.task_type)}</Badge>
                  {routineStateBadge(routine)}
                  {routineNotificationBadge(notification)}
                </div>
                <div className="grid min-w-0 gap-x-4 gap-y-1 text-xs text-ink-3 sm:grid-cols-2 xl:grid-cols-4">
                  <p className="min-w-0 break-all">计划：<code className="mono">{scheduleText}</code></p>
                  <p className="min-w-0 break-all">时区：{timezone}</p>
                  <p className="min-w-0">下次运行：{nextRun || '—'}</p>
                  <p className="min-w-0 break-words">
                    最近结果：{lastStatus ? lastStatus + (lastRun ? ' · ' + lastRun : '') : '—'}
                  </p>
                </div>
                {routine.instruction ? (
                  <p className="line-clamp-2 min-w-0 break-words text-xs text-ink-3">{routine.instruction}</p>
                ) : null}
                {blocked ? (
                  <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs text-ink-3">
                    <span className="break-words">阻塞原因：{blocked}</span>
                    {routine.blocked_reason === 'capability_denied' && onManageBot ? (
                      <Button variant="link" size="sm" className="h-auto p-0" onClick={onManageBot}>管理 Bot</Button>
                    ) : null}
                    {routine.blocked_reason === 'invalid_params' ? (
                      routine.task_type === 'site_backup' ? (
                        <Link to="/sites" className="underline underline-offset-2">去站点页</Link>
                      ) : routine.task_type === 'db_dump' ? (
                        <Link to="/databases" className="underline underline-offset-2">去数据库页</Link>
                      ) : null
                    ) : null}
                    {routine.blocked_reason === 'policy_changed' ? (
                      <span>先暂停再重新启用，生成新的授权快照。</span>
                    ) : null}
                  </div>
                ) : null}
                {active ? <p className="text-xs text-warn">本次仍在排队或执行中；暂停不会取消已经开始的任务。</p> : null}
                <RoutineNotificationSummary notification={notification} />
                <div className="flex min-w-0 flex-wrap gap-2">
                  <Button
                    variant="outline"
                    size="sm"
                    aria-label={'查看历史 ' + routine.name}
                    onClick={() => setHistory(routine)}
                  >
                    <HistoryIcon />历史
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    aria-label={'通知设置 ' + routine.name}
                    onClick={() => setNotify(routine)}
                  >
                    <BellIcon />通知
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    aria-label={'编辑例行任务 ' + routine.name}
                    disabled={active || busy}
                    title={active ? ROUTINE_ACTIVE_HINT : undefined}
                    onClick={() => setEditing(routine)}
                  >
                    <PencilIcon />编辑
                  </Button>
                  {routine.enabled ? (
                    <Button
                      variant="outline"
                      size="sm"
                      aria-label={'暂停例行任务 ' + routine.name}
                      disabled={busy}
                      onClick={() => void toggle(routine, false)}
                    >
                      <PauseIcon />{busy ? '处理中…' : '暂停'}
                    </Button>
                  ) : (
                    <Button
                      variant="outline"
                      size="sm"
                      aria-label={'启用例行任务 ' + routine.name}
                      disabled={active || busy}
                      title={active ? ROUTINE_ACTIVE_HINT : undefined}
                      onClick={() => void toggle(routine, true)}
                    >
                      <PlayIcon />{busy ? '处理中…' : '启用'}
                    </Button>
                  )}
                  <Button
                    variant="outline"
                    size="sm"
                    aria-label={'手动执行 ' + routine.name}
                    disabled={active || busy}
                    title={active ? ROUTINE_ACTIVE_HINT : undefined}
                    onClick={() => void runNow(routine)}
                  >
                    <PlayIcon />手动执行
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    className="text-danger"
                    aria-label={'删除例行任务 ' + routine.name}
                    disabled={active || busy}
                    title={active ? ROUTINE_ACTIVE_HINT : undefined}
                    onClick={() => void remove(routine)}
                  >
                    <Trash2Icon />删除
                  </Button>
                </div>
              </li>
            )
          })}
        </ul>
      ) : null}

      {editing ? (
        <RoutineFormDialog
          key={editing === 'new' ? 'new' : editing.id}
          botId={botId}
          routine={editing === 'new' ? undefined : editing}
          onClose={() => setEditing(null)}
          onSaved={(routineId) => {
            setEditing(null)
            void refresh(routineId)
          }}
        />
      ) : null}
      {history ? (
        <RoutineHistoryDialog botId={botId} routine={history} onClose={() => setHistory(null)} />
      ) : null}
      {notify ? (
        <RoutineNotificationDialog
          botId={botId}
          routine={notify}
          onClose={() => setNotify(null)}
        />
      ) : null}
      {confirmDialog}
    </section>
  )
}

export default BotRoutines
