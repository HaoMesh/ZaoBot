/* 容器抽屉内部共用的小件：抽屉小节、日志下载。
 * 定义列表已统一到 components/key-value.tsx（F-03b）。 */

import type { ReactNode } from 'react'

export function DrawerSection({
  title,
  meta,
  actions,
  children,
}: {
  title: string
  meta?: ReactNode
  actions?: ReactNode
  children: ReactNode
}) {
  return (
    <section className="flex flex-col gap-2">
      <div className="flex min-h-7 items-center justify-between gap-2">
        <div className="flex min-w-0 items-baseline gap-2">
          <h3>{title}</h3>
          {meta ? <span className="text-xs text-ink-3">{meta}</span> : null}
        </div>
        {actions ? <div className="flex shrink-0 items-center gap-1">{actions}</div> : null}
      </div>
      {children}
    </section>
  )
}

/** 日志下载：Blob + 临时 <a download>。测试/无 Blob URL 的环境里安静跳过。 */
export function downloadText(filename: string, text: string): boolean {
  try {
    if (typeof URL.createObjectURL !== 'function') return false
    const blob = new Blob([text], { type: 'text/plain;charset=utf-8' })
    const url = URL.createObjectURL(blob)
    const anchor = document.createElement('a')
    anchor.href = url
    anchor.download = filename
    anchor.rel = 'noopener'
    document.body.appendChild(anchor)
    anchor.click()
    anchor.remove()
    window.setTimeout(() => URL.revokeObjectURL(url), 0)
    return true
  } catch {
    return false
  }
}