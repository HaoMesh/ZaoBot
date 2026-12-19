/* 磁盘挂载管理对话框：挂载 / 卸载 / 更改挂载点。
 *
 * 三个动作都只走内置剧本，页面不拼 shell：
 *   runs.dryThenRun('disk_mount' | 'disk_unmount' | 'disk_remount', params)
 * 预演失败不会执行第二步；真实执行的当前密码由全局再认证框兜底。
 * 失败停在对话框里，显示失败步骤与「打开报告」，不弹走上下文。 */

import { useEffect, useState } from 'react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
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
import { useRunAction } from '@/components/run-action'
import {
  defaultMountTarget,
  diskMountParams,
  diskRemountParams,
  diskUnmountParams,
  formatDiskBytes,
  type DiskDevice,
  type DiskItem,
} from '@/lib/disks'
import { type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

export interface DiskDialogBaseProps {
  open: boolean
  onClose: () => void
  onDone: () => void | Promise<void>
  onShowReport: (run: RunRecord) => void
}

function pendingLabel(pending: boolean, stage: 'dry' | 'run' | null, idle: string): string {
  if (!pending) return idle
  return stage === 'run' ? '执行中…' : '预演中…'
}

function ActionResultError({
  title,
  error,
  run,
  onShowReport,
}: {
  title: string
  error: string | null
  run: RunRecord | null | undefined
  onShowReport: (run: RunRecord) => void
}) {
  if (!error) return null
  return (
    <Alert variant="destructive">
      <AlertTitle>{title}</AlertTitle>
      <AlertDescription className="break-words">{error}</AlertDescription>
      {run ? (
        <AlertAction>
          <Button size="xs" variant="outline" onClick={() => onShowReport(run)}>
            打开报告
          </Button>
        </AlertAction>
      ) : null}
    </Alert>
  )
}

/* ---------------- 挂载 ---------------- */

export interface DiskMountDialogProps extends DiskDialogBaseProps {
  device: DiskDevice | null
}

export function DiskMountDialog({ open, device, onClose, onDone, onShowReport }: DiskMountDialogProps) {
  const { runs } = useServices()
  const action = useRunAction()
  const [target, setTarget] = useState('')
  const [fstype, setFstype] = useState('auto')
  const [options, setOptions] = useState('defaults,nofail')
  const [persist, setPersist] = useState(false)
  const [validation, setValidation] = useState<string | null>(null)

  useEffect(() => {
    if (!open) return
    action.reset()
    setTarget(defaultMountTarget(device))
    setFstype(String(device?.fstype ?? '').trim() || 'auto')
    setOptions('defaults,nofail')
    setPersist(false)
    setValidation(null)
    // action.reset 是稳定回调；这里只在打开/设备变化时重置一次。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, device?.path, device?.name])

  const path = String(device?.path ?? '')
  const name = String(device?.name ?? path.split('/').pop() ?? '')

  async function submit() {
    const trimmed = target.trim()
    if (!trimmed.startsWith('/')) {
      setValidation('挂载点必须是绝对路径（以 / 开头）')
      return
    }
    setValidation(null)
    const result = await action.run(() =>
      runs.dryThenRun('disk_mount', diskMountParams(path, { target: trimmed, fstype, options, persist })),
    )
    if (result?.ok) {
      toast.success(`已挂载 ${path} 到 ${trimmed}`)
      await onDone()
      onClose()
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => {
      if (!value && !action.state.pending) onClose()
    }}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>挂载磁盘 {name || path}</DialogTitle>
          <DialogDescription>
            把块设备挂载到空目录。不会格式化、分区或删除数据；执行时后端会自动做只读预检，并要求当前密码。
          </DialogDescription>
        </DialogHeader>

        <div className="rounded-lg border border-border bg-muted/30 px-3 py-2 text-sm">
          <div className="mono break-all">{path || '未知设备路径'}</div>
          <div className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5 text-xs text-ink-3">
            <span>大小 {device?.size?.trim() || '—'}</span>
            <span>文件系统 {device?.fstype?.trim() || '—'}</span>
            <span>UUID {device?.uuid?.trim() || '—'}</span>
          </div>
        </div>

        <Alert variant="warning">
          <AlertTitle>挂载不会格式化，但会遮盖目标目录</AlertTitle>
          <AlertDescription>
            挂载不会格式化、不会分区，也不会删除磁盘上的数据。目标目录必须为空；
            不存在时会创建。如果选错设备，挂载后看到的是另一块磁盘的内容。
          </AlertDescription>
        </Alert>

        <Field>
          <FieldLabel htmlFor="disk-mount-target">挂载点</FieldLabel>
          <Input
            id="disk-mount-target"
            className="mono"
            value={target}
            placeholder="/mnt/data"
            autoComplete="off"
            onChange={(event) => setTarget(event.target.value)}
          />
          <FieldDescription>绝对路径；建议使用 /mnt 下的空目录。</FieldDescription>
        </Field>
        <div className="grid gap-3 sm:grid-cols-2">
          <Field>
            <FieldLabel htmlFor="disk-mount-fstype">文件系统类型</FieldLabel>
            <Input
              id="disk-mount-fstype"
              className="mono"
              value={fstype}
              placeholder="auto"
              autoComplete="off"
              onChange={(event) => setFstype(event.target.value)}
            />
            <FieldDescription>不确定就保留 auto。</FieldDescription>
          </Field>
          <Field>
            <FieldLabel htmlFor="disk-mount-options">挂载选项</FieldLabel>
            <Input
              id="disk-mount-options"
              className="mono"
              value={options}
              placeholder="defaults,nofail"
              autoComplete="off"
              onChange={(event) => setOptions(event.target.value)}
            />
            <FieldDescription>只允许字母、数字与 = , . _ -。</FieldDescription>
          </Field>
        </div>

        <label className="flex items-start gap-2 text-sm">
          <Checkbox
            aria-label="开机自动挂载（写 /etc/fstab）"
            checked={persist}
            className="mt-0.5"
            onCheckedChange={(value) => setPersist(value === true)}
          />
          <span>
            开机自动挂载（写 /etc/fstab）
            <span className="mt-0.5 block text-xs text-ink-3">
              只写面板带标记的托管块；先经 findmnt 校验并备份原文件，失败会回滚本次挂载。
              不勾选则重启后不会自动挂载。
            </span>
          </span>
        </label>

        {validation ? <p role="alert" className="text-sm text-danger">{validation}</p> : null}
        <ActionResultError
          title="挂载失败"
          error={action.state.error}
          run={action.state.result?.run}
          onShowReport={onShowReport}
        />

        <DialogFooter>
          <Button variant="outline" disabled={action.state.pending} onClick={onClose}>
            取消
          </Button>
          <Button
            disabled={action.state.pending || !path.startsWith('/dev/')}
            onClick={() => void submit()}
          >
            {pendingLabel(action.state.pending, action.state.stage, '挂载')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 卸载 ---------------- */

export interface DiskUnmountDialogProps extends DiskDialogBaseProps {
  item: DiskItem | null
}

export function DiskUnmountDialog({ open, item, onClose, onDone, onShowReport }: DiskUnmountDialogProps) {
  const { runs } = useServices()
  const action = useRunAction()
  const [removeFstab, setRemoveFstab] = useState(true)

  useEffect(() => {
    if (!open) return
    action.reset()
    setRemoveFstab(true)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, item?.mount])

  const target = String(item?.mount ?? '')
  const device = String(item?.device ?? '')

  async function submit() {
    const result = await action.run(() =>
      runs.dryThenRun('disk_unmount', diskUnmountParams(target, removeFstab)),
    )
    if (result?.ok) {
      toast.success(`已卸载 ${target}`)
      await onDone()
      onClose()
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => {
      if (!value && !action.state.pending) onClose()
    }}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>卸载 {target || '挂载点'}？</DialogTitle>
          <DialogDescription>
            卸载会立即断开这个文件系统上正在运行的程序。不会格式化，也不会删除磁盘上的数据。
          </DialogDescription>
        </DialogHeader>

        <Alert variant="destructive">
          <AlertTitle>会立即断开，但不会删除数据</AlertTitle>
          <AlertDescription>
            正在写入文件的程序可能丢失未落盘的数据。请先停止使用该目录的服务。
            卸载失败时不会修改 /etc/fstab；本页不提供格式化、分区或 fsck。
          </AlertDescription>
        </Alert>

        <div className="rounded-lg border border-border bg-muted/30 px-3 py-2 text-sm">
          <div className="mono break-all">{target || '—'}</div>
          <div className="mono mt-1 break-all text-xs text-ink-3">设备 {device || '—'}</div>
          {item ? (
            <div className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5 text-xs text-ink-3">
              <span>文件系统 {String(item.fs ?? '').trim() || '—'}</span>
              <span>总量 {formatDiskBytes(item.total_bytes)}</span>
            </div>
          ) : null}
        </div>

        <label className="flex items-start gap-2 text-sm">
          <Checkbox
            aria-label="同时移除开机自动挂载（/etc/fstab）"
            checked={removeFstab}
            className="mt-0.5"
            onCheckedChange={(value) => setRemoveFstab(value === true)}
          />
          <span>
            同时移除开机自动挂载（/etc/fstab）
            <span className="mt-0.5 block text-xs text-ink-3">
              只删除面板写入的带标记托管块；没有对应托管块时不会修改 fstab。
            </span>
          </span>
        </label>

        <ActionResultError
          title="卸载失败"
          error={action.state.error}
          run={action.state.result?.run}
          onShowReport={onShowReport}
        />

        <DialogFooter>
          <Button variant="outline" disabled={action.state.pending} onClick={onClose}>
            取消
          </Button>
          <Button variant="danger" disabled={action.state.pending} onClick={() => void submit()}>
            {pendingLabel(action.state.pending, action.state.stage, '卸载')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 更改挂载点 ---------------- */

export interface DiskRemountDialogProps extends DiskDialogBaseProps {
  item: DiskItem | null
}

export function DiskRemountDialog({ open, item, onClose, onDone, onShowReport }: DiskRemountDialogProps) {
  const { runs } = useServices()
  const action = useRunAction()
  const [newTarget, setNewTarget] = useState('')
  const [fstype, setFstype] = useState('auto')
  const [options, setOptions] = useState('defaults,nofail')
  const [persist, setPersist] = useState(false)
  const [validation, setValidation] = useState<string | null>(null)

  const oldTarget = String(item?.mount ?? '')
  const device = String(item?.device ?? '')

  useEffect(() => {
    if (!open) return
    action.reset()
    setNewTarget('')
    setFstype(String(item?.fs ?? '').trim() || 'auto')
    setOptions('defaults,nofail')
    setPersist(false)
    setValidation(null)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, item?.mount, item?.fs])

  async function submit() {
    const trimmed = newTarget.trim()
    if (!trimmed.startsWith('/')) {
      setValidation('新挂载点必须是绝对路径（以 / 开头）')
      return
    }
    if (trimmed === oldTarget) {
      setValidation('新挂载点不能与旧挂载点相同')
      return
    }
    setValidation(null)
    const result = await action.run(() =>
      runs.dryThenRun(
        'disk_remount',
        diskRemountParams(device, { oldTarget, target: trimmed, fstype, options, persist }),
      ),
    )
    if (result?.ok) {
      toast.success(`已把 ${device} 更改到 ${trimmed}`)
      await onDone()
      onClose()
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => {
      if (!value && !action.state.pending) onClose()
    }}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>更改 {oldTarget || '挂载点'} 的挂载位置</DialogTitle>
          <DialogDescription>
            会先卸载旧挂载点，再挂载到新位置；期间该磁盘上的服务会短暂中断。失败时会尝试恢复旧挂载点。
          </DialogDescription>
        </DialogHeader>

        <div className="rounded-lg border border-border bg-muted/30 px-3 py-2 text-sm">
          <div className="mono break-all">{device || '未知设备'}</div>
          <div className="mono mt-1 break-all text-xs text-ink-3">旧挂载点 {oldTarget || '—'}</div>
        </div>

        <Alert variant="warning">
          <AlertTitle>更改挂载点会短暂卸载</AlertTitle>
          <AlertDescription>
            不会格式化或删除数据。请先停止读写该磁盘的服务。若新挂载点挂载失败，面板会尝试用旧参数恢复旧挂载点。
          </AlertDescription>
        </Alert>

        <Field>
          <FieldLabel htmlFor="disk-remount-target">新挂载点</FieldLabel>
          <Input
            id="disk-remount-target"
            className="mono"
            value={newTarget}
            placeholder="/mnt/new"
            autoComplete="off"
            onChange={(event) => setNewTarget(event.target.value)}
          />
          <FieldDescription>绝对路径；不存在会自动创建，已存在必须是空目录。</FieldDescription>
        </Field>
        <div className="grid gap-3 sm:grid-cols-2">
          <Field>
            <FieldLabel htmlFor="disk-remount-fstype">文件系统类型</FieldLabel>
            <Input
              id="disk-remount-fstype"
              className="mono"
              value={fstype}
              placeholder="auto"
              autoComplete="off"
              onChange={(event) => setFstype(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="disk-remount-options">挂载选项</FieldLabel>
            <Input
              id="disk-remount-options"
              className="mono"
              value={options}
              placeholder="defaults,nofail"
              autoComplete="off"
              onChange={(event) => setOptions(event.target.value)}
            />
          </Field>
        </div>

        <label className="flex items-start gap-2 text-sm">
          <Checkbox
            aria-label="开机自动挂载（更新 /etc/fstab 中的托管块）"
            checked={persist}
            className="mt-0.5"
            onCheckedChange={(value) => setPersist(value === true)}
          />
          <span>
            开机自动挂载（更新 /etc/fstab 中的托管块）
            <span className="mt-0.5 block text-xs text-ink-3">
              只更新面板带标记的托管块；不勾选则不修改 fstab，若旧托管块存在，
              重启后可能挂回旧挂载点。
            </span>
          </span>
        </label>

        {validation ? <p role="alert" className="text-sm text-danger">{validation}</p> : null}
        <ActionResultError
          title="更改挂载点失败"
          error={action.state.error}
          run={action.state.result?.run}
          onShowReport={onShowReport}
        />

        <DialogFooter>
          <Button variant="outline" disabled={action.state.pending} onClick={onClose}>
            取消
          </Button>
          <Button
            variant="danger"
            disabled={action.state.pending || !device.startsWith('/dev/')}
            onClick={() => void submit()}
          >
            {pendingLabel(action.state.pending, action.state.stage, '更改挂载点')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
