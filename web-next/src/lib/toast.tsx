import { useEffect, useState } from 'react'
import { CheckCircle2, CircleAlert, Info, Loader2, TriangleAlert } from 'lucide-react'
import { cleanHref, pushCleanUrl } from '@/lib/url'
import { cn } from '@/lib/utils'

/* Strict CSP 禁止内联 <style>。sonner 在模块加载时注入内联样式（必然违规），
 * 因此这里用仓库内的最小 toast：状态由模块级订阅驱动，样式全是 class。
 * 语义与设计系统 §10 一致：普通消息 role=status，错误 role=alert，容器不加 aria-live。 */

export type ToastTone = 'success' | 'info' | 'warning' | 'error' | 'loading'
type UpdateTone = Exclude<ToastTone, 'loading'>

interface ToastLink {
  label: string
  /** 形如 `/sites?type=proxy` 的 clean 地址。 */
  to: string
}

export interface ToastUpdateOptions {
  tone: UpdateTone
  message?: string
  link?: ToastLink
}

interface Item {
  id: number
  message: string
  tone: ToastTone
  link?: ToastLink
}

const AUTO_DISMISS_MS = 5000

let items: Item[] = []
let seq = 0
const listeners = new Set<() => void>()
/** 每条消息的自动消失计时器；update/dismiss 会先取消旧计时。 */
const timers = new Map<number, number>()

function emit() {
  for (const listener of listeners) listener()
}

function clearTimer(id: number) {
  const timer = timers.get(id)
  if (timer !== undefined) {
    window.clearTimeout(timer)
    timers.delete(id)
  }
}

/** 按状态重新计时：loading 不自动消失，其余 5 秒后移除。 */
function scheduleDismiss(id: number, tone: ToastTone) {
  clearTimer(id)
  if (tone === 'loading') return
  timers.set(
    id,
    window.setTimeout(() => {
      timers.delete(id)
      items = items.filter((item) => item.id !== id)
      emit()
    }, AUTO_DISMISS_MS),
  )
}

function remove(id: number) {
  clearTimer(id)
  items = items.filter((item) => item.id !== id)
  emit()
}

function push(message: string, tone: ToastTone, link?: ToastLink): number {
  const id = ++seq
  items = [...items, { id, message, tone, link }]
  emit()
  scheduleDismiss(id, tone)
  return id
}

export const toast = {
  success(message: string, link?: ToastLink) {
    push(message, 'success', link)
  },
  error(message: string) {
    push(message, 'error')
  },
  info(message: string) {
    push(message, 'info')
  },
  warning(message: string) {
    push(message, 'warning')
  },
  /** 持续显示，直到 update/dismiss；返回 id。 */
  loading(message: string): number {
    return push(message, 'loading')
  },
  update(id: number, options: ToastUpdateOptions) {
    let changed = false
    items = items.map((item) => {
      if (item.id !== id) return item
      changed = true
      return {
        ...item,
        message: options.message ?? item.message,
        tone: options.tone,
        // 未传 link 时保留原链接；显式传 undefined 才清除。
        link: options.link !== undefined ? options.link : item.link,
      }
    })
    if (!changed) return
    emit()
    scheduleDismiss(id, options.tone)
  },
  dismiss(id: number) {
    remove(id)
  },
}

const TONE_ICON = {
  success: CheckCircle2,
  info: Info,
  warning: TriangleAlert,
  error: CircleAlert,
  loading: Loader2,
} as const

const TONE_CLASS: Record<ToastTone, string> = {
  success: 'border-ok/40 text-ok',
  info: 'border-primary/40 text-primary',
  warning: 'border-warn/40 text-warn',
  error: 'border-danger/40 text-danger',
  loading: 'border-border text-ink-3',
}

export function Toaster() {
  const [, setTick] = useState(0)

  useEffect(() => {
    const refresh = () => setTick((value) => value + 1)
    listeners.add(refresh)
    return () => {
      listeners.delete(refresh)
    }
  }, [])

  return (
    <div
      data-testid="toaster"
      className="pointer-events-none fixed top-3 left-1/2 z-[60] flex w-[min(420px,calc(100vw-24px))] -translate-x-1/2 flex-col gap-2"
    >
      {items.map((item) => {
        const Icon = TONE_ICON[item.tone]
        // link 只在 success 上显示，行为与旧版一致。
        const link = item.tone === 'success' ? item.link : undefined
        return (
          <div
            key={item.id}
            role={item.tone === 'error' ? 'alert' : 'status'}
            className={cn(
              'surface pointer-events-auto flex items-start gap-2 px-3 py-2 text-sm',
              TONE_CLASS[item.tone],
            )}
          >
            <Icon
              aria-hidden="true"
              className={cn('mt-0.5 size-4 shrink-0', item.tone === 'loading' && 'animate-spin')}
            />
            <div className="min-w-0 flex-1 break-words">
              {item.message}
              {link ? (
                <a
                  href={cleanHref(link.to)}
                  onClick={(event) => {
                    // Toaster 在 Router 外：普通左键用 pushState + popstate 走 SPA，
                    // 中键 / 修饰键保留浏览器默认行为（新标签页、整页加载兜底）。
                    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
                    event.preventDefault()
                    pushCleanUrl(link.to)
                  }}
                  className="ml-2 underline underline-offset-4 hover:text-primary"
                >
                  {link.label}
                </a>
              ) : null}
            </div>
          </div>
        )
      })}
    </div>
  )
}
