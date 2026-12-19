import { useEffect } from 'react'
import { useNavigate } from 'react-router'
import { shortcutRoutes } from '@/lib/routes'

function isEditable(): boolean {
  const active = document.activeElement
  if (!active) return false
  return active.matches('input, textarea, select, [contenteditable="true"]')
}

function hasOpenDialog(): boolean {
  return Boolean(document.querySelector('[role="dialog"][data-state="open"], dialog[open]'))
}

export function useShortcuts({
  onHelp,
  focusDock,
  toggleDock,
}: {
  onHelp: () => void
  focusDock: () => void
  /** 单按 `a` 开/收 Bot 栏；`g a` 仍按路由表去 /agent。 */
  toggleDock: () => void
}) {
  const navigate = useNavigate()

  useEffect(() => {
    const byKey = new Map<string, string>()
    for (const route of shortcutRoutes()) if (route.key) byKey.set(route.key, route.path)

    let pending = false
    let timer: ReturnType<typeof setTimeout> | null = null

    const reset = () => {
      pending = false
      if (timer !== null) {
        clearTimeout(timer)
        timer = null
      }
    }

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.ctrlKey || event.metaKey) {
        if (event.key === '/' && !event.altKey) {
          event.preventDefault()
          focusDock()
        }
        return
      }
      if (event.altKey || isEditable() || hasOpenDialog()) return

      if (event.key === '?') {
        event.preventDefault()
        onHelp()
        return
      }
      if (event.key === 'a' && !pending) {
        event.preventDefault()
        toggleDock()
        return
      }
      if (event.key === 'g') {
        reset()
        pending = true
        timer = setTimeout(reset, 1500)
        return
      }
      if (pending) {
        const path = byKey.get(event.key)
        reset()
        if (path) {
          event.preventDefault()
          navigate(path)
        }
      }
    }

    document.addEventListener('keydown', onKeyDown)
    return () => {
      reset()
      document.removeEventListener('keydown', onKeyDown)
    }
  }, [navigate, onHelp, focusDock, toggleDock])
}