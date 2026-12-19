/* fail2ban 状态卡：总览与 IP 黑白名单共用。
 *
 * - 未安装：只给状态、固定安装命令；封禁按钮会由服务端 400 拦截。
 * - waf jail 未启用：给「去 SSH 安全页启用」（fail2ban 的 jail 在 SSH 页管理）。
 * - 已封禁列表：每行一个「解封」，走内置剧本 fail2ban_unban；不改名单。
 * - 手动封禁只收单个 IP（fail2ban 不接受 CIDR）。
 */

import { useId, useState } from 'react'
import { Loader2Icon, ShieldBanIcon } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Field, FieldError, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { StatusLamp } from '@/components/status-lamp'
import {
  WAF_F2B_INSTALL_HINT,
  WAF_PRIVATE_NOTE,
  wafBanIpError,
  wafBanJail,
  wafBannedIps,
  wafFail2ban,
  wafJailEnabled,
  type WafStatusResponse,
} from '@/lib/waf'

interface Props {
  status: WafStatusResponse
  busy: string | null
  onBan: (ip: string) => Promise<boolean>
  onUnban: (ip: string) => Promise<boolean>
  onGoSsh: () => void
  onManage?: () => void
  compact?: boolean
}

export function Fail2banCard({ status, busy, onBan, onUnban, onGoSsh, onManage, compact = false }: Props) {
  const inputId = useId()
  const [ip, setIp] = useState('')
  const [error, setError] = useState<string | null>(null)
  const f2b = wafFail2ban(status)
  const installed = Boolean(f2b && f2b.installed === true)
  const running = Boolean(f2b && f2b.running === true)
  const jail = wafBanJail(status)
  const enabled = wafJailEnabled(status)
  const banned = wafBannedIps(status)
  const manualBusy = busy === 'ban:' + ip.trim()
  const actionBusy = busy !== null

  async function submit() {
    const message = wafBanIpError(ip)
    if (message) {
      setError(message)
      return
    }
    setError(null)
    const ok = await onBan(ip.trim())
    if (ok) setIp('')
  }

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>自动封禁（fail2ban）</CardTitle>
        <CardAction>
          {onManage ? (
            <Button size="sm" variant="outline" disabled={actionBusy} onClick={onManage}>
              管理封禁…
            </Button>
          ) : null}
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        {!installed ? (
          <>
            <div className="flex flex-wrap items-center gap-2">
              <Badge variant="muted">未安装</Badge>
              <span className="text-sm text-ink-2">日志与 Top IP 的「封禁」需要 fail2ban。</span>
            </div>
            <p className="mono text-xs break-all text-ink-3">{WAF_F2B_INSTALL_HINT}</p>
          </>
        ) : (
          <>
            <div className="flex flex-wrap items-center gap-2">
              <StatusLamp tone={running ? 'ok' : 'off'} label={running ? '运行中' : '未运行'} />
              <Badge variant={enabled ? 'ok' : 'muted'}>{enabled ? 'waf jail 已启用' : 'waf jail 未启用'}</Badge>
              {jail && jail.bantime ? <span className="mono text-xs text-ink-3">封禁时长 {jail.bantime}</span> : null}
              {jail && jail.maxretry ? <span className="text-xs text-ink-3">maxretry {jail.maxretry}</span> : null}
            </div>
            {enabled ? (
              <p className="text-sm text-ink-2">被 WAF 拦下的来源 IP 会在重复触发后自动封禁。</p>
            ) : (
              <div className="flex flex-col items-start gap-2">
                <p className="text-sm text-warn">waf jail 还没启用；一键封禁会失败。到 SSH 安全页启用后再回来。</p>
                <Button size="sm" variant="outline" onClick={onGoSsh}>去 SSH 安全页启用</Button>
              </div>
            )}

            <div className="flex flex-col gap-1.5">
              <h3 className="text-xs font-medium text-ink-3">
                当前封禁（waf jail） <span className="num">{banned.length}</span> 个
              </h3>
              {banned.length ? (
                <ul className="flex flex-col gap-1" aria-label="waf jail 封禁列表">
                  {banned.map((address) => {
                    const own = busy === 'unban:' + address
                    return (
                      <li key={address} className="flex items-center justify-between gap-2 rounded-md border px-2 py-1">
                        <span className="mono min-w-0 truncate text-xs">{address}</span>
                        <Button
                          size="xs"
                          variant="ghost"
                          disabled={actionBusy && !own}
                          onClick={() => void onUnban(address)}
                        >
                          {own ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
                          {own ? '解封中…' : '解封'}
                        </Button>
                      </li>
                    )
                  })}
                </ul>
              ) : (
                <p className="text-xs text-ink-3">waf jail 还没有封禁任何 IP。</p>
              )}
            </div>

            {!compact ? (
              <form
                className="flex flex-col gap-2"
                onSubmit={(event) => {
                  event.preventDefault()
                  void submit()
                }}
              >
                <Field data-invalid={error ? true : undefined}>
                  <FieldLabel htmlFor={inputId}>手动封禁 IP</FieldLabel>
                  <div className="flex items-center gap-2">
                    <Input
                      id={inputId}
                      className="mono"
                      autoComplete="off"
                      placeholder="203.0.113.9"
                      value={ip}
                      disabled={actionBusy}
                      aria-invalid={Boolean(error)}
                      onChange={(event) => {
                        setIp(event.target.value)
                        setError(null)
                      }}
                    />
                    <Button type="submit" size="sm" disabled={actionBusy} title={!enabled ? 'waf jail 未启用，封禁会失败' : undefined}>
                      {manualBusy ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : <ShieldBanIcon data-icon="inline-start" />}
                      {manualBusy ? '封禁中…' : '封禁'}
                    </Button>
                  </div>
                  {error ? <FieldError>{error}</FieldError> : <span className="text-xs text-ink-3">只接受单个 IPv4 / IPv6；封禁只影响 fail2ban，不改写名单。</span>}
                </Field>
              </form>
            ) : null}
          </>
        )}
        <p className="text-xs text-ink-3">{WAF_PRIVATE_NOTE}</p>
      </CardContent>
    </Card>
  )
}