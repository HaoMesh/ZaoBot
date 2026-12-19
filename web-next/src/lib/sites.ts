/* 站点页的数据层：接口形状、纯函数、校验与查询钩子。
 *
 * 规则来自旧实现 `crates/server/web/js/pages/sites/store.js`：
 * 1. site_root 永远取接口给的值（列表 root / 导入面板 zaobot_root），前端不拼默认目录。
 * 2. 编辑与新建都先预演（dryThenRun），预演成功的状态是 dry_run。
 * 3. 启用 / 停用不预演；删除手打域名。
 * 4. 启用与停用互斥：判据只有 site.enabled。
 * 5. 未纳管时写按钮 disabled 而不是隐藏，并给同一句原因。
 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { ApiError, type Api } from './api'
import { certSourceLabel, missingFilesText, notAfterText, type Cert } from './certs'
import { dbNameError, type DbEngine } from './db'
import { pushCleanUrl } from './url'
import { useServices } from './services'

/* ---------- 原因文案（与 v1 逐字一致） ---------- */

export const NOT_ADOPTED = '面板还没有纳管 nginx，改动不会生效。先到「环境」页纳管。'
export const LIST_FAILED = '站点列表读取失败，先刷新看看。'
export const LIST_LOADING = '正在读取站点列表。'

/* ---------- 接口形状 ---------- */

export type SiteKind = 'php' | 'proxy' | 'static' | 'html' | 'java' | 'node' | 'go' | 'python' | 'other'

export const SITE_KIND_IDS: SiteKind[] = ['php', 'proxy', 'static', 'html', 'java', 'node', 'go', 'python', 'other']

export interface ContainerRef {
  name: string
  port?: number
}

export interface Site {
  domain: string
  server_names?: string[]
  root?: string | null
  listen?: string[]
  enabled?: boolean
  /** sites-enabled 里的同名条目是否软链；旧接口缺字段 = 未知，不按普通文件处理 */
  enabled_is_symlink?: boolean
  config_path?: string
  /** sites-available 里的配置文件本身是否软链；旧接口缺字段 = 未知，不拦截 */
  config_is_symlink?: boolean
  bytes?: number | null
  modified_at?: number | null
  access_log?: string | null
  error_log?: string | null
  created_by_zaobot?: boolean
  /** B-01 起由后端返回；手写配置按内容推断（proxy / static） */
  kind?: SiteKind | string
  remark?: string | null
  /** php 站点的版本（没有 meta 时由 socket 文件名推导） */
  php_version?: string | null
  /** proxy 站点的上游 host[:port] */
  proxy_upstream?: string | null
  /** zaobot / import / docker */
  origin?: 'zaobot' | 'import' | 'docker' | string
  container?: ContainerRef | null
  /** 整站重定向目标；未启用为 null/缺省。 */
  redirect_target?: string | null
  /** 301 / 302；未启用为 null/缺省。 */
  redirect_status?: number | null
  /** static / html 的 SPA 回退。 */
  spa?: boolean
  /** PHP 固定伪静态模板；列表接口可能不返回。 */
  rewrite?: string
}

export interface SitesListResponse {
  root: string
  has_root: boolean
  adopted: boolean
  count: number
  items: Site[]
}

/* ---------- 宿主站点（工具型放开：原地启停） ---------- */

/** 宿主站点目录布局。flat = 宝塔 vhost 一类扁平目录，所有 .conf 默认加载。 */
export type HostSiteLayout = 'debian' | 'split' | 'flat'

export interface HostSite {
  domain: string
  /** 可编辑的真实文件：available 文件存在就用它，否则用 enabled 里的文件 */
  config_path: string
  /** config_path 是否读得到：缺失 / 不可读 / 悬空软链为 false；旧接口缺字段 = 未知，按可读处理 */
  config_exists?: boolean
  /** enabled 目录里的同名路径（可能不存在） */
  enabled_path?: string
  enabled: boolean
  enableable: boolean
  disableable: boolean
  bytes?: number | null
  modified_at?: number | null
  /** 文件头含「由 ZaoBot 生成」 */
  zaobot_managed?: boolean
  server_names?: string[]
  root?: string | null
  listen?: string[]
}

export interface HostSitesResponse {
  layout?: HostSiteLayout | string | null
  available_root?: string | null
  enabled_root?: string | null
  count?: number
  items?: HostSite[]
  /** 探测不到站点目录时的可读说明（200，不是错误） */
  message?: string | null
}

export interface ImportableItem {
  domain: string
  server_names?: string[]
  root?: string | null
  listen?: string[]
  bytes?: number | null
  config_path: string
  enabled?: boolean
  generator?: { kind?: string; label?: string; conflicts?: boolean } | null
  conflict?: string | null
  importable: boolean
}

export interface ImportableResponse {
  host_root?: string | null
  host_root_exists?: boolean
  zaobot_root?: string
  adopted?: boolean
  count?: number
  items?: ImportableItem[]
  message?: string | null
}

export interface ImportDep {
  kind?: string
  value?: string | null
  note?: string | null
}

export interface ImportPreview {
  source?: string
  exists?: boolean
  bytes?: number | null
  domain?: string
  conflict?: string | null
  generator?: { kind?: string; label?: string } | null
  deps?: ImportDep[]
  counts?: Record<string, number>
  content?: string
  truncated?: boolean
  warnings?: string[]
  next_steps?: string[]
}

/* ---------- 纯函数 ---------- */

/** 表单只收一个端口，listen 却是数组：取第一项里的数字，拿不到就退回 80。 */
export function portOf(listen: unknown): string {
  const first = String((Array.isArray(listen) ? listen[0] : '') || '')
  const match = first.match(/(\d+)/)
  return match ? match[1] : '80'
}

/** 配置文件的父目录（文件页 `?path=` 用）；不是绝对路径或没有目录段时返回 null。 */
export function configDir(configPath: unknown): string | null {
  if (typeof configPath !== 'string') return null
  const path = configPath.trim()
  if (!path.startsWith('/')) return null
  const index = path.lastIndexOf('/')
  if (index < 0) return null
  if (index === 0) return '/'
  return path.slice(0, index)
}

/* ---------- 类型页签（ADR-024 §2.1） ---------- */

export interface SiteTabDef {
  id: SiteKind
  label: string
  available: boolean
}

/** 八个页签的顺序与可用性。static 归入「HTML 项目」页签（HTML 复用 static）。 */
export const SITE_TABS: SiteTabDef[] = [
  { id: 'php', label: 'PHP 项目', available: true },
  { id: 'java', label: 'Java 项目', available: false },
  { id: 'node', label: 'Node 项目', available: false },
  { id: 'go', label: 'Go 项目', available: false },
  { id: 'python', label: 'Python 项目', available: false },
  { id: 'proxy', label: '反向代理', available: true },
  { id: 'html', label: 'HTML 项目', available: true },
  { id: 'other', label: '其他项目', available: false },
]

