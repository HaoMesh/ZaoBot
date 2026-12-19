import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { configureAgentStore, resetAgentStore } from '@/lib/agent/store'
import { makeFakeAgentApi, memoryStorage } from '@/test/agent-fixtures'
import type { KnowledgeDocument } from '@/lib/agent/bots'

const env = vi.hoisted(() => ({ services: null as unknown }))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: { success: vi.fn(), error: vi.fn() }, Toaster: () => null }))

import { KnowledgePage } from './knowledge'
import { toast } from '@/lib/toast'

const doc_a: KnowledgeDocument = {
  id: 'k_a', title: '磁盘检查手册',
  content: '先看 `df -h`，再检查 inode。', enabled: true, created_at: 1, updated_at: 10,
}
const doc_b: KnowledgeDocument = {
  id: 'k_b', title: '备份说明',
  content: '# 备份\n\n每天 03:00 执行。', enabled: false, created_at: 1, updated_at: 20,
}

let docs: KnowledgeDocument[] = []
let patchError: Error | null = null
let created = 0

function setup(initial: KnowledgeDocument[] = [doc_a, doc_b]) {
  docs = initial.map((item) => ({ ...item }))
  created = 0
  patchError = null
  const fake = makeFakeAgentApi({ handlers: {
    '/knowledge': (call: { method: string; body?: unknown }) => {
      if (call.method === 'POST') {
        const body = call.body as { title: string; content: string; enabled?: boolean }
        created += 1
        const item: KnowledgeDocument = {
          id: 'k_new_' + created, title: body.title,
          content: body.content, enabled: body.enabled !== false, created_at: 30, updated_at: 30,
        }
        docs.push(item)
        return { item }
      }
      return { items: docs.map((item) => ({ ...item })) }
    },
    '/knowledge/k_a': (call: { method: string; body?: unknown }) => {
      if (call.method === 'RAW') {
        if (patchError) throw patchError
        const item = docs.find((entry) => entry.id === 'k_a')!
        Object.assign(item, call.body as Partial<KnowledgeDocument>, { updated_at: 31 })
        return { item: { ...item } }
      }
      if (call.method === 'DELETE') {
        docs = docs.filter((entry) => entry.id !== 'k_a')
        return { ok: true }
      }
      return { ok: true }
    },
    '/knowledge/k_b': (call: { method: string; body?: unknown }) => {
      if (call.method === 'RAW') {
        if (patchError) throw patchError
        const item = docs.find((entry) => entry.id === 'k_b')!
        Object.assign(item, call.body as Partial<KnowledgeDocument>, { updated_at: 32 })
        return { item: { ...item } }
      }
      return { ok: true }
    },
  } })
  env.services = { status: 'authed', api: fake.api, runs: {} }
  resetAgentStore()
  const store = configureAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  const wrap = (node: React.ReactNode) => (
    <QueryClientProvider client={client}><MemoryRouter>{node}</MemoryRouter></QueryClientProvider>
  )
  return { fake, store, wrap }
}

beforeAll(() => {
  if (!('ResizeObserver' in globalThis)) Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })
  if (!HTMLElement.prototype.scrollTo) Object.defineProperty(HTMLElement.prototype, 'scrollTo', { configurable: true, value: () => {} })
  if (!HTMLElement.prototype.hasPointerCapture) Object.defineProperty(HTMLElement.prototype, 'hasPointerCapture', { configurable: true, value: () => false })
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
  Object.defineProperty(window, 'matchMedia', { configurable: true, value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) })
})

beforeEach(() => {
  vi.clearAllMocks()
  resetAgentStore()
})
afterEach(() => { cleanup(); resetAgentStore() })

