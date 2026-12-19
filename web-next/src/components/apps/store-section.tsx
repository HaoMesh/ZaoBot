/* 应用商店：系统应用与 Docker 应用共用一套列表与筛选，由 `scope` 决定范围。
 *
 * - `scope="system"`：软件市场，只显示 PHP / Node / Nginx 运行环境（Docker 引擎
 *   移到 Docker 页，不在软件市场里）；
 * - `scope="docker"`：Docker 页的「应用」页签，只显示 catalog 里的 Docker 应用。
 *
 * 每行都标注「Docker 应用 / 系统应用」和来源（官方 / GitHub / 镜像 / 自定义 /
 * 系统包）。Docker 应用走 catalog + 安装对话框；系统应用走 runtime 状态 + 安装
 * 对话框。搜索、卡片/列表视图与分类筛选对当前范围内的行生效。 */

import { useCallback, useMemo, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  BoxesIcon,
  DownloadIcon,
  LayoutGridIcon,
  ListIcon,
  PackageOpenIcon,
  RefreshCwIcon,
  SearchIcon,
  SettingsIcon,
  XIcon,
  type LucideIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { StatusLamp, type LampTone } from '@/components/status-lamp'
import { errorText } from '@/components/resource-view'
import { cn } from '@/lib/utils'
import { useServices } from '@/lib/services'
import {
  CATEGORY_LABELS,
  CATEGORY_ORDER,
  KIND_LABELS,
  RUNTIME_COPY,
  SOURCE_LABELS,
  appIcon,
  appInstallSummary,
  fetchPortCheck,
  instancesOfApp,
  mergeInstances,
  nextInstanceName,
  runtimeInstalled,
  runtimeOf,
  runtimeSummary,
  runtimeVersionLabel,
  useAppInstances,
  useAppsCatalog,
  useRuntimes,
  type AppCatalogItem,
  type AppCategory,
  type AppInstance,
  type AppManifest,
  type AppSource,
  type RuntimeId,
  type RuntimeItem,
} from '@/lib/apps'
import type { RunRecord } from '@/lib/runs'
import { AppInstallDialog } from './install-dialog'
import { RUNTIME_ICONS } from './runtimes-section'
import { SystemAppDialog } from './system-app-dialog'

interface InstallTarget {
  manifest: AppManifest
  mode: 'deploy' | 'redeploy'
  instance?: string
  suggestedInstance?: string
  /** 应用商店的合并对话框：左侧概览来自这条 catalog 记录。 */
  overview?: AppCatalogItem
  /** 该应用的全部实例；合并对话框的「配置」页签使用。 */
  instances?: AppInstance[]
}

type CategoryFilter = 'all' | 'installed' | 'runtime' | AppCategory

const CATEGORY_FILTERS: Array<{ id: CategoryFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'installed', label: '已安装' },
  { id: 'runtime', label: '运行环境' },
  ...CATEGORY_ORDER.map((category) => ({
    id: category as CategoryFilter,
    label: CATEGORY_LABELS[category],
  })),
]

/** 软件市场（system）不展示 Docker 引擎；它由 Docker 页负责安装与管理。 */
const SYSTEM_RUNTIME_ORDER: RuntimeId[] = ['php', 'node', 'nginx']

export type StoreScope = 'docker' | 'system'

type StoreViewMode = 'cards' | 'table'
const STORE_VIEW_KEY = 'zaobot.apps.store.view'

function loadStoreView(): StoreViewMode {
  try {
    return window.localStorage.getItem(STORE_VIEW_KEY) === 'table' ? 'table' : 'cards'
  } catch {
    return 'cards'
  }
}

/** 统一的表格行：两种应用只在这里合并一次，后面的筛选/渲染不再分支。 */
interface UnifiedRow {
  key: string
  kind: 'docker' | 'system'
  name: string
  id: string
  version: string
  description: string
  categoryLabel: string
  category: CategoryFilter
  portsText: string
  statusTone: LampTone
  statusLabel: string
  statusDetail?: string
  source?: AppSource
  icon: LucideIcon
  installed: boolean
  actionLabel: string
  action: () => void
  onOpen: () => void
}

