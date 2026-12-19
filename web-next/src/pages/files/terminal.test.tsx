/* 终端对话框行为测试：xterm / WebGL / Fit / WebSocket 全部假实现。
 *
 * 重点覆盖 Strict CSP 相关的加载顺序（WebGL 必须在 open 前挂载），以及
 * 协议细节（URL、ready、二进制输入输出、resize、exit/error、清理、重连）。 */

import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'

const xterm = vi.hoisted(() => {
  interface FitSize {
    cols: number
    rows: number
  }
  const state = {
    terms: [] as any[],
    fitters: [] as any[],
    webgls: [] as any[],
    events: [] as string[],
    fitResult: null as FitSize | null,
    selection: '',
    webglFails: false,
    skipCanvas: false,
  }

  class MockTerminal {
    cols = 80
    rows = 24
    writes: (string | Uint8Array)[] = []
    disposed = false
    dataHandler: ((data: string) => void) | null = null
    keyHandler: ((event: KeyboardEvent) => boolean) | null = null
    openElement: HTMLElement | null = null
    focus = vi.fn()
    paste = vi.fn((text: string) => {
      this.dataHandler?.(text)
    })
    getSelection = vi.fn(() => state.selection)
    attachCustomKeyEventHandler = vi.fn((handler: (event: KeyboardEvent) => boolean) => {
      this.keyHandler = handler
    })
    onData = vi.fn((handler: (data: string) => void) => {
      this.dataHandler = handler
      return { dispose: vi.fn() }
    })
    loadAddon = vi.fn((addon: { kind: string; activate?: (term: MockTerminal) => void }) => {
      state.events.push('load:' + addon.kind)
      addon.activate?.(this)
    })
    open = vi.fn((container: HTMLElement) => {
      state.events.push('open')
      const screen = document.createElement('div')
      screen.className = 'xterm-screen'
      if (!state.skipCanvas) {
        const canvas = document.createElement('canvas')
        screen.appendChild(canvas)
      }
      container.appendChild(screen)
      this.openElement = screen
    })
    write = vi.fn((data: string | Uint8Array) => {
      this.writes.push(data)
    })
    dispose = vi.fn(() => {
      this.disposed = true
    })
    constructor(public options: Record<string, unknown>) {
      state.terms.push(this)
    }
  }

  class MockFitAddon {
    kind = 'fit'
    term: MockTerminal | null = null
    activate = vi.fn((term: MockTerminal) => {
      this.term = term
    })
    fit = vi.fn(() => {
      if (this.term && state.fitResult) {
        this.term.cols = state.fitResult.cols
        this.term.rows = state.fitResult.rows
      }
    })
    dispose = vi.fn()
    constructor() {
      state.fitters.push(this)
    }
  }

  class MockWebglAddon {
    kind = 'webgl'
    activate = vi.fn()
    dispose = vi.fn()
    constructor() {
      if (state.webglFails) throw new Error('WebGL2 unavailable')
      state.webgls.push(this)
    }
  }

  return { state, MockTerminal, MockFitAddon, MockWebglAddon }
})

vi.mock('@xterm/xterm', () => ({ Terminal: xterm.MockTerminal }))
vi.mock('@xterm/addon-fit', () => ({ FitAddon: xterm.MockFitAddon }))
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: xterm.MockWebglAddon }))

const toastMock = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }))
vi.mock('@/lib/toast', () => ({ toast: toastMock }))

import { TerminalDialog } from './terminal'

class MockWebSocket {
  static readonly CONNECTING = 0
  static readonly OPEN = 1
  static readonly CLOSING = 2
  static readonly CLOSED = 3
  static instances: MockWebSocket[] = []

  url: string
  binaryType = 'blob'
  readyState = MockWebSocket.CONNECTING
  sent: (string | ArrayBuffer | ArrayBufferView)[] = []
  closeCalls: { code?: number; reason?: string }[] = []
  onopen: ((event: Event) => void) | null = null
  onmessage: ((event: MessageEvent) => void) | null = null
  onclose: ((event: CloseEvent) => void) | null = null
  onerror: ((event: Event) => void) | null = null

  constructor(url: string | URL) {
    this.url = String(url)
    MockWebSocket.instances.push(this)
  }

