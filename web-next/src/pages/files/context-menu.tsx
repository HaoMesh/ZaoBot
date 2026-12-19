/* 文件页的右键菜单（资源管理器式交互，第一批）。
 *
 * 不引 Radix Menu：右键菜单的位置必须跟随鼠标（固定定位 + React style），
 * Radix 的 Popper 只围绕触发器定位。菜单本身仍是普通 DOM + role="menu"：
 * 点击外部、滚动、窗口缩放、Escape 关闭；↑↓/Home/End 移动，Enter/Space 执行。
 *
 * CSP：位置只写 element.style（React style 对象），不注入 <style>，与现有
 * Dialog/Dropdown 的 CSSOM 用法一致。
 *
 * 输入框/文本域/下拉框/contenteditable 里的右键不归这里管：事件处理方先调用
 * isTextEditingTarget 放行浏览器原生菜单。 */

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import type React from 'react'
import { createPortal } from 'react-dom'
import { cn } from '@/lib/utils'

export interface ContextMenuItem {
  key: string
  label: string
  /** 展示用的快捷键提示；不参与读屏名称。 */
  shortcut?: string
  disabled?: boolean
  destructive?: boolean
  onSelect: () => void
}

export interface ContextMenuSeparator {
  key: string
  separator: true
}

export type ContextMenuEntry = ContextMenuItem | ContextMenuSeparator

export function isContextMenuSeparator(entry: ContextMenuEntry): entry is ContextMenuSeparator {
  return 'separator' in entry && entry.separator === true
}

/** 焦点在可编辑控件里时不接管快捷键/右键：这些控件自己的浏览器行为优先。 */
export function isTextEditingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false
  if (target.closest('input, textarea, select')) return true
  const editable = target.closest('[contenteditable]')
  if (!editable) return false
  return editable.getAttribute('contenteditable') !== 'false'
}

export interface FilesContextMenuProps {
  /** 视口坐标（clientX/clientY）。 */
  x: number
  y: number
  label?: string
  items: ContextMenuEntry[]
  onClose: () => void
}

const VIEWPORT_MARGIN = 8
const FALLBACK_WIDTH = 208
const FALLBACK_HEIGHT = 280

