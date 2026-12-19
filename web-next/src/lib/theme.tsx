import { createContext, useCallback, useContext, useEffect, useMemo, useState } from 'react'

const KEY = 'zaobot.theme'
const QUERY = '(prefers-color-scheme: dark)'

export type ThemeChoice = 'light' | 'dark' | 'system'
export type EffectiveTheme = 'light' | 'dark'

function normalizeChoice(value: string | null): ThemeChoice {
  return value === 'light' || value === 'dark' || value === 'system' ? value : 'system'
}

function readStored(): ThemeChoice {
  try {
    return normalizeChoice(window.localStorage.getItem(KEY))
  } catch {
    return 'system'
  }
}

function prefersDark(): boolean {
  try {
    return Boolean(window.matchMedia(QUERY).matches)
  } catch {
    return false
  }
}

interface ThemeContextValue {
  choice: ThemeChoice
  effective: EffectiveTheme
  set: (choice: ThemeChoice) => void
}

const ThemeContext = createContext<ThemeContextValue | null>(null)

/** 与 public/boot-theme.js 的判断保持一致；首帧已由经典脚本写入 html.dark。 */
export function ThemeProvider({ children }: { children: React.ReactNode }) {
  const [choice, setChoice] = useState<ThemeChoice>(readStored)
  const [systemDark, setSystemDark] = useState(prefersDark)

  const effective: EffectiveTheme = choice === 'system' ? (systemDark ? 'dark' : 'light') : choice

  useEffect(() => {
    document.documentElement.classList.toggle('dark', effective === 'dark')
  }, [effective])

  useEffect(() => {
    let media: MediaQueryList
    try {
      media = window.matchMedia(QUERY)
    } catch {
      return
    }
    const onChange = () => setSystemDark(media.matches)
    media.addEventListener('change', onChange)
    return () => media.removeEventListener('change', onChange)
  }, [])

  const set = useCallback((next: ThemeChoice) => {
    try {
      window.localStorage.setItem(KEY, next)
    } catch {
      /* 隐私模式下存不了，主题仍然生效 */
    }
    setChoice(next)
  }, [])

  const value = useMemo(() => ({ choice, effective, set }), [choice, effective, set])
  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>
}

export function useTheme(): ThemeContextValue {
  const value = useContext(ThemeContext)
  if (!value) throw new Error('useTheme 必须在 ThemeProvider 内使用')
  return value
}