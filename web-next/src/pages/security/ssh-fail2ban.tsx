/* SSH 安全页签的防爆破区（F-06c）：sshd 与 waf 两套 jail。
 *
 * 数据：GET /api/fail2ban → { installed, running, jails:{sshd,waf}, banned:{sshd,waf} }。
 * 状态/参数与封禁列表分成两个查询：只有封禁列表参与 15 秒可见轮询，状态卡上的
 * 参数不会在后台悄悄变化（用户看到的就是他正在依据的那一份）。
 *
 * 写操作全部走内置剧本（dryThenRun：预演成功才执行）：
 *   fail2ban_enable / fail2ban_disable / fail2ban_ban / fail2ban_unban /
 *   fail2ban_trusted（整份改写面板维护的信任 IP；当前密码走全局再认证兜底）。 */

import { useState } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { PlusIcon, RefreshCwIcon, ShieldBanIcon, ShieldCheckIcon, XIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { EmptyState } from '@/components/empty-state'
import { Field, FieldError, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { StatusLamp } from '@/components/status-lamp'
import { useConfirm } from '@/components/confirm-dialog'
import { RunReportDialog } from '@/components/run-report-dialog'
import { failureText, type RunRecord } from '@/lib/runs'
import { errorHint, errorMessage, errorText } from '@/lib/security'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  F2B_FIELDS,
  F2B_JAILS,
  banList,
  f2bBanConfirmBody,
  f2bBanIpError,
  f2bConfirmBody,
  f2bCountText,
  f2bDisableBody,
  f2bFormValues,
  f2bHealthText,
  f2bJailDefinition,
  f2bJailHealth,
  f2bParamText,
  f2bSourceText,
  fail2banInstalled,
  fail2banJail,
  fail2banRunning,
  trustedConfirmBody,
  trustedIpError,
  trustedIpList,
  validateF2bForm,
  type F2bFormValues,
  type F2bJail,
  type F2bJailDefinition,
  type Fail2banStatus,
} from '@/lib/ssh'

const INSTALL_COMMANDS = [
  'Debian / Ubuntu：apt install fail2ban',
  'RHEL / Fedora：dnf install epel-release fail2ban',
]

interface ActionError {
  title: string
  message: string
  hint?: string | null
}

interface F2bDialogState {
  jail: 'sshd' | 'waf'
  mode: 'enable' | 'adjust'
  values: F2bFormValues
  errors: Record<string, string>
  error: string | null
  phase: 'run' | null
}

function ParamsGrid({ jail }: { jail: F2bJail }) {
  return (
    <dl className="grid grid-cols-1 gap-x-6 gap-y-1.5 text-sm sm:grid-cols-3">
      {F2B_FIELDS.map((field) => (
        <div key={field.key} className="flex items-baseline justify-between gap-2 sm:block">
          <dt className="text-ink-3">{field.label}</dt>
          <dd className="mono">{f2bParamText(jail[field.key], field.unit)}</dd>
        </div>
      ))}
    </dl>
  )
}

function BannedList({
  ips,
  busy,
  onUnban,
}: {
  ips: string[]
  busy: string | null
  onUnban: (ip: string) => void
}) {
  if (!ips.length) {
    return <p className="text-xs text-ink-3">当前没有封禁的 IP</p>
  }
  return (
    <ul className="flex flex-col gap-1" aria-label="封禁列表">
      {ips.map((ip) => {
        const own = busy === 'unban:' + ip
        return (
          <li key={ip} className="flex items-center justify-between gap-2 rounded-md border border-border px-2 py-1">
            <span className="mono min-w-0 truncate text-xs">{ip}</span>
            <Button
              size="xs"
              variant="ghost"
              disabled={Boolean(busy) && !own}
              title={busy && !own ? '另一个操作正在进行。' : undefined}
              onClick={() => onUnban(ip)}
            >
              {own ? <RefreshCwIcon data-icon="inline-start" className="animate-spin" /> : null}
              {own ? '解封中…' : '解封'}
            </Button>
          </li>
        )
      })}
    </ul>
  )
}

function JailPanel({
  definition,
  data,
  banned,
  busy,
  onEnable,
  onAdjust,
  onDisable,
  onUnban,
  onBan,
}: {
  definition: F2bJailDefinition
  data: Fail2banStatus
  banned: string[]
  busy: string | null
  onEnable: () => void
  onAdjust: () => void
  onDisable: () => void
  onUnban: (ip: string) => void
  onBan: (ip: string) => void
}) {
  const running = fail2banRunning(data)
  const jail = fail2banJail(data, definition.key)
  const enabled = Boolean(jail && jail.enabled === true)
  const health = f2bJailHealth(jail)
  const journalmatch = jail && typeof jail.effective_journalmatch === 'string' && jail.effective_journalmatch.trim()
    ? jail.effective_journalmatch
    : undefined
  const [banInput, setBanInput] = useState('')
  const [banError, setBanError] = useState<string | null>(null)
  const anyBusy = busy !== null

  function submitBan() {
    const message = f2bBanIpError(banInput)
    if (message) {
      setBanError(message)
      return
    }
    setBanError(null)
    onBan(banInput.trim())
    setBanInput('')
  }

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle className="flex flex-wrap items-center gap-2">
          {definition.label}
          <span className="mono text-xs font-normal text-ink-3">{definition.jailName}</span>
        </CardTitle>
        <CardAction>
          <div className="flex flex-wrap items-center gap-2">
            <StatusLamp tone={running ? 'ok' : 'off'} label={running ? '运行中' : '未运行'} />
            <Badge variant={enabled ? 'ok' : 'muted'}>
              {enabled ? 'jail 已启用' : 'jail 未启用'}
            </Badge>
            {health === 'ok' ? <Badge variant="ok">生效中</Badge> : null}
            {health === 'unhealthy' ? <Badge variant="danger">未生效</Badge> : null}
            {health === 'unknown' ? <Badge variant="muted">状态未知</Badge> : null}
          </div>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        <p className="text-sm text-ink-2">{definition.description}</p>
        {running ? null : (
          <p className="text-xs text-warn">
            fail2ban 服务没有运行；启用后若失败，看执行报告里的原因。
          </p>
        )}

        {enabled && jail ? (
          <>
            {health === 'unhealthy' ? (
              <Alert variant="destructive">
                <AlertTitle>防爆破未生效</AlertTitle>
                <AlertDescription>{f2bHealthText(jail)}</AlertDescription>
                <AlertAction>
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={anyBusy}
                    title={anyBusy ? '另一个操作正在进行。' : undefined}
                    onClick={onAdjust}
                  >
                    重新应用
                  </Button>
                </AlertAction>
              </Alert>
            ) : health === 'unknown' ? (
              <Alert variant="warning">
                <AlertTitle>无法确认防爆破是否生效</AlertTitle>
                <AlertDescription>{f2bHealthText(jail)}</AlertDescription>
              </Alert>
            ) : null}
            <ParamsGrid jail={jail} />
            <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1 text-xs">
              <span className="flex min-w-0 items-baseline gap-1">
                <span className="shrink-0 text-ink-3">日志来源</span>
                <span className="min-w-0 truncate text-ink-2" title={journalmatch}>
                  {f2bSourceText(jail)}
                </span>
              </span>
              <span className="shrink-0 text-ink-3">
                累计失败 <span className="num">{f2bCountText(jail.total_failed)}</span> 次
              </span>
            </div>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" variant="outline" disabled={anyBusy} title={anyBusy ? '另一个操作正在进行。' : undefined} onClick={onAdjust}>
                调整参数…
              </Button>
              <Button size="sm" variant="danger" disabled={anyBusy} title={anyBusy ? '另一个操作正在进行。' : undefined} onClick={onDisable}>
                停用
              </Button>
            </div>
          </>
        ) : (
          <div className="flex flex-col items-start gap-2">
            <p className="text-xs text-ink-3">{definition.enableHint}</p>
            <Button size="sm" disabled={anyBusy} title={anyBusy ? '另一个操作正在进行。' : undefined} onClick={onEnable}>
              <ShieldCheckIcon data-icon="inline-start" />
              启用…
            </Button>
          </div>
        )}

        <div className="flex flex-col gap-1.5 border-t border-border pt-3">
          <h3 className="text-xs font-medium text-ink-3">
            当前封禁 <span className="num">{banned.length}</span> 个
          </h3>
          <BannedList ips={banned} busy={busy} onUnban={onUnban} />
        </div>

        <form
          className="flex flex-col gap-1.5"
          onSubmit={(event) => {
            event.preventDefault()
            submitBan()
          }}
        >
          <Field data-invalid={banError ? true : undefined}>
            <FieldLabel htmlFor={'f2b-ban-' + definition.key}>手动封禁 IP</FieldLabel>
            <div className="flex items-center gap-2">
              <Input
                id={'f2b-ban-' + definition.key}
                className="mono"
                autoComplete="off"
                placeholder="203.0.113.9"
                value={banInput}
                disabled={anyBusy}
                aria-invalid={Boolean(banError)}
                onChange={(event) => {
                  setBanInput(event.target.value)
                  setBanError(null)
                }}
              />
              <Button type="submit" size="sm" variant="outline" disabled={anyBusy || !enabled} title={enabled ? undefined : 'jail 未启用，封禁会失败'}>
                <ShieldBanIcon data-icon="inline-start" />
                封禁
              </Button>
            </div>
            {banError ? <FieldError>{banError}</FieldError> : (
              <span className="text-xs text-ink-3">只接受单个 IPv4 / IPv6；封禁只影响 fail2ban，不改写 WAF 的 IP 名单。</span>
            )}
          </Field>
        </form>
      </CardContent>
    </Card>
  )
}

