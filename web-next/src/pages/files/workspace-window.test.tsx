/* 文件工作区窗口行为：默认尺寸、网页全屏、双击标题栏、八向缩放、拖动。
 * 编辑器/文件树等重组件用最小替身，只验证 workspace 的窗口容器。 */

import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

vi.mock('@/lib/toast', () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() },
}))

vi.mock('./editor', () => ({
  FileEditorPane: (props: { path: string }) => (
    <div data-testid="file-pane" data-path={props.path} />
  ),
}))

vi.mock('./tree', () => ({
  FileTree: () => <div data-testid="file-tree" />,
}))

import { FileWorkspace } from './workspace'

function renderWorkspace() {
  const onOpenChange = vi.fn()
  const view = render(
    <FileWorkspace
      open
      initialPath="/var/www/a.txt"
      pagePath="/var/www"
      onOpenChange={onOpenChange}
      onActivePathChange={vi.fn()}
      onAccessChange={vi.fn()}
      onSaved={vi.fn()}
      nginxPlaybook={null}
      onPreviewNginx={vi.fn()}
    />,
  )
  return { ...view, onOpenChange }
}

async function openWindow(): Promise<HTMLElement> {
  renderWorkspace()
  return screen.findByRole('dialog', { name: '文件工作区' })
}

function windowElement(): HTMLElement {
  return screen.getByTestId('workspace-window')
}

describe('文件工作区窗口', () => {
  it('打开后默认居中，宽高由窗口尺寸计算', async () => {
    const dialog = await openWindow()
    const width = Math.min(1120, window.innerWidth - 48)
    const height = Math.min(800, window.innerHeight - 48)

    expect(dialog).toHaveAttribute('data-testid', 'workspace-window')
    expect(dialog.style.width).toBe(`${width}px`)
    expect(dialog.style.height).toBe(`${height}px`)
    expect(dialog.style.left).toBe(`${Math.round((window.innerWidth - width) / 2)}px`)
    expect(dialog.style.top).toBe(`${Math.round((window.innerHeight - height) / 2)}px`)
  })

  it('网页全屏填满视口，再点恢复原尺寸与位置', async () => {
    await openWindow()
    const before = {
      left: windowElement().style.left,
      top: windowElement().style.top,
      width: windowElement().style.width,
      height: windowElement().style.height,
    }

    fireEvent.click(screen.getByRole('button', { name: '网页全屏' }))
    expect(windowElement().style.left).toBe('0px')
    expect(windowElement().style.top).toBe('0px')
    expect(windowElement().style.width).toBe('100vw')
    expect(windowElement().style.height).toBe('100dvh')
    expect(windowElement().style.borderRadius).toBe('0px')
    expect(screen.getByRole('button', { name: '退出全屏' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '网页全屏' })).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '退出全屏' }))
    expect(windowElement().style.left).toBe(before.left)
    expect(windowElement().style.top).toBe(before.top)
    expect(windowElement().style.width).toBe(before.width)
    expect(windowElement().style.height).toBe(before.height)
    expect(screen.getByRole('button', { name: '网页全屏' })).toBeInTheDocument()
  })

  it('双击标题栏切换网页全屏，再双击恢复', async () => {
    await openWindow()
    const titlebar = screen.getByTestId('workspace-titlebar')

    fireEvent.doubleClick(titlebar)
    expect(windowElement().style.width).toBe('100vw')
    expect(screen.getByRole('button', { name: '退出全屏' })).toBeInTheDocument()

    fireEvent.doubleClick(titlebar)
    expect(windowElement().style.width).not.toBe('100vw')
    expect(screen.getByRole('button', { name: '网页全屏' })).toBeInTheDocument()
  })

  it('桌面提供 8 个缩放 handle', async () => {
    await openWindow()
    const handles = document.querySelectorAll('[data-resize]')
    expect(handles).toHaveLength(8)
    expect(Array.from(handles).map((element) => element.getAttribute('data-resize')).sort()).toEqual([
      'e',
      'n',
      'ne',
      'nw',
      's',
      'se',
      'sw',
      'w',
    ])
  })

  it('拖动标题栏改变窗口位置', async () => {
    await openWindow()
    const titlebar = screen.getByTestId('workspace-titlebar')
    const left = parseFloat(windowElement().style.left)
    const top = parseFloat(windowElement().style.top)

    fireEvent.pointerDown(titlebar, { button: 0, clientX: 100, clientY: 20 })
    fireEvent.pointerMove(window, { clientX: 160, clientY: 70 })
    fireEvent.pointerUp(window)

    expect(parseFloat(windowElement().style.left)).toBe(left + 60)
    expect(parseFloat(windowElement().style.top)).toBe(top + 50)
  })

  it('拖动缩放 handle 改变窗口尺寸', async () => {
    await openWindow()
    const width = parseFloat(windowElement().style.width)
    const left = parseFloat(windowElement().style.left)
    const handle = document.querySelector('[data-resize="w"]')
    expect(handle).not.toBeNull()

    fireEvent.pointerDown(handle as HTMLElement, { button: 0, clientX: left, clientY: 200 })
    fireEvent.pointerMove(window, { clientX: left + 60, clientY: 200 })
    fireEvent.pointerUp(window)

    expect(parseFloat(windowElement().style.width)).toBe(width - 60)
    expect(parseFloat(windowElement().style.left)).toBe(left + 60)
  })

  it('从标题栏按钮按下不会触发拖动', async () => {
    await openWindow()
    const button = screen.getByRole('button', { name: '网页全屏' })
    const left = windowElement().style.left
    const top = windowElement().style.top

    fireEvent.pointerDown(button, { button: 0, clientX: 100, clientY: 20 })
    fireEvent.pointerMove(window, { clientX: 300, clientY: 200 })
    fireEvent.pointerUp(window)

    expect(windowElement().style.left).toBe(left)
    expect(windowElement().style.top).toBe(top)
  })
})
