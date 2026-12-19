/* 设置 → 设备（ZAO-03A）：当前账号的客户端配对与已配对设备。
 *
 * 交互判据：
 * - 只对管理员本人可见（单管理员产品）；只调用浏览器 cookie 的
 *   `/v1/device/pairings` 与 `/v1/devices`。
 * - 新建设备配对成功后的配对码只显示一次，仅存在创建弹窗的 React state；
 *   关闭即清空，不进 toast / URL / localStorage / 日志。
 * - 配对记录显示 pending / claimed / approved / consumed / rejected / expired；
 *   claimed 可批准/拒绝，pending 只能拒绝（客户端还没领用，服务端也不会批准）。
 * - 状态轮询只在页面可见且还有 pending/claimed 时进行；间隔优先用服务端
 *   创建响应里的 poll_after_seconds，否则 5 秒；离开页签/卸载即停止。
 * - 已配对设备显示名称/平台/客户端版本/scope/状态/最后使用/批准与撤销时间；
 *   撤销必须确认，成功后以服务端列表刷新为准。
 * - 不展示设备 token/secret，也不实现客户端 claim/exchange。 */

import { useCallback, useEffect, useState } from 'react'
import {
  AlertTriangleIcon,
  BanIcon,
  CheckIcon,
  CopyIcon,
  KeyRoundIcon,
  Loader2Icon,
  MonitorSmartphoneIcon,
  PlusIcon,
  RefreshCwIcon,
  XIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { CodeBlock, CodeBlockContent, CodeBlockHeader, CodeBlockTitle } from '@/components/ui/code-block'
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
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from '@/components/ui/item'
import { Skeleton } from '@/components/ui/skeleton'
import { useConfirm } from '@/components/confirm-dialog'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import {
  DEFAULT_PAIRING_POLL_SECONDS,
  DEVICE_NAME_MAX,
  createDeviceApi,
  deviceStatusInfo,
  hasOpenPairings,
  normalizePollSeconds,
  pairingPollMs,
  pairingStatusInfo,
  platformLabel,
  safeDeviceError,
  useDevicePairings,
  useDevices,
  validateDeviceName,
  type ClientDevice,
  type CreateDevicePairingResult,
  type DevicePairing,
} from '@/lib/devices'
import { formatTimestamp } from '@/lib/env'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

function pairingLabel(pairing: DevicePairing): string {
  return pairing.device_name || pairing.name || '未命名配对'
}

function createAccountKey(user: { id?: number | string; username?: string } | null): string {
  if (!user) return 'anon'
  if (user.id !== undefined && user.id !== null && user.id !== '') return String(user.id)
  return user.username ? 'user:' + user.username : 'anon'
}

/* ---------------- 一次性配对码 ---------------- */

function CopyPairingCodeButton({ value }: { value: string }) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle')

  useEffect(() => {
    setState('idle')
  }, [value])

  useEffect(() => {
    if (state !== 'copied') return undefined
    const timer = window.setTimeout(() => setState('idle'), 2000)
    return () => window.clearTimeout(timer)
  }, [state])

  async function copy() {
    try {
      if (!navigator.clipboard || typeof navigator.clipboard.writeText !== 'function') {
        setState('failed')
        return
      }
      await navigator.clipboard.writeText(value)
      setState('copied')
    } catch {
      setState('failed')
    }
  }

  return (
    <div className="flex flex-wrap items-center gap-2">
      <Button type="button" size="sm" variant="outline" onClick={() => void copy()}>
        {state === 'copied' ? (
          <CheckIcon data-icon="inline-start" />
        ) : (
          <CopyIcon data-icon="inline-start" />
        )}
        {state === 'copied' ? '已复制' : '复制配对码'}
      </Button>
      {state === 'failed' ? (
        <span className="text-xs text-danger" role="status">
          复制失败，请手动选择上面的配对码复制。
        </span>
      ) : null}
    </div>
  )
}