export const DEFAULT_SITE_TYPE: SiteKind = 'php'
export const UNAVAILABLE_TEXT = '该类型尚未上线。当前可用：PHP、反向代理、HTML。'

/** 地址里的 ?type=：认识的返回原值，其余一律回落到 PHP。 */
export function normalizeSiteType(value: unknown): SiteKind {
  const text = value == null ? '' : String(value).toLowerCase()
  const found = SITE_TABS.find((tab) => tab.id === text)
  return found && text !== 'static' ? (found.id as SiteKind) : DEFAULT_SITE_TYPE
}

export function tabAvailable(value: unknown): boolean {
  const id = normalizeSiteType(value)
  const tab = SITE_TABS.find((item) => item.id === id)
  return Boolean(tab && tab.available)
}

export function kindLabel(kind: unknown): string {
  const id = String(kind == null ? '' : kind).toLowerCase()
  return SITE_TABS.find((tab) => tab.id === id)?.label || '其他项目'
}

/** 后端一定给 kind；旧快照/外部调用缺字段时按 other，不猜类型。 */
export function siteKind(site: Site | null | undefined): SiteKind {
  const kind = String(site && site.kind ? site.kind : '').toLowerCase()
  return SITE_KIND_IDS.includes(kind as SiteKind) ? (kind as SiteKind) : 'other'
}

/** HTML 页签同时收 static（ADR-024：HTML 项目复用 static 能力）。 */
export function siteMatchesTab(site: Site | null | undefined, tab: unknown): boolean {
  const id = normalizeSiteType(tab)
  const kind = siteKind(site)
  if (id === 'html') return kind === 'html' || kind === 'static'
  return kind === id
}

export function countByTab(items: Site[] | null | undefined, tab: SiteKind): number {
  return (Array.isArray(items) ? items : []).filter((site) => siteMatchesTab(site, tab)).length
}

/** 已启用给「停用」，其余（含 undefined）都给「启用」。只有一个判据。 */
export function siteAction(site: Site | null | undefined): 'enable' | 'disable' {
  return site && site.enabled ? 'disable' : 'enable'
}

/** 宿主站点的启停判据：后端已经算好 enableable / disableable，
 * 前端不按 enabled 猜——普通文件放在 enabled 里时 enabled=true 但不能停用。 */
export function hostSiteAction(
  site: Pick<HostSite, 'enabled' | 'enableable' | 'disableable'> | null | undefined,
): 'enable' | 'disable' | null {
  if (!site) return null
  if (site.enabled && site.disableable) return 'disable'
  if (!site.enabled && site.enableable) return 'enable'
  return null
}

/** 列表状态：扁平目录固定「默认加载」，其余按 enabled 分启用 / 未启用。 */
export function hostSiteStatus(
  site: Pick<HostSite, 'enabled'>,
  layout: string | null | undefined,
): 'flat' | 'enabled' | 'disabled' {
  if (layout === 'flat') return 'flat'
  return site.enabled ? 'enabled' : 'disabled'
}

/** 文件页的 clean URL：目录用 path=，要打开的文件用 edit=。
 * 两段都做 encodeURIComponent（绝对路径里的 / 会被编码，文件页自己解码）。 */
export function hostSiteEditUrl(
  site: Pick<HostSite, 'config_path'> | null | undefined,
): string | null {
  const path = String(site?.config_path || '')
  if (!path) return null
  const slash = path.lastIndexOf('/')
  const dir = slash > 0 ? path.slice(0, slash) : '/'
  return '/files?path=' + encodeURIComponent(dir) + '&edit=' + encodeURIComponent(path)
}

/** server_names 里除主域名之外的项数。 */
export function aliasCount(site: { domain: string; server_names?: string[] } | null | undefined): number {
  if (!site) return 0
  const names = Array.isArray(site.server_names) ? site.server_names : []
  return names.filter((name) => name !== site.domain).length
}

/** 列表搜索只匹配已加载数据里的域名、别名与根目录，不发新请求。 */
export function siteMatchesSearch(
  site: Pick<Site, 'domain' | 'server_names' | 'root'> | null | undefined,
  query: unknown,
): boolean {
  const needle = String(query == null ? '' : query).trim().toLowerCase()
  if (!needle) return true
  if (!site || typeof site.domain !== 'string') return false
  const names = Array.isArray(site.server_names) ? site.server_names : []
  return [site.domain, ...names, site.root || ''].some((value) =>
    String(value == null ? '' : value).toLowerCase().includes(needle),
  )
}

/** 站点类型列的短标签；HTML 页签同时覆盖 static。 */
export function siteTypeLabel(site: Site | null | undefined): string {
  const kind = siteKind(site)
  if (kind === 'php') return 'PHP'
  if (kind === 'proxy') return '反向代理'
  if (kind === 'html' || kind === 'static') return 'HTML'
  if (kind === 'java') return 'Java'
  if (kind === 'node') return 'Node'
  if (kind === 'go') return 'Go'
  if (kind === 'python') return 'Python'
  return '其他'
}

/** 列表/详情共用的重定向摘要；未启用返回 null。 */
export function siteRedirectLabel(site: Pick<Site, 'redirect_target' | 'redirect_status'> | null | undefined): string | null {
  const target = site && site.redirect_target ? String(site.redirect_target) : ''
  if (!target) return null
  return (site?.redirect_status === 302 ? '302' : '301') + ' → ' + target
}

/* ---------- SSL 证书列（F-19） ---------- */

export type SslTone = 'ok' | 'warn' | 'danger' | 'neutral' | 'muted'

/** 证书库查询状态：没就绪时不猜「没有证书」。 */
export type SslLookupState = 'loading' | 'error' | 'ready'

export interface SiteSslStatus {
  tone: SslTone
  label: string
  title: string
  /** 剩余天数；纯 HTTP / 未就绪 / 外部证书为 null。 */
  days: number | null
}

/** listen 是原始文本：出现 443 或 ssl 才算 HTTPS（8443 纯数字不误判）。 */
export function siteHasHttps(site: Pick<Site, 'listen'> | null | undefined): boolean {
  const list = site && Array.isArray(site.listen) ? site.listen : []
  return list.some((entry) => {
    const text = String(entry == null ? '' : entry).toLowerCase()
    return /(^|\D)443(\D|$)/.test(text) || /\bssl\b/.test(text)
  })
}

