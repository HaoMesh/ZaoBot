/* Bot 管理：单 Bot 模式下查看与编辑唯一的 Bot。
 * 例行任务定义在「例行任务」页签管理；任何入口都不会自动启用它们。 */

import { useEffect, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { BotIcon, Loader2Icon, PencilIcon, RefreshCwIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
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
  FieldContent,
  FieldDescription,
  FieldLabel,
  FieldLegend,
  FieldSet,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from '@/components/ui/item'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import { EmptyState } from '@/components/empty-state'
import { useServices } from '@/lib/services'
import { useAgentStore } from '@/lib/agent/store'
import {
  createBotApi,
  safeBotError,
  type Bot,
  type BotCapabilities,
  type BotInput,
  type BotLimits,
} from '@/lib/agent/bots'
import { PRESETS_QUERY_KEY, createPresetApi, type BotPreset } from '@/lib/agent/presets'

const EMPTY_LIMITS: BotLimits = { max_steps: null, max_history_messages: null, max_tool_result_chars: null }
const DEFAULT_CAPS: BotCapabilities = { propose: true, execute_low_risk: false, execute_dangerous: false }

function emptyInput(): BotInput {
  return { name: '', avatar: '', instructions: '', provider_id: null, capabilities: { ...DEFAULT_CAPS }, limits: { ...EMPTY_LIMITS } }
}

function botInput(bot: Bot): BotInput {
  return {
    name: bot.name,
    avatar: bot.avatar || '',
    instructions: bot.instructions || '',
    provider_id: bot.provider_id,
    capabilities: { ...bot.capabilities },
    limits: { ...bot.limits },
  }
}

function CapabilityToggle({
  id,
  label,
  description,
  checked,
  onChange,
  danger,
}: {
  id: string
  label: string
  description: string
  checked: boolean
  onChange: (value: boolean) => void
  danger?: boolean
}) {
  return (
    <Field orientation="horizontal" className="items-start gap-2.5 py-1">
      <Checkbox
        id={id}
        checked={checked}
        onCheckedChange={(value) => onChange(value === true)}
        aria-label={label}
        className="mt-0.5"
      />
      <FieldContent className="gap-0.5">
        <FieldLabel htmlFor={id} className={danger ? 'text-danger' : undefined}>{label}</FieldLabel>
        <FieldDescription className="text-xs">{description}</FieldDescription>
      </FieldContent>
    </Field>
  )
}

export function BotManager({
  open,
  onOpenChange,
  bot,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** 单 Bot 模式直接编辑这一个 Bot，不再显示一层列表。 */
  bot?: Bot | null
}) {
  const { api, status } = useServices()
  const store = useAgentStore()
  const client = useQueryClient()
  const providers = useQuery({
    queryKey: ['agent', 'bot-providers'],
    queryFn: () => api.get<{ items?: Array<{ id?: string; name?: string; model?: string | null }> }>('/providers'),
    enabled: open && status === 'authed',
  })
  const presets = useQuery({
    queryKey: PRESETS_QUERY_KEY,
    queryFn: () => createPresetApi(api).list(),
    enabled: open && status === 'authed',
    retry: false,
  })
  const [items, setItems] = useState<Bot[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [editing, setEditing] = useState<Bot | null>(null)
  const [form, setForm] = useState<BotInput>(emptyInput)
  const [presetId, setPresetId] = useState('')
  const [formError, setFormError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)

  async function load() {
    setLoading(true)
    setError(null)
    setEditing(null)
    try {
      const data = await createBotApi(api).list()
      setItems(Array.isArray(data?.items) ? data.items : [])
    } catch (reason) {
      setError(safeBotError(reason, 'Bot 列表加载失败，请重试。'))
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    if (!open) return
    if (bot) {
      setItems([bot])
      beginEdit(bot)
      return
    }
    void load()
  }, [open, api, bot?.id])

  function beginEdit(bot: Bot) {
    setForm(botInput(bot))
    setPresetId('')
    setFormError(null)
    setEditing(bot)
  }

  const presetItems: BotPreset[] = Array.isArray(presets.data?.items)
    ? presets.data.items.filter((item) => item?.id)
    : []

  /* 只把指令文本填进表单；不自动保存，也不改动 capabilities / limits。 */
  function applyPreset(id: string) {
    setPresetId(id)
    const preset = presetItems.find((item) => item.id === id)
    if (preset) setForm((current) => ({ ...current, instructions: preset.instructions }))
  }

  function closeEditor() {
    setEditing(null)
    if (bot) onOpenChange(false)
  }

  async function save() {
    if (!editing || saving) return
    if (!form.name.trim()) {
      setFormError('请填写 Bot 名称。')
      return
    }
    setSaving(true)
    setFormError(null)
    try {
      const saved = (await createBotApi(api).update(editing.id, form)).item
      setItems((current) => current.map((item) => item.id === saved.id ? saved : item))
      setEditing(null)
      if (bot) onOpenChange(false)
      await client.invalidateQueries({ queryKey: ['agent', 'bots'] })
      await store.refreshBots(saved)
    } catch (reason) {
      setFormError(safeBotError(reason, '保存失败，请重试。'))
    } finally {
      setSaving(false)
    }
  }

  const setCap = (key: keyof BotCapabilities, value: boolean) => setForm((current) => ({ ...current, capabilities: { ...current.capabilities, [key]: value } }))

  return (
    <>
      <Dialog open={open} onOpenChange={(next) => { if (!saving) onOpenChange(next) }}>
        {bot ? null : <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle>Bot 设置</DialogTitle>
            <DialogDescription>单 Bot 模式：只有一个属于管理员的 Bot。执行上限由后端强制执行，页面选择不能提权；例行任务在「例行任务」页签显式启用。</DialogDescription>
          </DialogHeader>
          {error ? (
            <Alert variant="destructive">
              <AlertTitle>操作未完成</AlertTitle>
              <AlertDescription role="alert">{error}</AlertDescription>
            </Alert>
          ) : null}
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-sm text-ink-3">单 Bot 模式</p>
            <Button variant="outline" size="sm" onClick={() => void load()} disabled={loading}>
              <RefreshCwIcon data-icon="inline-start" />刷新
            </Button>
          </div>
          {loading && !items.length ? <p role="status" className="flex items-center gap-2 text-sm text-ink-3"><Loader2Icon className="size-4 animate-spin" />正在加载 Bot…</p> : null}
          {!loading && !items.length ? <EmptyState title="还没有 Bot" body="默认 Bot 应由服务端自动建立；刷新后重试。" /> : null}
          <ul className="flex min-w-0 flex-col gap-2" aria-label="Bot 列表">
            {items.map((bot) => (
              <li key={bot.id} className="min-w-0" data-bot-id={bot.id}>
                <Item variant="outline" className="flex-wrap items-start gap-3 rounded-lg p-3">
                  <ItemMedia variant="icon" className="grid size-9 shrink-0 place-items-center rounded-lg bg-primary/10 text-primary">
                    <span aria-hidden="true">{bot.avatar || <BotIcon />}</span>
                  </ItemMedia>
                  <ItemContent className="min-w-0 gap-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <ItemTitle className="line-clamp-none break-words">{bot.name}</ItemTitle>
                      {bot.is_default ? <Badge variant="secondary">默认</Badge> : null}
                    </div>
                    <ItemDescription className="line-clamp-2 text-xs">
                      {bot.instructions || '没有管理员指令。'}
                    </ItemDescription>
                    <div className="flex flex-wrap gap-1" aria-label="能力上限">
                      {bot.capabilities.propose ? <Badge variant="neutral">提案</Badge> : null}
                      {bot.capabilities.execute_low_risk ? <Badge variant="warn">低风险执行</Badge> : null}
                      {bot.capabilities.execute_dangerous ? <Badge variant="danger">危险执行</Badge> : null}
                      {!bot.capabilities.propose && !bot.capabilities.execute_low_risk && !bot.capabilities.execute_dangerous ? <Badge variant="muted">只读</Badge> : null}
                    </div>
                  </ItemContent>
                  <ItemActions className="flex-wrap gap-1 max-[720px]:basis-full max-[720px]:w-full max-[720px]:justify-start">
                    <Button variant="outline" size="sm" aria-label={`编辑 Bot ${bot.name}`} onClick={() => beginEdit(bot)}><PencilIcon />编辑</Button>
                  </ItemActions>
                </Item>
              </li>
            ))}
          </ul>
        </DialogContent>}
          {editing ? (
            <Dialog open onOpenChange={(next) => { if (!next && !saving) closeEditor() }}>
              <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg" onCloseAutoFocus={(event) => event.preventDefault()}>
                <DialogHeader>
                  <DialogTitle>编辑 Bot</DialogTitle>
                  <DialogDescription>空上限表示跟随全局。</DialogDescription>
                </DialogHeader>
                <div className="flex min-w-0 flex-col gap-3">
                  <Field>
                    <FieldLabel htmlFor="bot-name">名称</FieldLabel>
                    <Input id="bot-name" maxLength={80} value={form.name} onChange={(event) => setForm({ ...form, name: event.target.value })} />
                    <FieldDescription>{form.name.length}/80</FieldDescription>
                  </Field>
                  <Field>
                    <FieldLabel htmlFor="bot-avatar">头像</FieldLabel>
                    <Input id="bot-avatar" maxLength={16} value={form.avatar || ''} onChange={(event) => setForm({ ...form, avatar: event.target.value })} />
                  </Field>
                  {presetItems.length ? (
                    <div className="flex min-w-0 flex-col gap-1.5">
                      <label htmlFor="bot-preset" className="text-sm font-medium leading-snug">载入预设</label>
                      <NativeSelect
                        id="bot-preset"
                        aria-label="载入预设"
                        size="sm"
                        className="w-full text-xs text-ink-2"
                        value={presetId}
                        onChange={(event) => applyPreset(event.target.value)}
                      >
                        <option value="">选择预设…</option>
                        {presetItems.map((preset) => (
                          <option key={preset.id} value={preset.id}>{preset.name}</option>
                        ))}
                      </NativeSelect>
                      <p className="text-xs text-ink-3">预设只填指令文本，能力上限仍由本弹窗和后端决定。</p>
                    </div>
                  ) : null}
                  <Field>
                    <FieldLabel htmlFor="bot-instructions">管理员指令</FieldLabel>
                    <Textarea id="bot-instructions" maxLength={4000} rows={4} value={form.instructions} onChange={(event) => setForm({ ...form, instructions: event.target.value })} />
                    <FieldDescription>{form.instructions.length}/4000</FieldDescription>
                  </Field>
                  <Field>
                    <FieldLabel htmlFor="bot-provider">固定模型</FieldLabel>
                    <NativeSelect
                      id="bot-provider"
                      className="w-full max-[959px]:h-10"
                      value={form.provider_id || ''}
                      onChange={(event) => setForm({ ...form, provider_id: event.target.value || null })}
                    >
                      <option value="">跟随全局</option>
                      {(Array.isArray(providers.data?.items) ? providers.data.items : []).map((provider) => (
                        <option key={provider.id} value={provider.id}>{provider.name || provider.id}{provider.model ? ' · ' + provider.model : ''}</option>
                      ))}
                    </NativeSelect>
                    <FieldDescription>只选择已有模型账号，不读取或保存 API Key。清除固定选择可解除 provider 引用。</FieldDescription>
                  </Field>
                  <FieldSet className="min-w-0 gap-2 rounded-lg border border-border p-3">
                    <FieldLegend variant="label" className="px-1">能力上限</FieldLegend>
                    <CapabilityToggle
                      id="bot-cap-propose"
                      label="允许提案"
                      description="为危险或需再认证的操作生成待批准提案。"
                      checked={form.capabilities.propose}
                      onChange={(value) => setCap('propose', value)}
                    />
                    <CapabilityToggle
                      id="bot-cap-low-risk"
                      label="允许低风险执行"
                      description="直接执行非危险、无敏感参数、无需再认证的内置剧本。"
                      checked={form.capabilities.execute_low_risk}
                      onChange={(value) => setCap('execute_low_risk', value)}
                    />
                    <CapabilityToggle
                      id="bot-cap-dangerous"
                      label="允许危险执行"
                      description="允许高信任模式执行危险剧本；仍需受再认证与确认规则约束。"
                      danger
                      checked={form.capabilities.execute_dangerous}
                      onChange={(value) => setCap('execute_dangerous', value)}
                    />
                    <FieldDescription className="mt-1 text-xs">
                      三项上限彼此独立，打开危险执行不会自动打开低风险执行或提案。具体剧本仍受危险、敏感参数与再认证规则约束。
                    </FieldDescription>
                  </FieldSet>
                  <p className="text-xs text-ink-3">以下三项留空即“跟随全局”，服务端会在允许范围内再次夹紧。</p>
                  <div className="grid min-w-0 gap-3 sm:grid-cols-3">
                    {([
                      ['max_steps', '最大步数'],
                      ['max_history_messages', '历史消息数'],
                      ['max_tool_result_chars', '工具结果字符数'],
                    ] as const).map(([key, label]) => (
                      <Field key={key}>
                        <FieldLabel htmlFor={'bot-limit-' + key}>{label}</FieldLabel>
                        <Input id={'bot-limit-' + key} type="number" min={0} value={form.limits[key] ?? ''} placeholder="跟随全局" onChange={(event) => setForm({ ...form, limits: { ...form.limits, [key]: event.target.value === '' ? null : Number(event.target.value) } })} />
                      </Field>
                    ))}
                  </div>
                  {formError ? <Alert variant="destructive"><AlertDescription role="alert">{formError}</AlertDescription></Alert> : null}
                </div>
                <DialogFooter>
                  <Button variant="outline" disabled={saving} onClick={closeEditor}>取消</Button>
                  <Button disabled={saving} onClick={() => void save()}>{saving ? '保存中…' : '保存'}</Button>
                </DialogFooter>
              </DialogContent>
            </Dialog>
          ) : null}
      </Dialog>
    </>
  )
}
