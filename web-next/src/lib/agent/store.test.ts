/* Bot store 的协议/停止/重试/会话/上下文/断流语义。全部用假 API 与夹具 SSE。 */

import { beforeEach, describe, expect, it } from 'vitest'
import { ApiError } from '@/lib/api'
import { clearContextSelections, getContextSelections, setContextSelection } from '@/lib/context'
import {
  chatFromMessages,
  createAgentStore,
  groupSessions,
  initialChat,
  mergeRefs,
  normalizeRefs,
  sessionTitle,
  type AgentStore,
  type ChatApprovalItem,
} from './store'
import { liveSse, makeFakeAgentApi, memoryStorage, sseResponse, type FakeHandler } from '@/test/agent-fixtures'
import { bot_default_1 } from '@/test/bot-fixtures'

async function loadDefault(store: AgentStore) {
  await store.loadBots(bot_default_1.id)
}

function tick(times = 3): Promise<void> {
  return new Promise((resolve) => {
    let left = times
    const step = () => {
      left -= 1
      if (left <= 0) resolve()
      else setTimeout(step, 0)
    }
    setTimeout(step, 0)
  })
}

function makeStore(options: {
  streams?: Array<Response | Error>
  handlers?: Record<string, FakeHandler | unknown>
  storage?: Storage
  viewportWidth?: number
} = {}): { store: AgentStore; fake: ReturnType<typeof makeFakeAgentApi>; storage: ReturnType<typeof memoryStorage> } {
  const fake = makeFakeAgentApi({ streams: options.streams, handlers: options.handlers })
  const storage = (options.storage as ReturnType<typeof memoryStorage>) || memoryStorage()
  const store = createAgentStore({
    api: fake.api,
    storage,
    viewportWidth: options.viewportWidth ?? 1440,
    now: () => 1_800_000_000,
  })
  return { store, fake, storage }
}

beforeEach(() => {
  clearContextSelections()
})

describe('开关与宽度', () => {
  it('宽屏默认展开、窄屏默认收起；默认宽 380', () => {
    expect(makeStore({ viewportWidth: 1440 }).store.get().open).toBe(true)
    expect(makeStore({ viewportWidth: 800 }).store.get().open).toBe(false)
    expect(makeStore({ viewportWidth: 1000 }).store.get().width).toBe(380)
  })

  it('存储的开关优先于视口默认值', () => {
    const storage = memoryStorage({ 'dock.open': '0' })
    expect(makeStore({ storage, viewportWidth: 1440 }).store.get().open).toBe(false)
  })

  it('setOpen 写 dock.open；setWidth 夹在 280~480 并写入', () => {
    const { store, storage } = makeStore({ viewportWidth: 1440 })
    store.setOpen(false)
    expect(storage.dump()['dock.open']).toBe('0')
    expect(store.setWidth(999)).toBe(480)
    expect(store.setWidth(10)).toBe(280)
    expect(storage.dump()['dock.width']).toBe('280')
  })

  it('权限仅缺省为计划；已有合法值（含 bypass）原样保留且不写回', () => {
    const { store, storage } = makeStore()
    expect(store.get().permission).toBe('plan')
    expect(storage.dump()['agent.permission']).toBeUndefined()
    expect(store.setPermission('auto')).toBe('plan')
    expect(storage.dump()['agent.permission']).toBe('plan')
    expect(store.setPermission('nonsense')).toBe('plan')
    for (const permission of ['read', 'plan', 'bypass']) {
      storage.setItem('agent.permission', permission)
      const restored = makeStore({ storage }).store
      expect(restored.get().permission).toBe(permission)
      expect(storage.dump()['agent.permission']).toBe(permission)
    }
    expect(store.setPermission('bypass')).toBe('bypass')
    expect(storage.dump()['agent.permission']).toBe('bypass')
  })

  it('切页清空上下文；同一页不重复清', () => {
    const { store } = makeStore()
    store.setPage('网站')
    setContextSelection({ kind: 'site', id: 'a.com', label: '站点 a.com' })
    store.setPage('网站')
    expect(store.get().page).toBe('网站')
    expect(getContextSelections()).toHaveLength(1)
    store.setPage('监控')
    expect(store.get().page).toBe('监控')
    expect(getContextSelections()).toEqual([])
  })
})

