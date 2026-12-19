/* 属性对话框（资源管理器式）行为测试：页签、权限、用量、多选与历史版本。
 * 接口全部假实现；不连真实面板，也不执行系统命令。 */

import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import type { FileEntry, TextFile, UsageReport } from '@/lib/files'
import { PropertiesDialog, type PropertiesTab } from './properties'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn(), warning: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

const NOW = Math.floor(Date.now() / 1000)

const FILE: FileEntry = {
  name: 'a.txt',
  kind: 'file',
  size: 1536,
  mode: 0o644,
  uid: 0,
  gid: 0,
  mtime: NOW,
  access: 'free',
}

const DIR: FileEntry = {
  name: 'site',
  kind: 'dir',
  size: 4096,
  mode: 0o755,
  uid: 0,
  gid: 0,
  mtime: NOW,
  access: 'free',
}

const TEXT: TextFile = {
  content: 'old version\n',
  size: 12,
  mtime: NOW,
  mode: 0o644,
  bom: false,
  eol: 'lf',
  rev: 'a'.repeat(64),
  access: 'free',
}

const BACKUP = { name: 'a.txt-20261127-101500-0001', bytes: 12, mtime: NOW }

type MockFn = ReturnType<typeof vi.fn>

interface MockApi {
  get: MockFn
  post: MockFn
}

function makeApi(): MockApi {
  return {
    get: vi.fn(),
    post: vi.fn().mockResolvedValue({ mode: '0600' }),
  }
}

function usageFor(path: string): UsageReport {
  return {
    path,
    kind: 'dir',
    bytes: 12_345,
    files: 3,
    dirs: 2,
    errors: 0,
    truncated: false,
  }
}

function httpError(status: number, message: string, hint?: string): ApiError {
  return new ApiError({ kind: 'http', status, message, hint })
}

interface SetupOptions {
  entries?: FileEntry[]
  currentPath?: string
  initialTab?: PropertiesTab
  usage?: (path: string) => UsageReport | Promise<UsageReport>
  usageError?: (path: string) => unknown
  backups?: (path: string) => { path: string; items: unknown[] } | Promise<{ path: string; items: unknown[] }>
  backupRead?: (path: string, name: string) => TextFile | Promise<TextFile>
}

