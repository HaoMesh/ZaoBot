/* F-08b 执行事件流：分帧、折叠、断线重连与 resync。 */

import { describe, expect, it } from 'vitest'
import {
  applyRunEvent,
  followRunEvents,
  readRunEvents,
  type RunEventPayload,
  type RunStreamState,
} from './run-events'
import type { RunRecord } from './runs'

const encoder = new TextEncoder()

function runFrame(event: unknown): string {
  return 'event: run\ndata: ' + JSON.stringify(event) + '\n\n'
}

function runResponse(events: unknown[], splitAt?: number): Response {
  const text = events.map(runFrame).join('')
  const chunks = splitAt && splitAt > 0 && splitAt < text.length
    ? [text.slice(0, splitAt), text.slice(splitAt)]
    : [text]
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(encoder.encode(chunk))
      controller.close()
    },
  })
  return new Response(stream, { headers: { 'content-type': 'text/event-stream' } })
}

function baseRun(overrides: Partial<RunRecord> = {}): RunRecord {
  return {
    id: 'r_1',
    playbook_id: 'probe',
    playbook_name: '只读探针',
    status: 'queued',
    dry_run: false,
    trigger: 'manual',
    username: 'admin',
    started_at: 1_000,
    finished_at: null,
    params: {},
    report: [],
    ...overrides,
  }
}

describe('运行事件分帧', () => {
  it('解析 event: run 的 JSON；跨 chunk 的帧能拼回', async () => {
    const response = runResponse([{ type: 'queued', ahead: 0 }, { type: 'started', steps: [] }], 17)
    const events: RunEventPayload[] = []
    await readRunEvents(response, (event) => {
      events.push(event)
    })
    expect(events.map((event) => event.type)).toEqual(['queued', 'started'])
  })

  it('其它事件名、坏 JSON 与非对象都跳过，不影响后续帧', async () => {
    const text =
      'event: agent\ndata: {"type":"nope"}\n\n' +
      'event: run\ndata: {bad}\n\n' +
      'event: run\ndata: [1,2]\n\n' +
      'event: run\ndata: {"type":"snapshot","run":{"id":"r_x"}}\n\n'
    const events: RunEventPayload[] = []
    await readRunEvents(new Response(text), (event) => {
      events.push(event)
    })
    expect(events.map((event) => event.type)).toEqual(['snapshot'])
  })

  it('回调返回 true 时停止读取（terminal 后不再处理后续帧）', async () => {
    const response = runResponse([
      { type: 'step_finished', index: 0, report: { id: 'a', status: 'ok' } },
      { type: 'finished', run: baseRun({ status: 'ok', finished_at: 1_100 }) },
      { type: 'snapshot', run: baseRun() },
    ])
    const events: RunEventPayload[] = []
    await readRunEvents(response, (event) => {
      events.push(event)
      return event.type === 'finished'
    })
    expect(events.map((event) => event.type)).toEqual(['step_finished', 'finished'])
  })

  it('没有 body 的响应按整段文本解析', async () => {
    const events: RunEventPayload[] = []
    await readRunEvents(new Response(runFrame({ type: 'snapshot', run: baseRun() })), (event) => {
      events.push(event)
    })
    expect(events).toHaveLength(1)
    expect(events[0].type).toBe('snapshot')
  })
})

