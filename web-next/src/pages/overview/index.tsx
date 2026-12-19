/* F-10 总览首页：读数 / 资源计数 / 服务状态 / 服务器信息 / 快捷入口 / 指标 / 最近操作。
 *
 * 数据来源：顶部读数走 `GET /api/system/info` 独立 5 秒轮询（失败回退
 * `/api/overview`）；资源计数等走 `GET /api/overview` 聚合（块级降级 + notes）；
 * 最近操作与指标分别走 `GET /audit` 与 `GET /metrics`。
 *
 * 版式：页头与监控共用；读数 2 列（≥1024 四列）；其余卡片按信息优先级排，
 * ≥1024 两列，指标与最近操作占满整行。
 */

import { useEffect, useState } from 'react'
import { LayoutDashboardIcon, RefreshCwIcon, SparklesIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { useAgentStore } from '@/lib/agent/store'
import { useAudit, useMetrics, useOverview, useSystemInfo, putOverviewShortcuts } from '@/lib/queries'
import { useServices } from '@/lib/services'
import { useSystemUpdates } from '@/lib/system-updates'
import type { Shortcut } from '@/lib/overview'
import { PageHeader } from '@/components/page-header'
import { ReadoutGrid } from './readouts'
import { CountsCard } from './counts'
import { ServicesCard } from './services-card'
import { ServerInfoCard } from './server-info'
import { UpdatesCard } from './updates-card'
import { ShortcutsCard } from './shortcuts'
import { MetricsCard } from './metrics-card'
import { RecentOpsCard } from './recent-ops'
import { AttentionCard } from './attention'

export function OverviewPage() {
  const overview = useOverview()
  const live = useSystemInfo(5000)
  const audit = useAudit(30)
  const metrics = useMetrics('1h')
  const updates = useSystemUpdates()
  const { api } = useServices()
  const agentStore = useAgentStore()
  /** 保存成功后立刻替换网格，避免等下一次轮询才看到新顺序。 */
  const [savedShortcuts, setSavedShortcuts] = useState<Shortcut[] | null>(null)

  useEffect(() => {
    document.title = '总览 · ZaoBot'
  }, [])

  const backendShortcuts = overview.data?.shortcuts
  const shortcuts = savedShortcuts ?? (Array.isArray(backendShortcuts) ? backendShortcuts : [])

  /* 全局刷新只重发高频实时数据。系统更新是重量级 apt 模拟（秒级 CPU 峰值、
   * 30 分钟 TTL），只由卡片自己的「重新检查」触发，不跟全局刷新走。 */
  function refresh() {
    void Promise.allSettled([live.refetch(), overview.refetch(), audit.refetch(), metrics.refetch()])
  }

  async function saveShortcuts(items: Shortcut[]) {
    return putOverviewShortcuts(api, items)
  }

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="总览"
        icon={LayoutDashboardIcon}
        description="主机读数、资源计数、服务器信息与快捷入口"
        actions={
          <div className="flex items-center gap-2">
            <Button
              variant="outline"
              size="sm"
              className="zaobot-pill"
              onClick={() => {
                agentStore.setOpen(true)
                void agentStore.send('这台机器现在有什么异常？先看概况、系统更新与安全隐患，再给出建议。')
              }}
            >
              <SparklesIcon data-icon="inline-start" className="text-primary" />
              Bot 体检
            </Button>
            <Button variant="outline" size="sm" aria-label="刷新" onClick={refresh}>
              <RefreshCwIcon data-icon="inline-start" />
              刷新
            </Button>
          </div>
        }
      />

      <ReadoutGrid query={overview} liveQuery={live} />

      <AttentionCard overview={overview.data} />

      <div className="grid items-stretch gap-4 min-[1024px]:grid-cols-2">
        <CountsCard query={overview} />
        <ServicesCard query={overview} />
        <ServerInfoCard query={overview} />
        <UpdatesCard query={updates} />
        <ShortcutsCard
          query={overview}
          shortcuts={shortcuts}
          note={overview.data?.notes?.shortcuts}
          onSave={saveShortcuts}
          onSaved={setSavedShortcuts}
        />
        <MetricsCard query={metrics} className="min-[1024px]:col-span-2" />
        <RecentOpsCard query={audit} className="min-[1024px]:col-span-2" />
      </div>
    </div>
  )
}