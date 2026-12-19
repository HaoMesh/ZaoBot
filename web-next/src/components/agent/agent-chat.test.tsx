/* AgentChat（整页/栏共用对话本体）：输入法、流式、工具行、Markdown、停止、重试、上下文 chip。 */

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { MemoryRouter } from 'react-router'
import { beforeAll, beforeEach, afterEach, describe, expect, it, vi } from 'vitest'
import { clearContextSelections, getContextSelections, setContextSelection } from '@/lib/context'
import { configureAgentStore, resetAgentStore, type AgentStore } from '@/lib/agent/store'
import {
  liveSse,
  makeFakeAgentApi,
  memoryStorage,
  sseResponse,
} from '@/test/agent-fixtures'

const env = vi.hoisted(() => ({
  services: null as unknown,
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({
  toast: { success: vi.fn(), error: vi.fn() },
  Toaster: () => null,
}))

import { AgentChat } from './agent-chat'

function setup(options: {
  streams?: Array<Response | Error>
  handlers?: Record<string, unknown>
} = {}): { store: AgentStore; fake: ReturnType<typeof makeFakeAgentApi> } {
  const fake = makeFakeAgentApi(options)
  env.services = { status: 'authed', api: fake.api, runs: {} }
  resetAgentStore()
  const store = configureAgentStore({
    api: fake.api,
    storage: memoryStorage(),
    viewportWidth: 1440,
  })
  void store.loadBots('bot_default_1')
  return { store, fake }
}

function renderChat(full = true) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(
    <QueryClientProvider client={client}>
      <MemoryRouter>
        <AgentChat full={full} inputId="agent-input" />
      </MemoryRouter>
    </QueryClientProvider>,
  )
}

function streamCalls(fake: ReturnType<typeof makeFakeAgentApi>) {
  return fake.calls.filter((call) => call.method === 'STREAM')
}

beforeAll(() => {
  class ResizeObserverMock {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  if (!('ResizeObserver' in globalThis)) {
    Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: ResizeObserverMock })
  }
  if (!HTMLElement.prototype.scrollTo) {
    HTMLElement.prototype.scrollTo = () => {}
  }
  if (!window.requestAnimationFrame) {
    window.requestAnimationFrame = (callback: FrameRequestCallback) => window.setTimeout(() => callback(Date.now()), 0)
    window.cancelAnimationFrame = (handle: number) => window.clearTimeout(handle)
  }
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
})

beforeEach(() => {
  clearContextSelections()
})

afterEach(() => {
  resetAgentStore()
  Reflect.deleteProperty(window, 'SpeechRecognition')
  Reflect.deleteProperty(window, 'webkitSpeechRecognition')
  Reflect.deleteProperty(window, 'speechSynthesis')
  Reflect.deleteProperty(window, 'SpeechSynthesisUtterance')
})

