/* 设置 → 系统：主机名与时区。
 *
 * 修改整机身份必须输入当前密码；密码只进全局 reauth 对话框，不进 React state。
 * 时区列表来自后端（timedatectl / zone.tab）；列表失败时仍允许手工输入，后端
 * 会要求 zoneinfo 文件真实存在。 */

import { useEffect, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { ClockIcon, Loader2Icon, SaveIcon, ServerIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { errorText } from '@/components/resource-view'
import { useSystemInfo } from '@/lib/queries'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  hostnameError,
  saveHostname,
  saveTimezone,
  timezoneError,
  useTimezones,
  normalizeTimezones,
} from '@/lib/system'

export function SystemSection() {
  const info = useSystemInfo()
  const timezones = useTimezones(true)
  const { api, reauth } = useServices()
  const queryClient = useQueryClient()
  const [hostname, setHostname] = useState('')
  const [timezone, setTimezone] = useState('')
  const [hostError, setHostError] = useState<string | null>(null)
  const [tzError, setTzError] = useState<string | null>(null)
  const [busy, setBusy] = useState<'hostname' | 'timezone' | null>(null)
  const [error, setError] = useState<string | null>(null)
  const hostTouched = useRef(false)
  const tzTouched = useRef(false)

  const currentHost = String(info.data?.hostname || '')
  const currentTz = String(info.data?.timezone || '')
  const zones = normalizeTimezones(timezones.data?.items)

  useEffect(() => {
    if (!hostTouched.current) setHostname(currentHost)
  }, [currentHost])
  useEffect(() => {
    if (!tzTouched.current) setTimezone(currentTz)
  }, [currentTz])

  async function refreshInfo() {
    await queryClient.invalidateQueries({ queryKey: ['system-info'], refetchType: 'all' })
  }

  async function submitHostname() {
    if (busy) return
    const next = hostname.trim()
    const validation = hostnameError(next)
    setHostError(validation)
    if (validation) return
    if (next === currentHost) return
    const password = await reauth.ask({
      title: '修改主机名？',
      description:
        '主机名是整台服务器的身份，修改会写入 systemd，并影响后续生成的配置与证书。需要验证当前密码。',
    })
    if (password == null) return
    setBusy('hostname')
    setError(null)
    try {
      await saveHostname(api, next, password)
      hostTouched.current = false
      toast.success('主机名已修改为 ' + next)
      await refreshInfo()
    } catch (reason) {
      setError(errorText(reason))
    } finally {
      setBusy(null)
    }
  }

  async function submitTimezone() {
    if (busy) return
    const next = timezone.trim()
    const validation = timezoneError(next)
    setTzError(validation)
    if (validation) return
    if (next === currentTz) return
    const password = await reauth.ask({
      title: '修改系统时区？',
      description:
        '时区影响日志时间、定时任务展示与新进程的本地时间。修改不会重启正在运行的服务；需要验证当前密码。',
    })
    if (password == null) return
    setBusy('timezone')
    setError(null)
    try {
      await saveTimezone(api, next, password)
      tzTouched.current = false
      toast.success('系统时区已修改为 ' + next)
      await refreshInfo()
    } catch (reason) {
      setError(errorText(reason))
    } finally {
      setBusy(null)
    }
  }

  const loading = info.isPending && !info.data

  return (
    <div className="flex flex-col gap-4">
      <p className="text-sm text-ink-3">
        主机名与时区作用于整台服务器；修改需要当前密码并写入审计。这里不改网络接口、DNS 或路由。
      </p>

      {error ? (
        <Alert variant="destructive">
          <AlertTitle>修改失败</AlertTitle>
          <AlertDescription className="break-words">{error}</AlertDescription>
        </Alert>
      ) : null}

      {info.isError && !info.data ? (
        <Alert variant="destructive">
          <AlertTitle>读取系统身份失败</AlertTitle>
          <AlertDescription>{errorText(info.error)}</AlertDescription>
          <Button size="sm" variant="outline" className="mt-2" onClick={() => void info.refetch()}>
            重试
          </Button>
        </Alert>
      ) : null}

      {loading ? <Skeleton className="h-56 w-full" /> : null}

      {info.data ? (
        <div className="grid gap-4 min-[1180px]:grid-cols-2">
          <Card className="gap-0 py-0">
            <CardHeader className="border-b p-4">
              <CardTitle className="flex items-center gap-2">
                <ServerIcon className="size-4 text-ink-3" />
                主机名
              </CardTitle>
            </CardHeader>
            <CardContent className="flex flex-col gap-3 p-4">
              <p className="min-w-0 break-words text-sm text-ink-3">
                当前 <code className="mono break-all">{currentHost || '—'}</code>
              </p>
              <FieldGroup>
                <Field data-invalid={hostError ? true : undefined}>
                  <FieldLabel htmlFor="system-hostname">新主机名</FieldLabel>
                  <Input
                    id="system-hostname"
                    className="mono"
                    value={hostname}
                    disabled={Boolean(busy)}
                    autoComplete="off"
                    spellCheck={false}
                    placeholder="srv-1.example.com"
                    aria-invalid={Boolean(hostError)}
                    onChange={(event) => {
                      hostTouched.current = true
                      setHostname(event.target.value)
                      setHostError(null)
                    }}
                  />
                  <FieldDescription>
                    允许字母、数字、连字符与点；修改自签 TLS 证书的 SAN 不会自动重签。
                  </FieldDescription>
                  {hostError ? <FieldError>{hostError}</FieldError> : null}
                </Field>
              </FieldGroup>
              <div className="flex justify-end">
                <Button
                  size="sm"
                  disabled={Boolean(busy) || hostname.trim() === currentHost}
                  onClick={() => void submitHostname()}
                >
                  {busy === 'hostname' ? (
                    <Loader2Icon data-icon="inline-start" className="animate-spin" />
                  ) : (
                    <SaveIcon data-icon="inline-start" />
                  )}
                  {busy === 'hostname' ? '保存中…' : '保存主机名'}
                </Button>
              </div>
            </CardContent>
          </Card>

          <Card className="gap-0 py-0">
            <CardHeader className="border-b p-4">
              <CardTitle className="flex items-center gap-2">
                <ClockIcon className="size-4 text-ink-3" />
                时区
              </CardTitle>
            </CardHeader>
            <CardContent className="flex flex-col gap-3 p-4">
              <p className="text-sm text-ink-3">
                当前 <code className="mono">{currentTz || '—'}</code>
              </p>
              <FieldGroup>
                <Field data-invalid={tzError ? true : undefined}>
                  <FieldLabel htmlFor="system-timezone">系统时区</FieldLabel>
                  <Input
                    id="system-timezone"
                    className="mono"
                    list="system-timezone-options"
                    value={timezone}
                    disabled={Boolean(busy)}
                    autoComplete="off"
                    spellCheck={false}
                    placeholder="Asia/Shanghai"
                    aria-invalid={Boolean(tzError)}
                    onChange={(event) => {
                      tzTouched.current = true
                      setTimezone(event.target.value)
                      setTzError(null)
                    }}
                  />
                  <datalist id="system-timezone-options">
                    {zones.map((zone) => <option key={zone} value={zone} />)}
                  </datalist>
                  <FieldDescription>
                    {timezones.isError
                      ? '时区列表读取失败，可手工输入本机已安装的时区名。'
                      : timezones.data?.note || '来自本机 timedatectl / zoneinfo；可输入筛选。'}
                  </FieldDescription>
                  {tzError ? <FieldError>{tzError}</FieldError> : null}
                </Field>
              </FieldGroup>
              <div className="flex justify-end">
                <Button
                  size="sm"
                  disabled={Boolean(busy) || timezone.trim() === currentTz}
                  onClick={() => void submitTimezone()}
                >
                  {busy === 'timezone' ? (
                    <Loader2Icon data-icon="inline-start" className="animate-spin" />
                  ) : (
                    <SaveIcon data-icon="inline-start" />
                  )}
                  {busy === 'timezone' ? '保存中…' : '保存时区'}
                </Button>
              </div>
            </CardContent>
          </Card>
        </div>
      ) : null}
    </div>
  )
}
