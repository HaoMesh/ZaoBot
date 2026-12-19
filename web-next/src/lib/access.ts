/* 访问页签数据层（F-06c）：TLS 展示、两步验证、会话、IP 白名单。
 *
 * 判据来自 v1 `crates/server/web/js/pages/security/access.js` 与 store.js：
 * 1. TLS 只看 `location.protocol`：HTTP 回环的 isSecureContext 也为 true，
 *    用它判定会把「没开 TLS」误报成「已启用」；页面只展示，不提供开关。
 * 2. 恢复码只在 enable 响应里出现一次；未勾选「我已保存」时对话框不能关闭。
 * 3. 关闭两步验证需要密码 + 6 位验证码（或 10 位恢复码）。
 * 4. 会话删除保留当前会话；踢全部只删其他会话。
 * 5. IP 白名单 GET /settings → `access.allow_cidrs`；保存只提交这个键与当前密码（再认证），
 *    自锁 400 的原文留在输入框旁边。 */

import { useQuery } from '@tanstack/react-query'
import { useServices } from './services'
import { isCidr } from './security'

/* ============================================================
 * TLS（只展示，不改）
 * ============================================================ */

export const TLS_SELFSIGNED_CMD = 'zaobot serve --tls selfsigned'
export const TLS_FILES_CMD =
  'zaobot serve --tls files --tls-cert /etc/zaobot/tls/zaobot.crt --tls-key /etc/zaobot/tls/zaobot.key'
export const TLS_SELFSIGNED_NOTE =
  '自签证书第一次启动时自动生成；浏览器提示「证书不受信任」属于正常现象，确认指纹后继续即可。'
export const TLS_FINGERPRINT_HINT = '证书指纹在面板启动日志里：journalctl -u zaobot | grep -i tls'
export const TLS_SWITCH_ABSENT =
  'TLS 由启动参数 --tls 决定（off / selfsigned / files），这里只展示状态，不提供开关。'

export interface TlsInfo {
  secure: boolean
  protocol: string
  label: string
  tone: 'ok' | 'muted'
  lamp: 'ok' | 'off'
}

/** HTTPS 才是面板真的在终止 TLS。未知/空协议按未启用处理。 */
export function tlsInfo(protocol: string | null | undefined): TlsInfo {
  const value = String(protocol || '')
  const secure = value === 'https:'
  return {
    secure,
    protocol: value,
    label: secure ? '已启用' : '未启用（http）',
    tone: secure ? 'ok' : 'muted',
    lamp: secure ? 'ok' : 'off',
  }
}

/* ============================================================
 * IP 白名单
 * ============================================================ */

export const ALLOW_CIDRS_KEY = 'access.allow_cidrs'
export const ALLOW_LOOPBACK_HINT = '回环地址（127.0.0.1、::1）永远放行，不需要写进名单。'
export const ALLOW_EMPTY_HINT = '留空 = 不限制来源，任何人只要拿到口令就能访问面板。'
export const ALLOW_PROXY_HINT = '配置了可信代理时，按代理转发的真实客户端 IP 判定。'

export interface SettingItem {
  key?: string
  value?: string
  label?: string
  help?: string
  is_default?: boolean
}

export interface SettingsResponse {
  items?: SettingItem[]
}

/** 逗号、空格、换行都算分隔符；提交前归一成「, 」连接，与后端 validate_allow_cidrs 一致。 */
export function normalizeAllowList(value: unknown): string {
  const text = String(value == null ? '' : value)
  return text
    .split(/[,\s]+/)
    .map((part) => part.trim())
    .filter(Boolean)
    .join(', ')
}

/** 从 GET /settings 的 items 里取白名单当前值；缺失按空串。 */
export function allowListValueFromItems(items: SettingItem[] | null | undefined): string {
  const list = Array.isArray(items) ? items : []
  const item = list.find((entry) => entry && entry.key === ALLOW_CIDRS_KEY)
  return item && typeof item.value === 'string' ? item.value : ''
}

export interface AllowValidation {
  normalized: string
  error: string | null
}

/** 前端只挡明显错误；回环、空名单与代理语义的最终判据在后端。 */
export function validateAllowList(value: unknown): AllowValidation {
  const raw = String(value == null ? '' : value)
  const tokens = raw.split(/[,\s]+/).map((part) => part.trim()).filter(Boolean)
  for (let index = 0; index < tokens.length; index += 1) {
    const message = isCidr(tokens[index])
    if (message) return { normalized: normalizeAllowList(raw), error: '第 ' + (index + 1) + ' 项「' + tokens[index] + '」：' + message }
  }
  return { normalized: normalizeAllowList(raw), error: null }
}

