/* C29-02 总览「系统更新」卡：只读展示宿主包状态、需重启标记与 apt 列表状态。
 *
 * 页面上没有安装 / 升级 / 重启按钮；唯一的按钮是「重新检查」，发
 * `GET /system/updates?refresh=1`。数据不可检查、列表陈旧或为空时不显示
 * 「已是最新」，也不伪造 0。
 */

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { StatusLamp } from '@/components/status-lamp'
import {
  SYSTEM_UPDATES_SHOW_ITEMS,
  SYSTEM_UPDATES_SHOW_REBOOT_PACKAGES,
  formatCheckedAt,
  updatesDetail,
  updatesFootnote,
  updatesHeadline,
  updatesStaleText,
  updatesTone,
  type SystemUpdateItem,
  type SystemUpdates,
  type SystemUpdatesQuery,
} from '@/lib/system-updates'
import { SectionCard } from './section'

const SKELETON = (
  <div className="flex flex-col gap-3">
    <Skeleton className="h-5 w-40" />
    <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
      {Array.from({ length: 4 }).map((_, index) => (
        <Skeleton key={index} className="h-14 w-full" />
      ))}
    </div>
    <Skeleton className="h-4 w-full" />
    <Skeleton className="h-4 w-2/3" />
  </div>
)

function positiveCount(value: unknown): number {
  const number = Number(value)
  return Number.isFinite(number) && number > 0 ? Math.floor(number) : 0
}

/** 重启包的正文：最多 6 个，其余「等 N 个包」。 */
function rebootPackagesText(packages?: string[] | null): string {
  const list = Array.isArray(packages)
    ? packages.filter((name) => typeof name === 'string' && name.trim() !== '')
    : []
  if (list.length === 0) return '后端未列出触发重启的包。'
  const shown = list.slice(0, SYSTEM_UPDATES_SHOW_REBOOT_PACKAGES).join('、')
  const rest = list.length - SYSTEM_UPDATES_SHOW_REBOOT_PACKAGES
  return rest > 0 ? `${shown} 等 ${rest} 个包` : shown
}

/** 「还有 N 个」：items 只给前 50 条，summary 计数才是真实总数。 */
function remainingItemsText(packages: NonNullable<SystemUpdates['packages']>): string | null {
  const items = Array.isArray(packages.items) ? packages.items : []
  if (!packages.items_truncated && items.length <= SYSTEM_UPDATES_SHOW_ITEMS) return null
  const totalRows = Math.max(
    items.length,
    positiveCount(packages.upgradable) + positiveCount(packages.new_installs),
  )
  const shown = Math.min(items.length, SYSTEM_UPDATES_SHOW_ITEMS)
  const remaining = Math.max(0, totalRows - shown)
  return remaining > 0 ? `还有 ${remaining} 个` : '还有更多（列表已截断）'
}

function CountCell({
  label,
  value,
  testId,
}: {
  label: string
  value: string
  testId?: string
}) {
  return (
    <div className="min-w-0 rounded-lg bg-muted/60 px-3 py-2" data-testid={testId}>
      <dt className="text-xs text-ink-3">{label}</dt>
      <dd className="num text-lg leading-tight font-semibold text-ink">{value}</dd>
    </div>
  )
}

function PackageRow({ item }: { item: SystemUpdateItem }) {
  return (
    <li className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 py-1.5 first:pt-0">
      <span className="mono min-w-0 break-all text-sm font-medium text-ink">{item.name}</span>
      {item.security ? <Badge variant="danger">安全</Badge> : null}
      {item.phased ? <Badge variant="warn">暂缓</Badge> : null}
      <span className="mono min-w-0 break-all text-xs text-ink-3">
        {item.from ? `${item.from} → ${item.to}` : `新装 ${item.to}`}
      </span>
    </li>
  )
}

function UnavailableView({ data }: { data: SystemUpdates }) {
  return (
    <div className="flex min-w-0 flex-col gap-3" data-testid="system-updates-unavailable">
      <Alert variant="warning">
        <AlertTitle>无法检查系统更新</AlertTitle>
        <AlertDescription className="break-words">
          {data.note || '后端没有给出原因'}
        </AlertDescription>
      </Alert>
      <p className="text-xs text-ink-3">检查时间：{formatCheckedAt(data.checked_at)}</p>
      <p className="mt-auto min-w-0 break-words border-t border-border pt-2 text-xs text-ink-3">
        {updatesFootnote(data)}
      </p>
    </div>
  )
}

