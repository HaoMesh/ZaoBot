/* Nginx 管理对话框：服务、配置文件、性能、负载、错误日志、版本。
 *
 * 配置保存走 `PUT /api/nginx/config`：文件策略再认证 → 后端写盘并备份 →
 * `nginx -t` → 失败自动回滚 → 可选 `systemctl reload nginx`。页面不直接
 * 调用 systemctl / apt；卸载走 `runtime_remove` 剧本。
 *
 * 所有路径来自后端概览，前端不拼宿主路径；配置文件只从列表里选。 */

import { useEffect, useMemo, useState } from 'react'
import {
  ActivityIcon,
  FileCode2Icon,
  GaugeIcon,
  RefreshCwIcon,
  ServerIcon,
  Trash2Icon,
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
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { Textarea } from '@/components/ui/textarea'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/components/resource-view'
import { formatBytes } from '@/lib/processes'
import {
  SERVICE_ACTIONS,
  serviceActionAvailability,
  statusInfo,
  useServiceDetail,
  type ServiceActionOp,
} from '@/lib/system-services'
import { failureText, type RunRecord } from '@/lib/runs'
import { useFileReauth } from '@/lib/files'
import { useServices } from '@/lib/services'
import {
  applyNginxPerformance,
  groupNginxConfigs,
  useNginxConfig,
  useNginxErrorLog,
  useNginxLoad,
  useNginxOverview,
  useNginxVersions,
  type NginxConfigSave,
  type NginxPerformanceValues,
} from '@/lib/nginx'
import { toast } from '@/lib/toast'
import { ServiceActionDialog } from '@/components/services/service-action-dialog'

type NginxTab = 'service' | 'config' | 'performance' | 'load' | 'logs' | 'version'

const TABS: Array<{ id: NginxTab; label: string; icon: typeof ServerIcon }> = [
  { id: 'service', label: '服务', icon: ServerIcon },
  { id: 'config', label: '配置文件', icon: FileCode2Icon },
  { id: 'performance', label: '性能调整', icon: GaugeIcon },
  { id: 'load', label: '负载状态', icon: ActivityIcon },
  { id: 'logs', label: '错误日志', icon: FileCode2Icon },
  { id: 'version', label: '版本切换', icon: ServerIcon },
]

export interface NginxManageDialogProps {
  open: boolean
  /** 只渲染管理内容，不再包一层 Dialog / DialogHeader（供统一详情对话框的配置页签复用）。 */
  embedded?: boolean
  onOpenChange: (open: boolean) => void
  onShowReport: (run: RunRecord) => void
  onInstalled: () => void
}

export function NginxManageDialog({
  open,
  embedded = false,
  onOpenChange,
  onShowReport,
  onInstalled,
}: NginxManageDialogProps) {
  const { api, runs } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const withFileReauth = useFileReauth()
  const [tab, setTab] = useState<NginxTab>('service')
  const [selectedPath, setSelectedPath] = useState<string | null>(null)
  const [draft, setDraft] = useState('')
  const [loaded, setLoaded] = useState<{
    path: string
    rev: string
    mtime: number
    size: number
  } | null>(null)
  const [saveBusy, setSaveBusy] = useState(false)
  const [saveError, setSaveError] = useState<string | null>(null)
  const [saveNote, setSaveNote] = useState<string | null>(null)
  const [perfValues, setPerfValues] = useState<NginxPerformanceValues>({})
  const [perfBusy, setPerfBusy] = useState(false)
  const [perfError, setPerfError] = useState<string | null>(null)
  const [action, setAction] = useState<ServiceActionOp | null>(null)
  const [uninstallBusy, setUninstallBusy] = useState(false)
  const [switchBusy, setSwitchBusy] = useState<string | null>(null)
  const [switchError, setSwitchError] = useState<string | null>(null)

  const overview = useNginxOverview(open)
  const overviewData = overview.data
  const mainConfig = overviewData?.main_config ?? null
  const service = useServiceDetail(open ? 'nginx.service' : null)
  const configQuery = useNginxConfig(
    selectedPath,
    open && tab === 'config',
  )
  const perfQuery = useNginxConfig(mainConfig, open && tab === 'performance')
  const load = useNginxLoad(open && tab === 'load')
  const log = useNginxErrorLog(open && tab === 'logs')
  const versions = useNginxVersions(open && tab === 'version')

  useEffect(() => {
    if (!open) {
      setTab('service')
      setSelectedPath(null)
      setDraft('')
      setLoaded(null)
      setSaveError(null)
      setSaveNote(null)
      setPerfError(null)
      setAction(null)
      setSwitchError(null)
    }
  }, [open])

  useEffect(() => {
    if (!open || !overviewData) return
    setSelectedPath((current) => {
      if (current && overviewData.configs.some((file) => file.path === current)) return current
      return overviewData.main_config ?? overviewData.configs[0]?.path ?? null
    })
    setPerfValues((current) => ({
      worker_processes: current.worker_processes ?? overviewData.settings.worker_processes ?? '',
      worker_connections: current.worker_connections ?? overviewData.settings.worker_connections ?? '',
      keepalive_timeout: current.keepalive_timeout ?? overviewData.settings.keepalive_timeout ?? '',
      client_max_body_size: current.client_max_body_size ?? overviewData.settings.client_max_body_size ?? '',
      gzip: current.gzip ?? overviewData.settings.gzip ?? '',
      gzip_min_length: current.gzip_min_length ?? overviewData.settings.gzip_min_length ?? '',
      gzip_comp_level: current.gzip_comp_level ?? overviewData.settings.gzip_comp_level ?? '',
      server_names_hash_bucket_size:
        current.server_names_hash_bucket_size ?? overviewData.settings.server_names_hash_bucket_size ?? '',
      client_header_buffer_size:
        current.client_header_buffer_size ?? overviewData.settings.client_header_buffer_size ?? '',
      client_body_buffer_size:
        current.client_body_buffer_size ?? overviewData.settings.client_body_buffer_size ?? '',
    }))
  }, [open, overviewData])

  const config = configQuery.data
  useEffect(() => {
    if (!config) return
    if (loaded && loaded.path === config.path && loaded.rev === config.rev) return
    setLoaded({ path: config.path, rev: config.rev, mtime: config.mtime, size: config.size })
    setDraft(config.content)
  }, [config, loaded])

  const dirty = Boolean(loaded && draft !== config?.content)
  const configs = useMemo(() => groupNginxConfigs(overviewData?.configs ?? []), [overviewData?.configs])
  const serviceItem = service.data?.item ?? null
  const serviceNote = service.data?.note
  const serviceState = statusInfo({
    active: serviceItem?.active_state,
    sub: serviceItem?.sub_state,
    load: serviceItem?.load_state,
  })

  async function saveContent(
    path: string,
    content: string,
    expect: { rev: string; mtime: number; size: number },
  ): Promise<NginxConfigSave | null> {
    setSaveError(null)
    setSaveNote(null)
    setSaveBusy(true)
    try {
      const outcome = await withFileReauth(
        (options) =>
          api.put<NginxConfigSave>(
            '/nginx/config',
            { path, content, expect, reload: true },
            { ...options, timeoutMs: 0 },
          ),
        'write',
      )
      toast.success('Nginx 配置已保存并通过校验')
      setSaveNote(outcome.note ?? null)
      await overview.refetch()
      if (path === mainConfig) void perfQuery.refetch()
      if (path === selectedPath) void configQuery.refetch()
      return outcome
    } catch (error) {
      setSaveError(errorText(error))
      return null
    } finally {
      setSaveBusy(false)
    }
  }

  async function saveConfig() {
    if (!loaded || !config || saveBusy || !dirty) return
    const outcome = await saveContent(config.path, draft, {
      rev: loaded.rev,
      mtime: loaded.mtime,
      size: loaded.size,
    })
    if (outcome) {
      setLoaded({ ...loaded, rev: outcome.rev, mtime: outcome.mtime, size: outcome.size })
    }
  }

  async function savePerformance() {
    if (!perfQuery.data || perfBusy) return
    const { content, missing } = applyNginxPerformance(perfQuery.data.content, perfValues)
    if (missing.length) {
      setPerfError(`主配置里找不到 ${missing.join('、')}；请到「配置文件」页手工添加后再调整。`)
      return
    }
    setPerfBusy(true)
    setPerfError(null)
    try {
      await saveContent(perfQuery.data.path, content, {
        rev: perfQuery.data.rev,
        mtime: perfQuery.data.mtime,
        size: perfQuery.data.size,
      })
    } finally {
      setPerfBusy(false)
    }
  }

  async function switchVersion(version: string) {
    const approved = await confirm({
      tone: 'danger',
      title: '切换 Nginx 版本',
      confirmLabel: '确认切换',
      body: (
        <span>
          将安装发行版仓库版本 <code className="mono">{version}</code>，然后执行 nginx -t 并重启 Nginx。
          切换期间站点会短暂不可用；配置和站点文件保留。不会添加第三方仓库。
        </span>
      ),
    })
    if (!approved) return
    setSwitchBusy(version)
    setSwitchError(null)
    try {
      const result = await runs.dryThenRun(
        'nginx_version_switch',
        { version },
        { timeoutMs: 0, onStage: () => undefined },
      )
      if (!result.ok) {
        if (result.run) onShowReport(result.run)
        setSwitchError(failureText(result.run))
        return
      }
      toast.success('Nginx 已切换到 ' + version)
      await Promise.all([overview.refetch(), versions.refetch()])
    } catch (error) {
      setSwitchError(errorText(error))
    } finally {
      setSwitchBusy(null)
    }
  }

  async function uninstall() {
    const approved = await confirm({
      tone: 'danger',
      title: '卸载 Nginx',
      requireText: 'nginx',
      confirmLabel: '确认卸载',
      body: (
        <span>
          将停止并禁用 Nginx，移除发行版仓库安装的 nginx 包。当前站点会停止对外服务；
          <strong>不会删除 /etc/nginx 配置、网站文件、证书或数据库</strong>。需要时可在文件页手工清理配置。
        </span>
      ),
    })
    if (!approved) return
    setUninstallBusy(true)
    try {
      const result = await runs.dryThenRun(
        'runtime_remove',
        { runtime: 'nginx', confirm: 'nginx' },
        { timeoutMs: 0, onStage: () => undefined },
      )
      if (!result.ok) {
        if (result.run) onShowReport(result.run)
        toast.error('卸载失败：' + failureText(result.run))
        return
      }
      toast.success('Nginx 已卸载，配置与站点文件保留')
      onInstalled()
      onOpenChange(false)
    } catch (error) {
      toast.error(errorText(error))
    } finally {
      setUninstallBusy(false)
    }
  }

  const busy = saveBusy || perfBusy || uninstallBusy || switchBusy !== null

  const header = (
    <DialogHeader>
      <DialogTitle className="flex flex-wrap items-center gap-2">
        Nginx
        {overviewData?.version ? <Badge variant="outline" className="mono">{overviewData.version}</Badge> : null}
        <Badge variant={overviewData?.running ? 'ok' : 'neutral'}>
          {overviewData?.running ? '运行中' : '未运行'}
        </Badge>
      </DialogTitle>
      <DialogDescription>
        整机服务、配置文件、性能、负载与错误日志。保存配置会先执行 nginx -t，失败自动回滚，通过后重载。
      </DialogDescription>
    </DialogHeader>
  )

  const content = (
    <>
      {overview.isError ? (
            <Alert variant="destructive">
              <AlertTitle>Nginx 概览加载失败</AlertTitle>
              <AlertDescription className="break-words">{errorText(overview.error)}</AlertDescription>
              <AlertAction>
                <Button size="xs" variant="outline" onClick={() => void overview.refetch()}>重试</Button>
              </AlertAction>
            </Alert>
          ) : null}

          {overview.isPending && !overviewData ? (
            <div className="flex flex-col gap-2" role="status" aria-label="正在读取 Nginx 状态">
              <Skeleton className="h-8 w-full" />
              <Skeleton className="h-40 w-full" />
            </div>
          ) : null}

          {overviewData ? (
            <Tabs value={tab} onValueChange={(value) => setTab(value as NginxTab)}>
              <TabsList variant="line" className="w-full justify-start overflow-x-auto">
                {TABS.map((item) => (
                  <TabsTrigger key={item.id} value={item.id} className="shrink-0">
                    <item.icon data-icon="inline-start" />
                    {item.label}
                  </TabsTrigger>
                ))}
              </TabsList>

              <TabsContent value="service" className="flex flex-col gap-3">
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
                  {serviceItem?.active_since ? <span className="text-xs text-ink-3">启动于 {serviceItem.active_since}</span> : null}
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
                        disabled={!availability.enabled || busy}
                        title={availability.reason}
                        onClick={() => setAction(def.op)}
                      >
                        {def.label}
                      </Button>
                    )
                  })}
                </div>
                <p className="text-xs text-ink-3">
                  服务动作走内置剧本，执行前需要当前密码；受保护单元会被后端拒绝。
                </p>
              </TabsContent>

              <TabsContent value="config" className="flex flex-col gap-3">
                {configs.length === 0 ? (
                  <Alert><AlertDescription>没有找到可编辑的 Nginx 配置文件。</AlertDescription></Alert>
                ) : (
                  <div className="grid min-w-0 gap-3 min-[720px]:grid-cols-[220px_minmax(0,1fr)]">
                    <div className="flex min-w-0 flex-col gap-2" aria-label="Nginx 配置文件列表">
                      {configs.map((group) => (
                        <div key={group.scope} className="flex flex-col gap-1">
                          <p className="text-xs font-medium text-ink-3">{group.label}</p>
                          {group.items.map((file) => (
                            <button
                              key={file.path}
                              type="button"
                              className={
                                'min-w-0 rounded-md border px-2 py-1.5 text-left text-xs transition-colors ' +
                                (selectedPath === file.path
                                  ? 'border-primary/40 bg-primary/10 text-ink'
                                  : 'border-transparent hover:bg-muted')
                              }
                              title={file.path}
                              onClick={() => {
                                setSelectedPath(file.path)
                                setSaveError(null)
                                setSaveNote(null)
                              }}
                            >
                              <span className="block truncate font-medium">{file.name}</span>
                              <span className="block truncate text-ink-3">
                                {file.enabled ? '已启用' : '未启用'} · {formatBytes(file.bytes)}
                              </span>
                            </button>
                          ))}
                        </div>
                      ))}
                    </div>
                    <div className="flex min-w-0 flex-col gap-2">
                      {configQuery.isPending ? <Skeleton className="h-64 w-full" /> : null}
                      {configQuery.isError ? (
                        <Alert variant="destructive">
                          <AlertTitle>配置读取失败</AlertTitle>
                          <AlertDescription>{errorText(configQuery.error)}</AlertDescription>
                        </Alert>
                      ) : null}
                      {config ? (
                        <>
                          <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
                            <span className="mono min-w-0 truncate text-xs text-ink-3" title={config.path}>{config.path}</span>
                            <Button
                              size="xs"
                              variant="ghost"
                              disabled={saveBusy}
                              onClick={() => void configQuery.refetch()}
                            >
                              <RefreshCwIcon data-icon="inline-start" />
                              重新载入
                            </Button>
                          </div>
                          <Textarea
                            aria-label="Nginx 配置文件内容"
                            className="mono min-h-[360px] resize-y text-xs"
                            spellCheck={false}
                            value={draft}
                            onChange={(event) => setDraft(event.target.value)}
                          />
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <span className="text-xs text-ink-3">
                              保存会先 nginx -t；失败自动回滚，不重载。
                            </span>
                            <Button size="sm" disabled={!dirty || saveBusy || busy} onClick={() => void saveConfig()}>
                              {saveBusy ? '保存中…' : '保存并校验'}
                            </Button>
                          </div>
                        </>
                      ) : null}
                      {saveError ? <Alert variant="destructive"><AlertDescription className="break-words">{saveError}</AlertDescription></Alert> : null}
                      {saveNote ? <Alert variant="warning"><AlertDescription>{saveNote}</AlertDescription></Alert> : null}
                    </div>
                  </div>
                )}
              </TabsContent>

              <TabsContent value="performance" className="flex flex-col gap-3">
                {perfQuery.isPending ? <Skeleton className="h-40 w-full" /> : null}
                {perfQuery.isError ? (
                  <Alert variant="destructive">
                    <AlertTitle>主配置读取失败</AlertTitle>
                    <AlertDescription>{errorText(perfQuery.error)}</AlertDescription>
                  </Alert>
                ) : null}
                {perfQuery.data && overviewData ? (
                  <>
                    <p className="text-xs text-ink-3">
                      已有指令直接替换；缺失的指令按上下文插入（worker_processes 主配置、worker_connections events、其余 http），保存后统一执行 nginx -t 并重载。
                    </p>
                    <div className="grid gap-3 min-[620px]:grid-cols-2">
                      <PerfField
                        label="worker_processes"
                        value={perfValues.worker_processes}
                        present={overviewData.settings.worker_processes != null}
                        onChange={(value) => setPerfValues((current) => ({ ...current, worker_processes: value }))}
                      />
                      <PerfField
                        label="worker_connections"
                        value={perfValues.worker_connections}
                        present={overviewData.settings.worker_connections != null}
                        onChange={(value) => setPerfValues((current) => ({ ...current, worker_connections: value }))}
                      />
                      <PerfField
                        label="keepalive_timeout"
                        value={perfValues.keepalive_timeout}
                        present={overviewData.settings.keepalive_timeout != null}
                        onChange={(value) => setPerfValues((current) => ({ ...current, keepalive_timeout: value }))}
                      />
                      <PerfField
                        label="client_max_body_size"
                        value={perfValues.client_max_body_size}
                        present={overviewData.settings.client_max_body_size != null}
                        description="如 50m、1g；0 表示不限制"
                        onChange={(value) => setPerfValues((current) => ({ ...current, client_max_body_size: value }))}
                      />
                      <Field>
                        <FieldLabel htmlFor="nginx-gzip">gzip</FieldLabel>
                        <NativeSelect
                          id="nginx-gzip"
                          className="w-full max-[959px]:h-10"
                          disabled={perfBusy || saveBusy}
                          value={perfValues.gzip ?? ''}
                          onChange={(event) => setPerfValues((current) => ({ ...current, gzip: event.target.value }))}
                        >
                          <option value="">未设置</option>
                          <option value="on">on</option>
                          <option value="off">off</option>
                        </NativeSelect>
                        <FieldDescription>
                          {overviewData.settings.gzip == null
                            ? '主配置没有 gzip 指令，保存时会插入 http 块。'
                            : '当前：' + overviewData.settings.gzip}
                        </FieldDescription>
                      </Field>
                      <PerfField
                        label="gzip_min_length"
                        value={perfValues.gzip_min_length}
                        present={overviewData.settings.gzip_min_length != null}
                        description="如 1k；小于该值不压缩"
                        onChange={(value) => setPerfValues((current) => ({ ...current, gzip_min_length: value }))}
                      />
                      <PerfField
                        label="gzip_comp_level"
                        value={perfValues.gzip_comp_level}
                        present={overviewData.settings.gzip_comp_level != null}
                        description="1–9，越大越耗 CPU"
                        onChange={(value) => setPerfValues((current) => ({ ...current, gzip_comp_level: value }))}
                      />
                      <PerfField
                        label="server_names_hash_bucket_size"
                        value={perfValues.server_names_hash_bucket_size}
                        present={overviewData.settings.server_names_hash_bucket_size != null}
                        description="如 512；域名很多时可调大"
                        onChange={(value) => setPerfValues((current) => ({ ...current, server_names_hash_bucket_size: value }))}
                      />
                      <PerfField
                        label="client_header_buffer_size"
                        value={perfValues.client_header_buffer_size}
                        present={overviewData.settings.client_header_buffer_size != null}
                        description="如 32k；请求头缓冲区"
                        onChange={(value) => setPerfValues((current) => ({ ...current, client_header_buffer_size: value }))}
                      />
                      <PerfField
                        label="client_body_buffer_size"
                        value={perfValues.client_body_buffer_size}
                        present={overviewData.settings.client_body_buffer_size != null}
                        description="如 512k；请求体缓冲区"
                        onChange={(value) => setPerfValues((current) => ({ ...current, client_body_buffer_size: value }))}
                      />
                    </div>
                    {perfError ? <Alert variant="destructive"><AlertDescription>{perfError}</AlertDescription></Alert> : null}
                    <div className="flex justify-end">
                      <Button size="sm" disabled={perfBusy || saveBusy || busy} onClick={() => void savePerformance()}>
                        {perfBusy ? '保存中…' : '保存性能设置'}
                      </Button>
                    </div>
                  </>
                ) : null}
              </TabsContent>

              <TabsContent value="load" className="flex flex-col gap-3">
                <div className="flex items-center justify-between gap-2">
                  <p className="text-xs text-ink-3">来自 ps / ss 的只读采样，每 5 秒刷新。</p>
                  <Button size="xs" variant="ghost" disabled={load.isFetching} onClick={() => void load.refetch()}>
                    <RefreshCwIcon data-icon="inline-start" />
                    刷新
                  </Button>
                </div>
                {load.isError ? <Alert variant="destructive"><AlertDescription>{errorText(load.error)}</AlertDescription></Alert> : null}
                {load.data ? (
                  <>
                    <div className="grid grid-cols-2 gap-2 min-[620px]:grid-cols-4">
                      <Metric label="主进程" value={load.data.master_pid == null ? '—' : String(load.data.master_pid)} />
                      <Metric label="Worker" value={String(load.data.worker_count)} />
                      <Metric label="CPU" value={load.data.cpu_percent.toFixed(1) + '%'} />
                      <Metric label="内存" value={formatBytes(load.data.rss_bytes)} />
                      <Metric label="HTTP 连接" value={String(load.data.established_http)} />
                      <Metric label="HTTPS 连接" value={String(load.data.established_https)} />
                      <Metric label="TCP 已建立" value={String(load.data.established_total)} />
                      <Metric label="运行时长" value={load.data.uptime ?? '—'} />
                    </div>
                    {load.data.notes.length ? (
                      <Alert variant="warning"><AlertDescription>{load.data.notes.join('；')}</AlertDescription></Alert>
                    ) : null}
                  </>
                ) : null}
              </TabsContent>

              <TabsContent value="logs" className="flex flex-col gap-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="mono min-w-0 truncate text-xs text-ink-3" title={log.data?.path ?? undefined}>{log.data?.path ?? '错误日志'}</span>
                  <Button size="xs" variant="ghost" disabled={log.isFetching} onClick={() => void log.refetch()}>
                    <RefreshCwIcon data-icon="inline-start" />
                    刷新
                  </Button>
                </div>
                {log.isError ? <Alert variant="destructive"><AlertDescription>{errorText(log.error)}</AlertDescription></Alert> : null}
                {log.data?.note ? <Alert variant="warning"><AlertDescription>{log.data.note}</AlertDescription></Alert> : null}
                {log.data?.available ? (
                  <pre className="mono max-h-[420px] min-w-0 overflow-auto whitespace-pre-wrap break-words rounded-md border bg-muted/40 p-3 text-xs">
                    {log.data.text || '（日志为空）'}
                  </pre>
                ) : null}
              </TabsContent>

              <TabsContent value="version" className="flex flex-col gap-3">
                <div className="grid gap-2 min-[560px]:grid-cols-2">
                  <Metric label="当前二进制版本" value={overviewData.version ?? '未知'} />
                  <Metric label="当前安装包" value={versions.data?.current_package ?? '未从包管理器识别'} mono />
                  <Metric label="发行版" value={overviewData.distro || '未知'} />
                  <Metric label="来源" value="系统包管理器（发行版仓库）" />
                </div>
                {versions.isPending ? <Skeleton className="h-24 w-full" /> : null}
                {versions.isError ? (
                  <Alert variant="destructive">
                    <AlertTitle>版本列表加载失败</AlertTitle>
                    <AlertDescription>{errorText(versions.error)}</AlertDescription>
                  </Alert>
                ) : null}
                {versions.data?.note ? <Alert variant="warning"><AlertDescription>{versions.data.note}</AlertDescription></Alert> : null}
                {versions.data?.versions.length ? (
                  <div className="flex flex-col gap-2">
                    <p className="text-xs text-ink-3">
                      只列当前 apt 源提供的版本；切换会安装该版本并重启 Nginx。当前密码由全局验证框收集。
                    </p>
                    {versions.data.versions.map((row) => {
                      const current = versions.data?.current_package === row.version
                      return (
                        <div key={row.version} className="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-md border p-2.5">
                          <div className="flex min-w-0 flex-col gap-0.5">
                            <span className="mono break-all text-sm">{row.version}</span>
                            <span className="break-all text-xs text-ink-3">{row.repository || '发行版仓库'}</span>
                          </div>
                          <div className="flex shrink-0 items-center gap-2">
                            {current ? <Badge variant="ok">当前安装包</Badge> : null}
                            <Button
                              size="sm"
                              variant={current ? 'outline' : 'default'}
                              disabled={current || busy}
                              onClick={() => void switchVersion(row.version)}
                            >
                              {switchBusy === row.version ? '切换中…' : '切换'}
                            </Button>
                          </div>
                        </div>
                      )
                    })}
                  </div>
                ) : null}
                {switchError ? <Alert variant="destructive"><AlertDescription className="break-words">{switchError}</AlertDescription></Alert> : null}
              </TabsContent>
            </Tabs>
          ) : null}

      <DialogFooter className={embedded ? 'mx-0 mb-0 flex-wrap justify-between gap-2 rounded-lg border-t px-0' : 'flex-wrap justify-between gap-2'}>
        <div>
          {overviewData?.installed ? (
            <Button
              variant="danger"
              disabled={busy}
              onClick={() => void uninstall()}
            >
              <Trash2Icon data-icon="inline-start" />
              {uninstallBusy ? '卸载中…' : '卸载 Nginx'}
            </Button>
          ) : null}
        </div>
        <Button variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>关闭</Button>
      </DialogFooter>
    </>
  )

  const dialogs = (
    <>
      <ServiceActionDialog
        open={action !== null}
        unit="nginx.service"
        op={action}
        detail={serviceItem}
        onOpenChange={(next) => { if (!next) setAction(null) }}
        onFinished={() => {
          void service.refetch()
          void overview.refetch()
        }}
      />
      {confirmDialog}
    </>
  )

  if (embedded) {
    return (
      <>
        <div className="flex min-w-0 flex-col gap-3">{content}</div>
        {dialogs}
      </>
    )
  }

  return (
    <>
      <Dialog open={open} onOpenChange={(next) => { if (!busy) onOpenChange(next) }}>
        <DialogContent className="max-h-[90vh] w-[calc(100vw-2rem)] overflow-y-auto sm:max-w-4xl">
          {header}
          {content}
        </DialogContent>
      </Dialog>
      {dialogs}
    </>
  )
}

function PerfField({
  label,
  value,
  present,
  description,
  onChange,
}: {
  label: string
  value: string | null | undefined
  present: boolean
  description?: string
  onChange: (value: string) => void
}) {
  const id = 'nginx-perf-' + label
  return (
    <Field>
      <FieldLabel htmlFor={id}>{label}</FieldLabel>
      <Input
        id={id}
        className="mono"
        value={value ?? ''}
        onChange={(event) => onChange(event.target.value)}
      />
      <FieldDescription>
        {present ? (description ?? '保存后由 nginx -t 校验') : (description ? description + '；' : '') + '主配置没有该指令，保存时会插入对应上下文。'}
      </FieldDescription>
    </Field>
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
