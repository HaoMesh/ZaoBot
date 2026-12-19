import { useEffect, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { WifiOffIcon } from 'lucide-react'

/**
 * 网络状态 Banner（F-15b）：离线时固定在顶部；恢复时让所有查询失效，
 * 当前页面与轮询会立即重新取数（失败重取由全局 retry 策略兜住）。
 */
export function NetworkBanner() {
  const queryClient = useQueryClient()
  const [online, setOnline] = useState(() => (typeof navigator === 'undefined' ? true : navigator.onLine !== false))

  useEffect(() => {
    function handleOnline() {
      setOnline(true)
      void queryClient.invalidateQueries()
    }
    function handleOffline() {
      setOnline(false)
    }
    window.addEventListener('online', handleOnline)
    window.addEventListener('offline', handleOffline)
    return () => {
      window.removeEventListener('online', handleOnline)
      window.removeEventListener('offline', handleOffline)
    }
  }, [queryClient])

  if (online) return null

  return (
    <div
      role="status"
      aria-live="polite"
      className="fixed inset-x-0 top-0 z-50 flex items-center justify-center gap-2 border-b border-warn/60 bg-warn-soft px-4 py-2 text-sm text-warn"
    >
      <WifiOffIcon className="size-4" aria-hidden="true" />
      网络已断开，恢复后自动刷新
    </div>
  )
}