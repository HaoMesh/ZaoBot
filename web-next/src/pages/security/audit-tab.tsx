/* 体检页签（F-06a）：内容整体从 v1 security/index.js 的 AuditTab 搬来。
 *
 * 文案逻辑零改动：
 * - 计数带四个等级都显示（0 也显示），数字原样来自后端 counts，不从 findings 反推；
 * - 每条 finding 的等级 / 标题 / 细节 / 处置 / 依据与后端顺序一致；
 * - 无发现时显示「没有发现高危或中危问题。」；
 * - 事实区（SSH、监听端口、防火墙、面板自身）进入抽屉，缺失配置显示破折号并在
 *   title 里说明，配置缺失但生效有值时标「默认」；
 * - 页面只陈述计数与逐条事实，不引入任何量化等级。
 *
 * 重新扫描失败时保留旧报告，并在顶部显示 warn Banner。 */

import { useState } from 'react'
import { AlertTriangleIcon, FileSearchIcon, RefreshCwIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Skeleton } from '@/components/ui/skeleton'
import { cn } from '@/lib/utils'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { KeyValue, type KeyValueItem } from '@/components/key-value'
import { SheetDrawer } from '@/components/sheet-drawer'
import { StatusLamp } from '@/components/status-lamp'
import { relTime, dateTime } from '@/lib/sites'
import {
  DEFAULT_TAG_TITLE,
  LEVELS,
  MISSING_CONF_TITLE,
  countOf,
  displayValue,
  errorHint,
  errorMessage,
  normalizeSeverity,
  panelItems,
  severityInfo,
  sshRows,
  type FactFirewall,
  type ZaoBotFacts,
  type PortFact,
  type SecurityFacts,
  type SecurityReport,
  type SshFacts,
  type SshRow,
} from '@/lib/security'

const SECURITY_NOTE = '只列真的降低攻击难度的项。改 SSH 端口、隐藏版本号这类「看起来专业」的建议不在这里——它们挡不住有备而来的攻击者。'
const CLEAN_BODY = 'SSH、监听端口、防火墙、面板自身都查过了，没有需要动手的项。下面的事实区仍然值得看一眼——它是上面这个结论的依据，不是装饰。'

const BORDER: Record<string, string> = {
  danger: 'border-l-danger',
  warn: 'border-l-warn',
  muted: 'border-l-border',
}

/* ---------- 计数带 ---------- */

function CountStrip({ counts }: { counts: Record<string, unknown> | undefined }) {
  return (
    <div
      role="list"
      aria-label="发现计数"
      className="flex flex-wrap items-center gap-x-8 gap-y-2 rounded-lg border bg-card px-4 py-3"
    >
      {LEVELS.map((level) => {
        const value = countOf(counts, level.key)
        const zero = Number(value) === 0
        return (
          <div
            key={level.key}
            role="listitem"
            className={zero ? 'flex items-center gap-2 text-ink-3' : 'flex items-center gap-2'}
          >
            <StatusLamp
              tone={zero ? 'off' : level.lamp}
              label={level.label}
              className={zero ? 'opacity-50' : undefined}
            />
            <span className="num text-base font-medium">{value}</span>
          </div>
        )
      })}
    </div>
  )
}

/* ---------- 发现 ---------- */

function FindingPanel({ finding }: { finding: NonNullable<SecurityReport['findings']>[number] }) {
  const severity = normalizeSeverity(finding && finding.severity)
  const info = severityInfo(severity)
  const evidence = finding && Array.isArray(finding.evidence) ? finding.evidence : []

  return (
    <Card className={cn('gap-0 rounded-lg border-l-4 py-0', BORDER[info.tone])}>
      <div className="flex flex-col gap-2 p-4">
        <div className="flex flex-wrap items-center gap-2">
          <StatusLamp tone={info.lamp} />
          <span className="min-w-0 font-medium">{finding && finding.title != null ? finding.title : ''}</span>
          <Badge variant={info.tone}>{info.label}</Badge>
        </div>
        {finding && finding.detail ? (
          <p className="text-sm whitespace-pre-wrap text-ink-2">{finding.detail}</p>
        ) : null}
        {finding && finding.advice ? (
          <div className="rounded-md bg-muted/60 p-2.5">
            <h3 className="text-xs font-medium text-ink-3">处置</h3>
            <p className="mt-1 text-sm whitespace-pre-wrap text-ink-2">{finding.advice}</p>
          </div>
        ) : null}
        <Collapsible className="text-sm">
          <CollapsibleTrigger className="cursor-pointer text-left text-ink-3 select-none">依据（{evidence.length} 行）</CollapsibleTrigger>
          <CollapsibleContent forceMount>
            <pre className="mono mt-2 max-h-[240px] overflow-auto rounded-md border bg-muted/40 p-2 text-xs whitespace-pre-wrap">
              {evidence.map(String).join('\n')}
            </pre>
          </CollapsibleContent>
        </Collapsible>
      </div>
    </Card>
  )
}

