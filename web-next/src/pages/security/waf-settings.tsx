/* WAF 防护设置：全量表单（WafSettings 的镜像）+ 明显校验 + 全量 PUT +
 * 保存后的三份配置预览。
 *
 * 「启用 WAF」在这里只是表单里的 enabled 字段：保存只写设置；要真正生效，
 * 必须「保存并应用」或回总览点「应用配置」。这是 v1 的语义，避免在设置页
 * 误触 reload。 */

import { useId } from 'react'
import { Loader2Icon, PlusIcon, RotateCcwIcon, Trash2Icon } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Checkbox } from '@/components/ui/checkbox'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Field, FieldError, FieldGroup, FieldLabel, FieldLegend, FieldSet } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import { StatusLamp } from '@/components/status-lamp'
import {
  WAF_BLOCK_LOG_DEFAULT_BYTES,
  WAF_BLOCK_LOG_DEFAULT_KEEP,
  WAF_BLOCK_LOG_MAX_BYTES,
  WAF_BLOCK_LOG_MAX_KEEP,
  WAF_BLOCK_LOG_MIN_BYTES,
  WAF_BUILTIN_RULES,
  WAF_MAX_EXEMPTIONS,
  WAF_METHODS,
  addWafExemption,
  removeWafExemption,
  updateWafExemption,
  wafStatusDetail,
  wafStatusInfo,
  type WafCustomRuleForm,
  type WafForm,
  type WafPreview,
  type WafStatusResponse,
  type WafUriMatch,
} from '@/lib/waf'
import { CapabilityNote, LoadingCard } from '@/components/security/waf-common'

interface Props {
  form: WafForm | null
  errors: Record<string, string>
  busy: string | null
  preview: WafPreview | null
  status: WafStatusResponse
  /** 保存后后端返回的正则静态提示；只展示，不阻断保存。 */
  warnings: string[]
  onEnable: () => void
  onDisable: () => void
  onPatch: (updater: (form: WafForm) => WafForm) => void
  onAddCustom: () => void
  onUpdateCustom: (index: number, patch: Partial<WafCustomRuleForm>) => void
  onRemoveCustom: (index: number) => void
  onSave: (apply: boolean) => void
  onReset: () => void
}

function ToggleRow({
  id,
  label,
  checked,
  disabled,
  onChange,
  hint,
}: {
  id?: string
  label: string
  checked: boolean
  disabled: boolean
  onChange: (checked: boolean) => void
  hint?: string
}) {
  return (
    <div className="flex flex-wrap items-center gap-2">
      <Switch id={id} aria-label={label} checked={checked} disabled={disabled} onCheckedChange={onChange} />
      <span className="text-sm">{label}</span>
      {hint ? <span className="text-xs text-ink-3">{hint}</span> : null}
    </div>
  )
}

function PreviewPanel({ preview }: { preview: WafPreview | null }) {
  if (!preview) return null
  const files: Array<[string, string | null | undefined]> = [
    ['http.conf', preview.http],
    ['server.conf', preview.server],
    ['ip-lists.conf', preview.ip_lists],
  ]
  return (
    <Collapsible className="rounded-lg border bg-card">
      <CollapsibleTrigger className="flex w-full cursor-pointer items-center px-4 py-3 text-left text-sm font-medium select-none">
        预览生成的三份配置（未应用）
      </CollapsibleTrigger>
      <CollapsibleContent forceMount>
        <div className="flex flex-col gap-3 border-t p-4">
          {files.map(([name, text]) => (
            <div key={name} className="flex flex-col gap-1">
              <h3 className="mono text-xs font-medium text-ink-2">{name}</h3>
              <pre className="mono max-h-[280px] overflow-auto rounded-md bg-muted p-2 text-xs whitespace-pre-wrap break-all">
                {text == null ? '' : text}
              </pre>
            </div>
          ))}
        </div>
      </CollapsibleContent>
    </Collapsible>
  )
}

