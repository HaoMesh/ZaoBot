/* 面板整体备份（设置 → 备份）：类型、防御性归一、查询与动作。
 *
 * 后端契约见 crates/server/src/routes_backup.rs：
 *   GET    /api/backups
 *   POST   /api/backups
 *   POST   /api/backups/{file}/verify
 *   POST   /api/backups/{file}/download   → {url, expires_in}
 *   DELETE /api/backups/{file}
 *
 * 恢复故意没有 Web 接口：恢复要整体替换数据目录，必须停面板后走
 * `zaobot restore`。前端只生成命令，按钮不调用任何恢复 API。 */

import { useQuery } from '@tanstack/react-query'
import type { Api } from './api'
import { useServices } from './services'
import { formatTimestamp } from './env'

export const ZAOBOT_BACKUPS_QUERY_KEY = ['backups', 'zaobot'] as const

export interface ZaoBotBackup {
  file: string
  bytes: number
  modified_at: number
}

export interface ZaoBotBackupList {
  dir: string
  data_dir: string
  items: ZaoBotBackup[]
  truncated: boolean
  warning: string
}

export interface ZaoBotBackupCreateResult {
  file: string
  bytes: number
  sha256: string
  schema_version: number
  created_at: string
  total_files: number
  weak_passphrase: boolean
  checkpoint_waited: boolean
}

export interface ZaoBotBackupCount {
  name: string
  count: number
}

export interface ZaoBotBackupInspection {
  file: string
  bytes: number
  sha256: string
  schema_version: number
  total_files: number
  created_at: string
  hostname: string
  zaobot_version: string
  counts: ZaoBotBackupCount[]
}

export interface DownloadTicket {
  url: string
  expires_in: number
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function asNumber(value: unknown, fallback = 0): number {
  const number = typeof value === 'number' ? value : Number(value)
  return Number.isFinite(number) && number >= 0 ? number : fallback
}

function asText(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

/** 只接受后端生成的名字；异常条目直接丢弃，不把任意字符串渲染成操作目标。 */
export function isBackupFile(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.length <= 255 &&
    value.startsWith('zaobot-backup-') &&
    value.endsWith('.zaobotbackup') &&
    !value.includes('/') &&
    !value.includes('\\') &&
    !value.includes('\0')
  )
}

export function normalizeBackupItems(value: unknown): ZaoBotBackup[] {
  if (!Array.isArray(value)) return []
  const items: ZaoBotBackup[] = []
  for (const raw of value) {
    const item = asRecord(raw)
    if (!item || !isBackupFile(item.file)) continue
    items.push({
      file: item.file,
      bytes: asNumber(item.bytes),
      modified_at: asNumber(item.modified_at),
    })
  }
  return items
}

export function normalizeZaobotBackupList(value: unknown): ZaoBotBackupList {
  const raw = asRecord(value)
  return {
    dir: asText(raw?.dir),
    data_dir: asText(raw?.data_dir),
    items: normalizeBackupItems(raw?.items),
    truncated: raw?.truncated === true,
    warning: asText(raw?.warning),
  }
}

export function normalizeBackupInspection(value: unknown): ZaoBotBackupInspection {
  const raw = asRecord(value) || {}
  const counts = Array.isArray(raw.counts)
    ? raw.counts
        .map(asRecord)
        .filter((item): item is Record<string, unknown> => Boolean(item))
        .map((item) => ({ name: asText(item.name), count: asNumber(item.count) }))
        .filter((item) => item.name !== '')
    : []
  return {
    file: asText(raw.file),
    bytes: asNumber(raw.bytes),
    sha256: asText(raw.sha256),
    schema_version: asNumber(raw.schema_version),
    total_files: asNumber(raw.total_files),
    created_at: asText(raw.created_at),
    hostname: asText(raw.hostname),
    zaobot_version: asText(raw.zaobot_version),
    counts,
  }
}

export function backupSizeText(bytes: unknown): string {
  const value = asNumber(bytes)
  if (value < 1024) return value + ' B'
  const units = ['KB', 'MB', 'GB', 'TB']
  let size = value / 1024
  let unit = 0
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024
    unit += 1
  }
  return size.toFixed(size >= 10 ? 0 : 1) + ' ' + units[unit]
}