/* ============================================================
 * 两步验证
 * ============================================================ */

export const RECOVERY_CODE_COUNT = 10

export interface TotpStatus {
  enabled?: boolean
  recovery_left?: number | null
}

export function normalizeCode(value: unknown): string {
  return String(value == null ? '' : value)
    .replace(/[\s-]+/g, '')
    .toUpperCase()
}

/** 登录第二步与「关闭两步验证」接受 6 位数字或 10 位恢复码。 */
export function isAnyTotpCode(value: unknown): boolean {
  const code = normalizeCode(value)
  return /^\d{6}$/.test(code) || /^[A-Z2-9]{10}$/.test(code)
}

/** 启用两步验证只接受当前 6 位 TOTP 码。 */
export function totpDigits(value: unknown): string {
  return normalizeCode(value)
}

export function recoveryCodesText(codes: unknown): string {
  const list = Array.isArray(codes) ? codes.map((code) => String(code)) : []
  return list.length ? list.join('\n') + '\n' : ''
}

/** 恢复码用 data URI 下载，避免 Blob 在部分环境里不可用。 */
export function recoveryDownloadHref(codes: unknown): string {
  return 'data:text/plain;charset=utf-8,' + encodeURIComponent(recoveryCodesText(codes))
}

/* ============================================================
 * 会话
 * ============================================================ */

export interface SessionItem {
  id?: string
  created_at?: number
  last_seen_at?: number
  ip?: string
  user_agent?: string
  current?: boolean
}

export interface SessionsResponse {
  items?: SessionItem[]
}

export interface SessionRow {
  id: string
  created_at: number | undefined
  last_seen_at: number | undefined
  ip: string
  user_agent: string
  current: boolean
  key: string
}

export function truncateUserAgent(value: unknown, max = 48): string {
  const text = String(value == null ? '' : value)
  if (text.length <= max) return text
  return text.slice(0, Math.max(1, max - 1)) + '…'
}

export function sessionRows(items: SessionItem[] | null | undefined): SessionRow[] {
  const list = Array.isArray(items) ? items : []
  return list.map((item, index) => ({
    id: String((item && item.id) || ''),
    created_at: item && item.created_at,
    last_seen_at: item && item.last_seen_at,
    ip: item && item.ip ? String(item.ip) : '',
    user_agent: item && item.user_agent ? String(item.user_agent) : '',
    current: Boolean(item && item.current),
    key: String((item && item.id) || 'session-' + index),
  }))
}

export function otherSessionCount(items: SessionItem[] | null | undefined): number {
  return sessionRows(items).filter((item) => !item.current).length
}

function pad2(value: number): string {
  return String(value).padStart(2, '0')
}

/** 本地时区的绝对时间（秒级时间戳）。 */
export function formatDateTime(tsSecs: number | undefined): string {
  const value = Number(tsSecs)
  if (!Number.isFinite(value) || value <= 0) return '—'
  const date = new Date(value * 1000)
  return (
    date.getFullYear() + '-' + pad2(date.getMonth() + 1) + '-' + pad2(date.getDate())
    + ' ' + pad2(date.getHours()) + ':' + pad2(date.getMinutes()) + ':' + pad2(date.getSeconds())
  )
}

/** 相对时间（秒级时间戳）；与 v1 的 Time 组件同口径。 */
export function relativeTime(tsSecs: number | undefined, nowSecs = Math.floor(Date.now() / 1000)): string {
  const value = Number(tsSecs)
  if (!Number.isFinite(value) || value <= 0) return '—'
  const diff = Math.max(0, Math.floor(nowSecs - value))
  if (diff < 60) return '刚刚'
  if (diff < 3600) return Math.floor(diff / 60) + ' 分钟前'
  if (diff < 86400) return Math.floor(diff / 3600) + ' 小时前'
  return Math.floor(diff / 86400) + ' 天前'
}

/* ============================================================
 * 查询钩子
 * ============================================================ */

export function useTotpStatus(active: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['access', 'totp'],
    queryFn: () => api.get<TotpStatus>('/auth/totp/status'),
    enabled: status === 'authed' && active,
    retry: false,
    staleTime: 0,
  })
}

export function useSessions(active: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['access', 'sessions'],
    queryFn: () => api.get<SessionsResponse>('/auth/sessions'),
    enabled: status === 'authed' && active,
    retry: false,
    staleTime: 0,
  })
}

export function useAccessSettings(active: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['access', 'settings'],
    queryFn: () => api.get<SettingsResponse>('/settings'),
    enabled: status === 'authed' && active,
    retry: false,
    staleTime: 0,
  })
}