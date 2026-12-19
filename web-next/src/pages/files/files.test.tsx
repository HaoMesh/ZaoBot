/* F-16 文件页 v2 行为测试：列表/导航/搜索/选择/行内操作/对话门/上传/编辑器。
 * 接口全部假实现；不连真实面板，也不执行系统命令。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { EditorSelection } from '@codemirror/state'
import type { EditorView } from '@codemirror/view'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import type { Api } from '@/lib/api'
import {
  archiveFormatOf,
  cursorColumn,
  defaultArchiveName,
  fetchUsage,
  fileIconKind,
  fileLanguage,
  formatMtime,
  formatSize,
  imagePreviewInfo,
  isArchive,
  normalizePath,
  relativeToRoot,
  searchFiles,
  type ArchiveFormat,
  type Listing,
  type SearchItem,
  type SearchReport,
  type TextFile,
  type UsageReport,
} from '@/lib/files'
import { LONG_TASK_PROBE_JS, longTaskSummary } from './longtask-probe'
import { ArchiveTaskDock, ArchiveTaskProvider } from '@/components/archive-task-queue'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn(), loading: vi.fn() },
  wasm: { load: vi.fn() },
  startDownload: vi.fn(),
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))
/* 下载在 jsdom 里不能真的导航；页面只调用 startDownload，这里替换它并断言参数。 */
vi.mock('@/lib/files', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/files')>()
  return { ...actual, startDownload: env.startDownload }
})
// 真实 loader 的懒加载/CSP 失败路径在 lib/editor-wasm.test.ts 覆盖；这里只替换
// 加载函数，默认返回 null，确保文件页其余测试走原有 Shiki。
vi.mock('@/lib/editor-wasm', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/editor-wasm')>()
  return { ...actual, loadEditorWasm: env.wasm.load }
})
vi.mock('@/components/playbook-run-dialog', () => ({
  PlaybookRunDialog: (props: { open: boolean; playbook: { id?: string } | null }) =>
    props.open ? (
      <div role="dialog" aria-label="playbook-run">预演 {props.playbook?.id}</div>
    ) : null,
}))
/* 终端本身的 xterm/WebSocket 行为在 terminal.test.tsx 覆盖；文件页只验证
 * 入口传对 cwd，因此用轻量替身避免每个入口测试都拉起真实 xterm。 */
vi.mock('./terminal', () => ({
  TerminalDialog: (props: {
    open: boolean
    cwd: string | null
    onOpenChange: (open: boolean) => void
  }) =>
    props.open && props.cwd ? (
      <div role="dialog" aria-label={'终端 · ' + props.cwd} data-testid="terminal-dialog">
        <span className="mono">{props.cwd}</span>
        <button type="button" onClick={() => props.onOpenChange(false)}>关闭终端</button>
      </div>
    ) : null,
}))

import { FilesPage } from './index'
import { marqueeIntersects } from './browser'
import { editorViewFor } from '@/components/editor/codemirror-editor'

const NOW = Math.floor(Date.now() / 1000)
const REV = 'a'.repeat(64)
const NEXT_REV = 'b'.repeat(64)

type MockFn = ReturnType<typeof vi.fn>
interface MockApi {
  get: MockFn
  post: MockFn
  put: MockFn
  del: MockFn
  raw: MockFn
  upload: MockFn
}

function makeApi(): MockApi {
  return {
    get: vi.fn(),
    post: vi.fn().mockResolvedValue({}),
    put: vi.fn().mockResolvedValue({ rev: NEXT_REV, mtime: NOW + 1, size: 7, backup: null }),
    del: vi.fn().mockResolvedValue({ files: 1, dirs: 0, bytes: 6 }),
    raw: vi.fn().mockResolvedValue({ json: async () => ({ bytes: 3 }) }),
    upload: vi.fn().mockResolvedValue({ bytes: 3 }),
  }
}

const WWW: Listing = {
  path: '/var/www',
  total: 6,
  truncated: false,
  access: 'free',
  entries: [
    { name: 'site', kind: 'dir', size: 4096, mode: 0o755, uid: 0, gid: 0, mtime: NOW },
    { name: 'a.txt', kind: 'file', size: 1536, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
    { name: '中文.txt', kind: 'file', size: 300, mode: 0o600, uid: 1000, gid: 1000, mtime: NOW },
    {
      name: 'link.conf',
      kind: 'symlink',
      size: 0,
      mode: 0o777,
      uid: 0,
      gid: 0,
      mtime: NOW,
      link_target: '/etc/nginx/nginx.conf',
      access: 'host_config',
    },
    {
      name: 'dead',
      kind: 'symlink',
      size: 0,
      mode: 0o777,
      uid: 0,
      gid: 0,
      mtime: NOW,
      link_target: '/nope',
      access: null,
    },
    { name: 'backup.zip', kind: 'file', size: 2048, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
  ],
}

const LINKS: Listing = {
  path: '/links',
  total: 7,
  truncated: false,
  access: 'free',
  entries: [
    {
      name: 'sub',
      kind: 'dir',
      size: 4096,
      mode: 0o755,
      uid: 0,
      gid: 0,
      mtime: NOW,
    },
    {
      name: 'out-dir',
      kind: 'symlink',
      size: 0,
      mode: 0o777,
      uid: 0,
      gid: 0,
      mtime: NOW,
      link_target: '/srv/outside',
      access: 'free',
      link_kind: 'dir',
    },
    {
      name: 'file-link',
      kind: 'symlink',
      size: 0,
      mode: 0o777,
      uid: 0,
      gid: 0,
      mtime: NOW,
      link_target: '/srv/outside/app.conf',
      access: 'free',
      link_kind: 'file',
    },
    {
      name: 'sock-link',
      kind: 'symlink',
      size: 0,
      mode: 0o777,
      uid: 0,
      gid: 0,
      mtime: NOW,
      link_target: '/run/app.sock',
      access: 'free',
      link_kind: 'socket',
    },
    {
      name: 'dead-link',
      kind: 'symlink',
      size: 0,
      mode: 0o777,
      uid: 0,
      gid: 0,
      mtime: NOW,
      link_target: '/nope',
      access: null,
      link_kind: null,
    },
    // 旧后端（没有 link_kind 字段）：目标 'sub' 是当前目录里的目录。
    {
      name: 'legacy-alias',
      kind: 'symlink',
      size: 0,
      mode: 0o777,
      uid: 0,
      gid: 0,
      mtime: NOW,
      link_target: 'sub',
      access: 'free',
    },
    // 旧后端：目标不在当前目录里，回退后仍交给编辑器。
    {
      name: 'legacy-outside',
      kind: 'symlink',
      size: 0,
      mode: 0o777,
      uid: 0,
      gid: 0,
      mtime: NOW,
      link_target: '/srv/outside/app.conf',
      access: 'free',
    },
  ],
}

const LISTINGS: Record<string, Listing> = {
  '/var/www': WWW,
  '/links': LINKS,
  '/links/out-dir': {
    path: '/links/out-dir',
    total: 1,
    truncated: false,
    access: 'free',
    entries: [
      { name: 'inside-outside.txt', kind: 'file', size: 7, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
    ],
  },
  '/links/legacy-alias': {
    path: '/links/legacy-alias',
    total: 1,
    truncated: false,
    access: 'free',
    entries: [
      { name: 'via-legacy.txt', kind: 'file', size: 3, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
    ],
  },
  '/var/www/site': {
    path: '/var/www/site',
    total: 1,
    truncated: false,
    access: 'free',
    entries: [{ name: 'inside.txt', kind: 'file', size: 4, mode: 0o644, uid: 0, gid: 0, mtime: NOW }],
  },
  /* 工作区预览用：Markdown 与代码各一个目录，避免改动既有目录的条目数。 */
  '/docs': {
    path: '/docs',
    total: 1,
    truncated: false,
    access: 'free',
    entries: [{ name: 'notes.md', kind: 'file', size: 80, mode: 0o644, uid: 0, gid: 0, mtime: NOW }],
  },
  '/code': {
    path: '/code',
    total: 1,
    truncated: false,
    access: 'free',
    entries: [{ name: 'app.ts', kind: 'file', size: 30, mode: 0o644, uid: 0, gid: 0, mtime: NOW }],
  },
  /* 图片预览用：只按扩展名走 <img>，不调用 /files/read。 */
  '/img': {
    path: '/img',
    total: 1,
    truncated: false,
    access: 'free',
    entries: [{ name: 'photo.png', kind: 'file', size: 2048, mode: 0o644, uid: 0, gid: 0, mtime: NOW }],
  },
  '/var': {
    path: '/var',
    total: 1,
    truncated: false,
    access: 'free',
    entries: [{ name: 'www', kind: 'dir', size: 4096, mode: 0o755, uid: 0, gid: 0, mtime: NOW }],
  },
  '/etc': {
    path: '/etc',
    total: 1,
    truncated: false,
    access: 'free',
    entries: [{ name: 'nginx', kind: 'dir', size: 4096, mode: 0o755, uid: 0, gid: 0, mtime: NOW }],
  },
  /* 敏感目录（M15-08）：写入会被后端要求 X-ZaoBot-Reauth，读取不要求。 */
  '/etc/nginx': {
    path: '/etc/nginx',
    total: 2,
    truncated: false,
    access: 'host_config',
    entries: [
      { name: 'nginx.conf', kind: 'file', size: 1200, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
      { name: 'conf.d', kind: 'dir', size: 4096, mode: 0o755, uid: 0, gid: 0, mtime: NOW },
    ],
  },
  '/empty': { path: '/empty', total: 0, truncated: false, access: 'free', entries: [] },
  /* 隐藏文件过滤：名称以 . 开头。默认仍显示（保持既有行为）。 */
  '/hidden': {
    path: '/hidden',
    total: 3,
    truncated: false,
    access: 'free',
    entries: [
      { name: '.env', kind: 'file', size: 12, mode: 0o600, uid: 0, gid: 0, mtime: NOW },
      { name: '.git', kind: 'dir', size: 4096, mode: 0o755, uid: 0, gid: 0, mtime: NOW },
      { name: 'visible.txt', kind: 'file', size: 5, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
    ],
  },
  '/big': {
    path: '/big',
    total: 2500,
    truncated: true,
    access: 'free',
    entries: [{ name: 'one.log', kind: 'file', size: 1, mode: 0o644, uid: 0, gid: 0, mtime: NOW }],
  },
  /* 列排序：目录/文件、大小、权限、所有者、时间都互不相同。 */
  '/sort': {
    path: '/sort',
    total: 5,
    truncated: false,
    access: 'free',
    entries: [
      { name: 'dirB', kind: 'dir', size: 100, mode: 0o755, uid: 0, gid: 0, mtime: NOW + 300 },
      { name: 'dirA', kind: 'dir', size: 50, mode: 0o700, uid: 1000, gid: 1000, mtime: NOW + 100 },
      { name: 'alpha.txt', kind: 'file', size: 300, mode: 0o644, uid: 0, gid: 0, mtime: NOW + 200 },
      { name: 'beta.txt', kind: 'file', size: 100, mode: 0o600, uid: 1000, gid: 1000, mtime: NOW + 400 },
      { name: 'gamma.log', kind: 'file', size: 200, mode: 0o755, uid: 0, gid: 0, mtime: NOW + 50 },
    ],
  },
  /* 归档识别：tar.zst 解压入口、gz 文件、以及名字像归档但实际是目录的条目。 */
  '/archives': {
    path: '/archives',
    total: 4,
    truncated: false,
    access: 'free',
    entries: [
      { name: 'bundle.tar.zst', kind: 'file', size: 1200, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
      { name: 'single.gz', kind: 'file', size: 300, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
      { name: 'folder.gz', kind: 'dir', size: 4096, mode: 0o755, uid: 0, gid: 0, mtime: NOW },
      { name: 'plain.txt', kind: 'file', size: 5, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
    ],
  },
}

const TEXT: TextFile = {
  content: 'hello\n',
  size: 6,
  mtime: NOW,
  mode: 0o644,
  bom: false,
  eol: 'lf',
  rev: REV,
  access: 'free',
}

interface SetupOptions {
  list?: (path: string) => Listing | Promise<Listing>
  listError?: (path: string) => unknown
  read?: (path: string) => TextFile | Promise<TextFile>
  backups?: (path: string) => { path: string; items: unknown[] } | Promise<{ path: string; items: unknown[] }>
  backupRead?: (path: string, name: string) => TextFile | Promise<TextFile>
  playbooks?: () => unknown
  usage?: (path: string) => UsageReport | Promise<UsageReport>
  usageError?: (path: string) => unknown
  search?: (root: string, q: string, limit: number) => SearchReport | Promise<SearchReport>
  searchError?: (root: string, q: string, limit: number) => unknown
  contentSearch?: (root: string, q: string, limit: number) => {
    root: string
    q: string
    items: Array<{ path: string; line: number; text: string }>
    truncated: boolean
  } | Promise<{
    root: string
    q: string
    items: Array<{ path: string; line: number; text: string }>
    truncated: boolean
  }>
}

function listingFor(path: string): Listing {
  return LISTINGS[path] ?? { ...WWW, path, entries: [] }
}

/** 目录用量默认值：形状完整，避免属性对话框把 `{}` 渲染进界面。 */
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

/** 递归搜索默认值：空结果。 */
function searchFor(root: string): SearchReport {
  return { root, items: [], truncated: false, scanned: 0, errors: 0 }
}

function setup(options: SetupOptions = {}, initial = '/files?path=/var/www') {
  const api = makeApi()
  const reauth = { ask: vi.fn(async () => 'current-pw' as string | null) }
  api.get.mockImplementation((path: string, opts?: { query?: Record<string, unknown> }) => {
    if (path === '/files/list') {
      const target = normalizePath(String(opts?.query?.path ?? '/'))
      if (options.listError) return Promise.reject(options.listError(target))
      return Promise.resolve().then(() => (options.list ? options.list(target) : listingFor(target)))
    }
    if (path === '/playbooks') {
      return Promise.resolve(options.playbooks ? options.playbooks() : { items: [] })
    }
    if (path === '/files/backups/read') {
      return Promise.resolve().then(() =>
        options.backupRead
          ? options.backupRead(String(opts?.query?.path ?? ''), String(opts?.query?.name ?? ''))
          : TEXT,
      )
    }
    if (path === '/files/backups') {
      const target = normalizePath(String(opts?.query?.path ?? '/'))
      return Promise.resolve().then(() =>
        options.backups ? options.backups(target) : { path: target, items: [] },
      )
    }
    if (path === '/files/usage') {
      const target = String(opts?.query?.path ?? '')
      if (options.usageError) return Promise.reject(options.usageError(target))
      return Promise.resolve().then(() =>
        options.usage ? options.usage(target) : usageFor(target),
      )
    }
    if (path === '/files/search') {
      const target = String(opts?.query?.path ?? '')
      const q = String(opts?.query?.q ?? '')
      const limit = Number(opts?.query?.limit ?? 100)
      if (options.searchError) return Promise.reject(options.searchError(target, q, limit))
      return Promise.resolve().then(() =>
        options.search ? options.search(target, q, limit) : searchFor(target),
      )
    }
    if (path === '/files/content-search') {
      const target = String(opts?.query?.path ?? '')
      const q = String(opts?.query?.q ?? '')
      const limit = Number(opts?.query?.limit ?? 100)
      return Promise.resolve().then(() =>
        options.contentSearch
          ? options.contentSearch(target, q, limit)
          : { root: target, q, items: [], truncated: false },
      )
    }
    if (path === '/files/read') {
      return Promise.resolve().then(() =>
        options.read ? options.read(String(opts?.query?.path ?? '')) : TEXT,
      )
    }
    return Promise.resolve({})
  })
  env.services = {
    api,
    status: 'authed',
    user: { username: 'admin' },
    runs: { runDirect: vi.fn() },
    reauth,
  }
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const view = render(
    <QueryClientProvider client={queryClient}>
      <ArchiveTaskProvider>
        <MemoryRouter initialEntries={[initial]}>
          <Routes>
            <Route path="/files" element={<><FilesPage /><LocationProbe /></>} />
          </Routes>
        </MemoryRouter>
        <ArchiveTaskDock />
      </ArchiveTaskProvider>
    </QueryClientProvider>,
  )
  return { api, reauth, queryClient, ...view }
}

function LocationProbe() {
  const location = useLocation()
  return <div data-testid="location" data-search={location.search} />
}

function rowFor(name: string): HTMLElement {
  const row = Array.from(document.querySelectorAll<HTMLElement>('tr[data-file-name]'))
    .find((node) => node.dataset.fileName === name)
  if (!row) throw new Error('找不到行：' + name)
  return row
}

/** 拖拽上传测试用的最小 DataTransfer：jsdom 不实现构造器。 */
function fakeDataTransfer(files: File[], types: string[] = ['Files']): DataTransfer {
  return { types, files, dropEffect: 'none' } as unknown as DataTransfer
}

function currentPath(): string | null {
  return new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')
}

function listCalls(api: MockApi, path?: string): number {
  return api.get.mock.calls.filter((call) => call[0] === '/files/list' && (path === undefined || call[1]?.query?.path === path)).length
}

function usageCalls(api: MockApi): unknown[][] {
  return api.get.mock.calls.filter((call) => call[0] === '/files/usage')
}

function searchCalls(api: MockApi): unknown[][] {
  return api.get.mock.calls.filter((call) => call[0] === '/files/search')
}

/** 手动控制 resolve 的 Promise：用于断言加载中/旧请求不覆盖。 */
function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

async function openMenu(name: string, user = userEvent.setup()) {
  await user.click(screen.getByRole('button', { name: '操作：' + name }))
  return user
}

/** 命令栏「查看」菜单：布局项是 menuitem，开关项是 menuitemcheckbox。 */
async function clickViewMenu(
  user: ReturnType<typeof userEvent.setup>,
  name: string,
  role: 'menuitem' | 'menuitemcheckbox' = 'menuitem',
) {
  await user.click(screen.getByRole('button', { name: '查看' }))
  const menu = await screen.findByRole('menu')
  await user.click(within(menu).getByRole(role, { name }))
}

/** 工具栏「新建」下拉：先开菜单，再选新建文件夹/新建文件。 */
async function clickToolbarNew(
  user: ReturnType<typeof userEvent.setup>,
  item: '新建文件夹' | '新建文件' = '新建文件夹',
) {
  await user.click(screen.getByRole('button', { name: '新建' }))
  await user.click(await screen.findByRole('menuitem', { name: item }))
}

function errorResponse(status: number, message: string, hint?: string): ApiError {
  return new ApiError({ kind: 'http', status, message, hint })
}

/** 带机器码的错误：文件页只在 code=reauth_required 时弹密码框。 */
function errorWithCode(status: number, message: string, code: string, hint?: string): ApiError {
  return new ApiError({ kind: 'http', status, message, hint, code })
}

function reauthRequired(): ApiError {
  return errorWithCode(400, '该操作需要输入当前密码', 'reauth_required')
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
  window.localStorage.clear()
  env.toast.success.mockClear()
  env.toast.error.mockClear()
  env.startDownload.mockClear()
  env.wasm.load.mockReset()
  env.wasm.load.mockResolvedValue(null)
})

/* ============================================================ 列表 */

describe('列表', () => {
  it('渲染文件/目录/软链的列：大小、权限/用户、时间与目录后缀', async () => {
    setup()
    expect(await screen.findByText('a.txt')).toBeInTheDocument()

    const fileRow = rowFor('a.txt')
    expect(within(fileRow).getByText('1.5 KB')).toBeInTheDocument()
    expect(within(fileRow).getByText('0644')).toBeInTheDocument()
    expect(within(fileRow).getByText('root')).toBeInTheDocument()
    expect(screen.getByRole('columnheader', { name: '权限/用户' })).toBeInTheDocument()
    expect(within(fileRow).getByText(/\d{2}-\d{2} \d{2}:\d{2}/)).toBeInTheDocument()

    const dirRow = rowFor('site')
    expect(within(dirRow).getByText('/')).toBeInTheDocument()
    expect(within(dirRow).getByText('—')).toBeInTheDocument()
    expect(within(dirRow).getByText('0755')).toBeInTheDocument()

    const linkRow = rowFor('link.conf')
    expect(within(linkRow).getByText('→ /etc/nginx/nginx.conf')).toBeInTheDocument()
  })

  it('失效软链显示说明；空目录一行文案', async () => {
    setup()
    await screen.findByText('dead')
    expect(screen.getByText('→ /nope（失效的链接）')).toBeInTheDocument()

    setup({}, '/files?path=/empty')
    expect(await screen.findByText('这个目录是空的')).toBeInTheDocument()
  })

  it('truncated 表尾提示只显示前 2000 项', async () => {
    setup({}, '/files?path=/big')
    expect(await screen.findByText(/只显示前 2000 项（共 2500 项）/)).toBeInTheDocument()
  })

  it('搜索只过滤本地列表，不发请求；清空恢复', async () => {
    const api = setup().api
    await screen.findByText('a.txt')
    const before = listCalls(api)
    const input = screen.getByLabelText('搜索当前目录')

    fireEvent.change(input, { target: { value: 'a.t' } })
    await waitFor(() => expect(screen.queryByText('site')).toBeNull())
    expect(screen.getByText('a.txt')).toBeInTheDocument()
    expect(listCalls(api)).toBe(before)

    fireEvent.change(input, { target: { value: '' } })
    expect(await screen.findByText('site')).toBeInTheDocument()
    expect(listCalls(api)).toBe(before)
  })

  it('403 / 404 的文案与返回上级/重试', async () => {
    setup({ listError: () => errorResponse(403, '该路径受面板保护') })
    expect(await screen.findByText('该路径受面板保护')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /返回上级/ })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /重试/ })).toBeInTheDocument()
  })

  it('404 直达目录显示目录不存在', async () => {
    setup({ listError: () => errorResponse(404, '路径不存在：/nope') }, '/files?path=/nope')
    expect(await screen.findByText('目录不存在或已被删除')).toBeInTheDocument()
    expect(screen.getByText('/nope')).toBeInTheDocument()
  })
})

/* ============================================================ 导航 */

describe('导航', () => {
  it('双击目录改 query 并请求新路径', async () => {
    const { api } = setup()
    await screen.findByText('site')
    fireEvent.doubleClick(screen.getByText('site'))

    await waitFor(() => expect(listCalls(api, '/var/www/site')).toBe(1))
    expect(await screen.findByText('inside.txt')).toBeInTheDocument()
    expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/var/www/site')
  })

  it('面包屑每段可点，返回上级按钮也改 query', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')

    await user.click(screen.getByRole('button', { name: 'var' }))
    await waitFor(() => expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/var'))
    expect(await screen.findByText('www')).toBeInTheDocument()
    expect(listCalls(api, '/var')).toBe(1)

    await user.click(screen.getByRole('button', { name: '上级' }))
    await waitFor(() => expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/'))
  })

  it('左侧导航窗格：快速访问/此电脑项跳转并标出当前项', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')

    const nav = screen.getByTestId('files-nav')
    expect(nav).toHaveAttribute('aria-label', '导航窗格')
    const quick = within(nav).getByRole('navigation', { name: '快速访问' })
    expect(within(quick).getByRole('button', { name: '网站' })).toHaveAttribute('aria-current', 'page')

    await user.click(within(quick).getByRole('button', { name: '配置' }))
    await waitFor(() => expect(currentPath()).toBe('/etc'))
    expect(await screen.findByText('nginx')).toBeInTheDocument()
    const navAtEtc = screen.getByTestId('files-nav')
    expect(
      within(navAtEtc).getByRole('navigation', { name: '快速访问' })
        .querySelector('[aria-current="page"]'),
    ).toHaveTextContent('配置')

    const computer = within(navAtEtc).getByRole('navigation', { name: '此电脑' })
    await user.click(within(computer).getByRole('button', { name: '文件系统' }))
    await waitFor(() => expect(currentPath()).toBe('/'))
    expect(await screen.findByTestId('files-nav')).toBeInTheDocument()

    /* 「查看」菜单里可以关闭/重新打开导航窗格。 */
    await user.click(screen.getByRole('button', { name: '查看' }))
    let menu = await screen.findByRole('menu')
    const navItem = within(menu).getByRole('menuitemcheckbox', { name: '导航窗格' })
    expect(navItem).toHaveAttribute('aria-checked', 'true')
    await user.click(navItem)
    await waitFor(() => expect(screen.queryByTestId('files-nav')).toBeNull())

    await user.click(screen.getByRole('button', { name: '查看' }))
    menu = await screen.findByRole('menu')
    await user.click(within(menu).getByRole('menuitemcheckbox', { name: '导航窗格' }))
    expect(await screen.findByTestId('files-nav')).toBeInTheDocument()
  })

  it('用户主目录：列出 /home 下真实目录并可跳转，隐藏项和文件不出现', async () => {
    const user = userEvent.setup()
    setup({
      list: (target) => {
        if (target !== '/home') return listingFor(target)
        return {
          path: '/home',
          total: 3,
          truncated: false,
          access: 'free',
          entries: [
            { name: 'zaoss', kind: 'dir', size: 4096, mode: 0o700, uid: 1000, gid: 1000, mtime: NOW },
            { name: 'www', kind: 'dir', size: 4096, mode: 0o755, uid: 33, gid: 33, mtime: NOW },
            { name: 'notes.txt', kind: 'file', size: 10, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
            { name: '.hidden', kind: 'dir', size: 4096, mode: 0o700, uid: 0, gid: 0, mtime: NOW },
          ],
        }
      },
    })
    await screen.findByText('a.txt')
    const nav = screen.getByTestId('files-nav')
    const homes = within(nav).getByRole('navigation', { name: '用户主目录' })
    expect(within(homes).getByRole('button', { name: 'zaoss' })).toBeInTheDocument()
    expect(within(homes).getByRole('button', { name: 'www' })).toBeInTheDocument()
    expect(within(homes).queryByText('notes.txt')).toBeNull()
    expect(within(homes).queryByText('.hidden')).toBeNull()

    await user.click(within(homes).getByRole('button', { name: 'zaoss' }))
    await waitFor(() => expect(currentPath()).toBe('/home/zaoss'))
    expect(within(screen.getByTestId('files-nav')).getByRole('navigation', { name: '用户主目录' }))
      .toHaveTextContent('zaoss')
  })

  it('?path=/etc 直达，刷新仍在同一目录', async () => {
    setup({}, '/files?path=/etc')
    expect(await screen.findByText('nginx')).toBeInTheDocument()
    expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/etc')
  })
})

/* ============================================================ 键盘导航 */

describe('键盘导航', () => {
  it('ArrowUp/ArrowDown 移动焦点与选中，Home/End 到首末行，边界不越到表头', async () => {
    setup()
    await screen.findByText('a.txt')
    const first = rowFor('site')
    first.focus()
    expect(first).toHaveFocus()

    fireEvent.keyDown(first, { key: 'ArrowDown' })
    expect(rowFor('a.txt')).toHaveFocus()
    expect(rowFor('a.txt')).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByText('已选择 1 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()

    fireEvent.keyDown(rowFor('a.txt'), { key: 'End' })
    expect(rowFor('中文.txt')).toHaveFocus()
    expect(rowFor('中文.txt')).toHaveAttribute('aria-selected', 'true')

    fireEvent.keyDown(rowFor('中文.txt'), { key: 'Home' })
    expect(rowFor('site')).toHaveFocus()

    fireEvent.keyDown(rowFor('site'), { key: 'ArrowUp' })
    expect(rowFor('site')).toHaveFocus()
    expect(rowFor('site')).toHaveAttribute('aria-selected', 'true')
  })

  it('Enter 在目录行上进入目录', async () => {
    setup()
    await screen.findByText('site')
    const dirRow = rowFor('site')
    dirRow.focus()
    fireEvent.keyDown(dirRow, { key: 'Enter' })
    await waitFor(() => expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/var/www/site'))
    expect(await screen.findByText('inside.txt')).toBeInTheDocument()
  })

  it('Enter 在文件行上打开编辑器', async () => {
    setup()
    await screen.findByText('a.txt')
    const fileRow = rowFor('a.txt')
    fileRow.focus()
    fireEvent.keyDown(fileRow, { key: 'Enter' })
    const dialog = await screen.findByRole('dialog', { name: '文件工作区' })
    expect(within(dialog).getByRole('tab', { name: 'a.txt' })).toHaveAttribute('aria-selected', 'true')
  })

  it('Enter 在失效软链上不动作', async () => {
    const { api } = setup()
    await screen.findByText('dead')
    const deadRow = rowFor('dead')
    deadRow.focus()
    fireEvent.keyDown(deadRow, { key: 'Enter' })
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/var/www')
    expect(api.get.mock.calls.some((call) => call[0] === '/files/read')).toBe(false)
  })

  /* ---- M15-07：Enter 按 link_kind 分流 ---- */

  it('Enter 在目录外软链目录上进入（link_kind=dir）', async () => {
    setup({}, '/files?path=/links')
    await screen.findByText('out-dir')
    const row = rowFor('out-dir')
    row.focus()
    fireEvent.keyDown(row, { key: 'Enter' })
    await waitFor(() =>
      expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/links/out-dir'),
    )
    expect(await screen.findByText('inside-outside.txt')).toBeInTheDocument()
  })

  it('Enter 在指向文件的软链上打开编辑器（link_kind=file）', async () => {
    setup({}, '/files?path=/links')
    await screen.findByText('file-link')
    const row = rowFor('file-link')
    row.focus()
    fireEvent.keyDown(row, { key: 'Enter' })
    const dialog = await screen.findByRole('dialog', { name: '文件工作区' })
    expect(within(dialog).getByRole('tab', { name: 'file-link' })).toHaveAttribute('aria-selected', 'true')
  })

  it('Enter 在设备/管道软链上不动作并提示', async () => {
    const { api } = setup({}, '/files?path=/links')
    await screen.findByText('sock-link')
    const row = rowFor('sock-link')
    row.focus()
    fireEvent.keyDown(row, { key: 'Enter' })
    expect(env.toast.error).toHaveBeenCalledWith('链接目标是设备/管道，不能在文件页打开')
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/links')
    expect(api.get.mock.calls.some((call) => call[0] === '/files/read')).toBe(false)
  })

  it('Enter 在断链（link_kind=null）上不动作', async () => {
    const { api } = setup({}, '/files?path=/links')
    await screen.findByText('dead-link')
    const row = rowFor('dead-link')
    row.focus()
    fireEvent.keyDown(row, { key: 'Enter' })
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(env.toast.error).not.toHaveBeenCalled()
    expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/links')
    expect(api.get.mock.calls.some((call) => call[0] === '/files/read')).toBe(false)
  })

  it('缺 link_kind 时回退旧行为：当前目录已知目录仍进入', async () => {
    setup({}, '/files?path=/links')
    await screen.findByText('legacy-alias')
    const row = rowFor('legacy-alias')
    row.focus()
    fireEvent.keyDown(row, { key: 'Enter' })
    await waitFor(() =>
      expect(new URLSearchParams(screen.getByTestId('location').dataset.search).get('path')).toBe('/links/legacy-alias'),
    )
    expect(await screen.findByText('via-legacy.txt')).toBeInTheDocument()
  })

  it('缺 link_kind 时回退旧行为：目录外目标仍交给编辑器', async () => {
    setup({}, '/files?path=/links')
    await screen.findByText('legacy-outside')
    const row = rowFor('legacy-outside')
    row.focus()
    fireEvent.keyDown(row, { key: 'Enter' })
    const dialog = await screen.findByRole('dialog', { name: '文件工作区' })
    expect(within(dialog).getByRole('tab', { name: 'legacy-outside' })).toHaveAttribute('aria-selected', 'true')
  })

  it('软链目录的行菜单不给编辑/下载，指向文件的软链才给', async () => {
    const user = userEvent.setup()
    setup({}, '/files?path=/links')
    await screen.findByText('out-dir')
    await openMenu('out-dir', user)
    expect(screen.queryByRole('menuitem', { name: '编辑' })).toBeNull()
    expect(screen.queryByRole('menuitem', { name: '下载' })).toBeNull()
    expect(screen.getByRole('menuitem', { name: '重命名' })).toBeInTheDocument()
  })

  it('指向文件的软链菜单「编辑」打开编辑器', async () => {
    const user = userEvent.setup()
    setup({}, '/files?path=/links')
    await screen.findByText('file-link')
    const menuUser = await openMenu('file-link', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '编辑' }))
    const dialog = await screen.findByRole('dialog', { name: '文件工作区' })
    expect(within(dialog).getByRole('tab', { name: 'file-link' })).toHaveAttribute('aria-selected', 'true')
  })

  it('Space 勾选；Shift+Arrow 从锚点扩选', async () => {
    setup()
    await screen.findByText('a.txt')
    const row = rowFor('a.txt')
    row.focus()
    fireEvent.keyDown(row, { key: ' ' })
    expect(rowFor('a.txt')).toHaveAttribute('aria-selected', 'true')

    fireEvent.keyDown(rowFor('a.txt'), { key: 'ArrowDown', shiftKey: true })
    expect(rowFor('backup.zip')).toHaveFocus()
    expect(screen.getByText('已选择 2 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()
    expect(rowFor('a.txt')).toHaveAttribute('aria-selected', 'true')
    expect(rowFor('backup.zip')).toHaveAttribute('aria-selected', 'true')
    expect(rowFor('site')).toHaveAttribute('aria-selected', 'false')
  })

  it('焦点在搜索框时方向键不劫持选中', async () => {
    setup()
    await screen.findByText('a.txt')
    const search = screen.getByLabelText('搜索当前目录')
    search.focus()
    fireEvent.keyDown(search, { key: 'ArrowDown' })
    expect(search).toHaveFocus()
    expect(screen.queryAllByText('已选择 1 项')).toHaveLength(0)
    expect(screen.getByRole('button', { name: '新建' })).toBeInTheDocument()
  })

  it('aria-selected 与 roving tabindex；Esc 清空选中', async () => {
    setup()
    await screen.findByText('a.txt')
    const siteRow = rowFor('site')
    const fileRow = rowFor('a.txt')
    expect(siteRow).toHaveAttribute('tabindex', '0')
    expect(siteRow).toHaveAttribute('aria-selected', 'false')
    expect(fileRow).toHaveAttribute('tabindex', '-1')

    fileRow.focus()
    fireEvent.click(fileRow)
    await waitFor(() => expect(fileRow).toHaveAttribute('aria-selected', 'true'))
    expect(fileRow).toHaveAttribute('tabindex', '0')
    expect(siteRow).toHaveAttribute('tabindex', '-1')

    fireEvent.keyDown(fileRow, { key: 'Escape' })
    await waitFor(() => expect(fileRow).toHaveAttribute('aria-selected', 'false'))
    expect(screen.queryAllByText('已选择 1 项')).toHaveLength(0)
    expect(screen.getByRole('button', { name: '新建' })).toBeInTheDocument()
  })
})

/* ============================================================ 375 工具栏 */

describe('命令栏与地址栏', () => {
  it('命令栏分组齐全，地址栏有导航/面包屑/搜索/刷新，底部状态栏显示项目数', async () => {
    setup()
    await screen.findByText('a.txt')

    const commandBar = screen.getByTestId('files-command-bar')
    for (const name of ['新建', '上传', '剪切', '复制', '粘贴', '重命名', '删除', '排序', '查看', '更多操作']) {
      expect(within(commandBar).getByRole('button', { name })).toBeInTheDocument()
    }

    const addressBar = screen.getByTestId('files-address-bar')
    for (const name of ['后退', '前进', '上级', '刷新']) {
      expect(within(addressBar).getByRole('button', { name })).toBeInTheDocument()
    }
    /* 面包屑只横向滚动、不换行撑高。 */
    const crumbScroller = addressBar.querySelector('.overflow-x-auto')
    expect(crumbScroller).toBeTruthy()
    expect(crumbScroller?.querySelector('ol')).toHaveClass('flex-nowrap', 'whitespace-nowrap')

    const status = screen.getByTestId('files-status')
    expect(status).toHaveTextContent('6 个项目')
    expect(status).toHaveTextContent('列表')
  })

  it('新建文件夹进入内联输入，取消后回到命令栏', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    await clickToolbarNew(user)

    expect(screen.getByLabelText('新文件夹名')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '创建' })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '取消' }))
    expect(screen.queryByLabelText('新文件夹名')).toBeNull()
    expect(screen.getByTestId('files-command-bar')).toBeInTheDocument()
  })
})

/* ============================================================ 长任务探针 */

describe('长任务探针', () => {
  it('汇总样本并暴露浏览器侧 longtask 观测与搜索驱动', () => {
    expect(longTaskSummary([141, 1356, 858])).toEqual({
      count: 3,
      max: 1356,
      total: 2355,
      over500: 2,
    })
    expect(LONG_TASK_PROBE_JS).toContain("type: 'longtask'")
    expect(LONG_TASK_PROBE_JS).toContain('搜索当前目录')
    expect(LONG_TASK_PROBE_JS).toContain('__panelLongTask')
  })
})

describe('快捷键说明', () => {
  it('右侧栏快捷键卡片列出常用操作', async () => {
    setup()
    await screen.findByText('a.txt')
    const card = screen.getByRole('complementary', { name: '快捷键说明' })
    expect(within(card).getByText('重命名')).toBeInTheDocument()
    expect(within(card).getByText('F2')).toBeInTheDocument()
    expect(within(card).getByText('全选当前结果')).toBeInTheDocument()
  })
})

/* ============================================================ 资源管理器视图 */

describe('资源管理器视图', () => {
  it('默认列表不显示复选框；单击在右侧显示详细信息', async () => {
    setup()
    await screen.findByText('a.txt')
    expect(screen.queryByRole('checkbox', { name: /^选择 / })).toBeNull()
    expect(screen.queryByRole('checkbox', { name: '全选当前目录' })).toBeNull()

    fireEvent.click(rowFor('a.txt'))
    const pane = await screen.findByRole('complementary', { name: '详细信息' })
    expect(within(pane).getByText('a.txt')).toBeInTheDocument()
    expect(within(pane).getByText('0644')).toBeInTheDocument()
    expect(within(pane).getByText('可读写')).toBeInTheDocument()
    expect(within(pane).getByRole('button', { name: '编辑' })).toBeInTheDocument()
    expect(within(pane).getByRole('button', { name: '属性' })).toBeInTheDocument()
  })

  it('「查看」菜单切换列表/大图标，网格项可选中并保留详情', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    expect(screen.getByTestId('files-status')).toHaveTextContent('列表')

    await clickViewMenu(user, '大图标')
    const grid = await screen.findByTestId('files-grid')
    expect(within(grid).getByText('a.txt')).toBeInTheDocument()
    expect(screen.getByTestId('files-status')).toHaveTextContent('大图标')
    const option = within(grid).getByRole('option', { name: /a\.txt/ })
    fireEvent.click(option)
    expect(option).toHaveAttribute('aria-selected', 'true')
    expect(await screen.findByRole('complementary', { name: '详细信息' })).toHaveTextContent('a.txt')

    await clickViewMenu(user, '列表')
    expect(await screen.findByRole('table', { name: '文件列表' })).toBeInTheDocument()
    expect(rowFor('a.txt')).toBeInTheDocument()
    expect(screen.getByTestId('files-status')).toHaveTextContent('列表')
  })

  it('框选矩形相交的纯函数边界', () => {
    const box = { left: 10, top: 10, width: 40, height: 30 }
    expect(marqueeIntersects(box, { left: 20, top: 20, width: 5, height: 5 })).toBe(true)
    expect(marqueeIntersects(box, { left: 49, top: 20, width: 10, height: 5 })).toBe(true)
    expect(marqueeIntersects(box, { left: 51, top: 20, width: 10, height: 5 })).toBe(false)
    expect(marqueeIntersects(box, { left: 20, top: 41, width: 5, height: 5 })).toBe(false)
  })

  it('「查看」菜单切换详细信息窗格，属性按钮打开标签对话框', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    const pane = await screen.findByRole('complementary', { name: '详细信息' })
    await user.click(within(pane).getByRole('button', { name: '关闭详细信息' }))
    expect(screen.queryByRole('complementary', { name: '详细信息' })).toBeNull()

    await user.click(screen.getByRole('button', { name: '查看' }))
    const menu = await screen.findByRole('menu')
    const detailsItem = within(menu).getByRole('menuitemcheckbox', { name: '详细信息窗格' })
    expect(detailsItem).toHaveAttribute('aria-checked', 'false')
    await user.click(detailsItem)

    const reopened = await screen.findByRole('complementary', { name: '详细信息' })
    await user.click(within(reopened).getByRole('button', { name: '属性' }))
    const dialog = await screen.findByRole('dialog', { name: '属性' })
    expect(within(dialog).getByRole('tab', { name: '常规' })).toBeInTheDocument()
    expect(within(dialog).getByRole('tab', { name: '权限' })).toBeInTheDocument()
    expect(within(dialog).getByRole('tab', { name: '历史版本' })).toBeInTheDocument()
  })
})

