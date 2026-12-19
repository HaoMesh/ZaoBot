/* 云电脑：每用户可管理多台隔离虚拟桌面（ADR-069 / P1 进程运行时）。
 *
 * 列表、状态与资源全部来自 /computers；启动成功后自动测试自动连接器并发现
 * 工具。工具允许与 Bot 授权复用连接器 v1.1 语义：全部工具可切换，可写入/
 * 未知风险工具每次调用仍需在对话里批准。查看器页只经面板鉴权的 WebSocket
 * 代理连接（前端原生 noVNC 客户端），不暴露 VNC 端口，也不在列表回显密码。
 * 运行时未就绪时只显示真实错误与初始化说明，不伪造在线状态。 */

import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useSearchParams } from 'react-router'
import {
  ChevronDownIcon,
  ChevronRightIcon,
  CopyIcon,
  KeyRoundIcon,
  Loader2Icon,
  MonitorIcon,
  PlayIcon,
  PlusIcon,
  RefreshCwIcon,
  RotateCcwIcon,
  SquareIcon,
  Trash2Icon,
  TriangleAlertIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldError, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Item, ItemContent, ItemHeader } from '@/components/ui/item'
import { NativeSelect } from '@/components/ui/native-select'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import { Trace, TraceDescription, TraceLine, TraceTitle } from '@/components/ui/trace'
import { ToolRow } from '@/components/ai-elements/tool'
import { useConfirm } from '@/components/confirm-dialog'
import { EmptyState } from '@/components/empty-state'
import { ListCard } from '@/components/list-card'
import { StatusLamp, type LampTone } from '@/components/status-lamp'
import { ApiError } from '@/lib/api'
import { createBotApi, type Bot } from '@/lib/agent/bots'
import {
  CONNECTORS_QUERY_KEY,
  createConnectorApi,
  safeConnectorError,
  type ConnectorDetail,
  type ConnectorTool,
} from '@/lib/agent/connectors'
import {
  COMPUTER_CPUS_MAX,
  COMPUTER_CPUS_MIN,
  COMPUTER_MEMORY_MAX,
  COMPUTER_MEMORY_MIN,
  COMPUTER_NAME_MAX,
  COMPUTERS_QUERY_KEY,
  allowedHostsProblem,
  computerViewerPath,
  createComputerApi,
  normalizeAllowedHosts,
  safeComputerError,
  type Computer,
  type ComputerInput,
  type ComputerRuntime,
  type ComputerStatus,
  type ItemsResponse,
} from '@/lib/agent/computers'
import { relTime } from '@/lib/sites'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import { ComputerViewer } from './computer-viewer'

/* NativeSelect 只补尺寸与文字色；边框、圆角与焦点样式由组件统一提供。 */
const SELECT_CLASS = 'h-9 w-full text-ink-2'

const STATUS_TONE: Record<ComputerStatus, LampTone> = {
  stopped: 'off',
  starting: 'pending',
  running: 'running',
  stopping: 'pending',
  error: 'danger',
}

const STATUS_TEXT: Record<ComputerStatus, string> = {
  stopped: '已停止',
  starting: '启动中',
  running: '运行中',
  stopping: '停止中',
  error: '错误',
}

function runtimeText(runtime: ComputerRuntime): string {
  return runtime === 'podman' ? '容器' : '进程'
}

const RUNTIME_OPTIONS: { value: ComputerRuntime; label: string; description: string }[] = [
  {
    value: 'process',
    label: '进程（process）',
    description: '浏览器与桌面以独立低权限系统用户直接运行，启动快；网站访问仍受域名白名单限制。',
  },
  {
    value: 'podman',
    label: '容器（podman）',
    description: '浏览器与桌面运行在 rootless Podman 容器内，隔离更强；Podman、专用用户与镜像需由管理员预装，启动前自动预检。',
  },
]

function runtimeDescription(runtime: ComputerRuntime): string {
  return RUNTIME_OPTIONS.find((option) => option.value === runtime)?.description ?? ''
}

function runtimeDetailText(runtime: ComputerRuntime): string {
  return runtime === 'podman'
    ? '容器 · rootless Podman（管理员预装镜像，启动前自动预检）'
    : '进程 · 独立低权限系统用户'
}

function resourceText(item: Computer): string {
  const parts: string[] = []
  if (item.memory_mb != null) parts.push(`${item.memory_mb} MB`)
  if (item.cpus != null) parts.push(`${item.cpus} CPU`)
  return parts.length ? parts.join(' · ') : '默认资源'
}

function botLabel(item: Computer, bots: Map<string, Bot>): string {
  if (!item.bot_id) return '未绑定'
  return bots.get(item.bot_id)?.name ?? '不可用'
}

function botMapOf(bots: Bot[]): Map<string, Bot> {
  return new Map(bots.map((bot) => [bot.id, bot] as const))
}

function computerDetailKey(id: string) {
  return [...COMPUTERS_QUERY_KEY, id] as const
}

function connectorDetailKey(id: string) {
  return [...CONNECTORS_QUERY_KEY, id] as const
}

function isServiceMissing(error: unknown): boolean {
  return error instanceof ApiError && error.status === 404
}

function openComputerViewer(id: string) {
  window.open(computerViewerPath(id), '_blank', 'noopener,noreferrer')
}

/* ---------------------------------------------------------------- 列表行 */

