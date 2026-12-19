import { useEffect, useState } from 'react'

/**
 * v1 的可见性语义：
 * - 标签页隐藏时停止轮询（返回 false，TanStack 不再排下一轮）
 * - 重新可见时立即补拉一次，然后按 interval 继续
 *
 * `useVisiblePolling` 返回 refetchInterval；`useVisibilityRefetch` 负责“立即补拉”。
 * 两个 hook 分开，页面查询只需各调一次，不把定时器语义塞进组件。
 */
export function useVisiblePolling(intervalMs: number): number | false {
  const [visible, setVisible] = useState(() => document.visibilityState !== 'hidden')

  useEffect(() => {
    const onChange = () => setVisible(document.visibilityState !== 'hidden')
    document.addEventListener('visibilitychange', onChange)
    return () => document.removeEventListener('visibilitychange', onChange)
  }, [])

  return visible ? intervalMs : false
}

/** 从 hidden → visible 的那一次切换里立即 refetch；持续可见不会重复触发。 */
export function useVisibilityRefetch(refetch: () => unknown): void {
  useEffect(() => {
    let hidden = document.visibilityState === 'hidden'
    const onChange = () => {
      const nextHidden = document.visibilityState === 'hidden'
      if (hidden && !nextHidden) void refetch()
      hidden = nextHidden
    }
    document.addEventListener('visibilitychange', onChange)
    return () => document.removeEventListener('visibilitychange', onChange)
  }, [refetch])
}