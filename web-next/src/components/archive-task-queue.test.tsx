/* 压缩/解压全局任务队列：顺序执行、日志、截断、取消、重试、Dock 与路由切换。
 * 接口全部用 vi.fn 假实现；不连真实面板，也不真正压缩/解压任何文件。 */

import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { Link, MemoryRouter, Route, Routes } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { ReactNode } from 'react'
import { ApiError } from '@/lib/api'
import type { FileRequestOptions } from '@/lib/files'
import {
  ArchiveTaskDock,
  ArchiveTaskProvider,
  CANCEL_RUNNING_LOG,
  compactExtractReport,
  useArchiveTasks,
  type ArchiveTask,
  type ArchiveTaskQueue,
  type ExtractTaskResult,
} from './archive-task-queue'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
  compress: vi.fn(),
  extract: vi.fn(),
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))
/* 只替换两个网络函数，保留 useFileReauth/类型/纯函数，让再认证流程走真实代码。 */
vi.mock('@/lib/files', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/files')>()
  return { ...actual, compressPaths: env.compress, extractArchive: env.extract }
})

type MockFn = ReturnType<typeof vi.fn>

interface FakeServices {
  api: { post: MockFn; get: MockFn; put: MockFn; del: MockFn; raw: MockFn; upload: MockFn }
  status: string
  user: { username: string }
  reauth: { ask: MockFn }
  runs: { runDirect: MockFn }
}

function makeServices(): FakeServices {
  return {
    api: {
      post: vi.fn().mockResolvedValue({ token: 'tok-secret-999' }),
      get: vi.fn().mockResolvedValue({}),
      put: vi.fn().mockResolvedValue({}),
      del: vi.fn().mockResolvedValue({}),
      raw: vi.fn(),
      upload: vi.fn(),
    },
    status: 'authed',
    user: { username: 'admin' },
    reauth: { ask: vi.fn(async () => 'pw-secret-123') },
    runs: { runDirect: vi.fn() },
  }
}

beforeEach(() => {
  env.services = makeServices()
  env.compress.mockReset()
  env.extract.mockReset()
  env.compress.mockResolvedValue({ dest: '/srv/default.tar.gz' })
  env.extract.mockResolvedValue({ files: 0, bytes: 0, skipped: [], warnings: [] })
})

let queue!: ArchiveTaskQueue

function QueueBridge() {
  queue = useArchiveTasks()
  return null
}

function renderQueue(children?: ReactNode) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const invalidate = vi.spyOn(queryClient, 'invalidateQueries')
  const view = render(
    <QueryClientProvider client={queryClient}>
      <ArchiveTaskProvider>
        <QueueBridge />
        <ArchiveTaskDock />
        {children}
      </ArchiveTaskProvider>
    </QueryClientProvider>,
  )
  return { queryClient, invalidate, ...view }
}

