/* 环境页 v2（F-09）：只读探测结果、写入边界、组件纳管与释放。
 *
 * 判据来自 v1 `crates/server/web/js/pages/env/**`：
 * - 扫描三态：pending 显示骨架与说明（每 2 秒重取）、扫描中保留旧数据、
 *   失败保留旧数据并可重试；
 * - 已安装组件按「已纳管 / 未纳管」分组；纳管与释放都要确认，失败错误
 *   留在组件卡片里（多行原文），未安装组件折叠；
 * - 安装入口在「软件市场 → 运行环境」与 Docker 页，环境页只展示与纳管。 */

import { useRef, useState } from 'react'
import { Link } from 'react-router'
import { RefreshCwIcon, ServerIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { EmptyState } from '@/components/empty-state'
import { KeyValue } from '@/components/key-value'
import { PageHeader } from '@/components/page-header'
import { StatusLamp } from '@/components/status-lamp'
import { useConfirm } from '@/components/confirm-dialog'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  adoptDialog,
  blockedPaths,
  componentsOf,
  failureText,
  formatTimestamp,
  pendingHint,
  presentGroups,
  releaseDialog,
  scanSubtitle,
  scanSummary,
  splitComponents,
  useAdoptComponent,
  useEnvSnapshot,
  useReleaseComponent,
  useRescanEnv,
  writablePaths,
  type EnvComponent,
  type EnvSnapshot,
} from '@/lib/env'
import { AbsentFold, ComponentCard, type EnvActionFailure } from './component-card'

const HOST_NOTE = '探测全程只读：读配置文件、问二进制自己的编译参数、看 systemd 状态。不连数据库、不写任何文件、不改任何服务。宿主配置不会被面板自动重写；需要修改时走文件页，保存有备份和再认证。'
const BOUNDARY_NOTE = '剧本只能写在左边。右边的目录归宿主所有——尝试写入会在动作执行前被拒绝，而不是执行到一半失败。'

function HostCard({ snapshot }: { snapshot: EnvSnapshot }) {
  const items = [
    { k: '主机', v: snapshot.hostname || '—' },
    { k: '系统', v: snapshot.distro || '—' },
    { k: '内核', v: snapshot.kernel || '—', mono: true },
    { k: 'init', v: snapshot.init || '—', mono: true },
    { k: '扫描于', v: formatTimestamp(snapshot.scanned_at), mono: true },
  ]
  return (
    <Card className="gap-2">
      <CardHeader>
        <CardTitle>主机</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-2">
        <KeyValue items={items} />
        <p className="text-xs text-ink-3">{HOST_NOTE}</p>
      </CardContent>
    </Card>
  )
}

function BoundaryPaths({ paths, emptyText }: { paths: string[]; emptyText: string }) {
  if (!paths.length) return <p className="text-xs text-ink-3">{emptyText}</p>
  return (
    <ul className="flex flex-col gap-1">
      {paths.map((path, index) => (
        <li key={'path-' + index} className="mono break-all text-xs">{path}</li>
      ))}
    </ul>
  )
}

function BoundaryCard({ snapshot }: { snapshot: EnvSnapshot }) {
  return (
    <Card className="gap-2">
      <CardHeader>
        <CardTitle>写入边界</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-2">
        <div className="grid gap-3 sm:grid-cols-2">
          <section className="flex flex-col gap-1.5">
            <h3><StatusLamp tone="ok" label="可写" /></h3>
            <BoundaryPaths
              paths={writablePaths(snapshot)}
              emptyText="还没有 ZaoBot 拥有的路径。纳管之后会出现在这里。"
            />
          </section>
          <section className="flex flex-col gap-1.5">
            <h3><StatusLamp tone="danger" label="禁区" /></h3>
            <BoundaryPaths
              paths={blockedPaths(snapshot)}
              emptyText="没有探测到宿主的配置目录。"
            />
          </section>
        </div>
        <p className="text-xs text-ink-3">{BOUNDARY_NOTE}</p>
      </CardContent>
    </Card>
  )
}

