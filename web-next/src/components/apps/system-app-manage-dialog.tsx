/* Docker / PHP / Node 的整机管理对话框。
 *
 * Nginx 有专用页面（NginxManageDialog）；这里给其余系统应用一个同构的
 * 管理入口：
 * - Docker：服务、daemon.json、运行状态、journal、版本；
 * - PHP：按版本切换 FPM 服务、php.ini/pool 配置、状态、journal、版本；
 * - Node：托管版本与目录状态（没有系统服务/统一配置）。
 *
 * 配置编辑复用文件页的 `/files/read`、`/files/write`：宿主配置会要求
 * 当前密码并在写前备份；这里不另写一套路径策略。服务动作只走
 * `ServiceActionDialog` 的既有剧本。 */

import { useEffect, useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router'
import {
  ActivityIcon,
  FileCode2Icon,
  PuzzleIcon,
  RefreshCwIcon,
  SearchIcon,
  ServerIcon,
  SettingsIcon,
  TerminalIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { EmptyState } from '@/components/empty-state'
import { useConfirm } from '@/components/confirm-dialog'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { Textarea } from '@/components/ui/textarea'
import { errorText } from '@/components/resource-view'
import { useFileReauth } from '@/lib/files'
import { readTextFile, writeTextFile, type TextFile } from '@/lib/files'
import {
  SERVICE_ACTIONS,
  journalText,
  serviceActionAvailability,
  statusInfo,
  useServiceDetail,
  useServiceLogs,
  type ServiceActionOp,
} from '@/lib/system-services'
import { useDockerSettings, type DockerSettings } from '@/lib/containers'
import {
  usePhpExtensionCatalog,
  usePhpExtensions,
  type PhpExtensionCatalog,
  type PhpExtensionCatalogItem,
  type PhpExtensions,
} from '@/lib/php-extensions'
import { failureText } from '@/lib/runs'
import { toast } from '@/lib/toast'
import { ApiError } from '@/lib/api'
import { useServices } from '@/lib/services'
import type {
  DockerStatus,
  NodeStatus,
  PhpStatus,
  PhpVersionStatus,
  RuntimeItem,
} from '@/lib/apps'
import { ServiceActionDialog } from '@/components/services/service-action-dialog'

type SystemTab = 'service' | 'config' | 'status' | 'logs' | 'version' | 'extensions'

const TABS: Array<{ id: SystemTab; label: string; icon: typeof ServerIcon }> = [
  { id: 'service', label: '服务', icon: ServerIcon },
  { id: 'config', label: '配置文件', icon: FileCode2Icon },
  { id: 'status', label: '运行状态', icon: ActivityIcon },
  { id: 'logs', label: '日志', icon: TerminalIcon },
  { id: 'version', label: '版本', icon: SettingsIcon },
  { id: 'extensions', label: '扩展', icon: PuzzleIcon },
]

export interface SystemAppManageDialogProps {
  open: boolean
  item: RuntimeItem | null
  /** 只渲染管理内容，不再包一层 Dialog / DialogHeader（供统一详情对话框的配置页签复用）。 */
  embedded?: boolean
  onOpenChange: (open: boolean) => void
  onInstall?: () => void
  onUninstall?: () => void
}

export function SystemAppManageDialog({
  open,
  item,
  embedded = false,
  onOpenChange,
  onInstall,
  onUninstall,
}: SystemAppManageDialogProps) {
  const isNode = item?.runtime === 'node'
  const isDocker = item?.runtime === 'docker'
  const isPhp = item?.runtime === 'php'
  const phpStatus = useMemo(
    () => (isPhp ? (item?.status as PhpStatus) : null),
    [isPhp, item?.status],
  )
  const nodeStatus = useMemo(
    () => (isNode ? (item?.status as NodeStatus) : null),
    [isNode, item?.status],
  )
  const dockerStatus = useMemo(
    () => (isDocker ? (item?.status as DockerStatus) : null),
    [isDocker, item?.status],
  )
  const phpVersions = phpStatus?.versions ?? []
  const [phpVersion, setPhpVersion] = useState('')
  const [tab, setTab] = useState<SystemTab>('service')
  const [action, setAction] = useState<ServiceActionOp | null>(null)

  useEffect(() => {
    if (!open) return
    setTab(isNode ? 'version' : 'service')
    setAction(null)
    setPhpVersion((current) => {
      if (current && phpVersions.some((row) => row.version === current)) return current
      return phpVersions[0]?.version ?? ''
    })
    // 只在本对话框打开或运行时/版本列表变化时重置。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, item?.runtime, phpVersions.map((row) => row.version).join(',')])

  const selectedPhp = phpVersions.find((row) => row.version === phpVersion) ?? phpVersions[0] ?? null
  const unit = serviceUnit(item?.runtime ?? '', selectedPhp)
  const service = useServiceDetail(open && unit ? unit : null)
  const logs = useServiceLogs(open && unit ? unit : null)
  const dockerSettings = useDockerSettings(open && isDocker)
  // 只在「扩展」页签打开时查询；切走页签 enabled=false，不再请求。
  const extensions = usePhpExtensions(
    selectedPhp?.version ?? null,
    open && isPhp && tab === 'extensions',
  )
  // ADR-043：可管理扩展目录与模块只读视图是两个独立端点，各自缓存。
  const extensionCatalog = usePhpExtensionCatalog(
    selectedPhp?.version ?? null,
    open && isPhp && tab === 'extensions',
  )
  const serviceItem = service.data?.item ?? null
  const serviceNote = service.data?.note
  const serviceState = statusInfo({
    active: serviceItem?.active_state,
    sub: serviceItem?.sub_state,
    load: serviceItem?.load_state,
  })

  if (!item) return null

  const tabs = isNode
    ? TABS.filter((entry) => entry.id === 'version' || entry.id === 'status')
    : isPhp
      ? TABS
      : TABS.filter((entry) => entry.id !== 'extensions')

  const header = (
    <DialogHeader>
      <DialogTitle className="flex flex-wrap items-center gap-2">
        {item.label}
        <Badge variant="neutral">系统应用</Badge>
        {isPhp ? <Badge variant="outline">PHP-FPM</Badge> : null}
        {isDocker ? <Badge variant="outline">Docker</Badge> : null}
      </DialogTitle>
      <DialogDescription>
        {isNode
          ? '查看面板托管的 Node 版本与目录；Node 没有统一系统服务或配置文件。'
          : '服务动作、配置文件、运行状态、日志与版本。配置保存复用文件页的再认证与备份，不会绕过宿主配置策略。'}
      </DialogDescription>
    </DialogHeader>
  )

  const content = (
    <>
      <Tabs value={tab} onValueChange={(value) => setTab(value as SystemTab)} className="min-w-0">
            <div className="min-w-0 overflow-x-auto pb-1.5">
              <TabsList variant="line" className="w-max min-w-full justify-start">
                {tabs.map((entry) => (
                  <TabsTrigger key={entry.id} value={entry.id} className="shrink-0">
                    <entry.icon data-icon="inline-start" />
                    {entry.label}
                  </TabsTrigger>
                ))}
              </TabsList>
            </div>

            {!isNode ? (
              <TabsContent value="service" className="flex flex-col gap-3">
                {isPhp ? (
                  <Field>
                    <FieldLabel htmlFor="system-app-php-version">PHP 版本</FieldLabel>
                    <NativeSelect
                      id="system-app-php-version"
                      className="w-full max-[959px]:h-10"
                      value={phpVersion}
                      onChange={(event) => setPhpVersion(event.target.value)}
                    >
                      {phpVersions.map((row) => (
                        <option key={row.version} value={row.version}>
                          PHP {row.version} · {row.fpm_unit}
                        </option>
                      ))}
                    </NativeSelect>
                    <FieldDescription>服务动作只作用于所选版本的 PHP-FPM。</FieldDescription>
                  </Field>
                ) : null}

                {service.isPending ? <Skeleton className="h-20 w-full" /> : null}
                {service.isError ? (
                  <Alert variant="destructive">
                    <AlertTitle>服务状态加载失败</AlertTitle>
                    <AlertDescription>{errorText(service.error)}</AlertDescription>
                  </Alert>
                ) : null}
                {serviceNote ? <Alert variant="warning"><AlertDescription>{serviceNote}</AlertDescription></Alert> : null}
                <div className="flex flex-wrap items-center gap-2 rounded-md border bg-muted/30 p-3">
                  <span className="text-xs text-ink-3">当前状态</span>
                  <Badge variant={serviceState.tone === 'unknown' ? 'neutral' : serviceState.tone as 'ok' | 'warn' | 'danger' | 'muted'}>
                    {serviceState.label}
                  </Badge>
                  {serviceItem?.main_pid ? <span className="mono text-xs text-ink-3">PID {serviceItem.main_pid}</span> : null}
                  {unit ? <span className="mono text-xs text-ink-3">{unit}</span> : null}
                </div>
                <div className="grid grid-cols-2 gap-2 min-[560px]:grid-cols-3">
                  {SERVICE_ACTIONS.map((def) => {
                    const availability = serviceActionAvailability(def.op, serviceItem, {
                      loading: service.isPending,
                      note: serviceNote,
                    })
                    return (
                      <Button
                        key={def.op}
                        size="sm"
                        variant="outline"
                        disabled={!availability.enabled}
                        title={availability.reason}
                        onClick={() => setAction(def.op)}
                      >
                        {def.label}
                      </Button>
                    )
                  })}
                </div>
                <p className="text-xs text-ink-3">执行前需要当前密码；受保护单元由后端拒绝。</p>
              </TabsContent>
            ) : null}

            {!isNode ? (
              <TabsContent value="config" className="flex flex-col gap-3">
                {isDocker ? (
                  <ConfigFileEditor
                    options={[{
                      label: 'daemon.json',
                      path: dockerSettings.data?.daemon_config || '/etc/docker/daemon.json',
                    }]}
                    restartHint="保存后需要重启 Docker 才会生效；不会自动重启。"
                  />
                ) : null}
                {isPhp ? (
                  selectedPhp ? (
                    <ConfigFileEditor
                      key={selectedPhp.version}
                      options={phpConfigOptions(selectedPhp)}
                      restartHint={`保存后需要重载/重启 ${selectedPhp.fpm_unit} 才会生效。`}
                    />
                  ) : (
                    <Alert><AlertDescription>没有可配置的 PHP 版本。</AlertDescription></Alert>
                  )
                ) : null}
              </TabsContent>
            ) : null}

            <TabsContent value="status" className="flex flex-col gap-3">
              {isDocker ? (
                <DockerStatusPanel item={item} status={dockerStatus} settings={dockerSettings.data} loading={dockerSettings.isPending} error={dockerSettings.error} />
              ) : null}
              {isPhp ? <PhpStatusPanel status={phpStatus} /> : null}
              {isNode ? <NodeStatusPanel status={nodeStatus} /> : null}
            </TabsContent>

            {!isNode ? (
              <TabsContent value="logs" className="flex flex-col gap-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="mono min-w-0 truncate text-xs text-ink-3" title={unit ?? undefined}>
                    {unit ? `${unit} journal` : '服务日志'}
                  </span>
                  <Button size="xs" variant="ghost" disabled={logs.isFetching} onClick={() => void logs.refetch()}>
                    <RefreshCwIcon data-icon="inline-start" />
                    刷新
                  </Button>
                </div>
                {logs.isError ? <Alert variant="destructive"><AlertDescription>{errorText(logs.error)}</AlertDescription></Alert> : null}
                {logs.data?.note ? <Alert variant="warning"><AlertDescription>{logs.data.note}</AlertDescription></Alert> : null}
                {logs.isPending ? <Skeleton className="h-40 w-full" /> : null}
                {logs.data ? (
                  <pre className="mono max-h-[420px] min-w-0 overflow-auto whitespace-pre-wrap break-words rounded-md border bg-muted/40 p-3 text-xs">
                    {journalText(logs.data.text) || '（暂无日志）'}
                  </pre>
                ) : null}
              </TabsContent>
            ) : null}

            <TabsContent value="version" className="flex flex-col gap-3">
              {isDocker ? (
                <div className="grid gap-2 min-[560px]:grid-cols-2">
                  <Metric label="客户端版本" value={dockerStatus?.client_version ?? '未知'} />
                  <Metric label="服务端版本" value={dockerStatus?.server_version ?? '未知'} />
                  <Metric label="Compose" value={dockerStatus?.compose_version ?? '不可用'} />
                  <Metric label="daemon" value={dockerStatus?.daemon_running ? '运行中' : '不可达'} />
                </div>
              ) : null}
              {isPhp ? (
                <VersionRows
                  rows={phpVersions.map((row) => ({
                    version: row.version,
                    detail: `${row.fpm_unit} · ${row.fpm_state}`,
                    ok: row.fpm_running,
                  }))}
                  onInstall={item.installable.supported ? onInstall : undefined}
                  installLabel="安装 PHP 版本"
                />
              ) : null}
              {isNode ? (
                <VersionRows
                  rows={(nodeStatus?.versions ?? []).map((row) => ({
                    version: row.version,
                    detail: row.dir,
                    ok: row.bin_present,
                  }))}
                  onInstall={item.installable.supported ? onInstall : undefined}
                  installLabel="安装 Node 版本"
                />
              ) : null}
              {isPhp || isNode ? (
                <p className="text-xs text-ink-3">
                  新版本安装会走运行时安装剧本；卸载在应用详情底部按版本执行。
                </p>
              ) : null}
            </TabsContent>

            {isPhp ? (
              <TabsContent value="extensions" className="flex flex-col gap-3">
                <PhpExtensionsPanel
                  key={selectedPhp?.version ?? 'none'}
                  version={selectedPhp?.version ?? ''}
                  data={extensions.data ?? null}
                  pending={extensions.isPending}
                  error={extensions.isError ? extensions.error : null}
                  onRetry={() => void extensions.refetch()}
                  catalog={extensionCatalog.data ?? null}
                  catalogPending={extensionCatalog.isPending}
                  catalogError={extensionCatalog.isError ? extensionCatalog.error : null}
                  onCatalogRetry={() => void extensionCatalog.refetch()}
                  onChanged={() => {
                    // 成功后同时刷新只读模块视图与目录状态；不做乐观更新。
                    void extensions.refetch()
                    void extensionCatalog.refetch()
                  }}
                />
              </TabsContent>
            ) : null}
      </Tabs>

      <DialogFooter className={embedded ? 'mx-0 mb-0 flex-wrap justify-between gap-2 rounded-lg border-t px-0' : 'flex-wrap justify-between gap-2'}>
        <div>
          {onUninstall ? (
            <Button variant="danger" onClick={onUninstall}>卸载 {item.label}</Button>
          ) : null}
        </div>
        <Button variant="outline" onClick={() => onOpenChange(false)}>关闭</Button>
      </DialogFooter>
    </>
  )

  const serviceDialog = (
    <ServiceActionDialog
      open={action !== null}
      unit={unit ?? ''}
      op={action}
      detail={serviceItem}
      onOpenChange={(next) => { if (!next) setAction(null) }}
      onFinished={() => {
        void service.refetch()
        void logs.refetch()
      }}
    />
  )

  if (embedded) {
    return (
      <>
        <div className="flex min-w-0 flex-col gap-3">{content}</div>
        {serviceDialog}
      </>
    )
  }

  return (
    <>
      <Dialog open={open} onOpenChange={onOpenChange}>
        <DialogContent className="max-h-[90vh] w-[calc(100vw-2rem)] overflow-y-auto sm:max-w-4xl">
          {header}
          {content}
        </DialogContent>
      </Dialog>
      {serviceDialog}
    </>
  )
}

/** PHP 扩展页签：上半部是 ADR-043 的固定目录管理（安装/启用/停用/卸载），
 *  下半部保留原有 CLI 只读诊断（已加载模块、Zend、ini）。管理动作只接受目录
 *  条目，参数只传 op / version / extension；包名由后端生成，前端不拼。 */
type PhpExtensionOp = 'install' | 'enable' | 'disable' | 'remove'

const EXTENSION_OP_LABEL: Record<PhpExtensionOp, string> = {
  install: '安装',
  enable: '启用',
  disable: '停用',
  remove: '卸载',
}

/** 目录状态徽标：未知（null）绝不写成「未安装 / 已停用」。 */
function catalogStatus(item: PhpExtensionCatalogItem): {
  label: string
  variant: 'ok' | 'warn' | 'muted' | 'neutral'
} {
  if (item.enabled === true) return { label: '已启用', variant: 'ok' }
  if (item.installed === false) return { label: '未安装', variant: 'muted' }
  if (item.installed === true && item.enabled === false) {
    return { label: '已安装未启用', variant: 'warn' }
  }
  return { label: '状态未知', variant: 'neutral' }
}

/** 确认框正文：写清后果与可逆性；卸载明确「保留配置、可能影响站点」。 */
function extensionConfirmBody(item: PhpExtensionCatalogItem, op: PhpExtensionOp, version: string) {
  if (op === 'install') {
    return (
      <span>
        将安装发行版包 <code className="mono break-all">{item.package}</code>（PHP {version}）。
        不会添加仓库或第三方扩展；安装完成后会检查加载状态，未加载时需要检查 FPM / ini。
      </span>
    )
  }
  if (op === 'remove') {
    return (
      <span>
        将移除发行版包 <code className="mono break-all">{item.package}</code>（PHP {version}）。
        不会 purge、不会 autoremove，<strong>/etc/php 下的配置保留</strong>；
        依赖该扩展的站点或应用可能受影响。
      </span>
    )
  }
  return (
    <span>
      将{EXTENSION_OP_LABEL[op]}模块 <code className="mono break-all">{item.module}</code>（PHP {version}）。
      {op === 'disable'
        ? '依赖该扩展的站点可能出错；可随时用「启用」恢复。'
        : '可随时用「停用」恢复。'}
    </span>
  )
}

function extensionSuccessText(item: PhpExtensionCatalogItem, op: PhpExtensionOp): string {
  if (op === 'install') return item.label + ' 已安装'
  if (op === 'enable') return item.label + ' 已启用'
  if (op === 'disable') return item.label + ' 已停用'
  return item.label + ' 已卸载，配置保留'
}

function PhpExtensionsPanel({
  version,
  data,
  pending,
  error,
  onRetry,
  catalog,
  catalogPending,
  catalogError,
  onCatalogRetry,
  onChanged,
}: {
  version: string
  data: PhpExtensions | null
  pending: boolean
  error: unknown
  onRetry: () => void
  catalog: PhpExtensionCatalog | null
  catalogPending: boolean
  catalogError: unknown
  onCatalogRetry: () => void
  onChanged: () => void
}) {
  const { runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [search, setSearch] = useState('')
  const [busy, setBusy] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const keyword = search.trim().toLowerCase()
  const matches = (name: string) => keyword === '' || name.toLowerCase().includes(keyword)
  const modules = data ? data.modules.filter(matches) : []
  const zendModules = data ? data.zend_modules.filter(matches) : []
  const total = data ? data.modules.length + data.zend_modules.length : 0
  const visible = modules.length + zendModules.length
  const supported = catalog?.supported === true
  const catalogItems = catalog?.items ?? []

  /** 目录动作统一入口：普通确认 → dry-run → 当前密码再认证 → 真实执行。
   *  只有预演与执行都成功才提示成功；失败原样展示报告摘要。 */
  async function runExtensionAction(item: PhpExtensionCatalogItem, op: PhpExtensionOp) {
    if (busy !== null) return
    const verb = EXTENSION_OP_LABEL[op]
    const approved = await confirm({
      title: verb + ' ' + item.label,
      body: extensionConfirmBody(item, op, version),
      confirmLabel: '确认' + verb,
      tone: op === 'remove' ? 'danger' : 'default',
      requireText: op === 'remove' ? item.id : undefined,
    })
    if (!approved) return
    setBusy(item.id)
    setActionError(null)
    try {
      const params: Record<string, string> = {
        op,
        version,
        extension: item.id,
      }
      // remove 的第二道门槛：confirm 必须逐字等于 extension，由后端再次校验。
      if (op === 'remove') params.confirm = item.id
      const result = await runs.dryThenRun('php_extension', params, { timeoutMs: 0 })
      if (!result.ok) {
        setActionError(failureText(result.run))
        // 失败也可能已经完成部分步骤；刷新两者，但绝不改成本地推断的状态。
        onChanged()
        return
      }
      toast.success(extensionSuccessText(item, op))
      onChanged()
    } catch (runError) {
      setActionError(errorText(runError))
    } finally {
      setBusy(null)
    }
  }

  if (version === '') {
    return <Alert><AlertDescription>没有可查询的 PHP 版本。</AlertDescription></Alert>
  }

  return (
    <div className="flex min-w-0 flex-col gap-3">
      {confirmDialog}

      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <span className="mono text-sm font-medium">PHP {version}</span>
        {data?.binary ? <span className="mono text-xs text-ink-3">CLI {data.binary}</span> : null}
        <span className="text-xs text-ink-3">扩展管理</span>
        {busy !== null ? (
          <span role="status" className="text-xs text-ink-3">正在执行扩展操作（预演 + 当前密码再认证）…</span>
        ) : null}
      </div>

      {actionError ? (
        <Alert variant="destructive">
          <AlertTitle>扩展操作失败</AlertTitle>
          <AlertDescription className="break-words">{actionError}</AlertDescription>
        </Alert>
      ) : null}

      <div className="flex min-w-0 flex-col gap-2">
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
          <span className="text-sm font-medium">可管理扩展</span>
          {catalog ? (
            <span className="text-xs text-ink-3">
              目录 {catalog.items.length} 项{catalog.family ? ' · ' + catalog.family : ''}
            </span>
          ) : null}
        </div>

        {catalog && !catalog.supported ? (
          <Alert variant="warning">
            <AlertTitle>当前发行版只读</AlertTitle>
            <AlertDescription className="break-words">
              {catalog.note ??
                'RHEL 系与未知发行版的包名、扩展启停语义不同，暂不提供扩展安装/启停；以下目录仅供查看。'}
            </AlertDescription>
          </Alert>
        ) : catalog?.note ? (
          <Alert variant="warning">
            <AlertDescription className="break-all">{catalog.note}</AlertDescription>
          </Alert>
        ) : null}

        {catalogPending && !catalog ? (
          <div className="flex flex-col gap-2">
            <span className="text-xs text-ink-3">正在读取可管理扩展目录…</span>
            <Skeleton className="h-24 w-full" />
          </div>
        ) : null}

        {catalogError ? (
          <Alert variant="destructive">
            <AlertTitle>可管理扩展目录读取失败</AlertTitle>
            <AlertDescription className="break-words">{errorText(catalogError)}</AlertDescription>
            <AlertAction>
              <Button size="sm" variant="outline" className="max-[959px]:h-11" onClick={onCatalogRetry}>
                重试目录
              </Button>
            </AlertAction>
          </Alert>
        ) : null}

        {catalog && catalog.items.length === 0 ? (
          <Alert><AlertDescription>目录里没有可管理的扩展。</AlertDescription></Alert>
        ) : null}

        {catalogItems.length > 0 ? (
          <ul
            aria-label="可管理扩展列表"
            className="grid min-w-0 grid-cols-1 gap-2 min-[860px]:grid-cols-2"
          >
            {catalogItems.map((item) => {
              const status = catalogStatus(item)
              const buttonsDisabled = busy !== null || !supported
              return (
                <li
                  key={item.id}
                  data-extension-id={item.id}
                  className="flex min-w-0 flex-col gap-2 rounded-md border bg-muted/20 p-3"
                >
                  <div className="flex min-w-0 flex-wrap items-center gap-2">
                    <span className="min-w-0 break-words text-sm font-medium">{item.label}</span>
                    <Badge variant={status.variant}>{status.label}</Badge>
                  </div>
                  <div className="flex min-w-0 flex-col gap-0.5 text-xs text-ink-3">
                    <span className="min-w-0 break-all">
                      包名 <span className="mono">{item.package || '—'}</span>
                    </span>
                    <span className="min-w-0 break-all">
                      模块 <span className="mono">{item.module || '—'}</span>
                    </span>
                  </div>
                  {item.installed === null || item.enabled === null ? (
                    <span className="text-xs text-ink-3">
                      状态未知：后端未能读取包或模块状态，相关操作已禁用。
                    </span>
                  ) : null}
                  <div className="flex flex-wrap gap-2">
                    {item.can_install ? (
                      <Button
                        size="xs"
                        variant="outline"
                        disabled={buttonsDisabled || item.installed === null}
                        onClick={() => void runExtensionAction(item, 'install')}
                      >
                        安装
                      </Button>
                    ) : null}
                    {item.can_toggle && item.enabled === false ? (
                      <Button
                        size="xs"
                        variant="outline"
                        disabled={buttonsDisabled}
                        onClick={() => void runExtensionAction(item, 'enable')}
                      >
                        启用
                      </Button>
                    ) : null}
                    {item.can_toggle && item.enabled === true ? (
                      <Button
                        size="xs"
                        variant="outline"
                        disabled={buttonsDisabled}
                        onClick={() => void runExtensionAction(item, 'disable')}
                      >
                        停用
                      </Button>
                    ) : null}
                    {item.can_remove ? (
                      <Button
                        size="xs"
                        variant="danger"
                        disabled={buttonsDisabled || item.installed === null}
                        onClick={() => void runExtensionAction(item, 'remove')}
                      >
                        卸载
                      </Button>
                    ) : null}
                  </div>
                </li>
              )
            })}
          </ul>
        ) : null}

        <p className="text-xs text-ink-3">
          只管理内置目录中的扩展：不接受任意包名、PECL 或远程脚本；真实执行需要当前密码。
          安装只使用发行版仓库；卸载保留 /etc/php 配置（不 purge、不自动删除依赖），
          可能影响依赖该扩展的站点。
        </p>
      </div>

      <div className="flex min-w-0 flex-col gap-3 border-t pt-3">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <span className="text-sm font-medium">已加载模块</span>
          <span className="text-xs text-ink-3">只读诊断</span>
        </div>

        {pending && !data ? (
          <div className="flex flex-col gap-2">
            <span className="text-xs text-ink-3">正在读取 PHP 扩展…</span>
            <Skeleton className="h-24 w-full" />
          </div>
        ) : null}

        {error ? (
          <Alert variant="destructive">
            <AlertTitle>PHP 扩展读取失败</AlertTitle>
            <AlertDescription className="break-words">{errorText(error)}</AlertDescription>
            <AlertAction>
              <Button size="sm" variant="outline" className="max-[959px]:h-11" onClick={onRetry}>重试</Button>
            </AlertAction>
          </Alert>
        ) : null}

        {data && !data.available ? (
          <div className="flex min-w-0 flex-col gap-2">
            <EmptyState
              icon={PuzzleIcon}
              title="未读取到 PHP 扩展"
              body={data.note ?? '当前 CLI 没有返回可读的扩展信息。'}
            />
            <Alert>
              <AlertDescription>
                只读诊断：未执行安装/启用。请确认 PHP CLI 可用，或在「服务」页检查所选版本的 FPM。
              </AlertDescription>
            </Alert>
          </div>
        ) : null}

        {data && data.available ? (
          <>
            {data.note ? (
              <Alert variant="warning">
                <AlertDescription className="break-all">{data.note}</AlertDescription>
              </Alert>
            ) : null}
            <div className="flex flex-wrap gap-2">
              <span className="rounded-md border bg-muted/30 px-2 py-1 text-xs">模块总数 {total}</span>
              <span className="rounded-md border bg-muted/30 px-2 py-1 text-xs">PHP 模块 {data.modules.length}</span>
              <span className="rounded-md border bg-muted/30 px-2 py-1 text-xs">Zend 模块 {data.zend_modules.length}</span>
            </div>

            <div className="flex flex-col gap-1.5">
              <Input
                aria-label="搜索模块"
                className="max-[959px]:h-11"
                placeholder="搜索模块名（大小写不敏感）"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
              />
              {keyword !== '' ? <span className="text-xs text-ink-3">匹配 {visible} 个模块</span> : null}
            </div>

            {total === 0 ? (
              <Alert><AlertDescription>CLI 返回了可用的扩展列表，但没有任何模块。</AlertDescription></Alert>
            ) : visible === 0 ? (
              <EmptyState
                icon={SearchIcon}
                title={'没有匹配「' + search.trim() + '」的模块'}
                body="换个关键字再试；搜索只匹配模块名。"
              />
            ) : (
              <ul
                aria-label="PHP 扩展模块列表"
                className="grid min-w-0 grid-cols-1 gap-1.5 min-[480px]:grid-cols-2 min-[860px]:grid-cols-3"
              >
                {modules.map((name) => (
                  <li
                    key={'php-' + name}
                    className="flex min-w-0 items-center gap-1.5 rounded-md border bg-muted/20 px-2 py-1.5"
                  >
                    <span className="mono min-w-0 break-all text-xs">{name}</span>
                  </li>
                ))}
                {zendModules.map((name) => (
                  <li
                    key={'zend-' + name}
                    className="flex min-w-0 items-center gap-1.5 rounded-md border bg-muted/20 px-2 py-1.5"
                  >
                    <Badge variant="outline">Zend</Badge>
                    <span className="mono min-w-0 break-all text-xs">{name}</span>
                  </li>
                ))}
              </ul>
            )}

            <div className="grid min-w-0 gap-2 min-[560px]:grid-cols-2">
              <div className="flex min-w-0 flex-col gap-1 rounded-md border bg-muted/20 p-3">
                <span className="text-xs text-ink-3">已加载 php.ini</span>
                <span className="mono min-w-0 break-all text-xs">{data.ini.loaded ?? '—'}</span>
              </div>
              <div className="flex min-w-0 flex-col gap-1 rounded-md border bg-muted/20 p-3">
                <span className="text-xs text-ink-3">附加 ini 扫描目录</span>
                <span className="mono min-w-0 break-all text-xs">{data.ini.scan_dir ?? '—'}</span>
              </div>
            </div>

            <p className="text-xs text-ink-3">
              以上模块来自 CLI 只读诊断；安装、启用、停用与卸载请使用上方「可管理扩展」。
            </p>
          </>
        ) : null}
      </div>
    </div>
  )
}

function serviceUnit(runtime: string, php: PhpVersionStatus | null): string | null {
  if (runtime === 'docker') return 'docker.service'
  if (runtime === 'php' && php) {
    const unit = php.fpm_unit.trim()
    if (!unit) return null
    return unit.endsWith('.service') ? unit : unit + '.service'
  }
  return null
}

function phpConfigOptions(row: PhpVersionStatus): Array<{ label: string; path: string }> {
  if (/^\d+\.\d+$/.test(row.version)) {
    return [
      { label: 'php.ini（FPM）', path: `/etc/php/${row.version}/fpm/php.ini` },
      { label: 'FPM pool', path: `/etc/php/${row.version}/fpm/pool.d/www.conf` },
    ]
  }
  return [
    { label: 'php.ini', path: '/etc/php.ini' },
    { label: 'FPM pool', path: '/etc/php-fpm.d/www.conf' },
  ]
}

function ConfigFileEditor({
  options,
  restartHint,
}: {
  options: Array<{ label: string; path: string }>
  restartHint: string
}) {
  const { api } = useServices()
  const withFileReauth = useFileReauth()
  const [path, setPath] = useState(options[0]?.path ?? '')
  const [draft, setDraft] = useState('')
  const [savedRev, setSavedRev] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [note, setNote] = useState<string | null>(null)

  useEffect(() => {
    if (!options.some((option) => option.path === path)) {
      setPath(options[0]?.path ?? '')
    }
  }, [options, path])

  const query = useQuery({
    queryKey: ['system-app-config', path],
    queryFn: () => readTextFile(api, path),
    enabled: path !== '',
    staleTime: 0,
    retry: false,
  })
  const file: TextFile | null = query.data ?? null
  const missing = query.isError && query.error instanceof ApiError && query.error.status === 404
  const loadError = query.isError && !missing ? errorText(query.error) : null

  useEffect(() => {
    if (!file) {
      if (missing) {
        setDraft('')
        setSavedRev(null)
      }
      return
    }
    if (savedRev === file.rev) return
    setDraft(file.content)
    setSavedRev(file.rev)
  }, [file, missing, savedRev])

  const dirty = file ? draft !== file.content : draft !== ''
  const ready = !query.isPending && !loadError

  async function save() {
    if (!path || !ready || busy || !dirty) return
    setBusy(true)
    setError(null)
    setNote(null)
    try {
      const expect = file
        ? { rev: file.rev, mtime: file.mtime, size: file.size }
        : null
      const outcome = await withFileReauth(
        (request) => writeTextFile(api, path, draft, expect, request),
        'write',
      )
      setSavedRev(outcome.rev)
      setNote(`已保存：${path}（备份 ${outcome.backup ?? '无'}）`)
      toast.success('配置已保存')
      await query.refetch()
    } catch (saveError) {
      setError(errorText(saveError))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="flex flex-col gap-2">
      {options.length > 1 ? (
        <Field>
          <FieldLabel htmlFor="system-app-config-path">配置文件</FieldLabel>
          <NativeSelect
            id="system-app-config-path"
            className="w-full max-[959px]:h-10"
            value={path}
            disabled={busy}
            onChange={(event) => {
              setPath(event.target.value)
              setSavedRev(null)
              setError(null)
              setNote(null)
            }}
          >
            {options.map((option) => (
              <option key={option.path} value={option.path}>{option.label}</option>
            ))}
          </NativeSelect>
        </Field>
      ) : null}
      <div className="mono min-w-0 break-all rounded-md bg-muted/30 px-2 py-1.5 text-xs text-ink-3">
        {path}
      </div>
      {query.isPending ? <Skeleton className="h-56 w-full" /> : null}
      {loadError ? (
        <Alert variant="destructive">
          <AlertTitle>配置读取失败</AlertTitle>
          <AlertDescription>{loadError}</AlertDescription>
        </Alert>
      ) : null}
      {missing ? (
        <Alert>
          <AlertDescription>文件不存在；填写内容后保存会创建。需要当前密码。</AlertDescription>
        </Alert>
      ) : null}
      {ready ? (
        <>
          <Textarea
            aria-label="系统应用配置文件内容"
            className="mono min-h-[320px] resize-y text-xs"
            spellCheck={false}
            value={draft}
            disabled={busy}
            onChange={(event) => setDraft(event.target.value)}
          />
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-xs text-ink-3">{restartHint}</span>
            <Button size="sm" disabled={!dirty || busy} onClick={() => void save()}>
              {busy ? '保存中…' : file ? '保存' : '创建并保存'}
            </Button>
          </div>
        </>
      ) : null}
      {error ? <Alert variant="destructive"><AlertDescription className="break-words">{error}</AlertDescription></Alert> : null}
      {note ? <Alert><AlertDescription className="break-words">{note}</AlertDescription></Alert> : null}
    </div>
  )
}

function DockerStatusPanel({
  item,
  status,
  settings,
  loading,
  error,
}: {
  item: RuntimeItem
  status: DockerStatus | null
  settings?: DockerSettings
  loading: boolean
  error: unknown
}) {
  return (
    <>
      {loading ? <Skeleton className="h-24 w-full" /> : null}
      {error ? <Alert variant="destructive"><AlertDescription>{errorText(error)}</AlertDescription></Alert> : null}
      <div className="grid gap-2 min-[560px]:grid-cols-2">
        <Metric label="客户端" value={status?.client_version ?? '未知'} />
        <Metric label="服务端" value={status?.server_version ?? '未知'} />
        <Metric label="Compose" value={status?.compose_version ?? '不可用'} />
        <Metric label="daemon" value={status?.daemon_running ? '运行中' : '不可达'} />
        <Metric label="存储驱动" value={settings?.storage_driver ?? '—'} />
        <Metric label="日志驱动" value={settings?.logging_driver ?? '—'} />
        <Metric label="cgroup" value={settings?.cgroup_driver ?? '—'} />
        <Metric label="配置根" value={settings?.compose_root ?? '—'} mono />
      </div>
      {settings?.registry_mirrors?.length ? (
        <Alert>
          <AlertTitle>镜像加速</AlertTitle>
          <AlertDescription className="mono break-all">{settings.registry_mirrors.join('、')}</AlertDescription>
        </Alert>
      ) : null}
      {item.installable.notes?.length ? (
        <Alert>
          <AlertDescription>
            <ul className="flex list-disc flex-col gap-1 pl-4">
              {item.installable.notes.map((note, index) => <li key={index}>{note}</li>)}
            </ul>
          </AlertDescription>
        </Alert>
      ) : null}
    </>
  )
}

function PhpStatusPanel({ status }: { status: PhpStatus | null }) {
  if (!status) return null
  return (
    <div className="flex flex-col gap-3">
      <div className="grid gap-2 min-[560px]:grid-cols-2">
        <Metric label="CLI" value={status.cli_version ?? '未知'} />
        <Metric label="FPM" value={status.fpm_version ?? '未知'} />
        <Metric label="Socket 目录" value={status.socket_dir ?? '—'} mono />
      </div>
      <div className="flex flex-col gap-2">
        {status.versions.map((row) => (
          <div key={row.version} className="flex flex-wrap items-center justify-between gap-2 rounded-md border p-2.5">
            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="text-sm font-medium">PHP {row.version}</span>
              <span className="mono break-all text-xs text-ink-3">{row.fpm_unit} · {row.sockets.join('、') || '无 socket'}</span>
            </div>
            <Badge variant={row.fpm_running ? 'ok' : 'warn'}>{row.fpm_state}</Badge>
          </div>
        ))}
      </div>
      {status.notes.length ? <Alert variant="warning"><AlertDescription>{status.notes.join('；')}</AlertDescription></Alert> : null}
    </div>
  )
}

function NodeStatusPanel({ status }: { status: NodeStatus | null }) {
  if (!status) return null
  return (
    <div className="flex flex-col gap-3">
      <Metric label="托管根目录" value={status.root || '—'} mono />
      {(status.versions ?? []).map((row) => (
        <div key={row.version} className="flex flex-wrap items-center justify-between gap-2 rounded-md border p-2.5">
          <div className="flex min-w-0 flex-col gap-0.5">
            <span className="text-sm font-medium">Node {row.version}</span>
            <span className="mono break-all text-xs text-ink-3">{row.dir}</span>
          </div>
          <div className="flex items-center gap-2">
            <Badge variant={row.bin_present ? 'ok' : 'warn'}>
              {row.bin_present ? 'bin 可用' : 'bin 缺失'}
            </Badge>
            <Button asChild size="xs" variant="outline">
              <Link to={`/files?path=${encodeURIComponent(row.dir)}`}>目录</Link>
            </Button>
          </div>
        </div>
      ))}
      {status.notes.length ? <Alert variant="warning"><AlertDescription>{status.notes.join('；')}</AlertDescription></Alert> : null}
    </div>
  )
}

function VersionRows({
  rows,
  onInstall,
  installLabel,
}: {
  rows: Array<{ version: string; detail: string; ok: boolean }>
  onInstall?: () => void
  installLabel: string
}) {
  return (
    <div className="flex flex-col gap-2">
      {rows.map((row) => (
        <div key={row.version} className="flex flex-wrap items-center justify-between gap-2 rounded-md border p-2.5">
          <div className="flex min-w-0 flex-col gap-0.5">
            <span className="mono text-sm font-medium">{row.version}</span>
            <span className="break-all text-xs text-ink-3">{row.detail}</span>
          </div>
          <Badge variant={row.ok ? 'ok' : 'warn'}>{row.ok ? '可用' : '不可用'}</Badge>
        </div>
      ))}
      {rows.length === 0 ? <Alert><AlertDescription>没有已安装版本。</AlertDescription></Alert> : null}
      {onInstall ? <Button size="sm" variant="outline" onClick={onInstall}>{installLabel}</Button> : null}
    </div>
  )
}

function Metric({ label, value, mono = false }: { label: string; value: string; mono?: boolean }) {
  return (
    <div className="flex min-w-0 flex-col gap-1 rounded-md border bg-muted/20 p-3">
      <span className="text-xs text-ink-3">{label}</span>
      <span className={'min-w-0 break-all text-sm font-medium ' + (mono ? 'mono' : '')}>{value}</span>
    </div>
  )
}