/* ============================================================ 选择与批量 */

describe('选择与批量', () => {
  it('单击选中后命令栏显示计数，Esc 清空选中', async () => {
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    expect(await screen.findByText('已选择 1 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()

    fireEvent.keyDown(rowFor('a.txt'), { key: 'Escape' })
    await waitFor(() => expect(screen.queryAllByText('已选择 1 项')).toHaveLength(0))
    expect(screen.getByTestId('files-command-bar')).toBeInTheDocument()
  })

  it('命令栏操作随选中/剪贴板启用：无选中禁用，复制后粘贴可用', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    const button = (name: string) => screen.getByRole('button', { name })

    for (const name of ['剪切', '复制', '粘贴', '重命名', '删除']) {
      expect(button(name)).toBeDisabled()
    }

    fireEvent.click(rowFor('a.txt'))
    expect(await screen.findByText('已选择 1 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()
    for (const name of ['剪切', '复制', '重命名', '删除']) {
      expect(button(name)).toBeEnabled()
    }
    expect(button('粘贴')).toBeDisabled()

    await user.click(button('复制'))
    expect(button('粘贴')).toBeEnabled()

    /* 多选时重命名禁用；目录选中时「更多操作」里的下载禁用。 */
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')
    expect(button('重命名')).toBeDisabled()

    fireEvent.click(rowFor('site'))
    await screen.findAllByText('已选择 1 项')
    await user.click(button('更多操作'))
    const menu = await screen.findByRole('menu')
    expect(within(menu).getByRole('menuitem', { name: '下载' })).toHaveAttribute('aria-disabled', 'true')
    for (const name of ['属性', '权限', '压缩', '在终端打开']) {
      expect(within(menu).getByRole('menuitem', { name })).not.toHaveAttribute('aria-disabled', 'true')
    }
  })

  it('Ctrl+A 选中当前过滤结果', async () => {
    setup()
    await screen.findByText('a.txt')
    fireEvent.keyDown(window, { key: 'a', ctrlKey: true })
    expect(await screen.findByText('已选择 6 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()
    expect(rowFor('a.txt')).toHaveAttribute('aria-selected', 'true')
  })

  it('批量删除要求输入「删除」，逐项调用 basename 确认', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')

    await user.click(screen.getByRole('button', { name: '删除' }))
    const dialog = await screen.findByRole('dialog', { name: '删除 2 项' })
    const confirmButton = within(dialog).getByRole('button', { name: '删除' })
    expect(confirmButton).toBeDisabled()
    await user.type(within(dialog).getByRole('textbox'), '删除')
    await user.click(confirmButton)

    await waitFor(() => expect(api.del).toHaveBeenCalledTimes(2))
    expect(api.del).toHaveBeenCalledWith(
      '/files',
      { path: '/var/www/a.txt', confirm: 'a.txt' },
      { timeoutMs: 0 },
    )
    expect(api.del).toHaveBeenCalledWith(
      '/files',
      { path: '/var/www/site', confirm: 'site' },
      { timeoutMs: 0 },
    )
    expect(env.toast.success).toHaveBeenCalledWith(expect.stringContaining('已删除 2 项'))
  })

  it('批量复制到目录：默认当前目录，逐项拼原名', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')
    fireEvent.contextMenu(rowFor('a.txt'))
    await user.click(await screen.findByRole('menuitem', { name: '复制到…' }))

    const dialog = await screen.findByRole('dialog', { name: '复制到' })
    const target = within(dialog).getByLabelText('目标路径')
    expect(target).toHaveValue('/var/www')
    fireEvent.change(target, { target: { value: '/var/www/backup' } })
    await user.click(within(dialog).getByRole('button', { name: '复制' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2))
    expect(api.post).toHaveBeenCalledWith(
      '/files/copy',
      {
        from: '/var/www/a.txt',
        to: '/var/www/backup/a.txt',
        overwrite: false,
      },
      { timeoutMs: 0 },
    )
    expect(api.post).toHaveBeenCalledWith(
      '/files/copy',
      {
        from: '/var/www/site',
        to: '/var/www/backup/site',
        overwrite: false,
      },
      { timeoutMs: 0 },
    )
  })
})

/* ============================================================ 工具栏动作 */

describe('新建/重命名/删除/权限', () => {
  it('新建文件夹内联输入，回车提交；非法名字只提示', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')

    await clickToolbarNew(user)
    const input = screen.getByLabelText('新文件夹名')
    await user.type(input, 'a/b{enter}')
    expect(env.toast.error).toHaveBeenCalledWith('名字不能包含 /')
    expect(api.post).not.toHaveBeenCalled()

    fireEvent.change(input, { target: { value: 'logs' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(api.post).toHaveBeenCalledWith('/files/mkdir', { path: '/var/www/logs' }))
    expect(env.toast.success).toHaveBeenCalledWith(expect.stringContaining('已新建文件夹 logs'))
  })

  it('重命名行内输入，提交 from/to', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    await screen.findAllByText('已选择 1 项')
    await user.click(screen.getByRole('button', { name: '重命名' }))

    const input = screen.getByLabelText('新名称')
    expect(input).toHaveValue('a.txt')
    await user.clear(input)
    await user.type(input, 'b.txt{enter}')

    await waitFor(() => expect(api.post).toHaveBeenCalledWith('/files/rename', {
      from: '/var/www/a.txt',
      to: '/var/www/b.txt',
    }))
    expect(env.toast.success).toHaveBeenCalledWith(expect.stringContaining('已重命名为 b.txt'))
  })

  it('行操作菜单「重命名」不会被空白点击取消，选中保持', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    await screen.findAllByText('已选择 1 项')

    /* 菜单是 portal 里的 div[role=menuitem]；点击它不能冒泡成表格空白点击。 */
    const menuUser = await openMenu('a.txt', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '重命名' }))

    const input = await screen.findByLabelText('新名称')
    expect(input).toHaveValue('a.txt')
    expect(rowFor('a.txt')).toHaveAttribute('aria-selected', 'true')
    expect(screen.getAllByText('已选择 1 项').length).toBeGreaterThan(0)
    expect(screen.queryByRole('menu')).toBeNull()
  })

  it('删除单个要求逐字输入 basename，不符不能提交', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    const menuUser = await openMenu('a.txt', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '删除' }))

    const dialog = await screen.findByRole('dialog', { name: '删除 a.txt' })
    const input = within(dialog).getByRole('textbox')
    const submit = within(dialog).getByRole('button', { name: '删除' })
    await user.type(input, 'wrong')
    expect(submit).toBeDisabled()
    await user.clear(input)
    await user.type(input, 'a.txt')
    await user.click(submit)

    await waitFor(() => expect(api.del).toHaveBeenCalledWith(
      '/files',
      {
        path: '/var/www/a.txt',
        confirm: 'a.txt',
      },
      { timeoutMs: 0 },
    ))
  })

  it('权限对话框提交 4 位八进制；非法输入不调用接口', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    const menuUser = await openMenu('a.txt', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '权限' }))

    const dialog = await screen.findByRole('dialog', { name: '修改权限' })
    const input = within(dialog).getByLabelText('权限（八进制）')
    expect(input).toHaveValue('0644')
    await user.clear(input)
    await user.type(input, '0899')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    expect(await within(dialog).findByText(/权限必须是 0~7777/)).toBeInTheDocument()
    expect(api.post).not.toHaveBeenCalled()

    await user.clear(input)
    await user.type(input, '0600')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.post).toHaveBeenCalledWith('/files/chmod', {
      path: '/var/www/a.txt',
      mode: '0600',
    }))
  })
})