describe('发送与事件', () => {
  it('首轮只发 message；session 帧写回 session/chat id 与会话列表', async () => {
    const live = liveSse()
    const { store, fake } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('看看磁盘')
    await tick()
    live.push({ type: 'session', id: 's_1', chat_id: 'c_1', title: '看看磁盘' })
    live.push({ type: 'delta', text: '根分区' })
    live.push({ type: 'delta', text: ' 82%。' })
    live.push({ type: 'done', content: '根分区 82%。', stop: 'completed' })
    live.end()
    expect(await pending).toBe(true)

    const body = fake.calls.find((call) => call.method === 'STREAM')!.body as Record<string, unknown>
    expect(Object.keys(body).sort()).toEqual(['bot_id', 'message', 'permission'])
    expect(body.permission).toBe('plan')
    const state = store.get()
    expect(state.chat.sessionId).toBe('s_1')
    expect(state.chat.chatId).toBeNull()
    expect(state.chat.foot).toBe('完成')
    expect(state.chat.busy).toBe(false)
    expect(state.chat.items.map((item) => item.kind)).toEqual(['user', 'assistant'])
    expect(state.chat.history.map((message) => message.role)).toEqual(['user', 'assistant'])
    expect(state.chat.history[1].content).toBe('根分区 82%。')
    expect(state.sessions.items[0]).toMatchObject({ id: 's_1', title: '看看磁盘' })
  })

  it('retry 帧显示退避提示，随后继续接收回答', async () => {
    const live = liveSse()
    const { store } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('重试一下')
    await tick()
    live.push({ type: 'session', id: 's_r', chat_id: 'c_r', title: '重试' })
    live.push({ type: 'retry', attempt: 1, max: 2, delay_ms: 800 })
    await tick()
    expect(store.get().chat.foot).toContain('1 秒后重试（1/2）')
    live.push({ type: 'delta', text: '恢复了' })
    live.push({ type: 'done', content: '恢复了', stop: 'completed' })
    live.end()
    await pending
    expect(store.get().chat.foot).toBe('完成')
  })

  it('fallback 帧显示切换提示，随后继续接收回答', async () => {
    const live = liveSse()
    const { store } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('切换一下')
    await tick()
    live.push({ type: 'session', id: 's_f', chat_id: 'c_f', title: '切换' })
    live.push({ type: 'fallback', to: '备用模型', reason: '上游 503' })
    await tick()
    expect(store.get().chat.foot).toContain('切换到「备用模型」')
    live.push({ type: 'delta', text: '备用回答' })
    live.push({ type: 'done', content: '备用回答', stop: 'completed' })
    live.end()
    await pending
    expect(store.get().chat.foot).toBe('完成')
  })

  it('工具行：参数压成一行并截断；结果回填耗时/摘要；错误不中断', async () => {
    const live = liveSse()
    const { store } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('查')
    await tick()
    live.push({ type: 'session', id: 's_t', chat_id: 'c_t', title: '查' })
    live.push({ type: 'step', index: 1, max: 6 })
    live.push({ type: 'tool_call', id: 't1', name: 'container_logs', args: 'name: nginx\n' + 'x'.repeat(200) })
    live.push({ type: 'tool_result', id: 't1', name: 'container_logs', ok: true, elapsed_ms: 42, preview: '最后 80 行…' })
    live.push({ type: 'tool_call', id: 't2', name: 'log_read', args: 'path=/var/log/x' })
    live.push({ type: 'tool_result', id: 't2', name: 'log_read', ok: false, elapsed_ms: 7, preview: '权限不足' })
    live.push({ type: 'delta', text: '先说结论' })
    live.push({ type: 'done', content: '先说结论', stop: 'completed' })
    live.end()
    await pending

    const tools = store.get().chat.items.filter((item) => item.kind === 'tool')
    expect(tools).toHaveLength(2)
    expect(tools[0]).toMatchObject({ status: 'ok', elapsed: 42, preview: '最后 80 行…' })
    expect((tools[0] as { args: string }).args).toBe('最后 80 行…')
    expect(tools[1]).toMatchObject({ status: 'failed', elapsed: 7, preview: '权限不足' })
    expect(store.get().chat.items.some((item) => item.kind === 'assistant')).toBe(true)
  })

  it('tool_result 的 draft artifact 出提案条目；refs 归并去重', async () => {
    const live = liveSse()
    const { store } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('提个案')
    await tick()
    live.push({ type: 'session', id: 's_d', chat_id: 'c_d', title: '提个案' })
    live.push({
      type: 'tool_result',
      id: 't1',
      name: 'propose_playbook',
      ok: true,
      elapsed_ms: 3,
      preview: '提案已生成',
      artifact: 'draft:dr_123',
      refs: [
        { kind: 'site', id: 'example.com' },
        { kind: 'site', id: 'example.com' },
        { kind: 'bogus', id: 'x' },
      ],
    })
    live.push({ type: 'done', content: '好了', stop: 'completed' })
    live.end()
    await pending

    const items = store.get().chat.items
    expect(items.find((item) => item.kind === 'draft')).toEqual({ kind: 'draft', draftId: 'dr_123' })
    const assistant = items.find((item) => item.kind === 'assistant')
    expect(assistant && assistant.kind === 'assistant' ? assistant.refs : null).toEqual([
      { kind: 'site', id: 'example.com', label: '站点 example.com' },
    ])
  })
})

