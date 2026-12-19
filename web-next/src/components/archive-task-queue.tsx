/* 压缩/解压任务队列（页面级内存队列）。
 *
 * 目的：压缩/解压接口是同步长请求，原先只能在文件页对话框里干等；关闭
 * 对话框或切路由就看不到结果。这里把任务提到 App 级 Provider，Dock 全局
 * 渲染在右下角，切换路由不中断。
 *
 * 边界（必须如实告诉用户）：
 * - 只是一个页面内内存队列：刷新/关闭浏览器会丢失任务与日志；路由切换不丢。
 * - 客户端取消只 abort 本地等待，后端是同步执行，可能已经完成或仍在写盘，
 *   所以取消日志写「已取消客户端等待；服务端可能已完成/继续处理」。
 * - 后端没有进度百分比，界面只显示运行耗时，不画假进度条。
 * - 解压 skipped/warnings 可能非常大，任务里只留截断样本（200/50 条），
 *   详情列表再分别显示前 100/50 条，并注明截断。
 * - 密码与再认证 token 只存在于 useFileReauth 的调用闭包里，不写入日志。
 */

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  ArchiveIcon,
  BanIcon,
  ChevronDownIcon,
  ChevronUpIcon,
  ClockIcon,
  ListChecksIcon,
  MinusIcon,
  PackageOpenIcon,
  RotateCcwIcon,
  XIcon,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import {
  basename,
  compressPaths,
  extractArchive,
  fileErrorInfo,
  formatSize,
  useFileReauth,
  type ArchiveFormat,
  type ExtractReport,
  type FileRequestOptions,
} from '@/lib/files'

/* ---------------- 类型与上限 ---------------- */

export type ArchiveTaskKind = 'compress' | 'extract'
export type ArchiveTaskStatus = 'queued' | 'running' | 'done' | 'failed' | 'cancelled'
export type ArchiveLogLevel = 'info' | 'success' | 'warn' | 'error'

export interface ArchiveLogEntry {
  at: number
  level: ArchiveLogLevel
  text: string
}

export interface CompressTaskPayload {
  sources: string[]
  dest: string
  format: ArchiveFormat
}

export interface ExtractTaskPayload {
  archive: string
  dest: string
  overwrite: boolean
}

export interface CompressTaskResult {
  dest: string
}

/** 解压报告的内存安全形状：skipped/warnings 只保留样本，总量单独记。 */
export interface ExtractTaskResult {
  files: number
  bytes: number
  skippedTotal: number
  /** 最多 MAX_SKIPPED_SAMPLES 条；详情 UI 最多列 MAX_SKIPPED_SHOWN 条。 */
  skipped: string[]
  warningsTotal: number
  /** 最多 MAX_WARNING_SAMPLES 条。 */
  warnings: string[]
}

export type ArchiveTaskResult = CompressTaskResult | ExtractTaskResult

export type ArchiveTaskPayload =
  | ({ kind: 'compress' } & CompressTaskPayload)
  | ({ kind: 'extract' } & ExtractTaskPayload)

export interface ArchiveTask {
  id: string
  kind: ArchiveTaskKind
  label: string
  detail: string
  payload: ArchiveTaskPayload
  status: ArchiveTaskStatus
  createdAt: number
  startedAt?: number
  finishedAt?: number
  logs: ArchiveLogEntry[]
  result?: ArchiveTaskResult
  error?: string
}

export interface EnqueueCompressInput extends CompressTaskPayload {
  label?: string
  detail?: string
}

export interface EnqueueExtractInput extends ExtractTaskPayload {
  label?: string
  detail?: string
}

export interface ArchiveTaskQueue {
  tasks: ArchiveTask[]
  enqueueCompress: (input: EnqueueCompressInput) => string | null
  enqueueExtract: (input: EnqueueExtractInput) => string | null
  cancel: (id: string) => void
  retry: (id: string) => void
  remove: (id: string) => void
  clearFinished: () => void
}