function bareDomain(value: unknown): string {
  return String(value == null ? '' : value).trim().toLowerCase().replace(/\.$/, '')
}

/** 站点域名与 www 互为别名：两边按同一组候选比较。 */
function domainVariants(value: unknown): string[] {
  const name = bareDomain(value)
  if (!name) return []
  return name.startsWith('www.') ? [name, name.slice(4)] : [name, 'www.' + name]
}

/** 证书自报的域名：主域名 / 可选 SAN 列表 domains / in_use_by（zaobot-meta 扫出的站点域名）。 */
function certDomains(cert: Cert | null | undefined): string[] {
  if (!cert) return []
  const names: string[] = [bareDomain(cert.domain)]
  const extra = (cert as Cert & { domains?: unknown }).domains
  if (Array.isArray(extra)) {
    for (const item of extra) names.push(bareDomain(item))
  }
  if (Array.isArray(cert.in_use_by)) {
    for (const item of cert.in_use_by) names.push(bareDomain(item))
  }
  return names.filter(Boolean)
}

function certMatchesSite(cert: Cert, domain: string): boolean {
  const variants = domainVariants(domain)
  return certDomains(cert).some((name) => variants.includes(name))
}

/** 同域名有多张证书时：可用的优先，其次到期最晚的。 */
function pickCert(certs: Cert[], domain: string): Cert | null {
  const matches = certs.filter((cert) => cert && certMatchesSite(cert, domain))
  if (!matches.length) return null
  return matches.slice().sort((a, b) => {
    if (Boolean(a.usable) !== Boolean(b.usable)) return a.usable ? -1 : 1
    return Number(b.days_left) - Number(a.days_left)
  })[0]
}

/**
 * 站点行 SSL 列的真实状态。顺序：
 * 1. 无 HTTPS → —（纯 HTTP）；
 * 2. 证书查询未就绪 / 失败 → —（不冒充「无证书」）；
 * 3. 证书库无匹配 → 外部证书；
 * 4. 匹配证书：不可用 > 已过期 > 即将到期（≤30 天）> 有效。
 */
export function siteSslStatus(
  site: Pick<Site, 'domain' | 'listen'> | null | undefined,
  certs: Cert[] | null | undefined,
  state: SslLookupState = 'ready',
): SiteSslStatus {
  if (!site || !siteHasHttps(site)) {
    return { tone: 'muted', label: '—', title: '纯 HTTP', days: null }
  }
  if (state === 'error') {
    return { tone: 'muted', label: '—', title: '证书库读取失败，暂不显示证书状态。', days: null }
  }
  if (state !== 'ready' || certs == null) {
    return { tone: 'muted', label: '—', title: '正在读取证书库…', days: null }
  }

  const cert = pickCert(Array.isArray(certs) ? certs : [], site.domain)
  if (!cert) {
    return {
      tone: 'neutral',
      label: '外部证书',
      title: '证书库未登记，可能由宿主管里；详情页可查看',
      days: null,
    }
  }

  const days = Number(cert.days_left)
  const finiteDays = Number.isFinite(days) ? days : null
  const expiry = notAfterText(cert.not_after)
  const source = certSourceLabel(cert.source)

  /* 文件缺失时先报「不可用」：否则「已过期 / 即将到期」会盖住真正的原因。 */
  if (!cert.usable) {
    const reason = missingFilesText(cert) || '文件不存在'
    return {
      tone: 'danger',
      label: '不可用',
      title: '证书「' + cert.name + '」不可用：' + reason + '（到期 ' + expiry + '）。',
      days: finiteDays,
    }
  }
  if (finiteDays === null) {
    return { tone: 'neutral', label: '未知', title: '证书「' + cert.name + '」缺少到期信息。', days: null }
  }
  if (finiteDays < 0) {
    return {
      tone: 'danger',
      label: '已过期',
      title: '证书「' + cert.name + '」已过期 ' + Math.abs(finiteDays) + ' 天（到期 ' + expiry + '）；来源：' + source + '。',
      days: finiteDays,
    }
  }
  if (finiteDays <= 30) {
    return {
      tone: 'warn',
      label: '即将到期 · 剩余 ' + finiteDays + ' 天',
      title: '证书「' + cert.name + '」剩余 ' + finiteDays + ' 天（到期 ' + expiry + '）；来源：' + source + '。',
      days: finiteDays,
    }
  }
  return {
    tone: 'ok',
    label: '有效 · 剩余 ' + finiteDays + ' 天',
    title: '证书「' + cert.name + '」剩余 ' + finiteDays + ' 天（到期 ' + expiry + '）；来源：' + source + '。',
    days: finiteDays,
  }
}

/** 依赖分组的中文标题与固定顺序（ADR-011 决策四）。 */
export const DEP_TITLES: Array<[string, string]> = [
  ['include', 'include 的文件'],
  ['certificate', '证书'],
  ['root', '站点根目录'],
  ['log', '日志文件'],
  ['cache_dir', '缓存目录（nginx 需要可写）'],
  ['socket', '本地 socket'],
  ['variable', '含变量的值（无法判断指向）'],
]

/** 没见过的 kind 退回 kind 本身，并排在最后——后端加新类别时不丢数据。 */
export function depTitle(kind: unknown): string {
  const text = kind == null ? '' : String(kind)
  for (const pair of DEP_TITLES) {
    if (pair[0] === text) return pair[1]
  }
  return text
}

export interface DepGroup {
  kind: string
  title: string
  items: ImportDep[]
}

/** 依赖分组：固定顺序在前，未知 kind 按首次出现顺序接在后面。 */
export function groupDeps(deps: ImportDep[] | null | undefined): DepGroup[] {
  const map = new Map<string, ImportDep[]>()
  for (const dep of Array.isArray(deps) ? deps : []) {
    const kind = dep && dep.kind != null ? String(dep.kind) : ''
    if (!map.has(kind)) map.set(kind, [])
    map.get(kind)!.push(dep)
  }
  const known = DEP_TITLES.map((pair) => pair[0])
  const order = known.filter((kind) => map.has(kind))
  for (const kind of map.keys()) {
    if (!order.includes(kind)) order.push(kind)
  }
  return order.map((kind) => ({ kind, title: depTitle(kind), items: map.get(kind) || [] }))
}

/* ---------- 时间（对照 v1 lib/format.js） ---------- */

function pad2(n: number): string {
  return String(n).padStart(2, '0')
}

function pad4(n: number): string {
  return String(n).padStart(4, '0')
}

