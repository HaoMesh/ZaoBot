/* 安装对话框：字段全部由 manifest 生成（F-14 / ADR-025 §1.6）。
 *
 * 流程固定为「填写 → 预演（app_deploy dry_run）→ 确认执行」：
 * - 预演文本与计划都来自后端；口令值在预演里被脱敏，页面不自行展示。
 * - 端口字段输入停顿 400ms 或失焦时调用 GET /api/ports/check?port=N；
 *   占用时显示端口与监听地址并禁用提交。`in_use:null`（ss 不可用）与请求失败
 *   降级为「以后端为准」，不阻断。旧请求的响应不能覆盖新输入（序号 + 值双重校验）。
 * - 失败停在对话框：显示失败步骤与「打开报告」，可以改完再试或取消。 */

import { useEffect, useRef, useState } from 'react'
import { EyeIcon, EyeOffIcon, SettingsIcon, WandSparklesIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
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
import {
  Field,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { StatusLamp } from '@/components/status-lamp'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import {
  CATEGORY_LABELS,
  IMAGE_MIRRORS,
  IMAGE_MIRROR_HELP,
  KIND_LABELS,
  SOURCE_LABELS,
  appDeployParams,
  appIcon,
  appInstallSummary,
  defaultParamValues,
  generatePassword,
  generatedPasswordLength,
  instanceNameError,
  normalizeImageMirror,
  portCheckOutcome,
  previewOf,
  validateAppParams,
  validateImageMirror,
  validateParam,
  type AppCatalogItem,
  type AppInstance,
  type AppManifest,
  type AppParam,
  type PortCheckResponse,
  type PortCheckStatus,
} from '@/lib/apps'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { cn } from '@/lib/utils'
import { AppConfigDialog } from './app-config-dialog'

/** 输入停顿多久触发端口预检；失焦立即触发。 */
const PORT_DEBOUNCE_MS = 400

/** 合并布局左侧参数说明：只给类型提示，不展示任何值。 */
const PARAM_KIND_LABELS: Record<AppParam['type'], string> = {
  port: '端口',
  text: '文本',
  password: '口令',
  select: '选项',
  number: '数字',
  bool: '开关',
}

interface PortProbe {
  status: 'checking' | PortCheckStatus
  message: string
  port: number
}

export interface AppInstallDialogProps {
  open: boolean
  manifest: AppManifest
  /** deploy 首次安装；redeploy 保留命名卷、备份旧 compose/.env。 */
  mode?: 'deploy' | 'redeploy'
  /** redeploy 时实例名固定，不允许改（改名字等于换一个实例）。 */
  fixedInstance?: string
  /** 已装实例存在时的建议实例名（避免「再装一个」留空撞已有目录）。 */
  defaultInstance?: string
  /** 重新部署 / 设置：非敏感参数的当前值；口令字段始终从空开始。 */
  initialValues?: Record<string, string>
  /** 重新部署 / 设置：当前镜像加速前缀。 */
  initialMirror?: string
  /** 覆盖标题，例如「应用设置」。 */
  title?: string
  /** 重新部署 / 设置：口令留空表示沿用现有 .env。 */
  keepSecrets?: boolean
  /** 设置页的额外提示（例如实例目录或 .env 缺失）。 */
  notice?: string
  /** 应用商店的合并布局：传入 catalog 条目后左侧显示概览，右侧是安装设置。 */
  overview?: AppCatalogItem
  /** 应用商店合并布局：该应用的全部实例（安装后「配置」页签使用）。 */
  instances?: AppInstance[]
  /** 只渲染表单内容，不再包一层 Dialog（供应用设置的嵌入页签复用）。 */
  embedded?: boolean
  /** 已安装实例存在时，合并布局底部提供「管理实例」。 */
  onManage?: () => void
  onOpenChange: (open: boolean) => void
  onInstalled: () => void
  onShowReport: (run: RunRecord) => void
  /** 端口预检：GET /api/ports/check?port=N；异常由对话框降级处理。 */
  portCheck: (port: number) => Promise<PortCheckResponse>
}

function mirrorPresetOf(prefix: string | null | undefined): string {
  const text = normalizeImageMirror(prefix)
  return IMAGE_MIRRORS.find((item) => item.prefix === text)?.id ?? 'custom'
}

export function AppInstallDialog({
  open,
  manifest,
  mode = 'deploy',
  fixedInstance,
  defaultInstance,
  initialValues,
  initialMirror,
  title,
  keepSecrets = false,
  notice,
  overview,
  instances,
  embedded = false,
  onManage,
  onOpenChange,
  onInstalled,
  onShowReport,
  portCheck,
}: AppInstallDialogProps) {
  const { runs } = useServices()
  const [values, setValues] = useState<Record<string, string>>(() => defaultParamValues(manifest))
  const [instance, setInstance] = useState(fixedInstance ?? defaultInstance ?? '')
  const [mirror, setMirror] = useState(() => normalizeImageMirror(initialMirror))
  const [mirrorPreset, setMirrorPreset] = useState(() => mirrorPresetOf(initialMirror))
  const [errors, setErrors] = useState<Record<string, string>>({})
  const [portChecks, setPortChecks] = useState<Record<string, PortProbe>>({})
  const [visible, setVisible] = useState<Record<string, boolean>>({})
  const [stage, setStage] = useState<'form' | 'preview'>('form')
  const [dryRun, setDryRun] = useState<RunRecord | null>(null)
  const [failure, setFailure] = useState<{ run: RunRecord | null; text: string } | null>(null)
  const [busy, setBusy] = useState<'dry' | 'run' | null>(null)
  const [tab, setTab] = useState<'detail' | 'install'>('detail')
  /** 配置页签里点了「安装新实例」：同一个页签内切回安装表单。 */
  const [adding, setAdding] = useState(false)
  const [selectedInstance, setSelectedInstance] = useState('')
  const [configNonce, setConfigNonce] = useState(0)

  const installedList = instances ?? overview?.installed_instances ?? []
  const hasInstances = installedList.length > 0
  /** 第二个页签：未安装时是安装表单；已安装时默认是配置，点「安装新实例」才切回表单。 */
  const showInstallForm = !hasInstances || adding
  const instanceIds = installedList.map((item) => item.id).join(',')

  /** 输入的最新值。端口请求返回时用它复核，防止旧响应写回。 */
  const valuesRef = useRef<Record<string, string>>(values)
  const timersRef = useRef<Record<string, number>>({})
  const seqRef = useRef<Record<string, number>>({})

  function clearPortTimers() {
    for (const key of Object.keys(timersRef.current)) window.clearTimeout(timersRef.current[key])
    timersRef.current = {}
  }

  function bumpSeq(key: string): number {
    const next = (seqRef.current[key] ?? 0) + 1
    seqRef.current[key] = next
    return next
  }

  function dropProbe(key: string) {
    setPortChecks((current) => {
      if (!current[key]) return current
      const next = { ...current }
      delete next[key]
      return next
    })
  }

  /** 输入变了：取消停顿计时并让在途响应作废。 */
  function cancelPortCheck(key: string) {
    const timer = timersRef.current[key]
    if (timer !== undefined) {
      window.clearTimeout(timer)
      delete timersRef.current[key]
    }
    bumpSeq(key)
    dropProbe(key)
  }

  function resetPortRuntime() {
    clearPortTimers()
    seqRef.current = {}
    setPortChecks({})
  }

  useEffect(() => {
    if (!open) return
    const initial = { ...defaultParamValues(manifest), ...(initialValues ?? {}) }
    for (const param of manifest.params) {
      if (param.type === 'password') initial[param.key] = ''
    }
    valuesRef.current = initial
    resetPortRuntime()
    setValues(initial)
    setInstance(fixedInstance ?? defaultInstance ?? '')
    const nextMirror = normalizeImageMirror(initialMirror)
    setMirror(nextMirror)
    setMirrorPreset(mirrorPresetOf(nextMirror))
    setErrors({})
    setVisible({})
    setStage('form')
    setDryRun(null)
    setFailure(null)
    setBusy(null)
    // 打开那一刻初始化；manifest / 模式变化（点另一张卡或另一行）也重新生成表单。
  }, [open, manifest, fixedInstance, defaultInstance, initialValues, initialMirror])

  // 每次打开都从「详情」开始；不自动跳到安装 / 配置。
  useEffect(() => {
    if (!open) return
    setTab('detail')
    setAdding(false)
    setConfigNonce(0)
  }, [open, manifest.id])

  // 实例列表变化时保持选中项有效（默认第一个实例）。
  useEffect(() => {
    if (!open) return
    setSelectedInstance((current) => {
      if (current && installedList.some((item) => item.id === current)) return current
      return installedList[0]?.id ?? ''
    })
    // 用 id 串做依赖，避免父组件每次渲染的新数组触发重置。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, instanceIds])

  useEffect(() => () => {
    clearPortTimers()
    seqRef.current = {}
  }, [])

  function update(param: AppParam, value: string) {
    valuesRef.current = { ...valuesRef.current, [param.key]: value }
    setValues(valuesRef.current)
    setErrors((current) => {
      if (!current[param.key]) return current
      const next = { ...current }
      delete next[param.key]
      return next
    })
    cancelPortCheck(param.key)
    if (param.type === 'port' && !validateParam(param, value).error) {
      timersRef.current[param.key] = window.setTimeout(() => {
        delete timersRef.current[param.key]
        startPortCheck(param)
      }, PORT_DEBOUNCE_MS)
    }
  }

  /** 失焦或停顿 400ms 后真正请求 /api/ports/check。 */
  function startPortCheck(param: AppParam) {
    const key = param.key
    const result = validateParam(param, valuesRef.current[key] ?? '')
    if (result.error) {
      setErrors((current) => ({ ...current, [key]: result.error as string }))
      cancelPortCheck(key)
      return
    }
    const pending = timersRef.current[key]
    if (pending !== undefined) {
      window.clearTimeout(pending)
      delete timersRef.current[key]
    }
    const token = bumpSeq(key)
    const port = Number(result.value)
    setErrors((current) => {
      if (!current[key]) return current
      const next = { ...current }
      delete next[key]
      return next
    })
    setPortChecks((current) => ({
      ...current,
      [key]: { status: 'checking', message: `正在预检端口 ${port}…`, port },
    }))
    void portCheck(port)
      .then((data) => {
        // 序号必须仍是本次请求，且当前输入仍是同一个端口；否则旧响应丢弃。
        if (seqRef.current[key] !== token) return
        const latest = validateParam(param, valuesRef.current[key] ?? '')
        if (latest.error || Number(latest.value) !== port) return
        const outcome = portCheckOutcome(data)
        setPortChecks((current) => ({
          ...current,
          [key]: { status: outcome.status, message: outcome.message, port },
        }))
      })
      .catch(() => {
        if (seqRef.current[key] !== token) return
        const latest = validateParam(param, valuesRef.current[key] ?? '')
        if (latest.error || Number(latest.value) !== port) return
        setPortChecks((current) => ({
          ...current,
          [key]: { status: 'unknown', message: '端口预检失败；安装时以后端检查为准', port },
        }))
      })
  }

  /** 当前输入对应的占用提示；只有它非空时提交按钮禁用。 */
  function portBlockedMessage(): string | null {
    for (const param of manifest.params ?? []) {
      if (param.type !== 'port') continue
      const probe = portChecks[param.key]
      if (!probe || probe.status !== 'occupied') continue
      const latest = validateParam(param, valuesRef.current[param.key] ?? '')
      if (!latest.error && Number(latest.value) === probe.port) return probe.message
    }
    return null
  }

  function collect(): Record<string, string> | null {
    const checked = validateAppParams(manifest, valuesRef.current, { keepSecrets: keepSecrets && mode === 'redeploy' })
    const next = { ...checked.errors }
    const nameError = instanceNameError(instance)
    if (nameError) next.__instance = nameError
    const mirrorError = validateImageMirror(mirror)
    if (mirrorError) next.__mirror = mirrorError
    setErrors(next)
    return Object.keys(next).length === 0 ? checked.values : null
  }

  async function preview() {
    if (portBlockedMessage()) return
    const params = collect()
    if (!params) return
    setBusy('dry')
    setFailure(null)
    try {
      const run = await runs.execute('app_deploy', appDeployParams(manifest.id, instance, params, mode, mirror), { dry: true })
      if (!run || run.status !== 'dry_run') {
        setFailure({ run, text: failureText(run) })
        return
      }
      setDryRun(run)
      setStage('preview')
    } catch (error) {
      setFailure({ run: null, text: errorText(error) })
    } finally {
      setBusy(null)
    }
  }

  /** fromPreview=true 表示用户已经在预演页看过计划，直接执行；
   *  false 表示表单上直接点安装，后端仍自动做一次只读预检。 */
  async function install(fromPreview = false) {
    if (portBlockedMessage()) return
    const params = collect()
    if (!params) return
    setBusy('run')
    setFailure(null)
    try {
      const deployParams = appDeployParams(manifest.id, instance, params, mode, mirror)
      const result = fromPreview
        ? await runs.runDirect('app_deploy', deployParams)
        : await runs.dryThenRun('app_deploy', deployParams)
      if (!result.ok) {
        setFailure({ run: result.run, text: failureText(result.run) })
        return
      }
      toast.success(mode === 'deploy' ? `${manifest.name} 已部署` : `实例 ${instance || manifest.id} 已重新部署`)
      onInstalled()
      onOpenChange(false)
    } catch (error) {
      setFailure({ run: null, text: errorText(error) })
    } finally {
      setBusy(null)
    }
  }

  const previewData = previewOf(dryRun)
  const primaryBusy = busy !== null
  const blockedMessage = portBlockedMessage()
  const mirrorError = validateImageMirror(mirror)
  const panelMinOk = overview ? overview.availability.zaobot_min_ok : true
  const submitBlocked = blockedMessage !== null || mirrorError !== null || !panelMinOk
  const submitTitle = blockedMessage
    ? `${blockedMessage}；请先换端口`
    : mirrorError ?? (panelMinOk ? undefined : '面板版本过低，无法安装该应用')
  const overviewSummary = appInstallSummary(installedList)
  const OverviewIcon = appIcon(overview?.app.icon)
  const overviewPorts = overview && overview.availability.default_ports.length
    ? overview.availability.default_ports.join('、')
    : manifest.ports.length
      ? manifest.ports.join('、')
      : '无'
  const conflicts = overview?.availability.port_conflicts ?? []

  function renderParam(param: AppParam) {
    const id = `app-param-${manifest.id}-${param.key.toLowerCase()}`
    const value = values[param.key] ?? ''
    const error = errors[param.key]
    const probe = portChecks[param.key]
    const fieldInvalid = Boolean(error) || (param.type === 'port' && probe?.status === 'occupied')

    if (param.type === 'bool') {
      const checked = value !== 'false'
      return (
        <Field key={param.key} data-invalid={error ? true : undefined}>
          <Field orientation="horizontal">
            <Checkbox
              id={id}
              checked={checked}
              disabled={primaryBusy || stage === 'preview'}
              onCheckedChange={(next) => update(param, next === true ? 'true' : 'false')}
            />
            <FieldLabel htmlFor={id} className="font-normal">
              {param.label}
            </FieldLabel>
          </Field>
          {param.help ? <FieldDescription>{param.help}</FieldDescription> : null}
          {error ? <FieldError>{error}</FieldError> : null}
        </Field>
      )
    }

    if (param.type === 'select') {
      return (
        <Field key={param.key} data-invalid={error ? true : undefined}>
          <FieldLabel htmlFor={id}>
            {param.label}
            {param.required ? <span className="text-danger" aria-hidden="true">*</span> : null}
          </FieldLabel>
          <NativeSelect
            id={id}
            className="w-full max-[959px]:h-10"
            value={value}
            aria-invalid={error ? true : undefined}
            disabled={primaryBusy || stage === 'preview'}
            onChange={(event) => update(param, event.target.value)}
          >
            <option value="">请选择</option>
            {param.values.map((option) => (
              <option key={option} value={option}>{option}</option>
            ))}
          </NativeSelect>
          {param.help ? <FieldDescription>{param.help}</FieldDescription> : null}
          {error ? <FieldError>{error}</FieldError> : null}
        </Field>
      )
    }

    return (
      <Field key={param.key} data-invalid={fieldInvalid ? true : undefined}>
        <FieldLabel htmlFor={id}>
          {param.label}
          {param.required ? <span className="text-danger" aria-hidden="true">*</span> : null}
        </FieldLabel>
        {param.type === 'password' ? (
          <div className="flex items-center gap-2">
            <Input
              id={id}
              className="mono flex-1"
              type={visible[param.key] ? 'text' : 'password'}
              autoComplete="new-password"
              spellCheck={false}
              value={value}
              disabled={primaryBusy || stage === 'preview'}
              aria-invalid={error ? true : undefined}
              onChange={(event) => update(param, event.target.value)}
            />
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={primaryBusy || stage === 'preview'}
              onClick={() => update(param, generatePassword(generatedPasswordLength(param)))}
            >
              <WandSparklesIcon data-icon="inline-start" />
              生成
            </Button>
            <Button
              type="button"
              size="icon-sm"
              variant="outline"
              aria-label={visible[param.key] ? '隐藏口令' : '显示口令'}
              aria-pressed={Boolean(visible[param.key])}
              disabled={primaryBusy || stage === 'preview'}
              onClick={() => setVisible((current) => ({ ...current, [param.key]: !current[param.key] }))}
            >
              {visible[param.key] ? <EyeOffIcon /> : <EyeIcon />}
            </Button>
          </div>
        ) : (
          <Input
            id={id}
            className={cn(param.type === 'port' && 'mono')}
            type="text"
            inputMode={param.type === 'port' || param.type === 'number' ? 'numeric' : undefined}
            autoComplete="off"
            spellCheck={false}
            value={value}
            disabled={primaryBusy || stage === 'preview'}
            aria-invalid={fieldInvalid ? true : undefined}
            onChange={(event) => update(param, event.target.value)}
            onBlur={param.type === 'port' ? () => startPortCheck(param) : undefined}
          />
        )}
        {param.help ? <FieldDescription>{param.help}</FieldDescription> : null}
        {param.type === 'port' && probe ? (
          <p
            className={cn(
              'break-words text-xs',
              probe.status === 'occupied'
                ? 'font-medium text-danger'
                : probe.status === 'unknown'
                  ? 'text-warn'
                  : 'text-ink-3',
            )}
            data-port-check={probe.status}
            aria-live="polite"
          >
            {probe.message}
          </p>
        ) : null}
        {param.type === 'password' ? (
          <FieldDescription>
            口令不会出现在预演、报告与审计里；执行时写入实例目录的 .env（0600）。
            {keepSecrets && mode === 'redeploy' ? '留空保持当前口令。' : ''}
          </FieldDescription>
        ) : null}
        {error ? <FieldError>{error}</FieldError> : null}
      </Field>
    )
  }

  const previewPanel = (
    <div className="flex flex-col gap-3">
      <div className="flex items-center gap-2 text-sm">
        <StatusLamp tone="pending" label="预演通过，尚未执行" />
      </div>
      <p className="text-sm text-ink-2">{previewData.summary || '后端没有返回预演摘要。'}</p>
      {previewData.plan.length ? (
        <div className="flex flex-col gap-1.5">
          <p className="text-xs font-medium text-ink-2">将执行的步骤</p>
          <ol className="mono flex max-h-[260px] flex-col gap-1 overflow-y-auto rounded-md border border-border bg-muted/40 p-2 text-xs">
            {previewData.plan.map((line, index) => (
              <li key={index} className="break-all">{line}</li>
            ))}
          </ol>
        </div>
      ) : null}
      <p className="text-xs text-ink-3">
        口令只写入实例目录的 .env（0600），不会进入预演、报告与审计。确认后开始拉取镜像并启动容器。
      </p>
    </div>
  )

  const formFields = (
    <>
      {notice ? (
        <Alert variant="warning">
          <AlertTitle>实例文件缺失</AlertTitle>
          <AlertDescription>{notice}</AlertDescription>
        </Alert>
      ) : null}
      {fixedInstance ? (
        <Field>
          <FieldLabel>实例名</FieldLabel>
          <p className="mono text-sm text-ink-2">{fixedInstance}</p>
          <FieldDescription>重新部署不允许改实例名；要换名字请先卸载后重新安装。</FieldDescription>
        </Field>
      ) : (
        <Field data-invalid={errors.__instance ? true : undefined}>
          <FieldLabel htmlFor={`app-instance-${manifest.id}`}>实例名（可选）</FieldLabel>
          <Input
            id={`app-instance-${manifest.id}`}
            className="mono"
            autoComplete="off"
            spellCheck={false}
            placeholder={manifest.id}
            value={instance}
            disabled={primaryBusy}
            aria-invalid={errors.__instance ? true : undefined}
            onChange={(event) => {
              setInstance(event.target.value)
              setErrors((current) => {
                if (!current.__instance) return current
                const next = { ...current }
                delete next.__instance
                return next
              })
            }}
          />
          <FieldDescription>
            留空 = <code className="mono">{manifest.id}</code>；只允许小写字母/数字/下划线/连字符，同时用作 compose 项目名。
          </FieldDescription>
          {errors.__instance ? <FieldError>{errors.__instance}</FieldError> : null}
        </Field>
      )}
      <Field data-invalid={errors.__mirror || mirrorError ? true : undefined}>
        <FieldLabel htmlFor={`app-mirror-${manifest.id}`}>镜像下载源</FieldLabel>
        <NativeSelect
          id={`app-mirror-${manifest.id}`}
          className="w-full max-[959px]:h-10"
          value={mirrorPreset}
          disabled={primaryBusy}
          onChange={(event) => {
            const id = event.target.value
            setMirrorPreset(id)
            setErrors((current) => {
              if (!current.__mirror) return current
              const next = { ...current }
              delete next.__mirror
              return next
            })
            const preset = IMAGE_MIRRORS.find((item) => item.id === id)
            if (preset) setMirror(preset.prefix)
          }}
        >
          {IMAGE_MIRRORS.map((preset) => (
            <option key={preset.id} value={preset.id}>{preset.label}</option>
          ))}
          <option value="custom">自定义前缀…</option>
        </NativeSelect>
        {mirrorPreset === 'custom' ? (
          <Input
            className="mono"
            autoComplete="off"
            spellCheck={false}
            aria-label="自定义镜像前缀"
            placeholder="例如 docker.m.daocloud.io"
            value={mirror}
            disabled={primaryBusy}
            aria-invalid={Boolean(errors.__mirror ?? mirrorError)}
            onChange={(event) => {
              setMirror(event.target.value)
              setErrors((current) => {
                if (!current.__mirror) return current
                const next = { ...current }
                delete next.__mirror
                return next
              })
            }}
          />
        ) : null}
        <FieldDescription>
          {IMAGE_MIRRORS.find((item) => item.id === mirrorPreset)?.note ?? ''} {IMAGE_MIRROR_HELP}
        </FieldDescription>
        {errors.__mirror ?? mirrorError ? <FieldError>{errors.__mirror ?? mirrorError}</FieldError> : null}
      </Field>
      {manifest.params.map(renderParam)}
      {!overview && manifest.notes ? (
        <Alert>
          <AlertTitle>安装后</AlertTitle>
          <AlertDescription>{manifest.notes}</AlertDescription>
        </Alert>
      ) : null}
    </>
  )

  const manageButton = overview && overviewSummary.installed > 0 && onManage ? (
    <Button
      variant="outline"
      disabled={primaryBusy}
      onClick={() => {
        onOpenChange(false)
        onManage()
      }}
    >
      <SettingsIcon data-icon="inline-start" />
      管理实例
    </Button>
  ) : null

  const cancelButton = (
    <Button variant="outline" disabled={primaryBusy} onClick={() => onOpenChange(false)}>取消</Button>
  )
  const previewButton = (
    <Button
      variant="ghost"
      disabled={primaryBusy || submitBlocked}
      title="只生成计划，不执行任何命令"
      onClick={() => void preview()}
    >
      {busy === 'dry' ? '生成中…' : '查看预演'}
    </Button>
  )
  const installButton = (
    <Button
      disabled={primaryBusy || submitBlocked}
      title={submitTitle}
      onClick={() => void install()}
    >
      {busy === 'run' ? '执行中…' : mode === 'deploy' ? '安装' : '重新部署'}
    </Button>
  )
  const backButton = (
    <Button
      variant="outline"
      disabled={primaryBusy}
      onClick={() => {
        setStage('form')
        setDryRun(null)
        setFailure(null)
      }}
    >
      返回修改
    </Button>
  )
  const confirmButton = (
    <Button
      variant="danger"
      disabled={primaryBusy || submitBlocked}
      title={submitTitle}
      onClick={() => void install(true)}
    >
      {busy === 'run' ? '执行中…' : mode === 'deploy' ? '确认安装' : '确认重新部署'}
    </Button>
  )
  const closeButton = (
    <Button variant="outline" disabled={primaryBusy} onClick={() => onOpenChange(false)}>关闭</Button>
  )
  const detailActionButton = (
    <Button
      onClick={() => {
        setTab('install')
        setAdding(false)
      }}
    >
      {hasInstances ? '去配置' : '去安装'}
    </Button>
  )
  const backToDetailButton = (
    <Button
      variant="ghost"
      disabled={primaryBusy}
      onClick={() => {
        setTab('detail')
        setStage('form')
        setDryRun(null)
        setFailure(null)
      }}
    >
      返回详情
    </Button>
  )
  const backToConfigButton = hasInstances ? (
    <Button variant="ghost" disabled={primaryBusy} onClick={() => setAdding(false)}>返回配置</Button>
  ) : null

  const failureAlert = failure ? (
    <Alert variant="destructive">
      <AlertTitle>{mode === 'deploy' ? '安装失败' : '重新部署失败'}，改动请查看报告</AlertTitle>
      <AlertDescription>{failure.text}</AlertDescription>
      <AlertAction>
        <Button
          size="xs"
          variant="outline"
          onClick={() => {
            if (failure.run) onShowReport(failure.run)
          }}
          disabled={!failure.run}
        >
          打开报告
        </Button>
      </AlertAction>
    </Alert>
  ) : null

  const blockedNote = stage === 'form' && blockedMessage ? (
    <p className="break-words text-xs font-medium text-danger" role="alert">
      {blockedMessage}；换一个端口后才能预演安装。
    </p>
  ) : null

  if (embedded) {
    return (
      <div className="flex min-w-0 flex-col gap-4">
        {stage === 'form' ? <FieldGroup>{formFields}</FieldGroup> : previewPanel}
        {failureAlert}
        {blockedNote}
        <DialogFooter className="mx-0 mb-0 rounded-lg border-t px-0">
          {stage === 'form' ? (
            <>
              {cancelButton}
              {previewButton}
              {installButton}
            </>
          ) : (
            <>
              {backButton}
              {confirmButton}
            </>
          )}
        </DialogFooter>
      </div>
    )
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (!value && !primaryBusy) onOpenChange(false)
      }}
    >
      <DialogContent
        className={overview ? 'max-h-[90vh] overflow-y-auto sm:max-w-4xl' : 'max-h-[88vh] overflow-y-auto sm:max-w-2xl'}
        showCloseButton={Boolean(overview)}
      >
        <DialogHeader>
          <DialogTitle className="flex flex-wrap items-center gap-2">
            {overview ? (
              <span className="grid size-11 place-items-center rounded-xl bg-primary/10 text-primary" aria-hidden="true">
                <OverviewIcon className="size-5" />
              </span>
            ) : null}
            {title ?? (mode === 'deploy' ? '安装' : '重新部署')} {manifest.name}
            <Badge variant="outline" className="mono">v{manifest.version}</Badge>
            {overview ? <Badge variant="neutral">{KIND_LABELS[manifest.kind] ?? manifest.kind}</Badge> : null}
            <Badge variant="neutral">{CATEGORY_LABELS[manifest.category] ?? manifest.category}</Badge>
          </DialogTitle>
          <DialogDescription className={overview ? 'sr-only' : undefined}>
            {overview
              ? '查看应用详情，并在同一对话框内安装或调整配置。'
              : mode === 'deploy'
                ? manifest.description
                : keepSecrets
                  ? `实例 ${fixedInstance || manifest.id}：保留命名卷，旧 compose/.env 备份为 .prev。口令留空表示沿用现有口令。`
                  : `实例 ${fixedInstance || manifest.id}：保留命名卷，旧 compose/.env 备份为 .prev。面板不会读取已存口令，参数需要重新填写。`}
          </DialogDescription>
        </DialogHeader>

        {overview ? (
          <Tabs
            value={tab}
            onValueChange={(value) => {
              setTab(value as 'detail' | 'install')
              if (value === 'install') setAdding(false)
            }}
            className="min-w-0"
          >
            <TabsList className="grid w-full grid-cols-2 sm:w-auto sm:inline-flex">
              <TabsTrigger value="detail">详情</TabsTrigger>
              <TabsTrigger value="install">{hasInstances ? '配置' : '安装'}</TabsTrigger>
            </TabsList>
            <TabsContent value="detail" className="min-w-0">
              <div className="flex min-w-0 flex-col gap-4 rounded-xl border border-border bg-muted/20 p-4">
                <p className="text-sm text-ink-2">{manifest.description}</p>
              <div className="flex flex-col gap-2">
                <p className="text-xs font-medium tracking-wide text-ink-3">概览</p>
                <dl className="divide-y divide-border/60">
                  <div className="flex items-start justify-between gap-3 py-2 text-sm">
                    <dt className="shrink-0 text-ink-3">类型</dt>
                    <dd className="min-w-0 text-right">
                      <Badge variant="neutral">{KIND_LABELS[manifest.kind] ?? manifest.kind}</Badge>
                    </dd>
                  </div>
                  <div className="flex items-start justify-between gap-3 py-2 text-sm">
                    <dt className="shrink-0 text-ink-3">来源</dt>
                    <dd className="flex min-w-0 flex-wrap items-center justify-end gap-1.5 text-right">
                      <Badge variant="outline">
                        {SOURCE_LABELS[manifest.source?.type] ?? manifest.source?.type ?? '未知'}
                      </Badge>
                      {manifest.source?.name ? (
                        <span className="break-all text-ink-2">{manifest.source.name}</span>
                      ) : null}
                    </dd>
                  </div>
                  <div className="flex items-start justify-between gap-3 py-2 text-sm">
                    <dt className="shrink-0 text-ink-3">默认端口</dt>
                    <dd className="mono min-w-0 text-right break-all">{overviewPorts}</dd>
                  </div>
                  <div className="flex items-start justify-between gap-3 py-2 text-sm">
                    <dt className="shrink-0 text-ink-3">数据卷</dt>
                    <dd className="mono min-w-0 text-right break-all">
                      {manifest.volumes.length ? manifest.volumes.join('、') : '无'}
                    </dd>
                  </div>
                  <div className="flex items-start justify-between gap-3 py-2 text-sm">
                    <dt className="shrink-0 text-ink-3">面板最低版本</dt>
                    <dd className="mono text-right">{manifest.zaobot_min}</dd>
                  </div>
                  <div className="flex items-start justify-between gap-3 py-2 text-sm">
                    <dt className="shrink-0 text-ink-3">状态</dt>
                    <dd className="text-right">
                      {overviewSummary.installed === 0 ? (
                        <StatusLamp tone="off" label="未安装" />
                      ) : (
                        <span className="flex flex-wrap items-center justify-end gap-2">
                          <StatusLamp tone="ok" label={`${overviewSummary.installed} 个实例`} />
                          <span className="text-xs text-ink-3">{overviewSummary.running} 个运行中</span>
                        </span>
                      )}
                    </dd>
                  </div>
                </dl>
              </div>

              {!panelMinOk ? (
                <Alert variant="warning">
                  <AlertTitle>面板版本过低</AlertTitle>
                  <AlertDescription>
                    该应用要求面板 {manifest.zaobot_min} 或更高；当前面板 {overview.availability.zaobot_version}。
                  </AlertDescription>
                </Alert>
              ) : null}

              {conflicts.length ? (
                <Alert variant="warning">
                  <AlertTitle>默认端口已被占用</AlertTitle>
                  <AlertDescription>
                    端口 {conflicts.join('、')} 已有人监听；安装时请改用其它端口，否则会被后端拒绝。
                  </AlertDescription>
                </Alert>
              ) : null}

              {manifest.params.length ? (
                <div className="flex flex-col gap-2">
                  <p className="text-xs font-medium tracking-wide text-ink-3">安装参数</p>
                  <ul className="divide-y divide-border/60">
                    {manifest.params.map((param) => (
                      <li key={param.key} className="flex items-start justify-between gap-3 py-2 text-sm">
                        <span className="min-w-0 break-words text-ink-3">{param.label}</span>
                        <span className="shrink-0 text-right text-ink-2">
                          {PARAM_KIND_LABELS[param.type] ?? param.type}
                          {param.required ? ' · 必填' : ''}
                        </span>
                      </li>
                    ))}
                  </ul>
                </div>
              ) : null}

              {manifest.notes ? (
                <div className="flex flex-col gap-2">
                  <p className="text-xs font-medium tracking-wide text-ink-3">安装后</p>
                  <Alert>
                    <AlertDescription>{manifest.notes}</AlertDescription>
                  </Alert>
                </div>
              ) : null}
              </div>
            </TabsContent>

            <TabsContent value="install" className="min-w-0">
              {showInstallForm ? (
                stage === 'form' ? (
                  <div className="flex min-w-0 flex-col gap-3 rounded-xl border border-border bg-card p-4">
                    <p className="text-xs font-medium tracking-wide text-ink-3">安装设置</p>
                    <FieldGroup>{formFields}</FieldGroup>
                  </div>
                ) : (
                  <div className="min-w-0 rounded-xl border border-border bg-card p-4">
                    {previewPanel}
                  </div>
                )
              ) : (
                <div className="flex min-w-0 flex-col gap-3 rounded-xl border border-border bg-card p-4">
                  <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
                    {installedList.length > 1 ? (
                      <Field className="min-w-0 flex-1">
                        <FieldLabel htmlFor={`app-config-instance-${manifest.id}`}>实例</FieldLabel>
                        <NativeSelect
                          id={`app-config-instance-${manifest.id}`}
                          className="w-full max-[959px]:h-10"
                          value={selectedInstance}
                          onChange={(event) => setSelectedInstance(event.target.value)}
                        >
                          {installedList.map((item) => (
                            <option key={item.id} value={item.id}>{item.id}</option>
                          ))}
                        </NativeSelect>
                      </Field>
                    ) : (
                      <p className="min-w-0 text-sm text-ink-2">
                        实例 <span className="mono break-all">{selectedInstance}</span>
                      </p>
                    )}
                    <div className="flex flex-wrap items-center gap-2 sm:ml-auto">
                      <Button
                        variant="outline"
                        size="sm"
                        disabled={primaryBusy}
                        onClick={() => setAdding(true)}
                      >
                        安装新实例
                      </Button>
                      {manageButton}
                    </div>
                  </div>
                  {selectedInstance ? (
                    <AppConfigDialog
                      key={`${selectedInstance}:${configNonce}`}
                      embedded
                      open
                      instance={selectedInstance}
                      onClose={() => setConfigNonce((value) => value + 1)}
                      onSaved={() => {
                        onInstalled()
                        setConfigNonce((value) => value + 1)
                      }}
                      onShowReport={onShowReport}
                      portCheck={portCheck}
                    />
                  ) : null}
                </div>
              )}
            </TabsContent>
          </Tabs>
        ) : stage === 'form' ? (
          <FieldGroup>{formFields}</FieldGroup>
        ) : (
          previewPanel
        )}

        {failureAlert}
        {blockedNote}

        <DialogFooter>
          {overview ? (
            tab === 'detail' ? (
              <>
                <div className="sm:mr-auto">{closeButton}</div>
                {detailActionButton}
              </>
            ) : showInstallForm ? (
              stage === 'form' ? (
                <>
                  <div className="flex flex-col-reverse gap-2 sm:mr-auto sm:flex-row">
                    {backToDetailButton}
                    {backToConfigButton}
                  </div>
                  <div className="flex flex-col-reverse gap-2 sm:flex-row">
                    {cancelButton}
                    {previewButton}
                    {installButton}
                  </div>
                </>
              ) : (
                <>
                  <div className="flex flex-col-reverse gap-2 sm:mr-auto sm:flex-row">
                    {backButton}
                    {backToDetailButton}
                  </div>
                  <div className="flex flex-col-reverse gap-2 sm:flex-row">
                    {confirmButton}
                  </div>
                </>
              )
            ) : (
              <div className="sm:mr-auto">{closeButton}</div>
            )
          ) : stage === 'form' ? (
            <>
              {cancelButton}
              {previewButton}
              {installButton}
            </>
          ) : (
            <>
              {backButton}
              {confirmButton}
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
