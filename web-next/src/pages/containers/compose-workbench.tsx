/* 编排页签的三栏工作台（对齐 1Panel）：左侧项目列表、中间容器与日志、右侧只读配置。
 *
 * 数据约定（ADR-015 / M14）：
 * 1. 项目列表沿用 GET /compose/projects；启停/拉取仍走 ComposeActions 的既有回调，
 *    页面只负责传下去，不在这里拼剧本。
 * 2. 容器来自页面已持有的 useContainersList（编排页签激活时加载），按 compose_project
 *    过滤；日志优先用新的项目日志接口，切到单个容器时复用容器日志接口。
 * 3. 右侧只读：配置接口只预览，不保存；编辑入口指向文件页。
 * 4. 桌面三栏 [260px | minmax(0,1fr) | 360px]，<lg 纵向堆叠；页面不允许横向溢出。 */

import { useEffect, useState } from 'react'
import { Link } from 'react-router'
import type { UseQueryResult } from '@tanstack/react-query'
import {
  CheckIcon,
  CopyIcon,
  PackageIcon,
  PlusIcon,
  RefreshCwIcon,
} from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { EmptyState } from '@/components/empty-state'
import { ResourceView } from '@/components/resource-view'
import { StatusLamp } from '@/components/status-lamp'
import {
  COMPOSE_FILE_BLOCKED_HINT,
  composeExternal,
  composeFileContent,
  composeFileState,
  composeFileMissing,
  composeFileSymlink,
  composeMultipleConfigFiles,
  composeOperable,
  composeState,
  containerState,
  errorText,
  filterByProject,
  portsText,
  useComposeConfig,
  useComposeLogs,
  useContainerLogs,
  type ComposeFilePreview,
  type ComposeProject,
  type ComposeProjectConfig,
  type ContainerItem,
  type ItemsResponse,
} from '@/lib/containers'
import { cn } from '@/lib/utils'
import { ComposeActions, type BusyState } from './container-actions'

const LIST_SKELETON = (
  <div className="flex flex-col gap-2 p-3">
    {Array.from({ length: 4 }).map((_, index) => (
      <Skeleton key={index} className="h-12 w-full" />
    ))}
  </div>
)

const BLOCK_SKELETON = (
  <div className="flex flex-col gap-2 p-3">
    <Skeleton className="h-4 w-28" />
    <Skeleton className="h-24 w-full" />
    <Skeleton className="h-4 w-20" />
    <Skeleton className="h-16 w-full" />
  </div>
)

/** 三栏共用的卡片外壳：标题条 + 内容，卡片自带边框。 */
function Pane({
  title,
  meta,
  hint,
  actions,
  children,
  className,
}: {
  title: React.ReactNode
  meta?: React.ReactNode
  hint?: React.ReactNode
  actions?: React.ReactNode
  children: React.ReactNode
  className?: string
}) {
  return (
    <Card className={cn('min-w-0 gap-0 overflow-hidden py-0', className)}>
      <div className="flex min-h-12 flex-wrap items-center justify-between gap-2 border-b px-3 py-2">
        <div className="flex min-w-0 items-baseline gap-2">
          <h2 className="min-w-0 truncate text-sm">{title}</h2>
          {meta ? <span className="text-xs text-ink-3">{meta}</span> : null}
        </div>
        <div className="flex flex-wrap items-center justify-end gap-1.5">
          {hint ? <span className="max-w-[28ch] truncate text-xs text-ink-3" title={typeof hint === 'string' ? hint : undefined}>{hint}</span> : null}
          {actions}
        </div>
      </div>
      <div className="min-w-0">{children}</div>
    </Card>
  )
}

/** 项目标记（外部 / 多配置文件 / 配置缺失 / 配置是软链），与旧表格同一口径。 */
function ComposeProjectMarkers({ project }: { project: ComposeProject }) {
  return (
    <>
      {composeMultipleConfigFiles(project) ? (
        <>
          <Badge variant="neutral" title="多配置文件项目，面板不操作">多配置文件</Badge>
          <span className="text-xs text-ink-3">面板不操作</span>
        </>
      ) : composeExternal(project) ? (
        <Badge
          variant="neutral"
          title="由外部创建，面板未纳管；原地启停/拉取，不迁移文件"
        >
          外部
        </Badge>
      ) : null}
      {composeFileMissing(project) ? (
        <Badge variant="danger" title={'配置文件不存在：' + COMPOSE_FILE_BLOCKED_HINT}>
          配置缺失
        </Badge>
      ) : composeFileSymlink(project) ? (
        <Badge variant="warn" title={'配置文件是软链：' + COMPOSE_FILE_BLOCKED_HINT}>
          配置是软链
        </Badge>
      ) : null}
    </>
  )
}

