/* 文件页的「在终端打开」对话框：xterm.js + WebGL 渲染器，经同源 PTY
 * WebSocket 与后端交互。
 *
 * Strict CSP（default-src 'self'; style-src 'self'）：
 *   - xterm 的 DOM renderer 会用 document.createElement('style') 注入主题，
 *     在 Strict CSP 下必然被拦截。这里固定使用 @xterm/addon-webgl，并且
 *     必须先 loadAddon(WebglAddon) 再 term.open()：WebglAddon 在终端还没有
 *     element 时注册 onWillOpen，open 时先设置 renderer，核心就不会再创建
 *     DomRenderer，因此不会注入任何 <style>。
 *   - 不支持 WebGL2 时直接显示说明，不退回 DOM renderer，也不放宽 CSP。
 *   - 终端主题只通过 Terminal options 传入，样式只有包内 xterm.css（由 Vite
 *     打到 /next/assets，同源 'self'）。
 *
 * 协议：
 *   宿主终端：GET /api/terminal/ws?path=<abs>&cols=<n>&rows=<n>（同源 Cookie）。
 *   容器终端：GET /api/terminal/ws?container=<name>&cols=<n>&rows=<n>，不带 path；
 *   后端固定执行 `docker exec -e TERM=xterm-256color -it <name> sh`。
 *   文本 JSON：ready / exit / error；二进制帧是原始 PTY 字节。
 *   输入：二进制原始字节；resize 用文本 JSON。 */

import { useCallback, useEffect, useRef, useState } from 'react'
import { RotateCwIcon, TerminalIcon, XIcon } from 'lucide-react'
import { Terminal, type ITheme } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { WebglAddon } from '@xterm/addon-webgl'
import '@xterm/xterm/css/xterm.css'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
} from '@/components/ui/dialog'
import { toast } from '@/lib/toast'

/** fit 之后等布局稳定再发 resize；100ms 内的连续变化只发最后一次。 */
const RESIZE_DEBOUNCE_MS = 100

type TerminalStatus = 'connecting' | 'ready' | 'closed' | 'exit' | 'error' | 'unsupported'

export interface TerminalDialogProps {
  open: boolean
  /** 终端启动目录；容器模式（containerName 非空）下可为 null。 */
  cwd: string | null
  /** 容器模式：在运行中的容器内启动固定的 sh，连接 container 而不是 path。
   * 命名避开组件内与 DOM 相关的 `container` state。 */
  containerName?: string | null
  /** 可选标题；容器模式默认「容器终端 · <name>」。 */
  title?: string
  onOpenChange: (open: boolean) => void
}

/** 浏览器对 WebSocket 握手失败只给 1006，不暴露 HTTP 状态码；这里仍按
 * 服务端/运行环境可能给出的关闭码做可读映射，401/403/429 也保留文案。 */
function connectionFailureText(code: number, reason = ''): string {
  switch (code) {
    case 401:
      return '未登录或登录已过期，请刷新页面后重新登录'
    case 403:
      return '终端连接被拒绝（来源或权限校验未通过）'
    case 429:
      return '终端数量已达上限，请关闭其他终端后重试'
    case 1011:
      return '终端服务内部错误，连接已断开'
    case 1013:
      return '终端数量已达上限或服务繁忙，请稍后重试'
    case 1006:
      return '无法连接终端服务（可能未登录、来源被拒或服务不可用）'
    default:
      return reason.trim() || `连接已断开（${code}）`
  }
}

/** 先用一个临时 canvas 探测 WebGL2。WebglAddon 在终端没有 element 时不会
 * 真正创建 renderer；如果让它在 open 时失败，xterm 核心会静默回退到会注入
 * <style> 的 DOM renderer。因此探测必须发生在创建 Terminal 之前。 */
