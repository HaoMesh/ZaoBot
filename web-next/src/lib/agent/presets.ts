/* 预设：可复用的管理员指令模板（ADR-067）。
 *
 * 预设只包含名称与指令文本，不包含能力、上限或模型；应用预设只填指令，
 * 权限仍由 Bot 的能力上限和后端决定。HTTP 契约与 lib/agent/bots 同源。 */

import { ApiError, type Api } from '@/lib/api'
import type { ItemResponse, ItemsResponse } from './bots'

export interface BotPreset {
  id: string
  name: string
  instructions: string
  created_at: number
  updated_at: number
}

export type PresetInput = Pick<BotPreset, 'name' | 'instructions'>

export const PRESET_NAME_MAX = 80
export const PRESET_INSTRUCTIONS_MAX = 4000

/** 页面与 Bot 管理弹窗共用同一份列表缓存：页面改动后弹窗重新打开即可见。 */
export const PRESETS_QUERY_KEY = ['agent', 'presets'] as const

export function presetPath(id?: string): string {
  return '/presets' + (id ? '/' + encodeURIComponent(id) : '')
}

/* 现有 Api 没有 patch()。与 bots.ts 同款：复用同源 raw() 的认证/错误语义，
 * 只显式发送 JSON；不修改全局传输层，也不把 PATCH 伪装成 POST。 */
async function patchJson<T>(api: Api, path: string, input: unknown): Promise<T> {
  const response = await api.raw(path, {
    method: 'PATCH',
    body: JSON.stringify(input),
    headers: { 'content-type': 'application/json' },
  })
  const text = await response.text()
  if (!text.trim()) throw new Error('响应不是 JSON')
  try {
    return JSON.parse(text) as T
  } catch {
    throw new Error('响应不是 JSON')
  }
}

export function createPresetApi(api: Api) {
  return {
    list: () => api.get<ItemsResponse<BotPreset>>(presetPath()),
    create: (input: PresetInput) => api.post<ItemResponse<BotPreset>>(presetPath(), input),
    update: (id: string, input: Partial<PresetInput>) =>
      patchJson<ItemResponse<BotPreset>>(api, presetPath(id), input),
    remove: (id: string) => api.del<{ ok: boolean }>(presetPath(id)),
  }
}

export type PresetApi = ReturnType<typeof createPresetApi>

/** invalid_preset 的后端原文可能含被拒输入（密钥）；只显示安全文案。 */
export function safePresetError(error: unknown, fallback = '操作失败，请重试。'): string {
  if (error instanceof ApiError) {
    if (error.code === 'invalid_preset') return '预设名称或指令包含不支持的内容或疑似密钥，请修改后重试。'
    if (error.code === 'not_found') return '预设不存在或已被删除。'
    if (error.kind === 'network' || error.kind === 'timeout') return error.display
  }
  return error instanceof Error && error.message ? error.message : fallback
}
