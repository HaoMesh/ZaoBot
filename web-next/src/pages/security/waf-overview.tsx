/* WAF 总览：状态组合、四张读数卡、趋势/分布图、Top IP、站点覆盖抽屉、
 * fail2ban 联动与固定可见的能力边界。 */

import { useState } from 'react'
import { Loader2Icon, RefreshCwIcon } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { DataTable, type DataColumn } from '@/components/data-table'
import { SheetDrawer } from '@/components/sheet-drawer'
import { StatusLamp } from '@/components/status-lamp'
import {
  WAF_INCLUDE_HINT,
  WAF_STATS_META,
  wafProtectedSites,
  wafStatCards,
  wafStatusDetail,
  wafStatusInfo,
  wafTopIps,
  wafTopPaths,
  wafUnprotectedSites,
  type WafPathHit,
  type WafStatusResponse,
  type WafStats,
} from '@/lib/waf'
import type { UseQueryResult } from '@tanstack/react-query'
import { CapabilityNote, CopyTextButton } from '@/components/security/waf-common'
import { WafDistributionChart, WafTrendChart } from './waf-charts'
import { Fail2banCard } from './waf-fail2ban'

interface OverviewProps {
  status: WafStatusResponse
  statsQuery: UseQueryResult<WafStats>
  busy: string | null
  previewBusy: boolean
  onEnable: () => void
  onDisable: () => void
  onApply: () => void
  onRefreshStats: () => void
  onBan: (ip: string) => Promise<boolean>
  onUnban: (ip: string) => Promise<boolean>
  onGoSsh: () => void
  onManageBans: () => void
}

function StatCards({ status, stats }: { status: WafStatusResponse; stats: WafStats | null | undefined }) {
  const cards = wafStatCards(status, stats)
  return (
    <div className="grid grid-cols-2 gap-3 lg:grid-cols-4" role="list" aria-label="WAF 拦截统计">
      {cards.map((card) => (
        <Card key={card.key} role="listitem" className="gap-0 py-0" data-key={card.key}>
          <CardContent className="flex flex-col gap-1 p-3">
            <span className="text-xs text-ink-3">{card.label}</span>
            <span className="num text-2xl leading-none font-medium tabular-nums">{String(card.value)}</span>
          </CardContent>
        </Card>
      ))}
    </div>
  )
}

