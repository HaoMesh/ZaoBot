/* 定时任务页（ADR-042）：两个页签。
 *
 * - 「计划任务」（默认）：只管理 allowlist 内的 site_backup / db_dump 两类备份，
 *   创建 / 编辑 / 暂停 / 立即执行 / 删除；不提供任意命令或 SQL 输入。
 * - 「系统定时器」：原有 systemd timers / cron 只读视图，行为不变。
 *
 * 地址沿用 `?tab=plans|system`，非法值落在计划任务。未激活的页签不挂载，
 * 因此打开页面不会同时请求 /schedules 与 /timers。
 */

import { useState } from 'react'
import { useSearchParams } from 'react-router'
import { PlusIcon, RefreshCwIcon, TimerIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { PageHeader } from '@/components/page-header'
import { useSchedulesQuery } from '@/lib/schedule-queries'
import { normalizeTimersTab, TIMERS_TABS, type ScheduleItem, type TimersTab } from '@/lib/schedules'
import { useTimers } from '@/lib/timers'
import { SchedulesTab, ScheduleEditorDialog } from './schedules-tab'
import { SystemTimersTab } from './system-timers-tab'

const SUBTITLES: Record<TimersTab, string> = {
  plans:
    '只调度内置的站点备份与数据库导出。到点由 systemd zaobot-jobs.timer 触发；重叠跳过、失败不重试、迟到超过 10 分钟不补跑。',
  system:
    'systemd timers 与系统 cron 的只读视图。数据来自 systemctl list-timers 与固定 cron 文件 / run-parts 目录；命令先脱敏再截断，环境变量只计数不展示。',
}

export function TimersPage() {
  const [searchParams, setSearchParams] = useSearchParams()
  const tab = normalizeTimersTab(searchParams.get('tab'))
  /* 只启用当前页签的查询：切换页签才挂载对应内容，避免多打一份无关列表。 */
  const schedules = useSchedulesQuery(tab === 'plans')
  const timers = useTimers(tab === 'system')
  const [editor, setEditor] = useState<{ schedule: ScheduleItem | null } | null>(null)

  const active = tab === 'plans' ? schedules : timers
  const refreshing = active.isFetching && !active.isPending

  function selectTab(next: string) {
    const normalized = normalizeTimersTab(next)
    setSearchParams(normalized === 'plans' ? {} : { tab: normalized })
  }

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="定时任务"
        icon={TimerIcon}
        description={SUBTITLES[tab]}
        actions={
          <>
            <Button
              size="sm"
              variant="outline"
              aria-label={tab === 'plans' ? '刷新计划任务' : '刷新定时任务'}
              disabled={refreshing}
              onClick={() => void active.refetch()}
            >
              <RefreshCwIcon data-icon="inline-start" className={refreshing ? 'animate-spin' : undefined} />
              刷新
            </Button>
            {tab === 'plans' ? (
              <Button size="sm" onClick={() => setEditor({ schedule: null })}>
                <PlusIcon data-icon="inline-start" />
                新建计划
              </Button>
            ) : null}
          </>
        }
      />

      <Tabs value={tab} onValueChange={selectTab}>
        <TabsList
          variant="line"
          aria-label="定时任务页签"
          className="h-auto w-full max-w-full justify-start gap-0 overflow-x-auto rounded-none border-b border-border bg-transparent p-0 [scrollbar-width:none] max-[959px]:h-[40px] max-[959px]:min-h-[40px]"
        >
          {TIMERS_TABS.map((item) => (
            <TabsTrigger
              key={item.id}
              value={item.id}
              className="h-10 flex-none rounded-none border-0 px-4 text-sm whitespace-nowrap after:bottom-[-1px] after:h-[2px] max-[959px]:h-[40px]"
            >
              {item.label}
            </TabsTrigger>
          ))}
        </TabsList>
      </Tabs>

      {tab === 'plans' ? (
        <SchedulesTab
          query={schedules}
          onCreate={() => setEditor({ schedule: null })}
          onEdit={(schedule) => setEditor({ schedule })}
        />
      ) : (
        <SystemTimersTab query={timers} />
      )}

      <ScheduleEditorDialog
        open={editor != null}
        schedule={editor?.schedule ?? null}
        onOpenChange={(open) => {
          if (!open) setEditor(null)
        }}
      />
    </div>
  )
}
