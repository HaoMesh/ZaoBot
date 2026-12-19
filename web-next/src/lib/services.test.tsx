/* 会话服务（D1）：boot、401 过期、登录/TOTP challenge、must_change、退出、改密。
 * 用真实 ServicesProvider + 注入的 fetch 假实现，不 mock 被测模块。 */

import { act, fireEvent, renderHook, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import type { ReactNode } from 'react'
import { useReauth } from '@/components/reauth-dialog'
import { ApiError } from './api'
import { ServicesProvider, useServices } from './services'

const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }))
vi.mock('@/lib/toast', () => ({ toast, Toaster: () => null }))

interface RouteReply {
  status?: number
  body?: unknown
  raw?: string
  failure?: Error
}

type Reply = RouteReply | ((init: RequestInit | undefined) => RouteReply)

function response(reply: RouteReply): Response {
  if (reply.failure) throw reply.failure
  const body = reply.raw !== undefined ? reply.raw : reply.body === undefined ? '' : JSON.stringify(reply.body)
  return new Response(body, {
    status: reply.status ?? 200,
    headers: body ? { 'content-type': 'application/json' } : undefined,
  })
}

function stubFetch(routes: Record<string, Reply>) {
  const calls: Array<{ url: string; init?: RequestInit }> = []
  const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input)
    calls.push({ url, init })
    const reply = routes[url]
    if (reply === undefined) throw new Error('unexpected fetch: ' + url)
    return response(typeof reply === 'function' ? reply(init) : reply)
  })
  globalThis.fetch = fetchImpl as unknown as typeof fetch
  return { fetchImpl, calls }
}

function bodyOf(call: { init?: RequestInit }): unknown {
  return call.init?.body ? JSON.parse(String(call.init.body)) : undefined
}

/* 真实 useReauth + 注入 prop，覆盖 App 里的真实接线（Provider 全局弹框）。 */
function ReauthWrapper({ children }: { children: ReactNode }) {
  const reauth = useReauth()
  return <ServicesProvider reauth={reauth}>{children}</ServicesProvider>
}

function renderServices() {
  return renderHook(() => useServices(), { wrapper: ReauthWrapper })
}

function renderServicesWithoutReauth() {
  return renderHook(() => useServices(), {
    wrapper: ({ children }) => <ServicesProvider>{children}</ServicesProvider>,
  })
}

const USER = { id: 7, username: 'admin', must_change_password: true }