function setup(options: SetupOptions = {}) {
  const api = makeApi()
  const reauth = { ask: vi.fn(async () => 'current-pw' as string | null) }
  api.get.mockImplementation((path: string, opts?: { query?: Record<string, unknown> }) => {
    if (path === '/files/usage') {
      const target = String(opts?.query?.path ?? '')
      if (options.usageError) return Promise.reject(options.usageError(target))
      return Promise.resolve().then(() =>
        options.usage ? options.usage(target) : usageFor(target),
      )
    }
    if (path === '/files/backups') {
      const target = String(opts?.query?.path ?? '')
      return Promise.resolve().then(() =>
        options.backups ? options.backups(target) : { path: target, items: [] },
      )
    }
    if (path === '/files/backups/read') {
      return Promise.resolve().then(() =>
        options.backupRead
          ? options.backupRead(String(opts?.query?.path ?? ''), String(opts?.query?.name ?? ''))
          : TEXT,
      )
    }
    return Promise.resolve({})
  })
  env.services = {
    api,
    status: 'authed',
    user: { username: 'admin' },
    reauth,
    runs: { runDirect: vi.fn() },
  }
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const onOpenChange = vi.fn()
  const onDone = vi.fn()
  const view = render(
    <QueryClientProvider client={queryClient}>
      <PropertiesDialog
        open
        currentPath={options.currentPath ?? '/var/www'}
        entries={options.entries ?? [FILE]}
        fallbackAccess="free"
        initialTab={options.initialTab}
        onOpenChange={onOpenChange}
        onDone={onDone}
      />
    </QueryClientProvider>,
  )
  return { api, reauth, onOpenChange, onDone, ...view }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

beforeEach(() => {
  vi.clearAllMocks()
})

describe('属性对话框 · 页签', () => {
  it('四个页签可切换，默认常规；内容区 70dvh 内部滚动', async () => {
    const user = userEvent.setup()
    setup({ entries: [FILE] })
    const dialog = await screen.findByRole('dialog', { name: '属性' })

    expect(dialog).toHaveClass('sm:max-w-2xl')
    expect(within(dialog).getByRole('tab', { name: '常规' })).toHaveAttribute(
      'aria-selected',
      'true',
    )
    expect(within(dialog).getByText('1.5 KB（1536 字节）')).toBeInTheDocument()
    expect(within(dialog).getByRole('tabpanel')).toHaveClass('max-h-[70dvh]')

    await user.click(within(dialog).getByRole('tab', { name: '详细信息' }))
    expect(within(dialog).getByRole('tab', { name: '详细信息' })).toHaveAttribute(
      'aria-selected',
      'true',
    )
    expect(within(dialog).getByText('目录用量')).toBeInTheDocument()
    expect(within(dialog).getByText('—（仅目录统计）')).toBeInTheDocument()

    await user.click(within(dialog).getByRole('tab', { name: '历史版本' }))
    expect(await within(dialog).findByText('还没有历史备份')).toBeInTheDocument()

    await user.click(within(dialog).getByRole('tab', { name: '权限' }))
    expect(within(dialog).getByLabelText('权限（八进制）')).toHaveValue('0644')
  })
})

describe('属性对话框 · 权限页', () => {
  it('initialTab=permissions：标题保持修改权限，rwx 与八进制同步、校验并成功 POST', async () => {
    const user = userEvent.setup()
    const { api, onDone, onOpenChange } = setup({ entries: [FILE], initialTab: 'permissions' })
    const dialog = await screen.findByRole('dialog', { name: '修改权限' })
    const input = within(dialog).getByLabelText('权限（八进制）')
    expect(input).toHaveValue('0644')
    expect(within(dialog).getByText('0:0')).toBeInTheDocument()

    const ownerExec = within(dialog).getByRole('checkbox', { name: '所有者 执行' })
    expect(ownerExec).toHaveAttribute('aria-checked', 'false')
    await user.click(ownerExec)
    expect(input).toHaveValue('0744')
    expect(ownerExec).toHaveAttribute('aria-checked', 'true')
    await user.click(ownerExec)
    expect(input).toHaveValue('0644')

    await user.clear(input)
    await user.type(input, '0899')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText(/权限必须是 0~7777/)).toBeInTheDocument()
    expect(api.post).not.toHaveBeenCalled()

    await user.clear(input)
    await user.type(input, '0600')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() =>
      expect(api.post).toHaveBeenCalledWith('/files/chmod', {
        path: '/var/www/a.txt',
        mode: '0600',
      }),
    )
    expect(env.toast.success).toHaveBeenCalledWith('a.txt 的权限改为 0600')
    expect(onDone).toHaveBeenCalledTimes(1)
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it('批量部分失败：成功项刷新，失败项 warning 并就地列出', async () => {
    const user = userEvent.setup()
    const { api, onDone } = setup({ entries: [DIR, FILE], initialTab: 'permissions' })
    api.post.mockImplementation((path: string, body: { path?: string }) => {
      if (path === '/files/chmod' && body?.path === '/var/www/site') {
        return Promise.reject(httpError(403, '受保护路径'))
      }
      if (path === '/files/chmod') return Promise.resolve({ mode: '0600' })
      return Promise.resolve({})
    })
    const dialog = await screen.findByRole('dialog', { name: '批量修改权限' })
    const input = within(dialog).getByLabelText('权限（八进制）')
    await user.clear(input)
    await user.type(input, '0600')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2))
    expect(env.toast.success).toHaveBeenCalledWith('已修改 1 项权限')
    expect(env.toast.warning).toHaveBeenCalledWith(expect.stringContaining('site：受保护路径'))
    expect(onDone).toHaveBeenCalledTimes(1)
    expect(within(dialog).getByText(/site：受保护路径/)).toBeInTheDocument()
  })
})

