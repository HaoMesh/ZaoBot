/* 路由级错误边界（D1）。
 *
 * v2 的页面是 React.lazy 动态 import：chunk 下载失败（发布窗口、网络中断）
 * 会让整个工作区抛错。这里在 Shell 内接住，导航与顶栏保持可用，只把工作区
 * 换成固定中文错误 + 重试按钮；原始错误只进 console，不渲染给用户。
 *
 * 重试要真正重新 import：React.lazy 会缓存 rejected promise，单纯清除错误状态
 * 不会再次调用 loader。`retryableLazy` 在每次 RouteBoundary 重试时创建一个新的
 * lazy 实例（attempt 来自 context），因此第二次点击会重新请求 chunk。 */

import { Component, createContext, lazy, useContext, useState } from 'react'
import type { ComponentType, ErrorInfo, LazyExoticComponent, ReactNode } from 'react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'

const RetryAttempt = createContext(0)
const RELOAD_GUARD_KEY = 'zaobot.chunk-reload-at'
const RELOAD_GUARD_MS = 10_000

/**
 * 动态 import 的 chunk 取不到：发布窗口里旧页面还在引用旧哈希，
 * 或网络瞬断。这类错误重试同一个 URL 通常还会失败，正确做法是整页刷新，
 * 让浏览器重新拿新的 index 与 chunk 清单。
 */
export function isChunkLoadError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error ?? '')
  return /Failed to fetch dynamically imported module|Importing a module script failed|error loading dynamically imported module|Loading chunk [\w-]+ failed|ChunkLoadError/i.test(
    message,
  )
}

function recentlyReloaded(now: number = Date.now()): boolean {
  try {
    const last = Number(window.sessionStorage.getItem(RELOAD_GUARD_KEY))
    return Number.isFinite(last) && last > 0 && now - last < RELOAD_GUARD_MS
  } catch {
    return false
  }
}

function reloadDocument(): void {
  try {
    window.sessionStorage.setItem(RELOAD_GUARD_KEY, String(Date.now()))
  } catch {
    /* 隐私模式 */
  }
  window.location.reload()
}

/** 像 React.lazy 一样按需加载页面，但允许 RouteBoundary 重试。 */
export function retryableLazy<T extends ComponentType<any>>(
  load: () => Promise<{ default: T }>,
): ComponentType {
  /* 按 attempt 缓存 lazy 实例：渲染中第一次挂起时 React 可能丢弃这次渲染，
   * 若每次都 new 一个 lazy，loader 会被重复调用。缓存让每个 attempt 只加载一次。 */
  const cache = new Map<number, LazyExoticComponent<T>>()
  function RetryableLazy() {
    const attempt = useContext(RetryAttempt)
    let Component = cache.get(attempt)
    if (!Component) {
      Component = lazy(load)
      cache.set(attempt, Component)
    }
    const Page = Component as unknown as ComponentType
    return <Page />
  }
  return RetryableLazy
}

interface BoundaryProps {
  children: ReactNode
  onRetry: () => void
  /** 测试可关闭自动刷新；生产默认开启。 */
  autoReload?: boolean
}

interface BoundaryState {
  error: Error | null
  chunkError: boolean
}

class RouteErrorBoundary extends Component<BoundaryProps, BoundaryState> {
  state: BoundaryState = { error: null, chunkError: false }

  static getDerivedStateFromError(error: Error): BoundaryState {
    return { error, chunkError: isChunkLoadError(error) }
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error('[route-boundary] 页面加载失败', error, info.componentStack)
    // 旧页面引用了发布窗口里已删除的 chunk：自动整页刷新一次，
    // 10 秒内已经刷过就停下，避免服务端持续 404 时无限刷新。
    if (this.state.chunkError && this.props.autoReload !== false && !recentlyReloaded()) {
      reloadDocument()
    }
  }

  retry = (): void => {
    if (this.state.chunkError) {
      reloadDocument()
      return
    }
    this.setState({ error: null, chunkError: false })
    this.props.onRetry()
  }

  render(): ReactNode {
    if (this.state.error) {
      return (
        <Alert variant="destructive" className="max-w-[640px]">
          <AlertTitle>页面加载失败</AlertTitle>
          <AlertDescription>
            {this.state.chunkError
              ? '面板可能刚更新或网络短暂中断。整页刷新会重新加载最新页面；导航与顶栏仍然可用。'
              : '网络中断或面板刚刚更新。重试会重新加载这个页面，导航与顶栏仍然可用。'}
          </AlertDescription>
          <div className="mt-2">
            <Button size="sm" variant="outline" onClick={this.retry}>
              {this.state.chunkError ? '整页刷新' : '重试'}
            </Button>
          </div>
        </Alert>
      )
    }
    return this.props.children
  }
}

export function RouteBoundary({
  children,
  autoReload = true,
}: {
  children: ReactNode
  autoReload?: boolean
}) {
  const [attempt, setAttempt] = useState(0)
  return (
    <RouteErrorBoundary
      autoReload={autoReload}
      onRetry={() => setAttempt((value) => value + 1)}
    >
      <RetryAttempt.Provider value={attempt}>{children}</RetryAttempt.Provider>
    </RouteErrorBoundary>
  )
}