function SourceBadge({ source }: { source?: AppSource }) {
  const label = SOURCE_LABELS[source?.type ?? 'official'] ?? source?.type ?? '未知'
  const badge = <Badge variant="outline">{label}</Badge>
  return source?.url ? (
    <a
      href={source.url}
      target="_blank"
      rel="noreferrer"
      title={source.name || source.url}
      className="shrink-0 hover:opacity-80"
      onClick={(event) => event.stopPropagation()}
    >
      {badge}
    </a>
  ) : (
    <span className="shrink-0" title={source?.name ?? ''}>{badge}</span>
  )
}

export function StoreSection({
  onShowReport,
  onOpenDeploy,
  scope,
}: {
  onShowReport: (run: RunRecord) => void
  onOpenDeploy: () => void
  scope?: StoreScope
}) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const catalogQuery = useAppsCatalog(scope !== 'system')
  const instancesQuery = useAppInstances(scope !== 'system')
  const runtimesQuery = useRuntimes(scope !== 'docker')
  const [target, setTarget] = useState<InstallTarget | null>(null)
  const [systemTarget, setSystemTarget] = useState<RuntimeItem | null>(null)
  const [query, setQuery] = useState('')
  const [category, setCategory] = useState<CategoryFilter>('all')
  const [viewMode, setViewMode] = useState<StoreViewMode>(loadStoreView)

  function switchView(next: StoreViewMode) {
    setViewMode(next)
    try {
      window.localStorage.setItem(STORE_VIEW_KEY, next)
    } catch {
      /* 忽略隐私模式存储受限 */
    }
  }

  const catalog = catalogQuery.data
  const liveInstances = instancesQuery.data?.items
  const runtimes = runtimesQuery.data

  const refreshAll = useCallback(async () => {
    await Promise.allSettled([
      queryClient.invalidateQueries({ queryKey: ['apps'] }),
      queryClient.invalidateQueries({ queryKey: ['runtimes'] }),
      queryClient.invalidateQueries({ queryKey: ['containers'] }),
    ])
  }, [queryClient])

  const portCheck = useCallback((port: number) => fetchPortCheck(api, port), [api])

  const instancesFor = useCallback((item: AppCatalogItem): AppInstance[] => {
    return mergeInstances(
      instancesOfApp(catalog?.items, item.app.id),
      (liveInstances ?? []).filter((instance) => instance.app_key === item.app.id),
    )
  }, [catalog?.items, liveInstances])

  const openInstall = useCallback((item: AppCatalogItem) => {
    const instances = instancesFor(item)
    setTarget({
      manifest: item.app,
      mode: 'deploy',
      overview: { ...item, installed_instances: instances },
      instances,
      suggestedInstance: nextInstanceName(item.app.id, instances),
    })
  }, [instancesFor])

  const allRows = useMemo<UnifiedRow[]>(() => {
    const dockerRows = scope === 'system' ? [] : (catalog?.items ?? []).map((item) => {
      const instances = instancesFor(item)
      const summary = appInstallSummary(instances)
      const installed = summary.installed > 0
      const ports = item.availability.default_ports.length
        ? item.availability.default_ports.join('、')
        : item.app.ports.join('、') || '—'
      return {
        key: `docker:${item.app.id}`,
        kind: 'docker' as const,
        name: item.app.name,
        id: item.app.id,
        version: `v${item.app.version}`,
        description: item.app.description,
        categoryLabel: CATEGORY_LABELS[item.app.category] ?? item.app.category,
        category: item.app.category as CategoryFilter,
        portsText: ports,
        statusTone: (installed ? (summary.running > 0 ? 'ok' : 'warn') : 'off') as LampTone,
        statusLabel: summary.installed === 0 ? '未安装' : `${summary.installed} 个实例`,
        statusDetail: installed ? `${summary.running} 个运行中` : undefined,
        source: item.app.source,
        icon: appIcon(item.app.icon),
        installed,
        actionLabel: installed ? '管理' : '安装',
        action: installed ? onOpenDeploy : () => openInstall(item),
        onOpen: () => openInstall(item),
      }
    })

    const runtimeOrder = SYSTEM_RUNTIME_ORDER
    const systemRows = scope === 'docker' ? [] : runtimeOrder.flatMap((runtime) => {
      const item = runtimeOf(runtimes, runtime)
      if (!item) return []
      const summary = runtimeSummary(item)
      const installed = runtimeInstalled(item)
      return [{
        key: `system:${runtime}`,
        kind: 'system' as const,
        name: RUNTIME_COPY[runtime].title,
        id: runtime,
        version: runtimeVersionLabel(item) || '—',
        description: RUNTIME_COPY[runtime].why,
        categoryLabel: '运行环境',
        category: 'runtime' as CategoryFilter,
        portsText: '—',
        statusTone: summary.tone as LampTone,
        statusLabel: summary.label,
        statusDetail: item.installable.supported ? '来源：系统包管理器' : '不支持自动安装',
        source: { type: 'system' as const, name: '系统包管理器', url: '' },
        icon: RUNTIME_ICONS[runtime],
        installed,
        actionLabel: installed ? '管理' : '安装',
        action: () => setSystemTarget(item),
        onOpen: () => setSystemTarget(item),
      }]
    })

    return [...systemRows, ...dockerRows]
  }, [catalog, liveInstances, runtimes, onOpenDeploy, openInstall, scope])

  const categoryCounts = useMemo(() => {
    const counts: Record<string, number> = {
      all: allRows.length,
      installed: 0,
      runtime: 0,
    }
    for (const row of allRows) {
      if (row.installed) counts.installed += 1
      counts[row.category] = (counts[row.category] ?? 0) + 1
    }
    return counts
  }, [allRows])

  /** 分类胶囊只保留当前范围内有意义且有内容的项。 */
  const categoryFilters = useMemo(() => {
    if (scope === 'system') {
      return CATEGORY_FILTERS.filter((filter) =>
        filter.id === 'all' || filter.id === 'installed' || filter.id === 'runtime')
    }
    if (scope === 'docker') {
      return [
        ...CATEGORY_FILTERS.filter((filter) => filter.id === 'all' || filter.id === 'installed'),
        ...CATEGORY_FILTERS.filter((filter) =>
          filter.id !== 'all' &&
          filter.id !== 'installed' &&
          filter.id !== 'runtime' &&
          (categoryCounts[filter.id] ?? 0) > 0),
      ]
    }
    return CATEGORY_FILTERS
  }, [scope, categoryCounts])

  /* scope 切换或分类被隐藏时回落到「全部」，避免停在空筛选上。 */
  const activeCategory =
    categoryFilters.some((filter) => filter.id === category) ? category : 'all'

  const rows = useMemo(() => {
    const needle = query.trim().toLowerCase()
    return allRows.filter((row) => {
      if (activeCategory === 'installed' && !row.installed) return false
      if (activeCategory !== 'all' && activeCategory !== 'installed' && row.category !== activeCategory) return false
      if (!needle) return true
      return (
        row.name.toLowerCase().includes(needle) ||
        row.id.toLowerCase().includes(needle) ||
        row.description.toLowerCase().includes(needle)
      )
    })
  }, [allRows, query, activeCategory])

  function renderAction(row: UnifiedRow) {
    return (
      <Button
        size="xs"
        variant={row.installed ? 'outline' : 'default'}
        onClick={(event) => {
          event.stopPropagation()
          row.action()
        }}
      >
        {row.installed ? <SettingsIcon data-icon="inline-start" /> : <DownloadIcon data-icon="inline-start" />}
        {row.actionLabel}
      </Button>
    )
  }

  function renderName(row: UnifiedRow) {
    const Icon = row.icon
    return (
      <span className="flex min-w-0 items-center gap-2">
        <span className="grid size-8 shrink-0 place-items-center rounded-md bg-muted text-ink-2" aria-hidden="true">
          <Icon className="size-4" />
        </span>
        <span className="flex min-w-0 flex-col gap-0.5">
          <span className="flex min-w-0 items-center gap-1.5">
            <span className="truncate font-medium">{row.name}</span>
            <Badge variant="outline" className="mono shrink-0">{row.version}</Badge>
          </span>
          <span className="flex min-w-0 items-center gap-1.5">
            <span className="mono truncate text-xs text-ink-3">{row.id}</span>
            <Badge variant="neutral" className="shrink-0">{KIND_LABELS[row.kind] ?? row.kind}</Badge>
            <SourceBadge source={row.source} />
          </span>
        </span>
      </span>
    )
  }

  const columns: Array<DataColumn<UnifiedRow>> = [
    {
      key: 'name',
      title: '软件名称',
      flex: 35,
      render: renderName,
      titleValue: (row) => row.name,
      truncate: false,
    },
    {
      key: 'description',
      title: '说明',
      flex: 40,
      render: (row) => <span className="line-clamp-2 text-sm text-ink-2">{row.description}</span>,
      titleValue: (row) => row.description,
      truncate: 'long',
    },
    {
      key: 'category',
      title: '分类',
      className: 'w-20 max-[1399px]:hidden',
      render: (row) => <Badge variant="neutral">{row.categoryLabel}</Badge>,
    },
    {
      key: 'ports',
      title: '端口',
      className: 'w-28 max-[1399px]:hidden',
      render: (row) => <span className="mono text-xs break-all">{row.portsText}</span>,
      truncate: 'short',
    },
    {
      key: 'status',
      title: '状态',
      className: 'w-28',
      render: (row) => (
        <span className="flex flex-col gap-0.5">
          <StatusLamp tone={row.statusTone} label={row.statusLabel} />
          {row.statusDetail ? <span className="text-xs text-ink-3">{row.statusDetail}</span> : null}
        </span>
      ),
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-24',
      render: (row) => <span onClick={(event) => event.stopPropagation()}>{renderAction(row)}</span>,
    },
  ]

  const runtimeOrder = scope === 'docker' ? [] : SYSTEM_RUNTIME_ORDER
  const runtimeCount = runtimeOrder.filter((runtime) => runtimeOf(runtimes, runtime)).length
  const totalCount = (scope === 'system' ? 0 : catalog?.items.length ?? 0) + runtimeCount
  const instanceCount = scope === 'system' ? 0 : liveInstances?.length ?? 0
  const showCounts = scope === 'system' ? Boolean(runtimes) : Boolean(catalog)
  const hasRowSource =
    (scope !== 'system' && (catalog?.items.length ?? 0) > 0) ||
    (scope !== 'docker' && runtimeCount > 0)
  const loadingRows =
    (scope !== 'system' && catalogQuery.data === undefined && catalogQuery.isPending) ||
    (scope !== 'docker' && runtimesQuery.data === undefined && runtimesQuery.isPending)
  const sourceEmpty =
    scope === 'system'
      ? runtimes !== undefined && runtimeCount === 0
      : scope === 'docker'
        ? catalog !== undefined && catalog.items.length === 0
        : catalog !== undefined && catalog.items.length === 0 && runtimeCount === 0
  const sourceEmptyTitle = scope === 'system' ? '软件市场是空的' : '应用目录是空的'
  const sourceEmptyBody =
    scope === 'system'
      ? '当前面板版本没有编译进 PHP / Node / Nginx 运行环境；这不是网络问题，请检查发布构建。'
      : scope === 'docker'
        ? '当前面板版本没有编译进任何 Docker 应用 manifest；这不是网络问题，请检查发布构建。'
        : '当前面板版本没有编译进任何应用 manifest；这不是网络问题，请检查发布构建。'

  return (
    <div className="flex flex-col gap-4" id="apps-catalog">
      {scope !== 'system' && instancesQuery.data?.docker_available === false ? (
        <Alert variant="warning">
          <AlertTitle>Docker daemon 不可用，暂时不能部署应用</AlertTitle>
          <AlertDescription>
            catalog 仍可浏览，但安装、启动与卸载都需要 Docker。
            {scope === 'docker' ? '请到 Docker 页安装并启动 Docker 引擎。' : '请在下方列表安装并启动 Docker 引擎。'}
          </AlertDescription>
          <AlertAction>
            {scope === 'docker' ? (
              <Button size="xs" variant="outline" onClick={() => void instancesQuery.refetch()}>
                重试
              </Button>
            ) : (
              <Button
                size="xs"
                variant="outline"
                onClick={() => {
                  setCategory('runtime')
                  document.getElementById('apps-catalog')?.scrollIntoView({ behavior: 'smooth', block: 'start' })
                }}
              >
                查看运行环境
              </Button>
            )}
          </AlertAction>
        </Alert>
      ) : null}

      {scope !== 'system' && catalogQuery.isError && catalog ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的 catalog</AlertTitle>
          <AlertDescription>{errorText(catalogQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void catalogQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {scope !== 'docker' && runtimes?.hints?.length ? (
        <Alert>
          <AlertTitle>系统应用探测说明</AlertTitle>
          <AlertDescription>
            <ul className="flex list-disc flex-col gap-1 pl-4">
              {runtimes.hints.map((hint, index) => <li key={index}>{hint}</li>)}
            </ul>
          </AlertDescription>
        </Alert>
      ) : null}

      {scope !== 'docker' && runtimesQuery.isError && !runtimes ? (
        <Alert variant="destructive">
          <AlertTitle>系统应用状态加载失败</AlertTitle>
          <AlertDescription>{errorText(runtimesQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void runtimesQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {scope !== 'docker' && runtimesQuery.isError && runtimes ? (
        <Alert variant="warning">
          <AlertTitle>系统应用状态刷新失败，显示的是上次结果</AlertTitle>
          <AlertDescription>{errorText(runtimesQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void runtimesQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      <div className="flex flex-wrap items-center gap-3">
        <div className="relative min-w-[240px] flex-1 sm:max-w-md">
          <SearchIcon className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-ink-3" aria-hidden="true" />
          <Input
            className="h-9 pr-8 pl-9"
            value={query}
            placeholder="搜索应用名称、说明关键字"
            aria-label="搜索应用"
            onChange={(event) => setQuery(event.target.value)}
          />
          {query ? (
            <button
              type="button"
              aria-label="清空搜索"
              className="absolute top-1/2 right-2 grid size-5 -translate-y-1/2 place-items-center rounded text-ink-3 transition-colors hover:bg-muted hover:text-foreground"
              onClick={() => setQuery('')}
            >
              <XIcon className="size-3.5" aria-hidden="true" />
            </button>
          ) : null}
        </div>
        <Button
          size="sm"
          variant="outline"
          className="h-9"
          disabled={
            (scope !== 'system' && catalogQuery.isFetching) ||
            (scope !== 'docker' && runtimesQuery.isFetching)
          }
          onClick={() => void Promise.allSettled([
            scope !== 'system' ? catalogQuery.refetch() : Promise.resolve(),
            scope !== 'docker' ? runtimesQuery.refetch() : Promise.resolve(),
          ])}
        >
          {catalogQuery.isFetching || runtimesQuery.isFetching ? (
            <RefreshCwIcon data-icon="inline-start" className="animate-spin" />
          ) : (
            <BoxesIcon data-icon="inline-start" />
          )}
          刷新目录
        </Button>
        <div
          className="inline-flex items-center rounded-lg border border-border bg-muted/50 p-0.5"
          role="group"
          aria-label="切换视图"
        >
          <Button
            type="button"
            size="xs"
            variant={viewMode === 'cards' ? 'default' : 'ghost'}
            aria-pressed={viewMode === 'cards'}
            className="h-7 gap-1.5 rounded-md px-2.5"
            onClick={() => switchView('cards')}
          >
            <LayoutGridIcon className="size-3.5" aria-hidden="true" />
            卡片
          </Button>
          <Button
            type="button"
            size="xs"
            variant={viewMode === 'table' ? 'default' : 'ghost'}
            aria-pressed={viewMode === 'table'}
            className="h-7 gap-1.5 rounded-md px-2.5"
            onClick={() => switchView('table')}
          >
            <ListIcon className="size-3.5" aria-hidden="true" />
            列表
          </Button>
        </div>
        {showCounts ? (
          <span className="ml-auto text-xs text-ink-3">
            共 <span className="num font-medium text-ink-2">{totalCount}</span> 个应用
            {scope !== 'system' ? (
              <>
                {' · '}
                <span className="num font-medium text-ink-2">{instanceCount}</span> 个实例
              </>
            ) : null}
          </span>
        ) : null}
      </div>

      <div className="flex flex-wrap items-center gap-2" role="group" aria-label="应用分类">
        {categoryFilters.map((filter) => {
          const active = activeCategory === filter.id
          const count = categoryCounts[filter.id] ?? 0
          return (
            <Button
              key={filter.id}
              size="sm"
              variant={active ? 'default' : 'outline'}
              aria-pressed={active}
              className="zaobot-pill h-8 gap-1.5 rounded-full px-3.5"
              onClick={() => setCategory(filter.id)}
            >
              <span>{filter.label}</span>
              <span
                aria-hidden="true"
                className={cn(
                  'num rounded-full px-1.5 py-0.2 text-[11px] leading-tight',
                  active
                    ? 'bg-primary-foreground/20 text-primary-foreground'
                    : 'bg-muted text-ink-3',
                )}
              >
                {count}
              </span>
            </Button>
          )
        })}
      </div>

      {loadingRows ? (
        <div className="@container">
          <div className="grid grid-cols-1 gap-4 @[560px]:grid-cols-2 @[920px]:grid-cols-3">
            {Array.from({ length: 6 }).map((_, index) => (
              <div key={index} className="h-44 animate-pulse rounded-xl border border-border bg-muted/40" />
            ))}
          </div>
        </div>
      ) : null}

      {scope !== 'system' && catalogQuery.isError && catalogQuery.data === undefined ? (
        <Alert variant="destructive">
          <AlertTitle>应用 catalog 加载失败</AlertTitle>
          <AlertDescription>{errorText(catalogQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void catalogQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {sourceEmpty ? (
        <EmptyState
          icon={PackageOpenIcon}
          title={sourceEmptyTitle}
          body={sourceEmptyBody}
        />
      ) : null}

      {rows.length > 0 || hasRowSource ? (
        viewMode === 'table' ? (
          <>
            <DataTable
              columns={columns}
              rows={rows}
              rowKey={(row) => row.key}
              onRowClick={(row) => row.onOpen()}
              minWidth={820}
              caption={scope === 'system' ? '软件市场' : 'Docker 应用'}
              className="min-w-[640px] max-[959px]:hidden"
              empty={
                <EmptyState
                  icon={PackageOpenIcon}
                  title="没有匹配的应用"
                  body={activeCategory === 'installed' ? '还没有已安装的应用或系统应用。' : '换一个关键字或分类试试。'}
                />
              }
            />
            <div className="hidden max-[959px]:flex flex-col gap-3" aria-label="应用列表">
              {rows.length === 0 ? (
                <EmptyState
                  icon={PackageOpenIcon}
                  title="没有匹配的应用"
                  body={activeCategory === 'installed' ? '还没有已安装的应用或系统应用。' : '换一个关键字或分类试试。'}
                />
              ) : (
                rows.map((row) => {
                  const Icon = row.icon
                  return (
                    <div
                      key={row.key}
                      data-app-card=""
                      data-app-id={row.id}
                      data-status={row.statusTone}
                      className="zaobot-app-card flex flex-col gap-3 p-4"
                    >
                      <button
                        type="button"
                        className="flex min-w-0 items-start gap-3 text-left"
                        onClick={row.onOpen}
                      >
                        <span
                          className={cn(
                            'grid size-10 shrink-0 place-items-center rounded-xl',
                            row.kind === 'system' ? 'bg-accent text-accent-foreground' : 'bg-muted text-ink-2',
                          )}
                          aria-hidden="true"
                        >
                          <Icon className="size-5" />
                        </span>
                        <span className="flex min-w-0 flex-1 flex-col gap-1">
                          <span className="flex min-w-0 flex-wrap items-center gap-1.5">
                            <span className="font-semibold text-foreground">{row.name}</span>
                            <Badge variant="outline" className="mono">{row.version}</Badge>
                            <Badge variant="neutral">{KIND_LABELS[row.kind] ?? row.kind}</Badge>
                            <SourceBadge source={row.source} />
                          </span>
                          <span className="line-clamp-3 text-xs leading-relaxed text-ink-2">{row.description}</span>
                        </span>
                      </button>
                      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border/70 pt-3">
                        <span className="flex flex-col gap-0.5">
                          <StatusLamp tone={row.statusTone} label={row.statusLabel} />
                          {row.statusDetail ? <span className="text-xs text-ink-3">{row.statusDetail}</span> : null}
                        </span>
                        {renderAction(row)}
                      </div>
                    </div>
                  )
                })
              )}
            </div>
          </>
        ) : rows.length === 0 ? (
          <EmptyState
            icon={PackageOpenIcon}
            title="没有匹配的应用"
            body={activeCategory === 'installed' ? '还没有已安装的应用或系统应用。' : '换一个关键字或分类试试。'}
          />
        ) : (
          <div className="@container">
            <div
              className="grid grid-cols-1 gap-4 @[560px]:grid-cols-2 @[920px]:grid-cols-3"
              aria-label="应用中心卡片视图"
            >
              {rows.map((row) => {
                const Icon = row.icon
                return (
                  <article
                    key={row.key}
                    data-app-card=""
                    data-app-id={row.id}
                    data-status={row.statusTone}
                    onClick={row.onOpen}
                    className="zaobot-app-card zaobot-enter group flex cursor-pointer flex-col gap-4 p-5"
                  >
                    <div className="flex items-start gap-3.5">
                      <span
                        className={cn(
                          'grid size-11 shrink-0 place-items-center rounded-xl transition-transform duration-200 group-hover:scale-105',
                          row.kind === 'system'
                            ? 'bg-accent text-accent-foreground'
                            : 'bg-muted text-ink-2',
                        )}
                        aria-hidden="true"
                      >
                        <Icon className="size-5" />
                      </span>
                      <div className="flex min-w-0 flex-1 flex-col gap-1.5">
                        <div className="flex min-w-0 items-center gap-2">
                          <h3 className="truncate text-[15px] leading-snug font-semibold text-foreground">
                            {row.name}
                          </h3>
                          <Badge variant="outline" className="mono shrink-0 text-[11px]">
                            {row.version}
                          </Badge>
                        </div>
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className="mono text-xs text-ink-3">{row.id}</span>
                          <Badge variant="neutral">{KIND_LABELS[row.kind] ?? row.kind}</Badge>
                          <SourceBadge source={row.source} />
                        </div>
                      </div>
                    </div>

                    <p className="line-clamp-3 min-h-[3.75rem] text-sm leading-relaxed text-ink-2">
                      {row.description}
                    </p>

                    <div className="mt-auto flex flex-wrap items-center justify-between gap-3 border-t border-border/70 pt-3.5">
                      <div className="flex min-w-0 flex-col gap-0.5">
                        <StatusLamp tone={row.statusTone} label={row.statusLabel} className="text-xs font-medium" />
                        <span className="truncate text-xs text-ink-3">
                          {row.statusDetail
                            ? row.statusDetail
                            : row.portsText !== '—'
                              ? `默认端口：${row.portsText}`
                              : row.categoryLabel}
                        </span>
                      </div>
                      <div className="flex shrink-0 items-center gap-2" onClick={(event) => event.stopPropagation()}>
                        <Badge variant="neutral" className="hidden sm:inline-flex">{row.categoryLabel}</Badge>
                        {renderAction(row)}
                      </div>
                    </div>
                  </article>
                )
              })}
            </div>
          </div>
        )
      ) : null}

      <SystemAppDialog
        item={systemTarget}
        open={systemTarget !== null}
        onOpenChange={(open) => { if (!open) setSystemTarget(null) }}
        onShowReport={onShowReport}
        onInstalled={() => void refreshAll()}
      />

      {target ? (
        <AppInstallDialog
          open
          manifest={target.manifest}
          mode={target.mode}
          fixedInstance={target.instance}
          defaultInstance={target.suggestedInstance}
          overview={target.overview}
          instances={target.instances}
          onManage={
            target.overview && appInstallSummary(target.overview.installed_instances).installed > 0
              ? onOpenDeploy
              : undefined
          }
          onOpenChange={(open) => {
            if (!open) setTarget(null)
          }}
          onInstalled={() => void refreshAll()}
          onShowReport={onShowReport}
          portCheck={portCheck}
        />
      ) : null}
    </div>
  )
}
