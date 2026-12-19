/* 告警内容共享层：规则列表、事件列表与规则编辑器。
 *
 * 由统一「日志与告警」页按顶层页签挂载，不拥有路由或二级页签。
 * 未激活时由调用方卸载本组件，因此不会请求规则或事件接口。
 */

import { useEffect, useState } from 'react'
import type { AlertRule } from '@/lib/alerts'
import { EventsSection } from './events'
import { RuleDialog } from './rule-dialog'
import { RulesSection } from './rules'

export interface AlertsSectionProps {
  /** 合并页顶层页签的值：告警规则或告警事件。 */
  tab: 'alerts-rules' | 'alerts-events'
  /** 外部请求新建规则的计数；切换回规则页不会仅因挂载而重复弹窗。 */
  createRequest?: number
}

export function AlertsSection({ tab, createRequest = 0 }: AlertsSectionProps) {
  const [dialog, setDialog] = useState<{ rule: AlertRule | null } | null>(null)

  useEffect(() => {
    if (tab !== 'alerts-rules') {
      setDialog(null)
      return
    }
    if (createRequest > 0) setDialog({ rule: null })
  }, [createRequest, tab])

  if (tab === 'alerts-events') return <EventsSection active />

  return (
    <>
      <RulesSection
        active
        onCreate={() => setDialog({ rule: null })}
        onEdit={(rule) => setDialog({ rule })}
      />
      <RuleDialog
        open={dialog != null}
        rule={dialog?.rule ?? null}
        onOpenChange={(open) => {
          if (!open) setDialog(null)
        }}
      />
    </>
  )
}
