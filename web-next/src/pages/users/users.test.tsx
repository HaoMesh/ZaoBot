/* 用户与权限只读页（M22-06）：列表、搜索、过滤、排序、详情抽屉、空态、错误、
 * 30 秒可见轮询、375、XSS，以及「只有 GET /users、没有创建/删除/改密/改 sudoers
 * 按钮」边界。 */

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, type Api } from '@/lib/api'

const env = vi.hoisted(() => ({ services: null as unknown }))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { UsersPage } from './index'

type Method = 'GET' | 'POST' | 'PUT' | 'DELETE' | 'PATCH'
type Call = { method: Method; path: string; query?: Record<string, unknown>; body?: unknown }
type Handler = (call: Call) => unknown

/** 故意不按用户名排序。 */
const ALL = [
  {
    name: 'root',
    uid: 0,
    gid: 0,
    gecos: 'root',
    home: '/root',
    shell: '/bin/bash',
    groups: ['root'],
    primary_group: 'root',
    is_system: true,
    sudo_member: false,
    home_exists: true,
    home_kind: 'dir',
    home_mode: '0700',
    home_uid: 0,
    home_gid: 0,
    duplicate_name: false,
    duplicate_uid: false,
    uid_zero: true,
  },
  {
    name: 'alice',
    uid: 1000,
    gid: 1000,
    gecos: 'Alice A.',
    home: '/home/alice',
    shell: '/bin/bash',
    groups: ['alice', 'sudo', 'wheel'],
    primary_group: 'alice',
    is_system: false,
    sudo_member: true,
    home_exists: true,
    home_kind: 'dir',
    home_mode: '0750',
    home_uid: 1000,
    home_gid: 1000,
    duplicate_name: false,
    duplicate_uid: false,
    uid_zero: false,
  },
  {
    name: 'bob',
    uid: 1001,
    gid: 1001,
    gecos: 'Bob',
    home: '/home/bob',
    shell: '/bin/sh',
    groups: ['bob', 'users'],
    primary_group: 'bob',
    is_system: false,
    sudo_member: false,
    home_exists: false,
    home_kind: 'missing',
    home_mode: null,
    home_uid: null,
    home_gid: null,
    duplicate_name: false,
    duplicate_uid: false,
    uid_zero: false,
  },
  {
    name: 'nobody',
    uid: 65534,
    gid: 65534,
    gecos: 'nobody',
    home: '/nonexistent',
    shell: '/usr/sbin/nologin',
    groups: [],
    primary_group: null,
    is_system: true,
    sudo_member: false,
    home_exists: null,
    home_kind: 'unknown',
    home_mode: null,
    home_uid: null,
    home_gid: null,
    duplicate_name: false,
    duplicate_uid: false,
    uid_zero: false,
  },
]

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function listResponse(items: unknown[] = ALL, note?: string) {
  return {
    items: clone(items),
    returned: items.length,
    summary: {
      total: items.length,
      human: 2,
      system: 2,
      sudo: 1,
      duplicate_names: 0,
      duplicate_uids: 0,
      uid_zero: 1,
      skipped_lines: 0,
      skipped_nis_lines: 0,
    },
    ...(note ? { note } : {}),
  }
}

function makeApi(handlers: Record<string, Handler>) {
  const calls: Call[] = []
  function invoke(call: Call) {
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
  const record = (method: Method, path: string, query?: Record<string, unknown>, body?: unknown) => {
    const call: Call = { method, path, query, body }
    calls.push(call)
    return invoke(call)
  }
  const api = {
    get: (path: string, options: { query?: Record<string, unknown> } = {}) =>
      record('GET', path, options.query),
    post: (path: string, body?: unknown) => record('POST', path, undefined, body),
    put: (path: string, body?: unknown) => record('PUT', path, undefined, body),
    del: (path: string, body?: unknown) => record('DELETE', path, undefined, body),
    patch: (path: string, body?: unknown) => record('PATCH', path, undefined, body),
  }
  return { api: api as unknown as Api, calls }
}

function setup(overrides: Record<string, Handler> = {}) {
  const fake = makeApi({ 'GET /users': () => listResponse(), ...overrides })
  env.services = { status: 'authed', api: fake.api }
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  })
  function renderPage() {
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={['/users']}>
          <UsersPage />
        </MemoryRouter>
      </QueryClientProvider>,
    )
  }
  return { ...fake, renderPage, client }
}

