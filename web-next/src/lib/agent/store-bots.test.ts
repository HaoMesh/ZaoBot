import { beforeEach, describe, expect, it } from 'vitest'
import { ApiError } from '@/lib/api'
import { createAgentStore } from './store'
import { liveSse, makeFakeAgentApi, memoryStorage, sseResponse, type FakeHandler } from '@/test/agent-fixtures'
import { bot_default_1, bot_site } from '@/test/bot-fixtures'

async function tick() {
  await new Promise((resolve) => setTimeout(resolve, 0))
  await new Promise((resolve) => setTimeout(resolve, 0))
}

function setup(handlers: Record<string, FakeHandler | unknown> = {}, streams: Array<{ response: Response } | Response | Error> = []) {
  const responses = streams.map((entry) => entry instanceof Response || entry instanceof Error ? entry : entry.response)
  const fake = makeFakeAgentApi({ handlers, streams: responses })
  const store = createAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
  return { store, fake }
}

beforeEach(() => {
  // Each store is isolated; no module state in this file.
})

describe('Bot-scoped Bot store', () => {
  it('loads default Bot and old sessions; query is scoped to Bot', async () => {
    const { store, fake } = setup({
      '/bot/sessions': { items: [{ id: 's_a', bot_id: bot_default_1.id, title: 'A', updated_at: 1 }] },
    })
    expect((await store.loadBots())?.id).toBe(bot_default_1.id)
    await store.loadSessions()
    expect(store.get().sessions.items.map((item) => item.id)).toEqual(['s_a'])
    expect(fake.calls.find((call) => call.path === '/bot/sessions')).toMatchObject({ options: { query: { bot_id: bot_default_1.id, limit: 50 } } })
  })

  it('restores ?bot selection and creates Bot-scoped sessions on first send', async () => {
    const response = sseResponse([{ type: 'session', id: 's_b', bot_id: bot_site.id, chat_id: 'c_b', title: '新 B' }, { type: 'done', content: 'ok', stop: 'completed' }])
    const { store, fake } = setup({}, [response])
    expect((await store.loadBots(bot_site.id))?.id).toBe(bot_site.id)
    expect(store.get().bots.currentBotId).toBe(bot_site.id)
    expect(await store.send('检查网站')).toBe(true)
    expect(fake.calls.find((call) => call.method === 'STREAM')?.body).toMatchObject({ bot_id: bot_site.id, message: '检查网站' })
    expect(store.get().sessions.items[0]).toMatchObject({ id: 's_b', bot_id: bot_site.id })
  })

  it('A/B session lists are isolated and switching clears previous chat', async () => {
    const { store } = setup({
      '/bot/sessions/s_a': { item: { id: 's_a', bot_id: bot_default_1.id }, messages: [{ role: 'user', content: 'A only' }] },
      '/bot/sessions/s_b': { item: { id: 's_b', bot_id: bot_site.id }, messages: [{ role: 'user', content: 'B only' }] },
    })
    await store.loadBots(bot_default_1.id)
    expect(await store.openSession('s_a')).toBe(true)
    expect(store.get().chat.items[0]).toMatchObject({ text: 'A only' })
    expect(await store.selectBot(bot_site.id)).toBe(true)
    expect(store.get().chat.sessionId).toBeNull()
    expect(store.get().chat.items).toEqual([])
    expect(await store.openSession('s_b')).toBe(true)
    expect(store.get().chat.items[0]).toMatchObject({ text: 'B only' })
  })

  it('cross-Bot mismatch never falls back and does not replace current chat', async () => {
    let streams = 0
    const { store } = setup({
      '/bot/sessions/s_a': { item: { id: 's_a', bot_id: bot_default_1.id }, messages: [{ role: 'user', content: 'A only' }] },
    })
    await store.loadBots(bot_default_1.id)
    await store.openSession('s_a')
    const fake = makeFakeAgentApi({ handlers: {}, streams: [new ApiError({ kind: 'http', status: 404, code: 'bot_mismatch', message: 'mismatch' })] })
    const isolated = createAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
    await isolated.loadBots(bot_site.id)
    isolated.setPermission('read')
    // Put an A session in B chat to reproduce a forged/stale id.
    isolated.openSession = async () => true
    expect(await isolated.send('续聊 A')).toBe(false)
    streams += fake.calls.filter((call) => call.method === 'STREAM').length
    expect(streams).toBe(1)
    expect(isolated.get().chat.sessionId).toBeNull()
    expect(isolated.get().bots.currentBotId).toBe(bot_site.id)
  })

  it('busy switch refuses without changing Bot and cannot receive late events', async () => {
    const live = liveSse()
    const { store } = setup({}, [live.response])
    await store.loadBots(bot_default_1.id)
    const pending = store.send('忙')
    await tick()
    live.push({ type: 'session', id: 's_a', bot_id: bot_default_1.id, chat_id: 'c_a', title: '忙' })
    expect(await store.selectBot(bot_site.id)).toBe(false)
    expect(store.get().bots.currentBotId).toBe(bot_default_1.id)
    expect(store.get().bots.error).toContain('对话进行中')
    live.push({ type: 'delta', text: '只到 A' })
    live.push({ type: 'done', content: '只到 A', stop: 'completed' })
    live.end()
    expect(await pending).toBe(true)
    expect(store.get().chat.botId).toBe(bot_default_1.id)
    expect(store.get().chat.history.at(-1)?.content).toBe('只到 A')
  })

  it('duplicate in-flight loads with the same preference still become ready', async () => {
    const { store } = setup()
    const [first, second] = await Promise.all([store.loadBots(), store.loadBots()])
    expect(first?.id).toBe(bot_default_1.id)
    expect(second?.id).toBe(bot_default_1.id)
    expect(store.get().bots.status).toBe('ready')
    expect(store.get().bots.currentBotId).toBe(bot_default_1.id)
  })

  it('newer URL Bot preference wins over an older in-flight list load', async () => {
    let release!: (value: { items: typeof bot_default_1[] }) => void
    const pendingList = new Promise<{ items: typeof bot_default_1[] }>((resolve) => { release = resolve })
    const { store } = setup({ '/bots': () => pendingList })
    const first = store.loadBots()
    const second = store.loadBots(bot_site.id)
    release({ items: [bot_default_1, bot_site] })
    expect((await first)?.id).toBe(bot_site.id)
    expect((await second)?.id).toBe(bot_site.id)
    expect(store.get().bots.currentBotId).toBe(bot_site.id)
  })

  it('busy refresh never clears A chat or changes current Bot to B', async () => {
    const live = liveSse()
    const { store } = setup({}, [live.response])
    await store.loadBots(bot_default_1.id)
    const pending = store.send('A busy')
    await tick()
    live.push({ type: 'session', id: 's_a', bot_id: bot_default_1.id, chat_id: 'c_a' })
    live.push({ type: 'delta', text: 'A partial' })
    await tick()
    const original = store.get().chat
    await store.refreshBots()
    expect(store.get().bots.currentBotId).toBe(bot_default_1.id)
    expect(store.get().chat).toMatchObject({ botId: bot_default_1.id, busy: true, sessionId: original.sessionId, items: original.items })
    expect(store.get().chat.busy).toBe(true)
    live.push({ type: 'done', content: 'A partial', stop: 'completed' })
    live.end()
    await pending
  })

  it('busy refresh preserves a live A conversation when A disappears', async () => {
    const live = liveSse()
    const { store, fake } = setup({}, [live.response])
    await store.loadBots(bot_default_1.id)
    const pending = store.send('A busy')
    await tick()
    live.push({ type: 'session', id: 's_a', bot_id: bot_default_1.id, chat_id: 'c_a' })
    live.push({ type: 'delta', text: 'A partial' })
    await tick()
    const original = store.get().chat
    fake.api.get = (async (path: string) => path === '/bots' ? { items: [bot_site] } : { items: [] }) as typeof fake.api.get
    await store.refreshBots()
    expect(store.get().bots.currentBotId).toBe(bot_default_1.id)
    expect(store.get().chat).toMatchObject({ botId: bot_default_1.id, busy: true, sessionId: original.sessionId, items: original.items })
    expect(store.get().chat.fallbackBotId).toBe(bot_site.id)
    live.push({ type: 'done', content: 'A partial', stop: 'completed' })
    live.end()
    await pending
    expect(store.get().bots.currentBotId).toBe(bot_site.id)
    expect(store.get().chat.botId).toBe(bot_site.id)
    expect(store.get().chat.sessionId).toBeNull()
    expect(store.get().chat.busy).toBe(false)
    expect(store.get().chat.tone).toBe('warn')
    expect(store.get().bots.error).toContain('原 Bot 已不可用')
    expect(store.get().bots.error).toContain('已切换到')
    const previousStreams = fake.calls.filter((call) => call.method === 'STREAM').length
    expect(previousStreams).toBe(1)
    const next = sseResponse([{ type: 'session', id: 's_next', bot_id: bot_site.id, chat_id: 'c_next' }, { type: 'done', content: 'B answer', stop: 'completed' }])
    fake.queueStream(next)
    expect(await store.send('继续')).toBe(true)
    expect(fake.calls.filter((call) => call.method === 'STREAM').at(-1)?.body).toMatchObject({ bot_id: bot_site.id })
    expect(fake.calls.filter((call) => call.method === 'STREAM').at(-1)?.body).not.toMatchObject({ session_id: 's_a' })
  })

  it('missing Bot without a fallback stays read-only after the round', async () => {
    const live = liveSse()
    const { store, fake } = setup({}, [live.response])
    await store.loadBots(bot_default_1.id)
    const pending = store.send('A busy')
    await tick()
    live.push({ type: 'session', id: 's_a', bot_id: bot_default_1.id, chat_id: 'c_a' })
    fake.api.get = (async (path: string) => path === '/bots' ? { items: [] } : { items: [] }) as typeof fake.api.get
    await store.refreshBots()
    expect(store.get().chat.fallbackBotId).toBeNull()
    live.push({ type: 'done', content: 'A final', stop: 'completed' })
    live.end()
    await pending
    expect(store.get().bots.currentBotId).toBe(bot_default_1.id)
    expect(store.get().chat.busy).toBe(false)
    const streams = fake.calls.filter((call) => call.method === 'STREAM').length
    expect(await store.send('不能使用失效 A')).toBe(false)
    expect(fake.calls.filter((call) => call.method === 'STREAM')).toHaveLength(streams)
    expect(store.get().bots.error).toContain('当前 Bot 已不可用')
  })

  it('loading session refresh does not invalidate the in-flight list response', async () => {
    let release!: (value: { items: Array<{ id: string; bot_id: string; title: string; updated_at: number }> }) => void
    const pending = new Promise<{ items: Array<{ id: string; bot_id: string; title: string; updated_at: number }> }>((resolve) => { release = resolve })
    const { store, fake } = setup({ '/bot/sessions': () => pending })
    await store.loadBots(bot_default_1.id)
    const first = store.loadSessions()
    await store.loadSessions()
    release({ items: [{ id: 's_live', bot_id: bot_default_1.id, title: 'live', updated_at: 1 }] })
    await first
    expect(store.get().sessions.status).toBe('ready')
    expect(store.get().sessions.items.map((item) => item.id)).toEqual(['s_live'])
    expect(fake.calls.filter((call) => call.path === '/bot/sessions')).toHaveLength(1)
  })

  it('会话过期 404 仍保持当前 Bot 并重发 bot_id', async () => {
    const first = sseResponse([{ type: 'session', id: 's_old', bot_id: bot_default_1.id, chat_id: 'c_1', title: 'old' }, { type: 'done', content: 'one', stop: 'completed' }])
    const fallback = sseResponse([{ type: 'done', content: 'retry', stop: 'completed' }])
    const { store, fake } = setup({}, [first, new ApiError({ kind: 'http', status: 404, code: 'not_found', message: 'gone' }), fallback])
    await store.loadBots(bot_default_1.id)
    await store.send('one')
    expect(await store.send('two')).toBe(true)
    const bodies = fake.calls.filter((call) => call.method === 'STREAM').map((call) => call.body as { bot_id?: string })
    expect(bodies[2].bot_id).toBe(bot_default_1.id)
    expect(store.get().bots.currentBotId).toBe(bot_default_1.id)
  })

  it('cancel and delete include current Bot id; retry and continue preserve it', async () => {
    const live = liveSse()
    const retry = sseResponse([{ type: 'session', id: 's_a', bot_id: bot_default_1.id, chat_id: 'c_2' }, { type: 'done', content: 'ok', stop: 'completed' }])
    const { store, fake } = setup({}, [live, retry])
    await store.loadBots(bot_default_1.id)
    const pending = store.send('问')
    await tick()
    live.push({ type: 'session', id: 's_a', bot_id: bot_default_1.id, chat_id: 'c_1' })
    await store.cancel()
    expect(fake.calls.find((call) => call.path.endsWith('/cancel'))?.body).toEqual({ bot_id: bot_default_1.id })
    live.push({ type: 'failed', message: 'stop' })
    live.end()
    await pending
    await store.retry()
    expect(fake.calls.filter((call) => call.method === 'STREAM').at(-1)?.body).toMatchObject({ bot_id: bot_default_1.id, session_id: 's_a' })
    expect((await store.deleteSession('s_a')).ok).toBe(true)
    expect(fake.calls.find((call) => call.method === 'DELETE')?.options).toEqual({ query: { bot_id: bot_default_1.id } })
  })
})
