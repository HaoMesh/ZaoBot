/* 新增 / 编辑模型对话框（F-09）。
 *
 * 字段与 v1 `ProviderDialog.js` 一一对应；提交体只有七个字段：
 * name / protocol / base_url / api_key / model / temperature / is_default。
 * API Key 是密码框、只渲染当前输入；编辑时留空表示沿用旧 Key。
 * 保存失败的错误（含 hint）就地显示，对话框不关。 */

import { useRef, useState } from 'react'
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
import { Field, FieldDescription, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { SecretField } from '@/components/secret-field'
import { errorText } from '@/components/resource-view'
import {
  PROVIDER_NOTE,
  applyPreset,
  presetOptions,
  protocolOptions,
  providerPayload,
  validateProviderForm,
  type ProviderPayload,
  type ProviderPreset,
  type ProviderView,
} from '@/lib/providers'
import { SELECT_CLASS } from './settings-field'

function initialForm(provider: ProviderView | null): {
  name: string
  protocol: string
  base_url: string
  api_key: string
  model: string
  temperature: string
  is_default: boolean
} {
  return {
    name: provider ? provider.name || '' : '',
    protocol: provider ? provider.protocol || 'openai' : 'openai',
    base_url: provider ? provider.base_url || '' : '',
    api_key: '',
    model: provider ? provider.model || '' : '',
    temperature: provider && provider.temperature !== undefined && provider.temperature !== null
      ? String(provider.temperature)
      : '0.2',
    is_default: Boolean(provider && provider.is_default),
  }
}

export function ProviderDialog({
  provider = null,
  presets = [],
  onSave,
  onClose,
}: {
  provider?: ProviderView | null
  presets?: ProviderPreset[]
  onSave: (id: string | null, payload: ProviderPayload) => Promise<{ ok: boolean; error?: unknown }>
  onClose: () => void
}) {
  const editing = Boolean(provider)
  const [form, setForm] = useState(() => initialForm(provider))
  const [preset, setPreset] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const busyGuard = useRef(false)

  function patch(next: Partial<typeof form>) {
    setForm((current) => ({ ...current, ...next }))
  }

  function choosePreset(value: string) {
    setPreset(value)
    if (!value) return
    const found = presets.find((item) => item.label === value)
    if (!found) return
    setForm((current) => applyPreset(current, found))
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault()
    if (busyGuard.current || busy) return
    const problem = validateProviderForm(form)
    if (problem) {
      setError(problem)
      return
    }
    setError(null)
    busyGuard.current = true
    setBusy(true)
    try {
      const result = await onSave(provider ? provider.id : null, providerPayload(form))
      if (result.ok) {
        onClose()
        return
      }
      setError(errorText(result.error ?? '保存失败'))
    } finally {
      busyGuard.current = false
      setBusy(false)
    }
  }

  const options = presetOptions(presets)
  const keyPlaceholder = editing && provider && provider.has_key
    ? '留空表示不改（现有 ' + (provider.key_hint || '已保存') + '）'
    : '填写 API Key'

  return (
    <Dialog
      open
      onOpenChange={(value) => {
        if (!value && !busy) onClose()
      }}
    >
      <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-lg" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{editing ? '编辑模型' : '新增模型'}</DialogTitle>
          <DialogDescription>
            填任意 OpenAI 兼容端点或 Anthropic 端点都行：官方 API、中转站、自建 vLLM、one-api 都走同一套。
          </DialogDescription>
        </DialogHeader>
        <form className="flex flex-col gap-4" onSubmit={(event) => void submit(event)}>
          <FieldGroup className="gap-4">
            <Field>
              <FieldLabel htmlFor="provider-preset">预置</FieldLabel>
              <NativeSelect
                id="provider-preset"
                className={SELECT_CLASS}
                value={preset}
                disabled={busy}
                onChange={(event) => choosePreset(event.target.value)}
              >
                {options.map((option) => (
                  <option key={option.value} value={option.value}>{option.label}</option>
                ))}
              </NativeSelect>
              <FieldDescription>选中后填入协议、base_url 与模型，名称只在空着时填。</FieldDescription>
            </Field>
            <Field>
              <FieldLabel htmlFor="provider-name">名称</FieldLabel>
              <Input
                id="provider-name"
                value={form.name}
                disabled={busy}
                autoComplete="off"
                placeholder="可空，空则用模型名"
                onChange={(event) => patch({ name: event.target.value })}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="provider-protocol">协议</FieldLabel>
              <NativeSelect
                id="provider-protocol"
                className={SELECT_CLASS}
                value={form.protocol}
                disabled={busy}
                onChange={(event) => patch({ protocol: event.target.value })}
              >
                {protocolOptions().map((option) => (
                  <option key={option.value} value={option.value}>{option.label}</option>
                ))}
              </NativeSelect>
            </Field>
            <Field>
              <FieldLabel htmlFor="provider-base">base_url</FieldLabel>
              <Input
                id="provider-base"
                className="mono"
                value={form.base_url}
                disabled={busy}
                autoComplete="off"
                autoFocus
                placeholder="https://api.example.com/v1"
                onChange={(event) => patch({ base_url: event.target.value })}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="provider-key">API Key</FieldLabel>
              <SecretField
                id="provider-key"
                value={form.api_key}
                disabled={busy}
                placeholder={keyPlaceholder}
                onChange={(value) => patch({ api_key: value })}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="provider-model">模型</FieldLabel>
              <Input
                id="provider-model"
                className="mono"
                value={form.model}
                disabled={busy}
                autoComplete="off"
                placeholder="gpt-4o"
                onChange={(event) => patch({ model: event.target.value })}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="provider-temperature">temperature</FieldLabel>
              <Input
                id="provider-temperature"
                className="num max-w-[140px]"
                type="number"
                value={form.temperature}
                disabled={busy}
                min={0}
                max={2}
                step={0.1}
                onChange={(event) => patch({ temperature: event.target.value })}
              />
              <FieldDescription>0 到 2，缺省 0.2。</FieldDescription>
            </Field>
            <label className="flex items-center gap-2 text-sm text-ink-2">
              <Checkbox
                checked={form.is_default}
                disabled={busy}
                aria-label="设为默认"
                onCheckedChange={(checked) => patch({ is_default: checked === true })}
              />
              设为默认
            </label>
            <FieldDescription>{PROVIDER_NOTE}</FieldDescription>
            {error ? <p className="text-sm text-danger" role="alert">{error}</p> : null}
          </FieldGroup>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={onClose}>取消</Button>
            <Button type="submit" disabled={busy}>{busy ? '保存中…' : '保存'}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}