function hasMarkers(project: ComposeProject): boolean {
  return composeMultipleConfigFiles(project) || composeExternal(project) ||
    composeFileMissing(project) || composeFileSymlink(project)
}

/** 左侧项目行：点名称区域选中；右侧保留原有 ComposeActions（不可操作时是「查看容器」）。 */
function ProjectRow({
  project,
  selected,
  busy,
  onSelect,
  onStart,
  onPull,
  onStop,
  onView,
}: {
  project: ComposeProject
  selected: boolean
  busy: BusyState | null
  onSelect: (project: ComposeProject) => void
  onStart: (project: ComposeProject) => void
  onPull: (project: ComposeProject) => void
  onStop: (project: ComposeProject) => void
  onView: (project: ComposeProject) => void
}) {
  const info = composeState(project)
  const services = Array.isArray(project.services) ? project.services : []
  const running = Number(project.running_count) || 0
  const total = Number(project.container_count) || 0

  return (
    <li
      className={cn(
        'flex min-w-0 items-start gap-1 border-l-2 px-1.5 py-2',
        selected ? 'border-primary bg-accent/60' : 'border-transparent',
      )}
    >
      <button
        type="button"
        aria-pressed={selected}
        aria-label={'选择编排项目 ' + project.name}
        className="flex min-w-0 flex-1 flex-col gap-1 rounded-md px-1 py-0.5 text-left hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none"
        onClick={() => onSelect(project)}
      >
        <span className="flex min-w-0 items-center justify-between gap-1.5">
          <span className="mono min-w-0 truncate text-sm font-medium" title={project.name}>
            {project.name}
          </span>
          <StatusLamp tone={info.lamp} label={info.label} />
        </span>
        <span className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs text-ink-3">
          <span className="num">{running}/{total} 容器</span>
          {services.length ? (
            <span className="min-w-0 truncate" title={services.join('、')}>
              {services.join('、')}
            </span>
          ) : (
            <span>无服务</span>
          )}
        </span>
        {project.working_dir ? (
          <span className="mono min-w-0 truncate text-xs text-ink-3" title={project.working_dir}>
            {project.working_dir}
          </span>
        ) : null}
        {hasMarkers(project) ? (
          <span className="flex min-w-0 flex-wrap items-center gap-1">
            <ComposeProjectMarkers project={project} />
          </span>
        ) : null}
      </button>
      <span className="flex shrink-0 items-center self-center">
        <ComposeActions
          project={project}
          operable={composeOperable(project)}
          busy={busy}
          onStart={() => onStart(project)}
          onPull={() => onPull(project)}
          onStop={() => onStop(project)}
          onView={() => onView(project)}
        />
      </span>
    </li>
  )
}

/** 只读配置块：复制按钮只在有内容时出现；缺失/软链/过大/为空各有说明。 */
function ConfigFileBlock({ title, file }: { title: string; file?: ComposeFilePreview | null }) {
  const state = composeFileState(file)
  const content = composeFileContent(file)

  return (
    <section className="flex min-w-0 flex-col gap-1.5" aria-label={title + ' 配置'}>
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
        <h3 className="text-sm font-medium">{title}</h3>
        {content ? <CopyButton text={content} label={'复制 ' + title + ' 内容'} /> : null}
      </div>
      <span className="mono min-w-0 truncate text-xs text-ink-3" title={file?.path || undefined}>
        {file?.path || '路径未知'}
      </span>
      {state === 'missing' ? (
        <p className="text-xs text-ink-3">
          文件不存在，面板没有可预览的内容。可到文件页检查工作目录。
        </p>
      ) : null}
      {state === 'symlink' ? (
        <p className="text-xs text-warn">
          该文件是软链；面板只读预览，不会通过它操作项目。
        </p>
      ) : null}
      {state === 'too_large' ? (
        <p className="text-xs text-ink-3">文件过大，未加载预览；请到文件页查看。</p>
      ) : null}
      {state === 'empty' ? <p className="text-xs text-ink-3">文件为空。</p> : null}
      {content ? (
        <pre className="max-h-[240px] min-w-0 overflow-auto rounded-md border bg-muted p-2 font-mono text-xs whitespace-pre-wrap break-all">
          {content}
        </pre>
      ) : null}
    </section>
  )
}

