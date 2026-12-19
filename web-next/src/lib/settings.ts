/* 设置页数据层（F-09）：设置项形状、分组、校验与保存。
 *
 * 判据来自 v1 `pages/settings/store.js` 与 M12-04 的接口契约：
 * - 设置项是后端 DEFS 的顺序；界面按 section 分组，组与组内顺序都跟接口一致。
 * - 只提交改过的键；成功后用返回体整体替换，不做乐观更新。
 * - 前端校验只为少一次往返；后端 400 的 error 原文必须能原样显示。
 * - Bot 设置（Bot 页的「设置」页签）只取 section === 'Bot'；「默认模型」
 *   是 providers.is_default 的快捷方式，不在设置表里另存。 */

import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useServices } from './services'

export const SETTINGS_TABS = [
  { id: 'account', label: '账户' },
  { id: 'devices', label: '设备' },
  { id: 'api', label: 'API' },
  { id: 'zaobot', label: '面板' },
  { id: 'security', label: '安全' },
  { id: 'backup', label: '备份' },
  { id: 'system', label: '系统' },
] as const

export type SettingsTab = (typeof SETTINGS_TABS)[number]['id']
export const DEFAULT_SETTINGS_TAB: SettingsTab = 'account'

/** `?tab=` 只认这七档（账户 / 设备 / API / 面板 / 安全 / 备份 / 系统）；
 * 「设备」属于管理员自己的客户端接入，不是多用户管理；地址本身仍可直达。
 * 缺省与非法值都落在账户。模型与 Bot 设置在 Bot 页（`/bot?tab=settings`）。 */
export function normalizeSettingsTab(value: unknown): SettingsTab {
  const text = value == null ? '' : String(value)
  return SETTINGS_TABS.some((tab) => tab.id === text) ? (text as SettingsTab) : DEFAULT_SETTINGS_TAB
}

export interface SettingChoice {
  value?: unknown
  label?: unknown
}

export interface SettingItem {
  key: string
  section?: string | null
  label?: string
  help?: string | null
  unit?: string | null
  kind?: string
  value?: string | null
  default?: string | null
  is_default?: boolean
  min?: number | null
  max?: number | null
  max_len?: number | null
  options?: Array<string | number | SettingChoice> | null
}

export interface SettingsResponse {
  items?: SettingItem[]
}

export interface SettingsGroup {
  section: string
  items: SettingItem[]
}

/** 按 section 分组，保持接口返回的顺序（组按首次出现、组内保持原序）。 */
export function groupBySection(items: SettingItem[] | null | undefined): SettingsGroup[] {
  const groups: SettingsGroup[] = []
  const byName = new Map<string, SettingsGroup>()
  for (const item of Array.isArray(items) ? items : []) {
    const section = item && item.section ? String(item.section) : '其他'
    let group = byName.get(section)
    if (!group) {
      group = { section, items: [] }
      byName.set(section, group)
      groups.push(group)
    }
    group.items.push(item)
  }
  return groups
}

/** choice 的 options 可能是字符串数组，也可能是 { value, label }。 */
export function choicesOf(item: Pick<SettingItem, 'options'> | null | undefined): Array<{ value: string; label: string }> {
  const raw = item && Array.isArray(item.options) ? item.options : []
  return raw.map((option) => {
    if (option === null || option === undefined) return { value: '', label: '' }
    if (typeof option === 'string' || typeof option === 'number') {
      return { value: String(option), label: String(option) }
    }
    const value = option.value !== undefined ? option.value : option.label
    const label = option.label !== undefined ? option.label : option.value
    return { value: String(value == null ? '' : value), label: String(label == null ? '' : label) }
  })
}

/* `agent.retention_days` 也属于 Bot 组；「预算四项」指整组四项。 */
export const AGENT_SECTION = 'Bot'

export function agentItems(items: SettingItem[] | null | undefined): SettingItem[] {
  return (Array.isArray(items) ? items : []).filter((item) => item && item.section === AGENT_SECTION)
}

/** 面板页签显示除 Bot 外的所有组（Bot 有自己的一档，不重复渲染）。
 *
 * 例外：`access.allow_cidrs` 现在保存时要求当前密码再认证，统一在
 * 「安全 → 访问」页修改；泛用设置页不再渲染它，避免用户点保存后
 * 只看到「当前密码不正确」却没有密码框。 */
export const SECURITY_OWNED_SETTING_KEYS = ['access.allow_cidrs'] as const

export function panelGroups(items: SettingItem[] | null | undefined): SettingsGroup[] {
  return groupBySection(items)
    .filter((group) => group.section !== AGENT_SECTION)
    .map((group) => ({
      ...group,
      items: group.items.filter(
        (item) => !SECURITY_OWNED_SETTING_KEYS.includes(item.key as (typeof SECURITY_OWNED_SETTING_KEYS)[number]),
      ),
    }))
    .filter((group) => group.items.length > 0)
}

