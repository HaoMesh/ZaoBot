/* 系统身份数据层：时区列表、主机名/时区校验与保存。
 *
 * 主机名与时区是整机状态，保存必须再输入当前密码；接口只接受 zoneinfo 中
 * 真实存在的时区，前端只做同样的字符/长度检查，最终以后端为准。 */

import { useQuery } from '@tanstack/react-query'
import type { Api } from './api'
import { useServices } from './services'

export interface TimezonesResponse {
  items?: unknown
  note?: string | null
}

function asText(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

/** 只保留形如 Area/City、UTC、Etc/GMT+8 的名字；异常条目直接丢弃。 */
export function normalizeTimezones(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  const out: string[] = []
  for (const raw of value) {
    const zone = asText(raw).trim()
    if (!zone || zone.length > 128 || zone.startsWith('/') || zone.endsWith('/')) continue
    if (zone.split('/').some((part) => !part || part === '.' || part === '..' || !/^[A-Za-z0-9_+-]+$/.test(part))) {
      continue
    }
    if (!out.includes(zone)) out.push(zone)
  }
  return out.sort()
}

export function hostnameError(value: unknown): string | null {
  const name = asText(value).trim()
  if (!name) return '主机名不能为空'
  if (name.length > 253) return '主机名不能超过 253 个字符'
  if (name.startsWith('.') || name.endsWith('.') || name.includes('..')) {
    return '主机名不能以点开头/结尾，也不能包含连续的点'
  }
  for (const label of name.split('.')) {
    if (!label || label.length > 63) return '主机名的每个标签必须为 1..63 个字符'
    if (label.startsWith('-') || label.endsWith('-')) return '主机名标签不能以连字符开头或结尾'
    if (!/^[A-Za-z0-9-]+$/.test(label)) return '主机名只允许字母、数字、连字符与点'
  }
  return null
}

export function timezoneError(value: unknown): string | null {
  const zone = asText(value).trim()
  if (!zone) return '时区不能为空'
  if (zone.length > 128) return '时区名不能超过 128 个字符'
  if (zone.startsWith('/') || zone.endsWith('/') || zone.includes('//')) {
    return '时区名不能以斜杠开头/结尾，也不能包含连续斜杠'
  }
  if (zone.split('/').some((part) => !part || part === '.' || part === '..' || !/^[A-Za-z0-9_+-]+$/.test(part))) {
    return '时区名只允许字母、数字、_ + - 与 /'
  }
  return null
}

export const TIMEZONES_QUERY_KEY = ['system', 'timezones'] as const

export function useTimezones(enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: TIMEZONES_QUERY_KEY,
    queryFn: async () => {
      const raw = await api.get<TimezonesResponse>('/system/timezones')
      return {
        items: normalizeTimezones(raw?.items),
        note: asText(raw?.note) || null,
      }
    },
    enabled: status === 'authed' && enabled,
    staleTime: 60_000,
    retry: false,
  })
}

export async function saveHostname(api: Api, hostname: string, password: string): Promise<void> {
  await api.put('/system/hostname', { hostname, password })
}

export async function saveTimezone(api: Api, timezone: string, password: string): Promise<void> {
  await api.put('/system/timezone', { timezone, password })
}