export function dateTime(tsSecs: number): string {
  const d = new Date(Number(tsSecs) * 1000)
  return (
    pad4(d.getFullYear()) + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate()) + ' ' +
    pad2(d.getHours()) + ':' + pad2(d.getMinutes()) + ':' + pad2(d.getSeconds())
  )
}

/** 相对时间。now 是秒；跨天的显示与 v1 一致。 */
export function relTime(tsSecs: number, now = Math.floor(Date.now() / 1000)): string {
  const diff = Number(now) - Number(tsSecs)
  if (!Number.isFinite(diff) || diff < 60) return '刚刚'
  if (diff < 3600) return Math.floor(diff / 60) + ' 分钟前'
  if (diff < 86400) return Math.floor(diff / 3600) + ' 小时前'

  const then = new Date(Number(tsSecs) * 1000)
  const today = new Date(Number(now) * 1000)
  const clock = pad2(then.getHours()) + ':' + pad2(then.getMinutes())
  const dayDiff = Math.floor(
    (new Date(today.getFullYear(), today.getMonth(), today.getDate()).getTime() -
      new Date(then.getFullYear(), then.getMonth(), then.getDate()).getTime()) / 86400000,
  )
  if (dayDiff === 1) return '昨天 ' + clock
  if (today.getFullYear() === then.getFullYear()) {
    return pad2(then.getMonth() + 1) + '-' + pad2(then.getDate()) + ' ' + clock
  }
  return pad4(then.getFullYear()) + '-' + pad2(then.getMonth() + 1) + '-' + pad2(then.getDate()) + ' ' + clock
}

/* ---------- 校验（对照 v1 lib/validate.js） ---------- */

export function isDomain(value: unknown): string | null {
  if (typeof value !== 'string') return '域名必须是字符串'
  if (value.length === 0) return '域名不能为空'
  if (value.length > 253) return '域名过长（最多 253 个字符）'
  if (value.startsWith('.') || value.endsWith('.')) return '域名不能以点开头或结尾'
  if (value.includes('..')) return '域名不能含连续的点'

  const lower = value.toLowerCase()
  for (const label of lower.split('.')) {
    if (label.length === 0) return '域名不能有空标签'
    if (label.length > 63) return '每一段最多 63 个字符'
    if (label.startsWith('-') || label.endsWith('-')) return '每一段不能以连字符开头或结尾'
    if (!/^[a-z0-9-]+$/.test(label)) return '域名只能包含字母、数字和连字符'
  }
  return null
}

export function isAbsPath(value: unknown): string | null {
  if (typeof value !== 'string') return '路径必须是字符串'
  const trimmed = value.trim()
  if (trimmed.length === 0) return '路径不能为空'
  if (new TextEncoder().encode(trimmed).length > 4096) return '路径过长'
  if (!trimmed.startsWith('/')) return '路径必须是绝对路径'
  if (trimmed.includes('\0')) return '路径不能含 NUL'
  if (trimmed.split('/').some((segment) => segment === '..')) return '路径不能含 ..'
  return null
}

export function isPort(value: unknown): string | null {
  let n: unknown = value
  if (typeof n === 'string') {
    const trimmed = n.trim()
    if (!/^\d+$/.test(trimmed)) return '端口必须是整数'
    n = Number(trimmed)
  }
  if (typeof n !== 'number' || !Number.isInteger(n)) return '端口必须是整数'
  if (n < 1 || n > 65535) return '端口必须在 1–65535 之间'
  return null
}

export function errorText(error: unknown): string {
  if (!error) return '请求失败'
  if (error instanceof ApiError) return error.display
  if (typeof error === 'object' && typeof (error as { message?: unknown }).message === 'string') {
    const message = (error as { message: string }).message
    const hint = (error as { hint?: unknown }).hint
    return typeof hint === 'string' && hint ? message + '（' + hint + '）' : message
  }
  return String(error)
}

/* ---------- 写操作门禁 ---------- */

export interface ListStateLike {
  error: unknown
  data: SitesListResponse | undefined
}

/** 能改返回 null，不能改返回一句为什么。 */
export function writeReason(state: ListStateLike): string | null {
  if (state.error) return LIST_FAILED
  if (!state.data) return LIST_LOADING
  if (!state.data.adopted) return NOT_ADOPTED
  return null
}

/* ---------- 反向代理校验（与 crates/sites/src/validate.rs 同一边界） ---------- */

function hostError(host: string): string | null {
  if (!host) return '目标主机不能为空'
  if (host.length > 253) return '`' + host + '` 不是合法域名或 IP 地址'
  if (host.includes('_')) return '`' + host + '` 不是合法域名或 IP 地址'
  if (/^[0-9.]+$/.test(host) && host.includes('.')) {
    const parts = host.split('.')
    const ok = parts.length === 4 && parts.every((part) =>
      part.length > 0 && part.length <= 3 && /^\d+$/.test(part) && Number(part) <= 255)
    return ok ? null : '`' + host + '` 不是合法 IPv4 地址'
  }
  const ok = host.split('.').every((label) =>
    label.length > 0 && label.length <= 63 && !label.startsWith('-') && !label.endsWith('-') && /^[a-z0-9-]+$/i.test(label))
  return ok ? null : '`' + host + '` 不是合法域名或 IP 地址'
}

