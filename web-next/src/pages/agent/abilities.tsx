/* 「能做什么」页签：工具清单 / 六条硬边界 / 数据去向 / 预算 / 当前模型。
 *
 * 数据源三份（/bot/tools、/settings、/providers）各自查询、各自就地重试；
 * 工具分类只认常量表——未知名字显眼标「未归类」，不默认当成只读。
 * 能力项本身的增删仍由后端工具层决定，这里只读展示。 */

import { useQuery } from '@tanstack/react-query'
import { RefreshCwIcon } from 'lucide-react'
import {
  Alert,
  AlertAction,
  AlertDescription,
  AlertTitle,
} from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from '@/components/ui/card'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { useServices } from '@/lib/services'
import { cleanHref } from '@/lib/url'
import {
  BOUNDARIES,
  KIND_LABEL,
  KIND_TONE,
  budgetOf,
  countMismatch,
  currentProvider,
  firstSentence,
  protocolLabel,
  toolCount,
  toolRows,
  toolsSupport,
  type ToolKind,
  type ToolRow,
  type ProviderRow,
} from '@/lib/agent/constants'
import { errorText, useAgentState } from '@/lib/agent/store'
import type { Bot } from '@/lib/agent/bots'

interface ToolsPayload {
  direct_writes?: boolean
  can_propose?: boolean
  notice?: string
  count?: number
  tools?: Array<{ name?: string; description?: string; schema?: unknown }>
}

interface SettingsPayload {
  items?: Array<{ key?: string; value?: unknown }>
}

interface ProvidersPayload {
  items?: unknown[]
}

function useAbilitiesTools() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['agent', 'tools'],
    queryFn: () => api.get<ToolsPayload>('/bot/tools'),
    enabled: status === 'authed',
  })
}

function useAbilitiesSettings() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['agent', 'settings'],
    queryFn: () => api.get<SettingsPayload>('/settings'),
    enabled: status === 'authed',
  })
}

function useAbilitiesProviders() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['agent', 'providers'],
    queryFn: () => api.get<ProvidersPayload>('/providers'),
    enabled: status === 'authed',
  })
}

function QueryError({ error, onRetry }: { error: unknown; onRetry: () => void }) {
  return (
    <Alert variant="destructive" className="resource-error">
      <AlertTitle>加载失败</AlertTitle>
      <AlertDescription>{errorText(error)}</AlertDescription>
      <AlertAction>
        <Button type="button" size="sm" variant="outline" onClick={onRetry}>
          <RefreshCwIcon data-icon="inline-start" />
          重试
        </Button>
      </AlertAction>
    </Alert>
  )
}

function ToolKindBadge({ kind }: { kind: ToolKind }) {
  return (
    <Badge
      variant={KIND_TONE[kind]}
      className={`agent-abilities__kind agent-abilities__kind--${kind}`}
      data-kind={kind}
    >
      {KIND_LABEL[kind]}
    </Badge>
  )
}

const COLUMNS: Array<DataColumn<ToolRow>> = [
  {
    key: 'name',
    title: '工具名',
    mono: true,
    truncate: 'id',
    render: (row) => <span className="mono">{row.name}</span>,
  },
  {
    key: 'use',
    title: '用途一句话',
    flex: 100,
    truncate: 'long',
    titleValue: (row) => row.use,
    render: (row) => <span className="agent-abilities__use">{row.use}</span>,
  },
  {
    key: 'kind',
    title: '只读 / 可执行 / 可提议',
    className: 'w-28',
    render: (row) => <ToolKindBadge kind={row.kind} />,
  },
]

function ToolsSection() {
  const query = useAbilitiesTools()
  const payload: ToolsPayload = query.data && typeof query.data === 'object' ? query.data : {}
  const rows = toolRows(payload)
  const count = toolCount(payload)
  const mismatch = countMismatch(payload)

  return (
    <Card className="agent-abilities__sheet agent-abilities__sheet--tools gap-0 py-0">
      <CardHeader className="border-b border-border py-3">
        <CardTitle>Bot 工具目录</CardTitle>
        <CardDescription>这是后端工具目录，不是 Bot 的有效权限清单；实际可用工具由请求模式与 Bot 上限求交，需再认证的剧本仍须人类批准。</CardDescription>
        <CardDescription>清单来自后端 /bot/tools；名字不在分类表里的工具会显眼地标出来。</CardDescription>
        {query.data ? (
          <CardAction>
            <Badge variant="secondary" className="agent-abilities__meta">{count} 个</Badge>
          </CardAction>
        ) : null}
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-3">
        {query.isError ? <QueryError error={query.error} onRetry={() => void query.refetch()} /> : null}
        {query.isPending ? <p className="text-sm text-ink-3">正在读取工具清单…</p> : null}
        {query.data ? (
          <>
            {payload.direct_writes === true || payload.direct_writes === false ? (
              <p className="agent-abilities__notice text-sm text-ink-2">
                后端声明：{payload.direct_writes === true
                  ? 'Bot 有执行工具（direct_writes=true）。'
                  : '工具不能直接写机器（direct_writes=false）。'}
                实际可用能力 = 请求模式 ∩ Bot 上限；只读没有提案或执行工具，计划可请求提案与低风险执行，自动可请求低风险执行，绕过权限也不能突破 Bot 上限或再认证规则。
              </p>
            ) : null}
            {mismatch ? (
              <p className="agent-abilities__notice agent-abilities__notice--warn text-sm text-warn" role="alert">
                后端计数 {mismatch.reported} 个，实际返回 {mismatch.shown} 项；以返回项为准。
              </p>
            ) : null}
            {rows.length ? (
              <DataTable
                columns={COLUMNS}
                rows={rows}
                rowKey={(row) => row.name}
                minWidth={560}
                caption="Bot 工具清单"
              />
            ) : (
              <EmptyState
                title="后端没有返回任何工具。"
                body="它不是「什么都能做」，是现在一件都调不了。先看后端是否正常。"
              />
            )}
            {payload.notice ? (
              <p className="agent-abilities__backend-note text-xs text-ink-3">{String(payload.notice)}</p>
            ) : null}
          </>
        ) : null}
      </CardContent>
    </Card>
  )
}

