/* 网站列表：宝塔式类型页签 + 搜索 + 站点表格（<960 自动收成卡片）。
 *
 * 页签只过滤 kind，不是独立存储（ADR-024 §2.1）；PHP / 反向代理 / HTML 三个可用类型
 * 留在页签条里，Java / Node / Go / Python / 其他收进「更多类型」并明确标注未上线，
 * 避免一排死页签占满整行。?type= 的语义保持不变：可用值原样进入地址，非法值回落 PHP，
 * 未上线类型的深链接仍然给出「尚未上线」空态。
 *
 * 搜索只过滤已经加载的列表（域名、别名、根目录），不发新请求；地址里不写搜索词，
 * 因此刷新/前进后退不会产生新的 URL 状态。 */

import { useState, type ReactNode } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { Link } from 'react-router'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { EmptyState } from '@/components/empty-state'
import { ResourceView } from '@/components/resource-view'
import {
  ChevronDownIcon,
  GlobeIcon,
  Loader2Icon,
  PlusIcon,
  RefreshCwIcon,
  SearchIcon,
  ServerIcon,
  ShieldCheckIcon,
  UploadIcon,
  XIcon,
} from 'lucide-react'
import type { Cert } from '@/lib/certs'
import {
  SITE_TABS,
  UNAVAILABLE_TEXT,
  countByTab,
  siteKind,
  siteMatchesSearch,
  siteMatchesTab,
  siteSslStatus,
  siteRedirectLabel,
  siteTypeLabel,
  type SitesListResponse,
  type Site,
  type SiteKind,
  type SslLookupState,
  type SslTone,
} from '@/lib/sites'
import { DomainCell, SiteActions, SiteStatus, type SiteBusy } from './actions'

const PRIMARY_TABS = SITE_TABS.filter((tab) => tab.available)
const MORE_TABS = SITE_TABS.filter((tab) => !tab.available)

const LIST_SKELETON = (
  <Card className="gap-0 py-0">
    <div className="flex flex-col gap-2 p-4">
      {Array.from({ length: 6 }).map((_, index) => <Skeleton key={index} className="h-7 w-full" />)}
    </div>
  </Card>
)

function EmptyValue() {
  return <span className="text-ink-3">—</span>
}

const SSL_TONE_CLASS: Record<SslTone, string> = {
  ok: 'text-ok',
  warn: 'text-warn',
  danger: 'text-danger',
  neutral: 'text-ink-2',
  muted: 'text-ink-3',
}

/** SSL 证书列（F-19）：状态来自证书库；查询没就绪时只显示 —，不猜「无证书」。
 * F-19b：整格指向详情 HTTPS 页签（纯 HTTP 也去设置），点击不触发行点击。 */
function SslCell({
  site,
  certs,
  certsState,
}: {
  site: Site
  certs: Cert[] | null
  certsState: SslLookupState
}) {
  const status = siteSslStatus(site, certs, certsState)
  return (
    <Link
      to={'/sites/' + encodeURIComponent(site.domain) + '?tab=https'}
      title={status.title + '；点击管理 HTTPS'}
      data-tone={status.tone}
      className={
        'block min-w-0 truncate underline-offset-4 hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary ' +
        SSL_TONE_CLASS[status.tone]
      }
    >
      {status.label}
    </Link>
  )
}

/** 根目录列：mono 样式不变，整段指向文件页（clean URL ?path=）。 */
function rootCell(value: string | null | undefined) {
  if (!value) return <EmptyValue />
  return (
    <code className="mono inline-block max-w-full truncate rounded bg-muted px-1 py-0.5 text-xs">
      <Link
        to={'/files?path=' + encodeURIComponent(value)}
        title="在文件管理中打开"
        className="text-primary underline-offset-4 hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
      >
        {value}
      </Link>
    </code>
  )
}

/** 类型列：类型标签 + PHP 版本/反代目标/重定向，不额外占一列。 */
function TypeCell({ site }: { site: Site }) {
  const kind = siteKind(site)
  const version = kind === 'php' ? site.php_version : null
  const upstream = kind === 'proxy' ? site.proxy_upstream : null
  const redirect = siteRedirectLabel(site)
  return (
    <span className="flex min-w-0 flex-col items-start gap-1">
      <Badge variant="outline">{siteTypeLabel(site)}</Badge>
      {redirect ? (
        <Badge variant="warn" className="max-w-full" title={redirect}>
          <span className="truncate">{site.redirect_status === 302 ? '302' : '301'} 重定向</span>
        </Badge>
      ) : null}
      {version ? (
        <span className="mono max-w-full truncate text-xs text-ink-3" title={'PHP ' + version}>
          {version}
        </span>
      ) : null}
      {upstream ? (
        <code className="mono max-w-full truncate rounded bg-muted px-1 py-0.5 text-[11px]" title={upstream}>
          {upstream}
        </code>
      ) : null}
    </span>
  )
}

