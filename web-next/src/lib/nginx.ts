/* Nginx 管理数据层：整机概览、配置文本、负载与错误日志。
 *
 * 后端路由在 `crates/server/src/routes_nginx.rs`；配置写入必须带
 * 文件页一次性再认证 token，并由后端跑 nginx -t 后自动回滚。这里只做查询
 * 与纯文本替换，不直接拼 systemctl / apt 命令。 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

export const NGINX_LONG_REQUEST = { timeoutMs: 0 } as const

export interface NginxConfigFile {
  path: string
  name: string
  scope: 'main' | 'conf' | 'site' | 'zaobot-site' | string
  enabled: boolean
  editable: boolean
  bytes: number
  mtime: number
}

export interface NginxSettings {
  worker_processes: string | null
  worker_connections: string | null
  keepalive_timeout: string | null
  client_max_body_size: string | null
  gzip: string | null
  gzip_min_length: string | null
  gzip_comp_level: string | null
  server_names_hash_bucket_size: string | null
  client_header_buffer_size: string | null
  client_body_buffer_size: string | null
}

export interface NginxOverview {
  installed: boolean
  running: boolean
  version: string | null
  binary: string | null
  main_config: string | null
  config_root: string | null
  site_dir: string | null
  zaobot_site_dir: string
  distro: string
  family: string
  configs: NginxConfigFile[]
  settings: NginxSettings
  logs: {
    error_log: string | null
    error_log_exists: boolean
  }
  notes: string[]
}

export interface NginxConfigText {
  path: string
  content: string
  size: number
  mtime: number
  rev: string
  access: string
}

export interface NginxLoad {
  available: boolean
  master_pid: number | null
  worker_count: number
  process_count: number
  cpu_percent: number
  memory_percent: number
  rss_bytes: number
  uptime: string | null
  established_total: number
  established_http: number
  established_https: number
  notes: string[]
}

export interface NginxVersionRow {
  version: string
  repository: string
}

export interface NginxVersions {
  supported: boolean
  current_version: string | null
  current_package: string | null
  versions: NginxVersionRow[]
  note: string | null
}

export interface NginxConfigSave {
  path: string
  rev: string
  mtime: number
  size: number
  backup: string | null
  tested: boolean
  test_output: string
  reloaded: boolean
  note: string | null
}

export interface NginxErrorLog {
  available: boolean
  path: string | null
  text: string
  line_count: number
  note: string | null
}

export const NGINX_CONFIG_SCOPE_LABELS: Record<string, string> = {
  main: '主配置',
  conf: '配置片段',
  site: '宿主站点',
  'zaobot-site': 'ZaoBot 站点',
}

export function useNginxOverview(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['nginx', 'overview'],
    queryFn: () => api.get<NginxOverview>('/nginx/overview', NGINX_LONG_REQUEST),
    enabled: enabled && status === 'authed',
    staleTime: 0,
    placeholderData: keepPreviousData,
    retry: false,
  })
}

export function useNginxConfig(path: string | null, enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['nginx', 'config', path ?? ''],
    queryFn: () =>
      api.get<NginxConfigText>('/nginx/config', {
        ...NGINX_LONG_REQUEST,
        query: { path: path ?? '' },
      }),
    enabled: enabled && status === 'authed' && Boolean(path),
    staleTime: 0,
    retry: false,
  })
}

export function useNginxVersions(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['nginx', 'versions'],
    queryFn: () => api.get<NginxVersions>('/nginx/versions', NGINX_LONG_REQUEST),
    enabled: enabled && status === 'authed',
    staleTime: 0,
    retry: false,
  })
}

export function useNginxLoad(enabled: boolean) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(5000)
  return useQuery({
    queryKey: ['nginx', 'load'],
    queryFn: () => api.get<NginxLoad>('/nginx/load'),
    enabled: enabled && status === 'authed',
    refetchInterval: interval,
    staleTime: 0,
    retry: false,
  })
}

export function useNginxErrorLog(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['nginx', 'error-log'],
    queryFn: () =>
      api.get<NginxErrorLog>('/nginx/error-log', { query: { lines: 200 } }),
    enabled: enabled && status === 'authed',
    staleTime: 0,
    retry: false,
  })
}

/* ---------------- 性能调整：纯文本替换 ---------------- */

export interface NginxPerformanceValues {
  worker_processes?: string | null
  worker_connections?: string | null
  keepalive_timeout?: string | null
  client_max_body_size?: string | null
  gzip?: string | null
  gzip_min_length?: string | null
  gzip_comp_level?: string | null
  server_names_hash_bucket_size?: string | null
  client_header_buffer_size?: string | null
  client_body_buffer_size?: string | null
}

/** 在主配置文本里替换一个简单指令；保留缩进与行尾注释。
 * 找不到指令返回 null，由界面明确提示「请先在配置文件中添加」。 */
export function replaceNginxDirective(
  content: string,
  name: string,
  value: string,
): string | null {
  const eol = content.includes('\r\n') ? '\r\n' : '\n'
  const lines = content.split(/\r?\n/)
  let found = false
  const next = lines.map((line) => {
    if (found) return line
    const comment = line.indexOf('#')
    const codeEnd = comment < 0 ? line.length : comment
    let from = 0
    while (from < codeEnd) {
      const offset = line.indexOf(name, from)
      if (offset < 0 || offset >= codeEnd) break
      const before = offset === 0 ? '' : line[offset - 1]
      const after = line[offset + name.length]
      const boundaryBefore = before === '' || !/[A-Za-z0-9_]/.test(before)
      if (boundaryBefore && after != null && /\s/.test(after)) {
        const semi = line.indexOf(';', offset + name.length)
        if (semi >= 0 && semi < codeEnd) {
          found = true
          return line.slice(0, offset) + name + ' ' + value + ';' + line.slice(semi + 1)
        }
      }
      from = offset + name.length
    }
    return line
  })
  return found ? next.join(eol) : null
}

