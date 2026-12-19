/* 执行服务：全产品唯一的「预演 / 执行」判据与文案。
 * 与 v1 `js/app/runs.js` 对齐；页面不许自己 api.post('/playbooks/…/run')。
 *
 * 判据必须是正向的：预演成功只有 status === 'dry_run'，真实执行成功只有 status === 'ok'。 */

import type { Api } from './api'
import { isApiErrorCode } from './api'

export type RunStepStatus =
  | 'ok'
  | 'failed'
  | 'skipped'
  | 'rolled_back'
  | 'rollback_failed'
  | string

export interface RunStep {
  id?: string
  name?: string
  action?: string
  status?: RunStepStatus
  error?: string
  text?: string
  deferred?: boolean
  /** 单步耗时（毫秒）。报告与复制文本用它算总耗时。 */
  duration_ms?: number
  /** 预演时的计划行（app_deploy / runtime_install 用它展示命令与摘要）。 */
  plan?: string[]
}

export interface RunRecord {
  id?: string
  playbook_id?: string
  playbook_name?: string
  status?: string
  dry_run?: boolean
  report?: RunStep[]
  started_at?: number | string | null
  finished_at?: number | string | null
  /** 后端 RunView 的其余字段；报告里显示触发方式与执行人。 */
  trigger?: string
  username?: string
  params?: Record<string, unknown> | null
  acked_at?: number | null
}

export interface RunResult {
  ok: boolean
  stage: 'dry' | 'run'
  run: RunRecord | null
}

const STATUS_LABEL: Record<string, string> = {
  ok: '成功',
  failed: '失败',
  dry_run: '预演',
  running: '执行中',
  queued: '排队中',
  skipped: '已跳过',
  cancelled: '已中止',
  interrupted: '已中断',
  invalid_cron: 'cron 失效',
}

export function statusLabel(status: string | null | undefined): string {
  if (status == null || status === '') return '未知'
  return STATUS_LABEL[status] || String(status)
}

export function reportOf(run: RunRecord | null | undefined): RunStep[] {
  return run && Array.isArray(run.report) ? run.report : []
}

/* ---------------- 执行记录列表（F-08b） ---------------- */

export interface RunsResponse {
  items?: RunRecord[]
}

export type RunResultFilter = 'all' | 'ok' | 'failed' | 'dry_run' | 'skipped'

export const RUN_RESULT_FILTERS: Array<{ id: RunResultFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'ok', label: '成功' },
  { id: 'failed', label: '失败' },
  { id: 'dry_run', label: '预演' },
  { id: 'skipped', label: '已跳过' },
]

/** 结果筛选只在已取回的前端页内生效（与 v1 相同，不额外请求）。 */
export function filterRuns(
  items: RunRecord[] | null | undefined,
  filter: RunResultFilter,
): RunRecord[] {
  const list = Array.isArray(items) ? items : []
  if (!filter || filter === 'all') return list
  return list.filter((run) => run.status === filter)
}

/** 排队/执行中的记录：详情页据此决定是否订阅事件流。 */
export function isActiveRun(run: RunRecord | null | undefined): boolean {
  return run?.status === 'queued' || run?.status === 'running'
}

/** 已结束的耗时（毫秒）；没有结束时间返回 null。 */
export function runElapsedMs(run: RunRecord | null | undefined): number | null {
  if (!run) return null
  const started = Number(run.started_at)
  const finished = Number(run.finished_at)
  if (!Number.isFinite(started) || !Number.isFinite(finished) || finished < started) return null
  return Math.max(0, Math.round((finished - started) * 1000))
}

/** 可确认的终态（后端 ack_run 接受 interrupted / failed / cancelled）。 */
export function canAckRun(run: RunRecord | null | undefined): boolean {
  if (!run || run.acked_at != null) return false
  return run.status === 'failed' || run.status === 'interrupted' || run.status === 'cancelled'
}

/** 可中止的运行：排队/执行中，且不是预演（后端明确拒绝中止预演）。 */
export function canCancelRun(run: RunRecord | null | undefined): boolean {
  return isActiveRun(run) && !run?.dry_run
}

/**
 * 失败步骤名 + 原因。toast 与对话框的错误区都用这一份。 */
