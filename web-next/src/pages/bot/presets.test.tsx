import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { makeFakeAgentApi } from '@/test/agent-fixtures'
import type { BotPreset } from '@/lib/agent/presets'

const env = vi.hoisted(() => ({ services: null as unknown }))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: { success: vi.fn(), error: vi.fn() }, Toaster: () => null }))

import { PresetsPanel } from './presets'

const preset_a: BotPreset = {
  id: 'preset_a', name: '例行巡检', instructions: '先读取系统概况，再检查磁盘与负载。', created_at: 1, updated_at: 100,
}
const preset_b: BotPreset = {
  id: 'preset_b', name: '备份前检查', instructions: '确认备份目录空间充足，再创建备份提案。', created_at: 2, updated_at: 200,
}

let presets: BotPreset[] = []
let created = 0

function setup(initial: BotPreset[] = [preset_a, preset_b]) {
  presets = initial.map((item) => ({ ...item }))
  created = 0
  const fake = makeFakeAgentApi({ handlers: {
    '/presets': (call: { method: string; body?: unknown }) => {
      if (call.method === 'POST') {
        const body = call.body as { name: string; instructions: string }
        created += 1
        const item: BotPreset = {
          id: 'preset_new_' + created, name: body.name, instructions: body.instructions,
          created_at: 50, updated_at: 50,
        }
        presets.push(item)
        return { item }
      }
      return { items: presets.slice().sort((a, b) => b.updated_at - a.updated_at).map((item) => ({ ...item })) }
    },
    '/presets/preset_a': (call: { method: string; body?: unknown }) => {
      if (call.method === 'RAW') {
        const item = presets.find((entry) => entry.id === 'preset_a')!
        Object.assign(item, call.body as Partial<BotPreset>, { updated_at: 300 })
        return { item: { ...item } }
      }
      if (call.method === 'DELETE') {
        presets = presets.filter((entry) => entry.id !== 'preset_a')
        return { ok: true }
      }
      return { ok: true }
    },
  } })
  env.services = { status: 'authed', api: fake.api, runs: {} }
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  const wrap = (node: React.ReactNode) => (
    <QueryClientProvider client={client}><MemoryRouter>{node}</MemoryRouter></QueryClientProvider>
  )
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

beforeEach(() => { vi.clearAllMocks() })
afterEach(() => { cleanup() })

describe('presets page', () => {
  it('列出真实预设、更新时间与指令摘要', async () => {
    const { wrap } = setup()
    render(wrap(<PresetsPanel />))
    expect(await screen.findByText('例行巡检')).toBeInTheDocument()
    const card = screen.getByText('例行巡检').closest('li')!
    expect(card).toHaveAttribute('data-preset-id', 'preset_a')
    expect(card).toHaveAttribute('data-slot', 'item')
    expect(within(card).getByText('先读取系统概况，再检查磁盘与负载。')).toBeInTheDocument()
    expect(within(card).getByText(/更新于/)).toBeInTheDocument()
    expect(within(card).getByRole('button', { name: '编辑预设 例行巡检' })).toBeInTheDocument()
    expect(within(card).getByRole('button', { name: '删除预设 例行巡检' })).toBeInTheDocument()
    expect(screen.getByText('备份前检查')).toBeInTheDocument()
  })

  it('新建预设成功后 POST 完整输入并关闭弹窗', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<PresetsPanel />))
    await screen.findByText('例行巡检')
    await user.click(screen.getByRole('button', { name: '新建预设' }))
    const dialog = await screen.findByRole('dialog', { name: '新建预设' })
    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '新巡检模板' } })
    fireEvent.change(within(dialog).getByLabelText('指令'), { target: { value: '按顺序检查磁盘、内存与负载。' } })
    expect(within(dialog).getByText('5/80')).toBeInTheDocument()
    expect(within(dialog).getByText('14/4000')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '保存预设' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(await screen.findByText('新巡检模板')).toBeInTheDocument()
    const post = fake.calls.find((call) => call.method === 'POST' && call.path === '/presets')
    expect(post?.body).toEqual({ name: '新巡检模板', instructions: '按顺序检查磁盘、内存与负载。' })
  })

  it('编辑保存只 PATCH 变更字段', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<PresetsPanel />))
    await screen.findByText('例行巡检')
    await user.click(screen.getByRole('button', { name: '编辑预设 例行巡检' }))
    const dialog = await screen.findByRole('dialog', { name: '编辑预设' })
    fireEvent.change(within(dialog).getByLabelText('指令'), { target: { value: '只改指令文本' } })
    await user.click(within(dialog).getByRole('button', { name: '保存预设' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'RAW' && call.path === '/presets/preset_a')).toBe(true))
    const patch = fake.calls.find((call) => call.method === 'RAW' && call.path === '/presets/preset_a')
    expect(patch?.body).toEqual({ instructions: '只改指令文本' })
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(await screen.findByText('只改指令文本')).toBeInTheDocument()
  })

  it('删除需要确认并说明不影响已保存的 Bot', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    render(wrap(<PresetsPanel />))
    await screen.findByText('例行巡检')
    await user.click(screen.getByRole('button', { name: '删除预设 例行巡检' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/只删除模板，不影响已保存的 Bot/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '删除预设' }))
    await waitFor(() => expect(fake.calls.some((call) => call.method === 'DELETE' && call.path === '/presets/preset_a')).toBe(true))
    await waitFor(() => expect(screen.queryByText('例行巡检')).toBeNull())
    expect(screen.getByText('备份前检查')).toBeInTheDocument()
  })

  it('空状态给出新建入口', async () => {
    const user = userEvent.setup()
    const { wrap } = setup([])
    render(wrap(<PresetsPanel />))
    expect(await screen.findByText('还没有预设')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '新建第一个预设' }))
    expect(await screen.findByRole('dialog', { name: '新建预设' })).toBeInTheDocument()
  })

  it('invalid_preset 显示安全提示且清空输入，不回显密钥', async () => {
    const user = userEvent.setup()
    const { fake, wrap } = setup()
    fake.api.post = vi.fn().mockRejectedValue(new ApiError({
      kind: 'http', status: 400, code: 'invalid_preset', message: 'invalid: sk-do-not-echo',
    }))
    render(wrap(<PresetsPanel />))
    await screen.findByText('例行巡检')
    await user.click(screen.getByRole('button', { name: '新建预设' }))
    const dialog = await screen.findByRole('dialog', { name: '新建预设' })
    fireEvent.change(within(dialog).getByLabelText('名称'), { target: { value: '密钥模板' } })
    fireEvent.change(within(dialog).getByLabelText('指令'), { target: { value: 'sk-do-not-echo' } })
    await user.click(within(dialog).getByRole('button', { name: '保存预设' }))
    expect((await screen.findAllByRole('alert')).some((node) => node.textContent?.includes('疑似密钥'))).toBe(true)
    expect(screen.queryByDisplayValue('sk-do-not-echo')).toBeNull()
    expect(screen.queryByDisplayValue('密钥模板')).toBeNull()
    expect(screen.queryByText(/sk-do-not-echo/)).toBeNull()
    expect(screen.getByRole('dialog', { name: '新建预设' })).toBeInTheDocument()
  })
})
