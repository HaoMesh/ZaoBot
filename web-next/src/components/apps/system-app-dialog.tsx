/* 系统应用（Docker/PHP/Node/Nginx）的统一对话框。
 *
 * 与应用商店的 AppInstallDialog 保持同一交互：一个对话框、顶部页签切换，
 * 不再叠第二个安装/管理对话框。
 * - 详情：说明、安装信息、当前状态与卸载入口；
 * - 配置（已安装）：内嵌 SystemAppManageDialog / NginxManageDialog；
 * - 安装（可安装）：内嵌 RuntimeInstallDialog 的安装表单与动作。
 *
 * 卸载仍用 RuntimeRemoveDialog 作为确认框。 */

import { useEffect, useState } from 'react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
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
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { StatusLamp, type LampTone } from '@/components/status-lamp'
import {
  RUNTIME_COPY,
  runtimeInstalled,
  runtimeSummary,
  runtimeVersionLabel,
  type RuntimeId,
  type RuntimeItem,
} from '@/lib/apps'
import type { RunRecord } from '@/lib/runs'
import { NginxManageDialog } from './nginx-manage-dialog'
import { RuntimeRemoveDialog } from './runtime-remove-dialog'
import { SystemAppManageDialog } from './system-app-manage-dialog'
import { RuntimeInstallDialog } from './runtimes-section'

type SystemAppTab = 'detail' | 'install' | 'config'

const RUNTIME_SHORT: Record<RuntimeId, string> = {
  docker: 'Docker',
  php: 'PHP',
  node: 'Node',
  nginx: 'Nginx',
}

const INSTALL_LABEL: Record<RuntimeId, string> = {
  docker: '安装 / 校验',
  php: '安装 PHP',
  node: '安装 Node',
  nginx: '安装 Nginx',
}

export interface SystemAppDialogProps {
  item: RuntimeItem | null
  open: boolean
  onOpenChange: (open: boolean) => void
  onShowReport: (run: RunRecord) => void
  onInstalled: () => void
}

