/* ZAO 客户端设备（ZAO-03A）：浏览器 cookie 会话下的配对与设备管理数据层。
 *
 * 后端契约（/api/v1，浏览器只接受 cookie；设备 token/API Key 一律不可用）：
 *   POST   /v1/device/pairings                     { name } → { item: { pairing_id, code, expires_at, poll_after_seconds } }
 *   GET    /v1/device/pairings                     → { items: PairingView[] }
 *   POST   /v1/device/pairings/{id}/approve        → { item: { pairing_id, device_id, status: "approved" } }
 *   POST   /v1/device/pairings/{id}/reject         → { item: { pairing_id, status: "rejected" } }
 *   GET    /v1/devices                             → { items: DeviceView[] }
 *   DELETE /v1/devices/{id}                        → { ok: true }
 *
 * 红线：
 * - 配对码只在创建响应里出现一次；本文件不落存储、不写日志、不拼 URL，
 *   只把响应交给一次性弹窗的 React state。
 * - 不展示、不请求设备 token/secret；本页也不调用 client claim/exchange。
 * - 配对与设备 id 都按不透明字符串处理，路径参数必须 encodeURIComponent。
 * - 已知错误码换成稳定安全文案；未知错误不展示服务端原文。
 * - 所有列表以服务端为准；查询键带当前账号标识，切换账号不会沿用旧缓存。 */

import { useQuery } from '@tanstack/react-query'
import { ApiError, apiErrorCode, type Api } from './api'
import { useServices } from './services'

export const DEVICE_PAIRINGS_QUERY_KEY = ['device-pairings'] as const
export const DEVICES_QUERY_KEY = ['devices'] as const

export const DEVICE_NAME_MAX = 80
export const DEFAULT_PAIRING_POLL_SECONDS = 5

export type BadgeTone = 'ok' | 'warn' | 'danger' | 'muted' | 'neutral'

/** 浏览器端只需要展示的状态字段；status 保留原文，未知枚举不崩溃。 */
export interface DevicePairing {
  id: string
  name: string
  status: string
  created_at: number | null
  expires_at: number | null
  device_name: string | null
  platform: string | null
  approved_at: number | null
  consumed_at: number | null
}

export interface CreateDevicePairingResult {
  pairingId: string
  /** 唯一一次明文。只允许存在于创建弹窗的 React state。 */
  code: string
  expiresAt: number | null
  pollAfterSeconds: number
}

export interface ClientDevice {
  id: string
  name: string
  platform: string
  client_version: string
  scopes: string[]
  status: string
  created_at: number | null
  approved_at: number | null
  last_seen_at: number | null
  revoked_at: number | null
  revoke_reason: string | null
}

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

function asNullableText(value: unknown): string | null {
  const text = asText(value)
  return text === '' ? null : text
}

/** Unix 秒；兼容毫秒与 ISO 字符串，无效/空值保持 null。 */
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

function asStringList(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  return value.map(asText).filter((item) => item !== '')
}

function asList(value: unknown): unknown[] {
  const raw = asRecord(value)
  if (raw && Array.isArray(raw.items)) return raw.items
  return Array.isArray(value) ? value : []
}

export function normalizeDevicePairing(value: unknown): DevicePairing {
  const raw = asRecord(value) || {}
  return {
    id: asText(raw.pairing_id) || asText(raw.id),
    name: asText(raw.name),
    status: asText(raw.status),
    created_at: asTimestamp(raw.created_at),
    expires_at: asTimestamp(raw.expires_at),
    device_name: asNullableText(raw.device_name),
    platform: asNullableText(raw.platform),
    approved_at: asTimestamp(raw.approved_at),
    consumed_at: asTimestamp(raw.consumed_at),
  }
}

export function normalizePairingList(value: unknown): DevicePairing[] {
  return asList(value)
    .map(normalizeDevicePairing)
    .filter((item) => item.id !== '')
}

export function normalizeCreatePairingResult(value: unknown): CreateDevicePairingResult {
  const raw = asRecord(asRecord(value)?.item) || asRecord(value) || {}
  return {
    pairingId: asText(raw.pairing_id) || asText(raw.id),
    code: asText(raw.code),
    expiresAt: asTimestamp(raw.expires_at),
    pollAfterSeconds: normalizePollSeconds(raw.poll_after_seconds),
  }
}

export function normalizeClientDevice(value: unknown): ClientDevice {
  const raw = asRecord(value) || {}
  return {
    id: asText(raw.id),
    name: asText(raw.name),
    platform: asText(raw.platform),
    client_version: asText(raw.client_version),
    scopes: asStringList(raw.scopes),
    status: asText(raw.status),
    created_at: asTimestamp(raw.created_at),
    approved_at: asTimestamp(raw.approved_at),
    last_seen_at: asTimestamp(raw.last_seen_at),
    revoked_at: asTimestamp(raw.revoked_at),
    revoke_reason: asNullableText(raw.revoke_reason),
  }
}

export function normalizeDeviceList(value: unknown): ClientDevice[] {
  return asList(value)
    .map(normalizeClientDevice)
    .filter((item) => item.id !== '')
}

export function validateDeviceName(value: string): string | null {
  const name = value.trim()
  if (!name) return '请填写设备名称。'
  if (name.length > DEVICE_NAME_MAX) return '设备名称最多 ' + DEVICE_NAME_MAX + ' 个字符。'
  return null
}