/* ============================================================ 压缩/解压 */

/* ============================================================ 归档识别（纯函数） */

describe('归档格式识别', () => {
  it('archiveFormatOf 覆盖全部后缀/别名与大小写，最长后缀优先', () => {
    const cases: Array<[string, ArchiveFormat]> = [
      ['a.tar', 'tar'],
      ['a.tar.gz', 'tar.gz'],
      ['a.tgz', 'tar.gz'],
      ['a.tar.bz2', 'tar.bz2'],
      ['a.tbz2', 'tar.bz2'],
      ['a.tar.xz', 'tar.xz'],
      ['a.txz', 'tar.xz'],
      ['a.tar.zst', 'tar.zst'],
      ['a.tzst', 'tar.zst'],
      ['a.zip', 'zip'],
      ['a.7z', '7z'],
      ['a.gz', 'gz'],
      ['A.TAR', 'tar'],
      ['B.TAR.GZ', 'tar.gz'],
      ['C.TGZ', 'tar.gz'],
      ['D.TAR.BZ2', 'tar.bz2'],
      ['E.TBZ2', 'tar.bz2'],
      ['F.TAR.XZ', 'tar.xz'],
      ['G.TXZ', 'tar.xz'],
      ['H.TAR.ZST', 'tar.zst'],
      ['I.TZST', 'tar.zst'],
      ['J.ZIP', 'zip'],
      ['K.7Z', '7z'],
      ['L.GZ', 'gz'],
    ]
    for (const [name, expected] of cases) {
      expect(archiveFormatOf(name)).toBe(expected)
      expect(isArchive(name)).toBe(true)
    }
    expect(archiveFormatOf('notes.txt')).toBeNull()
    expect(archiveFormatOf('a.tar.gz.txt')).toBeNull()
    expect(archiveFormatOf('a.tar.bz2.old')).toBeNull()
    expect(isArchive('a.zip.txt')).toBe(false)
  })

  it('defaultArchiveName 为每个格式生成正确后缀；单源剥离旧归档后缀，多源用 archive', () => {
    const formats: ArchiveFormat[] = [
      'tar',
      'tar.gz',
      'tar.bz2',
      'tar.xz',
      'tar.zst',
      'gz',
      'zip',
      '7z',
    ]
    const suffix: Record<ArchiveFormat, string> = {
      tar: '.tar',
      'tar.gz': '.tar.gz',
      'tar.bz2': '.tar.bz2',
      'tar.xz': '.tar.xz',
      'tar.zst': '.tar.zst',
      gz: '.gz',
      zip: '.zip',
      '7z': '.7z',
    }
    for (const format of formats) {
      expect(defaultArchiveName(['/var/www/a.txt'], format)).toBe(`a.txt${suffix[format]}`)
      expect(defaultArchiveName(['/var/www/a.txt', '/var/www/b.txt'], format))
        .toBe(`archive${suffix[format]}`)
    }
    /* 原归档后缀整体剥离，不能把 a.tar.gz 误剥成 a.tar。 */
    expect(defaultArchiveName(['/var/www/site.tar.gz'], 'tar.zst')).toBe('site.tar.zst')
    expect(defaultArchiveName(['/var/www/backup.zip'], 'gz')).toBe('backup.gz')
    expect(defaultArchiveName(['/var/www/backup.zip'], 'zip')).toBe('backup.zip')
  })
})

describe('压缩与解压', () => {
  it('压缩单文件：默认名与格式切换', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    const menuUser = await openMenu('a.txt', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '压缩…' }))

    const dialog = await screen.findByRole('dialog', { name: '压缩' })
    const input = within(dialog).getByLabelText('目标文件名或路径')
    expect(input).toHaveValue('a.txt.tar.gz')
    await user.click(within(dialog).getByText('zip'))
    expect(input).toHaveValue('a.txt.zip')
    await user.click(within(dialog).getByRole('button', { name: '加入队列' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledWith(
      '/files/compress',
      {
        sources: ['/var/www/a.txt'],
        dest: '/var/www/a.txt.zip',
        format: 'zip',
      },
      { timeoutMs: 0, signal: expect.any(AbortSignal) },
    ))
  })

  it('批量压缩：默认 archive.tar.gz，源是选中项', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')
    await user.click(screen.getByRole('button', { name: '更多操作' }))
    await user.click(await screen.findByRole('menuitem', { name: '压缩' }))

    const dialog = await screen.findByRole('dialog', { name: '压缩' })
    expect(within(dialog).getByLabelText('目标文件名或路径')).toHaveValue('archive.tar.gz')
    await user.click(within(dialog).getByRole('button', { name: '加入队列' }))
    await waitFor(() => expect(api.post).toHaveBeenCalledWith(
      '/files/compress',
      {
        sources: ['/var/www/site', '/var/www/a.txt'],
        dest: '/var/www/archive.tar.gz',
        format: 'tar.gz',
      },
      { timeoutMs: 0, signal: expect.any(AbortSignal) },
    ))
  })

  it('解压默认不覆盖，任务详情显示 skipped 清单', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    api.post.mockResolvedValue({ files: 2, bytes: 10, skipped: ['a.txt'], warnings: [] })
    await screen.findByText('backup.zip')
    const menuUser = await openMenu('backup.zip', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '解压…' }))

    const dialog = await screen.findByRole('dialog', { name: '解压 backup.zip' })
    expect(within(dialog).getByLabelText('解压到')).toHaveValue('/var/www')
    expect(within(dialog).getByRole('switch', { name: /覆盖已存在的文件/ })).not.toBeChecked()
    await user.click(within(dialog).getByRole('button', { name: '加入队列' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledWith(
      '/files/extract',
      {
        archive: '/var/www/backup.zip',
        dest: '/var/www',
        overwrite: false,
      },
      { timeoutMs: 0, signal: expect.any(AbortSignal) },
    ))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '解压 backup.zip' })).toBeNull())
    const task = screen.getByTestId('archive-task')
    await user.click(within(task).getByRole('button', { name: '查看 解压 backup.zip 日志' }))
    expect((await within(task).findAllByText(/跳过 1 项/)).length).toBeGreaterThan(0)
    expect(within(task).getByText('a.txt')).toBeInTheDocument()
  })

  it('未安装 unzip 的 503 原文与提示都显示在任务日志', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    api.post.mockRejectedValue(errorResponse(503, '未安装 unzip', '请在服务器安装该工具后重试；面板不会自动安装'))
    await screen.findByText('backup.zip')
    const menuUser = await openMenu('backup.zip', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '解压…' }))
    const dialog = await screen.findByRole('dialog', { name: '解压 backup.zip' })
    await user.click(within(dialog).getByRole('button', { name: '加入队列' }))

    expect(await screen.findByText(/未安装 unzip/)).toBeInTheDocument()
    expect(screen.getByText(/面板不会自动安装/)).toBeInTheDocument()
  })

  it('格式网格 8 项；切换 tar.bz2/tar.xz/tar.zst/7z 时目标名与请求体正确', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')

    for (const format of ['tar.bz2', 'tar.xz', 'tar.zst', '7z'] as const) {
      const menuUser = await openMenu('a.txt', user)
      await menuUser.click(await screen.findByRole('menuitem', { name: '压缩…' }))
      const dialog = await screen.findByRole('dialog', { name: '压缩' })
      if (format === 'tar.bz2') {
        for (const label of ['tar', 'tar.gz', 'tar.bz2', 'tar.xz', 'tar.zst', 'gz', 'zip', '7z']) {
          expect(within(dialog).getByText(label)).toBeInTheDocument()
        }
        expect(within(dialog).getByRole('button', { name: '加入队列' })).toBeEnabled()
      }

      const input = within(dialog).getByLabelText('目标文件名或路径')
      await user.click(within(dialog).getByText(format))
      await waitFor(() => expect(input).toHaveValue(`a.txt.${format}`))
      await user.click(within(dialog).getByRole('button', { name: '加入队列' }))

      await waitFor(() => expect(api.post).toHaveBeenCalledWith(
        '/files/compress',
        {
          sources: ['/var/www/a.txt'],
          dest: `/var/www/a.txt.${format}`,
          format,
        },
        { timeoutMs: 0, signal: expect.any(AbortSignal) },
      ))
      await waitFor(() => expect(screen.queryByRole('dialog', { name: '压缩' })).toBeNull())
    }
    expect(api.post.mock.calls.filter(([path]) => path === '/files/compress')).toHaveLength(4)
  })

  it('gz 单文件：目标为 .gz，按钮可用并发送规范名 gz', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    const menuUser = await openMenu('a.txt', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '压缩…' }))
    const dialog = await screen.findByRole('dialog', { name: '压缩' })

    await user.click(within(dialog).getByText('gz'))
    const input = within(dialog).getByLabelText('目标文件名或路径')
    await waitFor(() => expect(input).toHaveValue('a.txt.gz'))
    expect(within(dialog).queryByText('gz 只支持单个普通文件')).toBeNull()
    const submit = within(dialog).getByRole('button', { name: '加入队列' })
    expect(submit).toBeEnabled()
    await user.click(submit)

    await waitFor(() => expect(api.post).toHaveBeenCalledWith(
      '/files/compress',
      {
        sources: ['/var/www/a.txt'],
        dest: '/var/www/a.txt.gz',
        format: 'gz',
      },
      { timeoutMs: 0, signal: expect.any(AbortSignal) },
    ))
  })

  it('gz 多选：禁用压缩按钮并显示单文件说明', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')
    await user.click(screen.getByRole('button', { name: '更多操作' }))
    await user.click(await screen.findByRole('menuitem', { name: '压缩' }))
    const dialog = await screen.findByRole('dialog', { name: '压缩' })

    await user.click(within(dialog).getByText('gz'))
    expect(within(dialog).getByText('gz 只支持单个普通文件')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '加入队列' })).toBeDisabled()
  })

  it('gz 目录：按 FileEntry.kind 判断而不是名字，禁用并提示', async () => {
    setup({}, '/files?path=/archives')
    await screen.findByText('folder.gz')
    const user = userEvent.setup()
    await openMenu('folder.gz', user)
    await user.click(await screen.findByRole('menuitem', { name: '压缩…' }))
    const dialog = await screen.findByRole('dialog', { name: '压缩' })

    await user.click(within(dialog).getByText('gz'))
    expect(within(dialog).getByText('gz 只支持单个普通文件')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '加入队列' })).toBeDisabled()
  })

  it('tar.zst 被识别为归档：行菜单出现解压入口并打开现有对话框', async () => {
    setup({}, '/files?path=/archives')
    await screen.findByText('bundle.tar.zst')
    const user = userEvent.setup()
    await openMenu('bundle.tar.zst', user)
    await user.click(await screen.findByRole('menuitem', { name: '解压…' }))

    const dialog = await screen.findByRole('dialog', { name: '解压 bundle.tar.zst' })
    expect(within(dialog).getByLabelText('解压到')).toHaveValue('/archives')
  })
})

/* ============================================================ 上传 */

interface PendingUploadCall {
  file: File
  signal?: AbortSignal
  progress?: (loaded: number, total: number) => void
  resolve: (out: { bytes: number }) => void
  reject: (error: unknown) => void
}

/** 每次 api.upload 都挂起，测试自己决定完成/失败/中止；signal 会像 XHR 一样拒绝。 */
function pendingUploads(api: MockApi): PendingUploadCall[] {
  const calls: PendingUploadCall[] = []
  api.upload.mockImplementation((
    _path: string,
    file: File,
    options: { signal?: AbortSignal; onProgress?: (loaded: number, total: number) => void } = {},
  ) => new Promise<{ bytes: number }>((resolve, reject) => {
    calls.push({ file, signal: options.signal, progress: options.onProgress, resolve, reject })
    options.signal?.addEventListener('abort', () => {
      reject(new ApiError({ kind: 'aborted', message: '请求已取消' }))
    }, { once: true })
  }))
  return calls
}

function uploadTaskRow(name: string): HTMLElement {
  const row = screen.getAllByTestId('upload-task')
    .find((element) => element.getAttribute('data-name') === name)
  if (!row) throw new Error('找不到上传任务：' + name)
  return row
}

function addUploadFiles(files: File[]) {
  fireEvent.change(screen.getByTestId('files-upload-input'), { target: { files } })
}

describe('上传', () => {
  it('逐个文件走 api.upload：路径是当前目录/文件名，overwrite=0', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const file = new File(['abc'], 'up.txt', { type: 'text/plain' })
    addUploadFiles([file])

    await waitFor(() => expect(api.upload).toHaveBeenCalledTimes(1))
    const [path, uploaded, options] = api.upload.mock.calls[0]
    expect(path).toBe('/files/upload')
    expect(uploaded).toBe(file)
    expect(options.query).toEqual({ path: '/var/www/up.txt', overwrite: '0' })
    expect(options.headers).toEqual({ 'content-type': 'application/octet-stream' })
    expect(options.signal).toBeInstanceOf(AbortSignal)
    expect(options.onProgress).toEqual(expect.any(Function))
    expect(await screen.findByText('已上传')).toBeInTheDocument()
    expect(screen.getByText(/完成 1\/1/)).toBeInTheDocument()
  })

  it('同名冲突提示覆盖，点覆盖用 overwrite=1 重试', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    api.upload
      .mockRejectedValueOnce(errorResponse(409, '目标已存在或已被改过：/var/www/up.txt', '已有文件必须带 expect；复制/上传需要显式覆盖'))
      .mockResolvedValueOnce({ bytes: 3 })
    await screen.findByText('a.txt')
    addUploadFiles([new File(['abc'], 'up.txt', { type: 'text/plain' })])

    expect(await screen.findByText('同名文件已存在')).toBeInTheDocument()
    expect(api.upload).toHaveBeenCalledTimes(1)
    await user.click(screen.getByRole('button', { name: '覆盖 up.txt' }))
    await waitFor(() => expect(api.upload).toHaveBeenCalledTimes(2))
    expect(api.upload.mock.calls[1][2].query).toEqual({ path: '/var/www/up.txt', overwrite: '1' })
    expect(await screen.findByText('已上传')).toBeInTheDocument()
  })

  it('上传中继续 add：输入与工具栏按钮可用，新文件排队并在当前任务后自动开始', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const calls = pendingUploads(api)
    const input = screen.getByTestId('files-upload-input')

    addUploadFiles([new File(['a'], 'first.txt')])
    await waitFor(() => expect(calls).toHaveLength(1))
    expect(screen.getByText('上传中…')).toBeInTheDocument()
    expect(input).toBeEnabled()
    expect(screen.getByRole('button', { name: '上传' })).toBeEnabled()

    addUploadFiles([new File(['b'], 'second.txt')])
    const secondRow = await waitFor(() => uploadTaskRow('second.txt'))
    expect(within(secondRow).getByText('等待上传')).toBeInTheDocument()
    expect(calls).toHaveLength(1)

    await act(async () => { calls[0].resolve({ bytes: 1 }) })
    await waitFor(() => expect(calls).toHaveLength(2))
    expect(calls[1].file.name).toBe('second.txt')
    await act(async () => { calls[1].resolve({ bytes: 1 }) })
    expect(await screen.findByText(/完成 2\/2/)).toBeInTheDocument()
  })

  it('进度条：role=progressbar、字节与百分比，成功后退场', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const calls = pendingUploads(api)
    addUploadFiles([new File(['x'.repeat(100)], 'progress.bin')])
    await waitFor(() => expect(calls).toHaveLength(1))

    act(() => { calls[0].progress?.(50, 100) })
    const bar = screen.getByRole('progressbar', { name: '上传进度 progress.bin' })
    expect(bar).toHaveAttribute('aria-valuemin', '0')
    expect(bar).toHaveAttribute('aria-valuemax', '100')
    expect(bar).toHaveAttribute('aria-valuenow', '50')
    expect(screen.getByText(/50 B \/ 100 B · 50%/)).toBeInTheDocument()

    await act(async () => { calls[0].resolve({ bytes: 100 }) })
    expect(await screen.findByText('已上传')).toBeInTheDocument()
    expect(screen.queryByRole('progressbar')).toBeNull()
  })

  it('暂停 abort 当前 XHR；继续会从 0 重新上传', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const calls = pendingUploads(api)
    addUploadFiles([new File(['x'.repeat(100)], 'pause.bin')])
    await waitFor(() => expect(calls).toHaveLength(1))
    act(() => { calls[0].progress?.(30, 100) })

    fireEvent.click(screen.getByRole('button', { name: '暂停 pause.bin' }))
    expect(await screen.findByText('已暂停')).toBeInTheDocument()
    expect(calls[0].signal?.aborted).toBe(true)
    expect(screen.getByText(/继续会从 0 重新上传/)).toBeInTheDocument()
    /* 保留已加载字节作为历史进度，但状态明确说明继续不是续传。 */
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '30')

    fireEvent.click(screen.getByRole('button', { name: '继续 pause.bin（会重新上传）' }))
    await waitFor(() => expect(calls).toHaveLength(2))
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '0')
    await act(async () => { calls[1].resolve({ bytes: 100 }) })
    expect(await screen.findByText('已上传')).toBeInTheDocument()
  })

  it('错误后重试重新入队；上传按钮在 active 时仍可继续添加', async () => {
    const { api } = setup()
    api.upload
      .mockRejectedValueOnce(errorResponse(500, '写入失败'))
      .mockResolvedValueOnce({ bytes: 3 })
    await screen.findByText('a.txt')
    addUploadFiles([new File(['abc'], 'retry.txt')])

    expect(await screen.findByText('上传失败')).toBeInTheDocument()
    expect(screen.getByText('写入失败')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重试 retry.txt' }))
    await waitFor(() => expect(api.upload).toHaveBeenCalledTimes(2))
    expect(api.upload.mock.calls[1][2].query).toEqual({ path: '/var/www/retry.txt', overwrite: '0' })
    expect(await screen.findByText('已上传')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '上传' })).toBeInTheDocument()
  })

  it('优先把等待任务移到下一个上传，而不是打乱在途任务', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const calls = pendingUploads(api)
    addUploadFiles([new File(['a'], 'A.txt')])
    await waitFor(() => expect(calls).toHaveLength(1))
    addUploadFiles([new File(['b'], 'B.txt'), new File(['c'], 'C.txt')])
    await screen.findByText('C.txt')

    fireEvent.click(screen.getByRole('button', { name: '优先 C.txt' }))
    await act(async () => { calls[0].resolve({ bytes: 1 }) })
    await waitFor(() => expect(calls).toHaveLength(2))
    expect(calls[1].file.name).toBe('C.txt')

    await act(async () => { calls[1].resolve({ bytes: 1 }) })
    await waitFor(() => expect(calls).toHaveLength(3))
    expect(calls[2].file.name).toBe('B.txt')
    await act(async () => { calls[2].resolve({ bytes: 1 }) })
    expect(await screen.findByText(/完成 3\/3/)).toBeInTheDocument()
  })

  it('冲突重命名：非法名行内提示，Esc 取消；合法名用新路径、overwrite=0 重试', async () => {
    const { api } = setup()
    api.upload
      .mockRejectedValueOnce(errorResponse(409, '目标已存在或已被改过：/var/www/up.txt', '已有文件必须带 expect'))
      .mockResolvedValueOnce({ bytes: 3 })
    await screen.findByText('a.txt')
    addUploadFiles([new File(['abc'], 'up.txt')])
    expect(await screen.findByText('同名文件已存在')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '重命名 up.txt' }))
    const input = screen.getByLabelText('新文件名')
    expect(input).toHaveValue('up.txt')
    fireEvent.change(input, { target: { value: 'bad/name' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(await screen.findByRole('alert')).toHaveTextContent('名字不能包含 /')
    expect(api.upload).toHaveBeenCalledTimes(1)

    fireEvent.keyDown(input, { key: 'Escape' })
    expect(screen.queryByLabelText('新文件名')).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '重命名 up.txt' }))
    const retry = screen.getByLabelText('新文件名')
    fireEvent.change(retry, { target: { value: 'renamed.txt' } })
    fireEvent.keyDown(retry, { key: 'Enter' })

    await waitFor(() => expect(api.upload).toHaveBeenCalledTimes(2))
    expect(api.upload.mock.calls[1][2].query).toEqual({
      path: '/var/www/renamed.txt',
      overwrite: '0',
    })
    expect(await screen.findByText('up.txt → renamed.txt')).toBeInTheDocument()
    expect(await screen.findByText('已上传')).toBeInTheDocument()
  })

  it('冲突跳过；清除已完成同时移除 done/skipped', async () => {
    const { api } = setup()
    api.upload.mockRejectedValueOnce(errorResponse(409, '目标已存在或已被改过：/var/www/skip.txt'))
    await screen.findByText('a.txt')
    addUploadFiles([new File(['abc'], 'skip.txt')])
    expect(await screen.findByText('同名文件已存在')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '跳过 skip.txt' }))
    expect(await screen.findByText('已跳过')).toBeInTheDocument()
    expect(api.upload).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByRole('button', { name: '清除已完成' }))
    await waitFor(() => expect(screen.queryByTestId('upload-task')).toBeNull())
    expect(screen.queryByText(/上传 \d+ 个文件/)).toBeNull()
  })

  it('取消在途请求并移除；等待任务可直接移除', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const calls = pendingUploads(api)
    addUploadFiles([new File(['a'], 'cancel.txt')])
    await waitFor(() => expect(calls).toHaveLength(1))
    addUploadFiles([new File(['b'], 'queued.txt')])
    await screen.findByText('queued.txt')

    fireEvent.click(screen.getByRole('button', { name: '移除 queued.txt' }))
    await waitFor(() => expect(screen.queryByText('queued.txt')).toBeNull())
    expect(screen.getByText('cancel.txt')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '取消 cancel.txt' }))
    await waitFor(() => expect(screen.queryByText('cancel.txt')).toBeNull())
    expect(calls[0].signal?.aborted).toBe(true)
    expect(screen.queryByTestId('upload-task')).toBeNull()
  })

  it('切换目录中止在途上传并清空队列，不把文件传到新目录', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const calls = pendingUploads(api)
    addUploadFiles([new File(['a'], 'dir-switch.txt')])
    await waitFor(() => expect(calls).toHaveLength(1))

    fireEvent.click(screen.getByRole('button', { name: 'var' }))
    await waitFor(() => expect(currentPath()).toBe('/var'))
    await waitFor(() => expect(calls[0].signal?.aborted).toBe(true))
    await waitFor(() => expect(screen.queryByText('dir-switch.txt')).toBeNull())
    expect(api.upload).toHaveBeenCalledTimes(1)
    expect(api.upload.mock.calls[0][2].query).toEqual({
      path: '/var/www/dir-switch.txt',
      overwrite: '0',
    })
  })

  it('超过 512 MB 入队即错、不发 XHR；重试仍不发；空文件允许', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const calls = pendingUploads(api)
    const huge = new File(['x'], 'huge.bin')
    Object.defineProperty(huge, 'size', { configurable: true, value: 512 * 1024 * 1024 + 1 })

    addUploadFiles([huge, new File([], 'empty.txt')])
    expect(await screen.findByText('超过 512 MB 上限')).toBeInTheDocument()
    await waitFor(() => expect(calls).toHaveLength(1))
    expect(calls[0].file.name).toBe('empty.txt')

    fireEvent.click(screen.getByRole('button', { name: '重试 huge.bin' }))
    expect(api.upload).toHaveBeenCalledTimes(1)
    expect(screen.getByText('超过 512 MB 上限')).toBeInTheDocument()

    await act(async () => { calls[0].resolve({ bytes: 0 }) })
    expect(await screen.findByText(/完成 1\/2/)).toBeInTheDocument()
  })
})

/* ============================================================ 编辑器 */

