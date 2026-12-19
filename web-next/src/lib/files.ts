/* 文件页的数据层（F-16）：类型、纯函数、请求封装与两个查询钩子。
 *
 * 形状以 `crates/server/src/routes_files.rs` 与 `crates/files` 的 Serialize
 * 为准，不照任务书示例手抄：
 *   Listing { entries, total, truncated, access, path }
 *   FileEntry { name, kind, size, mode, uid, gid, mtime, link_target, link_kind, access }
 *   TextFile { content, size, mtime, mode, bom, eol, rev, access }
 *   write 的 409 把当前 TextFile 放在响应体 `current`（api.ts 留在 body 上）。
 *
 * 纪律：
 * - 路径参数一律绝对路径；页面只在 query 里放规范化后的 path。
 * - 下载走 location（附件响应），不读进内存；上传走 `api.upload`（XHR）以拿到
 *   ADR-016 决策五允许的上传进度，不做分片/断点——暂停后继续必须从 0 重传。
 * - 编辑器的 expect 是 (rev, mtime, size)；409 的「仍然覆盖」用响应里的
 *   current 作为新的 expect 再写一次——服务端拒绝「已有文件不带 expect」，
 *   所以不能真的去掉 expect。此偏离在任务回复里说明。
 * - 换行：编辑器内部统一 LF；CRLF 文件保存时还原 CRLF，LF 保持 LF。 */

import { useCallback } from 'react'
import { useQuery } from '@tanstack/react-query'
import { ApiError, isApiErrorCode } from './api'
import type { Api, RequestOptions } from './api'
import type { Playbook, PlaybooksResponse } from './automation'
import { useServices } from './services'

export const FILES_LIST_LIMIT = 2000
export const MAX_TEXT_BYTES = 2 * 1024 * 1024
export const BATCH_DELETE_CONFIRM = '删除'
export const NGINX_TEST_PLAYBOOK = 'nginx_test'
/** 行号列最多渲染这么多行；更大的文件只显示到这里，状态栏行号仍准确。 */
export const MAX_GUTTER_LINES = 100_000

export type EntryKind = 'file' | 'dir' | 'symlink' | 'socket' | 'pipe' | 'device' | 'other'
export type AccessLevel = 'free' | 'host_config' | 'readonly' | 'forbidden' | string

export interface FileEntry {
  name: string
  kind: EntryKind
  size: number
  mode: number
  uid: number
  gid: number
  mtime: number
  link_target?: string | null
  /** 软链跟随后的目标类型；断链/ELOOP/无权限为 null。旧后端没有这个字段。 */
  link_kind?: EntryKind | null
  access?: string | null
}

export interface Listing {
  entries: FileEntry[]
  total: number
  truncated: boolean
  access: AccessLevel
  path: string
}

export type Eol = 'lf' | 'crlf' | 'mixed'

export interface TextFile {
  content: string
  size: number
  mtime: number
  mode: number
  bom: boolean
  eol: Eol
  rev: string
  access: AccessLevel
}

export interface WriteOutcome {
  rev: string
  mtime: number
  size: number
  backup?: string | null
}

export interface UploadOutcome {
  path?: string
  bytes: number
  backup?: string | null
}

/** 宿主配置保存时自动落下的备份（`<data_dir>/backups/files/<escape(path)>-*`）。
 * 后端按文件名倒序（新→旧）返回，最多 BACKUP_KEEP 条。 */
export interface BackupEntry {
  name: string
  bytes: number
  mtime: number
}

export interface BackupListing {
  path: string
  items: BackupEntry[]
}

export interface RestoreOutcome {
  bytes: number
  /** 恢复前对当前文件做的最新备份路径；普通文件/目标不存在时可能没有。 */
  backup?: string | null
}

export const BACKUP_KEEP = 10

export interface ExtractReport {
  files: number
  bytes: number
  skipped: string[]
  warnings: string[]
}

export interface DeleteStats {
  files: number
  dirs: number
  bytes: number
}

export interface CopyOutcome {
  bytes: number
  entries: number
}

export interface ExpectInput {
  rev: string
  mtime: number
  size: number
}

export interface FileErrorInfo {
  status?: number
  message: string
  hint?: string
}

/* ---------------- 路径 ---------------- */

/** 规范化展示/请求用的绝对路径：补前导 `/`、折叠重复 `/`、去掉尾部 `/`。
 * 不 trim 空白——文件名可以以空格结尾，剪掉会打开另一个路径。 */
export function normalizePath(raw: string | null | undefined): string {
  const text = raw ?? ''
  if (!text || text === '/') return '/'
  let path = text.startsWith('/') ? text : '/' + text
  path = path.replace(/\/+/g, '/')
  while (path.length > 1 && path.endsWith('/')) path = path.slice(0, -1)
  return path
}

export function parentPath(path: string): string | null {
  const current = normalizePath(path)
  if (current === '/') return null
  const cut = current.lastIndexOf('/')
  return cut <= 0 ? '/' : current.slice(0, cut)
}

export function joinPath(dir: string, name: string): string {
  const base = normalizePath(dir)
  const leaf = name.replace(/^\/+/, '')
  return base === '/' ? '/' + leaf : base + '/' + leaf
}

