/* 模型账号块（Bot 页「设置」页签，原设置页模型分段）：provider 列表、
 * 新增/编辑/删除、设默认与能力探测。
 *
 * 判据来自 v1 `pages/settings/index.js` / `store.js`：
 * - 列表显示名称（默认标记）、协议、模型/base_url、Key 状态（永不回显 Key）
 *   与工具调用三态；探测结果按 provider id 另存，列表重取后仍留在页面上；
 * - 删除是 danger 确认「API Key 会一起消失」；
 * - 探测走长组（timeoutMs: 0），结果展示延迟、工具调用、模型回显。 */

import { useRef, useState } from 'react'
import {
  BotIcon,
  Loader2Icon,
  MoreHorizontalIcon,
  PencilIcon,
  PlugZapIcon,
  PlusIcon,
  StarIcon,
  Trash2Icon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent } from '@/components/ui/card'
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Skeleton } from '@/components/ui/skeleton'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/components/resource-view'
import { ApiError } from '@/lib/api'
import { toast } from '@/lib/toast'
import {
  PROBING_TEXT,
  PROVIDER_EMPTY,
  PROVIDER_LONG_REQUEST,
  deleteQuestion,
  keyError,
  keyText,
  probeModelText,
  probeResultText,
  probeTone,
  protocolLabel,
  useProviderPresets,
  useProviders,
  type ProbeResult,
  type ProviderPayload,
  type ProviderView,
} from '@/lib/providers'
import { useServices } from '@/lib/services'
import { ProviderDialog } from './provider-dialog'

interface ProbeEntry {
  running?: boolean
  result?: ProbeResult
  error?: string
}

function ProviderNameCell({ provider }: { provider: ProviderView }) {
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <span className="truncate" title={provider.name}>{provider.name || provider.id}</span>
      {provider.is_default ? <Badge variant="ok">默认</Badge> : null}
    </span>
  )
}

function ModelCell({ provider }: { provider: ProviderView }) {
  return (
    <span className="flex min-w-0 flex-col">
      <span className="mono truncate" title={provider.model}>{provider.model}</span>
      <span className="mono truncate text-[11px] text-ink-3" title={provider.base_url}>{provider.base_url}</span>
    </span>
  )
}

function KeyCell({ provider }: { provider: ProviderView }) {
  return (
    <span className={keyError(provider) ? 'text-danger' : 'text-ink-2'}>
      {keyText(provider)}
    </span>
  )
}

function ToolsCell({ provider }: { provider: ProviderView }) {
  if (provider.supports_tools === true) return <Badge variant="ok">工具调用 ✓</Badge>
  if (provider.supports_tools === false) return <Badge variant="danger">不支持工具</Badge>
  return <span className="text-ink-3">—</span>
}

function ProbeResults({ providers, probes }: { providers: ProviderView[]; probes: Record<string, ProbeEntry> }) {
  const shown = providers.filter((provider) => probes[provider.id])
  if (!shown.length) return null
  return (
    <div className="flex flex-col gap-2 border-t border-border px-4 py-3" aria-label="探测结果">
      {shown.map((provider) => {
        const entry = probes[provider.id]
        return (
          <div key={provider.id} className="flex flex-col gap-0.5" data-provider={provider.id}>
            <div className="flex flex-wrap items-baseline gap-2 text-sm">
              <span className="font-medium">{provider.name || provider.id}</span>
              {entry.running ? (
                <span className="flex items-center gap-1 text-ink-3">
                  <Loader2Icon className="size-3.5 animate-spin" aria-hidden="true" />
                  {PROBING_TEXT}
                </span>
              ) : entry.error ? (
                <span className="text-danger">{entry.error}</span>
              ) : (
                <span className={probeTone(entry.result) === 'ok' ? 'text-ok' : 'text-warn'}>
                  {probeResultText(entry.result)}
                </span>
              )}
            </div>
            {!entry.running && entry.result ? (
              <span className="mono text-xs text-ink-3">{probeModelText(entry.result)}</span>
            ) : null}
          </div>
        )
      })}
    </div>
  )
}