async function openEditor(path = 'a.txt') {
  await screen.findByText(path)
  fireEvent.doubleClick(screen.getByText(path))
  return await screen.findByRole('dialog', { name: '文件工作区' })
}

/** 工作区里某个路径的编辑面板（隐藏标签页也在 DOM 里）。 */
function paneFor(dialog: HTMLElement, path: string): HTMLElement {
  const pane = within(dialog)
    .getAllByTestId('file-pane')
    .find((element) => element.getAttribute('data-path') === path)
  if (!pane) throw new Error('找不到编辑面板：' + path)
  return pane as HTMLElement
}

/** 等 CM6 挂载并拿到 ShadowRoot 内的 EditorView。 */
async function editorViewIn(pane: HTMLElement): Promise<EditorView> {
  const host = await within(pane).findByTestId('editor-codemirror')
  await waitFor(() => expect(editorViewFor(host)).toBeTruthy())
  return editorViewFor(host) as EditorView
}

function editorText(view: EditorView): string {
  return view.state.doc.toString()
}

/** 走 CM 事务改文本，等价于用户编辑（会触发 onChange/脏状态）。 */
function setEditorText(view: EditorView, text: string) {
  act(() => {
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } })
  })
}

describe('编辑器', () => {
  it('打开文本：内容、UTF-8/LF/大小/行号状态；保存带 expect', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    const dialog = await openEditor()
    const view = await editorViewIn(paneFor(dialog, '/var/www/a.txt'))

    expect(editorText(view)).toBe('hello\n')
    expect(within(dialog).getByText('UTF-8')).toBeInTheDocument()
    expect(within(dialog).getByText('LF')).toBeInTheDocument()
    expect(within(dialog).getByText('6 B')).toBeInTheDocument()
    expect(within(dialog).getByText('第 1 行')).toBeInTheDocument()

    setEditorText(view, 'hello!\n')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.put).toHaveBeenCalledWith('/files/write', {
      path: '/var/www/a.txt',
      content: 'hello!\n',
      expect: { rev: REV, mtime: NOW, size: 6 },
    }))
    expect(env.toast.success).toHaveBeenCalledWith('已保存')
  })

  it('可编辑文件在对话框内标出「可编辑」', async () => {
    setup()
    const dialog = await openEditor()
    const pane = paneFor(dialog, '/var/www/a.txt')
    expect(within(pane).getByTestId('edit-access')).toHaveTextContent('可编辑')
    expect(within(pane).getByTestId('edit-access')).not.toHaveTextContent('只读')
  })

  it('只读路径标出「只读」，CM 只读且保存不可用', async () => {
    setup({ read: () => ({ ...TEXT, access: 'readonly' }) })
    const dialog = await openEditor()
    const pane = paneFor(dialog, '/var/www/a.txt')
    expect(within(pane).getByTestId('edit-access')).toHaveTextContent('只读')
    const view = await editorViewIn(pane)
    expect(view.state.readOnly).toBe(true)
    expect(view.contentDOM.getAttribute('contenteditable')).toBe('false')
    expect(within(pane).getByRole('button', { name: '保存' })).toBeDisabled()
  })

  it('Ctrl/Cmd+S 保存；CRLF 文件保存后仍是 CRLF', async () => {
    const { api } = setup({
      read: () => ({ ...TEXT, content: 'a\r\nb\r\n', size: 6, eol: 'crlf' }),
    })
    const dialog = await openEditor()
    const view = await editorViewIn(paneFor(dialog, '/var/www/a.txt'))
    expect(editorText(view)).toBe('a\nb\n')
    expect(within(dialog).getByText('CRLF')).toBeInTheDocument()

    setEditorText(view, 'a\nc\n')
    fireEvent.keyDown(window, { key: 's', ctrlKey: true })
    await waitFor(() => expect(api.put).toHaveBeenCalledWith('/files/write', {
      path: '/var/www/a.txt',
      content: 'a\r\nc\r\n',
      expect: { rev: REV, mtime: NOW, size: 6 },
    }))
  })

  it('二进制：只读说明，不渲染乱码、没有文本输入', async () => {
    setup({
      read: () => {
        throw errorResponse(400, '二进制文件，不能当文本编辑（4 字节）')
      },
    })
    const dialog = await openEditor()
    expect(await within(dialog).findByText('只读：不能当文本编辑')).toBeInTheDocument()
    expect(within(dialog).getByText('二进制文件，不能当文本编辑（4 字节）')).toBeInTheDocument()
    expect(within(dialog).queryByTestId('editor-codemirror')).toBeNull()
  })

  it('超过 2 MB：提示改用上传', async () => {
    setup({
      read: () => {
        throw errorResponse(413, '内容过大（3145728 字节，上限 2097152 字节）', '大文件请走上传/下载，不要用文本编辑接口')
      },
    })
    const dialog = await openEditor()
    expect(await within(dialog).findByText('只读：文件超过 2 MB')).toBeInTheDocument()
    expect(within(dialog).getByText(/用「上传」/)).toBeInTheDocument()
  })

  it('409：载入新内容替换编辑器并清掉未保存状态', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    const current = { ...TEXT, content: 'changed\n', size: 8, mtime: NOW + 5, rev: NEXT_REV }
    api.put.mockRejectedValueOnce(new ApiError({
      kind: 'http',
      status: 409,
      message: '文件已被改过：/var/www/a.txt',
      body: { error: '文件已被改过：/var/www/a.txt', current },
    }))
    const dialog = await openEditor()
    const view = await editorViewIn(paneFor(dialog, '/var/www/a.txt'))
    setEditorText(view, 'mine\n')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    expect(await within(dialog).findByText('文件在你编辑期间被改过了')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '载入新内容' }))
    await waitFor(() => expect(editorText(view)).toBe('changed\n'))
    expect(within(dialog).queryByText('未保存')).toBeNull()
  })

  it('409 的仍然覆盖先二次确认，再用 current 作新 expect', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    const current = { ...TEXT, content: 'changed\n', size: 8, mtime: NOW + 5, rev: NEXT_REV }
    api.put
      .mockRejectedValueOnce(new ApiError({
        kind: 'http',
        status: 409,
        message: '文件已被改过：/var/www/a.txt',
        body: { error: '文件已被改过：/var/www/a.txt', current },
      }))
      .mockResolvedValueOnce({ rev: 'c'.repeat(64), mtime: NOW + 9, size: 5, backup: null })
    const dialog = await openEditor()
    const view = await editorViewIn(paneFor(dialog, '/var/www/a.txt'))
    setEditorText(view, 'mine\n')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))
    await within(dialog).findByText('文件在你编辑期间被改过了')
    await user.click(within(dialog).getByRole('button', { name: '仍然覆盖' }))

    const confirm = await screen.findByRole('dialog', { name: '仍然覆盖磁盘上的新内容？' })
    await user.click(within(confirm).getByRole('button', { name: '仍然覆盖' }))
    await waitFor(() => expect(api.put).toHaveBeenCalledTimes(2))
    expect(api.put.mock.calls[1][1]).toEqual({
      path: '/var/www/a.txt',
      content: 'mine\n',
      expect: { rev: NEXT_REV, mtime: NOW + 5, size: 8 },
    })
  })

  it('未保存关闭要确认：继续编辑留在原地，放弃才关闭标签页', async () => {
    const user = userEvent.setup()
    setup()
    const dialog = await openEditor()
    setEditorText(await editorViewIn(paneFor(dialog, '/var/www/a.txt')), 'changed\n')

    await user.click(within(dialog).getByRole('button', { name: '关闭标签页 a.txt' }))
    const confirm = await screen.findByRole('dialog', { name: '放弃未保存的修改？' })
    await user.click(within(confirm).getByRole('button', { name: '继续编辑' }))
    expect(within(dialog).getByRole('tab', { name: 'a.txt，未保存' })).toBeInTheDocument()

    await user.click(within(dialog).getByRole('button', { name: '关闭标签页 a.txt' }))
    await user.click(within(await screen.findByRole('dialog', { name: '放弃未保存的修改？' })).getByRole('button', { name: '放弃修改' }))
    await waitFor(() => expect(within(dialog).queryByRole('tab', { name: /a\.txt/ })).toBeNull())
    /* 工作区不因为最后一个标签关闭而消失；可以继续从文件树打开文件。 */
    expect(screen.getByRole('dialog', { name: '文件工作区' })).toBeInTheDocument()
    expect(within(dialog).getByText('从左侧文件树选择文件开始编辑')).toBeInTheDocument()
  })

  it('Esc 关闭工作区：有未保存修改先确认，确认后才关闭', async () => {
    const user = userEvent.setup()
    setup()
    const dialog = await openEditor()
    setEditorText(await editorViewIn(paneFor(dialog, '/var/www/a.txt')), 'changed\n')
    await within(dialog).findByRole('tab', { name: 'a.txt，未保存' })

    await user.keyboard('{Escape}')
    const confirm = await screen.findByRole('dialog', { name: '关闭文件工作区？' })
    expect(within(confirm).getByText(/还有 1 个文件未保存/)).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '继续编辑' }))
    expect(screen.getByRole('dialog', { name: '文件工作区' })).toBeInTheDocument()

    await user.keyboard('{Escape}')
    await user.click(
      within(await screen.findByRole('dialog', { name: '关闭文件工作区？' })).getByRole('button', {
        name: '关闭工作区',
      }),
    )
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '文件工作区' })).toBeNull())
  })

  it('宿主配置 Banner 常驻；无 nginx_test 剧本时不出按钮', async () => {
    const { api } = setup({ read: () => ({ ...TEXT, access: 'host_config' }) })
    const dialog = await openEditor()
    expect(await within(dialog).findByText('你改的是宿主配置')).toBeInTheDocument()
    await waitFor(() => expect(api.get.mock.calls.some((call) => call[0] === '/playbooks')).toBe(true))
    expect(within(dialog).queryByRole('button', { name: '去预演 nginx_test' })).toBeNull()
  })

  it('nginx_test 剧本存在时才渲染「去预演」，点击打开预演对话框', async () => {
    const user = userEvent.setup()
    setup({
      read: () => ({ ...TEXT, access: 'host_config' }),
      playbooks: () => ({
        items: [{ id: 'nginx_test', name: 'Nginx 配置校验', description: 'nginx -t', params: [], builtin: true }],
      }),
    })
    const dialog = await openEditor()
    const button = await within(dialog).findByRole('button', { name: '去预演 nginx_test' })
    await user.click(button)
    const run = await screen.findByRole('dialog', { name: 'playbook-run', hidden: true })
    expect(run).toHaveTextContent('预演 nginx_test')
  })
})

/* ============================================================ 文件工作区 */

describe('文件工作区', () => {
  it('打开文本进入工作区：标签页、树根与状态栏', async () => {
    setup()
    const dialog = await openEditor('a.txt')

    expect(within(dialog).getByRole('tab', { name: 'a.txt' })).toHaveAttribute('aria-selected', 'true')
    const treePanel = within(dialog).getByTestId('file-tree')
    expect(within(treePanel).getByText('/var/www')).toBeInTheDocument()
    const tree = within(dialog).getByRole('tree', { name: '文件树' })
    expect(within(tree).getByRole('treeitem', { name: 'site' })).toBeInTheDocument()
    expect(within(tree).getByRole('treeitem', { name: 'a.txt' })).toBeInTheDocument()

    const pane = paneFor(dialog, '/var/www/a.txt')
    expect(editorText(await editorViewIn(pane))).toBe('hello\n')
    const status = within(pane).getByTestId('editor-status')
    expect(within(status).getByText('Text')).toBeInTheDocument()
    expect(within(status).getByText('UTF-8')).toBeInTheDocument()
    expect(within(status).getByText('LF')).toBeInTheDocument()
    expect(within(status).getByText('6 B')).toBeInTheDocument()
    expect(within(status).getByText('第 1 行')).toBeInTheDocument()
    expect(within(status).getByText('第 1 列')).toBeInTheDocument()
    expect(within(status).getByText('已保存')).toBeInTheDocument()
  })


  it('固定标签与会话恢复：重新打开仍保持固定', async () => {
    const user = userEvent.setup()
    setup()
    let dialog = await openEditor('a.txt')
    await user.click(within(dialog).getByRole('button', { name: '固定标签 a.txt' }))
    expect(within(dialog).getByRole('button', { name: '取消固定 a.txt' })).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '关闭标签页 a.txt' })).toBeDisabled()

    await user.click(within(dialog).getByRole('button', { name: '关闭工作区' }))
    dialog = await openEditor('a.txt')
    expect(within(dialog).getByRole('button', { name: '取消固定 a.txt' })).toBeInTheDocument()
  })

  it('PDF 文件直接进入只读 PDF 预览，不读取二进制', async () => {
    const { api } = setup({}, '/files?path=/var/www&edit=/var/www/doc.pdf')
    expect(await screen.findByTestId('pdf-preview')).toBeInTheDocument()
    expect(api.get.mock.calls.some((call) => call[0] === '/files/read' && String(call[1]?.query?.path ?? '').endsWith('doc.pdf'))).toBe(false)
  })

  it('?edit= 绝对路径直达工作区：文件可不在当前 path 下，地址移除 edit 保留 path', async () => {
    setup({}, '/files?path=/var/www&edit=/etc/nginx/nginx.conf')
    const dialog = await screen.findByRole('dialog', { name: '文件工作区' })
    expect(within(dialog).getByRole('tab', { name: 'nginx.conf' })).toHaveAttribute('aria-selected', 'true')
    const treePanel = within(dialog).getByTestId('file-tree')
    expect(within(treePanel).getByText('/etc/nginx')).toBeInTheDocument()

    await waitFor(() => {
      const search = new URLSearchParams(screen.getByTestId('location').dataset.search)
      expect(search.get('path')).toBe('/var/www')
      expect(search.has('edit')).toBe(false)
    })
  })

  it('?edit= 打开后关闭工作区不会被 URL 重新打开', async () => {
    setup({}, '/files?path=/var/www&edit=/etc/nginx/nginx.conf')
    const dialog = await screen.findByRole('dialog', { name: '文件工作区' })
    await userEvent.setup().click(within(dialog).getByRole('button', { name: '关闭工作区' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '文件工作区' })).toBeNull())
    expect(screen.getByText('a.txt')).toBeInTheDocument()
    expect(screen.queryByRole('dialog', { name: '文件工作区' })).toBeNull()
  })

  it('?edit= 相对路径忽略，不打开工作区也不读文件', async () => {
    const { api } = setup({}, '/files?path=/var/www&edit=etc/nginx/nginx.conf')
    await screen.findByText('a.txt')
    expect(screen.queryByRole('dialog', { name: '文件工作区' })).toBeNull()
    expect(api.get.mock.calls.some((call) => call[0] === '/files/read')).toBe(false)
  })

  it('树根是打开文件所在目录（?path= 附近），不递归全盘', async () => {
    setup({}, '/files?path=/var/www/site')
    const dialog = await openEditor('inside.txt')
    const treePanel = within(dialog).getByTestId('file-tree')
    expect(within(treePanel).getByText('/var/www/site')).toBeInTheDocument()
    const tree = within(dialog).getByRole('tree', { name: '文件树' })
    expect(within(tree).getByRole('treeitem', { name: 'inside.txt' })).toBeInTheDocument()
    expect(within(tree).queryByText('/')).toBeNull()
  })

  it('文件树懒加载：展开目录才请求，点树里的文件打开新标签', async () => {
    const { api } = setup()
    const dialog = await openEditor('a.txt')
    expect(listCalls(api, '/var/www/site')).toBe(0)

    const tree = within(dialog).getByRole('tree', { name: '文件树' })
    fireEvent.click(within(tree).getByRole('button', { name: '展开 site' }))
    await waitFor(() => expect(listCalls(api, '/var/www/site')).toBe(1))

    const file = await within(tree).findByRole('treeitem', { name: 'inside.txt' })
    fireEvent.click(file)
    expect(await within(dialog).findByRole('tab', { name: 'inside.txt' })).toHaveAttribute('aria-selected', 'true')
    const pane = paneFor(dialog, '/var/www/site/inside.txt')
    expect(editorText(await editorViewIn(pane))).toBe('hello\n')
  })

  it('多标签切换不丢草稿；未保存标签有圆点，方向键可切换', async () => {
    setup()
    const dialog = await openEditor('a.txt')
    const aPane = paneFor(dialog, '/var/www/a.txt')
    const aView = await editorViewIn(aPane)
    setEditorText(aView, 'draft a\n')

    const aTab = await within(dialog).findByRole('tab', { name: 'a.txt，未保存' })
    expect(within(aTab).getByTestId('dirty-dot')).toBeInTheDocument()

    const tree = within(dialog).getByRole('tree', { name: '文件树' })
    fireEvent.click(within(tree).getByRole('treeitem', { name: '中文.txt' }))
    await waitFor(() => expect(paneFor(dialog, '/var/www/中文.txt')).toBeInTheDocument())
    expect(within(dialog).getByRole('tab', { name: '中文.txt' })).toHaveAttribute('aria-selected', 'true')
    expect(within(dialog).getByRole('tab', { name: 'a.txt，未保存' })).toBeInTheDocument()

    const zhTab = within(dialog).getByRole('tab', { name: '中文.txt' })
    zhTab.focus()
    fireEvent.keyDown(zhTab, { key: 'ArrowLeft' })
    expect(within(dialog).getByRole('tab', { name: 'a.txt，未保存' })).toHaveAttribute('aria-selected', 'true')
    expect(editorText(await editorViewIn(paneFor(dialog, '/var/www/a.txt')))).toBe('draft a\n')
  })

  it('状态栏随光标更新行列，改动后从已保存变为未保存', async () => {
    setup({ read: () => ({ ...TEXT, content: 'one\ntwo\n', size: 8 }) })
    const dialog = await openEditor()
    const pane = paneFor(dialog, '/var/www/a.txt')
    const view = await editorViewIn(pane)

    await act(async () => {
      view.focus()
      view.dispatch({ selection: EditorSelection.cursor(6) })
    })
    const status = within(pane).getByTestId('editor-status')
    expect(within(status).getByText('第 2 行')).toBeInTheDocument()
    expect(within(status).getByText('第 3 列')).toBeInTheDocument()
    expect(within(status).getByText('已保存')).toBeInTheDocument()

    setEditorText(view, 'one\ntwo\nthree')
    await waitFor(() => expect(within(status).getByText('未保存')).toBeInTheDocument())
    expect(within(status).getByText('共 3 行')).toBeInTheDocument()
  })

  it('Markdown 默认展开预览：标题、列表、粗体与行内代码都渲染为 DOM，可手动收起', async () => {
    const user = userEvent.setup()
    const markdown = '# 标题\n\n- 一\n- 二\n\n**粗体** 和 `code`\n'
    setup({ read: () => ({ ...TEXT, content: markdown, size: markdown.length }) }, '/files?path=/docs')
    const dialog = await openEditor('notes.md')
    const pane = paneFor(dialog, '/docs/notes.md')

    const preview = await within(pane).findByTestId('editor-preview')
    expect(within(preview).getByTestId('markdown-preview')).toBeInTheDocument()
    expect(within(preview).getByRole('heading', { name: '标题' })).toBeInTheDocument()
    expect(within(preview).getAllByRole('listitem')).toHaveLength(2)
    expect(within(preview).getByText('粗体', { selector: 'strong' })).toBeInTheDocument()
    expect(within(preview).getByText('code', { selector: 'code' })).toBeInTheDocument()
    expect(within(preview).getByText('只读，随编辑更新')).toBeInTheDocument()
    expect(within(preview).queryByTestId('editor-codemirror')).toBeNull()

    await user.click(within(pane).getByRole('button', { name: '隐藏预览' }))
    expect(within(pane).queryByTestId('editor-preview')).toBeNull()
    await user.click(within(pane).getByRole('button', { name: '预览' }))
    expect(await within(pane).findByTestId('editor-preview')).toBeInTheDocument()
  })

  it('代码预览默认收起，仍是只读的 CodePreview，编辑区是 CodeMirror', async () => {
    const user = userEvent.setup()
    const code = 'const answer: number = 42\n'
    setup({ read: () => ({ ...TEXT, content: code, size: code.length }) }, '/files?path=/code')
    const dialog = await openEditor('app.ts')
    const pane = paneFor(dialog, '/code/app.ts')
    const view = await editorViewIn(pane)
    expect(within(pane).getByTestId('editor-codemirror')).toBeInTheDocument()
    expect(editorText(view)).toBe(code)
    expect(within(pane).queryByTestId('editor-preview')).toBeNull()

    await user.click(within(pane).getByRole('button', { name: '预览' }))
    const preview = await within(pane).findByTestId('editor-preview')
    await waitFor(() => expect(within(preview).getByTestId('code-preview')).toHaveTextContent('const answer'))
    expect(within(preview).queryByTestId('editor-codemirror')).toBeNull()
    expect(within(pane).getByTestId('editor-status')).toHaveTextContent('TypeScript')
  })

  it('WASM 加载失败时回退 Shiki，不显示 Rust/WASM 角标', async () => {
    env.wasm.load.mockRejectedValue(new Error('Wasm code generation disallowed by embedder'))
    const user = userEvent.setup()
    const code = 'const answer: number = 42\n'
    setup({ read: () => ({ ...TEXT, content: code, size: code.length }) }, '/files?path=/code')
    const dialog = await openEditor('app.ts')
    const pane = paneFor(dialog, '/code/app.ts')

    await user.click(within(pane).getByRole('button', { name: '预览' }))
    const preview = await within(pane).findByTestId('editor-preview')
    await waitFor(() => expect(within(preview).getByTestId('code-preview')).toHaveTextContent('const answer'))
    expect(within(preview).queryByTestId('wasm-highlight-badge')).toBeNull()
    expect(within(pane).getByTestId('editor-codemirror')).toBeInTheDocument()
  })

  it('WASM 可用时优先渲染 Rust token 并显示角标', async () => {
    env.wasm.load.mockResolvedValue({
      highlight: () => [
        {
          tokens: [
            { text: 'const ', scope: 'storage.type.typescript', color: '#b48ead' },
            { text: 'answer: number = 42', scope: 'variable.other.typescript', color: '#c0c5ce' },
          ],
        },
        { tokens: [] },
      ],
    })
    const user = userEvent.setup()
    const code = 'const answer: number = 42\n'
    setup({ read: () => ({ ...TEXT, content: code, size: code.length }) }, '/files?path=/code')
    const dialog = await openEditor('app.ts')
    const pane = paneFor(dialog, '/code/app.ts')

    await user.click(within(pane).getByRole('button', { name: '预览' }))
    const preview = await within(pane).findByTestId('editor-preview')
    await waitFor(() => expect(within(preview).getByTestId('wasm-highlight-badge')).toBeInTheDocument())
    expect(within(preview).getByTestId('code-preview')).toHaveTextContent('const answer: number = 42')
    expect(within(preview).getByText('const')).toHaveClass('text-violet-700')
    expect(within(pane).getByTestId('editor-codemirror')).toBeInTheDocument()
  })

  it('图片：按扩展名走同源下载地址只读预览，不读文本；失败显示文字并可重试', async () => {
    const { api } = setup({}, '/files?path=/img')
    const dialog = await openEditor('photo.png')
    const pane = paneFor(dialog, '/img/photo.png')

    const image = await within(pane).findByTestId('image-preview')
    const img = within(image).getByTestId('image-preview-img')
    expect(img).toHaveAttribute('src', '/api/files/download?path=%2Fimg%2Fphoto.png')
    expect(img).toHaveAttribute('alt', 'photo.png')
    expect(within(image).getByText('PNG')).toBeInTheDocument()
    expect(within(pane).getByTestId('edit-access')).toHaveTextContent('只读')
    expect(within(image).getByText(/超大图片可能加载较慢/)).toBeInTheDocument()
    expect(within(pane).queryByTestId('editor-codemirror')).toBeNull()
    expect(within(pane).queryByRole('button', { name: '保存' })).toBeNull()
    expect(api.get.mock.calls.some((call) => call[0] === '/files/read')).toBe(false)

    Object.defineProperty(img, 'naturalWidth', { configurable: true, value: 800 })
    Object.defineProperty(img, 'naturalHeight', { configurable: true, value: 600 })
    fireEvent.load(img)
    expect(await within(image).findByText('800 × 600')).toBeInTheDocument()

    fireEvent.error(img)
    const failure = await within(pane).findByTestId('image-preview-error')
    expect(failure).toHaveTextContent('无法在面板内显示这张图片')
    expect(failure).toHaveTextContent('面板不会伪造预览')
    expect(within(pane).queryByTestId('image-preview-img')).toBeNull()
    expect(within(pane).getByRole('button', { name: '重试' })).toBeInTheDocument()
  })

  it('CodeMirror 6 挂在 ShadowRoot：不污染文档样式，不加载 Monaco/Ace', async () => {
    setup()
    const dialog = await openEditor()
    const pane = paneFor(dialog, '/var/www/a.txt')
    const host = within(pane).getByTestId('editor-codemirror')
    expect(host.shadowRoot?.querySelector('.cm-editor')).not.toBeNull()
    /* CM6 的 DOM 只在 ShadowRoot 里；文档流里没有额外 style/iframe。 */
    expect(pane.querySelector('.cm-editor')).toBeNull()
    expect(pane.querySelector('style')).toBeNull()
    expect(pane.querySelector('.monaco-editor')).toBeNull()
    expect(pane.querySelector('.ace_editor')).toBeNull()
    expect(pane.querySelector('iframe')).toBeNull()
    expect(pane).not.toHaveAttribute('style')
  })

  it('关闭工作区汇总未保存文件；继续编辑保留工作区，放弃才关闭', async () => {
    const user = userEvent.setup()
    setup()
    const dialog = await openEditor()
    setEditorText(await editorViewIn(paneFor(dialog, '/var/www/a.txt')), 'changed\n')
    await within(dialog).findByRole('tab', { name: 'a.txt，未保存' })

    await user.click(within(dialog).getByRole('button', { name: '关闭工作区' }))
    const confirm = await screen.findByRole('dialog', { name: '关闭文件工作区？' })
    expect(within(confirm).getByText(/还有 1 个文件未保存/)).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '继续编辑' }))
    expect(screen.getByRole('dialog', { name: '文件工作区' })).toBeInTheDocument()

    await user.click(within(dialog).getByRole('button', { name: '关闭工作区' }))
    await user.click(
      within(await screen.findByRole('dialog', { name: '关闭文件工作区？' })).getByRole('button', {
        name: '关闭工作区',
      }),
    )
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '文件工作区' })).toBeNull())
  })
})