export const MAX_ARCHIVE_TASKS = 50
export const MAX_ARCHIVE_LOGS = 100
/** 任务对象里最多保存的 skipped 样本数。 */
export const MAX_SKIPPED_SAMPLES = 200
/** 任务对象里最多保存的 warnings 样本数。 */
export const MAX_WARNING_SAMPLES = 50
/** 详情里最多列出的 skipped 条数（存储 200，展示 100）。 */
export const MAX_SKIPPED_SHOWN = 100

export const CANCEL_RUNNING_LOG = '已取消客户端等待；服务端可能已完成/继续处理'

const STATUS_TEXT: Record<ArchiveTaskStatus, string> = {
  queued: '排队中',
  running: '运行中',
  done: '已完成',
  failed: '失败',
  cancelled: '已取消',
}

const STATUS_CLASS: Record<ArchiveTaskStatus, string> = {
  queued: 'text-ink-3',
  running: 'text-primary',
  done: 'text-ink-2',
  failed: 'text-danger',
  cancelled: 'text-ink-3',
}

const LOG_LEVEL_TEXT: Record<ArchiveLogLevel, string> = {
  info: '信息',
  success: '完成',
  warn: '注意',
  error: '错误',
}

const LOG_LEVEL_CLASS: Record<ArchiveLogLevel, string> = {
  info: 'text-ink-3',
  success: 'text-ink-2',
  warn: 'text-warn',
  error: 'text-danger',
}

let taskSeq = 0

function nextTaskId(): string {
  taskSeq += 1
  return `archive-${Date.now()}-${taskSeq}`
}

function addLog(task: ArchiveTask, level: ArchiveLogLevel, text: string): ArchiveTask {
  const logs = [...task.logs, { at: Date.now(), level, text }]
  return {
    ...task,
    logs: logs.length > MAX_ARCHIVE_LOGS ? logs.slice(logs.length - MAX_ARCHIVE_LOGS) : logs,
  }
}

function finiteNumber(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : 0
}

function stringSamples(value: unknown, limit: number): { total: number; samples: string[] } {
  if (!Array.isArray(value)) return { total: 0, samples: [] }
  const samples: string[] = []
  let total = 0
  for (const item of value) {
    if (typeof item !== 'string') continue
    total += 1
    /* 只收前 limit 条样本；仍然数完总数，UI 才能如实显示截断提示。
     * 不复制整个大数组，避免 10 万条 skipped 时再分配一份。 */
    if (samples.length < limit) samples.push(item)
  }
  return { total, samples }
}

/** 解压报告进任务对象前立即截断，绝不长期保存后端可能给出的巨量数组。 */
export function compactExtractReport(report: ExtractReport | null | undefined): ExtractTaskResult {
  const raw = report as Partial<ExtractReport> | null | undefined
  const skipped = stringSamples(raw?.skipped, MAX_SKIPPED_SAMPLES)
  const warnings = stringSamples(raw?.warnings, MAX_WARNING_SAMPLES)
  return {
    files: finiteNumber(raw?.files),
    bytes: finiteNumber(raw?.bytes),
    skippedTotal: skipped.total,
    skipped: skipped.samples,
    warningsTotal: warnings.total,
    warnings: warnings.samples,
  }
}

function kindAction(kind: ArchiveTaskKind): string {
  return kind === 'compress' ? '压缩' : '解压'
}

function formatDuration(seconds: number): string {
  const safe = Math.max(0, Math.floor(seconds))
  if (safe < 60) return `${safe} 秒`
  if (safe < 3600) {
    const minutes = Math.floor(safe / 60)
    return `${minutes} 分 ${String(safe % 60).padStart(2, '0')} 秒`
  }
  const hours = Math.floor(safe / 3600)
  return `${hours} 小时 ${Math.floor((safe % 3600) / 60)} 分`
}

function formatClock(at: number): string {
  const date = new Date(at)
  if (!Number.isFinite(date.getTime())) return '--:--:--'
  return `${String(date.getHours()).padStart(2, '0')}:${String(date.getMinutes()).padStart(2, '0')}:${String(date.getSeconds()).padStart(2, '0')}`
}