function CleanPanel() {
  return (
    <Card className="gap-0 py-0">
      <div className="flex flex-col gap-2 p-4">
        <h2 className="font-medium">没有发现高危或中危问题。</h2>
        <p className="text-sm text-ink-2">{CLEAN_BODY}</p>
      </div>
    </Card>
  )
}

function FindingsSection({ findings }: { findings: SecurityReport['findings'] }) {
  const list = Array.isArray(findings) ? findings : []
  if (!list.length) return <CleanPanel />
  /* 后端已按严重程度排好；这里原样按返回顺序画，不重新排序。 */
  return (
    <div className="flex flex-col gap-3">
      {list.map((finding, index) => (
        <FindingPanel key={(finding && finding.id) || 'finding-' + index} finding={finding} />
      ))}
    </div>
  )
}

/* ---------- 事实 · SSH ---------- */

function SshFact({ ssh }: { ssh: SshFacts | undefined }) {
  const rows = sshRows(ssh)
  const columns: Array<DataColumn<SshRow>> = [
    {
      key: 'item',
      title: '项',
      mono: true,
      truncate: 'id',
      render: (row) => <span className="mono">{row.item}</span>,
    },
    {
      key: 'config',
      title: '配置',
      truncate: 'long',
      titleValue: (row) => (row.sources ? row.title || undefined : row.missing ? MISSING_CONF_TITLE : row.title || undefined),
      render: (row) => {
        if (row.sources) {
          return (
            <span className="text-ink-2" title={row.title || undefined}>
              {displayValue(row.configText)}
            </span>
          )
        }
        if (row.missing) {
          return (
            <span className="mono" title={MISSING_CONF_TITLE}>
              —
            </span>
          )
        }
        return <span className="mono">{row.config}</span>
      },
    },
    {
      key: 'effective',
      title: '生效',
      truncate: 'mid',
      titleValue: (row) => row.title || undefined,
      render: (row) => {
        if (row.sources) return null
        if (row.live === null || row.live === undefined || row.live === '') {
          return <span className="mono">—</span>
        }
        return (
          <span className="inline-flex min-w-0 items-center gap-1.5">
            <span className="mono">{row.live}</span>
            {row.missing ? (
              <Badge variant="neutral" title={DEFAULT_TAG_TITLE}>
                默认
              </Badge>
            ) : null}
          </span>
        )
      },
    },
  ]

  return (
    <section className="flex flex-col gap-2">
      <h3 className="text-sm font-medium">SSH</h3>
      <DataTable
        columns={columns}
        rows={rows}
        rowKey={(row) => row.key}
        caption="SSH 配置与生效值"
        minWidth={480}
      />
    </section>
  )
}

/* ---------- 事实 · 监听端口 ---------- */

function PortsFact({ ports }: { ports: PortFact[] | undefined }) {
  const list = Array.isArray(ports) ? ports : []
  const columns: Array<DataColumn<PortFact>> = [
    {
      key: 'port',
      title: '端口',
      num: true,
      mono: true,
      className: 'w-[72px]',
      render: (port) => displayValue(port && port.port),
    },
    {
      key: 'address',
      title: '地址',
      mono: true,
      truncate: 'long',
      titleValue: (port) => displayValue(port && (port.addr || port.local)),
      render: (port) => displayValue(port && (port.addr || port.local)),
    },
    {
      key: 'process',
      title: '进程',
      mono: true,
      truncate: 'mid',
      titleValue: (port) => displayValue(port && port.process),
      render: (port) => displayValue(port && port.process),
    },
    {
      key: 'exposed',
      title: '暴露',
      render: (port) => (port && port.exposed
        ? <StatusLamp tone="danger" label="暴露" />
        : <span className="text-ink-3">仅该地址</span>),
    },
  ]

  return (
    <section className="flex flex-col gap-2">
      <h3 className="text-sm font-medium">监听端口</h3>
      <DataTable
        columns={columns}
        rows={list}
        rowKey={(port, index) => (port && port.local) || 'port-' + index}
        caption="监听端口"
        empty="没有读到监听端口。非 root 运行时常常连进程名都拿不到。"
      />
    </section>
  )
}

/* ---------- 事实 · 防火墙 ---------- */

function FirewallFact({ firewall }: { firewall: FactFirewall | undefined }) {
  const facts = firewall || {}
  const enabled = facts.enabled === true
  /* summary 已经是人话，还带着「装了但策略是 ACCEPT」这类细节；能原样用就原样用。 */
  const summary = facts.summary || (enabled ? '检测到防火墙' : '未检测到防火墙')
  const kind = facts.kind && facts.kind !== 'none' ? facts.kind : null

  return (
    <section className="flex flex-col gap-2">
      <h3 className="text-sm font-medium">防火墙</h3>
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <StatusLamp tone={enabled ? 'ok' : 'off'} label={enabled ? '已启用' : '未启用'} />
        <span className="text-ink-2">{summary}</span>
        {kind ? <Badge variant="neutral" className="mono">{kind}</Badge> : null}
      </div>
    </section>
  )
}

