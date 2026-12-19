"use client"

import * as React from "react"

/* Strict CSP（style-src 'self'）下浮层的焦点归还。
 *
 * Radix 的 Dialog / Sheet 只在调用方写了 DialogTrigger / SheetTrigger 时，
 * 才会把关闭后的焦点还给 triggerRef。本仓库的对话框几乎都是受控的
 * （open={state}，由普通按钮 onClick 打开），没有 Trigger，关闭后焦点会落到
 * <body>。这里在 Root 的 render 阶段记下打开前的 document.activeElement，
 * 关闭且焦点没有落到别处时再还回去。
 *
 * 只操作焦点，不碰样式：不注入 <style>，也不改变 Radix 的 modal/焦点陷阱。 */

export const ModalOpenerContext = React.createContext<React.RefObject<HTMLElement | null> | null>(null)

/** 受控浮层：open 从 false 变 true 的那次 render 里记下打开者。
 * 必须早于 Radix 的挂载自动聚焦（child effect 会先跑），所以在 render
 * 阶段记录；只写 ref，不产生可观察的副作用。 */
export function useModalOpener(open: boolean | undefined) {
  const openerRef = React.useRef<HTMLElement | null>(null)
  const wasOpen = React.useRef(false)

  if (open && !wasOpen.current && typeof document !== "undefined") {
    const active = document.activeElement
    openerRef.current = active instanceof HTMLElement && active !== document.body ? active : null
  }
  wasOpen.current = Boolean(open)

  return openerRef
}

/** 合并外部 ref 与内部 ref（Content 需要读自己的 DOM 判断焦点位置）。 */
export function composeRefs<T>(...refs: Array<React.Ref<T> | undefined>) {
  return (node: T | null) => {
    for (const ref of refs) {
      if (!ref) continue
      if (typeof ref === "function") ref(node)
      else (ref as React.MutableRefObject<T | null>).current = node
    }
  }
}

/** 关闭时若焦点停在 body 或即将卸载的内容里，就还给打开者；
 * 用户点到了外面别的控件（焦点已在可交互元素上）则不抢。 */
export function restoreModalFocus(
  content: HTMLElement | null,
  opener: React.RefObject<HTMLElement | null> | null,
) {
  const target = opener?.current
  if (!target || !target.isConnected) return

  const active = document.activeElement
  const insideContent = Boolean(active && content && (active === content || content.contains(active)))
  if (active && active !== document.body && !insideContent) return
  target.focus()
}