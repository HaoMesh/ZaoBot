import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { Api } from '@/lib/api'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))
vi.mock('@/lib/queries', () => ({
  useSystemInfo: () => ({
    data: { hostname: 'srv-old', timezone: 'UTC' },
    isPending: false,
    isError: false,
    error: null,
    refetch: vi.fn(),
  }),
}))

import { SystemSection } from './system-section'

function setup() {
  const calls: Array<{ method: string; path: string; body?: unknown }> = []
  const api = {
    get: vi.fn(async (path: string) => {
      calls.push({ method: 'GET', path })
      if (path === '/system/timezones') return { items: ['UTC', 'Asia/Shanghai'], note: null }
      return {}
    }),
    put: vi.fn(async (path: string, body?: unknown) => {
      calls.push({ method: 'PUT', path, body })
      return { ok: true }
    }),
  } as unknown as Api
  const ask = vi.fn(async () => 'Admin-12345')
  env.services = { api, status: 'authed', reauth: { ask } }
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: 0 } } })
  const view = render(
    <QueryClientProvider client={client}>
      <SystemSection />
    </QueryClientProvider>,
  )
  return { api, ask, calls, ...view }
}

beforeEach(() => {
  env.toast.success.mockClear()
  env.toast.error.mockClear()
})

describe('设置 → 系统身份', () => {
  it('当前主机名 code 用 break-all，窄屏不横向溢出', () => {
    setup()
    const current = screen.getByText('srv-old')
    const code = current.tagName === 'CODE' ? current : current.closest('code')
    expect(code).not.toBeNull()
    expect(code?.className).toContain('break-all')
    expect(code?.closest('p')?.className).toContain('min-w-0')
  })

  it('显示当前主机名/时区；非法主机名不弹密码框', async () => {
    const fake = setup()
    expect(screen.getByText('srv-old')).toBeInTheDocument()
    expect(screen.getByText('UTC')).toBeInTheDocument()
    const input = screen.getByLabelText('新主机名')
    await userEvent.setup().clear(input)
    await userEvent.setup().type(input, '-bad')
    await userEvent.setup().click(screen.getByRole('button', { name: '保存主机名' }))
    expect(await screen.findByText(/不能以连字符开头/)).toBeInTheDocument()
    expect(fake.ask).not.toHaveBeenCalled()
    expect(fake.api.put).not.toHaveBeenCalled()
  })

  it('修改主机名先要当前密码，再 PUT 固定字段', async () => {
    const fake = setup()
    const user = userEvent.setup()
    const input = screen.getByLabelText('新主机名')
    await user.clear(input)
    await user.type(input, 'srv-new.example.com')
    await user.click(screen.getByRole('button', { name: '保存主机名' }))
    await waitFor(() => expect(fake.api.put).toHaveBeenCalledWith('/system/hostname', {
      hostname: 'srv-new.example.com',
      password: 'Admin-12345',
    }))
    expect(fake.ask).toHaveBeenCalledTimes(1)
    expect(env.toast.success).toHaveBeenCalledWith('主机名已修改为 srv-new.example.com')
  })

  it('时区列表来自后端，保存时区走独立接口', async () => {
    const fake = setup()
    const user = userEvent.setup()
    const input = screen.getByLabelText('系统时区')
    await waitFor(() => expect(fake.calls).toContainEqual({ method: 'GET', path: '/system/timezones' }))
    await user.clear(input)
    await user.type(input, 'Asia/Shanghai')
    await user.click(screen.getByRole('button', { name: '保存时区' }))
    await waitFor(() => expect(fake.api.put).toHaveBeenCalledWith('/system/timezone', {
      timezone: 'Asia/Shanghai',
      password: 'Admin-12345',
    }))
    expect(env.toast.success).toHaveBeenCalledWith('系统时区已修改为 Asia/Shanghai')
  })
})
