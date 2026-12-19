/* F-07c：已迁移页面走 React.lazy，各自成独立 chunk；入口只保留外壳、登录页与
 * 共享依赖。路由切换由 Shell 内的 Suspense 接住，骨架不遮住导航与顶栏。 */

import { Suspense, useEffect, useState } from 'react'
import { BrowserRouter, Navigate, Route, Routes, useLocation } from 'react-router'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Loader2Icon } from 'lucide-react'
import { Toaster } from '@/lib/toast'
import { TooltipProvider } from '@/components/ui/tooltip'
import { Skeleton } from '@/components/ui/skeleton'
import { Shell } from '@/components/app-shell'
import { RouteBoundary, retryableLazy } from '@/components/route-boundary'
import { NetworkBanner } from '@/components/network-banner'
import { LoginPage } from '@/pages/login'
import { NotFoundPage } from '@/pages/not-found'
import { ROUTES, pageLabelForLocation } from '@/lib/routes'
import { QUERY_CLIENT_DEFAULTS } from '@/lib/queries'
import { ServicesProvider, useServices } from '@/lib/services'
import { useReauth } from '@/components/reauth-dialog'
import { ArchiveTaskDock, ArchiveTaskProvider } from '@/components/archive-task-queue'
import { ThemeProvider } from '@/lib/theme'

/* 页面是具名导出：lazy 要求 default，这里在 import 后映射，避免改各页导出形态。
 * retryableLazy 让 RouteBoundary 的重试能重新 import（React.lazy 会缓存失败）。 */
const OverviewPage = retryableLazy(() => import('@/pages/overview').then((module) => ({ default: module.OverviewPage })))
const ContainersPage = retryableLazy(() => import('@/pages/containers').then((module) => ({ default: module.ContainersPage })))
const FilesPage = retryableLazy(() => import('@/pages/files').then((module) => ({ default: module.FilesPage })))
const SitesPage = retryableLazy(() => import('@/pages/sites').then((module) => ({ default: module.SitesPage })))
const AppsPage = retryableLazy(() => import('@/pages/apps').then((module) => ({ default: module.AppsPage })))
const MetricsPage = retryableLazy(() => import('@/pages/metrics').then((module) => ({ default: module.MetricsPage })))
const SecurityPage = retryableLazy(() => import('@/pages/security').then((module) => ({ default: module.SecurityPage })))
const LogsPage = retryableLazy(() => import('@/pages/logs').then((module) => ({ default: module.LogsPage })))
const ApprovalsPage = retryableLazy(() => import('@/pages/approvals').then((module) => ({ default: module.ApprovalsPage })))
const AgentPage = retryableLazy(() => import('@/pages/agent').then((module) => ({ default: module.AgentPage })))
const BotAppsPage = retryableLazy(() => import('@/pages/bot/apps').then((module) => ({ default: module.BotAppsPage })))
const KnowledgePage = retryableLazy(() => import('@/pages/bot/knowledge').then((module) => ({ default: module.KnowledgePage })))
const EnvPage = retryableLazy(() => import('@/pages/env').then((module) => ({ default: module.EnvPage })))
const ServicesPage = retryableLazy(() => import('@/pages/services').then((module) => ({ default: module.ServicesPage })))
const DisksPage = retryableLazy(() => import('@/pages/disks').then((module) => ({ default: module.DisksPage })))
const UsersPage = retryableLazy(() => import('@/pages/users').then((module) => ({ default: module.UsersPage })))
const NetworkPage = retryableLazy(() => import('@/pages/network').then((module) => ({ default: module.NetworkPage })))
const TimersPage = retryableLazy(() => import('@/pages/timers').then((module) => ({ default: module.TimersPage })))
const SettingsPage = retryableLazy(() => import('@/pages/settings').then((module) => ({ default: module.SettingsPage })))
const DatabasesPage = retryableLazy(() => import('@/pages/databases').then((module) => ({ default: module.DatabasesPage })))

