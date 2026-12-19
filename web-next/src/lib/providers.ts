/* 模型 provider 数据层（F-09）：列表、预置、探测与表单纯函数。
 *
 * 判据来自 v1 `pages/settings/{store,ProviderDialog}.js`：
 * - ProviderView 里没有 api_key；界面只显示 has_key / key_hint / key_error，
 *   任何情况下都不回显 Key。
 * - 探测结果按 provider id 另存一份：列表重取后行会被重建，结果不能跟着消失。
 * - 探测、保存、删除、设默认都失败时把后端原文交给界面，不重新包装。
 * - 探测在后端「长」组（带一次真实模型请求），客户端不设 30 秒上限。 */

import { useQuery } from '@tanstack/react-query'
import { useServices } from './services'

export const PROVIDER_LONG_REQUEST = { timeoutMs: 0 } as const

export interface ProviderView {
  id: string
  name: string
  protocol: string
  base_url: string
  model: string
  temperature?: number
  max_tokens?: number | null
  timeout_secs?: number
  proxy?: string | null
  supports_tools?: boolean | null
  is_default: boolean
  created_at?: number
  has_key: boolean
  key_hint?: string | null
  key_error?: string | null
}

export interface ProviderPreset {
  label: string
  protocol: string
  base_url: string
  model?: string
}

export interface ProviderForm {
  name: string
  protocol: string
  base_url: string
  api_key: string
  model: string
  temperature: string
  is_default: boolean
}

export interface ProbeResult {
  reachable?: boolean
  supports_tools?: boolean | null
  supports_stream?: boolean | null
  latency_ms?: number | null
  model_echo?: string | null
  note?: string | null
}

export interface ProviderPayload {
  name: string
  protocol: string
  base_url: string
  api_key: string
  model: string
  temperature: number
  is_default: boolean
}

export const PROVIDER_EMPTY = {
  title: '还没有模型。',
  body:
    '点右上「新增」，或从预置里选一个 —— DeepSeek / 通义 / Kimi / ' +
    '智谱 / OpenAI / Anthropic 都在列表里。',
}

export const PROBING_TEXT = '正在探测（带一个 dummy tool 发一次真实请求）…'

export const PROVIDER_NOTE = 'API Key 用 AES-256-GCM 加密后入库，界面只显示后四位。'

export function protocolLabel(value: unknown): string {
  if (value === 'openai') return 'openai 兼容'
  return value === null || value === undefined ? '' : String(value)
}

const PROTOCOLS = [
  { value: 'openai', label: 'openai 兼容' },
  { value: 'anthropic', label: 'anthropic' },
]

export function protocolOptions(): Array<{ value: string; label: string }> {
  return PROTOCOLS.map((item) => ({ ...item }))
}

export function presetLabel(preset: ProviderPreset): string {
  const label = preset.label || preset.model || '自定义'
  return preset.model ? label + '（' + preset.model + '）' : label + '（自定义）'
}

/** 预置下拉：第一项永远是手填。 */
export function presetOptions(presets: ProviderPreset[] | null | undefined): Array<{ value: string; label: string }> {
  const list = Array.isArray(presets) ? presets : []
  return [{ value: '', label: '— 自己填 —' }].concat(
    list.map((preset) => ({ value: preset.label, label: presetLabel(preset) })),
  )
}

/** 选中预置后填协议/base_url/模型；名称只在空着时填。 */
export function applyPreset(form: ProviderForm, preset: ProviderPreset | null | undefined): ProviderForm {
  if (!preset) return form
  return {
    ...form,
    protocol: preset.protocol || 'openai',
    base_url: preset.base_url || '',
    model: preset.model || form.model,
    name: form.name.trim() ? form.name : preset.label || form.name,
  }
}

/** 提交体恰好七个字段；temperature 空值按 0.2（与 v1 相同）。 */
export function providerPayload(form: ProviderForm): ProviderPayload {
  const temperature = Number.parseFloat(form.temperature)
  return {
    name: form.name.trim(),
    protocol: form.protocol,
    base_url: form.base_url.trim(),
    api_key: form.api_key,
    model: form.model.trim(),
    temperature: Number.isFinite(temperature) ? temperature : 0.2,
    is_default: Boolean(form.is_default),
  }
}