/** 复制内容；剪贴板不可用时就地显示「复制失败」，不弹 toast（与站点导入一致）。 */
function CopyButton({ text, label }: { text: string; label: string }) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle')

  async function copy() {
    try {
      if (!navigator.clipboard || typeof navigator.clipboard.writeText !== 'function') {
        throw new Error('剪贴板不可用')
      }
      await navigator.clipboard.writeText(text)
      setState('copied')
    } catch {
      setState('failed')
    }
  }

  return (
    <Button
      variant="ghost"
      size="xs"
      aria-label={label}
      onClick={() => void copy()}
    >
      {state === 'copied' ? <CheckIcon data-icon="inline-start" /> : <CopyIcon data-icon="inline-start" />}
      {state === 'copied' ? '已复制' : state === 'failed' ? '复制失败' : '复制'}
    </Button>
  )
}

export interface ComposeWorkbenchProps {
  query: UseQueryResult<ItemsResponse<ComposeProject>>
  containers: UseQueryResult<ItemsResponse<ContainerItem>>
  busy: BusyState | null
  /** 只有编排页签激活时才为 true（配置/日志查询据此启用）。 */
  active: boolean
  onStart: (project: ComposeProject) => void
  onPull: (project: ComposeProject) => void
  onStop: (project: ComposeProject) => void
  onView: (project: ComposeProject) => void
  onNew: () => void
  onEdit: (project: ComposeProject, config: ComposeProjectConfig) => void
}

