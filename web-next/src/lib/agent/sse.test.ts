import { describe, expect, it } from 'vitest'
import {
  createSseParser,
  parseAgentEvent,
  readAgentStream,
  readNonStreamAnswer,
} from './sse'
import { sseResponse } from '@/test/agent-fixtures'

describe('SSE 分帧', () => {
  it('解析 event 与单行 data', () => {
    const parser = createSseParser()
    expect(parser.push('event: agent\ndata: {"type":"delta","text":"你"}\n\n')).toEqual([
      { event: 'agent', data: '{"type":"delta","text":"你"}' },
    ])
  })

  it('一次 push 返回多个帧', () => {
    const parser = createSseParser()
    const frames = parser.push('event: agent\ndata: {"type":"delta","text":"一"}\n\nevent: agent\ndata: {"type":"delta","text":"二"}\n\n')
    expect(frames.map((frame) => frame.data)).toEqual([
      '{"type":"delta","text":"一"}',
      '{"type":"delta","text":"二"}',
    ])
  })

  it('多行 data 用换行拼起来，data: 后的一个空格去掉', () => {
    const parser = createSseParser()
    const frames = parser.push('event: agent\ndata: {"type":"delta",\ndata: "text":"好"}\n\n')
    expect(frames).toHaveLength(1)
    expect(frames[0].data).toBe('{"type":"delta",\n"text":"好"}')
  })

  it('CRLF 分隔与注释行', () => {
    const parser = createSseParser()
    const frames = parser.push(': keep-alive\r\nevent: agent\r\ndata: {"type":"done"}\r\n\r\n')
    expect(frames).toEqual([{ event: 'agent', data: '{"type":"done"}' }])
  })

  it('被切开的帧留在缓冲里，下一块才解析', () => {
    const parser = createSseParser()
    expect(parser.push('event: agent\ndata: {"type":"del')).toEqual([])
    expect(parser.push('ta","text":"x"}\n\n')).toEqual([
      { event: 'agent', data: '{"type":"delta","text":"x"}' },
    ])
  })

  it('坏 JSON 跳过但不中断后续帧', () => {
    const parser = createSseParser()
    const frames = parser.push('event: agent\ndata: {bad}\n\nevent: agent\ndata: {"type":"done"}\n\n')
    expect(frames.map((item) => parseAgentEvent(item))).toEqual([null, { type: 'done' }])
  })

  it('非 agent 事件的帧被忽略', () => {
    expect(parseAgentEvent({ event: 'ping', data: '{"type":"delta"}' })).toBeNull()
  })
})

describe('读流', () => {
  it('跨 chunk 的多字节字符能拼回（TextDecoder stream 模式）', async () => {
    const text = 'event: agent\ndata: {"type":"delta","text":"磁盘"}\n\n'
    const bytes = new TextEncoder().encode(text)
    const cut = text.indexOf('磁')
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(bytes.slice(0, cut + 1))
        controller.enqueue(bytes.slice(cut + 1))
        controller.close()
      },
    })
    const response = new Response(stream)
    const events: unknown[] = []
    await readAgentStream(response, (event) => {
      events.push(event)
    })
    expect(events).toEqual([{ type: 'delta', text: '磁盘' }])
  })

  it('没有 body 的响应整段解析', async () => {
    const response = new Response('event: agent\ndata: {"type":"done","content":"好"}\n\n')
    const events: unknown[] = []
    await readAgentStream(response, (event) => {
      events.push(event)
    })
    expect(events).toEqual([{ type: 'done', content: '好' }])
  })

  it('把完整响应交给回调（顺序与到达一致）', async () => {
    const response = sseResponse([
      { type: 'delta', text: '甲' },
      { type: 'delta', text: '乙' },
      { type: 'done', content: '甲乙' },
    ])
    const types: string[] = []
    await readAgentStream(response, (event) => {
      types.push(String(event.type))
    })
    expect(types).toEqual(['delta', 'delta', 'done'])
  })
})

describe('非流式回退', () => {
  it('{content,stop} 当成一条最终回答', async () => {
    const answer = await readNonStreamAnswer(
      new Response(JSON.stringify({ content: '整段回答', stop: 'completed' }), {
        headers: { 'content-type': 'application/json' },
      }),
    )
    expect(answer).toEqual({ content: '整段回答', stop: 'completed' })
  })

  it('OpenAI 形状的 message.content 也认', async () => {
    const answer = await readNonStreamAnswer(
      new Response(JSON.stringify({ message: { content: '旧形状' } })),
    )
    expect(answer.content).toBe('旧形状')
    expect(answer.stop).toBe('completed')
  })

  it('200 的 {error} 抛错，纯文本按原文回答', async () => {
    await expect(readNonStreamAnswer(new Response(JSON.stringify({ error: '模型拒绝' })))).rejects.toThrow('模型拒绝')
    const plain = await readNonStreamAnswer(new Response('纯文本回答'))
    expect(plain.content).toBe('纯文本回答')
  })
})