describe('工具审批', () => {
  function approvalItem(store: AgentStore, id = ''): ChatApprovalItem | undefined {
    return store.get().chat.items.find(
      (item): item is ChatApprovalItem => item.kind === 'approval' && (!id || item.id === id),
    )
  }

  it('approval_request 追加审批项；批准 POST 后保持 sending，resolved 收尾', async () => {
    const live = liveSse()
    const { store, fake } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('测试审批')
    await tick()
    live.push({ type: 'session', id: 's_ap', chat_id: 'c_ap', title: '测试审批' })
    live.push({ type: 'delta', text: '需要批准。' })
    live.push({
      type: 'approval_request',
      id: 'ap_1',
      tool: 'mcp_github_create_issue',
      name: 'create_issue',
      connector: 'GitHub 仓库',
      risk: 'write',
      args: '{"title":"demo"}',
      expires_in: 120,
    })
    await tick()

    expect(approvalItem(store)).toMatchObject({
      id: 'ap_1',
      tool: 'mcp_github_create_issue',
      name: 'create_issue',
      connector: 'GitHub 仓库',
      risk: 'write',
      args: '{"title":"demo"}',
      expiresIn: 120,
      status: 'pending',
    })
    expect(store.get().chat.foot).toBe('等待批准：create_issue')

    expect(await store.decideApproval('ap_1', 'approve')).toBe(true)
    expect(fake.calls.find((call) => call.method === 'POST' && call.path === '/bot/chat/c_ap/approve')?.body)
      .toEqual({ approval_id: 'ap_1', decision: 'approve' })
    expect(approvalItem(store)?.status).toBe('sending')

    live.push({ type: 'approval_resolved', id: 'ap_1', decision: 'approved' })
    await tick()
    expect(approvalItem(store)?.status).toBe('approved')
    expect(store.get().chat.foot).toBe('已批准，执行中…')

    live.push({ type: 'tool_call', id: 't_ap', name: 'mcp_github_create_issue', args: '{"title":"demo"}' })
    live.push({ type: 'tool_result', id: 't_ap', name: 'mcp_github_create_issue', ok: true, elapsed_ms: 12, preview: 'issue #42 已创建' })
    live.push({ type: 'done', content: '已创建 issue #42。', stop: 'completed' })
    live.end()
    expect(await pending).toBe(true)

    const chat = store.get().chat
    expect(chat.busy).toBe(false)
    expect(chat.foot).toBe('完成')
    expect(chat.items.filter((item) => item.kind === 'approval')).toHaveLength(1)
    expect(chat.items.filter((item) => item.kind === 'tool')).toHaveLength(1)
  })

  it('拒绝发送 deny；resolved denied 后脚注为未获批准', async () => {
    const live = liveSse()
    const { store, fake } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('测试审批')
    await tick()
    live.push({ type: 'session', id: 's_deny', chat_id: 'c_deny', title: '测试审批' })
    live.push({
      type: 'approval_request',
      id: 'ap_2',
      tool: 'mcp_ticket_write',
      name: 'write_ticket',
      connector: '内部工单',
      risk: 'unknown',
      args: 'id=42',
      expires_in: 60,
    })
    await tick()

    expect(await store.decideApproval('ap_2', 'deny')).toBe(true)
    expect(fake.calls.find((call) => call.method === 'POST' && call.path === '/bot/chat/c_deny/approve')?.body)
      .toEqual({ approval_id: 'ap_2', decision: 'deny' })

    live.push({ type: 'approval_resolved', id: 'ap_2', decision: 'denied' })
    await tick()
    expect(approvalItem(store)).toMatchObject({ status: 'denied', risk: 'unknown' })
    expect(store.get().chat.foot).toBe('工具调用未获批准')

    live.push({ type: 'done', content: '已拒绝。', stop: 'completed' })
    live.end()
    expect(await pending).toBe(true)
  })

  it('没有 chat_id 不发请求；POST 失败恢复 pending 并记录错误', async () => {
    const live = liveSse()
    const { store, fake } = makeStore({
      streams: [live.response],
      handlers: {
        '/bot/chat/c_fail/approve': new ApiError({ kind: 'http', status: 500, message: '审批服务不可用' }),
      },
    })
    await loadDefault(store)
    const pending = store.send('测试审批')
    await tick()
    expect(await store.decideApproval('ap_missing', 'approve')).toBe(false)
    expect(fake.calls.some((call) => call.method === 'POST')).toBe(false)

    live.push({ type: 'session', id: 's_fail', chat_id: 'c_fail', title: '测试审批' })
    live.push({
      type: 'approval_request',
      id: 'ap_3',
      tool: 'mcp_ticket_write',
      connector: '内部工单',
      risk: 'write',
      args: '',
      expires_in: 120,
    })
    await tick()
    /* 旧后端没有 name 字段：回退到 tool。 */
    expect(approvalItem(store)?.name).toBe('mcp_ticket_write')

    expect(await store.decideApproval('ap_3', 'approve')).toBe(false)
    expect(approvalItem(store)).toMatchObject({ status: 'pending' })
    expect(approvalItem(store)?.error).toContain('审批服务不可用')
    expect(store.get().chat.foot).toBe('批准请求发送失败')

    live.push({ type: 'done', content: '结束', stop: 'completed' })
    live.end()
    expect(await pending).toBe(true)
  })

  it('done 收尾时 pending 审批项标为 expired；sending 也一并收尾', async () => {
    const held = new Promise<never>(() => {})
    const live = liveSse()
    const { store } = makeStore({
      streams: [live.response],
      handlers: { '/bot/chat/c_gate/approve': () => held },
    })
    await loadDefault(store)
    const pending = store.send('测试审批')
    await tick()
    live.push({ type: 'session', id: 's_gate', chat_id: 'c_gate', title: '测试审批' })
    live.push({
      type: 'approval_request',
      id: 'ap_4',
      tool: 'mcp_ticket_write',
      name: 'write_ticket',
      connector: '内部工单',
      risk: 'write',
      args: 'id=42',
      expires_in: 120,
    })
    await tick()
    expect(approvalItem(store)?.status).toBe('pending')
    void store.decideApproval('ap_4', 'approve')
    await tick()
    expect(approvalItem(store)?.status).toBe('sending')

    live.push({ type: 'done', content: '跳过这次工具调用', stop: 'completed' })
    live.end()
    expect(await pending).toBe(true)
    expect(approvalItem(store)?.status).toBe('expired')
    expect(store.get().chat.foot).toBe('完成')
  })
})

