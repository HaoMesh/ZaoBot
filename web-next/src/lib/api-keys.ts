/* 公开 API Key（ADR-044，设置 → API）：类型、防御性归一、文案与查询。
 *
 * 后端契约（crates/server 的 /api/api-keys）：
 *   GET    /api/api-keys        → { items: ApiKeyRow[] }
 *   POST   /api/api-keys        → { item, key }（key 是唯一一次明文）
 *   DELETE /api/api-keys/{id}   → { ok: true }（软撤销）
 *
 * 红线：
 * - 列表接口永不返回明文或哈希；本文件也不把明文写进 localStorage /
 *   sessionStorage，只有创建响应把 key 交给一次性弹窗。
 * - 时间戳按 Unix 秒处理（后端数据库是 INTEGER）；兼容 ISO 字符串输入，
 *   null 保持 null，绝不把「永不过期」伪造成 0 或当前时间。
 * - scopes 只保留已知值（read / backups / propose / execute）；未知 scope 不猜测、不展示。 */

import { useQuery } from '@tanstack/react-query'
import type { Api } from './api'
import { useServices } from './services'
import { formatTimestamp } from './env'

export const API_KEYS_QUERY_KEY = ['api-keys'] as const

export const API_KEY_SCOPES = ['read', 'backups', 'propose', 'execute'] as const
export type ApiKeyScope = (typeof API_KEY_SCOPES)[number]

/** 作用域在创建对话框里的完整说明；列表徽标用短名 + title。 */
export const API_KEY_SCOPE_LABELS: Record<ApiKeyScope, string> = {
  read: '读取概览/站点/应用/数据库来源/运行时/运行记录',
  backups: '触发站点备份/数据库导出并读取运行记录',
  propose: '提议剧本（只能创建提案，不能执行/批准/拒绝）',
  execute: '执行低风险剧本（非危险、无敏感参数、无需再认证）',
}

export const API_KEY_SCOPE_SHORT: Record<ApiKeyScope, string> = {
  read: '读取',
  backups: '备份',
  propose: '提议',
  execute: '执行低风险剧本',
}

export const API_KEY_EXPIRY_DAYS = [30, 90, 365, 0] as const
export type ApiKeyExpiryDays = (typeof API_KEY_EXPIRY_DAYS)[number]
export const DEFAULT_API_KEY_EXPIRY_DAYS: ApiKeyExpiryDays = 90
export const API_KEY_NAME_MAX = 64

export interface ApiKey {
  id: string
  name: string
  prefix: string
  scopes: ApiKeyScope[]
  /** Unix 秒；null = 后端没给（created_at 不应为 null）。 */
  created_at: number | null
  created_by: string
  last_used_at: number | null
  last_used_ip: string
  expires_at: number | null
  revoked_at: number | null
}

export interface ApiKeysResponse {
  items: ApiKey[]
}

export interface CreateApiKeyInput {
  name: string
  scopes: ApiKeyScope[]
  expires_in_days: ApiKeyExpiryDays | number
  password: string
}

export interface CreateApiKeyResult {
  item: ApiKey
  /** 唯一一次明文。只允许存在于一次性弹窗的 React state。 */
  key: string
}

export type ApiKeyStatus = 'active' | 'revoked' | 'expired'

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function asText(value: unknown): string {
  if (typeof value === 'string') return value
  if (typeof value === 'number' && Number.isFinite(value)) return String(value)
  return ''
}

/** 后端可能给 Unix 秒、毫秒或 ISO 字符串；统一成秒，无效/空值保持 null。 */
function asTimestamp(value: unknown): number | null {
  if (value === null || value === undefined || value === '') return null
  if (typeof value === 'number') {
    if (!Number.isFinite(value) || value <= 0) return null
    return Math.floor(value > 1e12 ? value / 1000 : value)
  }
  if (typeof value === 'string') {
    const text = value.trim()
    if (!text) return null
    if (/^\d+(?:\.\d+)?$/.test(text)) return asTimestamp(Number(text))
    const parsed = Date.parse(text)
    return Number.isFinite(parsed) ? Math.floor(parsed / 1000) : null
  }
  return null
}