function StatusCard({
  status,
  busy,
  onEnable,
  onDisable,
  onApply,
}: {
  status: WafStatusResponse
  busy: string | null
  onEnable: () => void
  onDisable: () => void
  onApply: () => void
}) {
  const info = wafStatusInfo(status)
  const enabled = status.enabled === true
  const locked = busy !== null
  const includeMissing = status.include_present === false

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>WAF 防火墙</CardTitle>
        <CardAction>
          <div className="flex flex-wrap items-center justify-end gap-2">
            {enabled ? (
              <Button
                variant="danger"
                size="sm"
                disabled={locked && busy !== 'disable'}
                onClick={onDisable}
              >
                {busy === 'disable' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
                {busy === 'disable' ? '停用中…' : '停用…'}
              </Button>
            ) : (
              <Button
                size="sm"
                disabled={locked && busy !== 'enable'}
                onClick={onEnable}
              >
                {busy === 'enable' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
                {busy === 'enable' ? '启用中…' : '启用…'}
              </Button>
            )}
            <Button
              variant="outline"
              size="sm"
              disabled={locked && busy !== 'apply'}
              onClick={onApply}
            >
              {busy === 'apply' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
              {busy === 'apply' ? '应用中…' : '应用配置…'}
            </Button>
          </div>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="flex min-w-0 flex-col gap-1">
            <StatusLamp tone={info.lamp} label={info.label} />
            <span className="text-sm text-ink-2">{wafStatusDetail(status)}</span>
          </div>
          <Badge variant={info.key === 'enabled' ? 'ok' : info.key === 'pending' ? 'warn' : 'muted'}>
            {info.label}
          </Badge>
        </div>
        <CapabilityNote />
        {includeMissing ? <p className="text-sm text-warn">{WAF_INCLUDE_HINT}</p> : null}
      </CardContent>
    </Card>
  )
}

function TopIpCard({
  stats,
  busy,
  onBan,
}: {
  stats: WafStats | null | undefined
  busy: string | null
  onBan: (ip: string) => Promise<boolean>
}) {
  const rows = wafTopIps(stats)
  const columns: Array<DataColumn<{ ip: string; count: number }>> = [
    {
      key: 'ip',
      title: 'IP',
      mono: true,
      render: (row) => <span className="mono">{row.ip}</span>,
    },
    { key: 'count', title: '拦截次数', num: true, render: (row) => <span className="num">{row.count}</span> },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[88px] text-right',
      render: (row) => {
        const own = busy === 'ban:' + row.ip
        return (
          <Button
            size="sm"
            variant="ghost"
            disabled={busy !== null && !own}
            onClick={() => void onBan(row.ip)}
          >
            {own ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
            {own ? '封禁中…' : '封禁'}
          </Button>
        )
      },
    },
  ]

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>
          Top IP <span className="text-xs font-normal text-ink-3">Top 10</span>
        </CardTitle>
      </CardHeader>
      <DataTable
        columns={columns}
        rows={rows}
        rowKey={(row) => row.ip}
        caption="拦截次数最多的 IP"
        empty="还没有拦截记录。"
      />
    </Card>
  )
}

function TopPathCard({ stats }: { stats: WafStats | null | undefined }) {
  const rows = wafTopPaths(stats)
  const columns: Array<DataColumn<WafPathHit>> = [
    {
      key: 'host',
      title: '站点',
      mono: true,
      truncate: 'mid',
      render: (row) => <span className="mono">{row.host}</span>,
    },
    {
      key: 'path',
      title: '路径',
      mono: true,
      truncate: 'long',
      render: (row) => <span className="mono">{row.path}</span>,
    },
    { key: 'rule', title: '规则', render: (row) => <span>{row.label}</span> },
    { key: 'count', title: '拦截次数', num: true, render: (row) => <span className="num">{row.count}</span> },
  ]

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>
          Top 路径 <span className="text-xs font-normal text-ink-3">Top 10</span>
        </CardTitle>
        <CardDescription className="text-xs text-ink-3">
          按站点 + 路径 + 命中规则聚合，路径已去掉查询串；可据此在「防护设置 → 误报豁免」里加白。
        </CardDescription>
      </CardHeader>
      <DataTable
        columns={columns}
        rows={rows}
        rowKey={(row) => row.host + '\n' + row.path + '\n' + row.rule}
        caption="拦截次数最多的路径"
        empty="还没有拦截记录。"
      />
    </Card>
  )
}