describe('停止', () => {
  it('点停止 POST cancel，半截文本保留并标已停止', async () => {
    const live = liveSse()
    const { store, fake } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('讲讲')
    await tick()
    live.push({ type: 'session', id: 's_stop', chat_id: 'c_stop123', title: '讲讲' })
    live.push({ type: 'delta', text: '上半句，还没' })
    await tick()
    expect(await store.cancel()).toBe(true)
    expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/bot/chat/c_stop123/cancel')).toBe(true)

    live.push({ type: 'done', content: '上半句，还没', stop: 'cancelled' })
    live.end()
    expect(await pending).toBe(true)

    const chat = store.get().chat
    expect(chat.busy).toBe(false)
    expect(chat.foot).toBe('已停止')
    expect(chat.tone).toBe('warn')
    const assistant = chat.items.find((item) => item.kind === 'assistant')
    expect(assistant && assistant.kind === 'assistant' ? assistant.stopped : false).toBe(true)
    expect(assistant && assistant.kind === 'assistant' ? assistant.text : '').toBe('上半句，还没')
    expect(chat.history[chat.history.length - 1]).toEqual({ role: 'assistant', content: '上半句，还没' })
  })

  it('首帧之前点停止只记标记，session 帧到了再补发 cancel', async () => {
    const live = liveSse()
    const { store, fake } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('等等')
    await tick()
    await store.cancel()
    expect(store.get().chat.stopRequested).toBe(true)
    expect(fake.calls.filter((call) => call.method === 'POST')).toHaveLength(0)

    live.push({ type: 'session', id: 's_late', chat_id: 'c_late', title: '等等' })
    await tick()
    expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/bot/chat/c_late/cancel')).toBe(true)
    live.push({ type: 'done', content: '好', stop: 'cancelled' })
    live.end()
    await pending
  })

  it('done.content 为空时用自己拼的增量保住半截回答', async () => {
    const live = liveSse()
    const { store } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('讲')
    await tick()
    live.push({ type: 'session', id: 's_e', chat_id: 'c_e', title: '讲' })
    live.push({ type: 'delta', text: '只有增量的半句' })
    live.push({ type: 'done', content: '', stop: 'cancelled' })
    live.end()
    await pending
    const assistant = store.get().chat.items.find((item) => item.kind === 'assistant')
    expect(assistant && assistant.kind === 'assistant' ? assistant.text : '').toBe('只有增量的半句')
    expect(store.get().chat.foot).toBe('已停止')
  })
})