/** 探测中与首次读取共用同一组骨架卡，避免两种加载态视觉不一致。 */
function EnvSkeletonGrid({ label }: { label: string }) {
  return (
    <div className="grid gap-3 min-[1024px]:grid-cols-2" role="status" aria-label={label}>
      {Array.from({ length: 4 }).map((_, index) => (
        <Card key={index}>
          <CardContent className="flex flex-col gap-2 pt-4">
            <Skeleton className="h-5 w-1/3" />
            <Skeleton className="h-4 w-full" />
            <Skeleton className="h-4 w-2/3" />
          </CardContent>
        </Card>
      ))}
    </div>
  )
}

function PendingState() {
  return (
    <div className="flex flex-col gap-3">
      <Alert>
        <AlertTitle>正在探测这台机器（只读）</AlertTitle>
        <AlertDescription>{pendingHint()}</AlertDescription>
      </Alert>
      <EnvSkeletonGrid label="环境探测中" />
    </div>
  )
}

function LoadingState() {
  return <EnvSkeletonGrid label="正在读取环境" />
}

function ConfirmBody({ lines }: { lines: string[] }) {
  return (
    <div className="flex flex-col gap-2">
      {lines.map((line, index) => <p key={index}>{line}</p>)}
    </div>
  )
}

function InstallEntry() {
  return (
    <Alert>
      <AlertTitle>安装与管理在「软件市场」与 Docker 页</AlertTitle>
      <AlertDescription>
        PHP / Node / Nginx 在软件市场统一安装；Docker 引擎与 Docker 应用在 Docker 页管理。面板启动时会自动扫描并接管已安装的 nginx，正常情况下不需要在这里手动点纳管；只有自动接管失败时，才按本页错误提示重试。
      </AlertDescription>
      <AlertAction>
        <div className="flex flex-wrap gap-2">
          <Button size="xs" variant="outline" asChild>
            <Link to="/apps">去软件市场</Link>
          </Button>
          <Button size="xs" variant="ghost" asChild>
            <Link to="/containers">去 Docker 页</Link>
          </Button>
        </div>
      </AlertAction>
    </Alert>
  )
}

function EmptyMachine() {
  return (
    <EmptyState
      icon={ServerIcon}
      title="这台机器还没有装任何被面板识别的服务。"
      body="nginx、PHP、数据库、Docker、certbot 都没有。装好之后再点「重新扫描」，面板会以「全新安装」的方式接管——那时候没有别人的配置要绕开。"
    />
  )
}