function hasWebgl2(): boolean {
  try {
    const canvas = document.createElement('canvas')
    /* 与 WebglRenderer 使用同一组 context 属性，避免探测通过而真正建
     * renderer 时失败。 */
    const gl = canvas.getContext('webgl2', { antialias: false, depth: false })
    if (!gl) return false
    gl.getExtension('WEBGL_lose_context')?.loseContext()
    return true
  } catch {
    return false
  }
}

const TERMINAL_FONT =
  '"B612 Mono", ui-monospace, "SF Mono", "Cascadia Mono", Consolas, "Liberation Mono", monospace'

/** 终端调色板来自 globals.css 的 --terminal-* token（十六进制只允许出现在
 * 全局样式表）。挂载时读一次 computedStyle；变量缺失时返回 undefined，
 * 让 xterm 用自己的默认值，绝不在 TS 里写 hex 兜底。 */
function terminalThemeFromCss(): ITheme {
  const computed = getComputedStyle(document.documentElement)
  const read = (name: string): string | undefined => computed.getPropertyValue(name).trim() || undefined
  return {
    background: read('--terminal-bg'),
    foreground: read('--terminal-fg'),
    cursor: read('--terminal-cursor'),
    cursorAccent: read('--terminal-bg'),
    selectionBackground: read('--terminal-selection'),
    black: read('--terminal-black'),
    red: read('--terminal-red'),
    green: read('--terminal-green'),
    yellow: read('--terminal-yellow'),
    blue: read('--terminal-blue'),
    magenta: read('--terminal-magenta'),
    cyan: read('--terminal-cyan'),
    white: read('--terminal-white'),
    brightBlack: read('--terminal-bright-black'),
    brightRed: read('--terminal-bright-red'),
    brightGreen: read('--terminal-bright-green'),
    brightYellow: read('--terminal-bright-yellow'),
    brightBlue: read('--terminal-bright-blue'),
    brightMagenta: read('--terminal-bright-magenta'),
    brightCyan: read('--terminal-bright-cyan'),
    brightWhite: read('--terminal-bright-white'),
  }
}

