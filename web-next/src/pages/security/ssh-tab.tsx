/* SSH 安全页签（F-06c）：状态、加固、端口与 root 公钥，下方是防爆破。
 *
 * 数据：GET /api/ssh/status（只读）+ GET /api/security 的 SSH 事实（配置 vs 生效）。
 * 写操作全部走内置剧本，并且 dryThenRun（预演成功才执行）：
 *   ssh_port_set / ssh_harden / ssh_key_add / ssh_key_remove。
 * 来源 IP 白名单只是 ssh_harden 的 allowed_sources 参数（空列表发 none 哨兵清空），
 * 不新增写端点。
 *
 * 三条锁死防护在前端先挡一次（后端还会硬拒绝）：
 * 1. 密码登录设为 no 且 root 没有公钥；
 * 2. 密码登录已关闭时删除最后一把公钥；
 * 3. 加固没有变化时不发确认、不发请求（只提交差集）。 */

import { useState } from 'react'
import type { ReactNode } from 'react'
import { useNavigate } from 'react-router'
import { useQueryClient } from '@tanstack/react-query'
import {
  KeyRoundIcon,
  Loader2Icon,
  PlusIcon,
  RefreshCwIcon,
  ShieldIcon,
  Trash2Icon,
  XIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { DataTable, type DataColumn } from '@/components/data-table'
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
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { Textarea } from '@/components/ui/textarea'
import { useConfirm } from '@/components/confirm-dialog'
import { RunReportDialog } from '@/components/run-report-dialog'
import { StatusLamp } from '@/components/status-lamp'
import { failureText, type RunRecord } from '@/lib/runs'
import { statusInfo, useServiceDetail } from '@/lib/system-services'
import {
  DEFAULT_TAG_TITLE,
  MISSING_CONF_TITLE,
  displayValue,
  errorHint,
  errorMessage,
  errorText,
  sshRows,
  useSecurityReport,
  useSecurityRescan,
  type SshRow,
} from '@/lib/security'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  ALLOWED_SOURCES_MAX,
  HARDEN_FIELDS,
  allowedSourceAddError,
  allowedSourcesConfirmBody,
  allowedSourcesList,
  allowedSourcesParam,
  authStateText,
  deleteKeyConfirmBody,
  f2bBanConfirmBody,
  hardenBaseline,
  hardenChangeText,
  hardenChanges,
  hardenParams,
  keyType,
  lastKeyLocked,
  noRootKeys,
  portConfirmText,
  pubkeyError,
  rootLoginText,
  sshHostPrivate,
  sshLoginBannable,
  sshLoginKind,
  sshPortError,
  sshSessionBannable,
  sshSessionBanned,
  truncateKey,
  useFail2banBanned,
  useFail2banStatus,
  useSshKeys,
  useSshLogins,
  useSshSessions,
  useSshStatus,
  useSshUsers,
  type HardenValues,
  type SshLoginEvent,
  type SshSession,
  type SshStatus,
  type SshUser,
} from '@/lib/ssh'
import { SshFail2ban } from './ssh-fail2ban'

function StatusItem({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-0.5">
      <span className="text-xs text-ink-3">{label}</span>
      <span className="min-w-0 truncate text-sm text-ink">{children}</span>
    </div>
  )
}

type SshDialog =
  | {
      kind: 'port'
      port: string
      fieldError: string | null
      error: string | null
      phase: 'run' | null
    }
  | {
      kind: 'harden'
      baseline: HardenValues
      values: HardenValues
      error: string | null
      phase: 'run' | null
    }
  | {
      kind: 'key-add'
      user: string
      pubkey: string
      fieldError: string | null
      error: string | null
      phase: 'run' | null
    }

/* ---------- 顶部服务卡 ---------- */

function SshStatusCard({
  item,
  busy,
  serviceState,
  serviceNote,
  loginSuccess,
  loginFailures,
  onRefresh,
}: {
  item: SshStatus
  busy: string | null
  serviceState: { label: string; tone: 'ok' | 'warn' | 'danger' | 'muted' | 'unknown' } | null
  serviceNote?: string | null
  loginSuccess: unknown
  loginFailures: unknown
  onRefresh: () => void
}) {
  const refreshBusy = busy === 'refresh'
  const stateTitle = serviceState
    ? undefined
    : (serviceNote || '系统服务接口没有返回这个 unit 的状态。')

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>SSH 服务</CardTitle>
        <CardAction>
          <Button size="sm" variant="outline" disabled={Boolean(busy) && !refreshBusy} onClick={onRefresh}>
            <RefreshCwIcon data-icon="inline-start" className={refreshBusy ? 'animate-spin' : undefined} />
            刷新
          </Button>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-4 p-4 lg:flex-row lg:items-stretch">
        <div className="flex min-w-0 flex-1 flex-col gap-3">
          <div className="grid grid-cols-2 gap-x-6 gap-y-3 sm:grid-cols-4">
            <StatusItem label="服务状态">
              <span title={stateTitle}>
                <StatusLamp
                  tone={serviceState ? serviceState.tone : 'unknown'}
                  label={serviceState ? serviceState.label : '—'}
                />
              </span>
            </StatusItem>
            <StatusItem label="服务"><span className="mono">{item.service || '—'}</span></StatusItem>
            <StatusItem label="端口"><span className="mono">{item.port == null ? '—' : item.port}</span></StatusItem>
            <StatusItem label="配置来源"><span className="mono">{item.source || '—'}</span></StatusItem>
          </div>
          <div className="grid grid-cols-1 gap-x-6 gap-y-3 sm:grid-cols-3">
            <StatusItem label="允许 root 登录"><span className="mono">{rootLoginText(item.permit_root_login)}</span></StatusItem>
            <StatusItem label="密码登录">{authStateText(item.password_authentication)}</StatusItem>
            <StatusItem label="公钥登录">{authStateText(item.pubkey_authentication)}</StatusItem>
          </div>
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <span className="mono min-w-0 truncate text-xs text-ink-3" title={item.config_file || undefined}>
              {item.config_file || '—'}
            </span>
            {item.dropin_used ? (
              <Badge variant="neutral" className="mono" title="写入了 /etc/ssh/sshd_config.d/00-zaobot.conf">drop-in</Badge>
            ) : null}
          </div>
          {item.keys_error ? (
            <Alert variant="warning" className="min-w-0">
              <AlertTitle>无法读取 authorized_keys</AlertTitle>
              <AlertDescription className="break-all">
                {item.keys_error}；公钥列表为空。其余 SSH 状态与登录方式不受影响。
              </AlertDescription>
            </Alert>
          ) : null}
        </div>
        <div className="grid grid-cols-2 gap-3 lg:w-[220px] lg:shrink-0 lg:grid-cols-1 lg:border-l lg:border-border lg:pl-4">
          <div className="flex min-w-0 flex-col gap-0.5 rounded-lg border border-border p-3 lg:border-0 lg:p-0">
            <span className="text-xs text-ink-3">登录成功</span>
            <span className="num text-lg leading-tight font-semibold">{displayValue(loginSuccess)}</span>
          </div>
          <div className="flex min-w-0 flex-col gap-0.5 rounded-lg border border-border p-3 lg:border-0 lg:p-0">
            <span className="text-xs text-ink-3">登录失败</span>
            <span className="num text-lg leading-tight font-semibold">{displayValue(loginFailures)}</span>
          </div>
        </div>
      </CardContent>
    </Card>
  )
}

