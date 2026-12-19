import { describe, expect, it } from 'vitest'
import {
  applyPreset,
  defaultProviderOf,
  deleteQuestion,
  keyError,
  keyText,
  modelOptions,
  presetLabel,
  presetOptions,
  probeModelText,
  probeResultText,
  probeTone,
  protocolLabel,
  providerOptionLabel,
  providerPayload,
  validateProviderForm,
  type ProviderForm,
  type ProviderPreset,
  type ProviderView,
} from './providers'

const BASE: ProviderView = {
  id: 'p_true',
  name: '主模型',
  protocol: 'openai',
  base_url: 'https://api.example.com/v1',
  model: 'm-1',
  temperature: 0.2,
  supports_tools: true,
  is_default: true,
  has_key: true,
  key_hint: '****abcd',
  key_error: null,
}

const PLAIN: ProviderView = { ...BASE, id: 'p_false', name: '中转站', supports_tools: false, is_default: false }
const UNPROBED: ProviderView = { ...BASE, id: 'p_null', name: '未探测', supports_tools: null, has_key: false, key_hint: null }

function form(overrides: Partial<ProviderForm> = {}): ProviderForm {
  return {
    name: '',
    protocol: 'openai',
    base_url: 'https://example.com/v1',
    api_key: 'sk-secret',
    model: 'm',
    temperature: '0.2',
    is_default: false,
    ...overrides,
  }
}

const PRESETS: ProviderPreset[] = [
  { label: 'DeepSeek', protocol: 'openai', base_url: 'https://api.deepseek.com/v1', model: 'deepseek-chat' },
  { label: 'Anthropic', protocol: 'anthropic', base_url: 'https://api.anthropic.com/v1' },
]

describe('provider 纯函数', () => {
  it('协议显示名与预置下拉', () => {
    expect(protocolLabel('openai')).toBe('openai 兼容')
    expect(protocolLabel('anthropic')).toBe('anthropic')
    expect(protocolLabel(null)).toBe('')
    expect(presetOptions(PRESETS).map((item) => item.value)).toEqual(['', 'DeepSeek', 'Anthropic'])
    expect(presetLabel(PRESETS[0])).toBe('DeepSeek（deepseek-chat）')
    expect(presetLabel(PRESETS[1])).toBe('Anthropic（自定义）')
    expect(presetOptions(null)).toEqual([{ value: '', label: '— 自己填 —' }])
  })

  it('选中预置填四项，名称已有内容不覆盖', () => {
    const filled = applyPreset(form(), PRESETS[0])
    expect(filled.protocol).toBe('openai')
    expect(filled.base_url).toBe('https://api.deepseek.com/v1')
    expect(filled.model).toBe('deepseek-chat')
    expect(filled.name).toBe('DeepSeek')

    const named = applyPreset(form({ name: '我的名字' }), PRESETS[0])
    expect(named.name).toBe('我的名字')
    expect(applyPreset(form(), null)).toEqual(form())
  })

  it('提交体恰好七字段，temperature 空值 0.2，首尾空白被去掉', () => {
    expect(providerPayload(form({ name: ' 新模型 ', base_url: ' https://x ', model: ' m ' }))).toEqual({
      name: '新模型',
      protocol: 'openai',
      base_url: 'https://x',
      api_key: 'sk-secret',
      model: 'm',
      temperature: 0.2,
      is_default: false,
    })
    expect(providerPayload(form({ temperature: '0.7' })).temperature).toBe(0.7)
    expect(Object.keys(providerPayload(form())).sort()).toEqual(
      ['api_key', 'base_url', 'is_default', 'model', 'name', 'protocol', 'temperature'],
    )
  })

  it('前端只挡明显缺项与 temperature 越界', () => {
    expect(validateProviderForm(form())).toBeNull()
    expect(validateProviderForm(form({ base_url: '   ' }))).toBe('请填写 base_url')
    expect(validateProviderForm(form({ model: '' }))).toBe('请填写模型')
    expect(validateProviderForm(form({ temperature: '3' }))).toBe('temperature 应在 0 到 2 之间')
    expect(validateProviderForm(form({ temperature: 'abc' }))).toBe('temperature 应在 0 到 2 之间')
  })

  it('默认模型严格判断 is_default === true，下拉缺省是「跟随默认模型」', () => {
    expect(defaultProviderOf([BASE, PLAIN])?.id).toBe('p_true')
    expect(defaultProviderOf([{ ...BASE, is_default: null } as unknown as ProviderView])).toBeNull()
    expect(defaultProviderOf([{ id: 'x' } as ProviderView])).toBeNull()
    expect(defaultProviderOf(null)).toBeNull()
    expect(modelOptions([BASE, PLAIN], BASE).map((item) => item.value)).toEqual(['p_true', 'p_false'])
    const none = modelOptions([PLAIN], null)
    expect(none[0]).toEqual({ value: '', label: '跟随默认模型' })
    expect(none).toHaveLength(2)
    expect(providerOptionLabel(BASE)).toBe('主模型 · m-1')
  })

  it('探测文案：连通、延迟与工具调用都在，模型回显单独一行', () => {
    expect(probeResultText({ reachable: true, latency_ms: 312, supports_tools: true, note: '工作正常' }))
      .toBe('连通 · 312ms · 支持工具调用 — 工作正常')
    expect(probeResultText({ reachable: true, latency_ms: 40, supports_tools: false }))
      .toBe('连通 · 40ms · 本次未触发工具调用')
    expect(probeResultText({ reachable: false, latency_ms: 3000, supports_tools: false, note: '超时' }))
      .toBe('不通 · 3000ms · 本次未触发工具调用 — 超时')
    expect(probeTone({ supports_tools: true })).toBe('ok')
    expect(probeTone({ supports_tools: false })).toBe('warn')
    expect(probeModelText({ model_echo: 'fake-1', supports_stream: true })).toBe('模型 fake-1 · 流式 ✓')
    expect(probeModelText({})).toBe('模型 — · 流式未知')
  })

  it('Key 三态只读 hint，不含真实 Key；删除文案是 danger', () => {
    expect(keyText(BASE)).toBe('Key ****abcd')
    expect(keyText(UNPROBED)).toBe('未填 Key')
    expect(keyText({ ...BASE, key_error: 'cipher: bad tag' })).toBe('Key 无法解密：cipher: bad tag')
    expect(keyError({ ...BASE, key_error: 'cipher: bad tag' })).toBe(true)
    expect(keyError(BASE)).toBe(false)
    const question = deleteQuestion({ name: '主模型' })
    expect(question.tone).toBe('danger')
    expect(question.title).toBe('删除「主模型」？')
    expect(question.body).toBe('已加密存储的 API Key 会一起消失。')
  })
})