export function FilesContextMenu({ x, y, label, items, onClose }: FilesContextMenuProps) {
  const rootRef = useRef<HTMLDivElement>(null)
  const [position, setPosition] = useState(() => ({
    left: Math.max(VIEWPORT_MARGIN, Math.min(x, window.innerWidth - FALLBACK_WIDTH - VIEWPORT_MARGIN)),
    top: Math.max(VIEWPORT_MARGIN, Math.min(y, window.innerHeight - FALLBACK_HEIGHT - VIEWPORT_MARGIN)),
  }))

  /* 量一次真实尺寸再夹到视口内；只在打开坐标变化时重算。 */
  useLayoutEffect(() => {
    const rect = rootRef.current?.getBoundingClientRect()
    const width = rect?.width || FALLBACK_WIDTH
    const height = rect?.height || FALLBACK_HEIGHT
    setPosition({
      left: Math.max(VIEWPORT_MARGIN, Math.min(x, window.innerWidth - width - VIEWPORT_MARGIN)),
      top: Math.max(VIEWPORT_MARGIN, Math.min(y, window.innerHeight - height - VIEWPORT_MARGIN)),
    })
  }, [x, y])

  /* 打开时把焦点放到第一个可执行项，键盘用户可以直接 ↑↓。 */
  useEffect(() => {
    const first = rootRef.current?.querySelector<HTMLButtonElement>(
      '[role="menuitem"]:not([disabled])',
    )
    first?.focus()
  }, [])

  /* 点击/按下菜单外、任一容器滚动、窗口缩放都关闭。捕获阶段监听，滚动
   * 事件不冒泡也能收到。 */
  useEffect(() => {
    const onPointerDown = (event: Event) => {
      if (rootRef.current && event.target instanceof Node && rootRef.current.contains(event.target)) {
        return
      }
      onClose()
    }
    const onScroll = (event: Event) => {
      if (rootRef.current && event.target instanceof Node && rootRef.current.contains(event.target)) {
        return
      }
      onClose()
    }
    const onResize = () => onClose()
    document.addEventListener('mousedown', onPointerDown, true)
    document.addEventListener('pointerdown', onPointerDown, true)
    document.addEventListener('scroll', onScroll, true)
    window.addEventListener('resize', onResize)
    return () => {
      document.removeEventListener('mousedown', onPointerDown, true)
      document.removeEventListener('pointerdown', onPointerDown, true)
      document.removeEventListener('scroll', onScroll, true)
      window.removeEventListener('resize', onResize)
    }
  }, [onClose])

  const moveFocus = useCallback((delta: number | 'first' | 'last') => {
    const nodes = Array.from(
      rootRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not([disabled])') ?? [],
    )
    if (!nodes.length) return
    const current = nodes.indexOf(document.activeElement as HTMLButtonElement)
    let next: number
    if (delta === 'first') next = 0
    else if (delta === 'last') next = nodes.length - 1
    else if (current < 0) next = delta > 0 ? 0 : nodes.length - 1
    else next = (current + delta + nodes.length) % nodes.length
    nodes[next]?.focus()
  }, [])

  const onKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault()
        moveFocus(1)
        break
      case 'ArrowUp':
        event.preventDefault()
        moveFocus(-1)
        break
      case 'Home':
        event.preventDefault()
        moveFocus('first')
        break
      case 'End':
        event.preventDefault()
        moveFocus('last')
        break
      case 'Escape':
        event.preventDefault()
        event.stopPropagation()
        onClose()
        break
      case 'Tab':
        event.preventDefault()
        onClose()
        break
      case 'Enter':
      case ' ':
        /* 原生 button 的 Enter/Space 会触发 click；这里显式做一次，jsdom 与
         * 键盘测试行为一致。 */
        if (event.target instanceof HTMLButtonElement && !event.target.disabled) {
          event.preventDefault()
          event.target.click()
        }
        break
      default:
        break
    }
  }

  return createPortal(
    <div
      ref={rootRef}
      role="menu"
      aria-label={label ?? '文件操作'}
      data-slot="files-context-menu"
      className="fixed z-50 max-h-[min(420px,calc(100vh-16px))] min-w-[192px] max-w-[calc(100vw-16px)] overflow-y-auto rounded-lg bg-popover p-1 text-sm text-popover-foreground shadow-md ring-1 ring-foreground/10 outline-none"
      style={{ left: position.left, top: position.top }}
      onKeyDown={onKeyDown}
      onContextMenu={(event) => event.preventDefault()}
    >
      {items.map((entry) => {
        if (isContextMenuSeparator(entry)) {
          return <div key={entry.key} role="separator" className="my-1 h-px bg-border" />
        }
        return (
          <button
            key={entry.key}
            type="button"
            role="menuitem"
            disabled={entry.disabled}
            className={cn(
              'flex w-full cursor-default items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm outline-none select-none',
              'hover:bg-accent hover:text-accent-foreground focus:bg-accent focus:text-accent-foreground disabled:pointer-events-none disabled:opacity-50',
              entry.destructive &&
                'text-destructive hover:bg-destructive/10 hover:text-destructive focus:bg-destructive/10 focus:text-destructive',
            )}
            onClick={() => {
              if (entry.disabled) return
              entry.onSelect()
              onClose()
            }}
          >
            <span className="min-w-0 flex-1 truncate">{entry.label}</span>
            {entry.shortcut ? (
              <span aria-hidden="true" className="text-xs tracking-wide text-ink-3">
                {entry.shortcut}
              </span>
            ) : null}
          </button>
        )
      })}
    </div>,
    document.body,
  )
}