/* ---------------- Provider ---------------- */

const ArchiveTaskContext = createContext<ArchiveTaskQueue | null>(null)

export interface ArchiveTaskProviderProps {
  children: ReactNode
}

/**
 * 全局压缩/解压队列。必须挂在 QueryClientProvider 内、BrowserRouter 外：
 * Provider 不随页面/路由卸载，任务才能在切页后继续。
 * 并发固定为 1，按 enqueue 顺序执行。
 */
export function ArchiveTaskProvider({ children }: ArchiveTaskProviderProps) {
  const { api, status } = useServices()
  const withReauth = useFileReauth()
  const queryClient = useQueryClient()

  const [tasks, setTasks] = useState<ArchiveTask[]>([])
  /* ref 是队列的唯一调度真相：pump/异步回调都读写它，避免闭包拿到旧 tasks。 */
  const tasksRef = useRef<ArchiveTask[]>([])
  const runningRef = useRef<{ id: string; controller: AbortController } | null>(null)
  const pumpRef = useRef<() => void>(() => {})
  const mountedRef = useRef(true)
  const statusRef = useRef(status)
  statusRef.current = status

  const commit = useCallback((next: ArchiveTask[]) => {
    tasksRef.current = next
    if (mountedRef.current) setTasks(next)
  }, [])

  const patchTask = useCallback(
    (id: string, update: (task: ArchiveTask) => ArchiveTask) => {
      commit(tasksRef.current.map((task) => (task.id === id ? update(task) : task)))
    },
    [commit],
  )

  /** 只移除终态任务；active 任务绝不为了腾位置被静默丢弃。 */
  const makeRoom = useCallback((list: ArchiveTask[]): ArchiveTask[] | null => {
    let next = list
    if (next.length < MAX_ARCHIVE_TASKS) return next
    for (const victim of ['done', 'cancelled', 'failed'] as const) {
      while (next.length >= MAX_ARCHIVE_TASKS) {
        const index = next.findIndex((task) => task.status === victim)
        if (index < 0) break
        next = [...next.slice(0, index), ...next.slice(index + 1)]
      }
    }
    return next.length < MAX_ARCHIVE_TASKS ? next : null
  }, [])

  const enqueue = useCallback(
    (task: ArchiveTask): string | null => {
      if (statusRef.current !== 'authed') {
        toast.error('会话未登录，无法加入归档任务')
        return null
      }
      const base = makeRoom(tasksRef.current)
      if (!base) {
        toast.error(`归档任务已达上限（${MAX_ARCHIVE_TASKS} 条），请先清理已完成或失败的任务`)
        return null
      }
      commit([...base, task])
      queueMicrotask(() => pumpRef.current())
      return task.id
    },
    [commit, makeRoom],
  )

  const enqueueCompress = useCallback(
    (input: EnqueueCompressInput): string | null => {
      const task: ArchiveTask = {
        id: nextTaskId(),
        kind: 'compress',
        label: input.label?.trim() || `压缩 ${input.sources.length} 项`,
        detail: input.detail?.trim() || `${input.format} · ${input.sources.length} 项 → ${input.dest}`,
        payload: {
          kind: 'compress',
          sources: [...input.sources],
          dest: input.dest,
          format: input.format,
        },
        status: 'queued',
        createdAt: Date.now(),
        logs: [{ at: Date.now(), level: 'info', text: '已加入队列' }],
      }
      return enqueue(task)
    },
    [enqueue],
  )

  const enqueueExtract = useCallback(
    (input: EnqueueExtractInput): string | null => {
      const overwriteNote = input.overwrite ? '（覆盖已存在的文件）' : ''
      const task: ArchiveTask = {
        id: nextTaskId(),
        kind: 'extract',
        label: input.label?.trim() || `解压 ${basename(input.archive)}`,
        detail: input.detail?.trim() || `${input.archive} → ${input.dest}${overwriteNote}`,
        payload: {
          kind: 'extract',
          archive: input.archive,
          dest: input.dest,
          overwrite: input.overwrite,
        },
        status: 'queued',
        createdAt: Date.now(),
        logs: [{ at: Date.now(), level: 'info', text: '已加入队列' }],
      }
      return enqueue(task)
    },
    [enqueue],
  )

  const execute = useCallback(
    async (task: ArchiveTask, controller: AbortController) => {
      const { signal } = controller
      const stillCurrent = (): boolean => {
        const run = runningRef.current
        const current = tasksRef.current.find((item) => item.id === task.id)
        return run?.id === task.id && run.controller === controller && current?.status === 'running'
      }

      const optionsFor = (reauthOptions: FileRequestOptions): FileRequestOptions => ({
        ...reauthOptions,
        signal,
      })

      try {
        if (task.payload.kind === 'compress') {
          const payload = task.payload
          const out = await withReauth(
            (options) => compressPaths(api, payload.sources, payload.dest, payload.format, optionsFor(options)),
            'compress',
          )
          if (!stillCurrent()) {
            const current = tasksRef.current.find((item) => item.id === task.id)
            if (current?.status === 'cancelled') {
              patchTask(task.id, (item) =>
                addLog(item, 'warn', '取消后仍收到服务端成功响应；服务端可能已经完成这次压缩'),
              )
            }
            return
          }
          const result: CompressTaskResult = {
            dest: typeof out?.dest === 'string' && out.dest ? out.dest : payload.dest,
          }
          patchTask(task.id, (item) =>
            addLog(
              { ...item, status: 'done', finishedAt: Date.now(), result, error: undefined },
              'success',
              `压缩完成：${result.dest}`,
            ),
          )
          void queryClient.invalidateQueries({ queryKey: ['files', 'list'] })
          toast.success(`已压缩 ${result.dest}`)
          return
        }

        const payload = task.payload
        const out = await withReauth(
          (options) => extractArchive(api, payload.archive, payload.dest, payload.overwrite, optionsFor(options)),
          'extract',
        )
        if (!stillCurrent()) {
          const current = tasksRef.current.find((item) => item.id === task.id)
          if (current?.status === 'cancelled') {
            patchTask(task.id, (item) =>
              addLog(item, 'warn', '取消后仍收到服务端成功响应；服务端可能已经完成这次解压'),
            )
          }
          return
        }
        const result = compactExtractReport(out)
        const skippedNote = result.skippedTotal > MAX_SKIPPED_SHOWN
          ? `，跳过 ${result.skippedTotal} 项（详情仅显示前 ${MAX_SKIPPED_SHOWN} 项）`
          : result.skippedTotal
            ? `，跳过 ${result.skippedTotal} 项`
            : ''
        patchTask(task.id, (item) => {
          let next = addLog(
            { ...item, status: 'done', finishedAt: Date.now(), result, error: undefined },
            'success',
            `解压完成：${result.files} 个文件（${formatSize(result.bytes)}）${skippedNote}`,
          )
          if (result.warningsTotal) {
            const truncated = result.warningsTotal > MAX_WARNING_SAMPLES
              ? `（详情仅显示前 ${MAX_WARNING_SAMPLES} 条）`
              : ''
            next = addLog(next, 'warn', `后端警告 ${result.warningsTotal} 条${truncated}`)
          }
          return next
        })
        void queryClient.invalidateQueries({ queryKey: ['files', 'list'] })
        toast.success(
          `已解压 ${result.files} 个文件` +
            (result.skippedTotal ? `，跳过 ${result.skippedTotal} 项` : ''),
        )
      } catch (error) {
        /* 取消路径已经写过状态与日志；不要把它覆盖成失败。 */
        if (controller.signal.aborted) return
        if (!stillCurrent()) return
        const info = fileErrorInfo(error)
        const message = info.hint ? `${info.message}（${info.hint}）` : info.message
        const action = kindAction(task.kind)
        patchTask(task.id, (item) =>
          addLog(
            { ...item, status: 'failed', finishedAt: Date.now(), error: message },
            'error',
            `${action}失败：${message}`,
          ),
        )
        /* 解压失败可能已落了一部分；压缩失败一般没有产物。统一失效一次，
         * 让文件页看到磁盘的真实状态。 */
        void queryClient.invalidateQueries({ queryKey: ['files', 'list'] })
        toast.error(`${action}失败：${message}`)
      } finally {
        if (runningRef.current?.id === task.id && runningRef.current.controller === controller) {
          runningRef.current = null
        }
        queueMicrotask(() => pumpRef.current())
      }
    },
    [api, patchTask, queryClient, withReauth],
  )

  const pump = useCallback(() => {
    if (!mountedRef.current) return
    if (runningRef.current) return
    if (statusRef.current !== 'authed') return
    const next = tasksRef.current.find((task) => task.status === 'queued')
    if (!next) return

    const controller = new AbortController()
    runningRef.current = { id: next.id, controller }
    patchTask(next.id, (task) =>
      addLog(
        {
          ...task,
          status: 'running',
          startedAt: Date.now(),
          finishedAt: undefined,
          error: undefined,
          result: undefined,
        },
        'info',
        '开始执行：后端同步执行，无进度百分比',
      ),
    )
    void execute(next, controller)
  }, [execute, patchTask])
  pumpRef.current = pump

  const cancel = useCallback(
    (id: string) => {
      const task = tasksRef.current.find((item) => item.id === id)
      if (!task) return
      if (task.status === 'queued') {
        patchTask(id, (item) =>
          addLog(
            { ...item, status: 'cancelled', finishedAt: Date.now() },
            'warn',
            '已取消（尚未开始，服务端未收到请求）',
          ),
        )
        return
      }
      if (task.status !== 'running') return
      /* 先把状态写为已取消，再 abort；异步 rejection 不会把任务改成失败。 */
      patchTask(id, (item) =>
        addLog(
          { ...item, status: 'cancelled', finishedAt: Date.now() },
          'warn',
          CANCEL_RUNNING_LOG,
        ),
      )
      const run = runningRef.current
      if (run?.id === id) run.controller.abort()
    },
    [patchTask],
  )

  const retry = useCallback(
    (id: string) => {
      const task = tasksRef.current.find((item) => item.id === id)
      if (!task || (task.status !== 'failed' && task.status !== 'cancelled')) return
      if (statusRef.current !== 'authed') {
        toast.error('会话未登录，无法重新执行归档任务')
        return
      }
      const next = addLog(
        {
          ...task,
          status: 'queued',
          startedAt: undefined,
          finishedAt: undefined,
          error: undefined,
          result: undefined,
        },
        'info',
        '重新执行：沿用原任务参数重新排队',
      )
      /* 重新排到队尾，避免旧任务插队。 */
      commit([...tasksRef.current.filter((item) => item.id !== id), next])
      queueMicrotask(() => pumpRef.current())
    },
    [commit],
  )

  const remove = useCallback(
    (id: string) => {
      const task = tasksRef.current.find((item) => item.id === id)
      if (!task || task.status === 'running') return
      commit(tasksRef.current.filter((item) => item.id !== id))
      /* 如果用户移除了排队中的任务，pump 会自然跳过它；无需额外中止。 */
    },
    [commit],
  )

  const clearFinished = useCallback(() => {
    commit(tasksRef.current.filter((task) => task.status !== 'done' && task.status !== 'cancelled'))
  }, [commit])

  /** 登出/会话失效：取消排队与在途请求，但保留任务与日志（Dock 会隐藏）。 */
  const cancelForSession = useCallback(() => {
    const running = runningRef.current
    if (running) {
      patchTask(running.id, (task) =>
        addLog(
          { ...task, status: 'cancelled', finishedAt: Date.now() },
          'warn',
          CANCEL_RUNNING_LOG,
        ),
      )
      running.controller.abort()
    }
    const queued = tasksRef.current.filter((task) => task.status === 'queued')
    if (queued.length) {
      commit(
        tasksRef.current.map((task) =>
          task.status === 'queued'
            ? addLog(
                { ...task, status: 'cancelled', finishedAt: Date.now() },
                'warn',
                '会话已结束，已取消尚未开始的任务',
              )
            : task,
        ),
      )
    }
  }, [commit, patchTask])

  useEffect(() => {
    if (status !== 'authed') cancelForSession()
  }, [status, cancelForSession])

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
      runningRef.current?.controller.abort()
      runningRef.current = null
    }
  }, [])

  const value = useMemo<ArchiveTaskQueue>(
    () => ({ tasks, enqueueCompress, enqueueExtract, cancel, retry, remove, clearFinished }),
    [tasks, enqueueCompress, enqueueExtract, cancel, retry, remove, clearFinished],
  )

  return <ArchiveTaskContext.Provider value={value}>{children}</ArchiveTaskContext.Provider>
}

