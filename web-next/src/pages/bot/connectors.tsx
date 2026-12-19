/* 连接器（MCP）：账号级外部工具服务的列表、详情、测试与工具 allowlist。
 *
 * ADR-068：连接器默认停用；工具未显式允许不会暴露给 Bot；Bot 仍需单独授权。
 * 凭据只保存引用，界面不回显明文；后端未实现时（404）给出可重试的说明页。
 * 本面板嵌在「应用」页的连接器标签里，不再自带页头。 */

import { useEffect, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  ChevronRightIcon,
  Loader2Icon,
  MinusIcon,
  PencilIcon,
  PlugIcon,
  PlusIcon,
  RefreshCwIcon,
  Trash2Icon,
  TriangleAlertIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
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
import { NativeSelect } from '@/components/ui/native-select'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { Trace, TraceIcon, TraceLine, TraceTitle } from '@/components/ui/trace'
import { ToolRow } from '@/components/ai-elements/tool'
import { useConfirm } from '@/components/confirm-dialog'
import { EmptyState } from '@/components/empty-state'
import { ListCard } from '@/components/list-card'
import { SecretField } from '@/components/secret-field'
import { StatusLamp } from '@/components/status-lamp'
import { ApiError } from '@/lib/api'
import { type Bot } from '@/lib/agent/bots'
import { useAgentState, useAgentStore } from '@/lib/agent/store'
import { relTime } from '@/lib/sites'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  CONNECTOR_ENDPOINT_MAX,
  CONNECTOR_NAME_MAX,
  CONNECTORS_QUERY_KEY,
  createConnectorApi,
  safeConnectorError,
  type ConnectorAuthMode,
  type ConnectorDetail,
  type ConnectorHealth,
  type ConnectorInput,
  type ConnectorStatus,
  type ConnectorSummary,
  type ConnectorTool,
  type ConnectorUpdate,
  type ItemsResponse,
} from '@/lib/agent/connectors'

/* NativeSelect 只补尺寸与文字色；边框、圆角与焦点样式由组件统一提供。 */
const SELECT_CLASS = 'h-9 w-full text-ink-2'

const STATUS_TONE: Record<ConnectorStatus, 'ok' | 'danger' | 'off'> = {
  connected: 'ok',
  error: 'danger',
  untested: 'off',
}

const STATUS_TEXT: Record<ConnectorStatus, string> = {
  connected: '已连接',
  error: '连接失败',
  untested: '未测试',
}

const AUTH_TEXT: Record<ConnectorAuthMode, string> = {
  none: '无认证',
  bearer: 'Bearer Token',
  header: '自定义 Header',
}

function toSummary(item: ConnectorDetail): ConnectorSummary {
  const { tools: _tools, grants: _grants, ...summary } = item
  return summary
}

function detailKey(id: string) {
  return [...CONNECTORS_QUERY_KEY, id] as const
}

function isServiceMissing(error: unknown): boolean {
  return error instanceof ApiError && error.status === 404
}

/* 端点仅接受 https；本机回环地址允许 http，方便本地开发。 */
function isLoopbackHost(hostname: string): boolean {
  const host = hostname.toLowerCase().replace(/^\[(.*)\]$/, '$1')
  return host === 'localhost' || host === '127.0.0.1' || host === '::1'
}

function endpointProblem(endpoint: string): string | null {
  let url: URL
  try {
    url = new URL(endpoint)
  } catch {
    return '端点必须是合法的 URL。'
  }
  if (url.protocol === 'https:') return null
  if (url.protocol === 'http:' && isLoopbackHost(url.hostname)) return null
  return '端点必须以 https:// 开头。'
}

/* 健康检查结果里的工具名按纯文本渲染（不拼 HTML）；这里只做提示，
 * 不会自动调整 allowlist 或 Bot 授权。 */