function BoundariesSection() {
  return (
    <Card className="agent-abilities__sheet agent-abilities__sheet--limits gap-0 py-0">
      <CardHeader className="border-b border-border py-3">
        <CardTitle>它的边界</CardTitle>
        <CardDescription>这些边界不随权限模式变化；有效能力是请求模式与 Bot 上限的交集。</CardDescription>
      </CardHeader>
      <CardContent className="p-3">
        <ul className="agent-boundaries flex flex-col gap-2">
          {BOUNDARIES.map((line) => (
            <li key={line} className="agent-boundaries__item flex gap-2 text-sm">
              <span aria-hidden="true" className="mt-1 size-1.5 shrink-0 rounded-full bg-danger" />
              <span>{line}</span>
            </li>
          ))}
        </ul>
        <p className="agent-abilities__source mt-3 text-xs text-ink-3">
          出处：ADR-003（工具层只给固定能力）、ADR-028（Bot 权限模式与直接执行）、
          ADR-010（不演出安全感：只说做到的事）。
        </p>
      </CardContent>
    </Card>
  )
}

function DataFlowSection() {
  return (
    <Card className="agent-abilities__sheet agent-abilities__sheet--data gap-0 py-0">
      <CardHeader className="border-b border-border py-3">
        <CardTitle>文件内容会发给模型服务</CardTitle>
        <CardDescription>ADR-016 决策九：这是拒绝清单，不是白名单，挡不全。</CardDescription>
      </CardHeader>
      <CardContent className="agent-abilities__data p-3 text-sm text-ink-2">
        <p>Bot 读到的文件内容会发给你配置的模型服务。</p>
        <p className="mt-2 text-ink-3">
          凭据类文件（私钥、/etc/shadow、.env、docker config 等）会被拒绝读取，但应用自己的配置里
          仍可能有口令。降低风险，不消除风险。
        </p>
      </CardContent>
    </Card>
  )
}

function BudgetSection() {
  const query = useAbilitiesSettings()
  const items = Array.isArray(query.data?.items) ? query.data?.items : []
  const budget = budgetOf(items)

  return (
    <Card className="agent-abilities__sheet agent-abilities__sheet--budget gap-0 py-0">
      <CardHeader className="border-b border-border py-3">
        <CardTitle>它的预算</CardTitle>
        <CardDescription>数字直接来自设置（/settings 的 Bot 分组），不是前端缺省。</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-3">
        {query.isError ? <QueryError error={query.error} onRetry={() => void query.refetch()} /> : null}
        {query.isPending ? <p className="text-sm text-ink-3">正在读取设置…</p> : null}
        {query.data ? (
          <>
            <div className="agent-abilities__budget flex flex-wrap items-center gap-x-6 gap-y-2" data-budget="1">
              <span className="agent-abilities__budget-item">
                最多 <b className="num">{budget.steps}</b> 步
              </span>
              <span className="agent-abilities__budget-item">
                单结果 <b className="num">{budget.chars}</b> 字符
              </span>
              <span className="agent-abilities__budget-item">
                历史 <b className="num">{budget.history}</b> 条
              </span>
              <span className="agent-abilities__budget-item">
                对话记录保留 <b className="num">{budget.retention}</b> 天
              </span>
            </div>
            <p className="agent-abilities__hint text-xs text-ink-3">
              这里只是把设置里的数读出来。改动在下一次对话生效：正在进行的对话不会重启；
              下一轮请求才用新值。
            </p>
          </>
        ) : null}
      </CardContent>
    </Card>
  )
}

