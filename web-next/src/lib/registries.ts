/* Docker 仓库登录凭据（ADR-024 §2.3 的后续能力）：
 * - GET    /api/registries                 列表（永不返回密码）
 * - POST   /api/registries                 添加（host/username/password/current_password）
 * - PUT    /api/registries/{id}            修改（username/password 可选，password 留空保持）
 * - POST   /api/registries/{id}/logout     退出登录（current_password）
 *
 * 这里只发请求，不把密码写进 URL、查询键、localStorage 或任何日志；
 * 面板写的是 Docker 凭据（docker login），不改写 daemon.json。 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import type { Api } from './api'
import { formatDateTime } from './automation'
import type { ItemsResponse } from './containers'
import { useServices } from './services'

export interface RegistryItem {
  id: string | number
  host: string
  username: string
  created_at?: unknown
  updated_at?: unknown
}

export type RegistriesResponse = ItemsResponse<RegistryItem>

/** 列表只在该页签挂载时拉取；密码等敏感字段不在响应里。 */
export function useRegistries(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['containers', 'registries'],
    queryFn: () => api.get<RegistriesResponse>('/registries'),
    enabled: status === 'authed' && enabled,
    placeholderData: keepPreviousData,
    retry: false,
  })
}

export interface RegistryCreateBody {
  host: string
  username: string
  password: string
  current_password: string
}

export interface RegistryUpdateBody {
  username: string
  /** 留空表示保持现有密码（不传该字段）。 */
  password?: string
  current_password: string
}

export function createRegistry(api: Api, body: RegistryCreateBody) {
  return api.post<{ item?: RegistryItem }>('/registries', body)
}

export function updateRegistry(api: Api, id: string | number, body: RegistryUpdateBody) {
  return api.put<{ item?: RegistryItem }>('/registries/' + encodeURIComponent(String(id)), body)
}

export function logoutRegistry(api: Api, id: string | number, currentPassword: string) {
  return api.post<{ ok?: boolean }>(
    '/registries/' + encodeURIComponent(String(id)) + '/logout',
    { current_password: currentPassword },
  )
}

/** 仓库地址只接受 host 或 host:port：不带协议、路径、账号，也不含空白。 */
export function registryHostError(host: unknown): string | null {
  const text = host == null ? '' : String(host).trim()
  if (!text) return '仓库地址不能为空。'
  if (text.length > 255) return '仓库地址过长（最多 255 个字符）。'
  if (/\s/.test(text)) return '仓库地址不能包含空白。'
  if (text.includes('://')) return '只填 host[:port]，不要带 http:// 或 https://。'
  if (text.includes('/')) return '只填 host[:port]，不要带路径。'
  if (text.includes('@')) return '只填 host[:port]，不要带账号。'
  const match = /^([A-Za-z0-9][A-Za-z0-9.-]*)(?::(\d{1,5}))?$/.exec(text)
  if (!match) return '仓库地址必须是 host 或 host:port。'
  if (match[1].includes('..')) return '仓库地址不合法。'
  const port = match[2]
  if (port != null) {
    const value = Number(port)
    if (value < 1 || value > 65535) return '端口必须在 1–65535 之间。'
  }
  return null
}

export function registryUsernameError(username: unknown): string | null {
  const text = username == null ? '' : String(username).trim()
  if (!text) return '用户名不能为空。'
  if (text.length > 255) return '用户名过长（最多 255 个字符）。'
  return null
}

export function registryPasswordError(password: unknown): string | null {
  return password == null || String(password) === '' ? '密码不能为空。' : null
}

export function registryCurrentPasswordError(password: unknown): string | null {
  return password == null || String(password) === '' ? '请输入当前密码。' : null
}

/** created_at/updated_at 兼容 Unix 秒、Unix 毫秒与 ISO 字符串；读不出时显示 —。 */
function timestampSeconds(value: unknown): number | null {
  if (typeof value === 'number' && Number.isFinite(value) && value > 0) {
    return value > 100_000_000_000 ? Math.floor(value / 1000) : value
  }
  if (typeof value === 'string' && value.trim() !== '') {
    const numeric = Number(value)
    if (Number.isFinite(numeric) && numeric > 0) {
      return numeric > 100_000_000_000 ? Math.floor(numeric / 1000) : numeric
    }
    const parsed = Date.parse(value)
    if (Number.isFinite(parsed)) return Math.floor(parsed / 1000)
  }
  return null
}

export function registryTimeText(value: unknown): string {
  const seconds = timestampSeconds(value)
  return seconds == null ? '—' : formatDateTime(seconds)
}