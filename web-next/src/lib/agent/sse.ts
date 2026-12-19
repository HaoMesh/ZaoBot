/* Bot SSE 解析：POST /api/bot/chat 的响应是 `event: agent` + JSON data。
 *
 * 为什么不用 EventSource：它只能 GET，带不了消息体。请求层用 fetch + 手工分帧
 * （v1 `js/lib/sse.js` 的同一套规则）：帧以空行分隔，一个帧里可以有多行 data，
 * 拼起来再 JSON.parse；坏 JSON 跳过而不中断整条流。多字节字符可能被切在两个
 * chunk 之间，因此 TextDecoder 必须开 stream 模式。
 */

export interface SseFrame {
  event: string
  data: string
}

export interface AgentEvent {
  type: string
  [key: string]: unknown
}

function parseFrame(frame: string): SseFrame | null {
  let event = 'message'
  const data: string[] = []
  for (const rawLine of frame.split(/\r\n|\n|\r/)) {
    if (!rawLine || rawLine.startsWith(':')) continue
    const colon = rawLine.indexOf(':')
    const field = colon === -1 ? rawLine : rawLine.slice(0, colon)
    let value = colon === -1 ? '' : rawLine.slice(colon + 1)
    if (value.startsWith(' ')) value = value.slice(1)
    if (field === 'event') event = value
    else if (field === 'data') data.push(value)
  }
  if (!data.length) return null
  return { event, data: data.join('\n') }
}

/** 增量分帧器：每次 push 返回本次能完整解析的帧，残帧留在缓冲里。 */
export function createSseParser() {
  let buffer = ''

  function drain(): SseFrame[] {
    const frames: SseFrame[] = []
    for (;;) {
      const lf = buffer.indexOf('\n\n')
      const crlf = buffer.indexOf('\r\n\r\n')
      let index = -1
      let skip = 0
      if (lf !== -1 && (crlf === -1 || lf < crlf)) {
        index = lf
        skip = 2
      } else if (crlf !== -1) {
        index = crlf
        skip = 4
      }
      if (index === -1) break
      const raw = buffer.slice(0, index)
      buffer = buffer.slice(index + skip)
      const frame = parseFrame(raw)
      if (frame) frames.push(frame)
    }
    return frames
  }

  return {
    push(text: string): SseFrame[] {
      buffer += text
      return drain()
    },
    flush(): SseFrame[] {
      const rest = buffer
      buffer = ''
      if (!rest.trim()) return []
      const frame = parseFrame(rest)
      return frame ? [frame] : []
    },
  }
}

/** 只接受 `agent`（或没有 event 字段）的帧；其余事件类型留给别处。 */
export function parseAgentEvent(frame: SseFrame): AgentEvent | null {
  if (frame.event && frame.event !== 'agent') return null
  try {
    const value: unknown = JSON.parse(frame.data)
    return value && typeof value === 'object' && !Array.isArray(value) ? (value as AgentEvent) : null
  } catch {
    return null
  }
}

/**
 * 读一个 SSE 响应。回调可以 async（每帧 awaited，保证事件顺序）。
 * 响应没有 body（测试夹具或极简实现）时退化成一整块文本解析。
 */
export async function readAgentStream(
  response: Response,
  onEvent: (event: AgentEvent) => void | Promise<void>,
  { signal }: { signal?: AbortSignal } = {},
): Promise<void> {
  const parser = createSseParser()
  const emit = async (frames: SseFrame[]) => {
    for (const frame of frames) {
      const event = parseAgentEvent(frame)
      if (event) await onEvent(event)
    }
  }

  if (!response.body || typeof response.body.getReader !== 'function') {
    const text = await response.text()
    await emit(parser.push(text))
    await emit(parser.flush())
    return
  }

  const reader = response.body.getReader()
  const decoder = new TextDecoder('utf-8')
  try {
    for (;;) {
      if (signal?.aborted) {
        try {
          await reader.cancel()
        } catch {
          /* 已经关闭 */
        }
        return
      }
      const { value, done } = await reader.read()
      if (done) break
      await emit(parser.push(decoder.decode(value, { stream: true })))
    }
    await emit(parser.push(decoder.decode()))
    await emit(parser.flush())
  } catch (error) {
    if (signal?.aborted) return
    throw error
  } finally {
    try {
      reader.releaseLock()
    } catch {
      /* ignore */
    }
  }
}

/** 非 SSE 响应（代理返回 JSON 或极简实现）按 JSON 读成一条最终回答。 */
export interface NonStreamAnswer {
  content: string
  stop: string
}

export async function readNonStreamAnswer(response: Response): Promise<NonStreamAnswer> {
  const text = await response.text()
  if (!text.trim()) return { content: '', stop: 'completed' }
  let data: unknown
  try {
    data = JSON.parse(text)
  } catch {
    return { content: text, stop: 'completed' }
  }
  if (data && typeof data === 'object') {
    const record = data as Record<string, unknown>
    if (typeof record.error === 'string') throw new Error(record.error)
    const message = record.message
    const content =
      typeof record.content === 'string'
        ? record.content
        : message && typeof message === 'object' && typeof (message as Record<string, unknown>).content === 'string'
          ? String((message as Record<string, unknown>).content)
          : ''
    return { content, stop: typeof record.stop === 'string' ? record.stop : 'completed' }
  }
  return { content: text, stop: 'completed' }
}