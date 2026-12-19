/* 全局搜索的纯数据层：最近访问、页面、常用动作与已加载资源的结果模型。
 *
 * 不在 lib 里发请求：页面/站点/证书/数据库查询由组件按“打开才请求”挂载，
 * 这里只负责把已知数据过滤、排序、变成可点击结果。 */

import { ROUTES, navRoutes } from './routes'
import type { Site } from './sites'
import { siteRedirectLabel, siteTypeLabel } from './sites'
import type { Cert } from './certs'
import type { DbConnection } from './db'
import type { ContainerItem } from './containers'

export type SearchKind = 'recent' | 'page' | 'action' | 'container' | 'site' | 'cert' | 'database'

export interface SearchResult {
  id: string
  kind: SearchKind
  title: string
  subtitle: string
  href: string
  badge?: string
}

export interface SearchGroup {
  kind: SearchKind
  label: string
  items: SearchResult[]
}

export const SEARCH_LIMIT = 6

/** 最近访问最多保留 5 条：列表短才扫得快。 */
const RECENT_LIMIT = 5

const ACTIONS: Array<Omit<SearchResult, 'id' | 'kind'> & { keywords: string }> = [
  {
    title: '新建 PHP 站点',
    subtitle: '网站 → 新建站点，选择 PHP 项目',
    href: '/sites?type=php',
    badge: '动作',
    keywords: '新建 网站 站点 php 项目',
  },
  {
    title: '新建反向代理',
    subtitle: '网站 → 新建站点，把域名转到本机端口',
    href: '/sites?type=proxy',
    badge: '动作',
    keywords: '新建 网站 站点 反向代理 proxy 上游',
  },
  {
    title: '新建 HTML 项目',
    subtitle: '网站 → 新建站点，静态目录或 SPA',
    href: '/sites?type=html',
    badge: '动作',
    keywords: '新建 网站 站点 html 静态 spa',
  },
  {
    title: '面板完整备份',
    subtitle: '创建、校验、下载与停机恢复说明',
    href: '/settings?tab=backup',
    badge: '设置',
    keywords: '备份 恢复 backup 下载 设置',
  },
  {
    title: '系统身份：主机名与时区',
    subtitle: '修改整台服务器的主机名或时区',
    href: '/settings?tab=system',
    badge: '设置',
    keywords: '系统 主机名 时区 hostname timezone 设置',
  },
  {
    title: '安全检测',
    subtitle: '安全 → 检测：SSH、监听端口、防火墙与面板自身风险',
    href: '/security/audit',
    badge: '安全',
    keywords: '安全 检测 审计 ssh 端口 防火墙',
  },
  {
    title: 'WAF',
    subtitle: '安全 → WAF：nginx 原生规则、IP 黑白名单与拦截日志',
    href: '/security/waf',
    badge: '安全',
    keywords: '安全 waf 防火墙 nginx 规则',
  },
]

/** 词边界：空格、斜杠、中点、冒号、连字符。 */
const WORD_BOUNDARY = ' /·:-'