/** 服务端 poll_after_seconds 是秒；缺失/非法回落 5 秒，最多 60 秒。 */
export function normalizePollSeconds(value: unknown): number {
  const seconds = typeof value === 'number' ? value : Number(value)
  if (!Number.isFinite(seconds) || seconds <= 0) return DEFAULT_PAIRING_POLL_SECONDS
  return Math.min(60, Math.max(1, Math.floor(seconds)))
}

export function pairingPollMs(value: unknown): number {
  return normalizePollSeconds(value) * 1000
}

export function hasOpenPairings(items: DevicePairing[] | null | undefined): boolean {
  return (Array.isArray(items) ? items : []).some(
    (item) => item.status === 'pending' || item.status === 'claimed',
  )
}

export function pairingStatusInfo(status: string): { label: string; tone: BadgeTone } {
  switch (status) {
    case 'pending':
      return { label: '等待客户端', tone: 'warn' }
    case 'claimed':
      return { label: '待批准', tone: 'warn' }
    case 'approved':
      return { label: '已批准', tone: 'ok' }
    case 'consumed':
      return { label: '已完成', tone: 'ok' }
    case 'rejected':
      return { label: '已拒绝', tone: 'muted' }
    case 'expired':
      return { label: '已过期', tone: 'muted' }
    default:
      return { label: status || '未知', tone: 'neutral' }
  }
}

export function deviceStatusInfo(status: string): { label: string; tone: BadgeTone } {
  switch (status) {
    case 'active':
      return { label: '已配对', tone: 'ok' }
    case 'pending':
      return { label: '待批准', tone: 'warn' }
    case 'revoked':
      return { label: '已撤销', tone: 'danger' }
    default:
      return { label: status || '未知', tone: 'neutral' }
  }
}

export function platformLabel(platform: string | null | undefined): string {
  switch (platform) {
    case 'desktop':
      return '桌面端'
    case 'mobile':
      return '移动端'
    case null:
    case undefined:
    case '':
      return '—'
    default:
      return platform
  }
}

/** 已知机器码换成稳定文案；网络错误保留可操作提示；未知错误不暴露服务端原文。 */
export function safeDeviceError(error: unknown): string {
  const code = apiErrorCode(error)
  switch (code) {
    case 'pairing_invalid':
      return '配对已失效：可能已过期、已被处理或不存在。请刷新后重试，或重新创建配对码。'
    case 'pairing_rate_limited':
      return '操作过于频繁，请稍后再试。'
    case 'not_found':
      return '设备或配对不存在，可能已被移除。'
    case 'device_revoked':
      return '该设备已撤销，不能再操作。'
    case 'invalid_request':
      return '请求内容不合法，请检查设备名称后重试。'
    case 'internal_error':
      return '服务器暂时无法处理，请稍后重试。'
    default:
      break
  }
  if (error instanceof ApiError) {
    if (error.kind === 'network' || error.kind === 'timeout') return error.display
    if (error.kind === 'http') {
      if (error.status === 401) return '登录已过期，请重新登录。'
      if (error.status === 403) return '没有权限执行该操作。'
      if (error.status === 404) return '设备或配对不存在，可能已被移除。'
      if (error.status === 429) return '操作过于频繁，请稍后再试。'
      if (typeof error.status === 'number' && error.status >= 500) {
        return '服务器暂时无法处理，请稍后重试。'
      }
    }
  }
  return '操作失败，请稍后重试。'
}

export function pairingPath(id?: string): string {
  if (id === undefined || id === null || id === '') return '/v1/device/pairings'
  return '/v1/device/pairings/' + encodeURIComponent(String(id))
}

export function devicePath(id: string): string {
  return '/v1/devices/' + encodeURIComponent(id)
}

export function createDeviceApi(api: Api) {
  return {
    listPairings: async (): Promise<DevicePairing[]> =>
      normalizePairingList(await api.get('/v1/device/pairings')),
    createPairing: async (name: string): Promise<CreateDevicePairingResult> =>
      normalizeCreatePairingResult(await api.post('/v1/device/pairings', { name })),
    approvePairing: async (id: string): Promise<void> => {
      await api.post(pairingPath(id) + '/approve')
    },
    rejectPairing: async (id: string): Promise<void> => {
      await api.post(pairingPath(id) + '/reject')
    },
    listDevices: async (): Promise<ClientDevice[]> =>
      normalizeDeviceList(await api.get('/v1/devices')),
    revokeDevice: async (id: string): Promise<void> => {
      await api.del(devicePath(id))
    },
  }
}

/* 查询键带账号标识：同一浏览器切换账号后不会把上一个账号的设备清单
 * 当成当前账号的数据；挂载时始终向服务端取最新值。 */
export function useDevicePairings(
  accountKey: string,
  enabled: boolean,
  intervalMs: number | false,
) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: [...DEVICE_PAIRINGS_QUERY_KEY, accountKey],
    queryFn: () => createDeviceApi(api).listPairings(),
    enabled: enabled && status === 'authed',
    staleTime: 0,
    retry: false,
    refetchOnMount: 'always',
    refetchInterval: (query) => (hasOpenPairings(query.state.data) ? intervalMs : false),
    refetchIntervalInBackground: false,
  })
}

export function useDevices(accountKey: string, enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: [...DEVICES_QUERY_KEY, accountKey],
    queryFn: () => createDeviceApi(api).listDevices(),
    enabled: enabled && status === 'authed',
    staleTime: 0,
    retry: false,
    refetchOnMount: 'always',
  })
}
