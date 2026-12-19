/* WAF 页签（F-06b）：总览 / 防护设置 / IP 黑白名单 / 拦截日志。
 *
 * 地址 ?tab=waf&waf=<子页签>；非法 waf 值回落总览。四个子页签懒挂载 +
 * 常驻：第一次进入才渲染，之后只切 hidden，表单草稿与日志筛选不会因为
 * 切页签丢掉。日志轮询只在「拦截日志」可见时跑（v1 POLL_MS = 15s）。
 *
 * 写操作口径（与 v1 一致，并保留已知接口规避）：
 * - 保存设置：全量 PUT /waf/settings，只存不应用；
 * - 保存并应用：先弹当前密码，PUT 成功后确认，再 POST /waf/apply（body 带密码）；
 * - 启用：先弹当前密码，PUT enabled=true，再 POST /waf/apply；
 * - 停用：先弹当前密码，PUT enabled=false，再 POST /waf/disable（原因见 disable()）；
 * - 一键封禁：先弹当前密码，再 POST /waf/ban（fail2ban 的 waf jail）；
 * - 解封：内置剧本 fail2ban_unban（走 runs 的中央再认证兜底）。
 */

import { useEffect, useRef, useState } from 'react'
import { useNavigate, useSearchParams } from 'react-router'
import { useQueryClient } from '@tanstack/react-query'
import { AlertCircleIcon, RefreshCwIcon, ShieldOffIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { EmptyState } from '@/components/empty-state'
import { RunReportDialog } from '@/components/run-report-dialog'
import { useConfirm } from '@/components/confirm-dialog'
import { failureText, type RunRecord } from '@/lib/runs'
import { errorHint, errorMessage, errorText } from '@/lib/security'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import {
  WAF_BOUNDARY_TEXT,
  WAF_STATUS_KEY,
  WAF_TABS,
  WAF_UNMANAGED_BODY,
  WAF_UNMANAGED_TITLE,
  addWafCustomRule,
  defaultWafSettings,
  normalizeWafTab,
  removeWafCustomRule,
  updateWafCustomRule,
  useWafStats,
  useWafStatus,
  validateWafForm,
  wafApplyConfirmText,
  wafFormFromSettings,
  wafFormToSettings,
  wafRunOf,
  type WafCustomRuleForm,
  type WafForm,
  type WafPreview,
  type WafSettings,
  type WafSettingsPayload,
  type WafStatusResponse,
  type WafTab as WafTabId,
  type WafValidation,
} from '@/lib/waf'
import { ActionErrorBanner, LoadingCard, SettingsErrorBanner, type WafActionError } from '@/components/security/waf-common'
import { WafOverview } from './waf-overview'
import { WafSettingsTab } from './waf-settings'
import { WafIpTab } from './waf-ip'
import { WafLogsTab } from './waf-logs'

/* 后端长组：apply/disable/ban 要写三份配置、跑 nginx -t/reload 或调用
 * fail2ban，大配置/慢机器可能远超 Api 默认的 30s；与 `/env` 一致，
 * timeoutMs: 0 表示不设客户端上限。短请求（PUT /waf/settings、GET /waf）不加。 */
const WAF_LONG_REQUEST = { timeoutMs: 0 } as const

type Busy =
  | 'save'
  | 'save-apply'
  | 'apply'
  | 'enable'
  | 'disable'
  | `ban:${string}`
  | `unban:${string}`
  | null

function isOkRun(run: RunRecord | null | undefined): boolean {
  return Boolean(run && run.status === 'ok')
}

export function WafTab({ active = true }: { active?: boolean }) {
  const navigate = useNavigate()
  const [searchParams, setSearchParams] = useSearchParams()
  const tab = normalizeWafTab(searchParams.get('waf'))
  const { api, runs, reauth } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()

  const statusQuery = useWafStatus(active)
  const status = statusQuery.data
  const statsQuery = useWafStats(active && Boolean(status), status?.nginx_adopted === true)

  const [visited, setVisited] = useState<Record<WafTabId, boolean>>(() => ({
    overview: true,
    settings: tab === 'settings',
    ip: tab === 'ip',
    logs: tab === 'logs',
  }))
  const [form, setForm] = useState<WafForm | null>(null)
  const [errors, setErrors] = useState<Record<string, string>>({})
  const [preview, setPreview] = useState<WafPreview | null>(null)
  const [warnings, setWarnings] = useState<string[]>([])
  const [busy, setBusy] = useState<Busy>(null)
  const busyRef = useRef<Busy>(null)
  const [actionError, setActionError] = useState<WafActionError | null>(null)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)

  useEffect(() => {
    setVisited((current) => (current[tab] ? current : { ...current, [tab]: true }))
  }, [tab])

  /* 表单只从第一次读到的设置初始化；之后的刷新/动作不覆盖用户草稿。 */
  useEffect(() => {
    if (form || !statusQuery.data) return
    setForm(wafFormFromSettings(statusQuery.data.settings))
  }, [form, statusQuery.data])

  function startBusy(key: Exclude<Busy, null>) {
    busyRef.current = key
    setBusy(key)
  }

  function endBusy(key: Exclude<Busy, null>) {
    if (busyRef.current === key) {
      busyRef.current = null
      setBusy(null)
    }
  }

  function selectTab(next: WafTabId) {
    const value = normalizeWafTab(next)
    setVisited((current) => (current[value] ? current : { ...current, [value]: true }))
    const params = new URLSearchParams(searchParams)
    params.delete('tab')
    params.set('waf', value)
    setSearchParams(params)
  }

  function patchForm(updater: (current: WafForm) => WafForm) {
    setForm((current) => (current ? updater(current) : current))
    setErrors({})
  }

  function refreshStatus() {
    return queryClient.invalidateQueries({ queryKey: WAF_STATUS_KEY })
  }

  function failRun(title: string, run: RunRecord | null | undefined, hint?: string | null) {
    const message = failureText(run)
    setActionError({ title, message, hint: hint || null })
    setRunReport(run || null)
    toast.error(title + '：' + message)
  }

  async function postApply(password?: string): Promise<RunRecord | null> {
    const data = await api.post<{ run?: RunRecord }>('/waf/apply', { password }, WAF_LONG_REQUEST)
    return (wafRunOf(data) as RunRecord | null) || null
  }

  async function postDisable(password?: string): Promise<RunRecord | null> {
    const data = await api.post<{ run?: RunRecord }>('/waf/disable', { password }, WAF_LONG_REQUEST)
    return (wafRunOf(data) as RunRecord | null) || null
  }

  /** 敏感动作的当前密码；取消返回 null，调用方必须保证没有任何 PUT/POST。 */
  async function askPassword(title: string, description: string): Promise<string | null> {
    const password = await reauth.ask({ title, description })
    return password == null || password === '' ? null : password
  }

  async function save(apply: boolean) {
    if (!form || busyRef.current) return
    const checked: WafValidation = validateWafForm(form)
    if (!checked.valid || !checked.payload) {
      setErrors(checked.errors)
      setActionError(null)
      return
    }
    /* 保存并应用会触发 waf_apply：密码必须在 PUT 之前拿到，取消则设置也不保存。 */
    let password: string | undefined
    if (apply) {
      const next = await askPassword(
        '应用 WAF 配置',
        '应用 WAF 会写入配置并 reload nginx，需要重新验证当前密码。密码只用于本次请求。',
      )
      if (next == null) return
      password = next
    }
    const key: Exclude<Busy, null> = apply ? 'save-apply' : 'save'
    startBusy(key)
    setErrors({})
    setActionError(null)
    setWarnings([])
    try {
      const data = await api.put<{ settings?: WafSettingsPayload; preview?: WafPreview; warnings?: string[] }>('/waf/settings', checked.payload)
      setPreview(data && data.preview ? data.preview : null)
      const returnedWarnings = data?.warnings
      setWarnings(Array.isArray(returnedWarnings) ? returnedWarnings.map((item) => String(item)) : [])
      const saved = (data && data.settings) || checked.payload
      queryClient.setQueryData<WafStatusResponse>(WAF_STATUS_KEY, (current) =>
        current ? { ...current, settings: saved as WafSettings, settings_error: undefined } : current,
      )

      if (!apply) {
        toast.success('设置已保存（未应用）')
        return
      }

      const confirmed = await confirm({
        tone: 'danger',
        title: '应用 WAF 配置',
        body: wafApplyConfirmText(form),
        confirmLabel: '保存并应用',
      })
      if (!confirmed) {
        toast.success('设置已保存；尚未应用')
        return
      }

      const run = await postApply(password)
      if (!isOkRun(run)) {
        failRun('应用失败', run)
        return
      }
      toast.success('已应用并重载 nginx')
      setRunReport(run)
      void refreshStatus()
    } catch (error) {
      const message = errorText(error)
      setActionError({ title: '保存失败', message, hint: errorHint(error) })
      toast.error('保存失败：' + message)
    } finally {
      endBusy(key)
    }
  }

  async function applyConfig() {
    if (busyRef.current) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '应用 WAF 配置',
      body: '将应用已保存的设置，写入三份配置并 reload nginx。表单里未保存的改动不会被应用。',
      confirmLabel: '应用',
    })
    if (!confirmed) return
    const password = await askPassword(
      '应用 WAF 配置',
      '应用 WAF 会写入配置并 reload nginx，需要重新验证当前密码。密码只用于本次请求。',
    )
    if (password == null) return

    startBusy('apply')
    setActionError(null)
    try {
      const run = await postApply(password)
      if (!isOkRun(run)) {
        failRun('应用失败', run)
        return
      }
      toast.success('已应用并重载 nginx')
      setRunReport(run)
      void refreshStatus()
    } catch (error) {
      const message = errorText(error)
      setActionError({ title: '应用失败', message, hint: errorHint(error) })
      toast.error('应用失败：' + message)
    } finally {
      endBusy('apply')
    }
  }

  /**
   * 启用 = 持久化 enabled=true 后应用。只 POST apply 不够：apply 读的是已存
   * 设置，enabled=false 时生成的仍是「WAF 已关闭」的中性配置。
   */
  async function enable() {
    if (busyRef.current) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '启用 WAF',
      body: '将把 WAF 设为启用、写入配置并 reload nginx。拦截规则会对所有已接入的站点立即生效。',
      confirmLabel: '启用',
    })
    if (!confirmed) return
    const password = await askPassword(
      '启用 WAF',
      '启用并应用 WAF 会写入配置并 reload nginx，需要重新验证当前密码。密码只用于本次请求。',
    )
    if (password == null) return

    startBusy('enable')
    setActionError(null)
    try {
      const payload = wafFormToSettings({
        ...wafFormFromSettings(status && status.settings),
        enabled: true,
      })
      await api.put('/waf/settings', payload)
      const run = await postApply(password)
      if (!isOkRun(run)) {
        failRun('启用失败', run)
        return
      }
      toast.success('WAF 已启用并重载 nginx')
      setRunReport(run)
      void refreshStatus()
    } catch (error) {
      const message = errorText(error)
      setActionError({ title: '启用失败', message, hint: errorHint(error) })
      toast.error('启用失败：' + message)
    } finally {
      endBusy('enable')
    }
  }

  /**
   * 停用：已知接口口径——POST /waf/disable 只跑 `waf_disable` 剧本（写中性
   * 配置并 reload），**不持久化 enabled=false**（routes_waf::disable 不调用
   * store_settings）。只调 disable 的话状态接口会一直回 enabled=true，页面
   * 继续显示「已启用」。所以必须先 PUT enabled=false 再 POST /waf/disable；
   * 顺序也不能反——反了会让「已存设置」在整个 disable 执行期间仍是启用。
   * 这条规避保留自 v1，不要简化成单个 POST。
   */
  async function disable() {
    if (busyRef.current) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '停用 WAF',
      body: '将关闭 WAF 拦截并 reload nginx；已保存的启用状态也会改为关闭。include 行保留，站点配置不受影响。',
      confirmLabel: '停用',
    })
    if (!confirmed) return
    const password = await askPassword(
      '停用 WAF',
      '停用 WAF 会写入中性配置并 reload nginx，需要重新验证当前密码。密码只用于本次请求。',
    )
    if (password == null) return

    startBusy('disable')
    setActionError(null)
    try {
      const payload = wafFormToSettings({
        ...wafFormFromSettings(status && status.settings),
        enabled: false,
      })
      await api.put('/waf/settings', payload)
      const run = await postDisable(password)
      if (!isOkRun(run)) {
        failRun('停用失败', run)
        return
      }
      toast.success('WAF 已停用并重载 nginx')
      setRunReport(run)
      void refreshStatus()
    } catch (error) {
      const message = errorText(error)
      setActionError({ title: '停用失败', message, hint: errorHint(error) })
      toast.error('停用失败：' + message)
    } finally {
      endBusy('disable')
    }
  }

  async function banIp(ip: string): Promise<boolean> {
    const address = String(ip == null ? '' : ip).trim()
    if (!address || busyRef.current) return false
    const confirmed = await confirm({
      tone: 'danger',
      title: '封禁 IP ' + address,
      body: '将交给 fail2ban 的 waf jail 封禁该 IP；不会改写 IP 黑名单。',
      confirmLabel: '封禁',
    })
    if (!confirmed) return false
    const password = await askPassword(
      '封禁 IP ' + address,
      '封禁会通过 fail2ban 立即生效，需要重新验证当前密码。密码只用于本次请求。',
    )
    if (password == null) return false

    const key = ('ban:' + address) as Exclude<Busy, null>
    startBusy(key)
    setActionError(null)
    try {
      const data = await api.post<{ run?: RunRecord }>('/waf/ban', { ip: address, password }, WAF_LONG_REQUEST)
      const run = (wafRunOf(data) as RunRecord | null) || null
      if (!isOkRun(run)) {
        failRun('封禁失败', run)
        return false
      }
      toast.success('已封禁 ' + address)
      setRunReport(run)
      void refreshStatus()
      return true
    } catch (error) {
      const message = errorText(error)
      setActionError({ title: '封禁失败', message, hint: errorHint(error) })
      toast.error('封禁失败：' + message)
      return false
    } finally {
      endBusy(key)
    }
  }

  async function unbanIp(ip: string): Promise<boolean> {
    const address = String(ip == null ? '' : ip).trim()
    if (!address || busyRef.current) return false
    const confirmed = await confirm({
      title: '解封 IP ' + address,
      body: '将从 fail2ban 的 waf jail 解封该 IP；不会改写 IP 黑白名单。',
      confirmLabel: '解封',
    })
    if (!confirmed) return false

    const key = ('unban:' + address) as Exclude<Busy, null>
    startBusy(key)
    setActionError(null)
    try {
      const result = await runs.runDirect('fail2ban_unban', { jail: 'waf', ip: address })
      if (!result.ok) {
        failRun('解封失败', result.run)
        return false
      }
      toast.success('已解封 ' + address)
      setRunReport(result.run)
      void refreshStatus()
      return true
    } catch (error) {
      const message = errorText(error)
      setActionError({ title: '解封失败', message, hint: errorHint(error) })
      toast.error('解封失败：' + message)
      return false
    } finally {
      endBusy(key)
    }
  }

  function addCustomRule() {
    if (!form) return
    const result = addWafCustomRule(form)
    if (result.limit) {
      setErrors({ custom_rules: '自定义规则最多 50 条' })
      return
    }
    setForm(result.form)
    setErrors({})
  }

  function updateCustomRule(index: number, patch: Partial<WafCustomRuleForm>) {
    setForm((current) => (current ? updateWafCustomRule(current, index, patch) : current))
    setErrors({})
  }

  function removeCustomRule(index: number) {
    setForm((current) => (current ? removeWafCustomRule(current, index) : current))
    setErrors({})
  }

  function resetForm() {
    setForm(defaultWafSettings())
    setErrors({})
    setPreview(null)
    setWarnings([])
    setActionError(null)
    toast.success('表单已恢复默认值，保存后才生效')
  }

  /* ---------- 外壳状态 ---------- */

  if (!status) {
    if (statusQuery.error) {
      return (
        <Alert variant="destructive">
          <AlertCircleIcon />
          <AlertTitle>{errorMessage(statusQuery.error)}</AlertTitle>
          <AlertDescription>
            {errorHint(statusQuery.error) ? <span className="block">{errorHint(statusQuery.error)}</span> : null}
            <span className="block">读不到 WAF 状态时不能安全地展示或修改设置。</span>
          </AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => void statusQuery.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      )
    }
    return <LoadingCard />
  }

  if (status.nginx_adopted !== true) {
    return (
      <Card className="gap-0 py-0">
        <div className="p-4">
          <EmptyState
            icon={ShieldOffIcon}
            title={WAF_UNMANAGED_TITLE}
            body={WAF_UNMANAGED_BODY + ' ' + WAF_BOUNDARY_TEXT}
            action={
              <Button variant="outline" size="sm" onClick={() => navigate('/env')}>
                去环境页纳管 nginx
              </Button>
            }
          />
        </div>
      </Card>
    )
  }

  const statusRefreshFailed = statusQuery.error

  return (
    <div className="flex flex-col gap-3">
      {statusRefreshFailed ? (
        <Alert variant="warning">
          <AlertTitle>{'刷新 WAF 状态失败：' + errorMessage(statusRefreshFailed)}</AlertTitle>
          <AlertDescription>
            {errorHint(statusRefreshFailed) ? <span className="block">{errorHint(statusRefreshFailed)}</span> : null}
            <span className="block">页面保留上一次读到的数据。</span>
          </AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => void statusQuery.refetch()}>
              <RefreshCwIcon data-icon="inline-start" />
              重试
            </Button>
          </AlertAction>
        </Alert>
      ) : null}

      <SettingsErrorBanner text={status.settings_error} />

      <Tabs value={tab} onValueChange={(value) => selectTab(value as WafTabId)}>
        <TabsList
          aria-label="WAF 分区"
          className="w-full max-w-full justify-start overflow-x-auto [scrollbar-width:none] max-[959px]:h-[40px] max-[959px]:min-h-[40px] max-[959px]:p-0"
        >
          {WAF_TABS.map((item) => (
            <TabsTrigger
              key={item.id}
              value={item.id}
              className="flex-none whitespace-nowrap max-[959px]:h-[40px]"
            >
              {item.label}
            </TabsTrigger>
          ))}
        </TabsList>
      </Tabs>

      <ActionErrorBanner error={actionError} onDismiss={() => setActionError(null)} />

      <div role="tabpanel" aria-label="总览" hidden={tab !== 'overview'}>
        <WafOverview
          status={status}
          statsQuery={statsQuery}
          busy={busy}
          previewBusy={busy !== null}
          onEnable={() => void enable()}
          onDisable={() => void disable()}
          onApply={() => void applyConfig()}
          onRefreshStats={() => void statsQuery.refetch()}
          onBan={banIp}
          onUnban={unbanIp}
          onGoSsh={() => navigate('/security/ssh')}
          onManageBans={() => selectTab('ip')}
        />
      </div>

      <div role="tabpanel" aria-label="防护设置" hidden={tab !== 'settings'}>
        {visited.settings ? (
          <WafSettingsTab
            form={form}
            errors={errors}
            busy={busy}
            preview={preview}
            status={status}
            warnings={warnings}
            onEnable={() => void enable()}
            onDisable={() => void disable()}
            onPatch={patchForm}
            onAddCustom={addCustomRule}
            onUpdateCustom={updateCustomRule}
            onRemoveCustom={removeCustomRule}
            onSave={(apply) => void save(apply)}
            onReset={resetForm}
          />
        ) : null}
      </div>

      <div role="tabpanel" aria-label="IP 黑白名单" hidden={tab !== 'ip'}>
        {visited.ip ? (
          <WafIpTab
            form={form}
            errors={errors}
            busy={busy}
            status={status}
            onPatch={patchForm}
            onSave={(apply) => void save(apply)}
            onBan={banIp}
            onUnban={unbanIp}
            onGoSsh={() => navigate('/security/ssh')}
          />
        ) : null}
      </div>

      <div role="tabpanel" aria-label="拦截日志" hidden={tab !== 'logs'}>
        {visited.logs ? (
          <WafLogsTab
            status={status}
            settings={status.settings}
            active={active && tab === 'logs'}
            busy={busy}
            onBan={banIp}
          />
        ) : null}
      </div>

      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
      {confirmDialog}
    </div>
  )
}