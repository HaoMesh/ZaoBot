/* 规则列表（M19-05 之前全部 mock 验收）：状态、条件、通道、最近通知与三个动作。
 *
 * 状态优先级：enabled=false → 已停用（即使后端 state 仍是 firing）。
 * 条件里的负载小字用 `/system/info` 的 cpu_count：把「1.0 倍」翻译成这台
 * 机器上的 load1 读数；拿不到核数就只说「1.0 = 单核满载」，不猜。
 *
 * 测试通知与删除都只调接口：测试不动规则状态；删除一条 firing 规则时，
 * 「规则已停用」通知由后端发出，页面不额外发。 */

import { useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { BellIcon } from 'lucide-react'
import {
  Alert,
  AlertAction,
  AlertDescription,
  AlertTitle,
} from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { useConfirm } from '@/components/confirm-dialog'
import { StatusLamp } from '@/components/status-lamp'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import {
  conditionText,
  cpuCountOf,
  deleteConfirmBody,
  formatAbsolute,
  loadDetailText,
  relativeTime,
  ruleStatus,
  useAlertRules,
  useCpuCount,
  type AlertRule,
} from '@/lib/alerts'

export interface RulesSectionProps {
  active: boolean
  onEdit: (rule: AlertRule) => void
  onCreate: () => void
}

export function RulesSection({ active, onEdit, onCreate }: RulesSectionProps) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog } = useConfirm()
  const query = useAlertRules(active)
  const system = useCpuCount(active)
  const cpuCount = cpuCountOf(system.data)

  const [testing, setTesting] = useState<string | null>(null)
  const [deleting, setDeleting] = useState<string | null>(null)

  const rules = query.data && Array.isArray(query.data.items) ? query.data.items : []

  async function refresh() {
    await queryClient.invalidateQueries({ queryKey: ['alerts', 'rules'], refetchType: 'all' })
  }

  async function testRule(rule: AlertRule) {
    if (testing) return
    setTesting(rule.id)
    try {
      await api.post('/alerts/rules/' + encodeURIComponent(rule.id) + '/test')
      toast.success('测试通知已发送')
      await refresh()
    } catch (error) {
      toast.error('测试通知发送失败：' + errorText(error))
    } finally {
      setTesting(null)
    }
  }

  async function removeRule(rule: AlertRule) {
    if (deleting) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除规则「' + rule.name + '」',
      body: deleteConfirmBody(rule),
      confirmLabel: '删除规则',
    })
    if (!confirmed) return
    setDeleting(rule.id)
    try {
      await api.del('/alerts/rules/' + encodeURIComponent(rule.id))
      toast.success('规则已删除')
      await refresh()
    } catch (error) {
      toast.error('删除规则失败：' + errorText(error))
    } finally {
      setDeleting(null)
    }
  }

  const columns: Array<DataColumn<AlertRule>> = [
    {
      key: 'state',
      title: '状态',
      className: 'w-[92px]',
      render: (rule) => {
        const status = ruleStatus(rule)
        return <StatusLamp tone={status.tone} label={status.label} />
      },
    },
    {
      key: 'name',
      title: '名称',
      flex: 20,
      truncate: 'mid',
      render: (rule) => rule.name || '—',
      titleValue: (rule) => rule.name,
    },
    {
      key: 'condition',
      title: '条件',
      flex: 30,
      render: (rule) => (
        <div className="flex flex-col gap-0.5">
          <span className="block truncate" title={conditionText(rule)}>{conditionText(rule)}</span>
          {rule.metric === 'load' ? (
            <span className="block truncate text-xs leading-tight text-ink-3">
              {loadDetailText(rule, cpuCount)}
            </span>
          ) : null}
        </div>
      ),
      titleValue: (rule) => conditionText(rule),
    },
    {
      key: 'channel',
      title: '通道',
      flex: 25,
      render: (rule) => (
        <span className="flex min-w-0 items-center gap-1.5">
          <Badge variant="outline" className="shrink-0">Webhook</Badge>
          <span className="mono min-w-0 truncate text-xs text-ink-3" title={rule.target_hint || '—'}>
            {rule.target_hint || '—'}
          </span>
        </span>
      ),
      titleValue: (rule) => rule.target_hint,
    },
    {
      key: 'last_notified_at',
      title: '最近通知',
      className: 'w-[104px]',
      render: (rule) => {
        if (rule.last_notified_at == null) return <span className="text-ink-3">—</span>
        return (
          <span title={formatAbsolute(rule.last_notified_at)}>
            {relativeTime(rule.last_notified_at)}
          </span>
        )
      },
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[168px]',
      render: (rule) => (
        <span className="flex flex-wrap items-center gap-1">
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={testing != null}
            aria-label={'测试规则 ' + rule.name}
            onClick={() => void testRule(rule)}
          >
            {testing === rule.id ? '测试中…' : '测试'}
          </Button>
          <Button
            type="button"
            size="xs"
            variant="ghost"
            disabled={testing != null || deleting != null}
            aria-label={'编辑规则 ' + rule.name}
            onClick={() => onEdit(rule)}
          >
            编辑
          </Button>
          <Button
            type="button"
            size="xs"
            variant="destructive"
            disabled={testing != null || deleting != null}
            aria-label={'删除规则 ' + rule.name}
            onClick={() => void removeRule(rule)}
          >
            {deleting === rule.id ? '删除中…' : '删除'}
          </Button>
        </span>
      ),
    },
  ]

  if (query.isPending && !query.data) {
    return (
      <Card className="gap-0 py-0">
        <div className="flex min-h-10 flex-wrap items-baseline gap-2 border-b px-4 py-2">
          <h2>规则</h2>
          <span className="text-xs text-ink-3">正在读取…</span>
        </div>
        <div className="flex flex-col gap-2 p-4" role="status" aria-label="正在读取告警规则">
          <Skeleton className="h-5 w-40" />
          <Skeleton className="h-9 w-full" />
          <Skeleton className="h-9 w-full" />
        </div>
      </Card>
    )
  }

  if (query.isError && !query.data) {
    return (
      <Alert variant="destructive">
        <AlertTitle>读取告警规则失败</AlertTitle>
        <AlertDescription>{errorText(query.error)}</AlertDescription>
        <AlertAction>
          <Button size="sm" variant="outline" onClick={() => void query.refetch()}>重试</Button>
        </AlertAction>
      </Alert>
    )
  }

  return (
    <div className="flex flex-col gap-3">
      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的规则</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
        </Alert>
      ) : null}

      <Card className="gap-0 py-0">
        <div className="flex min-h-10 flex-wrap items-center justify-between gap-x-3 gap-y-1 border-b px-4 py-2">
          <div className="flex min-w-0 items-baseline gap-2">
            <h2>规则</h2>
            <span className="text-xs text-ink-3">共 {rules.length} 条</span>
          </div>
          <span className="text-xs text-ink-3">
            状态来自每 60 秒的评估器；编辑配置不会重置运行状态。
          </span>
        </div>
        <DataTable
          columns={columns}
          rows={rules}
          rowKey={(rule) => rule.id}
          minWidth={rules.length ? 760 : undefined}
          caption="告警规则"
          empty={
            <EmptyState
              icon={BellIcon}
              title="还没有告警规则"
              body="新建一条，超过阈值持续设定时长才会发送通知。"
              action={
                <Button size="sm" onClick={onCreate}>
                  新建规则
                </Button>
              }
              className="border-0 bg-transparent whitespace-normal"
            />
          }
          refreshing={query.isFetching && Boolean(query.data)}
        />
      </Card>
      {dialog}
    </div>
  )
}