/* 已安装实例（F-14 / F-14b）：状态、端口、引用站点与生命周期动作。
 *
 * 剧本能力（crates/playbook/playbooks/app_*.yaml）：
 *   app_start   复用实例现有的 compose.yaml/.env，只 `compose up -d`；
 *               不重写文件、不要求重填参数（口令留在实例 .env 里）。
 *   app_stop    `docker compose stop`：容器保留（exited），数据与目录不变，
 *               之后可原地「启动」。
 *   app_deploy  mode=redeploy 保留命名卷，但会重新渲染 compose/.env（参数要重填）。
 *   app_destroy purge=false 停止并移除容器（保留卷与目录）；
 *               purge=true 先查站点引用，再删卷与目录。
 * 「停止」与「停止并移除」是两件事，确认文案必须说清；启停失败就地显示
 * 失败步骤与「打开报告」（RunAction），不弹走上下文。 */

import { useEffect, useState } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { Link } from 'react-router'
import { BoxesIcon, ContainerIcon, RefreshCwIcon, SettingsIcon, Trash2Icon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent } from '@/components/ui/card'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  Field,
  FieldDescription,
  FieldError,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { EmptyState } from '@/components/empty-state'
import { StatusLamp, type LampTone } from '@/components/status-lamp'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/components/resource-view'
import { useRunAction } from '@/components/run-action'
import {
  appDestroyParams,
  appStartParams,
  appStopParams,
  appUpdateParams,
  appVersionMajor,
  fetchPortCheck,
  formatDateTime,
  instanceOperable,
  instanceStatus,
  isMajorAppUpgrade,
  type AppInstance,
  type AppManifest,
  type AppInstancesResponse,
  type AppsCatalogResponse,
} from '@/lib/apps'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import { AppConfigDialog } from './app-config-dialog'

export interface InstancesSectionProps {
  catalogQuery: UseQueryResult<AppsCatalogResponse>
  instancesQuery: UseQueryResult<AppInstancesResponse>
  onRedeploy: (manifest: AppManifest, instance: AppInstance) => void
  onShowReport: (run: RunRecord) => void
  onChanged: () => Promise<unknown> | void
  onOpenRuntimes: () => void
}

