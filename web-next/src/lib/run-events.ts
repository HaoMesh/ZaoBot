/* 执行记录事件流（F-08b）：GET /api/runs/{id}/events。
 *
 * 协议（routes_playbook.rs）：event 名固定是 `run`，data 是 JSON：
 *   queued / started / step_started / step_finished / rollback_finished /
 *   finished / snapshot / resync
 * 运行中先重放历史再跟随；已结束只回一条 snapshot 后关闭；客户端落后时
 * 发 resync 并关闭，重连即可重新重放。
 *
 * 这里只负责分帧、重连和把事件折叠成 RunRecord；不使用 EventSource（无法
 * 复用统一 API 错误与 401 处理），而是复用 api.stream + 已有的 SSE 分帧器。 */

import { createSseParser } from './agent/sse'
import type { RunRecord, RunStep } from './runs'

export interface RunEventPayload {
  type?: string
  [key: string]: unknown
}

type StopCallback = (event: RunEventPayload) => boolean | void

function parseRunEvent(frame: { event: string; data: string }): RunEventPayload | null {
  if (frame.event && frame.event !== 'run') return null
  try {
    const value: unknown = JSON.parse(frame.data)
    if (!value || typeof value !== 'object' || Array.isArray(value)) return null
    return value as RunEventPayload
  } catch {
    return null
  }
}

/**
 * 读一个运行事件流。回调返回 true 表示「到此为止」（terminal 或 resync），
 * 读取器会取消剩余 body，不再等待服务端关闭。响应没有 body 时按整段文本解析。
 */
export async function readRunEvents(
  response: Response,
  onEvent: StopCallback,
  { signal }: { signal?: AbortSignal } = {},
): Promise<void> {
  const parser = createSseParser()
  let stopped = false

  async function emit(frames: Array<{ event: string; data: string }>) {
    for (const frame of frames) {
      const event = parseRunEvent(frame)
      if (!event) continue
      if (onEvent(event) === true) {
        stopped = true
        return
      }
    }
  }

  if (!response.body || typeof response.body.getReader !== 'function') {
    const text = await response.text()
    await emit(parser.push(text))
    if (!stopped) await emit(parser.flush())
    return
  }

  const reader = response.body.getReader()
  const decoder = new TextDecoder('utf-8')
  try {
    for (;;) {
      if (stopped || signal?.aborted) return
      const { value, done } = await reader.read()
      if (done) break
      await emit(parser.push(decoder.decode(value, { stream: true })))
    }
    if (!stopped) {
      await emit(parser.push(decoder.decode()))
      await emit(parser.flush())
    }
  } catch (error) {
    if (signal?.aborted) return
    throw error
  } finally {
    if (stopped) {
      try {
        await reader.cancel()
      } catch {
        /* 已经关闭 */
      }
    }
    try {
      reader.releaseLock()
    } catch {
      /* ignore */
    }
  }
}

function runFromEvent(value: unknown): RunRecord | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  const record = value as RunRecord
  return record.id ? record : null
}

/** 把一个事件折叠进当前 RunRecord。terminal 只在 finished/snapshot 时为 true。 */
export function applyRunEvent(
  run: RunRecord | null,
  event: RunEventPayload,
): { run: RunRecord | null; terminal: boolean } {
  const type = event.type == null ? '' : String(event.type)

  if (type === 'snapshot' || type === 'finished') {
    const next = runFromEvent(event.run)
    return { run: next ?? run, terminal: true }
  }
  if (!run) return { run, terminal: false }

  if (type === 'queued') return { run: { ...run, status: 'queued' }, terminal: false }

  if (type === 'started') {
    const steps = Array.isArray(event.steps) ? (event.steps as RunStep[]) : []
    const report = steps.map((step) => ({ ...step, status: 'queued' }))
    return { run: { ...run, status: 'running', report }, terminal: false }
  }

  if (type === 'step_started') {
    const index = Number(event.index)
    const report = Array.isArray(run.report) ? run.report.map((step) => ({ ...step })) : []
    if (Number.isInteger(index) && index >= 0 && index < report.length) {
      report[index] = { ...report[index], status: 'running' }
    }
    return { run: { ...run, status: 'running', report }, terminal: false }
  }

  if (type === 'step_finished') {
    const index = Number(event.index)
    const incoming = event.report && typeof event.report === 'object'
      ? (event.report as RunStep)
      : null
    const report = Array.isArray(run.report) ? run.report.map((step) => ({ ...step })) : []
    if (incoming && Number.isInteger(index) && index >= 0) {
      report[index] = incoming
    }
    return { run: { ...run, status: 'running', report }, terminal: false }
  }

  if (type === 'rollback_finished') {
    const incoming = event.report && typeof event.report === 'object'
      ? (event.report as RunStep)
      : null
    const report = incoming ? [...(Array.isArray(run.report) ? run.report : []), incoming] : run.report
    return { run: { ...run, report }, terminal: false }
  }

  return { run, terminal: false }
}

export type RunStreamState = 'connecting' | 'live' | 'reconnecting' | 'closed'

export interface FollowRunEventsOptions {
  openStream: () => Promise<Response>
  onEvent: (event: RunEventPayload) => void
  signal?: AbortSignal
  /** 重连退避基数；测试传 0 可立即重连。 */
  retryDelayMs?: number
  onState?: (state: RunStreamState) => void
}

function delay(ms: number): Promise<void> {
  if (ms <= 0) return Promise.resolve()
  return new Promise((resolve) => setTimeout(resolve, ms))
}

/**
 * 跟随一条运行直到 finished/snapshot 或 abort。
 * - 流意外结束（网络抖动、服务端重启）→ 退避重连；服务端会重放历史。
 * - resync → 立即重连（不计入退避次数）。
 * - 连接错误通过 `stream_error` 事件交给页面显示，不吞掉。
 */
export async function followRunEvents({
  openStream,
  onEvent,
  signal,
  retryDelayMs = 800,
  onState,
}: FollowRunEventsOptions): Promise<void> {
  let attempt = 0
  while (!signal?.aborted) {
    let terminal = false
    let resync = false
    if (attempt === 0) onState?.('connecting')
    try {
      const response = await openStream()
      onState?.('live')
      await readRunEvents(
        response,
        (event) => {
          if (event.type === 'finished' || event.type === 'snapshot') terminal = true
          if (event.type === 'resync') resync = true
          onEvent(event)
          return terminal || resync
        },
        { signal },
      )
    } catch (error) {
      if (signal?.aborted) return
      onEvent({
        type: 'stream_error',
        error: error instanceof Error ? error.message : String(error),
      })
    }
    if (signal?.aborted) return
    if (terminal) break
    attempt = resync ? 1 : attempt + 1
    onState?.('reconnecting')
    await delay(retryDelayMs * Math.min(attempt, 5))
  }
  onState?.('closed')
}