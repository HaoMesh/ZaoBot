/* 卸载系统应用（Docker / PHP / Node）的确认框。
 *
 * Nginx 有自己的管理对话框；这里覆盖其余运行时：
 * - 版本选择来自后端状态（PHP 的 versions / Node 的托管版本）；
 * - 逐字输入 runtime 名确认，再走全局当前密码；
 * - 真实执行只调用 `runtime_remove` 剧本，不拼 apt/dnf/rm 命令。 */

import { useEffect, useState } from 'react'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { NativeSelect } from '@/components/ui/native-select'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import type { NodeStatus, PhpStatus, RuntimeItem } from '@/lib/apps'
import { errorText } from '@/components/resource-view'

export interface RuntimeRemoveDialogProps {
  open: boolean
  item: RuntimeItem | null
  onOpenChange: (open: boolean) => void
  onRemoved: () => void
  onShowReport: (run: RunRecord) => void
}

export function RuntimeRemoveDialog({
  open,
  item,
  onOpenChange,
  onRemoved,
  onShowReport,
}: RuntimeRemoveDialogProps) {
  const { runs } = useServices()
  const [version, setVersion] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const runtime = item?.runtime ?? ''
  const versions = removeVersions(item)
  const needsVersion = runtime === 'php' || runtime === 'node'

  useEffect(() => {
    if (!open) return
    setVersion(versions[0] ?? '')
    setBusy(false)
    setError(null)
    // 打开时按当前状态选第一个版本；版本列表来自后端，不在这里拼包名。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, item?.runtime])

  if (!item) return null
  const label = item.label

  async function submit() {
    if (busy) return
    if (needsVersion && !version) {
      setError('请选择要卸载的版本')
      return
    }
    setBusy(true)
    setError(null)
    try {
      const params: Record<string, string> = {
        runtime,
        confirm: runtime,
      }
      if (needsVersion) params.version = version
      const result = await runs.dryThenRun('runtime_remove', params, {
        timeoutMs: 0,
        onStage: () => undefined,
      })
      if (!result.ok) {
        if (result.run) onShowReport(result.run)
        setError(failureText(result.run))
        return
      }
      toast.success(`${label} 已卸载，配置与数据保留`)
      onRemoved()
      onOpenChange(false)
    } catch (submitError) {
      setError(errorText(submitError))
    } finally {
      setBusy(false)
    }
  }

  return (
    <ConfirmDialog
      open={open}
      title={`卸载 ${label}`}
      tone="danger"
      confirmLabel="确认卸载"
      requireText={runtime}
      busy={busy}
      body={
        <div className="flex flex-col gap-3">
          <p>{warningFor(runtime, label)}</p>
          {needsVersion ? (
            <Field>
              <FieldLabel htmlFor="runtime-remove-version">要卸载的版本</FieldLabel>
              <NativeSelect
                id="runtime-remove-version"
                className="w-full max-[959px]:h-10"
                value={version}
                disabled={busy}
                onChange={(event) => setVersion(event.target.value)}
              >
                {versions.map((value) => <option key={value} value={value}>{value}</option>)}
              </NativeSelect>
              <FieldDescription>
                {runtime === 'php'
                  ? '只移除这个 PHP 版本的包；其他版本不受影响。'
                  : '只删除面板托管的这个 Node 版本目录。'}
              </FieldDescription>
            </Field>
          ) : null}
          {error ? <Alert variant="destructive"><AlertDescription className="break-words">{error}</AlertDescription></Alert> : null}
        </div>
      }
      onConfirm={() => void submit()}
      onCancel={() => { if (!busy) onOpenChange(false) }}
    />
  )
}

function removeVersions(item: RuntimeItem | null): string[] {
  if (!item) return []
  if (item.runtime === 'php') {
    return (item.status as PhpStatus).versions?.map((row) => row.version).filter(Boolean) ?? []
  }
  if (item.runtime === 'node') {
    return (item.status as NodeStatus).versions?.map((row) => row.version).filter(Boolean) ?? []
  }
  return []
}

function warningFor(runtime: string, label: string): string {
  if (runtime === 'docker') {
    return '将停止 Docker daemon 和所有容器，并移除 Docker 引擎包。' +
      '/var/lib/docker 中的镜像、容器、卷与网络不会删除；应用商店实例将不可用。不会执行 purge。'
  }
  if (runtime === 'php') {
    return '将停止所选版本的 PHP-FPM，并移除该版本的 PHP 包。' +
      '站点文件、数据库与其他 PHP 版本不受影响；使用该版本的站点会停止。不会执行 purge。'
  }
  if (runtime === 'node') {
    return '将删除面板托管的所选 Node 版本目录。' +
      '站点文件与数据库不受影响；使用该版本的站点会停止。不会删除其他版本。'
  }
  return `将卸载 ${label}；配置与站点文件保留。`
}
