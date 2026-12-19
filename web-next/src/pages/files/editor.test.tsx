/* 文件工作区编辑器增强的行为测试：
 * 查找/替换、跳到行、编辑器设置持久化、保存全部，以及 CodeMirror 6 内核集成。
 *
 * 编辑区文本与选区来自 CodeMirror 6（挂载在 ShadowRoot 内，Testing Library
 * 不穿透）。测试通过 editorViewFor(host) 拿到 EditorView，用 view.state 断言
 * 文本/选区；不再依赖 textarea。CM 库自身的行为（缩进、自动括号、IME、行号
 * gutter、滚动同步）不在这里重复测试。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { EditorSelection } from '@codemirror/state'
import type { EditorView } from '@codemirror/view'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { normalizePath, type Listing, type TextFile } from '@/lib/files'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { DEFAULT_EDITOR_SETTINGS, EDITOR_SETTINGS_KEY, loadEditorSettings } from '@/components/editor/editor-settings'
import { FileWorkspace } from './workspace'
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
}

function makeApi(): MockApi {
  return {
    get: vi.fn(),
    post: vi.fn().mockResolvedValue({}),
    put: vi.fn().mockResolvedValue({ rev: NEXT_REV, mtime: NOW + 1, size: 7, backup: null }),
    del: vi.fn().mockResolvedValue({ files: 1, dirs: 0, bytes: 6 }),
    raw: vi.fn().mockResolvedValue({ json: async () => ({ bytes: 3 }) }),
  }
}

const DIRECTORY: Listing = {
  path: '/var/www',
  total: 4,
  truncated: false,
  access: 'free',
  entries: [
    { name: 'a.txt', kind: 'file', size: 32, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
    { name: 'b.txt', kind: 'file', size: 5, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
    { name: 'c.ts', kind: 'file', size: 64, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
    { name: 'd.sh', kind: 'file', size: 16, mode: 0o644, uid: 0, gid: 0, mtime: NOW },
  ],
}

const TS_CONTENT = 'const a = 1\nlet b = 2\nfunction f() {\n  return a\n}\n'
const SH_CONTENT = '#!/bin/sh\necho hi\n'

function textFile(path: string): TextFile {
  const content = path.endsWith('/b.txt')
    ? 'beta\n'
    : path.endsWith('/c.ts')
      ? TS_CONTENT
      : path.endsWith('/d.sh')
        ? SH_CONTENT
        : 'hello world\nsecond line\nthird line\n'
  return {
    content,
    size: content.length,
    mtime: NOW,
    mode: 0o644,
    bom: false,
    eol: 'lf',
    rev: REV,
    access: 'free',
  }
}

interface SetupOptions {
  read?: (path: string) => TextFile | Promise<TextFile>
  initialPath?: string
}

function listingFor(path: string): Listing {
  const normalized = normalizePath(path)
  return normalized === '/var/www'
    ? DIRECTORY
    : { ...DIRECTORY, path: normalized, entries: [] }
}

function setup(options: SetupOptions = {}) {
  const api = makeApi()
  api.get.mockImplementation((path: string, opts?: { query?: Record<string, unknown> }) => {
    if (path === '/files/list') {
      return Promise.resolve(listingFor(String(opts?.query?.path ?? '/')))
    }
    if (path === '/files/read') {
      const target = normalizePath(String(opts?.query?.path ?? ''))
      return Promise.resolve().then(() =>
        options.read ? options.read(target) : textFile(target),
      )
    }
    return Promise.resolve({})
  })
  env.services = {
    api,
    status: 'authed',
    user: { username: 'admin' },
    runs: { runDirect: vi.fn() },
    reauth: { ask: vi.fn(async () => 'current-pw' as string | null) },
  }
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const view = render(
    <QueryClientProvider client={queryClient}>
      <FileWorkspace
        open
        initialPath={options.initialPath ?? '/var/www/a.txt'}
        pagePath="/var/www"
        onOpenChange={() => {}}
        onActivePathChange={() => {}}
        onAccessChange={() => {}}
        onSaved={() => {}}
        nginxPlaybook={null}
        onPreviewNginx={() => {}}
      />
    </QueryClientProvider>,
  )
  return { api, queryClient, ...view }
}

function paneFor(dialog: HTMLElement, path: string): HTMLElement {
  const pane = within(dialog)
    .getAllByTestId('file-pane')
    .find((element) => element.getAttribute('data-path') === path)
  if (!pane) throw new Error('找不到编辑面板：' + path)
  return pane as HTMLElement
}

/** 等编辑器挂载并拿到 CM6 的 EditorView（ShadowRoot 内）。 */
async function editorViewIn(pane: HTMLElement): Promise<EditorView> {
  const host = await within(pane).findByTestId('editor-codemirror')
  await waitFor(() => expect(editorViewFor(host)).toBeTruthy())
  return editorViewFor(host) as EditorView
}

