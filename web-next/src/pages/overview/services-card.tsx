/* F-21 服务状态卡：环境探测里已安装组件的运行状态与版本。
 *
 * 数据只来自 `GET /api/overview` 的 `services` 块（后端读已有 inventory，
 * 不触发新探测）。running 三态：true 绿 / false 红 / null 灰；块为 null 时
 * 原样展示后端 note，不伪造 0。最多 8 行，多出的收成「还有 N 个」。 */

import type { UseQueryResult } from '@tanstack/react-query'
import { Link } from 'react-router'
import { ChevronRightIcon } from 'lucide-react'
import { Separator } from '@/components/ui/separator'
import { Skeleton } from '@/components/ui/skeleton'
import { StatusLamp, type LampTone } from '@/components/status-lamp'
import {
  serviceStatusWindow,
  type OverviewResponse,
  type ServiceStatusRow,
} from '@/lib/overview'
import { SectionCard, UnavailableBlock, EmptyHint } from './section'

const SKELETON = (
  <div className="flex flex-col gap-3">
    {Array.from({ length: 4 }).map((_, index) => (
      <div key={index} className="flex items-center gap-3">
        <Skeleton className="size-2.5 rounded-full" />
        <Skeleton className="h-4 flex-1" />
        <Skeleton className="h-3 w-12" />
      </div>
    ))}
  </div>
)

function runState(running: boolean | null): { tone: LampTone; label: string } {
  if (running === true) return { tone: 'ok', label: '运行中' }
  if (running === false) return { tone: 'danger', label: '已停止' }
  return { tone: 'muted', label: '未知' }
}

function ServiceRow({ service }: { service: ServiceStatusRow }) {
  const state = runState(service.running)
  return (
    <li className="flex min-w-0 items-center gap-2 border-t border-border py-2 first:border-t-0 first:pt-0">
      <StatusLamp tone={state.tone} label={state.label} className="shrink-0 text-xs text-ink-3" />
      <span className="min-w-0 flex-1 truncate text-sm font-medium" title={service.label}>
        {service.label}
      </span>
      <span
        className="mono max-w-[40%] shrink-0 truncate text-xs text-ink-3"
        title={service.version === '—' ? undefined : service.version}
      >
        {service.version}
      </span>
    </li>
  )
}

export function ServicesCard({ query }: { query: UseQueryResult<OverviewResponse> }) {
  return (
    <SectionCard
      query={query}
      title="服务状态"
      description="来自环境探测，不主动 systemctl"
      skeleton={SKELETON}
      contentClassName="gap-0"
    >
      {(data) => {
        const services = data.services
        const note = data.notes?.services

        if (services == null) {
          return (
            <UnavailableBlock query={query} note={note} title="服务状态待探测" />
          )
        }

        const { shown, more, total } = serviceStatusWindow(services)

        return (
          <div className="flex min-w-0 flex-col">
            {total === 0 ? (
              <EmptyHint>没有探测到可展示的服务</EmptyHint>
            ) : (
              <ul className="flex min-w-0 flex-col" aria-label="服务状态列表">
                {shown.map((service, index) => (
                  <ServiceRow key={`${service.kind}-${index}`} service={service} />
                ))}
              </ul>
            )}
            {more > 0 ? <p className="pt-1 text-xs text-ink-3">还有 {more} 个</p> : null}
            <Separator className="my-2" />
            <Link
              to="/env"
              className="inline-flex items-center gap-1 self-start rounded-md text-sm text-primary no-underline hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
            >
              去环境页
              <ChevronRightIcon className="size-3.5" aria-hidden="true" />
            </Link>
          </div>
        )
      }}
    </SectionCard>
  )
}
