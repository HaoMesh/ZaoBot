import routePaths from './route-paths.json'
import type { LucideIcon } from 'lucide-react'
import {
  ActivityIcon,
  BookOpenIcon,
  BoxesIcon,
  BrainIcon,
  ClipboardCheckIcon,
  ContainerIcon,
  DatabaseIcon,
  FolderIcon,
  GlobeIcon,
  HardDriveIcon,
  LayoutDashboardIcon,
  LayoutGridIcon,
  ListTodoIcon,
  LogsIcon,
  MessagesSquareIcon,
  NetworkIcon,
  ServerCogIcon,
  ServerIcon,
  SettingsIcon,
  ShieldIcon,
  SlidersHorizontalIcon,
  SparklesIcon,
  TimerIcon,
  UsersIcon,
} from 'lucide-react'

export interface RouteDef {
  path: string
  page: string
  group?: string
  label?: string
  icon?: LucideIcon
  key?: string
  parent?: string
  /** 保留路由与快捷键，但不在侧栏显示（例如安全组的父入口）。 */
  nav?: boolean
  /** 额外的搜索关键词（全局搜索用）。 */
  keywords?: string[]
}

export const GROUPS = [
  { id: 'duty', label: '值班' },
  { id: 'bot', label: 'Bot' },
  { id: 'res', label: '资源' },
  { id: 'guard', label: '保障' },
  { id: 'security', label: '安全' },
  { id: 'sys', label: '系统' },
]

/** 与 v1 `js/app/routes.js` 同一套路径、分组、快捷键。
 *
 * 路径清单的唯一来源是 `route-paths.json`：服务端用它生成 clean URL 白名单
 * （`crates/server/build.rs` 嵌进二进制），这里只按 path 合并页面元数据，
 * 不再手写第二份路径。隐藏重定向仍保留路径，但不进入导航与快捷键。 */
type RouteMeta = Omit<RouteDef, 'path'>

const ROUTE_META: Record<string, RouteMeta> = {
  '/': { page: 'overview', group: 'duty', label: '总览', icon: LayoutDashboardIcon, key: 'o' },
  '/bot': { page: 'agent', group: 'bot', label: '对话', icon: MessagesSquareIcon, key: 'a' },
  // 助理工作台已移除：旧地址重定向到对话页，路径保留给书签与 clean URL 白名单。
  '/assistants': { page: 'assistants', group: 'bot', label: '助理', nav: false },
  '/assistants/apps': { page: 'assistants', group: 'bot', label: '应用', icon: LayoutGridIcon, keywords: ['预设', '技能', '连接器', 'MCP', '浏览器'] },
  '/assistants/knowledge': { page: 'assistants', group: 'bot', label: '知识库', icon: BookOpenIcon, parent: '/assistants' },
  '/sites': { page: 'sites', group: 'res', label: '网站', icon: GlobeIcon, key: 's' },
  '/sites/:domain': { page: 'sites', parent: '/sites' },
  '/apps': { page: 'apps', group: 'res', label: '软件市场', icon: BoxesIcon },
  '/databases': { page: 'databases', group: 'res', label: '数据库', icon: DatabaseIcon, key: 'd' },
  '/containers': { page: 'containers', group: 'res', label: 'Docker', icon: ContainerIcon, key: 'c' },
  '/files': { page: 'files', group: 'res', label: '文件', icon: FolderIcon, key: 'f' },
  '/metrics': { page: 'metrics', group: 'guard', label: '监控', icon: ActivityIcon, key: 'm' },
  '/security': { page: 'security', group: 'security', label: '安全', icon: ShieldIcon, key: 'x', nav: false },
  '/security/firewall': { page: 'security', group: 'security', label: '防火墙', icon: ShieldIcon, parent: '/security' },
  '/security/waf': { page: 'security', group: 'security', label: 'WAF', icon: ShieldIcon, parent: '/security' },
  '/security/ssh': { page: 'security', group: 'security', label: 'SSH管理', icon: ShieldIcon, parent: '/security' },
  '/security/audit': { page: 'security', group: 'security', label: '检测', icon: ShieldIcon, parent: '/security' },
  '/security/:section': { page: 'security', parent: '/security' },
  '/logs': { page: 'logs', group: 'guard', label: '日志与告警', icon: LogsIcon },
  // 待批准放在保障组：提案是安全确认门的一部分，不设快捷键。
  '/approvals': { page: 'approvals', group: 'guard', label: '待批准', icon: ClipboardCheckIcon },
  // 环境自动接管后不再占侧栏；保留隐藏诊断页，供站点/WAF/容器错误提示与直接访问。
  '/env': { page: 'env', label: '环境', icon: ServerIcon },
  '/services': { page: 'services', group: 'sys', label: '服务与进程', icon: ServerCogIcon, key: 'v' },
  '/disks': { page: 'disks', group: 'sys', label: '磁盘', icon: HardDriveIcon },
  '/users': { page: 'users', group: 'sys', label: '用户', icon: UsersIcon },
  '/network': { page: 'network', group: 'sys', label: '网络', icon: NetworkIcon },
  '/timers': { page: 'timers', group: 'bot', label: '定时任务', icon: TimerIcon },
  '/settings': { page: 'settings', group: 'sys', label: '设置', icon: SettingsIcon, key: ',' },
  '/settings/:section': { page: 'settings', parent: '/settings' },
}