function MobileLabel({ children }: { children: ReactNode }) {
  return <span className="shrink-0 pt-0.5 text-xs text-ink-3 min-[960px]:hidden">{children}</span>
}

const MOBILE_CELL =
  'max-[959px]:flex max-[959px]:w-full max-[959px]:items-start max-[959px]:justify-between max-[959px]:gap-3 ' +
  'max-[959px]:whitespace-normal max-[959px]:px-0 max-[959px]:py-1'
const MOBILE_VALUE = 'min-w-0 max-[959px]:flex-1 max-[959px]:text-right'

function SiteSearch({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  return (
    <div className="relative w-full sm:max-w-xs">
      <SearchIcon
        className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-ink-3"
        aria-hidden="true"
      />
      <Input
        className="pr-8 pl-8"
        value={value}
        placeholder="搜索域名、别名或根目录"
        aria-label="搜索站点"
        autoComplete="off"
        spellCheck={false}
        onChange={(event) => onChange(event.target.value)}
      />
      {value ? (
        <Button
          variant="ghost"
          size="icon-xs"
          className="absolute top-1/2 right-1 -translate-y-1/2"
          aria-label="清空搜索"
          title="清空搜索"
          onClick={() => onChange('')}
        >
          <XIcon />
        </Button>
      ) : null}
    </div>
  )
}

function MoreTypes({
  current,
  available,
}: {
  current: { id: SiteKind; label: string }
  available: boolean
}) {
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button
          variant="outline"
          size="sm"
          className="h-8 max-[959px]:h-10"
          title="更多站点类型（尚未上线）"
        >
          {!available ? (
            <Badge variant="neutral" className="max-w-[8rem] truncate">
              {current.label}
            </Badge>
          ) : null}
          更多类型
          <ChevronDownIcon data-icon="inline-end" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-52">
        <DropdownMenuGroup>
          {MORE_TABS.map((item) => (
            <DropdownMenuItem key={item.id} disabled>
              <span>{item.label}</span>
              <Badge variant="muted" className="ml-auto">未上线</Badge>
            </DropdownMenuItem>
          ))}
        </DropdownMenuGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

export interface SitesListViewProps {
  type: SiteKind
  query: UseQueryResult<SitesListResponse>
  /** 证书库列表：页面层只查一次，逐行复用（F-19）。 */
  certs: Cert[] | null
  certsState: SslLookupState
  reason: string | null
  busy: SiteBusy | null
  containerNames: Set<string> | null
  containersLoading: boolean
  onCreate: () => void
  onTypeChange: (value: string) => void
  onImport: () => void
  onRefresh: () => void
  onGoEnv: () => void
  onCerts: () => void
  onEnable: (site: Site) => void
  onDisable: (site: Site) => void
  onEdit: (site: Site) => void
  onRemove: (site: Site) => void
}

export function SitesListView({
  type,
  query,
  certs,
  certsState,
  reason,
  busy,
  containerNames,
  containersLoading,
  onCreate,
  onTypeChange,
  onImport,
  onRefresh,
  onGoEnv,
  onCerts,
  onEnable,
  onDisable,
  onEdit,
  onRemove,
}: SitesListViewProps) {
  const [search, setSearch] = useState('')
  const data = query.data
  const items = data && Array.isArray(data.items) ? data.items : []
  const adopted = data ? Boolean(data.adopted) : false
  const refreshing = query.isFetching && Boolean(data)
  const tab = SITE_TABS.find((item) => item.id === type) || SITE_TABS[0]
  const available = tab.available
  const mine = items.filter((site) => siteMatchesTab(site, type))
  const searching = search.trim().length > 0
  const filtered = searching ? mine.filter((site) => siteMatchesSearch(site, search)) : mine

  function containerMissing(site: Site): boolean {
    if (!site || site.origin !== 'docker' || !site.container || !site.container.name) return false
    if (!containerNames) return false
    return !containerNames.has(site.container.name)
  }

  function emptyState() {
    if (searching) {
      return (
        <EmptyState
          icon={SearchIcon}
          title="没有匹配的站点"
          body="换个域名、别名或根目录关键字，或清空搜索。"
          action={
            <Button variant="outline" size="sm" onClick={() => setSearch('')}>
              清空搜索
            </Button>
          }
        />
      )
    }
    if (!adopted) {
      return (
        <EmptyState
          icon={ServerIcon}
          title="面板还没有纳管 nginx，所以这里还没有站点。"
          body="纳管之后才能新建、编辑或停用站点。"
          action={
            <Button variant="outline" size="sm" onClick={onGoEnv}>
              <ServerIcon data-icon="inline-start" />
              去环境纳管
            </Button>
          }
        />
      )
    }
    if (items.length === 0) {
      return (
        <EmptyState
          icon={GlobeIcon}
          title="还没有站点。"
          body="新建一个 PHP、反向代理或 HTML 站点，或从宿主导入现有配置。"
          action={
            <Button
              variant="default"
              size="sm"
              disabled={Boolean(reason)}
              title={reason || undefined}
              className="disabled:pointer-events-auto"
              onClick={onCreate}
            >
              <PlusIcon data-icon="inline-start" />
              新建站点
            </Button>
          }
        />
      )
    }
    return (
      <EmptyState
        icon={GlobeIcon}
        title="这个类型下还没有站点。"
        body="其他类型可在上方页签查看。"
        action={
          <Button
            variant="default"
            size="sm"
            disabled={Boolean(reason)}
            title={reason || undefined}
            className="disabled:pointer-events-auto"
            onClick={onCreate}
          >
            <PlusIcon data-icon="inline-start" />
            新建站点
          </Button>
        }
      />
    )
  }

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div className="min-w-0">
          <h1>网站</h1>
          <p className="mt-1 max-w-[75ch] text-sm text-ink-3">
            面板管理的 nginx 站点。新建、编辑、启停与删除都走内置剧本，执行会记入执行记录。
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {available ? (
            <Button
              variant="default"
              size="sm"
              disabled={Boolean(reason)}
              title={reason || undefined}
              className="disabled:pointer-events-auto"
              onClick={onCreate}
            >
              <PlusIcon data-icon="inline-start" />
              新建站点
            </Button>
          ) : null}
          <Button
            variant="outline"
            size="sm"
            disabled={Boolean(reason)}
            title={reason || undefined}
            className="disabled:pointer-events-auto"
            onClick={onImport}
          >
            <UploadIcon data-icon="inline-start" />
            导入站点
          </Button>
          <Button variant="outline" size="sm" onClick={onCerts}>
            <ShieldCheckIcon data-icon="inline-start" />
            证书库
          </Button>
          {/* 工具型放开：宿主站点原地启停，与面板自己的站点目录分开。 */}
          <Button asChild variant="outline" size="sm">
            <Link to="/sites?view=host">
              <ServerIcon data-icon="inline-start" />
              宿主站点
            </Link>
          </Button>
          <Button variant="outline" size="sm" disabled={refreshing} onClick={onRefresh}>
            {refreshing ? (
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
            ) : (
              <RefreshCwIcon data-icon="inline-start" />
            )}
            刷新
          </Button>
        </div>
      </div>

      <Tabs value={type} onValueChange={onTypeChange}>
        <div className="flex items-end gap-2 border-b border-border">
          <TabsList
            variant="line"
            aria-label="网站类型"
            className="h-auto w-fit min-w-0 max-w-[calc(100%-84px)] flex-none justify-start gap-0 overflow-x-auto rounded-none border-0 bg-transparent p-0 [scrollbar-width:none] max-[959px]:min-h-[40px]"
          >
            {PRIMARY_TABS.map((item) => {
              const count = data ? countByTab(items, item.id) : undefined
              return (
                <TabsTrigger
                  key={item.id}
                  value={item.id}
                  className="h-10 flex-none gap-1.5 rounded-none border-0 px-4 text-sm whitespace-nowrap after:bottom-[-1px] after:h-[2px] max-[959px]:h-[40px]"
                >
                  {item.label}
                  {count !== undefined ? (
                    <Badge variant="neutral" className="num h-5 min-w-5 justify-center px-1 text-[11px]">
                      {count}
                    </Badge>
                  ) : null}
                </TabsTrigger>
              )
            })}
          </TabsList>
          <div className="shrink-0 pb-1">
            <MoreTypes current={tab} available={available} />
          </div>
        </div>
      </Tabs>

      {data && !data.adopted ? (
        <Alert variant="warning">
          <AlertTitle>面板还没有纳管 nginx，站点只能看不能改。</AlertTitle>
          <AlertDescription>新建、导入、编辑、启停与删除会保持禁用，直到完成纳管。</AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={onGoEnv}>去环境纳管</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {!available ? (
        <Card className="gap-0 py-0">
          <div className="p-4">
            <EmptyState
              icon={ServerIcon}
              title={'「' + tab.label + '」尚未上线'}
              body={UNAVAILABLE_TEXT + ' Java / Node / Go / Python / 其他项目已收进「更多类型」。'}
            />
          </div>
        </Card>
      ) : query.data === undefined && query.isPending ? (
        LIST_SKELETON
      ) : (
        <Card className="gap-0 py-0">
          <div className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-3">
            <div className="flex min-w-0 items-baseline gap-2">
              <h2>{tab.label}</h2>
              {data ? (
                <span className="text-xs text-ink-3">
                  {searching ? filtered.length + ' / ' + mine.length + ' 个' : filtered.length + ' 个'}
                </span>
              ) : null}
            </div>
            <SiteSearch value={search} onChange={setSearch} />
          </div>

          <ResourceView query={query} skeleton={LIST_SKELETON}>
            {() => (
              <div className="flex flex-col">
                <p className="border-b px-4 py-2 text-xs text-ink-3">
                  这里只列面板自己管的站点（
                  <code className="mono break-all rounded bg-muted px-1 py-0.5">{data && data.root ? data.root : '—'}</code>
                  ）。宿主原有的站点可以点「导入站点」复制进来——只复制配置，证书与站点文件留在原地。
                </p>
                {filtered.length > 0 ? (
                  <Table className="[table-layout:fixed] max-[959px]:block">
                    <TableHeader className="max-[959px]:hidden">
                      <TableRow className="hover:bg-transparent">
                        <TableHead className="h-9 w-[19%] bg-muted px-3.5 text-xs font-semibold text-ink-2">域名</TableHead>
                        <TableHead className="h-9 w-[12%] bg-muted px-3.5 text-xs font-semibold text-ink-2">类型</TableHead>
                        <TableHead className="h-9 w-[15%] bg-muted px-3.5 text-xs font-semibold text-ink-2">状态</TableHead>
                        <TableHead className="h-9 w-[20%] bg-muted px-3.5 text-xs font-semibold text-ink-2">根目录</TableHead>
                        <TableHead className="h-9 w-[14%] bg-muted px-3.5 text-xs font-semibold text-ink-2">证书</TableHead>
                        <TableHead className="h-9 w-[190px] bg-muted px-3.5 text-xs font-semibold text-ink-2">操作</TableHead>
                      </TableRow>
                    </TableHeader>
                    <TableBody className="max-[959px]:flex max-[959px]:flex-col max-[959px]:gap-2.5 max-[959px]:p-3 max-[959px]:[&_tr:last-child]:border">
                      {filtered.map((site) => (
                        <TableRow
                          key={site.domain}
                          className="max-[959px]:block max-[959px]:rounded-lg max-[959px]:border max-[959px]:border-border max-[959px]:bg-card max-[959px]:p-3.5"
                        >
                          <TableCell className="px-3.5 py-2.5 align-middle max-[959px]:block max-[959px]:whitespace-normal max-[959px]:px-0 max-[959px]:pt-0 max-[959px]:pb-2">
                            <DomainCell site={site} />
                          </TableCell>
                          <TableCell className={'px-3.5 py-2.5 ' + MOBILE_CELL}>
                            <MobileLabel>类型</MobileLabel>
                            <span className={MOBILE_VALUE}><TypeCell site={site} /></span>
                          </TableCell>
                          <TableCell className={'px-3.5 py-2.5 ' + MOBILE_CELL}>
                            <MobileLabel>状态</MobileLabel>
                            <span className={MOBILE_VALUE}>
                              <SiteStatus site={site} containerMissing={containerMissing(site)} />
                            </span>
                          </TableCell>
                          <TableCell className={'px-3.5 py-2.5 ' + MOBILE_CELL}>
                            <MobileLabel>根目录</MobileLabel>
                            <span className={MOBILE_VALUE}>{rootCell(site.root)}</span>
                          </TableCell>
                          <TableCell className={'px-3.5 py-2.5 ' + MOBILE_CELL}>
                            <MobileLabel>证书</MobileLabel>
                            <span className={MOBILE_VALUE}>
                              <SslCell site={site} certs={certs} certsState={certsState} />
                            </span>
                          </TableCell>
                          <TableCell className={'px-3.5 py-2.5 ' + MOBILE_CELL}>
                            <MobileLabel>操作</MobileLabel>
                            <div className="flex min-w-0 max-[959px]:flex-1 max-[959px]:justify-end">
                              <SiteActions
                                site={site}
                                gateReason={reason}
                                busy={busy}
                                detailHref={'/sites/' + encodeURIComponent(site.domain)}
                                onEnable={onEnable}
                                onDisable={onDisable}
                                onEdit={onEdit}
                                onRemove={onRemove}
                              />
                            </div>
                          </TableCell>
                        </TableRow>
                      ))}
                    </TableBody>
                  </Table>
                ) : (
                  <div className="p-4">{emptyState()}</div>
                )}
                {containersLoading ? (
                  <p className="border-t px-4 py-2 text-xs text-ink-3" role="status">
                    正在核对容器状态…
                  </p>
                ) : null}
              </div>
            )}
          </ResourceView>
        </Card>
      )}
    </div>
  )
}