function callsTo(calls: Call[], method: Method, path: string) {
  return calls.filter((call) => call.method === method && call.path === path)
}

/** 表格数据行：跳过表头行（<960 时表头隐藏，但仍在 DOM 里）。 */
function dataRows(list: HTMLElement) {
  return within(list)
    .getAllByRole('row')
    .filter((row) => within(row).queryAllByRole('columnheader').length === 0)
}

function rowTexts(list: HTMLElement) {
  return dataRows(list).map((row) => row.textContent ?? '')
}

async function flush() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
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
  env.services = null
})

afterEach(() => {
  vi.useRealTimers()
})

describe('用户列表', () => {
  it('渲染用户名/UID/GID/主组/shell/home/组/类型/sudo 标记，默认无查询参数且只有 GET', async () => {
    const fake = setup()
    fake.renderPage()

    const list = await screen.findByRole('table', { name: '用户列表' })
    expect(within(list).getAllByText('root').length).toBeGreaterThanOrEqual(1)
    expect(within(list).getByText('alice')).toBeInTheDocument()
    expect(within(list).getByText('bob')).toBeInTheDocument()
    expect(within(list).getByText('nobody')).toBeInTheDocument()

    expect(within(list).getAllByText('UID 0').length).toBeGreaterThanOrEqual(1)
    expect(within(list).getByText('UID 1000 · GID 1000')).toBeInTheDocument()
    expect(within(list).getByText('UID 1001 · GID 1001')).toBeInTheDocument()
    expect(within(list).getAllByText('/bin/bash').length).toBeGreaterThanOrEqual(1)
    expect(within(list).getByText('/home/alice')).toBeInTheDocument()
    expect(within(list).getByText('alice, sudo, wheel')).toBeInTheDocument()

    expect(within(list).getAllByText('人类')).toHaveLength(2)
    expect(within(list).getAllByText('系统')).toHaveLength(2)
    expect(within(list).getByText('sudo/wheel')).toBeInTheDocument()
    // UID 0 同时出现在标记里；root 的 UID/GID 在同一行。
    expect(within(list).getAllByText('UID 0').length).toBeGreaterThanOrEqual(1)
    expect(within(list).getByText('UID 0 · GID 0')).toBeInTheDocument()
    expect(within(list).getByTitle('不存在')).toBeInTheDocument()
    expect(within(list).getByTitle('未知（无权限或读取失败）')).toBeInTheDocument()
    // 家目录是「目录」时不再重复状态徽标，细节在抽屉里。
    expect(within(list).queryByText('目录')).toBeNull()

    expect(screen.getByText(/共 4 个账户/)).toBeInTheDocument()
    expect(screen.getByText(/系统 2 · 人类 2 · sudo\/wheel 1/)).toBeInTheDocument()
    expect(screen.getByText('只读：不提供创建、删除、改密或改 sudoers')).toBeInTheDocument()
    expect(screen.getAllByText(/每 30 秒自动刷新/).length).toBeGreaterThan(0)

    const call = callsTo(fake.calls, 'GET', '/users')[0]
    expect(call.query).toBeUndefined()
    expect(fake.calls.every((item) => item.method === 'GET')).toBe(true)
    expect(fake.calls.every((item) => item.path === '/users')).toBe(true)
  })

  it('显示后端附注（重复 UID / 跳过行）而不是隐藏', async () => {
    const fake = setup({
      'GET /users': () => listResponse(ALL, '发现 1 个重复 UID；已跳过 2 行 NIS 记录'),
    })
    fake.renderPage()
    expect(await screen.findByText(/账户附注：发现 1 个重复 UID；已跳过 2 行 NIS 记录/)).toBeInTheDocument()
  })
})