function taskFor(id: string | null): ArchiveTask | undefined {
  return id ? queue.tasks.find((task) => task.id === id) : undefined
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

const COMPRESS_A = {
  sources: ['/srv/a.txt'],
  dest: '/srv/a.tar.gz',
  format: 'tar.gz' as const,
  label: '压缩 a.txt',
}

async function enqueueCompress(overrides: Partial<typeof COMPRESS_A> = {}): Promise<string | null> {
  let id: string | null = null
  await act(async () => {
    id = queue.enqueueCompress({ ...COMPRESS_A, ...overrides })
    await Promise.resolve()
  })
  return id
}

async function enqueueExtract(overrides: Partial<{
  archive: string
  dest: string
  overwrite: boolean
  label: string
}> = {}): Promise<string | null> {
  let id: string | null = null
  await act(async () => {
    id = queue.enqueueExtract({
      archive: '/srv/backup.zip',
      dest: '/srv/out',
      overwrite: false,
      label: '解压 backup.zip',
      ...overrides,
    })
    await Promise.resolve()
  })
  return id
}

describe('ArchiveTaskProvider · 顺序与日志', () => {
  it('压缩任务按入队顺序执行，状态/日志正确，成功后失效 files/list 并 toast', async () => {
    const first = deferred<{ dest: string }>()
    const second = deferred<{ dest: string }>()
    env.compress
      .mockImplementationOnce(() => first.promise)
      .mockImplementationOnce(() => second.promise)
    const { invalidate } = renderQueue()

    const firstId = await enqueueCompress({ label: '压缩 a.txt' })
    const secondId = await enqueueCompress({
      sources: ['/srv/b.txt'],
      dest: '/srv/b.tar.gz',
      label: '压缩 b.txt',
    })
    await waitFor(() => expect(env.compress).toHaveBeenCalledTimes(1))
    expect(env.compress.mock.calls[0][1]).toEqual(['/srv/a.txt'])
    expect(env.compress.mock.calls[0][2]).toBe('/srv/a.tar.gz')
    expect(env.compress.mock.calls[0][3]).toBe('tar.gz')
    expect((env.compress.mock.calls[0][4] as FileRequestOptions).signal).toBeInstanceOf(AbortSignal)

    expect(taskFor(firstId)?.status).toBe('running')
    expect(taskFor(secondId)?.status).toBe('queued')
    expect(taskFor(firstId)?.logs.map((log) => log.text).join('\n')).toContain('开始执行')
    expect(screen.getByText(/运行中 1 · 排队 1/)).toBeInTheDocument()

    await act(async () => {
      first.resolve({ dest: '/srv/a.tar.gz' })
      await first.promise
    })
    await waitFor(() => expect(taskFor(firstId)?.status).toBe('done'))
    expect(taskFor(firstId)?.logs.at(-1)?.text).toBe('压缩完成：/srv/a.tar.gz')
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['files', 'list'] })
    expect(env.toast.success).toHaveBeenCalledWith('已压缩 /srv/a.tar.gz')
    await waitFor(() => expect(env.compress).toHaveBeenCalledTimes(2))
    expect(taskFor(secondId)?.status).toBe('running')

    await act(async () => {
      second.resolve({ dest: '/srv/b.tar.gz' })
      await second.promise
    })
    await waitFor(() => expect(taskFor(secondId)?.status).toBe('done'))
    expect(taskFor(secondId)?.logs.at(-1)?.text).toBe('压缩完成：/srv/b.tar.gz')
  })

  it('解压报告只存截断样本：200 条 skipped / 50 条 warnings，详情注明仅显示前 N 项', async () => {
    const skipped = Array.from({ length: 250 }, (_, index) => `skip-${index}.txt`)
    const warnings = Array.from({ length: 60 }, (_, index) => `warn-${index}`)
    env.extract.mockResolvedValue({ files: 3, bytes: 2048, skipped, warnings })
    const user = userEvent.setup()
    renderQueue()

    const id = await enqueueExtract()
    await waitFor(() => expect(taskFor(id)?.status).toBe('done'))
    const result = taskFor(id)?.result as ExtractTaskResult
    expect(result.files).toBe(3)
    expect(result.bytes).toBe(2048)
    expect(result.skippedTotal).toBe(250)
    expect(result.skipped).toHaveLength(200)
    expect(result.warningsTotal).toBe(60)
    expect(result.warnings).toHaveLength(50)
    expect(taskFor(id)?.logs.map((log) => log.text).join('\n')).toContain('仅显示前 100 项')

    const article = screen.getByTestId('archive-task')
    await user.click(within(article).getByRole('button', { name: '查看 解压 backup.zip 日志' }))
    expect(within(article).getByText('仅显示前 100 项（共 250 项）。')).toBeInTheDocument()
    expect(within(article).getByText('仅显示前 50 条（共 60 条）。')).toBeInTheDocument()
    expect(within(article).getAllByText(/^skip-\d+\.txt$/)).toHaveLength(100)
  })

  it('compactExtractReport 对畸形/超大报告做防御性截断', () => {
    const result = compactExtractReport({
      files: Number.NaN,
      bytes: 12,
      skipped: Array.from({ length: 1000 }, (_, index) => `x-${index}`),
      warnings: Array.from({ length: 100 }, (_, index) => `w-${index}`),
    })
    expect(result.files).toBe(0)
    expect(result.bytes).toBe(12)
    expect(result.skippedTotal).toBe(1000)
    expect(result.skipped).toHaveLength(200)
    expect(result.warningsTotal).toBe(100)
    expect(result.warnings).toHaveLength(50)
    expect(compactExtractReport(undefined)).toEqual({
      files: 0,
      bytes: 0,
      skippedTotal: 0,
      skipped: [],
      warningsTotal: 0,
      warnings: [],
    })
  })

  it('失败保留任务与日志，重试沿用 payload 并追加“重新执行”', async () => {
    env.compress
      .mockRejectedValueOnce(new ApiError({ kind: 'http', status: 503, message: '压缩工具不可用', hint: '请安装 tar' }))
      .mockResolvedValueOnce({ dest: '/srv/a.tar.gz' })
    const user = userEvent.setup()
    renderQueue()

    const id = await enqueueCompress()
    await waitFor(() => expect(taskFor(id)?.status).toBe('failed'))
    expect(taskFor(id)?.error).toContain('压缩工具不可用')
    expect(taskFor(id)?.error).toContain('请安装 tar')
    expect(taskFor(id)?.logs.at(-1)?.text).toContain('压缩失败')
    expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('压缩失败'))

    const article = screen.getByTestId('archive-task')
    await user.click(within(article).getByRole('button', { name: '重试 压缩 a.txt' }))
    await waitFor(() => expect(taskFor(id)?.status).toBe('done'))
    expect(env.compress).toHaveBeenCalledTimes(2)
    expect(env.compress.mock.calls[1][1]).toEqual(['/srv/a.txt'])
    expect(env.compress.mock.calls[1][2]).toBe('/srv/a.tar.gz')
    expect(taskFor(id)?.logs.map((log) => log.text).join('\n')).toContain('重新执行')
  })
})