export function failureText(run: RunRecord | null | undefined): string {
  const failed = reportOf(run).find((step) => step && step.status === 'failed')
  if (failed) {
    const name = failed.name || failed.id || '步骤'
    const reason = failed.error || failed.text || '失败'
    return name + '：' + reason
  }
  return '执行结果为 ' + statusLabel(run && run.status)
}

/* ---------------- C2c：compose on-disk 复检失败的修复提示 ---------------- */

export interface ComposeRepairHint {
  /** 需要人手动修复的说明（本次没有执行 docker）。 */
  text: string
  /** 可跳到文件页的目录：有 params.file 时取它的父目录，否则 null。 */
  dir: string | null
}

/** 与后端 `zaobot_playbook::on_disk::REJECT_PREFIX` 保持一致。 */
const COMPOSE_REJECT_PREFIX = 'compose 内容复检未通过'

/**
 * 报告里出现 on-disk 内容复检拒绝时给出修复提示。
 *
 * 判据是「步骤 failed / rollback_failed + 动作是 compose_up / compose_pull /
 * app_start + error 以前缀开头」。这不是登录再认证问题，页面不应该弹密码框：
 * 需要人去改盘上的 compose（或 .env），或用 compose_apply / app_deploy 重新部署。
 */
export function composeRepairHint(run: RunRecord | null | undefined): ComposeRepairHint | null {
  const rejected = reportOf(run).find((step) => {
    if (!step || (step.status !== 'failed' && step.status !== 'rollback_failed')) return false
    if (step.action !== 'compose_up' && step.action !== 'compose_pull' && step.action !== 'app_start') {
      return false
    }
    return typeof step.error === 'string' && step.error.startsWith(COMPOSE_REJECT_PREFIX)
  })
  if (!rejected) return null

  const rawFile = run?.params && typeof run.params.file === 'string' ? run.params.file : null
  const slash = rawFile ? rawFile.lastIndexOf('/') : -1
  const hosted =
    typeof run?.playbook_id === 'string' && run.playbook_id.startsWith('compose_host_')
  return {
    text: hosted
      ? '需要手动修复：compose 内容复检未通过，本次未执行 docker。' +
        '请修改这个外部项目的 compose 文件（或 .env）后重试；面板不会移动或改写它。'
      : '需要手动修复：compose 内容复检未通过，本次未执行 docker。' +
        '请修改 compose 文件（或 .env）后重试，或用 compose_apply 重新部署。',
    dir: rawFile && slash > 0 ? rawFile.slice(0, slash) : null,
  }
}

/**
 * 执行参数规范化。后端 RunReq.params 是 BTreeMap<String, String>：
 * 字符串原样；数字/布尔 String(v)；null/undefined 丢弃；数组/对象抛 TypeError。
 * 返回新对象，不修改入参。
 */
export function normalizeParams(params: Record<string, unknown> | null | undefined): Record<string, string> {
  if (params == null) return {}
  if (typeof params !== 'object' || Array.isArray(params)) {
    throw new TypeError('执行参数必须是对象')
  }
  const out: Record<string, string> = {}
  for (const key of Object.keys(params)) {
    const value = params[key]
    if (value == null) continue
    const type = typeof value
    if (type === 'string') {
      out[key] = value as string
    } else if (type === 'number' || type === 'boolean') {
      out[key] = String(value)
    } else {
      throw new TypeError('执行参数只接受标量：' + key)
    }
  }
  return out
}

/**
 * 执行接口的默认超时。playbook 是同步执行，备份/ACME/站点应用这类长剧本
 * 可能跑 300–1200 秒；api 的默认 30 秒会让长剧本假失败（前端 abort，后端继续）。
 * 页面可用 timeoutMs 覆盖（0 表示不设上限）。
 */
export const DEFAULT_RUN_TIMEOUT_MS = 300_000

/** detach 只等服务端返回 queued/running 记录，不需要等剧本跑完。 */
export const DETACH_RUN_TIMEOUT_MS = 15_000