describe('会话服务（D1）', () => {
  it('boot 成功：/auth/me 的 user_id 归一成 id，保留 must_change_password', async () => {
    stubFetch({
      '/api/auth/me': { body: { user: { user_id: 7, username: 'admin', must_change_password: true } } },
    })
    const { result } = renderServices()

    await waitFor(() => expect(result.current.status).toBe('authed'))
    expect(result.current.user).toEqual({ id: 7, username: 'admin', mustChangePassword: true })
    expect(result.current.expired).toBe(false)
    expect(result.current.error).toBeNull()
  })

  it('boot 的 401 是「没登录」：anon、不留错误、不是过期', async () => {
    stubFetch({ '/api/auth/me': { status: 401, body: { error: '未登录' } } })
    const { result } = renderServices()

    await waitFor(() => expect(result.current.status).toBe('anon'))
    expect(result.current.expired).toBe(false)
    expect(result.current.error).toBeNull()
  })

  it('boot 的网络错误留在状态里给登录页显示，5xx 同样不当作没登录', async () => {
    stubFetch({ '/api/auth/me': { failure: new TypeError('Failed to fetch') } })
    const first = renderServices()
    await waitFor(() => expect(first.result.current.status).toBe('anon'), { timeout: 4000 })
    expect(first.result.current.error).toBeInstanceOf(ApiError)
    expect((first.result.current.error as ApiError).kind).toBe('network')

    first.unmount()
    stubFetch({ '/api/auth/me': { status: 500, body: { error: '内部错误', hint: '稍后再试' } } })
    const second = renderServices()
    await waitFor(() => expect(second.result.current.status).toBe('anon'))
    expect((second.result.current.error as ApiError).status).toBe(500)
    expect((second.result.current.error as ApiError).display).toContain('稍后再试')
  })

  it('boot 重试会清掉旧错误并恢复 authed', async () => {
    let fail = true
    stubFetch({
      '/api/auth/me': () => (fail ? { failure: new TypeError('Failed to fetch') } : { body: { user: USER } }),
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('anon'), { timeout: 4000 })
    expect(result.current.error).not.toBeNull()

    fail = false
    await act(async () => {
      await result.current.boot()
    })
    expect(result.current.status).toBe('authed')
    expect(result.current.error).toBeNull()
  })

  it('登录：trim 用户名、/auth/login 带 auth:false 与 15 秒超时、归一 id 形状', async () => {
    const { calls } = stubFetch({
      '/api/auth/me': { status: 401, body: { error: '未登录' } },
      '/api/auth/login': { body: { user: { id: 9, username: 'root', must_change_password: false } } },
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('anon'))

    let user: unknown
    await act(async () => {
      user = await result.current.login('  root  ', 'pw')
    })
    expect(user).toEqual({ id: 9, username: 'root', mustChangePassword: false })
    expect(result.current.status).toBe('authed')
    const loginCall = calls.find((call) => call.url === '/api/auth/login')!
    expect(loginCall.init?.method).toBe('POST')
    expect(bodyOf(loginCall)).toEqual({ username: 'root', password: 'pw' })
    expect(loginCall.init?.credentials).toBe('same-origin')
    expect(loginCall.init?.signal).toBeDefined()
    // 登录失败/成功都不应走 onUnauthorized：auth:false 的 401 不算过期。
    expect(result.current.expired).toBe(false)
  })

  it('登录返回 totp_required：保留 challenge 但不进入 authed', async () => {
    const { calls } = stubFetch({
      '/api/auth/me': { status: 401, body: { error: '未登录' } },
      '/api/auth/login': { body: { totp_required: true, challenge: 'ch-123' } },
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('anon'))

    let step: unknown
    await act(async () => {
      step = await result.current.login('admin', 'pw')
    })
    expect(step).toEqual({ totpRequired: true, challenge: 'ch-123' })
    expect(result.current.status).toBe('anon')
    expect(result.current.user).toBeNull()
    expect(calls.filter((call) => call.url === '/api/auth/login')).toHaveLength(1)
  })

  it('TOTP：challenge 与验证码一起 POST /auth/login/totp，成功进入 authed', async () => {
    const { calls } = stubFetch({
      '/api/auth/me': { status: 401, body: { error: '未登录' } },
      '/api/auth/login/totp': { body: { user: USER } },
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('anon'))

    await act(async () => {
      await result.current.loginTotp('ch-123', '123456')
    })
    expect(result.current.status).toBe('authed')
    expect(result.current.user?.mustChangePassword).toBe(true)
    const call = calls.find((item) => item.url === '/api/auth/login/totp')!
    expect(bodyOf(call)).toEqual({ challenge: 'ch-123', code: '123456' })
    expect(call.init?.method).toBe('POST')
  })

  it('登录响应缺 user：抛中文错误且不进入 authed', async () => {
    stubFetch({
      '/api/auth/me': { status: 401, body: { error: '未登录' } },
      '/api/auth/login': { body: { ok: true } },
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('anon'))

    await act(async () => {
      await expect(result.current.login('admin', 'pw')).rejects.toThrow('登录响应缺少用户信息')
    })
    expect(result.current.status).toBe('anon')
    expect(result.current.expired).toBe(false)
  })

  it('已登录后任意请求 401：会话置为过期并回到 anon', async () => {
    stubFetch({
      '/api/auth/me': { body: { user: USER } },
      '/api/system/info': { status: 401, body: { error: '未登录或会话已过期' } },
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('authed'))

    await act(async () => {
      await expect(result.current.api.get('/system/info')).rejects.toBeInstanceOf(ApiError)
    })
    expect(result.current.status).toBe('anon')
    expect(result.current.expired).toBe(true)
    expect(result.current.user).toBeNull()
  })

  it('未登录时的 401 不把 expired 置真（onUnauthorized 只对 authed 生效）', async () => {
    stubFetch({
      '/api/auth/me': { status: 401, body: { error: '未登录' } },
      '/api/system/info': { status: 401, body: { error: '未登录' } },
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('anon'))

    await act(async () => {
      await expect(result.current.api.get('/system/info')).rejects.toBeInstanceOf(ApiError)
    })
    expect(result.current.status).toBe('anon')
    expect(result.current.expired).toBe(false)
  })

  it('退出登录：POST /auth/logout 后回到 anon，清掉用户与过期标记', async () => {
    const { calls } = stubFetch({
      '/api/auth/me': { body: { user: USER } },
      '/api/auth/logout': { body: { ok: true } },
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('authed'))

    await act(async () => {
      await result.current.logout()
    })
    expect(result.current.status).toBe('anon')
    expect(result.current.user).toBeNull()
    expect(result.current.expired).toBe(false)
    expect(calls.some((call) => call.url === '/api/auth/logout' && call.init?.method === 'POST')).toBe(true)
  })

  it('退出接口失败也照样回到 anon（网络问题不该拦住退出）', async () => {
    stubFetch({
      '/api/auth/me': { body: { user: USER } },
      '/api/auth/logout': { failure: new TypeError('Failed to fetch') },
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('authed'))

    await act(async () => {
      await result.current.logout()
    })
    expect(result.current.status).toBe('anon')
    expect(result.current.user).toBeNull()
  })

  it('改密成功：mustChangePassword 清零并 toast；失败则标志不动、不 toast', async () => {
    let reply: RouteReply = { body: { ok: true } }
    const { calls } = stubFetch({
      '/api/auth/me': { body: { user: USER } },
      '/api/auth/password': () => reply,
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('authed'))

    await act(async () => {
      await result.current.changePassword('old-pass', 'new-pass-1')
    })
    expect(result.current.user?.mustChangePassword).toBe(false)
    expect(toast.success).toHaveBeenCalledTimes(1)
    const call = calls.find((item) => item.url === '/api/auth/password')!
    expect(bodyOf(call)).toEqual({ current: 'old-pass', next: 'new-pass-1' })

    toast.success.mockClear()
    reply = { status: 400, body: { error: '新密码太弱', hint: '至少 8 位' } }
    await act(async () => {
      await expect(result.current.changePassword('new-pass-1', 'x')).rejects.toBeInstanceOf(ApiError)
    })
    expect(result.current.user?.mustChangePassword).toBe(false)
    expect(toast.success).not.toHaveBeenCalled()
  })

  it('useServices 在 Provider 外使用会抛错', () => {
    const spy = vi.spyOn(console, 'error').mockImplementation(() => {})
    expect(() => renderHook(() => useServices())).toThrow('useServices 必须在 ServicesProvider 内使用')
    spy.mockRestore()
  })
})

describe('服务入口形状（D1，旧 app-services.test 折算）', () => {
  it('useServices 暴露 api / runs / reauth / login / loginTotp / logout / changePassword / boot 与会话状态', async () => {
    stubFetch({ '/api/auth/me': { status: 401, body: { error: '未登录' } } })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('anon'))
    for (const key of ['api', 'runs', 'reauth', 'login', 'loginTotp', 'logout', 'changePassword', 'boot']) {
      expect(typeof (result.current as unknown as Record<string, unknown>)[key]).not.toBe('undefined')
    }
    expect(typeof result.current.reauth.ask).toBe('function')
    expect(result.current.user).toBeNull()
    expect(result.current.expired).toBe(false)
    expect(result.current.error).toBeNull()
  })

  it('未注入密码框时仍可用：reauth.ask 按取消返回 null，不渲染对话框', async () => {
    stubFetch({ '/api/auth/me': { status: 401, body: { error: '未登录' } } })
    const { result } = renderServicesWithoutReauth()
    await waitFor(() => expect(result.current.status).toBe('anon'))
    await expect(result.current.reauth.ask({ title: 'x' })).resolves.toBeNull()
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('中央兜底：400 reauth_required 弹出全局密码框，带密码重试', async () => {
    let attempts = 0
    const { calls } = stubFetch({
      '/api/auth/me': { body: { user: USER } },
      '/api/playbooks/waf_disable/run': () => {
        attempts += 1
        if (attempts === 1) {
          return { status: 400, body: { error: '该操作需要输入当前密码', code: 'reauth_required' } }
        }
        return { body: { run: { status: 'ok' } } }
      },
    })
    const { result } = renderServices()
    await waitFor(() => expect(result.current.status).toBe('authed'))

    let pending: Promise<unknown> = Promise.resolve()
    act(() => {
      pending = result.current.runs.execute('waf_disable')
    })
    const dialog = await screen.findByRole('dialog', { name: '需要当前密码' })
    const password = within(dialog).getByLabelText('当前密码') as HTMLInputElement
    expect(password.type).toBe('password')
    fireEvent.change(password, { target: { value: 'SENTINEL-SERVICES-PW' } })
    await act(async () => {
      fireEvent.click(within(dialog).getByRole('button', { name: '继续执行' }))
      await pending
    })

    const runCalls = calls.filter((call) => call.url === '/api/playbooks/waf_disable/run')
    expect(runCalls).toHaveLength(2)
    expect(bodyOf(runCalls[0])).toEqual({ params: {}, dry_run: false })
    expect(bodyOf(runCalls[1])).toEqual({ params: {}, dry_run: false, password: 'SENTINEL-SERVICES-PW' })
    expect(calls.some((call) => call.url.includes('SENTINEL-SERVICES-PW'))).toBe(false)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })
})
