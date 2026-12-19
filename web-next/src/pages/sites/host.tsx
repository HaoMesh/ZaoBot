/* 宿主站点视图（工具型放开）：列出 nginx 实际加载的宿主站点，并原地启用 / 停用。
 *
 * 与面板自己的站点列表分开：这里管的是宿主目录（Debian 的 sites-available /
 * sites-enabled，或宝塔的 vhost 扁平目录）。启停只增删 sites-enabled 里的软链，
 * 不改写任何站点配置；「编辑配置」跳到文件页（文件页负责备份与再认证）。
 *
 * 所有写操作先确认：nginx reload 会影响这台机器上的全部站点。失败时后端会
 * 回滚并给出可照着处理的中文原因，页面只 toast、不刷新——失败后重画列表只会
 * 让人误以为盘面变了。
 *
 * 启停是长组请求：后端最多 nginx -t 30s + reload 30s，失败还会再 reload 一次
 * （约 90s）。默认 30s 超时会在后端还没做完时先 abort，形成「前端报失败、后端
 * 其实成功或正在回滚」的不确定状态，因此这里显式放宽到 120s。真的中断/超时时
 * 不刷新列表（保留操作前的数据），并在 toast 里说明实际状态可能已改变、让用户
 * 点「刷新」确认。 */

import { useState } from 'react'
import { Link } from 'react-router'
import {
  ArrowLeftIcon,
  Loader2Icon,
  RefreshCwIcon,
  ServerIcon,
} from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { EmptyState } from '@/components/empty-state'
import { PageHeader } from '@/components/page-header'
import { ResourceView } from '@/components/resource-view'
import { StatusLamp } from '@/components/status-lamp'
import { useConfirm } from '@/components/confirm-dialog'
import { ApiError } from '@/lib/api'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  errorText,
  hostSiteAction,
  hostSiteEditUrl,
  hostSiteStatus,
  useHostSites,
  type HostSite,
} from '@/lib/sites'

/* 后端最坏路径约 90s（nginx -t 30s + reload 30s + 失败后再 reload 30s），
 * 再留 30s 给进程启动与响应，避免默认 30s 在中途 abort。 */
const HOST_ACTION_TIMEOUT_MS = 120_000

/** 没拿到后端结论（网络中断 / 超时 / 调用方取消）时状态不确定：
 * 后端的 nginx -t 与 reload 可能已经成功，或正在回滚。4xx/5xx 业务错误
 * 与响应解析失败都意味着后端已经答复，属于明确失败。 */
function outcomeUncertain(error: unknown): boolean {
  return (
    error instanceof ApiError &&
    (error.kind === 'network' || error.kind === 'timeout' || error.kind === 'aborted')
  )
}

const SKELETON = (
  <div className="flex flex-col gap-2 p-4">
    {Array.from({ length: 5 }).map((_, index) => (
      <Skeleton key={index} className="h-7 w-full" />
    ))}
  </div>
)

const MOBILE_CELL =
  'max-[959px]:flex max-[959px]:w-full max-[959px]:items-start max-[959px]:justify-between max-[959px]:gap-3 ' +
  'max-[959px]:whitespace-normal max-[959px]:px-0 max-[959px]:py-1'
const MOBILE_VALUE = 'min-w-0 max-[959px]:flex-1 max-[959px]:text-right'

function MobileLabel({ children }: { children: React.ReactNode }) {
  return <span className="shrink-0 pt-0.5 text-xs text-ink-3 min-[960px]:hidden">{children}</span>
}

function layoutLabel(layout: string | null | undefined): string {
  if (layout === 'debian') return 'Debian：sites-available / sites-enabled'
  if (layout === 'split') return '分离目录：available / enabled'
  if (layout === 'flat') return '扁平目录：全部默认加载'
  return '未知布局'
}

/** 状态：扁平目录固定「默认加载」；普通文件放在 enabled 里时 enabled=true 但不可停用。 */
function HostStatus({ site, layout }: { site: HostSite; layout?: string | null }) {
  const status = hostSiteStatus(site, layout)
  if (status === 'flat') {
    return (
      <Badge variant="neutral" title="扁平目录里每个 .conf 都会被 include，没有启停入口">
        默认加载
      </Badge>
    )
  }
  return (
    <span className="flex min-w-0 flex-wrap items-center gap-1.5 whitespace-nowrap">
      <StatusLamp tone={status === 'enabled' ? 'ok' : 'off'} label={status === 'enabled' ? '已启用' : '未启用'} />
      {status === 'enabled' && !site.disableable ? (
        <Badge variant="warn" title="sites-enabled 里是普通文件；面板只删除自己创建的软链">
          普通文件，不能停用
        </Badge>
      ) : null}
      {status === 'disabled' && !site.enableable ? (
        <Badge variant="neutral" title="available 里没有对应的普通配置文件">
          源文件缺失
        </Badge>
      ) : null}
    </span>
  )
}