/* ---------- SSH 子页签 ---------- */

const SSH_SECTIONS = [
  { id: 'basics', label: '基础设置' },
  { id: 'keys', label: '系统账号管理' },
  { id: 'login', label: '登录日志' },
] as const

type SshSection = (typeof SSH_SECTIONS)[number]['id']

function normalizeSshSection(value: unknown): SshSection {
  return value === 'keys' || value === 'login' ? value : 'basics'
}

function AuthSwitchRow({
  label,
  state,
  checked,
}: {
  label: string
  state: string
  checked: boolean
}) {
  return (
    <div className="flex items-center justify-between gap-3 rounded-lg border border-border px-3 py-2">
      <div className="flex min-w-0 flex-col">
        <span className="text-sm text-ink">{label}</span>
        <span className="text-xs text-ink-3">{state}</span>
      </div>
      <Switch
        size="sm"
        checked={checked}
        disabled
        aria-label={label + '当前状态'}
      />
    </div>
  )
}

function SshHardeningCard({
  item,
  busy,
  onOpenPort,
  onOpenHarden,
}: {
  item: SshStatus
  busy: string | null
  onOpenPort: () => void
  onOpenHarden: () => void
}) {
  const anyBusy = busy !== null
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>登录与加固</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
          <AuthSwitchRow
            label="密码登录"
            state={authStateText(item.password_authentication)}
            checked={item.password_authentication === 'yes'}
          />
          <AuthSwitchRow
            label="公钥登录"
            state={authStateText(item.pubkey_authentication)}
            checked={item.pubkey_authentication === 'yes'}
          />
          <div className="flex items-center justify-between gap-3 rounded-lg border border-border px-3 py-2">
            <div className="flex min-w-0 flex-col">
              <span className="text-sm text-ink">root 登录</span>
              <span className="mono text-xs text-ink-3">{rootLoginText(item.permit_root_login)}</span>
            </div>
            <Badge variant={item.permit_root_login === 'yes' ? 'warn' : 'neutral'}>
              {rootLoginText(item.permit_root_login)}
            </Badge>
          </div>
        </div>
        <p className="text-xs text-ink-3">
          开关只展示当前生效值，不能直接点；修改请走「加固设置…」，会由后端自动预检、备份、校验后 reload。
        </p>
        <div className="flex flex-wrap gap-2">
          <Button disabled={anyBusy} title={anyBusy ? '另一个操作正在进行。' : undefined} onClick={onOpenPort}>
            修改端口…
          </Button>
          <Button disabled={anyBusy} title={anyBusy ? '另一个操作正在进行。' : undefined} onClick={onOpenHarden}>
            <ShieldIcon data-icon="inline-start" />
            加固设置…
          </Button>
        </div>
      </CardContent>
    </Card>
  )
}

/* 来源 IP 白名单：面板写进 sshd 的 AllowUsers CIDR 列表（ssh_harden 的 allowed_sources）。
 * 列表按草稿编辑：添加/移除只改本地，保存时整份提交（换行分隔；空列表发 `none`
 * 哨兵清空——后端把空串当作「不改」）。与 fail2ban 的信任 IP 语义相反：这里真的
 * 限制 SSH 登录来源。保存沿用 ssh_harden 的防失联回滚（窗口内没有新的面板/SSH
 * 登录会自动恢复原配置），主机自带 AllowUsers/AllowGroups 时由后端拒绝，原因
 * 原样显示在卡片里。 */
function SshAllowedSourcesCard({
  item,
  busy,
  onSaved,
}: {
  item: SshStatus
  busy: string | null
  onSaved: () => Promise<void>
}) {
  const { runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const current = allowedSourcesList(item)
  const [draft, setDraft] = useState<string[] | null>(null)
  const [input, setInput] = useState('')
  const [fieldError, setFieldError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [actionError, setActionError] = useState<{ title: string; message: string; hint?: string | null } | null>(null)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)

  const sources = draft ?? current
  const disabled = saving || busy !== null

  function addSource() {
    if (disabled) return
    const message = allowedSourceAddError(sources, input)
    if (message) {
      setFieldError(message)
      return
    }
    setDraft([...sources, input.trim()])
    setInput('')
    setFieldError(null)
    setNotice(null)
  }

  function removeSource(source: string) {
    if (disabled) return
    setDraft(sources.filter((entry) => entry !== source))
    setFieldError(null)
    setNotice(null)
  }

  async function save() {
    if (disabled) return
    const list = [...sources]
    const confirmed = await confirm({
      tone: 'danger',
      title: '保存 SSH 来源白名单',
      body: allowedSourcesConfirmBody(list),
      confirmLabel: '保存',
    })
    if (!confirmed) return
    setSaving(true)
    setActionError(null)
    setNotice(null)
    try {
      /* 只提交 allowed_sources；其余加固项不传，避免用空值覆盖当前配置。
       * 空列表由 helper 换成 `none` 哨兵清空（后端把空串当作「不改」）。
       * 当前密码由 runs 的全局再认证兜底（预演永远不带密码）。 */
      const result = await runs.dryThenRun('ssh_harden', { allowed_sources: allowedSourcesParam(list) })
      if (!result.ok) {
        const message = failureText(result.run)
        setActionError({ title: '保存来源白名单失败', message })
        setRunReport(result.run)
        toast.error('保存来源白名单失败：' + message)
        return
      }
      setDraft(list)
      setFieldError(null)
      setNotice('来源白名单已保存')
      toast.success('来源白名单已保存')
      await onSaved()
    } catch (error) {
      setActionError({ title: '保存来源白名单失败', message: errorMessage(error), hint: errorHint(error) })
      toast.error('保存来源白名单失败：' + errorMessage(error))
    } finally {
      setSaving(false)
    }
  }

  return (
    <>
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>来源 IP 白名单</CardTitle>
          <CardAction>
            <div className="flex flex-wrap items-center gap-2">
              <Badge variant="muted"><span className="num">{sources.length}</span> 个</Badge>
              <Button
                size="sm"
                disabled={disabled}
                title={busy !== null && !saving ? '另一个操作正在进行。' : undefined}
                onClick={() => void save()}
              >
                <ShieldIcon data-icon="inline-start" />
                {saving ? '保存中…' : '保存白名单'}
              </Button>
            </div>
          </CardAction>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <Alert variant="warning">
            <AlertTitle>启用后只允许名单中的地址登录 SSH</AlertTitle>
            <AlertDescription>
              <span className="block">不在名单中的来源会被 sshd 拒绝；留空保存会移除限制，恢复为所有来源可登录。</span>
              <span className="block">这不是 fail2ban 的信任 IP：信任 IP 只豁免封禁，不限制登录来源。</span>
              <span className="block">保存沿用 ssh_harden 的防失联回滚：窗口内没有新的面板登录或 SSH 登录，会自动恢复原配置（默认 600 秒）。</span>
              <span className="block">列表只显示面板维护的条目；主机上已有面板之外的 AllowUsers / AllowGroups 时，后端会拒绝启用并在这里显示原因。</span>
            </AlertDescription>
          </Alert>

          {sources.length ? (
            <ul className="flex flex-wrap gap-1.5" aria-label="来源白名单列表">
              {sources.map((source) => (
                <li key={source}>
                  <Badge variant="muted" className="gap-1 pr-0.5">
                    <span className="mono">{source}</span>
                    <Button
                      size="icon-xs"
                      variant="ghost"
                      className="size-4"
                      aria-label={'移除 ' + source}
                      disabled={disabled}
                      onClick={() => removeSource(source)}
                    >
                      <XIcon />
                    </Button>
                  </Badge>
                </li>
              ))}
            </ul>
          ) : (
            <p className="text-xs text-ink-3">当前没有来源限制；所有能通过认证的来源都可以登录 SSH。</p>
          )}

          <form
            className="flex flex-col gap-1.5"
            onSubmit={(event) => {
              event.preventDefault()
              addSource()
            }}
          >
            <Field data-invalid={fieldError ? true : undefined}>
              <FieldLabel htmlFor="ssh-allow-source">添加来源 IP 或 CIDR</FieldLabel>
              <div className="flex items-center gap-2">
                <Input
                  id="ssh-allow-source"
                  className="mono"
                  autoComplete="off"
                  placeholder="203.0.113.9 或 10.0.0.0/8"
                  value={input}
                  disabled={disabled}
                  aria-invalid={Boolean(fieldError)}
                  onChange={(event) => {
                    setInput(event.target.value)
                    setFieldError(null)
                  }}
                />
                <Button type="submit" size="sm" variant="outline" disabled={disabled}>
                  <PlusIcon data-icon="inline-start" />
                  添加
                </Button>
              </div>
              {fieldError ? <FieldError>{fieldError}</FieldError> : (
                <span className="text-xs text-ink-3">
                  单个 IPv4 / IPv6，可带 / 前缀；最多 {ALLOWED_SOURCES_MAX} 条；回车添加。
                </span>
              )}
            </Field>
          </form>

          {notice ? <p className="text-xs text-ok" role="status">{notice}</p> : null}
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
        </CardContent>
      </Card>
      {confirmDialog}
      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
    </>
  )
}

function LoginLogCard({
  loginSuccess,
  loginFailures,
  onOpenLogs,
}: {
  loginSuccess: unknown
  loginFailures: unknown
  onOpenLogs: () => void
}) {
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>登录日志</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        <div className="grid grid-cols-2 gap-3">
          <div className="flex min-w-0 flex-col gap-0.5 rounded-xl border border-border bg-card p-3">
            <span className="num text-xl leading-tight font-semibold">{displayValue(loginSuccess)}</span>
            <span className="text-xs text-ink-3">最近 24 小时登录成功</span>
          </div>
          <div className="flex min-w-0 flex-col gap-0.5 rounded-xl border border-border bg-card p-3">
            <span className="num text-xl leading-tight font-semibold">{displayValue(loginFailures)}</span>
            <span className="text-xs text-ink-3">最近 24 小时登录失败</span>
          </div>
        </div>
        <p className="text-sm text-ink-2">
          SSH 登录的原始日志在「日志」页统一查看：左侧选登录记录或系统服务来源，支持行数、过滤与下载。
        </p>
        <div>
          <Button onClick={onOpenLogs}>去日志页查看</Button>
        </div>
        <p className="text-xs text-ink-3">
          这里不复制一份日志表，避免两处筛选与自动刷新状态不一致；失败统计没有数据时显示「—」。
        </p>
      </CardContent>
    </Card>
  )
}

