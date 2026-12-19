/* 站点根路径与开发环境 base 的 URL 工具。
 *
 * 生产环境面板从站点根 `/` 提供，clean URL 是 `/files`；Vite dev 的 base 是
 * `/next/`，所以 dev 下所有手写的 href / history 目标要加 `/next` 前缀。
 * `Link`/`navigate` 由 BrowserRouter 的 basename 处理，不需要经过这里。
 */

/** Vite dev 的 base（`/next`）；生产返回空串。 */
export function devBase(): string {
  const base = import.meta.env.BASE_URL
  if (!import.meta.env.DEV || !base || base === '/') return ''
  return base.replace(/\/+$/, '')
}

/** 手写链接的目标地址：生产原样，dev 加 `/next`。 */
export function cleanHref(path: string): string {
  const base = devBase()
  if (!base || !path.startsWith('/')) return path
  return path === '/' ? `${base}/` : `${base}${path}`
}

/** 程序化导航到 clean URL（Toaster 在 Router 外、容器页跨页跳转用）。
 *
 * 用 pushState + popstate，让 BrowserRouter 立即更新；`href` 仍由调用方保留，
 * 无 JS / 中键打开时走整页加载兜底。 */
export function pushCleanUrl(path: string): void {
  if (typeof window === 'undefined') return
  const target = cleanHref(path)
  if (target === `${window.location.pathname}${window.location.search}`) return
  window.history.pushState(window.history.state, '', target)
  window.dispatchEvent(new PopStateEvent('popstate'))
}
