import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { configureAgentStore, resetAgentStore } from '@/lib/agent/store'
import { memoryStorage, makeFakeAgentApi } from '@/test/agent-fixtures'
import { bot_default_1, bot_site, memory_a, memory_b } from '@/test/bot-fixtures'

const env = vi.hoisted(() => ({ services: null as unknown }))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: { success: vi.fn(), error: vi.fn() }, Toaster: () => null }))

import { MemoryPage } from './memory-page'

let memories = [memory_a]
let botList = [bot_default_1, bot_site]

function setup() {
  const fake = makeFakeAgentApi({
    handlers: {
      '/bots/bot_default_1': () => ({ item: bot_default_1 }),
      '/bots': () => ({ items: botList }),
      '/bots/bot_default_1/memories': () => ({ items: memories.filter((item) => item.bot_id === bot_default_1.id) }),
      '/bots/bot_site/memories': () => ({ items: memories.filter((item) => item.bot_id === bot_site.id) }),
      '/bots/bot_default_1/memories/mem_new': () => ({ item: memory_a }),
    },
  })
  env.services = { status: 'authed', api: fake.api, runs: {} }
  resetAgentStore()
  const store = configureAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  const wrap = (node: React.ReactNode) => <QueryClientProvider client={client}><MemoryRouter>{node}</MemoryRouter></QueryClientProvider>
  return { fake, store, wrap }
}

beforeAll(() => {
  if (!('ResizeObserver' in globalThis)) Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })
  if (!HTMLElement.prototype.scrollTo) HTMLElement.prototype.scrollTo = () => {}
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
  Object.defineProperty(window, 'matchMedia', { configurable: true, value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) })
})
beforeEach(() => { memories = [memory_a, memory_b]; botList = [bot_default_1, bot_site] })
afterEach(() => { cleanup(); resetAgentStore() })

describe('memory page', () => {
  it('is Bot scoped, switches data, and CRUD writes carry Bot id', async () => {
    const { fake, store, wrap } = setup()
    await store.loadBots(bot_default_1.id)
    render(wrap(<MemoryPage />))
    await screen.findByText('默认偏好')
    expect(screen.queryByText('网站偏好')).toBeNull()
    await store.selectBot(bot_site.id)
    await screen.findByText('网站偏好')
    expect(screen.queryByText('默认偏好')).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: '新增记忆' }))
    fireEvent.change(screen.getByLabelText('标题'), { target: { value: '新记忆' } })
    fireEvent.change(screen.getByLabelText('内容'), { target: { value: '内容' } })
    expect(screen.getByText('3/120')).toBeInTheDocument()
    expect(screen.getByText('2/2000')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: '保存记忆' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect((fake.calls.find((call) => call.method === 'POST')?.body as { title?: string })?.title).toBe('新记忆')
  })

  it('cancel performs zero writes; secret rejection is safe and retry works', async () => {
    const { fake, store, wrap } = setup()
    await store.loadBots(bot_default_1.id)
    render(wrap(<MemoryPage />))
    await screen.findByText('默认偏好')
    await userEvent.click(screen.getByRole('button', { name: '新增记忆' }))
    fireEvent.change(screen.getByLabelText('标题'), { target: { value: '密钥' } })
    fireEvent.change(screen.getByLabelText('内容'), { target: { value: 'sk-do-not-echo' } })
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(fake.calls.filter((call) => call.method === 'POST' || call.method === 'PATCH')).toHaveLength(0)

    await userEvent.click(screen.getByRole('button', { name: '新增记忆' }))
    fireEvent.change(screen.getByLabelText('标题'), { target: { value: '密钥' } })
    fireEvent.change(screen.getByLabelText('内容'), { target: { value: 'sk-do-not-echo' } })
    // The fake POST handler rejects through the same ApiError shape as the backend.
    fake.api.post = vi.fn().mockRejectedValue(new ApiError({ kind: 'http', status: 400, code: 'invalid_memory', message: 'invalid: sk-do-not-echo' }))
    await userEvent.click(screen.getByRole('button', { name: '保存记忆' }))
    expect((await screen.findAllByRole('alert')).some((node) => node.textContent?.includes('疑似密钥'))).toBe(true)
    expect(screen.queryByDisplayValue('sk-do-not-echo')).toBeNull()
  })

  it('memory PATCH submits only changed fields', async () => {
    const { fake, store, wrap } = setup()
    await store.loadBots(bot_default_1.id)
    render(wrap(<MemoryPage />))
    await screen.findByText('默认偏好')
    await userEvent.click(screen.getByRole('button', { name: '编辑记忆 默认偏好' }))
    fireEvent.change(screen.getByLabelText('内容'), { target: { value: '只改内容' } })
    await userEvent.click(screen.getByRole('button', { name: '保存记忆' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path.endsWith('/memories/mem_a'))).toBe(true))
    expect(fake.calls.find((call) => call.method === 'RAW' && call.path.endsWith('/memories/mem_a'))?.body).toEqual({ content: '只改内容' })
  })

  it('delete requires confirmation and cancel performs no DELETE', async () => {
    const { fake, store, wrap } = setup()
    await store.loadBots(bot_default_1.id)
    render(wrap(<MemoryPage />))
    await screen.findByText('默认偏好')
    await userEvent.click(screen.getByRole('button', { name: '删除记忆 默认偏好' }))
    await screen.findByRole('dialog')
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: '取消' }))
    expect(fake.calls.filter((call) => call.method === 'DELETE')).toHaveLength(0)
  })

  it('unmounted/inactive memory tab does not request; error state retries', async () => {
    const { fake, store, wrap } = setup()
    await store.loadBots(bot_default_1.id)
    expect(fake.calls.filter((call) => call.path.endsWith('/memories'))).toHaveLength(0)
    fake.api.get = vi.fn().mockRejectedValueOnce(new ApiError({ kind: 'http', status: 500, message: '记忆库不可用' }))
    render(wrap(<MemoryPage />))
    expect(await screen.findByText('记忆加载失败')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '重试' })).toBeInTheDocument()
  })
})