describe('空会话与输入', () => {
  it('空会话显示欢迎语与四条建议，点「磁盘」发的是原句', async () => {
    const { store, fake } = setup({
      streams: [sseResponse([{ type: 'done', content: '好', stop: 'completed' }])],
    })
    renderChat()
    expect(screen.getByText('问点什么。')).toBeInTheDocument()
    const suggestions = screen.getAllByRole('button').filter((button) => button.hasAttribute('data-q'))
    expect(suggestions.map((button) => button.textContent)).toEqual(['体检', '磁盘', '失败服务', '内存'])

    await userEvent.click(screen.getByRole('button', { name: '磁盘' }))
    await waitFor(() => expect(store.get().chat.busy).toBe(false))
    expect((streamCalls(fake)[0].body as { message: string }).message).toBe(
      '磁盘快满了吗？哪个挂载点占用最高？',
    )
    expect(screen.queryByText('问点什么。')).not.toBeInTheDocument()
  })

  it('模型未配置：换文案，按钮指向设置页', async () => {
    const { store } = setup({ handlers: { '/providers': { items: [] } } })
    await store.checkModels()
    renderChat()
    expect(screen.getByText('还没有配置模型。')).toBeInTheDocument()
    const link = screen.getByRole('link', { name: '去配置模型' })
    expect(link.getAttribute('href')).toBe('/bot?tab=settings')
  })

  it('Enter 发送并清空输入；Shift+Enter 与输入法组合回车不发送', async () => {
    const { fake } = setup({
      streams: [
        sseResponse([{ type: 'done', content: '好', stop: 'completed' }]),
      ],
    })
    renderChat()
    const input = screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行') as HTMLTextAreaElement

    await userEvent.type(input, '你好{Enter}')
    await waitFor(() => expect(streamCalls(fake)).toHaveLength(1))
    expect(input.value).toBe('')
    expect((streamCalls(fake)[0].body as { message: string }).message).toBe('你好')

    await userEvent.type(input, '第二行')
    fireEvent.keyDown(input, { key: 'Enter', shiftKey: true })
    expect(streamCalls(fake)).toHaveLength(1)
    expect(input.value).toBe('第二行')

    fireEvent.keyDown(input, { key: 'Enter', isComposing: true, keyCode: 229 })
    expect(streamCalls(fake)).toHaveLength(1)
  })

  it('空输入不发送；回答进行中按 Enter 保留草稿不清空', async () => {
    const live = liveSse()
    const { store, fake } = setup({ streams: [live.response] })
    renderChat()
    const input = screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行') as HTMLTextAreaElement

    await userEvent.click(screen.getByRole('button', { name: '发送' }))
    expect(streamCalls(fake)).toHaveLength(0)

    await userEvent.type(input, '第一问{Enter}')
    await waitFor(() => expect(streamCalls(fake)).toHaveLength(1))
    await userEvent.type(input, '下一句草稿')
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(input.value).toBe('下一句草稿')
    expect(streamCalls(fake)).toHaveLength(1)

    live.push({ type: 'done', content: '好', stop: 'completed' })
    live.end()
    await waitFor(() => expect(store.get().chat.busy).toBe(false))
  })
})

describe('Markdown 与流式', () => {
  it('标题降两级、列表、代码块、表格与安全链接', async () => {
    const fake = makeFakeAgentApi({
      streams: [
        sseResponse([
          {
            type: 'done',
            stop: 'completed',
            content: [
              '# 磁盘分析',
              '',
              '发现：',
              '',
              '- 根分区 82%',
              '- /var 12G',
              '',
              '```',
              'df -h',
              '```',
              '',
              '| 挂载点 | 占用 |',
              '| --- | ---: |',
              '| / | 82% |',
              '',
              '看 [文档](https://example.com/docs)。',
            ].join('\n'),
          },
        ]),
      ],
    })
    env.services = { status: 'authed', api: fake.api, runs: {} }
    resetAgentStore()
    const store = configureAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
    await store.loadBots('bot_default_1')
    await store.send('讲')
    renderChat()

    const heading = document.querySelector('.md__heading')
    expect(heading?.tagName).toBe('H3')
    expect(heading?.textContent).toBe('磁盘分析')
    expect(document.querySelectorAll('.md__list .md__item')).toHaveLength(2)
    expect(document.querySelector('.md__code pre')?.textContent).toContain('df -h')
    expect(document.querySelector('.md__table')?.textContent).toContain('82%')
    const link = screen.getByRole('link', { name: '文档' })
    expect(link.getAttribute('href')).toBe('https://example.com/docs')
    expect(link.getAttribute('target')).toBe('_blank')
    expect(link.getAttribute('rel')).toContain('noopener')
    expect(link.getAttribute('rel')).toContain('noreferrer')
  })

  it('用户消息不渲染 Markdown；javascript: 链接不产生 a', async () => {
    const fake = makeFakeAgentApi({
      streams: [sseResponse([{ type: 'done', content: '[点我](javascript:alert(1))', stop: 'completed' }])],
    })
    env.services = { status: 'authed', api: fake.api, runs: {} }
    resetAgentStore()
    const store = configureAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
    await store.loadBots('bot_default_1')
    await store.send('**不要变粗** 和 `不要变代码`')
    renderChat()

    const userMessage = document.querySelector('[data-align=end]')
    expect(userMessage?.querySelector('strong')).toBeNull()
    expect(userMessage?.querySelector('code')).toBeNull()
    expect(userMessage?.textContent).toContain('**不要变粗**')
    expect(document.querySelector('.md a')).toBeNull()
    expect(document.querySelector('.md')?.textContent).toContain('点我')
  })

  it('delta 增量更新同一气泡，done.content 覆盖累积文本', async () => {
    const live = liveSse()
    const { store, fake } = setup({ streams: [live.response] })
    renderChat()
    const input = screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行')
    await userEvent.type(input, '讲')
    await userEvent.click(screen.getByRole('button', { name: '发送' }))
    await waitFor(() => expect(streamCalls(fake)).toHaveLength(1))

    live.push({ type: 'session', id: 's_1', chat_id: 'c_1', title: '讲' })
    live.push({ type: 'delta', text: '第一段' })
    await waitFor(() => expect(screen.getByText('第一段')).toBeInTheDocument())
    live.push({ type: 'delta', text: ' **重点**' })
    await waitFor(() => expect(screen.getByText('重点')).toBeInTheDocument())

    live.push({ type: 'done', content: '最终回答', stop: 'completed' })
    live.end()
    await waitFor(() => expect(store.get().chat.busy).toBe(false))
    await waitFor(() => expect(screen.getByText('最终回答')).toBeInTheDocument())
    expect(screen.queryByText('第一段')).not.toBeInTheDocument()
    expect(document.querySelectorAll('[data-slot=message][data-align=start]')).toHaveLength(1)
  })
})

