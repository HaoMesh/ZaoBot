/* 访问页签（F-06c）：TLS 展示、两步验证、登录会话、IP 白名单。
 *
 * 判据来自 v1 `crates/server/web/js/pages/security/access.js`：
 * - TLS 只看 location.protocol，只展示不提供开关；
 * - 恢复码只在 enable 响应里出现一次；未勾选「我已保存」时对话框不能关；
 * - 关闭两步验证要密码 + 6 位验证码（或 10 位恢复码）；
 * - 当前会话不能从这里踢；踢全部保留当前；
 * - 白名单保存只提交 access.allow_cidrs，自锁 400 的原文留在输入框旁边。 */

import { useEffect, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  DownloadIcon,
  KeyRoundIcon,
  LaptopIcon,
  Loader2Icon,
  RefreshCwIcon,
  ShieldCheckIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Checkbox } from '@/components/ui/checkbox'
import { DataTable, type DataColumn } from '@/components/data-table'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldError, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import { StatusLamp } from '@/components/status-lamp'
import { useConfirm } from '@/components/confirm-dialog'
import { CopyTextButton } from './waf-common'
import { QrCode } from './qr-code'
import {
  ALLOW_CIDRS_KEY,
  ALLOW_EMPTY_HINT,
  ALLOW_LOOPBACK_HINT,
  ALLOW_PROXY_HINT,
  TLS_FILES_CMD,
  TLS_FINGERPRINT_HINT,
  TLS_SELFSIGNED_CMD,
  TLS_SELFSIGNED_NOTE,
  TLS_SWITCH_ABSENT,
  allowListValueFromItems,
  formatDateTime,
  isAnyTotpCode,
  normalizeCode,
  otherSessionCount,
  recoveryDownloadHref,
  relativeTime,
  sessionRows,
  tlsInfo,
  truncateUserAgent,
  useAccessSettings,
  useSessions,
  useTotpStatus,
  validateAllowList,
  type SessionRow,
} from '@/lib/access'
import { errorHint, errorMessage, errorText } from '@/lib/security'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

/* ============================================================
 * TLS
 * ============================================================ */

function TlsSection() {
  const info = tlsInfo(typeof window === 'undefined' ? '' : window.location.protocol)
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>TLS</CardTitle>
        <CardAction>
          <Badge variant="neutral">由启动参数控制</Badge>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        <div className="flex flex-wrap items-center gap-2">
          <StatusLamp tone={info.lamp} label={info.label} />
          {info.protocol ? <Badge variant="neutral" className="mono">{info.protocol}</Badge> : null}
        </div>
        <p className="text-sm text-ink-2">{TLS_SWITCH_ABSENT}</p>
        <p className="text-xs text-ink-3">{TLS_SELFSIGNED_NOTE}</p>
        <div className="flex flex-col gap-2">
          <div className="flex flex-wrap items-center gap-2 rounded-md border border-border bg-muted/30 p-2">
            <span className="text-xs text-ink-3">自签证书</span>
            <code className="mono min-w-0 flex-1 truncate text-xs">{TLS_SELFSIGNED_CMD}</code>
            <CopyTextButton text={TLS_SELFSIGNED_CMD} label="复制命令" />
          </div>
          <div className="flex flex-wrap items-center gap-2 rounded-md border border-border bg-muted/30 p-2">
            <span className="text-xs text-ink-3">上传证书</span>
            <code className="mono min-w-0 flex-1 truncate text-xs">{TLS_FILES_CMD}</code>
            <CopyTextButton text={TLS_FILES_CMD} label="复制命令" />
          </div>
        </div>
        <p className="text-xs text-ink-3">{TLS_FINGERPRINT_HINT}</p>
      </CardContent>
    </Card>
  )
}

/* ============================================================
 * 两步验证
 * ============================================================ */

type TotpDialog =
  | {
      kind: 'setup'
      step: 'password' | 'scan' | 'recovery'
      /** 当前密码只用于本次 setup/enable 再认证，成功启用后清空，不落任何存储。 */
      password: string
      secret: string
      uri: string
      code: string
      error: string | null
      codes: string[]
      checked: boolean
    }
  | {
      kind: 'disable'
      password: string
      code: string
      error: string | null
    }

