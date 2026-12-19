/* 待批准页：列表、详情、批准（danger + reauth）、取消、拒绝、空/错/过期状态。 */

import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import { formatTimestamp } from '@/lib/env'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { ApprovalsPage } from './index'

const PASSWORD = 'current-password'

interface Call {
  method: 'GET' | 'POST'
  path: string
  body?: Record<string, unknown>
  options?: { query?: Record<string, unknown> }
}
type Handler = (call: Call) => unknown

function makeApi(handlers: Record<string, Handler>) {
  const calls: Call[] = []
  function invoke(call: Call): Promise<unknown> {
    const handler = handlers[call.method + ' ' + call.path]
    if (!handler) {
      return Promise.reject(
        new ApiError({
          kind: 'http',
          status: 404,
          message: '没有处理 ' + call.method + ' ' + call.path,
        }),
      )
    }
    try {
      return Promise.resolve(handler(call))
    } catch (error) {
      return Promise.reject(error)
    }
  }
  const api = {
    get: (path: string, options?: Call['options']) => {
      const call: Call = { method: 'GET', path, options }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, body?: Record<string, unknown>) => {
      const call: Call = { method: 'POST', path, body }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function draft(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: 'dr_1',
    playbook_id: 'backup_dir',
    playbook_name: '目录备份',
    title: '备份 /tmp',
    reason: '磁盘告警',
    params: { dir: '/tmp', keep: '2' },
    dry_report: [
      {
        id: 'backup',
        name: '打包',
        status: 'ok',
        duration_ms: 3,
        plan: ['tar -czf /tmp/x.tar.gz /tmp'],
      },
    ],
    status: 'draft',
    created_by: 'agent',
    created_at: 1_700_000_000,
    expires_at: 1_700_001_800,
    expires_in_secs: 125,
    decided_at: null,
    decided_by: null,
    run_id: null,
    danger: false,
    requires_reauth: false,
    ...overrides,
  }
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ 'GET /drafts': () => ({ items: [] }), ...overrides })
  const ask = vi.fn(async (): Promise<string | null> => PASSWORD)
  env.services = {
    status: 'authed',
    api: fake.api,
    user: { username: 'admin' },
    reauth: { ask },
  }
  const client = new QueryClient({
    defaultOptions: {
      queries: { retry: false, gcTime: 0, staleTime: 0 },
      mutations: { retry: 0 },
    },
  })
  const view = render(
    <QueryClientProvider client={client}>
      <MemoryRouter initialEntries={['/approvals']}>
        <ApprovalsPage />
      </MemoryRouter>
    </QueryClientProvider>,
  )
  return { ...fake, ask, ...view }
}

function callsTo(calls: Call[], method: Call['method'], path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

async function openDetail(fake: ReturnType<typeof setup>) {
  await screen.findByText('备份 /tmp')
  await userEvent.click(screen.getByText('备份 /tmp'))
  const dialog = await screen.findByRole('dialog')
  await within(dialog).findByText('磁盘告警')
  return { fake, dialog }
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
  if (!HTMLElement.prototype.scrollIntoView) HTMLElement.prototype.scrollIntoView = vi.fn()
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
})

beforeEach(() => {
  env.toast.success.mockClear()
  env.toast.error.mockClear()
})

describe('待批准列表', () => {
  it('默认按 draft 取数，渲染标题/剧本/提议人/创建时间/剩余时间与谨慎/需密码标记', async () => {
    const fake = setup({
      'GET /drafts': () => ({
        items: [
          draft({ danger: true }),
          draft({
            id: 'dr_2',
            title: '导出 shop',
            playbook_id: 'db_dump',
            playbook_name: '数据库导出',
            created_by: 'api:mcp',
            requires_reauth: true,
          }),
        ],
      }),
    })
    await screen.findByText('备份 /tmp')

    const listCalls = callsTo(fake.calls, 'GET', '/drafts')
    expect(listCalls).toHaveLength(1)
    expect(listCalls[0].options).toEqual({ query: { status: 'draft' } })

    expect(screen.getByText('目录备份')).toBeInTheDocument()
    expect(screen.getByText('backup_dir')).toBeInTheDocument()
    expect(screen.getByText('agent')).toBeInTheDocument()
    expect(screen.getByText('api:mcp')).toBeInTheDocument()
    expect(screen.getAllByText(formatTimestamp(1_700_000_000))).toHaveLength(2)
    expect(screen.getAllByText('剩余 2 分钟')).toHaveLength(2)
    expect(screen.getByText('谨慎')).toBeInTheDocument()
    expect(screen.getByText('需密码')).toBeInTheDocument()
    expect(screen.getByText('共 2 条')).toBeInTheDocument()
  })

  it('切换状态页签后按新状态请求', async () => {
    const fake = setup()
    await screen.findByText('没有待批准的提案')

    await userEvent.click(screen.getByRole('tab', { name: '已批准' }))
    await waitFor(() =>
      expect(
        callsTo(fake.calls, 'GET', '/drafts').some(
          (call) => call.options?.query?.status === 'approved',
        ),
      ).toBe(true),
    )
  })

  it('空状态说明提案来源与 30 分钟过期', async () => {
    setup()
    expect(await screen.findByText('没有待批准的提案')).toBeInTheDocument()
    expect(screen.getByText(/30 分钟无人处理即过期/)).toBeInTheDocument()
  })

  it('首次加载失败就地显示错误并可重试；401 提示重新登录', async () => {
    let unauthorized = false
    const fake = setup({
      'GET /drafts': () => {
        if (unauthorized) {
          throw new ApiError({ kind: 'http', status: 401, message: '未登录' })
        }
        throw new ApiError({ kind: 'http', status: 500, message: '数据库不可用' })
      },
    })
    expect(await screen.findByText('读取提案失败')).toBeInTheDocument()
    expect(screen.getByText('数据库不可用')).toBeInTheDocument()

    unauthorized = true
    await userEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(
      await screen.findByText('会话已过期，请重新登录后再处理提案。'),
    ).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/drafts').length).toBeGreaterThanOrEqual(2)
  })
})

