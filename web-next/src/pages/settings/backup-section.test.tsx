/* 设置 → 备份：列表、创建、校验、下载票据、删除与停机恢复说明。
 * 网络全部用假 API；startBackupDownload 被替身接住，不在 jsdom 里导航。 */

import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
  startDownload: vi.fn(),
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))
vi.mock('@/lib/backups', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/backups')>()
  return { ...actual, startBackupDownload: env.startDownload }
})

import { BackupSection } from './backup-section'

const FILE = 'zaobot-backup-20261129-120000-abcd1234-0.zaobotbackup'
const PASSWORD = 'current-password'
const PASSPHRASE = 'correct horse battery staple'

interface Call {
  method: 'GET' | 'POST' | 'DELETE'
  path: string
  body?: Record<string, unknown>
  options?: Record<string, unknown>
}
type Handler = (call: Call) => unknown

function makeApi(handlers: Record<string, Handler>) {
  const calls: Call[] = []
  function invoke(call: Call): Promise<unknown> {
    const handler = handlers[call.method + ' ' + call.path]
    if (!handler) {
      return Promise.reject(
        new ApiError({ kind: 'http', status: 404, message: '没有处理 ' + call.method + ' ' + call.path }),
      )
    }
    try {
      return Promise.resolve(handler(call))
    } catch (error) {
      return Promise.reject(error)
    }
  }
  const api = {
    get: (path: string, options?: Record<string, unknown>) => {
      const call: Call = { method: 'GET', path, options }
      calls.push(call)
      return invoke(call)
    },
    post: (path: string, body?: Record<string, unknown>, options?: Record<string, unknown>) => {
      const call: Call = { method: 'POST', path, body, options }
      calls.push(call)
      return invoke(call)
    },
    del: (path: string, body?: Record<string, unknown>) => {
      const call: Call = { method: 'DELETE', path, body }
      calls.push(call)
      return invoke(call)
    },
  }
  return { api: api as unknown as Api, calls }
}

function item(overrides: Record<string, unknown> = {}) {
  return {
    file: FILE,
    bytes: 2048,
    modified_at: 1_800_000_000,
    ...overrides,
  }
}

function listBody(items: Array<Record<string, unknown>> = [item()]) {
  return {
    dir: '/var/lib/zaobot-backups',
    data_dir: '/var/lib/zaobot',
    items,
    truncated: false,
    warning: '备份包含主密钥，泄露等于泄露全部凭证。',
  }
}

const INSPECTION = {
  file: FILE,
  bytes: 2048,
  sha256: 'a'.repeat(64),
  schema_version: 17,
  total_files: 8,
  created_at: '2026-11-29T12:00:00Z',
  hostname: 'srv-1',
  zaobot_version: '1.9.2',
  counts: [
    { name: 'zaobot.db', count: 1 },
    { name: 'master.key', count: 1 },
  ],
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ 'GET /backups': () => listBody(), ...overrides })
  const ask = vi.fn(async () => PASSWORD)
  env.services = {
    status: 'authed',
    api: fake.api,
    user: { username: 'admin' },
    reauth: { ask },
  }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 }, mutations: { retry: 0 } },
  })
  const view = render(
    <QueryClientProvider client={client}>
      <BackupSection />
    </QueryClientProvider>,
  )
  return { ...fake, ask, ...view }
}

function callsTo(calls: Call[], method: Call['method'], path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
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
  env.startDownload.mockClear()
  vi.useRealTimers()
})