describe('错误、断流与重试', () => {
  it('HTTP 500：保留用户消息、追加错误条目、busy 复位', async () => {
    const fake = makeFakeAgentApi()
    const store = createAgentStore({
      api: fake.api,
      storage: memoryStorage(),
      viewportWidth: 1440,
    })
    fake.queueStream(new ApiError({ kind: 'http', status: 500, message: '模型炸了', hint: '稍后再试' }))
    await loadDefault(store)
    expect(await store.send('问')).toBe(false)
    const chat = store.get().chat
    expect(chat.busy).toBe(false)
    expect(chat.foot).toBe('出错')
    expect(chat.history).toEqual([{ role: 'user', content: '问' }])
    const error = chat.items.find((item) => item.kind === 'error')
    expect(error && error.kind === 'error' ? error.text : '').toContain('模型炸了')
    expect(error && error.kind === 'error' ? error.canRetry : false).toBe(true)
  })

  it('failed 事件走错误条；SSE 中途断开不卡在回答中', async () => {
    const live = liveSse()
    const { store } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('问问')
    await tick()
    live.push({ type: 'session', id: 's_break', chat_id: 'c_break', title: '问问' })
    live.push({ type: 'delta', text: '说到一半' })
    live.end()
    expect(await pending).toBe(false)
    const chat = store.get().chat
    expect(chat.busy).toBe(false)
    expect(chat.foot).toBe('连接中断')
    const assistant = chat.items.find((item) => item.kind === 'assistant')
    expect(assistant && assistant.kind === 'assistant' ? assistant.interrupted : false).toBe(true)
    expect(assistant && assistant.kind === 'assistant' ? assistant.text : '').toBe('说到一半')
    expect(chat.items.some((item) => item.kind === 'error')).toBe(true)
  })

  it('failed 事件前已有增量：半截文本保留并标未完成，错误可重试', async () => {
    const live = liveSse()
    const { store } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('讲')
    await tick()
    live.push({ type: 'session', id: 's_half', chat_id: 'c_half', title: '讲' })
    live.push({ type: 'delta', text: '讲了一半' })
    live.push({ type: 'failed', message: '上游流断了' })
    live.end()
    expect(await pending).toBe(false)

    const chat = store.get().chat
    expect(chat.busy).toBe(false)
    expect(chat.foot).toBe('出错')
    const assistant = chat.items.find((item) => item.kind === 'assistant')
    expect(assistant && assistant.kind === 'assistant' ? assistant.interrupted : false).toBe(true)
    expect(assistant && assistant.kind === 'assistant' ? assistant.text : '').toBe('讲了一半')
    const error = chat.items.find((item) => item.kind === 'error')
    expect(error && error.kind === 'error' ? error.text : '').toContain('上游流断了')
    expect(error && error.kind === 'error' ? error.canRetry : false).toBe(true)
  })

  it('重试不追加第二个用户气泡，历史里也只有一条 user；重发同一会话', async () => {
    const first = sseResponse([
      { type: 'session', id: 's_r', chat_id: 'c_r', title: '原问题' },
      { type: 'failed', message: '模型超时' },
    ])
    const second = sseResponse([
      { type: 'session', id: 's_r', chat_id: 'c_r2', title: '原问题' },
      { type: 'done', content: '重试后的回答', stop: 'completed' },
    ])
    const { store, fake } = makeStore({ streams: [first, second] })
    await loadDefault(store)
    expect(await store.send('原问题')).toBe(false)
    expect(store.get().chat.items.filter((item) => item.kind === 'user')).toHaveLength(1)

    expect(await store.retry()).toBe(true)
    const body = fake.calls.filter((call) => call.method === 'STREAM')[1].body as Record<string, unknown>
    expect(body).toEqual({ bot_id: 'bot_default_1', session_id: 's_r', message: '原问题', permission: 'plan' })
    const chat = store.get().chat
    expect(chat.items.map((item) => item.kind)).toEqual(['user', 'assistant'])
    expect(chat.history.filter((message) => message.role === 'user')).toHaveLength(1)
    expect(chat.items.some((item) => item.kind === 'error')).toBe(false)
    expect(chat.foot).toBe('完成')
  })

  it('会话过期 404：清掉失效 session 并用新会话重发', async () => {
    const first = sseResponse([
      { type: 'session', id: 's_old', chat_id: 'c_old', title: '第一问' },
      { type: 'done', content: '第一答', stop: 'completed' },
    ])
    const fallback = sseResponse([{ type: 'done', content: '新会话回答', stop: 'completed' }])
    const { store, fake } = makeStore({ streams: [first, new ApiError({ kind: 'http', status: 404, message: '该会话' }), fallback] })
    await loadDefault(store)
    await store.send('第一问')
    store.setPage('网站')
    setContextSelection({ kind: 'site', id: 'example.com', label: '站点 example.com' })

    expect(await store.send('第二问')).toBe(true)
    const streams = fake.calls.filter((call) => call.method === 'STREAM')
    expect(streams).toHaveLength(3)
    const retryBody = streams[2].body as Record<string, unknown>
    expect(retryBody).toEqual({
      bot_id: 'bot_default_1',
      message: '第二问',
      context: { page: '网站', objects: [{ kind: 'site', id: 'example.com', label: '站点 example.com' }] },
      permission: 'plan',
    })
    expect(store.get().chat.sessionId).toBeNull()
    expect(store.get().chat.history[store.get().chat.history.length - 1].content).toBe('新会话回答')
  })

  it('非 SSE 的 JSON 响应按一条最终回答收尾（旧实现回退）', async () => {
    const jsonResponse = new Response(JSON.stringify({ content: '非流式回答', stop: 'completed' }), {
      headers: { 'content-type': 'application/json' },
    })
    const { store } = makeStore({ streams: [jsonResponse] })
    await loadDefault(store)
    expect(await store.send('问')).toBe(true)
    expect(store.get().chat.history[store.get().chat.history.length - 1]).toEqual({
      role: 'assistant',
      content: '非流式回答',
    })
    expect(store.get().chat.foot).toBe('完成')
  })

  it('step_limit 的回答给「继续」，继续发同一会话的「继续」', async () => {
    const limit = sseResponse([
      { type: 'session', id: 's_limit', chat_id: 'c_limit', title: '查' },
      { type: 'done', content: '先到这里', stop: 'step_limit' },
    ])
    const next = sseResponse([{ type: 'done', content: '接着想', stop: 'completed' }])
    const { store, fake } = makeStore({ streams: [limit, next] })
    await loadDefault(store)
    await store.send('查')
    expect(store.get().chat.canContinue).toBe(true)
    expect(store.get().chat.foot).toBe('已用完步数预算')
    expect(await store.continueChat()).toBe(true)
    const body = fake.calls.filter((call) => call.method === 'STREAM')[1].body as Record<string, unknown>
    expect(body).toEqual({ bot_id: 'bot_default_1', session_id: 's_limit', message: '继续', permission: 'plan' })
    expect(store.get().chat.foot).toBe('完成')
  })
})

