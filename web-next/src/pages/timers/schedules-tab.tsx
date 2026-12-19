/* ADR-042：计划任务管理页签。
 *
 * 只允许两种内置备份剧本：`site_backup`（站点备份）与 `db_dump`（数据库导出）；
 * 没有任意命令 / 任意 SQL 输入。
 *
 * 执行语义：到点由 systemd `zaobot-jobs.timer` 触发；重叠跳过、失败不重试、
 * 迟到超过 10 分钟跳过。立即执行使用 `{ detach: true }`，慢备份不会卡住浏览器。
 */

import { useEffect, useId, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  CalendarClockIcon,
  PencilIcon,
  PlayIcon,
  PlusIcon,
  PowerIcon,
  ShieldCheckIcon,
  Trash2Icon,
} from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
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
import {
  Field,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { EmptyState } from '@/components/empty-state'
import { ListCard } from '@/components/list-card'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import { cn } from '@/lib/utils'
import type { SchedulesQuery } from '@/lib/schedule-queries'
import {
  CRON_PRESETS,
  DB_DUMP_ENGINES,
  DEFAULT_CRON,
  SCHEDULABLE_JOBS,
  SITE_BACKUP_DEFAULT_BACKUP_DIR,
  SITE_BACKUP_DEFAULT_SITE_ROOT,
  cronDescription,
  dbDumpFileError,
  defaultDbDumpFile,
  deleteQuestion,
  isSchedulable,
  isSchedulableJobId,
  lastRunText,
  nextRunText,
  normalizeDbDumpEngine,
  parseCron,
  runQuestion,
  scheduleParamsText,
  scheduleSubmitParams,
  schedulableJobLabel,
  toggleQuestion,
  type DbDumpEngine,
  type ScheduleItem,
  type SchedulableJobId,
} from '@/lib/schedules'

const HEAD_CELL =
  'h-9 border-b border-border/60 bg-muted/60 px-3.5 py-2 text-xs font-semibold whitespace-nowrap text-ink-2'
const CELL =
  'h-[52px] border-b border-border/60 px-3.5 py-2 align-middle'
const MOBILE_CELL =
  'max-[959px]:block max-[959px]:h-auto max-[959px]:w-auto max-[959px]:border-0 max-[959px]:p-0 max-[959px]:align-top max-[959px]:whitespace-normal'
const MOBILE_LABEL =
  'me-1.5 hidden text-xs text-ink-3 max-[959px]:inline'

const SECURITY_NOTE =
  '只能调度内置的站点备份与数据库导出，没有任意命令 / SQL 输入框。到点由 systemd zaobot-jobs.timer 触发；' +
  '上一次未结束则本次跳过，失败不自动重试，服务停机超过 10 分钟的错过触发不补跑。'

interface ActionError {
  title: string
  message: string
}

function statusBadge(item: ScheduleItem): { label: string; variant: 'ok' | 'danger' | 'warn' | 'neutral' | 'muted' } | null {
  const raw = typeof item.last_status === 'string' ? item.last_status.trim() : ''
  if (!raw) return null
  const value = raw.toLowerCase()
  if (value === 'ok' || value === 'success') return { label: '成功', variant: 'ok' }
  if (value === 'failed' || value === 'error') return { label: '失败', variant: 'danger' }
  if (value === 'skipped') return { label: '已跳过', variant: 'warn' }
  if (value === 'running') return { label: '运行中', variant: 'neutral' }
  return { label: raw, variant: 'muted' }
}

function ScheduleSkeleton() {
  return (
    <div className="flex min-w-0 flex-col gap-3" role="status" aria-label="正在读取计划任务">
      <Skeleton className="h-24 w-full" />
      <Skeleton className="h-24 w-full" />
    </div>
  )
}

function ScheduleRow({
  item,
  busy,
  onRun,
  onToggle,
  onEdit,
  onDelete,
}: {
  item: ScheduleItem
  busy: boolean
  onRun: (item: ScheduleItem) => void
  onToggle: (item: ScheduleItem) => void
  onEdit: (item: ScheduleItem) => void
  onDelete: (item: ScheduleItem) => void
}) {
  const status = statusBadge(item)
  const typeLabel = schedulableJobLabel(item.playbook_id)
  const params = scheduleParamsText(item.params)
  const description = cronDescription(item.cron)
  const next = nextRunText(item)
  const last = lastRunText(item)

  return (
    <TableRow
      className="min-w-0 border-border/60 align-top hover:bg-muted/40 max-[959px]:mb-2 max-[959px]:block max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:p-3.5"
    >
      <TableCell className={cn(CELL, MOBILE_CELL, 'max-[959px]:mb-1')}>
        <span className="flex min-w-0 flex-wrap items-center gap-1.5">
          <Badge variant="neutral">{typeLabel}</Badge>
          <span className="min-w-0 break-all text-sm font-medium">{item.playbook_name || item.playbook_id}</span>
        </span>
        <span className="mono mt-0.5 block max-w-full truncate text-xs text-ink-3" title={params}>
          {params}
        </span>
        {item.requires_reauth ? (
          <span className="mt-1 block text-xs text-warn">需要再认证，已自动暂停</span>
        ) : null}
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'max-[959px]:mb-1')}>
        <span className={MOBILE_LABEL}>计划</span>
        <span className="block truncate text-xs text-ink-2" title={description ?? item.cron}>
          {description ?? '自定义 cron'}
        </span>
        <span className="mono block break-all text-xs text-ink-3" title={item.cron}>
          {item.cron}
        </span>
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'max-[959px]:mb-1')}>
        <span className={MOBILE_LABEL}>下次</span>
        <span className="block truncate text-xs text-ink-2 max-[959px]:overflow-visible max-[959px]:whitespace-normal" title={next}>{next}</span>
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'max-[959px]:mb-1')}>
        <span className={MOBILE_LABEL}>上次</span>
        <span className="block truncate text-xs text-ink-2 max-[959px]:overflow-visible max-[959px]:whitespace-normal" title={last}>{last}</span>
        {status ? (
          <Badge className="mt-1" variant={status.variant}>{status.label}</Badge>
        ) : null}
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'max-[959px]:mb-1')}>
        <span className={MOBILE_LABEL}>状态</span>
        <Badge variant={item.enabled ? 'ok' : 'muted'}>{item.enabled ? '已启用' : '已暂停'}</Badge>
      </TableCell>

      <TableCell className={cn(CELL, MOBILE_CELL, 'max-[959px]:mt-2')}>
        <span className="flex min-w-0 flex-wrap items-center gap-1.5">
          <Button
            size="xs"
            variant="outline"
            disabled={busy}
            onClick={() => onRun(item)}
          >
            <PlayIcon data-icon="inline-start" />
            立即执行
          </Button>
          <Button
            size="xs"
            variant="outline"
            disabled={busy}
            onClick={() => onEdit(item)}
          >
            <PencilIcon data-icon="inline-start" />
            编辑
          </Button>
          <Button
            size="xs"
            variant="outline"
            disabled={busy}
            onClick={() => onToggle(item)}
          >
            <PowerIcon data-icon="inline-start" />
            {item.enabled ? '暂停' : '启用'}
          </Button>
          <Button
            size="xs"
            variant="destructive"
            disabled={busy}
            onClick={() => onDelete(item)}
          >
            <Trash2Icon data-icon="inline-start" />
            删除
          </Button>
        </span>
      </TableCell>
    </TableRow>
  )
}