  send(data: string | ArrayBuffer | ArrayBufferView) {
    this.sent.push(data)
  }

  close(code = 1000, reason = '') {
    this.closeCalls.push({ code, reason })
    if (this.readyState === MockWebSocket.CLOSED) return
    this.readyState = MockWebSocket.CLOSED
    this.onclose?.({ code, reason, wasClean: code === 1000 } as CloseEvent)
  }

  open() {
    this.readyState = MockWebSocket.OPEN
    this.onopen?.(new Event('open'))
  }

  receive(data: string | ArrayBuffer) {
    this.onmessage?.({ data } as MessageEvent)
  }

  serverClose(code: number, reason = '') {
    this.readyState = MockWebSocket.CLOSED
    this.onclose?.({ code, reason, wasClean: code === 1000 } as CloseEvent)
  }
}

class MockResizeObserver {
  static instances: MockResizeObserver[] = []
  callback: ResizeObserverCallback
  observed: Element[] = []
  observe = vi.fn((target: Element) => {
    this.observed.push(target)
  })
  unobserve = vi.fn()
  disconnect = vi.fn()

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback
    MockResizeObserver.instances.push(this)
  }

  trigger() {
    this.callback([], this as unknown as ResizeObserver)
  }
}

const clipboard = {
  writeText: vi.fn(async (_value: string) => {}),
  readText: vi.fn(async () => ''),
}

const originalClipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
let webglSupported = true

beforeAll(() => {
  if (!HTMLElement.prototype.scrollIntoView) HTMLElement.prototype.scrollIntoView = vi.fn()
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
})

beforeEach(() => {
  webglSupported = true
  xterm.state.terms.length = 0
  xterm.state.fitters.length = 0
  xterm.state.webgls.length = 0
  xterm.state.events.length = 0
  xterm.state.fitResult = null
  xterm.state.selection = ''
  xterm.state.webglFails = false
  xterm.state.skipCanvas = false
  MockWebSocket.instances.length = 0
  MockResizeObserver.instances.length = 0
  clipboard.writeText.mockReset()
  clipboard.writeText.mockResolvedValue(undefined)
  clipboard.readText.mockReset()
  clipboard.readText.mockResolvedValue('')
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: clipboard,
  })
  vi.stubGlobal('WebSocket', MockWebSocket as unknown as typeof WebSocket)
  vi.stubGlobal('ResizeObserver', MockResizeObserver as unknown as typeof ResizeObserver)
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(((type: string) => {
    if (type !== 'webgl2' || !webglSupported) return null
    return {
      getExtension: () => ({ loseContext: () => {} }),
    } as unknown as WebGL2RenderingContext
  }) as HTMLCanvasElement['getContext'])
})

afterEach(() => {
  vi.unstubAllGlobals()
  if (originalClipboard) Object.defineProperty(navigator, 'clipboard', originalClipboard)
  else Reflect.deleteProperty(navigator, 'clipboard')
})

function renderTerminal(cwd = '/var/www') {
  const onOpenChange = vi.fn()
  const view = render(
    <TerminalDialog open cwd={cwd} onOpenChange={onOpenChange} />,
  )
  return { onOpenChange, ...view }
}

function renderContainerTerminal(name = 'web-nginx-1', title?: string) {
  const onOpenChange = vi.fn()
  const view = render(
    <TerminalDialog open cwd={null} containerName={name} title={title} onOpenChange={onOpenChange} />,
  )
  return { onOpenChange, ...view }
}

function latestTerminal(): any {
  return xterm.state.terms[xterm.state.terms.length - 1]
}

function latestSocket(): MockWebSocket {
  return MockWebSocket.instances[MockWebSocket.instances.length - 1]
}

function observerForContainer(): MockResizeObserver | undefined {
  return MockResizeObserver.instances.find((instance) =>
    instance.observed.some((target) => (target as HTMLElement).dataset.testid === 'terminal-container'),
  )
}

