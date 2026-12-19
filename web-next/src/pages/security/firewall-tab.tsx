/* 系统防火墙页签（F-06a）：v1 firewall.js 的迁移。
 *
 * 规则不变：
 * - 状态只读，10 秒可见轮询；标签页隐藏时停，切回来立即补一次；
 * - 五个写操作全部走内置剧本，并且先预演再执行；
 * - 新增要求输入确认、删除要求逐字输入端口；启用前必须有面板端口；
 * - SSH 与面板端口的放行规则在 UI 层拒绝删除（后端动作层仍会硬拒绝）；
 * - 失败保留旧规则表，错误就地展示，执行报告含失败步骤与原因。 */

import { useEffect, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { AlertCircleIcon, Loader2Icon, PlusIcon, RefreshCwIcon, ShieldIcon, Trash2Icon, XIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Field, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { useConfirm } from '@/components/confirm-dialog'
import { RunReportDialog } from '@/components/run-report-dialog'
import { StatusLamp } from '@/components/status-lamp'
import { runFailureMessage } from '@/components/run-action'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import type { RunRecord } from '@/lib/runs'
import {
  DISABLE_CONFIRM_TEXT,
  DOCKER_HINT,
  DEFAULT_POLICY_MISSING_TITLE,
  FIREWALL_ANYWHERE,
  FIREWALL_EMPTY_TEXT,
  addConfirmText,
  defaultPolicyText,
  deleteConfirmBody,
  enableConfirmText,
  errorHint,
  errorMessage,
  errorText,
  firewallDockerPorts,
  firewallDockerOrderBad,
  firewallDockerOrderText,
  firewallDockerUserText,
  firewallInstalled,
  firewallNftablesText,
  firewallRuleStats,
  firewallRunning,
  parseRuleTarget,
  pendingCountdown,
  pendingCountdownText,
  pendingForwardText,
  pendingRevertFailed,
  pendingTriggerText,
  portText,
  protectedRuleReason,
  ruleKey,
  rulePortText,
  ruleProtocolText,
  sourceText,
  useFirewallPending,
  useFirewallRecheck,
  useFirewallRefresh,
  useFirewallStatus,
  validateRuleForm,
  type FirewallItem,
  type FirewallPendingItem,
  type FirewallRule,
} from '@/lib/security'

type Busy = 'refresh' | 'delete' | 'enable' | 'disable' | null

interface ActionError {
  title: string
  message: string
  hint?: string | null
}

interface AddDialogState {
  action: 'allow' | 'deny'
  port: string
  protocol: 'tcp' | 'udp'
  from: string
  errors: Record<string, string>
  error: string | null
  phase: 'confirm' | 'dry' | 'run' | null
}

/* ---------- 顶部状态、统计与操作 ---------- */

function StatusItem({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-0.5">
      <span className="text-xs text-ink-3">{label}</span>
      <span className="min-w-0 text-sm">{children}</span>
    </div>
  )
}

function StatusCard({ item }: { item: FirewallItem }) {
  const running = firewallRunning(item)
  const policy = defaultPolicyText(item)

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>系统防火墙</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        <div className="grid grid-cols-2 gap-x-6 gap-y-3 sm:grid-cols-3 lg:grid-cols-5">
          <StatusItem label="管理器">
            <span className="mono">{item.manager || '—'}</span>
          </StatusItem>
          <StatusItem label="运行状态">
            <StatusLamp tone={running ? 'ok' : 'off'} label={running ? '运行中' : '未运行'} />
          </StatusItem>
          <StatusItem label="默认策略">
            <span
              className={policy ? 'mono' : 'mono text-ink-3'}
              title={policy ? undefined : DEFAULT_POLICY_MISSING_TITLE}
            >
              {policy || '—'}
            </span>
          </StatusItem>
          <StatusItem label="SSH 端口">
            <span className="mono">{portText(item.ssh_port)}</span>
          </StatusItem>
          <StatusItem label="面板端口">
            <span className="mono">{portText(item.zaobot_port)}</span>
          </StatusItem>
        </div>
        <p className="text-xs text-ink-3">
          启用前会先放行 SSH 与面板端口并做本机连通自检，任一失败会自动停用；这两个端口的放行规则不能在这里删除。
        </p>
      </CardContent>
    </Card>
  )
}

function StatTile({ label, value }: { label: string; value: number }) {
  return (
    <div
      role="group"
      aria-label={label + '：' + value}
      className="flex min-w-0 flex-col gap-0.5 rounded-xl border border-border bg-card p-3 shadow-[var(--shadow-card)]"
    >
      <span className="num text-xl leading-tight font-semibold text-ink">{value}</span>
      <span className="truncate text-xs text-ink-3">{label}</span>
    </div>
  )
}

function FirewallStats({ item }: { item: FirewallItem }) {
  const stats = firewallRuleStats(item)
  return (
    <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
      <StatTile label="端口规则数" value={stats.total} />
      <StatTile label="允许数" value={stats.allow} />
      <StatTile label="拒绝数" value={stats.deny} />
      <StatTile label="受保护规则数" value={stats.protected} />
    </div>
  )
}

function ToggleButton({
  running,
  busy,
  onToggle,
}: {
  running: boolean
  busy: Busy
  onToggle: () => void
}) {
  const toggleBusy = busy === 'enable' || busy === 'disable'
  const otherBusy = busy !== null && !toggleBusy
  const label = toggleBusy
    ? (running ? '停用中…' : '启用中…')
    : (running ? '停用防火墙' : '启用防火墙')

  return (
    <Button
      variant={running ? 'danger' : 'default'}
      className="gap-2"
      aria-pressed={running}
      disabled={otherBusy}
      title={otherBusy ? '另一个操作正在进行。' : undefined}
      onClick={onToggle}
    >
      {toggleBusy ? (
        <Loader2Icon data-icon="inline-start" className="animate-spin" />
      ) : (
        <span
          aria-hidden="true"
          className={
            'relative inline-flex h-[16px] w-[28px] shrink-0 items-center rounded-full transition-colors '
            + (running ? 'bg-white/35' : 'bg-black/20')
          }
        >
          <span
            className={
              'block size-3 rounded-full bg-white shadow-sm transition-transform '
              + (running ? 'translate-x-[13px]' : 'translate-x-[3px]')
            }
          />
        </span>
      )}
      {label}
    </Button>
  )
}

function FirewallEmpty({
  onRefresh,
  rechecking,
  nftablesText,
}: {
  onRefresh: () => void
  rechecking: boolean
  nftablesText?: string | null
}) {
  const body = nftablesText
    ? nftablesText + ' 装上 ufw 或 firewalld 并启用后，这里会显示状态与规则。'
    : '装上 ufw 或 firewalld 并启用后，这里会显示状态与规则。'

  return (
    <Card className="gap-0 py-0">
      <div className="p-4">
        <EmptyState
          icon={ShieldIcon}
          title={FIREWALL_EMPTY_TEXT}
          body={body}
          action={
            <Button variant="outline" size="sm" disabled={rechecking} onClick={onRefresh}>
              <RefreshCwIcon data-icon="inline-start" className={rechecking ? 'animate-spin' : undefined} />
              刷新
            </Button>
          }
        />
      </div>
    </Card>
  )
}

/* ---------- 规则表 ---------- */

function ActionBadge({ action }: { action: string | undefined }) {
  if (action === 'deny') return <Badge variant="danger">拒绝</Badge>
  return <Badge variant="ok">允许</Badge>
}

function RuleState({ item, rule }: { item: FirewallItem; rule: FirewallRule }) {
  const running = firewallRunning(item)
  const guarded = Boolean(protectedRuleReason(rule, item))
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <Badge variant={running ? 'ok' : 'neutral'}>{running ? '生效中' : '未生效'}</Badge>
      {guarded ? <Badge variant="warn">受保护</Badge> : null}
    </span>
  )
}

