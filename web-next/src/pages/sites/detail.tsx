/* 站点详情（F-18）：五个页签走地址 `?tab=overview|https|logs|backup|snippets`，
 * 缺省 overview；非法值退回 overview 并 toast 一次，同时把地址改回合法值。
 *
 * 页签切换用 replace:true（不新增历史，后退仍回列表入口）；数据按页签懒加载：
 * 只有激活页签的组件挂载、发请求，切回已加载页签走 TanStack Query 缓存。
 * 概览保留既有事实 / 外部依赖 / 启停删行为，只是包进概述页签。 */

import { useEffect, useRef } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { Link, useNavigate, useSearchParams } from 'react-router'
import { GlobeIcon } from 'lucide-react'
import { Alert, AlertAction, AlertTitle } from '@/components/ui/alert'
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbLink,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
} from '@/components/ui/breadcrumb'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { EmptyState } from '@/components/empty-state'
import { KeyValue, type KeyValueItem } from '@/components/key-value'
import { ResourceView } from '@/components/resource-view'
import { clearContextSelection, setContextSelection } from '@/lib/context'
import { toast } from '@/lib/toast'
import type { RunRecord } from '@/lib/runs'
import {
  configDir,
  dateTime,
  groupDeps,
  isNotFound,
  parsePanelMeta,
  useSiteDeps,
  type ImportDep,
  type Site,
  type SiteSpecMeta,
  type SitesListResponse,
} from '@/lib/sites'
import { SITE_DETAIL_TABS, normalizeSiteTab } from '@/lib/site-ext'
import { ListenCodes, SiteActions, SiteStatus, type SiteBusy } from './actions'
import { DetailHttps } from './detail-https'
import { DetailLogs } from './detail-logs'
import { DetailBackup } from './detail-backup'
import { DetailSnippets } from './detail-snippets'

function detailItems(site: Site): KeyValueItem[] {
  const names = Array.isArray(site.server_names) ? site.server_names : []
  const root = site.root ? String(site.root) : ''
  const configDirPath = configDir(site.config_path)
  const items: KeyValueItem[] = [
    { k: '域名', v: site.domain, mono: true },
    {
      k: '别名',
      v: names.length
        ? (
          <span className="flex flex-wrap gap-1.5">
            {names.map((name, index) => <span key={index} className="mono">{name}</span>)}
          </span>
        )
        : null,
    },
    { k: '状态', v: <SiteStatus site={site} /> },
    {
      k: '根目录',
      v: root
        ? (
          <span className="flex min-w-0 flex-col gap-1">
            <Link
              to={'/files?path=' + encodeURIComponent(root)}
              className="mono break-all text-primary underline-offset-4 hover:underline"
              title="在文件页打开根目录；可右键修改权限"
            >
              {root}
            </Link>
            <span className="text-xs text-ink-3">在文件页打开，可查看/修改目录权限</span>
          </span>
        )
        : null,
    },
    {
      k: '配置文件路径',
      v: site.config_path
        ? (
          <Link
            to={
              '/files?path=' + encodeURIComponent(configDirPath || '/') +
              '&edit=' + encodeURIComponent(site.config_path)
            }
            className="mono break-all text-primary underline-offset-4 hover:underline"
            title="在文件页打开站点配置"
          >
            {site.config_path}
          </Link>
        )
        : null,
    },
    { k: '监听', v: <ListenCodes listen={site.listen} /> },
    { k: '大小', v: site.bytes == null ? null : site.bytes + ' 字节' },
    {
      k: '最后修改',
      v: site.modified_at
        ? (
          <time dateTime={new Date(site.modified_at * 1000).toISOString()} title={dateTime(site.modified_at)}>
            {dateTime(site.modified_at)}
          </time>
        )
        : null,
    },
    { k: '访问日志', v: site.access_log || null, mono: true },
    { k: '错误日志', v: site.error_log || null, mono: true },
    { k: '是否由面板创建', v: site.created_by_zaobot ? '是' : '否' },
  ]
  if (site.redirect_target) {
    items.push({
      k: '重定向',
      v: (site.redirect_status === 302 ? '302 临时' : '301 永久') + ' → ' + site.redirect_target,
      mono: true,
    })
  }
  if (site.spa) items.push({ k: '伪静态', v: 'SPA 回退到 index.html' })
  return items
}