export function TerminalDialog({ open, cwd, containerName = null, title, onOpenChange }: TerminalDialogProps) {
  const containerRef = useRef<HTMLDivElement>(null)
  /* Radix 的 Portal 在 layout effect 里才挂载内容：父组件的普通 effect 第一次
   * 跑时 ref 还是 null。用 state 跟着 ref 走，等容器真正进 DOM 后再初始化
   * xterm/WebSocket；关闭时 state 变回 null，effect 清理连接。 */
  const [container, setContainer] = useState<HTMLDivElement | null>(null)
  const attachContainer = useCallback((node: HTMLDivElement | null) => {
    containerRef.current = node
    setContainer(node)
  }, [])
  const termRef = useRef<Terminal | null>(null)
  /* 重连通过递增 attempt 重建整个终端会话（term/WS/observer 一起换新）。 */
  const [attempt, setAttempt] = useState(0)
  const [status, setStatus] = useState<TerminalStatus>('connecting')
  const [closeCode, setCloseCode] = useState<number | null>(null)
  const [exitCode, setExitCode] = useState<number | null>(null)
  const [errorMessage, setErrorMessage] = useState('')
  const [shell, setShell] = useState('')

  const isContainerMode = Boolean(containerName)

  useEffect(() => {
    if (!open || (!containerName && !cwd) || !container) return undefined
    setStatus('connecting')
    setCloseCode(null)
    setExitCode(null)
    setErrorMessage('')
    setShell(containerName ? 'sh' : '')

    if (!hasWebgl2()) {
      setStatus('unsupported')
      return undefined
    }

    let disposed = false
    let ended = false
    let socket: WebSocket | null = null
    let term: Terminal | null = null
    let fitAddon: FitAddon | null = null
    let observer: ResizeObserver | null = null
    let resizeTimer: ReturnType<typeof setTimeout> | null = null
    let lastCols = 0
    let lastRows = 0

    try {
      term = new Terminal({
        cursorBlink: true,
        fontFamily: TERMINAL_FONT,
        fontSize: 13,
        lineHeight: 1.25,
        scrollback: 5000,
        theme: terminalThemeFromCss(),
      })
      /* 关键顺序：先 WebGL、再 fit、最后 open。见文件头 CSP 说明。 */
      term.loadAddon(new WebglAddon())
      fitAddon = new FitAddon()
      term.loadAddon(fitAddon)
      term.open(container)
      fitAddon.fit()
      /* 极端情况下（例如 WebGL2 探测通过但 renderer 创建失败），xterm 核心
       * 会静默回退到会注入 <style> 的 DOM renderer。这里做最后一道确认：
       * 没有 WebGL canvas 就整块撤掉并显示不支持，而不是留白/继续运行。 */
      if (!container.querySelector('.xterm-screen canvas')) {
        term.dispose()
        setStatus('unsupported')
        return undefined
      }
      term.focus()
    } catch {
      try {
        term?.dispose()
      } catch {
        /* 已经部分挂载时 dispose 也可能失败，忽略。 */
      }
      setStatus('unsupported')
      return undefined
    }

    termRef.current = term
    lastCols = term.cols
    lastRows = term.rows

    const terminal = term

    /* 输入按 UTF-8 编成二进制帧；后端按原始 PTY 字节读取。 */
    terminal.onData((data) => {
      if (disposed) return
      if (socket && socket.readyState === WebSocket.OPEN) {
        socket.send(new TextEncoder().encode(data))
      }
    })

    /* Ctrl/Cmd+Shift+C 复制选区、Ctrl/Cmd+Shift+V 粘贴；普通 Ctrl+C 仍由
     * xterm 当作中断信号（\x03）发送。返回 false 表示不再交给 xterm 处理。 */
    terminal.attachCustomKeyEventHandler((event) => {
      if (event.type !== 'keydown' || !event.shiftKey || event.altKey) return true
      if (!(event.ctrlKey || event.metaKey)) return true
      const key = event.key.toLowerCase()
      if (key !== 'c' && key !== 'v') return true
      event.preventDefault()

      if (key === 'c') {
        const selection = terminal.getSelection()
        if (!selection) return false
        if (!navigator.clipboard?.writeText) {
          toast.error('复制失败：浏览器不允许访问剪贴板（需要 HTTPS）')
          return false
        }
        void navigator.clipboard.writeText(selection).catch((error: unknown) => {
          const message = error instanceof Error && error.message ? error.message : '浏览器拒绝写入剪贴板'
          toast.error('复制失败：' + message)
        })
        return false
      }

      if (!navigator.clipboard?.readText) {
        toast.error('粘贴失败：浏览器不允许读取剪贴板（需要 HTTPS）')
        return false
      }
      void navigator.clipboard.readText()
        .then((text) => {
          if (!disposed && text) terminal.paste(text)
        })
        .catch((error: unknown) => {
          const message = error instanceof Error && error.message ? error.message : '浏览器拒绝读取剪贴板'
          toast.error('粘贴失败：' + message)
        })
      return false
    })

    /* 容器尺寸变化：防抖 fit 一次，只在 cols/rows 变化时通知后端。 */
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(() => {
        if (resizeTimer) clearTimeout(resizeTimer)
        resizeTimer = setTimeout(() => {
          resizeTimer = null
          if (disposed || !fitAddon) return
          try {
            fitAddon.fit()
          } catch {
            return
          }
          if (terminal.cols === lastCols && terminal.rows === lastRows) return
          lastCols = terminal.cols
          lastRows = terminal.rows
          if (socket && socket.readyState === WebSocket.OPEN) {
            socket.send(JSON.stringify({
              type: 'resize',
              cols: terminal.cols,
              rows: terminal.rows,
            }))
          }
        }, RESIZE_DEBOUNCE_MS)
      })
      observer.observe(container)
    }

    const url = new URL('/api/terminal/ws', window.location.href)
    url.protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:'
    if (containerName) {
      url.searchParams.set('container', containerName)
    } else if (cwd) {
      url.searchParams.set('path', cwd)
    }
    url.searchParams.set('cols', String(lastCols))
    url.searchParams.set('rows', String(lastRows))

    try {
      socket = new WebSocket(url.toString())
      socket.binaryType = 'arraybuffer'
    } catch {
      socket = null
      setStatus('closed')
      setCloseCode(1006)
      const text = connectionFailureText(1006)
      terminal.write(`\r\n\x1b[33m[${text}]\x1b[0m\r\n`)
    }

    if (socket) {
      socket.onmessage = (event: MessageEvent) => {
        if (disposed) return
        if (typeof event.data === 'string') {
          let payload: unknown
          try {
            payload = JSON.parse(event.data)
          } catch {
            return
          }
          if (!payload || typeof payload !== 'object') return
          const message = payload as {
            type?: unknown
            code?: unknown
            message?: unknown
            shell?: unknown
          }
          if (message.type === 'ready') {
            if (typeof message.shell === 'string') setShell(message.shell)
            setStatus('ready')
            return
          }
          if (message.type === 'exit') {
            ended = true
            const code = typeof message.code === 'number' ? message.code : 0
            setExitCode(code)
            setStatus('exit')
            terminal.write(`\r\n\x1b[33m[进程已退出（退出码 ${code}）]\x1b[0m\r\n`)
            return
          }
          if (message.type === 'error') {
            ended = true
            const text = typeof message.message === 'string' && message.message
              ? message.message
              : '终端发生错误'
            setErrorMessage(text)
            setStatus('error')
            terminal.write(`\r\n\x1b[31m[${text}]\x1b[0m\r\n`)
          }
          return
        }
        /* binaryType='arraybuffer'；仍兼容 Blob（旧浏览器/测试替身）。
         * xterm 的 UTF-8 解码器会跨 write 保留半个多字节序列。 */
        if (event.data instanceof ArrayBuffer) {
          terminal.write(new Uint8Array(event.data))
        } else if (typeof Blob !== 'undefined' && event.data instanceof Blob) {
          void event.data.arrayBuffer().then((buffer) => {
            if (!disposed) terminal.write(new Uint8Array(buffer))
          })
        }
      }

      socket.onclose = (event: CloseEvent) => {
        if (disposed || ended) return
        const code = typeof event.code === 'number' ? event.code : 1006
        const text = connectionFailureText(code, event.reason)
        setCloseCode(code)
        setStatus('closed')
        terminal.write(`\r\n\x1b[33m[${text}]\x1b[0m\r\n`)
      }
      /* onerror 后浏览器必然再触发 close；错误文案统一由 close 处理，
       * 避免同一件事提示两遍。 */
    }

    return () => {
      disposed = true
      if (resizeTimer) clearTimeout(resizeTimer)
      observer?.disconnect()
      if (socket) {
        socket.onmessage = null
        socket.onclose = null
        socket.onerror = null
        socket.onopen = null
        try {
          socket.close(1000, 'dialog closed')
        } catch {
          /* 连接尚未建立时 close 可能抛错，忽略。 */
        }
      }
      try {
        fitAddon?.dispose()
      } catch {
        /* 已随 term.dispose 释放 */
      }
      try {
        terminal.dispose()
      } catch {
        /* 已释放 */
      }
      if (termRef.current === terminal) termRef.current = null
    }
  }, [attempt, container, containerName, cwd, open])

  const reconnect = () => setAttempt((value) => value + 1)

  const statusText = status === 'closed'
    ? connectionFailureText(closeCode ?? 1006)
    : status === 'exit'
      ? `进程已退出（退出码 ${exitCode ?? 0}）`
      : status === 'error'
        ? errorMessage
        : ''

  const showStatus = status === 'closed' || status === 'exit' || status === 'error'

  return (
    <Dialog
      open={open && (isContainerMode || cwd !== null)}
      onOpenChange={(value) => {
        if (!value) onOpenChange(false)
      }}
    >
      <DialogContent
        showCloseButton={false}
        /* Escape 属于终端程序（vim/less 的退出键）：Radix 默认会用它关闭
         * 对话框，这里拦掉关闭，关闭仍走右上角 X。 */
        onEscapeKeyDown={(event) => event.preventDefault()}
        onInteractOutside={(event) => event.preventDefault()}
        /* 终端始终整屏：max-h-none 覆盖 DialogContent 默认的 max-h-[90vh]。 */
        className="flex h-[100dvh] max-h-none w-screen max-w-none flex-col gap-0 rounded-none border-0 p-0 sm:max-w-none"
      >
        <div className="flex h-12 shrink-0 items-center gap-2 border-b bg-card px-2 min-[960px]:h-10">
          <TerminalIcon className="size-4 shrink-0 text-ink-3" aria-hidden="true" />
          <DialogTitle
            className="min-w-0 truncate text-xs font-semibold"
            title={title ?? (containerName ?? cwd ?? '')}
          >
            {title ?? (containerName ? (
              <>容器终端 · <span className="mono">{containerName}</span></>
            ) : (
              <>终端 · <span className="mono">{cwd}</span></>
            ))}
          </DialogTitle>
          <DialogDescription className="sr-only">
            {containerName
              ? `在运行中的容器 ${containerName} 内启动 sh；固定命令，不执行任意 exec。Ctrl+Shift+C 复制选区，Ctrl+Shift+V 粘贴。`
              : `在 ${cwd} 中运行的交互式终端。Ctrl+Shift+C 复制选区，Ctrl+Shift+V 粘贴。`}
          </DialogDescription>
          {shell ? (
            <span className="mono hidden max-w-[28ch] shrink-0 truncate text-[11px] text-ink-3 min-[640px]:block" title={shell}>
              {shell}
            </span>
          ) : null}
          <span className="ml-auto flex shrink-0 items-center gap-2">
            <span
              data-testid="terminal-state"
              className="text-[11px] text-ink-3 max-[639px]:sr-only"
            >
              {status === 'ready' ? '已连接' : status === 'connecting' ? '连接中…' : ''}
            </span>
            <Button
              variant="ghost"
              size="icon-sm"
              className="size-10 shrink-0"
              aria-label="关闭终端"
              onClick={() => onOpenChange(false)}
            >
              <XIcon />
            </Button>
          </span>
        </div>

        {showStatus ? (
          <div
            data-testid="terminal-status"
            role="status"
            className="flex min-h-10 shrink-0 flex-wrap items-center gap-2 border-b bg-muted px-3 py-1.5 text-xs text-ink-2"
          >
            <span className="min-w-0 flex-1 break-words">{statusText}</span>
            <Button variant="outline" size="sm" className="min-h-10" onClick={reconnect}>
              <RotateCwIcon data-icon="inline-start" />
              重新连接
            </Button>
          </div>
        ) : null}

        {status === 'unsupported' ? (
          <div
            data-testid="terminal-unsupported"
            role="alert"
            className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 bg-[var(--terminal-bg)] p-6 text-center text-sm text-[var(--terminal-fg)]"
          >
            <TerminalIcon className="size-8 text-[var(--terminal-bright-black)]" aria-hidden="true" />
            <p className="font-medium">当前浏览器不支持 WebGL 终端渲染</p>
            <p className="max-w-[52ch] text-xs text-[var(--terminal-bright-black)]">
              面板使用严格的内容安全策略（CSP），仅允许 WebGL 渲染器。请使用支持 WebGL2 的浏览器，或开启浏览器的硬件加速后重试。
            </p>
            <Button variant="outline" size="sm" className="min-h-10 bg-transparent" onClick={() => onOpenChange(false)}>
              关闭
            </Button>
          </div>
        ) : (
          <div
            ref={attachContainer}
            data-testid="terminal-container"
            className="min-h-0 flex-1 overflow-hidden bg-[var(--terminal-bg)] p-1"
            onClick={() => termRef.current?.focus()}
          />
        )}
      </DialogContent>
    </Dialog>
  )
}
