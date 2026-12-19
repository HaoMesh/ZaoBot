/* Bot v2 测试夹具：假 API（记录 calls）、SSE Response、内存 storage。
 * 只被 *.test.ts(x) 使用，不进产品逻辑。 */

import type { Api } from '@/lib/api'
import type { AgentApi } from '@/lib/agent/store'
import { bot_default_1, bot_site, memory_a, memory_b } from './bot-fixtures'

export interface FakeCall {
  method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE' | 'RAW' | 'STREAM'
  path: string
  body?: unknown
  options?: unknown
}

export type FakeHandler = (call: FakeCall) => unknown

export interface FakeAgentApiOptions {
  handlers?: Record<string, FakeHandler | unknown>
  streams?: Array<Response | Error>
}

const encoder = new TextEncoder()

export function frame(event: unknown): string {
  return `event: agent\ndata: ${JSON.stringify(event)}\n\n`
}

/** 一整个 SSE 响应；events 按到达顺序。 */
export function sseResponse(events: unknown[], splitAt?: number[]): Response {
  const payload = events.map(frame).join('')
  const chunks = splitAt && splitAt.length ? splitText(payload, splitAt) : [payload]
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(encoder.encode(chunk))
      controller.close()
    },
  })
  return new Response(stream, { headers: { 'content-type': 'text/event-stream' } })
}

function splitText(text: string, indexes: number[]): string[] {
  const points = [...indexes, text.length].sort((a, b) => a - b)
  const chunks: string[] = []
  let start = 0
  for (const point of points) {
    if (point <= start) continue
    chunks.push(text.slice(start, point))
    start = point
  }
  return chunks
}

/** 可手动推事件的活 SSE。 */
export function liveSse() {
  let controller: ReadableStreamDefaultController<Uint8Array> | null = null
  const stream = new ReadableStream<Uint8Array>({
    start(next) {
      controller = next
    },
  })
  let closed = false
  return {
    response: new Response(stream, { headers: { 'content-type': 'text/event-stream' } }),
    push(event: unknown) {
      if (!closed) controller?.enqueue(encoder.encode(frame(event)))
    },
    pushRaw(text: string) {
      if (!closed) controller?.enqueue(encoder.encode(text))
    },
    end() {
      if (!closed) {
        closed = true
        controller?.close()
      }
    },
  }
}

export function makeFakeAgentApi({ handlers = {}, streams = [] }: FakeAgentApiOptions = {}) {
  const calls: FakeCall[] = []
  const queue = [...streams]

  function resolve(call: FakeCall): unknown {
    const handler = handlers[call.path]
    if (typeof handler === 'function') return (handler as FakeHandler)(call)
    if (handler !== undefined) return handler
    if (call.path === '/providers') return { items: [{ id: 'p_main', name: '主模型', is_default: true }] }
    if (call.path === '/bots') return { items: [bot_default_1, bot_site] }
    if (call.path === '/bots/' + bot_default_1.id + '/memories') return { items: [memory_a] }
    if (call.path === '/bots/' + bot_site.id + '/memories') return { items: [memory_b] }
    if (call.path === '/bot/sessions') {
      const botId = (call.options as { query?: { bot_id?: string } } | undefined)?.query?.bot_id
      return { items: botId === 'bot_site' ? [{ id: 's_site', bot_id: 'bot_site', title: '网站会话', updated_at: 1 }] : [] }
    }
    if (call.path.startsWith('/bots/') && call.path.endsWith('/memories')) {
      const id = call.path.split('/')[2]
      const memory = id === 'bot_site' ? memory_b : memory_a
      if (call.method === 'DELETE') return { ok: true }
      if (call.method === 'POST') return { item: { ...memory, ...(call.body as object), id: 'mem_new' } }
      return { items: [memory] }
    }
    return {}
  }

  async function invoke(method: FakeCall['method'], path: string, body?: unknown, options?: unknown): Promise<unknown> {
    const call: FakeCall = { method, path, body, options }
    calls.push(call)
    const value = resolve(call)
    if (value instanceof Error) throw value
    return value
  }

  const api = {
    get: (path: string, options?: unknown) => invoke('GET', path, undefined, options),
    post: (path: string, body?: unknown, options?: unknown) => invoke('POST', path, body, options),
    put: (path: string, body?: unknown, options?: unknown) => invoke('PUT', path, body, options),
    del: (path: string, options?: unknown) => invoke('DELETE', path, undefined, options),
    patch: (path: string, body?: unknown, options?: unknown) => invoke('PATCH', path, body, options),
    raw: async (path: string, options?: { method?: string; body?: string; headers?: unknown }) => {
      const call: FakeCall = { method: 'RAW', path, body: options?.body ? JSON.parse(options.body) : undefined, options }
      calls.push(call)
      const value = handlers[path]
      if (value instanceof Error) throw value
      if (typeof value === 'function') {
        const result = (value as FakeHandler)(call)
        if (result instanceof Error) throw result
        return new Response(JSON.stringify(result), { status: 200 })
      }
      return new Response(JSON.stringify(value === undefined ? {} : value), { status: 200 })
    },
    stream: async (path: string, options?: { body?: unknown }) => {
      const call: FakeCall = { method: 'STREAM', path, body: options?.body, options }
      calls.push(call)
      const next = queue.shift()
      if (next === undefined) throw new Error('没有排队的 SSE 响应')
      if (next instanceof Error) throw next
      return next
    },
  }

  return {
    api: api as unknown as Api & AgentApi,
    calls,
    queueStream(response: Response | Error) {
      queue.push(response)
    },
  }
}

export function memoryStorage(initial: Record<string, string> = {}) {
  const data = new Map(Object.entries(initial))
  return {
    getItem(key: string) {
      return data.has(key) ? data.get(key)! : null
    },
    setItem(key: string, value: string) {
      data.set(key, String(value))
    },
    removeItem(key: string) {
      data.delete(key)
    },
    clear() {
      data.clear()
    },
    key(index: number) {
      return Array.from(data.keys())[index] ?? null
    },
    get length() {
      return data.size
    },
    dump() {
      return Object.fromEntries(data)
    },
  } satisfies Storage
}