export function basename(path: string): string {
  const current = normalizePath(path)
  if (current === '/') return '/'
  return current.slice(current.lastIndexOf('/') + 1)
}

export interface Crumb {
  label: string
  path: string
}

export function breadcrumbs(path: string): Crumb[] {
  const current = normalizePath(path)
  const items: Crumb[] = [{ label: '/', path: '/' }]
  let built = ''
  for (const segment of current.split('/').filter(Boolean)) {
    built += '/' + segment
    items.push({ label: segment, path: built })
  }
  return items
}

/** 条目名不能含 `/`，也不能是 `.` / `..` / 空串。 */
export function invalidEntryName(name: string): string | null {
  if (!name) return '名字不能为空'
  if (name === '.' || name === '..') return '不能用 . 或 ..'
  if (name.includes('/')) return '名字不能包含 /'
  if (name.includes('\0')) return '名字不能包含 NUL'
  return null
}

export function invalidAbsolutePath(path: string): string | null {
  if (!path.trim()) return '路径不能为空'
  if (!path.startsWith('/')) return '必须是绝对路径（以 / 开头）'
  if (path.includes('\0')) return '路径不能包含 NUL'
  return null
}

export function validMode(raw: string): string | null {
  if (!/^[0-7]{1,4}$/.test(raw.trim())) return '权限必须是 0~7777 的八进制数字'
  return null
}

/* ---------------- 展示格式 ---------------- */