export function SystemAppDialog({
  item,
  open,
  onOpenChange,
  onShowReport,
  onInstalled,
}: SystemAppDialogProps) {
  const [tab, setTab] = useState<SystemAppTab>('detail')
  const [remove, setRemove] = useState(false)
  const installed = runtimeInstalled(item)

  // 每次打开（或换运行时）都回到详情；不保留上一次的安装/配置页签。
  useEffect(() => {
    if (!open) return
    setTab('detail')
    setRemove(false)
  }, [open, item?.runtime, installed])

  if (!item) return null

  function close(next: boolean) {
    if (!next) {
      setTab('detail')
      setRemove(false)
    }
    onOpenChange(next)
  }

  if (open && remove) {
    return (
      <RuntimeRemoveDialog
        open
        item={item}
        onOpenChange={(next) => { if (!next) setRemove(false) }}
        onRemoved={() => {
          setRemove(false)
          setTab('detail')
          onInstalled()
          onOpenChange(false)
        }}
        onShowReport={onShowReport}
      />
    )
  }

  const copy = RUNTIME_COPY[item.runtime]
  const summary = runtimeSummary(item)
  const version = runtimeVersionLabel(item)
  const canInstall = item.installable.supported
  const versions = item.installable.versions ?? []
  const defaultVersion =
    item.installable.default_version ||
    versions[0] ||
    (item.runtime === 'docker' || item.runtime === 'nginx' ? '发行版仓库默认' : '—')
  const versionsText = versions.length
    ? versions.join('、')
    : item.runtime === 'docker' || item.runtime === 'nginx'
      ? '由发行版仓库决定'
      : '—'
  const short = RUNTIME_SHORT[item.runtime]

  return (
    <Dialog open={open} onOpenChange={close}>
      <DialogContent className="max-h-[90vh] w-[calc(100vw-2rem)] overflow-y-auto sm:max-w-4xl">
        <DialogHeader>
          <DialogTitle className="flex flex-wrap items-center gap-2">
            {copy.title}
            <Badge variant="neutral">系统应用</Badge>
            {version ? <Badge variant="outline" className="mono">{version}</Badge> : null}
            <StatusLamp tone={summary.tone as LampTone} label={summary.label} className="text-xs font-medium" />
          </DialogTitle>
          <DialogDescription>
            由系统包管理器/内置配方安装，不是 Docker 应用。默认直接安装，后端先做只读预检。
          </DialogDescription>
        </DialogHeader>

        <Tabs value={tab} onValueChange={(value) => setTab(value as SystemAppTab)} className="min-w-0">
          <TabsList className="w-full sm:w-auto sm:justify-start">
            <TabsTrigger value="detail">详情</TabsTrigger>
            {installed ? <TabsTrigger value="config">配置</TabsTrigger> : null}
            {canInstall ? <TabsTrigger value="install">安装</TabsTrigger> : null}
          </TabsList>

          <TabsContent value="detail" className="min-w-0">
            <div className="flex min-w-0 flex-col gap-4 rounded-xl border border-border bg-muted/20 p-4">
              <p className="text-sm text-ink-2">{copy.why}</p>

              <div className="flex flex-wrap items-center gap-2 rounded-md border bg-card p-3">
                <span className="text-xs text-ink-3">当前状态</span>
                <StatusLamp tone={summary.tone as LampTone} label={summary.label} />
                {version ? <span className="mono text-xs text-ink-3">{version}</span> : null}
              </div>

              <div className="flex flex-col gap-2">
                <p className="text-xs font-medium tracking-wide text-ink-3">安装信息</p>
                <dl className="divide-y divide-border/60">
                  <InfoRow label="来源" value="系统包管理器（发行版仓库）" />
                  <InfoRow label="安装剧本" value={item.installable.playbook || '—'} mono />
                  <InfoRow label="默认版本" value={defaultVersion} mono />
                  <InfoRow label="可选版本" value={versionsText} mono />
                </dl>
              </div>

              {item.installable.multi_version ? (
                <div className="flex flex-wrap items-center gap-2">
                  <Badge variant={item.installable.multi_version.supported ? 'ok' : 'neutral'}>
                    {item.installable.multi_version.supported ? '多版本可用' : '仅发行版单版本'}
                  </Badge>
                  {item.installable.multi_version.note ? (
                    <span className="text-xs text-ink-3">{item.installable.multi_version.note}</span>
                  ) : null}
                </div>
              ) : null}

              {item.installable.notes?.length ? (
                <ul className="flex list-disc flex-col gap-1 pl-4 text-xs text-ink-3">
                  {item.installable.notes.map((note, index) => <li key={index}>{note}</li>)}
                </ul>
              ) : null}

              {!canInstall ? (
                <Alert variant="warning">
                  <AlertTitle>这台机器不自动安装</AlertTitle>
                  <AlertDescription>
                    {item.installable.reason || '发行版或架构不在内置配方里。'}
                  </AlertDescription>
                </Alert>
              ) : null}
            </div>
          </TabsContent>

          {installed ? (
            <TabsContent value="config" className="min-w-0">
              {item.runtime === 'nginx' ? (
                <NginxManageDialog
                  embedded
                  open
                  onOpenChange={close}
                  onShowReport={onShowReport}
                  onInstalled={onInstalled}
                />
              ) : (
                <SystemAppManageDialog
                  embedded
                  open
                  item={item}
                  onOpenChange={close}
                  onUninstall={() => setRemove(true)}
                  onInstall={canInstall ? () => setTab('install') : undefined}
                />
              )}
            </TabsContent>
          ) : null}

          {canInstall ? (
            <TabsContent value="install" className="min-w-0">
              <RuntimeInstallDialog
                embedded
                open
                item={item}
                onOpenChange={(next) => { if (!next) close(false) }}
                onShowReport={onShowReport}
                onInstalled={() => {
                  onInstalled()
                  onOpenChange(false)
                }}
              />
            </TabsContent>
          ) : null}
        </Tabs>

        {tab === 'detail' ? (
          <DialogFooter className="flex-wrap justify-between gap-2">
            <div>
              {installed && item.runtime !== 'nginx' ? (
                <Button variant="danger" onClick={() => setRemove(true)}>
                  卸载 {item.label}
                </Button>
              ) : null}
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {installed ? (
                <Button onClick={() => setTab('config')}>
                  管理 {short}
                </Button>
              ) : null}
              {canInstall ? (
                <Button variant={installed ? 'outline' : 'default'} onClick={() => setTab('install')}>
                  {INSTALL_LABEL[item.runtime]}
                </Button>
              ) : null}
              <Button variant="outline" onClick={() => close(false)}>关闭</Button>
            </div>
          </DialogFooter>
        ) : null}
      </DialogContent>
    </Dialog>
  )
}

function InfoRow({ label, value, mono = false }: { label: string; value: string; mono?: boolean }) {
  return (
    <div className="flex items-start justify-between gap-3 py-2 text-sm">
      <dt className="shrink-0 text-ink-3">{label}</dt>
      <dd className={'min-w-0 break-all text-right ' + (mono ? 'mono' : '')}>{value}</dd>
    </div>
  )
}
