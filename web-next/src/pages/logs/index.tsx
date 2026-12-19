/* 统一日志与告警中心（唯一正式入口 /logs）。
 *
 * 地址是 /logs?tab=operation|login|runtime|app|cron|alerts-rules|alerts-events，
 * 默认 operation。顶层页签只有激活项被挂载，未激活页签不发请求。
 *
 * - 操作日志直接复用审计页的嵌入模式（保留刷新/导出与筛选）；
 * - 登录 / 计划任务复用共享 LogsTab，用 sourceIds 限定来源；
 * - 运行日志沿用全部既有来源，应用日志单独一页；
 * - 告警规则 / 事件复用 components/alerts 内容层，不再跨页 import。
 */

import { useState } from 'react'
import { useSearchParams } from 'react-router'
import { BellIcon, PlusIcon } from 'lucide-react'
import { AlertsSection, type AlertsSectionProps } from '@/components/alerts'
import { AuditPage } from '@/components/audit-page'
import { LogsTab } from '@/components/logs/logs-tab'
import { Button } from '@/components/ui/button'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { AppLogsTab } from './app-logs-tab'

const LOGIN_SOURCE_IDS = ['zaobot-login']
const CRON_SOURCE_IDS = ['journal-cron']

const LOG_TABS = [
  { id: 'operation', label: '操作日志' },
  { id: 'login', label: '登录日志' },
  { id: 'runtime', label: '运行日志' },
  { id: 'app', label: '应用日志' },
  { id: 'cron', label: '计划任务日志' },
  { id: 'alerts-rules', label: '告警规则' },
  { id: 'alerts-events', label: '告警事件' },
] as const

type LogsTabId = (typeof LOG_TABS)[number]['id']

function normalizeLogsTab(value: unknown): LogsTabId {
  const text = String(value == null ? '' : value).toLowerCase()
  return LOG_TABS.some((tab) => tab.id === text) ? (text as LogsTabId) : 'operation'
}

const SUBTITLES: Record<LogsTabId, string> = {
  operation: '面板操作、设置变更、剧本与文件操作的审计记录；按时间、动作或用户筛选后导出 CSV。',
  login: '登录成功、失败与锁定记录，来源是审计表中的 login / login_failed / login_locked。',
  runtime: '面板、系统服务、站点与 WAF 的运行日志；只读尾读原始行。',
  app: '所有 systemd 服务与 Docker 容器的日志；Docker 容器日志可按应用清空，系统日志可整体清理。',
  cron: '计划任务服务（journal-cron）的日志，用于排查定时任务为什么没有执行。',
  'alerts-rules': '超过阈值持续设定时长才发送通知；系统指标读采样点，事件指标按最近窗口读审计/WAF/sshd 日志，证书指标读证书库（无可用证书时不评估）。Webhook 地址按 secret 保存，界面只显示掩码。',
  'alerts-events': '查看最近的告警触发、恢复、停用与发送失败记录；保留 90 天，详情可展开。',
}

export function LogsPage() {
  const [searchParams, setSearchParams] = useSearchParams()
  const tab = normalizeLogsTab(searchParams.get('tab'))
  const [ruleDialogRequest, setRuleDialogRequest] = useState(0)

  function selectTab(next: string) {
    const normalized = normalizeLogsTab(next)
    setRuleDialogRequest(0)
    setSearchParams({ tab: normalized === 'operation' ? 'operation' : normalized })
  }

  function requestNewRule() {
    setRuleDialogRequest((value) => value + 1)
  }

  function alertsSectionProps(tab: LogsTabId): AlertsSectionProps | null {
    return tab === 'alerts-rules' || tab === 'alerts-events'
      ? { tab, createRequest: ruleDialogRequest }
      : null
  }

  const alerts = alertsSectionProps(tab)

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex min-w-0 flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h1>日志与告警</h1>
          <p className="mt-1 text-sm text-ink-3">{SUBTITLES[tab]}</p>
        </div>
        {tab === 'alerts-rules' ? (
          <Button size="sm" onClick={requestNewRule}>
            <PlusIcon data-icon="inline-start" />
            新建规则
          </Button>
        ) : null}
      </div>

      <Tabs value={tab} onValueChange={selectTab}>
        <TabsList
          variant="line"
          aria-label="日志与告警页签"
          className="h-auto w-full max-w-full justify-start gap-0 overflow-x-auto rounded-none border-b border-border bg-transparent p-0 [scrollbar-width:none] max-[959px]:min-h-[40px]"
        >
          {LOG_TABS.map((item) => (
            <TabsTrigger
              key={item.id}
              value={item.id}
              className="h-10 flex-none rounded-none border-0 px-4 text-sm whitespace-nowrap after:bottom-[-1px] after:h-[2px] max-[959px]:h-[40px]"
            >
              {item.id.startsWith('alerts-') ? <BellIcon data-icon="inline-start" /> : null}
              {item.label}
            </TabsTrigger>
          ))}
        </TabsList>
      </Tabs>

      {tab === 'operation' ? <AuditPage embedded /> : null}
      {tab === 'login' ? <LogsTab active sourceIds={LOGIN_SOURCE_IDS} /> : null}
      {tab === 'runtime' ? <LogsTab active /> : null}
      {tab === 'app' ? <AppLogsTab active /> : null}
      {tab === 'cron' ? <LogsTab active sourceIds={CRON_SOURCE_IDS} /> : null}
      {alerts ? <AlertsSection {...alerts} /> : null}
    </div>
  )
}