describe('提案详情', () => {
  it('点击行按 id 取详情，显示理由、参数、预演计划/报告与三个按钮', async () => {
    const fake = setup({
      'GET /drafts': () => ({ items: [draft()] }),
      'GET /drafts/dr_1': () => ({ draft: draft() }),
    })
    const { dialog } = await openDetail(fake)

    expect(within(dialog).getByText('磁盘告警')).toBeInTheDocument()
    expect(within(dialog).getByText(/"dir": "\/tmp"/)).toBeInTheDocument()
    expect(within(dialog).getByText(/"keep": "2"/)).toBeInTheDocument()
    expect(within(dialog).getByText(/\$ tar -czf \/tmp\/x\.tar\.gz \/tmp/)).toBeInTheDocument()
    expect(within(dialog).getByText(/"plan": \[/)).toBeInTheDocument()
    /* 参数/预演计划/预演报告都渲染为可滚动 CodeBlock，并带复制按钮。 */
    expect(dialog.querySelectorAll('[data-slot="code-block"]')).toHaveLength(3)
    expect(within(dialog).getAllByRole('button', { name: /^复制/ })).toHaveLength(3)
    /* 底部由 Item 确认条承载，保留三个同名操作并展示风险与有效期。 */
    expect(within(dialog).getByRole('group', { name: '提案操作' })).toBeInTheDocument()
    expect(within(dialog).getByText(/风险：常规剧本/)).toBeInTheDocument()
    expect(within(dialog).getByText(/有效期：剩余 2 分钟/)).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '批准' })).toBeEnabled()
    expect(within(dialog).getByRole('button', { name: '拒绝' })).toBeEnabled()
    expect(within(dialog).getByRole('button', { name: '关闭' })).toBeEnabled()
    expect(callsTo(fake.calls, 'GET', '/drafts/dr_1')).toHaveLength(1)
  })

  it('过期提案禁用批准/拒绝并说明原因', async () => {
    const fake = setup({
      'GET /drafts': () => ({ items: [draft({ expires_in_secs: 0 })] }),
      'GET /drafts/dr_1': () => ({ draft: draft({ expires_in_secs: 0 }) }),
    })
    const { dialog } = await openDetail(fake)

    expect(within(dialog).getByText('提案已过期')).toBeInTheDocument()
    expect(within(dialog).getByText(/30 分钟内未处理/)).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '批准' })).toBeDisabled()
    expect(within(dialog).getByRole('button', { name: '拒绝' })).toBeDisabled()
  })
})