function CustomRules({
  form,
  errors,
  busy,
  warnings,
  onAdd,
  onUpdate,
  onRemove,
}: {
  form: WafForm
  errors: Record<string, string>
  busy: boolean
  warnings: string[]
  onAdd: () => void
  onUpdate: (index: number, patch: Partial<WafCustomRuleForm>) => void
  onRemove: (index: number) => void
}) {
  const rows = form.custom_rules
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>
          自定义规则 <span className="text-xs font-normal text-ink-3">{rows.length} / 50</span>
        </CardTitle>
        <CardAction>
          <Button size="sm" variant="outline" disabled={busy || rows.length >= 50} onClick={onAdd}>
            <PlusIcon data-icon="inline-start" />
            添加规则
          </Button>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-2 p-4">
        {errors.custom_rules ? <p role="alert" className="text-sm text-danger">{errors.custom_rules}</p> : null}
        {warnings.length > 0 ? (
          <div role="status" className="rounded-md border bg-muted/30 p-2.5 text-xs">
            <p className="font-medium">正则提示（静态分析，仅供参考，不阻断保存）</p>
            <ul className="mt-1 list-disc pl-4 text-ink-2">
              {warnings.map((warning) => (
                <li key={warning}>{warning}</li>
              ))}
            </ul>
            <p className="mt-1 text-ink-3">启发式判断可能误报或漏报，请在测试环境用小样本验证。</p>
          </div>
        ) : null}
        {rows.length === 0 ? (
          <p className="text-sm text-ink-3">还没有自定义规则。最多 50 条。</p>
        ) : (
          rows.map((rule, index) => (
            <div key={rule.id || index} className="flex flex-col gap-2 rounded-md border p-2.5">
              <div className="grid gap-2 md:grid-cols-[1fr_160px_1.4fr_auto] md:items-end">
                <Field>
                  <FieldLabel htmlFor={'waf-custom-name-' + index}>名称</FieldLabel>
                  <Input
                    id={'waf-custom-name-' + index}
                    name={'waf-custom-name-' + index}
                    value={rule.name}
                    placeholder="例如：后台扫描"
                    disabled={busy}
                    onChange={(event) => onUpdate(index, { name: event.target.value })}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor={'waf-custom-target-' + index}>目标</FieldLabel>
                  <NativeSelect
                    id={'waf-custom-target-' + index}
                    name={'waf-custom-target-' + index}
                    className="w-full max-[959px]:h-10"
                    value={rule.target}
                    disabled={busy}
                    onChange={(event) => onUpdate(index, { target: event.target.value === 'uri' ? 'uri' : 'args' })}
                  >
                    <option value="args">args（查询串）</option>
                    <option value="uri">uri（路径）</option>
                  </NativeSelect>
                </Field>
                <Field data-invalid={errors['custom_rules.' + index + '.pattern'] ? true : undefined}>
                  <FieldLabel htmlFor={'waf-custom-pattern-' + index}>模式</FieldLabel>
                  <Input
                    id={'waf-custom-pattern-' + index}
                    name={'waf-custom-pattern-' + index}
                    className="mono"
                    value={rule.pattern}
                    placeholder="nginx map 正则"
                    disabled={busy}
                    aria-invalid={Boolean(errors['custom_rules.' + index + '.pattern'])}
                    onChange={(event) => onUpdate(index, { pattern: event.target.value })}
                  />
                  {errors['custom_rules.' + index + '.pattern'] ? (
                    <FieldError>{errors['custom_rules.' + index + '.pattern']}</FieldError>
                  ) : null}
                </Field>
                <div className="flex items-center justify-end gap-2 pb-0.5">
                  <Switch
                    aria-label={'启用规则 ' + (index + 1)}
                    checked={rule.enabled !== false}
                    disabled={busy}
                    onCheckedChange={(checked) => onUpdate(index, { enabled: checked })}
                  />
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    disabled={busy}
                    aria-label={'删除自定义规则 ' + (index + 1)}
                    onClick={() => onRemove(index)}
                  >
                    <Trash2Icon data-icon="inline-start" />
                    删除
                  </Button>
                </div>
              </div>
            </div>
          ))
        )}
      </CardContent>
    </Card>
  )
}