export function useArchiveTasks(): ArchiveTaskQueue {
  const value = useContext(ArchiveTaskContext)
  if (!value) throw new Error('useArchiveTasks 必须在 ArchiveTaskProvider 内使用')
  return value
}

/* ---------------- Dock ---------------- */

function TaskIcon({ kind }: { kind: ArchiveTaskKind }) {
  const Icon = kind === 'compress' ? ArchiveIcon : PackageOpenIcon
  return <Icon className="mt-0.5 size-4 shrink-0 text-ink-3" aria-hidden="true" />
}

/** 运行中每秒刷新；完成/失败后固定为耗时。不做假进度百分比。 */
function TaskDuration({ task }: { task: ArchiveTask }) {
  const [, setTick] = useState(0)
  useEffect(() => {
    if (task.status !== 'running') return
    const timer = window.setInterval(() => setTick((value) => value + 1), 1000)
    return () => window.clearInterval(timer)
  }, [task.status])

  if (task.status === 'queued') {
    return <span className="inline-flex items-center gap-1"><ClockIcon className="size-3" aria-hidden="true" />等待执行</span>
  }
  if (!task.startedAt) return <span>—</span>
  const end = task.finishedAt ?? Date.now()
  const seconds = Math.max(0, Math.floor((end - task.startedAt) / 1000))
  const label = task.status === 'running' ? `已运行 ${formatDuration(seconds)}` : `耗时 ${formatDuration(seconds)}`
  return (
    <span className="inline-flex items-center gap-1">
      <ClockIcon className="size-3" aria-hidden="true" />
      {label}
    </span>
  )
}