function ConnectorHealthPanel({ health }: { health: ConnectorHealth }) {
  const changes = [
    { key: 'added', label: '新增', names: Array.isArray(health.added) ? health.added : [], Icon: PlusIcon },
    { key: 'removed', label: '移除', names: Array.isArray(health.removed) ? health.removed : [], Icon: MinusIcon },
    { key: 'changed', label: '定义变化', names: Array.isArray(health.changed) ? health.changed : [], Icon: RefreshCwIcon },
  ].filter((entry) => entry.names.length > 0)

  return (
    <div
      className="flex flex-col gap-2 rounded-lg border border-border p-3"
      aria-label="最近一次健康检查"
    >
      <p className="text-xs text-ink-2" role="status">
        健康检查：{health.status === 'connected' ? '连接正常' : '连接失败'} · 延迟 {health.latency_ms} ms · 发现 {health.tools_count} 个工具
      </p>
      {health.status === 'error' && health.error ? (
        <Alert variant="destructive">
          <TriangleAlertIcon aria-hidden="true" />
          <AlertDescription className="break-words text-xs">{health.error}</AlertDescription>
        </Alert>
      ) : null}
      {changes.length ? (
        <Alert variant="warning">
          <TriangleAlertIcon aria-hidden="true" />
          <AlertTitle>工具定义已变化</AlertTitle>
          <AlertDescription>
            <p>工具白名单（allowlist）与 Bot 授权不会自动变更，请复核后再交给 Bot 使用。</p>
            <Trace aria-label="工具定义变化" className="mt-1.5">
              {changes.map(({ key, label, names, Icon }) => (
                <TraceLine key={key} data-change={key} className="items-start">
                  <TraceIcon className="mt-0.5">
                    <Icon aria-hidden="true" />
                  </TraceIcon>
                  <TraceTitle className="whitespace-normal break-words">
                    <span className="font-medium">{label}：</span>
                    <span className="mono">{names.join('、')}</span>
                  </TraceTitle>
                </TraceLine>
              ))}
            </Trace>
            {health.truncated ? (
              <p className="mt-1.5 text-xs">变化较多，每类仅显示前 100 个工具名。</p>
            ) : null}
          </AlertDescription>
        </Alert>
      ) : health.status === 'connected' ? (
        <p className="text-xs text-ink-3">工具定义与上次检查相比没有变化。</p>
      ) : null}
    </div>
  )
}

/* ---------------------------------------------------------------- 列表行 */

function ConnectorRow({
  item,
  busy,
  onToggle,
  onOpen,
}: {
  item: ConnectorSummary
  busy: boolean
  onToggle: (enabled: boolean) => void
  onOpen: () => void
}) {
  return (
    <li data-connector-id={item.id} className="px-4 py-3 transition-colors hover:bg-muted/40">
      <div className="grid min-w-0 grid-cols-[minmax(0,1fr)_auto_auto] items-center gap-3 max-[720px]:grid-cols-1 max-[720px]:gap-2">
        <div className="min-w-0">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <span title={STATUS_TEXT[item.status]} className="shrink-0">
              <StatusLamp tone={STATUS_TONE[item.status]} />
            </span>
            <span className="truncate text-sm font-medium text-foreground">{item.name}</span>
          </div>
          <p className="mono mt-0.5 truncate text-xs text-ink-3">{item.endpoint}</p>
          {item.status === 'error' && item.last_error ? (
            <p className="mt-1 flex items-start gap-1.5 text-xs text-danger">
              <TriangleAlertIcon className="mt-px size-3.5 shrink-0" aria-hidden="true" />
              <span className="min-w-0 break-words">{item.last_error}</span>
            </p>
          ) : null}
        </div>
        <div className="min-w-0 text-xs leading-relaxed text-ink-3 max-[720px]:pl-5">
          <p className="truncate">{item.tools_count} 个工具 · {item.allowed_count} 个已允许 · {item.grant_count} 个 Bot</p>
          <p className="truncate">
            最后检查 {item.last_checked_at ? relTime(item.last_checked_at) : '尚未检查'}
          </p>
        </div>
        <div className="flex items-center gap-2 max-[720px]:w-full max-[720px]:justify-between">
          <Switch
            checked={item.enabled}
            disabled={busy}
            aria-label={`启用连接器 ${item.name}`}
            onCheckedChange={(checked) => onToggle(checked === true)}
          />
          <Button variant="outline" size="sm" aria-label={`查看连接器 ${item.name}`} onClick={onOpen}>
            详情<ChevronRightIcon data-icon="inline-end" />
          </Button>
        </div>
      </div>
    </li>
  )
}

/* ---------------------------------------------------------------- 详情抽屉 */

