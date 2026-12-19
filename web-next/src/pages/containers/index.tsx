/* Docker 页 v2（F-12 / ADR-024）：九个页签 ——
 * 总览 / 容器 / 应用 / 本地镜像 / 编排 / 网络 / 存储卷 / 仓库 / 设置。
 *
 * 路径是 /containers；页签进地址 ?tab=<id>，非法值回总览。
 * F-03 的列表、抽屉、动作矩阵与 Compose 全部保留；容器行新增「接入网站（反向代理）」
 * ——运行中且有发布端口时调用 lib/sites 的 openProxyFromContainer，由网站页
 * 消费预填并打开反向代理对话框（唯一入口、一份数据）。
 *
 * 数据与轮询在 lib/containers.ts；动作统一走 services.runs（lib/runs.ts）。 */

import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useSearchParams } from 'react-router'
import { useQueryClient } from '@tanstack/react-query'
import {
  ContainerIcon,
  DownloadIcon,
  RefreshCwIcon,
  RocketIcon,
  ServerIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { EmptyState } from '@/components/empty-state'
import { RunReportDialog } from '@/components/run-report-dialog'
import { useConfirm, useConfirmText } from '@/components/confirm-dialog'
import { failureText, type RunRecord } from '@/lib/runs'
import { toast } from '@/lib/toast'
import {
  COUNT_TAB,
  TABS,
  composeFile,
  composeExternal,
  composeFileContent,
  composeOperable,
  containerDeleteRoute,
  errorText,
  filterByName,
  filterByProject,
  imageRefOf,
  isDaemonError,
  listCount,
  normalizeTab,
  proxyTargetOf,
  useComposeProjects,
  useContainersList,
  useContainersStatus,
  useDockerSettings,
  useImages,
  useNetworks,
  useVolumes,
  verbDoneText,
  VERB_LABELS,
  type ComposeProject,
  type ComposeProjectConfig,
  type ContainerItem,
  type ContainersStatus,
  type ImageItem,
  type NetworkItem,
  type TabId,
  type VolumeItem,
} from '@/lib/containers'
import { useServices } from '@/lib/services'
import { useRegistries } from '@/lib/registries'
import { openProxyFromContainer, useSitesList } from '@/lib/sites'
import { runtimeOf, useRuntimes } from '@/lib/apps'
import { StoreSection } from '@/components/apps/store-section'
import { DeploySection } from '@/components/apps/deploy-section'
import { SystemAppDialog } from '@/components/apps/system-app-dialog'
import { ContainerDrawer } from './container-drawer'
import { ContainersTab, VolumesTab, NetworksTab } from './sections'
import { ComposeWorkbench } from './compose-workbench'
import { OverviewTab } from './overview-tab'
import { LocalImagesTab } from './images-local-tab'
import { RegistriesTab } from './registries-tab'
import { DockerSettingsTab } from './docker-extra-tabs'
import { QuickDeployDialog } from './quick-deploy-dialog'
import { ComposeProjectDialog } from './compose-project-dialog'
import type { BusyState } from './container-actions'
import {
  CleanupDialog,
  ComposeStopDialog,
  ImagePullDialog,
  ResourceCreateDialog,
} from './dialogs'

type Mode = 'unknown' | 'missing' | 'daemon' | 'ok'

/* 容器终端只在用户点「终端」时加载：xterm/WebGL 单独成 chunk（复用文件页的
 * TerminalDialog），避免把 Docker 页主 chunk 拖大。 */
const TerminalDialog = lazy(() =>
  import('../files/terminal').then((module) => ({ default: module.TerminalDialog })),
)

function statusMode(status: ContainersStatus | undefined): Mode {
  if (!status) return 'unknown'
  if (status.installed === false) return 'missing'
  if (status.daemon === false) return 'daemon'
  return 'ok'
}

function PageHeading({ actions }: { actions?: React.ReactNode }) {
  return (
    <header className="flex flex-wrap items-start justify-between gap-4">
      <div className="min-w-0">
        <h1 className="flex items-center gap-2">
          <ContainerIcon className="size-5 text-ink-3" aria-hidden="true" />
          Docker
        </h1>
        <p className="mt-1 max-w-[75ch] text-sm text-ink-3">
          daemon、容器、镜像、Docker 应用、编排与网络。启停、删除、应用安装与清理都走内置剧本，执行会记入执行记录。
        </p>
      </div>
      {actions ? <div className="flex flex-wrap items-center gap-2">{actions}</div> : null}
    </header>
  )
}



const PAGE_SKELETON = (
  <Card className="gap-0 py-0">
    <div className="flex flex-col gap-2 p-4">
      {Array.from({ length: 6 }).map((_, index) => <Skeleton key={index} className="h-8 w-full" />)}
    </div>
  </Card>
)

export function ContainersPage() {
  const { api, runs } = useServices()
  const [searchParams, setSearchParams] = useSearchParams()
  const queryClient = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const { confirmText, dialog: confirmTextDialog } = useConfirmText()

  const tab = normalizeTab(searchParams.get('tab'))
  const project = tab === 'containers' ? (searchParams.get('project') || '') : ''
  const name = tab === 'containers' ? (searchParams.get('name') || '').trim() : ''

  const statusQuery = useContainersStatus()
  const mode = statusMode(statusQuery.data)
  const ready = mode === 'ok'

  /* 只有确认「未安装」时才取运行时清单：缺失状态里要用统一对话框安装 Docker 引擎。 */
  const runtimesQuery = useRuntimes(mode === 'missing')
  const dockerRuntime = runtimeOf(runtimesQuery.data, 'docker')

  const [quickDeployOpen, setQuickDeployOpen] = useState(false)
  const [dockerDialogOpen, setDockerDialogOpen] = useState(false)

  /* 编排页签的工作台也要按项目过滤容器，激活时一并加载（5 秒轮询同一份查询）。 */
  const containersQuery = useContainersList(ready && (tab === 'containers' || tab === 'compose'))
  const overviewQuery = useContainersList(ready && tab === 'overview', { df: true, poll: false })
  const imagesQuery = useImages(ready && (tab === 'images-local' || tab === 'overview'))
  const volumesQuery = useVolumes(ready && (tab === 'volumes' || tab === 'overview'))
  const networksQuery = useNetworks(ready && (tab === 'networks' || tab === 'overview'))
  const composeQuery = useComposeProjects(ready && (tab === 'compose' || quickDeployOpen))
  const settingsQuery = useDockerSettings(ready && (tab === 'registries' || tab === 'settings'))
  const registriesQuery = useRegistries(ready && tab === 'registries')
  const sitesQuery = useSitesList(tab === 'containers')

  const [busy, setBusy] = useState<BusyState | null>(null)
  const busyRef = useRef<BusyState | null>(null)
  const [drawerName, setDrawerName] = useState<string | null>(null)
  const [drawerContainer, setDrawerContainer] = useState<ContainerItem | null>(null)
  const [terminal, setTerminal] = useState<ContainerItem | null>(null)
  const [pullOpen, setPullOpen] = useState(false)
  const [resourceDialog, setResourceDialog] = useState<'network' | 'volume' | null>(null)
  const [composeStop, setComposeStop] = useState<ComposeProject | null>(null)
  const [composeNewOpen, setComposeNewOpen] = useState(false)
  const [composeEdit, setComposeEdit] = useState<{ project: ComposeProject; config: ComposeProjectConfig } | null>(null)
  const [cleanupOpen, setCleanupOpen] = useState(false)
  const [cleanupScope, setCleanupScope] = useState('dangling_images')
  /* 清理对话框允许的范围：不传表示全部（总览的通用清理）；页签入口收窄到本页签的对象。 */
  const [cleanupScopes, setCleanupScopes] = useState<string[] | undefined>(undefined)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)
  const [rechecking, setRechecking] = useState(false)

  useEffect(() => {
    const title = 'Docker · ZaoBot'
    /* App 的标题 effect 在本页 effect 之后运行；微任务把它覆盖回 Docker。 */
    queueMicrotask(() => {
      document.title = title
    })
  }, [])

  const setTab = useCallback(
    (next: TabId) => {
      const params = new URLSearchParams()
      params.set('tab', next)
      if (next === 'containers') {
        if (project) params.set('project', project)
        if (name) params.set('name', name)
      }
      setSearchParams(params)
    },
    [name, project, setSearchParams],
  )

  const showProject = useCallback((value: string) => {
    const params = new URLSearchParams({ tab: 'containers', project: value })
    if (name) params.set('name', name)
    setSearchParams(params)
  }, [name, setSearchParams])

  const clearProject = useCallback(() => {
    const params = new URLSearchParams({ tab: 'containers' })
    if (name) params.set('name', name)
    setSearchParams(params)
  }, [name, setSearchParams])

  const clearName = useCallback(() => {
    const params = new URLSearchParams({ tab: 'containers' })
    if (project) params.set('project', project)
    setSearchParams(params)
  }, [project, setSearchParams])

  function startBusy(next: BusyState) {
    busyRef.current = next
    setBusy(next)
  }

  function endBusy(key: string) {
    if (busyRef.current && busyRef.current.key === key) {
      busyRef.current = null
      setBusy(null)
    }
  }

  function reportFailure(prefix: string, run: RunRecord | null) {
    toast.error(prefix + failureText(run))
    setRunReport(run)
  }

  function invalidate(keys: string[][]) {
    return Promise.allSettled(
      keys.map((queryKey) => queryClient.invalidateQueries({ queryKey, refetchType: 'all' })),
    )
  }

  const recheck = useCallback(async () => {
    if (rechecking) return
    setRechecking(true)
    try {
      const data = await api.get<ContainersStatus>('/containers/status', { query: { refresh: 1 } })
      queryClient.setQueryData(['containers', 'status'], data)
      await queryClient.invalidateQueries({ queryKey: ['containers', 'list'], refetchType: 'all' })
    } catch (error) {
      toast.error('重新检测失败：' + errorText(error))
    } finally {
      setRechecking(false)
    }
  }, [api, queryClient, rechecking])

  /* ---------- 容器动作 ---------- */

  async function containerVerb(container: ContainerItem, verb: string) {
    if (!container || !VERB_LABELS[verb] || busyRef.current) return
    const key = container.name + ':' + verb
    startBusy({ key, name: container.name, verb })
    try {
      const result = await runs.runDirect('container_ctl', { name: container.name, verb })
      if (!result.ok) {
        reportFailure(VERB_LABELS[verb] + ' ' + container.name + ' 失败：', result.run)
        return
      }
      toast.success(verbDoneText(verb, container.name))
      /* 启停/暂停会改变列表、总览计数与抽屉详情：整域失效，不逐叶补。 */
      await invalidate([['containers']])
    } catch (error) {
      toast.error(VERB_LABELS[verb] + ' ' + container.name + ' 失败：' + errorText(error))
    } finally {
      endBusy(key)
    }
  }

  async function removeContainer(container: ContainerItem) {
    if (!container || busyRef.current) return
    const name = container.name
    const stopFirst = containerDeleteRoute(container.state) === 'stop_remove'
    const confirmed = await confirmText({
      tone: 'danger',
      title: '删除容器 ' + name,
      body: stopFirst
        ? '容器会先停止（等它自己退出，超时后由 Docker 终止），然后被删除；它的日志和匿名卷会一起消失，命名卷保留。这一步不可恢复。'
        : '容器会被删除；它的日志和匿名卷会一起消失，命名卷保留。这一步不可恢复。',
      confirmLabel: stopFirst ? '停止并删除' : '删除容器',
      requireText: name,
    })
    if (confirmed === false) return

    const key = name + ':delete'
    startBusy({ key, name, verb: 'delete' })
    const doneLabel = stopFirst ? '停止并删除容器 ' : '删除容器 '
    try {
      const result = stopFirst
        ? await runs.runDirect('container_stop_remove', { name }, { confirm: confirmed })
        : await runs.runDirect('container_remove', { name, force: false }, { confirm: confirmed })
      if (!result.ok) {
        reportFailure(doneLabel + name + ' 失败：', result.run)
        return
      }
      if (drawerName === name) {
        setDrawerName(null)
        setDrawerContainer(null)
      }
      toast.success((stopFirst ? '已停止并删除容器 ' : '已删除容器 ') + name)
      setRunReport(result.run)
      /* 删除会改变容器列表、总览计数以及镜像/卷/网络的占用关系：整域失效。 */
      await invalidate([['containers']])
    } catch (error) {
      toast.error(doneLabel + name + ' 失败：' + errorText(error))
    } finally {
      endBusy(key)
    }
  }

  /* F-12：容器 → 网站（反向代理）。同一份站点数据由网站页创建。 */
  function openProxy(container: ContainerItem) {
    const target = proxyTargetOf(container)
    if (!target) {
      toast.error('容器没有发布端口，先映射端口再接入网站。')
      return
    }
    openProxyFromContainer({
      container: container.name,
      port: target.port,
      host: target.host,
    })
  }

  /* ---------- 镜像 / 卷 / 网络 ---------- */

  async function removeImage(image: ImageItem) {
    if (!image || busyRef.current) return
    const reference = imageRefOf(image)
    const confirmed = await confirmText({
      tone: 'danger',
      title: '删除镜像 ' + reference,
      body: '还有容器使用这个镜像时 Docker 会拒绝删除。删除后要重新拉取，这一步不可恢复。',
      confirmLabel: '删除镜像',
      requireText: reference,
    })
    if (confirmed === false) return
    try {
      const result = await runs.runDirect('image_remove', { image: reference, force: false }, { confirm: confirmed })
      if (!result.ok) {
        reportFailure('删除镜像 ' + reference + ' 失败：', result.run)
        return
      }
      toast.success('已删除镜像 ' + reference)
      setRunReport(result.run)
      /* 镜像列表、使用关系、按镜像占用的计数一起变：整域失效。 */
      await invalidate([['containers']])
    } catch (error) {
      toast.error('删除镜像 ' + reference + ' 失败：' + errorText(error))
    }
  }

  async function removeVolume(volume: VolumeItem) {
    if (!volume || busyRef.current) return
    const name = volume.name
    const confirmed = await confirmText({
      tone: 'danger',
      title: '删除数据卷 ' + name,
      body: '卷中的数据会一起删除，不可恢复。还被容器使用时 Docker 会拒绝。',
      confirmLabel: '删除数据卷',
      requireText: name,
    })
    if (confirmed === false) return
    try {
      const result = await runs.runDirect('volume_remove', { volume: name }, { confirm: confirmed })
      if (!result.ok) {
        reportFailure('删除数据卷 ' + name + ' 失败：', result.run)
        return
      }
      toast.success('已删除数据卷 ' + name)
      setRunReport(result.run)
      await invalidate([['containers']])
    } catch (error) {
      toast.error('删除数据卷 ' + name + ' 失败：' + errorText(error))
    }
  }

  async function removeNetwork(network: NetworkItem) {
    if (!network || busyRef.current) return
    const name = network.name
    const confirmed = await confirmText({
      tone: 'danger',
      title: '删除网络 ' + name,
      body: '删除后容器间的服务发现会失效；还被容器使用时 Docker 会拒绝。',
      confirmLabel: '删除网络',
      requireText: name,
    })
    if (confirmed === false) return
    try {
      const result = await runs.runDirect('network_remove', { network: name }, { confirm: confirmed })
      if (!result.ok) {
        reportFailure('删除网络 ' + name + ' 失败：', result.run)
        return
      }
      toast.success('已删除网络 ' + name)
      setRunReport(result.run)
      await invalidate([['containers']])
    } catch (error) {
      toast.error('删除网络 ' + name + ' 失败：' + errorText(error))
    }
  }

  /* ---------- 网络 / 数据卷：创建与备注 ---------- */

  /** 创建成功后关框并整域失效：列表、计数与使用关系一起刷新。 */
  function resourceCreated() {
    setResourceDialog(null)
    void invalidate([['containers']])
  }

  /* 备注行内保存：直接写面板数据库；失败抛回单元格就地显示，不弹 toast。 */
  async function saveNetworkNote(network: NetworkItem, note: string) {
    await api.put('/networks/' + encodeURIComponent(network.name) + '/note', { note })
    await invalidate([['containers']])
  }

  async function saveVolumeNote(volume: VolumeItem, note: string) {
    await api.put('/volumes/' + encodeURIComponent(volume.name) + '/note', { note })
    await invalidate([['containers']])
  }

  /* ---------- 清理 ---------- */

  /** 打开清理对话框。传 scopes 时只允许这些范围，初始范围取第一个。 */
  function openCleanup(scopes?: string[]) {
    setCleanupScopes(scopes)
    setCleanupScope(scopes?.[0] ?? 'dangling_images')
    setCleanupOpen(true)
  }

  /* ---------- Compose ---------- */

  async function composeRun(projectItem: ComposeProject, action: 'start' | 'pull') {
    if (!composeOperable(projectItem) || busyRef.current) return
    const external = composeExternal(projectItem)
    const id = action === 'start'
      ? (external ? 'compose_host_up' : 'compose_up')
      : (external ? 'compose_host_pull' : 'compose_pull')
    const label = action === 'start' ? '启动' : '拉取'
    const key = 'compose:' + projectItem.name + ':' + action
    startBusy({ key, name: projectItem.name, verb: action })
    try {
      const params = {
        project: projectItem.name,
        file: composeFile(projectItem),
      }
      const result = await runs.dryThenRun(id, params)
      if (!result.ok) {
        const prefix = result.stage === 'dry' ? '预演没有通过，未改动系统。' : '执行失败。'
        reportFailure(label + ' Compose 项目 ' + projectItem.name + ' 失败：' + prefix, result.run)
        return
      }
      toast.success(
        action === 'start'
          ? '已启动 Compose 项目 ' + projectItem.name
          : '已拉取 Compose 项目 ' + projectItem.name + ' 的镜像',
      )
      setRunReport(result.run)
      await invalidate([['containers']])
    } catch (error) {
      toast.error(label + ' Compose 项目 ' + projectItem.name + ' 失败：' + errorText(error))
    } finally {
      endBusy(key)
    }
  }

  function composeStopDone(projectItem: ComposeProject, removeVolumes: boolean) {
    toast.success(
      removeVolumes
        ? '已停止 Compose 项目 ' + projectItem.name + ' 并删除命名卷'
        : '已停止 Compose 项目 ' + projectItem.name,
    )
    setComposeStop(null)
    void invalidate([['containers']])
  }

  function composeCreated(_name: string) {
    setComposeNewOpen(false)
    setQuickDeployOpen(false)
    setTab('compose')
    void invalidate([['containers']])
  }

  /* ---------- 刷新 ---------- */

  const refreshTargets = useMemo(() => {
    switch (tab) {
      case 'overview':
        return [statusQuery, overviewQuery, imagesQuery, volumesQuery, networksQuery]
      case 'containers':
        return [containersQuery, sitesQuery]
      case 'apps':
        return [statusQuery]
      case 'images-local':
        return [imagesQuery]
      case 'compose':
        return [composeQuery, containersQuery]
      case 'networks':
        return [networksQuery]
      case 'volumes':
        return [volumesQuery]
      case 'registries':
        return [settingsQuery, registriesQuery]
      case 'settings':
        return [settingsQuery]
      default:
        return []
    }
  }, [tab, statusQuery, overviewQuery, imagesQuery, volumesQuery, networksQuery, containersQuery, sitesQuery, composeQuery, settingsQuery, registriesQuery])

  const refreshing = refreshTargets.some((query) => query.isFetching && Boolean(query.data))

  function refresh() {
    for (const query of refreshTargets) void query.refetch()
  }

  /* 摘要卡只吃已加载的查询结果：没有加载过的分段显示「—」，不额外发请求。 */
  const containerData = tab === 'containers'
    ? containersQuery.data ?? overviewQuery.data
    : overviewQuery.data ?? containersQuery.data
  const counts = useMemo(() => ({
    containers: listCount(containerData),
    'images-local': listCount(imagesQuery.data),
    volumes: listCount(volumesQuery.data),
    networks: listCount(networksQuery.data),
    compose: listCount(composeQuery.data),
  }), [containerData, imagesQuery.data, volumesQuery.data, networksQuery.data, composeQuery.data])

  /* ---------- 状态门 ---------- */

  if (mode === 'unknown') {
    if (statusQuery.isError) {
      return (
        <div className="flex flex-col gap-4">
          <PageHeading />
          <Alert variant="destructive">
            <AlertTitle>加载失败</AlertTitle>
            <AlertDescription>{errorText(statusQuery.error)}</AlertDescription>
            <AlertAction>
              <Button size="sm" variant="outline" onClick={() => void statusQuery.refetch()}>重试</Button>
            </AlertAction>
          </Alert>
        </div>
      )
    }
    return (
      <div className="flex flex-col gap-4">
        <PageHeading />
        {PAGE_SKELETON}
      </div>
    )
  }

  if (mode === 'missing' || mode === 'daemon') {
    return (
      <div className="flex flex-col gap-4">
        <PageHeading />
        <Card>
          <div className="p-4">
            <EmptyState
              icon={mode === 'missing' ? ServerIcon : ContainerIcon}
              title={mode === 'missing' ? '这台机器没有安装 Docker' : 'Docker daemon 无法连接'}
              body={statusQuery.data?.reason || undefined}
              action={
                mode === 'missing' ? (
                  <div className="flex flex-wrap items-center justify-center gap-2">
                    <Button
                      size="sm"
                      disabled={!dockerRuntime}
                      onClick={() => setDockerDialogOpen(true)}
                    >
                      <ServerIcon data-icon="inline-start" />
                      安装 Docker 引擎
                    </Button>
                    <Button variant="outline" size="sm" disabled={rechecking} onClick={() => void recheck()}>
                      <RefreshCwIcon data-icon="inline-start" className={rechecking ? 'animate-spin' : undefined} />
                      {rechecking ? '检测中…' : '重新检测'}
                    </Button>
                  </div>
                ) : (
                  <Button variant="outline" size="sm" disabled={rechecking} onClick={() => void recheck()}>
                    <RefreshCwIcon data-icon="inline-start" className={rechecking ? 'animate-spin' : undefined} />
                    {rechecking ? '检测中…' : '重新检测'}
                  </Button>
                )
              }
            />
          </div>
        </Card>

        <SystemAppDialog
          item={dockerRuntime ?? null}
          open={dockerDialogOpen}
          onOpenChange={setDockerDialogOpen}
          onShowReport={setRunReport}
          onInstalled={() => {
            setDockerDialogOpen(false)
            void recheck()
            void queryClient.invalidateQueries({ queryKey: ['runtimes'] })
          }}
        />
        <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
      </div>
    )
  }

  /* 状态接口说正常，但列表返回 503：以列表为准把整页切成 daemon。 */
  const daemonListError =
    (tab === 'containers' && containersQuery.isError && isDaemonError(containersQuery.error)) ||
    (tab === 'overview' && overviewQuery.isError && isDaemonError(overviewQuery.error)) ||
    (tab === 'compose' && containersQuery.isError && isDaemonError(containersQuery.error))
  if (daemonListError) {
    return (
      <div className="flex flex-col gap-4">
        <PageHeading />
        <Card>
          <div className="p-4">
            <EmptyState
              icon={ContainerIcon}
              title="Docker daemon 无法连接"
              body={errorText(tab === 'overview' ? overviewQuery.error : containersQuery.error)}
              action={
                <Button variant="outline" size="sm" disabled={rechecking} onClick={() => void recheck()}>
                  <RefreshCwIcon data-icon="inline-start" className={rechecking ? 'animate-spin' : undefined} />
                  {rechecking ? '检测中…' : '重新检测'}
                </Button>
              }
            />
          </div>
        </Card>
        <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
      </div>
    )
  }

  const filteredCount = project || name
    ? filterByName(filterByProject(containersQuery.data?.items || [], project), name).length
    : undefined
  const sites = sitesQuery.data && Array.isArray(sitesQuery.data.items) ? sitesQuery.data.items : []
  return (
    <div className="flex flex-col gap-4">
      <PageHeading
        actions={
          <>
            <Button variant="default" size="sm" onClick={() => setQuickDeployOpen(true)}>
              <RocketIcon data-icon="inline-start" />
              快速部署…
            </Button>
            <Button variant="outline" size="sm" onClick={() => setPullOpen(true)}>
              <DownloadIcon data-icon="inline-start" />
              拉取镜像…
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={refreshing}
              onClick={refresh}
            >
              <RefreshCwIcon data-icon="inline-start" className={refreshing ? 'animate-spin' : undefined} />
              刷新
            </Button>
          </>
        }
      />


      <Tabs value={tab} onValueChange={(value) => setTab(normalizeTab(value))}>
        <TabsList
          variant="line"
          aria-label="Docker 页签"
          className="h-auto w-full max-w-full justify-start gap-0 overflow-x-auto rounded-none border-b border-border bg-transparent p-0 [scrollbar-width:none] max-[959px]:min-h-[40px]"
        >
          {TABS.map((item) => {
            const countKey = COUNT_TAB[item.id]
            const count = countKey ? counts[countKey] : undefined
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
      </Tabs>

      {tab === 'containers' && project ? (
        <Alert role="status" className="border-primary/30 bg-accent">
          <AlertTitle>只看 Compose 项目 {project} 的容器。</AlertTitle>
          {filteredCount !== undefined ? (
            <AlertDescription>当前 {filteredCount} 个；显示全部可回到完整列表。</AlertDescription>
          ) : null}
          <AlertAction>
            <Button size="sm" variant="outline" onClick={clearProject}>显示全部</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {tab === 'containers' && name ? (
        <Alert role="status" className="border-primary/30 bg-accent">
          <AlertTitle>只看名称包含 {name} 的容器。</AlertTitle>
          {filteredCount !== undefined ? (
            <AlertDescription>当前 {filteredCount} 个；显示全部可回到完整列表。</AlertDescription>
          ) : null}
          <AlertAction>
            <Button size="sm" variant="outline" onClick={clearName}>显示全部</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {tab === 'overview' ? (
        <OverviewTab
          status={statusQuery}
          containers={overviewQuery}
          images={imagesQuery}
          volumes={volumesQuery}
          networks={networksQuery}
          onCleanup={() => openCleanup()}
        />
      ) : null}

      {tab === 'containers' ? (
        <ContainersTab
          query={containersQuery}
          project={project}
          name={name}
          busy={busy}
          sites={sites}
          onVerb={(container, verb) => void containerVerb(container, verb)}
          onLogs={(container) => {
            setDrawerContainer(container)
            setDrawerName(container.name)
          }}
          onDelete={(container) => void removeContainer(container)}
          onProxy={openProxy}
          onCleanup={() => openCleanup(['stopped_containers'])}
        />
      ) : null}

      {tab === 'apps' ? (
        <>
          <StoreSection
            scope="docker"
            onShowReport={setRunReport}
            onOpenDeploy={() => {
              document.getElementById('apps-installed')?.scrollIntoView({ behavior: 'smooth', block: 'start' })
            }}
          />
          <DeploySection
            onShowReport={setRunReport}
            onOpenRuntimes={() => {
              document.getElementById('apps-catalog')?.scrollIntoView({ behavior: 'smooth', block: 'start' })
            }}
          />
        </>
      ) : null}

      {tab === 'images-local' ? (
        <LocalImagesTab
          query={imagesQuery}
          onDelete={(image) => void removeImage(image)}
          onCleanup={() => openCleanup(['dangling_images'])}
        />
      ) : null}

      {tab === 'compose' ? (
        <ComposeWorkbench
          query={composeQuery}
          containers={containersQuery}
          busy={busy}
          active={tab === 'compose'}
          onStart={(item) => void composeRun(item, 'start')}
          onPull={(item) => void composeRun(item, 'pull')}
          onStop={(item) => setComposeStop(item)}
          onView={(item) => showProject(item.name)}
          onNew={() => setComposeNewOpen(true)}
          onEdit={(project, config) => setComposeEdit({ project, config })}
        />
      ) : null}

      {tab === 'networks' ? (
        <NetworksTab
          query={networksQuery}
          onDelete={(network) => void removeNetwork(network)}
          onCleanup={() => openCleanup(['unused_networks'])}
          onAdd={() => setResourceDialog('network')}
          onSaveNote={saveNetworkNote}
        />
      ) : null}

      {tab === 'volumes' ? (
        <VolumesTab
          query={volumesQuery}
          onDelete={(volume) => void removeVolume(volume)}
          onCleanup={() => openCleanup(['unused_volumes'])}
          onAdd={() => setResourceDialog('volume')}
          onSaveNote={saveVolumeNote}
        />
      ) : null}

      {tab === 'registries' ? <RegistriesTab query={settingsQuery} registries={registriesQuery} /> : null}
      {tab === 'settings' ? <DockerSettingsTab query={settingsQuery} /> : null}

      <ContainerDrawer
        open={drawerName != null}
        name={drawerName}
        container={drawerContainer}
        busy={busy}
        onOpenChange={(open) => {
          if (!open) {
            setDrawerName(null)
            setDrawerContainer(null)
          }
        }}
        onVerb={(container, verb) => void containerVerb(container, verb)}
        onDelete={(container) => void removeContainer(container)}
        onProxy={openProxy}
        onTerminal={setTerminal}
      />

      {terminal !== null ? (
        <Suspense
          fallback={
            <div
              role="status"
              className="fixed inset-0 z-50 flex items-center justify-center bg-background/80 text-sm text-ink-3"
            >
              正在加载终端…
            </div>
          }
        >
          <TerminalDialog
            open
            cwd={null}
            containerName={terminal.name}
            title={'容器终端 · ' + terminal.name}
            onOpenChange={(open) => {
              if (!open) setTerminal(null)
            }}
          />
        </Suspense>
      ) : null}

      <ImagePullDialog
        open={pullOpen}
        onClose={() => setPullOpen(false)}
        runs={runs}
        onDone={(image) => {
          setPullOpen(false)
          toast.success('已拉取 ' + image)
          /* 拉取会新增镜像，也可能让依赖它的 Compose/容器计数变化：整域失效。 */
          void invalidate([['containers']])
        }}
        onRun={setRunReport}
      />

      <ResourceCreateDialog
        open={resourceDialog != null}
        kind={resourceDialog ?? 'network'}
        onClose={() => setResourceDialog(null)}
        runs={runs}
        onCreated={resourceCreated}
        onRun={setRunReport}
      />

      <ComposeStopDialog
        open={composeStop != null}
        project={composeStop}
        onClose={() => setComposeStop(null)}
        runs={runs}
        onDone={composeStopDone}
        onRun={setRunReport}
      />

      <ComposeProjectDialog
        mode="create"
        open={composeNewOpen}
        onClose={() => setComposeNewOpen(false)}
        projects={composeQuery.data?.items || []}
        api={api}
        runs={runs}
        confirm={confirm}
        onDone={composeCreated}
        onRun={setRunReport}
      />

      <ComposeProjectDialog
        mode="edit"
        open={composeEdit != null}
        projectName={composeEdit?.project.name}
        initialYaml={composeFileContent(composeEdit?.config.compose)}
        initialEnv={composeFileContent(composeEdit?.config.env)}
        projects={composeQuery.data?.items || []}
        api={api}
        runs={runs}
        confirm={confirm}
        onClose={() => setComposeEdit(null)}
        onDone={(name) => {
          setComposeEdit(null)
          composeCreated(name)
        }}
        onRun={setRunReport}
      />

      <QuickDeployDialog
        open={quickDeployOpen}
        onClose={() => setQuickDeployOpen(false)}
        projects={composeQuery.data?.items || []}
        api={api}
        runs={runs}
        confirm={confirm}
        onCreated={composeCreated}
        onRun={setRunReport}
      />

      <CleanupDialog
        open={cleanupOpen}
        onClose={() => setCleanupOpen(false)}
        api={api}
        runs={runs}
        confirm={confirm}
        onRun={setRunReport}
        onCompleted={async () => { await invalidate([['containers']]) }}
        initialScope={cleanupScope}
        scopes={cleanupScopes}
      />

      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
      {confirmDialog}
      {confirmTextDialog}
    </div>
  )
}