function ComputerRow({
  item,
  bot,
  busy,
  onStart,
  onStop,
  onOpen,
}: {
  item: Computer
  bot: Bot | undefined
  busy: 'start' | 'stop' | undefined
  onStart: (item: Computer) => void
  onStop: (item: Computer) => void
  onOpen: (item: Computer) => void
}) {
  const transitioning = item.status === 'starting' || item.status === 'stopping'
  return (
    <li data-computer-id={item.id} className="px-4 py-3 transition-colors hover:bg-muted/40">
      <div className="grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-start gap-3 max-[720px]:grid-cols-1 max-[720px]:gap-2">
        <div className="min-w-0">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <StatusLamp tone={STATUS_TONE[item.status]} label={STATUS_TEXT[item.status]} />
            <span className="min-w-0 break-words text-sm font-medium text-foreground">{item.name}</span>
            <Badge variant="neutral">{runtimeText(item.runtime)}</Badge>
            {item.session_id ? <Badge variant="muted">对话专用</Badge> : null}
            <Badge variant="muted">{item.bot_id ? `Bot：${bot?.name ?? '不可用'}` : '未绑定'}</Badge>
          </div>
          <p className="mt-1 min-w-0 break-words text-xs leading-relaxed text-ink-3">
            {resourceText(item)}
            {' · '}
            最后活动 {item.last_active_at ? relTime(item.last_active_at) : '从未活动'}
          </p>
          {item.last_error ? (
            <p className="mt-1 flex items-start gap-1.5 text-xs text-danger">
              <TriangleAlertIcon className="mt-px size-3.5 shrink-0" aria-hidden="true" />
              <span className="min-w-0 break-words">{item.last_error}</span>
            </p>
          ) : null}
        </div>
        <div className="flex min-w-0 flex-wrap items-center gap-2 max-[720px]:w-full">
          {item.status === 'running' ? (
            <Button
              variant="outline"
              size="sm"
              disabled={Boolean(busy)}
              aria-label={`停止云电脑 ${item.name}`}
              onClick={() => onStop(item)}
            >
              {busy === 'stop'
                ? <Loader2Icon data-icon="inline-start" className="animate-spin" />
                : <SquareIcon data-icon="inline-start" />}
              停止
            </Button>
          ) : transitioning ? (
            <Button variant="outline" size="sm" disabled aria-label={`云电脑 ${item.name} ${STATUS_TEXT[item.status]}`}>
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
              {STATUS_TEXT[item.status]}…
            </Button>
          ) : (
            <Button
              variant="outline"
              size="sm"
              disabled={Boolean(busy)}
              aria-label={`启动云电脑 ${item.name}`}
              onClick={() => onStart(item)}
            >
              {busy === 'start'
                ? <Loader2Icon data-icon="inline-start" className="animate-spin" />
                : <PlayIcon data-icon="inline-start" />}
              启动
            </Button>
          )}
          {item.status === 'running' ? (
            <Button
              variant="outline"
              size="sm"
              aria-label={`打开云电脑 ${item.name} 的查看器`}
              onClick={() => openComputerViewer(item.id)}
            >
              <MonitorIcon data-icon="inline-start" />查看器
            </Button>
          ) : null}
          <Button variant="outline" size="sm" aria-label={`查看云电脑 ${item.name}`} onClick={() => onOpen(item)}>
            详情<ChevronRightIcon data-icon="inline-end" />
          </Button>
        </div>
      </div>
    </li>
  )
}

/* ---------------------------------------------------------------- 运行时提示 */

function RuntimeIssueNotice({
  message,
  runtime = 'process',
}: {
  message: string
  runtime?: ComputerRuntime
}) {
  const [open, setOpen] = useState(false)
  return (
    <div className="flex min-w-0 flex-col gap-2 rounded-lg border border-danger/30 bg-danger/5 p-3">
      <div className="flex items-start gap-1.5 text-xs text-danger">
        <TriangleAlertIcon className="mt-px size-3.5 shrink-0" aria-hidden="true" />
        <span className="min-w-0 break-words" role="alert">{message}</span>
      </div>
      <Collapsible open={open} onOpenChange={setOpen}>
        <CollapsibleTrigger asChild>
          <Button variant="outline" size="sm">
            服务器初始化
            <ChevronDownIcon
              data-icon="inline-end"
              className={open ? 'rotate-180 transition-transform' : 'transition-transform'}
            />
          </Button>
        </CollapsibleTrigger>
        <CollapsibleContent>
          <div className="mt-2 flex min-w-0 flex-col gap-1 text-xs leading-relaxed text-ink-3">
            <p>在服务器上完成一次初始化后即可启动云电脑：</p>
            {runtime === 'podman' ? (
              <ul className="list-disc pl-4">
                <li>由管理员安装 rootless Podman，并创建专用运行用户（含 subuid/subgid）。</li>
                <li>由管理员构建并预装浏览器桌面镜像；面板只使用预装镜像，不自动拉取或更新。</li>
                <li>启动前自动预检运行用户、Podman、镜像与摘要校验配置，缺失时会给出具体提示。</li>
              </ul>
            ) : (
              <ul className="list-disc pl-4">
                <li>创建专用低权限用户 <code>zao-computer</code>。</li>
                <li>安装 <code>workers/browser</code> 依赖、Chromium 与桌面组件。</li>
                <li>确认 systemd 可用（<code>systemctl</code> / <code>systemd-run</code>），并允许写入 <code>/run/zao/computers</code>。</li>
              </ul>
            )}
            <p>运行时未就绪时不会伪造在线状态；完成初始化后重新启动即可。</p>
          </div>
        </CollapsibleContent>
      </Collapsible>
    </div>
  )
}

/* ---------------------------------------------------------------- 详情抽屉 */

