/* WAF 拦截日志：规则 / IP / 状态筛选、UA 截断、一键封禁、刷新与 15 秒
 * 可见轮询、空态。接口上限与 v1 一致：行数取 200、500、1000，最多尾读 2000 行。 */

import { useId, useState } from 'react'
import { Loader2Icon, RefreshCwIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { DataTable, type DataColumn } from '@/components/data-table'
import {
  WAF_LOG_LINE_OPTIONS,
  WAF_LOG_NOTE,
  WAF_LOG_STATUS_NOTE,
  WAF_LOG_STATUS_OPTIONS,
  defaultWafLogFilters,
  truncateUa,
  useWafLogs,
  wafLogEmptyText,
  wafLogRuleOptions,
  wafLogStatusMatch,
  wafRuleLabel,
  type WafLogFilters,
  type WafLogItem,
  type WafSettings,
  type WafStatusResponse,
} from '@/lib/waf'

interface Props {
  status: WafStatusResponse
  settings: WafSettings | undefined
  active: boolean
  busy: string | null
  onBan: (ip: string) => Promise<boolean>
}

export function WafLogsTab({ status, settings, active, busy, onBan }: Props) {
  const ruleId = useId()
  const ipId = useId()
  const statusId = useId()
  const linesId = useId()
  const [filters, setFilters] = useState<WafLogFilters>(() => defaultWafLogFilters())
  const [ipDraft, setIpDraft] = useState('')
  const query = useWafLogs(filters, active)

  const allItems = query.data && Array.isArray(query.data.items) ? query.data.items : []
  const items = filters.status
    ? allItems.filter((item) => wafLogStatusMatch(item.status, filters.status))
    : allItems
  const truncated = Boolean(query.data && query.data.truncated)
  const loaded = query.data !== undefined
  const emptyText = query.isLoading && !query.data ? '正在读取拦截日志…' : wafLogEmptyText(status)

  function applyIp() {
    setFilters((current) => ({ ...current, ip: ipDraft.trim() }))
  }

  const columns: Array<DataColumn<WafLogItem>> = [
    {
      key: 'at',
      title: '时间',
      mono: true,
      truncate: 'short',
      titleValue: (row) => (row.at == null ? undefined : String(row.at)),
      render: (row) => <span className="mono">{row.at || '—'}</span>,
    },
    {
      key: 'ip',
      title: 'IP',
      mono: true,
      truncate: 'id',
      render: (row) => <span className="mono">{row.ip || '—'}</span>,
    },
    {
      key: 'host',
      title: 'Host',
      truncate: 'id',
      titleValue: (row) => (row.host == null ? undefined : String(row.host)),
      render: (row) => <span>{row.host || '—'}</span>,
    },
    {
      key: 'request',
      title: '请求',
      mono: true,
      truncate: 'long',
      flex: 40,
      titleValue: (row) => (row.request == null ? undefined : String(row.request)),
      render: (row) => <span className="mono">{row.request || '—'}</span>,
    },
    {
      key: 'rule',
      title: '规则',
      truncate: 'mid',
      titleValue: (row) => (row.rule == null ? undefined : String(row.rule)),
      render: (row) => <span>{wafRuleLabel(row.rule)}</span>,
    },
    {
      key: 'ua',
      title: 'UA',
      truncate: 'short',
      titleValue: (row) => (row.user_agent == null ? undefined : String(row.user_agent)),
      render: (row) => {
        const full = row.user_agent == null ? '' : String(row.user_agent)
        return full
          ? <span className="text-ink-2" title={full}>{truncateUa(full)}</span>
          : <span className="text-ink-3">—</span>
      },
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[88px] text-right',
      render: (row) => {
        const ip = String(row.ip || '')
        const own = busy === 'ban:' + ip
        return (
          <Button
            size="sm"
            variant="ghost"
            disabled={!ip || (busy !== null && !own)}
            title={!ip ? '这一行没有 IP' : undefined}
            onClick={() => void onBan(ip)}
          >
            {own ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
            {own ? '封禁中…' : '封禁'}
          </Button>
        )
      },
    },
  ]

  return (
    <div className="flex flex-col gap-3">
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>
            拦截日志{' '}
            <span className="text-xs font-normal text-ink-3">
              {loaded ? allItems.length + ' 条' + (truncated ? '（已截断）' : '') : '尾读最近 2000 行'}
            </span>
          </CardTitle>
          <CardAction>
            <Button
              size="sm"
              variant="outline"
              disabled={query.isFetching || busy !== null}
              onClick={() => void query.refetch()}
            >
              <RefreshCwIcon data-icon="inline-start" className={query.isFetching ? 'animate-spin' : undefined} />
              {query.isFetching && query.data ? '刷新中…' : '刷新'}
            </Button>
          </CardAction>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <Field>
              <FieldLabel htmlFor={ruleId}>规则</FieldLabel>
              <NativeSelect
                id={ruleId}
                name="waf-log-rule"
                className="w-full max-[959px]:h-10"
                value={filters.rule}
                onChange={(event) => setFilters((current) => ({ ...current, rule: event.target.value }))}
              >
                {wafLogRuleOptions(settings).map((option) => (
                  <option key={option.value || 'all'} value={option.value}>{option.label}</option>
                ))}
              </NativeSelect>
            </Field>
            <Field>
              <FieldLabel htmlFor={ipId}>IP</FieldLabel>
              <Input
                id={ipId}
                name="waf-log-ip"
                className="mono"
                autoComplete="off"
                placeholder="203.0.113.9"
                value={ipDraft}
                onChange={(event) => setIpDraft(event.target.value)}
                onBlur={applyIp}
                onKeyDown={(event) => {
                  if (event.key === 'Enter') {
                    event.preventDefault()
                    applyIp()
                  }
                }}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor={statusId}>状态</FieldLabel>
              <NativeSelect
                id={statusId}
                name="waf-log-status"
                className="w-full max-[959px]:h-10"
                value={filters.status}
                onChange={(event) => setFilters((current) => ({ ...current, status: event.target.value }))}
              >
                {WAF_LOG_STATUS_OPTIONS.map((option) => (
                  <option key={option.value || 'all'} value={option.value}>{option.label}</option>
                ))}
              </NativeSelect>
            </Field>
            <Field>
              <FieldLabel htmlFor={linesId}>行数</FieldLabel>
              <NativeSelect
                id={linesId}
                name="waf-log-lines"
                className="w-full max-[959px]:h-10"
                value={filters.lines}
                onChange={(event) => setFilters((current) => ({ ...current, lines: event.target.value }))}
              >
                {WAF_LOG_LINE_OPTIONS.map((option) => (
                  <option key={option.value} value={option.value}>{option.label}</option>
                ))}
              </NativeSelect>
            </Field>
          </div>
          <p className="text-xs text-ink-3">{WAF_LOG_STATUS_NOTE}</p>

          <DataTable
            className="waf-logs__table"
            columns={columns}
            rows={items}
            rowKey={(row, index) => [row.at, row.ip, row.request, index].join('|')}
            minWidth={820}
            caption="WAF 拦截日志"
            empty={emptyText}
            refreshing={query.isFetching && Boolean(query.data)}
          />
          {filters.status ? (
            <p className="text-xs text-ink-3">
              状态筛选 <span className="mono">{filters.status}</span>：命中 {items.length} 条（在当前读到的行内过滤）。
            </p>
          ) : null}
        </CardContent>
      </Card>
      <p className="text-xs text-ink-3">{WAF_LOG_NOTE}</p>
    </div>
  )
}