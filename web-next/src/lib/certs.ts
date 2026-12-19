/* 证书库数据层（M16-03 / F-18）。
 *
 * 契约（docs/tasks/M16-03-证书库.md 修订）：
 *   GET  /api/certs → { items: [{ id,name,domain,source,not_after,days_left,
 *                                  fingerprint,usable,in_use_by:[domain],
 *                                  cert_path,key_path }] }
 * 证书路径只从接口读，前端不拼任何路径（详情页写 spec.https.files 时也一样）。
 * days_left 直接用接口值；日期差不在前端推算。 */

import { useQuery } from '@tanstack/react-query'
import { useServices } from './services'

export type CertSource = 'upload' | 'path' | 'acme'

export interface Cert {
  id: string
  name: string
  domain: string
  source: CertSource | string
  /** unix 秒或 `YYYY-MM-DD` 字符串，两种形态都见过；显示统一走 notAfterText。 */
  not_after: number | string
  /** 剩余天数，可以是负数；只用这个值判断色阶。 */
  days_left: number
  fingerprint: string
  usable: boolean
  /** usable=false 时后端列出缺失的文件：'cert' / 'key'。旧接口可能没有。 */
  missing?: string[]
  in_use_by?: string[]
  cert_path?: string
  key_path?: string
}

export interface CertsResponse {
  items: Cert[]
}

export const CERT_SOURCE_LABELS: Record<string, string> = {
  upload: '上传',
  path: '宿主路径',
  acme: '面板签发',
}

export function certSourceLabel(source: unknown): string {
  const key = String(source == null ? '' : source)
  return CERT_SOURCE_LABELS[key] || key || '—'
}

export type CertTone = 'warn' | 'danger' | null

/** 到期色阶：<0 danger，<30 warn。只用接口的 days_left。 */
export function daysTone(daysLeft: unknown): CertTone {
  const days = Number(daysLeft)
  if (!Number.isFinite(days)) return null
  if (days < 0) return 'danger'
  if (days < 30) return 'warn'
  return null
}

function pad2(value: number): string {
  return String(value).padStart(2, '0')
}

/** not_after 可以是 unix 秒或日期字符串；只取日期部分。 */
export function notAfterText(value: number | string | null | undefined): string {
  if (value == null || value === '') return '—'
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) return '—'
    const date = new Date(value * 1000)
    return date.getFullYear() + '-' + pad2(date.getMonth() + 1) + '-' + pad2(date.getDate())
  }
  const text = String(value).trim()
  if (/^\d{4}-\d{2}-\d{2}/.test(text)) return text.slice(0, 10)
  if (/^\d+$/.test(text)) return notAfterText(Number(text))
  return text
}

/** `2027-03-01（剩余 120 天）`；过期写「已过期 N 天」。 */
export function expiryText(cert: Pick<Cert, 'not_after' | 'days_left'>): string {
  const date = notAfterText(cert.not_after)
  const days = Number(cert.days_left)
  if (!Number.isFinite(days)) return date
  if (days < 0) return date + '（已过期 ' + Math.abs(days) + ' 天）'
  return date + '（剩余 ' + days + ' 天）'
}

export function certCertPath(cert: Cert | null | undefined): string | null {
  const value = cert && cert.cert_path ? String(cert.cert_path) : ''
  return value || null
}

export function certKeyPath(cert: Cert | null | undefined): string | null {
  const value = cert && cert.key_path ? String(cert.key_path) : ''
  return value || null
}

export function hasPaths(cert: Cert | null | undefined): boolean {
  return Boolean(certCertPath(cert) && certKeyPath(cert))
}

/**
 * usable=false 的徽标文案。后端 missing 给 ['cert'] / ['key'] / 两者；
 * 旧接口没有 missing 时退回通用「文件不存在」，不猜是哪一份。
 */
export function missingFilesText(cert: Pick<Cert, 'usable' | 'missing'> | null | undefined): string {
  if (!cert || cert.usable) return ''
  const missing = Array.isArray(cert.missing) ? cert.missing.map((item) => String(item)) : []
  const certMissing = missing.includes('cert')
  const keyMissing = missing.includes('key')
  if (certMissing && keyMissing) return '证书和私钥都不存在'
  if (certMissing) return '证书文件不存在'
  if (keyMissing) return '私钥文件不存在'
  return '文件不存在'
}

/** 用两个路径在证书库里找记录（详情页现状卡用）。 */
export function findCertByPaths(
  certs: Cert[] | null | undefined,
  certPath: string | null | undefined,
  keyPath: string | null | undefined,
): Cert | null {
  if (!certPath) return null
  const list = Array.isArray(certs) ? certs : []
  const exact = list.find((cert) => cert.cert_path === certPath && (!keyPath || cert.key_path === keyPath))
  if (exact) return exact
  return list.find((cert) => cert.cert_path === certPath) || null
}

export function useCerts(enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['certs', 'list'],
    queryFn: () => api.get<CertsResponse>('/certs'),
    enabled: status === 'authed' && enabled,
    staleTime: 0,
    retry: false,
  })
}
