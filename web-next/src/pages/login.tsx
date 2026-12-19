import { useEffect, useRef, useState } from 'react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Field, FieldDescription, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { ApiError } from '@/lib/api'
import { useServices } from '@/lib/services'

function readable(error: unknown): string {
  if (error instanceof ApiError) return error.display
  if (error instanceof Error) return error.message
  return String(error)
}

/** 去分隔符并转大写：6 位数字原样，恢复码允许连字符、空格。 */
function normalizeTotpCode(value: string): string {
  return value.replace(/[\s-]+/g, '').toUpperCase()
}

function totpCodeError(code: string): string | null {
  if (!code) return '请输入验证码'
  if (/^\d{6}$/.test(code)) return null
  if (/^[A-Z2-9]{10}$/.test(code)) return null
  return '验证码应为 6 位数字，或 10 位恢复码'
}

type Step = 'password' | 'totp'

/** 登录页行为照 v1：口令 →（可选的）TOTP，challenge 只留在组件状态里。 */
export function LoginPage() {
  const services = useServices()
  const { api } = services
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [capsLock, setCapsLock] = useState(false)
  const [version, setVersion] = useState<string | null>(null)

  const [step, setStep] = useState<Step>('password')
  const [challenge, setChallenge] = useState('')
  const [code, setCode] = useState('')
  const [totpError, setTotpError] = useState<string | null>(null)
  const firstStep = useRef(true)

  const usernameRef = useRef<HTMLInputElement>(null)
  const passwordRef = useRef<HTMLInputElement>(null)
  const totpRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    usernameRef.current?.focus()
  }, [])

  useEffect(() => {
    if (firstStep.current) {
      firstStep.current = false
      return
    }
    if (step === 'totp') totpRef.current?.focus()
    else passwordRef.current?.focus()
  }, [step])

  useEffect(() => {
    let alive = true
    api.get<{ version?: string }>('/health', { auth: false, timeoutMs: 5000 }).then(
      (data) => {
        if (alive && data?.version) setVersion(String(data.version))
      },
      () => {
        /* 取不到就不显示版本号 */
      },
    )
    return () => {
      alive = false
    }
  }, [api])

  async function submitPassword(event: React.FormEvent) {
    event.preventDefault()
    if (submitting) return
    setError(null)
    if (!username.trim()) {
      setError('请输入用户名')
      usernameRef.current?.focus()
      return
    }
    if (!password) {
      setError('请输入密码')
      passwordRef.current?.focus()
      return
    }
    setSubmitting(true)
    try {
      const result = await services.login(username, password)
      if ('totpRequired' in result) {
        setChallenge(result.challenge)
        setCode('')
        setTotpError(null)
        setStep('totp')
      }
    } catch (reason) {
      setError(readable(reason))
      setPassword('')
      passwordRef.current?.focus()
    } finally {
      setSubmitting(false)
    }
  }

  async function submitTotp(event: React.FormEvent) {
    event.preventDefault()
    if (submitting) return
    const normalized = normalizeTotpCode(code)
    const problem = totpCodeError(normalized)
    if (problem) {
      setTotpError(problem)
      totpRef.current?.focus()
      return
    }
    setTotpError(null)
    setSubmitting(true)
    try {
      await services.loginTotp(challenge, normalized)
    } catch (reason) {
      setTotpError(readable(reason))
      totpRef.current?.focus()
    } finally {
      setSubmitting(false)
    }
  }

  function onTotpKeyDown(event: React.KeyboardEvent) {
    if (event.key === 'Enter') {
      event.preventDefault()
      void submitTotp(event as unknown as React.FormEvent)
    } else if (event.key === 'Escape') {
      event.preventDefault()
      if (submitting) return
      setStep('password')
      setChallenge('')
      setCode('')
      setTotpError(null)
      setError(null)
    }
  }

  const bootError = services.status === 'anon' && services.error ? readable(services.error) : null

  return (
    <div className="relative grid min-h-screen place-items-center bg-background p-4">
      <main className="surface w-[360px] max-w-full p-5">
        <div className="mb-4 flex items-center gap-2">
          <span className="grid size-6 place-items-center rounded-md bg-primary text-xs font-bold text-primary-foreground" aria-hidden="true">Z</span>
          <span className="text-[15px] font-semibold">ZaoBot</span>
        </div>

        {services.expired ? (
          <Alert className="mb-3">
            <AlertTitle>会话已过期，请重新登录</AlertTitle>
          </Alert>
        ) : null}
        {bootError ? (
          <Alert variant="destructive" className="mb-3">
            <AlertTitle>连不上面板</AlertTitle>
            <AlertDescription>{bootError}</AlertDescription>
            <div className="mt-2">
              <Button size="sm" variant="outline" onClick={() => void services.boot()}>重试</Button>
            </div>
          </Alert>
        ) : null}

        {step === 'totp' ? (
          <form className="flex flex-col gap-3" onSubmit={submitTotp} onKeyDown={onTotpKeyDown}>
            <p className="text-sm text-ink-2" role="status">密码已验证。请输入验证器里的 6 位验证码，或一个恢复码。</p>
            <FieldGroup>
              <Field>
                <FieldLabel htmlFor="login-totp-code">验证码</FieldLabel>
                <Input
                  id="login-totp-code"
                  ref={totpRef}
                  autoComplete="one-time-code"
                  inputMode="numeric"
                  value={code}
                  onChange={(event) => setCode(event.target.value)}
                />
                <FieldDescription>6 位数字，或 10 位恢复码（连字符、空格可忽略）。</FieldDescription>
              </Field>
            </FieldGroup>
            {totpError ? <p className="text-sm text-danger" role="alert">{totpError}</p> : null}
            <p className="text-xs text-ink-3">验证码一次有效；失败后请返回第一步重新登录。</p>
            <Button type="submit" disabled={submitting}>{submitting ? '验证中…' : '验证'}</Button>
            <Button type="button" variant="ghost" disabled={submitting} onClick={() => { setStep('password'); setChallenge(''); setCode(''); setTotpError(null); setError(null) }}>返回</Button>
          </form>
        ) : (
          <form className="flex flex-col gap-3" onSubmit={submitPassword}>
            <FieldGroup>
              <Field>
                <FieldLabel htmlFor="login-username">用户名</FieldLabel>
                <Input
                  id="login-username"
                  ref={usernameRef}
                  autoComplete="username"
                  value={username}
                  onChange={(event) => setUsername(event.target.value)}
                />
              </Field>
              <Field>
                <FieldLabel htmlFor="login-password">密码</FieldLabel>
                <Input
                  id="login-password"
                  ref={passwordRef}
                  type="password"
                  autoComplete="current-password"
                  value={password}
                  onChange={(event) => setPassword(event.target.value)}
                  onKeyDown={(event) => {
                    if (typeof event.getModifierState === 'function') setCapsLock(event.getModifierState('CapsLock'))
                  }}
                />
              </Field>
            </FieldGroup>
            {capsLock ? <p className="text-xs text-ink-3" role="status">大写锁定已开启</p> : null}
            {error ? <p className="text-sm text-danger" role="alert">{error}</p> : null}
            <Button type="submit" disabled={submitting}>{submitting ? '登录中…' : '登录'}</Button>
          </form>
        )}
      </main>
      {version ? <p className="absolute bottom-4 text-xs text-ink-3">ZaoBot v{version}</p> : null}
    </div>
  )
}