describe('ArchiveTaskProvider · 取消与清理', () => {
  it('排队任务直接取消；运行中 abort 并如实写“服务端可能继续”', async () => {
    let signal: AbortSignal | undefined
    env.compress.mockImplementation((_api, _sources, _dest, _format, options: FileRequestOptions) => {
      signal = options.signal
      return new Promise((_resolve, reject) => {
        options.signal?.addEventListener('abort', () => {
          reject(new ApiError({ kind: 'aborted', message: '请求已取消' }))
        }, { once: true })
      })
    })
    const user = userEvent.setup()
    renderQueue()

    const runningId = await enqueueCompress({ label: '压缩 A' })
    const queuedId = await enqueueCompress({ sources: ['/srv/b.txt'], dest: '/srv/b.tar.gz', label: '压缩 B' })
    await waitFor(() => expect(taskFor(runningId)?.status).toBe('running'))
    expect(taskFor(queuedId)?.status).toBe('queued')

    const articles = screen.getAllByTestId('archive-task')
    await user.click(within(articles[1]).getByRole('button', { name: '取消 压缩 B' }))
    await waitFor(() => expect(taskFor(queuedId)?.status).toBe('cancelled'))
    expect(taskFor(queuedId)?.logs.at(-1)?.text).toContain('尚未开始')

    await user.click(within(screen.getAllByTestId('archive-task')[0]).getByRole('button', { name: '取消 压缩 A' }))
    await waitFor(() => expect(taskFor(runningId)?.status).toBe('cancelled'))
    expect(signal?.aborted).toBe(true)
    expect(taskFor(runningId)?.logs.at(-1)?.text).toBe(CANCEL_RUNNING_LOG)
    /* abort 后的 rejection 不能把已取消任务改写成失败。 */
    await act(async () => { await Promise.resolve() })
    expect(taskFor(runningId)?.status).toBe('cancelled')
    expect(queue.tasks.every((task) => task.status === 'cancelled')).toBe(true)
  })

  it('取消/移除按钮：清除已完成保留失败，移除失败与排队任务生效', async () => {
    const user = userEvent.setup()
    renderQueue()

    env.compress.mockResolvedValueOnce({ dest: '/srv/a.tar.gz' })
    const doneId = await enqueueCompress({ label: '压缩 A' })
    await waitFor(() => expect(taskFor(doneId)?.status).toBe('done'))

    env.compress.mockRejectedValueOnce(new ApiError({ kind: 'http', status: 500, message: '磁盘写入失败' }))
    const failedId = await enqueueCompress({ sources: ['/srv/b.txt'], dest: '/srv/b.tar.gz', label: '压缩 B' })
    await waitFor(() => expect(taskFor(failedId)?.status).toBe('failed'))

    env.compress.mockImplementationOnce((_api, _sources, _dest, _format, options: FileRequestOptions) =>
      new Promise((_resolve, reject) => {
        options.signal?.addEventListener('abort', () => {
          reject(new ApiError({ kind: 'aborted', message: '请求已取消' }))
        }, { once: true })
      }),
    )
    const runningId = await enqueueCompress({ sources: ['/srv/c.txt'], dest: '/srv/c.tar.gz', label: '压缩 C' })
    const cancelledId = await enqueueCompress({ sources: ['/srv/d.txt'], dest: '/srv/d.tar.gz', label: '压缩 D' })
    const removedId = await enqueueCompress({ sources: ['/srv/e.txt'], dest: '/srv/e.tar.gz', label: '压缩 E' })
    await waitFor(() => expect(taskFor(runningId)?.status).toBe('running'))

    await user.click(screen.getByRole('button', { name: '移除 压缩 E' }))
    await waitFor(() => expect(taskFor(removedId)).toBeUndefined())

    await user.click(screen.getByRole('button', { name: '取消 压缩 D' }))
    await waitFor(() => expect(taskFor(cancelledId)?.status).toBe('cancelled'))
    await user.click(screen.getByRole('button', { name: '取消 压缩 C' }))
    await waitFor(() => expect(taskFor(runningId)?.status).toBe('cancelled'))

    await user.click(screen.getByRole('button', { name: '清除已完成' }))
    await waitFor(() => expect(taskFor(doneId)).toBeUndefined())
    expect(taskFor(cancelledId)).toBeUndefined()
    expect(taskFor(failedId)?.status).toBe('failed')

    await user.click(screen.getByRole('button', { name: '移除 压缩 B' }))
    await waitFor(() => expect(queue.tasks).toHaveLength(0))
    expect(screen.queryByLabelText('归档任务')).toBeNull()
  })

  it('Provider 卸载时 abort 在途请求', async () => {
    let signal: AbortSignal | undefined
    env.compress.mockImplementation((_api, _sources, _dest, _format, options: FileRequestOptions) => {
      signal = options.signal
      return new Promise(() => {})
    })
    const { unmount } = renderQueue()
    await enqueueCompress()
    await waitFor(() => expect(env.compress).toHaveBeenCalledTimes(1))
    expect(signal).toBeInstanceOf(AbortSignal)
    unmount()
    expect(signal?.aborted).toBe(true)
  })

  it('任务上限 50：没有可清理的终态任务时拒绝继续入队', async () => {
    env.compress.mockImplementation(() => new Promise(() => {}))
    renderQueue()
    let accepted = 0
    let rejected = 0
    await act(async () => {
      for (let index = 0; index < 51; index += 1) {
        const id = queue.enqueueCompress({
          sources: [`/srv/${index}.txt`],
          dest: `/srv/${index}.tar.gz`,
          format: 'tar.gz',
          label: `压缩 ${index}`,
        })
        if (id) accepted += 1
        else rejected += 1
      }
      await Promise.resolve()
    })
    expect(accepted).toBe(50)
    expect(rejected).toBe(1)
    expect(queue.tasks).toHaveLength(50)
    expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('上限'))
  })
})