export interface SiteDetailViewProps {
  domain: string
  detail: UseQueryResult<Site>
  list: UseQueryResult<SitesListResponse>
  reason: string | null
  busy: SiteBusy | null
  onGoEnv: () => void
  onEnable: (site: Site) => void
  onDisable: (site: Site) => void
  onEdit: (site: Site) => void
  onRemove: (site: Site) => void
  onReport: (run: RunRecord) => void
}

export function SiteDetailView({
  domain,
  detail,
  list,
  reason,
  busy,
  onGoEnv,
  onEnable,
  onDisable,
  onEdit,
  onRemove,
  onReport,
}: SiteDetailViewProps) {
  const navigate = useNavigate()
  const [searchParams, setSearchParams] = useSearchParams()
  const adopted = list.data ? Boolean(list.data.adopted) : false
  const rawTab = searchParams.get('tab')
  const tab = normalizeSiteTab(rawTab)
  /* 规格预览（zaobot-meta）只有概览与 HTTPS 需要：其它页签不发这个请求。 */
  const deps = useSiteDeps(
    domain,
    detail.data?.config_path,
    tab === 'overview' || tab === 'https',
  )
  const preview = deps.data
  const groups = preview ? groupDeps(preview.deps) : []
  const depCount = preview && Array.isArray(preview.deps) ? preview.deps.length : 0
  const generator = preview?.generator?.label || '未识别到第三方面板'
  const siteRoot = list.data?.root || ''

  const toastedTab = useRef<string | null>(null)

  /* 非法 tab：退回 overview、替换地址（不新增历史），每条非法值只 toast 一次。 */
  useEffect(() => {
    if (rawTab == null) return
    if (rawTab === '') {
      const next = new URLSearchParams(searchParams)
      next.delete('tab')
      setSearchParams(next, { replace: true })
      return
    }
    if (rawTab === tab) return
    if (toastedTab.current !== rawTab) {
      toastedTab.current = rawTab
      toast.error('未知的页签「' + rawTab + '」，已回到概览。')
    }
    const next = new URLSearchParams(searchParams)
    next.set('tab', tab)
    setSearchParams(next, { replace: true })
  }, [rawTab, tab, searchParams, setSearchParams])

  function selectTab(value: string) {
    const next = new URLSearchParams(searchParams)
    next.set('tab', normalizeSiteTab(value))
    setSearchParams(next, { replace: true })
  }

  useEffect(() => {
    setContextSelection({ kind: 'site', id: domain, label: '站点 ' + domain })
    return () => clearContextSelection('site')
  }, [domain])

  const spec: SiteSpecMeta | null = preview ? parsePanelMeta(preview.content) : null
  const specLoading = Boolean(detail.data?.config_path) && !deps.data && !deps.isError

  const heading = (
    <div className="flex flex-col gap-2">
      <Breadcrumb>
        <BreadcrumbList>
          <BreadcrumbItem>
            <BreadcrumbLink asChild>
              <Link to="/sites">网站</Link>
            </BreadcrumbLink>
          </BreadcrumbItem>
          <BreadcrumbSeparator />
          <BreadcrumbItem>
            <BreadcrumbPage className="mono min-w-0 truncate" title={domain}>{domain}</BreadcrumbPage>
          </BreadcrumbItem>
        </BreadcrumbList>
      </Breadcrumb>
      <div className="flex flex-wrap items-start justify-between gap-4">
        <h1 className="mono min-w-0 break-all" title={domain}>{domain}</h1>
        <div className="flex shrink-0 items-center gap-2">
          {detail.data ? (
            <SiteActions
              site={detail.data}
              gateReason={reason}
              busy={busy}
              onEnable={onEnable}
              onDisable={onDisable}
              onEdit={onEdit}
              onRemove={onRemove}
            />
          ) : null}
        </div>
      </div>
    </div>
  )

  if (isNotFound(detail.error)) {
    return (
      <div className="flex flex-col gap-4">
        {heading}
        <Card>
          <div className="p-4">
            <EmptyState
              icon={GlobeIcon}
              title="没有这个站点"
              body="它可能刚被删除，或者域名拼错了。"
              action={
                <Button variant="default" size="sm" onClick={() => navigate('/sites')}>回列表</Button>
              }
            />
          </div>
        </Card>
      </div>
    )
  }

  return (
    <div className="flex flex-col gap-4">
      {heading}

      {list.data && !adopted ? (
        <Alert variant="warning">
          <AlertTitle>面板还没有纳管 nginx，站点只能看不能改。</AlertTitle>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={onGoEnv}>去环境纳管</Button>
          </AlertAction>
        </Alert>
      ) : null}

      <Tabs value={tab} onValueChange={selectTab}>
        <TabsList
          variant="line"
          aria-label="站点详情页签"
          className="h-auto w-full max-w-full justify-start gap-0 overflow-x-auto rounded-none border-b border-border bg-transparent p-0 [scrollbar-width:none] max-[959px]:min-h-[40px]"
        >
          {SITE_DETAIL_TABS.map((item) => (
            <TabsTrigger
              key={item.id}
              value={item.id}
              className="h-10 shrink-0 rounded-none border-0 px-4 text-sm whitespace-nowrap after:bottom-[-1px] after:h-[2px] max-[959px]:h-[40px]"
            >
              {item.label}
            </TabsTrigger>
          ))}
        </TabsList>
      </Tabs>

      {tab === 'overview' ? (
        <>
          <Card className="gap-0 py-0">
            <div className="flex min-h-10 flex-wrap items-center justify-between gap-2 border-b px-4 py-2">
              <h2>站点信息</h2>
              <span className="text-xs text-ink-3">HTTPS、日志、备份与片段在上方页签。</span>
            </div>
            <ResourceView query={detail} skeleton={<div className="p-4"><Skeleton className="h-40 w-full" /></div>}>
              {(site) => (
                <div className="p-4">
                  <KeyValue items={detailItems(site)} columns={2} />
                </div>
              )}
            </ResourceView>
          </Card>

          {detail.data ? (
            <Card className="gap-0 py-0">
              <div className="flex min-h-10 flex-wrap items-center justify-between gap-2 border-b px-4 py-2">
                <div className="flex min-w-0 items-baseline gap-2">
                  <h2>外部依赖</h2>
                  <span className="text-xs text-ink-3">{depCount} 项</span>
                </div>
                <span className="text-xs text-ink-3">生成者指纹：{generator}</span>
              </div>
              <ResourceView query={deps} skeleton={<div className="p-4"><Skeleton className="h-24 w-full" /></div>}>
                {() => (
                  <div className="flex flex-col gap-3 p-4">
                    <p className="text-xs text-ink-3">
                      这些路径由配置引用，面板只读展示：证书、站点文件与 include 的 snippet 留在宿主原地，不会被复制。
                    </p>
                    {groups.length === 0 ? (
                      <p className="text-sm text-ink-3">这份配置没有引用宿主上的其他路径。</p>
                    ) : (
                      <div className="flex flex-col gap-2">
                        {groups.map((group) => (
                          <section key={group.kind} className="flex flex-col gap-1">
                            <h4 className="flex items-baseline gap-2 text-sm font-medium">
                              <span>{group.title}</span>{' '}
                              <span className="num text-xs text-ink-3">{group.items.length}</span>
                            </h4>
                            <ul className="flex flex-col gap-1">
                              {group.items.map((dep: ImportDep, index) => (
                                <li key={index} className="flex min-w-0 flex-col gap-0.5 text-xs">
                                  <code
                                    className="mono truncate rounded bg-muted px-1 py-0.5"
                                    title={dep.value == null ? undefined : String(dep.value)}
                                  >
                                    {String(dep.value == null ? '' : dep.value)}
                                  </code>
                                  {dep.note ? <span className="text-ink-3">{dep.note}</span> : null}
                                </li>
                              ))}
                            </ul>
                          </section>
                        ))}
                      </div>
                    )}
                  </div>
                )}
              </ResourceView>
            </Card>
          ) : null}
        </>
      ) : null}

      {tab === 'https' ? (
        detail.data ? (
          <DetailHttps
            domain={domain}
            site={detail.data}
            siteRoot={siteRoot}
            spec={spec}
            specLoading={specLoading}
            gateReason={reason}
            onReport={onReport}
          />
        ) : (
          <Card className="gap-0 py-0"><div className="p-4"><Skeleton className="h-40 w-full" /></div></Card>
        )
      ) : null}

      {tab === 'logs' ? <DetailLogs domain={domain} /> : null}
      {tab === 'backup' ? (
        <DetailBackup
          domain={domain}
          configIsSymlink={detail.data?.config_is_symlink === true}
          onReport={onReport}
        />
      ) : null}
      {tab === 'snippets' ? <DetailSnippets domain={domain} /> : null}
    </div>
  )
}