export const ROUTES: RouteDef[] = (routePaths as string[]).map((path) => {
  const meta = ROUTE_META[path]
  if (!meta) throw new Error(`route-paths.json 含未定义的页面路径：${path}`)
  return { path, ...meta }
})

export function navRoutes(): RouteDef[] {
  return ROUTES.filter((route) => route.group && route.label && route.nav !== false)
}

/** 对话页内部的页签也能从侧栏直接进入：URL 仍是 /agent?tab=…，
 * 路由表不动，只在导航里追加一条带 query 的入口。 */
export interface NavEntry extends RouteDef {
  to?: string
  tab?: string
}

const AGENT_TAB_NAV: NavEntry[] = [
  { path: '/bot', page: 'agent', group: 'bot', label: '能做什么', icon: SparklesIcon, tab: 'abilities', to: '/bot?tab=abilities' },
  { path: '/bot', page: 'agent', group: 'bot', label: '记忆', icon: BrainIcon, tab: 'memory', to: '/bot?tab=memory' },
  { path: '/bot', page: 'agent', group: 'bot', label: '例行任务', icon: ListTodoIcon, tab: 'routines', to: '/bot?tab=routines' },
  { path: '/bot', page: 'agent', group: 'bot', label: '设置', icon: SlidersHorizontalIcon, tab: 'settings', to: '/bot?tab=settings' },
]

/** 导航项的最终地址：页签入口带 query，其余就是路由 path。 */
export function navHref(route: RouteDef | NavEntry): string {
  return (route as NavEntry).to || route.path
}

/** 侧栏高亮：页签入口按 ?tab= 精确匹配；对话只在没有页签参数时高亮；
 * 应用整合页任意 ?tab= 都亮；/assistants 只是隐藏重定向，不参与导航。 */
export function navActive(route: RouteDef | NavEntry, pathname: string, search: string): boolean {
  const tab = new URLSearchParams(search).get('tab')
  const entry = route as NavEntry
  if (entry.tab) return pathname === route.path && tab === entry.tab
  if (route.path === '/bot') return pathname === '/bot' && (tab === null || tab === '' || tab === 'chat')
  if (route.path === '/' || route.path === '/assistants/apps' || route.group === 'security') return pathname === route.path
  return pathname === route.path || pathname.startsWith(route.path + '/')
}

/** 页面标题：对话页按当前页签给出更准确的名字。 */
export function pageLabelForLocation(pathname: string, search: string): string {
  if (pathname === '/bot') {
    const tab = new URLSearchParams(search).get('tab')
    if (tab === 'memory') return '记忆'
    if (tab === 'settings') return '设置'
    if (tab === 'abilities') return '能做什么'
    if (tab === 'routines') return '例行任务'
  }
  return labelForPath(pathname)
}

export function visibleGroups(): Array<{ id: string; label: string; items: NavEntry[] }> {
  return GROUPS.map((group) => ({
    ...group,
    items: navRoutes()
      .filter((route) => route.group === group.id)
      .flatMap((route) => (route.path === '/bot' ? [route as NavEntry, ...AGENT_TAB_NAV] : [route as NavEntry])),
  })).filter((group) => group.items.length > 0)
}

export function shortcutRoutes(): RouteDef[] {
  // 隐藏父入口仍可保留快捷键；侧栏可见性只由 navRoutes 控制。
  return ROUTES.filter((route) => route.group && route.key)
}

function segments(path: string): string[] {
  return path.split('/').filter(Boolean)
}

/** 静态段优先于参数段。 */
export function matchRoute(path: string): { route: RouteDef; params: Record<string, string> } | null {
  const target = segments(path)
  const ordered = ROUTES.map((route, index) => ({
    route,
    index,
    params: (route.path.match(/:/g) || []).length,
  })).sort((a, b) => a.params - b.params || a.index - b.index)

  for (const { route } of ordered) {
    const pattern = segments(route.path)
    if (pattern.length !== target.length) continue
    const params: Record<string, string> = {}
    let ok = true
    for (let i = 0; i < pattern.length; i++) {
      const piece = pattern[i]
      if (piece.startsWith(':')) {
        params[piece.slice(1)] = decodeURIComponent(target[i])
      } else if (piece !== target[i]) {
        ok = false
        break
      }
    }
    if (ok) return { route, params }
  }
  return null
}

export function labelForPath(path: string): string {
  const match = matchRoute(path)
  if (!match) return '页面不存在'
  // 静态子路由自己已有标签；无标签的参数化路由沿用父路由标签。
  if (match.route.label) return match.route.label
  const base = match.route.parent ? ROUTES.find((item) => item.path === match.route.parent) : match.route
  return base?.label || '页面不存在'
}

export function groupLabelForPath(path: string): string | null {
  const match = matchRoute(path)
  if (!match) return null
  const base = match.route.parent ? ROUTES.find((item) => item.path === match.route.parent) : match.route
  if (!base?.group) return null
  return GROUPS.find((group) => group.id === base.group)?.label || null
}

export function basePathOf(path: string): string {
  const match = matchRoute(path)
  if (!match) return path
  return match.route.parent || match.route.path
}