function ComputerDrawer({
  summary,
  bots,
  botsLoading,
  onClose,
  onDelete,
}: {
  summary: Computer
  bots: Bot[]
  botsLoading: boolean
  onClose: () => void
  onDelete: (item: Computer) => void
}) {
  const { api, status } = useServices()
  const client = useQueryClient()
  const [action, setAction] = useState<'start' | 'stop' | 'restart' | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [runtimeHint, setRuntimeHint] = useState<string | null>(null)
  const [runtimeProblem, setRuntimeProblem] = useState(false)
  const [password, setPassword] = useState<string | null>(null)
  const [passwordBusy, setPasswordBusy] = useState(false)
  const [toolBusy, setToolBusy] = useState<Record<string, boolean>>({})
  const [grantBusy, setGrantBusy] = useState<Record<string, boolean>>({})

  const detailQuery = useQuery({
    queryKey: computerDetailKey(summary.id),
    queryFn: () => createComputerApi(api).get(summary.id),
    enabled: status === 'authed',
    retry: false,
  })
  const item = detailQuery.data?.item ?? summary

  const connectorQuery = useQuery({
    queryKey: connectorDetailKey(item.connector_id ?? 'none'),
    queryFn: () => createConnectorApi(api).get(item.connector_id as string),
    enabled: status === 'authed' && Boolean(item.connector_id),
    retry: false,
  })
  const connector: ConnectorDetail | undefined = connectorQuery.data?.item
  const tools = Array.isArray(connector?.tools) ? connector.tools : []
  const grants = Array.isArray(connector?.grants) ? connector.grants : []
  const connected = connector?.status === 'connected'
  const transitioning = item.status === 'starting' || item.status === 'stopping'
  const botById = botMapOf(bots)

  function cacheComputer(next: Computer) {
    client.setQueryData(computerDetailKey(next.id), { item: next })
    client.setQueryData<ItemsResponse<Computer>>(COMPUTERS_QUERY_KEY, (current) =>
      current && Array.isArray(current.items)
        ? { ...current, items: current.items.map((entry) => (entry.id === next.id ? next : entry)) }
        : current)
  }

  async function testConnector(connectorId: string | null, prefix: string) {
    if (!connectorId) return
    try {
      const tested = (await createConnectorApi(api).test(connectorId)).item
      client.setQueryData(connectorDetailKey(connectorId), { item: tested })
      if (tested.status === 'connected') {
        toast.success(`${prefix}，连接器已发现 ${tested.tools_count} 个工具`)
      } else {
        toast.error(tested.last_error || `${prefix}，但连接器测试失败。`)
      }
    } catch (reason) {
      toast.error(safeConnectorError(reason, `${prefix}，但连接器测试失败。`))
    }
  }

  async function runAction(next: 'start' | 'stop' | 'restart') {
    if (action) return
    const label = next === 'start' ? '启动' : next === 'stop' ? '停止' : '重启'
    setAction(next)
    setActionError(null)
    try {
      const apiClient = createComputerApi(api)
      const result = next === 'start'
        ? await apiClient.start(item.id)
        : next === 'stop'
          ? await apiClient.stop(item.id)
          : await apiClient.restart(item.id)
      cacheComputer(result.item)
      await client.invalidateQueries({ queryKey: COMPUTERS_QUERY_KEY })

      if (next === 'stop') {
        setRuntimeProblem(false)
        setRuntimeHint(null)
        toast.success('云电脑已停止')
        return
      }
      if (result.item.status === 'running') {
        setRuntimeProblem(false)
        setRuntimeHint(null)
        await testConnector(result.item.connector_id, next === 'restart' ? '云电脑已重启' : '云电脑已启动')
      } else if (result.item.status === 'error') {
        setRuntimeProblem(true)
        setRuntimeHint(result.item.last_error)
        setActionError(result.item.last_error || '云电脑启动失败，请查看服务器初始化说明。')
        toast.error(result.item.last_error || '云电脑启动失败，请查看详情。')
      } else {
        toast.success(next === 'restart' ? '云电脑正在重启' : '云电脑正在启动')
      }
    } catch (reason) {
      const message = safeComputerError(reason, `${label}云电脑失败，请重试。`)
      setActionError(message)
      if (next !== 'stop' && reason instanceof ApiError && reason.code === 'computer_runtime_unavailable') {
        setRuntimeProblem(true)
        setRuntimeHint(reason.hint ?? null)
      }
      toast.error(message)
    } finally {
      setAction(null)
    }
  }

  async function revealPassword() {
    if (passwordBusy) return
    setPasswordBusy(true)
    try {
      const data = await createComputerApi(api).viewerPassword(item.id)
      setPassword(data.password)
    } catch (reason) {
      toast.error(safeComputerError(reason, '读取查看器密码失败，请重试。'))
    } finally {
      setPasswordBusy(false)
    }
  }

  async function copyPassword() {
    if (!password) return
    try {
      await navigator.clipboard.writeText(password)
      toast.success('查看器密码已复制')
    } catch {
      toast.error('复制失败，请手动选择密码。')
    }
  }

  async function toggleTool(tool: ConnectorTool, allowed: boolean) {
    if (!connector || toolBusy[tool.name] || !connected) return
    const previous = connector
    setToolBusy((current) => ({ ...current, [tool.name]: true }))
    const nextTools = connector.tools.map((entry) => (entry.name === tool.name ? { ...entry, allowed } : entry))
    client.setQueryData(connectorDetailKey(connector.id), {
      item: {
        ...connector,
        tools: nextTools,
        tools_count: nextTools.length,
        allowed_count: nextTools.filter((entry) => entry.allowed).length,
      },
    })
    try {
      const data = await createConnectorApi(api).setToolAllowed(connector.id, tool.name, allowed)
      client.setQueryData(connectorDetailKey(connector.id), data)
      await client.invalidateQueries({ queryKey: CONNECTORS_QUERY_KEY })
    } catch (reason) {
      client.setQueryData(connectorDetailKey(connector.id), { item: previous })
      toast.error(safeConnectorError(reason, '切换工具允许状态失败，请重试。'))
    } finally {
      setToolBusy((current) => {
        const next = { ...current }
        delete next[tool.name]
        return next
      })
    }
  }

  async function toggleGrant(bot: Bot, enabled: boolean) {
    if (!connector || grantBusy[bot.id]) return
    const previous = connector
    setGrantBusy((current) => ({ ...current, [bot.id]: true }))
    const found = connector.grants.some((grant) => grant.bot_id === bot.id)
    const nextGrants = found
      ? connector.grants.map((grant) => (grant.bot_id === bot.id ? { ...grant, enabled } : grant))
      : [...connector.grants, { bot_id: bot.id, enabled }]
    client.setQueryData(connectorDetailKey(connector.id), {
      item: {
        ...connector,
        grants: nextGrants,
        grant_count: nextGrants.filter((grant) => grant.enabled).length,
      },
    })
    try {
      await createConnectorApi(api).setGrant(connector.id, bot.id, enabled)
    } catch (reason) {
      client.setQueryData(connectorDetailKey(connector.id), { item: previous })
      toast.error(safeConnectorError(reason, '切换 Bot 授权失败，请重试。'))
    } finally {
      setGrantBusy((current) => {
        const next = { ...current }
        delete next[bot.id]
        return next
      })
    }
  }

  const showRuntimeIssue = runtimeProblem || item.status === 'error'
  const runtimeMessage = runtimeHint ?? item.last_error ?? actionError ?? '云电脑运行时未就绪，启动失败。'

  return (
    <>
      <Sheet open onOpenChange={(open) => { if (!open) onClose() }}>
      <SheetContent
        side="right"
        className="w-full gap-0 p-0 data-[side=right]:w-full sm:max-w-[520px] data-[side=right]:sm:max-w-[520px]"
      >
        <SheetHeader className="border-b p-4 pr-12">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <StatusLamp tone={STATUS_TONE[item.status]} label={STATUS_TEXT[item.status]} />
            <SheetTitle className="min-w-0 break-words">{item.name}</SheetTitle>
            <Badge variant="neutral">{runtimeText(item.runtime)}</Badge>
            {item.session_id ? <Badge variant="muted">对话专用</Badge> : null}
          </div>
          <SheetDescription className="mono break-all text-xs text-ink-3">{item.id}</SheetDescription>
          {item.session_id ? (
            <p className="mt-1 text-xs leading-relaxed text-ink-3">
              对话专用：由该会话自动创建并启动，仅当前会话的 Bot 可见，不占用手动云电脑配额。
            </p>
          ) : null}
        </SheetHeader>

        <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            {item.status === 'running' ? (
              <Button
                variant="outline"
                size="sm"
                disabled={Boolean(action)}
                aria-label={`停止云电脑 ${item.name}`}
                onClick={() => void runAction('stop')}
              >
                {action === 'stop'
                  ? <Loader2Icon data-icon="inline-start" className="animate-spin" />
                  : <SquareIcon data-icon="inline-start" />}
                停止
              </Button>
            ) : (
              <Button
                variant="outline"
                size="sm"
                disabled={Boolean(action) || transitioning}
                aria-label={`启动云电脑 ${item.name}`}
                onClick={() => void runAction('start')}
              >
                {action === 'start'
                  ? <Loader2Icon data-icon="inline-start" className="animate-spin" />
                  : <PlayIcon data-icon="inline-start" />}
                启动
              </Button>
            )}
            <Button
              variant="outline"
              size="sm"
              disabled={Boolean(action) || transitioning}
              aria-label={`重启云电脑 ${item.name}`}
              onClick={() => void runAction('restart')}
            >
              {action === 'restart'
                ? <Loader2Icon data-icon="inline-start" className="animate-spin" />
                : <RotateCcwIcon data-icon="inline-start" />}
              重启
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={item.status !== 'running'}
              aria-label={`打开云电脑 ${item.name} 的查看器`}
              onClick={() => openComputerViewer(item.id)}
            >
              <MonitorIcon data-icon="inline-start" />打开查看器
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={passwordBusy}
              aria-label={`查看云电脑 ${item.name} 的查看器密码`}
              onClick={() => void revealPassword()}
            >
              {passwordBusy
                ? <Loader2Icon data-icon="inline-start" className="animate-spin" />
                : <KeyRoundIcon data-icon="inline-start" />}
              查看密码
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              className="ml-auto text-danger"
              aria-label={`删除云电脑 ${item.name}`}
              onClick={() => onDelete(item)}
            >
              <Trash2Icon />
            </Button>
          </div>

          {password ? (
            <div className="flex min-w-0 flex-col gap-2 rounded-lg border border-border p-3">
              <p className="text-xs text-ink-3">查看器密码只在点击后读取，不显示在列表里。</p>
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <Input
                  readOnly
                  aria-label="查看器密码"
                  className="mono min-w-0 flex-1"
                  value={password}
                />
                <Button
                  variant="outline"
                  size="sm"
                  aria-label="复制查看器密码"
                  onClick={() => void copyPassword()}
                >
                  <CopyIcon data-icon="inline-start" />复制
                </Button>
              </div>
            </div>
          ) : null}

          {detailQuery.isError ? (
            <Alert variant="destructive">
              <AlertTitle>云电脑详情加载失败</AlertTitle>
              <AlertDescription>{safeComputerError(detailQuery.error, '云电脑详情加载失败，请重试。')}</AlertDescription>
              <AlertAction>
                <Button variant="outline" size="sm" onClick={() => void detailQuery.refetch()}>重试</Button>
              </AlertAction>
            </Alert>
          ) : null}

          <section aria-label="云电脑状态" className="flex min-w-0 flex-col gap-2">
            <h3 className="text-sm font-semibold">状态</h3>
            <Item
              variant="outline"
              size="sm"
              className="min-w-0 flex-col items-stretch gap-2"
            >
              <ItemHeader className="justify-start gap-2">
                <StatusLamp tone={STATUS_TONE[item.status]} label={STATUS_TEXT[item.status]} />
                <Badge variant="neutral">{runtimeText(item.runtime)}</Badge>
                {item.last_error ? <Badge variant="danger">最近一次失败</Badge> : null}
              </ItemHeader>
              <ItemContent className="min-w-0 gap-1">
                <Trace aria-label="云电脑运行状态" className="gap-1">
                  <TraceLine>
                    <TraceTitle>最后启动</TraceTitle>
                    <TraceDescription>
                      {item.last_started_at ? relTime(item.last_started_at) : '从未启动'}
                    </TraceDescription>
                  </TraceLine>
                  <TraceLine>
                    <TraceTitle>最后活动</TraceTitle>
                    <TraceDescription>
                      {item.last_active_at ? relTime(item.last_active_at) : '从未活动'}
                    </TraceDescription>
                  </TraceLine>
                  {connector ? (
                    <TraceLine>
                      <TraceTitle>
                        连接器 {connected ? '已连接' : connector.status === 'error' ? '连接失败' : '未连接'}
                      </TraceTitle>
                      <TraceDescription>{connector.tools_count} 个工具</TraceDescription>
                    </TraceLine>
                  ) : null}
                </Trace>
              </ItemContent>
            </Item>
          </section>

          {showRuntimeIssue ? <RuntimeIssueNotice message={runtimeMessage} runtime={item.runtime} /> : null}

          {actionError && actionError !== runtimeMessage ? (
            <Alert variant="destructive">
              <AlertDescription role="alert">{actionError}</AlertDescription>
            </Alert>
          ) : null}

          <section aria-label="资源与访问" className="flex min-w-0 flex-col gap-2">
            <h3 className="text-sm font-semibold">资源与访问</h3>
            <Item variant="outline" size="sm" className="min-w-0 flex-col items-stretch">
              <ItemContent className="min-w-0 gap-2 text-sm">
                <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2">
                  <span className="text-ink-3">运行时</span>
                  <span className="min-w-0 break-words text-right">{runtimeDetailText(item.runtime)}</span>
                </div>
                <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2">
                  <span className="text-ink-3">资源</span>
                  <span>{resourceText(item)}</span>
                </div>
                <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2">
                  <span className="text-ink-3">绑定 Bot</span>
                  <span className="min-w-0 break-words">{botLabel(item, botById)}</span>
                </div>
                <div className="min-w-0">
                  <span className="text-ink-3">允许访问的域名</span>
                  {item.allowed_hosts ? (
                    <p className="mono mt-1 min-w-0 break-words text-xs text-ink-2">{item.allowed_hosts}</p>
                  ) : (
                    <p className="mt-1 text-xs text-ink-3">空：拒绝所有导航，浏览器无法打开任何页面。</p>
                  )}
                </div>
              </ItemContent>
            </Item>
          </section>

          <section aria-label="连接器工具" className="flex min-w-0 flex-col gap-2">
            <h3 className="text-sm font-semibold">工具{connector ? `（${connector.tools_count}）` : ''}</h3>
            {!item.connector_id ? (
              <p className="rounded-lg border border-dashed border-border px-3 py-2 text-xs text-ink-3">
                这台云电脑没有关联的连接器，无法管理工具。
              </p>
            ) : null}
            {item.connector_id && connectorQuery.isPending ? (
              <p role="status" className="flex items-center gap-2 text-sm text-ink-3">
                <Loader2Icon className="size-4 animate-spin" />正在读取工具…
              </p>
            ) : null}
            {connectorQuery.isError ? (
              <Alert variant="destructive">
                <AlertDescription role="alert">
                  {safeConnectorError(connectorQuery.error, '读取云电脑连接器失败，请重试。')}
                </AlertDescription>
                <AlertAction>
                  <Button variant="outline" size="sm" onClick={() => void connectorQuery.refetch()}>重试</Button>
                </AlertAction>
              </Alert>
            ) : null}
            {connector && !connected ? (
              <p className="rounded-lg border border-dashed border-border px-3 py-2 text-xs text-ink-3">
                启动云电脑成功后会自动测试连接器并发现工具；当前状态：{STATUS_TEXT[item.status]}。
              </p>
            ) : null}
            {connector?.status === 'error' && connector.last_error ? (
              <div className="flex items-start gap-1.5 rounded-md bg-danger/5 px-2 py-1.5 text-xs text-danger">
                <TriangleAlertIcon className="mt-px size-3.5 shrink-0" aria-hidden="true" />
                <span className="min-w-0 break-words" role="alert">{connector.last_error}</span>
              </div>
            ) : null}
            {tools.length ? (
              <ul className="divide-y divide-border rounded-lg border border-border">
                {tools.map((tool) => (
                  <ToolRow
                    key={tool.name}
                    name={tool.name}
                    description={tool.description}
                    read_only={tool.read_only}
                    allowed={tool.allowed}
                    disabled={!connected}
                    busy={Boolean(toolBusy[tool.name])}
                    onAllowedChange={(allowed) => void toggleTool(tool, allowed)}
                  />
                ))}
              </ul>
            ) : connected && !connectorQuery.isPending ? (
              <p className="text-sm text-ink-3">该连接器没有返回可用工具。</p>
            ) : null}
            <p className="text-xs leading-relaxed text-ink-3">
              只读工具直接调用；点击/输入等可写入或未知风险工具每次调用都要在对话里批准。
            </p>
          </section>

          <section aria-label="授权给 Bot" className="flex min-w-0 flex-col gap-2">
            <h3 className="text-sm font-semibold">授权给 Bot</h3>
            {botsLoading ? (
              <p role="status" className="flex items-center gap-2 text-sm text-ink-3">
                <Loader2Icon className="size-4 animate-spin" />正在加载 Bot…
              </p>
            ) : bots.length ? (
              <ul className="divide-y divide-border rounded-lg border border-border">
                {bots.map((bot) => {
                  const checked = grants.some((grant) => grant.bot_id === bot.id && grant.enabled)
                  return (
                    <li key={bot.id} className="flex items-center justify-between gap-3 px-3 py-2.5">
                      <span className="min-w-0 truncate text-sm text-foreground">
                        {bot.name}
                        {item.bot_id === bot.id ? <span className="text-ink-3">（绑定）</span> : null}
                      </span>
                      <Switch
                        className="shrink-0"
                        checked={checked}
                        disabled={!connector || connectorQuery.isPending || Boolean(grantBusy[bot.id])}
                        aria-label={`授权云电脑 ${item.name} 给 ${bot.name}`}
                        onCheckedChange={(value) => void toggleGrant(bot, value === true)}
                      />
                    </li>
                  )
                })}
              </ul>
            ) : (
              <p className="text-sm text-ink-3">没有可授权的 Bot。</p>
            )}
            <p className="text-xs leading-relaxed text-ink-3">
              绑定 Bot 默认已授权，仍可在这里调整；未授权的 Bot 看不到这台云电脑的浏览器工具。授权与工具白名单同时生效。
            </p>
          </section>
        </div>
      </SheetContent>
      </Sheet>
    </>
  )
}