function FactsTable({ facts, error, loading }: {
  facts: ReturnType<typeof useSecurityReport>['data']
  error: unknown
  loading: boolean
}) {
  const ssh = facts && facts.facts ? facts.facts.ssh : null
  const rows = sshRows(ssh)

  if (error && !ssh) {
    return (
      <Alert variant="warning">
        <AlertTitle>SSH 配置与生效值读取失败</AlertTitle>
        <AlertDescription>{errorText(error)}</AlertDescription>
      </Alert>
    )
  }
  if (!ssh) {
    return loading
      ? <p className="text-xs text-ink-3" role="status">正在读取 SSH 配置与生效值…</p>
      : null
  }

  const columns: Array<DataColumn<SshRow>> = [
    {
      key: 'item',
      title: '项',
      truncate: 'id',
      render: (row) => <span className="mono">{row.item}</span>,
    },
    {
      key: 'config',
      title: '配置',
      truncate: 'mid',
      titleValue: (row) => (row.sources ? row.title || undefined : row.missing ? MISSING_CONF_TITLE : row.title || undefined),
      render: (row) => {
        if (row.sources) return <span className="text-ink-2">{row.configText || '—'}</span>
        if (row.missing) return <span className="mono text-ink-3" title={MISSING_CONF_TITLE}>—</span>
        return <span className="mono">{row.config}</span>
      },
    },
    {
      key: 'live',
      title: '生效',
      truncate: 'mid',
      titleValue: (row) => row.title || undefined,
      render: (row) => {
        if (row.sources) return null
        if (row.live == null) return <span className="mono text-ink-3">—</span>
        return (
          <span className="flex min-w-0 items-center gap-1.5">
            <span className="mono truncate">{row.live}</span>
            {row.missing ? <Badge variant="neutral" title={DEFAULT_TAG_TITLE}>默认</Badge> : null}
          </span>
        )
      },
    },
  ]

  return (
    <Card className="gap-0 py-0">
      {error ? (
        <div className="p-4 pb-0">
          <Alert variant="warning">
            <AlertTitle>SSH 配置事实刷新失败，显示的是上次的内容</AlertTitle>
            <AlertDescription>{errorText(error)}</AlertDescription>
          </Alert>
        </div>
      ) : null}
      <CardHeader className="border-b p-4">
        <CardTitle>SSH 配置与生效值</CardTitle>
      </CardHeader>
      <DataTable
        columns={columns}
        rows={rows}
        rowKey={(row) => row.key}
        caption="SSH 配置与生效值"
        empty="没有读到 SSH 配置事实。"
      />
    </Card>
  )
}

function SessionField({ label, value, mono = true }: { label: string; value: ReactNode; mono?: boolean }) {
  return (
    <span className="flex min-w-0 items-baseline gap-1">
      <span className="shrink-0 text-xs text-ink-3">{label}</span>
      <span className={(mono ? 'mono ' : '') + 'min-w-0 break-all'}>{value}</span>
    </span>
  )
}

const PRIVATE_SOURCE_TITLE = '私网/回环 IP 默认在 fail2ban ignoreip 中，不会一键封禁'

/** 终止会话的确认文案：写清用户/终端/来源、进程立即结束、可能断开自己、不封禁来源 IP。 */
function sessionTerminateConfirmBody(session: SshSession): string {
  const user = String(session.user == null ? '' : session.user).trim() || '—'
  const tty = String(session.tty == null ? '' : session.tty).trim()
  const host = String(session.host == null ? '' : session.host).trim()
  return '将终止用户 ' + user + ' 在终端 ' + tty + ' 上的会话（来源：' + (host || '本地') + '）。'
    + '该会话中的进程会立即结束；如果你正通过这个会话操作面板，连接会断开。'
    + '不会封禁来源 IP（封禁是另一个按钮）。'
}

/* 当前登录会话。合法公网来源 IP 可直接加入 zaobot-sshd 封禁列表（复用 fail2ban_ban 剧本）；
 * tty 非空的会话可「踢出」（ssh_session_terminate，danger + reauth）；
 * 私网/回环来源在 fail2ban ignoreip 中，不出封禁按钮只打「私网」；
 * 已封禁的来源打「已封禁」，不重复出封禁按钮。封禁只阻止新连接；踢出只结束会话，不封禁 IP。 */
