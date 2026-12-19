/* 应用设置：读取实例当前的非敏感参数与镜像源，复用安装对话框的重新部署流程。
 *
 * GET /api/apps/instances/{instance}/config 不返回口令值；口令字段留空表示
 * 沿用实例现有 .env（后端 app_deploy mode=redeploy 会合并）。
 *
 * embedded=true 时不再包一层 Dialog，直接渲染表单内容，供应用商店安装对话框的
 * 「配置」页签内嵌使用；普通实例列表仍走带 Dialog 的模式。 */

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Skeleton } from '@/components/ui/skeleton'
import { errorText } from '@/components/resource-view'
import { useAppInstanceConfig, type PortCheckResponse } from '@/lib/apps'
import type { RunRecord } from '@/lib/runs'
import { AppInstallDialog } from './install-dialog'

export interface AppConfigDialogProps {
  open: boolean
  instance: string | null
  /** true：只渲染设置内容，不包 Dialog（由外层对话框提供标题和关闭）。 */
  embedded?: boolean
  onClose: () => void
  onSaved: () => void
  onShowReport: (run: RunRecord) => void
  portCheck: (port: number) => Promise<PortCheckResponse>
}

export function AppConfigDialog({
  open,
  instance,
  embedded = false,
  onClose,
  onSaved,
  onShowReport,
  portCheck,
}: AppConfigDialogProps) {
  const query = useAppInstanceConfig(open ? instance : null)

  if (open && instance && query.data) {
    const config = query.data
    return (
      <AppInstallDialog
        key={config.instance.id}
        open
        embedded={embedded}
        manifest={config.app}
        mode="redeploy"
        fixedInstance={config.instance.id}
        initialValues={config.values}
        initialMirror={config.image_mirror}
        keepSecrets
        title="应用设置"
        notice={config.env_exists ? undefined : '实例目录或 .env 缺失：只能显示参数默认值，口令需要重新填写；保存会重新生成 compose.yaml/.env。'}
        onOpenChange={(next) => {
          if (!next) onClose()
        }}
        onInstalled={() => {
          onSaved()
          onClose()
        }}
        onShowReport={onShowReport}
        portCheck={portCheck}
      />
    )
  }

  const loading = query.isError ? (
    <Alert variant="destructive">
      <AlertTitle>实例配置加载失败</AlertTitle>
      <AlertDescription>{errorText(query.error)}</AlertDescription>
      {embedded ? (
        <Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button>
      ) : null}
    </Alert>
  ) : (
    <div className="flex flex-col gap-2" aria-busy="true">
      <Skeleton className="h-4 w-2/3" />
      <Skeleton className="h-8 w-full" />
      <Skeleton className="h-8 w-full" />
      <Skeleton className="h-4 w-1/2" />
    </div>
  )

  const envWarning = query.data && !query.data.env_exists ? (
    <Alert variant="warning">
      <AlertTitle>实例目录或 .env 缺失</AlertTitle>
      <AlertDescription>
        只能显示参数默认值，口令需要重新填写；保存会重新生成 compose.yaml/.env。
      </AlertDescription>
    </Alert>
  ) : null

  if (embedded) {
    return (
      <div className="flex min-w-0 flex-col gap-3">
        {loading}
        {envWarning}
      </div>
    )
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose()
      }}
    >
      <DialogContent className="sm:max-w-lg" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>应用设置</DialogTitle>
          <DialogDescription>{instance ? `实例 ${instance}` : '选择一个实例'}</DialogDescription>
        </DialogHeader>

        {loading}
        {envWarning}

        <DialogFooter>
          <Button variant="outline" onClick={onClose}>取消</Button>
          <Button variant="outline" disabled={!query.isError} onClick={() => void query.refetch()}>
            重试
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