function ConnectorDrawer({
  summary,
  bots,
  botsLoading,
  onClose,
  onEdit,
  onDelete,
}: {
  summary: ConnectorSummary
  bots: Bot[]
  botsLoading: boolean
  onClose: () => void
  onEdit: (item: ConnectorSummary) => void
  onDelete: (item: ConnectorSummary) => void
}) {
  const { api, status } = useServices()
  const client = useQueryClient()
  const [testing, setTesting] = useState(false)
  const [toggling, setToggling] = useState(false)
  const [health, setHealth] = useState<ConnectorHealth | null>(null)
  const [toolBusy, setToolBusy] = useState<Record<string, boolean>>({})
  const [grantBusy, setGrantBusy] = useState<Record<string, boolean>>({})

  const query = useQuery({
    queryKey: detailKey(summary.id),
    queryFn: () => createConnectorApi(api).get(summary.id),
    enabled: status === 'authed',
    retry: false,
  })

  const detail: ConnectorDetail | undefined = query.data?.item
  const item: ConnectorSummary = detail ?? summary
  const tools = Array.isArray(detail?.tools) ? detail.tools : []
  const grants = Array.isArray(detail?.grants) ? detail.grants : []
  const connected = item.status === 'connected'
  const canGrant = connected && item.enabled
  // 本次测试结果优先；普通 GET 或旧后端没有 health 时按无健康信息处理。
  const healthView: ConnectorHealth | null = health ?? detail?.health ?? null

  async function testConnection() {
    if (testing) return
    setTesting(true)
    try {
      const data = await createConnectorApi(api).test(item.id)
      const nextHealth = data.health ?? null
      setHealth(nextHealth)
      // 健康信息只存在于测试响应顶层；合并进详情缓存，避免关闭前闪回旧状态。
      client.setQueryData(detailKey(item.id), {
        item: { ...data.item, ...(nextHealth ? { health: nextHealth } : {}) },
      })
      await client.invalidateQueries({ queryKey: CONNECTORS_QUERY_KEY })
      if (data.item.status === 'connected') {
        toast.success(`连接成功，已发现 ${data.item.tools_count} 个工具`)
      } else {
        toast.error(data.item.last_error || data.health?.error || '连接测试失败，请检查端点与凭据。')
      }
    } catch (reason) {
      toast.error(safeConnectorError(reason, '连接测试失败，请检查端点与凭据。'))
    } finally {
      setTesting(false)
    }
  }

  async function toggleEnabled(enabled: boolean) {
    if (toggling) return
    const previousDetail = client.getQueryData(detailKey(item.id))
    const previousList = client.getQueryData<ItemsResponse<ConnectorSummary>>(CONNECTORS_QUERY_KEY)
    setToggling(true)
    client.setQueryData<{ item: ConnectorDetail }>(detailKey(item.id), (current) =>
      current ? { item: { ...current.item, enabled } } : current)
    client.setQueryData<ItemsResponse<ConnectorSummary>>(CONNECTORS_QUERY_KEY, (current) =>
      current && Array.isArray(current.items)
        ? { ...current, items: current.items.map((entry) => (entry.id === item.id ? { ...entry, enabled } : entry)) }
        : current)
    try {
      const data = await createConnectorApi(api).update(item.id, { enabled })
      client.setQueryData(detailKey(item.id), data)
      await client.invalidateQueries({ queryKey: CONNECTORS_QUERY_KEY })
    } catch (reason) {
      client.setQueryData(detailKey(item.id), previousDetail)
      client.setQueryData(CONNECTORS_QUERY_KEY, previousList)
      toast.error(safeConnectorError(reason, '切换连接器启用状态失败，请重试。'))
    } finally {
      setToggling(false)
    }
  }

  async function toggleTool(tool: ConnectorTool, allowed: boolean) {
    /* v1.1：所有工具都可加入白名单；可写入/未知风险工具每次调用仍需对话内批准。 */
    if (toolBusy[tool.name] || !connected) return
    const previous = client.getQueryData(detailKey(item.id))
    setToolBusy((current) => ({ ...current, [tool.name]: true }))
    client.setQueryData<{ item: ConnectorDetail }>(detailKey(item.id), (current) =>
      current && Array.isArray(current.item.tools)
        ? {
            item: {
              ...current.item,
              tools: current.item.tools.map((entry) => (entry.name === tool.name ? { ...entry, allowed } : entry)),
              allowed_count: current.item.tools.filter((entry) => (entry.name === tool.name ? allowed : entry.allowed)).length,
            },
          }
        : current)
    try {
      const data = await createConnectorApi(api).setToolAllowed(item.id, tool.name, allowed)
      client.setQueryData(detailKey(item.id), data)
      await client.invalidateQueries({ queryKey: CONNECTORS_QUERY_KEY })
    } catch (reason) {
      client.setQueryData(detailKey(item.id), previous)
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
    if (grantBusy[bot.id] || !canGrant) return
    const previous = client.getQueryData(detailKey(item.id))
    setGrantBusy((current) => ({ ...current, [bot.id]: true }))
    client.setQueryData<{ item: ConnectorDetail }>(detailKey(item.id), (current) => {
      if (!current) return current
      const found = current.item.grants.some((grant) => grant.bot_id === bot.id)
      const nextGrants = found
        ? current.item.grants.map((grant) => (grant.bot_id === bot.id ? { ...grant, enabled } : grant))
        : [...current.item.grants, { bot_id: bot.id, enabled }]
      return {
        item: {
          ...current.item,
          grants: nextGrants,
          grant_count: nextGrants.filter((grant) => grant.enabled).length,
        },
      }
    })
    try {
      await createConnectorApi(api).setGrant(item.id, bot.id, enabled)
      await client.invalidateQueries({ queryKey: CONNECTORS_QUERY_KEY })
    } catch (reason) {
      client.setQueryData(detailKey(item.id), previous)
      toast.error(safeConnectorError(reason, '切换 Bot 授权失败，请重试。'))
    } finally {
      setGrantBusy((current) => {
        const next = { ...current }
        delete next[bot.id]
        return next
      })
    }
  }

  return (
    <Sheet open onOpenChange={(open) => { if (!open) onClose() }}>
      <SheetContent
        side="right"
        className="w-full gap-0 p-0 data-[side=right]:w-full sm:max-w-[480px] data-[side=right]:sm:max-w-[480px]"
      >
        <SheetHeader className="border-b p-4 pr-12">
          <div className="flex min-w-0 items-center gap-2">
            <span title={STATUS_TEXT[item.status]} className="shrink-0">
              <StatusLamp tone={STATUS_TONE[item.status]} />
            </span>
            <SheetTitle className="min-w-0 truncate">{item.name}</SheetTitle>
          </div>
          <SheetDescription className="mono break-all text-xs text-ink-3">{item.endpoint}</SheetDescription>
        </SheetHeader>

        <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="outline" size="sm" disabled={testing || query.isPending} onClick={() => void testConnection()}>
              {testing ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : <RefreshCwIcon data-icon="inline-start" />}
              测试连接
            </Button>
            <Button variant="outline" size="sm" onClick={() => onEdit(item)}>
              <PencilIcon data-icon="inline-start" />编辑
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              className="ml-auto text-danger"
              aria-label={`删除连接器 ${item.name}`}
              onClick={() => onDelete(item)}
            >
              <Trash2Icon />
            </Button>
          </div>

          {healthView ? <ConnectorHealthPanel health={healthView} /> : null}

          {query.isError ? (
            <Alert variant="destructive">
              <AlertTitle>连接器详情加载失败</AlertTitle>
              <AlertDescription>{safeConnectorError(query.error, '连接器详情加载失败，请重试。')}</AlertDescription>
              <AlertAction>
                <Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button>
              </AlertAction>
            </Alert>
          ) : null}

          <section aria-label="连接设置" className="flex flex-col gap-2">
            <h3 className="text-sm font-semibold">连接</h3>
            <div className="flex flex-col gap-2.5 rounded-lg border border-border p-3">
              <div className="flex items-start justify-between gap-3">
                <div className="min-w-0">
                  <label htmlFor={`connector-enabled-${item.id}`} className="text-sm font-medium">启用连接器</label>
                  <p className="mt-0.5 text-xs text-ink-3">停用后不会发现或调用任何工具</p>
                </div>
                <Switch
                  id={`connector-enabled-${item.id}`}
                  checked={item.enabled}
                  disabled={toggling || query.isPending}
                  onCheckedChange={(checked) => void toggleEnabled(checked === true)}
                />
              </div>
              <p className="text-xs text-ink-3">
                最后检查 {item.last_checked_at ? relTime(item.last_checked_at) : '尚未检查'}
              </p>
              {item.status === 'error' && item.last_error && !healthView ? (
                <div className="flex items-start gap-1.5 rounded-md bg-danger/5 px-2 py-1.5 text-xs text-danger">
                  <TriangleAlertIcon className="mt-px size-3.5 shrink-0" aria-hidden="true" />
                  <span className="min-w-0 break-words" role="alert">{item.last_error}</span>
                </div>
              ) : null}
            </div>
          </section>

          <section aria-label="连接器工具" className="flex min-w-0 flex-col gap-2">
            <h3 className="text-sm font-semibold">工具（{item.tools_count}）</h3>
            {query.isPending ? (
              <p role="status" className="flex items-center gap-2 text-sm text-ink-3">
                <Loader2Icon className="size-4 animate-spin" />正在读取工具…
              </p>
            ) : null}
            {!connected ? (
              <p className="rounded-lg border border-dashed border-border px-3 py-2 text-xs text-ink-3">
                连接成功后才能发现工具
              </p>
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
            ) : connected && !query.isPending ? (
              <p className="text-sm text-ink-3">该服务没有返回可用工具。</p>
            ) : null}
            <p className="text-xs leading-relaxed text-ink-3">
              只读工具直接调用；可写入/未知风险工具需先允许并授权给 Bot，每次调用都要在对话里批准。
            </p>
          </section>

          <section aria-label="授权给 Bot" className="flex min-w-0 flex-col gap-2">
            <h3 className="text-sm font-semibold">授权给 Bot</h3>
            {!canGrant ? (
              <p className="rounded-lg border border-dashed border-border px-3 py-2 text-xs text-ink-3">
                连接成功后可授权
              </p>
            ) : null}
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
                      <span className="min-w-0 truncate text-sm text-foreground">{bot.name}</span>
                      <Switch
                        className="shrink-0"
                        checked={checked}
                        disabled={!canGrant || query.isPending || Boolean(grantBusy[bot.id])}
                        aria-label={`授权连接器 ${item.name} 给 ${bot.name}`}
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
              未授权的 Bot 看不到这个连接器的任何工具；授权与工具白名单同时生效
            </p>
          </section>
        </div>
      </SheetContent>
    </Sheet>
  )
}

/* ---------------------------------------------------------------- 添加/编辑 */

interface FormState {
  name: string
  endpoint: string
  authMode: ConnectorAuthMode
  token: string
  headerName: string
  enabled: boolean
}

const EMPTY_FORM: FormState = {
  name: '',
  endpoint: '',
  authMode: 'none',
  token: '',
  headerName: 'X-API-Key',
  enabled: false,
}

function ConnectorFormDialog({
  editing,
  onClose,
  onSaved,
}: {
  editing: ConnectorSummary | null
  onClose: () => void
  onSaved: () => void
}) {
  const { api } = useServices()
  const [form, setForm] = useState<FormState>(() => editing
    ? {
        name: editing.name,
        endpoint: editing.endpoint,
        authMode: editing.auth_mode,
        token: '',
        headerName: 'X-API-Key',
        enabled: editing.enabled,
      }
    : EMPTY_FORM)
  const [errors, setErrors] = useState<Record<string, string>>({})
  const [formError, setFormError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)

  const keepCredential = Boolean(editing && editing.auth_mode === form.authMode && editing.auth_mode !== 'none')

  function update<K extends keyof FormState>(key: K, value: FormState[K]) {
    setForm((current) => ({ ...current, [key]: value }))
  }

  function validate(): boolean {
    const next: Record<string, string> = {}
    const name = form.name.trim()
    const endpoint = form.endpoint.trim()
    if (!name) next.name = '请填写连接器名称。'
    if (!endpoint) next.endpoint = '请填写端点 URL。'
    else {
      const problem = endpointProblem(endpoint)
      if (problem) next.endpoint = problem
    }
    if (form.authMode !== 'none') {
      const needsToken = !editing || form.authMode !== editing.auth_mode
      if (needsToken && !form.token.trim()) next.token = '请填写凭据。'
      if (form.authMode === 'header' && !form.headerName.trim()) next.header = '请填写 Header 名称。'
    }
    setErrors(next)
    return Object.keys(next).length === 0
  }

  async function save() {
    if (saving) return
    if (!validate()) return
    const name = form.name.trim()
    const endpoint = form.endpoint.trim()
    const token = form.token.trim()
    const headerName = form.headerName.trim()
    /* 编辑时只有确实改变认证才提交 auth：留空表示沿用已保存凭据，
     * 无认证连接器只改名称时也不会把状态重置为未测试。 */
    const auth = form.authMode === 'none'
      ? (editing && editing.auth_mode === 'none' ? undefined : { mode: 'none' as const })
      : token
        ? {
            mode: form.authMode,
            token,
            ...(form.authMode === 'header' ? { header_name: headerName } : {}),
          }
        : undefined

    setSaving(true)
    setFormError(null)
    try {
      let saved: ConnectorDetail
      if (editing) {
        const patch: ConnectorUpdate = {
          name,
          endpoint,
          enabled: form.enabled,
          ...(auth ? { auth } : {}),
        }
        saved = (await createConnectorApi(api).update(editing.id, patch)).item
      } else {
        const input: ConnectorInput = {
          name,
          endpoint,
          auth: auth ?? { mode: 'none' },
          enabled: form.enabled,
        }
        saved = (await createConnectorApi(api).create(input)).item
      }

      const shouldTest = !editing
        || endpoint !== editing.endpoint
        || Boolean(auth)

      if (shouldTest) {
        try {
          const tested = (await createConnectorApi(api).test(saved.id)).item
          onSaved()
          if (tested.status === 'connected') {
            toast.success(`连接成功，已发现 ${tested.tools_count} 个工具`)
          } else {
            toast.error('已保存，但连接测试失败')
          }
        } catch {
          onSaved()
          toast.error('已保存，但连接测试失败')
        }
      } else {
        onSaved()
        toast.success('连接器已保存')
      }
    } catch (reason) {
      setFormError(safeConnectorError(reason, '保存连接器失败，请重试。'))
    } finally {
      setSaving(false)
    }
  }

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !saving) onClose() }}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{editing ? '编辑连接器' : '添加连接器'}</DialogTitle>
          <DialogDescription>保存后会自动测试连接；测试成功前不会向 Bot 暴露工具。</DialogDescription>
        </DialogHeader>

        <div className="flex min-w-0 flex-col gap-3">
          <Field data-invalid={errors.name ? true : undefined}>
            <FieldLabel htmlFor="connector-name">名称</FieldLabel>
            <Input
              id="connector-name"
              maxLength={CONNECTOR_NAME_MAX}
              value={form.name}
              aria-invalid={Boolean(errors.name) || undefined}
              onChange={(event) => update('name', event.target.value)}
            />
            {errors.name
              ? <FieldError>{errors.name}</FieldError>
              : <FieldDescription>{form.name.length}/{CONNECTOR_NAME_MAX}</FieldDescription>}
          </Field>

          <Field data-invalid={errors.endpoint ? true : undefined}>
            <FieldLabel htmlFor="connector-endpoint">端点 URL</FieldLabel>
            <Input
              id="connector-endpoint"
              type="url"
              inputMode="url"
              placeholder="https://mcp.example.com/mcp"
              maxLength={CONNECTOR_ENDPOINT_MAX}
              value={form.endpoint}
              aria-invalid={Boolean(errors.endpoint) || undefined}
              onChange={(event) => update('endpoint', event.target.value)}
            />
            {errors.endpoint
              ? <FieldError>{errors.endpoint}</FieldError>
              : <FieldDescription>仅支持 https 端点；本机回环地址可用 http 做本地开发</FieldDescription>}
          </Field>

          <Field>
            <FieldLabel htmlFor="connector-auth">认证方式</FieldLabel>
            <NativeSelect
              id="connector-auth"
              className={SELECT_CLASS}
              value={form.authMode}
              onChange={(event) => update('authMode', event.target.value as ConnectorAuthMode)}
            >
              <option value="none">{AUTH_TEXT.none}</option>
              <option value="bearer">{AUTH_TEXT.bearer}</option>
              <option value="header">{AUTH_TEXT.header}</option>
            </NativeSelect>
          </Field>

          {form.authMode !== 'none' ? (
            <>
              <Field data-invalid={errors.token ? true : undefined}>
                <FieldLabel htmlFor="connector-token">凭据</FieldLabel>
                <SecretField
                  id="connector-token"
                  className="w-full"
                  value={form.token}
                  invalid={Boolean(errors.token)}
                  placeholder={keepCredential && !form.token ? '已保存凭据；留空表示不修改' : '输入凭据'}
                  onChange={(value) => update('token', value)}
                />
                {errors.token ? (
                  <FieldError>{errors.token}</FieldError>
                ) : (
                  <FieldDescription>
                    {keepCredential
                      ? form.token
                        ? '将替换已保存的凭据；清空则保持不变。'
                        : '已保存凭据；留空表示不修改。'
                      : '保存后不再显示明文；凭据只保存引用。'}
                  </FieldDescription>
                )}
              </Field>
              {form.authMode === 'header' ? (
                <Field data-invalid={errors.header ? true : undefined}>
                  <FieldLabel htmlFor="connector-header">Header 名称</FieldLabel>
                  <Input
                    id="connector-header"
                    placeholder="X-API-Key"
                    maxLength={80}
                    value={form.headerName}
                    aria-invalid={Boolean(errors.header) || undefined}
                    onChange={(event) => update('headerName', event.target.value)}
                  />
                  {errors.header
                    ? <FieldError>{errors.header}</FieldError>
                    : <FieldDescription>凭据会写入这个请求头；不会出现在响应、日志或提示词中。</FieldDescription>}
                </Field>
              ) : null}
            </>
          ) : null}

          <div className="flex items-start justify-between gap-3 rounded-lg border border-border p-3">
            <div className="min-w-0">
              <label htmlFor="connector-form-enabled" className="text-sm font-medium">启用连接器</label>
              <p className="mt-0.5 text-xs text-ink-3">测试成功后可再启用；默认停用。</p>
            </div>
            <Switch
              id="connector-form-enabled"
              checked={form.enabled}
              onCheckedChange={(checked) => update('enabled', checked === true)}
            />
          </div>

          {formError ? (
            <Alert variant="destructive">
              <AlertDescription role="alert">{formError}</AlertDescription>
            </Alert>
          ) : null}
        </div>

        <DialogFooter>
          <Button variant="outline" disabled={saving} onClick={onClose}>取消</Button>
          <Button disabled={saving} onClick={() => void save()}>
            {saving ? '保存中…' : '保存并测试'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------------------------------------------------------- 页面 */

export function ConnectorsPanel() {
  const { api, status } = useServices()
  const store = useAgentStore()
  const agentState = useAgentState()
  const client = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [selected, setSelected] = useState<ConnectorSummary | null>(null)
  const [formOpen, setFormOpen] = useState(false)
  const [editing, setEditing] = useState<ConnectorSummary | null>(null)
  const [enabling, setEnabling] = useState<Record<string, boolean>>({})

  // 与 knowledge.tsx 一致：整页直达时确保 Bot 列表已加载，供授权区使用。
  useEffect(() => {
    void store.loadBots()
  }, [store])

  const bots = agentState.bots.items
  const botsLoading = agentState.bots.status === 'idle' || agentState.bots.status === 'loading'

  const query = useQuery({
    queryKey: CONNECTORS_QUERY_KEY,
    queryFn: () => createConnectorApi(api).list(),
    enabled: status === 'authed',
    retry: false,
    staleTime: 0,
  })

  const items = Array.isArray(query.data?.items) ? query.data.items.filter((item) => item?.id) : []

  function beginCreate() {
    setEditing(null)
    setFormOpen(true)
  }

  function beginEdit(item: ConnectorSummary) {
    setEditing(item)
    setFormOpen(true)
  }

  async function toggleEnabled(item: ConnectorSummary, enabled: boolean) {
    if (enabling[item.id]) return
    const previous = client.getQueryData<ItemsResponse<ConnectorSummary>>(CONNECTORS_QUERY_KEY)
    setEnabling((current) => ({ ...current, [item.id]: true }))
    client.setQueryData<ItemsResponse<ConnectorSummary>>(CONNECTORS_QUERY_KEY, (current) =>
      current && Array.isArray(current.items)
        ? { ...current, items: current.items.map((entry) => (entry.id === item.id ? { ...entry, enabled } : entry)) }
        : current)
    try {
      const data = await createConnectorApi(api).update(item.id, { enabled })
      client.setQueryData<ItemsResponse<ConnectorSummary>>(CONNECTORS_QUERY_KEY, (current) =>
        current && Array.isArray(current.items)
          ? { ...current, items: current.items.map((entry) => (entry.id === item.id ? toSummary(data.item) : entry)) }
          : current)
    } catch (reason) {
      client.setQueryData(CONNECTORS_QUERY_KEY, previous)
      toast.error(safeConnectorError(reason, '切换连接器启用状态失败，请重试。'))
    } finally {
      setEnabling((current) => {
        const next = { ...current }
        delete next[item.id]
        return next
      })
    }
  }

  async function remove(item: ConnectorSummary) {
    const ok = await confirm({
      title: `删除连接器「${item.name}」`,
      body: '删除后 Bot 立即失去该连接器，无法撤销。',
      confirmLabel: '删除连接器',
      tone: 'danger',
    })
    if (!ok) return
    try {
      await createConnectorApi(api).remove(item.id)
      setSelected(null)
      await client.invalidateQueries({ queryKey: CONNECTORS_QUERY_KEY })
    } catch (reason) {
      toast.error(safeConnectorError(reason, '删除连接器失败，请重试。'))
    }
  }

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <ListCard
        title="连接器"
        meta={query.data ? `${items.length} 个` : undefined}
        toolbar={<p className="text-xs text-ink-3">默认停用；工具与 Bot 授权同时生效。</p>}
        actions={
          <>
            <Button variant="outline" size="sm" disabled={query.isFetching} onClick={() => void query.refetch()}>
              <RefreshCwIcon data-icon="inline-start" className={query.isFetching ? 'animate-spin' : undefined} />刷新
            </Button>
            <Button size="sm" onClick={beginCreate}>
              <PlusIcon data-icon="inline-start" />添加连接器
            </Button>
          </>
        }
        footer={
          <p className="text-xs leading-relaxed text-ink-3">
            连接器工具调用会写入审计；只读工具直接调用，可写入/未知风险工具每次调用都需要在对话里批准。凭据仅保存引用，不进入提示词、日志或响应。
          </p>
        }
      >
        {query.isPending ? (
          <div>
            <span className="sr-only" role="status">正在加载连接器…</span>
            <ul className="divide-y divide-border" aria-hidden="true">
              {[0, 1, 2].map((index) => (
                <li key={index} className="flex items-center gap-3 px-4 py-3">
                  <Skeleton className="size-2 rounded-full" />
                  <div className="flex min-w-0 flex-1 flex-col gap-2">
                    <Skeleton className="h-4 w-40" />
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
                <PlugIcon aria-hidden="true" />
                <AlertTitle>连接器服务尚未启用</AlertTitle>
                <AlertDescription>
                  当前后端还没有提供连接器接口。前端页面与 mock 交互已就绪，服务启用后重试即可。
                </AlertDescription>
                <AlertAction>
                  <Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button>
                </AlertAction>
              </Alert>
            ) : (
              <Alert variant="destructive">
                <AlertTitle>连接器加载失败</AlertTitle>
                <AlertDescription>{safeConnectorError(query.error, '连接器加载失败，请重试。')}</AlertDescription>
                <AlertAction>
                  <Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button>
                </AlertAction>
              </Alert>
            )}
          </div>
        ) : !items.length ? (
          <div className="p-4">
            <EmptyState
              icon={PlugIcon}
              title="还没有连接器"
              body="通过 MCP 接入内部工具或外部服务。连接器保存后先测试连接，工具显式允许后才对 Bot 可见。"
              action={<Button onClick={beginCreate}>添加第一个连接器</Button>}
            />
          </div>
        ) : (
          <ul className="divide-y divide-border" aria-label="连接器列表">
            {items.map((item) => (
              <ConnectorRow
                key={item.id}
                item={item}
                busy={Boolean(enabling[item.id])}
                onToggle={(enabled) => void toggleEnabled(item, enabled)}
                onOpen={() => setSelected(item)}
              />
            ))}
          </ul>
        )}
      </ListCard>

      {selected ? (
        <ConnectorDrawer
          summary={selected}
          bots={bots}
          botsLoading={botsLoading}
          onClose={() => setSelected(null)}
          onEdit={beginEdit}
          onDelete={(item) => void remove(item)}
        />
      ) : null}

      {formOpen ? (
        <ConnectorFormDialog
          editing={editing}
          onClose={() => setFormOpen(false)}
          onSaved={() => {
            setFormOpen(false)
            void client.invalidateQueries({ queryKey: CONNECTORS_QUERY_KEY })
          }}
        />
      ) : null}

      {confirmDialog}
    </div>
  )
}
