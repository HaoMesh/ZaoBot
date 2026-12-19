import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { toast } from './toast'
import { ApiError, createApi, type Api } from './api'
import { createRuns, type ReauthPrompt, type Runs } from './runs'

export interface User {
  id?: number | string
  username: string
  mustChangePassword: boolean
}

export type SessionStatus = 'unknown' | 'anon' | 'authed'

export interface SessionState {
  status: SessionStatus
  user: User | null
  expired: boolean
  error: Error | null
}

interface RawUser {
  id?: number | string
  user_id?: number | string
  username?: string
  must_change_password?: boolean
}

interface LoginResponse {
  totp_required?: boolean
  challenge?: string
  user?: RawUser
}

function normalizeUser(raw: RawUser | undefined): User {
  if (!raw || typeof raw !== 'object') throw new Error('登录响应缺少用户信息')
  return {
    id: raw.id ?? raw.user_id,
    username: String(raw.username ?? ''),
    mustChangePassword: Boolean(raw.must_change_password),
  }
}

const INITIAL: SessionState = { status: 'unknown', user: null, expired: false, error: null }

interface ServicesValue extends SessionState {
  api: Api
  /** 执行服务：全产品唯一的预演/执行入口（dryThenRun / runDirect / failureText）。 */
  runs: Runs
  /** 当前密码再认证：危险入口先 ask()，取消时返回 null。 */
  reauth: ReauthPrompt
  login: (username: string, password: string) => Promise<{ totpRequired: true; challenge: string } | User>
  loginTotp: (challenge: string, code: string) => Promise<User>
  logout: () => Promise<void>
  changePassword: (current: string, next: string) => Promise<void>
  boot: () => Promise<void>
}

const ServicesContext = createContext<ServicesValue | null>(null)

/** 没有注入密码框时的占位：页面调用 ask 直接按取消处理。 */
const NO_REAUTH: ReauthPrompt = { ask: async () => null }

export interface ServicesProviderProps {
  children: ReactNode
  /** 由 App（组件层）注入的全局当前密码框；lib 层不直接依赖 components。 */
  reauth?: { ask: ReauthPrompt['ask']; dialog?: ReactNode }
}

export function ServicesProvider({ children, reauth: reauthInjection }: ServicesProviderProps) {
  const [state, setState] = useState<SessionState>(INITIAL)
  const stateRef = useRef(state)
  stateRef.current = state

  const onUnauthorized = useCallback(() => {
    if (stateRef.current.status !== 'authed') return
    setState({ status: 'anon', user: null, expired: true, error: null })
  }, [])

  const [api] = useState(() => createApi({ getUnauthorized: onUnauthorized }))
  /* 全局当前密码框由上层注入：有注入时 createRuns 用它做中央兜底，没有时保持可选行为。 */
  const injectedAsk = reauthInjection?.ask
  const reauth = useMemo<ReauthPrompt>(
    () => (injectedAsk ? { ask: injectedAsk } : NO_REAUTH),
    [injectedAsk],
  )
  const [runs] = useState(() => createRuns({ api, reauth: injectedAsk ? { ask: injectedAsk } : undefined }))

  const boot = useCallback(async () => {
    setState((current) => ({ ...current, error: null }))
    try {
      const data = await api.get<{ user?: RawUser }>('/auth/me', { auth: false })
      setState({ status: 'authed', user: normalizeUser(data?.user), expired: false, error: null })
    } catch (error) {
      const status = error instanceof ApiError ? error.status : undefined
      setState({
        status: 'anon',
        user: null,
        expired: false,
        // 401 = 没登录；其它错误（网络、5xx）留给登录页显示
        error: status === 401 ? null : (error as Error),
      })
    }
  }, [api])

  useEffect(() => {
    void boot()
  }, [boot])

  const completeLogin = useCallback((data: LoginResponse | null): User => {
    const user = normalizeUser(data?.user)
    setState({ status: 'authed', user, expired: false, error: null })
    return user
  }, [])

  const login = useCallback(
    async (username: string, password: string) => {
      const data = await api.post<LoginResponse>(
        '/auth/login',
        { username: username.trim(), password },
        { auth: false, timeoutMs: 15000 },
      )
      if (data?.totp_required === true) {
        return { totpRequired: true as const, challenge: String(data.challenge ?? '') }
      }
      return completeLogin(data)
    },
    [api, completeLogin],
  )

  const loginTotp = useCallback(
    async (challenge: string, code: string) => {
      const data = await api.post<LoginResponse>(
        '/auth/login/totp',
        { challenge, code },
        { auth: false, timeoutMs: 15000 },
      )
      return completeLogin(data)
    },
    [api, completeLogin],
  )

  const logout = useCallback(async () => {
    try {
      await api.post('/auth/logout')
    } catch {
      /* 退出不该因为网络问题失败 */
    }
    setState({ status: 'anon', user: null, expired: false, error: null })
  }, [api])

  const changePassword = useCallback(
    async (current: string, next: string) => {
      await api.post('/auth/password', { current, next })
      setState((value) => (value.user ? { ...value, user: { ...value.user, mustChangePassword: false } } : value))
      toast.success('密码已修改，其他设备已下线')
    },
    [api],
  )

  const value = useMemo<ServicesValue>(
    () => ({ ...state, api, runs, reauth, login, loginTotp, logout, changePassword, boot }),
    [state, api, runs, reauth, login, loginTotp, logout, changePassword, boot],
  )

  return (
    <ServicesContext.Provider value={value}>
      {children}
      {reauthInjection?.dialog}
    </ServicesContext.Provider>
  )
}

export function useServices(): ServicesValue {
  const value = useContext(ServicesContext)
  if (!value) throw new Error('useServices 必须在 ServicesProvider 内使用')
  return value
}