function TotpSetupDialog({
  dialog,
  busy,
  canClose,
  onClose,
  onChange,
  onSubmit,
}: {
  dialog: Extract<TotpDialog, { kind: 'setup' }>
  busy: string | null
  canClose: boolean
  onClose: () => void
  onChange: (patch: Partial<Extract<TotpDialog, { kind: 'setup' }>>) => void
  onSubmit: () => void
}) {
  const recovery = dialog.step === 'recovery'
  const passwordStep = dialog.step === 'password'
  const starting = busy === 'totp-setup'
  const enabling = busy === 'totp-enable'
  const working = starting || enabling

  const footer = recovery ? (
    <Button
      disabled={!dialog.checked}
      title={dialog.checked ? undefined : '请先勾选「我已保存这 10 个恢复码」'}
      onClick={onClose}
    >
      我已保存，关闭
    </Button>
  ) : (
    <>
      <Button variant="outline" disabled={working} onClick={onClose}>取消</Button>
      <Button disabled={working} onClick={onSubmit}>
        {working ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
        {passwordStep ? (starting ? '验证中…' : '下一步') : (enabling ? '启用中…' : '启用')}
      </Button>
    </>
  )

  return (
    <Dialog open onOpenChange={(value) => { if (!value && canClose) onClose() }}>
      <DialogContent
        className="sm:max-w-md"
        showCloseButton={false}
        onEscapeKeyDown={(event) => {
          if (!canClose) event.preventDefault()
        }}
        onPointerDownOutside={(event) => {
          if (!canClose) event.preventDefault()
        }}
        onInteractOutside={(event) => {
          if (!canClose) event.preventDefault()
        }}
      >
        <DialogHeader>
          <DialogTitle>{recovery ? '保存恢复码' : '启用两步验证'}</DialogTitle>
          <DialogDescription className="sr-only">
            验证当前密码后，在验证器应用中添加账户并用 6 位验证码确认
          </DialogDescription>
        </DialogHeader>

        {passwordStep ? (
          <div className="flex flex-col gap-3">
            <p className="text-sm text-ink-2">
              启用两步验证会改变登录方式。请先输入当前密码，确认是你本人在操作。
            </p>
            <Field data-invalid={dialog.error ? true : undefined}>
              <FieldLabel htmlFor="totp-setup-password">当前密码</FieldLabel>
              <Input
                id="totp-setup-password"
                type="password"
                autoComplete="off"
                autoFocus
                value={dialog.password}
                disabled={working}
                onChange={(event) => onChange({ password: event.target.value, error: null })}
                onKeyDown={(event) => {
                  if (event.key === 'Enter') {
                    event.preventDefault()
                    onSubmit()
                  }
                }}
              />
              {dialog.error ? <FieldError>{dialog.error}</FieldError> : null}
            </Field>
          </div>
        ) : null}

        {dialog.step === 'scan' ? (
          <div className="flex flex-col gap-3">
            <p className="text-sm text-ink-2">
              在验证器应用里扫描二维码；也可以手动输入下面的密钥，或使用 otpauth URI。然后输入应用显示的 6 位验证码。
            </p>
            <div className="flex justify-center">
              <QrCode text={dialog.uri} />
            </div>
            <div className="flex flex-col gap-1 rounded-md border border-border p-2">
              <span className="text-xs text-ink-3">密钥（base32）</span>
              <div className="flex flex-wrap items-center gap-2">
                <code className="mono min-w-0 flex-1 break-all text-xs">{dialog.secret}</code>
                <CopyTextButton text={dialog.secret} label="复制密钥" />
              </div>
            </div>
            <div className="flex flex-col gap-1 rounded-md border border-border p-2">
              <span className="text-xs text-ink-3">otpauth URI</span>
              <div className="flex flex-wrap items-center gap-2">
                <code className="mono min-w-0 flex-1 break-all text-xs">{dialog.uri}</code>
                <CopyTextButton text={dialog.uri} label="复制 URI" />
              </div>
            </div>
            <Field data-invalid={dialog.error ? true : undefined}>
              <FieldLabel htmlFor="totp-setup-code">6 位验证码</FieldLabel>
              <Input
                id="totp-setup-code"
                className="mono"
                inputMode="numeric"
                autoComplete="one-time-code"
                maxLength={6}
                autoFocus
                value={dialog.code}
                onChange={(event) => onChange({ code: event.target.value, error: null })}
                onKeyDown={(event) => {
                  if (event.key === 'Enter') {
                    event.preventDefault()
                    onSubmit()
                  }
                }}
              />
              {dialog.error ? <FieldError>{dialog.error}</FieldError> : null}
            </Field>
          </div>
        ) : null}

        {recovery ? (
          <div className="flex flex-col gap-3">
            <p className="text-sm text-ink-2" role="status">
              两步验证已启用。恢复码只显示这一次，请立即保存。
            </p>
            <ol className="mono grid max-h-[220px] grid-cols-1 gap-1 overflow-y-auto rounded-md border border-border bg-muted/30 p-2 text-sm sm:grid-cols-2">
              {dialog.codes.map((code, index) => (
                <li key={'code-' + index}>{code}</li>
              ))}
            </ol>
            <div className="flex flex-wrap items-center gap-2">
              <CopyTextButton text={dialog.codes.join('\n')} label="复制全部" />
              <Button variant="ghost" size="sm" asChild>
                <a href={recoveryDownloadHref(dialog.codes)} download="zaobot-recovery-codes.txt">
                  <DownloadIcon data-icon="inline-start" />
                  下载 .txt
                </a>
              </Button>
            </div>
            <label className="flex items-center gap-2 text-sm text-ink-2">
              <Checkbox
                checked={dialog.checked}
                onCheckedChange={(value) => onChange({ checked: value === true })}
                aria-label="我已保存这 10 个恢复码"
              />
              我已保存这 10 个恢复码
            </label>
          </div>
        ) : null}

        <DialogFooter>{footer}</DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function TotpDisableDialog({
  dialog,
  busy,
  onChange,
  onClose,
  onSubmit,
}: {
  dialog: Extract<TotpDialog, { kind: 'disable' }>
  busy: string | null
  onChange: (patch: Partial<Extract<TotpDialog, { kind: 'disable' }>>) => void
  onClose: () => void
  onSubmit: () => void
}) {
  const working = busy === 'totp-disable'
  return (
    <Dialog open onOpenChange={(value) => { if (!value && !working) onClose() }}>
      <DialogContent className="sm:max-w-sm" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>关闭两步验证</DialogTitle>
          <DialogDescription className="sr-only">验证密码与验证码后关闭两步验证</DialogDescription>
        </DialogHeader>
        <p className="text-sm text-ink-2">
          关闭后会清空全部恢复码，之后只用密码登录。本次操作需要同时验证密码和验证码。
        </p>
        <Field>
          <FieldLabel htmlFor="totp-disable-password">密码</FieldLabel>
          <Input
            id="totp-disable-password"
            type="password"
            autoComplete="current-password"
            autoFocus
            value={dialog.password}
            disabled={working}
            onChange={(event) => onChange({ password: event.target.value, error: null })}
          />
        </Field>
        <Field>
          <FieldLabel htmlFor="totp-disable-code">验证码</FieldLabel>
          <Input
            id="totp-disable-code"
            className="mono"
            autoComplete="one-time-code"
            value={dialog.code}
            disabled={working}
            onChange={(event) => onChange({ code: event.target.value, error: null })}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault()
                onSubmit()
              }
            }}
          />
          <span className="text-xs text-ink-3">6 位数字，或 10 位恢复码（连字符、空格可忽略）。</span>
        </Field>
        {dialog.error ? <p className="text-sm text-danger" role="alert">{dialog.error}</p> : null}
        <DialogFooter>
          <Button variant="outline" disabled={working} onClick={onClose}>取消</Button>
          <Button variant="danger" disabled={working} onClick={onSubmit}>
            {working ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
            {working ? '关闭中…' : '关闭两步验证'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ============================================================
 * 会话
 * ============================================================ */

function SessionsSection({
  sessionsQuery,
  busy,
  onRevoke,
  onRevokeAll,
}: {
  sessionsQuery: ReturnType<typeof useSessions>
  busy: string | null
  onRevoke: (row: SessionRow) => void
  onRevokeAll: () => void
}) {
  const rows = sessionRows(sessionsQuery.data ? sessionsQuery.data.items : [])

  const columns: Array<DataColumn<SessionRow>> = [
    {
      key: 'created_at',
      title: '创建时间',
      truncate: 'mid',
      render: (row) => <span className="mono text-xs">{formatDateTime(row.created_at)}</span>,
    },
    {
      key: 'last_seen_at',
      title: '最后活动',
      truncate: 'short',
      render: (row) => <span title={formatDateTime(row.last_seen_at)}>{relativeTime(row.last_seen_at)}</span>,
    },
    {
      key: 'ip',
      title: 'IP',
      truncate: 'id',
      render: (row) => <span className="mono">{row.ip || '—'}</span>,
    },
    {
      key: 'user_agent',
      title: '客户端',
      truncate: 'long',
      titleValue: (row) => row.user_agent || undefined,
      render: (row) => (
        <span className="text-ink-2" title={row.user_agent || undefined}>
          {truncateUserAgent(row.user_agent) || '—'}
        </span>
      ),
    },
    {
      key: 'current',
      title: '状态',
      render: (row) => (row.current ? <Badge variant="ok">当前</Badge> : <Badge variant="muted">其他</Badge>),
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[88px] text-right',
      render: (row) => (
        <Button
          size="sm"
          variant="ghost"
          disabled={row.current || (Boolean(busy) && busy !== 'session-revoke')}
          title={row.current ? '当前会话不能从这里退出；请在其他设备上操作。' : undefined}
          onClick={() => onRevoke(row)}
        >
          {busy === 'session-revoke' && !row.current ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
          退出
        </Button>
      ),
    },
  ]

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>
          会话 <span className="text-xs font-normal text-ink-3">{rows.length} 个</span>
        </CardTitle>
        <CardAction>
          <div className="flex flex-wrap items-center gap-2">
            <Button size="sm" variant="outline" disabled={Boolean(busy)} onClick={() => void sessionsQuery.refetch()}>
              <RefreshCwIcon data-icon="inline-start" className={sessionsQuery.isFetching ? 'animate-spin' : undefined} />
              刷新
            </Button>
            <Button size="sm" variant="outline" disabled={Boolean(busy)} onClick={onRevokeAll}>
              <LaptopIcon data-icon="inline-start" />
              退出其他所有会话
            </Button>
          </div>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-2 p-0">
        <p className="px-4 pt-3 text-xs text-ink-3">列表里带「当前」的是这个浏览器；当前会话不能从这里退出。</p>
        {sessionsQuery.error && !sessionsQuery.data ? (
          <div className="p-4">
            <Alert variant="destructive">
              <AlertTitle>读取会话失败</AlertTitle>
              <AlertDescription>{errorText(sessionsQuery.error)}</AlertDescription>
              <AlertAction>
                <Button size="sm" variant="outline" onClick={() => void sessionsQuery.refetch()}>重试</Button>
              </AlertAction>
            </Alert>
          </div>
        ) : null}
        {sessionsQuery.data ? (
          <DataTable
            columns={columns}
            rows={rows}
            rowKey={(row) => row.key}
            caption="登录会话"
            empty="没有活跃会话"
          />
        ) : sessionsQuery.isPending ? (
          <p className="px-4 pb-4 text-sm text-ink-3" role="status">正在读取会话…</p>
        ) : null}
      </CardContent>
    </Card>
  )
}

/* ============================================================
 * IP 白名单
 * ============================================================ */

function AllowListSection({
  settingsQuery,
  text,
  error,
  notice,
  password,
  passwordError,
  busy,
  onText,
  onPassword,
  onSave,
}: {
  settingsQuery: ReturnType<typeof useAccessSettings>
  text: string | null
  error: string | null
  notice: string | null
  password: string
  passwordError: string | null
  busy: string | null
  onText: (value: string) => void
  onPassword: (value: string) => void
  onSave: () => void
}) {
  const notLoaded = text == null
  const loadError = settingsQuery.error && notLoaded

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>IP 白名单</CardTitle>
        <CardAction>
          <Button
            size="sm"
            disabled={notLoaded || Boolean(busy)}
            title={notLoaded ? '还没读到当前白名单，先刷新一次。' : undefined}
            onClick={onSave}
          >
            {busy === 'allow-save' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
            {busy === 'allow-save' ? '保存中…' : '保存'}
          </Button>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        <p className="text-xs text-ink-3">逗号、空格或换行分隔都可以；保存时归一成逗号分隔。</p>
        {settingsQuery.error && !loadError ? (
          <Alert variant="warning">
            <AlertTitle>设置刷新失败，白名单草稿未受影响</AlertTitle>
            <AlertDescription>{errorText(settingsQuery.error)}</AlertDescription>
          </Alert>
        ) : null}
        {loadError ? (
          <Alert variant="destructive">
            <AlertTitle>读取设置失败</AlertTitle>
            <AlertDescription>{errorText(settingsQuery.error)}</AlertDescription>
            <AlertAction>
              <Button size="sm" variant="outline" onClick={() => void settingsQuery.refetch()}>重试</Button>
            </AlertAction>
          </Alert>
        ) : null}
        <Field data-invalid={error ? true : undefined}>
          <FieldLabel htmlFor="access-allow">允许的来源</FieldLabel>
          <Textarea
            id="access-allow"
            className="mono min-h-[120px]"
            rows={5}
            value={text == null ? '' : text}
            disabled={busy === 'allow-save' || notLoaded}
            aria-invalid={Boolean(error)}
            placeholder="10.0.0.0/8, 192.168.1.0/24"
            onChange={(event) => onText(event.target.value)}
          />
          <span className="text-xs text-ink-3">留空表示不限制来源。修改后立即按新名单判定，不需要重启。</span>
          {error ? <FieldError role="alert">{error}</FieldError> : null}
        </Field>
        <Field data-invalid={passwordError ? true : undefined}>
          <FieldLabel htmlFor="access-allow-password">当前密码</FieldLabel>
          <Input
            id="access-allow-password"
            type="password"
            autoComplete="off"
            value={password}
            disabled={busy === 'allow-save' || notLoaded}
            aria-invalid={Boolean(passwordError)}
            onChange={(event) => onPassword(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault()
                onSave()
              }
            }}
          />
          <span className="text-xs text-ink-3">白名单决定谁能访问面板，保存前需要验证当前密码。</span>
          {passwordError ? <FieldError role="alert">{passwordError}</FieldError> : null}
        </Field>
        <ul className="flex list-disc flex-col gap-1 pl-5 text-xs text-ink-3">
          <li>{ALLOW_LOOPBACK_HINT}</li>
          <li>{ALLOW_EMPTY_HINT}</li>
          <li>{ALLOW_PROXY_HINT}</li>
        </ul>
        {notice ? <p className="text-xs text-ok" role="status">{notice}</p> : null}
      </CardContent>
    </Card>
  )
}

/* ============================================================
 * 页签
 * ============================================================ */

export function AccessTab({ active = false }: { active?: boolean }) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const totpQuery = useTotpStatus(active)
  const sessionsQuery = useSessions(active)
  const settingsQuery = useAccessSettings(active)

  const [busy, setBusy] = useState<string | null>(null)
  const [dialog, setDialog] = useState<TotpDialog | null>(null)
  const [actionError, setActionError] = useState<{ title: string; message: string; hint?: string | null } | null>(null)
  const [allowText, setAllowText] = useState<string | null>(null)
  const [allowError, setAllowError] = useState<string | null>(null)
  const [allowNotice, setAllowNotice] = useState<string | null>(null)
  /* 再认证密码只活在内存里；保存/启用成功后立刻清空，不写 localStorage。 */
  const [allowPassword, setAllowPassword] = useState('')
  const [allowPasswordError, setAllowPasswordError] = useState<string | null>(null)

  const totp = totpQuery.data
  const totpEnabled = Boolean(totp && totp.enabled === true)

  /* 白名单只在第一次读到设置时填入；用户改过之后刷新不覆盖草稿。 */
  useEffect(() => {
    if (allowText !== null || !settingsQuery.data) return
    const value = allowListValueFromItems(settingsQuery.data.items)
    setAllowText(value)
  }, [allowText, settingsQuery.data])

  function setActionErrorFrom(error: unknown, title: string) {
    setActionError({ title, message: errorMessage(error), hint: errorHint(error) })
  }

  /* ---------- 两步验证 ---------- */

  async function openSetup() {
    if (busy || dialog) return
    setActionError(null)
    setDialog({
      kind: 'setup',
      step: 'password',
      password: '',
      secret: '',
      uri: '',
      code: '',
      error: null,
      codes: [],
      checked: false,
    })
  }

  function patchSetup(patch: Partial<Extract<TotpDialog, { kind: 'setup' }>>) {
    setDialog((current) => {
      if (!current || current.kind !== 'setup') return current
      return { ...current, ...patch }
    })
  }

  /** 第一步：验证当前密码并生成密钥。密码随后还要用于 enable。 */
  async function submitSetupPassword() {
    if (busy || !dialog || dialog.kind !== 'setup' || dialog.step !== 'password') return
    const password = String(dialog.password == null ? '' : dialog.password)
    if (!password) {
      patchSetup({ error: '请输入当前密码' })
      return
    }
    setBusy('totp-setup')
    patchSetup({ error: null })
    try {
      const data = await api.post<{ secret?: string; uri?: string }>('/auth/totp/setup', { password })
      patchSetup({
        step: 'scan',
        secret: String(data && data.secret ? data.secret : ''),
        uri: String(data && data.uri ? data.uri : ''),
        error: null,
      })
    } catch (error) {
      patchSetup({ error: errorText(error) })
    } finally {
      setBusy(null)
    }
  }

  async function submitSetupCode() {
    if (busy || !dialog || dialog.kind !== 'setup' || dialog.step !== 'scan') return
    const code = normalizeCode(dialog.code)
    if (!/^\d{6}$/.test(code)) {
      patchSetup({ error: '请输入 6 位验证码' })
      return
    }
    setBusy('totp-enable')
    patchSetup({ error: null })
    try {
      const data = await api.post<{ recovery_codes?: unknown[] }>(
        '/auth/totp/enable',
        { password: dialog.password, code },
        { auth: false },
      )
      const codes = data && Array.isArray(data.recovery_codes)
        ? data.recovery_codes.map((item) => String(item))
        : []
      // 密码只用于本次再认证：启用成功后立即从对话框状态里清掉。
      patchSetup({ step: 'recovery', codes, checked: false, code: '', password: '', error: null })
      await totpQuery.refetch()
    } catch (error) {
      patchSetup({ error: errorText(error) })
    } finally {
      setBusy(null)
    }
  }

  function submitSetup() {
    if (!dialog || dialog.kind !== 'setup') return
    if (dialog.step === 'password') void submitSetupPassword()
    else if (dialog.step === 'scan') void submitSetupCode()
  }

  /** 恢复码阶段未勾选时不能关闭：这是它们唯一一次出现在界面上。 */
  const setupCanClose = (() => {
    if (!dialog || dialog.kind !== 'setup') return true
    if (busy === 'totp-setup' || busy === 'totp-enable') return false
    return !(dialog.step === 'recovery' && !dialog.checked)
  })()

  function closeDialog() {
    if (busy === 'totp-setup' || busy === 'totp-enable' || busy === 'totp-disable') return
    if (dialog && dialog.kind === 'setup' && dialog.step === 'recovery' && !dialog.checked) return
    setDialog(null)
  }

  function openDisable() {
    if (busy || dialog) return
    setActionError(null)
    setDialog({ kind: 'disable', password: '', code: '', error: null })
  }

  function patchDisable(patch: Partial<Extract<TotpDialog, { kind: 'disable' }>>) {
    setDialog((current) => {
      if (!current || current.kind !== 'disable') return current
      return { ...current, ...patch }
    })
  }

  async function submitDisable() {
    if (busy || !dialog || dialog.kind !== 'disable') return
    const password = String(dialog.password == null ? '' : dialog.password)
    const code = normalizeCode(dialog.code)
    if (!password) {
      patchDisable({ error: '请输入密码' })
      return
    }
    if (!isAnyTotpCode(code)) {
      patchDisable({ error: '请输入 6 位验证码或 10 位恢复码' })
      return
    }
    setBusy('totp-disable')
    patchDisable({ error: null })
    try {
      await api.post('/auth/totp/disable', { password, code }, { auth: false })
      setDialog(null)
      toast.success('两步验证已关闭')
      await totpQuery.refetch()
    } catch (error) {
      patchDisable({ error: errorText(error) })
    } finally {
      setBusy(null)
    }
  }

  /* ---------- 会话 ---------- */

  async function revokeSession(row: SessionRow) {
    if (!row || row.current || busy) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '退出这个会话',
      body: '将退出 ' + (row.ip || '未知地址') + ' 上的会话'
        + (row.user_agent ? '（' + truncateUserAgent(row.user_agent) + '）' : '') + '。',
      confirmLabel: '退出',
    })
    if (!confirmed) return
    setBusy('session-revoke')
    setActionError(null)
    try {
      await api.del('/auth/sessions/' + encodeURIComponent(row.id))
      toast.success('会话已退出')
      await sessionsQuery.refetch()
    } catch (error) {
      toast.error('退出会话失败：' + errorMessage(error))
      setActionErrorFrom(error, '退出会话失败')
    } finally {
      setBusy(null)
    }
  }

  async function revokeOtherSessions() {
    if (busy) return
    const count = otherSessionCount(sessionsQuery.data ? sessionsQuery.data.items : [])
    const confirmed = await confirm({
      tone: 'danger',
      title: '退出其他所有会话',
      body: '将退出除当前会话外的全部 ' + count + ' 个会话。当前浏览器保持登录。',
      confirmLabel: '全部退出',
    })
    if (!confirmed) return
    setBusy('session-revoke-all')
    setActionError(null)
    try {
      const data = await api.del<{ revoked?: number }>('/auth/sessions')
      const revoked = data && data.revoked !== undefined ? Number(data.revoked) : 0
      toast.success('已退出 ' + revoked + ' 个其他会话')
      await sessionsQuery.refetch()
    } catch (error) {
      toast.error('退出会话失败：' + errorMessage(error))
      setActionErrorFrom(error, '退出其他会话失败')
    } finally {
      setBusy(null)
    }
  }

  /* ---------- 白名单 ---------- */

  async function saveAllow() {
    if (busy || allowText == null) return
    const checked = validateAllowList(allowText)
    if (checked.error) {
      setAllowError(checked.error)
      setAllowNotice(null)
      return
    }
    if (!allowPassword) {
      setAllowPasswordError('请输入当前密码')
      setAllowNotice(null)
      return
    }
    setBusy('allow-save')
    setAllowError(null)
    setAllowPasswordError(null)
    setAllowNotice(null)
    try {
      await api.put('/settings', {
        values: { [ALLOW_CIDRS_KEY]: checked.normalized },
        password: allowPassword,
      })
      setAllowText(checked.normalized)
      setAllowPassword('')
      setAllowNotice('白名单已保存')
      toast.success('IP 白名单已保存')
      await queryClient.invalidateQueries({ queryKey: ['access', 'settings'] })
    } catch (error) {
      const body = error && typeof error === 'object' ? (error as { body?: unknown }).body : null
      const code = body && typeof body === 'object' ? (body as { code?: unknown }).code : null
      if (code === 'reauth_failed') {
        /* 密码错：提示留在密码框旁边，输入框内容保留以便重试。 */
        setAllowPasswordError(errorText(error))
      } else {
        /* 自锁保护等 400：原文必须留在输入框旁边，用户才知道为什么没保存。 */
        setAllowError(errorText(error))
      }
    } finally {
      setBusy(null)
    }
  }

  return (
    <div className="flex flex-col gap-4">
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

      <TlsSection />

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>两步验证</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          {totpQuery.error && totp ? (
            <Alert variant="warning">
              <AlertTitle>刷新失败，显示的是上次的两步验证状态</AlertTitle>
              <AlertDescription>{errorText(totpQuery.error)}</AlertDescription>
            </Alert>
          ) : null}
          {totpQuery.error && !totp ? (
            <Alert variant="destructive">
              <AlertTitle>读取两步验证状态失败</AlertTitle>
              <AlertDescription>{errorText(totpQuery.error)}</AlertDescription>
              <AlertAction>
                <Button size="sm" variant="outline" onClick={() => void totpQuery.refetch()}>重试</Button>
              </AlertAction>
            </Alert>
          ) : null}
          {!totp && totpQuery.isPending ? (
            <p className="text-sm text-ink-3" role="status">正在读取两步验证状态…</p>
          ) : null}
          {totp && !totpEnabled ? (
            <div className="flex flex-col gap-3">
              <div className="flex flex-wrap items-center gap-2">
                <StatusLamp tone="off" label="未启用" />
                <span className="text-sm text-ink-2">只用密码登录。开启后，登录需要再输入验证器应用里的 6 位验证码。</span>
              </div>
              <div>
                <Button
                  size="sm"
                  disabled={busy === 'totp-setup'}
                  onClick={() => void openSetup()}
                >
                  <ShieldCheckIcon data-icon="inline-start" />
                  {busy === 'totp-setup' ? '生成密钥中…' : '启用两步验证…'}
                </Button>
              </div>
            </div>
          ) : null}
          {totp && totpEnabled ? (
            <div className="flex flex-col gap-3">
              <div className="flex flex-wrap items-center gap-2">
                <StatusLamp tone="ok" label="已启用" />
                <span className="text-sm text-ink-2">登录时需要验证器应用里的 6 位验证码，或一个恢复码。</span>
              </div>
              <div className="flex items-baseline gap-2">
                <span className="text-xs text-ink-3">剩余恢复码</span>
                <span className="num text-sm">{totp.recovery_left == null ? 0 : totp.recovery_left}</span>
              </div>
              <p className="text-xs text-ink-3">关闭两步验证会清空全部恢复码；修改密码会踢掉所有会话。</p>
              <div>
                <Button size="sm" variant="danger" onClick={openDisable}>
                  <KeyRoundIcon data-icon="inline-start" />
                  关闭两步验证…
                </Button>
              </div>
            </div>
          ) : null}
        </CardContent>
      </Card>

      <SessionsSection
        sessionsQuery={sessionsQuery}
        busy={busy}
        onRevoke={(row) => void revokeSession(row)}
        onRevokeAll={() => void revokeOtherSessions()}
      />

      <AllowListSection
        settingsQuery={settingsQuery}
        text={allowText}
        error={allowError}
        notice={allowNotice}
        password={allowPassword}
        passwordError={allowPasswordError}
        busy={busy}
        onText={(value) => {
          setAllowText(value)
          setAllowError(null)
          setAllowNotice(null)
        }}
        onPassword={(value) => {
          setAllowPassword(value)
          setAllowPasswordError(null)
        }}
        onSave={() => void saveAllow()}
      />

      {dialog && dialog.kind === 'setup' ? (
        <TotpSetupDialog
          dialog={dialog}
          busy={busy}
          canClose={setupCanClose}
          onClose={closeDialog}
          onChange={patchSetup}
          onSubmit={submitSetup}
        />
      ) : null}

      {dialog && dialog.kind === 'disable' ? (
        <TotpDisableDialog
          dialog={dialog}
          busy={busy}
          onChange={patchDisable}
          onClose={closeDialog}
          onSubmit={() => void submitDisable()}
        />
      ) : null}

      {confirmDialog}
    </div>
  )
}