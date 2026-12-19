/* 主题（D1 扩）：持久化、非法值、storage 抛错、matchMedia 抛错/变化、boot 首帧一致。 */

import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ThemeProvider, useTheme, type ThemeChoice } from './theme'

interface MediaStub {
  matches: boolean
  media: string
  addEventListener: ReturnType<typeof vi.fn>
  removeEventListener: ReturnType<typeof vi.fn>
  addListener: ReturnType<typeof vi.fn>
  removeListener: ReturnType<typeof vi.fn>
  dispatchEvent: () => boolean
  onchange: null
}

function stubMatchMedia(matches: boolean): { media: MediaStub; listeners: Set<() => void>; set: (next: boolean) => void } {
  const listeners = new Set<() => void>()
  const media: MediaStub = {
    matches,
    media: '',
    addEventListener: vi.fn((_: string, callback: () => void) => listeners.add(callback)),
    removeEventListener: vi.fn((_: string, callback: () => void) => listeners.delete(callback)),
    addListener: vi.fn(),
    removeListener: vi.fn(),
    dispatchEvent: () => false,
    onchange: null,
  }
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    writable: true,
    value: (query: string) => {
      media.media = query
      return media
    },
  })
  return {
    media,
    listeners,
    set(next: boolean) {
      media.matches = next
      for (const listener of [...listeners]) listener()
    },
  }
}

function throwMatchMedia() {
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    writable: true,
    value: () => {
      throw new Error('matchMedia unavailable')
    },
  })
}

function ThemeProbe() {
  const { choice, effective, set } = useTheme()
  return (
    <div>
      <span data-testid="state">{choice}:{effective}</span>
      <button type="button" onClick={() => set('dark')}>dark</button>
      <button type="button" onClick={() => set('light')}>light</button>
      <button type="button" onClick={() => set('system')}>system</button>
    </div>
  )
}

function renderTheme() {
  return render(
    <ThemeProvider>
      <ThemeProbe />
    </ThemeProvider>,
  )
}

afterEach(() => {
  cleanup()
  delete (window as { matchMedia?: unknown }).matchMedia
})