export function EnvPage() {
  const query = useEnvSnapshot()
  const rescan = useRescanEnv()
  const adopt = useAdoptComponent()
  const release = useReleaseComponent()
  const { reauth } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()

  const [busyKind, setBusyKind] = useState<string | null>(null)
  const [confirming, setConfirming] = useState(false)
  const [failure, setFailure] = useState<EnvActionFailure | null>(null)
  /* 同步守卫：mutation/confirm 的 React 状态是异步的，连点两下不能发两次请求。 */
  const scanGuard = useRef(false)
  const actionGuard = useRef(false)

  const snapshot = query.data
  const scanning = rescan.isPending

  async function runRescan() {
    if (scanGuard.current || rescan.isPending) return
    scanGuard.current = true
    try {
      const data = await rescan.mutateAsync()
      toast.success(scanSummary(data))
    } catch {
      /* 错误横幅由 rescan.error 展示；旧数据保留 */
    } finally {
      scanGuard.current = false
    }
  }

  async function runAction(component: EnvComponent, action: 'adopt' | 'release') {
    if (actionGuard.current || busyKind || confirming) return
    actionGuard.current = true
    setConfirming(true)
    try {
      const options = action === 'adopt' ? adoptDialog(component) : releaseDialog(component)
      let approved = false
      try {
        approved = await confirm({
          tone: options.tone === 'danger' ? 'danger' : 'default',
          title: options.title,
          body: <ConfirmBody lines={options.body} />,
          confirmLabel: options.confirmLabel,
        })
      } finally {
        setConfirming(false)
      }
      if (!approved) return

      setFailure(null)
      setBusyKind(component.kind)
      try {
        if (action === 'adopt') {
          await adopt.mutateAsync(component.kind)
          toast.success(component.label + ' 已纳管')
        } else {
          await release.mutateAsync(component.kind)
          toast.success('已解除纳管，站点文件保留')
        }
      } catch (error) {
        setFailure({ kind: component.kind, action, error })
      } finally {
        setBusyKind(null)
      }
    } finally {
      actionGuard.current = false
    }
  }

  /* 自动补 include：只从「缺 include」失败 Banner 进入；密码从 ask() 直接进请求，
   * 不放进 React 状态/URL/日志。成功后换用响应里的新快照并清掉 Banner。 */
  async function runFixInclude(component: EnvComponent) {
    if (actionGuard.current || busyKind || confirming) return
    actionGuard.current = true
    try {
      const password = await reauth.ask({
        title: '添加 Nginx include',
        description: '将备份 nginx.conf 并在 http 块中加入 conf.d include，然后执行 nginx -t；失败会自动还原。',
      })
      if (password == null) return

      setFailure(null)
      setBusyKind(component.kind)
      try {
        await adopt.mutateAsync({ kind: component.kind, fixInclude: true, password })
        toast.success(component.label + ' 已纳管')
      } catch (error) {
        setFailure({ kind: component.kind, action: 'adopt', error })
      } finally {
        setBusyKind(null)
      }
    } finally {
      actionGuard.current = false
    }
  }

  const groups = presentGroups(componentsOf(snapshot))
  const { absent } = splitComponents(componentsOf(snapshot))
  const showPending = Boolean(snapshot && snapshot.pending)

  return (
    <div className="flex flex-col gap-4">
      <PageHeader
        title="环境"
        icon={ServerIcon}
        description={scanSubtitle(scanning)}
        actions={
          <Button size="sm" variant="outline" disabled={scanning} onClick={() => void runRescan()}>
            <RefreshCwIcon data-icon="inline-start" className={scanning ? 'animate-spin' : undefined} />
            {scanning ? '扫描中…' : '重新扫描'}
          </Button>
        }
      />

      <InstallEntry />

      {rescan.error ? (
        <Alert variant="destructive">
          <AlertTitle>扫描失败</AlertTitle>
          <AlertDescription className="whitespace-pre-wrap break-words">{failureText(rescan.error)}</AlertDescription>
          <AlertAction>
            <div className="flex items-center gap-1">
              <Button size="xs" variant="outline" disabled={scanning} onClick={() => void runRescan()}>
                重试
              </Button>
              <Button size="xs" variant="ghost" onClick={() => rescan.reset()}>关闭</Button>
            </div>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isError && snapshot ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的探测结果</AlertTitle>
          <AlertDescription>{failureText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isError && !snapshot ? (
        <Alert variant="destructive">
          <AlertTitle>环境信息加载失败</AlertTitle>
          <AlertDescription className="whitespace-pre-wrap break-words">{failureText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {!snapshot && query.isPending ? <LoadingState /> : null}

      {showPending ? <PendingState /> : null}

      {snapshot && !showPending ? (
        <div className="flex flex-col gap-4">
          <div className="grid gap-3 min-[1024px]:grid-cols-[minmax(0,1fr)_minmax(0,1.35fr)]">
            <HostCard snapshot={snapshot} />
            <BoundaryCard snapshot={snapshot} />
          </div>

          {groups.map((group) => (
            <section key={group.id} className="flex flex-col gap-2" aria-label={group.label}>
              <div className="flex flex-wrap items-center gap-2 border-b border-border pb-1.5">
                <h2 className="text-sm font-semibold text-ink-2">{group.label}</h2>
                <Badge variant={group.id === 'managed' ? 'ok' : 'neutral'}>
                  {group.components.length}
                </Badge>
                <span className="text-xs text-ink-3">
                  {group.id === 'managed'
                    ? '写入只发生在面板自己的站点目录'
                    : '宿主配置保持原样，纳管后仍不改动原文件'}
                </span>
              </div>
              <div className="grid gap-3 min-[1024px]:grid-cols-2">
                {group.components.map((component) => (
                  <ComponentCard
                    key={component.kind}
                    component={component}
                    busy={busyKind === component.kind}
                    failure={failure && failure.kind === component.kind ? failure : null}
                    onAdopt={(item) => void runAction(item, 'adopt')}
                    onRelease={(item) => void runAction(item, 'release')}
                    onFixInclude={(item) => void runFixInclude(item)}
                    onDismissFailure={() => setFailure(null)}
                  />
                ))}
              </div>
            </section>
          ))}

          {groups.length === 0 ? <EmptyMachine /> : null}
          <AbsentFold components={absent} />
        </div>
      ) : null}

      {confirmDialog}
    </div>
  )
}