/** 目标只接受 host[:port]；带协议、路径、查询、空格都报错（与后端 parse_upstream 一致）。 */
export function upstreamError(value: unknown): string | null {
  if (typeof value !== 'string') return '目标必须是字符串'
  const raw = value
  if (raw.trim() !== raw) return '目标不能含空白'
  if (raw.length === 0) return '目标不能为空'
  if (/\s/.test(raw)) return '目标不能含空白'
  if (raw.includes('://')) return '目标只接受 host[:port]，不要写 http:// 之类的协议前缀'
  if (/[\/?#@;${}\\\0]/.test(raw)) return '目标只接受 host[:port]，不要带路径或查询串'
  if (raw.startsWith('[')) {
    const close = raw.indexOf(']')
    if (close < 0) return 'IPv6 地址缺少 `]`'
    const host = raw.slice(1, close)
    if (!host || !/^[0-9a-f:.]+$/i.test(host)) return '`' + host + '` 不是合法的 IPv6 字面量'
    const tail = raw.slice(close + 1)
    if (!tail) return null
    if (!tail.startsWith(':')) return '`]` 之后只能是 :端口'
    return isPort(tail.slice(1))
  }
  const colons = (raw.match(/:/g) || []).length
  if (colons === 0) return hostError(raw)
  if (colons > 1) return '像未加方括号的 IPv6；请写成 [地址]:端口'
  const index = raw.indexOf(':')
  const host = raw.slice(0, index)
  const port = raw.slice(index + 1)
  return hostError(host) || (port === '' ? '端口不能为空' : isPort(port))
}

/** Host 头：可空（= $host）、nginx 变量或主机名/IP。 */
export function sendHostError(value: unknown): string | null {
  if (value == null) return null
  if (typeof value !== 'string') return '发送域名必须是字符串'
  const raw = value.trim()
  if (raw.length === 0) return null
  if (/[\s;{}\0]/.test(raw)) return '发送域名含非法字符'
  if (raw.startsWith('$')) {
    return /^\$[a-z0-9_]+$/i.test(raw) ? null : '`' + raw + '` 不是合法的 nginx 变量'
  }
  return hostError(raw)
}

/** 重定向目标：绝对 http(s) URL，且不能含能提前结束 nginx return 的字符。 */
export function redirectTargetError(value: unknown): string | null {
  const raw = typeof value === 'string' ? value : ''
  if (!raw) return '重定向目标不能为空'
  if (raw !== raw.trim()) return '重定向目标不能有首尾空白'
  if (raw.length > 2048) return '重定向目标不能超过 2048 字节'
  const rest = raw.startsWith('http://')
    ? raw.slice('http://'.length)
    : raw.startsWith('https://')
      ? raw.slice('https://'.length)
      : null
  if (rest == null) return '重定向目标必须以 http:// 或 https:// 开头'
  const authority = rest.split(/[/?#]/)[0]
  if (!authority || authority.startsWith(':')) return '重定向目标缺少主机名'
  if (/[\s\p{Cc}]/u.test(raw)) return '重定向目标不能包含空白或控制字符'
  if (/["';{}$`\\]/.test(raw)) return '重定向目标不能包含引号、; { } $ \\ 或反引号'
  return null
}

/* ---------- 站点规格（site_apply） ---------- */

export interface SiteHttpsFiles {
  cert: string
  key: string
  hsts?: boolean
}

export interface SiteHttps {
  files: SiteHttpsFiles
}

export interface SiteSpecMeta {
  v?: number
  kind?: string
  domain?: string
  aliases?: string[]
  remark?: string
  root?: string
  listen?: string
  php?: { version?: string; socket?: string }
  proxy?: { upstream?: string; send_host?: string }
  origin?: string
  container?: { name: string; port: number }
  /** M16-04 的形态是 `{files:{cert,key,hsts}}`；旧占位与坏规格按 unknown 交给 helper。 */
  https?: unknown
  /** M16-05：按顺序 include 的片段名（不含 .conf）。 */
  snippets?: string[]
  max_body?: string
  /** 整站重定向；启用后类型内容不再生效。 */
  redirect?: { target?: string; status?: number }
  /** static / html 的 SPA 回退。 */
  spa?: boolean
  /** PHP 固定伪静态模板：wordpress / laravel / thinkphp。 */
  rewrite?: string
}

/** 从规格里读 HTTPS 文件段；不是 `{files:{cert,key}}` 就返回 null（纯 HTTP / 旧占位）。 */
export function httpsFilesOf(spec: SiteSpecMeta | null | undefined): SiteHttpsFiles | null {
  if (!spec || typeof spec.https !== 'object' || spec.https == null) return null
  const files = (spec.https as { files?: unknown }).files
  if (!files || typeof files !== 'object') return null
  const cert = (files as { cert?: unknown }).cert
  const key = (files as { key?: unknown }).key
  if (typeof cert !== 'string' || !cert || typeof key !== 'string' || !key) return null
  return { cert, key, hsts: Boolean((files as { hsts?: unknown }).hsts) }
}

/** 把 HTTPS 段设成新值；null 删除该键 = 纯 HTTP（后端 Option<Https> 的 None）。 */
export function setSiteHttps(spec: SiteSpecMeta, https: SiteHttps | null): SiteSpecMeta {
  const next: SiteSpecMeta = { ...spec }
  if (https == null) delete next.https
  else next.https = https
  return next
}

/** 本页只认自己写进文件头的规格。读不到 / v 不认识都返回 null（外部配置）。 */
export function parsePanelMeta(content: unknown): SiteSpecMeta | null {
  if (typeof content !== 'string') return null
  for (const line of content.split('\n').slice(0, 40)) {
    const trimmed = line.trimStart()
    if (!trimmed.startsWith('# zaobot-meta: ')) continue
    try {
      const parsed = JSON.parse(trimmed.slice('# zaobot-meta: '.length).trim()) as SiteSpecMeta
      if (!parsed || typeof parsed !== 'object' || parsed.v !== 1) return null
      return parsed
    } catch {
      return null
    }
  }
  return null
}

/** 没有 zaobot-meta（导入的宿主配置）时，用列表接口给的事实拼一份可保存的规格。 */
export function specFromSite(site: Site): SiteSpecMeta {
  const names = Array.isArray(site.server_names) ? site.server_names : []
  const aliases = names.filter((name) => name && name !== site.domain)
  const kind = siteKind(site)
  const spec: SiteSpecMeta = { v: 1, kind, domain: site.domain }
  if (aliases.length) spec.aliases = aliases
  if (site.remark) spec.remark = site.remark
  if (site.root) spec.root = site.root
  if (site.listen && site.listen.length) spec.listen = portOf(site.listen)
  if (kind === 'php' && site.php_version) spec.php = { version: site.php_version }
  if (kind === 'proxy' && site.proxy_upstream) spec.proxy = { upstream: site.proxy_upstream }
  if (site.redirect_target) {
    spec.redirect = {
      target: site.redirect_target,
      status: site.redirect_status === 302 ? 302 : 301,
    }
  }
  if (site.spa === true) spec.spa = true
  if (site.origin === 'import' || site.origin === 'zaobot' || site.origin === 'docker') spec.origin = site.origin
  if (site.container && site.container.name) {
    spec.container = { name: site.container.name, port: Number(site.container.port || 0) }
  }
  return spec
}

/* ---------- 编辑状态 ---------- */

export type EditorPhase = 'load' | 'dry' | 'create' | null

export interface EditorErrors {
  domain?: string
  root?: string
  listen?: string
  php?: string
  upstream?: string
  send_host?: string
  redirect?: string
  spa?: string
  rewrite?: string
  /** F-20：新建 PHP 站点时选择的库名校验。 */
  database?: string
}

export interface ProxyPrefill {
  container: string
  port: number | string
  host?: string
  domain?: string
}

/* ---------- 新建站点时建库（F-20） ---------- */

/**
 * 由域名派生库名：小写、非 `[a-z0-9_]` 转 `_`、压缩连续 `_`、去首尾 `_`、截断 32。
 * 与 lib/db.ts 的标识符规则同向：MySQL 允许大写，但派生结果一律小写。
 */
export function dbNameFromDomain(domain: unknown): string {
  const text = String(domain == null ? '' : domain).trim().toLowerCase()
  return text
    .replace(/[^a-z0-9_]/g, '_')
    .replace(/_+/g, '_')
    .replace(/^_+|_+$/g, '')
    .slice(0, 32)
}

export interface DatabaseChoice {
  connection: string
  engine: DbEngine
}

/**
 * 解析选择器的 key（`connection|engine`）。不信任前端值：
 * engine 只认 mysql/postgres，connection 不能为空；其余一律 null。
 */
export function parseDatabaseChoice(key: unknown): DatabaseChoice | null {
  const text = key == null ? '' : String(key).trim()
  const index = text.lastIndexOf('|')
  if (index <= 0) return null
  const connection = text.slice(0, index).trim()
  const engine = text.slice(index + 1).trim().toLowerCase()
  if (!connection) return null
  if (engine !== 'mysql' && engine !== 'postgres') return null
  return { connection, engine }
}

export interface DatabaseSubmission {
  /** 选中了库但名称/选择非法时的中文原因；为空表示不建库或校验通过。 */
  error: string | null
  request: { connection: string; engine: DbEngine; database: string } | null
}

/**
 * 新建 PHP 站点时要执行的 db_create 参数。编辑模式不使用；
 * 口令类字段一概不出现在这里（db_create 本身也不收口令）。
 */
export function databaseSubmission(editor: EditorState): DatabaseSubmission {
  if (editor.mode !== 'create' || editor.kind !== 'php') return { error: null, request: null }
  if (!editor.database || editor.database === 'none') return { error: null, request: null }
  const choice = parseDatabaseChoice(editor.database)
  if (!choice) return { error: '数据库实例选择无效，请重新选择。', request: null }
  const database = String(editor.databaseName == null ? '' : editor.databaseName).trim()
  const error = dbNameError(choice.engine, database)
  if (error) return { error, request: null }
  return { error: null, request: { connection: choice.connection, engine: choice.engine, database } }
}

export interface EditorState {
  mode: 'create' | 'edit'
  site: Site | null
  kind: SiteKind
  domain: string
  remark: string
  root: string
  listen: string
  phpVersion: string
  phpSocket: string
  upstream: string
  sendHost: string
  /** 整站 301/302；启用后根目录/PHP/反代/片段都不生效。 */
  redirect: boolean
  redirectTarget: string
  redirectStatus: '301' | '302'
  /** static / html 的 SPA 回退（伪静态）。 */
  spa: boolean
  /** PHP 伪静态预设；空串 = 默认 index.php 回退。 */
  rewrite: string
  /** M16-05：编辑表单里勾选的片段名；写进 spec.snippets。 */
  snippets: string[]
  /** F-20：新建 PHP 站点时顺便建库。'none' 或 `connection|engine`（选择器的 key）。 */
  database: string
  /** F-20：要创建的库名；默认由域名派生，编辑模式不使用。 */
  databaseName: string
  /** 从容器行接入时带过来，创建成功后 toast 给「去反向代理」链接。 */
  fromContainer: ProxyPrefill | null
  errors: EditorErrors
  error: string | null
  /** 编辑前读取现有配置（为了保留 socket / send_host / 别名等未在表单里的字段）。 */
  specError: string | null
  phase: EditorPhase
  /** 没有 zaobot-meta 的外部 / 手写配置：只读，面板不重写。 */
  external: boolean
  /** undefined = 还没读；null = 外部配置（没有 zaobot-meta） */
  baseSpec?: SiteSpecMeta | null
}

export function editorForCreate(kind: SiteKind = 'php', prefill?: ProxyPrefill | null): EditorState {
  const upstream = prefill ? (prefill.host || '127.0.0.1') + ':' + String(prefill.port) : ''
  const domain = prefill?.domain || ''
  return {
    mode: 'create',
    site: null,
    kind,
    domain,
    remark: prefill?.container || '',
    root: '',
    listen: '80',
    phpVersion: '',
    phpSocket: '',
    upstream,
    sendHost: '',
    redirect: false,
    redirectTarget: '',
    redirectStatus: '301',
    spa: false,
    rewrite: '',
    snippets: [],
    /* F-20：默认不建库；库名先按域名派生，用户输入域名时继续跟着走。 */
    database: 'none',
    databaseName: dbNameFromDomain(domain),
    fromContainer: prefill || null,
    errors: {},
    error: null,
    specError: null,
    phase: null,
    external: false,
  }
}

export function editorForEdit(site: Site): EditorState {
  return {
    mode: 'edit',
    site,
    kind: siteKind(site),
    domain: site.domain,
    remark: site.remark || '',
    root: site.root || '',
    listen: portOf(site.listen),
    phpVersion: site.php_version || '',
    phpSocket: '',
    upstream: site.proxy_upstream || '',
    sendHost: '',
    redirect: Boolean(site.redirect_target),
    redirectTarget: site.redirect_target || '',
    redirectStatus: site.redirect_status === 302 ? '302' : '301',
    spa: site.spa === true,
    rewrite: typeof site.rewrite === 'string' ? site.rewrite : '',
    snippets: [],
    /* F-20：编辑不改动已有数据库；字段不在编辑表单里显示。 */
    database: 'none',
    databaseName: '',
    fromContainer: null,
    errors: {},
    error: null,
    specError: null,
    phase: 'load',
    external: false,
  }
}

/** 读到现有配置后把不在表单里的字段补齐（只补没被用户改过的空字段）。
 * external 由调用方按 parsePanelMeta 的结果决定：读取失败不算外部配置。 */
export function applyBaseSpec(
  editor: EditorState,
  base: SiteSpecMeta | null,
  external = false,
): EditorState {
  if (editor.mode !== 'edit') return { ...editor, baseSpec: base, external, phase: null }
  const next: EditorState = { ...editor, baseSpec: base, external, phase: null }
  if (!base) return next
  if (base.remark != null) next.remark = base.remark
  if (base.root != null) next.root = base.root
  if (base.listen) next.listen = base.listen
  if (base.php) {
    next.phpVersion = base.php.version || next.phpVersion
    next.phpSocket = base.php.socket || next.phpSocket
  }
  if (base.proxy) {
    next.upstream = base.proxy.upstream || next.upstream
    next.sendHost = base.proxy.send_host || ''
  }
  if (base.redirect && typeof base.redirect === 'object') {
    next.redirect = Boolean(base.redirect.target)
    next.redirectTarget = String(base.redirect.target || '')
    next.redirectStatus = base.redirect.status === 302 ? '302' : '301'
  } else {
    next.redirect = false
    next.redirectTarget = ''
    next.redirectStatus = '301'
  }
  next.spa = base.spa === true
  next.rewrite = typeof base.rewrite === 'string' ? base.rewrite : ''
  if (Array.isArray(base.snippets)) {
    next.snippets = base.snippets.filter((name) => typeof name === 'string' && name)
  }
  return next
}

export interface EditorSubmission {
  errors: EditorErrors
  params: Record<string, string> | null
  playbook: 'site_create' | 'site_apply'
}

const NEEDS_ROOT: SiteKind[] = ['php', 'static', 'html']

/** 规格 JSON：从现有规格（baseSpec / 列表字段）出发，只改表单管得到的键。 */
export function buildSiteSpec(editor: EditorState, fields: { root: string; listen: string; upstream: string; sendHost: string }): SiteSpecMeta {
  const base: SiteSpecMeta = editor.baseSpec ?? (editor.site ? specFromSite(editor.site) : {})
  const spec: SiteSpecMeta = { ...base, v: 1, kind: editor.kind, domain: editor.domain.trim(), listen: fields.listen }
  const remark = editor.remark.trim()
  if (remark) spec.remark = remark
  else delete spec.remark

  if (NEEDS_ROOT.includes(editor.kind)) {
    if (fields.root) spec.root = fields.root
    else if (!editor.redirect) delete spec.root
  } else {
    delete spec.root
  }

  if (editor.kind === 'php') {
    const php: { version?: string; socket?: string } = { ...(base.php || {}) }
    if (editor.phpVersion.trim()) php.version = editor.phpVersion.trim()
    if (editor.phpSocket.trim()) php.socket = editor.phpSocket.trim()
    if (!php.socket) delete php.socket
    spec.php = php
  } else {
    delete spec.php
  }

  if (editor.kind === 'proxy') {
    const proxy: { upstream?: string; send_host?: string } = { upstream: fields.upstream }
    if (fields.sendHost.trim()) proxy.send_host = fields.sendHost.trim()
    spec.proxy = proxy
  } else {
    delete spec.proxy
  }

  const redirectTarget = editor.redirectTarget.trim()
  if (editor.redirect && redirectTarget) {
    spec.redirect = {
      target: redirectTarget,
      status: editor.redirectStatus === '302' ? 302 : 301,
    }
  } else {
    delete spec.redirect
  }
  if (editor.spa && (editor.kind === 'static' || editor.kind === 'html')) spec.spa = true
  else delete spec.spa
  if (editor.kind === 'php' && editor.rewrite) spec.rewrite = editor.rewrite
  else delete spec.rewrite

  if (Array.isArray(spec.aliases)) {
    const aliases = spec.aliases.filter((alias) => alias && alias !== spec.domain)
    if (aliases.length) spec.aliases = aliases
    else delete spec.aliases
  }
  /* 片段由概览表单管理：勾选即写、全不选即删；https 只保留 base 里的值
   * （HTTPS 页签用 setSiteHttps 单独覆盖），表单不管它。 */
  const snippets = Array.isArray(editor.snippets) ? editor.snippets.filter((name) => name) : []
  if (snippets.length) spec.snippets = snippets
  else delete spec.snippets
  if (base.https) spec.https = base.https
  return spec
}

/** 前端校验 + 参数拼装。新建走 site_create，编辑一律走 site_apply（同名建站会被拒）。 */
export function prepareSubmission(editor: EditorState, siteRoot: string): EditorSubmission {
  const editing = editor.mode === 'edit'
  const playbook = editing ? 'site_apply' : 'site_create'
  const domain = String(editor.domain == null ? '' : editor.domain).trim()
  const remark = String(editor.remark == null ? '' : editor.remark).trim()
  const listen = String(editor.listen == null ? '' : editor.listen).trim() || '80'
  const redirectEnabled = Boolean(editor.redirect)
  const redirectTarget = String(editor.redirectTarget == null ? '' : editor.redirectTarget).trim()
  const redirectStatus = editor.redirectStatus === '302' ? '302' : '301'
  const needsRoot = NEEDS_ROOT.includes(editor.kind) && !redirectEnabled
  const root = needsRoot
    ? (String(editor.root == null ? '' : editor.root).trim() || (domain ? '/var/www/' + domain : ''))
    : ''
  const upstream = String(editor.upstream == null ? '' : editor.upstream).trim()
  const sendHost = String(editor.sendHost == null ? '' : editor.sendHost).trim()
  const phpVersion = String(editor.phpVersion == null ? '' : editor.phpVersion).trim()

  const errors: EditorErrors = {}
  const domainError = isDomain(domain)
  if (domainError) errors.domain = domainError
  if (needsRoot) {
    const rootError = isAbsPath(root)
    if (rootError) errors.root = rootError
  }
  const portError = isPort(listen)
  if (portError) errors.listen = portError
  if (redirectEnabled) {
    const redirectError = redirectTargetError(redirectTarget)
    if (redirectError) errors.redirect = redirectError
  }
  if (!redirectEnabled && editor.kind === 'php' && !phpVersion) errors.php = '请选择 PHP 版本'
  if (editor.spa && editor.kind !== 'static' && editor.kind !== 'html') {
    errors.spa = 'SPA 回退只适用于 HTML 项目'
  }
  /* F-20：库名不合法时不建站（选择器里的错误此前已显示；这里兜住程序化提交）。 */
  if (!redirectEnabled && editor.mode === 'create' && editor.kind === 'php') {
    const database = databaseSubmission(editor)
    if (database.error) errors.database = database.error
  }
  if (!redirectEnabled && editor.kind === 'proxy') {
    const upstreamErr = upstreamError(upstream)
    if (upstreamErr) errors.upstream = upstreamErr
    const sendHostErr = sendHostError(sendHost)
    if (sendHostErr) errors.send_host = sendHostErr
  }

  const params: Record<string, string> = {}
  if (!Object.keys(errors).length && siteRoot) {
    if (editing) {
      const spec = buildSiteSpec(editor, { root, listen, upstream, sendHost })
      params.domain = domain
      params.spec = JSON.stringify(spec)
      params.site_root = siteRoot
      params.nginx_unit = 'nginx'
    } else {
      params.kind = editor.kind
      params.domain = domain
      params.remark = remark
      params.listen = listen
      params.site_root = siteRoot
      if (needsRoot) params.root = root
      if (!redirectEnabled && editor.kind === 'php') {
        params.php_version = phpVersion
        params.php_socket = String(editor.phpSocket == null ? '' : editor.phpSocket).trim()
        if (editor.rewrite) params.rewrite = editor.rewrite
      }
      if (!redirectEnabled && editor.kind === 'proxy') {
        params.proxy_upstream = upstream
        params.proxy_send_host = sendHost
      }
      if (redirectEnabled) {
        params.redirect_target = redirectTarget
        params.redirect_status = redirectStatus
      }
      if (editor.spa && (editor.kind === 'static' || editor.kind === 'html')) {
        params.spa = 'true'
      }
      /* F-12 / B-04：从容器行接入时写 origin=docker 与容器名，
       * 网站列表据此显示「来自容器 <name>」，Docker 页据此显示站点标签。
       * 容器端口由后端从 proxy_upstream 推导（两者本来就该一致）。 */
      if (editor.fromContainer && editor.fromContainer.container) {
        params.origin = 'docker'
        params.container = editor.fromContainer.container
      }
    }
  }

  return {
    errors,
    playbook,
    params: Object.keys(errors).length || !siteRoot ? null : params,
  }
}

/* ---------- 备份完整性校验（C27-04，只读） ---------- */

/** `POST /sites/{domain}/backups/{file}/verify` 的返回；ok=false 不是 HTTP 错误。 */
export interface SiteBackupVerifyResult {
  ok: boolean
  file: string
  bytes?: number
  /** tar 归档里的条目数。 */
  entries?: number
  /** 后端给出的说明；失败时是泛化原因（tar 缺失 / 归档不可读）。 */
  note?: string
}

/**
 * 只读校验一份站点备份：固定 argv `tar -tzf`，不恢复、不删除、不写文件。
 * 校验可能超过普通请求的 30 秒上限（大归档），客户端给 45 秒。
 */
export function verifySiteBackup(
  api: Api,
  domain: string,
  file: string,
): Promise<SiteBackupVerifyResult> {
  return api.post<SiteBackupVerifyResult>(
    '/sites/' + encodeURIComponent(domain) + '/backups/' + encodeURIComponent(file) + '/verify',
    undefined,
    { timeoutMs: 45_000 },
  )
}

/* ---------- 查询钩子 ---------- */

/** 列表只在进入页面 / 手动刷新时取；不做轮询（与 v1 一致）。
 *  enabled=false 时停用（Docker 容器行只在容器页签里读它来标站点标签）。 */
export function useSitesList(enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['sites', 'list'],
    queryFn: () => api.get<SitesListResponse>('/sites'),
    enabled: status === 'authed' && enabled,
    placeholderData: keepPreviousData,
    staleTime: 0,
    retry: false,
  })
}

/** 宿主站点列表：进入宿主站点视图 / 操作成功后刷新。
 *  返回 200 + message + 空列表也是正常状态（探测不到站点目录），不是错误。 */
export function useHostSites(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['sites', 'host'],
    queryFn: () => api.get<HostSitesResponse>('/sites/host'),
    enabled: status === 'authed' && enabled,
    placeholderData: keepPreviousData,
    staleTime: 0,
    retry: false,
  })
}

export function useSiteDetail(domain: string | null) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['sites', 'detail', domain],
    queryFn: () => api.get<Site>('/sites/' + encodeURIComponent(String(domain))),
    enabled: status === 'authed' && Boolean(domain),
    staleTime: 0,
    retry: false,
  })
}

