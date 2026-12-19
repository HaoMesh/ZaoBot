/* 待批准（ADR-051）：外部 Bot / Plan 模式创建的剧本执行提案。
 *
 * 页面只处理服务端已有的草稿：
 * - 列表默认只看 draft，可切换 approved / rejected / expired / all；
 * - 详情弹窗展示理由、参数与预演计划/报告；
 * - 批准（danger 自动 confirm、detach 后台执行、reauth 先问当前密码）与拒绝；
 * - 不提供参数编辑或任意执行入口。
 *
 * 页面可见时每 15 秒重取一次；隐藏时停止轮询，重新可见立即补拉。 */

import { useState } from 'react'
import {
  ClipboardCheckIcon,
  InboxIcon,
  RefreshCwIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { PageHeader } from '@/components/page-header'
import { RunReportDialog } from '@/components/run-report-dialog'
import {
  DRAFT_STATUS_TABS,
  draftStatusMeta,
  draftTitle,
  isExpired,
  normalizeDraftStatus,
  ttlText,
  type DraftItem,
  type DraftStatusFilter,
} from '@/lib/automation'
import {
  draftStatusVariant,
  draftsErrorText,
  useDraftsQuery,
  type ApproveDraftResult,
} from '@/lib/drafts'
import { formatTimestamp } from '@/lib/env'
import { cn } from '@/lib/utils'
import { statusLabel, type RunRecord } from '@/lib/runs'
import { DraftDetailDialog } from './detail-dialog'
import { RejectDraftDialog } from './reject-dialog'

export function ApprovalsPage() {
  const [status, setStatus] = useState<DraftStatusFilter>('draft')
  const query = useDraftsQuery(status)
  const items = Array.isArray(query.data?.items)
    ? query.data.items.filter((item): item is DraftItem => Boolean(item && item.id))
    : []

  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [rejectTarget, setRejectTarget] = useState<DraftItem | null>(null)
  const [approvedRun, setApprovedRun] = useState<RunRecord | null>(null)
  const [reportOpen, setReportOpen] = useState(false)

  function handleApproved(result: ApproveDraftResult) {
    setSelectedId(null)
    if (result.run && result.run.id) {
      setApprovedRun(result.run)
      setReportOpen(false)
    }
    void query.refetch()
  }

  const columns: Array<DataColumn<DraftItem>> = [
    {
      key: 'title',
      title: '标题',
      flex: 30,
      truncate: 'mid',
      render: (draft) => <span className="font-medium">{draftTitle(draft)}</span>,
      titleValue: (draft) => draftTitle(draft),
    },
    {
      key: 'playbook',
      title: '剧本',
      flex: 22,
      truncate: 'mid',
      render: (draft) => (
        <span className="flex flex-col leading-tight">
          <span>{draft.playbook_name || draft.playbook_id || '—'}</span>
          {draft.playbook_name && draft.playbook_id ? (
            <span className="mono text-[11px] text-ink-3">{draft.playbook_id}</span>
          ) : null}
        </span>
      ),
      titleValue: (draft) =>
        [draft.playbook_name, draft.playbook_id].filter(Boolean).join(' ') || undefined,
    },
    {
      key: 'created_by',
      title: '提议人',
      className: 'w-[110px]',
      truncate: 'short',
      render: (draft) => draft.created_by || '—',
      titleValue: (draft) => draft.created_by,
    },
    {
      key: 'created_at',
      title: '创建时间',
      className: 'w-[170px]',
      render: (draft) => formatTimestamp(draft.created_at),
    },
    {
      key: 'ttl',
      title: '剩余',
      className: 'w-[96px]',
      render: (draft) => (
        <span className={cn(isExpired(draft) && 'font-medium text-warn')}>
          {ttlText(draft.expires_in_secs)}
        </span>
      ),
    },
    {
      key: 'status',
      title: '状态',
      className: 'w-[92px]',
      render: (draft) => (
        <Badge variant={draftStatusVariant(draft)}>{draftStatusMeta(draft).label}</Badge>
      ),
    },
    {
      key: 'flags',
      title: '标记',
      className: 'w-[132px]',
      render: (draft) => (
        <span className="flex flex-wrap items-center gap-1">
          {draft.danger ? <Badge variant="danger">谨慎</Badge> : null}
          {draft.requires_reauth ? <Badge variant="warn">需密码</Badge> : null}
          {!draft.danger && !draft.requires_reauth ? <span className="text-ink-3">—</span> : null}
        </span>
      ),
    },
  ]

  const emptyTitle = status === 'draft' ? '没有待批准的提案' : '没有该状态的提案'
  const emptyBody =
    status === 'draft'
      ? '外部 Bot 或 Plan 模式提议执行剧本后会出现在这里；30 分钟无人处理即过期。'
      : '切换上方状态可以查看已批准、已拒绝、已过期的提案。'

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="待批准"
        icon={ClipboardCheckIcon}
        description="外部 Bot 与 Plan 模式只能创建提案，不能执行。批准后立即按预演过的参数执行；标记为谨慎的剧本会自动带确认，需要再认证的剧本会先要求当前密码。"
        actions={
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
        }
      />

      <Tabs
        value={status}
        onValueChange={(value) => {
          setStatus(normalizeDraftStatus(value))
          setSelectedId(null)
        }}
      >
        <TabsList
          variant="line"
          aria-label="提案状态"
          className="h-auto w-full max-w-full justify-start gap-0 overflow-x-auto rounded-none border-b border-border bg-transparent p-0 [scrollbar-width:none] max-[959px]:h-[40px] max-[959px]:min-h-[40px]"
        >
          {DRAFT_STATUS_TABS.map((tab) => (
            <TabsTrigger
              key={tab.id}
              value={tab.id}
              className="h-10 flex-none rounded-none border-0 px-4 text-sm whitespace-nowrap after:bottom-[-1px] after:h-[2px] max-[959px]:h-[40px]"
            >
              {tab.label}
            </TabsTrigger>
          ))}
        </TabsList>
      </Tabs>

      {approvedRun?.id ? (
        <Alert>
          <AlertTitle>已批准并开始执行</AlertTitle>
          <AlertDescription className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span>
              执行记录 <span className="mono text-ink-2">{approvedRun.id}</span>
              {approvedRun.status ? '（' + statusLabel(approvedRun.status) + '）' : ''}。后台继续执行，报告可能稍后才完整。
            </span>
          </AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => setReportOpen(true)}>
              查看执行报告
            </Button>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isPending && !query.data ? <Skeleton className="h-48 w-full" /> : null}

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>读取提案失败</AlertTitle>
          <AlertDescription>{draftsErrorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => void query.refetch()}>
              重试
            </Button>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次清单</AlertTitle>
          <AlertDescription>{draftsErrorText(query.error)}</AlertDescription>
        </Alert>
      ) : null}

      {query.data ? (
        <Card className="gap-0 py-0">
          <div className="flex min-h-10 flex-wrap items-center justify-between gap-x-3 gap-y-1 border-b px-4 py-2">
            <div className="flex min-w-0 items-baseline gap-2">
              <h2>{status === 'draft' ? '待批准提案' : '提案'}</h2>
              <span className="text-xs text-ink-3">共 {items.length} 条</span>
            </div>
            <span className="text-xs text-ink-3">页面可见时每 15 秒刷新；过期以服务端为准。</span>
          </div>
          <DataTable
            columns={columns}
            rows={items}
            rowKey={(draft) => draft.id}
            onRowClick={(draft) => setSelectedId(draft.id)}
            minWidth={items.length ? 920 : undefined}
            caption="执行提案列表"
            refreshing={query.isFetching && Boolean(query.data)}
            empty={
              <EmptyState
                icon={status === 'draft' ? ClipboardCheckIcon : InboxIcon}
                title={emptyTitle}
                body={emptyBody}
                className="border-0 bg-transparent whitespace-normal"
              />
            }
          />
        </Card>
      ) : null}

      <DraftDetailDialog
        draftId={selectedId}
        onClose={() => setSelectedId(null)}
        onApproved={handleApproved}
        onReject={(draft) => {
          setSelectedId(null)
          setRejectTarget(draft)
        }}
      />

      <RejectDraftDialog
        draft={rejectTarget}
        onOpenChange={(open) => {
          if (!open) setRejectTarget(null)
        }}
        onRejected={() => {
          setRejectTarget(null)
          void query.refetch()
        }}
      />

      {reportOpen && approvedRun ? (
        <RunReportDialog run={approvedRun} onClose={() => setReportOpen(false)} />
      ) : null}
    </div>
  )
}