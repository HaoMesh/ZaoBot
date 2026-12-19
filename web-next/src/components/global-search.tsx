/* 全局搜索：Ctrl/Cmd+K 打开，搜索最近访问、页面、常用动作、站点、证书与数据库连接。
 *
 * 资源查询只在面板打开时启用；关闭后不刷新。没有后端搜索接口，过滤在本地完成。
 * 键盘：↑/↓ 选择、Enter 打开、Esc 关闭；搜索词与选中项不写地址栏。
 * 最近访问只记 pathname（localStorage），不记查询词。 */

import { useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from 'react'
import { useLocation, useNavigate } from 'react-router'
import {
  ContainerIcon,
  DatabaseIcon,
  FileTextIcon,
  GlobeIcon,
  HistoryIcon,
  Loader2Icon,
  SearchIcon,
  ShieldCheckIcon,
  SparklesIcon,
  type LucideIcon,
} from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import {
  buildSearchResults,
  pushRecentPath,
  type SearchKind,
  type SearchResult,
} from '@/lib/global-search'
import { useSitesList } from '@/lib/sites'
import { useCerts } from '@/lib/certs'
import { useDbConnections } from '@/lib/db'
import { useContainersList } from '@/lib/containers'
import { cn } from '@/lib/utils'

const RECENT_KEY = 'zaobot.search.recent'
const RECENT_MAX = 5

function readRecentPaths(): string[] {
  try {
    const raw = window.localStorage.getItem(RECENT_KEY)
    if (!raw) return []
    const parsed: unknown = JSON.parse(raw)
    if (!Array.isArray(parsed)) return []
    return parsed
      .filter((item): item is string => typeof item === 'string' && item.trim() !== '')
      .slice(0, RECENT_MAX)
  } catch {
    return []
  }
}

function writeRecentPaths(paths: string[]): void {
  try {
    window.localStorage.setItem(RECENT_KEY, JSON.stringify(paths))
  } catch {
    /* 隐私模式或配额已满：最近访问只是增强，读写失败不影响搜索。 */
  }
}

const KIND_ICON: Record<SearchKind, LucideIcon> = {
  recent: HistoryIcon,
  page: FileTextIcon,
  action: SparklesIcon,
  container: ContainerIcon,
  site: GlobeIcon,
  cert: ShieldCheckIcon,
  database: DatabaseIcon,
}

export interface GlobalSearchProps {
  open: boolean
  onOpenChange: (open: boolean) => void
}

export function GlobalSearch({ open, onOpenChange }: GlobalSearchProps) {
  const navigate = useNavigate()
  const location = useLocation()
  const [query, setQuery] = useState('')
  const [active, setActive] = useState(0)
  const [recent, setRecent] = useState<string[]>(readRecentPaths)
  const previousPath = useRef(location.pathname)
  const inputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)

  /* 资源查询只在打开时挂载；页面已有缓存时不会重复请求。 */
  const sites = useSitesList(open)
  const certs = useCerts(open)
  const connections = useDbConnections(open)
  const containers = useContainersList(open, { poll: false })

  /* 首次挂载记下当前页但不写入；之后路径变化时把出发页写进最近访问。 */
  useEffect(() => {
    const current = location.pathname
    const previous = previousPath.current
    if (current === previous) return
    previousPath.current = current
    setRecent((paths) => pushRecentPath(paths, previous))
  }, [location.pathname])

  useEffect(() => {
    writeRecentPaths(recent)
  }, [recent])

  const groups = useMemo(
    () =>
      buildSearchResults({
        query,
        recent,
        sites: sites.data?.items,
        certs: certs.data?.items,
        connections: connections.data?.items,
        containers: containers.data?.items,
      }),
    [query, recent, sites.data, certs.data, connections.data, containers.data],
  )
  const flat = useMemo(() => groups.flatMap((group) => group.items), [groups])

  useEffect(() => {
    if (open) {
      setQuery('')
      setActive(0)
      window.setTimeout(() => inputRef.current?.focus(), 30)
    }
  }, [open])

  useEffect(() => {
    setActive(0)
  }, [query])

  useEffect(() => {
    if (active >= flat.length) setActive(Math.max(0, flat.length - 1))
  }, [active, flat.length])

  useEffect(() => {
    const onKey = (event: globalThis.KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== 'k') return
      // 终端里的 Ctrl+K 是「删到行尾」，输入法组合期间也不该抢；按住不放的
      // 重复事件会把搜索反复开关。其余输入框（含 Bot 输入框）保持全局可用。
      if (event.repeat || event.isComposing) return
      const target = event.target instanceof Element ? event.target : null
      if (target?.closest('.xterm, [contenteditable="true"], textarea')) return
      event.preventDefault()
      onOpenChange(!open)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open, onOpenChange])

  useEffect(() => {
    const node = listRef.current?.querySelector<HTMLElement>('[data-active="true"]')
    node?.scrollIntoView({ block: 'nearest' })
  }, [active])

  function choose(item: SearchResult | undefined) {
    if (!item) return
    onOpenChange(false)
    navigate(item.href)
  }

  function onInputKeyDown(event: ReactKeyboardEvent<HTMLInputElement>) {
    if (event.key === 'ArrowDown') {
      event.preventDefault()
      setActive((index) => (flat.length ? (index + 1) % flat.length : 0))
    } else if (event.key === 'ArrowUp') {
      event.preventDefault()
      setActive((index) => (flat.length ? (index - 1 + flat.length) % flat.length : 0))
    } else if (event.key === 'Enter') {
      event.preventDefault()
      choose(flat[active])
    } else if (event.key === 'Home') {
      event.preventDefault()
      setActive(0)
    } else if (event.key === 'End') {
      event.preventDefault()
      setActive(Math.max(0, flat.length - 1))
    }
  }

  const loading = open && (sites.isPending || certs.isPending || connections.isPending || containers.isPending)
  const failed = open && (sites.isError || certs.isError || connections.isError || containers.isError)

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="top-[12vh] translate-y-0 gap-0 p-0 sm:max-w-xl" showCloseButton={false}>
        <DialogHeader className="sr-only">
          <DialogTitle>全局搜索</DialogTitle>
          <DialogDescription>搜索页面、容器、站点、证书与数据库连接</DialogDescription>
        </DialogHeader>

        <div className="flex items-center gap-2 border-b border-border px-3">
          <SearchIcon className="size-4 shrink-0 text-ink-3" aria-hidden="true" />
          <Input
            ref={inputRef}
            className="h-11 border-0 bg-transparent px-0 shadow-none focus-visible:ring-0"
            placeholder="搜索页面、容器、站点、证书、数据库连接…"
            aria-label="全局搜索关键词"
            autoComplete="off"
            spellCheck={false}
            value={query}
            role="combobox"
            aria-expanded={flat.length > 0}
            aria-autocomplete="list"
            aria-controls="global-search-results"
            aria-activedescendant={flat[active] ? 'global-search-item-' + flat[active].id : undefined}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={onInputKeyDown}
          />
          <kbd className="hidden shrink-0 rounded border border-border bg-muted px-1.5 py-0.5 text-[11px] text-ink-3 sm:inline">
            Esc
          </kbd>
        </div>

        <div
          id="global-search-results"
          ref={listRef}
          role="listbox"
          aria-label="全局搜索结果"
          className="max-h-[60vh] min-h-[120px] overflow-y-auto p-2"
        >
          {flat.length === 0 ? (
            <div className="flex flex-col items-center gap-1 px-4 py-10 text-center text-sm text-ink-3">
              <SearchIcon className="size-5" />
              <p>{query.trim() ? '没有匹配的页面或资源。' : '输入关键字开始搜索。'}</p>
              <p className="text-xs">可以搜页面、最近访问、容器、域名、证书、数据库连接，或“备份”“重定向”。</p>
            </div>
          ) : (
            groups.map((group) => {
              const labelId = 'global-search-group-' + group.kind
              return (
                <section
                  key={group.kind}
                  role="group"
                  aria-labelledby={labelId}
                  className="mb-1 last:mb-0"
                >
                  <p id={labelId} className="px-2 py-1 text-[11px] font-medium text-ink-3">
                    {group.label}
                  </p>
                  {group.items.map((item) => {
                    const index = flat.indexOf(item)
                    const selected = index === active
                    const Icon = KIND_ICON[item.kind]
                    return (
                      <button
                        key={item.id}
                        id={'global-search-item-' + item.id}
                        type="button"
                        role="option"
                        tabIndex={-1}
                        aria-selected={selected}
                        data-active={selected || undefined}
                        className={cn(
                          'flex w-full min-w-0 items-center gap-3 rounded-md px-2.5 py-2 text-left outline-none transition-colors',
                          selected ? 'bg-accent text-accent-foreground' : 'hover:bg-muted',
                        )}
                        onMouseEnter={() => setActive(index)}
                        onClick={() => choose(item)}
                      >
                        <span className="grid size-7 shrink-0 place-items-center rounded-md border border-border bg-card text-ink-3">
                          <Icon className="size-3.5" aria-hidden="true" />
                        </span>
                        <span className="flex min-w-0 flex-1 flex-col">
                          <span className="truncate text-sm">{item.title}</span>
                          <span className="truncate text-xs text-ink-3" title={item.subtitle}>
                            {item.subtitle}
                          </span>
                        </span>
                        {item.badge ? <Badge variant="muted" className="shrink-0">{item.badge}</Badge> : null}
                      </button>
                    )
                  })}
                </section>
              )
            })
          )}
        </div>

        <div className="flex min-h-9 items-center gap-2 border-t border-border px-3 text-[11px] text-ink-3">
          {loading ? (
            <span className="flex items-center gap-1">
              <Loader2Icon className="size-3 animate-spin" /> 正在读取站点/证书/数据库/容器…
            </span>
          ) : failed ? (
            <span>部分资源读取失败；页面与动作仍可搜索。</span>
          ) : (
            <span>↑↓ 选择 · Enter 打开 · Esc 关闭</span>
          )}
        </div>
      </DialogContent>
    </Dialog>
  )
}