/** 详情页的外部依赖清单：只读复用导入预览的扫描器。
 * source 是站点自己的 config_path；接口不限制目录，只读不写。
 * enabled 由详情页按激活页签控制（概览 / HTTPS 才需要这份规格）。 */
export function useSiteDeps(domain: string | null, source: string | null | undefined, enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['sites', 'preview', domain, source],
    queryFn: () => api.get<ImportPreview>('/sites/import/preview', { query: { source: String(source) } }),
    enabled: status === 'authed' && Boolean(domain) && Boolean(source) && enabled,
    staleTime: 0,
    retry: false,
  })
}

/** 导入对话框每次打开都重新列一次宿主站点（组件随对话框挂载）。 */
export function useImportable(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['sites', 'importable'],
    queryFn: () => api.get<ImportableResponse>('/sites/importable'),
    enabled: status === 'authed' && enabled,
    staleTime: 0,
    refetchOnMount: 'always',
    retry: false,
  })
}

/** 是否被当作 404（站点不存在 / 域名非法）。 */
export function isNotFound(error: unknown): boolean {
  return error instanceof ApiError && error.status === 404
}

/* ---------- 联动：PHP 版本与容器列表 ---------- */

export interface PhpVersion {
  version: string
  socket: string
  fpm_running?: boolean
}