describe('面板完整备份', () => {
  it('列出备份、显示保存目录与恢复命令；恢复只给 CLI，不调接口', async () => {
    const fake = setup()
    expect(await screen.findByText(FILE)).toBeInTheDocument()
    expect(screen.getByText('2.0 KB')).toBeInTheDocument()
    expect(screen.getByText('/var/lib/zaobot-backups')).toBeInTheDocument()
    expect(screen.getByText('加密')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'GET', '/backups')).toHaveLength(1)

    await userEvent.setup().click(screen.getByRole('button', { name: '恢复说明' }))
    const dialog = await screen.findByRole('dialog', { name: '停机恢复说明' })
    const command = dialog.querySelector('[data-slot="code-block-content"]')?.textContent ?? ''
    expect(command).toContain('systemctl stop zaobot')
    expect(command).toContain('/usr/local/bin/zaobot restore')
    expect(command).toContain('/var/lib/zaobot-backups/' + FILE)
    expect(command).toContain("--data-dir '/var/lib/zaobot'")
    expect(command).not.toContain('/api/')
    expect(fake.calls.some((call) => call.path.includes('/restore'))).toBe(false)
  })

  it('创建：校验口令确认，先要当前密码，POST 后刷新清单', async () => {
    let items: Array<Record<string, unknown>> = []
    const fake = setup({
      'GET /backups': () => listBody(items),
      'POST /backups': () => {
        items = [item()]
        return {
          file: FILE,
          bytes: 2048,
          sha256: 'a'.repeat(64),
          schema_version: 17,
          created_at: '2026-11-29T12:00:00Z',
          total_files: 8,
          weak_passphrase: false,
          checkpoint_waited: false,
        }
      },
    })
    const user = userEvent.setup()
    await screen.findByText('还没有面板完整备份')
    await user.click(screen.getByRole('button', { name: '创建备份' }))

    await user.type(screen.getByLabelText('备份口令'), PASSPHRASE)
    await user.type(screen.getByLabelText('再次输入口令'), PASSPHRASE + 'x')
    await user.click(screen.getByRole('button', { name: '创建并加密' }))
    expect(await screen.findByText('两次输入的口令不一致。')).toBeInTheDocument()
    expect(fake.ask).not.toHaveBeenCalled()

    await user.clear(screen.getByLabelText('再次输入口令'))
    await user.type(screen.getByLabelText('再次输入口令'), PASSPHRASE)
    await user.click(screen.getByRole('button', { name: '创建并加密' }))

    await waitFor(() => expect(fake.ask).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(callsTo(fake.calls, 'POST', '/backups')).toHaveLength(1))
    expect(callsTo(fake.calls, 'POST', '/backups')[0].body).toEqual({
      password: PASSWORD,
      passphrase: PASSPHRASE,
    })
    expect(callsTo(fake.calls, 'POST', '/backups')[0].options).toEqual({ timeoutMs: 0 })
    expect(await screen.findByText(/已创建 zaobot-backup-/)).toBeInTheDocument()
    expect(env.toast.success).toHaveBeenCalledWith('已创建加密备份 ' + FILE)
    expect(await screen.findByText(FILE)).toBeInTheDocument()
    const after = callsTo(fake.calls, 'GET', '/backups').length
    expect(after).toBeGreaterThanOrEqual(2)
  })

  it('校验：口令正确显示 schema/内容；错误口令显示后端原文', async () => {
    let fail = false
    const fake = setup({
      ['POST /backups/' + FILE + '/verify']: () => {
        if (fail) throw new ApiError({ kind: 'http', status: 400, message: '校验失败：口令不正确或备份已损坏' })
        return INSPECTION
      },
    })
    const user = userEvent.setup()
    await screen.findByText(FILE)
    await user.click(screen.getByRole('button', { name: '校验' }))
    await user.type(screen.getByLabelText('备份口令'), PASSPHRASE)
    await user.click(screen.getByRole('button', { name: '开始校验' }))

    expect(await screen.findByText('归档完整，可以用于停机恢复')).toBeInTheDocument()
    expect(screen.getByText(/schema v17 · 8 个文件/)).toBeInTheDocument()
    expect(screen.getByText('zaobot.db')).toBeInTheDocument()
    expect(callsTo(fake.calls, 'POST', '/backups/' + FILE + '/verify')[0].body).toEqual({
      passphrase: PASSPHRASE,
      password: PASSWORD,
    })
    expect(fake.ask).toHaveBeenCalledTimes(1)

    fail = true
    await user.click(screen.getByRole('button', { name: '关闭' }))
    await user.click(screen.getByRole('button', { name: '校验' }))
    await user.type(screen.getByLabelText('备份口令'), PASSPHRASE)
    await user.click(screen.getByRole('button', { name: '开始校验' }))
    expect(await screen.findByText('校验失败：口令不正确或备份已损坏')).toBeInTheDocument()
  })

  it('校验进行中可以关闭；关闭后结果不再渲染也不报错', async () => {
    let resolveVerify!: (value: unknown) => void
    const pending = new Promise((resolve) => {
      resolveVerify = resolve
    })
    const fake = setup({
      ['POST /backups/' + FILE + '/verify']: () => pending,
    })
    const user = userEvent.setup()
    await screen.findByText(FILE)
    await user.click(screen.getByRole('button', { name: '校验' }))
    await user.type(screen.getByLabelText('备份口令'), PASSPHRASE)
    await user.click(screen.getByRole('button', { name: '开始校验' }))
    await waitFor(() =>
      expect(callsTo(fake.calls, 'POST', '/backups/' + FILE + '/verify')).toHaveLength(1),
    )

    // 只读校验：busy 时关闭按钮仍可点，对话框立即收起。
    await user.click(screen.getByRole('button', { name: '关闭' }))
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: '校验备份' })).not.toBeInTheDocument(),
    )

    // 请求在关闭后完成：不 setState、不报错、不再渲染旧结果。
    resolveVerify(INSPECTION)
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(screen.queryByRole('dialog', { name: '校验备份' })).not.toBeInTheDocument()
    expect(screen.queryByText('归档完整，可以用于停机恢复')).not.toBeInTheDocument()

    // 重新打开仍是干净的初始态。
    await user.click(screen.getByRole('button', { name: '校验' }))
    expect(await screen.findByRole('dialog', { name: '校验备份' })).toBeInTheDocument()
    expect(screen.queryByText('归档完整，可以用于停机恢复')).not.toBeInTheDocument()
  })

  it('下载换一次性票据后交给浏览器；删除要输入文件名并再次验证密码', async () => {
    let items = [item()]
    const fake = setup({
      'GET /backups': () => listBody(items),
      ['POST /backups/' + FILE + '/download']: () => ({
        url: '/api/backups/' + FILE + '/download?ticket=abc',
        expires_in: 60,
      }),
      ['DELETE /backups/' + FILE]: () => {
        items = []
        return { deleted: FILE }
      },
    })
    const user = userEvent.setup()
    await screen.findByText(FILE)

    await user.click(screen.getByRole('button', { name: '下载' }))
    await waitFor(() => expect(env.startDownload).toHaveBeenCalledWith(
      '/api/backups/' + FILE + '/download?ticket=abc',
    ))
    expect(callsTo(fake.calls, 'POST', '/backups/' + FILE + '/download')[0].body).toEqual({
      password: PASSWORD,
    })
    expect(fake.ask).toHaveBeenCalledTimes(1)

    await user.click(screen.getByRole('button', { name: '删除 ' + FILE }))
    const confirm = await screen.findByRole('dialog', { name: '删除备份 ' + FILE })
    const input = within(confirm).getByRole('textbox')
    await user.type(input, FILE)
    await user.click(within(confirm).getByRole('button', { name: '删除备份' }))
    await waitFor(() => expect(callsTo(fake.calls, 'DELETE', '/backups/' + FILE)).toHaveLength(1))
    expect(callsTo(fake.calls, 'DELETE', '/backups/' + FILE)[0].body).toEqual({
      password: PASSWORD,
      confirm: FILE,
    })
    expect(fake.ask).toHaveBeenCalledTimes(2)
    await waitFor(() => expect(screen.getByText('还没有面板完整备份')).toBeInTheDocument())
    expect(env.toast.success).toHaveBeenCalledWith('已删除备份 ' + FILE)
  })
})
