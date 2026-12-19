/* 站点 HTTPS（F-18 / M16-04）：把证书库里的证书路径写进 spec.https.files。
 *
 * 规则：
 * - 证书路径只来自接口（cert_path/key_path）；列表没带时调 /certs/{id}/verify，
 *   前端不拼路径。
 * - 「保存」走 runs.dryThenRun('site_apply', {domain, spec, site_root, nginx_unit})。
 * - 清空证书 = 从 spec 删除 https 键（后端 Option<Https>::None），确认框写明会重载 nginx。
 * - ACME：POST /certs/acme 成功 → 自动绑定返回证书 → 再跑一次 site_apply；
 *   两步都成功才 toast「已启用 HTTPS」。400「ACME 预留验证路径」给出先应用站点配置的入口。
 * - 到期 < 30 天显示 Banner；acme 源给「现在续期」。 */

import { useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { Loader2Icon, LockIcon, SparklesIcon, UploadIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Switch } from '@/components/ui/switch'
import { useConfirm } from '@/components/confirm-dialog'
import { ApiError } from '@/lib/api'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import {
  errorText,
  httpsFilesOf,
  setSiteHttps,
  specFromSite,
  type Site,
  type SiteSpecMeta,
} from '@/lib/sites'
import {
  certCertPath,
  certKeyPath,
  certSourceLabel,
  daysTone,
  expiryText,
  findCertByPaths,
  hasPaths,
  useCerts,
  type Cert,
} from '@/lib/certs'
import { CertUploadDialog } from './certs'

const HSTS_TEXT =
  '开启后浏览器会在一年内拒绝该域名的 HTTP 访问；只有确认全站都走 HTTPS 后再开。'

export interface DetailHttpsProps {
  domain: string
  site: Site
  siteRoot: string
  spec: SiteSpecMeta | null
  specLoading: boolean
  gateReason: string | null
  onReport: (run: RunRecord) => void
}

/** 证书列表项没带路径时的兜底：调 verify 刷新并拿路径。 */
async function resolveCertFiles(api: ReturnType<typeof useServices>['api'], cert: Cert) {
  if (hasPaths(cert)) {
    return { cert: certCertPath(cert) as string, key: certKeyPath(cert) as string }
  }
  const data = await api.post<{ item?: Cert }>('/certs/' + encodeURIComponent(cert.id) + '/verify')
  const item = data && data.item ? data.item : null
  if (item && hasPaths(item)) {
    return { cert: certCertPath(item) as string, key: certKeyPath(item) as string }
  }
  return null
}

export function DetailHttps({
  domain,
  site,
  siteRoot,
  spec,
  specLoading,
  gateReason,
  onReport,
}: DetailHttpsProps) {
  const { api, runs, reauth } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog } = useConfirm()
  const certs = useCerts(true)
  const [selection, setSelection] = useState<string | null>(null)
  const [hstsOverride, setHstsOverride] = useState<boolean | null>(null)
  const [busy, setBusy] = useState(false)
  const [stage, setStage] = useState<'dry' | 'run' | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [uploadOpen, setUploadOpen] = useState(false)
  const [acmeOpen, setAcmeOpen] = useState(false)
  const [renewing, setRenewing] = useState(false)

  const base: SiteSpecMeta = spec ?? specFromSite(site)
  const https = httpsFilesOf(spec)
  const currentCertPath = https ? https.cert : ''
  const currentKeyPath = https ? https.key : ''
  const currentHsts = Boolean(https && https.hsts)
  const hasCurrentHttps = Boolean(https)
  const certList = certs.data && Array.isArray(certs.data.items) ? certs.data.items : []
  const currentCert = findCertByPaths(certList, currentCertPath, currentKeyPath)
  const usableCerts = certList.filter((cert) => cert.usable)

  const activeId = selection ?? (currentCert ? currentCert.id : '')
  const activeCert = activeId ? certList.find((cert) => cert.id === activeId) || null : null
  const hsts = hstsOverride ?? currentHsts
  const dirty = selection !== null || hstsOverride !== null

  const tone = currentCert ? daysTone(currentCert.days_left) : null
  const expiredSoon = Boolean(currentCert && Number(currentCert.days_left) < 30)
  const canWrite = !gateReason && !specLoading && !busy

  async function refreshSite() {
    await Promise.allSettled([
      queryClient.invalidateQueries({ queryKey: ['sites', 'preview', domain] }),
      queryClient.invalidateQueries({ queryKey: ['sites', 'detail', domain] }),
      queryClient.invalidateQueries({ queryKey: ['sites', 'list'] }),
    ])
  }

  async function runApply(next: SiteSpecMeta) {
    setBusy(true)
    setStage('dry')
    setError(null)
    try {
      const result = await runs.dryThenRun(
        'site_apply',
        {
          domain,
          spec: JSON.stringify(next),
          site_root: siteRoot,
          nginx_unit: 'nginx',
        },
        { onStage: (value) => setStage(value), timeoutMs: 300_000 },
      )
      if (!result.ok) {
        const prefix = result.stage === 'dry' ? '预演没有通过，未改动系统。' : '执行失败。'
        setError(prefix + failureText(result.run))
        if (result.run) onReport(result.run)
        return false
      }
      if (result.run) onReport(result.run)
      setSelection(null)
      setHstsOverride(null)
      await refreshSite()
      return true
    } catch (caught) {
      setError(errorText(caught))
      return false
    } finally {
      setBusy(false)
      setStage(null)
    }
  }

  async function save() {
    if (!canWrite || !dirty) return
    if (!activeId) {
      const confirmed = await confirm({
        title: '站点回到纯 HTTP？',
        body: '保存后会删除 HTTPS 段并重载 nginx；现有证书仍留在证书库里。',
        confirmLabel: '保存并重载',
      })
      if (!confirmed) return
      const ok = await runApply(setSiteHttps(base, null))
      if (ok) toast.success('已保存：站点使用纯 HTTP')
      return
    }

    const cert = activeCert
    if (!cert) {
      setError('选中的证书不在列表里，请刷新证书库后重试。')
      return
    }
    setBusy(true)
    setError(null)
    try {
      const files = await resolveCertFiles(api, cert)
      if (!files) {
        setError('证书缺少 cert_path / key_path；接口没有给出路径，前端不拼路径。')
        return
      }
      setBusy(false)
      const ok = await runApply(setSiteHttps(base, { files: { ...files, hsts } }))
      if (ok) toast.success('已保存 HTTPS 配置')
    } catch (caught) {
      setError(errorText(caught))
    } finally {
      setBusy(false)
    }
  }

  async function renewNow() {
    if (!currentCert || currentCert.source !== 'acme' || renewing) return
    const confirmed = await confirm({
      title: '现在续期 ' + currentCert.name,
      body: '会执行 certbot 续期；证书文件路径不变。若站点正在使用该证书，续期后需要重载 Nginx（自动续期会自行重载）。',
      confirmLabel: '续期',
    })
    if (!confirmed) return
    const password = await reauth.ask({
      title: '现在续期 ' + currentCert.name,
      description: '续期会与 CA 交互并替换生产证书，需要重新验证当前密码。密码只用于本次请求。',
    })
    if (password == null || password === '') return
    setRenewing(true)
    setError(null)
    try {
      const data = await api.post<{ run?: RunRecord }>(
        '/certs/' + encodeURIComponent(currentCert.id) + '/renew',
        { password },
        { timeoutMs: 0 },
      )
      if (data && data.run) {
        onReport(data.run)
        if (data.run.status && data.run.status !== 'ok') {
          toast.error('续期失败：' + failureText(data.run))
        } else {
          toast.success('续期完成')
        }
      } else {
        toast.success('续期已提交')
      }
      await queryClient.invalidateQueries({ queryKey: ['certs', 'list'] })
    } catch (caught) {
      setError('续期失败：' + errorText(caught))
    } finally {
      setRenewing(false)
    }
  }

  return (
    <div className="flex flex-col gap-4">
      {expiredSoon && currentCert ? (
        <Alert variant="warning">
          <AlertTitle>
            证书{Number(currentCert.days_left) < 0 ? '已过期' : '即将到期'}：{expiryText(currentCert)}
          </AlertTitle>
          <AlertDescription>
            {currentCert.source === 'acme'
              ? '面板会在到期前 30 天自动续期并重载 Nginx；失败会记录在审计与日志里。也可以现在手动续一次。'
              : '这个证书不是面板签发的，到期前需要在来源处更新。'}
          </AlertDescription>
          {currentCert.source === 'acme' ? (
            <div className="mt-2">
              <Button size="sm" variant="outline" disabled={renewing} onClick={() => void renewNow()}>
                {renewing ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
                现在续期
              </Button>
            </div>
          ) : null}
        </Alert>
      ) : null}

      <Card className="gap-0 py-0">
        <div className="flex min-h-10 flex-wrap items-center justify-between gap-2 border-b px-4 py-2">
          <h2>当前状态</h2>
          <span className="text-xs text-ink-3">证书路径来自证书库接口，前端不拼路径</span>
        </div>
        <div className="flex flex-col gap-3 p-4">
          {hasCurrentHttps ? (
            <div className="flex flex-col gap-1.5">
              <div className="flex flex-wrap items-center gap-2">
                <LockIcon className="size-4 text-ok" aria-hidden="true" />
                <span className="font-medium">
                  HTTPS 已启用
                  {currentCert ? (
                    <>
                      ：证书 <span className="mono">{currentCert.name}</span>（{currentCert.domain}）
                    </>
                  ) : (
                    <>：引用路径 <code className="mono text-xs break-all">{currentCertPath}</code></>
                  )}
                </span>
                {currentCert ? <Badge variant="neutral">{certSourceLabel(currentCert.source)}</Badge> : null}
                {currentCert ? (
                  <span
                    className={
                      'text-sm ' + (tone === 'danger' ? 'text-danger' : tone === 'warn' ? 'text-warn' : 'text-ink-2')
                    }
                  >
                    到期 {expiryText(currentCert)}
                  </span>
                ) : null}
                {currentCert && !currentCert.usable ? <Badge variant="danger">文件不存在</Badge> : null}
              </div>
              {currentCert && currentCert.source === 'path' ? (
                <p className="text-xs text-ink-3">引用宿主路径，面板不复制文件。</p>
              ) : null}
              <p className="text-xs text-ink-3">
                HSTS：{currentHsts ? '已开启' : '未开启'}；证书私钥只由 nginx 读取。
              </p>
            </div>
          ) : (
            <div className="flex items-center gap-2">
              <span className="font-medium">无 HTTPS</span>
              <span className="text-sm text-ink-3">站点目前只有 HTTP；选一张证书后保存即可启用。</span>
            </div>
          )}
        </div>
      </Card>

      <Card className="gap-0 py-0">
        <div className="flex min-h-10 items-center justify-between gap-2 border-b px-4 py-2">
          <h2>证书来源</h2>
        </div>
        <div className="flex flex-col gap-4 p-4">
          {specLoading ? <p className="text-sm text-ink-3">正在读取现有配置…</p> : null}

          <Field>
            <FieldLabel htmlFor="site-https-cert">从证书库选择</FieldLabel>
            <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
              <NativeSelect
                id="site-https-cert"
                className="w-full max-[959px]:h-10"
                wrapperClassName="min-w-0"
                value={activeId}
                disabled={!canWrite || certs.isPending}
                onChange={(event) => {
                  setSelection(event.target.value)
                  setError(null)
                }}
              >
                <option value="">不使用证书（纯 HTTP）</option>
                {usableCerts.map((cert) => (
                  <option key={cert.id} value={cert.id}>
                    {cert.name}（{cert.domain}，{expiryText(cert)}）
                  </option>
                ))}
              </NativeSelect>
              <div className="flex shrink-0 flex-wrap gap-2">
                <Button variant="outline" size="sm" disabled={!canWrite} onClick={() => setUploadOpen(true)}>
                  <UploadIcon data-icon="inline-start" />
                  上传证书…
                </Button>
                <Button variant="outline" size="sm" disabled={!canWrite} onClick={() => setAcmeOpen(true)}>
                  <SparklesIcon data-icon="inline-start" />
                  用面板签发…
                </Button>
              </div>
            </div>
            {certs.isError ? (
              <p className="text-sm text-danger">证书库读取失败：{errorText(certs.error)}</p>
            ) : certs.data && usableCerts.length === 0 ? (
              <FieldDescription>证书库还没有可用证书；可以先上传，或用面板签发。</FieldDescription>
            ) : null}
            {hasCurrentHttps && !currentCert ? (
              <FieldDescription>
                当前 HTTPS 的证书不在这份列表里；直接保存会沿用下方选择。
              </FieldDescription>
            ) : null}
            {selection === '' ? (
              <p className="text-sm text-warn">保存后站点回到纯 HTTP（会重载 nginx）。</p>
            ) : null}
          </Field>

          <div className="flex flex-col gap-1.5">
            <label htmlFor="site-https-hsts" className="flex items-center gap-2 text-sm font-medium">
              <Switch
                id="site-https-hsts"
                checked={hsts}
                disabled={!canWrite}
                onCheckedChange={(value) => setHstsOverride(Boolean(value))}
              />
              HSTS
            </label>
            <p className="text-xs text-ink-3">{HSTS_TEXT}</p>
          </div>

          {error ? (
            <p role="alert" className="text-sm text-danger break-words">{error}</p>
          ) : null}

          <div className="flex flex-wrap items-center gap-2">
            <Button
              disabled={!canWrite || !dirty}
              title={gateReason || undefined}
              className="disabled:pointer-events-auto"
              onClick={() => void save()}
            >
              {busy ? (
                <>
                  <Loader2Icon data-icon="inline-start" className="animate-spin" />
                  {stage === 'run' ? '执行中…' : '预演中…'}
                </>
              ) : '保存'}
            </Button>
            {!dirty ? <span className="text-xs text-ink-3">选择证书或切换 HSTS 后可保存。</span> : null}
          </div>
        </div>
      </Card>

      <CertUploadDialog
        open={uploadOpen}
        onClose={() => setUploadOpen(false)}
        onSaved={(cert) => setSelection(cert.id)}
      />

      <AcmeDialog
        open={acmeOpen}
        domain={domain}
        base={base}
        hsts={hsts}
        siteRoot={siteRoot}
        onClose={() => setAcmeOpen(false)}
        onReport={onReport}
        onIssued={async () => {
          setSelection(null)
          setHstsOverride(null)
          await queryClient.invalidateQueries({ queryKey: ['certs', 'list'] })
          await refreshSite()
        }}
      />

      {dialog}
    </div>
  )
}

/* ---------------- ACME 签发对话框 ---------------- */

interface AcmeDialogProps {
  open: boolean
  domain: string
  base: SiteSpecMeta
  hsts: boolean
  siteRoot: string
  onClose: () => void
  onReport: (run: RunRecord) => void
  onIssued: () => Promise<void>
}

function isAcmePathError(error: unknown): boolean {
  if (!(error instanceof ApiError)) return false
  return error.status === 400 && error.display.includes('ACME 预留验证路径')
}

function AcmeDialog({ open, domain, base, hsts, siteRoot, onClose, onReport, onIssued }: AcmeDialogProps) {
  const { api, runs, reauth } = useServices()
  const [email, setEmail] = useState('')
  const [staging, setStaging] = useState(false)
  const [busy, setBusy] = useState(false)
  const [stage, setStage] = useState<'issue' | 'dry' | 'run' | 'guide' | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [guideApply, setGuideApply] = useState(false)

  async function applyBase(): Promise<boolean> {
    setStage('guide')
    try {
      const result = await runs.dryThenRun('site_apply', {
        domain,
        spec: JSON.stringify(base),
        site_root: siteRoot,
        nginx_unit: 'nginx',
      }, { timeoutMs: 300_000 })
      if (result.run) onReport(result.run)
      if (!result.ok) {
        setError('先应用站点配置失败：' + failureText(result.run))
        return false
      }
      setGuideApply(false)
      setError(null)
      toast.success('站点配置已应用，可以重新签发')
      return true
    } catch (caught) {
      setError('先应用站点配置失败：' + errorText(caught))
      return false
    } finally {
      setStage(null)
    }
  }

  async function submit() {
    if (busy) return
    const password = await reauth.ask({
      title: '签发证书 ' + domain,
      description: '签发会与 CA 交互并启用生产证书，需要重新验证当前密码。密码只用于本次请求。',
    })
    if (password == null || password === '') return
    setBusy(true)
    setError(null)
    setStage('issue')
    try {
      const payload: Record<string, unknown> = { domain, password }
      const trimmed = email.trim()
      if (trimmed) payload.email = trimmed
      if (staging) payload.staging = true
      const data = await api.post<{ item?: Cert; run?: RunRecord }>('/certs/acme', payload, {
        timeoutMs: 0,
      })
      if (data && data.run) onReport(data.run)
      const item = data && data.item ? data.item : null
      if (!item) {
        setError('签发接口没有返回证书。')
        return
      }
      const files = await resolveCertFiles(api, item)
      if (!files) {
        setError('证书已签发，但接口没有返回 cert_path / key_path；前端不拼路径。')
        return
      }

      setStage('dry')
      const next = setSiteHttps(base, { files: { ...files, hsts } })
      const result = await runs.dryThenRun(
        'site_apply',
        {
          domain,
          spec: JSON.stringify(next),
          site_root: siteRoot,
          nginx_unit: 'nginx',
        },
        { onStage: (value) => setStage(value), timeoutMs: 300_000 },
      )
      if (result.run) onReport(result.run)
      if (!result.ok) {
        setError(
          '证书已签发，但站点配置没有保存：' +
            (result.stage === 'dry' ? '预演失败。' : '执行失败。') +
            failureText(result.run),
        )
        return
      }
      toast.success('已启用 HTTPS')
      await onIssued()
      onClose()
    } catch (caught) {
      setError(errorText(caught))
      setGuideApply(isAcmePathError(caught))
    } finally {
      setBusy(false)
      setStage(null)
    }
  }

  const buttonText =
    stage === 'issue' ? '签发中…' : stage === 'run' ? '执行中…' : stage === 'dry' ? '预演中…' : '签发'

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !busy) onClose() }}>
      <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-lg" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>用面板签发证书</DialogTitle>
          <DialogDescription>ACME 走 certbot webroot；域名固定为站点主域名。</DialogDescription>
        </DialogHeader>

        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="acme-domain">域名</FieldLabel>
            <Input id="acme-domain" className="mono" value={domain} readOnly disabled />
            <FieldDescription>证书只按站点主域名签发；附加域名暂不覆盖。</FieldDescription>
          </Field>
          <Field>
            <FieldLabel htmlFor="acme-email">邮箱（可空）</FieldLabel>
            <Input
              id="acme-email"
              type="email"
              value={email}
              disabled={busy}
              autoComplete="off"
              placeholder="ops@example.com"
              onChange={(event) => setEmail(event.target.value)}
            />
            {email.trim() ? null : (
              <p className="text-sm text-warn">不填邮箱会收不到到期提醒。</p>
            )}
          </Field>
          <Field orientation="horizontal">
            <Checkbox
              id="acme-staging"
              checked={staging}
              disabled={busy}
              onCheckedChange={(value) => setStaging(Boolean(value))}
            />
            <div className="flex flex-col gap-1">
              <FieldLabel htmlFor="acme-staging">测试签发（Staging）</FieldLabel>
              <FieldDescription>会签一张浏览器不信任的证书，仅用于验证流程。</FieldDescription>
            </div>
          </Field>
        </FieldGroup>

        {error ? (
          <div className="flex flex-col gap-2">
            <p role="alert" className="text-sm text-danger break-words">{error}</p>
            {guideApply ? (
              <div className="flex flex-col gap-1.5 rounded-md border border-border bg-muted/40 p-2">
                <p className="text-xs text-ink-3">
                  站点还不能通过 ACME 验证：先应用一次站点配置，再回来重新签发。
                </p>
                <Button
                  size="sm"
                  variant="outline"
                  className="w-fit"
                  disabled={busy}
                  onClick={() => void applyBase()}
                >
                  {stage === 'guide' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
                  先应用一次站点配置
                </Button>
              </div>
            ) : null}
          </div>
        ) : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
          <Button disabled={busy} onClick={() => void submit()}>
            {busy ? (
              <>
                <Loader2Icon data-icon="inline-start" className="animate-spin" />
                {buttonText}
              </>
            ) : '签发'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