function CoverageCard({ status }: { status: WafStatusResponse }) {
  const [open, setOpen] = useState(false)
  const protectedSites = wafProtectedSites(status)
  const unprotected = wafUnprotectedSites(status)
  const nothing = protectedSites.length === 0 && unprotected.length === 0

  return (
    <>
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>站点覆盖</CardTitle>
          <CardAction>
            <Button size="sm" variant="outline" onClick={() => setOpen(true)}>站点覆盖…</Button>
          </CardAction>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 p-4">
          <div className="flex flex-wrap items-center gap-2 text-sm text-ink-2">
            <Badge variant="ok">受保护 {protectedSites.length}</Badge>
            <Badge variant={unprotected.length ? 'warn' : 'muted'}>未保护 {unprotected.length}</Badge>
            {status.include_present === false ? <span className="text-xs text-warn">include 尚未写入</span> : null}
          </div>
          {nothing ? (
            <p className="text-sm text-ink-3">没有读到站点配置（sites-available 为空）。</p>
          ) : unprotected.length ? (
            <p className="text-sm text-ink-3">
              已存在的站点不会自动获得 include；打开抽屉可复制缺失的 include 行。
            </p>
          ) : (
            <p className="text-sm text-ink-3">所有站点都已接入 WAF。</p>
          )}
        </CardContent>
      </Card>

      <SheetDrawer
        open={open}
        onOpenChange={setOpen}
        title="站点覆盖"
        description="WAF include 在站点配置中的覆盖情况"
        meta={'受保护 ' + protectedSites.length + ' / 未保护 ' + unprotected.length}
        widthClass="w-[560px] data-[side=right]:w-[560px]"
      >
        {nothing ? (
          <p className="text-sm text-ink-3">没有读到站点配置（sites-available 为空）。</p>
        ) : (
          <div className="flex flex-col gap-4">
            <section className="flex flex-col gap-2">
              <h3 className="text-sm font-medium">受保护站点</h3>
              {protectedSites.length ? (
                <div className="flex flex-wrap gap-1.5">
                  {protectedSites.map((site) => (
                    <Badge key={site} variant="neutral">{site}</Badge>
                  ))}
                </div>
              ) : (
                <p className="text-sm text-ink-3">还没有站点接入 WAF。</p>
              )}
            </section>
            <section className="flex flex-col gap-2">
              <h3 className="text-sm font-medium">未受保护</h3>
              <p className="text-xs text-ink-3">
                已存在的站点不会自动获得 include；把下面这行复制进对应 server 块后重新应用。
              </p>
              {unprotected.length ? (
                <ul className="flex flex-col gap-2" aria-label="未受保护的站点">
                  {unprotected.map((row) => (
                    <li key={row.domain} className="flex flex-col gap-1 rounded-md border p-2">
                      <span className="mono min-w-0 truncate text-sm" title={row.domain}>{row.domain}</span>
                      <span className="min-w-0 truncate text-xs text-ink-3" title={row.file || undefined}>
                        {row.file || '—'}
                      </span>
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <code className="mono min-w-0 text-xs break-all text-ink-2">{row.missing || '—'}</code>
                        {row.missing ? <CopyTextButton text={row.missing} label="复制 include 行" /> : null}
                      </div>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-sm text-ink-3">所有站点都已接入 WAF。</p>
              )}
            </section>
          </div>
        )}
      </SheetDrawer>
    </>
  )
}

export function WafOverview({
  status,
  statsQuery,
  busy,
  previewBusy,
  onEnable,
  onDisable,
  onApply,
  onRefreshStats,
  onBan,
  onUnban,
  onGoSsh,
  onManageBans,
}: OverviewProps) {
  const stats = statsQuery.data || null
  const statsLoading = statsQuery.isFetching && !stats

  return (
    <div className="flex flex-col gap-4">
      <StatusCard status={status} busy={busy} onEnable={onEnable} onDisable={onDisable} onApply={onApply} />

      <div className="flex flex-col gap-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex min-w-0 flex-wrap items-baseline gap-2">
            <h2 className="text-sm font-medium">拦截统计</h2>
            <span className="text-xs text-ink-3">{statsLoading ? '刷新中…' : WAF_STATS_META}</span>
          </div>
          <Button
            size="sm"
            variant="outline"
            disabled={previewBusy || (statsQuery.isFetching && Boolean(stats))}
            onClick={onRefreshStats}
          >
            <RefreshCwIcon data-icon="inline-start" className={statsQuery.isFetching ? 'animate-spin' : undefined} />
            {statsQuery.isFetching && stats ? '刷新中…' : '刷新统计'}
          </Button>
        </div>
        {statsQuery.error && !stats ? (
          <p role="alert" className="text-sm text-warn">
            读取统计失败：{String((statsQuery.error as { message?: unknown }).message || statsQuery.error)}
          </p>
        ) : null}
        <StatCards status={status} stats={stats} />
      </div>

      <div className="grid gap-4 lg:grid-cols-2">
        <Card className="gap-0 py-0">
          <CardHeader className="border-b p-4">
            <CardTitle>24 小时拦截趋势</CardTitle>
            <CardAction><span className="text-xs text-ink-3">每小时一根柱</span></CardAction>
          </CardHeader>
          <CardContent className="p-4">
            <WafTrendChart stats={stats} />
          </CardContent>
        </Card>
        <Card className="gap-0 py-0">
          <CardHeader className="border-b p-4">
            <CardTitle>攻击类型分布</CardTitle>
            <CardAction><span className="text-xs text-ink-3">按规则</span></CardAction>
          </CardHeader>
          <CardContent className="p-4">
            <WafDistributionChart stats={stats} />
          </CardContent>
        </Card>
      </div>

      <TopIpCard stats={stats} busy={busy} onBan={onBan} />

      <TopPathCard stats={stats} />

      <CoverageCard status={status} />

      <Fail2banCard
        status={status}
        busy={busy}
        onBan={onBan}
        onUnban={onUnban}
        onGoSsh={onGoSsh}
        onManage={onManageBans}
        compact
      />
    </div>
  )
}