describe('ArchiveTaskDock · 最小化、耗时与路由切换', () => {
  it('运行中每秒更新耗时，不显示假进度百分比；最小化后只剩任务栏', async () => {
    env.compress.mockImplementation(() => new Promise(() => {}))
    const user = userEvent.setup()
    renderQueue()
    await enqueueCompress({ label: '压缩 计时' })

    expect(await screen.findByText('归档任务')).toBeInTheDocument()
    expect(screen.getByText('已运行 0 秒')).toBeInTheDocument()
    expect(screen.getByText('后端同步执行，无进度百分比')).toBeInTheDocument()

    await act(async () => {
      await new Promise((resolve) => window.setTimeout(resolve, 1100))
    })
    expect(screen.getByText('已运行 1 秒')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '最小化任务栏' }))
    expect(screen.getByText('任务 1 · 运行中')).toBeInTheDocument()
    expect(screen.queryByText('归档任务')).toBeNull()
  })

  it('切换路由后任务继续，最小化状态保持；Provider 保持挂载', async () => {
    const pending = deferred<{ dest: string }>()
    env.compress.mockImplementation(() => pending.promise)
    const user = userEvent.setup()

    function RouteA() {
      const { enqueueCompress: enqueue } = useArchiveTasks()
      return (
        <div>
          <button
            type="button"
            onClick={() => {
              enqueue({ ...COMPRESS_A, label: '压缩 route' })
            }}
          >
            A 入队
          </button>
          <Link to="/b">去 B</Link>
        </div>
      )
    }

    function RouteB() {
      const { tasks } = useArchiveTasks()
      return <div>B 页面 · {tasks[0]?.status}</div>
    }

    renderQueue(
      <MemoryRouter initialEntries={['/a']}>
        <Routes>
          <Route path="/a" element={<RouteA />} />
          <Route path="/b" element={<RouteB />} />
        </Routes>
      </MemoryRouter>,
    )

    await user.click(screen.getByRole('button', { name: 'A 入队' }))
    await waitFor(() => expect(screen.getByText('归档任务')).toBeInTheDocument())
    await user.click(screen.getByRole('button', { name: '最小化任务栏' }))

    await user.click(screen.getByRole('link', { name: '去 B' }))
    expect(await screen.findByText('B 页面 · running')).toBeInTheDocument()
    expect(screen.getByText('任务 1 · 运行中')).toBeInTheDocument()
    expect(screen.queryByText('归档任务')).toBeNull()

    await user.click(screen.getByRole('button', { name: /展开归档任务栏/ }))
    expect(screen.getByText('归档任务')).toBeInTheDocument()

    await act(async () => {
      pending.resolve({ dest: '/srv/a.tar.gz' })
      await pending.promise
    })
    await waitFor(() => expect(screen.getByText('B 页面 · done')).toBeInTheDocument())
  })
})