/** 在指定块（events/http）末尾插入一条指令；找不到块返回 null。
 * 只做最小文本扫描：忽略 # 注释与引号，按花括号配对。 */
function insertIntoBlock(content: string, block: string, directive: string, value: string): string | null {
  const found = findBlock(content, block)
  if (!found) return null
  const lineStart = content.lastIndexOf('\n', found.close - 1) + 1
  const closeIndent = /^\s*/.exec(content.slice(lineStart, found.close))?.[0] ?? ''
  const indent = closeIndent + '    '
  return (
    content.slice(0, found.close) +
    `\n${indent}${directive} ${value};\n` +
    content.slice(found.close)
  )
}

function findBlock(content: string, name: string): { open: number; close: number } | null {
  let offset = 0
  for (const line of content.split('\n')) {
    const code = line.split('#')[0]
    const trimmed = code.trim()
    if (trimmed === name || trimmed.startsWith(name + ' ') || trimmed.startsWith(name + '\t')) {
      const brace = code.indexOf('{', code.indexOf(name) + name.length)
      if (brace >= 0) {
        const open = offset + brace
        const close = matchingBrace(content, open)
        if (close != null) return { open, close }
      }
    }
    offset += line.length + 1
  }
  return null
}

function matchingBrace(content: string, open: number): number | null {
  let depth = 0
  let comment = false
  let quote: '"' | "'" | null = null
  for (let i = open; i < content.length; i += 1) {
    const ch = content[i]
    if (comment) {
      if (ch === '\n') comment = false
      continue
    }
    if (quote) {
      if (ch === '\\') i += 1
      else if (ch === quote) quote = null
      continue
    }
    if (ch === '#') { comment = true; continue }
    if (ch === '"' || ch === "'") { quote = ch; continue }
    if (ch === '{') depth += 1
    else if (ch === '}') {
      depth -= 1
      if (depth === 0) return i
    }
  }
  return null
}

/** 缺失指令按上下文插入：worker_processes 在主上下文，worker_connections
 * 在 events 块，其余在 http 块。这样用户可以补全默认 nginx.conf 里没有的项。 */
export function insertNginxDirective(content: string, name: string, value: string): string | null {
  if (name === 'worker_processes') {
    if (findBlock(content, 'events')) {
      const lineStart = content.lastIndexOf('\n', findBlock(content, 'events')!.open) + 1
      return content.slice(0, lineStart) + `worker_processes ${value};\n` + content.slice(lineStart)
    }
    return `worker_processes ${value};\n` + content
  }
  if (name === 'worker_connections') {
    const events = insertIntoBlock(content, 'events', name, value)
    if (events) return events
    const http = findBlock(content, 'http')
    if (!http) return null
    const lineStart = content.lastIndexOf('\n', http.open) + 1
    return (
      content.slice(0, lineStart) +
      `events {\n    worker_connections ${value};\n}\n\n` +
      content.slice(lineStart)
    )
  }
  return insertIntoBlock(content, 'http', name, value)
}

/** 依次替换性能字段；缺失的指令原样返回在 missing 里，不写半套配置。 */
export function applyNginxPerformance(
  content: string,
  values: NginxPerformanceValues,
): { content: string; missing: string[] } {
  let current = content
  const missing: string[] = []
  const items: Array<[keyof NginxPerformanceValues, string]> = [
    ['worker_processes', 'worker_processes'],
    ['worker_connections', 'worker_connections'],
    ['keepalive_timeout', 'keepalive_timeout'],
    ['client_max_body_size', 'client_max_body_size'],
    ['gzip', 'gzip'],
    ['gzip_min_length', 'gzip_min_length'],
    ['gzip_comp_level', 'gzip_comp_level'],
    ['server_names_hash_bucket_size', 'server_names_hash_bucket_size'],
    ['client_header_buffer_size', 'client_header_buffer_size'],
    ['client_body_buffer_size', 'client_body_buffer_size'],
  ]
  for (const [key, directive] of items) {
    const value = values[key]
    if (value == null || value.trim() === '') continue
    const replaced = replaceNginxDirective(current, directive, value.trim())
    if (replaced != null) {
      current = replaced
      continue
    }
    const inserted = insertNginxDirective(current, directive, value.trim())
    if (inserted == null) {
      missing.push(directive)
    } else {
      current = inserted
    }
  }
  return { content: current, missing }
}

/** 配置列表按 scope 分组，界面用同一顺序展示。 */
export function groupNginxConfigs(configs: NginxConfigFile[]): Array<{
  scope: string
  label: string
  items: NginxConfigFile[]
}> {
  const order = ['main', 'conf', 'site', 'zaobot-site']
  const groups = new Map<string, NginxConfigFile[]>()
  for (const file of configs) {
    const list = groups.get(file.scope) ?? []
    list.push(file)
    groups.set(file.scope, list)
  }
  return order
    .filter((scope) => groups.has(scope))
    .map((scope) => ({
      scope,
      label: NGINX_CONFIG_SCOPE_LABELS[scope] ?? scope,
      items: groups.get(scope) ?? [],
    }))
}