export interface SchedulesTabProps {
  query: SchedulesQuery
  onCreate: () => void
  onEdit: (schedule: ScheduleItem) => void
}

export function SchedulesTab({ query, onCreate, onEdit }: SchedulesTabProps) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [busy, setBusy] = useState<{ id: string; action: 'run' | 'toggle' | 'delete' } | null>(null)
  const [actionError, setActionError] = useState<ActionError | null>(null)

  const items = query.data && Array.isArray(query.data.items) ? query.data.items : []
  const refreshing = query.isFetching && !query.isPending

  async function refresh() {
    await queryClient.invalidateQueries({ queryKey: ['schedules', 'list'] })
    await query.refetch()
  }

  async function runNow(item: ScheduleItem) {
    if (busy) return
    const ok = await confirm({
      title: runQuestion(item).title,
      body: '任务在后台执行；慢备份不会卡住页面，稍后刷新即可看到结果。',
      confirmLabel: '立即执行',
    })
    if (!ok) return
    setBusy({ id: item.id, action: 'run' })
    setActionError(null)
    try {
      /* 后台执行：慢的数据库导出可能超过默认 30 秒，不能把浏览器挂住。 */
      await api.post(
        '/schedules/' + encodeURIComponent(item.id) + '/run',
        { detach: true },
        { timeoutMs: 0 },
      )
      await refresh()
      toast.success('已开始执行，稍后刷新结果')
    } catch (error) {
      setActionError({ title: '立即执行失败', message: errorText(error) })
    } finally {
      setBusy(null)
    }
  }

  async function toggle(item: ScheduleItem) {
    if (busy || !isSchedulable(item)) return
    const question = toggleQuestion(item)
    const ok = await confirm({
      title: question.title,
      body: question.body,
      confirmLabel: item.enabled ? '暂停' : '启用',
    })
    if (!ok) return
    setBusy({ id: item.id, action: 'toggle' })
    setActionError(null)
    try {
      await api.put('/schedules/' + encodeURIComponent(item.id), {
        cron: item.cron,
        params: scheduleSubmitParams(item.params),
        enabled: !item.enabled,
      })
      await refresh()
      toast.success(item.enabled ? '计划已暂停' : '计划已启用')
    } catch (error) {
      setActionError({ title: item.enabled ? '暂停失败' : '启用失败', message: errorText(error) })
    } finally {
      setBusy(null)
    }
  }

  async function remove(item: ScheduleItem) {
    if (busy) return
    const question = deleteQuestion(item)
    const ok = await confirm({
      title: question.title,
      body: question.body,
      confirmLabel: '删除',
      tone: question.tone,
    })
    if (!ok) return
    setBusy({ id: item.id, action: 'delete' })
    setActionError(null)
    try {
      await api.del('/schedules/' + encodeURIComponent(item.id))
      await refresh()
      toast.success('计划已删除')
    } catch (error) {
      setActionError({ title: '删除失败', message: errorText(error) })
    } finally {
      setBusy(null)
    }
  }

  const pending = busy != null

  return (
    <section className="flex min-w-0 flex-col gap-4" role="region" aria-label="计划任务">
      <Alert>
        <ShieldCheckIcon />
        <AlertTitle>只允许内置备份，没有任意命令</AlertTitle>
        <AlertDescription className="break-words">{SECURITY_NOTE}</AlertDescription>
      </Alert>

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>计划任务加载失败</AlertTitle>
          <AlertDescription className="break-words">{errorText(query.error)}</AlertDescription>
          <div className="mt-2">
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </div>
        </Alert>
      ) : null}

      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次读取的结果</AlertTitle>
          <AlertDescription className="break-words">{errorText(query.error)}</AlertDescription>
          <div className="mt-2">
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </div>
        </Alert>
      ) : null}

      {actionError ? (
        <Alert variant="destructive">
          <AlertTitle>{actionError.title}</AlertTitle>
          <AlertDescription className="break-words">{actionError.message}</AlertDescription>
          <div className="mt-2">
            <Button size="xs" variant="outline" onClick={() => setActionError(null)}>关闭</Button>
          </div>
        </Alert>
      ) : null}

      {query.isPending ? <ScheduleSkeleton /> : null}

      {query.data ? (
        <ListCard
          title="计划任务"
          meta={
            '共 ' + items.length + ' 个' +
            (refreshing ? ' · 刷新中…' : '')
          }
        >
          {items.length > 0 ? (
            <Table
              aria-label="计划任务列表"
              className="min-w-0 [table-layout:fixed] max-[959px]:block"
            >
              <TableHeader className="max-[959px]:hidden">
                <TableRow className="hover:bg-transparent">
                  <TableHead className={cn(HEAD_CELL, 'w-[24%]')}>任务</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[15%]')}>计划</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[17%]')}>下次</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[17%]')}>上次</TableHead>
                  <TableHead className={cn(HEAD_CELL, 'w-[9%]')}>状态</TableHead>
                  <TableHead className={HEAD_CELL}>操作</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody className="max-[959px]:flex max-[959px]:flex-col">
                {items.map((item) => (
                  <ScheduleRow
                    key={item.id}
                    item={item}
                    busy={pending}
                    onRun={(value) => void runNow(value)}
                    onToggle={(value) => void toggle(value)}
                    onEdit={onEdit}
                    onDelete={(value) => void remove(value)}
                  />
                ))}
              </TableBody>
            </Table>
          ) : (
            <EmptyState
              icon={CalendarClockIcon}
              title="还没有计划任务"
              body="创建站点备份或数据库导出计划；到点由系统触发，不需要面板常驻。"
              action={
                <Button size="sm" onClick={onCreate}>
                  <PlusIcon data-icon="inline-start" />
                  创建第一个计划
                </Button>
              }
              className="min-h-52 border-0 bg-transparent whitespace-normal"
            />
          )}
        </ListCard>
      ) : null}

      {confirmDialog}
    </section>
  )
}