function ConfigPathCell({ site }: { site: HostSite }) {
  return (
    <span className="flex min-w-0 flex-col gap-1">
      <code
        className="mono max-w-full break-all rounded bg-muted px-1 py-0.5 text-xs"
        title={site.config_path}
      >
        {site.config_path || '—'}
      </code>
      {site.config_exists === false ? (
        <Badge
          variant="danger"
          className="self-start"
          title="文件不存在、不可读或为悬空软链；面板不会编辑它，停用仍可移除启用项"
        >
          配置不可读
        </Badge>
      ) : null}
      {site.zaobot_managed ? (
        <Badge variant="neutral" className="self-start" title="文件头含「由 ZaoBot 生成」">
          面板生成
        </Badge>
      ) : null}
    </span>
  )
}

function TypeRootCell({ site }: { site: HostSite }) {
  const names = Array.isArray(site.server_names) ? site.server_names : []
  return (
    <span className="flex min-w-0 flex-col items-start gap-1">
      <span className="mono max-w-full truncate text-xs text-ink-3" title={names.join('、') || '配置里没有 server_name'}>
        {names.length ? names.join('、') : '—'}
      </span>
      {site.root ? (
        <code className="mono max-w-full truncate rounded bg-muted px-1 py-0.5 text-[11px]" title={site.root}>
          {site.root}
        </code>
      ) : (
        <span className="text-xs text-ink-3">—</span>
      )}
    </span>
  )
}

function HostActions({
  site,
  busyKey,
  onToggle,
}: {
  site: HostSite
  busyKey: string | null
  onToggle: (site: HostSite, action: 'enable' | 'disable') => void
}) {
  /* 配置读不到（缺失 / 权限 / 悬空链）时不给编辑入口：文件页必然报错。
   * 启停不受影响——尤其停用悬空软链仍是有效的清理动作。旧接口缺字段
   * 按「可读」处理，与 v1 行为一致。 */
  const editUrl = site.config_exists === false ? null : hostSiteEditUrl(site)
  const action = hostSiteAction(site)
  const key = action ? site.domain + ':' + action : ''
  const busy = Boolean(action && busyKey === key)

  return (
    <div className="flex flex-wrap items-center gap-1">
      {editUrl ? (
        <Button asChild size="sm" variant="outline" className="h-[28px] max-[959px]:h-[36px]">
          <Link to={editUrl}>编辑配置</Link>
        </Button>
      ) : null}
      {action ? (
        <Button
          size="sm"
          className="h-[28px] max-[959px]:h-[36px] disabled:pointer-events-auto"
          disabled={Boolean(busyKey)}
          onClick={() => onToggle(site, action)}
        >
          {busy ? (
            <>
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
              {action === 'enable' ? '启用中…' : '停用中…'}
            </>
          ) : action === 'enable' ? (
            '启用'
          ) : (
            '停用'
          )}
        </Button>
      ) : null}
    </div>
  )
}

