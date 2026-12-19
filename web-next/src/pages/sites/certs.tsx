/* 证书库视图（F-18）：不新增路由，挂在 /sites?view=certs 页内。
 *
 * 数据来自 GET /api/certs（M16-03 契约）；上传与引用路径是同一页里的两个对话框，
 * 上传对话框也从详情 HTTPS 页签导出复用。私钥只进不出：提交成功后立即从 state 清空。
 * 删除不阻止被引用的证书，但确认框列出 in_use_by 并说明「下次保存前不会自动改配置」。 */

import { useEffect, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { ArrowLeftIcon, KeyRoundIcon, Loader2Icon, PlusIcon, RefreshCwIcon, UploadIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { ResourceView } from '@/components/resource-view'
import { RunReportDialog } from '@/components/run-report-dialog'
import { Skeleton } from '@/components/ui/skeleton'
import { Textarea } from '@/components/ui/textarea'
import { useConfirm } from '@/components/confirm-dialog'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import { errorText } from '@/lib/sites'
import {
  certSourceLabel,
  daysTone,
  missingFilesText,
  notAfterText,
  useCerts,
  type Cert,
} from '@/lib/certs'
import { DomainChips } from './chips'

const LIST_SKELETON = (
  <div className="flex flex-col gap-2 p-4">
    {Array.from({ length: 5 }).map((_, index) => (
      <Skeleton key={index} className="h-8 w-full" />
    ))}
  </div>
)

function SourceBadge({ source }: { source: Cert['source'] }) {
  return <Badge variant="neutral">{certSourceLabel(source)}</Badge>
}

function ExpiryCell({ cert }: { cert: Cert }) {
  const tone = daysTone(cert.days_left)
  const days = Number(cert.days_left)
  return (
    <span
      className={
        'flex min-w-0 flex-col leading-tight ' +
        (tone === 'danger' ? 'text-danger' : tone === 'warn' ? 'text-warn' : '')
      }
    >
      <span>{notAfterText(cert.not_after)}</span>
      <span className="text-[11px]">
        {Number.isFinite(days) && days < 0 ? '（已过期 ' + Math.abs(days) + ' 天）' : '（剩余 ' + days + ' 天）'}
      </span>
    </span>
  )
}

/* ---------------- 上传对话框（详情 HTTPS 页签复用） ---------------- */

export interface CertUploadDialogProps {
  open: boolean
  onClose: () => void
  /** 成功后回传新证书（HTTPS 页签据此自动选中）。 */
  onSaved?: (cert: Cert) => void
}

export function CertUploadDialog({ open, onClose, onSaved }: CertUploadDialogProps) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const [name, setName] = useState('')
  const [certPem, setCertPem] = useState('')
  const [keyPem, setKeyPem] = useState('')
  const [warnings, setWarnings] = useState<string[]>([])
  const [saved, setSaved] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  /* 每次重新打开从头来；私钥永远不跨对话框留存。 */
  useEffect(() => {
    if (!open) return
    setName('')
    setCertPem('')
    setKeyPem('')
    setWarnings([])
    setSaved(false)
    setError(null)
    setBusy(false)
  }, [open])

  async function submit() {
    if (busy) return
    if (!name.trim() || !certPem.trim() || !keyPem.trim()) {
      setError('名称、证书 PEM 与私钥 PEM 都不能为空。')
      return
    }
    setBusy(true)
    setError(null)
    try {
      const data = await api.post<{ item?: Cert; warnings?: string[] }>('/certs/upload', {
        name: name.trim(),
        cert_pem: certPem,
        key_pem: keyPem,
      })
      const list = Array.isArray(data?.warnings) ? data.warnings.filter(Boolean) : []
      /* 私钥不回显：提交后立刻清空，不论提示框是否还开着。 */
      setKeyPem('')
      setWarnings(list)
      setSaved(true)
      await queryClient.invalidateQueries({ queryKey: ['certs', 'list'] })
      if (data?.item) onSaved?.(data.item)
      toast.success('证书已保存')
      if (!list.length) onClose()
    } catch (caught) {
      setError(errorText(caught))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !busy) onClose() }}>
      <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-lg" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>上传证书</DialogTitle>
          <DialogDescription>证书与私钥只保存到面板目录，私钥不会回显。</DialogDescription>
        </DialogHeader>

        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="cert-upload-name">名称</FieldLabel>
            <Input
              id="cert-upload-name"
              value={name}
              disabled={busy}
              autoComplete="off"
              placeholder="例如 example.com-2027"
              onChange={(event) => setName(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="cert-upload-cert">证书 PEM（含链）</FieldLabel>
            <Textarea
              id="cert-upload-cert"
              className="min-h-24 font-mono text-xs"
              value={certPem}
              disabled={busy}
              autoComplete="off"
              spellCheck={false}
              placeholder="-----BEGIN CERTIFICATE-----"
              onChange={(event) => setCertPem(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="cert-upload-key">私钥 PEM</FieldLabel>
            <Textarea
              id="cert-upload-key"
              className="min-h-24 font-mono text-xs"
              value={keyPem}
              disabled={busy}
              autoComplete="off"
              spellCheck={false}
              placeholder="-----BEGIN PRIVATE KEY-----"
              onChange={(event) => setKeyPem(event.target.value)}
            />
            <FieldDescription>提交后清空，不回显、不写日志。</FieldDescription>
          </Field>
        </FieldGroup>

        {warnings.length ? (
          <div className="flex flex-col gap-1 rounded-md border border-warn/40 bg-warn-soft p-2 text-sm text-warn">
            <span className="font-medium">已保存，但有提醒：</span>
            {warnings.map((warning, index) => (
              <span key={index}>{warning}</span>
            ))}
          </div>
        ) : null}
        {error ? (
          <p role="alert" className="text-sm text-danger">{error}</p>
        ) : null}

        <DialogFooter>
          {saved && warnings.length ? (
            <Button onClick={onClose}>关闭</Button>
          ) : (
            <>
              <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
              <Button disabled={busy} onClick={() => void submit()}>
                {busy ? (
                  <>
                    <Loader2Icon data-icon="inline-start" className="animate-spin" />
                    上传中…
                  </>
                ) : '上传'}
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 引用路径对话框 ---------------- */

export interface CertPathDialogProps {
  open: boolean
  onClose: () => void
  onSaved?: (cert: Cert) => void
}

export function CertPathDialog({ open, onClose, onSaved }: CertPathDialogProps) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const [name, setName] = useState('')
  const [certPath, setCertPath] = useState('')
  const [keyPath, setKeyPath] = useState('')
  const [warnings, setWarnings] = useState<string[]>([])
  const [saved, setSaved] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!open) return
    setName('')
    setCertPath('')
    setKeyPath('')
    setWarnings([])
    setSaved(false)
    setError(null)
    setBusy(false)
  }, [open])

  function submit() {
    if (busy) return
    if (!name.trim()) {
      setError('名称不能为空。')
      return
    }
    if (!certPath.trim().startsWith('/') || !keyPath.trim().startsWith('/')) {
      setError('两个路径都必须以 / 开头（绝对路径）。')
      return
    }
    void (async () => {
      setBusy(true)
      setError(null)
      try {
        const data = await api.post<{ item?: Cert; warnings?: string[] }>('/certs/path', {
          name: name.trim(),
          cert_path: certPath.trim(),
          key_path: keyPath.trim(),
        })
        const list = Array.isArray(data?.warnings) ? data.warnings.filter(Boolean) : []
        setWarnings(list)
        setSaved(true)
        await queryClient.invalidateQueries({ queryKey: ['certs', 'list'] })
        if (data?.item) onSaved?.(data.item)
        toast.success('已引用宿主证书')
        if (!list.length) onClose()
      } catch (caught) {
        setError(errorText(caught))
      } finally {
        setBusy(false)
      }
    })()
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !busy) onClose() }}>
      <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-lg" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>引用宿主路径</DialogTitle>
          <DialogDescription>只记录路径引用，面板不复制、不修改这两个文件。</DialogDescription>
        </DialogHeader>

        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="cert-path-name">名称</FieldLabel>
            <Input
              id="cert-path-name"
              value={name}
              disabled={busy}
              autoComplete="off"
              onChange={(event) => setName(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="cert-path-cert">证书路径</FieldLabel>
            <Input
              id="cert-path-cert"
              className="mono"
              value={certPath}
              disabled={busy}
              autoComplete="off"
              placeholder="/etc/ssl/example.com/fullchain.pem"
              onChange={(event) => setCertPath(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="cert-path-key">私钥路径</FieldLabel>
            <Input
              id="cert-path-key"
              className="mono"
              value={keyPath}
              disabled={busy}
              autoComplete="off"
              placeholder="/etc/ssl/example.com/privkey.pem"
              onChange={(event) => setKeyPath(event.target.value)}
            />
          </Field>
        </FieldGroup>

        {error ? <FieldError>{error}</FieldError> : null}
        {warnings.length ? (
          <div className="flex flex-col gap-1 rounded-md border border-warn/40 bg-warn-soft p-2 text-sm text-warn">
            <span className="font-medium">已保存，但有提醒：</span>
            {warnings.map((warning, index) => (
              <span key={index}>{warning}</span>
            ))}
          </div>
        ) : null}

        <DialogFooter>
          {saved && warnings.length ? (
            <Button onClick={onClose}>关闭</Button>
          ) : (
            <>
              <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
              <Button disabled={busy} onClick={submit}>
                {busy ? (
                  <>
                    <Loader2Icon data-icon="inline-start" className="animate-spin" />
                    保存中…
                  </>
                ) : '保存'}
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 证书库列表 ---------------- */

export interface CertsViewProps {
  onBack: () => void
}

export function CertsView({ onBack }: CertsViewProps) {
  const { api, reauth } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const certs = useCerts(true)
  const [uploadOpen, setUploadOpen] = useState(false)
  const [pathOpen, setPathOpen] = useState(false)
  const [renewing, setRenewing] = useState<string | null>(null)
  const [verifying, setVerifying] = useState<string | null>(null)
  const [report, setReport] = useState<RunRecord | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)

  const items = certs.data && Array.isArray(certs.data.items) ? certs.data.items : []
  const refreshing = certs.isFetching && Boolean(certs.data)

  async function refresh() {
    await queryClient.invalidateQueries({ queryKey: ['certs', 'list'], refetchType: 'all' })
  }

  async function remove(cert: Cert) {
    const used = Array.isArray(cert.in_use_by) ? cert.in_use_by.filter(Boolean) : []
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除证书 ' + cert.name,
      confirmLabel: '删除',
      body: used.length ? (
        <div className="flex flex-col gap-2">
          <p>这些站点正在使用它：</p>
          <div className="flex flex-wrap gap-1">
            {used.map((domain) => (
              <Badge key={domain} variant="neutral" className="mono">{domain}</Badge>
            ))}
          </div>
          <p>站点会失去证书引用，下次保存前不会自动改配置。</p>
        </div>
      ) : (
        '删除后不能恢复；上传的证书文件会一起删除，引用路径的只删记录。'
      ),
    })
    if (!confirmed) return
    setActionError(null)
    try {
      await api.del('/certs/' + encodeURIComponent(cert.id))
      toast.success('证书已删除')
      await refresh()
    } catch (caught) {
      setActionError('删除失败：' + errorText(caught))
    }
  }

  async function verify(cert: Cert) {
    if (renewing != null || verifying != null) return
    setVerifying(cert.id)
    setActionError(null)
    try {
      await api.post('/certs/' + encodeURIComponent(cert.id) + '/verify')
      toast.success('校验完成')
      await refresh()
    } catch (caught) {
      setActionError('校验失败：' + errorText(caught))
    } finally {
      setVerifying(null)
    }
  }

  async function renew(cert: Cert) {
    if (verifying != null) return
    const confirmed = await confirm({
      title: '续期 ' + cert.name,
      body: '会执行 certbot 续期；证书文件路径不变。若站点正在使用该证书，续期后需要重载 Nginx（自动续期会自行重载）。',
      confirmLabel: '续期',
    })
    if (!confirmed) return
    const password = await reauth.ask({
      title: '续期证书 ' + cert.name,
      description: '续期会与 CA 交互并替换生产证书，需要重新验证当前密码。密码只用于本次请求。',
    })
    if (password == null || password === '') return
    setRenewing(cert.id)
    setActionError(null)
    try {
      const data = await api.post<{ run?: RunRecord }>(
        '/certs/' + encodeURIComponent(cert.id) + '/renew',
        { password },
        { timeoutMs: 0 },
      )
      if (data?.run) {
        setReport(data.run)
        if (data.run.status && data.run.status !== 'ok') {
          toast.error('续期失败：' + failureText(data.run))
        } else {
          toast.success('续期完成')
        }
      } else {
        toast.success('续期已提交')
      }
      await refresh()
    } catch (caught) {
      setActionError('续期失败：' + errorText(caught))
    } finally {
      setRenewing(null)
    }
  }

  const columns: Array<DataColumn<Cert>> = [
    {
      key: 'name',
      title: '名称',
      truncate: 'short',
      className: 'w-[13%] px-2',
      titleValue: (cert) => cert.name,
      render: (cert) => {
        const missingText = missingFilesText(cert)
        return (
          <span className="flex min-w-0 flex-col items-start gap-0.5">
            <span className="w-full truncate" title={cert.name}>{cert.name}</span>
            {missingText ? (
              <Badge variant="danger" className="h-4 max-w-full truncate px-1 text-[10px]" title={missingText}>
                {missingText}
              </Badge>
            ) : null}
          </span>
        )
      },
    },
    {
      key: 'domain',
      title: '域名',
      truncate: 'short',
      className: 'w-[15%] px-2',
      titleValue: (cert) => cert.domain,
      render: (cert) => <span className="mono block truncate" title={cert.domain}>{cert.domain}</span>,
    },
    {
      key: 'source',
      title: '来源',
      truncate: false,
      className: 'w-[70px] px-2',
      render: (cert) => <SourceBadge source={cert.source} />,
    },
    {
      key: 'expiry',
      title: '到期',
      truncate: false,
      className: 'w-[130px] px-2',
      render: (cert) => <ExpiryCell cert={cert} />,
    },
    {
      key: 'fingerprint',
      title: '指纹',
      mono: true,
      truncate: 'mid',
      className: 'w-[10%] px-2',
      titleValue: (cert) => cert.fingerprint,
      render: (cert) => <span className="text-xs">{cert.fingerprint}</span>,
    },
    {
      key: 'in_use',
      title: '被站点使用',
      truncate: false,
      className: 'w-[20%] px-2',
      render: (cert) => <DomainChips items={cert.in_use_by} />,
    },
    {
      key: 'actions',
      title: '操作',
      truncate: false,
      className: 'w-[168px] px-2',
      render: (cert) => (
        <span className="flex items-center gap-1">
          <Button
            size="sm"
            variant="outline"
            className="h-[28px] max-[959px]:h-[36px]"
            disabled={verifying != null || renewing != null}
            onClick={() => void verify(cert)}
          >
            {verifying === cert.id ? (
              <>
                <Loader2Icon data-icon="inline-start" className="animate-spin" />
                校验中
              </>
            ) : '校验'}
          </Button>
          {cert.source === 'acme' ? (
            <Button
              size="sm"
              variant="outline"
              className="h-[28px] max-[959px]:h-[36px]"
              disabled={renewing != null || verifying != null}
              onClick={() => void renew(cert)}
            >
              {renewing === cert.id ? (
                <>
                  <Loader2Icon data-icon="inline-start" className="animate-spin" />
                  续期中
                </>
              ) : '续期'}
            </Button>
          ) : null}
          <Button
            size="sm"
            variant="outline"
            className="h-[28px] max-[959px]:h-[36px]"
            disabled={renewing != null || verifying != null}
            onClick={() => void remove(cert)}
          >
            删除
          </Button>
        </span>
      ),
    },
  ]

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div className="flex min-w-0 flex-col gap-1">
          <Button variant="ghost" size="sm" className="-ml-2 w-fit" onClick={onBack}>
            <ArrowLeftIcon data-icon="inline-start" />
            返回网站
          </Button>
          <h1>证书库</h1>
          <p className="text-sm text-ink-3">
            上传的证书存在面板目录；引用路径的只记路径。站点在 HTTPS 页签里选证书后保存才会生效。
            面板签发的证书会在到期前 30 天自动续期并重载 Nginx；失败会记录在审计与日志里。
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button variant="outline" size="sm" disabled={refreshing} onClick={() => void certs.refetch()}>
            {refreshing ? (
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
            ) : (
              <RefreshCwIcon data-icon="inline-start" />
            )}
            刷新
          </Button>
          <Button variant="outline" size="sm" onClick={() => setPathOpen(true)}>
            <KeyRoundIcon data-icon="inline-start" />
            引用路径
          </Button>
          <Button variant="default" size="sm" onClick={() => setUploadOpen(true)}>
            <UploadIcon data-icon="inline-start" />
            上传证书
          </Button>
        </div>
      </div>

      {actionError ? (
        <Alert variant="destructive">
          <AlertTitle>操作没有完成</AlertTitle>
          <AlertDescription>{actionError}</AlertDescription>
        </Alert>
      ) : null}

      <Card className="gap-0 py-0">
        <div className="flex min-h-10 flex-wrap items-center justify-between gap-2 border-b px-4 py-2">
          <div className="flex min-w-0 items-baseline gap-2">
            <h2>全部证书</h2>
            {certs.data ? <span className="text-xs text-ink-3">{items.length} 张</span> : null}
          </div>
          <span className="text-xs text-ink-3">到期 &lt; 30 天标黄，已过期标红</span>
        </div>

        <ResourceView query={certs} skeleton={LIST_SKELETON}>
          {() =>
            items.length === 0 ? (
              <div className="p-4">
                <EmptyState
                  icon={PlusIcon}
                  title="还没有证书"
                  body="可以上传证书、引用宿主已有的路径；也可以在站点的 HTTPS 页签里用面板签发。"
                  action={
                    <div className="flex flex-wrap justify-center gap-2">
                      <Button variant="outline" size="sm" onClick={() => setPathOpen(true)}>引用路径</Button>
                      <Button variant="default" size="sm" onClick={() => setUploadOpen(true)}>
                        <UploadIcon data-icon="inline-start" />
                        上传证书
                      </Button>
                    </div>
                  }
                />
              </div>
            ) : (
              <DataTable
                columns={columns}
                rows={items}
                rowKey={(cert) => cert.id}
                caption="证书库"
                minWidth={960}
                className="[table-layout:fixed]"
                refreshing={refreshing}
              />
            )
          }
        </ResourceView>
      </Card>

      {confirmDialog}
      <CertUploadDialog open={uploadOpen} onClose={() => setUploadOpen(false)} />
      <CertPathDialog open={pathOpen} onClose={() => setPathOpen(false)} />
      <RunReportDialog run={report} onClose={() => setReport(null)} />
    </div>
  )
}