/* ---------- 事实 · 面板自身 ---------- */

function ZaoBotFact({ zaobot }: { zaobot: ZaoBotFacts | undefined }) {
  const items: KeyValueItem[] = panelItems(zaobot).map((item) => ({
    k: item.k,
    v: item.v,
    mono: item.mono,
  }))
  return (
    <section className="flex flex-col gap-2">
      <h3 className="text-sm font-medium">面板自身</h3>
      <KeyValue items={items} />
    </section>
  )
}

function FactsDrawer({
  open,
  onOpenChange,
  facts,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  facts: SecurityFacts | undefined
}) {
  const value = facts || {}
  return (
    <SheetDrawer
      open={open}
      onOpenChange={onOpenChange}
      title="事实"
      meta="判断依据"
      widthClass="w-[720px] data-[side=right]:w-[720px]"
    >
      <div className="flex flex-col gap-6">
        <SshFact ssh={value.ssh} />
        <PortsFact ports={value.ports} />
        <FirewallFact firewall={value.firewall} />
        <ZaoBotFact zaobot={value.zaobot} />
      </div>
    </SheetDrawer>
  )
}

/* ---------- 报告 ---------- */

function ScanTime({ ts }: { ts: number | string | null | undefined }) {
  const seconds = Number(ts)
  if (!Number.isFinite(seconds)) return null
  const absolute = dateTime(seconds)
  return (
    <span className="text-sm text-ink-3">
      扫描于{' '}
      <time dateTime={new Date(seconds * 1e3).toISOString()} title={absolute}>
        {relTime(seconds)}
      </time>
    </span>
  )
}

function Report({
  report,
  rescanError,
  onRetry,
}: {
  report: SecurityReport
  rescanError: unknown
  onRetry: () => void
}) {
  const [factsOpen, setFactsOpen] = useState(false)
  const hint = errorHint(rescanError)

  return (
    <div className="flex flex-col gap-4">
      {rescanError ? (
        <Alert variant="warning">
          <AlertTriangleIcon />
          <AlertTitle>{errorMessage(rescanError)}</AlertTitle>
          <AlertDescription>
            {hint ? <span className="block">{hint}</span> : null}
            <span className="block">扫描失败时保留上一次的报告。</span>
          </AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={onRetry}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      <CountStrip counts={report.counts} />
      <p className="text-sm text-ink-2">{SECURITY_NOTE}</p>
      <FindingsSection findings={report.findings} />

      <div>
        <Button variant="outline" size="sm" onClick={() => setFactsOpen(true)}>
          <FileSearchIcon data-icon="inline-start" />
          事实…
        </Button>
      </div>

      <FactsDrawer open={factsOpen} onOpenChange={setFactsOpen} facts={report.facts} />
    </div>
  )
}

/* ---------- 页签主体 ---------- */

export interface AuditTabProps {
  report: SecurityReport | undefined
  loading: boolean
  error: unknown
  rescanError: unknown
  rescanning: boolean
  onRescan: () => void
  onRetryLoad: () => void
}

function ScanSkeleton() {
  return (
    <Card className="gap-0 py-0">
      <div className="flex flex-col gap-3 p-4">
        <Skeleton className="h-10 w-full" />
        <Skeleton className="h-[120px] w-full" />
        <Skeleton className="h-[120px] w-full" />
      </div>
    </Card>
  )
}

export function AuditTab({
  report,
  loading,
  error,
  rescanError,
  rescanning,
  onRescan,
  onRetryLoad,
}: AuditTabProps) {
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        {report ? <ScanTime ts={report.scanned_at} /> : <span />}
        <Button size="sm" disabled={rescanning} onClick={onRescan}>
          <RefreshCwIcon data-icon="inline-start" className={rescanning ? 'animate-spin' : undefined} />
          {rescanning ? '扫描中…' : '重新扫描'}
        </Button>
      </div>

      {report ? (
        <Report report={report} rescanError={rescanError} onRetry={onRescan} />
      ) : loading ? (
        <ScanSkeleton />
      ) : error ? (
        <Alert variant="destructive">
          <AlertTitle>{errorMessage(error)}</AlertTitle>
          <AlertDescription>
            {errorHint(error) ? <span className="block">{errorHint(error)}</span> : null}
            <span className="block">重新扫描一次，或查看面板日志。</span>
          </AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={onRetryLoad}>重试</Button>
          </AlertAction>
        </Alert>
      ) : (
        <EmptyState
          icon={FileSearchIcon}
          title="没有读到安全报告。"
          body="重新扫描一次，或查看面板日志。"
          action={
            <Button size="sm" variant="outline" onClick={onRetryLoad}>
              <RefreshCwIcon data-icon="inline-start" />
              重新扫描
            </Button>
          }
        />
      )}
    </div>
  )
}