function CreatePairingDialog({
  open,
  onOpenChange,
  onCreated,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onCreated: (result: CreateDevicePairingResult) => void
}) {
  const { api } = useServices()
  const [name, setName] = useState('')
  const [createdName, setCreatedName] = useState('')
  const [result, setResult] = useState<CreateDevicePairingResult | null>(null)
  const [fieldError, setFieldError] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  /* 关闭即清空：配对码只活在这一个组件的 state 里。 */
  useEffect(() => {
    if (open) return
    setName('')
    setCreatedName('')
    setResult(null)
    setFieldError(null)
    setError(null)
    setBusy(false)
  }, [open])

  async function submit() {
    if (busy) return
    const trimmed = name.trim()
    const problem = validateDeviceName(trimmed)
    if (problem) {
      setFieldError(problem)
      return
    }
    setFieldError(null)
    setError(null)
    setBusy(true)
    try {
      const created = await createDeviceApi(api).createPairing(trimmed)
      if (!created.code) {
        throw new Error('响应缺少配对码')
      }
      setCreatedName(trimmed)
      setResult(created)
      onCreated(created)
    } catch (reason) {
      setError(safeDeviceError(reason))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (!value && busy) return
        onOpenChange(value)
      }}
    >
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!busy}>
        {result ? (
          <div className="flex min-w-0 flex-col gap-4">
            <DialogHeader>
              <DialogTitle>配对码已生成</DialogTitle>
              <DialogDescription>
                配对码只显示这一次。关闭后无法再次查看；过期或丢失请重新创建。
              </DialogDescription>
            </DialogHeader>

            <Alert variant="warning">
              <AlertTriangleIcon />
              <AlertTitle>只显示一次</AlertTitle>
              <AlertDescription className="flex flex-col gap-1">
                <span>把配对码交给客户端后，在本页「配对记录」里核对并批准这台设备。</span>
                <span>不要把配对码放进 URL、聊天群或日志；不要发给不认识的设备。</span>
              </AlertDescription>
            </Alert>

            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="text-xs text-ink-3">设备名称</span>
              <span className="mono truncate text-sm" title={createdName}>
                {createdName}
              </span>
            </div>

            <CodeBlock>
              <CodeBlockHeader>
                <CodeBlockTitle>配对码（仅此一次）</CodeBlockTitle>
              </CodeBlockHeader>
              <CodeBlockContent wrap className="text-sm tracking-[0.18em]" data-testid="device-pairing-code">
                {result.code}
              </CodeBlockContent>
            </CodeBlock>

            <CopyPairingCodeButton value={result.code} />

            <div className="flex min-w-0 flex-col gap-1 text-sm text-ink-2">
              <p className="break-words">
                有效至 {result.expiresAt ? formatTimestamp(result.expiresAt) : '约 10 分钟内'}。
              </p>
              <p className="break-words">
                在 ZAO 客户端选择「添加设备」，输入或扫描上面的配对码；
                客户端提交申请后，回到本页「配对记录」点「批准」。
              </p>
              <p className="text-xs text-ink-3">
                批准只确认这台安装；客户端还要用设备私钥完成一次签名交换，之后才会出现在「已配对设备」。
              </p>
            </div>

            <DialogFooter>
              <Button onClick={() => onOpenChange(false)}>我已保存，关闭</Button>
            </DialogFooter>
          </div>
        ) : (
          <form
            className="flex flex-col gap-4"
            onSubmit={(event) => {
              event.preventDefault()
              void submit()
            }}
          >
            <DialogHeader>
              <DialogTitle>新建设备配对</DialogTitle>
              <DialogDescription>
                先为设备起一个容易识别的名称，再把一次性配对码交给 ZAO 客户端。
              </DialogDescription>
            </DialogHeader>

            <FieldGroup className="gap-4">
              <Field data-invalid={fieldError ? true : undefined}>
                <FieldLabel htmlFor="device-pairing-name">设备名称</FieldLabel>
                <Input
                  id="device-pairing-name"
                  value={name}
                  disabled={busy}
                  autoComplete="off"
                  maxLength={DEVICE_NAME_MAX}
                  placeholder="例如：办公 Mac"
                  aria-invalid={fieldError ? true : undefined}
                  onChange={(event) => {
                    setName(event.target.value)
                    setFieldError(null)
                  }}
                />
                <FieldDescription>
                  1-{DEVICE_NAME_MAX} 个字符，用于在配对记录里识别这次配对。
                </FieldDescription>
              </Field>
              {fieldError ? <FieldError>{fieldError}</FieldError> : null}
            </FieldGroup>

            {error ? (
              <Alert variant="destructive">
                <AlertTitle>创建配对失败</AlertTitle>
                <AlertDescription className="break-words">{error}</AlertDescription>
              </Alert>
            ) : null}

            <DialogFooter>
              <Button type="button" variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>
                取消
              </Button>
              <Button type="submit" disabled={busy}>
                {busy ? (
                  <Loader2Icon data-icon="inline-start" className="animate-spin" />
                ) : (
                  <PlusIcon data-icon="inline-start" />
                )}
                {busy ? '创建中…' : '创建配对码'}
              </Button>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 页面 ---------------- */

export function DevicesSection() {
  const { api, user, status } = useServices()
  const accountKey = createAccountKey(user)
  const [createOpen, setCreateOpen] = useState(false)
  const [pollSeconds, setPollSeconds] = useState(DEFAULT_PAIRING_POLL_SECONDS)
  const [actionError, setActionError] = useState<string | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const { confirm, dialog: confirmDialog } = useConfirm()

  const visibleInterval = useVisiblePolling(pairingPollMs(pollSeconds))
  const pairingsQuery = useDevicePairings(accountKey, status === 'authed', visibleInterval)
  const devicesQuery = useDevices(accountKey, status === 'authed')

  const refetchVisible = useCallback(() => {
    void pairingsQuery.refetch()
    void devicesQuery.refetch()
  }, [pairingsQuery.refetch, devicesQuery.refetch])
  useVisibilityRefetch(refetchVisible)

  /* 切换账号：关闭上一个账号的创建弹窗与错误，轮询间隔回到默认。 */
  useEffect(() => {
    setCreateOpen(false)
    setActionError(null)
    setBusy(null)
    setPollSeconds(DEFAULT_PAIRING_POLL_SECONDS)
  }, [accountKey])

  const pairings = pairingsQuery.data ?? []
  const devices = devicesQuery.data ?? []
  const activeDevices = devices.filter((device) => device.status === 'active').length
  const openPairings = hasOpenPairings(pairings)

  async function refresh() {
    setActionError(null)
    await Promise.all([pairingsQuery.refetch(), devicesQuery.refetch()])
  }

  async function approvePairing(pairing: DevicePairing) {
    if (busy) return
    const key = 'approve:' + pairing.id
    setActionError(null)
    setBusy(key)
    try {
      await createDeviceApi(api).approvePairing(pairing.id)
      toast.success('已批准配对「' + pairingLabel(pairing) + '」，请回到客户端完成连接')
      await Promise.all([pairingsQuery.refetch(), devicesQuery.refetch()])
    } catch (reason) {
      setActionError(safeDeviceError(reason))
    } finally {
      setBusy(null)
    }
  }

  async function rejectPairing(pairing: DevicePairing) {
    if (busy) return
    const key = 'reject:' + pairing.id
    setActionError(null)
    setBusy(key)
    try {
      await createDeviceApi(api).rejectPairing(pairing.id)
      toast.success('已拒绝配对「' + pairingLabel(pairing) + '」')
      await pairingsQuery.refetch()
    } catch (reason) {
      setActionError(safeDeviceError(reason))
    } finally {
      setBusy(null)
    }
  }

  async function revokeDevice(device: ClientDevice) {
    if (busy) return
    const label = device.name || '未命名设备'
    const approved = await confirm({
      tone: 'danger',
      title: '撤销设备「' + label + '」？',
      body: (
        <div className="flex flex-col gap-1">
          <p>该设备的 access/refresh token 会立即失效，客户端将无法再访问 Bot。</p>
          <p>撤销不会删除配对与审计记录；需要重新创建配对码并再次批准。</p>
        </div>
      ),
      confirmLabel: '撤销设备',
    })
    if (!approved) return

    setActionError(null)
    setBusy('revoke:' + device.id)
    try {
      await createDeviceApi(api).revokeDevice(device.id)
      toast.success('已撤销设备「' + label + '」')
      await devicesQuery.refetch()
    } catch (reason) {
      setActionError(safeDeviceError(reason))
    } finally {
      setBusy(null)
    }
  }

  const pairingColumns: Array<DataColumn<DevicePairing>> = [
    {
      key: 'name',
      title: '名称',
      truncate: 'short',
      render: (pairing) => (
        <span className="font-medium">{pairing.name || '未命名配对'}</span>
      ),
      titleValue: (pairing) => pairing.name,
    },
    {
      key: 'status',
      title: '状态',
      className: 'w-[104px]',
      render: (pairing) => {
        const info = pairingStatusInfo(pairing.status)
        return <Badge variant={info.tone}>{info.label}</Badge>
      },
    },
    {
      key: 'device',
      title: '设备',
      render: (pairing) =>
        pairing.device_name || pairing.platform ? (
          <span className="flex min-w-0 flex-col leading-tight">
            <span className="max-w-[24ch] truncate text-xs" title={pairing.device_name || undefined}>
              {pairing.device_name || '—'}
            </span>
            <span className="text-[11px] text-ink-3">{platformLabel(pairing.platform)}</span>
          </span>
        ) : (
          <span className="text-ink-3">—</span>
        ),
    },
    {
      key: 'created',
      title: '创建时间',
      className: 'w-[172px]',
      render: (pairing) => <span className="text-xs">{formatTimestamp(pairing.created_at)}</span>,
    },
    {
      key: 'expires',
      title: '过期时间',
      className: 'w-[172px]',
      render: (pairing) => <span className="text-xs">{formatTimestamp(pairing.expires_at)}</span>,
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[168px] text-right',
      render: (pairing) => {
        if (pairing.status === 'pending') {
          return (
            <Button
              type="button"
              size="xs"
              variant="outline"
              disabled={busy != null}
              title="客户端输入配对码后才能批准；现在可以拒绝这次配对"
              onClick={() => void rejectPairing(pairing)}
            >
              {busy === 'reject:' + pairing.id ? (
                <Loader2Icon data-icon="inline-start" className="animate-spin" />
              ) : (
                <XIcon data-icon="inline-start" />
              )}
              拒绝
            </Button>
          )
        }
        if (pairing.status === 'claimed') {
          return (
            <span className="flex justify-end gap-1">
              <Button
                type="button"
                size="xs"
                variant="outline"
                disabled={busy != null}
                onClick={() => void approvePairing(pairing)}
              >
                {busy === 'approve:' + pairing.id ? (
                  <Loader2Icon data-icon="inline-start" className="animate-spin" />
                ) : (
                  <CheckIcon data-icon="inline-start" />
                )}
                批准
              </Button>
              <Button
                type="button"
                size="xs"
                variant="outline"
                disabled={busy != null}
                onClick={() => void rejectPairing(pairing)}
              >
                {busy === 'reject:' + pairing.id ? (
                  <Loader2Icon data-icon="inline-start" className="animate-spin" />
                ) : (
                  <XIcon data-icon="inline-start" />
                )}
                拒绝
              </Button>
            </span>
          )
        }
        return <span className="text-ink-3">—</span>
      },
    },
  ]

  const deviceColumns: Array<DataColumn<ClientDevice>> = [
    {
      key: 'name',
      title: '名称',
      flex: 30,
      truncate: 'short',
      render: (device) => <span className="font-medium">{device.name || '未命名设备'}</span>,
      titleValue: (device) => device.name,
    },
    {
      key: 'platform',
      title: '平台',
      className: 'w-[88px]',
      render: (device) => <span className="text-xs">{platformLabel(device.platform)}</span>,
    },
    {
      key: 'client_version',
      title: '客户端版本',
      className: 'w-[108px]',
      truncate: 'short',
      render: (device) => (
        <span className="mono text-xs">{device.client_version || '—'}</span>
      ),
      titleValue: (device) => device.client_version,
    },
    {
      key: 'scopes',
      title: '作用域',
      render: (device) =>
        device.scopes.length ? (
          <span className="flex flex-wrap items-center gap-1">
            {device.scopes.map((scope) => (
              <Badge key={scope} variant="neutral" className="mono">
                {scope}
              </Badge>
            ))}
          </span>
        ) : (
          <span className="text-ink-3">—</span>
        ),
    },
    {
      key: 'status',
      title: '状态',
      className: 'w-[92px]',
      render: (device) => {
        const info = deviceStatusInfo(device.status)
        return <Badge variant={info.tone}>{info.label}</Badge>
      },
    },
    {
      key: 'last_seen',
      title: '最后使用',
      className: 'w-[172px]',
      render: (device) =>
        device.last_seen_at ? (
          <span className="text-xs">{formatTimestamp(device.last_seen_at)}</span>
        ) : (
          <span className="text-ink-3">从未使用</span>
        ),
    },
    {
      key: 'times',
      title: '批准 / 撤销',
      className: 'w-[230px]',
      render: (device) => (
        <span className="flex flex-col text-xs leading-tight">
          <span>批准 {formatTimestamp(device.approved_at)}</span>
          {device.revoked_at ? (
            <span className="text-danger">撤销 {formatTimestamp(device.revoked_at)}</span>
          ) : null}
        </span>
      ),
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[112px] text-right',
      render: (device) => {
        if (device.status === 'revoked') {
          return <span className="text-xs text-ink-3">已撤销</span>
        }
        return (
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={busy != null}
            onClick={() => void revokeDevice(device)}
          >
            {busy === 'revoke:' + device.id ? (
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
            ) : (
              <BanIcon data-icon="inline-start" />
            )}
            {busy === 'revoke:' + device.id ? '撤销中…' : '撤销'}
          </Button>
        )
      },
    },
  ]

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle className="flex flex-wrap items-center justify-between gap-2">
            <span>设备</span>
            <span className="flex flex-wrap gap-2">
              <Button
                size="sm"
                variant="outline"
                disabled={pairingsQuery.isFetching || devicesQuery.isFetching || busy != null}
                onClick={() => void refresh()}
              >
                <RefreshCwIcon
                  data-icon="inline-start"
                  className={pairingsQuery.isFetching || devicesQuery.isFetching ? 'animate-spin' : undefined}
                />
                刷新
              </Button>
              <Button size="sm" onClick={() => setCreateOpen(true)}>
                <PlusIcon data-icon="inline-start" />
                新建设备配对
              </Button>
            </span>
          </CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 p-4">
          <Item variant="outline" size="sm" className="rounded-lg">
            <ItemMedia variant="icon" className="text-primary">
              <MonitorSmartphoneIcon aria-hidden="true" />
            </ItemMedia>
            <ItemContent className="min-w-0 gap-1">
              <ItemTitle>设备概览</ItemTitle>
              <ItemDescription>
                这里只显示当前登录账号的设备。客户端需要先领取一次性配对码，再由你在这里批准。
              </ItemDescription>
              <ItemDescription className="text-xs">
                共 {activeDevices} 台已配对设备；{pairings.length} 条配对记录
                {openPairings ? '，有等待处理的配对。' : '。'}
                配对码与设备凭证不会在此页再次显示。
              </ItemDescription>
            </ItemContent>
            <ItemActions>
              <Badge variant={openPairings ? 'warn' : 'neutral'}>
                {openPairings ? '待处理' : `${activeDevices} 台`}
              </Badge>
            </ItemActions>
          </Item>
        </CardContent>
      </Card>

      {actionError ? (
        <Alert variant="destructive">
          <AlertTitle>操作失败</AlertTitle>
          <AlertDescription className="break-words">{actionError}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => setActionError(null)}>
              关闭
            </Button>
          </AlertAction>
        </Alert>
      ) : null}

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>已配对设备</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          {devicesQuery.isPending && !devicesQuery.data ? <Skeleton className="h-32 w-full" /> : null}

          {devicesQuery.isError && !devicesQuery.data ? (
            <Alert variant="destructive">
              <AlertTitle>读取设备列表失败</AlertTitle>
              <AlertDescription className="break-words">{safeDeviceError(devicesQuery.error)}</AlertDescription>
              <AlertAction>
                <Button size="xs" variant="outline" onClick={() => void devicesQuery.refetch()}>
                  重试
                </Button>
              </AlertAction>
            </Alert>
          ) : null}

          {devicesQuery.isError && devicesQuery.data ? (
            <Alert variant="warning">
              <AlertTitle>刷新失败，显示的是上次清单</AlertTitle>
              <AlertDescription className="break-words">{safeDeviceError(devicesQuery.error)}</AlertDescription>
              <AlertAction>
                <Button size="xs" variant="outline" onClick={() => void devicesQuery.refetch()}>
                  重试
                </Button>
              </AlertAction>
            </Alert>
          ) : null}

          {devicesQuery.data ? (
            devices.length ? (
              <div data-testid="devices-list" className="min-w-0">
                <DataTable
                  columns={deviceColumns}
                  rows={devices}
                  rowKey={(device) => device.id}
                  rowClassName={(device) => (device.status === 'revoked' ? 'opacity-60' : undefined)}
                  minWidth={920}
                  refreshing={devicesQuery.isFetching || busy != null}
                  empty="还没有已配对设备"
                />
              </div>
            ) : (
              <EmptyState
                icon={MonitorSmartphoneIcon}
                title="还没有已配对设备"
                body="创建一次性配对码，在 ZAO 客户端领取并完成批准后，设备会出现在这里。"
                action={
                  <Button size="sm" onClick={() => setCreateOpen(true)}>
                    <PlusIcon data-icon="inline-start" />
                    创建配对码
                  </Button>
                }
              />
            )
          ) : null}
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>配对记录</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          {pairingsQuery.isPending && !pairingsQuery.data ? <Skeleton className="h-32 w-full" /> : null}

          {pairingsQuery.isError && !pairingsQuery.data ? (
            <Alert variant="destructive">
              <AlertTitle>读取配对记录失败</AlertTitle>
              <AlertDescription className="break-words">{safeDeviceError(pairingsQuery.error)}</AlertDescription>
              <AlertAction>
                <Button size="xs" variant="outline" onClick={() => void pairingsQuery.refetch()}>
                  重试
                </Button>
              </AlertAction>
            </Alert>
          ) : null}

          {pairingsQuery.isError && pairingsQuery.data ? (
            <Alert variant="warning">
              <AlertTitle>刷新失败，显示的是上次记录</AlertTitle>
              <AlertDescription className="break-words">{safeDeviceError(pairingsQuery.error)}</AlertDescription>
              <AlertAction>
                <Button size="xs" variant="outline" onClick={() => void pairingsQuery.refetch()}>
                  重试
                </Button>
              </AlertAction>
            </Alert>
          ) : null}

          {pairingsQuery.data ? (
            pairings.length ? (
              <div data-testid="pairings-list" className="min-w-0">
                <DataTable
                  columns={pairingColumns}
                  rows={pairings}
                  rowKey={(pairing) => pairing.id}
                  minWidth={760}
                  refreshing={pairingsQuery.isFetching || busy != null}
                  empty="还没有配对记录"
                />
              </div>
            ) : (
              <EmptyState
                icon={KeyRoundIcon}
                title="还没有配对记录"
                body="创建配对码后，这里会显示等待客户端、待批准与已完成的配对。"
                action={
                  <Button size="sm" onClick={() => setCreateOpen(true)}>
                    <PlusIcon data-icon="inline-start" />
                    创建配对码
                  </Button>
                }
              />
            )
          ) : null}
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>配对规则</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 p-4 text-sm text-ink-2">
          <p>配对码 10 分钟内有效、一次性；客户端领取后需要在这里由人批准。</p>
          <p>批准只确认这台安装；客户端还要用设备私钥完成签名交换，设备才会进入「已配对设备」。</p>
          <p>撤销设备会立即作废它的 access/refresh token；设备需要重新配对。</p>
          <p>修改当前账号的密码会撤销该账号的全部设备；普通退出登录不会。</p>
        </CardContent>
      </Card>

      <CreatePairingDialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        onCreated={(result) => {
          setPollSeconds(normalizePollSeconds(result.pollAfterSeconds))
          void pairingsQuery.refetch()
        }}
      />
      {confirmDialog}
    </div>
  )
}