describe('knowledge page', () => {
  it('列出全局知识库文档与启用状态', async () => {
    const { wrap } = setup()
    render(wrap(<KnowledgePage />))
    expect(await screen.findByText('磁盘检查手册')).toBeInTheDocument()
    const enabledCard = screen.getByText('磁盘检查手册').closest('li')!
    expect(enabledCard).toHaveAttribute('data-knowledge-id', 'k_a')
    expect(enabledCard).toHaveAttribute('data-slot', 'item')
    expect(within(enabledCard).getByText('已启用')).toBeInTheDocument()
    expect(within(enabledCard).getByRole('switch', { name: '启用知识 磁盘检查手册' })).toBeChecked()
    expect(within(enabledCard).getByText(/更新于/)).toBeInTheDocument()
    const disabledCard = screen.getByText('备份说明').closest('li')!
    expect(within(disabledCard).getByText('已停用')).toBeInTheDocument()
    expect(within(disabledCard).getByRole('switch', { name: '启用知识 备份说明' })).not.toBeChecked()
  })

  it('有启用文档时显示注入摘要，展开只列出启用标题', async () => {
    const user = userEvent.setup()
    const { wrap } = setup()
    render(wrap(<KnowledgePage />))
    await screen.findByText('磁盘检查手册')
    const trigger = screen.getByRole('button', { name: '对话时注入的文档（1）' })
    expect(trigger).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByRole('list', { name: '对话时注入的文档标题' })).toBeNull()
    await user.click(trigger)
    expect(trigger).toHaveAttribute('aria-expanded', 'true')
    const injected = await screen.findByRole('list', { name: '对话时注入的文档标题' })
    expect(within(injected).getByText('磁盘检查手册')).toBeInTheDocument()
    expect(within(injected).queryByText('备份说明')).toBeNull()
  })

  it('没有启用文档时不显示注入摘要', async () => {
    const { wrap } = setup([{ ...doc_a, enabled: false }, doc_b])
    render(wrap(<KnowledgePage />))
    await screen.findByText('磁盘检查手册')
    expect(screen.queryByRole('button', { name: /对话时注入的文档/ })).toBeNull()
  })

  it('新建文档成功后列表出现', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<KnowledgePage />))
    await screen.findByText('磁盘检查手册')
    await user.click(screen.getByRole('button', { name: '新建文档' }))
    const dialog = await screen.findByRole('dialog')
    fireEvent.change(within(dialog).getByLabelText('标题'), { target: { value: '新文档' } })
    fireEvent.change(within(dialog).getByLabelText('内容'), { target: { value: '## 步骤\n\n1. 检查' } })
    expect(within(dialog).getByText('3/120')).toBeInTheDocument()
    expect(within(dialog).getByTestId('knowledge-preview')).toHaveTextContent('步骤')
    await user.click(within(dialog).getByRole('button', { name: '保存文档' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(await screen.findByText('新文档')).toBeInTheDocument()
    const post = fake.calls.find((call) => call.method === 'POST' && call.path === '/knowledge')
    expect(post?.body).toMatchObject({ title: '新文档', content: '## 步骤\n\n1. 检查' })
  })

  it('编辑保存只 PATCH 变更字段', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<KnowledgePage />))
    await screen.findByText('磁盘检查手册')
    await user.click(screen.getByRole('button', { name: '编辑知识 磁盘检查手册' }))
    const dialog = await screen.findByRole('dialog')
    fireEvent.change(within(dialog).getByLabelText('内容'), { target: { value: '只改正文' } })
    await user.click(within(dialog).getByRole('button', { name: '保存文档' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path === '/knowledge/k_a')).toBe(true))
    const patch = fake.calls.find((call) => call.method === 'RAW' && call.path === '/knowledge/k_a')
    expect(patch?.body).toEqual({ content: '只改正文' })
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('Switch 切换调用 PATCH，失败回滚并提示', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<KnowledgePage />))
    await screen.findByText('备份说明')
    await user.click(screen.getByRole('switch', { name: '启用知识 备份说明' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path === '/knowledge/k_b')).toBe(true))
    expect(fake.calls.find((call) => call.method === 'RAW' && call.path === '/knowledge/k_b')?.body).toEqual({ enabled: true })
    await waitFor(() => expect(screen.getByRole('switch', { name: '启用知识 备份说明' })).toBeChecked())

    patchError = new ApiError({ kind: 'http', status: 400, code: 'invalid_knowledge', message: 'raw' })
    await user.click(screen.getByRole('switch', { name: '启用知识 备份说明' }))
    await waitFor(() => expect(toast.error).toHaveBeenCalled())
    const card = screen.getByText('备份说明').closest('li')!
    expect(within(card).getByRole('switch', { name: '启用知识 备份说明' })).toBeChecked()
    expect(within(card).getByText('已启用')).toBeInTheDocument()
  })

  it('删除需要确认并移除文档', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<KnowledgePage />))
    await screen.findByText('磁盘检查手册')
    await user.click(screen.getByRole('button', { name: '删除知识 磁盘检查手册' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/都不再注入/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '删除文档' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'DELETE' && call.path === '/knowledge/k_a')).toBe(true))
    await waitFor(() => expect(screen.queryByText('磁盘检查手册')).toBeNull())
  })

  it('空状态给出新建入口', async () => {
    const user = userEvent.setup()
    const { wrap } = setup([])
    render(wrap(<KnowledgePage />))
    expect(await screen.findByText('还没有知识文档')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '新建第一篇文档' }))
    expect(await screen.findByRole('dialog')).toBeInTheDocument()
  })

  it('invalid_knowledge 显示安全提示且不回显输入', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    fake.api.post = vi.fn().mockRejectedValue(new ApiError({
      kind: 'http', status: 400, code: 'invalid_knowledge', message: 'invalid: sk-do-not-echo',
    }))
    render(wrap(<KnowledgePage />))
    await screen.findByText('磁盘检查手册')
    await user.click(screen.getByRole('button', { name: '新建文档' }))
    const dialog = await screen.findByRole('dialog')
    fireEvent.change(within(dialog).getByLabelText('标题'), { target: { value: '密钥' } })
    fireEvent.change(within(dialog).getByLabelText('内容'), { target: { value: 'sk-do-not-echo' } })
    await user.click(within(dialog).getByRole('button', { name: '保存文档' }))
    expect((await screen.findAllByRole('alert')).some((node) => node.textContent?.includes('疑似密钥'))).toBe(true)
    expect(screen.queryByDisplayValue('sk-do-not-echo')).toBeNull()
    expect(screen.queryByText(/sk-do-not-echo/)).toBeNull()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
  })
})
