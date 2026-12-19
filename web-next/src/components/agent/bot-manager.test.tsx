import { cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { configureAgentStore, resetAgentStore } from '@/lib/agent/store'
import { makeFakeAgentApi, memoryStorage } from '@/test/agent-fixtures'
import { bot_default_1 } from '@/test/bot-fixtures'
import type { Bot, BotInput } from '@/lib/agent/bots'
import type { BotPreset } from '@/lib/agent/presets'

const env = vi.hoisted(() => ({ services: null as unknown }))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: { success: vi.fn(), error: vi.fn() }, Toaster: () => null }))

import { BotManager } from './bot-manager'

const preset_ops: BotPreset = {
  id: 'preset_ops', name: '例行巡检', instructions: '先读取系统概况，再检查磁盘、内存与负载。', created_at: 1, updated_at: 2,
}

let bots: Bot[] = []

function setup(presetItems: BotPreset[] = [preset_ops]) {
  bots = [{ ...bot_default_1, capabilities: { ...bot_default_1.capabilities }, limits: { ...bot_default_1.limits } }]
  const fake = makeFakeAgentApi({ handlers: {
    '/bots': (call: { method: string }) => (call.method === 'GET' ? { items: bots.map((bot) => ({ ...bot })) } : {}),
    '/bots/bot_default_1': (call: { method: string; body?: unknown }) => {
      if (call.method === 'RAW') {
        bots = [{ ...bots[0], ...(call.body as Partial<Bot>) }]
        return { item: bots[0] }
      }
      return { item: bots[0] }
    },
    '/presets': { items: presetItems },
  } })
  env.services = { status: 'authed', api: fake.api, runs: {} }
  resetAgentStore()
  configureAgentStore({ api: fake.api, storage: memoryStorage(), viewportWidth: 1440 })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  const wrap = (node: React.ReactNode) => <QueryClientProvider client={client}>{node}</QueryClientProvider>
  return { fake, wrap }
}

beforeAll(() => {
  if (!('ResizeObserver' in globalThis)) Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })
  if (!HTMLElement.prototype.scrollTo) Object.defineProperty(HTMLElement.prototype, 'scrollTo', { configurable: true, value: () => {} })
  if (!HTMLElement.prototype.hasPointerCapture) Object.defineProperty(HTMLElement.prototype, 'hasPointerCapture', { configurable: true, value: () => false })
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
  Object.defineProperty(window, 'matchMedia', { configurable: true, value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) })
})

beforeEach(() => { resetAgentStore() })
afterEach(() => { cleanup(); resetAgentStore() })

describe('bot manager presets', () => {
  it('载入预设只填入指令，保存时能力与上限不变', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<BotManager open onOpenChange={() => {}} />))

    const manager = await screen.findByRole('dialog', { name: 'Bot 设置' })
    await within(manager).findByText('默认 Bot')
    await user.click(within(manager).getByRole('button', { name: '编辑 Bot 默认 Bot' }))

    const editor = await screen.findByRole('dialog', { name: '编辑 Bot' })
    const select = await within(editor).findByRole('combobox', { name: '载入预设' })
    await user.selectOptions(select, preset_ops.id)

    expect(select).toHaveValue(preset_ops.id)
    expect(within(editor).getByLabelText('管理员指令')).toHaveValue(preset_ops.instructions)
    expect(within(editor).getByText('预设只填指令文本，能力上限仍由本弹窗和后端决定。')).toBeInTheDocument()

    await user.click(within(editor).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path === '/bots/bot_default_1')).toBe(true))

    const patch = fake.calls.find((call) => call.method === 'RAW' && call.path === '/bots/bot_default_1')
    const body = patch?.body as BotInput
    expect(body.instructions).toBe(preset_ops.instructions)
    expect(body.capabilities).toEqual(bot_default_1.capabilities)
    expect(body.limits).toEqual(bot_default_1.limits)
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '编辑 Bot' })).toBeNull())
  })

  it('没有预设时不渲染载入行', async () => {
    const user = userEvent.setup()
    const { wrap } = setup([])
    render(wrap(<BotManager open onOpenChange={() => {}} />))
    const manager = await screen.findByRole('dialog', { name: 'Bot 设置' })
    await within(manager).findByText('默认 Bot')
    await user.click(within(manager).getByRole('button', { name: '编辑 Bot 默认 Bot' }))
    const editor = await screen.findByRole('dialog', { name: '编辑 Bot' })
    expect(within(editor).queryByRole('combobox', { name: '载入预设' })).toBeNull()
  })
})