function ExtractResultDetails({ result }: { result: ExtractTaskResult }) {
  const shownSkipped = result.skipped.slice(0, MAX_SKIPPED_SHOWN)
  const skippedTruncated = result.skippedTotal > shownSkipped.length
  const warningsTruncated = result.warningsTotal > result.warnings.length
  return (
    <div className="flex flex-col gap-2">
      <p className="text-ink-2">
        解压完成：{result.files} 个文件（{formatSize(result.bytes)}）
      </p>
      <p className={result.skippedTotal ? 'text-warn' : 'text-ink-3'}>
        跳过 {result.skippedTotal} 项
      </p>
      {shownSkipped.length ? (
        <div className="flex flex-col gap-1">
          <ul className="mono max-h-40 overflow-y-auto rounded border border-border bg-card p-2 text-xs">
            {shownSkipped.map((item, index) => (
              <li key={`${index}-${item}`} className="break-all">{item}</li>
            ))}
          </ul>
          {skippedTruncated ? (
            <p className="text-xs text-ink-3">
              仅显示前 {shownSkipped.length} 项（共 {result.skippedTotal} 项）。
            </p>
          ) : null}
        </div>
      ) : null}
      {result.warningsTotal ? (
        <div className="flex flex-col gap-1">
          <p className="text-warn">后端警告 {result.warningsTotal} 条</p>
          <ul className="max-h-32 overflow-y-auto rounded border border-border bg-card p-2 text-xs">
            {result.warnings.map((item, index) => (
              <li key={`${index}-${item}`} className="break-all">{item}</li>
            ))}
          </ul>
          {warningsTruncated ? (
            <p className="text-xs text-ink-3">
              仅显示前 {result.warnings.length} 条（共 {result.warningsTotal} 条）。
            </p>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

function TaskDetails({ task }: { task: ArchiveTask }) {
  return (
    <div className="mt-2 flex flex-col gap-2 rounded-md border border-border bg-muted/40 p-2 text-xs">
      {task.error ? (
        <p className="break-all text-danger" role="alert">失败原因：{task.error}</p>
      ) : null}
      {task.result && task.kind === 'compress' ? (
        <p className="mono break-all text-ink-2">输出：{(task.result as CompressTaskResult).dest}</p>
      ) : null}
      {task.result && task.kind === 'extract' ? (
        <ExtractResultDetails result={task.result as ExtractTaskResult} />
      ) : null}
      <div className="flex flex-col gap-1">
        <p className="text-ink-3">日志（最多保留 {MAX_ARCHIVE_LOGS} 条）</p>
        <ol className="mono flex max-h-48 flex-col gap-1 overflow-y-auto rounded border border-border bg-card p-2">
          {task.logs.map((log, index) => (
            <li key={`${log.at}-${index}`} className="flex gap-2 break-all">
              <span className="shrink-0 text-ink-3">{formatClock(log.at)}</span>
              <span className={cn('shrink-0', LOG_LEVEL_CLASS[log.level])}>{LOG_LEVEL_TEXT[log.level]}</span>
              <span className="min-w-0">{log.text}</span>
            </li>
          ))}
        </ol>
      </div>
    </div>
  )
}

export function ArchiveTaskDock() {
  const { status } = useServices()
  const { tasks, cancel, retry, remove, clearFinished } = useArchiveTasks()
  const [minimized, setMinimized] = useState(false)
  const [openIds, setOpenIds] = useState<Set<string>>(() => new Set())

  if (status !== 'authed' || tasks.length === 0) return null

  const running = tasks.filter((task) => task.status === 'running').length
  const queued = tasks.filter((task) => task.status === 'queued').length
  const done = tasks.filter((task) => task.status === 'done').length
  const failed = tasks.filter((task) => task.status === 'failed').length
  const cancelled = tasks.filter((task) => task.status === 'cancelled').length
  const hasClearable = done > 0 || cancelled > 0
  const active = running + queued
  const collapsedState = active > 0 ? '运行中' : failed > 0 ? '失败' : '完成'
  const liveSummary = `归档任务 ${tasks.length} 条：运行中 ${running}，排队 ${queued}，已完成 ${done}，失败 ${failed}，已取消 ${cancelled}`

  function toggleDetails(id: string) {
    setOpenIds((current) => {
      const next = new Set(current)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  if (minimized) {
    return (
      <div className="fixed right-4 bottom-16 z-40 w-[375px] max-w-[calc(100vw-2rem)]">
        <div className="sr-only" role="status" aria-live="polite">{liveSummary}</div>
        <button
          type="button"
          className="surface flex min-h-10 w-full items-center gap-2 px-3 py-2 text-left text-sm hover:bg-muted"
          aria-label={`展开归档任务栏：任务 ${tasks.length} · ${collapsedState}`}
          aria-expanded="false"
          onClick={() => setMinimized(false)}
        >
          <ListChecksIcon className="size-4 shrink-0 text-ink-3" aria-hidden="true" />
          <span className="min-w-0 flex-1 truncate font-medium">
            任务 {tasks.length} · {collapsedState}
          </span>
          <ChevronUpIcon className="size-4 shrink-0 text-ink-3" aria-hidden="true" />
        </button>
      </div>
    )
  }

  return (
    <section
      className="surface fixed right-4 bottom-16 z-40 flex max-h-[min(70vh,560px)] w-[375px] max-w-[calc(100vw-2rem)] flex-col overflow-hidden"
      aria-label="归档任务"
    >
      <div className="sr-only" role="status" aria-live="polite">{liveSummary}</div>
      <header className="flex flex-wrap items-center gap-2 border-b border-border px-3 py-2">
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <h2 className="flex items-center gap-2 text-sm font-medium">
            <ListChecksIcon className="size-4 text-ink-3" aria-hidden="true" />
            归档任务
          </h2>
          <p className="text-xs text-ink-3">
            运行中 {running} · 排队 {queued} · 完成 {done}
            {failed ? ` · 失败 ${failed}` : ''}
            {cancelled ? ` · 已取消 ${cancelled}` : ''}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {hasClearable ? (
            <Button
              variant="ghost"
              size="sm"
              className="min-h-9 px-2"
              aria-label="清除已完成"
              onClick={clearFinished}
            >
              清除已完成
            </Button>
          ) : null}
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="最小化任务栏"
            onClick={() => setMinimized(true)}
          >
            <MinusIcon />
          </Button>
        </div>
      </header>

      <div className="flex min-h-0 flex-col gap-2 overflow-y-auto p-2 text-sm">
        {tasks.map((task) => {
          const detailsOpen = openIds.has(task.id)
          const lastLog = task.logs[task.logs.length - 1]
          const canCancel = task.status === 'queued' || task.status === 'running'
          const canRetry = task.status === 'failed' || task.status === 'cancelled'
          const canRemove = task.status !== 'running'
          return (
            <article
              key={task.id}
              data-testid="archive-task"
              data-kind={task.kind}
              data-status={task.status}
              className="flex flex-col rounded-md border border-border p-2"
            >
              <div className="flex items-start gap-2">
                <TaskIcon kind={task.kind} />
                <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span className="min-w-0 flex-1 break-all font-medium">{task.label}</span>
                    <span
                      className={cn('shrink-0 text-xs', STATUS_CLASS[task.status])}
                      aria-label={`状态：${STATUS_TEXT[task.status]}`}
                    >
                      {STATUS_TEXT[task.status]}
                    </span>
                  </div>
                  <p className="mono break-all text-xs text-ink-3">{task.detail}</p>
                  <p className="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-ink-3">
                    <TaskDuration task={task} />
                    {task.status === 'running' ? <span>后端同步执行，无进度百分比</span> : null}
                  </p>
                  <p className="break-all text-xs text-ink-2" title={lastLog?.text}>
                    {lastLog ? lastLog.text : '暂无日志'}
                  </p>
                </div>
              </div>

              <div className="mt-2 flex flex-wrap items-center gap-1">
                {canCancel ? (
                  <Button
                    variant="outline"
                    size="sm"
                    className="min-h-9 px-2"
                    aria-label={`取消 ${task.label}`}
                    onClick={() => cancel(task.id)}
                  >
                    <BanIcon data-icon="inline-start" />
                    取消
                  </Button>
                ) : null}
                {canRetry ? (
                  <Button
                    variant="outline"
                    size="sm"
                    className="min-h-9 px-2"
                    aria-label={`重试 ${task.label}`}
                    onClick={() => retry(task.id)}
                  >
                    <RotateCcwIcon data-icon="inline-start" />
                    重试
                  </Button>
                ) : null}
                {canRemove ? (
                  <Button
                    variant="ghost"
                    size="sm"
                    className="min-h-9 px-2"
                    aria-label={`移除 ${task.label}`}
                    onClick={() => remove(task.id)}
                  >
                    <XIcon data-icon="inline-start" />
                    移除
                  </Button>
                ) : null}
                <Button
                  variant="ghost"
                  size="sm"
                  className="min-h-9 px-2"
                  aria-label={`${detailsOpen ? '收起' : '查看'} ${task.label} 日志`}
                  aria-expanded={detailsOpen}
                  onClick={() => toggleDetails(task.id)}
                >
                  {detailsOpen ? <ChevronUpIcon data-icon="inline-start" /> : <ChevronDownIcon data-icon="inline-start" />}
                  {detailsOpen ? '收起详情' : '详情'}
                </Button>
              </div>

              {detailsOpen ? <TaskDetails task={task} /> : null}
            </article>
          )
        })}
      </div>
    </section>
  )
}