describe('搜索、过滤与排序', () => {
  it('过滤：人类 / 系统 / sudo 只看匹配项', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '用户列表' })

    await user.selectOptions(screen.getByLabelText('过滤用户'), 'human')
    await waitFor(() => expect(dataRows(list)).toHaveLength(2))
    expect(within(list).getByText('alice')).toBeInTheDocument()
    expect(within(list).getByText('bob')).toBeInTheDocument()
    expect(within(list).queryByText('root')).toBeNull()
    expect(screen.getByText(/当前显示 2 个/)).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤用户'), 'system')
    await waitFor(() => expect(dataRows(list)).toHaveLength(2))
    expect(within(list).getAllByText('root').length).toBeGreaterThanOrEqual(1)
    expect(within(list).getByText('nobody')).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤用户'), 'sudo')
    await waitFor(() => expect(dataRows(list)).toHaveLength(1))
    expect(within(list).getByText('alice')).toBeInTheDocument()

    await user.selectOptions(screen.getByLabelText('过滤用户'), 'all')
    await waitFor(() => expect(dataRows(list)).toHaveLength(4))
    expect(callsTo(fake.calls, 'GET', '/users')).toHaveLength(1)
  })

  it('搜索用户名 / GECOS / 组 / UID，大小写不敏感', async () => {
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '用户列表' })

    fireEvent.change(screen.getByLabelText('搜索用户'), { target: { value: 'ALICE A.' } })
    await waitFor(() => expect(dataRows(list)).toHaveLength(1))
    expect(within(list).getByText('alice')).toBeInTheDocument()

    fireEvent.change(screen.getByLabelText('搜索用户'), { target: { value: 'wheel' } })
    await waitFor(() => expect(dataRows(list)).toHaveLength(1))
    expect(within(list).getByText('alice')).toBeInTheDocument()

    fireEvent.change(screen.getByLabelText('搜索用户'), { target: { value: '65534' } })
    await waitFor(() => expect(dataRows(list)).toHaveLength(1))
    expect(within(list).getByText('nobody')).toBeInTheDocument()

    fireEvent.change(screen.getByLabelText('搜索用户'), { target: { value: 'no-such-user' } })
    expect(await screen.findByText('没有匹配的用户')).toBeInTheDocument()
    expect(screen.queryByRole('table', { name: '用户列表' })).toBeNull()
    expect(screen.queryByText('用户列表加载失败')).toBeNull()
  })

  it('排序：用户名 / UID / GID 升序，未知排最后', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '用户列表' })

    expect(rowTexts(list)[0]).toContain('alice')
    expect(rowTexts(list)[1]).toContain('bob')
    expect(rowTexts(list)[2]).toContain('nobody')
    expect(rowTexts(list)[3]).toContain('root')

    await user.selectOptions(screen.getByLabelText('排序方式'), 'uid')
    await waitFor(() => {
      const rows = rowTexts(list)
      expect(rows[0]).toContain('UID 0 · GID 0')
      expect(rows[1]).toContain('UID 1000 · GID 1000')
      expect(rows[2]).toContain('UID 1001 · GID 1001')
      expect(rows[3]).toContain('UID 65534 · GID 65534')
    })

    await user.selectOptions(screen.getByLabelText('排序方式'), 'gid')
    await waitFor(() => expect(rowTexts(list)[0]).toContain('GID 0'))
    expect(callsTo(fake.calls, 'GET', '/users')).toHaveLength(1)
  })

  it('接口返回空列表时显示空态，不伪造账户', async () => {
    const fake = setup({
      'GET /users': () => ({ items: [], returned: 0, summary: { total: 0, human: 0, system: 0, sudo: 0 } }),
    })
    fake.renderPage()
    expect(await screen.findByText('没有可显示的用户')).toBeInTheDocument()
    expect(screen.queryByRole('table', { name: '用户列表' })).toBeNull()
    expect(screen.queryByText('用户列表加载失败')).toBeNull()
  })
})

describe('错误与轮询', () => {
  it('首次加载失败显示错误卡片，重试成功后恢复', async () => {
    let attempts = 0
    const fake = setup({
      'GET /users': () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError({
            kind: 'http',
            status: 502,
            message: '读取系统账户信息失败',
            hint: '详情已记入面板日志',
          })
        }
        return listResponse()
      },
    })
    fake.renderPage()

    expect(await screen.findByText('用户列表加载失败')).toBeInTheDocument()
    expect(screen.getByText(/读取系统账户信息失败/)).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('alice')).toBeInTheDocument()
    expect(attempts).toBe(2)
  })

  it('刷新失败保留旧数据并给出警告', async () => {
    let fail = false
    const fake = setup({
      'GET /users': () => {
        if (fail) {
          throw new ApiError({ kind: 'http', status: 502, message: '读取系统账户信息失败' })
        }
        return listResponse()
      },
    })
    fake.renderPage()
    expect(await screen.findByText('alice')).toBeInTheDocument()

    fail = true
    await userEvent.setup().click(screen.getByRole('button', { name: '刷新用户列表' }))
    expect(await screen.findByText(/刷新失败，显示的是上次读取的结果/)).toBeInTheDocument()
    expect(screen.getByText('alice')).toBeInTheDocument()
  })

  it('可见时每 30 秒重新取一次', async () => {
    vi.useFakeTimers()
    const fake = setup()
    fake.renderPage()
    await flush()
    expect(callsTo(fake.calls, 'GET', '/users')).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_999)
    })
    expect(callsTo(fake.calls, 'GET', '/users')).toHaveLength(1)

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(callsTo(fake.calls, 'GET', '/users').length).toBeGreaterThanOrEqual(2)
  })
})