describe('主题', () => {
  it('持久化 zaobot.theme，并同步 html.dark', async () => {
    stubMatchMedia(false)
    window.localStorage.setItem('zaobot.theme', 'dark')
    const user = userEvent.setup()

    renderTheme()
    await waitFor(() => expect(document.documentElement).toHaveClass('dark'))
    expect(screen.getByTestId('state')).toHaveTextContent('dark:dark')

    await user.click(screen.getByRole('button', { name: 'light' }))
    expect(window.localStorage.getItem('zaobot.theme')).toBe('light')
    await waitFor(() => expect(document.documentElement).not.toHaveClass('dark'))
  })

  it('默认跟随系统：matchMedia 深色时 effective=dark 并写 html.dark', async () => {
    stubMatchMedia(true)
    renderTheme()
    expect(screen.getByTestId('state')).toHaveTextContent('system:dark')
    await waitFor(() => expect(document.documentElement).toHaveClass('dark'))
  })

  it('读取三种选择；非法值退回 system', async () => {
    const cases: Array<[string | null, ThemeChoice]> = [
      ['light', 'light'],
      ['dark', 'dark'],
      ['system', 'system'],
      ['sepia', 'system'],
      [null, 'system'],
    ]
    for (const [stored, expected] of cases) {
      stubMatchMedia(false)
      window.localStorage.clear()
      if (stored !== null) window.localStorage.setItem('zaobot.theme', stored)
      const view = renderTheme()
      expect(screen.getByTestId('state')).toHaveTextContent(`${expected}:${expected === 'system' ? 'light' : expected}`)
      view.unmount()
      document.documentElement.className = ''
    }
  })

  it('set 写 storage、更新 documentElement，且不碰挂载根 #root', async () => {
    stubMatchMedia(false)
    const root = document.createElement('div')
    root.id = 'root'
    root.className = 'app-root'
    document.body.appendChild(root)
    const user = userEvent.setup()

    renderTheme()
    await user.click(screen.getByRole('button', { name: 'dark' }))
    expect(window.localStorage.getItem('zaobot.theme')).toBe('dark')
    expect(document.documentElement).toHaveClass('dark')
    expect(document.getElementById('root')).toBe(root)
    expect(root.className).toBe('app-root')
    root.remove()
  })

  it('system 跟随 matchMedia 变化；切到 light 后不再跟随', async () => {
    const media = stubMatchMedia(false)
    const user = userEvent.setup()
    renderTheme()
    expect(screen.getByTestId('state')).toHaveTextContent('system:light')

    act(() => media.set(true))
    await waitFor(() => expect(screen.getByTestId('state')).toHaveTextContent('system:dark'))
    expect(document.documentElement).toHaveClass('dark')

    await user.click(screen.getByRole('button', { name: 'light' }))
    await waitFor(() => expect(document.documentElement).not.toHaveClass('dark'))
    act(() => media.set(false))
    act(() => media.set(true))
    expect(screen.getByTestId('state')).toHaveTextContent('light:light')
    expect(document.documentElement).not.toHaveClass('dark')
  })

  it('localStorage 读抛错时按 system，写抛错时主题仍然生效', async () => {
    stubMatchMedia(false)
    const getItem = vi.spyOn(window.localStorage, 'getItem').mockImplementation(() => {
      throw new Error('SecurityError')
    })
    const setItem = vi.spyOn(window.localStorage, 'setItem').mockImplementation(() => {
      throw new Error('QuotaExceededError')
    })
    try {
      const user = userEvent.setup()
      renderTheme()
      expect(screen.getByTestId('state')).toHaveTextContent('system:light')
      await user.click(screen.getByRole('button', { name: 'dark' }))
      expect(screen.getByTestId('state')).toHaveTextContent('dark:dark')
      await waitFor(() => expect(document.documentElement).toHaveClass('dark'))
    } finally {
      getItem.mockRestore()
      setItem.mockRestore()
    }
  })

  it('matchMedia 抛错时退回浅色，不崩', async () => {
    throwMatchMedia()
    renderTheme()
    expect(screen.getByTestId('state')).toHaveTextContent('system:light')
    expect(document.documentElement).not.toHaveClass('dark')
  })

  it('卸载时移除 matchMedia 监听', async () => {
    const media = stubMatchMedia(false)
    const view = renderTheme()
    expect(media.listeners.size).toBe(1)
    view.unmount()
    expect(media.media.removeEventListener).toHaveBeenCalled()
    expect(media.listeners.size).toBe(0)
  })

  it('boot-theme.js 在首帧前按 zaobot.theme（含 system）写入 html.dark', () => {
    const source = readFileSync(path.resolve(process.cwd(), 'public/boot-theme.js'), 'utf8')

    stubMatchMedia(false)
    window.localStorage.setItem('zaobot.theme', 'dark')
    document.documentElement.className = ''
    new Function(source)()
    expect(document.documentElement).toHaveClass('dark')

    stubMatchMedia(true)
    window.localStorage.setItem('zaobot.theme', 'system')
    document.documentElement.className = ''
    new Function(source)()
    expect(document.documentElement).toHaveClass('dark')
  })

  it('boot-theme.js 与 ThemeProvider 对同一组输入给出同一个结果', async () => {
    const source = readFileSync(path.resolve(process.cwd(), 'public/boot-theme.js'), 'utf8')
    const cases: Array<[string | null, boolean]> = [
      ['dark', false],
      ['light', true],
      ['system', true],
      ['system', false],
      [null, true],
      ['bogus', false],
    ]
    for (const [stored, systemDark] of cases) {
      window.localStorage.clear()
      if (stored !== null) window.localStorage.setItem('zaobot.theme', stored)
      stubMatchMedia(systemDark)
      document.documentElement.className = ''
      new Function(source)()
      const bootDark = document.documentElement.classList.contains('dark')

      const view = renderTheme()
      await waitFor(() => {
        expect(document.documentElement.classList.contains('dark')).toBe(bootDark)
      })
      view.unmount()
      document.documentElement.className = ''
    }
  })
})