function Exemptions({
  form,
  errors,
  busy,
  onPatch,
}: {
  form: WafForm
  errors: Record<string, string>
  busy: boolean
  onPatch: (updater: (form: WafForm) => WafForm) => void
}) {
  const rows = Array.isArray(form.exemptions) ? form.exemptions : []
  const atLimit = rows.length >= WAF_MAX_EXEMPTIONS
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>
          误报豁免 <span className="text-xs font-normal text-ink-3">{rows.length} / {WAF_MAX_EXEMPTIONS}</span>
        </CardTitle>
        <CardAction>
          <Button
            size="sm"
            variant="outline"
            disabled={busy || atLimit}
            onClick={() => onPatch((current) => addWafExemption(current))}
          >
            <PlusIcon data-icon="inline-start" />
            添加豁免
          </Button>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-2 p-4">
        <p className="text-xs text-ink-3">
          命中以下路径时，跳过方法白名单、UA、扩展名、敏感路径、查询串与 URI 签名检查；IP 黑白名单与限流仍然生效。路径按 <code className="mono">$uri</code> 匹配，不含查询串；只对你确认误报的路径使用。
        </p>
        {errors.exemptions ? <p role="alert" className="text-sm text-danger">{errors.exemptions}</p> : null}
        {rows.length === 0 ? (
          <p className="text-sm text-ink-3">还没有误报豁免。</p>
        ) : (
          rows.map((row, index) => {
            const hostError = errors['exemptions.' + index + '.host']
            const pathError = errors['exemptions.' + index + '.path']
            return (
              <div key={index} className="flex flex-col gap-2 rounded-md border p-2.5">
                <div className="grid gap-2 md:grid-cols-[1fr_1.4fr_160px_auto] md:items-end">
                  <Field data-invalid={hostError ? true : undefined}>
                    <FieldLabel htmlFor={'waf-exempt-host-' + index}>站点</FieldLabel>
                    <Input
                      id={'waf-exempt-host-' + index}
                      name={'waf-exempt-host-' + index}
                      value={row.host}
                      placeholder="留空 = 所有站点"
                      disabled={busy}
                      aria-invalid={Boolean(hostError)}
                      onChange={(event) => {
                        const value = event.target.value.toLowerCase()
                        onPatch((current) => updateWafExemption(current, index, { host: value }))
                      }}
                    />
                    {hostError ? (
                      <FieldError>{hostError}</FieldError>
                    ) : (
                      <span className="text-xs text-ink-3">小写域名；留空表示所有站点</span>
                    )}
                  </Field>
                  <Field data-invalid={pathError ? true : undefined}>
                    <FieldLabel htmlFor={'waf-exempt-path-' + index}>路径</FieldLabel>
                    <Input
                      id={'waf-exempt-path-' + index}
                      name={'waf-exempt-path-' + index}
                      className="mono"
                      value={row.path}
                      placeholder="/api/webhook"
                      disabled={busy}
                      aria-invalid={Boolean(pathError)}
                      onChange={(event) => {
                        const value = event.target.value
                        onPatch((current) => updateWafExemption(current, index, { path: value }))
                      }}
                    />
                    {pathError ? <FieldError>{pathError}</FieldError> : null}
                  </Field>
                  <Field>
                    <FieldLabel htmlFor={'waf-exempt-kind-' + index}>匹配方式</FieldLabel>
                    <NativeSelect
                      id={'waf-exempt-kind-' + index}
                      name={'waf-exempt-kind-' + index}
                      className="w-full max-[959px]:h-10"
                      value={row.match_kind}
                      disabled={busy}
                      onChange={(event) => {
                        const kind: WafUriMatch = event.target.value === 'prefix' ? 'prefix' : 'exact'
                        onPatch((current) => updateWafExemption(current, index, { match_kind: kind }))
                      }}
                    >
                      <option value="exact">精确</option>
                      <option value="prefix">前缀</option>
                    </NativeSelect>
                    <span className="text-xs text-ink-3">前缀按字面匹配，不会自动补结尾 /。</span>
                  </Field>
                  <div className="flex items-center justify-end pb-0.5">
                    <Button
                      type="button"
                      size="icon-sm"
                      variant="ghost"
                      disabled={busy}
                      aria-label={'删除豁免 ' + (index + 1)}
                      onClick={() => onPatch((current) => removeWafExemption(current, index))}
                    >
                      <Trash2Icon />
                    </Button>
                  </div>
                </div>
              </div>
            )
          })
        )}
      </CardContent>
    </Card>
  )
}