describe('详情抽屉', () => {
  const DETAIL = {
    ...clone(ALL[1]),
    // 后端不会返回这些字段；即使 mock 里混入，页面也不能显示。
    password: 'SECRET-PASSWORD',
    shadow: 'SECRET-SHADOW',
    authorized_keys: 'SECRET-KEY',
  }

  it('点开详情只发 GET /users/{name}，显示只读字段与组，不显示口令/密钥', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /users/alice': () => ({
        item: DETAIL,
        summary: { total: 4, human: 2, system: 2, sudo: 1 },
      }),
    })
    fake.renderPage()
    await screen.findByRole('table', { name: '用户列表' })

    await user.click(screen.getByRole('button', { name: '查看用户 alice 详情' }))
    const drawer = await screen.findByRole('dialog', { name: /alice/ })

    expect(within(drawer).getByText('用户详情（只读）')).toBeInTheDocument()
    expect(within(drawer).getByText('UID')).toBeInTheDocument()
    expect(within(drawer).getAllByText('1000').length).toBeGreaterThanOrEqual(1)
    expect(within(drawer).getByText('Alice A.')).toBeInTheDocument()
    expect(within(drawer).getByText('/home/alice')).toBeInTheDocument()
    expect(within(drawer).getByText('家目录状态')).toBeInTheDocument()
    expect(within(drawer).getByText('目录')).toBeInTheDocument()
    expect(within(drawer).getAllByText('sudo/wheel').length).toBeGreaterThanOrEqual(1)
    expect(within(drawer).getByText(/只表示组成员，不代表完整 sudo 权限/)).toBeInTheDocument()

    const groupList = within(drawer).getByLabelText('所属组列表')
    expect(within(groupList).getByText('sudo')).toBeInTheDocument()
    expect(within(groupList).getByText('wheel')).toBeInTheDocument()
    expect(within(groupList).getByText('alice')).toBeInTheDocument()

    expect(callsTo(fake.calls, 'GET', '/users/alice')).toHaveLength(1)
    expect(document.body.textContent).not.toContain('SECRET-PASSWORD')
    expect(document.body.textContent).not.toContain('SECRET-SHADOW')
    expect(document.body.textContent).not.toContain('SECRET-KEY')
    expect(fake.calls.every((call) => call.method === 'GET')).toBe(true)
  })

  it('详情加载失败时保留列表数据并给出警告', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /users/alice': () => {
        throw new ApiError({ kind: 'http', status: 502, message: '读取系统账户信息失败' })
      },
    })
    fake.renderPage()
    await screen.findByRole('table', { name: '用户列表' })

    await user.click(screen.getByRole('button', { name: '查看用户 alice 详情' }))
    expect(await screen.findByText('详情刷新失败，显示的是列表中的数据')).toBeInTheDocument()
    expect(screen.getByText(/读取系统账户信息失败/)).toBeInTheDocument()
    expect(screen.getAllByText('alice').length).toBeGreaterThan(0)
  })

  it('关闭抽屉后不再显示详情', async () => {
    const user = userEvent.setup()
    const fake = setup({
      'GET /users/alice': () => ({ item: clone(ALL[1]) }),
    })
    fake.renderPage()
    await screen.findByRole('table', { name: '用户列表' })
    await user.click(screen.getByRole('button', { name: '查看用户 alice 详情' }))
    const drawer = await screen.findByRole('dialog')
    expect(within(drawer).getByRole('heading', { name: '所属组' })).toBeInTheDocument()
    await user.click(within(drawer).getByRole('button', { name: '关闭' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })
})

describe('只读边界与 375 版式', () => {
  it('没有创建/删除/改密/改 sudoers 按钮，刷新也只发 GET', async () => {
    const user = userEvent.setup()
    const fake = setup()
    fake.renderPage()
    await screen.findByRole('table', { name: '用户列表' })

    const forbidden = /创建用户|删除用户|修改密码|改密|改口令|useradd|usermod|userdel|chpasswd|sudoers/i
    for (const button of screen.getAllByRole('button')) {
      expect(button.textContent ?? '').not.toMatch(forbidden)
      expect(button.getAttribute('aria-label') ?? '').not.toMatch(forbidden)
    }

    await user.click(screen.getByRole('button', { name: '刷新用户列表' }))
    await waitFor(() => expect(callsTo(fake.calls, 'GET', '/users').length).toBeGreaterThanOrEqual(2))
    expect(fake.calls.every((call) => call.method === 'GET')).toBe(true)
    expect(
      fake.calls.every((call) => call.path === '/users' || call.path.startsWith('/users/')),
    ).toBe(true)
  })

  it('用户名 / GECOS / 组 / shell / home 里的 HTML 按文本渲染（XSS 入口为零）', async () => {
    const payload = '<img src=x onerror=alert(1)>'
    const fake = setup({
      'GET /users': () =>
        listResponse([
          {
            ...clone(ALL[1]),
            name: payload,
            gecos: payload,
            shell: payload,
            home: payload,
            groups: [payload],
          },
        ]),
    })
    fake.renderPage()

    const matches = await screen.findAllByText(payload)
    expect(matches.length).toBeGreaterThanOrEqual(2)
    expect(document.body.textContent).toContain(payload)
    expect(document.body.textContent).toContain('shell')
    expect(document.querySelector('img')).toBeNull()
    expect(document.querySelector('script')).toBeNull()
  })

  it('375：行是三行卡片网格，用户名/UID/GID/shell 可断行，家目录隐藏，工具行可换行', async () => {
    const fake = setup()
    fake.renderPage()
    const list = await screen.findByRole('table', { name: '用户列表' })

    const name = within(list).getByText('alice')
    expect(name.className).toContain('max-[959px]:col-start-1')
    expect(name.className).toContain('max-[959px]:break-all')

    const row = name.closest('tr')
    expect(row).not.toBeNull()
    expect(row?.className).toContain('max-[959px]:grid')
    expect(row?.className).toContain('max-[959px]:rounded-lg')
    // 390 卡片压到 ≤90：p-2 / gap-y-0.5。
    expect(row?.className).toContain('max-[959px]:p-2')
    expect(row?.className).not.toContain('max-[959px]:p-2.5')
    expect(row?.className).toContain('max-[959px]:gap-y-0.5')
    expect(row?.className).not.toContain('max-[959px]:gap-y-1')

    const uid = within(list).getByText('UID 1000 · GID 1000')
    expect(uid.className).toContain('max-[959px]:col-span-2')
    expect(uid.className).toContain('max-[959px]:row-start-2')
    expect(uid.className).toContain('whitespace-normal')
    expect(uid.className).toContain('break-words')
    expect(uid.className).not.toContain('whitespace-nowrap')

    // 桌面用户名与 UID/GID 同一行，空间不足时换行而不裁数字；窄屏用 contents 拆成网格项。
    const userWrap = name.parentElement
    expect(userWrap?.className).toContain('flex-wrap')
    expect(userWrap?.className).toContain('max-[959px]:contents')
    expect(uid.parentElement).toBe(userWrap)

    const typeBadge = within(list).getAllByText('人类')[0]
    const typeCell = typeBadge.closest('td')
    expect(typeCell?.className).toContain('max-[959px]:col-start-2')
    expect(typeCell?.className).toContain('max-[959px]:row-start-1')

    const shell = within(list).getAllByText('/bin/bash')[0]
    expect(shell.className).toContain('max-[959px]:break-all')

    const home = within(list).getByText('/home/alice')
    expect(home.closest('td')?.className).toContain('max-[959px]:hidden')

    const groups = within(list).getByText('alice, sudo, wheel')
    expect(groups.closest('td')?.className).toContain('max-[959px]:hidden')

    const header = screen.getByRole('heading', { name: '用户' }).closest('header')
    expect(header?.className).toContain('flex-col')
    expect(header?.querySelector('.flex-wrap')).not.toBeNull()

    const toolbar = screen.getByLabelText('搜索用户').closest('[data-slot="list-toolbar-row"]') as HTMLElement
    expect(toolbar).not.toBeNull()
    expect(toolbar.className).toContain('flex-wrap')

    // 窄屏不设置最小宽度，靠截断/换行收敛，不产生横向滚动。
    expect(list.className).not.toContain('min-w-[')
  })
})