describe('属性对话框 · 常规页用量', () => {
  it('单目录加载中→bytes/files/dirs，请求带 timeoutMs: 0', async () => {
    const pending = deferred<UsageReport>()
    const { api } = setup({ entries: [DIR], usage: () => pending.promise })
    const dialog = await screen.findByRole('dialog', { name: '属性' })

    expect(within(dialog).getByText('正在统计…')).toBeInTheDocument()
    await waitFor(() =>
      expect(api.get).toHaveBeenCalledWith(
        '/files/usage',
        expect.objectContaining({ query: { path: '/var/www/site' }, timeoutMs: 0 }),
      ),
    )

    await act(async () => {
      pending.resolve({
        path: '/var/www/site',
        kind: 'dir',
        bytes: 5120,
        files: 7,
        dirs: 3,
        errors: 0,
        truncated: false,
      })
    })
    expect(await within(dialog).findByText('5.0 KB')).toBeInTheDocument()
    expect(within(dialog).getByText(/7 个文件 \/ 3 个目录/)).toBeInTheDocument()
  })

  it('统计失败显示后端 error/hint，重试后成功', async () => {
    const user = userEvent.setup()
    let attempt = 0
    setup({
      entries: [DIR],
      usage: (path) => {
        attempt += 1
        if (attempt === 1) throw httpError(403, '该路径受面板保护', '换一个目录')
        return usageFor(path)
      },
    })
    const dialog = await screen.findByRole('dialog', { name: '属性' })

    expect(
      await within(dialog).findByText(/统计失败：该路径受面板保护（换一个目录）/),
    ).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '重试' }))
    expect(await within(dialog).findByText('12.1 KB')).toBeInTheDocument()
    expect(attempt).toBe(2)
  })
})

describe('属性对话框 · 多选汇总', () => {
  it('常规页汇总条目数、总文件大小与权限差异；详细信息显示类型分布', async () => {
    const user = userEvent.setup()
    setup({ entries: [DIR, FILE] })
    const dialog = await screen.findByRole('dialog', { name: '2 项属性' })

    expect(within(dialog).getByText('2 项')).toBeInTheDocument()
    expect(
      within(dialog).getByText(/1\.5 KB（1536 字节；只累加普通文件/),
    ).toBeInTheDocument()
    expect(within(dialog).getByText('/var/www')).toBeInTheDocument()
    expect(within(dialog).getByText('不一致（0755、0644）')).toBeInTheDocument()

    await user.click(within(dialog).getByRole('tab', { name: '详细信息' }))
    expect(within(dialog).getByText('类型分布')).toBeInTheDocument()
    expect(within(dialog).getByText('目录 1、文件 1')).toBeInTheDocument()
    expect(within(dialog).getByText('不递归统计（多选）')).toBeInTheDocument()
  })
})

describe('属性对话框 · 历史版本页', () => {
  it('目录显示不可用，且不请求备份列表', async () => {
    const user = userEvent.setup()
    const { api } = setup({ entries: [DIR] })
    const dialog = await screen.findByRole('dialog', { name: '属性' })

    await user.click(within(dialog).getByRole('tab', { name: '历史版本' }))
    expect(await within(dialog).findByText('只有普通文件有历史版本')).toBeInTheDocument()
    expect(api.get.mock.calls.some(([path]) => path === '/files/backups')).toBe(false)
  })

  it('普通文件显示备份列表并可只读预览', async () => {
    const user = userEvent.setup()
    const { api } = setup({
      entries: [FILE],
      backups: (path) => ({ path, items: [BACKUP] }),
    })
    const dialog = await screen.findByRole('dialog', { name: '属性' })

    await user.click(within(dialog).getByRole('tab', { name: '历史版本' }))
    const entry = await within(dialog).findByRole('button', {
      name: '预览备份 ' + BACKUP.name,
    })
    expect(api.get).toHaveBeenCalledWith('/files/backups', {
      query: { path: '/var/www/a.txt' },
    })

    await user.click(entry)
    expect(await within(dialog).findByTestId('backup-preview')).toHaveTextContent('old version')
  })
})