describe('工作区映射（纯函数）', () => {
  it('扩展名映射到 Winc 图标与语言；未知类型回落到通用图标/纯文本', () => {
    expect(fileIconKind('app.ts')).toBe('typescript')
    expect(fileIconKind('main.rs')).toBe('rust')
    expect(fileIconKind('package.json')).toBe('project')
    expect(fileIconKind('README')).toBe('file')
    expect(fileLanguage('nginx.conf')).toEqual({ label: 'Nginx', preview: 'nginx' })
    expect(fileLanguage('/etc/nginx/default.conf')).toEqual({ label: 'Nginx', preview: 'nginx' })
    expect(fileLanguage('sshd_config')).toEqual({ label: '配置', preview: 'plaintext' })
    expect(fileLanguage('app.tsx')).toEqual({ label: 'TSX', preview: 'tsx' })
    expect(fileLanguage('notes.md')).toEqual({ label: 'Markdown', preview: 'markdown' })
    expect(fileLanguage('index.html')).toEqual({ label: 'HTML', preview: 'html' })
    expect(fileLanguage('app.css')).toEqual({ label: 'CSS', preview: 'css' })
    expect(fileLanguage('index.php')).toEqual({ label: 'PHP', preview: 'php' })
    expect(fileLanguage('main.py')).toEqual({ label: 'Python', preview: 'python' })
    expect(fileLanguage('Dockerfile')).toEqual({ label: 'Dockerfile', preview: 'dockerfile' })
    expect(fileLanguage('README')).toEqual({ label: 'Text', preview: 'plaintext' })
    expect(imagePreviewInfo('photo.PNG')).toEqual({ label: 'PNG', mime: 'image/png' })
    expect(imagePreviewInfo('/a/b.jpeg')).toEqual({ label: 'JPEG', mime: 'image/jpeg' })
    expect(imagePreviewInfo('anim.gif')?.label).toBe('GIF')
    expect(imagePreviewInfo('pic.webp')?.label).toBe('WebP')
    expect(imagePreviewInfo('logo.svg')).toEqual({ label: 'SVG', mime: 'image/svg+xml' })
    expect(imagePreviewInfo('notes.md')).toBeNull()
    expect(cursorColumn('ab\ncd', 3)).toBe(1)
    expect(cursorColumn('ab\ncd', 4)).toBe(2)
  })
})

/* ============================================================ 历史版本（M15-09） */

const BACKUP_NEW = { name: 'a.txt-20261127-101500-0001', bytes: 12, mtime: NOW }
const BACKUP_OLD = { name: 'a.txt-20261126-090000-0002', bytes: 2048, mtime: NOW - 86400 }
const BACKUPS = { path: '/var/www/a.txt', items: [BACKUP_NEW, BACKUP_OLD] }

type User = ReturnType<typeof userEvent.setup>

function restoreCalls(api: MockApi) {
  return api.post.mock.calls.filter(([path]) => path === '/files/restore')
}

async function openHistory(user: User) {
  const editor = await openEditor()
  await user.click(within(editor).getByRole('button', { name: '历史版本' }))
  const dialog = await screen.findByRole('dialog', { name: '历史版本' })
  return { editor, dialog }
}

async function chooseBackup(user: User, dialog: HTMLElement, name = BACKUP_NEW.name) {
  await user.click(await within(dialog).findByRole('button', { name: '预览备份 ' + name }))
}

describe('历史版本', () => {
  it('空态：没有备份时显示「还没有历史备份」', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    const { dialog } = await openHistory(user)

    expect(await within(dialog).findByText('还没有历史备份')).toBeInTheDocument()
    expect(api.get).toHaveBeenCalledWith('/files/backups', { query: { path: '/var/www/a.txt' } })
  })

  it('列表显示时间/大小；点条目只读预览备份内容', async () => {
    const user = userEvent.setup()
    const { api } = setup({
      backups: () => BACKUPS,
      backupRead: () => ({ ...TEXT, content: 'old version\n', size: 12 }),
    })
    const { dialog } = await openHistory(user)
    const newest = await within(dialog).findByRole('button', { name: '预览备份 ' + BACKUP_NEW.name })
    expect(within(newest).getByText(formatMtime(BACKUP_NEW.mtime))).toBeInTheDocument()
    expect(within(newest).getByText('12 B')).toBeInTheDocument()

    const older = within(dialog).getByRole('button', { name: '预览备份 ' + BACKUP_OLD.name })
    expect(within(older).getByText(formatSize(BACKUP_OLD.bytes))).toBeInTheDocument()

    await user.click(newest)
    const preview = await within(dialog).findByTestId('backup-preview')
    expect(preview).toHaveTextContent('old version')
    expect(api.get).toHaveBeenCalledWith('/files/backups/read', {
      query: { path: '/var/www/a.txt', name: BACKUP_NEW.name },
    })
    expect(within(dialog).getByRole('button', { name: '恢复此版本' })).toBeEnabled()
  })

  it('恢复：二次确认说明先备份当前文件；成功后关闭并重新读取', async () => {
    const user = userEvent.setup()
    let reads = 0
    const { api } = setup({
      backups: () => BACKUPS,
      backupRead: () => ({ ...TEXT, content: 'old version\n', size: 12 }),
      read: () => {
        reads += 1
        return reads === 1
          ? TEXT
          : { ...TEXT, content: 'restored\n', size: 9, mtime: NOW + 5, rev: 'c'.repeat(64) }
      },
    })
    api.post.mockImplementation((path: string) =>
      path === '/files/restore'
        ? Promise.resolve({ bytes: 9, backup: '/var/lib/zaobot/backups/files/x' })
        : Promise.resolve({}),
    )
    const { editor, dialog } = await openHistory(user)
    await chooseBackup(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: '恢复此版本' }))

    const confirm = await screen.findByRole('dialog', { name: '恢复到这个历史版本？' })
    expect(within(confirm).getByText(/恢复前会先备份当前文件/)).toBeInTheDocument()
    await user.click(within(confirm).getByRole('button', { name: '恢复' }))

    await waitFor(() => expect(restoreCalls(api)).toHaveLength(1))
    expect(restoreCalls(api)[0][1]).toEqual({ path: '/var/www/a.txt', name: BACKUP_NEW.name })
    expect(restoreCalls(api)[0][2]).toEqual({ timeoutMs: 0 })
    await waitFor(() => {
      const host = within(editor).getByTestId('editor-codemirror')
      expect(editorViewFor(host)?.state.doc.toString()).toBe('restored\n')
    })
    expect(reads).toBe(2)
    expect(screen.queryByRole('dialog', { name: '历史版本' })).toBeNull()
    expect(env.toast.success).toHaveBeenCalledWith('已恢复，恢复前的文件已备份')
  })

  it('取消恢复确认：零写请求，也不重新读取', async () => {
    const user = userEvent.setup()
    const { api } = setup({ backups: () => BACKUPS })
    const { dialog } = await openHistory(user)
    await chooseBackup(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: '恢复此版本' }))

    const confirm = await screen.findByRole('dialog', { name: '恢复到这个历史版本？' })
    await user.click(within(confirm).getByRole('button', { name: '取消' }))
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: '恢复到这个历史版本？' })).toBeNull(),
    )

    expect(restoreCalls(api)).toHaveLength(0)
    expect(api.get.mock.calls.filter(([path]) => path === '/files/read')).toHaveLength(1)
    expect(dialog).toBeInTheDocument()
  })

  it('敏感路径恢复 400：密码换 token 后重试；密码/token 不进 DOM/URL', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup(
      {
        read: () => ({ ...TEXT, access: 'host_config' }),
        backups: () => ({
          path: '/etc/nginx/nginx.conf',
          items: [{ name: 'nginx.conf-20261127-101500-0001', bytes: 6, mtime: NOW }],
        }),
      },
      '/files?path=/etc/nginx',
    )
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    let restoreTries = 0
    api.post.mockImplementation((path: string) => {
      if (path === '/files/reauth') return Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
      if (path === '/files/restore') {
        restoreTries += 1
        if (restoreTries === 1) return Promise.reject(reauthRequired())
        return Promise.resolve({ bytes: 6 })
      }
      return Promise.resolve({})
    })

    await screen.findByText('nginx.conf')
    fireEvent.doubleClick(screen.getByText('nginx.conf'))
    const editor = await screen.findByRole('dialog', { name: '文件工作区' })
    await user.click(within(editor).getByRole('button', { name: '历史版本' }))
    const dialog = await screen.findByRole('dialog', { name: '历史版本' })
    await chooseBackup(user, dialog, 'nginx.conf-20261127-101500-0001')
    await user.click(within(dialog).getByRole('button', { name: '恢复此版本' }))
    const confirm = await screen.findByRole('dialog', { name: '恢复到这个历史版本？' })
    await user.click(within(confirm).getByRole('button', { name: '恢复' }))

    await waitFor(() => expect(restoreTries).toBe(2))
    expect(reauth.ask).toHaveBeenCalledTimes(1)
    const reauthCall = api.post.mock.calls.find(([path]) => path === '/files/reauth')
    expect(reauthCall?.[1]).toEqual({ password: 'pw-secret-123', scope: 'restore' })
    const calls = restoreCalls(api)
    expect(calls[0][1]).toEqual({
      path: '/etc/nginx/nginx.conf',
      name: 'nginx.conf-20261127-101500-0001',
    })
    expect(calls[0][2]).toEqual({ timeoutMs: 0 })
    expect(calls[1][1]).toEqual(calls[0][1])
    expect(calls[1][2]).toEqual({ headers: { 'x-zaobot-reauth': 'tok-abc-999' }, timeoutMs: 0 })
    expect(document.body.textContent).not.toContain('pw-secret-123')
    expect(document.body.textContent).not.toContain('tok-abc-999')
    expect(screen.getByTestId('location').dataset.search).toBe('?path=/etc/nginx')
    expect(env.toast.success.mock.calls.flat().join(' ')).not.toContain('tok-abc-999')
    expect(env.toast.error.mock.calls.flat().join(' ')).not.toContain('pw-secret-123')
  })

  it('列表 403：显示服务端文案并可重试', async () => {
    const user = userEvent.setup()
    let attempts = 0
    const { api } = setup({
      backups: () => {
        attempts += 1
        if (attempts === 1) throw errorResponse(403, '该路径受面板保护')
        return BACKUPS
      },
    })
    const { dialog } = await openHistory(user)

    expect(await within(dialog).findByText('该路径受面板保护')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '重试' }))
    expect(
      await within(dialog).findByRole('button', { name: '预览备份 ' + BACKUP_NEW.name }),
    ).toBeInTheDocument()
    expect(api.get.mock.calls.filter(([path]) => path === '/files/backups')).toHaveLength(2)
  })

  it('预览 413：显示「备份超过 2 MB」与服务端错误，不渲染内容', async () => {
    const user = userEvent.setup()
    setup({
      backups: () => BACKUPS,
      backupRead: () => {
        throw errorResponse(
          413,
          '备份内容过大（3145728 字节，上限 2097152 字节）',
          '大文件请下载后用本地编辑器查看',
        )
      },
    })
    const { dialog } = await openHistory(user)
    await chooseBackup(user, dialog)

    expect(await within(dialog).findByText('备份超过 2 MB，不能预览')).toBeInTheDocument()
    expect(within(dialog).getByText(/3145728 字节/)).toBeInTheDocument()
    expect(within(dialog).queryByTestId('backup-preview')).toBeNull()
  })

  it('恢复 403：错误就地显示，对话框保持打开', async () => {
    const user = userEvent.setup()
    const { api } = setup({ backups: () => BACKUPS })
    api.post.mockImplementation((path: string) =>
      path === '/files/restore'
        ? Promise.reject(errorResponse(403, '目标路径受面板保护'))
        : Promise.resolve({}),
    )
    const { dialog } = await openHistory(user)
    await chooseBackup(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: '恢复此版本' }))
    const confirm = await screen.findByRole('dialog', { name: '恢复到这个历史版本？' })
    await user.click(within(confirm).getByRole('button', { name: '恢复' }))

    expect(await within(dialog).findByText('目标路径受面板保护')).toBeInTheDocument()
    expect(dialog).toBeInTheDocument()
    expect(restoreCalls(api)).toHaveLength(1)
  })

  it('375：对话框、列表与预览都内部滚动，不横向溢出', async () => {
    const user = userEvent.setup()
    setup({
      backups: () => BACKUPS,
      backupRead: () => ({ ...TEXT, content: 'x'.repeat(400) + '\n', size: 401 }),
    })
    const { dialog } = await openHistory(user)

    expect(dialog).toHaveClass('max-h-[85dvh]', 'sm:max-w-lg')
    const list = await within(dialog).findByTestId('backup-list')
    expect(list).toHaveClass('max-h-56', 'min-w-0', 'overflow-y-auto')

    await chooseBackup(user, dialog)
    const preview = await within(dialog).findByTestId('backup-preview')
    expect(preview).toHaveClass('max-h-56', 'max-w-full', 'overflow-auto')
  })
})

/* ============================================================ 敏感写入再认证（M15-08 C2c / M15-10 scope） */

describe('敏感写入再认证', () => {
  it('普通路径写入不询问密码，也不请求 /files/reauth', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup()
    await screen.findByText('a.txt')
    await clickToolbarNew(user)
    const input = screen.getByLabelText('新文件夹名')
    fireEvent.change(input, { target: { value: 'logs' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    await waitFor(() => expect(api.post).toHaveBeenCalledWith('/files/mkdir', { path: '/var/www/logs' }))
    expect(reauth.ask).not.toHaveBeenCalled()
    expect(api.post.mock.calls.some(([path]) => path === '/files/reauth')).toBe(false)
    expect(env.toast.success).toHaveBeenCalledWith(expect.stringContaining('已新建文件夹 logs'))
  })

  it('敏感写入 400：询问一次当前密码，换 token 后带 X-ZaoBot-Reauth 重试成功', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    let mkdirCalls = 0
    api.post.mockImplementation((path: string) => {
      if (path === '/files/reauth') return Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
      if (path === '/files/mkdir') {
        mkdirCalls += 1
        if (mkdirCalls === 1) return Promise.reject(reauthRequired())
        return Promise.resolve({})
      }
      return Promise.resolve({})
    })
    await screen.findByText('nginx.conf')
    await clickToolbarNew(user)
    const input = screen.getByLabelText('新文件夹名')
    fireEvent.change(input, { target: { value: 'safe' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    await waitFor(() => expect(mkdirCalls).toBe(2))
    expect(reauth.ask).toHaveBeenCalledTimes(1)
    expect(reauth.ask).toHaveBeenCalledWith(expect.objectContaining({ title: '需要当前密码' }))
    const reauthCall = api.post.mock.calls.find(([path]) => path === '/files/reauth')
    expect(reauthCall?.[1]).toEqual({ password: 'pw-secret-123', scope: 'mkdir' })
    const mkdir = api.post.mock.calls.filter(([path]) => path === '/files/mkdir')
    expect(mkdir).toHaveLength(2)
    expect(mkdir[0][2]).toBeUndefined()
    expect(mkdir[1][2]).toEqual({ headers: { 'x-zaobot-reauth': 'tok-abc-999' } })
    expect(env.toast.success).toHaveBeenCalledWith(expect.stringContaining('已新建文件夹 safe'))
    /* 密码/token 不进 DOM、URL、toast。 */
    expect(document.body.textContent).not.toContain('pw-secret-123')
    expect(document.body.textContent).not.toContain('tok-abc-999')
    expect(screen.getByTestId('location').dataset.search).toBe('?path=/etc/nginx')
    expect(env.toast.success.mock.calls.flat().join(' ')).not.toContain('pw-secret-123')
    expect(env.toast.error.mock.calls.flat().join(' ')).not.toContain('tok-abc-999')
  })

  it('取消再认证：原 400 只发一次，不换 token、不重试', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce(null)
    api.post.mockImplementation((path: string) =>
      path === '/files/mkdir' ? Promise.reject(reauthRequired()) : Promise.resolve({}),
    )
    await screen.findByText('nginx.conf')
    await clickToolbarNew(user)
    const input = screen.getByLabelText('新文件夹名')
    fireEvent.change(input, { target: { value: 'safe' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('新建失败')))
    expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('需要输入当前密码'))
    expect(reauth.ask).toHaveBeenCalledTimes(1)
    expect(api.post.mock.calls.filter(([path]) => path === '/files/mkdir')).toHaveLength(1)
    expect(api.post.mock.calls.some(([path]) => path === '/files/reauth')).toBe(false)
  })

  it('上传敏感目标：400 后询问一次并带 header 重试；查询串与文件名不带 token', async () => {
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    api.post.mockImplementation((path: string) =>
      path === '/files/reauth'
        ? Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
        : Promise.resolve({}),
    )
    let uploadCalls = 0
    api.upload.mockImplementation(() => {
      uploadCalls += 1
      if (uploadCalls === 1) return Promise.reject(reauthRequired())
      return Promise.resolve({ bytes: 3 })
    })
    await screen.findByText('nginx.conf')
    fireEvent.change(screen.getByTestId('files-upload-input'), {
      target: { files: [new File(['abc'], 'auth.conf', { type: 'text/plain' })] },
    })

    await waitFor(() => expect(uploadCalls).toBe(2))
    expect(reauth.ask).toHaveBeenCalledTimes(1)
    const reauthCall = api.post.mock.calls.find(([path]) => path === '/files/reauth')
    expect(reauthCall?.[1]).toEqual({ password: 'pw-secret-123', scope: 'upload' })
    const first = api.upload.mock.calls[0][2]
    const second = api.upload.mock.calls[1][2]
    expect(second.query).toEqual(first.query)
    expect(first.query).toEqual({ path: '/etc/nginx/auth.conf', overwrite: '0' })
    expect(first.headers['x-zaobot-reauth']).toBeUndefined()
    expect(second.headers).toEqual({
      'content-type': 'application/octet-stream',
      'x-zaobot-reauth': 'tok-abc-999',
    })
    expect(api.upload.mock.calls[1][1]).toBe(api.upload.mock.calls[0][1])
    expect(await screen.findByText('已上传')).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('tok-abc-999')
    expect(screen.getByTestId('location').dataset.search).not.toContain('tok')
  })

  it('编辑器保存敏感文件：400 → 密码 → 带 token 重试成功', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    api.post.mockImplementation((path: string) =>
      path === '/files/reauth'
        ? Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
        : Promise.resolve({}),
    )
    api.put.mockRejectedValueOnce(reauthRequired())
    await screen.findByText('nginx.conf')
    fireEvent.doubleClick(screen.getByText('nginx.conf'))
    const dialog = await screen.findByRole('dialog', { name: '文件工作区' })
    setEditorText(await editorViewIn(paneFor(dialog, '/etc/nginx/nginx.conf')), 'changed\n')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(api.put).toHaveBeenCalledTimes(2))
    expect(reauth.ask).toHaveBeenCalledTimes(1)
    const reauthCall = api.post.mock.calls.find(([path]) => path === '/files/reauth')
    expect(reauthCall?.[1]).toEqual({ password: 'pw-secret-123', scope: 'write' })
    expect(api.put.mock.calls[0][2]).toBeUndefined()
    expect(api.put.mock.calls[1][1]).toEqual({
      path: '/etc/nginx/nginx.conf',
      content: 'changed\n',
      expect: { rev: REV, mtime: NOW, size: 6 },
    })
    expect(api.put.mock.calls[1][2]).toEqual({ headers: { 'x-zaobot-reauth': 'tok-abc-999' } })
    expect(env.toast.success).toHaveBeenCalledWith('已保存')
    expect(within(dialog).queryByText('保存失败')).toBeNull()
  })

  it('对话框内取消再认证：错误就地显示，原请求只发一次', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce(null)
    api.post.mockImplementation((path: string) =>
      path === '/files/chmod' ? Promise.reject(reauthRequired()) : Promise.resolve({}),
    )
    await screen.findByText('nginx.conf')
    const menuUser = await openMenu('nginx.conf', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '权限' }))
    const dialog = await screen.findByRole('dialog', { name: '修改权限' })
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    expect(await within(dialog).findByText('该操作需要输入当前密码')).toBeInTheDocument()
    expect(api.post.mock.calls.filter(([path]) => path === '/files/chmod')).toHaveLength(1)
    expect(api.post.mock.calls.some(([path]) => path === '/files/reauth')).toBe(false)
    expect(dialog).toBeInTheDocument()
  })

  /* ---- M15-10：token 绑定操作 scope ---- */

  it('重命名按 rename scope 换 token，重试带 header', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    let renameCalls = 0
    api.post.mockImplementation((path: string) => {
      if (path === '/files/reauth') return Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
      if (path === '/files/rename') {
        renameCalls += 1
        if (renameCalls === 1) return Promise.reject(reauthRequired())
        return Promise.resolve({})
      }
      return Promise.resolve({})
    })
    await screen.findByText('nginx.conf')
    fireEvent.click(rowFor('nginx.conf'))
    await screen.findAllByText('已选择 1 项')
    await user.click(screen.getByRole('button', { name: '重命名' }))
    const input = screen.getByLabelText('新名称')
    await user.clear(input)
    await user.type(input, 'next.conf{enter}')

    await waitFor(() => expect(renameCalls).toBe(2))
    expect(reauth.ask).toHaveBeenCalledTimes(1)
    expect(api.post.mock.calls.find(([path]) => path === '/files/reauth')?.[1]).toEqual({
      password: 'pw-secret-123',
      scope: 'rename',
    })
    const rename = api.post.mock.calls.filter(([path]) => path === '/files/rename')
    expect(rename[0][2]).toBeUndefined()
    expect(rename[1][2]).toEqual({ headers: { 'x-zaobot-reauth': 'tok-abc-999' } })
  })

  it('删除按 delete scope 换 token，重试带 header', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup()
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    api.post.mockImplementation((path: string) =>
      path === '/files/reauth'
        ? Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
        : Promise.resolve({}),
    )
    api.del.mockRejectedValueOnce(reauthRequired())
    await screen.findByText('a.txt')
    const menuUser = await openMenu('a.txt', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '删除' }))
    const dialog = await screen.findByRole('dialog', { name: '删除 a.txt' })
    await user.type(within(dialog).getByRole('textbox'), 'a.txt')
    await user.click(within(dialog).getByRole('button', { name: '删除' }))

    await waitFor(() => expect(api.del).toHaveBeenCalledTimes(2))
    expect(api.post.mock.calls.find(([path]) => path === '/files/reauth')?.[1]).toEqual({
      password: 'pw-secret-123',
      scope: 'delete',
    })
    expect(api.del.mock.calls[0][2]).toEqual({ timeoutMs: 0 })
    expect(api.del.mock.calls[1][2]).toEqual({ headers: { 'x-zaobot-reauth': 'tok-abc-999' }, timeoutMs: 0 })
    expect(api.del.mock.calls[1][1]).toEqual({ path: '/var/www/a.txt', confirm: 'a.txt' })
  })

  it('复制按 copy scope 换 token，重试带 header', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    let copyCalls = 0
    api.post.mockImplementation((path: string) => {
      if (path === '/files/reauth') return Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
      if (path === '/files/copy') {
        copyCalls += 1
        if (copyCalls === 1) return Promise.reject(reauthRequired())
        return Promise.resolve({ bytes: 1200, entries: 1 })
      }
      return Promise.resolve({})
    })
    await screen.findByText('nginx.conf')
    const menuUser = await openMenu('nginx.conf', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '复制到…' }))
    const dialog = await screen.findByRole('dialog', { name: '复制到' })
    fireEvent.change(within(dialog).getByLabelText('目标路径'), {
      target: { value: '/etc/nginx/nginx.copy.conf' },
    })
    await user.click(within(dialog).getByRole('button', { name: '复制' }))

    await waitFor(() => expect(copyCalls).toBe(2))
    expect(api.post.mock.calls.find(([path]) => path === '/files/reauth')?.[1]).toEqual({
      password: 'pw-secret-123',
      scope: 'copy',
    })
    const copy = api.post.mock.calls.filter(([path]) => path === '/files/copy')
    expect(copy[1][1]).toEqual({
      from: '/etc/nginx/nginx.conf',
      to: '/etc/nginx/nginx.copy.conf',
      overwrite: false,
    })
    expect(copy[0][2]).toEqual({ timeoutMs: 0 })
    expect(copy[1][2]).toEqual({ headers: { 'x-zaobot-reauth': 'tok-abc-999' }, timeoutMs: 0 })
  })

  it('修改权限按 chmod scope 换 token，重试带 header', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    let chmodCalls = 0
    api.post.mockImplementation((path: string) => {
      if (path === '/files/reauth') return Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
      if (path === '/files/chmod') {
        chmodCalls += 1
        if (chmodCalls === 1) return Promise.reject(reauthRequired())
        return Promise.resolve({ mode: '0600' })
      }
      return Promise.resolve({})
    })
    await screen.findByText('nginx.conf')
    const menuUser = await openMenu('nginx.conf', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '权限' }))
    const dialog = await screen.findByRole('dialog', { name: '修改权限' })
    const input = within(dialog).getByLabelText('权限（八进制）')
    await user.clear(input)
    await user.type(input, '0600')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(chmodCalls).toBe(2))
    expect(api.post.mock.calls.find(([path]) => path === '/files/reauth')?.[1]).toEqual({
      password: 'pw-secret-123',
      scope: 'chmod',
    })
    const chmod = api.post.mock.calls.filter(([path]) => path === '/files/chmod')
    expect(chmod[1][1]).toEqual({ path: '/etc/nginx/nginx.conf', mode: '0600' })
    expect(chmod[1][2]).toEqual({ headers: { 'x-zaobot-reauth': 'tok-abc-999' } })
  })

  it('压缩按 compress scope 换 token，重试带 header', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    let compressCalls = 0
    api.post.mockImplementation((path: string) => {
      if (path === '/files/reauth') return Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
      if (path === '/files/compress') {
        compressCalls += 1
        if (compressCalls === 1) return Promise.reject(reauthRequired())
        return Promise.resolve({ dest: '/etc/nginx/nginx.conf.tar.gz' })
      }
      return Promise.resolve({})
    })
    await screen.findByText('nginx.conf')
    const menuUser = await openMenu('nginx.conf', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '压缩…' }))
    const dialog = await screen.findByRole('dialog', { name: '压缩' })
    await user.click(within(dialog).getByRole('button', { name: '加入队列' }))

    await waitFor(() => expect(compressCalls).toBe(2))
    expect(api.post.mock.calls.find(([path]) => path === '/files/reauth')?.[1]).toEqual({
      password: 'pw-secret-123',
      scope: 'compress',
    })
    const compress = api.post.mock.calls.filter(([path]) => path === '/files/compress')
    expect(compress[1][1]).toEqual({
      sources: ['/etc/nginx/nginx.conf'],
      dest: '/etc/nginx/nginx.conf.tar.gz',
      format: 'tar.gz',
    })
    expect(compress[0][2]).toEqual({ timeoutMs: 0, signal: expect.any(AbortSignal) })
    expect(compress[1][2]).toEqual({
      headers: { 'x-zaobot-reauth': 'tok-abc-999' },
      timeoutMs: 0,
      signal: expect.any(AbortSignal),
    })
  })

  it('解压按 extract scope 换 token，重试带 header', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup()
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    let extractCalls = 0
    api.post.mockImplementation((path: string) => {
      if (path === '/files/reauth') return Promise.resolve({ token: 'tok-abc-999', expires_in: 60 })
      if (path === '/files/extract') {
        extractCalls += 1
        if (extractCalls === 1) return Promise.reject(reauthRequired())
        return Promise.resolve({ files: 1, bytes: 10, skipped: [], warnings: [] })
      }
      return Promise.resolve({})
    })
    await screen.findByText('backup.zip')
    const menuUser = await openMenu('backup.zip', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '解压…' }))
    const dialog = await screen.findByRole('dialog', { name: '解压 backup.zip' })
    await user.click(within(dialog).getByRole('button', { name: '加入队列' }))

    await waitFor(() => expect(extractCalls).toBe(2))
    expect(api.post.mock.calls.find(([path]) => path === '/files/reauth')?.[1]).toEqual({
      password: 'pw-secret-123',
      scope: 'extract',
    })
    const extract = api.post.mock.calls.filter(([path]) => path === '/files/extract')
    expect(extract[1][1]).toEqual({
      archive: '/var/www/backup.zip',
      dest: '/var/www',
      overwrite: false,
    })
    expect(extract[0][2]).toEqual({ timeoutMs: 0, signal: expect.any(AbortSignal) })
    expect(extract[1][2]).toEqual({
      headers: { 'x-zaobot-reauth': 'tok-abc-999' },
      timeoutMs: 0,
      signal: expect.any(AbortSignal),
    })
  })

  it('token 与操作不匹配（reauth_failed）不再询问密码、不二次换 token', async () => {
    const user = userEvent.setup()
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    let mkdirCalls = 0
    let reauthCalls = 0
    api.post.mockImplementation((path: string) => {
      if (path === '/files/reauth') {
        reauthCalls += 1
        return Promise.resolve({ token: 'tok-wrong-scope', expires_in: 60 })
      }
      if (path === '/files/mkdir') {
        mkdirCalls += 1
        if (mkdirCalls === 1) return Promise.reject(reauthRequired())
        return Promise.reject(errorWithCode(400, '再认证失败', 'reauth_failed'))
      }
      return Promise.resolve({})
    })
    await screen.findByText('nginx.conf')
    await clickToolbarNew(user)
    const input = screen.getByLabelText('新文件夹名')
    fireEvent.change(input, { target: { value: 'safe' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    await waitFor(() => expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('新建失败')))
    expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('再认证失败'))
    expect(mkdirCalls).toBe(2)
    expect(reauth.ask).toHaveBeenCalledTimes(1)
    expect(reauthCalls).toBe(1)
    expect(document.body.textContent).not.toContain('tok-wrong-scope')
    expect(screen.getByTestId('location').dataset.search).toBe('?path=/etc/nginx')
  })
})