function docText(view: EditorView): string {
  return view.state.doc.toString()
}

function mainSelection(view: EditorView): { from: number; to: number } {
  const range = view.state.selection.main
  return { from: range.from, to: range.to }
}

/** 像用户输入一样改文本：走 CM 事务，触发 onChange/脏状态。 */
function setEditorText(view: EditorView, text: string) {
  act(() => {
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } })
  })
}

async function openWorkspace(options: SetupOptions = {}) {
  const result = setup(options)
  const dialog = await screen.findByRole('dialog', { name: '文件工作区' })
  const pane = paneFor(dialog, options.initialPath ?? '/var/www/a.txt')
  const view = await editorViewIn(pane)
  return { ...result, dialog, pane, view }
}

async function openTab(dialog: HTMLElement, user: ReturnType<typeof userEvent.setup>, name: string) {
  const tree = within(dialog).getByRole('tree', { name: '文件树' })
  await user.click(await within(tree).findByRole('treeitem', { name }))
  const path = '/var/www/' + name
  const pane = paneFor(dialog, path)
  const view = await editorViewIn(pane)
  return { pane, view }
}

function storedSettings(): unknown {
  const raw = window.localStorage.getItem(EDITOR_SETTINGS_KEY)
  return raw ? JSON.parse(raw) : null
}