function AvailableView({ data }: { data: SystemUpdates }) {
  const packages = data.packages
  const lists = data.lists
  const reboot = data.reboot
  const items = Array.isArray(packages?.items) ? packages.items : []
  const shownItems = items.slice(0, SYSTEM_UPDATES_SHOW_ITEMS)
  const moreText = packages ? remainingItemsText(packages) : null
  const phased = Array.isArray(packages?.phased) ? packages.phased : []
  const keptBack = Array.isArray(packages?.kept_back) ? packages.kept_back : []
  const securityValue = !packages
    ? '—'
    : packages.security_known
      ? String(packages.security)
      : '不可用'

  return (
    <div className="flex min-w-0 flex-col gap-3" data-testid="system-updates">
      <div className="flex min-w-0 flex-col gap-1">
        <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
          <StatusLamp tone={updatesTone(data)} />
          <span className="min-w-0 break-words text-sm font-medium text-ink">
            {updatesHeadline(data)}
          </span>
          {data.manager ? (
            <Badge variant="outline" className="mono uppercase text-[11px]">
              {data.manager}
            </Badge>
          ) : null}
        </div>
        <p className="min-w-0 break-words text-xs text-ink-3" data-testid="updates-detail">
          {updatesDetail(data)}
        </p>
      </div>

      <dl className="grid grid-cols-2 gap-2 sm:grid-cols-4" data-testid="updates-counts">
        <CountCell
          label="可升级"
          value={packages ? String(packages.upgradable) : '—'}
          testId="updates-count-upgradable"
        />
        <CountCell
          label="安全更新"
          value={securityValue}
          testId="updates-count-security"
        />
        <CountCell
          label="新增安装"
          value={packages ? String(packages.new_installs) : '—'}
          testId="updates-count-installs"
        />
        <CountCell
          label="需卸载"
          value={packages ? String(packages.removals) : '—'}
          testId="updates-count-removals"
        />
      </dl>

      {reboot == null ? (
        <p className="min-w-0 break-words text-xs text-ink-3">重启状态未获取</p>
      ) : reboot.required ? (
        <Alert variant="destructive" data-testid="updates-reboot">
          <AlertTitle>系统需要重启</AlertTitle>
          <AlertDescription>
            <span className="block break-words">
              触发重启的包：{rebootPackagesText(reboot.packages)}
            </span>
            {reboot.note ? (
              <span className="mt-1 block break-words">{reboot.note}</span>
            ) : null}
          </AlertDescription>
        </Alert>
      ) : (
        <p className="min-w-0 break-words text-xs text-ink-3" data-testid="updates-no-reboot">
          未检测到重启标记
          {reboot.note && reboot.note !== '未检测到重启标记' ? `；${reboot.note}` : ''}
        </p>
      )}

      {items.length > 0 ? (
        <ul
          className="flex min-w-0 flex-col divide-y divide-border"
          data-testid="updates-packages"
          aria-label="可升级包列表"
        >
          {shownItems.map((item, index) => (
            <PackageRow key={`${item.name}-${index}`} item={item} />
          ))}
        </ul>
      ) : null}
      {moreText ? <p className="text-xs text-ink-3">{moreText}</p> : null}

      {lists && (lists.stale || lists.empty) ? (
        <Alert variant="warning" data-testid="updates-stale-lists">
          <AlertDescription>
            <p className="break-words">{updatesStaleText(data)}</p>
            <p className="mt-1 text-xs">上次列表更新：{formatCheckedAt(lists.updated_at)}</p>
          </AlertDescription>
        </Alert>
      ) : null}

      {phased.length > 0 ? (
        <p className="min-w-0 break-words text-xs text-ink-3">
          暂缓升级（phased）：{phased.join('、')}
        </p>
      ) : null}
      {keptBack.length > 0 ? (
        <p className="min-w-0 break-words text-xs text-ink-3">
          保持不升级（kept back）：{keptBack.join('、')}
        </p>
      ) : null}

      <p className="mt-auto min-w-0 break-words border-t border-border pt-2 text-xs text-ink-3">
        {updatesFootnote(data)}
      </p>
    </div>
  )
}

export function UpdatesCard({ query }: { query: SystemUpdatesQuery }) {
  return (
    <SectionCard
      query={query}
      title="系统更新"
      description="只读检查宿主包状态"
      action={
        <Button size="xs" variant="outline" onClick={() => query.refresh()}>
          重新检查
        </Button>
      }
      className="min-w-0"
      skeleton={SKELETON}
    >
      {(data) =>
        data.available ? <AvailableView data={data} /> : <UnavailableView data={data} />
      }
    </SectionCard>
  )
}