/* ============================================================ 桌面交互（第一批） */

describe('桌面交互：右键菜单', () => {
  it('行右键先选中，菜单项齐全；复制路径写入系统剪贴板', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    const copied: string[] = []
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async (value: string) => { copied.push(value) } },
    })

    fireEvent.contextMenu(rowFor('a.txt'), { clientX: 120, clientY: 80 })
    const menu = screen.getByRole('menu', { name: '文件操作' })
    expect(within(menu).getByRole('menuitem', { name: '编辑' }).className).toContain('hover:bg-accent')
    expect(screen.getByText('已选择 1 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()
    for (const name of ['编辑', '下载', '重命名', '复制到…', '复制路径', '权限', '压缩…']) {
      expect(within(menu).getByRole('menuitem', { name })).toBeInTheDocument()
    }
    expect(within(menu).queryByRole('menuitem', { name: '解压…' })).toBeNull()

    await user.click(within(menu).getByRole('menuitem', { name: '复制路径' }))
    await waitFor(() => expect(copied).toEqual(['/var/www/a.txt']))
    expect(screen.queryByRole('menu')).toBeNull()
    expect(env.toast.info).toHaveBeenCalledWith('已复制路径')
  })

  it('目录显示「打开」，归档才有「解压」；Escape 关闭菜单但保留选中', async () => {
    setup()
    await screen.findByText('site')
    fireEvent.contextMenu(rowFor('site'))
    const menu = screen.getByRole('menu')
    expect(within(menu).getByRole('menuitem', { name: '打开' })).toBeInTheDocument()
    expect(within(menu).queryByRole('menuitem', { name: '解压…' })).toBeNull()

    fireEvent.keyDown(menu, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull())
    expect(screen.getByText('已选择 1 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()

    fireEvent.contextMenu(rowFor('backup.zip'))
    const archiveMenu = screen.getByRole('menu')
    expect(within(archiveMenu).getByRole('menuitem', { name: '编辑' })).toBeInTheDocument()
    expect(within(archiveMenu).getByRole('menuitem', { name: '解压…' })).toBeInTheDocument()
  })

  it('多选时右键已选行保留多选：重命名禁用，删除走批量确认', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')

    fireEvent.contextMenu(rowFor('a.txt'))
    const menu = screen.getByRole('menu')
    expect(screen.getByText('已选择 2 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()
    expect(within(menu).getByRole('menuitem', { name: '重命名' })).toBeDisabled()
    await user.click(within(menu).getByRole('menuitem', { name: '删除' }))
    const dialog = await screen.findByRole('dialog', { name: '删除 2 项' })
    expect(within(dialog).getByRole('textbox')).toBeInTheDocument()
  })

  it('行内重命名输入的右键不接管，保留浏览器原生菜单', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    await screen.findAllByText('已选择 1 项')
    await user.click(screen.getByRole('button', { name: '重命名' }))
    const input = screen.getByLabelText('新名称')
    expect(fireEvent.contextMenu(input)).toBe(true)
    expect(screen.queryByRole('menu')).toBeNull()
  })
})

describe('桌面交互：空白右键', () => {
  it('空白处右键给出目录级菜单；全选选中当前过滤结果', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    fireEvent.contextMenu(screen.getByRole('table'), { clientX: 20, clientY: 20 })
    const menu = screen.getByRole('menu', { name: '目录操作' })
    for (const name of ['新建文件夹', '新建文件', '上传', '刷新', '全选', '隐藏隐藏文件']) {
      expect(within(menu).getByRole('menuitem', { name })).toBeInTheDocument()
    }
    expect(within(menu).getByRole('menuitem', { name: '粘贴' })).toBeDisabled()

    await user.click(within(menu).getByRole('menuitem', { name: '全选' }))
    expect(await screen.findByText('已选择 6 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()
  })

  it('新建文件夹清空选择并进入内联输入；上传触发文件选择', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    await screen.findAllByText('已选择 1 项')

    fireEvent.contextMenu(screen.getByRole('table'))
    await user.click(screen.getByRole('menuitem', { name: '新建文件夹' }))
    expect(await screen.findByLabelText('新文件夹名')).toBeInTheDocument()
    expect(screen.queryAllByText('已选择 1 项')).toHaveLength(0)

    await user.click(screen.getByRole('button', { name: '取消' }))
    const input = screen.getByTestId('files-upload-input')
    const click = vi.spyOn(input, 'click')
    fireEvent.contextMenu(screen.getByRole('table'))
    await user.click(screen.getByRole('menuitem', { name: '上传' }))
    expect(click).toHaveBeenCalledTimes(1)
  })

  it('新建文件：名称校验后写空文件', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.contextMenu(screen.getByRole('table'))
    await user.click(screen.getByRole('menuitem', { name: '新建文件' }))
    const dialog = await screen.findByRole('dialog', { name: '新建文件' })
    const input = within(dialog).getByLabelText('文件名')
    await user.type(input, 'notes.txt{enter}')

    await waitFor(() => expect(api.put).toHaveBeenCalledWith('/files/write', {
      path: '/var/www/notes.txt',
      content: '',
      expect: null,
    }))
    expect(env.toast.success).toHaveBeenCalledWith('已新建文件 notes.txt')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '新建文件' })).toBeNull())
  })

  it('空目录的占位行右键仍给目录菜单', async () => {
    setup({}, '/files?path=/empty')
    await screen.findByText('这个目录是空的')
    fireEvent.contextMenu(screen.getByText('这个目录是空的'))
    expect(screen.getByRole('menu', { name: '目录操作' })).toBeInTheDocument()
  })
})

describe('桌面交互：拖拽上传', () => {
  it('dragover 显示覆盖提示，drop 走现有上传队列；非文件拖拽不接管', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const page = screen.getByTestId('files-page')
    const file = new File(['abc'], 'drop.txt', { type: 'text/plain' })
    const dataTransfer = fakeDataTransfer([file])

    fireEvent.dragEnter(page, { dataTransfer })
    fireEvent.dragOver(page, { dataTransfer })
    expect(screen.getByTestId('files-drop-overlay')).toHaveTextContent('松开上传到 /var/www')

    fireEvent.drop(page, { dataTransfer })
    expect(screen.queryByTestId('files-drop-overlay')).toBeNull()
    await waitFor(() => expect(api.upload).toHaveBeenCalledTimes(1))
    expect(api.upload.mock.calls[0][1]).toBe(file)
    expect(api.upload.mock.calls[0][2].query).toEqual({
      path: '/var/www/drop.txt',
      overwrite: '0',
    })

    const textDrag = fakeDataTransfer([], ['text/plain'])
    fireEvent.dragEnter(page, { dataTransfer: textDrag })
    fireEvent.dragOver(page, { dataTransfer: textDrag })
    expect(screen.queryByTestId('files-drop-overlay')).toBeNull()
    fireEvent.drop(page, { dataTransfer: textDrag })
    expect(api.upload).toHaveBeenCalledTimes(1)
  })

  it('拖出页面时覆盖提示消失', async () => {
    setup()
    await screen.findByText('a.txt')
    const page = screen.getByTestId('files-page')
    const dataTransfer = fakeDataTransfer([new File(['abc'], 'out.txt')])
    fireEvent.dragEnter(page, { dataTransfer })
    expect(screen.getByTestId('files-drop-overlay')).toBeInTheDocument()
    fireEvent.dragLeave(page, { dataTransfer })
    expect(screen.queryByTestId('files-drop-overlay')).toBeNull()
  })
})

describe('桌面交互：快捷键', () => {
  it('Ctrl+A 全选过滤结果；输入框聚焦时不接管', async () => {
    setup()
    await screen.findByText('a.txt')
    fireEvent.keyDown(window, { key: 'a', ctrlKey: true })
    expect(await screen.findByText('已选择 6 项', { selector: '[data-testid="files-command-bar"] span' })).toBeInTheDocument()

    fireEvent.keyDown(rowFor('a.txt'), { key: 'Escape' })
    await waitFor(() => expect(screen.queryAllByText('已选择 6 项')).toHaveLength(0))
    const search = screen.getByLabelText('搜索当前目录')
    search.focus()
    fireEvent.keyDown(search, { key: 'a', ctrlKey: true })
    expect(screen.queryByText(/^已选择 \d+ 项$/)).toBeNull()
    fireEvent.keyDown(search, { key: 'Delete' })
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('Delete 单选走逐字输入 basename 的确认流程', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.keyDown(window, { key: 'Delete' })

    const dialog = await screen.findByRole('dialog', { name: '删除 a.txt' })
    const confirmButton = within(dialog).getByRole('button', { name: '删除' })
    expect(confirmButton).toBeDisabled()
    await user.type(within(dialog).getByRole('textbox'), 'a.txt')
    await user.click(confirmButton)

    await waitFor(() => expect(api.del).toHaveBeenCalledTimes(1))
    expect(api.del).toHaveBeenCalledWith(
      '/files',
      { path: '/var/www/a.txt', confirm: 'a.txt' },
      { timeoutMs: 0 },
    )
  })

  it('Delete 多选走 removeSelected 的批量确认', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')

    fireEvent.keyDown(window, { key: 'Delete' })
    const dialog = await screen.findByRole('dialog', { name: '删除 2 项' })
    await user.type(within(dialog).getByRole('textbox'), '删除')
    await user.click(within(dialog).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(api.del).toHaveBeenCalledTimes(2))
  })

  it('F2 仅单选进入现有行内重命名', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.keyDown(window, { key: 'F2' })

    const input = await screen.findByLabelText('新名称')
    expect(input).toHaveValue('a.txt')
    fireEvent.change(input, { target: { value: 'renamed.txt' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(api.post).toHaveBeenCalledWith('/files/rename', {
      from: '/var/www/a.txt',
      to: '/var/www/renamed.txt',
    }))
  })

  it('Enter 单选打开条目', async () => {
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.keyDown(window, { key: 'Enter' })
    const dialog = await screen.findByRole('dialog', { name: '文件工作区' })
    expect(within(dialog).getByRole('tab', { name: 'a.txt' })).toBeInTheDocument()
  })

  it('Backspace 返回父目录', async () => {
    setup()
    await screen.findByText('site')
    fireEvent.doubleClick(screen.getByText('site'))
    await screen.findByText('inside.txt')

    fireEvent.keyDown(window, { key: 'Backspace' })
    await waitFor(() => expect(currentPath()).toBe('/var/www'))
    expect(await screen.findByText('a.txt')).toBeInTheDocument()
  })

  it('Ctrl+C / Ctrl+V 用 copy 复制到当前目录，复制后剪贴板保留', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.keyDown(window, { key: 'c', ctrlKey: true })
    fireEvent.doubleClick(screen.getByText('site'))
    await screen.findByText('inside.txt')

    fireEvent.keyDown(window, { key: 'v', ctrlKey: true })
    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(1))
    expect(api.post).toHaveBeenCalledWith('/files/copy', {
      from: '/var/www/a.txt',
      to: '/var/www/site/a.txt',
      overwrite: false,
    }, { timeoutMs: 0 })
    expect(env.toast.success).toHaveBeenCalledWith('已复制 1 项')

    fireEvent.keyDown(window, { key: 'v', ctrlKey: true })
    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2))
  })

  it('Ctrl+X / Ctrl+V 用 rename 移动，成功后清空剪贴板', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.keyDown(window, { key: 'x', ctrlKey: true })
    fireEvent.doubleClick(screen.getByText('site'))
    await screen.findByText('inside.txt')

    fireEvent.keyDown(window, { key: 'v', ctrlKey: true })
    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(1))
    expect(api.post).toHaveBeenCalledWith('/files/rename', {
      from: '/var/www/a.txt',
      to: '/var/www/site/a.txt',
    })
    expect(env.toast.success).toHaveBeenCalledWith('已移动 1 项')

    fireEvent.contextMenu(screen.getByRole('table'))
    expect(screen.getByRole('menuitem', { name: '粘贴' })).toBeDisabled()
  })
})

describe('桌面交互：隐藏文件与地址栏', () => {
  it('隐藏文件默认显示；「查看」菜单可隐藏并重新显示', async () => {
    const user = userEvent.setup()
    setup({}, '/files?path=/hidden')
    expect(await screen.findByText('.env')).toBeInTheDocument()
    expect(screen.getByText('visible.txt')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '查看' }))
    let menu = await screen.findByRole('menu')
    const toggle = within(menu).getByRole('menuitemcheckbox', { name: '显示隐藏文件' })
    expect(toggle).toHaveAttribute('aria-checked', 'true')
    await user.click(toggle)

    await waitFor(() => expect(screen.queryByText('.env')).toBeNull())
    expect(screen.queryByText('.git')).toBeNull()
    expect(screen.getByText('visible.txt')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '查看' }))
    menu = await screen.findByRole('menu')
    const again = within(menu).getByRole('menuitemcheckbox', { name: '显示隐藏文件' })
    expect(again).toHaveAttribute('aria-checked', 'false')
    await user.click(again)
    expect(await screen.findByText('.env')).toBeInTheDocument()
  })

  it('「编辑地址」/Ctrl+L 打开输入，Enter 跳转，Escape 还原，相对路径提示错误', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    expect(screen.queryByLabelText('地址栏')).toBeNull()

    /* Ctrl/Cmd+L 也能直接进入编辑。 */
    fireEvent.keyDown(window, { key: 'l', ctrlKey: true })
    const ctrlAddress = screen.getByLabelText('地址栏') as HTMLInputElement
    expect(ctrlAddress).toHaveValue('/var/www')
    fireEvent.keyDown(ctrlAddress, { key: 'Escape' })
    expect(screen.queryByLabelText('地址栏')).toBeNull()

    await user.click(screen.getByRole('button', { name: '编辑地址' }))
    const address = screen.getByLabelText('地址栏') as HTMLInputElement
    expect(address).toHaveValue('/var/www')

    fireEvent.change(address, { target: { value: '/etc' } })
    fireEvent.keyDown(address, { key: 'Enter' })
    await waitFor(() => expect(currentPath()).toBe('/etc'))
    expect(await screen.findByText('nginx')).toBeInTheDocument()
    expect(listCalls(api, '/etc')).toBe(1)
    expect(screen.queryByLabelText('地址栏')).toBeNull()

    await user.click(screen.getByRole('button', { name: '编辑地址' }))
    const escaped = screen.getByLabelText('地址栏') as HTMLInputElement
    expect(escaped).toHaveValue('/etc')
    fireEvent.change(escaped, { target: { value: '/nope' } })
    fireEvent.keyDown(escaped, { key: 'Escape' })
    expect(screen.queryByLabelText('地址栏')).toBeNull()

    await user.click(screen.getByRole('button', { name: '编辑地址' }))
    const invalid = screen.getByLabelText('地址栏') as HTMLInputElement
    fireEvent.change(invalid, { target: { value: 'etc' } })
    fireEvent.keyDown(invalid, { key: 'Enter' })
    expect(env.toast.error).toHaveBeenCalledWith('必须是绝对路径（以 / 开头）')
    expect(currentPath()).toBe('/etc')
  })
})

describe('桌面交互：后退/前进', () => {
  it('使用本地路径栈，按钮禁用态正确', async () => {
    setup()
    await screen.findByText('a.txt')
    const back = screen.getByRole('button', { name: '后退' })
    const forward = screen.getByRole('button', { name: '前进' })
    expect(back).toBeDisabled()
    expect(forward).toBeDisabled()

    fireEvent.doubleClick(screen.getByText('site'))
    await screen.findByText('inside.txt')
    await waitFor(() => expect(back).toBeEnabled())
    expect(forward).toBeDisabled()

    fireEvent.click(back)
    await waitFor(() => expect(currentPath()).toBe('/var/www'))
    expect(await screen.findByText('a.txt')).toBeInTheDocument()
    await waitFor(() => expect(forward).toBeEnabled())
    expect(back).toBeDisabled()

    fireEvent.click(forward)
    await waitFor(() => expect(currentPath()).toBe('/var/www/site'))
    expect(await screen.findByText('inside.txt')).toBeInTheDocument()
  })
})

