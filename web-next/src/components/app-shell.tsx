import { useCallback, useLayoutEffect, useState } from 'react'
import { Link, useLocation } from 'react-router'
import { CheckIcon, MenuIcon, PanelRightIcon, SearchIcon, UserIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { ChangePasswordDialog } from '@/components/change-password-dialog'
import { GlobalSearch } from '@/components/global-search'
import { ShortcutsDialog } from '@/components/shortcuts-dialog'
import { AgentDock } from '@/components/agent/agent-dock'
import { useShortcuts } from '@/hooks/use-shortcuts'
import { useSystemInfo } from '@/lib/queries'
import { visibleGroups, groupLabelForPath, labelForPath, pageLabelForLocation, navHref, navActive, basePathOf } from '@/lib/routes'
import { useServices } from '@/lib/services'
import { useTheme, type ThemeChoice } from '@/lib/theme'
import { DOCK_READY } from '@/lib/config'
import { useAgentStore } from '@/lib/agent/store'
import { cn } from '@/lib/utils'

function Nav({ onNavigate }: { onNavigate?: () => void }) {
  const { data, isError } = useSystemInfo()
  const { pathname, search } = useLocation()
  const host = isError || !data ? '—' : (data.hostname || '—')
  const version = isError || !data ? '—' : `v${data.zaobot_version || '—'} · ${data.arch || '—'}`

  return (
    <nav className="flex min-h-full flex-col gap-2 px-2 py-3" aria-label="主导航">
      <Link to="/" onClick={onNavigate} className="flex items-center gap-2 px-2 pb-2 text-foreground no-underline">
        <span className="grid size-6 place-items-center rounded-md bg-primary text-xs font-bold text-primary-foreground" aria-hidden="true">Z</span>
        <span className="text-[15px] font-semibold">ZaoBot</span>
      </Link>
      <div className="flex flex-col gap-2">
        {visibleGroups().map((group) => (
          <section key={group.id} className="flex flex-col gap-0.5">
            <p className="px-2 pt-2 pb-1 text-xs text-ink-3">{group.label}</p>
            {group.items.map((route) => {
              const Icon = route.icon
              const href = navHref(route)
              const active = navActive(route, pathname, search)
              return (
                <Link
                  key={href}
                  to={href}
                  onClick={onNavigate}
                  aria-current={active ? 'page' : undefined}
                  className={cn(
                    'group relative flex h-9 items-center gap-2.5 rounded-lg px-2.5 text-sm text-ink-2 no-underline transition-all duration-150 hover:bg-muted hover:text-foreground',
                    active &&
                      'bg-accent font-medium text-accent-foreground shadow-xs hover:bg-accent hover:text-accent-foreground',
                  )}
                >
                  {Icon ? <Icon className="size-4 transition-transform duration-150 group-hover:scale-105" /> : null}
                  <span>{route.label}</span>
                </Link>
              )
            })}
          </section>
        ))}
      </div>
      <div className="mt-auto flex flex-col gap-0.5 px-2 pt-3 text-xs text-ink-3">
        <span className="truncate" title={host}>{host}</span>
        <span className="mono truncate" title={version}>{version}</span>
      </div>
    </nav>
  )
}

function TopBar({
  onOpenNav,
  onToggleDock,
  onChangePassword,
  onOpenSearch,
}: {
  onOpenNav: () => void
  onToggleDock: () => void
  onChangePassword: () => void
  onOpenSearch: () => void
}) {
  const { pathname, search } = useLocation()
  const { user, logout } = useServices()
  const theme = useTheme()
  const group = groupLabelForPath(pathname)
  const page = pageLabelForLocation(pathname, search)
  const parent = group === '安全' && page !== '安全' ? '安全' : null
  const isAgentPage = pathname === '/bot'

  const themeItems: Array<[ThemeChoice, string]> = [
    ['light', '浅色'],
    ['dark', '深色'],
    ['system', '跟随系统'],
  ]

  return (
    <header className="flex h-12 shrink-0 items-center justify-between gap-3 border-b border-border bg-card px-3">
      <div className="flex min-w-0 items-center gap-2">
        <Button variant="ghost" size="icon-sm" className="hidden max-[959px]:inline-flex" aria-label="打开导航" onClick={onOpenNav}>
          <MenuIcon />
        </Button>
        <nav className="flex min-w-0 items-center gap-1.5 text-sm" aria-label="面包屑">
          {parent ? (
            <>
              <span className="text-ink-3">{parent}</span>
              <span className="text-ink-3" aria-hidden="true">›</span>
            </>
          ) : null}
          {group && !parent ? (
            <>
              <span className="text-ink-3">{group}</span>
              <span className="text-ink-3" aria-hidden="true">›</span>
            </>
          ) : null}
          <span className="truncate font-semibold" aria-current="page">{page}</span>
        </nav>
      </div>
      <div className="flex items-center gap-1">
        <Button
          variant="outline"
          size="sm"
          className="h-8 gap-2 px-2.5 text-ink-2 max-[959px]:w-8 max-[959px]:px-0"
          aria-label="全局搜索"
          title="全局搜索（Ctrl/Cmd+K）"
          onClick={onOpenSearch}
        >
          <SearchIcon data-icon="inline-start" />
          <span className="max-[959px]:hidden">搜索</span>
          <kbd className="hidden rounded border border-border bg-muted px-1 text-[10px] text-ink-3 min-[1180px]:inline">Ctrl K</kbd>
        </Button>
        {DOCK_READY && !isAgentPage ? (
          <Button variant="ghost" size="icon-sm" aria-label="Bot 栏" onClick={onToggleDock}>
            <PanelRightIcon />
          </Button>
        ) : null}
        <DropdownMenu modal={false}>
          <DropdownMenuTrigger asChild>
            <Button variant="ghost" size="sm">
              <UserIcon data-icon="inline-start" />
              <span className="max-w-[10ch] truncate">{user?.username || '用户'}</span>
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-48">
            <DropdownMenuItem onSelect={onChangePassword}>修改密码</DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuLabel>主题</DropdownMenuLabel>
            <DropdownMenuGroup>
              {themeItems.map(([choice, label]) => (
                <DropdownMenuItem key={choice} onSelect={() => theme.set(choice)}>
                  {theme.choice === choice ? <CheckIcon data-icon="inline-start" /> : null}
                  <span>{label}</span>
                </DropdownMenuItem>
              ))}
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" onSelect={() => void logout()}>退出登录</DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
    </header>
  )
}

export function Shell({ children }: { children: React.ReactNode }) {
  const { user } = useServices()
  const agentStore = useAgentStore()
  const { pathname } = useLocation()
  const isAgentPage = pathname === '/bot'
  const [navOpen, setNavOpen] = useState(false)
  const [passwordOpen, setPasswordOpen] = useState(false)
  const [shortcutsOpen, setShortcutsOpen] = useState(false)
  const [searchOpen, setSearchOpen] = useState(false)

  /* 切页清空 Bot 上下文（v1 dock.setPage 的语义）。同一基础路由内
   * （/sites → /sites/x）标签相同，不在这里清；详情页卸载时清自己的 kind。
   * 用 layout effect：它在页面自己的 passive effect（F-04 详情上报 site）之前
   * 执行，先清旧页上下文，再让新页写入——顺序反了会把刚写入的 chip 擦掉。 */
  useLayoutEffect(() => {
    agentStore.setPage(labelForPath(basePathOf(pathname)))
  }, [agentStore, pathname])

  const toggleDock = useCallback(() => {
    agentStore.toggle()
  }, [agentStore])

  const focusDock = useCallback(() => {
    agentStore.setOpen(true)
    window.setTimeout(() => document.getElementById('dock-input')?.focus(), 60)
  }, [agentStore])

  const onHelp = useCallback(() => setShortcutsOpen(true), [])
  useShortcuts({ onHelp, focusDock, toggleDock })

  return (
    <div className="app-shell">
      <aside className="app-nav">
        <Nav />
      </aside>

      <div className="app-main">
        <TopBar
          onOpenNav={() => setNavOpen(true)}
          onToggleDock={toggleDock}
          onChangePassword={() => setPasswordOpen(true)}
          onOpenSearch={() => setSearchOpen(true)}
        />
        <div className="app-body">
          <main className="app-workspace" id="workspace">
            <div className="app-workspace-inner">
              {user?.mustChangePassword ? (
                <Alert variant="warning">
                  <AlertTitle>当前仍是初始密码</AlertTitle>
                  <AlertDescription>它出现在安装日志里，可能已经被别人看到。</AlertDescription>
                  <AlertAction>
                    <Button size="sm" variant="outline" onClick={() => setPasswordOpen(true)}>修改密码</Button>
                  </AlertAction>
                </Alert>
              ) : null}
              <div key={basePathOf(pathname)} className="zaobot-enter flex min-w-0 flex-col gap-5">
                {children}
              </div>
            </div>
          </main>
          {DOCK_READY && !isAgentPage ? <AgentDock /> : null}
        </div>
      </div>

      <Sheet open={navOpen} onOpenChange={setNavOpen}>
        <SheetContent side="left" className="w-[232px] p-0">
          <SheetHeader className="sr-only">
            <SheetTitle>导航</SheetTitle>
            <SheetDescription>主导航</SheetDescription>
          </SheetHeader>
          <Nav onNavigate={() => setNavOpen(false)} />
        </SheetContent>
      </Sheet>

      <ChangePasswordDialog open={passwordOpen} onOpenChange={setPasswordOpen} />
      <ShortcutsDialog open={shortcutsOpen} onOpenChange={setShortcutsOpen} />
      <GlobalSearch open={searchOpen} onOpenChange={setSearchOpen} />
    </div>
  )
}