beforeAll(() => {
  class ResizeObserverMock {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  if (!('ResizeObserver' in globalThis)) {
    Object.defineProperty(globalThis, 'ResizeObserver', {
      configurable: true,
      value: ResizeObserverMock,
    })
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

describe('查找/替换', () => {
  it('Ctrl+F 打开并聚焦查找框；输入即时显示第 n / 共 m，Enter/Shift+Enter 移动匹配', async () => {
    const user = userEvent.setup()
    const content = 'foo bar foo\nFOO\n'
    const { pane, view } = await openWorkspace({
      read: () => ({ ...textFile('/var/www/a.txt'), content, size: content.length }),
    })
    act(() => view.focus())
    fireEvent.keyDown(window, { key: 'f', ctrlKey: true })

    const findInput = await within(pane).findByLabelText('查找')
    expect(findInput).toHaveFocus()
    await user.type(findInput, 'foo')

    const count = within(pane).getByTestId('find-count')
    await waitFor(() => expect(count).toHaveTextContent('第 1 / 共 3'))
    await waitFor(() => expect(mainSelection(view)).toEqual({ from: 0, to: 3 }))

    await user.keyboard('{Enter}')
    await waitFor(() => expect(count).toHaveTextContent('第 2 / 共 3'))
    await waitFor(() => expect(mainSelection(view).from).toBe(8))

    await user.keyboard('{Shift>}{Enter}{/Shift}')
    await waitFor(() => expect(count).toHaveTextContent('第 1 / 共 3'))
    await waitFor(() => expect(mainSelection(view)).toEqual({ from: 0, to: 3 }))
    expect(within(pane).getByTestId('find-status')).toHaveTextContent('查找：第 1 / 共 3')
  })

  it('替换当前匹配与全部替换更新文本和光标', async () => {
    const user = userEvent.setup()
    const content = 'foo bar foo\nFOO\n'
    const { pane, view } = await openWorkspace({
      read: () => ({ ...textFile('/var/www/a.txt'), content, size: content.length }),
    })
    act(() => view.focus())
    fireEvent.keyDown(window, { key: 'f', ctrlKey: true })
    const findInput = await within(pane).findByLabelText('查找')
    await user.type(findInput, 'foo')
    await waitFor(() =>
      expect(within(pane).getByTestId('find-count')).toHaveTextContent('第 1 / 共 3'),
    )

    const replaceInput = within(pane).getByLabelText('替换为')
    await user.type(replaceInput, 'X')
    await user.click(within(pane).getByRole('button', { name: '替换' }))
    await waitFor(() => expect(docText(view)).toBe('X bar foo\nFOO\n'))
    await waitFor(() =>
      expect(within(pane).getByTestId('find-count')).toHaveTextContent('第 1 / 共 2'),
    )

    await user.click(within(pane).getByRole('button', { name: '全部替换' }))
    await waitFor(() => expect(docText(view)).toBe('X bar X\nX\n'))
    await waitFor(() =>
      expect(within(pane).getByTestId('find-count')).toHaveTextContent('无匹配'),
    )
    /* 全部替换后光标落在文本末尾（一次编辑、一个光标位置）。 */
    expect(mainSelection(view)).toEqual({ from: docText(view).length, to: docText(view).length })
  })

  it('非法正则显示错误、禁用替换且不改文本', async () => {
    const user = userEvent.setup()
    const { pane, view } = await openWorkspace()
    act(() => view.focus())
    fireEvent.keyDown(window, { key: 'f', ctrlKey: true })
    await user.click(within(pane).getByRole('button', { name: '使用正则' }))
    const findInput = await within(pane).findByLabelText('查找')
    fireEvent.change(findInput, { target: { value: '[' } })

    expect(await within(pane).findByText(/正则表达式无效/)).toBeInTheDocument()
    expect(within(pane).getByTestId('find-count')).toHaveTextContent('正则无效')
    expect(within(pane).getByRole('button', { name: '替换' })).toBeDisabled()
    expect(within(pane).getByRole('button', { name: '全部替换' })).toBeDisabled()
    expect(docText(view)).toBe(textFile('/var/www/a.txt').content)
  })

  it('Escape 关闭查找条并保留工作区', async () => {
    const user = userEvent.setup()
    const { pane, view } = await openWorkspace()
    act(() => view.focus())
    fireEvent.keyDown(window, { key: 'f', ctrlKey: true })
    expect(await within(pane).findByLabelText('查找')).toHaveFocus()

    await user.keyboard('{Escape}')
    await waitFor(() => expect(within(pane).queryByLabelText('查找')).toBeNull())
    expect(screen.getByRole('dialog', { name: '文件工作区' })).toBeInTheDocument()
    expect(screen.queryByRole('dialog', { name: '关闭文件工作区？' })).toBeNull()
  })

  it('查找条只属于当前标签：切到别的标签后关闭', async () => {
    const user = userEvent.setup()
    const { dialog, pane, view } = await openWorkspace()
    act(() => view.focus())
    fireEvent.keyDown(window, { key: 'f', ctrlKey: true })
    await within(pane).findByLabelText('查找')

    await openTab(dialog, user, 'b.txt')
    await waitFor(() => expect(within(pane).queryByLabelText('查找')).toBeNull())
  })
})

describe('跳到行', () => {
  it('Ctrl+G 输入行号回车：选中整行并更新状态栏；非法行号就地提示', async () => {
    const user = userEvent.setup()
    const content = 'one\ntwo\nthree\n'
    const { pane, view } = await openWorkspace({
      read: () => ({ ...textFile('/var/www/a.txt'), content, size: content.length }),
    })
    act(() => view.focus())
    fireEvent.keyDown(window, { key: 'g', ctrlKey: true })

    const input = await within(pane).findByLabelText('跳转到行')
    expect(input).toHaveFocus()
    await user.type(input, '3{Enter}')

    await waitFor(() => expect(mainSelection(view)).toEqual({ from: 8, to: 13 }))
    const status = within(pane).getByTestId('editor-status')
    expect(status).toHaveTextContent('第 3 行')
    expect(within(pane).getByTestId('selected-chars')).toHaveTextContent('已选 5 字符')

    await user.clear(input)
    await user.type(input, '99{Enter}')
    expect(within(pane).getByRole('alert')).toHaveTextContent('行号超出范围')
    /* 非法行号不改选区。 */
    await waitFor(() => expect(mainSelection(view)).toEqual({ from: 8, to: 13 }))

    await user.clear(input)
    fireEvent.change(input, { target: { value: 'abc' } })
    await user.type(input, '{Enter}')
    expect(within(pane).getByRole('alert')).toHaveTextContent('请输入 1–4 之间的行号')
  })
})

describe('编辑器设置', () => {
  it('localStorage 损坏或字段非法时回退默认值', () => {
    window.localStorage.setItem(EDITOR_SETTINGS_KEY, '{broken json')
    expect(loadEditorSettings()).toEqual(DEFAULT_EDITOR_SETTINGS)

    window.localStorage.setItem(
      EDITOR_SETTINGS_KEY,
      JSON.stringify({ wrap: 'yes', fontSize: 99, lineNumbers: 0 }),
    )
    expect(loadEditorSettings()).toEqual(DEFAULT_EDITOR_SETTINGS)

    /* 新增字段非法 / Tab 宽度不在 2·4·8 里 / 主题不存在，逐字段回退默认。 */
    window.localStorage.setItem(
      EDITOR_SETTINGS_KEY,
      JSON.stringify({ highlight: 'yes', tabSize: 3, theme: 'not-a-theme' }),
    )
    expect(loadEditorSettings()).toEqual(DEFAULT_EDITOR_SETTINGS)
  })

  it('旧配置只含 wrap/fontSize/lineNumbers 时补齐新字段默认值', () => {
    window.localStorage.setItem(
      EDITOR_SETTINGS_KEY,
      JSON.stringify({ wrap: true, fontSize: 16, lineNumbers: false }),
    )
    expect(loadEditorSettings()).toEqual({
      wrap: true,
      fontSize: 16,
      lineNumbers: false,
      highlight: true,
      tabSize: 4,
      theme: 'github',
    })
  })

  it('设置菜单切换行号/自动换行/字号，并写入 localStorage', async () => {
    const user = userEvent.setup()
    const { pane, view } = await openWorkspace()
    expect(editorViewFor(within(pane).getByTestId('editor-codemirror'))).toBe(view)

    await user.click(within(pane).getByRole('button', { name: '编辑器设置' }))
    await user.click(
      within(await screen.findByRole('menu')).getByRole('menuitemcheckbox', { name: '显示行号' }),
    )
    await waitFor(() => expect(storedSettings()).toMatchObject({ lineNumbers: false }))

    await user.click(within(pane).getByRole('button', { name: '编辑器设置' }))
    await user.click(
      within(await screen.findByRole('menu')).getByRole('menuitemcheckbox', { name: '自动换行' }),
    )
    await waitFor(() => expect(storedSettings()).toMatchObject({ wrap: true }))

    await user.click(within(pane).getByRole('button', { name: '编辑器设置' }))
    await user.click(
      within(await screen.findByRole('menu')).getByRole('menuitemradio', { name: '16 px' }),
    )
    await waitFor(() =>
      expect(storedSettings()).toEqual({
        wrap: true,
        lineNumbers: false,
        fontSize: 16,
        highlight: true,
        tabSize: 4,
        theme: 'github',
      }),
    )
    /* 设置变化只重配 CM 扩展，编辑器实例与文本保持不变。 */
    expect(editorViewFor(within(pane).getByTestId('editor-codemirror'))).toBe(view)
    expect(docText(view)).toBe(textFile('/var/www/a.txt').content)
  })

  it('语法高亮开关与 Tab 宽度会持久化，并即时反映到状态栏', async () => {
    const user = userEvent.setup()
    const { pane, view } = await openWorkspace({ initialPath: '/var/www/c.ts' })
    expect(within(pane).getByTestId('highlight-status')).toHaveTextContent('高亮')
    expect(within(pane).getByTestId('tab-size-status')).toHaveTextContent('Tab 4')

    await user.click(within(pane).getByRole('button', { name: '编辑器设置' }))
    await user.click(
      within(await screen.findByRole('menu')).getByRole('menuitemradio', { name: '8 空格' }),
    )
    await waitFor(() =>
      expect(within(pane).getByTestId('tab-size-status')).toHaveTextContent('Tab 8'),
    )
    expect(storedSettings()).toMatchObject({ tabSize: 8 })

    await user.click(within(pane).getByRole('button', { name: '编辑器设置' }))
    await user.click(
      within(await screen.findByRole('menu')).getByRole('menuitemcheckbox', { name: /语法高亮/ }),
    )
    await waitFor(() =>
      expect(within(pane).getByTestId('highlight-status')).toHaveTextContent('高亮关闭'),
    )
    expect(storedSettings()).toMatchObject({ highlight: false, tabSize: 8 })
    expect(editorViewFor(within(pane).getByTestId('editor-codemirror'))).toBe(view)
  })

  it('切换编辑器主题会持久化，编辑区保持可用', async () => {
    const user = userEvent.setup()
    const { pane, view } = await openWorkspace({ initialPath: '/var/www/c.ts' })

    await user.click(within(pane).getByRole('button', { name: '编辑器设置' }))
    await user.click(
      within(await screen.findByRole('menu')).getByRole('menuitemradio', {
        name: 'One Dark Pro',
      }),
    )
    await waitFor(() => expect(storedSettings()).toMatchObject({ theme: 'one-dark-pro' }))
    /* 重新读取设置也能拿到主题（真正的持久化，而不只是本次状态）。 */
    expect(loadEditorSettings()).toMatchObject({ theme: 'one-dark-pro' })
    expect(editorViewFor(within(pane).getByTestId('editor-codemirror'))).toBe(view)

    await user.click(within(pane).getByRole('button', { name: '编辑器设置' }))
    await user.click(
      within(await screen.findByRole('menu')).getByRole('menuitemradio', {
        name: 'GitHub（跟随明暗）',
      }),
    )
    await waitFor(() => expect(storedSettings()).toMatchObject({ theme: 'github' }))
  })
})

describe('CodeMirror 6 编辑区', () => {
  it('编辑器挂在 ShadowRoot 内，内容与无障碍标签来自 CM', async () => {
    const { pane, view } = await openWorkspace({ initialPath: '/var/www/c.ts' })
    const host = within(pane).getByTestId('editor-codemirror')
    expect(host.shadowRoot).not.toBeNull()
    expect(host.shadowRoot?.querySelector('.cm-editor')).not.toBeNull()
    expect(host.shadowRoot?.querySelector('.cm-content')?.getAttribute('aria-label')).toBe(
      '文件内容',
    )
    expect(docText(view)).toBe(TS_CONTENT)
  })

  it('编辑事务更新文本、脏状态与状态栏行数', async () => {
    const { pane, view, dialog } = await openWorkspace()
    expect(within(pane).getByTestId('editor-status')).toHaveTextContent('已保存')

    setEditorText(view, 'one\ntwo\nthree')
    await waitFor(() =>
      expect(within(pane).getByTestId('editor-status')).toHaveTextContent('未保存'),
    )
    expect(docText(view)).toBe('one\ntwo\nthree')
    expect(within(pane).getByTestId('editor-status')).toHaveTextContent('共 3 行')
    expect(within(dialog).getByRole('tab', { name: 'a.txt，未保存' })).toBeInTheDocument()
  })

  it('多选区：两段选区都保留，光标状态跟随主选区', async () => {
    const { pane, view } = await openWorkspace()
    act(() => {
      view.dispatch({
        selection: EditorSelection.create(
          [EditorSelection.range(0, 5), EditorSelection.range(6, 11)],
          1,
        ),
      })
    })

    await waitFor(() => expect(view.state.selection.ranges).toHaveLength(2))
    expect(view.state.selection.main.from).toBe(6)
    expect(within(pane).getByTestId('selected-chars')).toHaveTextContent('已选 5 字符')
  })

  it('纯文本语言在状态栏显示纯文本', async () => {
    const { pane } = await openWorkspace()
    expect(within(pane).getByTestId('highlight-status')).toHaveTextContent('纯文本')
  })
})

describe('保存全部', () => {
  it('Ctrl/Cmd+Alt+S 依次保存所有 dirty 可写标签并汇总成功', async () => {
    const user = userEvent.setup()
    const { api, dialog, pane, view } = await openWorkspace()
    setEditorText(view, 'changed a\n')
    const b = await openTab(dialog, user, 'b.txt')
    await within(dialog).findByRole('tab', { name: 'a.txt，未保存' })
    setEditorText(b.view, 'changed b\n')
    await within(dialog).findByRole('tab', { name: 'b.txt，未保存' })

    expect(within(dialog).getByRole('button', { name: '保存全部' })).toBeEnabled()
    fireEvent.keyDown(window, { key: 's', ctrlKey: true, altKey: true })

    await waitFor(() => expect(api.put).toHaveBeenCalledTimes(2))
    const writes = api.put.mock.calls.map((call) => call[1] as { path: string; content: string })
    expect(writes.map((body) => body.path)).toEqual(['/var/www/a.txt', '/var/www/b.txt'])
    expect(writes[0].content).toBe('changed a\n')
    expect(writes[1].content).toBe('changed b\n')
    expect(env.toast.success).toHaveBeenCalledWith('已保存 2 个文件')
    await waitFor(() => expect(within(dialog).queryByRole('tab', { name: /未保存/ })).toBeNull())
    /* 单文件保存提示被汇总取代，不逐条弹。 */
    expect(env.toast.success).toHaveBeenCalledTimes(1)
    /* 保存成功后编辑器文本不变。 */
    expect(docText(view)).toBe('changed a\n')
    expect(docText(b.view)).toBe('changed b\n')
    expect(pane).toBeInTheDocument()
  })

  it('冲突不静默：汇总冲突文件名，冲突标签仍保留未保存状态', async () => {
    const user = userEvent.setup()
    const { api, dialog, view } = await openWorkspace()
    setEditorText(view, 'changed a\n')
    const b = await openTab(dialog, user, 'b.txt')
    await within(dialog).findByRole('tab', { name: 'a.txt，未保存' })
    setEditorText(b.view, 'changed b\n')
    await within(dialog).findByRole('tab', { name: 'b.txt，未保存' })

    const current = { ...textFile('/var/www/b.txt'), content: 'disk\n', size: 5, rev: NEXT_REV, mtime: NOW + 5 }
    api.put.mockImplementation(async (_path: string, body: { path: string }) => {
      if (body.path === '/var/www/b.txt') {
        throw new ApiError({
          kind: 'http',
          status: 409,
          message: '文件已被改过：/var/www/b.txt',
          body: { error: '文件已被改过：/var/www/b.txt', current },
        })
      }
      return { rev: NEXT_REV, mtime: NOW + 1, size: 7, backup: null }
    })

    fireEvent.keyDown(window, { key: 's', ctrlKey: true, altKey: true })
    await waitFor(() => expect(api.put).toHaveBeenCalledTimes(2))
    expect(await within(b.pane).findByText('文件在你编辑期间被改过了')).toBeInTheDocument()
    expect(env.toast.error).toHaveBeenCalledWith(
      expect.stringContaining('1 个冲突：b.txt'),
    )
    expect(env.toast.error).toHaveBeenCalledWith(expect.stringContaining('已保存 1 个文件'))
    expect(within(dialog).getByRole('tab', { name: 'b.txt，未保存' })).toBeInTheDocument()
  })

  it('只读标签跳过保存，汇总里明确提示', async () => {
    const user = userEvent.setup()
    const { api, dialog, view } = await openWorkspace({
      read: (path) =>
        path.endsWith('/b.txt')
          ? { ...textFile(path), access: 'readonly' }
          : textFile(path),
    })
    setEditorText(view, 'changed a\n')
    const b = await openTab(dialog, user, 'b.txt')
    await within(dialog).findByRole('tab', { name: 'a.txt，未保存' })
    setEditorText(b.view, 'changed b\n')
    await within(dialog).findByRole('tab', { name: 'b.txt，未保存' })

    await user.click(within(dialog).getByRole('button', { name: '保存全部' }))
    await waitFor(() => expect(api.put).toHaveBeenCalledTimes(1))
    expect(api.put.mock.calls[0][1]).toMatchObject({ path: '/var/www/a.txt' })
    expect(env.toast.error).toHaveBeenCalledWith(
      expect.stringContaining('1 个只读：b.txt'),
    )
  })

  it('格式化文档：调用 /files/format 并替换编辑内容', async () => {
    const user = userEvent.setup()
    const { api, pane, view } = await openWorkspace()
    api.post.mockImplementation((path: string) =>
      path === '/files/format'
        ? Promise.resolve({ content: 'formatted\n', formatter: 'testfmt', changed: true })
        : Promise.resolve({}),
    )
    await user.click(within(pane).getByRole('button', { name: '编辑器设置' }))
    await user.click(screen.getByRole('menuitem', { name: '格式化文档' }))
    await waitFor(() => expect(docText(view)).toBe('formatted\n'))
    expect(api.post).toHaveBeenCalledWith('/files/format', expect.objectContaining({
      path: '/var/www/a.txt',
      language: 'plaintext',
    }), { timeoutMs: 0 })
  })

})