/* ============================================================ 目录标签页 */

function dirTabs(): HTMLElement[] {
  return within(screen.getByRole('tablist', { name: '目录标签页' })).getAllByRole('tab')
}

function middleClick(element: Element) {
  fireEvent(element, new MouseEvent('auxclick', { bubbles: true, cancelable: true, button: 1 }))
}

describe('目录标签页', () => {
  it('Ctrl+T 新标签复制当前目录并激活；各标签路径与后退栈独立，切换同步 URL', async () => {
    setup()
    await screen.findByText('a.txt')
    expect(dirTabs()).toHaveLength(1)
    expect(dirTabs()[0]).toHaveAttribute('aria-selected', 'true')
    expect(dirTabs()[0]).toHaveAttribute('title', '/var/www')
    expect(
      within(dirTabs()[0].parentElement as HTMLElement)
        .getByRole('button', { name: '关闭标签页 /var/www' }),
    ).toBeInTheDocument()

    fireEvent.keyDown(window, { key: 't', ctrlKey: true })
    await waitFor(() => expect(dirTabs()).toHaveLength(2))
    expect(dirTabs()[1]).toHaveAttribute('aria-selected', 'true')
    expect(dirTabs()[1]).toHaveAttribute('title', '/var/www')
    expect(currentPath()).toBe('/var/www')

    /* 第二个标签进入 site；第一个标签不受影响。 */
    fireEvent.doubleClick(screen.getByText('site'))
    await screen.findByText('inside.txt')
    expect(currentPath()).toBe('/var/www/site')
    await waitFor(() => expect(screen.getByRole('button', { name: '后退' })).toBeEnabled())

    fireEvent.click(dirTabs()[0])
    await waitFor(() => expect(currentPath()).toBe('/var/www'))
    expect(await screen.findByText('a.txt')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '后退' })).toBeDisabled()

    fireEvent.click(dirTabs()[1])
    await waitFor(() => expect(currentPath()).toBe('/var/www/site'))
    expect(await screen.findByText('inside.txt')).toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('button', { name: '后退' })).toBeEnabled())
  })

  it('Ctrl+W 关闭当前标签；关掉最后一个后保留一个位于 / 的新标签', async () => {
    setup()
    await screen.findByText('a.txt')
    fireEvent.keyDown(window, { key: 't', ctrlKey: true })
    await waitFor(() => expect(dirTabs()).toHaveLength(2))

    fireEvent.keyDown(window, { key: 'w', ctrlKey: true })
    await waitFor(() => expect(dirTabs()).toHaveLength(1))
    expect(dirTabs()[0]).toHaveAttribute('aria-selected', 'true')
    expect(currentPath()).toBe('/var/www')

    fireEvent.keyDown(window, { key: 'w', ctrlKey: true })
    await waitFor(() => expect(currentPath()).toBe('/'))
    expect(dirTabs()).toHaveLength(1)
    expect(dirTabs()[0]).toHaveAttribute('aria-selected', 'true')
    expect(dirTabs()[0]).toHaveAttribute('title', '/')
    expect(dirTabs()[0]).toHaveTextContent('/')
    expect(await screen.findByText('这个目录是空的')).toBeInTheDocument()
  })

  it('鼠标中键关闭标签；关闭当前标签后激活邻居', async () => {
    setup()
    await screen.findByText('a.txt')
    fireEvent.keyDown(window, { key: 't', ctrlKey: true })
    await waitFor(() => expect(dirTabs()).toHaveLength(2))

    middleClick(dirTabs()[1])
    await waitFor(() => expect(dirTabs()).toHaveLength(1))
    expect(dirTabs()[0]).toHaveAttribute('aria-selected', 'true')
    expect(currentPath()).toBe('/var/www')
  })

  it('输入框里的 Ctrl+T / Ctrl+W 不接管', async () => {
    setup()
    await screen.findByText('a.txt')
    const search = screen.getByLabelText('搜索当前目录')
    search.focus()
    fireEvent.keyDown(search, { key: 't', ctrlKey: true })
    fireEvent.keyDown(search, { key: 'w', ctrlKey: true })
    expect(dirTabs()).toHaveLength(1)
    expect(currentPath()).toBe('/var/www')
  })
})

/* ============================================================ 批量移动 / 权限 */

describe('批量移动', () => {
  async function openMoveDialog() {
    const user = userEvent.setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')
    fireEvent.contextMenu(rowFor('a.txt'))
    await user.click(await screen.findByRole('menuitem', { name: '移动…' }))
    const dialog = await screen.findByRole('dialog', { name: '移动到' })
    return { user, dialog, input: within(dialog).getByLabelText('目标目录') }
  }

  it('逐项 rename；空目标和当前目录禁用，成功后关闭并刷新', async () => {
    const { api } = setup()
    const { user, dialog, input } = await openMoveDialog()
    const move = within(dialog).getByRole('button', { name: '移动' })
    expect(move).toBeDisabled()

    await user.type(input, '/var/www')
    expect(within(dialog).getByText(/目标目录与当前目录相同/)).toBeInTheDocument()
    expect(move).toBeDisabled()

    await user.clear(input)
    await user.type(input, '/archive')
    expect(move).toBeEnabled()
    const before = listCalls(api, '/var/www')
    await user.click(move)

    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2))
    const renames = api.post.mock.calls
      .filter(([path]) => path === '/files/rename')
      .map(([, body]) => body)
    expect(renames).toEqual([
      { from: '/var/www/site', to: '/archive/site' },
      { from: '/var/www/a.txt', to: '/archive/a.txt' },
    ])
    expect(env.toast.success).toHaveBeenCalledWith('已移动 2 项')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '移动到' })).toBeNull())
    await waitFor(() => expect(listCalls(api, '/var/www')).toBeGreaterThan(before))
  })

  it('部分失败：toast 汇总并保留失败清单，成功项照常刷新', async () => {
    const { api } = setup()
    api.post.mockImplementation((path: string, body: { to?: string }) => {
      if (path === '/files/rename' && body?.to === '/archive/a.txt') {
        return Promise.reject(errorResponse(500, '磁盘写入失败'))
      }
      return Promise.resolve({})
    })
    const { user, dialog, input } = await openMoveDialog()
    await user.type(input, '/archive')
    await user.click(within(dialog).getByRole('button', { name: '移动' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2))
    expect(env.toast.success).toHaveBeenCalledWith('已移动 1 项')
    expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('a.txt：磁盘写入失败'))
    expect(screen.getByRole('dialog', { name: '移动到' })).toBeInTheDocument()
    expect(within(dialog).getByText(/a\.txt：磁盘写入失败/)).toBeInTheDocument()
  })

  it('目标已存在：后端报错原样显示，不覆盖也不换接口', async () => {
    const { api } = setup()
    api.post.mockImplementation((path: string) => {
      if (path === '/files/rename') {
        return Promise.reject(errorResponse(409, '目标已存在', '换一个目标目录'))
      }
      return Promise.resolve({})
    })
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    const user = userEvent.setup()
    const menuUser = await openMenu('a.txt', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '移动…' }))
    const dialog = await screen.findByRole('dialog', { name: '移动到' })

    await user.type(within(dialog).getByLabelText('目标目录'), '/archive')
    await user.click(within(dialog).getByRole('button', { name: '移动' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(1))
    expect(api.post).toHaveBeenCalledWith('/files/rename', {
      from: '/var/www/a.txt',
      to: '/archive/a.txt',
    })
    expect(within(dialog).getByText(/目标已存在（换一个目标目录）/)).toBeInTheDocument()
    expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('目标已存在'))
    expect(api.post.mock.calls.some(([path]) => path === '/files/copy')).toBe(false)
    expect(screen.getByRole('dialog', { name: '移动到' })).toBeInTheDocument()
  })

  it('敏感路径按 rename scope 再认证后重试', async () => {
    const { api, reauth } = setup({}, '/files?path=/etc/nginx')
    reauth.ask.mockResolvedValueOnce('pw-secret-123')
    let renameCalls = 0
    api.post.mockImplementation((path: string) => {
      if (path === '/files/reauth') return Promise.resolve({ token: 'tok-move', expires_in: 60 })
      if (path === '/files/rename') {
        renameCalls += 1
        if (renameCalls === 1) return Promise.reject(reauthRequired())
        return Promise.resolve({})
      }
      return Promise.resolve({})
    })
    await screen.findByText('nginx.conf')
    fireEvent.click(rowFor('nginx.conf'))
    const user = userEvent.setup()
    const menuUser = await openMenu('nginx.conf', user)
    await menuUser.click(await screen.findByRole('menuitem', { name: '移动…' }))
    const dialog = await screen.findByRole('dialog', { name: '移动到' })
    await user.type(within(dialog).getByLabelText('目标目录'), '/etc/archive')
    await user.click(within(dialog).getByRole('button', { name: '移动' }))

    await waitFor(() => expect(renameCalls).toBe(2))
    expect(api.post.mock.calls.find(([path]) => path === '/files/reauth')?.[1]).toEqual({
      password: 'pw-secret-123',
      scope: 'rename',
    })
    const renames = api.post.mock.calls.filter(([path]) => path === '/files/rename')
    expect(renames[1][2]).toEqual({ headers: { 'x-zaobot-reauth': 'tok-move' } })
  })
})

describe('批量权限', () => {
  async function openBatchChmod() {
    const user = userEvent.setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')
    await user.click(screen.getByRole('button', { name: '更多操作' }))
    await user.click(await screen.findByRole('menuitem', { name: '权限' }))
    const dialog = await screen.findByRole('dialog', { name: '批量修改权限' })
    return { user, dialog, input: within(dialog).getByLabelText('权限（八进制）') }
  }

  it('逐项 chmod；不同当前权限时默认 0644，成功后关闭并刷新', async () => {
    const { api } = setup()
    const { user, dialog, input } = await openBatchChmod()
    expect(input).toHaveValue('0644')
    await user.clear(input)
    await user.type(input, '0600')
    const before = listCalls(api, '/var/www')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2))
    const chmods = api.post.mock.calls
      .filter(([path]) => path === '/files/chmod')
      .map(([, body]) => body)
    expect(chmods).toEqual([
      { path: '/var/www/site', mode: '0600' },
      { path: '/var/www/a.txt', mode: '0600' },
    ])
    expect(env.toast.success).toHaveBeenCalledWith('已修改 2 项权限')
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '批量修改权限' })).toBeNull())
    await waitFor(() => expect(listCalls(api, '/var/www')).toBeGreaterThan(before))
  })

  it('部分失败：toast 汇总并在对话框保留失败项', async () => {
    const { api } = setup()
    api.post.mockImplementation((path: string, body: { path?: string }) => {
      if (path === '/files/chmod' && body?.path === '/var/www/site') {
        return Promise.reject(errorResponse(403, '受保护路径'))
      }
      if (path === '/files/chmod') return Promise.resolve({ mode: '0600' })
      return Promise.resolve({})
    })
    const { user, dialog, input } = await openBatchChmod()
    await user.clear(input)
    await user.type(input, '0600')
    await user.click(within(dialog).getByRole('button', { name: '保存' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2))
    expect(env.toast.success).toHaveBeenCalledWith('已修改 1 项权限')
    expect(env.toast.warning).toHaveBeenCalledWith(expect.stringContaining('site：受保护路径'))
    expect(screen.getByRole('dialog', { name: '批量修改权限' })).toBeInTheDocument()
    expect(within(dialog).getByText(/site：受保护路径/)).toBeInTheDocument()
  })
})

/* ============================================================ 列排序 / 属性 / 行菜单 */

/** 按 DOM 顺序读取当前表格里的条目名。 */
function rowOrder(): string[] {
  return Array.from(document.querySelectorAll<HTMLElement>('tr[data-file-name]')).map(
    (node) => node.dataset.fileName ?? '',
  )
}

function sortHeaderFor(name: string): { button: HTMLElement; header: HTMLElement } {
  const button = screen.getByRole('button', { name })
  const header = button.closest('th')
  if (!header) throw new Error('找不到表头：' + name)
  return { button, header: header as HTMLElement }
}

describe('列排序', () => {
  it('默认名称升序、目录优先；大小/权限用户/修改时间可切换升降并更新 aria-sort', async () => {
    const { api } = setup({}, '/files?path=/sort')
    await screen.findByText('alpha.txt')
    const calls = listCalls(api, '/sort')

    expect(rowOrder()).toEqual(['dirA', 'dirB', 'alpha.txt', 'beta.txt', 'gamma.log'])
    expect(sortHeaderFor('名称').header).toHaveAttribute('aria-sort', 'ascending')
    expect(sortHeaderFor('名称').button).toHaveTextContent('▲')
    expect(sortHeaderFor('大小').header).toHaveAttribute('aria-sort', 'none')

    fireEvent.click(sortHeaderFor('大小').button)
    expect(rowOrder()).toEqual(['dirA', 'dirB', 'beta.txt', 'gamma.log', 'alpha.txt'])
    expect(sortHeaderFor('大小').header).toHaveAttribute('aria-sort', 'ascending')
    expect(sortHeaderFor('大小').button).toHaveTextContent('▲')
    expect(sortHeaderFor('名称').header).toHaveAttribute('aria-sort', 'none')

    fireEvent.click(sortHeaderFor('大小').button)
    expect(rowOrder()).toEqual(['dirB', 'dirA', 'alpha.txt', 'gamma.log', 'beta.txt'])
    expect(sortHeaderFor('大小').header).toHaveAttribute('aria-sort', 'descending')
    expect(sortHeaderFor('大小').button).toHaveTextContent('▼')

    fireEvent.click(sortHeaderFor('权限/用户').button)
    expect(rowOrder()).toEqual(['dirA', 'dirB', 'beta.txt', 'alpha.txt', 'gamma.log'])
    expect(sortHeaderFor('权限/用户').header).toHaveAttribute('aria-sort', 'ascending')

    fireEvent.click(sortHeaderFor('权限/用户').button)
    expect(rowOrder()).toEqual(['dirB', 'dirA', 'gamma.log', 'alpha.txt', 'beta.txt'])
    expect(sortHeaderFor('权限/用户').header).toHaveAttribute('aria-sort', 'descending')

    fireEvent.click(sortHeaderFor('修改时间').button)
    expect(rowOrder()).toEqual(['dirA', 'dirB', 'gamma.log', 'alpha.txt', 'beta.txt'])
    expect(sortHeaderFor('修改时间').header).toHaveAttribute('aria-sort', 'ascending')

    /* 排序只重排已加载列表，不重新请求。 */
    expect(listCalls(api, '/sort')).toBe(calls)
  })

  it('切换标签/目录保留全局排序偏好', async () => {
    setup({}, '/files?path=/sort')
    await screen.findByText('alpha.txt')
    fireEvent.click(sortHeaderFor('大小').button)
    expect(sortHeaderFor('大小').header).toHaveAttribute('aria-sort', 'ascending')

    fireEvent.keyDown(window, { key: 't', ctrlKey: true })
    await waitFor(() => expect(dirTabs()).toHaveLength(2))
    expect(sortHeaderFor('大小').header).toHaveAttribute('aria-sort', 'ascending')

    fireEvent.doubleClick(screen.getByText('dirA'))
    await waitFor(() => expect(currentPath()).toBe('/sort/dirA'))
    expect(await screen.findByText('这个目录是空的')).toBeInTheDocument()
    expect(sortHeaderFor('大小').header).toHaveAttribute('aria-sort', 'ascending')
  })
})

async function openPropertiesFor(name: string, user = userEvent.setup()) {
  await openMenu(name, user)
  await user.click(await screen.findByRole('menuitem', { name: '属性' }))
  return screen.findByRole('dialog', { name: '属性' })
}

describe('属性对话框', () => {
  it('单个文件：名称/路径/类型/大小/权限/所有者/时间/访问等级', async () => {
    setup()
    await screen.findByText('a.txt')
    const dialog = await openPropertiesFor('a.txt')

    expect(within(dialog).getByText('a.txt')).toBeInTheDocument()
    expect(within(dialog).getAllByText('/var/www/a.txt').length).toBeGreaterThan(0)
    expect(within(dialog).getByText('文件')).toBeInTheDocument()
    expect(within(dialog).getByText('1.5 KB（1536 字节）')).toBeInTheDocument()
    expect(within(dialog).getByText('0644（rw-r--r--）')).toBeInTheDocument()
    expect(within(dialog).getByText('0:0')).toBeInTheDocument()
    expect(within(dialog).getByText(/^\d{2}-\d{2} \d{2}:\d{2}$/)).toBeInTheDocument()
    expect(within(dialog).getByText('自由访问：可以读写。')).toBeInTheDocument()
    expect(within(dialog).queryByText('软链目标')).toBeNull()
  })

  it('单个目录打开即自动统计大小：bytes 与文件/目录数', async () => {
    setup()
    await screen.findByText('site')
    const dialog = await openPropertiesFor('site')

    expect(within(dialog).getByText('目录')).toBeInTheDocument()
    expect(await within(dialog).findByText('12.1 KB')).toBeInTheDocument()
    expect(within(dialog).getByText(/3 个文件 \/ 2 个目录/)).toBeInTheDocument()
    expect(within(dialog).getByText('0755（rwxr-xr-x）')).toBeInTheDocument()
  })

  it('软链显示类型、目标和访问等级', async () => {
    setup()
    await screen.findByText('link.conf')
    const dialog = await openPropertiesFor('link.conf')

    expect(within(dialog).getByText('软链接')).toBeInTheDocument()
    expect(within(dialog).getByText('/etc/nginx/nginx.conf')).toBeInTheDocument()
    expect(within(dialog).getByText(/宿主配置/)).toBeInTheDocument()
  })

  it('多选：条目数、总文件大小、共同父目录、权限是否一致', async () => {
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '操作：a.txt' }))
    const menu = await screen.findByRole('menu')
    await user.click(within(menu).getByRole('menuitem', { name: '2 项属性' }))

    const dialog = await screen.findByRole('dialog', { name: '2 项属性' })
    expect(within(dialog).getByText('2 项')).toBeInTheDocument()
    expect(within(dialog).getByText(/1\.5 KB（1536 字节；只累加普通文件/)).toBeInTheDocument()
    expect(within(dialog).getByText('/var/www')).toBeInTheDocument()
    /* 选中顺序来自 entries：site(0755) 在前，a.txt(0644) 在后。 */
    expect(within(dialog).getByText('不一致（0755、0644）')).toBeInTheDocument()
  })
})

describe('行菜单补齐', () => {
  it('目录行菜单「在新标签页打开」创建指向该目录的新标签', async () => {
    setup()
    await screen.findByText('site')
    const user = userEvent.setup()
    await openMenu('site', user)
    await user.click(await screen.findByRole('menuitem', { name: '在新标签页打开' }))

    await waitFor(() => expect(currentPath()).toBe('/var/www/site'))
    expect(await screen.findByText('inside.txt')).toBeInTheDocument()
    const tabs = dirTabs()
    expect(tabs).toHaveLength(2)
    expect(tabs[1]).toHaveAttribute('aria-selected', 'true')
    expect(tabs[1]).toHaveAttribute('title', '/var/www/site')
  })

  it('行菜单「移动…」对多选复用 MoveDialog', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')

    const user = userEvent.setup()
    await openMenu('a.txt', user)
    await user.click(await screen.findByRole('menuitem', { name: '移动…' }))
    const dialog = await screen.findByRole('dialog', { name: '移动到' })
    await user.type(within(dialog).getByLabelText('目标目录'), '/archive')
    await user.click(within(dialog).getByRole('button', { name: '移动' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2))
    const renames = api.post.mock.calls
      .filter(([path]) => path === '/files/rename')
      .map(([, body]) => body)
    expect(renames).toEqual([
      { from: '/var/www/site', to: '/archive/site' },
      { from: '/var/www/a.txt', to: '/archive/a.txt' },
    ])
  })

  it('右键菜单与行菜单一致：目录有新标签入口，文件没有；两者都有移动/属性', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('site')

    fireEvent.contextMenu(rowFor('site'))
    let menu = screen.getByRole('menu')
    for (const name of ['在新标签页打开', '移动…', '属性']) {
      expect(within(menu).getByRole('menuitem', { name })).toBeInTheDocument()
    }
    fireEvent.keyDown(menu, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull())

    fireEvent.contextMenu(rowFor('a.txt'))
    menu = screen.getByRole('menu')
    expect(within(menu).queryByRole('menuitem', { name: '在新标签页打开' })).toBeNull()
    expect(within(menu).getByRole('menuitem', { name: '移动…' })).toBeInTheDocument()
    expect(within(menu).getByRole('menuitem', { name: '属性' })).toBeInTheDocument()
    fireEvent.keyDown(menu, { key: 'Escape' })

    await openMenu('a.txt', user)
    const rowMenu = await screen.findByRole('menu')
    expect(within(rowMenu).queryByRole('menuitem', { name: '在新标签页打开' })).toBeNull()
    expect(within(rowMenu).getByRole('menuitem', { name: '移动…' })).toBeInTheDocument()
    expect(within(rowMenu).getByRole('menuitem', { name: '属性' })).toBeInTheDocument()
  })
})

describe('工具栏新建', () => {
  it('「新建」下拉可新建文件（现有 NewFileDialog）', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')

    await clickToolbarNew(user, '新建文件')
    const dialog = await screen.findByRole('dialog', { name: '新建文件' })
    await user.type(within(dialog).getByLabelText('文件名'), 'from-toolbar.txt{enter}')

    await waitFor(() => expect(api.put).toHaveBeenCalledWith('/files/write', {
      path: '/var/www/from-toolbar.txt',
      content: '',
      expect: null,
    }))
    expect(env.toast.success).toHaveBeenCalledWith('已新建文件 from-toolbar.txt')
  })
})

describe('批量复制失败', () => {
  it('逐项执行，部分失败保留清单并刷新成功项', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    api.post.mockImplementation((path: string, body: { to?: string }) => {
      if (path === '/files/copy' && body?.to === '/var/www/backup/a.txt') {
        return Promise.reject(errorResponse(409, '目标已存在', '换一个名称'))
      }
      return Promise.resolve({ bytes: 1, entries: 1 })
    })
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')
    fireEvent.contextMenu(rowFor('a.txt'))
    await user.click(await screen.findByRole('menuitem', { name: '复制到…' }))

    const dialog = await screen.findByRole('dialog', { name: '复制到' })
    fireEvent.change(within(dialog).getByLabelText('目标路径'), {
      target: { value: '/var/www/backup' },
    })
    await user.click(within(dialog).getByRole('button', { name: '复制' }))

    await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2))
    const copies = api.post.mock.calls
      .filter(([path]) => path === '/files/copy')
      .map(([, body]) => body.to)
    expect(copies).toEqual(['/var/www/backup/site', '/var/www/backup/a.txt'])
    expect(env.toast.success).toHaveBeenCalledWith('已复制 1 项')
    expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('a.txt：目标已存在'))
    expect(screen.getByRole('dialog', { name: '复制到' })).toBeInTheDocument()
    expect(within(dialog).getByText(/a\.txt：目标已存在/)).toBeInTheDocument()
  })
})