export function HostSitesView({ onBack }: { onBack: () => void }) {
  const { api } = useServices()
  const query = useHostSites(true)
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [busyKey, setBusyKey] = useState<string | null>(null)

  const data = query.data
  const items = data && Array.isArray(data.items) ? data.items : []
  const layout = data?.layout ?? null
  const refreshing = query.isFetching && Boolean(data)
  const enabledRoot = data?.enabled_root || 'sites-enabled'

  async function toggle(site: HostSite, action: 'enable' | 'disable') {
    if (busyKey) return
    const enable = action === 'enable'
    const confirmed = await confirm({
      title: (enable ? '启用 ' : '停用 ') + site.domain,
      body: enable ? (
        <>
          会在 <code className="mono break-all rounded bg-muted px-1">{enabledRoot}</code>{' '}
          里建一条指向配置文件的软链，然后 <code className="mono">nginx -t</code> 并{' '}
          <code className="mono">systemctl reload nginx</code>。reload 会影响这台机器上的全部 nginx 站点。
          失败会自动撤销这次改动。
        </>
      ) : (
        <>
          会删除 <code className="mono break-all rounded bg-muted px-1">{enabledRoot}</code>{' '}
          里的启用软链（不删配置文件），然后 <code className="mono">nginx -t</code> 并{' '}
          <code className="mono">systemctl reload nginx</code>。reload 会影响这台机器上的全部 nginx 站点。
          失败会自动恢复原软链。
        </>
      ),
      confirmLabel: enable ? '启用' : '停用',
      tone: enable ? 'default' : 'danger',
    })
    if (!confirmed) return

    const key = site.domain + ':' + action
    setBusyKey(key)
    const verb = enable ? '启用' : '停用'
    try {
      await api.post(
        '/sites/host/' + encodeURIComponent(site.domain) + '/' + action,
        undefined,
        { timeoutMs: HOST_ACTION_TIMEOUT_MS },
      )
      toast.success((enable ? '已启用 ' : '已停用 ') + site.domain)
      await query.refetch()
    } catch (caught) {
      /* 不刷新：保留操作前的数据，避免误显示成「已变更」。
       * 但网络错误 / 超时时后端可能已经落盘，只是答复没送达——文案必须区分，
       * 否则用户会以为「没成功」而重复操作。 */
      if (outcomeUncertain(caught)) {
        toast.error(
          verb + ' ' + site.domain + ' 的请求中断：' + errorText(caught) +
          '。后端可能已完成或正在回滚，实际状态可能已改变，请点「刷新」确认。',
        )
      } else {
        toast.error(verb + ' ' + site.domain + ' 失败：' + errorText(caught))
      }
    } finally {
      setBusyKey(null)
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <PageHeader
        title="宿主站点"
        icon={ServerIcon}
        description={
          <>
            nginx 正在加载的宿主站点，不是面板自己的站点目录。启停只增删{' '}
            <code className="mono break-all rounded bg-muted px-1">{enabledRoot}</code>{' '}
            里的软链；配置文件、证书与站点文件都留在原地，卸载面板也不会动它们。
          </>
        }
        actions={
          <>
            <Button variant="outline" size="sm" onClick={onBack}>
              <ArrowLeftIcon data-icon="inline-start" />
              面板站点
            </Button>
            <Button variant="outline" size="sm" disabled={refreshing} onClick={() => void query.refetch()}>
              {refreshing ? (
                <Loader2Icon data-icon="inline-start" className="animate-spin" />
              ) : (
                <RefreshCwIcon data-icon="inline-start" />
              )}
              刷新
            </Button>
          </>
        }
      />

      {data?.message ? (
        <Alert variant="warning">
          <AlertTitle>没有可列的宿主站点</AlertTitle>
          <AlertDescription>{data.message}</AlertDescription>
        </Alert>
      ) : null}

      <Card className="gap-0 py-0">
        <div className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-3">
          <div className="flex min-w-0 items-baseline gap-2">
            <h2>宿主站点</h2>
            {data ? <span className="text-xs text-ink-3">{items.length} 个</span> : null}
          </div>
          {data?.layout ? (
            <Badge variant="neutral" title={layoutLabel(data.layout)}>
              {layoutLabel(data.layout)}
            </Badge>
          ) : null}
        </div>

        <ResourceView query={query} skeleton={SKELETON}>
          {() =>
            items.length ? (
              <Table className="[table-layout:fixed] max-[959px]:block">
                <TableHeader className="max-[959px]:hidden">
                  <TableRow className="hover:bg-transparent">
                    <TableHead className="h-9 w-[18%] bg-muted px-3.5 text-xs font-semibold text-ink-2">域名</TableHead>
                    <TableHead className="h-9 w-[22%] bg-muted px-3.5 text-xs font-semibold text-ink-2">类型 / 根目录</TableHead>
                    <TableHead className="h-9 w-[16%] bg-muted px-3.5 text-xs font-semibold text-ink-2">状态</TableHead>
                    <TableHead className="h-9 w-[26%] bg-muted px-3.5 text-xs font-semibold text-ink-2">配置路径</TableHead>
                    <TableHead className="h-9 w-[18%] bg-muted px-3.5 text-xs font-semibold text-ink-2">操作</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2.5 max-[959px]:p-3 max-[959px]:[&_tr:last-child]:border">
                  {items.map((site) => (
                    <TableRow
                      key={site.domain}
                      className="max-[959px]:block max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3.5"
                    >
                      <TableCell className="px-3.5 py-2.5 align-middle font-medium max-[959px]:block max-[959px]:whitespace-normal max-[959px]:px-0 max-[959px]:pt-0 max-[959px]:pb-2">
                        <span className="mono block min-w-0 truncate" title={site.domain}>
                          {site.domain}
                        </span>
                      </TableCell>
                      <TableCell className={'px-3.5 py-2.5 ' + MOBILE_CELL}>
                        <MobileLabel>类型 / 根目录</MobileLabel>
                        <span className={MOBILE_VALUE}><TypeRootCell site={site} /></span>
                      </TableCell>
                      <TableCell className={'px-3.5 py-2.5 ' + MOBILE_CELL}>
                        <MobileLabel>状态</MobileLabel>
                        <span className={MOBILE_VALUE}><HostStatus site={site} layout={layout} /></span>
                      </TableCell>
                      <TableCell className={'px-3.5 py-2.5 ' + MOBILE_CELL}>
                        <MobileLabel>配置路径</MobileLabel>
                        <span className={MOBILE_VALUE}><ConfigPathCell site={site} /></span>
                      </TableCell>
                      <TableCell className={'px-3.5 py-2.5 ' + MOBILE_CELL}>
                        <MobileLabel>操作</MobileLabel>
                        <div className="flex min-w-0 max-[959px]:flex-1 max-[959px]:justify-end">
                          <HostActions site={site} busyKey={busyKey} onToggle={(item, action) => void toggle(item, action)} />
                        </div>
                      </TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            ) : (
              <div className="p-4">
                <EmptyState
                  icon={ServerIcon}
                  title="宿主站点目录里没有站点"
                  body="探测到的目录里没有合法的 <域名>.conf。可以在文件管理中直接编辑宿主配置，或确认 nginx 的 include 指向了哪个目录。"
                />
              </div>
            )
          }
        </ResourceView>
      </Card>

      {confirmDialog}
    </div>
  )
}
