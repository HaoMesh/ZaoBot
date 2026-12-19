/* 运行环境（F-14 / ADR-025 §1.5）：Docker / PHP / Node / Nginx 四段状态与受控安装。
 *
 * 只有只读接口 GET /api/runtimes；安装是内置剧本 runtime_docker / runtime_php /
 * runtime_node / runtime_nginx（动作 runtime_install）。对话框先跑 dry_run，展示后端给出的
 * 将执行命令与新增包（Node 还含下载 URL 与 sha256），确认后才真跑。
 * 未知发行版或不可安装时只显示 reason，不给安装按钮。 */

import { useEffect, useRef, useState } from 'react'
import { Link } from 'react-router'
import {
  ContainerIcon,
  CpuIcon,
  DownloadIcon,
  GlobeIcon,
  PackageIcon,
  RefreshCwIcon,
  SettingsIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardFooter,
  CardHeader,
  CardTitle,
} from '@/components/ui/card'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { RunReport, runTone } from '@/components/run-report-dialog'
import { StatusLamp, type LampTone } from '@/components/status-lamp'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import {
  RUNTIME_COPY,
  previewOf,
  runtimeInstallRequest,
  runtimeOf,
  runtimeSummary,
  useRuntimes,
  type DockerStatus,
  type NginxStatus,
  type NodeStatus,
  type PhpStatus,
  type RuntimeId,
  type RuntimeItem,
  type RuntimesResponse,
} from '@/lib/apps'
import { applyRunEvent, followRunEvents, type RunEventPayload } from '@/lib/run-events'
import { failureText, statusLabel, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'

export const RUNTIME_ICONS: Record<RuntimeId, typeof ContainerIcon> = {
  docker: ContainerIcon,
  php: PackageIcon,
  node: CpuIcon,
  nginx: GlobeIcon,
}

/** 运行时长（秒）→「X 分 Y 秒」；只用于运行中的等待提示。 */
function elapsedText(totalSec: number): string {
  const minutes = Math.floor(totalSec / 60)
  const seconds = totalSec % 60
  return minutes > 0 ? `${minutes} 分 ${seconds} 秒` : `${seconds} 秒`
}

export function RuntimesSection({ onShowReport }: { onShowReport: (run: RunRecord) => void }) {
  const query = useRuntimes()
  const [install, setInstall] = useState<RuntimeItem | null>(null)
  const data = query.data

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h2 className="text-sm font-semibold">系统应用</h2>
          <p className="mt-1 max-w-[70ch] text-sm text-ink-3">
            由系统包管理器/内置配方安装，不是 Docker 应用。不执行远程脚本、不加第三方仓库、不写 daemon.json；默认直接安装，后端先做只读预检，也可查看命令与新增包预演。
          </p>
        </div>
        <Button size="sm" variant="outline" disabled={query.isFetching} onClick={() => void query.refetch()}>
          <RefreshCwIcon data-icon="inline-start" />
          重新检测
        </Button>
      </div>

      {query.data === undefined && query.isPending ? (
        <div className="flex flex-col gap-3">
          {Array.from({ length: 4 }).map((_, index) => (
            <Card key={index}>
              <CardContent className="flex flex-col gap-2 pt-4">
                <Skeleton className="h-6 w-1/3" />
                <Skeleton className="h-4 w-full" />
                <Skeleton className="h-4 w-2/3" />
              </CardContent>
            </Card>
          ))}
        </div>
      ) : null}

      {query.isError && query.data === undefined ? (
        <Alert variant="destructive">
          <AlertTitle>运行环境状态加载失败</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isError && data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的探测结果</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {data ? <DistroLine data={data} /> : null}

      {data?.hints?.length ? (
        <Alert>
          <AlertTitle>探测说明</AlertTitle>
          <AlertDescription>
            <ul className="flex list-disc flex-col gap-1 pl-4">
              {data.hints.map((hint, index) => <li key={index}>{hint}</li>)}
            </ul>
          </AlertDescription>
        </Alert>
      ) : null}

      {data ? (
        <div className="grid gap-3 min-[1200px]:grid-cols-2">
          {(['docker', 'php', 'node', 'nginx'] as RuntimeId[]).map((runtime) => {
            const item = runtimeOf(data, runtime)
            return item ? (
              <RuntimeCard
                key={runtime}
                item={item}
                onInstall={() => setInstall(item)}
              />
            ) : null
          })}
        </div>
      ) : null}

      {install ? (
        <RuntimeInstallDialog
          open
          item={install}
          onOpenChange={(open) => {
            if (!open) setInstall(null)
          }}
          onShowReport={onShowReport}
          onInstalled={() => void query.refetch()}
        />
      ) : null}
    </div>
  )
}

function DistroLine({ data }: { data: RuntimesResponse }) {
  return (
    <div className="flex flex-wrap items-center gap-2 text-sm">
      <span className="text-ink-3">发行版</span>
      <span className="font-medium">{data.distro.pretty_name || data.distro.id}</span>
      <Badge variant="outline" className="mono">{data.distro.family}</Badge>
      {data.distro.supported ? (
        <Badge variant="ok">受支持</Badge>
      ) : (
        <Badge variant="danger">不支持自动安装</Badge>
      )}
    </div>
  )
}

export function RuntimeCard({
  item,
  onInstall,
  onManage,
}: {
  item: RuntimeItem
  onInstall: () => void
  /** 有专门管理页的运行时（当前 Nginx）传这个；否则显示「服务控制」链接。 */
  onManage?: () => void
}) {
  const Icon = RUNTIME_ICONS[item.runtime]
  const copy = RUNTIME_COPY[item.runtime]
  const summary = runtimeSummary(item)
  const installable = item.installable

  return (
    <Card className="h-full">
      <CardHeader>
        <CardTitle className="flex flex-wrap items-center gap-2">
          <span className="grid size-8 shrink-0 place-items-center rounded-md bg-muted text-ink-2" aria-hidden="true">
            <Icon className="size-4" />
          </span>
          {copy.title}
          <Badge variant="neutral">系统应用</Badge>
        </CardTitle>
        <CardDescription>{copy.why}</CardDescription>
        <CardAction>
          <StatusLamp tone={summary.tone as LampTone} label={summary.label} />
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        {item.runtime === 'docker' ? <DockerBody status={item.status as DockerStatus} /> : null}
        {item.runtime === 'php' ? <PhpBody status={item.status as PhpStatus} installable={item.installable} /> : null}
        {item.runtime === 'node' ? <NodeBody status={item.status as NodeStatus} /> : null}
        {item.runtime === 'nginx' ? <NginxBody status={item.status as NginxStatus} /> : null}

        {installable.multi_version ? (
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant={installable.multi_version.supported ? 'ok' : 'neutral'}>
              {installable.multi_version.supported ? '多版本可用' : '仅发行版单版本'}
            </Badge>
            <span className="text-xs text-ink-3">{installable.multi_version.note}</span>
          </div>
        ) : null}

        {installable.notes?.length ? (
          <ul className="flex list-disc flex-col gap-1 pl-4 text-xs text-ink-3">
            {installable.notes.map((note, index) => <li key={index}>{note}</li>)}
          </ul>
        ) : null}

        {!installable.supported ? (
          <Alert variant="warning">
            <AlertTitle>这台机器不自动安装</AlertTitle>
            <AlertDescription>{installable.reason || '发行版或架构不在内置配方里。'}</AlertDescription>
          </Alert>
        ) : null}
      </CardContent>
      <CardFooter className="justify-between gap-2">
        <span className="truncate text-xs text-ink-3">
          来源：系统包管理器 · {installable.supported ? `剧本 ${installable.playbook} · 默认直接安装` : '没有可用的安装配方'}
        </span>
        <div className="flex shrink-0 items-center gap-1">
          {onManage ? (
            <Button size="sm" variant="ghost" onClick={onManage}>
              <SettingsIcon data-icon="inline-start" />
              管理 {item.runtime === 'docker' ? 'Docker' : item.runtime === 'php' ? 'PHP' : item.runtime === 'node' ? 'Node' : 'Nginx'}
            </Button>
          ) : (
            <Button asChild size="sm" variant="ghost">
              <Link to="/services">
                <SettingsIcon data-icon="inline-start" />
                服务控制
              </Link>
            </Button>
          )}
          {installable.supported ? (
            <Button size="sm" onClick={onInstall}>
              <DownloadIcon data-icon="inline-start" />
              {item.runtime === 'docker'
                ? '安装 / 校验'
                : item.runtime === 'php'
                  ? '安装 PHP'
                  : item.runtime === 'nginx'
                    ? '安装 Nginx'
                    : '安装 Node'}
            </Button>
          ) : null}
        </div>
      </CardFooter>
    </Card>
  )
}

function StatusRow({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <>
      <dt className="text-ink-3">{label}</dt>
      <dd className="min-w-0">{children}</dd>
    </>
  )
}

function DockerBody({ status }: { status: DockerStatus }) {
  return (
    <div className="flex flex-col gap-2">
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-sm">
        <StatusRow label="客户端版本">
          <span className="mono">{status.client_version || '未检测到'}</span>
        </StatusRow>
        <StatusRow label="daemon">
          {status.daemon_running ? (
            <span className="mono">{status.server_version || '运行中'}</span>
          ) : (
            <span className="text-warn">不可达（非 root 或服务未启动）</span>
          )}
        </StatusRow>
        <StatusRow label="compose">
          <span className={status.compose_available ? 'mono' : 'text-warn'}>
            {status.compose_available ? status.compose_version || '可用' : '不可用'}
          </span>
        </StatusRow>
      </dl>
      {status.notes?.length ? (
        <ul className="flex list-disc flex-col gap-1 pl-4 text-xs text-ink-3">
          {status.notes.map((note, index) => <li key={index}>{note}</li>)}
        </ul>
      ) : null}
    </div>
  )
}

function PhpBody({ status, installable }: { status: PhpStatus; installable: RuntimeItem['installable'] }) {
  return (
    <div className="flex flex-col gap-2">
      {status.versions?.length ? (
        <ul className="flex flex-col gap-1.5">
          {status.versions.map((version) => (
            <li key={version.version} className="flex flex-wrap items-center gap-2 text-sm">
              <span className="mono">PHP {version.version}</span>
              <StatusLamp
                tone={version.fpm_running ? 'ok' : 'warn'}
                label={version.fpm_running ? `FPM ${version.fpm_state || '运行中'}` : `FPM ${version.fpm_state || '未运行'}`}
              />
              {version.sockets?.length ? (
                <span className="mono truncate text-xs text-ink-3" title={version.sockets.join(', ')}>
                  {version.sockets.join(', ')}
                </span>
              ) : null}
            </li>
          ))}
        </ul>
      ) : (
        <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-sm">
          <StatusRow label="CLI"><span className="mono">{status.cli_version || '未检测到'}</span></StatusRow>
          <StatusRow label="FPM"><span className="mono">{status.fpm_version || '未检测到'}</span></StatusRow>
        </dl>
      )}
      {status.socket_dir ? (
        <p className="mono truncate text-xs text-ink-3" title={status.socket_dir}>socket 目录：{status.socket_dir}</p>
      ) : null}
      {status.notes?.length ? (
        <ul className="flex list-disc flex-col gap-1 pl-4 text-xs text-ink-3">
          {status.notes.map((note, index) => <li key={index}>{note}</li>)}
        </ul>
      ) : null}
      {installable.multi_version?.supported ? (
        <p className="text-xs text-ink-3">
          安装入口可选发行版单版本或 SURY 指定版本；指定版本需要同意第三方仓库，站点页再按域名选择 PHP 版本。
        </p>
      ) : (
        <p className="text-xs text-ink-3">安装入口只提供发行版自带的一个版本；多版本需要 Debian + SURY 配方。</p>
      )}
    </div>
  )
}

function NginxBody({ status }: { status: NginxStatus }) {
  return (
    <div className="flex flex-col gap-2">
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-sm">
        <StatusRow label="版本">
          <span className="mono break-all">{status.version || '未检测到'}</span>
        </StatusRow>
        <StatusRow label="服务">
          {status.installed ? (
            <StatusLamp
              tone={status.running ? 'ok' : 'warn'}
              label={status.running ? '运行中' : '已安装，未运行'}
            />
          ) : (
            <span className="text-ink-3">未安装</span>
          )}
        </StatusRow>
      </dl>
      {status.notes?.length ? (
        <ul className="flex list-disc flex-col gap-1 pl-4 text-xs text-ink-3">
          {status.notes.map((note, index) => <li key={index} className="break-words">{note}</li>)}
        </ul>
      ) : null}
      <p className="text-xs text-ink-3">
        安装只来自发行版仓库；启动服务是可选项，已有配置有错误时可能启动失败。安装步骤不删除、不升级已有包；卸载在「管理 Nginx」里显式执行，保留配置与站点文件。
      </p>
    </div>
  )
}

function NodeBody({ status }: { status: NodeStatus }) {
  return (
    <div className="flex flex-col gap-2">
      {status.versions?.length ? (
        <ul className="flex flex-col gap-1.5">
          {status.versions.map((version) => (
            <li key={version.version} className="flex flex-wrap items-center gap-2 text-sm">
              <span className="mono">v{version.version}</span>
              <Badge variant={version.bin_present ? 'ok' : 'warn'}>{version.bin_present ? 'bin 可用' : 'bin 缺失'}</Badge>
              <span className="mono truncate text-xs text-ink-3" title={version.dir}>{version.dir}</span>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-sm text-ink-3">还没有解包任何托管版本。</p>
      )}
      {status.root ? (
        <p className="mono truncate text-xs text-ink-3" title={status.root}>托管目录：{status.root}</p>
      ) : null}
      {status.notes?.length ? (
        <ul className="flex list-disc flex-col gap-1 pl-4 text-xs text-ink-3">
          {status.notes.map((note, index) => <li key={index}>{note}</li>)}
        </ul>
      ) : null}
    </div>
  )
}

export function RuntimeInstallDialog({
  open,
  item,
  embedded = false,
  onOpenChange,
  onShowReport,
  onInstalled,
}: {
  open: boolean
  item: RuntimeItem
  /** 只渲染安装表单与动作，不再包一层 Dialog（供统一详情对话框的安装页签复用）。 */
  embedded?: boolean
  onOpenChange: (open: boolean) => void
  onShowReport: (run: RunRecord) => void
  onInstalled: () => void
}) {
  const { runs, api } = useServices()
  const [version, setVersion] = useState(
    item.runtime === 'php' ? '' : item.installable.default_version || item.installable.versions[0] || '',
  )
  const [repoConsent, setRepoConsent] = useState(false)
  const [phase, setPhase] = useState<'ready' | 'loading' | 'consent' | 'preview' | 'error' | 'running'>('ready')
  const [dryRun, setDryRun] = useState<RunRecord | null>(null)
  const [failure, setFailure] = useState<{ run: RunRecord | null; text: string } | null>(null)
  /** detach 执行返回的记录 + SSE 折叠后的实时记录。 */
  const [liveRun, setLiveRun] = useState<RunRecord | null>(null)
  const [streamError, setStreamError] = useState<string | null>(null)
  const [elapsedSec, setElapsedSec] = useState(0)
  const abortRef = useRef<AbortController | null>(null)

  const phpMulti = item.runtime === 'php' && version !== ''
  const consentMissing = phpMulti && !repoConsent
  const request = runtimeInstallRequest(
    item.runtime,
    item.runtime === 'node' || phpMulti ? version : undefined,
    { phpRepoConsent: repoConsent },
  )

  useEffect(() => {
    if (!open) return
    abortRef.current?.abort()
    abortRef.current = null
    // 默认直接安装：不再打开就强制预演；预演保留为可选按钮。
    setPhase(consentMissing ? 'consent' : 'ready')
    setDryRun(null)
    setFailure(null)
    setLiveRun(null)
    setStreamError(null)
    setElapsedSec(0)
    // 版本变化、仓库同意变化时不自动执行，也不自动预演。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, item.runtime, version, repoConsent, consentMissing])

  async function runPreview() {
    if (busy || consentMissing) return
    const controller = new AbortController()
    abortRef.current = controller
    setPhase('loading')
    setFailure(null)
    try {
      const run = await runs.execute(request.playbook, request.params, { dry: true })
      if (controller.signal.aborted) return
      if (!run || run.status !== 'dry_run') {
        setFailure({ run, text: failureText(run) })
        setPhase('error')
        return
      }
      setDryRun(run)
      setPhase('preview')
    } catch (error) {
      if (controller.signal.aborted) return
      setFailure({ run: null, text: errorText(error) })
      setPhase('error')
    } finally {
      if (abortRef.current === controller) abortRef.current = null
    }
  }

  useEffect(() => () => abortRef.current?.abort(), [])

  /** 运行中每秒刷新「已运行」时间，给人一个还在动的信号。 */
  useEffect(() => {
    if (phase !== 'running' || liveRun?.started_at == null) {
      setElapsedSec(0)
      return undefined
    }
    const started = Number(liveRun.started_at)
    if (!Number.isFinite(started)) return undefined
    const tick = () => setElapsedSec(Math.max(0, Math.floor(Date.now() / 1000 - started)))
    tick()
    const timer = window.setInterval(tick, 1000)
    return () => window.clearInterval(timer)
  }, [phase, liveRun?.started_at])

  const preview = previewOf(dryRun)
  const busy = phase === 'loading' || phase === 'running'
  /** 只有真实执行中才拦截关闭；只读预演（loading）与失败态都允许 Esc/遮罩/取消退出。 */
  const locked = phase === 'running'

  /** 直接安装：先在内存里做一次只读预检，通过后立即执行；不展示预演页。 */
  async function installDirect() {
    if (busy || consentMissing) return
    // 直接从 ready 进入 running：预检期间也不允许 Esc 关闭，避免关闭后仍在后台安装。
    setPhase('running')
    setFailure(null)
    try {
      const dry = await runs.execute(request.playbook, request.params, { dry: true })
      if (!dry || dry.status !== 'dry_run') {
        setFailure({ run: dry, text: failureText(dry) })
        setPhase('error')
        return
      }
      setDryRun(dry)
      await execute()
    } catch (error) {
      setFailure({ run: null, text: errorText(error) })
      setPhase('error')
    }
  }

  async function execute() {
    if (busy) return
    setPhase('running')
    setFailure(null)
    setLiveRun(null)
    setStreamError(null)
    const controller = new AbortController()
    abortRef.current = controller
    try {
      // ADR-014：真实执行用 detach，HTTP 请求只负责「开始」；进度走事件流。
      const started = await runs.runDetached(request.playbook, request.params)
      if (!started?.id) {
        setFailure({ run: started, text: failureText(started) })
        setPhase('error')
        return
      }
      let latest = started
      setLiveRun(latest)
      // 秒回剧本可能直接给终态；否则订阅重放+跟随直到 finished/snapshot。
      if (latest.status !== 'ok' && latest.status !== 'failed' && latest.status !== 'cancelled' && latest.status !== 'interrupted') {
        await followRunEvents({
          openStream: () =>
            api.stream('/runs/' + encodeURIComponent(String(started.id)) + '/events', {
              method: 'GET',
              signal: controller.signal,
            }),
          signal: controller.signal,
          onEvent: (event: RunEventPayload) => {
            if (event.type === 'stream_error') {
              setStreamError(event.error == null ? '事件流连接中断，正在重连…' : String(event.error))
              return
            }
            if (event.type === 'snapshot' || event.type === 'finished') setStreamError(null)
            latest = applyRunEvent(latest, event).run ?? latest
            setLiveRun(latest)
          },
        })
      }
      if (controller.signal.aborted) return
      if (latest.status === 'ok') {
        toast.success(`${item.label} 安装完成`)
        onInstalled()
        onOpenChange(false)
        return
      }
      setFailure({ run: latest, text: failureText(latest) })
      setPhase('error')
    } catch (error) {
      if (controller.signal.aborted) return
      setFailure({ run: null, text: errorText(error) })
      setPhase('error')
    } finally {
      if (abortRef.current === controller) abortRef.current = null
    }
  }

  const header = (
    <DialogHeader>
      <DialogTitle className="flex flex-wrap items-center gap-2">
        安装 {item.label}
        <Badge variant="outline" className="mono">{item.installable.playbook}</Badge>
      </DialogTitle>
      <DialogDescription>
        默认直接执行；后端仍会先做一次只读预检。可点「查看预演」先看命令与新增包清单。
      </DialogDescription>
    </DialogHeader>
  )

  const body = (
    <>
      {item.runtime === 'node' ? (
          <Field>
            <FieldLabel htmlFor="runtime-node-version">Node 版本</FieldLabel>
            <NativeSelect
              id="runtime-node-version"
              className="w-full max-[959px]:h-10"
              value={version}
              disabled={busy}
              onChange={(event) => setVersion(event.target.value)}
            >
              {item.installable.versions.map((option) => (
                <option key={option} value={option}>
                  {option}{option === item.installable.default_version ? '（默认 LTS）' : ''}
                </option>
              ))}
            </NativeSelect>
            <FieldDescription>
              固定清单，面板不从远端解析版本；安装时用 Node 官方 SHASUMS256.txt 的 sha256 校验。
            </FieldDescription>
          </Field>
        ) : null}

        {item.runtime === 'php' && item.installable.multi_version?.supported ? (
          <Field data-invalid={consentMissing ? true : undefined}>
            <FieldLabel htmlFor="runtime-php-version">PHP 安装方式</FieldLabel>
            <NativeSelect
              id="runtime-php-version"
              className="w-full max-[959px]:h-10"
              value={version}
              disabled={busy}
              onChange={(event) => setVersion(event.target.value)}
            >
              <option value="">发行版单版本（不添加第三方仓库）</option>
              {item.installable.versions.map((option) => (
                <option key={option} value={option}>
                  PHP {option}
                  {option === item.installable.default_version ? '（推荐）' : ''}
                </option>
              ))}
            </NativeSelect>
            <FieldDescription>
              指定版本会在 Debian 上添加 ZaoBot 内置公钥的 SURY 仓库；安装配方不会主动升级已有版本，卸载可按版本执行。
              {item.installable.multi_version.note}
            </FieldDescription>
            {version ? (
              <label className="flex items-start gap-2 text-sm text-ink-2">
                <Checkbox
                  id="runtime-php-repo-consent"
                  checked={repoConsent}
                  disabled={busy}
                  onCheckedChange={(value) => setRepoConsent(value === true)}
                />
                <span>
                  我同意添加 SURY 第三方仓库，并理解面板内置公钥指纹
                  <code className="mono mx-1 break-all">15058500A0235D97F5D10063B188E2B695BD4743</code>
                  ；安装失败时仓库文件会保留以便重试。
                </span>
              </label>
            ) : null}
          </Field>
        ) : null}

        {phase === 'ready' ? (
          <div className="flex flex-col gap-2">
            <p className="text-sm text-ink-2">
              默认直接执行；点击「安装」会先做一次只读预检，失败不会改动系统。
            </p>
            {item.installable.notes?.length ? (
              <ul className="flex list-disc flex-col gap-1 pl-4 text-xs text-ink-3">
                {item.installable.notes.map((note, index) => <li key={index}>{note}</li>)}
              </ul>
            ) : null}
          </div>
        ) : null}

        {phase === 'loading' ? (
          <div className="flex flex-col gap-2">
            <Skeleton className="h-4 w-2/3" />
            <Skeleton className="h-20 w-full" />
            <p className="text-xs text-ink-3">正在生成计划…</p>
          </div>
        ) : null}

        {phase === 'consent' ? (
          <Alert variant="warning">
            <AlertTitle>需要明确同意第三方仓库</AlertTitle>
            <AlertDescription>
              选择 PHP {version} 会添加 packages.sury.org 仓库。请先勾选上方同意项；未勾选时不会执行任何命令，也不能直接安装。
            </AlertDescription>
          </Alert>
        ) : null}

        {phase === 'preview' ? (
          <div className="flex flex-col gap-3">
            <StatusLamp tone="pending" label="预演通过，尚未执行" />
            <p className="text-sm text-ink-2">{preview.summary || '后端没有返回预演摘要。'}</p>
            {preview.plan.length ? (
              <div className="flex flex-col gap-1.5">
                <p className="text-xs font-medium text-ink-2">将执行的命令</p>
                <ol className="mono flex max-h-[260px] flex-col gap-1 overflow-y-auto rounded-md border border-border bg-muted/40 p-2 text-xs">
                  {preview.plan.map((line, index) => (
                    <li key={index} className="break-all">{line}</li>
                  ))}
                </ol>
              </div>
            ) : null}
            {item.installable.notes?.length ? (
              <ul className="flex list-disc flex-col gap-1 pl-4 text-xs text-ink-3">
                {item.installable.notes.map((note, index) => <li key={index}>{note}</li>)}
              </ul>
            ) : null}
            <Alert variant="warning">
              <AlertTitle>危险剧本</AlertTitle>
              <AlertDescription>
                会改变系统软件包集合或新增托管文件（ADR-021：安装配方只装不删，失败不自动卸载；卸载在应用详情按运行时/版本显式执行）。预演没有执行任何命令。
              </AlertDescription>
            </Alert>
          </div>
        ) : null}

        {phase === 'running' ? (
          <div className="flex flex-col gap-3">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm">
              <StatusLamp tone={liveRun ? runTone(liveRun.status) : 'pending'} label={statusLabel(liveRun?.status || 'queued')} />
              <span className="text-ink-3">已运行 {elapsedText(elapsedSec)}</span>
            </div>
            <p className="text-xs text-ink-3">
              安装命令在服务器上持续执行；这个对话框会随事件流自动更新，完成后提示结果。包管理器的逐行输出暂不显示。
            </p>
            {streamError ? (
              <Alert variant="warning">
                <AlertTitle>进度流中断，正在重连</AlertTitle>
                <AlertDescription>{streamError}</AlertDescription>
              </Alert>
            ) : null}
            {liveRun ? (
              <RunReport run={liveRun} compact heading={false} />
            ) : (
              <div className="flex flex-col gap-2">
                <Skeleton className="h-4 w-1/2" />
                <p className="text-xs text-ink-3">正在启动安装…</p>
              </div>
            )}
          </div>
        ) : null}

        {failure ? (
          <Alert variant="destructive">
            <AlertTitle>{phase === 'error' ? '预演或安装失败' : '安装失败'}</AlertTitle>
            <AlertDescription>{failure.text}</AlertDescription>
            <AlertAction>
              {failure.run ? (
                <Button size="xs" variant="outline" onClick={() => onShowReport(failure.run as RunRecord)}>
                  打开报告
                </Button>
              ) : null}
            </AlertAction>
          </Alert>
        ) : null}

        <DialogFooter className={embedded ? 'mx-0 mb-0 flex-wrap rounded-lg border-t px-0' : 'flex-wrap'}>
          {failure ? (
            <Button
              variant="outline"
              disabled={locked}
              onClick={() => void runPreview()}
            >
              重试预演
            </Button>
          ) : null}
          <Button variant="outline" disabled={locked} onClick={() => onOpenChange(false)}>取消</Button>
          {phase !== 'running' && phase !== 'preview' ? (
            <Button
              variant="ghost"
              disabled={busy || consentMissing}
              onClick={() => void runPreview()}
            >
              查看预演
            </Button>
          ) : null}
          {phase === 'preview' ? (
            <Button variant="danger" disabled={locked} onClick={() => void execute()}>
              执行安装
            </Button>
          ) : (
            <Button variant="danger" disabled={busy || consentMissing} onClick={() => void installDirect()}>
              {phase === 'running' ? '安装中…' : '安装'}
            </Button>
          )}
        </DialogFooter>
    </>
  )

  if (embedded) {
    return <div className="flex min-w-0 flex-col gap-4">{body}</div>
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (!value && !locked) onOpenChange(false)
      }}
    >
      <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-2xl" showCloseButton={false}>
        {header}
        {body}
      </DialogContent>
    </Dialog>
  )
}