describe('终端入口', () => {
  it('目录右键用该目录，文件右键用当前目录；同一时刻只有一个对话框', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('site')

    fireEvent.contextMenu(rowFor('site'), { clientX: 40, clientY: 40 })
    await user.click(
      within(screen.getByRole('menu', { name: '文件操作' }))
        .getByRole('menuitem', { name: '在终端打开' }),
    )
    const directoryDialog = await screen.findByRole('dialog', { name: '终端 · /var/www/site' })
    expect(directoryDialog).toHaveAttribute('data-testid', 'terminal-dialog')
    expect(screen.getAllByRole('dialog', { name: /^终端 · / })).toHaveLength(1)

    await user.click(within(directoryDialog).getByRole('button', { name: '关闭终端' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /^终端 · / })).toBeNull())

    fireEvent.contextMenu(rowFor('a.txt'), { clientX: 40, clientY: 40 })
    await user.click(
      within(screen.getByRole('menu', { name: '文件操作' }))
        .getByRole('menuitem', { name: '在终端打开' }),
    )
    expect(await screen.findByRole('dialog', { name: '终端 · /var/www' })).toBeInTheDocument()
  })

  it('空白右键用当前目录', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    fireEvent.contextMenu(screen.getByRole('table'), { clientX: 20, clientY: 20 })
    await user.click(
      within(screen.getByRole('menu', { name: '目录操作' }))
        .getByRole('menuitem', { name: '在终端打开' }),
    )
    expect(await screen.findByRole('dialog', { name: '终端 · /var/www' })).toBeInTheDocument()
  })

  it('行菜单：目录用该目录，文件用当前目录', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('site')

    await openMenu('site', user)
    await user.click(await screen.findByRole('menuitem', { name: '在终端打开' }))
    const directoryDialog = await screen.findByRole('dialog', { name: '终端 · /var/www/site' })
    await user.click(within(directoryDialog).getByRole('button', { name: '关闭终端' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /^终端 · / })).toBeNull())

    await openMenu('a.txt', user)
    await user.click(await screen.findByRole('menuitem', { name: '在终端打开' }))
    expect(await screen.findByRole('dialog', { name: '终端 · /var/www' })).toBeInTheDocument()
  })

  it('多选时仍按触发菜单的条目决定 cwd，不误用选中集合', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')

    fireEvent.contextMenu(rowFor('a.txt'), { clientX: 60, clientY: 60 })
    await user.click(
      within(screen.getByRole('menu'))
        .getByRole('menuitem', { name: '在终端打开' }),
    )
    expect(await screen.findByRole('dialog', { name: '终端 · /var/www' })).toBeInTheDocument()
  })
})

/* ============================================================ 目录用量（usage） */

describe('目录用量', () => {
  it('fetchUsage / searchFiles 的请求参数与 timeoutMs: 0', async () => {
    const api = makeApi()
    api.get.mockResolvedValueOnce(usageFor('/srv/www'))
    const usage = await fetchUsage(api as unknown as Api, '/srv/www')
    expect(usage.bytes).toBe(12_345)
    expect(api.get).toHaveBeenLastCalledWith('/files/usage', expect.objectContaining({
      query: { path: '/srv/www' },
      timeoutMs: 0,
    }))

    const controller = new AbortController()
    api.get.mockResolvedValueOnce(searchFor('/srv/www'))
    const report = await searchFiles(api as unknown as Api, '/srv/www', 'conf', 50, controller.signal)
    expect(report.root).toBe('/srv/www')
    expect(api.get).toHaveBeenLastCalledWith('/files/search', expect.objectContaining({
      query: { path: '/srv/www', q: 'conf', limit: 50 },
      timeoutMs: 0,
      signal: controller.signal,
    }))

    api.get.mockResolvedValueOnce(searchFor('/srv/www'))
    await searchFiles(api as unknown as Api, '/srv/www', 'conf')
    expect(api.get).toHaveBeenLastCalledWith('/files/search', expect.objectContaining({
      query: { path: '/srv/www', q: 'conf', limit: 100 },
    }))
  })

  it('relativeToRoot 给出相对展示路径，前缀不符时保留绝对路径', () => {
    expect(relativeToRoot('/var/www', '/var/www/sub/dir/a.txt')).toBe('sub/dir/a.txt')
    expect(relativeToRoot('/var/www/', '/var/www/a.txt')).toBe('a.txt')
    expect(relativeToRoot('/', '/etc/hosts')).toBe('etc/hosts')
    expect(relativeToRoot('/var/www', '/srv/other.txt')).toBe('/srv/other.txt')
  })

  it('属性：单目录加载中→bytes/files/dirs，请求带 timeoutMs: 0', async () => {
    const pending = deferred<UsageReport>()
    const { api } = setup({ usage: () => pending.promise })
    await screen.findByText('site')
    const dialog = await openPropertiesFor('site')

    expect(within(dialog).getByText('正在统计…')).toBeInTheDocument()
    expect(usageCalls(api)).toHaveLength(1)
    expect(usageCalls(api)[0][1]).toEqual(expect.objectContaining({
      query: { path: '/var/www/site' },
      timeoutMs: 0,
    }))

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
    expect(within(dialog).queryByText(/项无法读取/)).toBeNull()
    expect(within(dialog).queryByText(/达到统计上限/)).toBeNull()
  })

  it('属性：errors 与 truncated 给出提示', async () => {
    setup({
      usage: (path) => ({
        ...usageFor(path),
        errors: 2,
        truncated: true,
      }),
    })
    await screen.findByText('site')
    const dialog = await openPropertiesFor('site')

    expect(await within(dialog).findByText('2 项无法读取')).toBeInTheDocument()
    expect(within(dialog).getByText('达到统计上限，结果可能不完整')).toBeInTheDocument()
  })

  it('属性：统计失败显示后端 error/hint，重试后成功', async () => {
    const user = userEvent.setup()
    let attempt = 0
    setup({
      usage: (path) => {
        attempt += 1
        if (attempt === 1) throw errorResponse(403, '该路径受面板保护', '换一个目录')
        return usageFor(path)
      },
    })
    await screen.findByText('site')
    const dialog = await openPropertiesFor('site')

    expect(await within(dialog).findByText(/统计失败：该路径受面板保护（换一个目录）/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: '重试' }))
    expect(await within(dialog).findByText('12.1 KB')).toBeInTheDocument()
    expect(attempt).toBe(2)
  })

  it('属性：普通文件与软链不发 usage 请求', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    const fileDialog = await openPropertiesFor('a.txt')
    expect(within(fileDialog).getByText('1.5 KB（1536 字节）')).toBeInTheDocument()
    expect(usageCalls(api)).toHaveLength(0)
    fireEvent.keyDown(screen.getByRole('dialog', { name: '属性' }), { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('dialog', { name: '属性' })).toBeNull())

    const user = userEvent.setup()
    const linkDialog = await openPropertiesFor('link.conf', user)
    expect(within(linkDialog).getByText('软链接')).toBeInTheDocument()
    expect(usageCalls(api)).toHaveLength(0)
  })

  it('属性：多选不请求 usage，仍只累加普通文件', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    fireEvent.click(rowFor('a.txt'))
    fireEvent.click(rowFor('site'), { ctrlKey: true })
    await screen.findAllByText('已选择 2 项')

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '操作：a.txt' }))
    const menu = await screen.findByRole('menu')
    await user.click(within(menu).getByRole('menuitem', { name: '2 项属性' }))

    const dialog = await screen.findByRole('dialog', { name: '2 项属性' })
    expect(within(dialog).getByText(/只累加普通文件/)).toBeInTheDocument()
    expect(usageCalls(api)).toHaveLength(0)
  })

  it('行菜单/右键菜单只对真目录提供「计算大小」', async () => {
    const user = userEvent.setup()
    setup({}, '/files?path=/links')
    await screen.findByText('sub')

    await openMenu('sub', user)
    expect(await screen.findByRole('menuitem', { name: '计算大小' })).toBeInTheDocument()
    fireEvent.keyDown(screen.getByRole('menu'), { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull())

    await openMenu('out-dir', user)
    expect(screen.queryByRole('menuitem', { name: '计算大小' })).toBeNull()
    fireEvent.keyDown(screen.getByRole('menu'), { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull())

    await openMenu('file-link', user)
    expect(screen.queryByRole('menuitem', { name: '计算大小' })).toBeNull()
    fireEvent.keyDown(screen.getByRole('menu'), { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull())

    fireEvent.contextMenu(rowFor('sub'))
    expect(within(screen.getByRole('menu')).getByRole('menuitem', { name: '计算大小' })).toBeInTheDocument()
    fireEvent.keyDown(screen.getByRole('menu'), { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull())

    fireEvent.contextMenu(rowFor('file-link'))
    expect(within(screen.getByRole('menu')).queryByRole('menuitem', { name: '计算大小' })).toBeNull()
  })

  it('表格：计算大小只回填触发的行，title 含 files/dirs', async () => {
    const user = userEvent.setup()
    const pending = deferred<UsageReport>()
    const { api } = setup({ usage: () => pending.promise }, '/files?path=/sort')
    await screen.findByText('dirA')

    await openMenu('dirA', user)
    await user.click(await screen.findByRole('menuitem', { name: '计算大小' }))

    expect(usageCalls(api)).toHaveLength(1)
    expect(usageCalls(api)[0][1]).toEqual(expect.objectContaining({
      query: { path: '/sort/dirA' },
      timeoutMs: 0,
    }))
    expect(within(rowFor('dirA')).getByText('计算中…')).toBeInTheDocument()
    /* 别的目录行保持原占位，不因这次统计一起变化。 */
    expect(within(rowFor('dirB')).getByText('—')).toBeInTheDocument()

    await act(async () => {
      pending.resolve({
        path: '/sort/dirA',
        kind: 'dir',
        bytes: 2048,
        files: 5,
        dirs: 1,
        errors: 0,
        truncated: false,
      })
    })
    const cell = await waitFor(() => within(rowFor('dirA')).getByText('2.0 KB'))
    expect(cell.closest('td')).toHaveAttribute('title', '5 个文件 / 1 个目录')
    expect(within(rowFor('dirB')).getByText('—')).toBeInTheDocument()
  })

  it('表格：计算失败 toast 错误并恢复占位', async () => {
    const user = userEvent.setup()
    setup({ usageError: () => errorResponse(403, '该路径受面板保护') }, '/files?path=/sort')
    await screen.findByText('dirA')

    await openMenu('dirA', user)
    await user.click(await screen.findByRole('menuitem', { name: '计算大小' }))

    await waitFor(() =>
      expect(env.toast.error).toHaveBeenCalledWith('计算大小失败：该路径受面板保护'),
    )
    expect(within(rowFor('dirA')).getByText('—')).toBeInTheDocument()
    expect(screen.queryByText('计算中…')).toBeNull()
  })

  it('表格：切换目录后清空统计结果', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('site')

    await openMenu('site', user)
    await user.click(await screen.findByRole('menuitem', { name: '计算大小' }))
    expect(await within(rowFor('site')).findByText('12.1 KB')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'var' }))
    await waitFor(() => expect(currentPath()).toBe('/var'))
    fireEvent.doubleClick(await screen.findByText('www'))
    await waitFor(() => expect(currentPath()).toBe('/var/www'))

    expect(await screen.findByText('site')).toBeInTheDocument()
    expect(screen.queryByText('12.1 KB')).toBeNull()
    expect(within(rowFor('site')).getByText('—')).toBeInTheDocument()
    expect(usageCalls(api)).toHaveLength(1)
  })

  it('表格：切换目录标签后清空统计结果', async () => {
    const user = userEvent.setup()
    setup()
    await screen.findByText('site')

    await openMenu('site', user)
    await user.click(await screen.findByRole('menuitem', { name: '计算大小' }))
    expect(await within(rowFor('site')).findByText('12.1 KB')).toBeInTheDocument()

    fireEvent.keyDown(window, { key: 't', ctrlKey: true })
    await waitFor(() => expect(screen.queryByText('12.1 KB')).toBeNull())
    expect(within(rowFor('site')).getByText('—')).toBeInTheDocument()
  })
})

/* ============================================================ 递归文件名搜索 */

const SEARCH_FILES: SearchItem[] = [
  {
    path: '/var/www/sub/a.txt',
    name: 'a.txt',
    kind: 'file',
    size: 1536,
    mtime: NOW,
    mode: 0o644,
    uid: 0,
    gid: 0,
  },
  {
    path: '/var/www/sub/dir',
    name: 'dir',
    kind: 'dir',
    size: 4096,
    mtime: NOW,
    mode: 0o755,
    uid: 0,
    gid: 0,
  },
  {
    path: '/var/www/sub/dir/b.txt',
    name: 'b.txt',
    kind: 'file',
    size: 20,
    mtime: NOW,
    mode: 0o644,
    uid: 0,
    gid: 0,
  },
]

const SEARCH_REPORT: SearchReport = {
  root: '/var/www',
  items: SEARCH_FILES,
  truncated: false,
  scanned: 42,
  errors: 0,
}

function searchResult(path: string): HTMLElement {
  const found = screen.getAllByTestId('search-result')
    .find((element) => element.getAttribute('data-path') === path)
  if (!found) throw new Error('找不到搜索结果：' + path)
  return found
}

/** 在地址栏搜索框输入并回车，进入递归搜索。 */
function enterSearch(value: string) {
  const input = screen.getByLabelText('搜索当前目录')
  fireEvent.change(input, { target: { value } })
  fireEvent.keyDown(input, { key: 'Enter' })
}

describe('递归文件名搜索', () => {
  it('输入只过滤当前目录；Enter 进入递归搜索，「返回目录」退出并清空', async () => {
    const user = userEvent.setup()
    const { api } = setup()
    await screen.findByText('a.txt')
    const input = screen.getByLabelText('搜索当前目录')

    fireEvent.change(input, { target: { value: 'a' } })
    expect(searchCalls(api)).toHaveLength(0)
    expect(screen.queryByTestId('files-search-results')).toBeNull()
    expect(screen.getByRole('table', { name: '文件列表' })).toBeInTheDocument()
    expect(rowFor('a.txt')).toBeInTheDocument()

    fireEvent.keyDown(input, { key: 'Enter' })
    expect(await screen.findByTestId('files-search-results')).toBeInTheDocument()
    expect(screen.getByLabelText('搜索子目录文件名')).toHaveAttribute('placeholder', '搜索子目录…')
    expect(screen.queryByRole('table')).toBeNull()

    await user.click(screen.getByRole('button', { name: '返回目录' }))
    expect(screen.queryByTestId('files-search-results')).toBeNull()
    expect(screen.getByRole('table', { name: '文件列表' })).toBeInTheDocument()
    expect(screen.getByLabelText('搜索当前目录')).toHaveValue('')
  })

  it('空查询按 Enter 不进入递归搜索', async () => {
    setup()
    await screen.findByText('a.txt')
    const input = screen.getByLabelText('搜索当前目录')
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(screen.queryByTestId('files-search-results')).toBeNull()
    expect(screen.getByRole('table', { name: '文件列表' })).toBeInTheDocument()
  })

  it('300ms 防抖；请求带 path/q/limit 与 timeoutMs: 0', async () => {
    const { api } = setup()
    await screen.findByText('a.txt')
    enterSearch('a')
    expect(searchCalls(api)).toHaveLength(0)
    await waitFor(() => expect(searchCalls(api)).toHaveLength(1), { timeout: 2000 })

    expect(searchCalls(api)[0][1]).toEqual(expect.objectContaining({
      query: { path: '/var/www', q: 'a', limit: 100 },
      timeoutMs: 0,
    }))
    expect(await screen.findByText('没有匹配 “a” 的文件或目录。')).toBeInTheDocument()
  })

  it('加载中→结果：条数、扫描数、相对路径、类型与操作', async () => {
    const pending = deferred<SearchReport>()
    const { api } = setup({ search: () => pending.promise })
    await screen.findByText('a.txt')
    enterSearch('a')
    expect(await screen.findByText(/正在搜索 “a”…/)).toBeInTheDocument()
    await waitFor(() => expect(searchCalls(api)).toHaveLength(1), { timeout: 2000 })
    await act(async () => pending.resolve(SEARCH_REPORT))

    expect(await screen.findByText('搜索 “a”：3 条')).toBeInTheDocument()
    expect(screen.getByText('扫描 42 项')).toBeInTheDocument()

    const fileRow = searchResult('/var/www/sub/a.txt')
    expect(within(fileRow).getByText('a.txt')).toBeInTheDocument()
    expect(within(fileRow).getByText('sub/a.txt')).toHaveAttribute(
      'title',
      '/var/www/sub/a.txt',
    )
    expect(within(fileRow).getByText('1.5 KB')).toBeInTheDocument()
    expect(within(fileRow).getByText('文件')).toBeInTheDocument()
    expect(within(fileRow).getByText(/\d{2}-\d{2} \d{2}:\d{2}/)).toBeInTheDocument()
    expect(within(fileRow).getByRole('button', { name: '编辑' })).toBeInTheDocument()
    expect(within(fileRow).getByRole('button', { name: '下载' })).toBeInTheDocument()
    expect(within(fileRow).getByRole('button', { name: '所在目录' })).toBeInTheDocument()
    expect(within(fileRow).queryByRole('button', { name: '打开' })).toBeNull()

    const dirRow = searchResult('/var/www/sub/dir')
    expect(within(dirRow).getByText('dir')).toBeInTheDocument()
    expect(within(dirRow).getByText('sub/dir')).toBeInTheDocument()
    expect(within(dirRow).getByText('目录')).toBeInTheDocument()
    expect(within(dirRow).getByRole('button', { name: '打开' })).toBeInTheDocument()
    expect(within(dirRow).queryByRole('button', { name: '编辑' })).toBeNull()
    expect(within(dirRow).queryByRole('button', { name: '下载' })).toBeNull()
  })

  it('空结果、不可读项与截断提示', async () => {
    setup({
      search: () => ({
        root: '/var/www',
        items: [],
        truncated: true,
        scanned: 7,
        errors: 2,
      }),
    })
    await screen.findByText('a.txt')
    enterSearch('zzz')

    expect(await screen.findByText('搜索 “zzz”：0 条')).toBeInTheDocument()
    expect(screen.getByText('扫描 7 项')).toBeInTheDocument()
    expect(screen.getByText('2 项无法读取')).toBeInTheDocument()
    expect(screen.getByText('没有匹配 “zzz” 的文件或目录。')).toBeInTheDocument()
    expect(screen.getByText(/结果可能不完整/)).toBeInTheDocument()
  })

  it('失败显示后端 error/hint；重试后成功', async () => {
    const user = userEvent.setup()
    let attempt = 0
    setup({
      search: () => {
        attempt += 1
        if (attempt === 1) throw errorResponse(403, '该路径受面板保护', '换一个可搜索的目录')
        return { ...SEARCH_REPORT, scanned: 9 }
      },
    })
    await screen.findByText('a.txt')
    enterSearch('a')

    expect(await screen.findByText('搜索失败')).toBeInTheDocument()
    expect(screen.getByText(/该路径受面板保护/)).toBeInTheDocument()
    expect(screen.getByText('换一个可搜索的目录')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('搜索 “a”：3 条', {}, { timeout: 2000 })).toBeInTheDocument()
    expect(screen.getByText('扫描 9 项')).toBeInTheDocument()
    expect(attempt).toBe(2)
  })

  it('打开目录：导航到该目录并退出搜索', async () => {
    const user = userEvent.setup()
    setup({ search: () => SEARCH_REPORT })
    await screen.findByText('a.txt')
    enterSearch('a')
    await screen.findByText('搜索 “a”：3 条', {}, { timeout: 2000 })

    await user.click(within(searchResult('/var/www/sub/dir')).getByRole('button', { name: '打开' }))

    await waitFor(() => expect(currentPath()).toBe('/var/www/sub/dir'))
    expect(await screen.findByText('这个目录是空的')).toBeInTheDocument()
    expect(screen.queryByTestId('files-search-results')).toBeNull()
    expect(screen.getByLabelText('搜索当前目录')).toHaveValue('')
  })

  it('编辑文件：用工作区打开该绝对路径', async () => {
    const user = userEvent.setup()
    setup({ search: () => SEARCH_REPORT })
    await screen.findByText('a.txt')
    enterSearch('a')
    await screen.findByText('搜索 “a”：3 条', {}, { timeout: 2000 })

    await user.click(within(searchResult('/var/www/sub/a.txt')).getByRole('button', { name: '编辑' }))

    const workspace = await screen.findByRole('dialog', { name: '文件工作区' })
    expect(await within(workspace).findByRole('tab', { name: 'a.txt' })).toBeInTheDocument()
  })

  it('所在目录：跳到 parent；搜索面板退出', async () => {
    const user = userEvent.setup()
    setup({ search: () => SEARCH_REPORT })
    await screen.findByText('a.txt')
    enterSearch('a')
    await screen.findByText('搜索 “a”：3 条', {}, { timeout: 2000 })

    await user.click(
      within(searchResult('/var/www/sub/a.txt')).getByRole('button', { name: '所在目录' }),
    )

    await waitFor(() => expect(currentPath()).toBe('/var/www/sub'))
    expect(screen.queryByTestId('files-search-results')).toBeNull()
    expect(screen.getByLabelText('搜索当前目录')).toHaveValue('')
  })

  it('下载：调 startDownload 传命中的绝对路径', async () => {
    const user = userEvent.setup()
    setup({ search: () => SEARCH_REPORT })
    await screen.findByText('a.txt')
    enterSearch('a')
    await screen.findByText('搜索 “a”：3 条', {}, { timeout: 2000 })

    await user.click(within(searchResult('/var/www/sub/a.txt')).getByRole('button', { name: '下载' }))
    expect(env.startDownload).toHaveBeenCalledWith('/var/www/sub/a.txt')
  })

  it('清空搜索（X）退出递归搜索并恢复普通表格', async () => {
    const user = userEvent.setup()
    setup({ search: () => SEARCH_REPORT })
    await screen.findByText('a.txt')
    enterSearch('a')
    await screen.findByText('搜索 “a”：3 条', {}, { timeout: 2000 })

    await user.click(screen.getByRole('button', { name: '清空搜索' }))
    expect(screen.queryByTestId('files-search-results')).toBeNull()
    expect(screen.getByRole('table', { name: '文件列表' })).toBeInTheDocument()
    expect(await screen.findByText('site')).toBeInTheDocument()
    expect(screen.getByLabelText('搜索当前目录')).toHaveValue('')
  })

  it('切换目录：退出搜索并清空查询与结果', async () => {
    const user = userEvent.setup()
    setup({ search: () => SEARCH_REPORT })
    await screen.findByText('a.txt')
    enterSearch('a')
    await screen.findByText('搜索 “a”：3 条', {}, { timeout: 2000 })

    await user.click(screen.getByRole('button', { name: 'var' }))

    await waitFor(() => expect(currentPath()).toBe('/var'))
    expect(screen.queryByTestId('files-search-results')).toBeNull()
    expect(screen.getByLabelText('搜索当前目录')).toHaveValue('')
  })

  it('旧请求被 abort，晚到的旧结果不覆盖新结果', async () => {
    const first = deferred<SearchReport>()
    const second = deferred<SearchReport>()
    let call = 0
    const { api } = setup({
      search: () => {
        call += 1
        return call === 1 ? first.promise : second.promise
      },
    })
    await screen.findByText('a.txt')
    enterSearch('a')
    await waitFor(() => expect(searchCalls(api)).toHaveLength(1), { timeout: 2000 })
    const firstOptions = searchCalls(api)[0][1] as { signal: AbortSignal }
    expect(firstOptions.signal.aborted).toBe(false)

    fireEvent.change(screen.getByLabelText('搜索子目录文件名'), { target: { value: 'ab' } })
    await waitFor(() => expect(searchCalls(api)).toHaveLength(2), { timeout: 2000 })
    expect(firstOptions.signal.aborted).toBe(true)

    await act(async () => {
      second.resolve({
        ...SEARCH_REPORT,
        items: [SEARCH_FILES[2]],
      })
    })
    expect(await screen.findByText('b.txt')).toBeInTheDocument()

    await act(async () => {
      first.resolve({
        ...SEARCH_REPORT,
        items: [SEARCH_FILES[0]],
      })
    })
    expect(screen.getByText('b.txt')).toBeInTheDocument()
    expect(screen.queryByText('a.txt')).toBeNull()
  })

  it('搜索模式下 Ctrl+A/Delete 不作用于旧列表', async () => {
    setup()
    await screen.findByText('a.txt')
    enterSearch('a')

    fireEvent.keyDown(window, { key: 'a', ctrlKey: true })
    fireEvent.keyDown(window, { key: 'Delete' })
    expect(screen.queryByText(/已选择 \d+ 项/)).toBeNull()
    expect(screen.getByTestId('files-search-results')).toBeInTheDocument()
    expect(screen.queryByRole('dialog')).toBeNull()
  })
})