export function ModelsSection() {
  const { api } = useServices()
  const providersQuery = useProviders()
  const [dialogOpen, setDialogOpen] = useState(false)
  const [editing, setEditing] = useState<ProviderView | null>(null)
  const presetsQuery = useProviderPresets(dialogOpen)
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [rowBusy, setRowBusy] = useState<string | null>(null)
  const [probes, setProbes] = useState<Record<string, ProbeEntry>>({})
  const rowGuard = useRef(false)
  const probeGuard = useRef(new Set<string>())

  const providers = providersQuery.data ?? []

  function openCreate() {
    setEditing(null)
    setDialogOpen(true)
  }

  function openEdit(provider: ProviderView) {
    setEditing(provider)
    setDialogOpen(true)
  }

  async function setDefault(provider: ProviderView) {
    if (rowGuard.current) return
    rowGuard.current = true
    setRowBusy(provider.id)
    try {
      await api.post('/providers/' + encodeURIComponent(provider.id) + '/default')
      toast.success('已把「' + provider.name + '」设为默认')
      await providersQuery.refetch()
    } catch (error) {
      toast.error(errorText(error))
    } finally {
      rowGuard.current = false
      setRowBusy(null)
    }
  }

  async function remove(provider: ProviderView) {
    if (rowGuard.current) return
    rowGuard.current = true
    setRowBusy(provider.id)
    try {
      const approved = await confirm(deleteQuestion(provider))
      if (!approved) return
      await api.del('/providers/' + encodeURIComponent(provider.id))
      toast.success('已删除')
      await providersQuery.refetch()
    } catch (error) {
      toast.error(error instanceof ApiError && error.code === 'provider_in_use'
        ? '该模型仍被 Bot 使用，请先在 Bot 管理中清除固定模型选择'
        : errorText(error))
    } finally {
      rowGuard.current = false
      setRowBusy(null)
    }
  }

  async function probe(provider: ProviderView) {
    if (probeGuard.current.has(provider.id)) return
    probeGuard.current.add(provider.id)
    setProbes((current) => ({ ...current, [provider.id]: { running: true } }))
    try {
      const result = await api.post<ProbeResult>(
        '/providers/' + encodeURIComponent(provider.id) + '/probe',
        undefined,
        PROVIDER_LONG_REQUEST,
      )
      setProbes((current) => ({ ...current, [provider.id]: { result } }))
      await providersQuery.refetch()
    } catch (error) {
      setProbes((current) => ({ ...current, [provider.id]: { error: errorText(error) } }))
    } finally {
      probeGuard.current.delete(provider.id)
    }
  }

  async function saveProvider(id: string | null, payload: ProviderPayload) {
    try {
      if (id) await api.put('/providers/' + encodeURIComponent(id), payload)
      else await api.post('/providers', payload)
      toast.success(id ? '已保存' : '已添加，建议点一次「探测」确认支持工具调用')
      await providersQuery.refetch()
      return { ok: true as const }
    } catch (error) {
      return { ok: false as const, error }
    }
  }

  const columns: Array<DataColumn<ProviderView>> = [
    {
      key: 'name',
      title: '名称',
      className: 'w-[18%]',
      render: (provider) => <ProviderNameCell provider={provider} />,
    },
    {
      key: 'protocol',
      title: '协议',
      className: 'w-[11%]',
      render: (provider) => <span className="mono">{protocolLabel(provider.protocol)}</span>,
    },
    {
      key: 'model',
      title: '模型 / base_url',
      className: 'w-[28%]',
      render: (provider) => <ModelCell provider={provider} />,
    },
    {
      key: 'key',
      title: 'Key',
      className: 'w-[16%]',
      render: (provider) => <KeyCell provider={provider} />,
    },
    {
      key: 'tools',
      title: '工具调用',
      className: 'w-[11%]',
      render: (provider) => <ToolsCell provider={provider} />,
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[64px] text-right',
      render: (provider) => (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button size="icon-sm" variant="ghost" aria-label="更多操作" disabled={rowBusy === provider.id}>
              <MoreHorizontalIcon />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-36">
            <DropdownMenuGroup>
              {!provider.is_default ? (
                <DropdownMenuItem onSelect={() => void setDefault(provider)}>
                  <StarIcon data-icon="inline-start" />
                  设为默认
                </DropdownMenuItem>
              ) : null}
              <DropdownMenuItem onSelect={() => void probe(provider)}>
                <PlugZapIcon data-icon="inline-start" />
                探测
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={() => openEdit(provider)}>
                <PencilIcon data-icon="inline-start" />
                编辑
              </DropdownMenuItem>
              <DropdownMenuItem variant="destructive" onSelect={() => void remove(provider)}>
                <Trash2Icon data-icon="inline-start" />
                删除
              </DropdownMenuItem>
            </DropdownMenuGroup>
          </DropdownMenuContent>
        </DropdownMenu>
      ),
    },
  ]

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="min-w-0 flex-1 basis-[320px] max-w-[70ch] text-sm text-ink-3">
          Bot 的全部能力来自这里配置的模型。填任意 OpenAI 兼容端点或 Anthropic 端点都行：官方 API、中转站、自建 vLLM、one-api 都走同一套。
        </p>
        <Button size="sm" className="max-[639px]:w-full" onClick={openCreate}>
          <PlusIcon data-icon="inline-start" />
          新增模型
        </Button>
      </div>

      {providersQuery.isError && !providersQuery.data ? (
        <Alert variant="destructive">
          <AlertTitle>模型列表加载失败</AlertTitle>
          <AlertDescription>{errorText(providersQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void providersQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {providersQuery.isError && providersQuery.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的模型列表</AlertTitle>
          <AlertDescription>{errorText(providersQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void providersQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {providersQuery.isPending && !providersQuery.data ? (
        <Card className="gap-0 py-0">
          <CardContent className="flex flex-col gap-2 p-4">
            <Skeleton className="h-6 w-1/3" />
            <Skeleton className="h-4 w-full" />
            <Skeleton className="h-4 w-2/3" />
          </CardContent>
        </Card>
      ) : null}

      {providersQuery.data && providers.length === 0 ? (
        <Card className="gap-0 py-0">
          <CardContent className="p-4">
            <EmptyState
              icon={BotIcon}
              title={PROVIDER_EMPTY.title}
              body={PROVIDER_EMPTY.body}
              action={<Button size="sm" onClick={openCreate}><PlusIcon data-icon="inline-start" />新增模型</Button>}
            />
          </CardContent>
        </Card>
      ) : null}

      {providersQuery.data && providers.length > 0 ? (
        <Card className="gap-0 py-0">
          <div className="flex min-h-10 flex-wrap items-center justify-between gap-x-3 gap-y-1 border-b px-4 py-2">
            <div className="flex min-w-0 items-baseline gap-2">
              <h2>模型</h2>
              <span className="text-xs text-ink-3">{providers.length} 个</span>
            </div>
            <span className="text-xs text-ink-3">
              探测会带一个 dummy tool 发一次真实请求；只针对当前配置的端点，不会轮询其它模型。
            </span>
          </div>
          <DataTable
            columns={columns}
            rows={providers}
            rowKey={(provider) => provider.id}
            caption="模型 provider"
            minWidth={820}
            refreshing={providersQuery.isFetching && !providersQuery.isPending}
            empty="还没有模型"
          />
          <ProbeResults providers={providers} probes={probes} />
        </Card>
      ) : null}

      {dialogOpen ? (
        <ProviderDialog
          key={editing ? editing.id : 'new'}
          provider={editing}
          presets={presetsQuery.data ?? []}
          onSave={saveProvider}
          onClose={() => setDialogOpen(false)}
        />
      ) : null}

      {confirmDialog}
    </div>
  )
}