describe('批准提案', () => {
  it('danger + requires_reauth：先问当前密码，再发 confirm/detach/password，成功后显示 run id 与报告入口', async () => {
    const dangerDraft = draft({ danger: true, requires_reauth: true })
    const fake = setup({
      'GET /drafts': () => ({ items: [dangerDraft] }),
      'GET /drafts/dr_1': () => ({ draft: dangerDraft }),
      'POST /drafts/dr_1/approve': () => ({
        run: {
          id: 'r_1',
          playbook_id: 'backup_dir',
          playbook_name: '目录备份',
          status: 'queued',
          dry_run: false,
          trigger: 'draft',
          report: [],
        },
        draft: draft({ status: 'approved', danger: true, requires_reauth: true }),
      }),
    })
    const { dialog } = await openDetail(fake)

    expect(within(dialog).getByText(/风险：谨慎剧本/)).toBeInTheDocument()
    expect(within(dialog).getByText(/需当前密码/)).toBeInTheDocument()
    await userEvent.click(within(dialog).getByRole('button', { name: '批准' }))
    await waitFor(() =>
      expect(fake.ask).toHaveBeenCalledWith(
        expect.objectContaining({ title: '批准提案', description: '该剧本需要当前密码。' }),
      ),
    )
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/drafts/dr_1/approve')).toHaveLength(1))

    const posted = callsTo(fake.calls, 'POST', '/drafts/dr_1/approve')[0]
    expect(posted.body).toEqual({ confirm: true, detach: true, password: PASSWORD })
    expect(env.toast.success).toHaveBeenCalledWith('已批准并开始执行')
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())

    expect(await screen.findByText('已批准并开始执行')).toBeInTheDocument()
    expect(screen.getByText('r_1')).toBeInTheDocument()
    await waitFor(() =>
      expect(callsTo(fake.calls, 'GET', '/drafts').length).toBeGreaterThanOrEqual(2),
    )

    await userEvent.click(screen.getByRole('button', { name: '查看执行报告' }))
    expect(await screen.findByRole('dialog', { name: /执行结果/ })).toBeInTheDocument()
  })

  it('取消密码框时不发批准请求，对话框保持打开', async () => {
    const fake = setup({
      'GET /drafts': () => ({ items: [draft({ requires_reauth: true })] }),
      'GET /drafts/dr_1': () => ({ draft: draft({ requires_reauth: true }) }),
    })
    fake.ask.mockResolvedValueOnce(null)
    const { dialog } = await openDetail(fake)

    await userEvent.click(within(dialog).getByRole('button', { name: '批准' }))
    await waitFor(() => expect(fake.ask).toHaveBeenCalledTimes(1))
    expect(callsTo(fake.calls, 'POST', '/drafts/dr_1/approve')).toHaveLength(0)
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    expect(env.toast.success).not.toHaveBeenCalled()
  })

  it('普通提案不询问密码，请求体不带 password', async () => {
    const fake = setup({
      'GET /drafts': () => ({ items: [draft()] }),
      'GET /drafts/dr_1': () => ({ draft: draft() }),
      'POST /drafts/dr_1/approve': () => ({
        run: { id: 'r_plain', status: 'queued', report: [] },
        draft: draft({ status: 'approved' }),
      }),
    })
    const { dialog } = await openDetail(fake)

    await userEvent.click(within(dialog).getByRole('button', { name: '批准' }))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/drafts/dr_1/approve')).toHaveLength(1))
    expect(fake.ask).not.toHaveBeenCalled()
    expect(callsTo(fake.calls, 'POST', '/drafts/dr_1/approve')[0].body).toEqual({
      confirm: false,
      detach: true,
    })
  })

  it('批准失败显示服务端原文并保持详情打开', async () => {
    const fake = setup({
      'GET /drafts': () => ({ items: [draft()] }),
      'GET /drafts/dr_1': () => ({ draft: draft() }),
      'POST /drafts/dr_1/approve': () => {
        throw new ApiError({
          kind: 'http',
          status: 400,
          message: '该提案已被处理（可能刚被批准或已过期）',
        })
      },
    })
    const { dialog } = await openDetail(fake)

    await userEvent.click(within(dialog).getByRole('button', { name: '批准' }))
    expect(
      await within(dialog).findByText('该提案已被处理（可能刚被批准或已过期）'),
    ).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    expect(env.toast.success).not.toHaveBeenCalled()
  })
})

describe('拒绝提案', () => {
  it('填写备注后 POST note，成功提示并刷新列表', async () => {
    const fake = setup({
      'GET /drafts': () => ({ items: [draft()] }),
      'GET /drafts/dr_1': () => ({ draft: draft() }),
      'POST /drafts/dr_1/reject': () => ({ ok: true }),
    })
    const { dialog } = await openDetail(fake)

    await userEvent.click(within(dialog).getByRole('button', { name: '拒绝' }))
    const reject = await screen.findByRole('dialog', { name: '拒绝提案' })
    expect(within(reject).getByText(/备份 \/tmp/)).toBeInTheDocument()

    await userEvent.type(within(reject).getByLabelText('备注（可选）'), '重复提议')
    await userEvent.click(within(reject).getByRole('button', { name: '拒绝' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/drafts/dr_1/reject')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/drafts/dr_1/reject')[0].body).toEqual({ note: '重复提议' })
    expect(env.toast.success).toHaveBeenCalledWith('已拒绝提案')
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: '拒绝提案' })).toBeNull(),
    )
    await waitFor(() =>
      expect(callsTo(fake.calls, 'GET', '/drafts').length).toBeGreaterThanOrEqual(2),
    )
  })

  it('备注留空也提交空字符串', async () => {
    const fake = setup({
      'GET /drafts': () => ({ items: [draft()] }),
      'GET /drafts/dr_1': () => ({ draft: draft() }),
      'POST /drafts/dr_1/reject': () => ({ ok: true }),
    })
    const { dialog } = await openDetail(fake)

    await userEvent.click(within(dialog).getByRole('button', { name: '拒绝' }))
    const reject = await screen.findByRole('dialog', { name: '拒绝提案' })
    await userEvent.click(within(reject).getByRole('button', { name: '拒绝' }))

    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/drafts/dr_1/reject')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/drafts/dr_1/reject')[0].body).toEqual({ note: '' })
  })
})