export interface PhpVersionsResponse {
  versions: PhpVersion[]
  source?: string
  hint?: string | null
}

/** 版本探测为空是好状态（扫不到），不是错误：前端据此禁用提交并说明。 */
export function usePhpVersions(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['sites', 'php-versions'],
    queryFn: () => api.get<PhpVersionsResponse>('/sites/php-versions'),
    enabled: status === 'authed' && enabled,
    staleTime: 0,
    refetchOnMount: 'always',
    retry: false,
  })
}

export interface ContainerNameItem {
  name?: string
}

/** 只读容器名集合：判断 origin=docker 的站点上游还在不在。不轮询。 */
export function useContainerNames(enabled: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['sites', 'containers'],
    queryFn: () => api.get<{ items?: ContainerNameItem[] }>('/containers'),
    enabled: status === 'authed' && enabled,
    staleTime: 0,
    retry: false,
  })
}

/* ---------- 从容器接入（F-12 调用） ---------- */

let pendingProxy: ProxyPrefill | null = null

/**
 * F-12 的容器行调用：记下预填参数并跳到网站页的反向代理页签。
 * 返回值只是给调用方记录用；真正打开对话框由 SitesPage 消费 pending。
 */
export function openProxyFromContainer(input: ProxyPrefill): ProxyPrefill {
  const port = Number(input && input.port)
  pendingProxy = {
    container: String(input.container || ''),
    port: Number.isFinite(port) ? port : String(input.port),
    host: input.host || '127.0.0.1',
    domain: input.domain || '',
  }
  if (typeof window !== 'undefined') {
    pushCleanUrl('/sites?type=proxy&create=proxy')
  }
  return pendingProxy
}

/** SitesPage 挂载时取一次；取走即清，避免下次刷新又弹对话框。 */
export function takeProxyPrefill(): ProxyPrefill | null {
  const value = pendingProxy
  pendingProxy = null
  return value
}

/** 测试与 F-12 的清理入口。 */
export function clearProxyPrefill(): void {
  pendingProxy = null
}