function ModelSection({ bot }: { bot: Bot | undefined }) {
  const query = useAbilitiesProviders()
  const rows = Array.isArray(query.data?.items) ? query.data.items as ProviderRow[] : []
  const fixedId = bot?.provider_id
  const provider = fixedId
    ? rows.find((row) => row && row.id === fixedId)
    : currentProvider(rows)
  const support = provider ? toolsSupport(provider.supports_tools) : null

  return (
    <Card className="agent-abilities__sheet agent-abilities__sheet--model gap-0 py-0">
      <CardHeader className="border-b border-border py-3">
        <CardTitle>Bot 模型选择</CardTitle>
        <CardDescription>{bot?.provider_id ? 'Bot 已固定模型；对话请求不会覆盖它。' : 'Bot 跟随全局默认；未固定时可在对话中临时选择模型。'}</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-2 p-3">
        {query.isError ? <QueryError error={query.error} onRetry={() => void query.refetch()} /> : null}
        {query.isPending ? <p className="text-sm text-ink-3">正在读取模型列表…</p> : null}
        {query.data ? (
          provider && support ? (
            <div className="agent-abilities__model flex flex-col gap-1.5">
              <div className="agent-abilities__model-row flex items-center gap-3">
                <span className="agent-abilities__model-label w-20 text-xs text-ink-3">provider</span>
                <b className="agent-abilities__model-name">{provider.name || provider.id}</b>
              </div>
              <div className="agent-abilities__model-row flex items-center gap-3">
                <span className="agent-abilities__model-label w-20 text-xs text-ink-3">协议</span>
                <span className="mono text-sm">{protocolLabel(provider.protocol)}</span>
              </div>
              <div className="agent-abilities__model-row flex items-center gap-3">
                <span className="agent-abilities__model-label w-20 text-xs text-ink-3">模型</span>
                <span className="mono text-sm">{provider.model || '—'}</span>
              </div>
              <div className="agent-abilities__model-row flex items-center gap-3">
                <span className="agent-abilities__model-label w-20 text-xs text-ink-3">工具调用</span>
                <Badge variant={support.tone} className="agent-abilities__support">{support.label}</Badge>
              </div>
              {support.note ? <p className="agent-abilities__hint text-xs text-ink-3">{support.note}</p> : null}
            </div>
          ) : (
            <div className="agent-abilities__model agent-abilities__model--missing flex flex-col items-start gap-2">
              <p>{fixedId ? 'Bot 固定的模型不可用；请检查固定选择或模型配置。' : '还没有标记为默认的模型。Bot 没有可用模型时不会回答。'}</p>
              <Button size="sm" variant="outline" asChild>
                <a href={cleanHref('/bot?tab=settings')}>去配置模型</a>
              </Button>
            </div>
          )
        ) : null}
      </CardContent>
    </Card>
  )
}

function BotPolicySection({ bot }: { bot: Bot | undefined }) {
  if (!bot) return null
  return (
    <Card className="agent-abilities__sheet agent-abilities__sheet--bot gap-0 py-0">
      <CardHeader className="border-b border-border py-3">
        <CardTitle>Bot 的能力上限</CardTitle>
        <CardDescription>{bot.name} 的上限会与对话权限求交。最终能否执行仍由后端决定；隐藏按钮不是安全边界。</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-3 text-sm">
        <div className="flex flex-wrap gap-2">
          <Badge variant={bot.capabilities.propose ? 'ok' : 'neutral'}>提案：{bot.capabilities.propose ? '允许' : '关闭'}</Badge>
          <Badge variant={bot.capabilities.execute_low_risk ? 'warn' : 'neutral'}>低风险执行：{bot.capabilities.execute_low_risk ? '允许' : '关闭'}</Badge>
          <Badge variant={bot.capabilities.execute_dangerous ? 'danger' : 'neutral'}>危险执行：{bot.capabilities.execute_dangerous ? '允许' : '关闭'}</Badge>
        </div>
        <dl className="grid gap-2 sm:grid-cols-3">
          {([
            ['最大步数', bot.limits.max_steps],
            ['历史消息数', bot.limits.max_history_messages],
            ['工具结果字符数', bot.limits.max_tool_result_chars],
          ] as const).map(([label, value]) => (
            <div key={label} className="rounded-lg border border-border p-2">
              <dt className="text-xs text-ink-3">{label}</dt>
              <dd className="num mt-1">{value == null ? '跟随全局' : value}</dd>
            </div>
          ))}
        </dl>
        <p className="agent-abilities__hint text-xs text-ink-3">
          这里展示的是 Bot 配置上限与全局预算；下一轮对话的实际能力取请求模式与 Bot 上限的交集，并由后端强制执行。
        </p>
      </CardContent>
    </Card>
  )
}

export function AgentAbilities() {
  const state = useAgentState()
  const bot = state.bots.items.find((item) => item.id === state.bots.currentBotId)
  return (
    <div className="page-agent-abilities grid gap-3 xl:grid-cols-2">
      <div className="flex min-w-0 flex-col gap-3">
        <BotPolicySection bot={bot} />
        <ToolsSection />
        <BoundariesSection />
      </div>
      <div className="flex min-w-0 flex-col gap-3">
        <DataFlowSection />
        <BudgetSection />
        <ModelSection bot={bot} />
      </div>
    </div>
  )
}

/* 供测试逐字对照。 */
export { firstSentence }