export function InstancesSection({
  catalogQuery,
  instancesQuery,
  onRedeploy,
  onShowReport,
  onChanged,
  onOpenRuntimes,
}: InstancesSectionProps) {
  const { runs, api } = useServices()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const action = useRunAction()
  const [busy, setBusy] = useState<string | null>(null)
  const [destroyTarget, setDestroyTarget] = useState<AppInstance | null>(null)
  const [configTarget, setConfigTarget] = useState<AppInstance | null>(null)
  const [activeCtl, setActiveCtl] = useState<{ id: string; kind: 'start' | 'stop' } | null>(null)
  const [failedCtl, setFailedCtl] = useState<{ id: string; kind: 'start' | 'stop' } | null>(null)
  const [failedUpdate, setFailedUpdate] = useState<string | null>(null)

  const catalog = catalogQuery.data
  const data = instancesQuery.data
  const manifests = new Map((catalog?.items ?? []).map((item) => [item.app.id, item.app]))
  const rows = data?.items ?? []
  const dockerAvailable = data?.docker_available
  const busyAny = busy !== null || action.state.pending

  /** 运行中 → app_stop（容器保留）；已停止 → app_start（复用 .env，不重填参数）。 */
  async function runCtl(row: AppInstance, kind: 'start' | 'stop') {
    if (busyAny || !instanceOperable(row.status)) return
    action.reset()
    setFailedCtl(null)
    setFailedUpdate(null)
    setActiveCtl({ id: row.id, kind })
    const result = await action.run(() => runs.dryThenRun(
      kind === 'start' ? 'app_start' : 'app_stop',
      kind === 'start' ? appStartParams(row.app_key, row.id) : appStopParams(row.app_key, row.id),
    ))
    setActiveCtl(null)
    if (result?.ok) {
      toast.success(kind === 'start'
        ? `实例 ${row.id} 已启动`
        : `实例 ${row.id} 已停止（容器保留，可再启动）`)
      await onChanged()
      return
    }
    // 失败停在实例行内：失败步骤名与原因来自 failureText（action.state.error）。
    setFailedCtl({ id: row.id, kind })
  }

  /** 拉取当前固定 tag 并重建容器；不重写 compose/.env，数据卷保留。 */
  async function runUpdate(row: AppInstance) {
    if (busyAny || !instanceOperable(row.status)) return
    action.reset()
    setFailedCtl(null)
    setFailedUpdate(null)
    setBusy(`${row.id}:update`)
    const result = await action.run(() => runs.dryThenRun('app_update', appUpdateParams(row.app_key, row.id)))
    setBusy(null)
    if (result?.ok) {
      toast.success(`实例 ${row.id} 已拉取镜像并重建容器（数据卷保留）`)
      await onChanged()
      return
    }
    setFailedUpdate(row.id)
  }

  async function stopRemove(row: AppInstance) {
    if (busyAny) return
    action.reset()
    setFailedCtl(null)
    setFailedUpdate(null)
    const name = manifests.get(row.app_key)?.name ?? row.app_key
    const confirmed = await confirm({
      title: `停止并移除 ${row.id}？`,
      body: (
        <div className="flex flex-col gap-2">
          <p>{name} 的容器与网络会被删除；命名卷与实例目录保留，之后可以用「重新部署」再次启动。</p>
          <p className="text-xs text-ink-3">
            这是「移除」，不是「停止」。只想暂停服务请取消并改用「停止」：停止只停容器、容器保留，
            随时可用「启动」恢复；移除容器后必须重新部署才能恢复服务。
          </p>
        </div>
      ),
      confirmLabel: '停止并移除',
      tone: 'danger',
    })
    if (!confirmed) return
    const key = `${row.id}:stop`
    setBusy(key)
    try {
      const result = await runs.dryThenRun('app_destroy', appDestroyParams(row.app_key, row.id, false))
      if (!result.ok) {
        toast.error(`停止并移除 ${row.id} 失败：` + failureText(result.run))
        if (result.run) onShowReport(result.run)
        return
      }
      toast.success(`实例 ${row.id} 已停止并移除容器（数据保留）`)
      await onChanged()
    } catch (error) {
      toast.error(`停止并移除 ${row.id} 失败：` + errorText(error))
    } finally {
      setBusy(null)
    }
  }

  return (
    <section className="flex flex-col gap-2" aria-labelledby="apps-instances-heading">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-baseline gap-2">
          <h2 id="apps-instances-heading" className="text-sm font-semibold">已安装实例</h2>
          <span className="text-xs text-ink-3">{rows.length} 个</span>
        </div>
        <div className="flex items-center gap-1">
          <Button asChild size="sm" variant="ghost">
            <Link to="/containers?tab=compose">
              <ContainerIcon data-icon="inline-start" />
              在 Docker 编排中查看
            </Link>
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={instancesQuery.isFetching}
            onClick={() => void instancesQuery.refetch()}
          >
            <RefreshCwIcon data-icon="inline-start" />
            刷新
          </Button>
        </div>
      </div>

      {dockerAvailable === false ? (
        <Alert variant="warning">
          <AlertTitle>Docker daemon 不可用</AlertTitle>
          <AlertDescription>
            实例状态暂时只能显示登记值，停止/删除会失败。请先在上方应用列表安装并启动 Docker 引擎。
          </AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={onOpenRuntimes}>去应用列表</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {instancesQuery.data === undefined && instancesQuery.isPending ? (
        <Card className="gap-0 py-0">
          <div className="flex flex-col gap-2 p-4">
            {Array.from({ length: 3 }).map((_, index) => <Skeleton key={index} className="h-8 w-full" />)}
          </div>
        </Card>
      ) : null}

      {instancesQuery.isError && instancesQuery.data === undefined ? (
        <Alert variant="destructive">
          <AlertTitle>实例列表加载失败</AlertTitle>
          <AlertDescription>{errorText(instancesQuery.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void instancesQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {data !== undefined && rows.length === 0 ? (
        <EmptyState
          icon={BoxesIcon}
          title="还没有已安装的应用"
          body="到上方应用商店安装第一个应用；部署后的实例会出现在这里，也能在 Docker 编排里看到。"
        />
      ) : null}

      {rows.length > 0 ? (
        <ul className="flex flex-col gap-2.5" aria-label="已安装应用实例" aria-busy={instancesQuery.isFetching ? 'true' : undefined}>
          {rows.map((row) => {
            const app = manifests.get(row.app_key)
            const status = instanceStatus(row.status)
            const operable = instanceOperable(row.status)
            const hasUpdate = Boolean(app && app.version !== row.app_version)
            // 旧主版本（如 PG16 → catalog 19）不能复用旧数据卷原地重建；
            // 同主版本（whoami 1.10 → 1.12.0）仍走设置/重新部署。
            const majorUpdate = Boolean(
              app && row.app_version !== app.version && isMajorAppUpgrade(app.version, row.app_version),
            )
            const oldMajor = majorUpdate && app ? appVersionMajor(row.app_version) : null
            const newMajor = majorUpdate && app ? appVersionMajor(app.version) : null
            const updateLabel = busy === `${row.id}:update`
              ? '更新中…'
              : majorUpdate && app
                ? `主版本 v${app.version} 需迁移`
                : hasUpdate && app
                  ? `更新到 v${app.version}`
                  : '更新'
            const updateTitle = majorUpdate && app
              ? `旧实例 v${row.app_version}（主版本 ${oldMajor}）与 catalog v${app.version}（主版本 ${newMajor}）主版本不同：不能复用旧数据卷原地重建；请先备份，用新实例名安装 v${app.version} 再迁移数据。`
              : hasUpdate
                ? `catalog 已更新到 v${app?.version}：打开设置，确认参数后重新部署`
                : 'app_update：拉取当前固定 tag 并重建容器；不改写 compose/.env，数据卷保留'
            const refs = row.referenced_by ?? []
            const ctlActive = activeCtl?.id === row.id ? activeCtl.kind : null
            const ctlFailed = failedCtl?.id === row.id ? failedCtl.kind : null
            const ctlLabel = row.status === 'running'
              ? (ctlActive === 'stop' ? '停止中…' : '停止')
              : (ctlActive === 'start' ? '启动中…' : '启动')
            const ctlTitle = row.status === 'running'
              ? 'app_stop：只执行 docker compose stop；容器保留，可用「启动」恢复，数据与实例目录不变'
              : row.status === 'stopped'
                ? 'app_start：复用实例现有 compose.yaml/.env，不重写文件、不要求重填参数'
                : '实例状态不是运行中/已停止，不能启停'
            return (
              <li key={row.id} data-instance={row.id}>
                <Card size="sm" className="gap-0 py-0">
                  <CardContent className="flex flex-col gap-2.5 p-3.5">
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                        <span className="flex min-w-0 flex-wrap items-center gap-2">
                          <span className="truncate text-sm font-medium">{app?.name ?? row.app_key}</span>
                          <Badge variant="outline" className="mono shrink-0">{row.id}</Badge>
                        </span>
                        <span className="text-xs text-ink-3">
                          {row.app_key} · v{row.app_version} · 创建于{' '}
                          {Number.isFinite(row.created_at) && row.created_at > 0 ? formatDateTime(row.created_at) : '—'}
                        </span>
                      </div>
                      <StatusLamp tone={status.tone as LampTone} label={status.label} />
                    </div>

                    {row.status === 'missing' ? (
                      <p className="text-xs text-warn">实例目录不存在；请检查磁盘后再处理。</p>
                    ) : null}
                    {row.status === 'conflict' ? (
                      <p className="text-xs text-danger">同名 compose 项目被外部目录占用；面板不会接管。</p>
                    ) : null}

                    <dl className="flex flex-wrap items-center gap-x-5 gap-y-1 text-xs">
                      <div className="flex items-center gap-1.5">
                        <dt className="text-ink-3">端口</dt>
                        <dd className="mono">{row.ports?.length ? row.ports.map((port) => `127.0.0.1:${port}`).join(', ') : '—'}</dd>
                      </div>
                      <div className="flex min-w-0 items-center gap-1.5">
                        <dt className="shrink-0 text-ink-3">引用站点</dt>
                        <dd className="flex min-w-0 flex-wrap items-center gap-2">
                          {refs.length ? refs.map((domain) => (
                            <Link
                              key={domain}
                              to={`/sites/${encodeURIComponent(domain)}`}
                              className="max-w-[28ch] truncate underline underline-offset-2 hover:text-foreground"
                              title={`打开站点 ${domain}`}
                            >
                              {domain}
                            </Link>
                          )) : <span className="text-ink-3">—</span>}
                        </dd>
                      </div>
                    </dl>

                    {majorUpdate && app ? (
                      <Alert variant="warning" className="min-w-0">
                        <AlertTitle>主版本升级需要迁移</AlertTitle>
                        <AlertDescription className="break-words">
                          {`catalog 已更新到 v${app.version}（主版本 ${oldMajor} → ${newMajor}）：不能复用旧数据卷原地重建。请先备份，在应用商店用新实例名安装 v${app.version}，再迁移数据。`}
                        </AlertDescription>
                      </Alert>
                    ) : null}

                    <div className="flex flex-wrap items-center gap-1.5 border-t border-border pt-2.5">
                      <Button
                        size="xs"
                        variant="outline"
                        disabled={!operable || busyAny}
                        title={ctlTitle}
                        onClick={() => {
                          if (row.status === 'running') void runCtl(row, 'stop')
                          else if (row.status === 'stopped') void runCtl(row, 'start')
                        }}
                      >
                        {ctlLabel}
                      </Button>
                      <Button
                        size="xs"
                        variant="outline"
                        disabled={!operable || busyAny}
                        title="读取当前非敏感参数与镜像源；口令留空表示沿用现有口令"
                        onClick={() => setConfigTarget(row)}
                      >
                        <SettingsIcon data-icon="inline-start" />
                        设置
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        className={majorUpdate ? 'disabled:pointer-events-auto' : undefined}
                        disabled={!operable || busyAny || majorUpdate}
                        title={updateTitle}
                        onClick={() => {
                          if (hasUpdate) setConfigTarget(row)
                          else void runUpdate(row)
                        }}
                      >
                        <RefreshCwIcon data-icon="inline-start" />
                        {updateLabel}
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        disabled={!operable || busyAny}
                        title="app_deploy mode=redeploy：保留命名卷；面板不读取已存口令，需要重新填写参数"
                        onClick={() => {
                          if (app) onRedeploy(app, row)
                        }}
                      >
                        重新部署
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        disabled={!operable || busyAny}
                        title="app_destroy purge=false：删除容器与网络；命名卷与实例目录保留（不是「停止」）"
                        onClick={() => void stopRemove(row)}
                      >
                        {busy === `${row.id}:stop` ? '移除中…' : '停止并移除'}
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        className="text-danger hover:text-danger"
                        disabled={!operable || busyAny}
                        onClick={() => setDestroyTarget(row)}
                      >
                        彻底删除
                      </Button>
                      <Button asChild size="xs" variant="ghost" className="ml-auto">
                        <Link to="/containers?tab=compose" aria-label={`在 Docker 编排中查看 ${row.id}`}>
                          <ContainerIcon data-icon="inline-start" />
                          在 Docker 编排中查看
                        </Link>
                      </Button>
                    </div>

                    {ctlFailed && action.state.error ? (
                      <Alert variant="destructive">
                        <AlertTitle>{ctlFailed === 'start' ? '启动失败' : '停止失败'}</AlertTitle>
                        <AlertDescription>{action.state.error}</AlertDescription>
                        <AlertAction>
                          <Button
                            size="xs"
                            variant="outline"
                            disabled={!action.state.result?.run}
                            onClick={() => {
                              const run = action.state.result?.run
                              if (run) onShowReport(run)
                            }}
                          >
                            打开报告
                          </Button>
                        </AlertAction>
                      </Alert>
                    ) : null}

                    {failedUpdate === row.id && action.state.error ? (
                      <Alert variant="destructive">
                        <AlertTitle>更新失败</AlertTitle>
                        <AlertDescription>{action.state.error}</AlertDescription>
                        <AlertAction>
                          <Button
                            size="xs"
                            variant="outline"
                            disabled={!action.state.result?.run}
                            onClick={() => {
                              const run = action.state.result?.run
                              if (run) onShowReport(run)
                            }}
                          >
                            打开报告
                          </Button>
                        </AlertAction>
                      </Alert>
                    ) : null}
                  </CardContent>
                </Card>
              </li>
            )
          })}
        </ul>
      ) : null}

      <DestroyDialog
        target={destroyTarget}
        appName={destroyTarget ? manifests.get(destroyTarget.app_key)?.name ?? destroyTarget.app_key : ''}
        onOpenChange={(open) => {
          if (!open) setDestroyTarget(null)
        }}
        onShowReport={onShowReport}
        onDone={() => onChanged()}
      />
      <AppConfigDialog
        open={configTarget !== null}
        instance={configTarget?.id ?? null}
        onClose={() => setConfigTarget(null)}
        onSaved={() => void onChanged()}
        onShowReport={onShowReport}
        portCheck={(port) => fetchPortCheck(api, port)}
      />
      {confirmDialog}
    </section>
  )
}

/** 彻底删除：先展示引用阻断；无引用时要求逐字输入实例名。 */
function DestroyDialog({
  target,
  appName,
  onOpenChange,
  onShowReport,
  onDone,
}: {
  target: AppInstance | null
  appName: string
  onOpenChange: (open: boolean) => void
  onShowReport: (run: RunRecord) => void
  onDone: () => Promise<unknown> | void
}) {
  const { runs } = useServices()
  const [text, setText] = useState('')
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<{ run: RunRecord | null; text: string } | null>(null)

  useEffect(() => {
    if (!target) return
    setText('')
    setBusy(false)
    setFailure(null)
  }, [target])

  const refs = target?.referenced_by ?? []
  const blocked = refs.length > 0
  const matched = Boolean(target && text === target.id)

  async function destroy() {
    if (!target || !matched || busy) return
    setBusy(true)
    setFailure(null)
    try {
      const result = await runs.dryThenRun('app_destroy', appDestroyParams(target.app_key, target.id, true))
      if (!result.ok) {
        setFailure({ run: result.run, text: failureText(result.run) })
        return
      }
      toast.success(`实例 ${target.id} 已彻底删除（容器、命名卷与目录）`)
      await onDone()
      onOpenChange(false)
    } catch (error) {
      setFailure({ run: null, text: errorText(error) })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open={target !== null}
      onOpenChange={(open) => {
        if (!open && !busy) onOpenChange(false)
      }}
    >
      <DialogContent className="sm:max-w-md" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Trash2Icon className="size-4 text-danger" aria-hidden="true" />
            彻底删除 {target?.id}
          </DialogTitle>
          <DialogDescription>
            {appName}：删除容器、命名卷与实例目录。这一步不可恢复。
          </DialogDescription>
        </DialogHeader>

        {blocked ? (
          <div className="flex flex-col gap-2">
            <Alert variant="destructive">
              <AlertTitle>被站点引用，不能彻底删除</AlertTitle>
              <AlertDescription>
                以下站点的反代上游仍指向实例端口 {target?.ports?.join(', ') || '—'}。请先到网站页改这些站点的上游，
                再回来彻底删除。
              </AlertDescription>
            </Alert>
            <ul className="flex flex-col gap-1 text-sm">
              {refs.map((domain) => (
                <li key={domain}>
                  <Link
                    to={`/sites/${encodeURIComponent(domain)}`}
                    className="underline underline-offset-2 hover:text-foreground"
                  >
                    {domain}
                  </Link>
                </li>
              ))}
            </ul>
          </div>
        ) : (
          <>
            <Alert variant="destructive">
              <AlertTitle>数据会一起删除</AlertTitle>
              <AlertDescription>
                容器的命名卷与实例目录会被删除，没有任何恢复入口。只想暂停服务请用「停止」（容器保留，可再启动）；
                只想删容器、保留数据请用「停止并移除」。
              </AlertDescription>
            </Alert>
            <Field data-invalid={text.length > 0 && !matched ? true : undefined}>
              <FieldLabel htmlFor="apps-destroy-confirm">输入实例名确认</FieldLabel>
              <FieldDescription>
                请输入 <code className="mono rounded bg-muted px-1">{target?.id}</code> 以确认
              </FieldDescription>
              <Input
                id="apps-destroy-confirm"
                className="mono"
                autoComplete="off"
                spellCheck={false}
                value={text}
                disabled={busy}
                aria-invalid={text.length > 0 && !matched}
                onChange={(event) => setText(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key !== 'Enter') return
                  event.preventDefault()
                  void destroy()
                }}
              />
              {text.length > 0 && !matched ? <FieldError>实例名不匹配</FieldError> : null}
            </Field>
          </>
        )}

        {failure ? (
          <Alert variant="destructive">
            <AlertTitle>彻底删除失败</AlertTitle>
            <AlertDescription>{failure.text}</AlertDescription>
            <AlertAction>
              <Button
                size="xs"
                variant="outline"
                disabled={!failure.run}
                onClick={() => {
                  if (failure.run) onShowReport(failure.run)
                }}
              >
                打开报告
              </Button>
            </AlertAction>
          </Alert>
        ) : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>
            {blocked ? '知道了' : '取消'}
          </Button>
          {blocked ? null : (
            <Button variant="danger" disabled={!matched || busy} onClick={() => void destroy()}>
              {busy ? '删除中…' : '彻底删除'}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