/** scopes 既接受数组，也接受后端 JSON 字符串；未知值一律丢掉并去重。 */
export function normalizeApiKeyScopes(value: unknown): ApiKeyScope[] {
  let raw: unknown[] = []
  if (Array.isArray(value)) {
    raw = value
  } else if (typeof value === 'string') {
    const text = value.trim()
    if (!text) return []
    if (text.startsWith('[')) {
      try {
        const parsed: unknown = JSON.parse(text)
        raw = Array.isArray(parsed) ? parsed : []
      } catch {
        raw = []
      }
    } else {
      raw = text.split(',')
    }
  }
  const scopes: ApiKeyScope[] = []
  for (const entry of raw) {
    const scope = typeof entry === 'string' ? entry.trim() : ''
    if (!(API_KEY_SCOPES as readonly string[]).includes(scope)) continue
    const known = scope as ApiKeyScope
    if (!scopes.includes(known)) scopes.push(known)
  }
  return scopes
}

export function normalizeApiKey(value: unknown): ApiKey {
  const raw = asRecord(value) || {}
  return {
    id: asText(raw.id),
    name: asText(raw.name),
    prefix: asText(raw.prefix),
    scopes: normalizeApiKeyScopes(raw.scopes),
    created_at: asTimestamp(raw.created_at),
    created_by: asText(raw.created_by),
    last_used_at: asTimestamp(raw.last_used_at),
    last_used_ip: asText(raw.last_used_ip),
    expires_at: asTimestamp(raw.expires_at),
    revoked_at: asTimestamp(raw.revoked_at),
  }
}

export function normalizeApiKeysResponse(value: unknown): ApiKeysResponse {
  const raw = asRecord(value) || {}
  const list = Array.isArray(raw.items) ? raw.items : Array.isArray(value) ? value : []
  return {
    items: list
      .map(normalizeApiKey)
      .filter((item) => item.id !== ''),
  }
}

export function normalizeCreateApiKeyResult(value: unknown): CreateApiKeyResult {
  const raw = asRecord(value) || {}
  return {
    item: normalizeApiKey(raw.item),
    key: asText(raw.key),
  }
}

/** 状态判定：撤销优先；到期按秒比较（等于当前秒即已过期）。 */
export function apiKeyStatus(
  key: Pick<ApiKey, 'revoked_at' | 'expires_at'>,
  nowMs = Date.now(),
): ApiKeyStatus {
  if (key.revoked_at != null && key.revoked_at > 0) return 'revoked'
  const nowSeconds = Math.floor(nowMs / 1000)
  if (key.expires_at != null && key.expires_at > 0 && key.expires_at <= nowSeconds) {
    return 'expired'
  }
  return 'active'
}

/** 列表里只显示可识别的前缀：`zb_<prefix>…`，永不拼出 secret。 */
export function apiKeyPrefixText(prefix: unknown): string {
  const text = asText(prefix).trim()
  return text ? 'zb_' + text + '…' : '—'
}

export function expiryText(expiresAt: unknown, nowMs = Date.now()): string {
  const at = asTimestamp(expiresAt)
  if (at == null) return '永不过期'
  if (at <= Math.floor(nowMs / 1000)) return '已过期 · ' + formatTimestamp(at)
  return formatTimestamp(at) + ' 到期'
}

export function lastUsedText(lastUsedAt: unknown, lastUsedIp: unknown): string {
  const at = asTimestamp(lastUsedAt)
  if (at == null) return '从未使用'
  const time = formatTimestamp(at)
  const ip = asText(lastUsedIp).trim()
  return ip ? time + ' · ' + ip : time
}

export function scopeLabels(scopes: readonly ApiKeyScope[]): string[] {
  return scopes.map((scope) => API_KEY_SCOPE_LABELS[scope])
}

/* ============================================================
 * 查询与动作
 * ============================================================ */

/** 只有已登录且页签处于激活状态才请求；列表永远以服务端为准。 */
export function useApiKeys(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: API_KEYS_QUERY_KEY,
    queryFn: async () => normalizeApiKeysResponse(await api.get('/api-keys')),
    enabled: enabled && status === 'authed',
    staleTime: 0,
    retry: false,
  })
}

export async function createApiKey(
  api: Api,
  input: CreateApiKeyInput,
): Promise<CreateApiKeyResult> {
  const data = await api.post('/api-keys', {
    name: input.name,
    scopes: input.scopes,
    expires_in_days: input.expires_in_days,
    password: input.password,
  })
  return normalizeCreateApiKeyResult(data)
}

/** 软撤销；不发送密码（紧急撤销要尽量快）。 */
export async function revokeApiKey(api: Api, id: string): Promise<void> {
  await api.del('/api-keys/' + encodeURIComponent(id))
}