describe('ArchiveTaskProvider · 再认证', () => {
  it('敏感路径按 compress scope 换 token 重试；密码与 token 不进日志', async () => {
    const services = env.services as FakeServices
    services.reauth.ask.mockResolvedValueOnce('pw-secret-123')
    services.api.post.mockImplementation((path: string) =>
      path === '/files/reauth'
        ? Promise.resolve({ token: 'tok-secret-999', expires_in: 60 })
        : Promise.resolve({}),
    )
    env.compress
      .mockRejectedValueOnce(new ApiError({
        kind: 'http',
        status: 400,
        message: '需要当前密码',
        code: 'reauth_required',
      }))
      .mockResolvedValueOnce({ dest: '/srv/secret.tar.gz' })
    renderQueue()

    const id = await enqueueCompress({
      sources: ['/etc/nginx/nginx.conf'],
      dest: '/srv/secret.tar.gz',
      label: '压缩 nginx.conf',
    })
    await waitFor(() => expect(taskFor(id)?.status).toBe('done'))

    expect(services.reauth.ask).toHaveBeenCalledTimes(1)
    expect(services.api.post).toHaveBeenCalledWith('/files/reauth', {
      password: 'pw-secret-123',
      scope: 'compress',
    })
    const retryOptions = env.compress.mock.calls[1][4] as FileRequestOptions
    expect(retryOptions.headers).toEqual({ 'x-zaobot-reauth': 'tok-secret-999' })
    expect(retryOptions.signal).toBeInstanceOf(AbortSignal)

    const logs = JSON.stringify(taskFor(id)?.logs)
    expect(logs).not.toContain('pw-secret-123')
    expect(logs).not.toContain('tok-secret-999')
  })
})