function compactPath(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

/** 把 path 放到最前、去重、截 5；空串/非法值忽略。 */
export function pushRecentPath(recent: string[], path: string): string[] {
  const clean: string[] = []
  for (const value of Array.isArray(recent) ? recent : []) {
    const item = compactPath(value)
    if (item && !clean.includes(item)) clean.push(item)
  }
  const next = compactPath(path)
  if (!next) return clean.slice(0, RECENT_LIMIT)
  return [next, ...clean.filter((item) => item !== next)].slice(0, RECENT_LIMIT)
}

function tokensOf(query: string): string[] {
  return query.trim().toLowerCase().split(/\s+/).filter(Boolean)
}

function isSubsequence(text: string, token: string): boolean {
  let index = 0
  for (let i = 0; i < text.length && index < token.length; i += 1) {
    if (text[i] === token[index]) index += 1
  }
  return index === token.length
}

/** 单 token 分层：整串 1000 > 前缀 300 > 词边界 120 > 子串 60 > 子序列 15。 */
function tokenScore(text: string, token: string): number {
  if (text === token) return 1000
  if (text.startsWith(token)) return 300
  let from = 0
  while (from <= text.length) {
    const index = text.indexOf(token, from)
    if (index < 0) break
    if (index > 0 && WORD_BOUNDARY.includes(text[index - 1])) return 120
    from = index + 1
  }
  if (text.includes(token)) return 60
  return isSubsequence(text, token) ? 15 : 0
}

/** 全部 token 都命中才累加；任一 token 不命中返回 0。 */
function scoreText(text: string, tokens: string[]): number {
  if (!tokens.length) return 0
  const hay = text.toLowerCase()
  let score = 0
  for (const token of tokens) {
    const part = tokenScore(hay, token)
    if (!part) return 0
    score += part
  }
  return score
}

type RankedItem = SearchResult & { searchText: string }

function rank(items: RankedItem[], tokens: string[]): RankedItem[] {
  if (!tokens.length) return items
  return items
    .map((item) => ({ item, score: scoreText(item.searchText, tokens) }))
    .filter((entry) => entry.score > 0)
    .sort((a, b) => b.score - a.score)
    .map((entry) => entry.item)
}

function strip(item: RankedItem): SearchResult {
  const { searchText: _searchText, ...result } = item
  return result
}

/** 最近访问只认导航路由；详情页 path 不出现。空查询保持传入顺序（最近优先）。 */
function recentResults(recent: string[], tokens: string[]): SearchResult[] {
  const routes = new Map(ROUTES.map((route) => [route.path, route]))
  const items: RankedItem[] = []
  for (const value of recent) {
    const path = compactPath(value)
    if (!path) continue
    const route = routes.get(path)
    if (!route?.label) continue
    if (items.some((item) => item.href === path)) continue
    items.push({
      id: 'recent:' + path,
      kind: 'recent',
      title: route.label,
      subtitle: path,
      href: path,
      badge: '最近',
      searchText: route.label + ' ' + path,
    })
  }
  return rank(items, tokens).slice(0, RECENT_LIMIT).map(strip)
}

function pageResults(tokens: string[], exclude: Set<string>): SearchResult[] {
  const items: RankedItem[] = navRoutes()
    .filter((route) => route.label && !exclude.has(route.path))
    .map((route) => {
      const title = route.label || route.path
      const subtitle = [route.group ? groupLabel(route.group) : '', route.path].filter(Boolean).join(' · ')
      return {
        id: 'page:' + route.path,
        kind: 'page' as const,
        title,
        subtitle,
        href: route.path,
        badge: '页面',
        searchText: [title, subtitle, ...(route.keywords || [])].join(' '),
      }
    })
  return rank(items, tokens)
    .slice(0, tokens.length ? SEARCH_LIMIT : 100)
    .map(strip)
}

function groupLabel(id: string): string {
  const labels: Record<string, string> = {
    duty: '值班',
    bot: 'Bot',
    res: '资源',
    guard: '保障',
    security: '安全',
    sys: '系统',
  }
  return labels[id] || id
}

function actionResults(tokens: string[]): SearchResult[] {
  const items: RankedItem[] = ACTIONS.map(({ keywords, ...item }, index) => ({
    ...item,
    id: 'action:' + index,
    kind: 'action' as const,
    searchText: [item.title, item.subtitle, keywords].join(' '),
  }))
  return rank(items, tokens).slice(0, SEARCH_LIMIT).map(strip)
}

function containerResults(containers: ContainerItem[], tokens: string[]): SearchResult[] {
  if (!tokens.length) return []
  const items: RankedItem[] = containers
    .filter((item) => item && typeof item.name === 'string' && item.name !== '')
    .map((item) => ({
      id: 'container:' + item.name,
      kind: 'container' as const,
      title: item.name,
      subtitle: [item.image, item.compose_project].filter(Boolean).join(' · '),
      href: '/containers?tab=containers&name=' + encodeURIComponent(item.name),
      badge: '容器',
      searchText: [item.name, item.image, item.compose_project].filter(Boolean).join(' '),
    }))
  return rank(items, tokens).slice(0, SEARCH_LIMIT).map(strip)
}

function siteResults(sites: Site[], tokens: string[]): SearchResult[] {
  if (!tokens.length) return []
  const items: RankedItem[] = sites
    .filter((site) => site && typeof site.domain === 'string')
    .map((site) => {
      const type = siteTypeLabel(site)
      const redirect = siteRedirectLabel(site)
      return {
        id: 'site:' + site.domain,
        kind: 'site' as const,
        title: site.domain,
        subtitle: [type, redirect, site.remark].filter(Boolean).join(' · '),
        href: '/sites/' + encodeURIComponent(site.domain),
        badge: site.redirect_target ? '重定向' : '站点',
        searchText: [
          site.domain,
          ...(site.server_names || []),
          site.root || '',
          site.remark || '',
          type,
          site.redirect_target || '',
        ].join(' '),
      }
    })
  return rank(items, tokens).slice(0, SEARCH_LIMIT).map(strip)
}

function certResults(certs: Cert[], tokens: string[]): SearchResult[] {
  if (!tokens.length) return []
  const items: RankedItem[] = certs
    .filter((cert) => cert && (cert.name || cert.domain))
    .map((cert) => ({
      id: 'cert:' + cert.id,
      kind: 'cert' as const,
      title: cert.name || cert.domain,
      subtitle: [cert.domain, cert.source, cert.days_left < 0 ? '已过期' : '剩余 ' + cert.days_left + ' 天'].filter(Boolean).join(' · '),
      href: '/sites?view=certs',
      badge: '证书',
      searchText: [cert.name, cert.domain, cert.source].filter(Boolean).join(' '),
    }))
  return rank(items, tokens).slice(0, SEARCH_LIMIT).map(strip)
}

function databaseResults(connections: DbConnection[], tokens: string[]): SearchResult[] {
  if (!tokens.length) return []
  const items: RankedItem[] = connections
    .filter((item) => item && item.id)
    .map((item) => ({
      id: 'db:' + item.id,
      kind: 'database' as const,
      title: item.name || item.id,
      subtitle: [item.engine, item.username, item.host, item.port].filter(Boolean).join(' · '),
      href:
        '/databases?connection=' + encodeURIComponent(item.id) +
        '&engine=' + encodeURIComponent(String(item.engine || 'mysql')) +
        '&tab=databases',
      badge: '数据库',
      searchText: [item.name, item.host, item.username, item.engine].filter(Boolean).join(' '),
    }))
  return rank(items, tokens).slice(0, SEARCH_LIMIT).map(strip)
}

export interface SearchInput {
  query?: unknown
  /** 最近访问的 pathname，最近在前，最多 5 条。 */
  recent?: string[]
  sites?: Site[] | null
  certs?: Cert[] | null
  connections?: DbConnection[] | null
  containers?: ContainerItem[] | null
}

/** 最近访问非空时置顶；页面与动作始终按查询过滤；资源只在有查询时出现，避免空搜拉一屏。 */
export function buildSearchResults(input: SearchInput): SearchGroup[] {
  const tokens = tokensOf(typeof input.query === 'string' ? input.query : '')
  const recent = Array.isArray(input.recent) ? input.recent : []
  const recentItems = recentResults(recent, tokens)
  const recentPaths = new Set(recent.map(compactPath).filter(Boolean))

  const groups: SearchGroup[] = []
  if (recentItems.length) {
    groups.push({ kind: 'recent', label: '最近访问', items: recentItems })
  }
  groups.push(
    { kind: 'page', label: '页面', items: pageResults(tokens, recentPaths) },
    { kind: 'action', label: '常用动作', items: actionResults(tokens) },
  )
  if (tokens.length) {
    groups.push(
      { kind: 'container', label: '容器', items: containerResults(input.containers || [], tokens) },
      { kind: 'site', label: '站点', items: siteResults(input.sites || [], tokens) },
      { kind: 'cert', label: '证书', items: certResults(input.certs || [], tokens) },
      { kind: 'database', label: '数据库连接', items: databaseResults(input.connections || [], tokens) },
    )
  }
  return groups.filter((group) => group.items.length > 0)
}