function RulesPanel({
  item,
  busy,
  onAdd,
  onDelete,
}: {
  item: FirewallItem
  busy: Busy
  onAdd: () => void
  onDelete: (rule: FirewallRule) => void
}) {
  const rules = Array.isArray(item.rules) ? item.rules : []
  const anyBusy = busy !== null

  const columns: Array<DataColumn<FirewallRule>> = [
    {
      key: 'protocol',
      title: '协议',
      className: 'w-[64px]',
      render: (rule) => (
        <span className="mono uppercase">{ruleProtocolText(rule && rule.to)}</span>
      ),
    },
    {
      key: 'port',
      title: '端口',
      className: 'w-[88px]',
      render: (rule) => (
        <span className="mono" title={rule && rule.to ? String(rule.to) : undefined}>
          {rulePortText(rule && rule.to)}
        </span>
      ),
    },
    {
      key: 'source',
      title: '来源',
      truncate: 'mid',
      titleValue: (rule) => sourceText(rule && rule.from),
      render: (rule) => (
        <span className={rule && rule.from && rule.from !== FIREWALL_ANYWHERE ? 'mono' : 'text-ink-3'}>
          {sourceText(rule && rule.from)}
        </span>
      ),
    },
    {
      key: 'action',
      title: '动作/策略',
      className: 'w-[88px]',
      render: (rule) => <ActionBadge action={rule && rule.action} />,
    },
    {
      key: 'state',
      title: '状态',
      className: 'w-[132px]',
      render: (rule) => <RuleState item={item} rule={rule} />,
    },
    {
      key: 'note',
      title: '备注',
      truncate: 'mid',
      titleValue: (rule) => (rule && (rule.comment || rule.note)) || undefined,
      render: (rule) => <span className="text-ink-2">{(rule && (rule.comment || rule.note)) || '—'}</span>,
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[88px] text-right',
      render: (rule) => {
        const protectedReason = protectedRuleReason(rule, item)
        const target = parseRuleTarget(rule && rule.to)
        const reason = anyBusy
          ? '另一个操作正在进行。'
          : protectedReason
            || (!target.port ? '无法从「' + String((rule && rule.to) || '—') + '」解析出端口，不能安全删除。' : undefined)
        return (
          <Button
            variant="ghost"
            size="sm"
            disabled={Boolean(reason)}
            title={reason}
            aria-label={'删除规则 ' + String((rule && rule.to) || '')}
            onClick={() => onDelete(rule)}
          >
            <Trash2Icon data-icon="inline-start" />
            删除
          </Button>
        )
      },
    },
  ]

  return (
    <Card className="min-w-0 gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>
          端口规则 <span className="text-xs font-normal text-ink-3">{rules.length} 条</span>
        </CardTitle>
      </CardHeader>
      <DataTable
        columns={columns}
        rows={rules}
        rowKey={ruleKey}
        caption="系统防火墙规则"
        minWidth={720}
        empty={
          <div className="flex flex-col items-center gap-2 py-1">
            <span className="text-ink-3">端口列表为空</span>
            <Button size="sm" variant="outline" disabled={anyBusy} onClick={onAdd}>
              <PlusIcon data-icon="inline-start" />
              添加第一条规则
            </Button>
          </div>
        }
      />
    </Card>
  )
}