function SshSessions({ active, bannedIps }: { active: boolean; bannedIps: string[] }) {
  const query = useSshSessions(active)
  const { runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const queryClient = useQueryClient()
  const data = query.data
  const sessions = data && Array.isArray(data.sessions) ? data.sessions : []
  const available = !data || data.available !== false
  const loading = query.isPending && !data
  const failed = Boolean(query.error) && !data

  const [busyIp, setBusyIp] = useState<string | null>(null)
  const [busyTty, setBusyTty] = useState<string | null>(null)
  const [actionError, setActionError] = useState<{ title: string; message: string; hint?: string | null } | null>(null)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)

  async function ban(ip: string) {
    if (busyIp !== null || busyTty !== null) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '封禁 ' + ip,
      body: f2bBanConfirmBody('sshd', ip),
      confirmLabel: '封禁',
    })
    if (!confirmed) return
    setBusyIp(ip)
    setActionError(null)
    try {
      const result = await runs.dryThenRun('fail2ban_ban', { jail: 'sshd', ip })
      if (!result.ok) {
        const message = failureText(result.run)
        setActionError({ title: '封禁失败', message })
        setRunReport(result.run)
        toast.error('封禁失败：' + message)
        return
      }
      toast.success('已封禁 ' + ip)
      await queryClient.invalidateQueries({ queryKey: ['fail2ban'] })
    } catch (error) {
      setActionError({ title: '封禁失败', message: errorMessage(error), hint: errorHint(error) })
      toast.error('封禁失败：' + errorMessage(error))
    } finally {
      setBusyIp(null)
    }
  }

  async function terminate(session: SshSession) {
    const tty = String(session.tty == null ? '' : session.tty).trim()
    if (!tty || busyTty !== null || busyIp !== null) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '终止会话 ' + tty,
      body: sessionTerminateConfirmBody(session),
      confirmLabel: '终止会话',
    })
    if (!confirmed) return
    setBusyTty(tty)
    setActionError(null)
    try {
      const result = await runs.dryThenRun('ssh_session_terminate', { tty })
      if (!result.ok) {
        const message = failureText(result.run)
        setActionError({ title: '终止会话失败', message })
        setRunReport(result.run)
        toast.error('终止会话失败：' + message)
        return
      }
      toast.success('已终止会话 ' + tty)
      await queryClient.invalidateQueries({ queryKey: ['ssh'] })
    } catch (error) {
      setActionError({ title: '终止会话失败', message: errorMessage(error), hint: errorHint(error) })
      toast.error('终止会话失败：' + errorMessage(error))
    } finally {
      setBusyTty(null)
    }
  }

  return (
    <>
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>
            当前登录会话 <span className="text-xs font-normal text-ink-3">{sessions.length} 个</span>
          </CardTitle>
          <CardAction>
            <Button
              size="icon-sm"
              variant="outline"
              aria-label="刷新登录会话"
              disabled={query.isFetching}
              onClick={() => void query.refetch()}
            >
              <RefreshCwIcon className={query.isFetching ? 'animate-spin' : undefined} />
            </Button>
          </CardAction>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <p className="text-xs text-ink-3">
            每 15 秒刷新。来源 IP 若在 zaobot-sshd 封禁列表中会标「已封禁」，合法公网 IP 可一键加入封禁。私网/回环来源不显示一键封禁（fail2ban 默认忽略）。封禁只阻止新连接，不会断开当前会话；需要立即断开时点「踢出」，踢出不会封禁来源 IP。数据来自系统 who/utmp；部分精简系统不维护 utmp 时会一直为空。
          </p>
          {loading ? (
            <div className="flex flex-col gap-2" role="status">
              <span className="sr-only">正在读取登录会话…</span>
              <Skeleton className="h-9 w-full" />
              <Skeleton className="h-9 w-full" />
            </div>
          ) : failed ? (
            <p className="text-sm text-ink-3">读取登录会话失败：{errorText(query.error)}</p>
          ) : !available ? (
            <p className="text-sm text-ink-3">
              {data?.note || '这台机器上无法读取登录会话（who 不可用）'}
            </p>
          ) : sessions.length === 0 ? (
            <p className="text-sm text-ink-3">没有检测到登录会话。</p>
          ) : (
            <ul className="flex flex-col gap-2.5" aria-label="SSH 登录会话">
              {sessions.map((session, index) => {
                const host = String(session.host == null ? '' : session.host).trim()
                const tty = String(session.tty == null ? '' : session.tty).trim()
                const bannable = sshSessionBannable(session, bannedIps)
                const alreadyBanned = sshSessionBanned(session, bannedIps)
                const privateHost = Boolean(host) && sshHostPrivate(host)
                return (
                  <li
                    key={(session.tty || '') + '|' + (session.pid == null ? '' : session.pid) + '|' + index}
                    className="flex flex-wrap items-center gap-x-5 gap-y-1.5 rounded-md border border-border px-3.5 py-3 text-sm"
                  >
                    <SessionField label="用户" value={session.user || '—'} />
                    <SessionField label="终端" value={session.tty || '—'} />
                    <SessionField label="来源" value={session.host || '本地'} mono={Boolean(session.host)} />
                    <SessionField label="登录时间" value={session.login_at || '—'} mono={false} />
                    <SessionField label="空闲" value={session.idle || '—'} mono={false} />
                    <SessionField label="PID" value={session.pid == null ? '—' : session.pid} />
                    {bannable ? (
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={busyIp !== null || busyTty !== null}
                        title={busyTty !== null || (busyIp !== null && busyIp !== host) ? '另一个操作正在进行。' : undefined}
                        onClick={() => void ban(host)}
                      >
                        {busyIp === host ? '封禁中…' : '封禁来源'}
                      </Button>
                    ) : null}
                    {tty ? (
                      <Button
                        size="sm"
                        variant="danger"
                        disabled={busyTty !== null || busyIp !== null}
                        title={busyIp !== null || (busyTty !== null && busyTty !== tty) ? '另一个操作正在进行。' : undefined}
                        onClick={() => void terminate(session)}
                      >
                        {busyTty === tty ? '终止中…' : '踢出'}
                      </Button>
                    ) : null}
                    {privateHost && !alreadyBanned ? (
                      <Badge variant="neutral" title={PRIVATE_SOURCE_TITLE}>私网</Badge>
                    ) : null}
                    {alreadyBanned ? (
                      <Badge variant="destructive">已封禁</Badge>
                    ) : null}
                  </li>
                )
              })}
            </ul>
          )}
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
        </CardContent>
      </Card>
      {confirmDialog}
      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
    </>
  )
}

/* 时间保留日期与时分秒，去掉 ISO 的 T 与时区后缀，390 宽度下更易读。 */
function loginTimeText(at: unknown): string {
  const text = String(at == null ? '' : at).trim()
  if (!text) return '—'
  return text.replace('T', ' ').replace(/(?:Z|[+-]\d{2}:?\d{2})$/, '')
}

/* 来源 ip:port；IPv6 加方括号，避免与端口冒号混淆。 */
function loginSourceText(event: SshLoginEvent): string {
  const ip = String(event.ip == null ? '' : event.ip).trim()
  if (!ip) return '—'
  const port = typeof event.port === 'number' && Number.isFinite(event.port) ? event.port : null
  if (port == null) return ip
  return (ip.includes(':') ? '[' + ip + ']' : ip) + ':' + port
}