export function backupTimeText(modifiedAt: unknown): string {
  return formatTimestamp(asNumber(modifiedAt) || null)
}

/** 最近一次备份的提示：供页面顶部说明与测试共用。 */
export function latestBackupHint(items: ZaoBotBackup[], nowMs = Date.now()): string {
  if (!items.length) return '还没有面板完整备份。建议先创建一份并下载到另一台机器。'
  const newest = items.reduce((latest, item) =>
    item.modified_at > latest.modified_at ? item : latest,
  )
  if (!newest.modified_at) return '备份时间未知。'
  const days = Math.floor((nowMs / 1000 - newest.modified_at) / 86400)
  if (days <= 0) return '最近一次备份是今天创建的。'
  return '最近一次备份在 ' + days + ' 天前，建议定期创建并异地保存。'
}

function quoteShell(value: string): string {
  return "'" + value.replace(/'/g, "'\\''") + "'"
}

/** 停机恢复命令。恢复器会先拿数据目录锁，面板仍在跑时直接拒绝。 */
export function restoreCommands(
  dataDir: string,
  dir: string,
  file: string,
): string[] {
  const archive = dir.replace(/\/+$/, '') + '/' + file
  return [
    'sudo systemctl stop zaobot',
    'sudo /usr/local/bin/zaobot restore ' + quoteShell(archive) + ' --data-dir ' + quoteShell(dataDir),
    'sudo systemctl start zaobot',
  ]
}

export function usePanelBackups() {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ZAOBOT_BACKUPS_QUERY_KEY,
    queryFn: async () => normalizeZaobotBackupList(await api.get('/backups')),
    enabled: status === 'authed',
  })
}

export async function createPanelBackup(
  api: Api,
  password: string,
  passphrase: string,
): Promise<ZaoBotBackupCreateResult> {
  const raw = asRecord(
    await api.post('/backups', { password, passphrase }, { timeoutMs: 0 }),
  ) || {}
  return {
    file: asText(raw.file),
    bytes: asNumber(raw.bytes),
    sha256: asText(raw.sha256),
    schema_version: asNumber(raw.schema_version),
    created_at: asText(raw.created_at),
    total_files: asNumber(raw.total_files),
    weak_passphrase: raw.weak_passphrase === true,
    checkpoint_waited: raw.checkpoint_waited === true,
  }
}

export async function verifyPanelBackup(
  api: Api,
  file: string,
  passphrase: string,
  password: string,
): Promise<ZaoBotBackupInspection> {
  const body = { passphrase, password }
  return normalizeBackupInspection(
    await api.post(
      '/backups/' + encodeURIComponent(file) + '/verify',
      body,
      { timeoutMs: 0 },
    ),
  )
}

export async function requestBackupDownload(
  api: Api,
  file: string,
  password: string,
): Promise<DownloadTicket> {
  const raw = asRecord(
    await api.post(
      '/backups/' + encodeURIComponent(file) + '/download',
      { password },
    ),
  ) || {}
  const url = asText(raw.url)
  if (!url.startsWith('/api/backups/')) {
    throw new Error('下载地址无效')
  }
  return { url, expires_in: asNumber(raw.expires_in) }
}

/** 用同源隐藏 iframe 承接附件响应：下载失败只影响 iframe，不会把 SPA 顶成
 * JSON 错误页，也不写 window.location。响应头触发下载后移除节点。 */
export function startBackupDownload(url: string): void {
  if (typeof document === 'undefined') return
  const frame = document.createElement('iframe')
  frame.hidden = true
  frame.setAttribute('aria-hidden', 'true')
  frame.setAttribute('data-role', 'backup-download')
  frame.title = '备份下载'
  frame.style.display = 'none'
  frame.src = url
  document.body.appendChild(frame)
  // 附件响应通常不会触发 load；load/超时都清理，避免 iframe 长期残留。
  frame.addEventListener('load', () => frame.remove(), { once: true })
  window.setTimeout(() => frame.remove(), 60_000)
}

export async function deletePanelBackup(
  api: Api,
  file: string,
  password: string,
): Promise<void> {
  await api.del('/backups/' + encodeURIComponent(file), {
    password,
    confirm: file,
  })
}