/* ---------------- 新建 / 编辑对话框 ---------------- */

interface EditorFieldErrors {
  domain?: string
  siteRoot?: string
  backupDir?: string
  connection?: string
  database?: string
  dumpFile?: string
  cron?: string
}

interface EditorState {
  playbookId: SchedulableJobId
  domain: string
  siteRoot: string
  backupDir: string
  engine: DbDumpEngine
  connection: string
  database: string
  dumpFile: string
  cron: string
  enabled: boolean
  submitting: boolean
  error: string | null
  fieldErrors: EditorFieldErrors
}

function textParam(params: Record<string, unknown> | null, key: string): string {
  const value = params?.[key]
  return typeof value === 'string' ? value : value == null ? '' : String(value)
}

function createState(): EditorState {
  return {
    playbookId: 'site_backup',
    domain: '',
    siteRoot: SITE_BACKUP_DEFAULT_SITE_ROOT,
    backupDir: SITE_BACKUP_DEFAULT_BACKUP_DIR,
    engine: 'mysql',
    connection: 'local',
    database: '',
    dumpFile: defaultDbDumpFile('mysql'),
    cron: DEFAULT_CRON,
    enabled: true,
    submitting: false,
    error: null,
    fieldErrors: {},
  }
}

function editState(schedule: ScheduleItem): EditorState {
  const playbookId = isSchedulableJobId(schedule.playbook_id) ? schedule.playbook_id : 'site_backup'
  const engine = normalizeDbDumpEngine(textParam(schedule.params, 'engine'))
  return {
    playbookId,
    domain: textParam(schedule.params, 'domain'),
    siteRoot: textParam(schedule.params, 'site_root') || SITE_BACKUP_DEFAULT_SITE_ROOT,
    backupDir: textParam(schedule.params, 'backup_dir') || SITE_BACKUP_DEFAULT_BACKUP_DIR,
    engine,
    connection: textParam(schedule.params, 'connection') || 'local',
    database: textParam(schedule.params, 'database'),
    dumpFile: textParam(schedule.params, 'dump_file') || defaultDbDumpFile(engine),
    cron: schedule.cron || DEFAULT_CRON,
    enabled: schedule.enabled,
    submitting: false,
    error: null,
    fieldErrors: {},
  }
}