export function WafSettingsTab({
  form,
  errors,
  busy,
  preview,
  status,
  warnings,
  onEnable,
  onDisable,
  onPatch,
  onAddCustom,
  onUpdateCustom,
  onRemoveCustom,
  onSave,
  onReset,
}: Props) {
  const prefix = useId()
  if (!form) return <LoadingCard title="正在读取 WAF 设置…" />
  const disabled = busy !== null
  const info = wafStatusInfo(status)
  const toggleBusy = busy === 'enable' || busy === 'disable'

  return (
    <div className="flex flex-col gap-4">
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>WAF 状态</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <ToggleRow
            label="启用 WAF"
            checked={form.enabled}
            disabled={disabled}
            onChange={(checked) => onPatch((current) => ({ ...current, enabled: checked }))}
          />
          <div className="flex flex-col gap-2 rounded-md border bg-muted/30 p-2.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <StatusLamp tone={info.lamp} label={'当前：' + info.label} />
              {status.enabled === true ? (
                <Button
                  variant="danger"
                  size="sm"
                  disabled={disabled && !toggleBusy}
                  onClick={onDisable}
                >
                  {busy === 'disable' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
                  {busy === 'disable' ? '停用中…' : '停用…'}
                </Button>
              ) : (
                <Button size="sm" disabled={disabled && !toggleBusy} onClick={onEnable}>
                  {busy === 'enable' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
                  {busy === 'enable' ? '启用中…' : '启用…'}
                </Button>
              )}
            </div>
            <p className="text-xs text-ink-3">{wafStatusDetail(status)}</p>
          </div>
          <CapabilityNote />
          <p className="text-xs text-ink-3">
            上面的开关是表单草稿，保存后才写入；启用 / 停用会立即用已存设置写入配置并 reload nginx。
          </p>
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>
            CC 防护 <span className="text-xs font-normal text-ink-3">按来源 IP</span>
          </CardTitle>
        </CardHeader>
        <CardContent className="p-4">
          <FieldGroup className="gap-4">
            <ToggleRow
              label="启用限流"
              checked={form.rate.enabled}
              disabled={disabled}
              onChange={(checked) => onPatch((current) => ({
                ...current,
                rate: { ...current.rate, enabled: checked },
              }))}
            />
            <div className="grid gap-3 sm:grid-cols-3">
              <Field data-invalid={errors['rate.rps'] ? true : undefined}>
                <FieldLabel htmlFor="waf-rps">速率 rps</FieldLabel>
                <Input
                  id="waf-rps"
                  name="waf-rps"
                  type="number"
                  min={1}
                  max={10000}
                  inputMode="numeric"
                  className="mono"
                  value={form.rate.rps}
                  disabled={disabled}
                  aria-invalid={Boolean(errors['rate.rps'])}
                  onChange={(event) => onPatch((current) => ({ ...current, rate: { ...current.rate, rps: event.target.value } }))}
                />
                {errors['rate.rps'] ? <FieldError>{errors['rate.rps']}</FieldError> : <span className="text-xs text-ink-3">1–10000，每秒请求数。</span>}
              </Field>
              <Field data-invalid={errors['rate.burst'] ? true : undefined}>
                <FieldLabel htmlFor="waf-burst">突发 burst</FieldLabel>
                <Input
                  id="waf-burst"
                  name="waf-burst"
                  type="number"
                  min={0}
                  max={10000}
                  inputMode="numeric"
                  className="mono"
                  value={form.rate.burst}
                  disabled={disabled}
                  aria-invalid={Boolean(errors['rate.burst'])}
                  onChange={(event) => onPatch((current) => ({ ...current, rate: { ...current.rate, burst: event.target.value } }))}
                />
                {errors['rate.burst'] ? <FieldError>{errors['rate.burst']}</FieldError> : <span className="text-xs text-ink-3">0–10000，允许的瞬时突发。</span>}
              </Field>
              <Field data-invalid={errors['rate.conn'] ? true : undefined}>
                <FieldLabel htmlFor="waf-conn">并发连接 conn</FieldLabel>
                <Input
                  id="waf-conn"
                  name="waf-conn"
                  type="number"
                  min={0}
                  max={1000}
                  inputMode="numeric"
                  className="mono"
                  value={form.rate.conn}
                  disabled={disabled}
                  aria-invalid={Boolean(errors['rate.conn'])}
                  onChange={(event) => onPatch((current) => ({ ...current, rate: { ...current.rate, conn: event.target.value } }))}
                />
                {errors['rate.conn'] ? <FieldError>{errors['rate.conn']}</FieldError> : <span className="text-xs text-ink-3">0–1000，单 IP 并发连接上限。</span>}
              </Field>
            </div>
          </FieldGroup>
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>允许的 HTTP 方法</CardTitle>
        </CardHeader>
        <CardContent className="p-4">
          <FieldSet className="gap-2">
            <FieldLegend variant="label" className="sr-only">允许的 HTTP 方法</FieldLegend>
            <div id={prefix + '-methods'} className="flex flex-wrap gap-x-5 gap-y-2">
              {WAF_METHODS.map((method) => (
                <div key={method} className="flex items-center gap-2">
                  <Checkbox
                    id={prefix + '-method-' + method}
                    checked={form.allow_methods.some((item) => item.toUpperCase() === method)}
                    disabled={disabled}
                    onCheckedChange={(checked) => onPatch((current) => {
                      const name = method
                      const currentList = current.allow_methods.slice()
                      const has = currentList.some((item) => item.toUpperCase() === name)
                      let next: string[]
                      if (checked && !has) next = currentList.concat(name)
                      else if (!checked && has) next = currentList.filter((item) => item.toUpperCase() !== name)
                      else next = currentList
                      return { ...current, allow_methods: next }
                    })}
                  />
                  <Label htmlFor={prefix + '-method-' + method}>{method}</Label>
                </div>
              ))}
            </div>
            {errors.allow_methods ? <p role="alert" className="text-sm text-danger">{errors.allow_methods}</p> : null}
          </FieldSet>
          <p className="mt-2 text-xs text-ink-3">不在列表里的方法会被直接拒绝（403）。</p>
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>User-Bot</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <ToggleRow
            label="拦截空 UA"
            checked={form.block_empty_ua}
            disabled={disabled}
            onChange={(checked) => onPatch((current) => ({ ...current, block_empty_ua: checked }))}
          />
          <Field data-invalid={errors.blocked_uas ? true : undefined}>
            <FieldLabel htmlFor="waf-blocked-uas">UA 黑名单</FieldLabel>
            <Textarea
              id="waf-blocked-uas"
              name="waf-blocked-uas"
              rows={4}
              className="mono"
              value={form.blocked_uas}
              placeholder="nikto"
              disabled={disabled}
              aria-invalid={Boolean(errors.blocked_uas)}
              onChange={(event) => onPatch((current) => ({ ...current, blocked_uas: event.target.value }))}
            />
            {errors.blocked_uas ? <FieldError>{errors.blocked_uas}</FieldError> : <span className="text-xs text-ink-3">一行一条 nginx 正则；区分大小写不敏感匹配。</span>}
          </Field>
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>路径与文件</CardTitle>
        </CardHeader>
        <CardContent className="grid gap-3 p-4 sm:grid-cols-2">
          <Field data-invalid={errors.sensitive_paths ? true : undefined}>
            <FieldLabel htmlFor="waf-sensitive-paths">敏感路径</FieldLabel>
            <Textarea
              id="waf-sensitive-paths"
              name="waf-sensitive-paths"
              rows={6}
              className="mono"
              value={form.sensitive_paths}
              disabled={disabled}
              aria-invalid={Boolean(errors.sensitive_paths)}
              onChange={(event) => onPatch((current) => ({ ...current, sensitive_paths: event.target.value }))}
            />
            {errors.sensitive_paths ? <FieldError>{errors.sensitive_paths}</FieldError> : <span className="text-xs text-ink-3">一行一条，按请求 URI 匹配；已解码的路径。</span>}
          </Field>
          <Field data-invalid={errors.blocked_exts ? true : undefined}>
            <FieldLabel htmlFor="waf-blocked-exts">危险扩展名</FieldLabel>
            <Textarea
              id="waf-blocked-exts"
              name="waf-blocked-exts"
              rows={6}
              className="mono"
              value={form.blocked_exts}
              disabled={disabled}
              aria-invalid={Boolean(errors.blocked_exts)}
              onChange={(event) => onPatch((current) => ({ ...current, blocked_exts: event.target.value }))}
            />
            {errors.blocked_exts ? <FieldError>{errors.blocked_exts}</FieldError> : <span className="text-xs text-ink-3">一行一个后缀，如 .bak；大小写不敏感。</span>}
          </Field>
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>
            签名规则 <Badge variant="neutral">六个内置规则</Badge>
          </CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2.5 p-4">
          {form.rules.map((rule) => {
            const builtin = WAF_BUILTIN_RULES.find((item) => item.id === rule.id)
            const label = rule.name || (builtin && builtin.name) || rule.id
            return (
              <div key={rule.id} className="flex flex-col gap-0.5">
                <ToggleRow
                  label={label}
                  checked={rule.enabled !== false}
                  disabled={disabled}
                  onChange={(checked) => onPatch((current) => ({
                    ...current,
                    rules: current.rules.map((item) => (item.id === rule.id ? { ...item, enabled: checked } : item)),
                  }))}
                />
                <p className="pl-12 text-xs text-ink-3">{builtin ? builtin.desc : '自定义内置规则。'}</p>
              </div>
            )
          })}
        </CardContent>
      </Card>

      <CustomRules
        form={form}
        errors={errors}
        busy={disabled}
        warnings={warnings}
        onAdd={onAddCustom}
        onUpdate={onUpdateCustom}
        onRemove={onRemoveCustom}
      />

      <Exemptions form={form} errors={errors} busy={disabled} onPatch={onPatch} />

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>请求限制</CardTitle>
        </CardHeader>
        <CardContent className="grid gap-3 p-4 sm:grid-cols-3">
          <Field data-invalid={errors['http.body_timeout'] ? true : undefined}>
            <FieldLabel htmlFor="waf-body-timeout">请求体超时（秒）</FieldLabel>
            <Input
              id="waf-body-timeout"
              name="waf-body-timeout"
              type="number"
              min={5}
              max={120}
              inputMode="numeric"
              className="mono"
              value={form.http.body_timeout}
              disabled={disabled}
              aria-invalid={Boolean(errors['http.body_timeout'])}
              onChange={(event) => onPatch((current) => ({ ...current, http: { ...current.http, body_timeout: event.target.value } }))}
            />
            {errors['http.body_timeout'] ? <FieldError>{errors['http.body_timeout']}</FieldError> : <span className="text-xs text-ink-3">5–120。</span>}
          </Field>
          <Field data-invalid={errors['http.header_timeout'] ? true : undefined}>
            <FieldLabel htmlFor="waf-header-timeout">请求头超时（秒）</FieldLabel>
            <Input
              id="waf-header-timeout"
              name="waf-header-timeout"
              type="number"
              min={5}
              max={120}
              inputMode="numeric"
              className="mono"
              value={form.http.header_timeout}
              disabled={disabled}
              aria-invalid={Boolean(errors['http.header_timeout'])}
              onChange={(event) => onPatch((current) => ({ ...current, http: { ...current.http, header_timeout: event.target.value } }))}
            />
            {errors['http.header_timeout'] ? <FieldError>{errors['http.header_timeout']}</FieldError> : <span className="text-xs text-ink-3">5–120。</span>}
          </Field>
          <Field data-invalid={errors['http.max_body_bytes'] ? true : undefined}>
            <FieldLabel htmlFor="waf-max-body">最大请求体（字节）</FieldLabel>
            <Input
              id="waf-max-body"
              name="waf-max-body"
              type="number"
              min={1024}
              max={100 * 1024 * 1024}
              inputMode="numeric"
              className="mono"
              value={form.http.max_body_bytes}
              disabled={disabled}
              aria-invalid={Boolean(errors['http.max_body_bytes'])}
              onChange={(event) => onPatch((current) => ({ ...current, http: { ...current.http, max_body_bytes: event.target.value } }))}
            />
            {errors['http.max_body_bytes'] ? <FieldError>{errors['http.max_body_bytes']}</FieldError> : <span className="text-xs text-ink-3">1024–104857600（1 KB–100 MB）。</span>}
          </Field>
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>
            拦截日志轮转 <span className="text-xs font-normal text-ink-3">block.log</span>
          </CardTitle>
        </CardHeader>
        <CardContent className="grid gap-3 p-4 sm:grid-cols-2">
          <Field data-invalid={errors.block_log_max_bytes ? true : undefined}>
            <FieldLabel htmlFor="waf-block-log-max">单份上限（字节）</FieldLabel>
            <Input
              id="waf-block-log-max"
              name="waf-block-log-max"
              type="number"
              min={WAF_BLOCK_LOG_MIN_BYTES}
              max={WAF_BLOCK_LOG_MAX_BYTES}
              inputMode="numeric"
              className="mono"
              value={form.block_log_max_bytes}
              disabled={disabled}
              aria-invalid={Boolean(errors.block_log_max_bytes)}
              onChange={(event) => onPatch((current) => ({ ...current, block_log_max_bytes: event.target.value }))}
            />
            {errors.block_log_max_bytes ? (
              <FieldError>{errors.block_log_max_bytes}</FieldError>
            ) : (
              <span className="text-xs text-ink-3">
                1 MiB–100 MiB（1048576–104857600 字节），默认 {WAF_BLOCK_LOG_DEFAULT_BYTES}；每小时检查一次，只轮转面板数据目录内的日志。
              </span>
            )}
          </Field>
          <Field data-invalid={errors.block_log_keep ? true : undefined}>
            <FieldLabel htmlFor="waf-block-log-keep">保留份数</FieldLabel>
            <Input
              id="waf-block-log-keep"
              name="waf-block-log-keep"
              type="number"
              min={1}
              max={WAF_BLOCK_LOG_MAX_KEEP}
              inputMode="numeric"
              className="mono"
              value={form.block_log_keep}
              disabled={disabled}
              aria-invalid={Boolean(errors.block_log_keep)}
              onChange={(event) => onPatch((current) => ({ ...current, block_log_keep: event.target.value }))}
            />
            {errors.block_log_keep ? (
              <FieldError>{errors.block_log_keep}</FieldError>
            ) : (
              <span className="text-xs text-ink-3">
                1–{WAF_BLOCK_LOG_MAX_KEEP} 份，默认 {WAF_BLOCK_LOG_DEFAULT_KEEP}；`.1` 最新。下调份数不会立即删除既有副本，要等下次轮转成功后才清理。采用复制后截断（copytruncate），截断瞬间可能丢失极少量正在写入的行。
              </span>
            )}
          </Field>
        </CardContent>
      </Card>

      <PreviewPanel preview={preview} />

      <div className="sticky bottom-0 z-[1] flex flex-wrap items-center gap-2 rounded-lg border bg-background/95 p-3 backdrop-blur">
        <Button disabled={disabled} onClick={() => onSave(false)}>
          {busy === 'save' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
          {busy === 'save' ? '保存中…' : '保存'}
        </Button>
        <Button variant="secondary" disabled={disabled} onClick={() => onSave(true)}>
          {busy === 'save-apply' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
          {busy === 'save-apply' ? '保存并应用中…' : '保存并应用…'}
        </Button>
        <Button variant="ghost" disabled={disabled} onClick={onReset}>
          <RotateCcwIcon data-icon="inline-start" />
          恢复默认
        </Button>
      </div>
    </div>
  )
}