const LOGIN_BADGE: Record<
  ReturnType<typeof sshLoginKind>,
  { variant: 'ok' | 'destructive' | 'neutral'; label: string }
> = {
  success: { variant: 'ok', label: '成功' },
  failed: { variant: 'destructive', label: '失败' },
  unknown: { variant: 'neutral', label: '未知' },
}

/* 最近 SSH 登录事件（systemd journal）。失败事件行可一键封禁来源 IP：
 * 复用防爆破的 fail2ban_ban 剧本（jail: sshd），不新增写端点。 */
function SshLoginsCard({ active, bannedIps }: { active: boolean; bannedIps: string[] }) {
  const query = useSshLogins(active)
  const { runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const queryClient = useQueryClient()
  const data = query.data
  const events = data && Array.isArray(data.events) ? data.events : []
  const available = !data || data.available !== false
  const loading = query.isPending && !data
  const failed = Boolean(query.error) && !data

  const [busyIp, setBusyIp] = useState<string | null>(null)
  const [actionError, setActionError] = useState<{ title: string; message: string; hint?: string | null } | null>(null)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)

  async function ban(ip: string) {
    if (busyIp !== null) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '封禁 ' + ip,
      body: f2bBanConfirmBody('sshd', ip),
      confirmLabel: '封禁',
    })
    if (!confirmed) return
    setBusyIp(ip)
    setActionError(null)
    try {
      const result = await runs.dryThenRun('fail2ban_ban', { jail: 'sshd', ip })
      if (!result.ok) {
        const message = failureText(result.run)
        setActionError({ title: '封禁失败', message })
        setRunReport(result.run)
        toast.error('封禁失败：' + message)
        return
      }
      toast.success('已封禁 ' + ip)
      await queryClient.invalidateQueries({ queryKey: ['fail2ban'] })
    } catch (error) {
      setActionError({ title: '封禁失败', message: errorMessage(error), hint: errorHint(error) })
      toast.error('封禁失败：' + errorMessage(error))
    } finally {
      setBusyIp(null)
    }
  }

  return (
    <>
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>
            最近 SSH 登录 <span className="text-xs font-normal text-ink-3">最近 20 条</span>
          </CardTitle>
          <CardAction>
            <Button
              size="icon-sm"
              variant="outline"
              aria-label="刷新登录事件"
              disabled={query.isFetching}
              onClick={() => void query.refetch()}
            >
              <RefreshCwIcon className={query.isFetching ? 'animate-spin' : undefined} />
            </Button>
          </CardAction>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <p className="text-xs text-ink-3">
            来自 systemd journal（ssh/sshd）；最多 20 条，最新在前。私网/回环来源不显示一键封禁（fail2ban 默认忽略）。失败事件取决于 sshd 日志级别。
          </p>
          {loading ? (
            <div className="flex flex-col gap-2" role="status">
              <span className="sr-only">正在读取 SSH 登录事件…</span>
              <Skeleton className="h-9 w-full" />
              <Skeleton className="h-9 w-full" />
            </div>
          ) : failed ? (
            <p className="text-sm text-ink-3">读取 SSH 登录事件失败：{errorText(query.error)}</p>
          ) : !available ? (
            <p className="text-sm text-ink-3">
              {data?.note || '这台机器上无法读取 SSH 登录事件（journal 不可用）'}
            </p>
          ) : events.length === 0 ? (
            <p className="text-sm text-ink-3">没有读取到 SSH 登录事件。</p>
          ) : (
            <ul className="flex flex-col gap-2.5" aria-label="SSH 登录事件">
              {events.map((event, index) => {
                const kind = sshLoginKind(event)
                const badge = LOGIN_BADGE[kind]
                const ip = String(event.ip == null ? '' : event.ip).trim()
                const bannable = sshLoginBannable(event, bannedIps)
                const alreadyBanned = kind === 'failed' && Boolean(ip)
                  && Array.isArray(bannedIps) && bannedIps.includes(ip)
                const privateIp = kind === 'failed' && Boolean(ip) && sshHostPrivate(ip)
                return (
                  <li
                    key={(event.at || '') + '|' + (event.ip || '') + '|' + index}
                    className="flex flex-wrap items-center gap-x-5 gap-y-1.5 rounded-md border border-border px-3.5 py-3 text-sm"
                  >
                    <span className="mono text-xs text-ink-3">{loginTimeText(event.at)}</span>
                    <Badge variant={badge.variant}>{badge.label}</Badge>
                    <SessionField label="用户" value={event.user || '—'} />
                    <SessionField label="来源" value={loginSourceText(event)} />
                    <SessionField label="方法" value={event.method || '—'} mono={false} />
                    {bannable ? (
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={busyIp !== null}
                        title={busyIp !== null && busyIp !== ip ? '另一个封禁正在执行。' : undefined}
                        onClick={() => void ban(ip)}
                      >
                        {busyIp === ip ? '封禁中…' : '封禁来源'}
                      </Button>
                    ) : null}
                    {privateIp && !alreadyBanned ? (
                      <Badge variant="neutral" title={PRIVATE_SOURCE_TITLE}>私网</Badge>
                    ) : null}
                    {alreadyBanned ? <Badge variant="destructive">已封禁</Badge> : null}
                  </li>
                )
              })}
            </ul>
          )}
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
        </CardContent>
      </Card>
      {confirmDialog}
      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
    </>
  )
}