function clearFieldError(errors: EditorFieldErrors, key: keyof EditorFieldErrors): EditorFieldErrors {
  if (!(key in errors)) return errors
  const next = { ...errors }
  delete next[key]
  return next
}

export interface ScheduleEditorDialogProps {
  open: boolean
  /** null = 新建；编辑时 playbook_id 只读，PUT 只改 cron/params/enabled。 */
  schedule: ScheduleItem | null
  onOpenChange: (open: boolean) => void
}

export function ScheduleEditorDialog({ open, schedule, onOpenChange }: ScheduleEditorDialogProps) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const ids = {
    job: useId(),
    domain: useId(),
    siteRoot: useId(),
    backupDir: useId(),
    engine: useId(),
    connection: useId(),
    database: useId(),
    dumpFile: useId(),
    cron: useId(),
    enabled: useId(),
  }
  const [state, setState] = useState<EditorState>(() => (schedule ? editState(schedule) : createState()))
  /** 保存成功的关闭不受「提交中」守卫影响；用户按 Esc / 点关闭仍会被挡住。 */
  const allowClose = useRef(false)

  useEffect(() => {
    if (!open) return
    allowClose.current = false
    setState(schedule ? editState(schedule) : createState())
  }, [open, schedule])

  const editing = schedule != null
  const cronParsed = parseCron(state.cron)
  const cronError = cronParsed.ok ? undefined : cronParsed.error

  function update(patch: Partial<EditorState>, ...clear: Array<keyof EditorFieldErrors>) {
    setState((current) => {
      if (!current) return current
      let fieldErrors = current.fieldErrors
      for (const key of clear) fieldErrors = clearFieldError(fieldErrors, key)
      return { ...current, ...patch, fieldErrors }
    })
  }

  function changeJob(id: SchedulableJobId) {
    setState((current) => {
      if (!current || current.playbookId === id) return current
      const defaults: Partial<EditorState> = id === 'site_backup'
        ? {
            domain: '',
            siteRoot: SITE_BACKUP_DEFAULT_SITE_ROOT,
            backupDir: SITE_BACKUP_DEFAULT_BACKUP_DIR,
          }
        : {
            engine: 'mysql',
            connection: 'local',
            database: '',
            dumpFile: defaultDbDumpFile('mysql'),
          }
      return { ...current, ...defaults, playbookId: id, error: null, fieldErrors: {} }
    })
  }

  function changeEngine(engine: DbDumpEngine) {
    setState((current) => {
      if (!current) return current
      const previousDefault = defaultDbDumpFile(current.engine)
      const keepCustom = current.dumpFile.trim() !== '' && current.dumpFile !== previousDefault
      return {
        ...current,
        engine,
        dumpFile: keepCustom ? current.dumpFile : defaultDbDumpFile(engine),
        fieldErrors: clearFieldError(current.fieldErrors, 'dumpFile'),
      }
    })
  }

  async function submit() {
    if (state.submitting) return
    const domain = state.domain.trim()
    const siteRoot = state.siteRoot.trim()
    const backupDir = state.backupDir.trim()
    const connection = state.connection.trim() || 'local'
    const database = state.database.trim()
    const dumpFile = state.dumpFile.trim()
    const cron = state.cron.trim()
    const fieldErrors: EditorFieldErrors = {}

    if (state.playbookId === 'site_backup') {
      if (!domain) fieldErrors.domain = '域名不能为空'
      if (!siteRoot) fieldErrors.siteRoot = '站点目录不能为空，默认 /var/lib/zaobot/nginx'
      if (!backupDir) fieldErrors.backupDir = '备份目录不能为空，默认 /var/lib/zaobot/backups/sites'
    } else {
      if (!database) fieldErrors.database = '数据库名不能为空'
      const fileError = dbDumpFileError(dumpFile)
      if (fileError) fieldErrors.dumpFile = fileError
      if (!connection) fieldErrors.connection = '连接方式不能为空；本机填写 local'
    }
    if (!cronParsed.ok) fieldErrors.cron = cronParsed.error

    if (Object.keys(fieldErrors).length > 0) {
      setState((current) => (current ? { ...current, fieldErrors, error: null } : current))
      return
    }

    const params = state.playbookId === 'site_backup'
      ? { domain, site_root: siteRoot, backup_dir: backupDir }
      : { engine: state.engine, connection, database, dump_file: dumpFile }

    setState((current) => (current ? { ...current, submitting: true, error: null, fieldErrors: {} } : current))
    try {
      if (editing) {
        await api.put('/schedules/' + encodeURIComponent(schedule.id), {
          cron,
          params,
          enabled: state.enabled,
        })
      } else {
        await api.post('/schedules', {
          playbook_id: state.playbookId,
          params,
          cron,
          enabled: state.enabled,
        })
      }
      await queryClient.invalidateQueries({ queryKey: ['schedules', 'list'] })
      toast.success(editing ? '计划已保存' : '计划已创建')
      allowClose.current = true
      setState((current) => (current ? { ...current, submitting: false } : current))
      onOpenChange(false)
    } catch (error) {
      setState((current) => (current
        ? { ...current, submitting: false, error: errorText(error) }
        : current))
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next && state.submitting && !allowClose.current) return
        onOpenChange(next)
      }}
    >
      <DialogContent
        className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg"
        showCloseButton={false}
      >
        <DialogHeader>
          <DialogTitle>{editing ? '编辑计划' : '新建计划'}</DialogTitle>
          <DialogDescription className="break-words">
            {editing
              ? '任务类型创建后不可更改；可调整参数、cron 与启用状态。'
              : '只会执行面板内置的站点备份或数据库导出；不提供任意命令输入。'}
          </DialogDescription>
        </DialogHeader>

        <div className="flex min-w-0 flex-col gap-4">
          <FieldGroup className="gap-3">
            {editing ? (
              <Field>
                <FieldLabel htmlFor={ids.job}>任务类型</FieldLabel>
                <Input
                  id={ids.job}
                  value={schedulableJobLabel(state.playbookId)}
                  readOnly
                  disabled
                />
                <FieldDescription>任务类型不可修改；需要换类型请新建计划。</FieldDescription>
              </Field>
            ) : (
              <Field>
                <FieldLabel htmlFor={ids.job}>任务类型</FieldLabel>
                <NativeSelect
                  id={ids.job}
                  className="w-full max-[959px]:h-10"
                  value={state.playbookId}
                  disabled={state.submitting}
                  onChange={(event) => {
                    const next = event.target.value
                    if (isSchedulableJobId(next)) changeJob(next)
                  }}
                >
                  {SCHEDULABLE_JOBS.map((job) => (
                    <option key={job.id} value={job.id}>{job.label}</option>
                  ))}
                </NativeSelect>
                <FieldDescription>
                  {SCHEDULABLE_JOBS.find((job) => job.id === state.playbookId)?.description}
                </FieldDescription>
              </Field>
            )}

            {state.playbookId === 'site_backup' ? (
              <>
                <Field data-invalid={state.fieldErrors.domain ? true : undefined}>
                  <FieldLabel htmlFor={ids.domain}>域名</FieldLabel>
                  <Input
                    id={ids.domain}
                    className="mono"
                    value={state.domain}
                    disabled={state.submitting}
                    autoComplete="off"
                    spellCheck={false}
                    placeholder="example.com"
                    aria-invalid={state.fieldErrors.domain ? true : undefined}
                    aria-describedby={state.fieldErrors.domain ? ids.domain + '-error' : undefined}
                    onChange={(event) => update({ domain: event.target.value }, 'domain')}
                  />
                  <FieldDescription>必须是 ZaoBot 纳管的站点；外部站没有 zaobot-meta，会失败。</FieldDescription>
                  {state.fieldErrors.domain ? (
                    <FieldError id={ids.domain + '-error'}>{state.fieldErrors.domain}</FieldError>
                  ) : null}
                </Field>

                <Field data-invalid={state.fieldErrors.siteRoot ? true : undefined}>
                  <FieldLabel htmlFor={ids.siteRoot}>ZaoBot 站点目录</FieldLabel>
                  <Input
                    id={ids.siteRoot}
                    className="mono"
                    value={state.siteRoot}
                    disabled={state.submitting}
                    autoComplete="off"
                    spellCheck={false}
                    aria-invalid={state.fieldErrors.siteRoot ? true : undefined}
                    aria-describedby={state.fieldErrors.siteRoot ? ids.siteRoot + '-error' : undefined}
                    onChange={(event) => update({ siteRoot: event.target.value }, 'siteRoot')}
                  />
                  <FieldDescription>
                    面板管理的路径，默认 <code className="mono">{SITE_BACKUP_DEFAULT_SITE_ROOT}</code>；
                    数据目录不是 /var/lib/zaobot 时要跟着改。
                  </FieldDescription>
                  {state.fieldErrors.siteRoot ? (
                    <FieldError id={ids.siteRoot + '-error'}>{state.fieldErrors.siteRoot}</FieldError>
                  ) : null}
                </Field>

                <Field data-invalid={state.fieldErrors.backupDir ? true : undefined}>
                  <FieldLabel htmlFor={ids.backupDir}>备份存放目录</FieldLabel>
                  <Input
                    id={ids.backupDir}
                    className="mono"
                    value={state.backupDir}
                    disabled={state.submitting}
                    autoComplete="off"
                    spellCheck={false}
                    aria-invalid={state.fieldErrors.backupDir ? true : undefined}
                    aria-describedby={state.fieldErrors.backupDir ? ids.backupDir + '-error' : undefined}
                    onChange={(event) => update({ backupDir: event.target.value }, 'backupDir')}
                  />
                  <FieldDescription>
                    面板管理的备份目录，默认 <code className="mono">{SITE_BACKUP_DEFAULT_BACKUP_DIR}</code>。
                  </FieldDescription>
                  {state.fieldErrors.backupDir ? (
                    <FieldError id={ids.backupDir + '-error'}>{state.fieldErrors.backupDir}</FieldError>
                  ) : null}
                </Field>
              </>
            ) : (
              <>
                <div className="grid min-w-0 grid-cols-1 gap-3 sm:grid-cols-2">
                  <Field>
                    <FieldLabel htmlFor={ids.engine}>数据库引擎</FieldLabel>
                    <NativeSelect
                      id={ids.engine}
                      className="w-full max-[959px]:h-10"
                      value={state.engine}
                      disabled={state.submitting}
                      onChange={(event) => changeEngine(normalizeDbDumpEngine(event.target.value))}
                    >
                      {DB_DUMP_ENGINES.map((engine) => (
                        <option key={engine.id} value={engine.id}>{engine.label}</option>
                      ))}
                    </NativeSelect>
                  </Field>

                  <Field data-invalid={state.fieldErrors.connection ? true : undefined}>
                    <FieldLabel htmlFor={ids.connection}>连接方式</FieldLabel>
                    <Input
                      id={ids.connection}
                      className="mono"
                      value={state.connection}
                      disabled={state.submitting}
                      autoComplete="off"
                      spellCheck={false}
                      placeholder="local"
                      aria-invalid={state.fieldErrors.connection ? true : undefined}
                      aria-describedby={state.fieldErrors.connection ? ids.connection + '-error' : undefined}
                      onChange={(event) => update({ connection: event.target.value }, 'connection')}
                    />
                    {state.fieldErrors.connection ? (
                      <FieldError id={ids.connection + '-error'}>{state.fieldErrors.connection}</FieldError>
                    ) : null}
                  </Field>
                </div>
                <FieldDescription>
                  本机填写 local；也可以填「数据库 → 连接」里保存的连接 id。
                </FieldDescription>

                <Field data-invalid={state.fieldErrors.database ? true : undefined}>
                  <FieldLabel htmlFor={ids.database}>要导出的库</FieldLabel>
                  <Input
                    id={ids.database}
                    className="mono"
                    value={state.database}
                    disabled={state.submitting}
                    autoComplete="off"
                    spellCheck={false}
                    placeholder="mydb"
                    aria-invalid={state.fieldErrors.database ? true : undefined}
                    aria-describedby={state.fieldErrors.database ? ids.database + '-error' : undefined}
                    onChange={(event) => update({ database: event.target.value }, 'database')}
                  />
                  {state.fieldErrors.database ? (
                    <FieldError id={ids.database + '-error'}>{state.fieldErrors.database}</FieldError>
                  ) : null}
                </Field>

                <Field data-invalid={state.fieldErrors.dumpFile ? true : undefined}>
                  <FieldLabel htmlFor={ids.dumpFile}>备份文件名</FieldLabel>
                  <Input
                    id={ids.dumpFile}
                    className="mono"
                    value={state.dumpFile}
                    disabled={state.submitting}
                    autoComplete="off"
                    spellCheck={false}
                    placeholder={defaultDbDumpFile(state.engine)}
                    aria-invalid={state.fieldErrors.dumpFile ? true : undefined}
                    aria-describedby={state.fieldErrors.dumpFile ? ids.dumpFile + '-error' : undefined}
                    onChange={(event) => update({ dumpFile: event.target.value }, 'dumpFile')}
                  />
                  <FieldDescription className="break-words">
                    只能填文件名（不能带 /）；必须包含 <code className="mono">{'{timestamp}'}</code>，
                    执行时替换为本地时间戳，避免每次覆盖同一个文件。MySQL 用 .sql，PostgreSQL 用 .dump。
                  </FieldDescription>
                  {state.fieldErrors.dumpFile ? (
                    <FieldError id={ids.dumpFile + '-error'}>{state.fieldErrors.dumpFile}</FieldError>
                  ) : null}
                </Field>
              </>
            )}

            <Field data-invalid={state.fieldErrors.cron ?? cronError ? true : undefined}>
              <FieldLabel htmlFor={ids.cron}>cron 表达式</FieldLabel>
              <Input
                id={ids.cron}
                className="mono"
                value={state.cron}
                disabled={state.submitting}
                autoComplete="off"
                spellCheck={false}
                placeholder={DEFAULT_CRON}
                aria-invalid={(state.fieldErrors.cron ?? cronError) ? true : undefined}
                aria-describedby={
                  (state.fieldErrors.cron ?? cronError) ? ids.cron + '-error' : ids.cron + '-description'
                }
                onChange={(event) => update({ cron: event.target.value }, 'cron')}
              />
              <div className="flex flex-wrap gap-1.5" aria-label="cron 预置">
                {CRON_PRESETS.map((preset) => (
                  <Button
                    key={preset.cron}
                    type="button"
                    size="xs"
                    variant="outline"
                    disabled={state.submitting}
                    onClick={() => update({ cron: preset.cron }, 'cron')}
                  >
                    {preset.label}
                  </Button>
                ))}
              </div>
              {state.fieldErrors.cron ?? cronError ? (
                <FieldError id={ids.cron + '-error'}>{state.fieldErrors.cron ?? cronError}</FieldError>
              ) : (
                <FieldDescription id={ids.cron + '-description'}>
                  {cronParsed.ok ? cronParsed.cron.description : null}
                  {cronParsed.ok ? ' · ' : ''}
                  服务端仍是 cron 校验与下次执行时间的权威。
                </FieldDescription>
              )}
            </Field>

            <div className="flex min-w-0 items-center justify-between gap-3 rounded-md border border-border px-3 py-2.5">
              <div className="min-w-0">
                <label htmlFor={ids.enabled} className="block text-sm font-medium">启用计划</label>
                <p className="mt-0.5 text-xs text-ink-3">关闭后保留配置但不再排期；执行记录会保留。</p>
              </div>
              <Switch
                id={ids.enabled}
                checked={state.enabled}
                disabled={state.submitting}
                onCheckedChange={(checked) => update({ enabled: checked })}
                aria-label="启用计划"
              />
            </div>
          </FieldGroup>

          {state.error ? (
            <Alert variant="destructive">
              <AlertTitle>保存失败</AlertTitle>
              <AlertDescription className="break-words">{state.error}</AlertDescription>
            </Alert>
          ) : null}

          <p className="text-xs text-ink-3">
            到点由 systemd zaobot-jobs.timer 触发；重叠跳过、失败不重试、迟到超过 10 分钟跳过。
          </p>

          <DialogFooter>
            <Button
              variant="outline"
              disabled={state.submitting}
              onClick={() => onOpenChange(false)}
            >
              取消
            </Button>
            <Button disabled={state.submitting} onClick={() => void submit()}>
              {state.submitting ? '保存中…' : editing ? '保存' : '创建'}
            </Button>
          </DialogFooter>
        </div>
      </DialogContent>
    </Dialog>
  )
}