/* ---------- 新增对话框 ---------- */

function AddRuleDialog({
  dialog,
  manager,
  onUpdate,
  onClose,
  onSubmit,
}: {
  dialog: AddDialogState | null
  manager: string | null | undefined
  onUpdate: (patch: Partial<AddDialogState>) => void
  onClose: () => void
  onSubmit: () => void
}) {
  if (!dialog) return null
  const busy = dialog.phase !== null
  const allow = dialog.action !== 'deny'
  const pendingLabel = dialog.phase === 'confirm' ? '确认中…' : dialog.phase === 'dry' ? '预演中…' : dialog.phase === 'run' ? '执行中…' : '提交'

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
    >
      <DialogContent className="sm:max-w-md" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>新增规则</DialogTitle>
          <DialogDescription className="sr-only">新增一条系统防火墙规则</DialogDescription>
        </DialogHeader>
        <p className="text-sm text-ink-2">
          管理器取状态接口给出的 <span className="mono">{manager || '—'}</span>；与后端探测结果不一致时动作会被拒绝。
        </p>

        <FieldGroup className="gap-3">
          <Field orientation="horizontal">
            <FieldLabel>动作</FieldLabel>
            <ToggleGroup
              type="single"
              value={allow ? 'allow' : 'deny'}
              disabled={busy}
              aria-label="动作"
              onValueChange={(value) => {
                if (!value) return
                onUpdate({ action: value === 'deny' ? 'deny' : 'allow', from: value === 'deny' ? '' : dialog.from })
              }}
            >
              <ToggleGroupItem value="allow" aria-label="允许">允许</ToggleGroupItem>
              <ToggleGroupItem value="deny" aria-label="拒绝">拒绝</ToggleGroupItem>
            </ToggleGroup>
          </Field>

          <Field data-invalid={Boolean(dialog.errors.port) || undefined}>
            <FieldLabel htmlFor="firewall-port">端口</FieldLabel>
            <Input
              id="firewall-port"
              type="number"
              min={1}
              max={65535}
              inputMode="numeric"
              className="mono"
              autoFocus
              value={dialog.port}
              disabled={busy}
              aria-invalid={Boolean(dialog.errors.port)}
              onChange={(event) => onUpdate({ port: event.target.value })}
            />
            {dialog.errors.port ? <FieldError>{dialog.errors.port}</FieldError> : <span className="text-xs text-ink-3">1 到 65535。</span>}
          </Field>

          <Field orientation="horizontal">
            <FieldLabel>协议</FieldLabel>
            <ToggleGroup
              type="single"
              value={dialog.protocol}
              disabled={busy}
              aria-label="协议"
              onValueChange={(value) => {
                if (!value) return
                onUpdate({ protocol: value === 'udp' ? 'udp' : 'tcp' })
              }}
            >
              <ToggleGroupItem value="tcp" aria-label="tcp">tcp</ToggleGroupItem>
              <ToggleGroupItem value="udp" aria-label="udp">udp</ToggleGroupItem>
            </ToggleGroup>
          </Field>

          {allow ? (
            <Field data-invalid={Boolean(dialog.errors.from) || undefined}>
              <FieldLabel htmlFor="firewall-from">来源</FieldLabel>
              <Input
                id="firewall-from"
                className="mono"
                autoComplete="off"
                placeholder="10.0.0.0/8"
                value={dialog.from}
                disabled={busy}
                aria-invalid={Boolean(dialog.errors.from)}
                onChange={(event) => onUpdate({ from: event.target.value })}
              />
              {dialog.errors.from
                ? <FieldError>{dialog.errors.from}</FieldError>
                : <span className="text-xs text-ink-3">可空，表示所有地址。只接受 IP 或 CIDR；最终由后端校验。</span>}
            </Field>
          ) : null}
        </FieldGroup>

        {dialog.error ? <p role="alert" className="text-sm text-danger">{dialog.error}</p> : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
          <Button disabled={busy} onClick={onSubmit}>
            {busy ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
            {pendingLabel}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------- 防自锁回滚横幅（C2-03） ---------- */

/** 常驻横幅：列出待确认的自动回滚记录。
 * 记录为空或查询失败时整块隐藏，规则表照常工作；动作失败沿用页面顶部错误区。 */
function FirewallPendingBanner({
  active,
  onActionError,
}: {
  active: boolean
  onActionError: (error: ActionError | null) => void
}) {
  const { runs } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog } = useConfirm()
  const pending = useFirewallPending(active)
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000))
  const [busy, setBusy] = useState<string | null>(null)

  const items = pending.data && Array.isArray(pending.data.items) ? pending.data.items : []
  const hasItems = items.length > 0

  /* 倒计时每秒本地刷新；记录本身仍靠 10 秒轮询更新。 */
  useEffect(() => {
    if (!hasItems) return undefined
    setNowSec(Math.floor(Date.now() / 1000))
    const timer = window.setInterval(() => {
      setNowSec(Math.floor(Date.now() / 1000))
    }, 1000)
    return () => window.clearInterval(timer)
  }, [hasItems])

  async function act(item: FirewallPendingItem, kind: 'confirm' | 'revert') {
    if (busy) return
    const keep = kind === 'confirm'
    const label = keep ? '保留' : '回滚'
    const confirmed = await confirm({
      tone: keep ? 'default' : 'danger',
      title: keep ? '保留这次防火墙变更' : '立即回滚防火墙变更',
      body: keep
        ? '保留后不再自动回滚；如果这次是误操作，你将失去自动兜底。'
        : pendingForwardText(item) + '。将恢复为变更前的状态。',
      confirmLabel: keep ? '保留' : '立即回滚',
    })
    if (!confirmed) return

    const key = item.id + ':' + kind
    setBusy(key)
    onActionError(null)
    try {
      const result = await runs.dryThenRun(
        keep ? 'firewall_revert_confirm' : 'firewall_revert_now',
        { id: item.id },
      )
      if (!result.ok) {
        const message = runFailureMessage(result)
        toast.error(label + '失败：' + message)
        onActionError({ title: label + '失败', message })
        return
      }
      toast.success(keep ? '已保留这次变更' : '已立即回滚')
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['firewall', 'pending'] }),
        queryClient.invalidateQueries({ queryKey: ['security', 'firewall'] }),
      ])
    } catch (error) {
      const message = errorText(error)
      toast.error(label + '失败：' + message)
      onActionError({ title: label + '失败', message, hint: errorHint(error) })
    } finally {
      setBusy(null)
    }
  }

  if (!active || pending.isError || !hasItems) return null

  const fetchedAtSec = Math.floor(pending.dataUpdatedAt / 1000)

  return (
    <>
      {items.map((item) => {
        const elapsed = Math.max(0, nowSec - fetchedAtSec)
        const countdown = pendingCountdown(item, nowSec, elapsed)
        return (
          <Alert
            key={item.id}
            variant="warning"
            className="has-data-[slot=alert-action]:pr-2.5 sm:has-data-[slot=alert-action]:pr-40"
          >
            <AlertCircleIcon />
            <AlertTitle className="flex min-w-0 flex-wrap items-baseline gap-x-1">
              <span className="min-w-0">{pendingTriggerText(item)}：</span>
              <span className="whitespace-nowrap">
                {countdown > 0 ? pendingCountdownText(countdown) + '后自动回滚' : '即将自动回滚'}
              </span>
            </AlertTitle>
            <AlertDescription className="flex min-w-0 flex-col gap-1">
              <span className="min-w-0 break-words">{pendingForwardText(item)}</span>
              {pendingRevertFailed(item) ? (
                <span className="font-medium">自动回滚已失败 {item.attempts} 次，请立即检查</span>
              ) : null}
            </AlertDescription>
            {/* sm:col-auto 不能删：绝对定位子元素若带 col-span-full，包含块会变成该网格区域，sm:pr-40 会变成 140px 死白。 */}
            <AlertAction className="static col-span-full mt-2 flex flex-col gap-2 sm:absolute sm:col-auto sm:top-2 sm:right-2 sm:mt-0 sm:flex-row sm:flex-wrap sm:justify-end">
              <Button
                size="sm"
                disabled={busy !== null}
                onClick={() => void act(item, 'confirm')}
              >
                {busy === item.id + ':confirm' ? '处理中…' : '保留'}
              </Button>
              <Button
                size="sm"
                variant="danger"
                disabled={busy !== null}
                onClick={() => void act(item, 'revert')}
              >
                {busy === item.id + ':revert' ? '处理中…' : '立即回滚'}
              </Button>
            </AlertAction>
          </Alert>
        )
      })}
      {dialog}
    </>
  )
}

