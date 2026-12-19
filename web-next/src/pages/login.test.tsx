/* 登录页（D1）：密码步、TOTP challenge 步、恢复码、过期/启动错误、版本号。
 * useServices 被替换成受控假实现；真正的会话状态机在 lib/services.test.tsx。 */

import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'

const env = vi.hoisted(() => ({
  services: null as unknown,
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))

import { LoginPage } from './login'

interface ServicesStub {
  status: 'unknown' | 'anon' | 'authed'
  user: unknown
  expired: boolean
  error: Error | null
  api: { get: ReturnType<typeof vi.fn> }
  login: ReturnType<typeof vi.fn>
  loginTotp: ReturnType<typeof vi.fn>
  logout: ReturnType<typeof vi.fn>
  changePassword: ReturnType<typeof vi.fn>
  boot: ReturnType<typeof vi.fn>
}

function setup(overrides: Partial<ServicesStub> = {}) {
  const services: ServicesStub = {
    status: 'anon',
    user: null,
    expired: false,
    error: null,
    api: { get: vi.fn(() => Promise.resolve({ version: '0.11.0' })) },
    login: vi.fn(() => Promise.resolve({ id: 1, username: 'admin', mustChangePassword: false })),
    loginTotp: vi.fn(() => Promise.resolve({ id: 1, username: 'admin', mustChangePassword: false })),
    logout: vi.fn(() => Promise.resolve()),
    changePassword: vi.fn(() => Promise.resolve()),
    boot: vi.fn(() => Promise.resolve()),
    ...overrides,
  }
  env.services = services
  const view = render(<LoginPage />)
  return { services, ...view }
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

describe('登录页 · 密码步', () => {
  it('加载后焦点在用户名框，autocomplete 正确，并显示 /health 的版本号', async () => {
    setup()

    expect(screen.getByLabelText('用户名')).toHaveFocus()
    expect(screen.getByLabelText('用户名')).toHaveAttribute('autocomplete', 'username')
    expect(screen.getByLabelText('密码')).toHaveAttribute('autocomplete', 'current-password')
    expect(await screen.findByText('ZaoBot v0.11.0')).toBeInTheDocument()
    expect(env.services).not.toBeNull()
  })

  it('用户名与密码为空时不发请求，就地提示并聚焦对应输入框', async () => {
    const user = userEvent.setup()
    const { services } = setup()

    await user.click(screen.getByRole('button', { name: '登录' }))
    expect(screen.getByRole('alert')).toHaveTextContent('请输入用户名')
    expect(screen.getByLabelText('用户名')).toHaveFocus()

    await user.type(screen.getByLabelText('用户名'), 'admin')
    await user.click(screen.getByRole('button', { name: '登录' }))
    expect(screen.getByRole('alert')).toHaveTextContent('请输入密码')
    expect(screen.getByLabelText('密码')).toHaveFocus()
    expect(services.login).not.toHaveBeenCalled()
  })

  it('登录失败显示 ApiError.display（含 hint），清空密码、保留用户名并聚焦密码框', async () => {
    const user = userEvent.setup()
    const error = new ApiError({ kind: 'http', status: 401, message: '用户名或密码错误', hint: '再试一次' })
    const { services } = setup()
    services.login.mockRejectedValue(error)

    await user.type(screen.getByLabelText('用户名'), 'admin')
    await user.type(screen.getByLabelText('密码'), 'bad-pass')
    await user.click(screen.getByRole('button', { name: '登录' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('用户名或密码错误（再试一次）')
    expect(screen.getByLabelText('用户名')).toHaveValue('admin')
    expect(screen.getByLabelText('密码')).toHaveValue('')
    expect(screen.getByLabelText('密码')).toHaveFocus()
    expect(services.login).toHaveBeenCalledWith('admin', 'bad-pass')
  })

  it('429 的文案原样显示，网络错误也显示原文而不是白屏', async () => {
    const user = userEvent.setup()
    const { services } = setup()
    services.login.mockRejectedValueOnce(new ApiError({ kind: 'http', status: 429, message: '请求过于频繁', hint: '稍后再试' }))

    await user.type(screen.getByLabelText('用户名'), 'admin')
    await user.type(screen.getByLabelText('密码'), 'pw')
    await user.click(screen.getByRole('button', { name: '登录' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('请求过于频繁（稍后再试）')

    services.login.mockRejectedValueOnce(new TypeError('Failed to fetch'))
    await user.type(screen.getByLabelText('密码'), 'pw')
    await user.click(screen.getByRole('button', { name: '登录' }))
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('Failed to fetch'))
  })

  it('提交中按钮禁用为「登录中…」，第二次点击不会发第二个请求', async () => {
    const user = userEvent.setup()
    const gate = deferred<unknown>()
    const { services } = setup()
    services.login.mockReturnValue(gate.promise)

    await user.type(screen.getByLabelText('用户名'), 'admin')
    await user.type(screen.getByLabelText('密码'), 'pw')
    const button = screen.getByRole('button', { name: '登录' })
    await user.click(button)
    expect(screen.getByRole('button', { name: '登录中…' })).toBeDisabled()

    fireEvent.submit(screen.getByRole('button', { name: '登录中…' }).closest('form')!)
    expect(services.login).toHaveBeenCalledTimes(1)

    gate.resolve({ id: 1, username: 'admin', mustChangePassword: false })
    await waitFor(() => expect(screen.getByRole('button', { name: '登录' })).toBeEnabled())
  })

  it('口令框按键检测大写锁定（getModifierState）', async () => {
    setup()
    await userEvent.setup().click(screen.getByLabelText('密码'))
    fireEvent.keyDown(screen.getByLabelText('密码'), { key: 'A', modifierCapsLock: true })
    expect(await screen.findByText('大写锁定已开启')).toBeInTheDocument()
  })

  it('session.expired 时显示会话过期 Banner', () => {
    setup({ expired: true })
    expect(screen.getByText('会话已过期，请重新登录')).toBeInTheDocument()
  })

  it('boot 留下网络错误时显示错误与重试，点重试调用 boot', async () => {
    const user = userEvent.setup()
    const { services } = setup({ error: new ApiError({ kind: 'network', message: '网络连接中断' }) })

    expect(screen.getByText('连不上面板')).toBeInTheDocument()
    expect(screen.getByText('网络连接中断')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '重试' }))
    expect(services.boot).toHaveBeenCalledTimes(1)
  })

  it('/health 取不到时不显示版本号', async () => {
    const get = vi.fn(() => Promise.reject(new ApiError({ kind: 'network', message: '网络连接中断' })))
    setup({ api: { get } })
    await waitFor(() => expect(get).toHaveBeenCalled())
    expect(screen.queryByText(/ZaoBot v/)).toBeNull()
  })
})

describe('登录页 · TOTP 第二步', () => {
  function totpSetup() {
    const gate = deferred<unknown>()
    const context = setup({ login: vi.fn(() => Promise.resolve({ totpRequired: true, challenge: 'ch-abc' })) })
    return { ...context, gate }
  }

  async function enterTotp() {
    const user = userEvent.setup()
    await user.type(screen.getByLabelText('用户名'), 'admin')
    await user.type(screen.getByLabelText('密码'), 'pw')
    await user.click(screen.getByRole('button', { name: '登录' }))
    await screen.findByLabelText('验证码')
    return user
  }

  it('totp_required 时原地切到验证码视图，challenge 不出现在 URL，验证码框获得焦点', async () => {
    totpSetup()
    await enterTotp()

    expect(screen.getByText(/密码已验证/)).toBeInTheDocument()
    expect(screen.getByLabelText('验证码')).toHaveFocus()
    expect(window.location.hash).toBe('')
    expect(window.location.search).toBe('')
    expect(screen.queryByText('ch-abc')).toBeNull()
  })

  it('提交把保留的 challenge 与验证码一起发出，成功后由服务层切到 authed', async () => {
    const { services } = totpSetup()
    const user = await enterTotp()

    await user.type(screen.getByLabelText('验证码'), '123456')
    await user.click(screen.getByRole('button', { name: '验证' }))
    expect(services.loginTotp).toHaveBeenCalledWith('ch-abc', '123456')
  })

  it('验证码里的空格提交前去掉；恢复码去连字符并转大写', async () => {
    const { services } = totpSetup()
    const user = await enterTotp()

    await user.type(screen.getByLabelText('验证码'), '123 456')
    await user.click(screen.getByRole('button', { name: '验证' }))
    expect(services.loginTotp).toHaveBeenLastCalledWith('ch-abc', '123456')

    services.loginTotp.mockClear()
    await user.clear(screen.getByLabelText('验证码'))
    await user.type(screen.getByLabelText('验证码'), 'abcd-efgh-ij')
    await user.click(screen.getByRole('button', { name: '验证' }))
    expect(services.loginTotp).toHaveBeenLastCalledWith('ch-abc', 'ABCDEFGHIJ')
  })

  it('格式不对就地提示，不发请求', async () => {
    const { services } = totpSetup()
    const user = await enterTotp()

    await user.type(screen.getByLabelText('验证码'), '123')
    await user.click(screen.getByRole('button', { name: '验证' }))
    expect(screen.getByRole('alert')).toHaveTextContent('验证码应为 6 位数字，或 10 位恢复码')
    expect(services.loginTotp).not.toHaveBeenCalled()
    expect(screen.getByLabelText('验证码')).toHaveFocus()
  })

  it('空验证码就地提示', async () => {
    const { services } = totpSetup()
    const user = await enterTotp()

    await user.click(screen.getByRole('button', { name: '验证' }))
    expect(screen.getByRole('alert')).toHaveTextContent('请输入验证码')
    expect(services.loginTotp).not.toHaveBeenCalled()
  })

  it('后端失败显示原文（含 hint），保留输入并可重试', async () => {
    const { services } = totpSetup()
    const user = await enterTotp()
    services.loginTotp.mockRejectedValueOnce(
      new ApiError({ kind: 'http', status: 401, message: '验证码错误', hint: '请重新输入' }),
    )

    await user.type(screen.getByLabelText('验证码'), '123456')
    await user.click(screen.getByRole('button', { name: '验证' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('验证码错误（请重新输入）')
    expect(screen.getByLabelText('验证码')).toHaveValue('123456')

    await user.click(screen.getByRole('button', { name: '验证' }))
    expect(services.loginTotp).toHaveBeenCalledTimes(2)
  })

  it('Enter 直接提交', async () => {
    const { services } = totpSetup()
    await enterTotp()

    fireEvent.change(screen.getByLabelText('验证码'), { target: { value: '654321' } })
    fireEvent.keyDown(screen.getByLabelText('验证码'), { key: 'Enter' })
    await waitFor(() => expect(services.loginTotp).toHaveBeenCalledWith('ch-abc', '654321'))
  })

  it('Esc 返回第一步：焦点回口令框，清掉 challenge 与验证码，不发请求', async () => {
    const { services } = totpSetup()
    await enterTotp()

    fireEvent.change(screen.getByLabelText('验证码'), { target: { value: '123456' } })
    fireEvent.keyDown(screen.getByLabelText('验证码'), { key: 'Escape' })
    await waitFor(() => expect(screen.getByLabelText('密码')).toHaveFocus())
    expect(screen.getByLabelText('用户名')).toHaveValue('admin')
    expect(screen.queryByLabelText('验证码')).toBeNull()
    expect(services.loginTotp).not.toHaveBeenCalled()

    // 回到第一步后重新提交是新的登录尝试，不复用旧 challenge。
    await userEvent.setup().click(screen.getByRole('button', { name: '登录' }))
    await screen.findByLabelText('验证码')
    expect(services.login).toHaveBeenCalledTimes(2)
  })

  it('「返回」按钮回到第一步并清掉验证码，不发 POST /auth/login', async () => {
    const { services } = totpSetup()
    const user = await enterTotp()
    services.login.mockClear()

    await user.type(screen.getByLabelText('验证码'), '123456')
    await user.click(screen.getByRole('button', { name: '返回' }))
    expect(screen.getByLabelText('密码')).toBeInTheDocument()
    expect(screen.queryByLabelText('验证码')).toBeNull()
    expect(services.login).not.toHaveBeenCalled()
    expect(services.loginTotp).not.toHaveBeenCalled()
  })

  it('界面说明验证码一次有效，失败后需回第一步', async () => {
    totpSetup()
    await enterTotp()
    expect(screen.getByText('验证码一次有效；失败后请返回第一步重新登录。')).toBeInTheDocument()
  })

  it('提交中按钮禁用，第二次点击不重复发请求', async () => {
    const { services } = totpSetup()
    const user = await enterTotp()
    const gate = deferred<unknown>()
    services.loginTotp.mockReturnValue(gate.promise)

    await user.type(screen.getByLabelText('验证码'), '123456')
    await user.click(screen.getByRole('button', { name: '验证' }))
    expect(screen.getByRole('button', { name: '验证中…' })).toBeDisabled()
    expect(screen.getByRole('button', { name: '返回' })).toBeDisabled()

    fireEvent.submit(screen.getByRole('button', { name: '验证中…' }).closest('form')!)
    expect(services.loginTotp).toHaveBeenCalledTimes(1)
    gate.resolve({ id: 1, username: 'admin', mustChangePassword: false })
  })

  it('用户不存在 / 密码错误的原有行为不受影响', async () => {
    const user = userEvent.setup()
    const { services } = setup()
    services.login.mockRejectedValue(new ApiError({ kind: 'http', status: 401, message: '用户名或密码错误' }))

    await user.type(screen.getByLabelText('用户名'), 'ghost')
    await user.type(screen.getByLabelText('密码'), 'nope')
    await user.click(screen.getByRole('button', { name: '登录' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('用户名或密码错误')
    await waitFor(() => expect(screen.getByLabelText('密码')).toHaveFocus())
    expect(screen.queryByLabelText('验证码')).toBeNull()
  })
})