export function ComposeWorkbench({
  query,
  containers,
  busy,
  active,
  onStart,
  onPull,
  onStop,
  onView,
  onNew,
  onEdit,
}: ComposeWorkbenchProps) {
  const [needle, setNeedle] = useState('')
  const [selectedName, setSelectedName] = useState<string | null>(null)
  const [selectedContainer, setSelectedContainer] = useState<string | null>(null)

  const items = query.data && Array.isArray(query.data.items) ? query.data.items : []
  const selected = items.find((project) => project.name === selectedName) ?? null
  const projectName = selected?.name ?? null

  /* 换项目时回到项目日志，避免拿旧容器名去请求。 */
  useEffect(() => {
    setSelectedContainer(null)
  }, [projectName])

  const projectContainers = projectName
    ? filterByProject(containers.data?.items, projectName)
    : []
  const containerNames = projectContainers.map((container) => container.name)
  const activeContainer = selectedContainer && containerNames.includes(selectedContainer)
    ? selectedContainer
    : null

  const configQuery = useComposeConfig(projectName, active)
  const projectLogsQuery = useComposeLogs(projectName, active && activeContainer == null)
  const containerLogsQuery = useContainerLogs(activeContainer)
  const logQuery = activeContainer ? containerLogsQuery : projectLogsQuery

  const trimmed = needle.trim().toLowerCase()
  const shown = trimmed
    ? items.filter((project) => String(project.name).toLowerCase().includes(trimmed))
    : items

  const hints: string[] = []
  if (items.some(composeExternal)) hints.push('外部项目原地操作，不迁移文件')
  if (items.some(composeMultipleConfigFiles)) hints.push('多配置文件项目不操作')
  if (items.some((project) => composeFileMissing(project) || composeFileSymlink(project))) {
    hints.push('配置缺失或软链的项目不操作')
  }

  const config = configQuery.data ?? null
  const canEdit = Boolean(
    selected &&
      config &&
      !composeExternal(selected) &&
      composeOperable(selected) &&
      composeFileState(config.compose) === 'content' &&
      (!config.env || composeFileState(config.env) !== 'too_large'),
  )
  const logText = logQuery.data?.text ?? ''
  const filesHref = selected?.working_dir
    ? '/files?path=' + encodeURIComponent(selected.working_dir)
    : null

  function refreshProject() {
    // 项目列表带容器计数与状态，刷新时一并重取，否则左栏「N/M 容器」和中栏「M 运行」会陈旧。
    void query.refetch()
    void containers.refetch()
    void configQuery.refetch()
    void logQuery.refetch()
  }

  return (
    <div
      className="grid min-w-0 grid-cols-1 items-start gap-3 lg:grid-cols-[260px_minmax(0,1fr)_360px]"
      data-slot="compose-workbench"
    >
      {/* ---------- 左：项目列表 ---------- */}
      <Pane
        title="编排项目"
        meta={items.length + ' 个'}
        actions={
          <Button variant="outline" size="sm" onClick={onNew}>
            <PlusIcon data-icon="inline-start" />
            新建编排
          </Button>
        }
      >
        <div className="border-b px-3 py-2">
          <Input
            type="search"
            aria-label="搜索编排项目"
            placeholder="搜索项目名…"
            className="h-8"
            value={needle}
            onChange={(event) => setNeedle(event.target.value)}
          />
        </div>
        <ResourceView query={query} skeleton={LIST_SKELETON}>
          {() => (items.length === 0 ? (
            <div className="p-3">
              <EmptyState
                title="没有 Compose 项目。"
                body="面板管理的项目会出现在这里；外部创建的项目也会列出，可原地启停/拉取（不迁移文件）；多配置文件项目只读。"
                icon={PackageIcon}
                action={
                  <Button variant="outline" size="sm" onClick={onNew}>
                    <PlusIcon data-icon="inline-start" />
                    新建编排
                  </Button>
                }
              />
            </div>
          ) : shown.length === 0 ? (
            <div className="p-3">
              <EmptyState
                title="没有名称匹配的项目。"
                body="换一个关键词，或清空搜索。"
                icon={PackageIcon}
              />
            </div>
          ) : (
            <ul aria-label="编排项目列表" className="flex flex-col divide-y divide-border">
              {shown.map((project) => (
                <ProjectRow
                  key={project.name}
                  project={project}
                  selected={project.name === projectName}
                  busy={busy}
                  onSelect={(item) => setSelectedName(item.name)}
                  onStart={onStart}
                  onPull={onPull}
                  onStop={onStop}
                  onView={onView}
                />
              ))}
            </ul>
          ))}
        </ResourceView>
        {hints.length ? (
          <p className="border-t px-3 py-2 text-xs text-ink-3">{hints.join(' · ')}</p>
        ) : null}
      </Pane>

      {/* ---------- 中：容器 + 日志 ---------- */}
      <Pane
        title={selected ? (
          <span className="flex min-w-0 items-center gap-2">
            <span className="mono min-w-0 truncate" title={selected.name}>{selected.name}</span>
            <StatusLamp tone={composeState(selected).lamp} label={composeState(selected).label} />
          </span>
        ) : '项目详情'}
        meta={selected ? `${Number(selected.container_count) || 0} 个容器` : undefined}
        actions={selected ? (
          <>
            <Button variant="outline" size="sm" onClick={() => onView(selected)}>
              打开容器页
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="刷新项目数据"
              onClick={refreshProject}
            >
              <RefreshCwIcon />
            </Button>
          </>
        ) : undefined}
      >
        {!selected ? (
          <div className="p-3">
            <EmptyState
              title="选择一个编排项目。"
              body="从左侧列表选择项目，查看它的容器、日志与只读配置。"
              icon={PackageIcon}
            />
          </div>
        ) : (
          <div className="flex min-w-0 flex-col">
            <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 border-b px-3 py-2">
              <h3 className="text-xs font-medium text-ink-3">容器</h3>
              <span className="num text-xs text-ink-3">
                {projectContainers.length} 个 · {Number(selected.running_count) || 0} 运行
              </span>
            </div>

            {containers.isError && !containers.data ? (
              <div className="flex flex-col gap-2 border-b px-3 py-3">
                <p role="alert" className="text-xs text-danger">{errorText(containers.error)}</p>
                <Button variant="outline" size="sm" onClick={() => void containers.refetch()}>
                  重试
                </Button>
              </div>
            ) : containers.isPending && !containers.data ? (
              <div className="flex flex-col gap-2 border-b p-3">
                <Skeleton className="h-10 w-full" />
                <Skeleton className="h-10 w-full" />
              </div>
            ) : projectContainers.length === 0 ? (
              <div className="border-b p-3">
                <p className="text-xs text-ink-3">这个项目没有容器；启动项目后容器会出现在这里。</p>
              </div>
            ) : (
              <ul aria-label="项目容器" className="flex flex-col divide-y divide-border border-b">
                {projectContainers.map((container) => {
                  const info = containerState(container.state)
                  const ports = portsText(container.ports)
                  const activeRow = container.name === activeContainer
                  return (
                    <li key={container.name + '|' + (container.image || '')}>
                      <button
                        type="button"
                        aria-pressed={activeRow}
                        aria-label={'查看容器日志：' + container.name}
                        className={cn(
                          'flex w-full min-w-0 flex-col gap-1 px-3 py-2 text-left hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
                          activeRow && 'bg-accent/60',
                        )}
                        onClick={() => setSelectedContainer(container.name)}
                      >
                        <span className="flex min-w-0 items-center justify-between gap-2">
                          <span className="mono min-w-0 truncate text-sm" title={container.name}>
                            {container.name}
                          </span>
                          <StatusLamp tone={info.lamp} label={info.label} />
                        </span>
                        <span className="mono min-w-0 truncate text-xs text-ink-3" title={ports || undefined}>
                          {ports || '无发布端口'}
                        </span>
                      </button>
                    </li>
                  )
                })}
              </ul>
            )}

            <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 border-b px-3 py-2">
              <h3 className="text-xs font-medium text-ink-3">日志</h3>
              <div className="flex min-w-0 items-center gap-1.5">
                <NativeSelect
                  aria-label="日志来源"
                  className="h-7 bg-card text-xs"
                  wrapperClassName="max-w-[190px] min-w-0"
                  value={activeContainer ?? ''}
                  onChange={(event) => setSelectedContainer(event.target.value || null)}
                >
                  <option value="">项目日志（全部容器）</option>
                  {projectContainers.map((container) => (
                    <option key={container.name} value={container.name}>
                      {container.name}
                    </option>
                  ))}
                </NativeSelect>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label="刷新日志"
                  disabled={logQuery.isFetching}
                  onClick={() => void logQuery.refetch()}
                >
                  <RefreshCwIcon className={logQuery.isFetching ? 'animate-spin' : undefined} />
                </Button>
              </div>
            </div>
            <div className="min-w-0 p-3">
              {logQuery.isError && !logQuery.data ? (
                <p role="alert" className="text-xs text-danger">{errorText(logQuery.error)}</p>
              ) : logQuery.isPending && !logQuery.data ? (
                <Skeleton className="h-24 w-full" />
              ) : (
                <pre
                  aria-label="日志内容"
                  className="max-h-[280px] min-w-0 overflow-auto rounded-md border bg-muted p-2 font-mono text-xs whitespace-pre-wrap break-all"
                >
                  {logText || '暂无日志。'}
                </pre>
              )}
            </div>
          </div>
        )}
      </Pane>

      {/* ---------- 右：只读配置 ---------- */}
      <Pane
        title="配置"
        meta="只读"
        actions={selected ? (
          <>
            {canEdit && config ? (
              <Button variant="outline" size="sm" onClick={() => onEdit(selected, config)}>
                编辑配置
              </Button>
            ) : null}
            {filesHref ? (
              <Button asChild variant="outline" size="sm">
                <Link to={filesHref}>文件页</Link>
              </Button>
            ) : null}
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="刷新配置"
              disabled={configQuery.isFetching}
              onClick={() => void configQuery.refetch()}
            >
              <RefreshCwIcon className={configQuery.isFetching ? 'animate-spin' : undefined} />
            </Button>
          </>
        ) : undefined}
      >
        {!selected ? (
          <div className="p-3">
            <EmptyState
              title="配置预览。"
              body="选中项目后，这里显示 compose.yaml 与 .env；可以直接编辑，也可以到文件页打开工作目录。"
              icon={PackageIcon}
            />
          </div>
        ) : configQuery.isError && !configQuery.data ? (
          <div className="flex flex-col gap-2 p-3">
            <p role="alert" className="text-xs text-danger">{errorText(configQuery.error)}</p>
            <Button variant="outline" size="sm" onClick={() => void configQuery.refetch()}>
              重试
            </Button>
          </div>
        ) : configQuery.isPending && !configQuery.data ? (
          BLOCK_SKELETON
        ) : config ? (
          <div className="flex min-w-0 flex-col gap-3 p-3">
            <ConfigFileBlock title="compose.yaml" file={config.compose} />
            <ConfigFileBlock title=".env" file={config.env} />
            <p className="border-t pt-2 text-xs text-ink-3">
              保存会写入 compose.yaml 与 .env 并重新 up -d；外部、软链或多配置文件项目保持只读。
            </p>
          </div>
        ) : null}
      </Pane>
    </div>
  )
}