/**
 * 后端单步 timeout_secs 超过默认值（5 分钟）的内置剧本。
 * 与 `crates/playbook/playbooks/*.yaml` 对齐：app_* 600–900s、image_pull 600s、
 * site_backup 600s、site_restore 1200s、db_dump/db_restore 3600s、
 * compose_* 600s、runtime_* 900s。
 *
 * 这些剧本走同步执行时，未显式传 timeoutMs 的调用方不能沿用 5 分钟默认值，
 * 否则后端还在跑、客户端先 abort，用户看到假失败。统一用 0（不设客户端上限），
 * 与 `/env`、文件长操作的做法一致。
 */
export const LONG_RUN_PLAYBOOKS: ReadonlySet<string> = new Set([
  'app_deploy',
  'app_destroy',
  'app_start',
  'app_stop',
  'backup_dir',
  'image_pull',
  /* docker_cleanup 的单步 timeout_secs 也是 600s，容器清理对话框同步调用且没传
   * timeoutMs。虽不在最初点名清单里，但属于同一类假失败，一并纳入。 */
  'docker_cleanup',
  'site_backup',
  'site_restore',
  'db_dump',
  'db_restore',
  'compose_apply',
  'compose_up',
  'compose_down',
  'compose_pull',
  'compose_host_up',
  'compose_host_down',
  'compose_host_pull',
  'runtime_docker',
  'runtime_php',
  'runtime_node',
  'runtime_nginx',
  /* ADR-043：apt-get / phpenmod 步骤可能等待包管理器与 dpkg 锁，单步 timeout_secs
   * 同样超过默认 5 分钟；扩展页签统一传 timeoutMs: 0，这里再兜底一次。 */
  'php_extension',
])

/** 显式 timeoutMs 优先；长剧本不设客户端上限；其余用默认值。 */
function runRequestTimeoutMs(id: string, explicit: number | undefined): number {
  if (explicit != null) return explicit
  return LONG_RUN_PLAYBOOKS.has(id) ? 0 : DEFAULT_RUN_TIMEOUT_MS
}

/* ---------------- 当前密码再认证（C2b） ---------------- */

export interface ReauthPromptOptions {
  title?: string
  description?: string
  /** 第二次及以后弹出时给出的错误（例如「当前密码不正确」）。 */
  error?: string
}

/** 全局密码框的注入接口：返回当前密码，用户取消时返回 null。 */
export interface ReauthPrompt {
  ask: (options?: ReauthPromptOptions) => Promise<string | null>
}

/** 用户在再认证框里取消。页面现有错误区直接显示 message。 */
export class ReauthCancelled extends Error {
  readonly cancelled = true
  constructor() {
    super('已取消：需要当前密码')
    this.name = 'ReauthCancelled'
  }
}

export function isReauthCancelled(error: unknown): error is ReauthCancelled {
  return error instanceof ReauthCancelled
}

