/* 站点详情扩展数据层（M16-05 / M16-06 / F-18）：日志、备份、片段与页签归一。
 *
 * 契约见 docs/tasks/M16-05-站点日志与片段.md、M16-06-站点备份与恢复.md：
 *   GET  /api/sites/{domain}/logs?kind=access|error&lines=200 → {text,size,rotated_size}
 *   POST /api/sites/{domain}/logs/clear {kind, confirm}
 *   GET  /api/sites/{domain}/backups → {items:[{file,bytes,created_at}]}
 *   POST /api/sites/{domain}/backups → {run}
 *   POST /api/sites/{domain}/restore {file} → {run}
 *   DELETE /api/sites/{domain}/backups/{file} {confirm}
 *   GET  /api/snippets → {items:[{name,bytes,modified_at,used_by}]}
 *   GET  /api/snippets/{name} → {name, content}
 *   PUT  /api/snippets/{name} {content}
 *   DELETE /api/snippets/{name} {confirm}
 *
 * 日志页签自己的 queryKey 带 kind（切换重新请求）；所有钩子都由调用方用
 * enabled 控制懒加载——只有激活的页签才挂组件。 */

import { useQuery } from '@tanstack/react-query'
import { useServices } from './services'

/* ---------- 页签（URL 即状态） ---------- */

export const SITE_DETAIL_TABS = [
  { id: 'overview', label: '概览' },
  { id: 'https', label: 'HTTPS' },
  { id: 'logs', label: '日志' },
  { id: 'backup', label: '备份' },
  { id: 'snippets', label: '片段' },
] as const

export type SiteDetailTab = (typeof SITE_DETAIL_TABS)[number]['id']

export const DEFAULT_SITE_TAB: SiteDetailTab = 'overview'

export function normalizeSiteTab(value: unknown): SiteDetailTab {
  const text = value == null ? '' : String(value).trim().toLowerCase()
  const found = SITE_DETAIL_TABS.find((tab) => tab.id === text)
  return found ? found.id : DEFAULT_SITE_TAB
}

/* ---------- 展示格式 ---------- */

export function formatBytes(bytes: unknown): string {
  const value = Number(bytes)
  if (!Number.isFinite(value) || value < 0) return '—'
  if (value < 1024) return Math.round(value) + ' B'
  const units = ['KB', 'MB', 'GB', 'TB']
  let size = value / 1024
  let index = 0
  while (size >= 1024 && index < units.length - 1) {
    size /= 1024
    index += 1
  }
  const text = size >= 10 ? String(Math.round(size)) : size.toFixed(1).replace(/\.0$/, '')
  return text + ' ' + units[index]
}

function pad2(value: number): string {
  return String(value).padStart(2, '0')
}

/** 备份时间：接口可能给 unix 秒（数字/数字串）或 ISO 串；只做显示，不推断时区。 */
export function backupTimeText(value: unknown): string {
  if (value == null || value === '') return '—'
  if (typeof value === 'number' && Number.isFinite(value)) {
    const date = new Date(value * 1000)
    return (
      date.getFullYear() + '-' + pad2(date.getMonth() + 1) + '-' + pad2(date.getDate()) + ' ' +
      pad2(date.getHours()) + ':' + pad2(date.getMinutes()) + ':' + pad2(date.getSeconds())
    )
  }
  const text = String(value)
  if (/^\d+$/.test(text)) return backupTimeText(Number(text))
  return text
}

/* ---------- 日志 ---------- */

export type LogKind = 'access' | 'error'

export const LOG_KIND_LABELS: Record<LogKind, string> = {
  access: '访问日志',
  error: '错误日志',
}

export const LOG_EMPTY_TEXT = '日志为空'

export interface SiteLogsResponse {
  text: string
  size: number
  rotated_size: number
}

export function useSiteLogs(domain: string | null, kind: LogKind, enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['sites', domain, 'logs', kind],
    queryFn: () =>
      api.get<SiteLogsResponse>('/sites/' + encodeURIComponent(String(domain)) + '/logs', {
        query: { kind, lines: 200 },
      }),
    enabled: status === 'authed' && Boolean(domain) && enabled,
    staleTime: 0,
    retry: false,
  })
}

/* ---------- 备份 ---------- */

export interface SiteBackup {
  file: string
  bytes?: number
  created_at?: number | string
}

export interface SiteBackupsResponse {
  items: SiteBackup[]
}

export function useSiteBackups(domain: string | null, enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['sites', domain, 'backups'],
    queryFn: () =>
      api.get<SiteBackupsResponse>('/sites/' + encodeURIComponent(String(domain)) + '/backups'),
    enabled: status === 'authed' && Boolean(domain) && enabled,
    staleTime: 0,
    retry: false,
  })
}

/* ---------- 片段 ---------- */

export interface Snippet {
  name: string
  bytes?: number
  modified_at?: number | string
  used_by?: string[]
}

export interface SnippetsResponse {
  items: Snippet[]
}

export interface SnippetDetail {
  name: string
  content: string
}

export function snippetNameError(value: unknown): string | null {
  const name = String(value == null ? '' : value).trim()
  if (!name) return '名称不能为空'
  if (!/^[a-z0-9][a-z0-9_-]*$/.test(name)) return '名称只能用小写字母、数字、下划线与连字符，且以字母或数字开头'
  if (name.length > 32) return '名称最多 32 个字符'
  return null
}

export function useSnippets(enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['snippets', 'list'],
    queryFn: () => api.get<SnippetsResponse>('/snippets'),
    enabled: status === 'authed' && enabled,
    staleTime: 0,
    retry: false,
  })
}

export function useSnippetDetail(name: string | null, enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['snippets', 'detail', name],
    queryFn: () => api.get<SnippetDetail>('/snippets/' + encodeURIComponent(String(name))),
    enabled: status === 'authed' && Boolean(name) && enabled,
    staleTime: 0,
    retry: false,
  })
}