describe('上下文与请求体', () => {
  it('发送时带 context（结构字段），用户原文不被污染', async () => {
    const response = sseResponse([{ type: 'done', content: '好', stop: 'completed' }])
    const { store, fake } = makeStore({ streams: [response] })
    await loadDefault(store)
    store.setPage('网站')
    setContextSelection({ kind: 'site', id: 'example.com', label: '站点 example.com' })
    await store.send('看看')

    const body = fake.calls.find((call) => call.method === 'STREAM')!.body as Record<string, unknown>
    expect(body.message).toBe('看看')
    expect(body.context).toEqual({
      page: '网站',
      objects: [{ kind: 'site', id: 'example.com', label: '站点 example.com' }],
    })
    expect(store.get().chat.history[0]).toEqual({ role: 'user', content: '看看' })
  })
})

describe('会话', () => {
  it('openSession 灌入历史并把详情 upsert 到列表', async () => {
    const handlers: Record<string, FakeHandler | unknown> = {
      '/bot/sessions/s_1': {
        item: { id: 's_1', title: '历史会话', message_count: 2, created_at: 1, updated_at: 2 },
        messages: [
          { role: 'user', content: '旧的问' },
          { role: 'assistant', content: '旧的答' },
        ],
      },
    }
    const { store } = makeStore({ handlers })
    await loadDefault(store)
    expect(await store.openSession('s_1')).toBe(true)
    const chat = store.get().chat
    expect(chat.sessionId).toBe('s_1')
    expect(chat.items.map((item) => item.kind)).toEqual(['user', 'assistant'])
    expect(chat.lastUser).toBe('旧的问')
    expect(store.get().sessions.items[0].title).toBe('历史会话')
  })

  it('loadSessions 用 limit=50；失败就地记错误，重试成功', async () => {
    const handlers: Record<string, FakeHandler | unknown> = {
      '/bot/sessions': new Error('会话库炸了'),
    }
    const { store, fake } = makeStore({ handlers })
    await loadDefault(store)
    await store.loadSessions()
    expect(store.get().sessions.status).toBe('error')
    expect(store.get().sessions.error).toContain('会话库炸了')

    handlers['/bot/sessions'] = { items: [{ id: 's_1', title: '一', updated_at: 1 }] }
    await store.loadSessions()
    expect(store.get().sessions.status).toBe('ready')
    expect(store.get().sessions.items).toHaveLength(1)
    const options = fake.calls.filter((call) => call.method === 'GET')[1].options as { query?: { limit?: number } }
    expect(options.query?.limit).toBe(50)
  })

  it('删除当前会话回到空状态；删别的会话不动当前对话', async () => {
    const handlers: Record<string, FakeHandler | unknown> = {
      '/bot/sessions/s_1': {
        item: { id: 's_1', title: '当前' },
        messages: [{ role: 'user', content: '留我' }],
      },
    }
    const { store } = makeStore({ handlers })
    await loadDefault(store)
    await store.openSession('s_1')
    const other = await store.deleteSession('s_other')
    expect(other.ok).toBe(true)
    expect(store.get().chat.sessionId).toBe('s_1')
    const current = await store.deleteSession('s_1')
    expect(current.ok).toBe(true)
    expect(store.get().chat.sessionId).toBeNull()
    expect(store.get().chat.items).toEqual([])
  })

  it('当前会话正在回答时拒绝删除，不发 DELETE', async () => {
    const live = liveSse()
    const { store, fake } = makeStore({ streams: [live.response] })
    await loadDefault(store)
    const pending = store.send('忙')
    await tick()
    live.push({ type: 'session', id: 's_busy', chat_id: 'c_busy', title: '忙' })
    await tick()
    const result = await store.deleteSession('s_busy')
    expect(result.ok).toBe(false)
    expect(result.error).toBe('正在回答，先停止再删除')
    expect(fake.calls.some((call) => call.method === 'DELETE')).toBe(false)
    live.push({ type: 'done', content: '', stop: 'cancelled' })
    live.end()
    await pending
  })

  it('新对话清空当前会话但保留 noModel 标记', async () => {
    const handlers: Record<string, FakeHandler | unknown> = { '/providers': { items: [] } }
    const { store } = makeStore({ handlers })
    await loadDefault(store)
    await store.checkModels()
    expect(store.get().chat.noModel).toBe(true)
    expect(store.newChat()).toBe(true)
    expect(store.get().chat).toEqual(initialChat(true, 'bot_default_1'))
  })
})