describe('终端对话框', () => {
  it('先 WebGL 后 open，并按 fit 的 cols/rows 连接同源 WebSocket', () => {
    xterm.state.fitResult = { cols: 120, rows: 40 }
    renderTerminal('/var/www/site')

    expect(xterm.state.events.slice(0, 3)).toEqual(['load:webgl', 'load:fit', 'open'])
    expect(MockWebSocket.instances).toHaveLength(1)
    const socket = latestSocket()
    const url = new URL(socket.url)
    expect(url.protocol).toBe('ws:')
    expect(url.pathname).toBe('/api/terminal/ws')
    expect(url.searchParams.get('path')).toBe('/var/www/site')
    expect(url.searchParams.get('container')).toBeNull()
    expect(url.searchParams.get('cols')).toBe('120')
    expect(url.searchParams.get('rows')).toBe('40')
    expect(socket.binaryType).toBe('arraybuffer')
  })

  it('容器模式：WS URL 带 container、不带 path，cols/rows 仍带', () => {
    xterm.state.fitResult = { cols: 100, rows: 30 }
    renderContainerTerminal('web-nginx-1')

    expect(MockWebSocket.instances).toHaveLength(1)
    const url = new URL(latestSocket().url)
    expect(url.protocol).toBe('ws:')
    expect(url.pathname).toBe('/api/terminal/ws')
    expect(url.searchParams.get('container')).toBe('web-nginx-1')
    expect(url.searchParams.get('path')).toBeNull()
    expect(url.searchParams.get('cols')).toBe('100')
    expect(url.searchParams.get('rows')).toBe('30')
  })

  it('容器模式：cwd 为 null 也能打开，标题/描述正确并显示 sh', () => {
    renderContainerTerminal('web-nginx-1')

    const dialog = screen.getByRole('dialog')
    expect(dialog).toHaveTextContent('容器终端 · web-nginx-1')
    expect(dialog).toHaveTextContent('在运行中的容器 web-nginx-1 内启动 sh；固定命令，不执行任意 exec')
    expect(screen.getByTestId('terminal-container')).toBeInTheDocument()

    const socket = latestSocket()
    act(() => {
      socket.open()
      socket.receive(JSON.stringify({
        type: 'ready',
        session: 's-1',
        target: 'container',
        container: 'web-nginx-1',
        shell: 'sh',
      }))
    })
    expect(screen.getByTestId('terminal-state')).toHaveTextContent('已连接')
    expect(screen.getByText('sh')).toBeInTheDocument()
  })

  it('容器模式：WebSocket 关闭/错误文案沿用宿主模式', () => {
    renderContainerTerminal('web-nginx-1')
    act(() => latestSocket().serverClose(1006))
    expect(screen.getByTestId('terminal-status')).toHaveTextContent('无法连接终端服务')

    renderContainerTerminal('db-1')
    act(() => {
      latestSocket().open()
      latestSocket().receive(JSON.stringify({ type: 'error', message: '容器不存在' }))
    })
    expect(screen.getAllByTestId('terminal-status')[1]).toHaveTextContent('容器不存在')
  })

  it('xterm 主题从 --terminal-* CSS 变量读取，并去掉首尾空白', () => {
    const root = document.documentElement
    root.style.setProperty('--terminal-bg', '  #112233  ')
    root.style.setProperty('--terminal-fg', '  #dce0db  ')
    try {
      renderTerminal()
      const options = latestTerminal().options as {
        theme: Record<string, string | undefined>
      }
      expect(options.theme.background).toBe('#112233')
      expect(options.theme.foreground).toBe('#dce0db')
    } finally {
      root.style.removeProperty('--terminal-bg')
      root.style.removeProperty('--terminal-fg')
    }
  })

  it('ready 后显示已连接与 shell', () => {
    renderTerminal()
    const socket = latestSocket()
    act(() => {
      socket.open()
      socket.receive(JSON.stringify({
        type: 'ready',
        session: 's-1',
        cwd: '/var/www',
        shell: '/bin/bash',
      }))
    })
    expect(screen.getByTestId('terminal-state')).toHaveTextContent('已连接')
    expect(screen.getByText('/bin/bash')).toBeInTheDocument()
  })

  it('二进制帧写入 xterm，onData 以二进制发送输入', () => {
    renderTerminal()
    const socket = latestSocket()
    const term = latestTerminal()
    act(() => {
      socket.open()
      socket.receive(new Uint8Array([0xe4, 0xbd, 0xa0]).buffer)
    })
    const written = term.writes[term.writes.length - 1]
    expect(written).toBeInstanceOf(Uint8Array)
    expect(Array.from(written as Uint8Array)).toEqual([0xe4, 0xbd, 0xa0])

    act(() => {
      term.dataHandler?.('ls\r')
    })
    const sent = socket.sent[0]
    expect(typeof sent).not.toBe('string')
    expect(ArrayBuffer.isView(sent)).toBe(true)
    expect(new TextDecoder().decode(sent as Uint8Array)).toBe('ls\r')
  })

  it('容器变化后防抖 fit，并把 resize 以 JSON 发送', async () => {
    renderTerminal()
    const socket = latestSocket()
    act(() => socket.open())
    const observer = observerForContainer()
    expect(observer).toBeTruthy()

    xterm.state.fitResult = { cols: 100, rows: 30 }
    act(() => observer!.trigger())
    await waitFor(() => {
      const textFrames = socket.sent.filter((item): item is string => typeof item === 'string')
      expect(textFrames.length).toBeGreaterThan(0)
      expect(JSON.parse(textFrames[0])).toEqual({ type: 'resize', cols: 100, rows: 30 })
    }, { timeout: 1500 })
  })

  it('exit 与 error 在终端内和状态栏显示，并提供重新连接', () => {
    renderTerminal()
    const socket = latestSocket()
    const term = latestTerminal()
    act(() => {
      socket.open()
      socket.receive(JSON.stringify({ type: 'exit', code: 3 }))
    })
    const exitText = term.writes
      .map((item: string | Uint8Array) => typeof item === 'string' ? item : '')
      .join('')
    expect(exitText).toContain('进程已退出（退出码 3）')
    expect(screen.getByTestId('terminal-status')).toHaveTextContent('进程已退出（退出码 3）')
    expect(screen.getByRole('button', { name: '重新连接' })).toBeInTheDocument()

    renderTerminal('/var/www/other')
    const secondSocket = latestSocket()
    const secondTerm = latestTerminal()
    act(() => {
      secondSocket.open()
      secondSocket.receive(JSON.stringify({ type: 'error', message: '目录不存在' }))
    })
    const errorText = secondTerm.writes
      .map((item: string | Uint8Array) => typeof item === 'string' ? item : '')
      .join('')
    expect(errorText).toContain('目录不存在')
    expect(screen.getAllByTestId('terminal-status')[1]).toHaveTextContent('目录不存在')
  })

  it('关闭对话框或卸载时终止连接并释放 term/addon/observer', () => {
    const { onOpenChange, unmount } = renderTerminal()
    const socket = latestSocket()
    const term = latestTerminal()
    const fitAddon = xterm.state.fitters[0]
    const observer = observerForContainer()

    fireEvent.click(screen.getByRole('button', { name: '关闭终端' }))
    expect(onOpenChange).toHaveBeenCalledWith(false)

    unmount()
    expect(socket.closeCalls[0]?.code).toBe(1000)
    expect(observer?.disconnect).toHaveBeenCalled()
    expect(fitAddon.dispose).toHaveBeenCalled()
    expect(term.dispose).toHaveBeenCalled()
  })

  it('连接关闭后显示可读原因；重新连接会重建终端会话', async () => {
    renderTerminal()
    const firstSocket = latestSocket()
    const firstTerm = latestTerminal()
    act(() => firstSocket.serverClose(1006))
    expect(screen.getByTestId('terminal-status')).toHaveTextContent('无法连接终端服务')

    fireEvent.click(screen.getByRole('button', { name: '重新连接' }))
    await waitFor(() => expect(MockWebSocket.instances).toHaveLength(2))
    expect(firstTerm.dispose).toHaveBeenCalled()
    expect(latestTerminal()).not.toBe(firstTerm)
  })

  it('401/403/429/1013 等关闭码都有可读文案', () => {
    renderTerminal()
    act(() => latestSocket().serverClose(401))
    expect(screen.getAllByTestId('terminal-status')[0]).toHaveTextContent('未登录或登录已过期')

    renderTerminal('/var/www/other')
    act(() => latestSocket().serverClose(403))
    expect(screen.getAllByTestId('terminal-status')[1]).toHaveTextContent('终端连接被拒绝')

    renderTerminal('/var/www/third')
    act(() => latestSocket().serverClose(429))
    expect(screen.getAllByTestId('terminal-status')[2]).toHaveTextContent('终端数量已达上限')

    renderTerminal('/var/www/fourth')
    act(() => latestSocket().serverClose(1013))
    expect(screen.getAllByTestId('terminal-status')[3]).toHaveTextContent('终端数量已达上限或服务繁忙')
  })

  it('WebGL2 不可用时显示说明，不创建 Terminal、不连接 WebSocket', () => {
    webglSupported = false
    renderTerminal()
    expect(screen.getByTestId('terminal-unsupported')).toHaveTextContent('当前浏览器不支持 WebGL 终端渲染')
    expect(xterm.state.terms).toHaveLength(0)
    expect(MockWebSocket.instances).toHaveLength(0)
  })

  it('WebglAddon 创建失败时同样显示说明并释放已建 Terminal', () => {
    xterm.state.webglFails = true
    renderTerminal()
    expect(screen.getByTestId('terminal-unsupported')).toHaveTextContent('当前浏览器不支持 WebGL 终端渲染')
    expect(xterm.state.terms).toHaveLength(1)
    expect(xterm.state.terms[0].dispose).toHaveBeenCalled()
    expect(MockWebSocket.instances).toHaveLength(0)
  })

  it('open 后没有 WebGL canvas（核心回退 DOM renderer）时撤掉终端并显示说明', () => {
    xterm.state.skipCanvas = true
    renderTerminal()
    expect(screen.getByTestId('terminal-unsupported')).toHaveTextContent('当前浏览器不支持 WebGL 终端渲染')
    expect(xterm.state.terms[0].dispose).toHaveBeenCalled()
    expect(MockWebSocket.instances).toHaveLength(0)
  })

  it('Escape 不关闭对话框，xterm 仍可把 \\x1b 作为输入发送', () => {
    const { onOpenChange } = renderTerminal()
    const socket = latestSocket()
    const term = latestTerminal()
    act(() => socket.open())

    fireEvent.keyDown(document, { key: 'Escape' })
    expect(onOpenChange).not.toHaveBeenCalled()
    expect(screen.getByRole('dialog')).toBeInTheDocument()

    act(() => term.dataHandler?.('\x1b'))
    expect(new TextDecoder().decode(socket.sent[0] as Uint8Array)).toBe('\x1b')
  })

  it('Ctrl+Shift+C/V 走剪贴板；普通 Ctrl+C 放行给 xterm', async () => {
    renderTerminal()
    const term = latestTerminal()
    xterm.state.selection = 'echo hello'

    const copyEvent = new KeyboardEvent('keydown', {
      key: 'c',
      ctrlKey: true,
      shiftKey: true,
      cancelable: true,
    })
    expect(term.keyHandler?.(copyEvent)).toBe(false)
    await waitFor(() => expect(clipboard.writeText).toHaveBeenCalledWith('echo hello'))

    clipboard.readText.mockResolvedValueOnce('ls -la')
    const pasteEvent = new KeyboardEvent('keydown', {
      key: 'v',
      ctrlKey: true,
      shiftKey: true,
      cancelable: true,
    })
    expect(term.keyHandler?.(pasteEvent)).toBe(false)
    await waitFor(() => expect(term.paste).toHaveBeenCalledWith('ls -la'))

    const plainCtrlC = new KeyboardEvent('keydown', {
      key: 'c',
      ctrlKey: true,
      cancelable: true,
    })
    expect(term.keyHandler?.(plainCtrlC)).toBe(true)
  })

  it('剪贴板被拒绝时给出失败提示', async () => {
    renderTerminal()
    const term = latestTerminal()
    xterm.state.selection = 'text'
    clipboard.writeText.mockRejectedValueOnce(new Error('denied'))

    term.keyHandler?.(new KeyboardEvent('keydown', {
      key: 'c',
      ctrlKey: true,
      shiftKey: true,
      cancelable: true,
    }))
    await waitFor(() => expect(toastMock.error).toHaveBeenCalledWith('复制失败：denied'))
  })
})
