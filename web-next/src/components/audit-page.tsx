/* 审计日志页（M20-02）：筛选、分页与 CSV 导出。
 *
 * 数据层在 `lib/audit.ts`，这里只摆界面：
 * - 时间范围（1 小时 / 24 小时 / 7 天 / 30 天 / 自定义日期）；
 * - 动作下拉来自 `/audit/actions`，标签走 `lib/audit-labels.ts`，未知动作原样；
 * - 用户是字面子串匹配，点「查询」才提交（翻页沿用同一组条件）；
 * - 详情单行截断，点击展开为纯文本（React 文本节点，不做 HTML 注入）；
 * - 导出用 fetch 拿 blob，读到 `X-Truncated` 时在页面上提示；
 * - 保留期从设置 `audit.retention_days` 读，设置没返回这一项就不显示；
 * - 版式：≥960 是时间 / 用户 / 来源 / 动作 / 详情表格；<960 同一份 DOM
 *   收成卡片（首行时间 + 动作徽标，下面用户、来源、详情），不再用 720px
 *   最小宽度横向滚动，长来源与详情 break-all。
 */

import { useEffect, useState } from 'react'
import type { FormEvent } from 'react'
import { FileDownIcon, RefreshCwIcon, SearchIcon, ScrollTextIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { PageHeader } from '@/components/page-header'
import { errorText } from '@/components/resource-view'
import {
  AUDIT_EMPTY_TEXT,
  AUDIT_PAGE_SIZE,
  AUDIT_RANGES,
  AUDIT_TRUNCATED_TEXT,
  auditFooterText,
  auditPageCount,
  auditRangeBounds,
  auditRetentionText,
  downloadAuditCsv,
  normalizeAuditRange,
  useAuditActions,
  useAuditList,
  type AuditItem,
  type AuditRangeId,
} from '@/lib/audit'
import { actionInfo } from '@/lib/audit-labels'
import { useSettings } from '@/lib/settings'
import { dateTime } from '@/lib/sites'
import { cn } from '@/lib/utils'

interface DraftFilters {
  range: AuditRangeId
  action: string
  username: string
  customSince: string
  customUntil: string
}

interface AppliedFilters {
  range: AuditRangeId
  action: string
  username: string
  since?: number
  until?: number
}

function initialDraft(): DraftFilters {
  return { range: '24h', action: '', username: '', customSince: '', customUntil: '' }
}

function initialApplied(): AppliedFilters {
  const now = Math.floor(Date.now() / 1000)
  return { range: '24h', action: '', username: '', ...auditRangeBounds('24h', now) }
}

function badgeVariant(tone: ReturnType<typeof actionInfo>['tone']) {
  return tone === 'bad' ? 'danger' : tone
}

function auditKey(item: AuditItem): string {
  return item.id != null
    ? `a-${item.id}`
    : `${item.ts}|${item.action}|${item.detail ?? ''}`
}

function auditRowKey(item: AuditItem, index: number): string {
  return `${auditKey(item)}|${index}`
}

function AuditSkeleton() {
  return (
    <div className="flex flex-col gap-3 p-4" role="status" aria-label="正在读取审计日志">
      <Skeleton className="h-5 w-40" />
      <Skeleton className="h-9 w-full" />
      <Skeleton className="h-9 w-full" />
      <Skeleton className="h-9 w-full" />
    </div>
  )
}

/* 工具行里的字段：宽屏等宽一排，窄屏整列铺开，避免把日期和下拉挤成一团。 */
const FILTER_FIELD =
  'flex min-w-0 flex-col gap-1 text-xs text-ink-3 min-[640px]:w-[142px] min-[640px]:flex-none'
const FILTER_FIELD_GROW =
  'flex min-w-0 flex-col gap-1 text-xs text-ink-3 min-[640px]:min-w-[180px] min-[640px]:flex-1'

/* <960 卡片版式：表格转 block、隐藏表头、tbody 竖排，每行是两列网格。
 * 时间在左、动作徽标在右占第一行，用户 / 来源 / 详情各占一整行；
 * 单元格去掉表格边框与固定宽度，长文本在卡片内换行，不产生横向溢出。 */
const CARD_TABLE =
  'max-[959px]:block max-[959px]:p-3 max-[959px]:[&_thead]:hidden ' +
  'max-[959px]:[&_tbody]:flex max-[959px]:[&_tbody]:flex-col max-[959px]:[&_tbody]:gap-2.5 ' +
  'max-[959px]:[&_tbody_tr:last-child]:border'
const CARD_ROW =
  'min-w-0 max-[959px]:grid max-[959px]:h-auto max-[959px]:grid-cols-[minmax(0,1fr)_auto] max-[959px]:items-center ' +
  'max-[959px]:gap-x-3 max-[959px]:gap-y-0 max-[959px]:rounded-lg max-[959px]:border ' +
  'max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-2 max-[959px]:pb-1.5'
const CARD_CELL =
  'max-[959px]:block max-[959px]:h-auto max-[959px]:min-w-0 max-[959px]:w-auto max-[639px]:w-auto ' +
  'max-[959px]:max-w-none max-[959px]:border-0 max-[959px]:px-0 max-[959px]:py-0.5 ' +
  'max-[959px]:whitespace-normal'
const CARD_LABEL = 'shrink-0 text-xs text-ink-3 min-[960px]:hidden'
const CARD_VALUE = 'block min-w-0 truncate max-[959px]:whitespace-normal max-[959px]:break-all'
const SOURCE_VALUE = 'mono block min-w-0 truncate text-xs max-[959px]:whitespace-nowrap'

export function AuditPage({ embedded = false }: { embedded?: boolean } = {}) {
  const [draft, setDraft] = useState<DraftFilters>(initialDraft)
  const [applied, setApplied] = useState<AppliedFilters>(initialApplied)
  const [page, setPage] = useState(1)
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set())
  const [exporting, setExporting] = useState(false)
  const [exportNotice, setExportNotice] = useState<string | null>(null)
  const [exportError, setExportError] = useState<string | null>(null)

  const query = useAuditList({
    limit: AUDIT_PAGE_SIZE,
    offset: (page - 1) * AUDIT_PAGE_SIZE,
    action: applied.action || undefined,
    username: applied.username || undefined,
    since: applied.since,
    until: applied.until,
  })
  const actionsQuery = useAuditActions()
  const settings = useSettings()

  const items = Array.isArray(query.data?.items) ? query.data.items : []
  const total =
    typeof query.data?.total === 'number' && Number.isFinite(query.data.total)
      ? Math.max(0, query.data.total)
      : 0
  const pages = auditPageCount(total)
  const actions = Array.isArray(actionsQuery.data) ? actionsQuery.data : []
  const retention = auditRetentionText(settings.data)

  useEffect(() => {
    if (page > pages) setPage(pages)
  }, [page, pages])

  function applyFilters(event?: FormEvent) {
    event?.preventDefault()
    const now = Math.floor(Date.now() / 1000)
    setApplied({
      range: draft.range,
      action: draft.action,
      username: draft.username.trim(),
      ...auditRangeBounds(draft.range, now, draft.customSince, draft.customUntil),
    })
    setPage(1)
    setExpanded(new Set())
    setExportNotice(null)
    setExportError(null)
  }

  function toggleDetail(key: string) {
    setExpanded((current) => {
      const next = new Set(current)
      if (next.has(key)) next.delete(key)
      else next.add(key)
      return next
    })
  }

  async function exportCsv() {
    if (exporting) return
    setExporting(true)
    setExportNotice(null)
    setExportError(null)
    try {
      const result = await downloadAuditCsv(applied.since, applied.until)
      if (result.truncated) setExportNotice(AUDIT_TRUNCATED_TEXT)
    } catch (error) {
      setExportError(errorText(error))
    } finally {
      setExporting(false)
    }
  }

  const columns: Array<DataColumn<AuditItem>> = [
    {
      key: 'ts',
      title: '时间',
      className: cn(
        'w-[152px] max-[959px]:col-start-1 max-[959px]:row-start-1 max-[959px]:static max-[959px]:z-auto',
        CARD_CELL,
      ),
      render: (item) => (
        <span className="num whitespace-nowrap max-[959px]:block max-[959px]:min-w-0 max-[959px]:truncate">
          {dateTime(item.ts)}
        </span>
      ),
    },
    {
      key: 'username',
      title: '用户',
      className: cn(
        'w-[110px] max-[959px]:col-start-1 max-[959px]:row-start-2',
        CARD_CELL,
      ),
      render: (item) => (
        <span className="flex min-w-0 items-baseline gap-2">
          <span className={CARD_LABEL}>用户</span>
          <span className={CARD_VALUE} title={item.username || undefined}>
            {item.username || '—'}
          </span>
        </span>
      ),
    },
    {
      key: 'ip',
      title: '来源',
      className: cn(
        'w-[168px] max-[959px]:col-start-2 max-[959px]:row-start-2 max-[959px]:max-w-[55%] max-[959px]:justify-self-end max-[959px]:text-right',
        CARD_CELL,
      ),
      render: (item) => (
        <span className="flex min-w-0 items-baseline gap-2">
          <span className={CARD_LABEL}>来源</span>
          <span className={SOURCE_VALUE} title={item.ip || undefined}>
            {item.ip || '—'}
          </span>
        </span>
      ),
    },
    {
      key: 'action',
      title: '动作',
      className: cn(
        CARD_CELL,
        'w-[132px] max-[959px]:col-start-2 max-[959px]:row-start-1 max-[959px]:max-w-[40vw] max-[959px]:justify-self-end max-[959px]:text-right',
      ),
      render: (item) => {
        const info = actionInfo(item.action)
        return (
          <Badge
            variant={badgeVariant(info.tone)}
            className="max-[959px]:max-w-full"
            title={info.label}
          >
            {info.label}
          </Badge>
        )
      },
    },
    {
      key: 'detail',
      title: '详情',
      className: cn(
        'whitespace-normal max-[959px]:col-span-2 max-[959px]:row-start-3',
        CARD_CELL,
      ),
      render: (item) => {
        const text = item.detail || ''
        if (!text) return <span className="text-ink-3">—</span>
        const key = auditKey(item)
        const open = expanded.has(key)
        return (
          <span className="flex min-w-0 items-baseline gap-2">
            <span className={CARD_LABEL}>详情</span>
            <button
              type="button"
              aria-expanded={open}
              aria-label={(open ? '收起' : '展开') + '详情'}
              data-expanded={open ? 'true' : 'false'}
              title={open ? undefined : text}
              className={cn(
                'block min-w-0 flex-1 max-w-[min(56ch,52vw)] truncate text-left text-sm text-ink-2 max-[959px]:text-xs',
                'hover:text-ink focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary',
                'max-[959px]:max-w-full max-[959px]:break-all',
                !open && 'max-[959px]:whitespace-normal max-[959px]:line-clamp-1',
                open && 'max-w-full whitespace-pre-wrap break-words max-[959px]:break-all',
              )}
              onClick={() => toggleDetail(key)}
            >
              {text}
            </button>
          </span>
        )
      },
    },
  ]

  const headerActions = (
    <>
      <Button
        variant="outline"
        size="sm"
        disabled={query.isFetching}
        onClick={() => void query.refetch()}
      >
        <RefreshCwIcon
          data-icon="inline-start"
          className={query.isFetching ? 'animate-spin' : undefined}
        />
        刷新
      </Button>
      <Button variant="outline" size="sm" disabled={exporting} onClick={() => void exportCsv()}>
        <FileDownIcon data-icon="inline-start" />
        {exporting ? '导出中…' : '导出 CSV'}
      </Button>
    </>
  )

  return (
    <div className="flex min-w-0 flex-col gap-4">
      {embedded ? (
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
          <div className="min-w-0">
            <p className="text-sm font-medium">操作日志</p>
            <p className="text-xs text-ink-3">{retention || '按时间、动作或用户筛选后导出 CSV。'}</p>
          </div>
          <div className="flex flex-wrap items-center gap-2">{headerActions}</div>
        </div>
      ) : (
        <PageHeader
          title="审计日志"
          icon={ScrollTextIcon}
          description="登录、改设置、执行剧本与文件操作都会留下记录。按时间、动作或用户筛选后导出 CSV。"
          actions={headerActions}
        />
      )}

      {!embedded && retention ? <p className="text-xs text-ink-3">{retention}</p> : null}

      {exportNotice ? (
        <Alert variant="warning">
          <AlertTitle>{exportNotice}</AlertTitle>
          <AlertDescription>缩小时间范围可以导出完整的区间。</AlertDescription>
        </Alert>
      ) : null}
      {exportError ? (
        <Alert variant="destructive">
          <AlertTitle>导出失败</AlertTitle>
          <AlertDescription>{exportError}</AlertDescription>
        </Alert>
      ) : null}

      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的结果</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
        </Alert>
      ) : null}

      <Card className="gap-0 py-0">
        <form
          className="flex flex-col gap-3 border-b p-3 min-[640px]:flex-row min-[640px]:flex-wrap min-[640px]:items-end"
          onSubmit={applyFilters}
          aria-label="审计筛选"
        >
          <label className={FILTER_FIELD}>
            时间范围
            <NativeSelect
              aria-label="时间范围"
              className="w-full max-[959px]:h-10"
              value={draft.range}
              onChange={(event) =>
                setDraft((current) => ({
                  ...current,
                  range: normalizeAuditRange(event.target.value),
                }))
              }
            >
              {AUDIT_RANGES.map((range) => (
                <option key={range.id} value={range.id}>{range.label}</option>
              ))}
            </NativeSelect>
          </label>

          {draft.range === 'custom' ? (
            <>
              <label className={FILTER_FIELD}>
                开始日期
                <Input
                  type="date"
                  aria-label="开始日期"
                  value={draft.customSince}
                  onChange={(event) =>
                    setDraft((current) => ({ ...current, customSince: event.target.value }))
                  }
                />
              </label>
              <label className={FILTER_FIELD}>
                结束日期
                <Input
                  type="date"
                  aria-label="结束日期"
                  value={draft.customUntil}
                  onChange={(event) =>
                    setDraft((current) => ({ ...current, customUntil: event.target.value }))
                  }
                />
              </label>
            </>
          ) : null}

          <label className={FILTER_FIELD}>
            动作
            <NativeSelect
              aria-label="动作"
              className="w-full max-[959px]:h-10"
              value={draft.action}
              onChange={(event) =>
                setDraft((current) => ({ ...current, action: event.target.value }))
              }
            >
              <option value="">全部动作</option>
              {actions.map((action) => (
                <option key={action} value={action}>{actionInfo(action).label}</option>
              ))}
            </NativeSelect>
          </label>

          <label className={FILTER_FIELD_GROW}>
            用户
            <Input
              aria-label="用户"
              placeholder="用户名包含…"
              value={draft.username}
              onChange={(event) =>
                setDraft((current) => ({ ...current, username: event.target.value }))
              }
            />
          </label>

          <Button type="submit" size="sm" className="max-[639px]:w-full">
            <SearchIcon data-icon="inline-start" />
            查询
          </Button>
        </form>

        {query.isPending && !query.data ? (
          <AuditSkeleton />
        ) : query.isError && !query.data ? (
          <div className="p-4">
            <Alert variant="destructive">
              <AlertTitle>读取审计日志失败</AlertTitle>
              <AlertDescription>{errorText(query.error)}</AlertDescription>
              <AlertAction>
                <Button size="sm" variant="outline" onClick={() => void query.refetch()}>
                  重试
                </Button>
              </AlertAction>
            </Alert>
          </div>
        ) : (
          <>
            <DataTable
              columns={columns}
              rows={items}
              rowKey={auditRowKey}
              rowClassName={() => CARD_ROW}
              caption="审计日志"
              empty={
                <EmptyState
                  icon={ScrollTextIcon}
                  title={AUDIT_EMPTY_TEXT}
                  body="换个时间范围，或清空动作与用户筛选后再查。"
                  className="border-0 bg-transparent whitespace-normal"
                />
              }
              className={CARD_TABLE}
              refreshing={query.isFetching && Boolean(query.data)}
            />
            <div className="flex flex-wrap items-center justify-between gap-3 border-t px-4 py-3">
              <p className="text-sm text-ink-3" aria-live="polite">
                {auditFooterText(page, total)}
              </p>
              <div className="flex items-center gap-2">
                <Button
                  size="sm"
                  variant="outline"
                  disabled={page <= 1}
                  onClick={() => setPage((current) => Math.max(1, current - 1))}
                >
                  上一页
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={page >= pages}
                  onClick={() => setPage((current) => Math.min(pages, current + 1))}
                >
                  下一页
                </Button>
              </div>
            </div>
          </>
        )}
      </Card>
    </div>
  )
}