/* ---------- 页签 ---------- */

export function FirewallTab({ active }: { active: boolean }) {
  const { runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const status = useFirewallStatus(active)
  const recheck = useFirewallRecheck()
  const refreshStatus = useFirewallRefresh()

  const [busy, setBusy] = useState<Busy>(null)
  const busyRef = useRef<Busy>(null)
  const [actionError, setActionError] = useState<ActionError | null>(null)
  const [hintDismissed, setHintDismissed] = useState(false)
  const [dialog, setDialog] = useState<AddDialogState | null>(null)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)

  const data = status.data
  const item = (data && data.item) || null
  const dockerPorts = firewallDockerPorts(item)
  const dockerUserText = firewallDockerUserText(item)
  const dockerOrderText = firewallDockerOrderText(item)
  const dockerOrderBad = firewallDockerOrderBad(item) && dockerPorts.length > 0
  const installed = firewallInstalled(item)
  const loading = status.isLoading && !data
  const statusError = status.error
  const rechecking = busy === 'refresh' || recheck.isPending

  function startBusy(next: Exclude<Busy, null>) {
    busyRef.current = next
    setBusy(next)
  }

  function endBusy(key: Exclude<Busy, null>) {
    if (busyRef.current === key) {
      busyRef.current = null
      setBusy(null)
    }
  }

  async function refresh() {
    if (busyRef.current) return
    startBusy('refresh')
    setActionError(null)
    try {
      await recheck.mutateAsync()
    } catch (error) {
      setActionError({ title: '重新检查失败', message: errorText(error), hint: errorHint(error) })
    } finally {
      endBusy('refresh')
    }
  }

  async function toggle() {
    if (!item || !firewallInstalled(item) || busyRef.current) return
    const enabling = !firewallRunning(item)
    const panelPort = Number(item.zaobot_port)
    if (enabling && !(Number.isInteger(panelPort) && panelPort >= 1 && panelPort <= 65535)) {
      setActionError({ title: '无法启用', message: '接口没有给出面板端口，无法保证启用后还能访问面板。' })
      return
    }

    const confirmed = await confirm({
      tone: 'danger',
      title: enabling ? '启用系统防火墙' : '停用系统防火墙',
      body: enabling ? enableConfirmText(item) : DISABLE_CONFIRM_TEXT,
      confirmLabel: enabling ? '启用' : '停用',
    })
    if (!confirmed) return

    const key = enabling ? 'enable' : 'disable'
    startBusy(key)
    setActionError(null)
    const label = enabling ? '启用' : '停用'
    try {
      const result = await runs.dryThenRun(
        enabling ? 'firewall_enable' : 'firewall_disable',
        enabling ? { manager: item.manager, zaobot_port: panelPort } : { manager: item.manager },
      )
      if (!result.ok) {
        const message = runFailureMessage(result)
        toast.error(label + '失败：' + message)
        setActionError({ title: label + '失败', message })
        return
      }
      toast.success(enabling ? '防火墙已启用' : '防火墙已停用')
      setRunReport(result.run)
      await refreshStatus()
    } catch (error) {
      const message = errorText(error)
      toast.error(label + '失败：' + message)
      setActionError({ title: label + '失败', message, hint: errorHint(error) })
    } finally {
      endBusy(key)
    }
  }

  /* ---------- 新增 ---------- */

  function openAdd() {
    if (!installed || busyRef.current) return
    setActionError(null)
    setDialog({ action: 'allow', port: '', protocol: 'tcp', from: '', errors: {}, error: null, phase: null })
  }

  function updateDialog(patch: Partial<AddDialogState>) {
    setDialog((current) => (current && !current.phase ? { ...current, ...patch, errors: {}, error: patch.error !== undefined ? patch.error : null } : current))
  }

  function closeDialog() {
    setDialog((current) => (current && !current.phase ? null : current))
  }

  async function submitDialog() {
    const current = dialog
    if (!current || current.phase) return
    if (!item || !firewallInstalled(item)) {
      setDialog({ ...current, error: FIREWALL_EMPTY_TEXT })
      return
    }

    const checked = validateRuleForm(current)
    if (!checked.params) {
      setDialog({ ...current, errors: checked.errors, error: null })
      return
    }
    const rule = checked.params
    setDialog({ ...current, errors: {}, error: null, phase: 'confirm' })

    const confirmed = await confirm({
      title: (rule.action === 'deny' ? '拒绝端口 ' : '允许端口 ') + rule.port + '/' + rule.protocol,
      body: addConfirmText(rule),
      confirmLabel: rule.action === 'deny' ? '拒绝' : '允许',
    })
    if (!confirmed) {
      setDialog((open) => (open ? { ...open, phase: null } : open))
      return
    }
    if (!dialog) return
    setDialog((open) => (open ? { ...open, phase: 'dry' } : open))

    const params: Record<string, unknown> = { manager: item.manager, port: rule.port, protocol: rule.protocol }
    if (rule.from) params.from = rule.from
    if (rule.action === 'deny' && item.zaobot_port !== null && item.zaobot_port !== undefined && item.zaobot_port !== '') {
      const panelPort = Number(item.zaobot_port)
      if (Number.isFinite(panelPort)) params.zaobot_port = panelPort
    }

    try {
      const result = await runs.dryThenRun(rule.action === 'deny' ? 'firewall_deny' : 'firewall_allow', params)
      if (!result.ok) {
        const message = runFailureMessage(result)
        setDialog((open) => (open ? { ...open, phase: null, error: message } : open))
        return
      }
      setDialog(null)
      toast.success((rule.action === 'deny' ? '已拒绝 ' : '已允许 ') + rule.port + '/' + rule.protocol)
      setRunReport(result.run)
      await refreshStatus()
    } catch (error) {
      setDialog((open) => (open ? { ...open, phase: null, error: errorText(error) } : open))
    }
  }

  /* ---------- 删除 ---------- */

  async function removeRule(rule: FirewallRule) {
    if (!item || !firewallInstalled(item) || !rule || busyRef.current) return
    const reason = protectedRuleReason(rule, item)
    if (reason) {
      setActionError({ title: '这条规则不能删除', message: reason })
      return
    }

    const target = parseRuleTarget(rule.to)
    if (!target.port) {
      setActionError({
        title: '这条规则不能删除',
        message: '规则的目标 ' + String(rule.to || '—') + ' 不是「端口/协议」，无法生成与后端一致的删除参数。',
      })
      return
    }

    const from = rule.from && rule.from !== FIREWALL_ANYWHERE ? String(rule.from) : undefined
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除规则 ' + (rule.to || target.port),
      body: deleteConfirmBody(rule),
      confirmLabel: '删除',
      requireText: String(target.port),
    })
    if (!confirmed) return

    startBusy('delete')
    setActionError(null)
    const params: Record<string, unknown> = {
      manager: item.manager,
      port: target.port,
      protocol: target.protocol,
      zaobot_port: item.zaobot_port,
    }
    if (from) params.from = from

    try {
      const result = await runs.dryThenRun('firewall_delete', params)
      if (!result.ok) {
        const message = runFailureMessage(result)
        toast.error('删除失败：' + message)
        setActionError({ title: '删除失败', message })
        return
      }
      toast.success('规则已删除')
      setRunReport(result.run)
      await refreshStatus()
    } catch (error) {
      const message = errorText(error)
      toast.error('删除失败：' + message)
      setActionError({ title: '删除失败', message, hint: errorHint(error) })
    } finally {
      endBusy('delete')
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <FirewallPendingBanner active={active} onActionError={setActionError} />

      {statusError ? (
        <Alert variant="destructive">
          <AlertCircleIcon />
          <AlertTitle>{errorMessage(statusError)}</AlertTitle>
          <AlertDescription>
            {errorHint(statusError) ? <span className="block">{errorHint(statusError)}</span> : null}
            <span className="block">轮询失败时会保留上一次读到的数据。</span>
          </AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={refresh}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {actionError ? (
        <Alert variant="destructive">
          <AlertTitle>{actionError.title}</AlertTitle>
          <AlertDescription>
            <span className="block">{actionError.message}</span>
            {actionError.hint ? <span className="block">{actionError.hint}</span> : null}
          </AlertDescription>
          <AlertAction>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="关闭错误提示"
              onClick={() => setActionError(null)}
            >
              <XIcon />
            </Button>
          </AlertAction>
        </Alert>
      ) : null}

      {loading ? (
        <Card className="gap-0 py-0">
          <div className="flex flex-col gap-2 p-4">
            <Skeleton className="h-5 w-32" />
            <Skeleton className="h-9 w-full" />
          </div>
        </Card>
      ) : installed ? (
        <>
          <StatusCard item={item!} />
          <FirewallStats item={item!} />
          <div className="flex flex-wrap items-center gap-2">
            <Button disabled={busy !== null} onClick={openAdd}>
              <PlusIcon data-icon="inline-start" />
              添加端口规则
            </Button>
            <Button
              variant="outline"
              disabled={busy !== null || rechecking}
              onClick={refresh}
            >
              <RefreshCwIcon
                data-icon="inline-start"
                className={busy === 'refresh' || rechecking ? 'animate-spin' : undefined}
              />
              {busy === 'refresh' ? '重新检查中…' : '刷新'}
            </Button>
            <div className="ml-auto">
              <ToggleButton
                running={firewallRunning(item!)}
                busy={busy}
                onToggle={toggle}
              />
            </div>
          </div>
        </>
      ) : statusError ? null : (
        <FirewallEmpty onRefresh={refresh} rechecking={rechecking} nftablesText={firewallNftablesText(item)} />
      )}

      {dockerOrderBad ? (
        <Alert variant="destructive">
          <AlertCircleIcon />
          <AlertTitle>DOCKER-USER 顺序异常，规则可能不生效</AlertTitle>
          <AlertDescription className="flex min-w-0 flex-col gap-1">
            {dockerOrderText ? (
              <span className="min-w-0 break-words">{dockerOrderText}</span>
            ) : null}
            <span className="min-w-0 break-words">
              面板不接管 DOCKER-USER；请人工检查 FORWARD 顺序，或把容器 publish 改为 127.0.0.1 由 nginx 反代。
            </span>
          </AlertDescription>
        </Alert>
      ) : null}

      {!hintDismissed ? (
        <Alert className="border-primary/30 bg-accent">
          <AlertTitle>Docker 与系统防火墙</AlertTitle>
          <AlertDescription className="flex min-w-0 flex-col gap-1">
            {dockerPorts.length > 0 ? (
              <>
                <span className="min-w-0 break-words">
                  {dockerPorts.length} 个容器把端口发布到所有网卡，绕过 ufw/firewalld：
                </span>
                <ul className="flex flex-col gap-1">
                  {dockerPorts.map((entry, index) => (
                    <li key={entry.container + '|' + entry.ports + '|' + index} className="mono text-xs break-all">
                      <span className="text-ink-3">{entry.container}</span>：{entry.ports}
                    </li>
                  ))}
                </ul>
                {dockerUserText ? (
                  <span className="min-w-0 break-words text-xs text-ink-3">{dockerUserText}</span>
                ) : null}
                {dockerOrderText && !dockerOrderBad ? (
                  <span className="min-w-0 break-words text-xs text-ink-3">{dockerOrderText}</span>
                ) : null}
                <span className="min-w-0 break-words">
                  面板不接管 DOCKER-USER；可把 publish 改为 127.0.0.1 由 nginx 反代，或用 Docker 自身规则限制。
                </span>
              </>
            ) : (
              DOCKER_HINT
            )}
          </AlertDescription>
          <AlertAction>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="关闭 Docker 提示"
              onClick={() => setHintDismissed(true)}
            >
              <XIcon />
            </Button>
          </AlertAction>
        </Alert>
      ) : null}

      {installed && !loading ? (
        <RulesPanel item={item!} busy={busy} onAdd={openAdd} onDelete={removeRule} />
      ) : null}

      <AddRuleDialog
        dialog={dialog}
        manager={item && item.manager}
        onUpdate={updateDialog}
        onClose={closeDialog}
        onSubmit={submitDialog}
      />

      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
      {confirmDialog}
    </div>
  )
}