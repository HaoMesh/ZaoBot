/* 快捷键 hook（D1）：g→页面、输入框/对话框内不触发、1.5s 超时、卸载清理。 */

import { fireEvent, render, screen } from '@testing-library/react'
import { MemoryRouter, useLocation } from 'react-router'
import { afterEach, describe, expect, it, vi, type Mock } from 'vitest'
import { shortcutRoutes } from '@/lib/routes'
import { useShortcuts } from './use-shortcuts'

interface Actions {
  onHelp: Mock<() => void>
  focusDock: Mock<() => void>
  toggleDock: Mock<() => void>
}

function Harness({ actions }: { actions: Actions }) {
  useShortcuts(actions)
  const location = useLocation()
  return <span data-testid="loc">{location.pathname}</span>
}

function setup() {
  const actions: Actions = {
    onHelp: vi.fn(),
    focusDock: vi.fn(),
    toggleDock: vi.fn(),
  }
  const view = render(
    <MemoryRouter initialEntries={['/']}>
      <Harness actions={actions} />
    </MemoryRouter>,
  )
  return { actions, ...view }
}

function press(key: string, init: KeyboardEventInit = {}) {
  return fireEvent.keyDown(document, { key, ...init })
}

function location() {
  return screen.getByTestId('loc').textContent
}

afterEach(() => {
  vi.useRealTimers()
})

describe('快捷键 hook（D1）', () => {
  it('g + s 跳到网站页，g + v 跳到服务页', () => {
    setup()
    press('g')
    press('s')
    expect(location()).toBe('/sites')

    press('g')
    press('v')
    expect(location()).toBe('/services')
  })

  it('路由表里的每个快捷键都能跳到对应页面', () => {
    for (const route of shortcutRoutes()) {
      const { unmount } = setup()
      press('g')
      press(route.key!)
      expect(location()).toBe(route.path)
      unmount()
    }
  })

  it('g + a 走路由表去 /agent，而不是切换 dock', () => {
    const { actions } = setup()
    press('g')
    press('a')
    expect(location()).toBe('/bot')
    expect(actions.toggleDock).not.toHaveBeenCalled()
  })

  it('单按 a 开/收 Bot 栏；? 打开说明', () => {
    const { actions } = setup()
    press('a')
    press('a')
    expect(actions.toggleDock).toHaveBeenCalledTimes(2)
    press('?')
    expect(actions.onHelp).toHaveBeenCalledTimes(1)
  })

  it('焦点在 input / textarea / select / contenteditable 时不触发', () => {
    const { actions } = setup()
    for (const tag of ['input', 'textarea', 'select']) {
      const element = document.createElement(tag)
      document.body.appendChild(element)
      element.focus()
      press('g')
      press('s')
      press('?')
      press('a')
      expect(location()).toBe('/')
      expect(actions.onHelp).not.toHaveBeenCalled()
      expect(actions.toggleDock).not.toHaveBeenCalled()
      element.remove()
    }

    const editable = document.createElement('div')
    editable.setAttribute('contenteditable', 'true')
    editable.tabIndex = 0
    document.body.appendChild(editable)
    editable.focus()
    press('g')
    press('s')
    expect(location()).toBe('/')
    editable.remove()
  })

  it('有对话框打开时 g + s 不跳', () => {
    setup()
    const dialog = document.createElement('div')
    dialog.setAttribute('role', 'dialog')
    dialog.setAttribute('data-state', 'open')
    document.body.appendChild(dialog)
    press('g')
    press('s')
    expect(location()).toBe('/')
    dialog.remove()
  })

  it('1.5 秒超时后第二个键不算，且重新按 g 会重新计时', () => {
    vi.useFakeTimers()
    setup()
    press('g')
    vi.advanceTimersByTime(1600)
    press('s')
    expect(location()).toBe('/')

    press('g')
    vi.advanceTimersByTime(1000)
    press('g')
    vi.advanceTimersByTime(1000)
    press('s')
    expect(location()).toBe('/sites')
  })

  it('g 后跟未知键会消耗 pending，再按 s 不跳', () => {
    setup()
    press('g')
    press('z')
    press('s')
    expect(location()).toBe('/')
  })

  it('Alt 组合键被忽略', () => {
    const { actions } = setup()
    press('g', { altKey: true })
    press('s', { altKey: true })
    press('?', { altKey: true })
    expect(location()).toBe('/')
    expect(actions.onHelp).not.toHaveBeenCalled()
  })

  it('Ctrl+/ 与 Meta+/ 聚焦 Bot 栏，输入框里也生效；带 Alt 时不动作', () => {
    const { actions } = setup()
    press('/', { ctrlKey: true })
    press('/', { metaKey: true })
    expect(actions.focusDock).toHaveBeenCalledTimes(2)

    const input = document.createElement('input')
    document.body.appendChild(input)
    input.focus()
    press('/', { ctrlKey: true })
    expect(actions.focusDock).toHaveBeenCalledTimes(3)

    press('/', { ctrlKey: true, altKey: true })
    expect(actions.focusDock).toHaveBeenCalledTimes(3)
    input.remove()
  })

  it('卸载后监听器被清理：按键不再触发回调或导航', () => {
    const { actions, unmount } = setup()
    press('a')
    expect(actions.toggleDock).toHaveBeenCalledTimes(1)
    unmount()

    press('a')
    press('?')
    press('g')
    press('s')
    expect(actions.toggleDock).toHaveBeenCalledTimes(1)
    expect(actions.onHelp).not.toHaveBeenCalled()
  })
})