/* 信任 IP：面板维护的 fail2ban ignoreip。列表按草稿编辑，保存时整份改写；
 * 它只豁免 fail2ban 封禁，不是 SSH 访问白名单。保存走 fail2ban_trusted 剧本，
 * 当前密码由全局再认证框（runs 兜底）询问。 */
function TrustedIpsCard({
  ips,
  input,
  error,
  notice,
  busy,
  saving,
  onInput,
  onAdd,
  onRemove,
  onSave,
}: {
  ips: string[]
  input: string
  error: string | null
  notice: string | null
  busy: boolean
  saving: boolean
  onInput: (value: string) => void
  onAdd: () => void
  onRemove: (ip: string) => void
  onSave: () => void
}) {
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>信任 IP</CardTitle>
        <CardAction>
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant="muted">
              <span className="num">{ips.length}</span> 个
            </Badge>
            <Button size="sm" disabled={busy} title={busy && !saving ? '另一个操作正在进行。' : undefined} onClick={onSave}>
              <RefreshCwIcon data-icon="inline-start" className={saving ? 'animate-spin' : undefined} />
              {saving ? '保存中…' : '保存信任 IP'}
            </Button>
          </div>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        {ips.length ? (
          <ul className="flex flex-wrap gap-1.5" aria-label="信任 IP 列表">
            {ips.map((ip) => (
              <li key={ip}>
                <Badge variant="muted" className="gap-1 pr-0.5">
                  <span className="mono">{ip}</span>
                  <Button
                    size="icon-xs"
                    variant="ghost"
                    className="size-4"
                    aria-label={'移除 ' + ip}
                    disabled={busy}
                    onClick={() => onRemove(ip)}
                  >
                    <XIcon />
                  </Button>
                </Badge>
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-xs text-ink-3">当前没有信任 IP；留空保存会清空面板维护的列表。</p>
        )}

        <form
          className="flex flex-col gap-1.5"
          onSubmit={(event) => {
            event.preventDefault()
            onAdd()
          }}
        >
          <Field data-invalid={error ? true : undefined}>
            <FieldLabel htmlFor="f2b-trusted-ip">添加 IP 或 CIDR</FieldLabel>
            <div className="flex items-center gap-2">
              <Input
                id="f2b-trusted-ip"
                className="mono"
                autoComplete="off"
                placeholder="203.0.113.9 或 10.0.0.0/8"
                value={input}
                disabled={busy}
                aria-invalid={Boolean(error)}
                onChange={(event) => onInput(event.target.value)}
              />
              <Button type="submit" size="sm" variant="outline" disabled={busy}>
                <PlusIcon data-icon="inline-start" />
                添加
              </Button>
            </div>
            {error ? <FieldError>{error}</FieldError> : (
              <span className="text-xs text-ink-3">单个 IPv4 / IPv6，可带 / 前缀；回车添加。</span>
            )}
          </Field>
        </form>

        {notice ? <p className="text-xs text-ok" role="status">{notice}</p> : null}
        <p className="text-xs text-ink-3">
          <span className="block">这些地址只会豁免 fail2ban 封禁，不是 SSH 访问白名单，也不授予任何访问权限。</span>
          <span className="block">列表只显示面板维护的部分，不合并主机上的其他 ignoreip。</span>
        </p>
      </CardContent>
    </Card>
  )
}

export function SshFail2ban({
  statusQuery,
  bannedQuery,
}: {
  statusQuery: UseQueryResult<Fail2banStatus>
  bannedQuery: UseQueryResult<Fail2banStatus>
}) {
  const { runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [busy, setBusy] = useState<string | null>(null)
  const [dialog, setDialog] = useState<F2bDialogState | null>(null)
  const [actionError, setActionError] = useState<ActionError | null>(null)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)
  const [trustedDraft, setTrustedDraft] = useState<string[] | null>(null)
  const [trustedInput, setTrustedInput] = useState('')
  const [trustedError, setTrustedError] = useState<string | null>(null)
  const [trustedNotice, setTrustedNotice] = useState<string | null>(null)

  const data = statusQuery.data
  const installed = fail2banInstalled(data)
  const trusted = trustedDraft ?? trustedIpList(data)

  function refresh() {
    if (busy) return
    setBusy('refresh')
    setActionError(null)
    void Promise.all([statusQuery.refetch(), bannedQuery.refetch()]).finally(() => setBusy(null))
  }

  function addTrusted() {
    if (busy) return
    const message = trustedIpError(trustedInput)
    if (message) {
      setTrustedError(message)
      return
    }
    const ip = trustedInput.trim()
    if (trusted.some((entry) => entry.toLowerCase() === ip.toLowerCase())) {
      setTrustedError('这个地址已经在信任列表里')
      return
    }
    setTrustedDraft([...trusted, ip])
    setTrustedInput('')
    setTrustedError(null)
    setTrustedNotice(null)
  }

  function removeTrusted(ip: string) {
    if (busy) return
    setTrustedDraft(trusted.filter((entry) => entry !== ip))
    setTrustedError(null)
    setTrustedNotice(null)
  }

  async function saveTrusted() {
    if (busy) return
    const ips = trustedDraft ?? trustedIpList(data)
    const confirmed = await confirm({
      title: '保存 fail2ban 信任 IP',
      body: trustedConfirmBody(ips),
      confirmLabel: '保存',
      cancelLabel: '取消',
    })
    if (!confirmed) return
    setBusy('trusted-save')
    setActionError(null)
    setTrustedNotice(null)
    try {
      /* 信任列表整份改写；当前密码由 runs 的全局再认证兜底（dry_run 不需要密码）。 */
      const result = await runs.dryThenRun('fail2ban_trusted', { ips: ips.join('\n') })
      if (!result.ok) {
        const message = failureText(result.run)
        setActionError({ title: '保存信任 IP 失败', message })
        setRunReport(result.run)
        toast.error('保存信任 IP 失败：' + message)
        return
      }
      setTrustedDraft(ips)
      setTrustedError(null)
      setTrustedNotice('信任 IP 已保存')
      toast.success('信任 IP 已保存')
      await Promise.all([statusQuery.refetch(), bannedQuery.refetch()])
    } catch (error) {
      setActionError({ title: '保存信任 IP 失败', message: errorMessage(error), hint: errorHint(error) })
      toast.error('保存信任 IP 失败：' + errorMessage(error))
    } finally {
      setBusy(null)
    }
  }

  function openEnable(key: 'sshd' | 'waf') {
    if (busy || dialog) return
    setActionError(null)
    setDialog({
      jail: key,
      mode: 'enable',
      values: f2bFormValues(null, key),
      errors: {},
      error: null,
      phase: null,
    })
  }

  function openAdjust(key: 'sshd' | 'waf') {
    const jail = fail2banJail(data, key)
    if (!jail || busy || dialog) return
    setActionError(null)
    setDialog({
      jail: key,
      mode: 'adjust',
      values: f2bFormValues(jail, key),
      errors: {},
      error: null,
      phase: null,
    })
  }

  function closeDialog() {
    if (dialog && dialog.phase) return
    setDialog(null)
  }

  function patchDialog(patch: Partial<F2bDialogState>) {
    setDialog((current) => (current ? { ...current, ...patch } : current))
  }

  async function submitDialog() {
    if (!dialog || dialog.phase) return
    const checked = validateF2bForm(dialog.values)
    if (!checked.params) {
      patchDialog({ errors: checked.errors, error: null })
      return
    }
    const definition = f2bJailDefinition(dialog.jail)
    const adjusting = dialog.mode === 'adjust'
    const confirmed = await confirm({
      title: adjusting ? '调整 ' + definition.jailName + ' 参数' : '启用 ' + definition.jailName,
      body: f2bConfirmBody(checked.params, dialog.mode, dialog.jail),
      confirmLabel: adjusting ? '应用' : '启用',
    })
    if (!confirmed) return
    patchDialog({ errors: {}, error: null, phase: 'run' })
    try {
      const result = await runs.dryThenRun('fail2ban_enable', {
        jail: dialog.jail,
        ...checked.params,
      })
      if (!result.ok) {
        const message = failureText(result.run)
        patchDialog({ phase: null, error: message })
        setRunReport(result.run)
        toast.error((adjusting ? '调整参数失败' : '启用失败') + '：' + message)
        return
      }
      setDialog(null)
      toast.success(adjusting ? '防爆破参数已更新' : definition.label + '已启用')
      await Promise.all([statusQuery.refetch(), bannedQuery.refetch()])
    } catch (error) {
      patchDialog({ phase: null, error: errorText(error) })
      toast.error((adjusting ? '调整参数失败' : '启用失败') + '：' + errorMessage(error))
    }
  }

  async function disable(key: 'sshd' | 'waf') {
    if (busy) return
    const definition = f2bJailDefinition(key)
    const confirmed = await confirm({
      tone: 'danger',
      title: '停用 ' + definition.jailName,
      body: f2bDisableBody(key),
      confirmLabel: '停用',
    })
    if (!confirmed) return
    setBusy('disable:' + key)
    setActionError(null)
    try {
      const result = await runs.dryThenRun('fail2ban_disable', { jail: key })
      if (!result.ok) {
        const message = failureText(result.run)
        setActionError({ title: '停用失败', message })
        setRunReport(result.run)
        toast.error('停用失败：' + message)
        return
      }
      toast.success(definition.label + '已停用')
      await Promise.all([statusQuery.refetch(), bannedQuery.refetch()])
    } catch (error) {
      setActionError({ title: '停用失败', message: errorMessage(error), hint: errorHint(error) })
      toast.error('停用失败：' + errorMessage(error))
    } finally {
      setBusy(null)
    }
  }

  async function unban(key: 'sshd' | 'waf', ip: string) {
    if (busy) return
    setBusy('unban:' + ip)
    setActionError(null)
    try {
      const result = await runs.dryThenRun('fail2ban_unban', { jail: key, ip })
      if (!result.ok) {
        const message = failureText(result.run)
        setActionError({ title: '解封失败', message })
        setRunReport(result.run)
        toast.error('解封失败：' + message)
        return
      }
      toast.success('已解封 ' + ip)
      await Promise.all([statusQuery.refetch(), bannedQuery.refetch()])
    } catch (error) {
      setActionError({ title: '解封失败', message: errorMessage(error), hint: errorHint(error) })
      toast.error('解封失败：' + errorMessage(error))
    } finally {
      setBusy(null)
    }
  }

  async function ban(key: 'sshd' | 'waf', ip: string) {
    if (busy) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '封禁 ' + ip,
      body: f2bBanConfirmBody(key, ip),
      confirmLabel: '封禁',
    })
    if (!confirmed) return
    setBusy('ban:' + ip)
    setActionError(null)
    try {
      const result = await runs.dryThenRun('fail2ban_ban', { jail: key, ip })
      if (!result.ok) {
        const message = failureText(result.run)
        setActionError({ title: '封禁失败', message })
        setRunReport(result.run)
        toast.error('封禁失败：' + message)
        return
      }
      toast.success('已封禁 ' + ip)
      await Promise.all([statusQuery.refetch(), bannedQuery.refetch()])
    } catch (error) {
      setActionError({ title: '封禁失败', message: errorMessage(error), hint: errorHint(error) })
      toast.error('封禁失败：' + errorMessage(error))
    } finally {
      setBusy(null)
    }
  }

  const dialogDefinition = dialog ? f2bJailDefinition(dialog.jail) : null
  const adjusting = dialog ? dialog.mode === 'adjust' : false

  return (
    <section className="flex flex-col gap-3" aria-label="防爆破">
      <div className="flex flex-wrap items-end justify-between gap-2">
        <div>
          <h2 className="font-heading text-base font-medium">防爆破（fail2ban）</h2>
          <p className="mt-0.5 text-xs text-ink-3">两套 jail 独立开关；封禁列表 15 秒刷新一次（页面可见时）。</p>
        </div>
        <Button size="sm" variant="outline" disabled={Boolean(busy)} onClick={refresh}>
          <RefreshCwIcon data-icon="inline-start" className={busy === 'refresh' ? 'animate-spin' : undefined} />
          刷新
        </Button>
      </div>

      {actionError ? (
        <Alert variant="destructive">
          <AlertTitle>{actionError.title}</AlertTitle>
          <AlertDescription>
            <span className="block">{actionError.message}</span>
            {actionError.hint ? <span className="block">{actionError.hint}</span> : null}
          </AlertDescription>
          <AlertAction>
            <Button size="sm" variant="ghost" onClick={() => setActionError(null)}>关闭</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {statusQuery.error && data ? (
        <Alert variant="warning">
          <AlertTitle>防爆破状态刷新失败，显示的是上次的内容</AlertTitle>
          <AlertDescription>{errorText(statusQuery.error)}</AlertDescription>
        </Alert>
      ) : null}

      {statusQuery.error && !data ? (
        <Alert variant="destructive">
          <AlertTitle>读取防爆破状态失败</AlertTitle>
          <AlertDescription>{errorText(statusQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => void statusQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {!data && statusQuery.isPending ? (
        <Card className="gap-0 py-0">
          <div className="p-4 text-sm text-ink-3" role="status">正在读取防爆破状态…</div>
        </Card>
      ) : null}

      {data && !installed ? (
        <Card className="gap-0 py-0">
          <div className="p-4">
            <EmptyState
              title="这台机器没有安装 fail2ban"
              body="装好后再回来刷新；面板不会自动安装软件包。"
              icon={ShieldBanIcon}
            />
            <div className="mt-3 flex flex-col gap-1 rounded-md border border-border bg-muted/30 p-2.5">
              {INSTALL_COMMANDS.map((line) => (
                <p key={line} className="mono text-xs break-all text-ink-2">{line}</p>
              ))}
            </div>
          </div>
        </Card>
      ) : null}

      {data && installed ? (
        <>
          <div className="grid grid-cols-1 gap-4 min-[1180px]:grid-cols-2">
            {F2B_JAILS.map((definition) => (
              <JailPanel
                key={definition.key}
                definition={definition}
                data={data}
                banned={banList(bannedQuery.data, definition.key)}
                busy={busy}
                onEnable={() => openEnable(definition.key)}
                onAdjust={() => openAdjust(definition.key)}
                onDisable={() => void disable(definition.key)}
                onUnban={(ip) => void unban(definition.key, ip)}
                onBan={(ip) => void ban(definition.key, ip)}
              />
            ))}
          </div>

          <TrustedIpsCard
            ips={trusted}
            input={trustedInput}
            error={trustedError}
            notice={trustedNotice}
            busy={Boolean(busy)}
            saving={busy === 'trusted-save'}
            onInput={(value) => {
              setTrustedInput(value)
              setTrustedError(null)
            }}
            onAdd={addTrusted}
            onRemove={removeTrusted}
            onSave={() => void saveTrusted()}
          />
        </>
      ) : null}

      {data && installed && bannedQuery.error && bannedQuery.data ? (
        <Alert variant="warning">
          <AlertTitle>封禁列表刷新失败，显示的是上一次的内容</AlertTitle>
          <AlertDescription>{errorText(bannedQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => void bannedQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      <Dialog open={dialog != null} onOpenChange={(value) => { if (!value) closeDialog() }}>
        <DialogContent className="sm:max-w-md" showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>
              {adjusting ? '调整防爆破参数' : '启用防爆破'} · {dialogDefinition ? dialogDefinition.jailName : ''}
            </DialogTitle>
            <DialogDescription className="sr-only">配置 fail2ban jail 的阈值与封禁时长</DialogDescription>
          </DialogHeader>
          <p className="text-sm text-ink-2">
            {dialogDefinition ? dialogDefinition.description : ''} 参数写入面板自己的 jail 文件，不碰其他 fail2ban 配置。
          </p>
          {dialog ? (
            <div className="flex flex-col gap-3">
              {F2B_FIELDS.map((field, index) => (
                <Field key={field.key} data-invalid={dialog.errors[field.key] ? true : undefined}>
                  <FieldLabel htmlFor={'f2b-' + field.key}>
                    {field.label}（{field.unit}）
                  </FieldLabel>
                  <Input
                    id={'f2b-' + field.key}
                    type="number"
                    min={field.min}
                    max={field.max}
                    inputMode="numeric"
                    className="mono"
                    autoFocus={index === 0}
                    value={dialog.values[field.key]}
                    disabled={dialog.phase === 'run'}
                    aria-invalid={Boolean(dialog.errors[field.key])}
                    onChange={(event) =>
                      patchDialog({
                        values: { ...dialog.values, [field.key]: event.target.value },
                        errors: {},
                        error: null,
                      })
                    }
                  />
                  <span className="text-xs text-ink-3">{field.min}–{field.max}。</span>
                  {dialog.errors[field.key] ? <FieldError>{dialog.errors[field.key]}</FieldError> : null}
                </Field>
              ))}
              {dialog.error ? <p className="text-sm text-danger" role="alert">{dialog.error}</p> : null}
            </div>
          ) : null}
          <DialogFooter>
            <Button variant="outline" disabled={dialog?.phase === 'run'} onClick={closeDialog}>取消</Button>
            <Button disabled={dialog?.phase === 'run'} onClick={() => void submitDialog()}>
              {dialog?.phase === 'run' ? '提交中…' : adjusting ? '应用' : '启用'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {confirmDialog}
      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
    </section>
  )
}