/** 前端只挡住明显缺项；URL/协议细节由后端校验并原样回显示。 */
export function validateProviderForm(form: ProviderForm): string | null {
  if (!form.base_url.trim()) return '请填写 base_url'
  if (!form.model.trim()) return '请填写模型'
  const raw = form.temperature.trim()
  if (raw !== '') {
    const value = Number.parseFloat(raw)
    if (!Number.isFinite(value) || value < 0 || value > 2) return 'temperature 应在 0 到 2 之间'
  }
  return null
}

export function defaultProviderOf(providers: ProviderView[] | null | undefined): ProviderView | null {
  const list = Array.isArray(providers) ? providers : []
  return list.find((provider) => provider && provider.is_default === true) || null
}

export function providerOptionLabel(provider: ProviderView | null | undefined): string {
  if (!provider) return ''
  const name = provider.name || provider.id || ''
  return provider.model ? name + ' · ' + provider.model : name
}

/** 下拉选项。没有默认模型时多一项「跟随默认模型」。 */
export function modelOptions(
  providers: ProviderView[] | null | undefined,
  current: ProviderView | null | undefined,
): Array<{ value: string; label: string }> {
  const list = Array.isArray(providers) ? providers : []
  const options = list.map((provider) => ({ value: provider.id, label: providerOptionLabel(provider) }))
  if (!current) options.unshift({ value: '', label: '跟随默认模型' })
  return options
}

/**
 * 探测结果的一行文字。连通、延迟与工具调用三件事都必须说清楚：
 * 「连通但不支持工具」正是这一页要抓出来的那种中转站。
 */
export function probeResultText(result: ProbeResult | null | undefined): string {
  const source = result || {}
  const reachable = source.reachable === true
  const supports = source.supports_tools === true
  const latency = source.latency_ms === null || source.latency_ms === undefined ? '—' : source.latency_ms
  const note = source.note ? ' — ' + source.note : ''
  return (reachable ? '连通' : '不通') + ' · ' + latency + 'ms · ' +
    (supports ? '支持工具调用' : '本次未触发工具调用') + note
}

export function probeTone(result: ProbeResult | null | undefined): 'ok' | 'warn' {
  return result && result.supports_tools === true ? 'ok' : 'warn'
}

/** 探测返回的模型回显与流式支持；后端只有单个 model_echo，没有模型清单。 */
export function probeModelText(result: ProbeResult | null | undefined): string {
  const source = result || {}
  const model = source.model_echo ? String(source.model_echo) : '—'
  const stream = source.supports_stream === true
    ? '流式 ✓'
    : source.supports_stream === false
      ? '流式不支持'
      : '流式未知'
  return '模型 ' + model + ' · ' + stream
}

export function keyText(provider: ProviderView): string {
  if (provider.key_error) return 'Key 无法解密：' + provider.key_error
  if (!provider.has_key) return '未填 Key'
  return 'Key ' + (provider.key_hint || '已保存')
}

export function keyError(provider: ProviderView): boolean {
  return Boolean(provider.key_error)
}

export function deleteQuestion(provider: Pick<ProviderView, 'name'> | null | undefined) {
  const name = provider && provider.name ? provider.name : ''
  return {
    title: '删除「' + name + '」？',
    body: '已加密存储的 API Key 会一起消失。',
    message: '删除「' + name + '」？已加密存储的 API Key 会一起消失。',
    tone: 'danger' as const,
    confirmLabel: '删除',
  }
}

/* ============================================================
 * 查询
 * ============================================================ */

export const PROVIDERS_QUERY_KEY = ['providers'] as const
export const PRESETS_QUERY_KEY = ['provider-presets'] as const

export function useProviders() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: PROVIDERS_QUERY_KEY,
    queryFn: async () => {
      const data = await api.get<{ items?: ProviderView[] }>('/providers')
      return Array.isArray(data?.items) ? data.items : []
    },
    enabled: status === 'authed',
  })
}

/** 预置失败不影响手填：catch 成空数组，只是下拉框里没有预置。 */
export function useProviderPresets(enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: PRESETS_QUERY_KEY,
    queryFn: async () => {
      try {
        const data = await api.get<{ presets?: ProviderPreset[] }>('/providers/presets')
        return Array.isArray(data?.presets) ? data.presets : []
      } catch {
        return []
      }
    },
    enabled: status === 'authed' && enabled,
    retry: false,
  })
}