describe('工具行 / 停止 / 重试', () => {
  it('工具行显示名称、耗时与摘要，失败状态不中断回答', async () => {
    const fake = makeFakeAgentApi({
      streams: [
        sseResponse([
          { type: 'session', id: 's_1', chat_id: 'c_1', title: '查' },
          { type: 'tool_call', id: 't1', name: 'disk_usage', args: 'path=/' },
          { type: 'tool_result', id: 't1', name: 'disk_usage', ok: true, elapsed_ms: 42, preview: '根分区 82%' },
          { type: 'tool_call', id: 't2', name: 'log_read', args: 'path=/x' },
          { type: 'tool_result', id: 't2', name: 'log_read', ok: false, elapsed_ms: 7, preview: '权限不足' },
          { type: 'done', content: '看完了', stop: 'completed' },
        ]),
      ],
    })
    env.services = { status: 'authed', api: fake.api, runs: {} }
    resetAgentStore()
    const store = configureAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
    await store.loadBots('bot_default_1')
    await store.send('查')
    renderChat()

    expect(screen.getByText('disk_usage')).toBeInTheDocument()
    expect(screen.getByText(/完成 · 42ms/)).toBeInTheDocument()
    expect(screen.getByText(/失败 · 7ms/)).toBeInTheDocument()
    expect(screen.getByText(/根分区 82%/)).toBeInTheDocument()
    expect(screen.getByText('看完了')).toBeInTheDocument()
  })

  it('等待首个 token 时显示「正在思考」，文本到达后消失', async () => {
    const live = liveSse()
    const { store, fake } = setup({ streams: [live.response] })
    renderChat()
    await userEvent.type(screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行'), '等一下{Enter}')
    await waitFor(() => expect(streamCalls(fake)).toHaveLength(1))
    expect(screen.getByText('正在思考')).toBeInTheDocument()

    live.push({ type: 'delta', text: '来了' })
    await waitFor(() => expect(screen.getByText('来了')).toBeInTheDocument())
    expect(screen.queryByText('正在思考')).not.toBeInTheDocument()

    live.push({ type: 'done', content: '来了', stop: 'completed' })
    live.end()
    await waitFor(() => expect(store.get().chat.busy).toBe(false))
  })

  it('进行中发送键变「停止」；停止后半截文本保留并标「（已停止）」', async () => {
    const live = liveSse()
    const { store, fake } = setup({ streams: [live.response] })
    renderChat()
    await userEvent.type(screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行'), '讲讲{Enter}')
    await waitFor(() => expect(streamCalls(fake)).toHaveLength(1))
    live.push({ type: 'session', id: 's_stop', chat_id: 'c_stop', title: '讲讲' })
    live.push({ type: 'delta', text: '上半句' })
    await waitFor(() => expect(screen.getByText('上半句')).toBeInTheDocument())

    const stop = screen.getByRole('button', { name: '停止' })
    await userEvent.click(stop)
    await waitFor(() =>
      expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/bot/chat/c_stop/cancel')).toBe(true),
    )
    live.push({ type: 'done', content: '上半句', stop: 'cancelled' })
    live.end()
    await waitFor(() => expect(store.get().chat.busy).toBe(false))

    expect(screen.getByText('（已停止）')).toBeInTheDocument()
    expect(screen.getByText('上半句')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '发送' })).toBeInTheDocument()
  })

  it('错误就地显示；重试只重发原话，不追加用户气泡，成功后错误消失', async () => {
    const { store, fake } = setup({
      streams: [
        sseResponse([
          { type: 'session', id: 's_r', chat_id: 'c_r', title: '原问题' },
          { type: 'failed', message: '模型超时' },
        ]),
        sseResponse([{ type: 'done', content: '重试后的回答', stop: 'completed' }]),
      ],
    })
    renderChat()
    await userEvent.type(screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行'), '原问题{Enter}')
    await waitFor(() => expect(store.get().chat.busy).toBe(false))
    expect(screen.getByText('模型超时')).toBeInTheDocument()

    const usersBefore = document.querySelectorAll('[data-align=end][data-slot=message]').length
    const retry = document.querySelector('.agent-retry') as HTMLButtonElement
    expect(retry).toBeTruthy()
    await userEvent.click(retry)
    await waitFor(() => expect(store.get().chat.busy).toBe(false))
    expect(screen.queryByText('模型超时')).not.toBeInTheDocument()
    expect(screen.getByText('重试后的回答')).toBeInTheDocument()
    expect(document.querySelectorAll('[data-align=end][data-slot=message]').length).toBe(usersBefore)
    expect((streamCalls(fake)[1].body as { message: string }).message).toBe('原问题')
  })
})

describe('提案卡片', () => {
  it('提案等待人工批准并链接到 /approvals，保留 draft id', async () => {
    const { store } = setup({
      streams: [
        sseResponse([
          { type: 'session', id: 's_d', chat_id: 'c_d', title: '提个案' },
          {
            type: 'tool_result',
            id: 't1',
            name: 'propose_playbook',
            ok: true,
            elapsed_ms: 3,
            artifact: 'draft:dr_123',
          },
          { type: 'done', content: '提案已生成', stop: 'completed' },
        ]),
      ],
    })
    await store.send('提个案')
    renderChat()

    expect(screen.getByText('待批准提案')).toBeInTheDocument()
    expect(screen.getByText('dr_123')).toBeInTheDocument()
    expect(screen.getByText(/提案等待人工批准，批准前不会执行/)).toBeInTheDocument()
    const link = screen.getByRole('link', { name: '待批准页' })
    expect(link.getAttribute('href')).toBe('/approvals')
    expect(screen.queryByText('旧版待批准提案')).not.toBeInTheDocument()
  })
})

describe('工具审批', () => {
  async function openApproval(
    live: ReturnType<typeof liveSse>,
    fake: ReturnType<typeof makeFakeAgentApi>,
    chatId: string,
    approval: Record<string, unknown>,
  ) {
    renderChat()
    await userEvent.type(screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行'), '测试审批{Enter}')
    await waitFor(() => expect(streamCalls(fake)).toHaveLength(1))
    live.push({ type: 'session', id: 's_' + chatId, chat_id: chatId, title: '测试审批' })
    live.push({ type: 'delta', text: '需要你批准。' })
    live.push({ type: 'approval_request', ...approval })
    return screen.findByRole('group', { name: /工具调用审批/ })
  }

  it('审批卡显示原始工具名、连接器、风险与参数；批准 POST 后由 resolved 收尾', async () => {
    const live = liveSse()
    const { store, fake } = setup({ streams: [live.response] })
    const card = await openApproval(live, fake, 'c_ap', {
      id: 'ap_1',
      tool: 'mcp_mock_create_issue',
      name: 'create_issue',
      connector: 'GitHub 仓库',
      risk: 'write',
      args: '{"title":"demo"}',
      expires_in: 120,
    })

    expect(within(card).getByText('需要批准：')).toBeInTheDocument()
    expect(within(card).getByText('create_issue')).toBeInTheDocument()
    expect(within(card).getByText('GitHub 仓库 · 可写入')).toBeInTheDocument()
    expect(within(card).getByText('{"title":"demo"}')).toBeInTheDocument()
    expect(within(card).getByText('只对这一次调用有效，2 分钟内有效')).toBeInTheDocument()

    const approve = within(card).getByRole('button', { name: '批准工具调用 create_issue' })
    const deny = within(card).getByRole('button', { name: '拒绝工具调用 create_issue' })
    expect(approve).toBeEnabled()
    expect(deny).toBeEnabled()

    await userEvent.click(approve)
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/bot/chat/c_ap/approve')).toBe(true))
    expect(fake.calls.find((call) => call.method === 'POST' && call.path === '/bot/chat/c_ap/approve')?.body)
      .toEqual({ approval_id: 'ap_1', decision: 'approve' })

    live.push({ type: 'approval_resolved', id: 'ap_1', decision: 'approved' })
    await waitFor(() => expect(within(card).getByText('已批准')).toBeInTheDocument())
    expect(screen.getByText('已批准，执行中…')).toBeInTheDocument()
    expect(within(card).queryByRole('button', { name: '批准工具调用 create_issue' })).toBeNull()
    expect(within(card).queryByRole('button', { name: '拒绝工具调用 create_issue' })).toBeNull()

    live.push({ type: 'tool_call', id: 't_ap', name: 'mcp_mock_create_issue', args: '{"title":"demo"}' })
    live.push({ type: 'tool_result', id: 't_ap', name: 'mcp_mock_create_issue', ok: true, elapsed_ms: 12, preview: 'issue #42 已创建' })
    live.push({ type: 'done', content: '已创建 issue #42。', stop: 'completed' })
    live.end()
    await waitFor(() => expect(store.get().chat.busy).toBe(false))
    expect(screen.getByText('已创建 issue #42。')).toBeInTheDocument()
    expect(screen.getByText('mcp_mock_create_issue')).toBeInTheDocument()
  })

  it('拒绝发送 decision=deny；resolved denied 后显示未获批准且不再显示按钮', async () => {
    const live = liveSse()
    const { store, fake } = setup({ streams: [live.response] })
    const card = await openApproval(live, fake, 'c_deny', {
      id: 'ap_2',
      tool: 'mcp_ticket_write',
      name: 'write_ticket',
      connector: '内部工单',
      risk: 'unknown',
      args: 'id=42',
      expires_in: 120,
    })
    expect(within(card).getByText('内部工单 · 未知风险')).toBeInTheDocument()

    await userEvent.click(within(card).getByRole('button', { name: '拒绝工具调用 write_ticket' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'POST' && call.path === '/bot/chat/c_deny/approve')).toBe(true))
    expect(fake.calls.find((call) => call.method === 'POST' && call.path === '/bot/chat/c_deny/approve')?.body)
      .toEqual({ approval_id: 'ap_2', decision: 'deny' })

    live.push({ type: 'approval_resolved', id: 'ap_2', decision: 'denied' })
    await waitFor(() => expect(within(card).getByText('已拒绝，工具未执行')).toBeInTheDocument())
    expect(within(card).queryByRole('button', { name: '批准工具调用 write_ticket' })).toBeNull()
    expect(screen.getByText('工具调用未获批准')).toBeInTheDocument()

    live.push({ type: 'done', content: '已拒绝。', stop: 'completed' })
    live.end()
    await waitFor(() => expect(store.get().chat.busy).toBe(false))
  })

  it('提交中按钮禁用，resolved 后显示状态文本', async () => {
    let release: (value: unknown) => void = () => {}
    const gate = new Promise((resolve) => { release = resolve })
    const live = liveSse()
    const { store, fake } = setup({
      streams: [live.response],
      handlers: { '/bot/chat/c_send/approve': () => gate },
    })
    const card = await openApproval(live, fake, 'c_send', {
      id: 'ap_3',
      tool: 'mcp_ticket_write',
      name: 'write_ticket',
      connector: '内部工单',
      risk: 'write',
      args: 'id=42',
      expires_in: 120,
    })

    await userEvent.click(within(card).getByRole('button', { name: '批准工具调用 write_ticket' }))
    await waitFor(() => expect(within(card).getByRole('button', { name: '批准工具调用 write_ticket' })).toBeDisabled())
    expect(within(card).getByRole('button', { name: '拒绝工具调用 write_ticket' })).toBeDisabled()
    expect(within(card).getByText('正在提交…')).toBeInTheDocument()

    release({ ok: true })
    live.push({ type: 'approval_resolved', id: 'ap_3', decision: 'cancelled' })
    await waitFor(() => expect(within(card).getByText('已取消')).toBeInTheDocument())
    live.push({ type: 'done', content: '结束了', stop: 'completed' })
    live.end()
    await waitFor(() => expect(store.get().chat.busy).toBe(false))
  })

})

describe('语音能力', () => {
  it('浏览器支持语音识别时，转写结果追加到输入框', async () => {
    class FakeRecognition {
      lang = ''
      interimResults = false
      continuous = false
      onresult: ((event: { results: ArrayLike<ArrayLike<{ transcript: string }>> }) => void) | null = null
      onerror: ((event: { error?: string }) => void) | null = null
      onend: (() => void) | null = null
      start() {
        this.onresult?.({ results: [[{ transcript: '磁盘' }], [{ transcript: '快满了吗' }]] })
      }
      stop() {}
      abort() {}
    }
    Object.defineProperty(window, 'SpeechRecognition', { configurable: true, value: FakeRecognition })
    renderChat()
    const input = screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行') as HTMLTextAreaElement
    await userEvent.type(input, '检查')
    await userEvent.click(screen.getByRole('button', { name: '语音输入' }))
    await waitFor(() => expect(input.value).toBe('检查 磁盘快满了吗'))
  })

  it('浏览器支持语音合成时，回答下方可朗读并停止', async () => {
    class FakeUtterance {
      text: string
      lang = ''
      onend: (() => void) | null = null
      onerror: (() => void) | null = null
      constructor(text: string) {
        this.text = text
      }
    }
    const speak = vi.fn()
    const cancel = vi.fn()
    Object.defineProperty(window, 'speechSynthesis', { configurable: true, value: { speak, cancel } })
    Object.defineProperty(window, 'SpeechSynthesisUtterance', { configurable: true, value: FakeUtterance })
    const { store } = setup({
      streams: [sseResponse([{ type: 'done', content: '这是回答', stop: 'completed' }])],
    })
    await store.send('讲')
    renderChat()
    await screen.findByText('这是回答')
    await userEvent.click(screen.getByRole('button', { name: '朗读回答' }))
    expect(speak).toHaveBeenCalledTimes(1)
    expect((speak.mock.calls[0][0] as { text: string }).text).toContain('这是回答')
    await userEvent.click(screen.getByRole('button', { name: '停止朗读' }))
    expect(cancel).toHaveBeenCalled()
  })
})

describe('上下文 chip', () => {
  it('最多显示两个对象；× 移除后发送只带剩下的对象', async () => {
    const { fake } = setup({
      streams: [sseResponse([{ type: 'done', content: '好', stop: 'completed' }])],
    })
    setContextSelection({ kind: 'site', id: 'example.com', label: '站点 example.com' })
    setContextSelection({ kind: 'run', id: 'r_1', label: '执行记录 r_1' })
    renderChat()
    expect(document.querySelectorAll('.agent-context__chip')).toHaveLength(2)
    expect(screen.getByText('站点 example.com')).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: '移除上下文：站点 example.com' }))
    expect(getContextSelections().map((item) => item.kind)).toEqual(['run'])
    expect(screen.queryByText('站点 example.com')).not.toBeInTheDocument()

    await userEvent.type(screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行'), '问{Enter}')
    await waitFor(() => expect(streamCalls(fake)).toHaveLength(1))
    const body = streamCalls(fake)[0].body as { context?: { objects?: Array<{ kind: string }> } }
    expect(body.context?.objects?.map((item) => item.kind)).toEqual(['run'])
  })
})