/* ---------------------------------------------------------------- 新建对话框 */

function ComputerFormDialog({
  bots,
  botsLoading,
  onClose,
  onSaved,
}: {
  bots: Bot[]
  botsLoading: boolean
  onClose: () => void
  onSaved: () => void
}) {
  const { api } = useServices()
  const [form, setForm] = useState<{
    name: string
    botId: string
    runtime: ComputerRuntime
    allowedHosts: string
    memoryMb: string
    cpus: string
  }>({
    name: '',
    botId: '',
    runtime: 'process',
    allowedHosts: '',
    memoryMb: '',
    cpus: '',
  })
  const [errors, setErrors] = useState<Record<string, string>>({})
  const [formError, setFormError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)

  function update<K extends keyof typeof form>(key: K, value: (typeof form)[K]) {
    setForm((current) => ({ ...current, [key]: value }))
  }

  function validate(): boolean {
    const next: Record<string, string> = {}
    const name = form.name.trim()
    if (!name) next.name = '请填写云电脑名称。'
    else if (name.length > COMPUTER_NAME_MAX) next.name = `名称不能超过 ${COMPUTER_NAME_MAX} 个字符。`
    const hostsProblem = allowedHostsProblem(form.allowedHosts)
    if (hostsProblem) next.allowedHosts = hostsProblem
    const memory = form.memoryMb.trim()
    if (memory) {
      const value = Number(memory)
      if (!Number.isInteger(value) || value < COMPUTER_MEMORY_MIN || value > COMPUTER_MEMORY_MAX) {
        next.memory = `内存需为 ${COMPUTER_MEMORY_MIN}–${COMPUTER_MEMORY_MAX} 之间的整数（MB）。`
      }
    }
    const cpus = form.cpus.trim()
    if (cpus) {
      const value = Number(cpus)
      if (!Number.isFinite(value) || value < COMPUTER_CPUS_MIN || value > COMPUTER_CPUS_MAX) {
        next.cpus = `CPU 需在 ${COMPUTER_CPUS_MIN}–${COMPUTER_CPUS_MAX} 之间。`
      }
    }
    setErrors(next)
    return Object.keys(next).length === 0
  }

  async function save() {
    if (saving || !validate()) return
    const memory = form.memoryMb.trim()
    const cpus = form.cpus.trim()
    const input: ComputerInput = {
      name: form.name.trim(),
      runtime: form.runtime,
      allowed_hosts: normalizeAllowedHosts(form.allowedHosts),
      ...(form.botId ? { bot_id: form.botId } : {}),
      ...(memory ? { memory_mb: Number(memory) } : {}),
      ...(cpus ? { cpus: Number(cpus) } : {}),
    }
    setSaving(true)
    setFormError(null)
    try {
      await createComputerApi(api).create(input)
      toast.success('云电脑已创建')
      onSaved()
    } catch (reason) {
      const message = safeComputerError(reason, '创建云电脑失败，请重试。')
      const hint = reason instanceof ApiError && reason.code === 'computer_runtime_unavailable'
        ? reason.hint?.trim()
        : null
      setFormError(hint ? `${message} ${hint}` : message)
    } finally {
      setSaving(false)
    }
  }

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !saving) onClose() }}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>新建云电脑</DialogTitle>
          <DialogDescription>
            创建后默认停止；启动时会按资源配置拉起独立桌面，并自动测试连接器。
          </DialogDescription>
        </DialogHeader>

        <div className="flex min-w-0 flex-col gap-3">
          <Field data-invalid={errors.name ? true : undefined}>
            <FieldLabel htmlFor="computer-name">名称</FieldLabel>
            <Input
              id="computer-name"
              maxLength={COMPUTER_NAME_MAX}
              value={form.name}
              aria-invalid={Boolean(errors.name) || undefined}
              onChange={(event) => update('name', event.target.value)}
            />
            {errors.name
              ? <FieldError>{errors.name}</FieldError>
              : <FieldDescription>{form.name.length}/{COMPUTER_NAME_MAX}</FieldDescription>}
          </Field>

          <Field>
            <FieldLabel htmlFor="computer-bot">绑定 Bot</FieldLabel>
            <NativeSelect
              id="computer-bot"
              className={SELECT_CLASS}
              value={form.botId}
              onChange={(event) => update('botId', event.target.value)}
            >
              <option value="">不绑定 Bot</option>
              {bots.map((bot) => (
                <option key={bot.id} value={bot.id}>
                  {bot.name}{bot.is_default ? '（默认）' : ''}
                </option>
              ))}
            </NativeSelect>
            <FieldDescription>
              可选。绑定后自动授权这个 Bot，之后仍可在详情里调整。
              {botsLoading ? ' 正在加载 Bot…' : ''}
            </FieldDescription>
          </Field>

          <Field data-invalid={errors.allowedHosts ? true : undefined}>
            <FieldLabel htmlFor="computer-allowed-hosts">允许访问的域名</FieldLabel>
            <Textarea
              id="computer-allowed-hosts"
              rows={3}
              className="mono"
              placeholder="example.com, *.example.org"
              value={form.allowedHosts}
              aria-invalid={Boolean(errors.allowedHosts) || undefined}
              onChange={(event) => update('allowedHosts', event.target.value)}
            />
            {errors.allowedHosts ? (
              <FieldError>{errors.allowedHosts}</FieldError>
            ) : (
              <FieldDescription>
                逗号或换行分隔；留空表示拒绝所有导航，浏览器无法打开任何页面。
              </FieldDescription>
            )}
          </Field>

          <div className="grid min-w-0 gap-3 sm:grid-cols-2">
            <Field data-invalid={errors.memory ? true : undefined}>
              <FieldLabel htmlFor="computer-memory">内存（MB）</FieldLabel>
              <Input
                id="computer-memory"
                inputMode="numeric"
                placeholder={`${COMPUTER_MEMORY_MIN}–${COMPUTER_MEMORY_MAX}`}
                value={form.memoryMb}
                aria-invalid={Boolean(errors.memory) || undefined}
                onChange={(event) => update('memoryMb', event.target.value)}
              />
              {errors.memory
                ? <FieldError>{errors.memory}</FieldError>
                : <FieldDescription>可选，留空使用默认值。</FieldDescription>}
            </Field>

            <Field data-invalid={errors.cpus ? true : undefined}>
              <FieldLabel htmlFor="computer-cpus">CPU</FieldLabel>
              <Input
                id="computer-cpus"
                inputMode="decimal"
                placeholder={`${COMPUTER_CPUS_MIN}–${COMPUTER_CPUS_MAX}`}
                value={form.cpus}
                aria-invalid={Boolean(errors.cpus) || undefined}
                onChange={(event) => update('cpus', event.target.value)}
              />
              {errors.cpus
                ? <FieldError>{errors.cpus}</FieldError>
                : <FieldDescription>可选，支持 0.1 起的 CPU 份额。</FieldDescription>}
            </Field>
          </div>

          <Field>
            <FieldLabel htmlFor="computer-runtime">运行时</FieldLabel>
            <NativeSelect
              id="computer-runtime"
              className={SELECT_CLASS}
              value={form.runtime}
              onChange={(event) => update('runtime', event.target.value as ComputerRuntime)}
            >
              {RUNTIME_OPTIONS.map((option) => (
                <option key={option.value} value={option.value}>{option.label}</option>
              ))}
            </NativeSelect>
            <FieldDescription>{runtimeDescription(form.runtime)}</FieldDescription>
          </Field>

          {formError ? (
            <Alert variant="destructive">
              <AlertDescription role="alert">{formError}</AlertDescription>
            </Alert>
          ) : null}
        </div>

        <DialogFooter>
          <Button variant="outline" disabled={saving} onClick={onClose}>取消</Button>
          <Button disabled={saving} onClick={() => void save()}>
            {saving ? '创建中…' : '创建云电脑'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------------------------------------------------------- 页面 */

export function ComputerPanel() {
  const { api, status } = useServices()
  const client = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [searchParams, setSearchParams] = useSearchParams()
  const [selected, setSelected] = useState<Computer | null>(null)
  const [formOpen, setFormOpen] = useState(false)
  const [rowBusy, setRowBusy] = useState<Record<string, 'start' | 'stop'>>({})
  const [runtimeNotice, setRuntimeNotice] = useState<{ message: string; runtime: ComputerRuntime } | null>(null)

  /* `/api/computers/{id}/viewer` 302 到这里时带 ?tab=computer&view={id}。
   * 列表仍渲染在覆盖层之后；关闭只移除 view，保留云电脑标签。 */
  const viewId = searchParams.get('view')?.trim() || null
  function closeViewer() {
    setSearchParams((params) => {
      const next = new URLSearchParams(params)
      next.delete('view')
      next.set('tab', 'computer')
      return next
    }, { replace: true })
  }

  const botsQuery = useQuery({
    queryKey: ['agent', 'bots'],
    queryFn: () => createBotApi(api).list(),
    enabled: status === 'authed',
    retry: false,
    staleTime: 0,
  })
  const bots = Array.isArray(botsQuery.data?.items)
    ? botsQuery.data.items.filter((bot) => bot?.id)
    : []
  const botsLoading = botsQuery.isPending
  const botById = botMapOf(bots)

  const query = useQuery({
    queryKey: COMPUTERS_QUERY_KEY,
    queryFn: () => createComputerApi(api).list(),
    enabled: status === 'authed',
    retry: false,
    staleTime: 0,
  })
  const items = Array.isArray(query.data?.items) ? query.data.items.filter((item) => item?.id) : []

  async function rowAction(item: Computer, action: 'start' | 'stop') {
    if (rowBusy[item.id]) return
    setRowBusy((current) => ({ ...current, [item.id]: action }))
    try {
      const apiClient = createComputerApi(api)
      const result = action === 'start' ? await apiClient.start(item.id) : await apiClient.stop(item.id)
      await client.invalidateQueries({ queryKey: COMPUTERS_QUERY_KEY })
      setRuntimeNotice(null)
      if (action === 'stop') {
        toast.success('云电脑已停止')
        return
      }
      if (result.item.status === 'running') {
        if (result.item.connector_id) {
          try {
            const tested = (await createConnectorApi(api).test(result.item.connector_id)).item
            client.setQueryData(connectorDetailKey(result.item.connector_id), { item: tested })
            if (tested.status === 'connected') {
              toast.success(`云电脑已启动，连接器已发现 ${tested.tools_count} 个工具`)
            } else {
              toast.error(tested.last_error || '云电脑已启动，但连接器测试失败。')
            }
          } catch (reason) {
            toast.error(safeConnectorError(reason, '云电脑已启动，但连接器测试失败。'))
          }
        } else {
          toast.success('云电脑已启动')
        }
      } else if (result.item.status === 'error') {
        setRuntimeNotice({
          message: result.item.last_error || '云电脑启动失败，请查看服务器初始化说明。',
          runtime: result.item.runtime,
        })
        toast.error(result.item.last_error || '云电脑启动失败，请打开详情查看原因。')
      } else {
        toast.success('云电脑正在启动')
      }
    } catch (reason) {
      if (action === 'start' && reason instanceof ApiError && reason.code === 'computer_runtime_unavailable') {
        setRuntimeNotice({
          message: reason.hint || '服务器运行环境未就绪，暂时无法启动云电脑。',
          runtime: item.runtime,
        })
      }
      toast.error(safeComputerError(reason, `${action === 'start' ? '启动' : '停止'}云电脑失败，请重试。`))
    } finally {
      setRowBusy((current) => {
        const next = { ...current }
        delete next[item.id]
        return next
      })
    }
  }

  async function remove(item: Computer) {
    const stillRunning = item.status === 'running' || item.status === 'starting'
    const ok = await confirm({
      title: `删除云电脑「${item.name}」`,
      body: stillRunning
        ? '该电脑仍在运行；删除前建议先停止。删除会移除桌面、自动连接器与 Bot 授权，无法撤销。'
        : '删除会移除桌面、自动连接器与 Bot 授权，无法撤销。',
      confirmLabel: '删除云电脑',
      tone: 'danger',
    })
    if (!ok) return
    try {
      await createComputerApi(api).remove(item.id)
      setSelected(null)
      await client.invalidateQueries({ queryKey: COMPUTERS_QUERY_KEY })
      toast.success('云电脑已删除')
    } catch (reason) {
      toast.error(safeComputerError(reason, '删除云电脑失败，请重试。'))
    }
  }

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex min-w-0 flex-wrap items-start justify-between gap-2">
        <p className="min-w-0 max-w-[75ch] text-sm leading-relaxed text-ink-2">
          每台云电脑是独立的隔离虚拟桌面；启动后浏览器在桌面内运行，点击/输入需逐次审批。查看器经面板鉴权代理打开，不需要手填 VNC 端口。
        </p>
        <Button size="sm" onClick={() => setFormOpen(true)}>
          <PlusIcon data-icon="inline-start" />新建云电脑
        </Button>
      </div>

      <ListCard
        title="云电脑"
        meta={query.data ? `${items.length} 台` : undefined}
        actions={
          <Button variant="outline" size="sm" disabled={query.isFetching} onClick={() => void query.refetch()}>
            <RefreshCwIcon data-icon="inline-start" className={query.isFetching ? 'animate-spin' : undefined} />
            刷新
          </Button>
        }
        footer={
          <p className="text-xs leading-relaxed text-ink-3">
            工具与 Bot 授权复用连接器 v1.1 语义：全部工具可切换，可写入/未知风险工具每次调用仍需在对话里批准。运行时未就绪时不会伪造在线状态；旧的「内置云电脑」手动连接器不会自动迁移，可在连接器页继续管理。
          </p>
        }
      >
        {query.isPending ? (
          <div>
            <span className="sr-only" role="status">正在加载云电脑…</span>
            <ul className="divide-y divide-border" aria-hidden="true">
              {[0, 1, 2].map((index) => (
                <li key={index} className="flex items-center gap-3 px-4 py-3">
                  <Skeleton className="size-2 rounded-full" />
                  <div className="flex min-w-0 flex-1 flex-col gap-2">
                    <Skeleton className="h-4 w-40 max-w-full" />
                    <Skeleton className="h-3 w-64 max-w-full" />
                  </div>
                  <Skeleton className="h-4 w-8 shrink-0" />
                </li>
              ))}
            </ul>
          </div>
        ) : query.isError ? (
          <div className="p-4">
            {isServiceMissing(query.error) ? (
              <Alert>
                <MonitorIcon aria-hidden="true" />
                <AlertTitle>云电脑服务尚未启用</AlertTitle>
                <AlertDescription>
                  当前后端还没有提供 /computers 接口。服务启用后重试即可创建和管理云电脑。
                </AlertDescription>
                <AlertAction>
                  <Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button>
                </AlertAction>
              </Alert>
            ) : (
              <Alert variant="destructive">
                <AlertTitle>云电脑加载失败</AlertTitle>
                <AlertDescription>{safeComputerError(query.error, '云电脑加载失败，请重试。')}</AlertDescription>
                <AlertAction>
                  <Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button>
                </AlertAction>
              </Alert>
            )}
          </div>
        ) : !items.length ? (
          <div className="p-4">
            <EmptyState
              icon={MonitorIcon}
              title="还没有云电脑"
              body="每台云电脑是一台隔离的虚拟桌面，浏览器在桌面内运行。创建后启动即可打开查看器；默认绑定 Bot 会获得授权。"
              action={<Button onClick={() => setFormOpen(true)}>新建第一台云电脑</Button>}
            />
          </div>
        ) : (
          <ul className="divide-y divide-border" aria-label="云电脑列表">
            {items.map((item) => (
              <ComputerRow
                key={item.id}
                item={item}
                bot={item.bot_id ? botById.get(item.bot_id) : undefined}
                busy={rowBusy[item.id]}
                onStart={(target) => void rowAction(target, 'start')}
                onStop={(target) => void rowAction(target, 'stop')}
                onOpen={setSelected}
              />
            ))}
          </ul>
        )}
      </ListCard>

      {runtimeNotice ? (
        <RuntimeIssueNotice message={runtimeNotice.message} runtime={runtimeNotice.runtime} />
      ) : null}

      {selected ? (
        <ComputerDrawer
          key={selected.id}
          summary={selected}
          bots={bots}
          botsLoading={botsLoading}
          onClose={() => setSelected(null)}
          onDelete={(item) => void remove(item)}
        />
      ) : null}

      {formOpen ? (
        <ComputerFormDialog
          bots={bots}
          botsLoading={botsLoading}
          onClose={() => setFormOpen(false)}
          onSaved={() => {
            setFormOpen(false)
            void client.invalidateQueries({ queryKey: COMPUTERS_QUERY_KEY })
          }}
        />
      ) : null}

      {confirmDialog}

      {viewId ? (
        <ComputerViewer key={viewId} id={viewId} onClose={closeViewer} />
      ) : null}
    </div>
  )
}