function KeysPanel({
  item,
  users,
  user,
  keys,
  keysLoading,
  keysError,
  busy,
  onUserChange,
  onAdd,
  onRemove,
  onRetryKeys,
}: {
  item: SshStatus
  users: SshUser[]
  user: string
  keys: string[]
  keysLoading: boolean
  keysError: unknown
  busy: string | null
  onUserChange: (user: string) => void
  onAdd: () => void
  onRemove: (index: number) => void
  onRetryKeys: () => void
}) {
  const root = user === 'root'
  const anyBusy = busy !== null
  const known = Array.isArray(users) ? users : []
  /* root 永远排在第一个；接口没返回 root 时也补一个，至少能管理 root 公钥。 */
  const rootEntry = known.find((entry) => entry.name === 'root') || { name: 'root', uid: 0 }
  const options = [rootEntry, ...known.filter((entry) => entry.name && entry.name !== 'root')]
  const list = root
    ? (Array.isArray(item.keys) ? item.keys : keys)
    : keys
  const title = root ? 'root 公钥' : user + ' 公钥'
  const caption = root ? 'root 的 authorized_keys' : user + ' 的 authorized_keys'
  const empty = root
    ? item.keys_error
      ? '无法读取 root 的 authorized_keys；公钥列表为空。'
      : '还没有公钥。关闭密码登录前至少要留一把。'
    : user + ' 还没有公钥。'

  const columns: Array<DataColumn<{ index: number; key: string }>> = [
    {
      key: 'index',
      title: '#',
      truncate: false,
      className: 'w-12',
      render: (row) => <span className="num text-ink-3">{row.index}</span>,
    },
    {
      key: 'key',
      title: '类型/指纹',
      truncate: 'long',
      titleValue: (row) => row.key,
      render: (row) => (
        <span className="flex min-w-0 items-baseline gap-2">
          <span className="mono shrink-0 text-xs text-ink-3">{keyType(row.key)}</span>
          <span className="mono min-w-0 truncate">{truncateKey(row.key)}</span>
        </span>
      ),
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[88px] text-right',
      render: (row) => (
        <Button
          size="sm"
          variant="ghost"
          disabled={anyBusy}
          title={anyBusy ? '另一个操作正在进行。' : undefined}
          onClick={() => onRemove(row.index)}
        >
          <Trash2Icon data-icon="inline-start" />
          删除
        </Button>
      ),
    },
  ]

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>
          {title} <span className="text-xs font-normal text-ink-3">{list.length} 把</span>
        </CardTitle>
        <CardAction>
          <Button size="sm" variant="outline" disabled={anyBusy} title={anyBusy ? '另一个操作正在进行。' : undefined} onClick={onAdd}>
            <KeyRoundIcon data-icon="inline-start" />
            添加公钥…
          </Button>
        </CardAction>
      </CardHeader>
      <div className="border-b p-4">
        <Field className="max-w-xs">
          <FieldLabel htmlFor="ssh-key-user">目标用户</FieldLabel>
          <NativeSelect
            id="ssh-key-user"
            aria-label="公钥目标用户"
            className="w-full max-[959px]:h-10"
            value={user}
            disabled={anyBusy}
            onChange={(event) => onUserChange(event.target.value)}
          >
            {options.map((entry, index) => (
              <option key={(entry.name || 'user') + '|' + index} value={entry.name || ''}>
                {(entry.name || '')
                  + (entry.uid != null && entry.uid !== 0 ? '（' + entry.uid + '）' : '')}
              </option>
            ))}
          </NativeSelect>
        </Field>
      </div>
      {keysLoading ? (
        <div className="flex flex-col gap-2 p-4" role="status">
          <span className="sr-only">正在读取 {user} 公钥…</span>
          <Skeleton className="h-9 w-full" />
          <Skeleton className="h-9 w-full" />
        </div>
      ) : keysError ? (
        <div className="flex flex-col items-start gap-2 p-4">
          <p className="text-sm text-destructive" role="alert">
            读取 {user} 公钥失败：{errorText(keysError)}
          </p>
          <Button size="sm" variant="outline" onClick={onRetryKeys}>重试</Button>
        </div>
      ) : (
        <DataTable
          columns={columns}
          rows={list.map((key, index) => ({ index: index + 1, key }))}
          rowKey={(row) => row.index + '|' + row.key}
          caption={caption}
          empty={empty}
        />
      )}
    </Card>
  )
}