describe('模型检查', () => {
  it('providers 为空时 noModel=true；成功后不再重复请求，force 可重查', async () => {
    const handlers: Record<string, FakeHandler | unknown> = { '/providers': { items: [] } }
    const { store, fake } = makeStore({ handlers })
    await store.checkModels()
    expect(store.get().chat.noModel).toBe(true)
    await store.checkModels()
    expect(fake.calls.filter((call) => call.path === '/providers')).toHaveLength(1)

    handlers['/providers'] = { items: [{ id: 'p', is_default: true }] }
    await store.checkModels({ force: true })
    expect(store.get().chat.noModel).toBe(false)
  })

  it('检查失败不显示「没有模型」，下次还能再试', async () => {
    const handlers: Record<string, FakeHandler | unknown> = { '/providers': new Error('网络断了') }
    const { store } = makeStore({ handlers })
    await store.checkModels()
    expect(store.get().chat.noModel).toBe(false)
    handlers['/providers'] = { items: [] }
    await store.checkModels()
    expect(store.get().chat.noModel).toBe(true)
  })
})

describe('纯函数', () => {
  it('分组今天/昨天/更早；空组不出现；坏时间归更早', () => {
    const now = 1_800_000_000
    const start = new Date(now * 1000)
    start.setHours(0, 0, 0, 0)
    const today = Math.floor(start.getTime() / 1000)
    const groups = groupSessions(
      [
        { id: 'a', updated_at: today },
        { id: 'b', updated_at: today - 86400 - 60 },
        { id: 'bad' },
      ],
      now,
    )
    expect(groups.map((group) => group.label)).toEqual(['今天', '更早'])
    expect(groupSessions([{ id: 'a', updated_at: today }], now).map((group) => group.label)).toEqual(['今天'])
  })

  it('sessionTitle 空标题退回「未命名会话」', () => {
    expect(sessionTitle({ title: '  磁盘  ' })).toBe('磁盘')
    expect(sessionTitle({ title: '' })).toBe('未命名会话')
    expect(sessionTitle(null)).toBe('未命名会话')
  })

  it('chatFromMessages 只收 user/assistant', () => {
    const mapped = chatFromMessages([
      { role: 'user', content: '问' },
      { role: 'tool', content: '忽略' },
      { role: 'assistant', content: '答' },
    ])
    expect(mapped.items.map((item) => item.kind)).toEqual(['user', 'assistant'])
    expect(mapped.history).toEqual([
      { role: 'user', content: '问' },
      { role: 'assistant', content: '答' },
    ])
  })

  it('refs：未知 kind 丢掉、同 kind+id 去重、merge 不重复', () => {
    const refs = normalizeRefs([
      { kind: 'site', id: 'a.com' },
      { kind: 'site', id: 'a.com', label: '重复' },
      { kind: 'nope', id: 'x' },
    ])
    expect(refs).toEqual([{ kind: 'site', id: 'a.com', label: '站点 a.com' }])
    expect(mergeRefs(refs, [{ kind: 'site', id: 'a.com', label: '在' }])).toHaveLength(1)
  })
})