describe('折叠为 RunRecord', () => {
  it('started → 整条轨排队；step_started → 执行中；step_finished → 结果进对应步', () => {
    const started = applyRunEvent(baseRun(), {
      type: 'started',
      steps: [
        { id: 'a', name: '第一步', action: 'dir_stat' },
        { id: 'b', name: '第二步', action: 'dir_stat' },
      ],
    })
    expect(started.terminal).toBe(false)
    expect(started.run?.status).toBe('running')
    expect(started.run?.report?.map((step) => step.status)).toEqual(['queued', 'queued'])

    const running = applyRunEvent(started.run!, { type: 'step_started', index: 0 })
    expect(running.run?.report?.[0].status).toBe('running')
    expect(running.run?.report?.[1].status).toBe('queued')

    const finished = applyRunEvent(running.run!, {
      type: 'step_finished',
      index: 0,
      report: { id: 'a', name: '第一步', status: 'ok', duration_ms: 5, text: '目录存在' },
    })
    expect(finished.run?.report?.[0]).toMatchObject({ status: 'ok', text: '目录存在' })
    expect(finished.run?.report?.[1].status).toBe('queued')
  })

  it('rollback_finished 追加到轨尾；finished 用完整 RunView 收口并返回 terminal', () => {
    const withRollback = applyRunEvent(baseRun({ report: [{ id: 'a', status: 'ok' }] }), {
      type: 'rollback_finished',
      report: { id: 'undo_a', status: 'rolled_back', name: '回滚 a' },
    })
    expect(withRollback.run?.report).toHaveLength(2)
    expect(withRollback.run?.report?.[1].status).toBe('rolled_back')

    const final = applyRunEvent(withRollback.run, {
      type: 'finished',
      run: baseRun({ status: 'ok', finished_at: 1_500, report: [{ id: 'a', status: 'ok' }] }),
    })
    expect(final.terminal).toBe(true)
    expect(final.run?.status).toBe('ok')
    expect(final.run?.finished_at).toBe(1_500)
  })

  it('queued 带 ahead 时只改状态；未知事件原样返回', () => {
    const queued = applyRunEvent(baseRun({ status: 'running' }), { type: 'queued', ahead: 2 })
    expect(queued.run?.status).toBe('queued')
    const same = applyRunEvent(queued.run, { type: 'something_else' })
    expect(same.run).toBe(queued.run)
    expect(same.terminal).toBe(false)
  })
})

describe('断线恢复', () => {
  it('流意外结束就重连，snapshot 后停止；状态依次 connecting/live/reconnecting/live/closed', async () => {
    const responses = [
      runResponse([{ type: 'queued' }, { type: 'started', steps: [{ id: 'a', action: 'dir_stat' }] }]),
      runResponse([{ type: 'snapshot', run: baseRun({ status: 'ok', finished_at: 1_200 }) }]),
    ]
    let calls = 0
    const states: RunStreamState[] = []
    const events: RunEventPayload[] = []
    await followRunEvents({
      openStream: async () => responses[calls++] ?? runResponse([]),
      retryDelayMs: 0,
      onState: (state) => states.push(state),
      onEvent: (event) => events.push(event),
    })
    expect(calls).toBe(2)
    expect(states).toEqual(['connecting', 'live', 'reconnecting', 'live', 'closed'])
    expect(events.map((event) => event.type)).toEqual(['queued', 'started', 'snapshot'])
  })

  it('resync 立即重连，不计入退避', async () => {
    const responses = [
      runResponse([{ type: 'resync' }]),
      runResponse([{ type: 'finished', run: baseRun({ status: 'ok', finished_at: 1_400 }) }]),
    ]
    let calls = 0
    const events: RunEventPayload[] = []
    await followRunEvents({
      openStream: async () => responses[calls++] ?? runResponse([]),
      retryDelayMs: 0,
      onEvent: (event) => events.push(event),
    })
    expect(calls).toBe(2)
    expect(events.map((event) => event.type)).toEqual(['resync', 'finished'])
  })

  it('连接错误交给 stream_error，下一次成功仍能收口', async () => {
    let calls = 0
    const events: RunEventPayload[] = []
    await followRunEvents({
      openStream: async () => {
        calls += 1
        if (calls === 1) throw new Error('network down')
        return runResponse([{ type: 'snapshot', run: baseRun({ status: 'ok' }) }])
      },
      retryDelayMs: 0,
      onEvent: (event) => events.push(event),
    })
    expect(calls).toBe(2)
    expect(events[0]).toMatchObject({ type: 'stream_error', error: 'network down' })
    expect(events[events.length - 1].type).toBe('snapshot')
  })

  it('abort 后不再重连', async () => {
    const controller = new AbortController()
    let calls = 0
    controller.abort()
    await followRunEvents({
      openStream: async () => {
        calls += 1
        return runResponse([{ type: 'queued' }])
      },
      signal: controller.signal,
      retryDelayMs: 0,
      onEvent: () => {},
    })
    expect(calls).toBe(0)
  })
})