export function SshTab({ active = false }: { active?: boolean }) {
  const { runs } = useServices()
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const statusQuery = useSshStatus(active)
  const usersQuery = useSshUsers(active)
  const factsQuery = useSecurityReport(active)
  const rescan = useSecurityRescan()
  const f2bStatus = useFail2banStatus(active)
  const f2bBanned = useFail2banBanned(active)
  const bannedIps = Array.isArray(f2bBanned.data?.banned?.sshd)
    ? (f2bBanned.data?.banned?.sshd as string[])
    : []

  const [busy, setBusy] = useState<string | null>(null)
  const [section, setSection] = useState<SshSection>('basics')
  const [keyUser, setKeyUser] = useState('root')
  const [dialog, setDialog] = useState<SshDialog | null>(null)
  const [actionError, setActionError] = useState<{ title: string; message: string; hint?: string | null } | null>(null)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)
  const keysQuery = useSshKeys(keyUser === 'root' ? null : keyUser, active)

  const item = statusQuery.data && statusQuery.data.item ? statusQuery.data.item : null
  const users = Array.isArray(usersQuery.data?.items) ? usersQuery.data.items : []
  const userKeys = Array.isArray(keysQuery.data?.keys) ? keysQuery.data.keys : []
  const statusLoading = statusQuery.isPending && !item
  const otherBusy = busy !== null
  const panelFacts = factsQuery.data && factsQuery.data.facts ? factsQuery.data.facts.zaobot : null
  const loginSuccess = panelFacts ? panelFacts.login_success : null
  const loginFailures = panelFacts ? panelFacts.login_failures : null

  /* 运行状态来自既有的只读系统服务接口；拿不到就显示破折号，不从服务名推断。 */
  const serviceUnit = item && item.service
    ? String(item.service).replace(/\.service$/i, '') + '.service'
    : null
  const serviceDetailQuery = useServiceDetail(serviceUnit)
  const serviceDetail = serviceDetailQuery.data && serviceDetailQuery.data.item
    ? serviceDetailQuery.data.item
    : null
  const serviceState = serviceDetail
    ? statusInfo({
        active: serviceDetail.active_state,
        sub: serviceDetail.sub_state,
        load: serviceDetail.load_state,
      })
    : null
  const serviceNote = serviceDetailQuery.data && serviceDetailQuery.data.note
    ? serviceDetailQuery.data.note
    : null

  /* 机器层安全报告有 60 秒缓存；SSH 写操作之后必须用 refresh=1 重扫，
   * 否则「配置 vs 生效」表会停在写入前的值（状态卡却是新的）。 */
  async function reloadFacts() {
    try {
      await rescan.mutateAsync()
    } catch {
      await factsQuery.refetch()
    }
  }

  async function reloadAll() {
    await Promise.all([
      statusQuery.refetch(),
      reloadFacts(),
      queryClient.invalidateQueries({ queryKey: ['fail2ban'], refetchType: 'all' }),
    ])
  }

  /** 公钥写操作后的刷新：root 保持原来的全量刷新；非 root 只重取该用户公钥。 */
  async function reloadKeyState(targetUser: string) {
    if (targetUser === 'root') {
      await reloadAll()
    } else {
      await keysQuery.refetch()
    }
    void queryClient.invalidateQueries({ queryKey: ['ssh', 'users'] })
  }

  async function refresh() {
    if (busy) return
    setBusy('refresh')
    setActionError(null)
    try {
      await Promise.all([statusQuery.refetch(), reloadFacts(), serviceDetailQuery.refetch()])
    } finally {
      setBusy(null)
    }
  }

  function closeDialog() {
    if (dialog && dialog.phase) return
    setDialog(null)
  }

  function patchDialog(patch: Partial<SshDialog>) {
    setDialog((current) => (current ? { ...current, ...patch } as SshDialog : current))
  }

  function failDialog(title: string, message: string) {
    patchDialog({ phase: null, error: message } as Partial<SshDialog>)
    toast.error(title + '：' + message)
  }

  function openPort() {
    if (otherBusy || dialog) return
    setActionError(null)
    setDialog({ kind: 'port', port: '', fieldError: null, error: null, phase: null })
  }

  function openHarden() {
    if (!item || otherBusy || dialog) return
    const baseline = hardenBaseline(item)
    setActionError(null)
    setDialog({ kind: 'harden', baseline, values: { ...baseline }, error: null, phase: null })
  }

  function changeKeyUser(next: string) {
    if (!next || next === keyUser) return
    if (busy || (dialog && dialog.phase)) return
    setKeyUser(next)
    setActionError(null)
    setRunReport(null)
    /* 切换目标用户时清空公钥输入与错误；正在提交的对话框不允许被切换。 */
    setDialog((current) => {
      if (!current || current.kind !== 'key-add') return current
      return { ...current, user: next, pubkey: '', fieldError: null, error: null }
    })
  }

  function openKeyAdd() {
    if (otherBusy || dialog) return
    setActionError(null)
    setDialog({ kind: 'key-add', user: keyUser, pubkey: '', fieldError: null, error: null, phase: null })
  }

  async function submitPort(current: Extract<SshDialog, { kind: 'port' }>) {
    const portError = sshPortError(current.port)
    if (portError) {
      setDialog({ ...current, fieldError: portError, error: null })
      return
    }
    const port = Number(String(current.port).trim())
    const confirmed = await confirm({
      tone: 'danger',
      title: '修改 SSH 端口',
      body: portConfirmText(port),
      confirmLabel: '修改端口',
    })
    if (!confirmed) return
    setDialog({ ...current, fieldError: null, error: null, phase: 'run' })
    try {
      const result = await runs.dryThenRun('ssh_port_set', { port })
      if (!result.ok) {
        setRunReport(result.run)
        failDialog('修改端口失败', failureText(result.run))
        return
      }
      setDialog(null)
      toast.success('SSH 端口已改为 ' + port)
      await reloadAll()
    } catch (error) {
      failDialog('修改端口失败', errorMessage(error))
    }
  }

  async function submitHarden(current: Extract<SshDialog, { kind: 'harden' }>) {
    if (current.values.password_authentication === 'no' && noRootKeys(item)) {
      setDialog({
        ...current,
        error: '当前 root 还没有公钥，关闭密码登录会把自己锁在服务器外；先添加一把公钥。',
      })
      return
    }
    const changes = hardenChanges(current.baseline, current.values)
    if (!changes.length) {
      setDialog({ ...current, error: '没有需要提交的变化。' })
      return
    }
    const confirmed = await confirm({
      tone: 'danger',
      title: '加固 SSH',
      body: '将修改：' + hardenChangeText(changes) + '。',
      confirmLabel: '应用',
    })
    if (!confirmed) return
    setDialog({ ...current, error: null, phase: 'run' })
    try {
      const result = await runs.dryThenRun('ssh_harden', hardenParams(changes))
      if (!result.ok) {
        setRunReport(result.run)
        failDialog('SSH 加固失败', failureText(result.run))
        return
      }
      setDialog(null)
      toast.success('SSH 加固已应用')
      await reloadAll()
    } catch (error) {
      failDialog('SSH 加固失败', errorMessage(error))
    }
  }

  async function submitKeyAdd(current: Extract<SshDialog, { kind: 'key-add' }>) {
    const pubkey = String(current.pubkey == null ? '' : current.pubkey).trim()
    const keyError = pubkeyError(pubkey)
    if (keyError) {
      setDialog({ ...current, fieldError: keyError, error: null })
      return
    }
    const targetUser = current.user || 'root'
    const root = targetUser === 'root'
    const confirmed = await confirm({
      title: root ? '添加 root 公钥' : '向 ' + targetUser + ' 添加公钥',
      body: '将把 ' + truncateKey(pubkey) + ' 追加到 ' + targetUser + ' 的 authorized_keys。',
      confirmLabel: '添加',
    })
    if (!confirmed) return
    setDialog({ ...current, fieldError: null, error: null, phase: 'run' })
    try {
      const result = await runs.dryThenRun('ssh_key_add', { pubkey, user: targetUser })
      if (!result.ok) {
        setRunReport(result.run)
        failDialog('添加公钥失败', failureText(result.run))
        return
      }
      setDialog(null)
      toast.success('公钥已添加')
      await reloadKeyState(targetUser)
    } catch (error) {
      failDialog('添加公钥失败', errorMessage(error))
    }
  }

  async function submitDialog() {
    if (!dialog || dialog.phase) return
    if (dialog.kind === 'port') return submitPort(dialog)
    if (dialog.kind === 'harden') return submitHarden(dialog)
    return submitKeyAdd(dialog)
  }

  async function removeKey(index: number) {
    if (!item || busy) return
    const targetUser = keyUser
    const root = targetUser === 'root'
    const list = root
      ? (Array.isArray(item.keys) ? item.keys : [])
      : (Array.isArray(keysQuery.data?.keys) ? keysQuery.data.keys : [])
    if (!Number.isInteger(index) || index < 1 || index > list.length) {
      setActionError({ title: '不能删除', message: '序号 ' + index + ' 不在公钥列表范围内。' })
      return
    }
    /* 最后一把公钥的锁死只针对 root；非 root 交给后端按目标用户拒绝。 */
    if (root && lastKeyLocked(item)) {
      setActionError({
        title: '不能删除最后一把公钥',
        message: '密码登录已关闭，删掉这把公钥后将无法再登录 root。先添加另一把公钥，或开启密码登录。',
      })
      return
    }
    const key = list[index - 1]
    const confirmed = await confirm({
      tone: 'danger',
      title: root
        ? '删除第 ' + index + ' 把公钥'
        : '删除 ' + targetUser + ' 的第 ' + index + ' 把公钥',
      body: root
        ? deleteKeyConfirmBody(item, index)
        : '将删除 ' + targetUser + ' 的 authorized_keys 第 ' + index + ' 行'
          + (key ? '：' + truncateKey(key) : '')
          + '。删除后这把公钥不能再用于登录。',
      confirmLabel: '删除',
      requireText: String(index),
    })
    if (!confirmed) return

    setBusy('key-remove')
    setActionError(null)
    try {
      const result = await runs.dryThenRun('ssh_key_remove', { index, user: targetUser })
      if (!result.ok) {
        const message = failureText(result.run)
        setActionError({ title: '删除公钥失败', message })
        setRunReport(result.run)
        toast.error('删除公钥失败：' + message)
        return
      }
      toast.success('公钥已删除')
      await reloadKeyState(targetUser)
    } catch (error) {
      setActionError({ title: '删除公钥失败', message: errorMessage(error), hint: errorHint(error) })
      toast.error('删除公钥失败：' + errorMessage(error))
    } finally {
      setBusy(null)
    }
  }

  const dialogBusy = Boolean(dialog && dialog.phase)
  const portDialog = dialog && dialog.kind === 'port' ? dialog : null
  const hardenDialog = dialog && dialog.kind === 'harden' ? dialog : null
  const keyDialog = dialog && dialog.kind === 'key-add' ? dialog : null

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

      {statusQuery.error && item ? (
        <Alert variant="warning">
          <AlertTitle>SSH 状态刷新失败，显示的是上次的内容</AlertTitle>
          <AlertDescription>{errorText(statusQuery.error)}</AlertDescription>
        </Alert>
      ) : null}

      {statusQuery.error && !item ? (
        <Alert variant="destructive">
          <AlertTitle>读取 SSH 状态失败</AlertTitle>
          <AlertDescription>{errorText(statusQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => void statusQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {statusLoading ? (
        <Card className="gap-0 py-0">
          <div className="p-4 text-sm text-ink-3" role="status">正在读取 SSH 状态…</div>
        </Card>
      ) : null}

      {item ? (
        <>
          <SshStatusCard
            item={item}
            busy={busy}
            serviceState={serviceState}
            serviceNote={serviceNote}
            loginSuccess={loginSuccess}
            loginFailures={loginFailures}
            onRefresh={() => void refresh()}
          />

          <Tabs value={section} onValueChange={(value) => setSection(normalizeSshSection(value))}>
            <TabsList
              variant="line"
              aria-label="SSH 管理分区"
              className="h-auto w-full max-w-full justify-start gap-0 overflow-x-auto rounded-none border-b border-border bg-transparent p-0 [scrollbar-width:none] max-[959px]:min-h-[40px]"
            >
              {SSH_SECTIONS.map((entry) => (
                <TabsTrigger
                  key={entry.id}
                  value={entry.id}
                  className="h-9 flex-none rounded-none border-0 px-3 text-sm whitespace-nowrap after:bottom-[-1px] after:h-[2px] max-[959px]:h-[40px]"
                >
                  {entry.label}
                </TabsTrigger>
              ))}
            </TabsList>
          </Tabs>

          <div role="tabpanel" aria-label="基础设置" hidden={section !== 'basics'} className="flex flex-col gap-4">
            <SshHardeningCard
              item={item}
              busy={busy}
              onOpenPort={openPort}
              onOpenHarden={openHarden}
            />

            <SshAllowedSourcesCard item={item} busy={busy} onSaved={reloadAll} />

            <FactsTable
              facts={factsQuery.data}
              error={factsQuery.error}
              loading={factsQuery.isPending}
            />

            <SshSessions active={active} bannedIps={bannedIps} />

            <SshLoginsCard active={active} bannedIps={bannedIps} />

            <SshFail2ban statusQuery={f2bStatus} bannedQuery={f2bBanned} />
          </div>

          <div role="tabpanel" aria-label="系统账号管理" hidden={section !== 'keys'} className="flex flex-col gap-4">
            {section === 'keys' ? (
              <KeysPanel
                item={item}
                users={users}
                user={keyUser}
                keys={userKeys}
                keysLoading={keyUser !== 'root' && keysQuery.isPending}
                keysError={keyUser === 'root' ? null : keysQuery.error}
                busy={busy}
                onUserChange={changeKeyUser}
                onAdd={openKeyAdd}
                onRemove={(index) => void removeKey(index)}
                onRetryKeys={() => void keysQuery.refetch()}
              />
            ) : null}
          </div>

          <div role="tabpanel" aria-label="登录日志" hidden={section !== 'login'} className="flex flex-col gap-4">
            {section === 'login' ? (
              <LoginLogCard
                loginSuccess={loginSuccess}
                loginFailures={loginFailures}
                onOpenLogs={() => navigate('/logs?tab=login')}              />
            ) : null}
          </div>
        </>
      ) : null}

      {!statusLoading && !item && !statusQuery.error ? (
        <Card className="gap-0 py-0">
          <div className="p-4">
            <EmptyState
              title="没有读到 SSH 状态。"
              body="sshconf 需要读取 /etc/ssh；非 root 运行时可能失败。"
            />
          </div>
        </Card>
      ) : null}

      <Dialog open={dialog != null} onOpenChange={(value) => { if (!value) closeDialog() }}>
        <DialogContent className="sm:max-w-md" showCloseButton={false}>
          {portDialog ? (
            <>
              <DialogHeader>
                <DialogTitle>修改 SSH 端口</DialogTitle>
                <DialogDescription className="sr-only">修改 SSH 服务监听的端口</DialogDescription>
              </DialogHeader>
              <p className="text-sm text-ink-2">
                新端口会先加入防火墙放行；改完会 reload sshd；旧端口规则不自动删除。
                新端口没在听时后端会恢复配置并 reload。
              </p>
              <Field data-invalid={portDialog.fieldError ? true : undefined}>
                <FieldLabel htmlFor="ssh-port">新端口</FieldLabel>
                <Input
                  id="ssh-port"
                  type="number"
                  min={22}
                  max={65535}
                  inputMode="numeric"
                  className="mono"
                  autoFocus
                  placeholder="2222"
                  value={portDialog.port}
                  disabled={dialogBusy}
                  aria-invalid={Boolean(portDialog.fieldError)}
                  onChange={(event) => setDialog({ ...portDialog, port: event.target.value, fieldError: null, error: null })}
                />
                <span className="text-xs text-ink-3">22 或 1024–65535。</span>
                {portDialog.fieldError ? <FieldError>{portDialog.fieldError}</FieldError> : null}
              </Field>
            </>
          ) : null}

          {hardenDialog ? (
            <>
              <DialogHeader>
                <DialogTitle>加固设置</DialogTitle>
                <DialogDescription className="sr-only">只提交与生效值不同的 SSH 加固项</DialogDescription>
              </DialogHeader>
              <p className="text-sm text-ink-2">
                只提交与当前生效值不同的项；没动的项不会写进配置。关闭密码登录前，root 必须至少有一把合法公钥。
              </p>
              <div className="flex flex-col gap-3">
                {HARDEN_FIELDS.map((field, index) => (
                  <Field key={field.key}>
                    <FieldLabel htmlFor={'harden-' + field.key}>{field.label}</FieldLabel>
                    <NativeSelect
                      id={'harden-' + field.key}
                      className="w-full max-[959px]:h-10"
                      value={hardenDialog.values[field.key]}
                      disabled={dialogBusy}
                      autoFocus={index === 0}
                      onChange={(event) =>
                        setDialog({
                          ...hardenDialog,
                          values: { ...hardenDialog.values, [field.key]: event.target.value },
                          error: null,
                        })
                      }
                    >
                      {field.options.map((option) => (
                        <option key={option.value} value={option.value}>{option.label}</option>
                      ))}
                    </NativeSelect>
                    {field.key === 'permit_root_login' ? (
                      <span className="text-xs text-ink-3">prohibit-password 只允许密钥登录 root。</span>
                    ) : null}
                  </Field>
                ))}
              </div>
            </>
          ) : null}

          {keyDialog ? (
            <>
              <DialogHeader>
                <DialogTitle>
                  {keyDialog.user === 'root' ? '添加 root 公钥' : '向 ' + keyDialog.user + ' 添加公钥'}
                </DialogTitle>
                <DialogDescription className="sr-only">追加一整行 OpenSSH 公钥</DialogDescription>
              </DialogHeader>
              <p className="text-sm text-ink-2">
                粘贴一整行 OpenSSH 公钥，追加到 {keyDialog.user} 的 authorized_keys。接受
                ssh- / ecdsa-sha2- / sk- 开头，不接受换行与控制字符。
              </p>
              <Field data-invalid={keyDialog.fieldError ? true : undefined}>
                <FieldLabel htmlFor="ssh-pubkey">公钥</FieldLabel>
                <Textarea
                  id="ssh-pubkey"
                  rows={4}
                  className="mono"
                  autoFocus
                  autoComplete="off"
                  placeholder="ssh-ed25519 AAAAC3Nza… user@host"
                  value={keyDialog.pubkey}
                  disabled={dialogBusy}
                  aria-invalid={Boolean(keyDialog.fieldError)}
                  onChange={(event) => setDialog({ ...keyDialog, pubkey: event.target.value, fieldError: null, error: null })}
                />
                {keyDialog.fieldError ? <FieldError>{keyDialog.fieldError}</FieldError> : null}
              </Field>
            </>
          ) : null}

          {dialog ? dialog.error ? <p className="text-sm text-danger" role="alert">{dialog.error}</p> : null : null}

          <DialogFooter>
            <Button variant="outline" disabled={dialogBusy} onClick={closeDialog}>取消</Button>
            <Button disabled={dialogBusy} onClick={() => void submitDialog()}>
              {dialogBusy ? (
                <>
                  <Loader2Icon data-icon="inline-start" className="animate-spin" />
                  提交中…
                </>
              ) : portDialog ? '修改' : hardenDialog ? '应用' : '添加'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {confirmDialog}
      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
    </div>
  )
}