export const AGENT_HINT = '这几项从下一次对话生效，正在进行的对话不受影响。'
export const AGENT_SAVED_TEXT = '已保存，下一次对话生效'
export const ZAOBOT_SAVED_TEXT = '已保存'

/**
 * 与 M12-04 同范围的前端检查。只为了少一次往返；
 * 真正的护栏在后端，前端放行、后端拒绝的路径也必须能显示原文。
 */
export function validatePanelValue(item: Pick<SettingItem, 'kind' | 'min' | 'max' | 'max_len' | 'options'> | null | undefined, raw: unknown): string | null {
  if (!item) return null
  const value = raw === null || raw === undefined ? '' : String(raw)
  if (item.kind === 'int') {
    const text = value.trim()
    if (!/^-?\d+$/.test(text)) return '请输入整数'
    const number = Number(text)
    const min = item.min
    const max = item.max
    if ((min !== null && min !== undefined && number < min) ||
        (max !== null && max !== undefined && number > max)) {
      return '要在 ' + min + ' 到 ' + max + ' 之间'
    }
    return null
  }
  if (item.kind === 'text') {
    const max = item.max_len
    if (max !== null && max !== undefined && value.length > max) {
      return '最多 ' + max + ' 个字符'
    }
    return null
  }
  if (item.kind === 'choice') {
    const allowed = choicesOf(item as SettingItem).map((option) => option.value)
    return allowed.includes(value) ? null : '请选择一个有效值'
  }
  if (item.kind === 'bool') {
    return value === 'true' || value === 'false' ? null : '只能是 true 或 false'
  }
  return null
}

/** 当前值：草稿优先，否则用后端值（null 变空串）。 */
export function valueOf(item: Pick<SettingItem, 'key' | 'value'>, drafts: Record<string, string>): string {
  const stored = drafts[item.key]
  if (stored !== undefined) return stored
  return item.value === null || item.value === undefined ? '' : String(item.value)
}

export function isDirty(item: Pick<SettingItem, 'key' | 'value'>, drafts: Record<string, string>): boolean {
  const original = item.value === null || item.value === undefined ? '' : String(item.value)
  return valueOf(item, drafts) !== original
}

/** 收集改动与校验错误；空对象表示没有改动。 */
export function collectChanges(
  items: SettingItem[] | null | undefined,
  drafts: Record<string, string>,
): { values: Record<string, string>; errors: Record<string, string> } {
  const values: Record<string, string> = {}
  const errors: Record<string, string> = {}
  for (const item of Array.isArray(items) ? items : []) {
    if (!isDirty(item, drafts)) continue
    const raw = valueOf(item, drafts)
    const problem = validatePanelValue(item, raw)
    if (problem) errors[item.key] = problem
    else values[item.key] = raw
  }
  return { values, errors }
}

export function rangeText(item: Pick<SettingItem, 'kind' | 'min' | 'max'> | null | undefined): string | null {
  if (!item || item.kind !== 'int') return null
  if ((item.min === null || item.min === undefined) && (item.max === null || item.max === undefined)) return null
  const min = item.min === null || item.min === undefined ? '—' : item.min
  const max = item.max === null || item.max === undefined ? '—' : item.max
  return '范围 ' + min + ' 到 ' + max
}

export function fieldLabel(item: Pick<SettingItem, 'label' | 'unit' | 'key'>): string {
  const label = item.label || item.key
  return item.unit ? label + '（' + item.unit + '）' : label
}

export function fieldHelp(item: Pick<SettingItem, 'help' | 'kind' | 'min' | 'max'>): string | undefined {
  const range = rangeText(item)
  const help = [item.help, range].filter(Boolean).join('；')
  return help || undefined
}

/* ============================================================
 * 查询与保存
 * ============================================================ */

export const SETTINGS_QUERY_KEY = ['settings'] as const

export function useSettings() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: SETTINGS_QUERY_KEY,
    queryFn: async () => {
      const data = await api.get<SettingsResponse>('/settings')
      return Array.isArray(data?.items) ? data.items : []
    },
    enabled: status === 'authed',
  })
}

/** 保存改过的键。响应是完整的 items，直接替换缓存。 */
export function useSaveSettings() {
  const { api } = useServices()
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (values: Record<string, string>) => api.put<SettingsResponse>('/settings', { values }),
    onSuccess: (data) => {
      if (data && Array.isArray(data.items)) {
        queryClient.setQueryData(SETTINGS_QUERY_KEY, data.items)
      } else {
        void queryClient.invalidateQueries({ queryKey: SETTINGS_QUERY_KEY })
      }
    },
  })
}