/** 页面 chunk 到达前的骨架：与工作区同宽，不出现白屏。 */
function RouteFallback() {
  return (
    <div className="flex flex-col gap-4" role="status" aria-label="正在加载页面">
      <div className="flex items-start justify-between gap-4">
        <div className="flex min-w-0 flex-col gap-2">
          <Skeleton className="h-7 w-24" />
          <Skeleton className="h-4 w-64" />
        </div>
        <Skeleton className="h-8 w-20 shrink-0" />
      </div>
      <div className="grid grid-cols-2 gap-3 min-[1024px]:grid-cols-4">
        {[0, 1, 2, 3].map((index) => (
          <Skeleton key={index} className="h-[86px] w-full" />
        ))}
      </div>
      <Skeleton className="h-[280px] w-full" />
    </div>
  )
}

export function routeElement(path: string): React.ReactNode {
  if (path === '/containers') return <ContainersPage />
  if (path === '/files') return <FilesPage />
  if (path === '/sites' || path === '/sites/:domain') return <SitesPage />
  if (path === '/apps') return <AppsPage />
  if (path === '/metrics') return <MetricsPage />
  if (path === '/security' || path.startsWith('/security/') || path === '/security/:section') return <SecurityPage />
  if (path === '/logs') return <LogsPage />
  if (path === '/approvals') return <ApprovalsPage />
  if (path === '/bot') return <AgentPage />
  if (path === '/assistants') return <Navigate to="/bot" replace />
  if (path === '/assistants/apps') return <BotAppsPage />
  if (path === '/assistants/knowledge') return <KnowledgePage />
  if (path === '/env') return <EnvPage />
  if (path === '/services') return <ServicesPage />
  if (path === '/disks') return <DisksPage />
  if (path === '/users') return <UsersPage />
  if (path === '/network') return <NetworkPage />
  if (path === '/timers') return <TimersPage />
  if (path === '/databases') return <DatabasesPage />
  if (path === '/settings' || path === '/settings/:section') return <SettingsPage />
  return null
}

function AppRoutes() {
  const { status } = useServices()
  const { pathname, search } = useLocation()

  useEffect(() => {
    if (status === 'anon') document.title = '登录 · ZaoBot'
    else if (status === 'authed') document.title = `${pageLabelForLocation(pathname, search)} · ZaoBot`
  }, [status, pathname, search])

  if (status === 'unknown') {
    return (
      <div className="grid min-h-screen place-items-center bg-background">
        <Loader2Icon className="size-6 animate-spin text-ink-3" aria-label="正在加载" />
      </div>
    )
  }

  if (status === 'anon') return <LoginPage />

  return (
    <Shell>
      <RouteBoundary>
        <Suspense fallback={<RouteFallback />}>
          <Routes>
            <Route path="/" element={<OverviewPage />} />
            {ROUTES.filter((route) => route.path !== '/').map((route) => {
              return (
                <Route
                  key={route.path}
                  path={route.path}
                  element={routeElement(route.path) ?? <NotFoundPage />}
                />
              )
            })}
            <Route path="*" element={<NotFoundPage />} />
          </Routes>
        </Suspense>
      </RouteBoundary>
    </Shell>
  )
}

export function App() {
  const [queryClient] = useState(() => new QueryClient({ defaultOptions: QUERY_CLIENT_DEFAULTS }))
  // 全局当前密码框由 App（允许依赖 components）注入给 ServicesProvider；
  // lib/services 本身不 import components，保持分层守卫。
  const reauth = useReauth()
  // 生产从站点根 `/` 提供，clean URL 是 `/files`（无 basename）。
  // Vite dev 的 base 是 `/next/`，不设 basename 会让 dev 的 `/next/` 变成未知路由。
  const basename =
    import.meta.env.DEV && import.meta.env.BASE_URL !== '/'
      ? import.meta.env.BASE_URL.replace(/\/$/, '')
      : undefined

  return (
    <ThemeProvider>
      <ServicesProvider reauth={reauth}>
        <QueryClientProvider client={queryClient}>
          <TooltipProvider delayDuration={200}>
            <NetworkBanner />
            {/* 任务队列在 BrowserRouter 外：切路由不卸载任务；Dock 全局浮层，
                登录页/未认证时由 Dock 自己隐藏。 */}
            <ArchiveTaskProvider>
              <BrowserRouter basename={basename}>
                <AppRoutes />
              </BrowserRouter>
              <ArchiveTaskDock />
            </ArchiveTaskProvider>
            <Toaster />
          </TooltipProvider>
        </QueryClientProvider>
      </ServicesProvider>
    </ThemeProvider>
  )
}