export function createRuns({ api, reauth }: { api: Api; reauth?: ReauthPrompt }) {
  if (!api) throw new TypeError('createRuns 需要 api')

  interface ExecuteOptions {
    dry?: boolean
    /**
     * true 时请求体带 `detach: true`：服务端立刻返回 202 + queued/running 记录，
     * 客户端随后用 `/runs/{id}/events` 订阅进度（ADR-014）。预演永远同步。
     */
    detach?: boolean
    /** 覆盖默认的长操作超时；0 表示不设上限。 */
    timeoutMs?: number
    /** 显式提供的当前密码（通用对话框/待批准抽屉）。只进请求 body。 */
    password?: string
    /**
     * 键入确认：`confirm_only` 剧本的真实执行必须逐字等于对象名。
     * 只进请求 body，预演忽略（服务端同语义）。
     */
    confirm?: string
  }

  /**
   * 执行一次真实/预演请求。有显式密码时只发一次并把错误交给调用方；
   * 没有密码且收到 400 reauth_required（非预演）时，走全局密码框兜底：
   * 弹一次、带密码重试；reauth_failed 可继续重试；取消抛 ReauthCancelled。
   */
  async function execute(
    id: string,
    params?: Record<string, unknown>,
    { dry = false, detach = false, timeoutMs, password, confirm }: ExecuteOptions = {},
  ): Promise<RunRecord | null> {
    const baseBody: Record<string, unknown> = { params: normalizeParams(params), dry_run: Boolean(dry) }
    // 预演永远同步；只有真实执行才允许 detach（ADR-014）。
    if (detach && !dry) baseBody.detach = true
    // 键入确认只对真实执行有意义；预演忽略，与服务端同一语义。
    if (confirm !== undefined && !dry) baseBody.confirm = confirm
    const post = async (current?: string) => {
      const body = current === undefined ? baseBody : { ...baseBody, password: current }
      const data = await api.post<{ run?: RunRecord } | RunRecord>(
        '/playbooks/' + encodeURIComponent(id) + '/run',
        body,
        { timeoutMs: runRequestTimeoutMs(id, timeoutMs) },
      )
      if (data && typeof data === 'object' && 'run' in data) return (data as { run?: RunRecord }).run ?? null
      return data as RunRecord
    }

    /* 显式密码：调用方自己负责提示与错误展示（对话框/抽屉），不弹中央兜底。
     * 预演一律忽略密码（即使调用方误传）。 */
    if (password !== undefined && !dry) return post(password)

    try {
      return await post()
    } catch (error) {
      /* 预演永不需要密码；非 reauth 错误原样抛出。 */
      if (dry || !reauth || !isApiErrorCode(error, 'reauth_required')) throw error
    }

    let promptError: string | undefined
    for (;;) {
      const next = await reauth.ask({
        title: '需要当前密码',
        description: '「' + id + '」是危险操作，执行前需要重新验证当前密码。密码只用于本次请求。',
        error: promptError,
      })
      if (next == null || next === '') throw new ReauthCancelled()
      try {
        return await post(next)
      } catch (error) {
        if (!isApiErrorCode(error, 'reauth_failed')) throw error
        promptError = '当前密码不正确'
      }
    }
  }

  /**
   * 预演 → 执行两步。onStage 在真正发起每一步之前触发，界面据此显示
   * 「预演中…」/「预演通过，执行中…」；预演失败不会改动系统。
   * password 只用于第二个（真实执行）请求，预演永远不带密码。
   */
  async function dryThenRun(
    id: string,
    params?: Record<string, unknown>,
    { onStage, timeoutMs, password }: {
      onStage?: (stage: 'dry' | 'run') => void
      timeoutMs?: number
      password?: string
    } = {},
  ): Promise<RunResult> {
    onStage?.('dry')
    const dryRun = await execute(id, params, { dry: true, timeoutMs })
    if (!dryRun || dryRun.status !== 'dry_run') {
      return { ok: false, stage: 'dry', run: dryRun }
    }
    onStage?.('run')
    const run = await execute(id, params, { dry: false, timeoutMs, password })
    return { ok: Boolean(run && run.status === 'ok'), stage: 'run', run }
  }

  async function runDirect(
    id: string,
    params?: Record<string, unknown>,
    { timeoutMs, confirm }: { timeoutMs?: number; confirm?: string } = {},
  ): Promise<RunResult> {
    const run = await execute(id, params, { dry: false, timeoutMs, confirm })
    return { ok: Boolean(run && run.status === 'ok'), stage: 'run', run }
  }

  /**
   * 真实执行的异步入口：`detach: true` 让服务端立刻返回 queued/running 记录，
   * 调用方拿着 `run.id` 订阅 `/runs/{id}/events`（ADR-014：新前端对真实执行一律走这里）。
   * 返回值可能是 queued、running，也可能是秒回剧本的终态。
   */
  async function runDetached(
    id: string,
    params?: Record<string, unknown>,
    { timeoutMs }: { timeoutMs?: number } = {},
  ): Promise<RunRecord | null> {
    return execute(id, params, { dry: false, detach: true, timeoutMs: timeoutMs ?? DETACH_RUN_TIMEOUT_MS })
  }

  async function get(id: string): Promise<RunRecord | null> {
    const data = await api.get<{ run?: RunRecord } | RunRecord>('/runs/' + encodeURIComponent(id))
    if (data && typeof data === 'object' && 'run' in data) return (data as { run?: RunRecord }).run ?? null
    return data as RunRecord
  }

  return { execute, dryThenRun, runDirect, runDetached, failureText, statusLabel, get }
}

export type Runs = ReturnType<typeof createRuns>