export function formatSize(bytes: number, kind?: EntryKind): string {
  if (kind === 'dir') return '—'
  if (!Number.isFinite(bytes) || bytes < 0) return '—'
  if (bytes < 1024) return `${Math.trunc(bytes)} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let value = bytes / 1024
  let unit = 0
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024
    unit += 1
  }
  return `${value.toFixed(1)} ${units[unit]}`
}

export function formatMode(mode: number): string {
  return (mode & 0o7777).toString(8).padStart(4, '0')
}

function pad2(value: number): string {
  return String(value).padStart(2, '0')
}

/** `MM-DD HH:MM`；不是今年的带 `YYYY-`。seconds 是 unix 秒。 */
export function formatMtime(seconds: number, now: Date = new Date()): string {
  const date = new Date(seconds * 1000)
  if (!Number.isFinite(date.getTime())) return '—'
  const clock = `${pad2(date.getHours())}:${pad2(date.getMinutes())}`
  const monthDay = `${pad2(date.getMonth() + 1)}-${pad2(date.getDate())} ${clock}`
  return date.getFullYear() === now.getFullYear()
    ? monthDay
    : `${date.getFullYear()}-${monthDay}`
}

export interface EntryNameParts {
  base: string
  suffix?: string
  tone?: 'muted' | 'danger'
}

/** 目录 `/` 后缀；软链 `→ 目标`、断链与链到禁区各有说明。 */
export function entryNameParts(entry: FileEntry): EntryNameParts {
  if (entry.kind === 'dir') return { base: entry.name, suffix: '/' }
  if (entry.kind === 'symlink') {
    if (!entry.link_target) {
      return { base: entry.name, suffix: '（失效的链接）', tone: 'danger' }
    }
    const broken = !entry.access
    if (broken) {
      return { base: entry.name, suffix: `→ ${entry.link_target}（失效的链接）`, tone: 'danger' }
    }
    const forbidden = entry.access === 'forbidden'
    return {
      base: entry.name,
      suffix: `→ ${entry.link_target}${forbidden ? '（受保护路径）' : ''}`,
      tone: forbidden ? 'danger' : 'muted',
    }
  }
  return { base: entry.name }
}

export function kindLabel(kind: EntryKind): string {
  switch (kind) {
    case 'dir':
      return '目录'
    case 'file':
      return '文件'
    case 'symlink':
      return '软链接'
    case 'socket':
      return '套接字'
    case 'pipe':
      return '命名管道'
    case 'device':
      return '设备文件'
    default:
      return '其它'
  }
}

export function isSpecialKind(kind: EntryKind): boolean {
  return kind !== 'file' && kind !== 'dir' && kind !== 'symlink'
}

/* ---------------- 文件图标 / 语言（工作区展示用） ---------------- */

/** 工作区使用的 Winc 小号文件图标种类（`web-next/src/assets/winc-file-icons/`）。 */
export type FileIconKind =
  | 'file'
  | 'text'
  | 'code'
  | 'config'
  | 'json'
  | 'javascript'
  | 'typescript'
  | 'markdown'
  | 'markup'
  | 'script'
  | 'style'
  | 'table'
  | 'project'
  | 'c'
  | 'go'
  | 'python'
  | 'rust'

const ICON_BY_EXT: Record<string, FileIconKind> = {
  ts: 'typescript',
  mts: 'typescript',
  cts: 'typescript',
  tsx: 'typescript',
  js: 'javascript',
  mjs: 'javascript',
  cjs: 'javascript',
  jsx: 'javascript',
  json: 'json',
  jsonc: 'json',
  json5: 'json',
  map: 'json',
  md: 'markdown',
  markdown: 'markdown',
  mdx: 'markdown',
  html: 'markup',
  htm: 'markup',
  xhtml: 'markup',
  xml: 'markup',
  svg: 'markup',
  vue: 'markup',
  svelte: 'markup',
  astro: 'markup',
  css: 'style',
  scss: 'style',
  sass: 'style',
  less: 'style',
  styl: 'style',
  csv: 'table',
  tsv: 'table',
  xls: 'table',
  xlsx: 'table',
  ods: 'table',
  sh: 'script',
  bash: 'script',
  zsh: 'script',
  fish: 'script',
  ksh: 'script',
  ps1: 'script',
  bat: 'script',
  cmd: 'script',
  c: 'c',
  h: 'c',
  cpp: 'c',
  hpp: 'c',
  cc: 'c',
  cxx: 'c',
  hh: 'c',
  hxx: 'c',
  cs: 'code',
  go: 'go',
  py: 'python',
  pyw: 'python',
  rs: 'rust',
  java: 'code',
  kt: 'code',
  kts: 'code',
  scala: 'code',
  groovy: 'code',
  gradle: 'code',
  rb: 'code',
  php: 'code',
  lua: 'code',
  pl: 'code',
  pm: 'code',
  r: 'code',
  dart: 'code',
  swift: 'code',
  m: 'code',
  mm: 'code',
  sql: 'code',
  yaml: 'config',
  yml: 'config',
  toml: 'config',
  ini: 'config',
  conf: 'config',
  cfg: 'config',
  properties: 'config',
  env: 'config',
  lock: 'project',
  txt: 'text',
  log: 'text',
  out: 'text',
  err: 'text',
}

const ICON_BY_NAME: Record<string, FileIconKind> = {
  'package.json': 'project',
  'package-lock.json': 'project',
  'cargo.toml': 'project',
  'cargo.lock': 'project',
  'go.mod': 'project',
  'go.sum': 'project',
  'pyproject.toml': 'project',
  'composer.json': 'project',
  'dockerfile': 'config',
  'docker-compose.yml': 'config',
  'docker-compose.yaml': 'config',
  'compose.yml': 'config',
  'compose.yaml': 'config',
  '.dockerignore': 'config',
  'makefile': 'config',
  'cmakelists.txt': 'config',
  'nginx.conf': 'config',
  'sshd_config': 'config',
  'ssh_config': 'config',
  'crontab': 'config',
  'fstab': 'config',
  'hosts': 'config',
  'resolv.conf': 'config',
  'my.cnf': 'config',
  'redis.conf': 'config',
  '.editorconfig': 'config',
  '.gitignore': 'config',
  '.gitattributes': 'config',
  '.gitmodules': 'config',
  '.env': 'config',
  '.bashrc': 'script',
  '.bash_profile': 'script',
  '.zshrc': 'script',
  '.profile': 'script',
}

function leafName(name: string): string {
  return name.slice(name.lastIndexOf('/') + 1).toLowerCase()
}

function extensionOf(name: string): string {
  const base = leafName(name)
  const dot = base.lastIndexOf('.')
  return dot > 0 ? base.slice(dot + 1) : ''
}

/** 按文件名/扩展名选 Winc 图标；未知类型用通用文件图标。 */
export function fileIconKind(name: string): FileIconKind {
  const base = leafName(name)
  const byName = ICON_BY_NAME[base]
  if (byName) return byName
  return ICON_BY_EXT[extensionOf(base)] ?? 'file'
}

/** 工作区允许交给 Shiki 的只读预览语言；其余走纯文本预览。 */
export type PreviewLanguage =
  | 'typescript'
  | 'tsx'
  | 'javascript'
  | 'jsx'
  | 'json'
  | 'yaml'
  | 'bash'
  | 'nginx'
  | 'rust'
  | 'markdown'
  | 'html'
  | 'xml'
  | 'css'
  | 'scss'
  | 'php'
  | 'python'
  | 'go'
  | 'sql'
  | 'toml'
  | 'ini'
  | 'dockerfile'
  | 'makefile'
  | 'plaintext'

export interface FileLanguage {
  label: string
  preview: PreviewLanguage
}

const LANGUAGE_BY_EXT: Record<string, FileLanguage> = {
  ts: { label: 'TypeScript', preview: 'typescript' },
  mts: { label: 'TypeScript', preview: 'typescript' },
  cts: { label: 'TypeScript', preview: 'typescript' },
  tsx: { label: 'TSX', preview: 'tsx' },
  js: { label: 'JavaScript', preview: 'javascript' },
  mjs: { label: 'JavaScript', preview: 'javascript' },
  cjs: { label: 'JavaScript', preview: 'javascript' },
  jsx: { label: 'JSX', preview: 'jsx' },
  json: { label: 'JSON', preview: 'json' },
  jsonc: { label: 'JSON', preview: 'json' },
  yaml: { label: 'YAML', preview: 'yaml' },
  yml: { label: 'YAML', preview: 'yaml' },
  sh: { label: 'Shell', preview: 'bash' },
  bash: { label: 'Shell', preview: 'bash' },
  zsh: { label: 'Shell', preview: 'bash' },
  rs: { label: 'Rust', preview: 'rust' },
  md: { label: 'Markdown', preview: 'markdown' },
  markdown: { label: 'Markdown', preview: 'markdown' },
  mdx: { label: 'MDX', preview: 'markdown' },
  txt: { label: 'Text', preview: 'plaintext' },
  log: { label: 'Log', preview: 'plaintext' },
  html: { label: 'HTML', preview: 'html' },
  htm: { label: 'HTML', preview: 'html' },
  xml: { label: 'XML', preview: 'xml' },
  css: { label: 'CSS', preview: 'css' },
  scss: { label: 'SCSS', preview: 'scss' },
  sass: { label: 'SCSS', preview: 'scss' },
  toml: { label: 'TOML', preview: 'toml' },
  ini: { label: 'INI', preview: 'ini' },
  conf: { label: '配置', preview: 'plaintext' },
  cfg: { label: '配置', preview: 'plaintext' },
  env: { label: 'Env', preview: 'plaintext' },
  sql: { label: 'SQL', preview: 'sql' },
  py: { label: 'Python', preview: 'python' },
  go: { label: 'Go', preview: 'go' },
  php: { label: 'PHP', preview: 'php' },
  phtml: { label: 'PHP', preview: 'php' },
}

const CONFIG_NAMES: ReadonlySet<string> = new Set([
  'sshd_config',
  'ssh_config',
  'crontab',
  'fstab',
  'hosts',
  'resolv.conf',
  'my.cnf',
  'redis.conf',
])

/** 状态栏语言与预览语言。nginx 配置（nginx.conf、*.nginx、/etc/nginx 下的 .conf）单独识别。 */
export function fileLanguage(name: string): FileLanguage {
  const base = leafName(name)
  const extension = extensionOf(base)
  const inNginxDir = name.toLowerCase().split('/').includes('nginx')
  if (base === 'nginx.conf' || base.endsWith('.nginx') || (extension === 'conf' && inNginxDir)) {
    return { label: 'Nginx', preview: 'nginx' }
  }
  if (base === 'dockerfile' || base.startsWith('dockerfile.')) {
    return { label: 'Dockerfile', preview: 'dockerfile' }
  }
  if (base === 'makefile' || base === 'gnumakefile') {
    return { label: 'Makefile', preview: 'makefile' }
  }
  if (base === 'php.ini') return { label: 'INI', preview: 'ini' }
  if (CONFIG_NAMES.has(base)) return { label: '配置', preview: 'plaintext' }
  return LANGUAGE_BY_EXT[extension] ?? { label: 'Text', preview: 'plaintext' }
}

/* ---------------- 图片预览（工作区只读 <img>） ---------------- */

export interface ImagePreviewInfo {
  mime: 'image/png' | 'image/jpeg' | 'image/gif' | 'image/webp' | 'image/svg+xml'
  label: 'PNG' | 'JPEG' | 'GIF' | 'WebP' | 'SVG'
}

const IMAGE_BY_EXT: Record<string, ImagePreviewInfo> = {
  png: { mime: 'image/png', label: 'PNG' },
  jpg: { mime: 'image/jpeg', label: 'JPEG' },
  jpeg: { mime: 'image/jpeg', label: 'JPEG' },
  gif: { mime: 'image/gif', label: 'GIF' },
  webp: { mime: 'image/webp', label: 'WebP' },
  svg: { mime: 'image/svg+xml', label: 'SVG' },
}

/** 工作区能在 `<img>` 里直接预览的图片类型；其它文件仍走文本/二进制规则。
 * 只有扩展名判断，不读文件头：加载失败由预览组件如实显示。 */
export function imagePreviewInfo(name: string): ImagePreviewInfo | null {
  return IMAGE_BY_EXT[extensionOf(name)] ?? null
}

/** 软链跟随后的目标类型：普通条目就是自身类型；旧后端缺 `link_kind` 时为 undefined。 */
export function linkTargetKind(entry: FileEntry): EntryKind | null | undefined {
  if (entry.kind !== 'symlink') return entry.kind
  return entry.link_kind
}

/** 这一行能否当文件打开。双击/Enter/菜单「编辑」/下载共用同一判断：
 * 普通文件，或指向文件的软链；旧后端没有 `link_kind` 时保持旧行为（可打开）。 */
export function canOpenAsFile(entry: FileEntry): boolean {
  const kind = linkTargetKind(entry)
  return kind === 'file' || kind === undefined
}

export function filterEntries(entries: FileEntry[], search: string): FileEntry[] {
  const needle = search.trim().toLowerCase()
  if (!needle) return entries
  return entries.filter(
    (entry) =>
      entry.name.toLowerCase().includes(needle) ||
      (entry.link_target ?? '').toLowerCase().includes(needle),
  )
}

/* ---------------- 用量 / 递归搜索（只读） ---------------- */

/** `GET /files/usage` 的响应。目录递归统计、不跟随软链；`files` 统计所有
 * 非目录条目（普通文件、软链、socket…），`dirs` 不含根目录自身；`bytes`
 * 是 lstat 大小之和。打不开的目录/条目计入 `errors`。
 * 后端上限：200,000 个目录条目 / 30 秒；超限时 `truncated: true`，已统计
 * 的部分仍然返回。禁区整体 403。 */
export interface UsageReport {
  path: string
  kind: EntryKind
  bytes: number
  files: number
  dirs: number
  errors: number
  truncated: boolean
}

/** 行内「计算大小」的请求状态。失败时页面删除条目回到原占位，不保留错误态。 */
export type UsageState =
  | { status: 'loading' }
  | { status: 'done'; report: UsageReport }

/** `GET /files/search` 的一条命中。`path` 是绝对路径，`size` 是 lstat 大小。 */
export interface SearchItem {
  path: string
  name: string
  kind: EntryKind
  size: number
  mtime: number
  mode: number
  uid: number
  gid: number
}

/** `GET /files/search` 的响应。后端只按文件名做大小写不敏感子串匹配，
 * 递归但不跟随软链、不读内容；`truncated` 表示命中达到 limit 或扫描达到
 * 条目/时间上限。后端上限：100,000 个目录条目 / 20 秒。 */
export interface SearchReport {
  root: string
  items: SearchItem[]
  truncated: boolean
  scanned: number
  errors: number
}

export interface FormatResult {
  content: string
  formatter: string
  changed: boolean
}

/** 服务端固定 formatter；path 只作为 prettier 的 stdin 文件名，不读写文件。 */
export function formatText(
  api: Api,
  path: string,
  content: string,
  language: string,
): Promise<FormatResult> {
  return api.post<FormatResult>(
    '/files/format',
    { path, content, language },
    { timeoutMs: 0 },
  )
}

/** 搜索 limit 的默认值（与后端缺省一致）；后端接受 1~500。 */
export const SEARCH_LIMIT_DEFAULT = 100
export const SEARCH_LIMIT_MAX = 500

/** 目录用量：只读接口，无再认证/审计；后端自己 30 秒上限，因此不设客户端
 * 超时（默认 30s 会在边界上和后端同时取消，制造假失败）。只有用户显式
 * 触发（属性对话框/行菜单）才调用，不对整页目录批量请求。 */
export function fetchUsage(api: Api, path: string, signal?: AbortSignal): Promise<UsageReport> {
  return api.get<UsageReport>('/files/usage', { query: { path }, signal, timeoutMs: 0 })
}

/** 文件名递归搜索：同样不设客户端超时（后端 20 秒上限）；`signal` 用于
 * 防抖后取消上一次请求。`q` 由调用方保证非空且不超过 200 字节。 */
export function searchFiles(
  api: Api,
  root: string,
  q: string,
  limit: number = SEARCH_LIMIT_DEFAULT,
  signal?: AbortSignal,
): Promise<SearchReport> {
  return api.get<SearchReport>('/files/search', {
    query: { path: root, q, limit },
    signal,
    timeoutMs: 0,
  })
}

/** 搜索结果相对搜索根的展示路径（`sub/dir/a.txt`）；根规范化后前缀不匹配
 * 时退回绝对路径，不猜测。 */
export function relativeToRoot(root: string, path: string): string {
  const base = normalizePath(root)
  if (path === base) return basename(path)
  if (base === '/') return path.replace(/^\/+/, '')
  return path.startsWith(base + '/') ? path.slice(base.length + 1) : path
}

/* ---------------- 归档 ---------------- */

/** 服务端接受的规范格式名；一律发规范名，别名只用于识别已有文件。 */
export type ArchiveFormat =
  | 'tar'
  | 'tar.gz'
  | 'tar.bz2'
  | 'tar.xz'
  | 'tar.zst'
  | 'gz'
  | 'zip'
  | '7z'

const ARCHIVE_SUFFIX: Record<ArchiveFormat, string> = {
  tar: '.tar',
  'tar.gz': '.tar.gz',
  'tar.bz2': '.tar.bz2',
  'tar.xz': '.tar.xz',
  'tar.zst': '.tar.zst',
  gz: '.gz',
  zip: '.zip',
  '7z': '.7z',
}

/* 最长后缀优先：`.tar.gz` 必须先于 `.gz`，否则会被误判成单文件 gzip。 */
export function archiveFormatOf(name: string): ArchiveFormat | null {
  const lower = name.toLowerCase()
  if (lower.endsWith('.tar.gz') || lower.endsWith('.tgz')) return 'tar.gz'
  if (lower.endsWith('.tar.bz2') || lower.endsWith('.tbz2')) return 'tar.bz2'
  if (lower.endsWith('.tar.xz') || lower.endsWith('.txz')) return 'tar.xz'
  if (lower.endsWith('.tar.zst') || lower.endsWith('.tzst')) return 'tar.zst'
  if (lower.endsWith('.tar')) return 'tar'
  if (lower.endsWith('.zip')) return 'zip'
  if (lower.endsWith('.7z')) return '7z'
  if (lower.endsWith('.gz')) return 'gz'
  return null
}

export function isArchive(name: string): boolean {
  return archiveFormatOf(name) !== null
}

/** 单源去掉原归档后缀（含别名），多源统一 `archive.<suffix>`。 */
const ARCHIVE_SUFFIX_RE = /\.(tar\.gz|tgz|tar\.bz2|tbz2|tar\.xz|txz|tar\.zst|tzst|tar|zip|7z|gz)$/i

export function defaultArchiveName(sources: string[], format: ArchiveFormat): string {
  const suffix = ARCHIVE_SUFFIX[format]
  if (sources.length === 1) {
    const base = basename(sources[0])
    const stripped = base.replace(ARCHIVE_SUFFIX_RE, '')
    return `${stripped || base || 'archive'}${suffix}`
  }
  return `archive${suffix}`
}

/* ---------------- 下载 / 上传 ---------------- */

export function downloadUrl(path: string, inline = false): string {
  const base = `/api/files/download?path=${encodeURIComponent(path)}`
  return inline ? base + '&inline=1' : base
}

/** 附件响应不会离开当前页；测试里断言 URL，浏览器里由驱动看下载事件。 */
export function startDownload(path: string): void {
  window.location.href = downloadUrl(path)
}

export function uploadTarget(dir: string, name: string): string {
  return joinPath(dir, name)
}

/* ---------------- 编辑器文本 ---------------- */

export function countLines(text: string): number {
  let count = 1
  for (let i = 0; i < text.length; i += 1) {
    if (text.charCodeAt(i) === 10) count += 1
  }
  return count
}

export function cursorLine(text: string, position: number): number {
  const end = Math.max(0, Math.min(position, text.length))
  let line = 1
  for (let i = 0; i < end; i += 1) {
    if (text.charCodeAt(i) === 10) line += 1
  }
  return line
}

/** 光标列（从 1 开始）。制表符按 1 列算——不量字体宽度，也不假装知道屏幕列。 */
export function cursorColumn(text: string, position: number): number {
  const end = Math.max(0, Math.min(position, text.length))
  let lineStart = 0
  for (let i = 0; i < end; i += 1) {
    if (text.charCodeAt(i) === 10) lineStart = i + 1
  }
  return end - lineStart + 1
}

/** 浏览器 textarea 会把 CRLF 规范化成 LF；进编辑器前主动统一，脏比较才稳定。 */
export function editorTextFromFile(content: string): string {
  return content.replace(/\r\n/g, '\n').replace(/\r/g, '\n')
}

/** 内部 LF → 原文件换行。mixed 保存为 LF（ADR 只承诺 LF / CRLF 的保真）。 */
export function serializeEditorText(text: string, eol: Eol): string {
  const lf = text.replace(/\r\n/g, '\n').replace(/\r/g, '\n')
  return eol === 'crlf' ? lf.replace(/\n/g, '\r\n') : lf
}

export function eolLabel(eol: Eol): string {
  switch (eol) {
    case 'crlf':
      return 'CRLF'
    case 'mixed':
      return '混合'
    default:
      return 'LF'
  }
}

export function utf8Bytes(text: string): number {
  return new TextEncoder().encode(text).length
}

/** 行号列文本；超长文件截到 MAX_GUTTER_LINES，避免百万行 DOM。 */
export function gutterText(text: string): string {
  const lines = Math.min(countLines(text), MAX_GUTTER_LINES)
  const out: string[] = new Array(lines)
  for (let i = 0; i < lines; i += 1) out[i] = String(i + 1)
  if (countLines(text) > MAX_GUTTER_LINES) out.push('…')
  return out.join('\n') + '\n'
}

/* ---------------- 错误 ---------------- */

export function fileErrorInfo(error: unknown): FileErrorInfo {
  if (error instanceof ApiError) {
    return { status: error.status, message: error.message, hint: error.hint }
  }
  if (error instanceof Error) return { message: error.message }
  return { message: String(error) }
}

export function isTooLarge(error: unknown): boolean {
  return error instanceof ApiError && error.status === 413
}

export function isBinaryOrEncoding(error: unknown): boolean {
  if (!(error instanceof ApiError) || error.status !== 400) return false
  return /二进制|UTF-8/.test(error.message)
}

/** 409 响应里的当前文本；形状不对就当没有，页面回退到普通错误提示。 */
export function conflictTextFile(error: unknown): TextFile | null {
  if (!(error instanceof ApiError) || error.status !== 409) return null
  const body = error.body as { current?: Partial<TextFile> } | undefined
  const current = body?.current
  if (!current) return null
  if (
    typeof current.content !== 'string' ||
    typeof current.rev !== 'string' ||
    typeof current.mtime !== 'number' ||
    typeof current.size !== 'number'
  ) {
    return null
  }
  return current as TextFile
}

/* ---------------- 请求封装 ---------------- */

/** 写请求的额外头：敏感写入再认证的 token 只走 `x-zaobot-reauth`，
 * 绝不进 query/body/文件名/URL。 */
export interface FileRequestOptions {
  headers?: Record<string, string>
  /** 调用方取消：只中止客户端等待，服务端可能仍在继续处理。 */
  signal?: AbortSignal
}

/** 长操作（递归删除/复制/压缩/解压/恢复）的请求选项：`timeoutMs: 0` 表示不设
 * 客户端上限。后端把这些接口放在长组，大目录/大归档可能远超 Api 默认的 30s；
 * 客户端超时 abort 会在后端仍在执行时制造假失败。 */
export const LONG_FILE_OP = { timeoutMs: 0 } as const satisfies RequestOptions

/** 长操作统一合并再认证头与超时：有 headers 时两者都传（绝不丢 `x-zaobot-reauth`），
 * 无 headers 时只传 `timeoutMs: 0`。有 signal 时才追加 signal，保持既有调用的
 * 请求选项形状完全不变。 */
function longOpOptions(options: FileRequestOptions): RequestOptions {
  const base: RequestOptions = options.headers
    ? { headers: options.headers, ...LONG_FILE_OP }
    : { ...LONG_FILE_OP }
  return options.signal ? { ...base, signal: options.signal } : base
}

export function readTextFile(api: Api, path: string): Promise<TextFile> {
  return api.get<TextFile>('/files/read', { query: { path } })
}

/* 短操作（write/mkdir/rename/chmod）有 headers 才传第三个参数：无再认证的普通
 * 调用保持原来的单参/双参形状，既少一层对象分配，也让调用断言不被无意义的
 * undefined 干扰。长操作（删除/复制/压缩/解压/恢复）始终带 LONG_FILE_OP。 */

export function writeTextFile(
  api: Api,
  path: string,
  content: string,
  expect: ExpectInput | null,
  options: FileRequestOptions = {},
): Promise<WriteOutcome> {
  const body = { path, content, expect }
  return options.headers
    ? api.put<WriteOutcome>('/files/write', body, { headers: options.headers })
    : api.put<WriteOutcome>('/files/write', body)
}

export function mkdirPath(
  api: Api,
  path: string,
  options: FileRequestOptions = {},
): Promise<unknown> {
  return options.headers
    ? api.post('/files/mkdir', { path }, { headers: options.headers })
    : api.post('/files/mkdir', { path })
}

export function renamePath(
  api: Api,
  from: string,
  to: string,
  options: FileRequestOptions = {},
): Promise<unknown> {
  const body = { from, to }
  return options.headers
    ? api.post('/files/rename', body, { headers: options.headers })
    : api.post('/files/rename', body)
}

export function copyPath(
  api: Api,
  from: string,
  to: string,
  overwrite: boolean,
  options: FileRequestOptions = {},
): Promise<CopyOutcome> {
  const body = { from, to, overwrite }
  return api.post<CopyOutcome>('/files/copy', body, longOpOptions(options))
}

export function chmodPath(
  api: Api,
  path: string,
  mode: string,
  options: FileRequestOptions = {},
): Promise<{ mode: string }> {
  const body = { path, mode }
  return options.headers
    ? api.post<{ mode: string }>('/files/chmod', body, { headers: options.headers })
    : api.post<{ mode: string }>('/files/chmod', body)
}

export function deletePath(
  api: Api,
  path: string,
  confirm: string,
  options: FileRequestOptions = {},
): Promise<DeleteStats> {
  const body = { path, confirm }
  return api.del<DeleteStats>('/files', body, longOpOptions(options))
}

export function compressPaths(
  api: Api,
  sources: string[],
  dest: string,
  format: ArchiveFormat,
  options: FileRequestOptions = {},
): Promise<{ dest: string }> {
  const body = { sources, dest, format }
  return api.post<{ dest: string }>('/files/compress', body, longOpOptions(options))
}

export function extractArchive(
  api: Api,
  archive: string,
  dest: string,
  overwrite: boolean,
  options: FileRequestOptions = {},
): Promise<ExtractReport> {
  const body = { archive, dest, overwrite }
  return api.post<ExtractReport>('/files/extract', body, longOpOptions(options))
}

/** 上传的附加 hooks：文件名重命名、进度、取消。headers 语义与其它写操作一致。 */
export interface UploadFileOptions extends FileRequestOptions {
  /** 冲突后改名重试时的目标文件名；缺省用 `file.name`。 */
  name?: string
  signal?: AbortSignal
  onProgress?: (loaded: number, total: number) => void
}

/** XHR PUT 原样 body：File 不 JSON.stringify；`api.upload` 报告上传进度，
 * 暂停/取消用 signal 中断。后端没有断点续传，继续会从 0 重新发。 */
export function uploadFile(
  api: Api,
  dir: string,
  file: File,
  overwrite: boolean,
  options: UploadFileOptions = {},
): Promise<UploadOutcome> {
  const { headers, name, signal, onProgress } = options
  return api.upload<UploadOutcome>('/files/upload', file, {
    query: {
      path: uploadTarget(dir, name ?? file.name),
      overwrite: overwrite ? '1' : '0',
    },
    headers: { 'content-type': 'application/octet-stream', ...headers },
    signal,
    onProgress,
  })
}

/* ---------------- 历史备份 / 恢复（M15-09） ---------------- */

/** 备份列表与预览是只读接口，不需要再认证 token；恢复才可能要。 */
export function listBackups(api: Api, path: string): Promise<BackupListing> {
  return api.get<BackupListing>('/files/backups', { query: { path } })
}

export function readBackup(api: Api, path: string, name: string): Promise<TextFile> {
  return api.get<TextFile>('/files/backups/read', { query: { path, name } })
}

/** 恢复会覆盖目标文件；敏感宿主路径先返回 400 `reauth_required`，
 * 由 useFileReauth 换一次性 token 后带 `x-zaobot-reauth` 重试。 */
export function restoreBackup(
  api: Api,
  path: string,
  name: string,
  options: FileRequestOptions = {},
): Promise<RestoreOutcome> {
  const body = { path, name }
  return api.post<RestoreOutcome>('/files/restore', body, longOpOptions(options))
}

/* ---------------- 敏感写入再认证（M15-08 C2c / M15-10 scope） ---------------- */

export const FILE_REAUTH_ASK = {
  title: '需要当前密码',
  description: '这个操作会改动系统关键配置，执行前需要重新验证当前密码。密码只用于本次请求。',
} as const

export type FileReauthOperation<T> = (options: FileRequestOptions) => Promise<T>

/** 再认证 token 绑定的操作类别（M15-10）：token 只能用于签发时指定的这一类
 * 写操作，后端对其它操作回 400 `reauth_failed`。 */
export type FileReauthScope =
  | 'write'
  | 'mkdir'
  | 'rename'
  | 'copy'
  | 'chmod'
  | 'delete'
  | 'upload'
  | 'compress'
  | 'extract'
  | 'restore'

export interface FileReauth {
  /** 先执行一次；只有 400 `reauth_required` 才询问密码、按 `scope` 换 token、
   * 带 `x-zaobot-reauth` 头重试**一次**。取消或重试仍失败则抛错误；
   * 重试拿到 `reauth_failed`（token 与操作不匹配）不再换 token 重试。 */
  <T>(operation: FileReauthOperation<T>, scope: FileReauthScope): Promise<T>
}

/**
 * 文件写操作的再认证包装。密码与 token 只存在于这次调用的闭包里：
 * 不进 React state、URL、缓存、toast；token 用过即覆盖为空。
 * token 与本次操作类别绑定，换给别的操作会被后端拒绝（400 `reauth_failed`）。
 */
export function useFileReauth(): FileReauth {
  const { api, reauth } = useServices()
  return useCallback(
    async <T>(operation: FileReauthOperation<T>, scope: FileReauthScope): Promise<T> => {
      try {
        return await operation({})
      } catch (error) {
        /* 普通路径不会要 token；其它错误原样交给调用方（409/403/413/503 等）。 */
        if (!isApiErrorCode(error, 'reauth_required')) throw error

        let password: string | null = await reauth.ask(FILE_REAUTH_ASK)
        if (password == null || password === '') {
          /* 用户取消：抛原来的 400，不重试。 */
          password = null
          throw error
        }

        let token = ''
        try {
          const data = await api.post<{ token?: string; expires_in?: number }>(
            '/files/reauth',
            { password, scope },
          )
          token = typeof data?.token === 'string' ? data.token : ''
          if (!token) {
            throw new ApiError({ kind: 'parse', message: '再认证响应缺少 token' })
          }
          return await operation({ headers: { 'x-zaobot-reauth': token } })
        } finally {
          token = ''
          password = null
        }
      }
    },
    [api, reauth],
  )
}

/* ---------------- 查询 ---------------- */

export function useFilesListing(path: string) {
  const { api, status } = useServices()
  return useQuery<Listing>({
    queryKey: ['files', 'list', path],
    queryFn: () => api.get<Listing>('/files/list', { query: { path } }),
    enabled: status === 'authed',
    staleTime: 5_000,
  })
}

/** 左侧导航的「用户主目录」：只读列出 /home 下的目录，用于快速跳到
 * /home/<用户>。机器没有 /home、无权限或列表失败时返回空，不阻塞文件页。 */
export function useHomeDirs() {
  const { api, status } = useServices()
  return useQuery<Listing>({
    queryKey: ['files', 'home-dirs'],
    queryFn: () => api.get<Listing>('/files/list', { query: { path: '/home' } }),
    enabled: status === 'authed',
    staleTime: 60_000,
    retry: false,
  })
}

/** 历史备份列表：只在对话框打开时请求，每次打开都取最新的磁盘状态。
 * 只读接口，不需要再认证 token。 */
export function useFileBackups(path: string, enabled: boolean) {
  const { api, status } = useServices()
  return useQuery<BackupListing>({
    queryKey: ['files', 'backups', path],
    queryFn: () => listBackups(api, path),
    enabled: enabled && status === 'authed',
    staleTime: 0,
  })
}

/** 只保留形状合法的备份条目；异常响应时不把 undefined 渲染进列表。 */
export function backupItems(listing: BackupListing | undefined): BackupEntry[] {
  const items = Array.isArray(listing?.items) ? listing.items : []
  return items.filter(
    (item) =>
      item != null &&
      typeof item.name === 'string' &&
      item.name !== '' &&
      typeof item.bytes === 'number' &&
      typeof item.mtime === 'number',
  )
}

export function hasPlaybook(data: PlaybooksResponse | undefined, id: string): boolean {
  const items = Array.isArray(data?.items) ? data?.items : []
  return items.some((item) => item && item.id === id)
}

/**
 * 宿主配置 Banner 的「去预演」入口必须先查剧本存在。
 * 用与剧本页相同的 query key，命中同一份缓存；不存在就不渲染按钮。
 */
export function usePlaybookPresence(id: string, enabled: boolean): {
  playbook: Playbook | null
  loading: boolean
} {
  const { api, status } = useServices()
  const query = useQuery<PlaybooksResponse>({
    queryKey: ['playbooks', 'list'],
    queryFn: () => api.get<PlaybooksResponse>('/playbooks'),
    enabled: enabled && status === 'authed',
    staleTime: 15_000,
    retry: false,
  })
  const items = Array.isArray(query.data?.items) ? query.data?.items : []
  const playbook = items.find((item) => item && item.id === id) ?? null
  return { playbook, loading: enabled && query.isPending }
}
