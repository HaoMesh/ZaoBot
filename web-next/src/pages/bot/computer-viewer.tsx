/* 云电脑查看器：面板内原生 noVNC 客户端（ADR-069 §3/P1）。
 *
 * 面板不再同源代理 worker 的 noVNC HTML/JS：这里用 @novnc/novnc 的 RFB 直连
 * 面板鉴权的 WebSocket 代理 `/api/computers/{id}/vnc/websockify`。VNC 端口仍只
 * 绑回环；密码由 owner 接口读取后直接交给 RFB，不进入 URL、日志或审计。
 *
 * 全屏固定层覆盖应用壳；连接中/失败/断开都只显示安全文案，可重试。卸载时
 * 主动断开，避免残留 WebSocket。 */

import { useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { useQuery } from '@tanstack/react-query'
import { Loader2Icon, MaximizeIcon, MinimizeIcon, MonitorIcon, PlugZapIcon, RotateCcwIcon, XIcon } from 'lucide-react'
import RFB from '@novnc/novnc/lib/rfb.js'
import { Button } from '@/components/ui/button'
import { ApiError } from '@/lib/api'
import {
  COMPUTERS_QUERY_KEY,
  createComputerApi,
  type Computer,
} from '@/lib/agent/computers'
import { useServices } from '@/lib/services'

const VIEWER_UNAVAILABLE_TEXT = '查看器暂时不可用，请确认云电脑运行正常后重试。'
const VIEWER_CONNECT_FAILED_TEXT = '无法连接云电脑桌面，请重试。'
const VIEWER_SECURITY_FAILED_TEXT = '查看器认证失败，请重试。'
const VIEWER_DISCONNECTED_TEXT = '查看器连接中断，请重试。'

type ConnectionPhase = 'idle' | 'connecting' | 'connected' | 'disconnected' | 'error'

function computerQueryKey(id: string) {
  return [...COMPUTERS_QUERY_KEY, id] as const
}

function passwordQueryKey(id: string) {
  return [...COMPUTERS_QUERY_KEY, id, 'viewer-password'] as const
}

/** 只允许同源 WebSocket；协议跟随页面，HTTPS 下用 wss。 */
function websocketUrl(id: string): string {
  const scheme = window.location.protocol === 'https:' ? 'wss' : 'ws'
  return `${scheme}://${window.location.host}/api/computers/${encodeURIComponent(id)}/vnc/websockify`
}

function viewerStatusText(phase: ConnectionPhase, computer: Computer | undefined): string {
  if (!computer) return '读取中'
  if (computer.status !== 'running') return '未运行'
  switch (phase) {
    case 'connected':
      return '已连接'
    case 'connecting':
      return '连接中'
    case 'disconnected':
      return '已断开'
    case 'error':
      return '连接失败'
    default:
      return '准备连接'
  }
}

function safePasswordError(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.code === 'computer_not_running') {
      return '云电脑当前未运行，请先启动后再打开查看器。'
    }
    if (error.code === 'computer_not_found' || error.status === 404) {
      return '云电脑不存在或已被删除。'
    }
  }
  return VIEWER_UNAVAILABLE_TEXT
}

export function ComputerViewer({ id, onClose }: { id: string; onClose: () => void }) {
  const { api, status } = useServices()
  const containerRef = useRef<HTMLDivElement>(null)
  const screenRef = useRef<HTMLDivElement>(null)
  const rfbRef = useRef<RFB | null>(null)
  const manualDisconnectRef = useRef(false)
  const [phase, setPhase] = useState<ConnectionPhase>('idle')
  const [errorText, setErrorText] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  const [fullscreen, setFullscreen] = useState(false)

  const computerQuery = useQuery({
    queryKey: computerQueryKey(id),
    queryFn: () => createComputerApi(api).get(id),
    enabled: status === 'authed',
    retry: false,
  })
  const computer = computerQuery.data?.item
  const running = computer?.status === 'running'

  const passwordQuery = useQuery({
    queryKey: passwordQueryKey(id),
    queryFn: () => createComputerApi(api).viewerPassword(id),
    enabled: status === 'authed' && running,
    retry: false,
  })
  const password = passwordQuery.data?.password

  /* RFB 生命周期：拿到密码后连接；attempt 变化时重连。 */
  useEffect(() => {
    const target = screenRef.current
    if (!target || !running || !password) return
    let cancelled = false
    manualDisconnectRef.current = false
    setPhase('connecting')
    setErrorText(null)

    let rfb: RFB
    try {
      rfb = new RFB(target, websocketUrl(id), {
        credentials: { password },
        scaleViewport: true,
        resizeSession: true,
        viewOnly: false,
      })
    } catch {
      setPhase('error')
      setErrorText(VIEWER_CONNECT_FAILED_TEXT)
      return
    }
    rfbRef.current = rfb

    const onConnect = () => {
      if (cancelled) return
      setPhase('connected')
      setErrorText(null)
    }
    const onDisconnect = () => {
      if (cancelled) return
      setPhase('disconnected')
      setErrorText(manualDisconnectRef.current ? '查看器已断开。' : VIEWER_DISCONNECTED_TEXT)
    }
    const onSecurityFailure = () => {
      if (cancelled) return
      setPhase('error')
      setErrorText(VIEWER_SECURITY_FAILED_TEXT)
    }
    const onCredentialsRequired = () => {
      if (cancelled) return
      setPhase('error')
      setErrorText(VIEWER_SECURITY_FAILED_TEXT)
    }

    rfb.addEventListener('connect', onConnect)
    rfb.addEventListener('disconnect', onDisconnect)
    rfb.addEventListener('securityfailure', onSecurityFailure)
    rfb.addEventListener('credentialsrequired', onCredentialsRequired)

    return () => {
      cancelled = true
      try {
        rfb.disconnect()
      } catch {
        /* 尚未完成握手时断开可能抛错；卸载路径不再关心。 */
      }
      rfb.removeEventListener('connect', onConnect)
      rfb.removeEventListener('disconnect', onDisconnect)
      rfb.removeEventListener('securityfailure', onSecurityFailure)
      rfb.removeEventListener('credentialsrequired', onCredentialsRequired)
      if (rfbRef.current === rfb) rfbRef.current = null
    }
  }, [id, running, password, attempt])

  /* 全屏状态跟随浏览器；退出全屏时更新按钮。 */
  useEffect(() => {
    const onChange = () => setFullscreen(document.fullscreenElement === containerRef.current)
    document.addEventListener('fullscreenchange', onChange)
    return () => {
      document.removeEventListener('fullscreenchange', onChange)
      if (document.fullscreenElement === containerRef.current) {
        void document.exitFullscreen().catch(() => undefined)
      }
    }
  }, [])

  async function toggleFullscreen() {
    try {
      if (document.fullscreenElement) {
        await document.exitFullscreen()
      } else {
        await containerRef.current?.requestFullscreen()
      }
    } catch {
      /* 浏览器不允许（例如 iframe 或测试环境）：固定层本身已覆盖应用壳。 */
    }
  }

  function disconnectSession() {
    manualDisconnectRef.current = true
    try {
      rfbRef.current?.disconnect()
    } catch {
      /* 已经断开 */
    }
    setPhase('disconnected')
    setErrorText('查看器已断开。')
  }

  function retry() {
    if (computerQuery.isError || !running) {
      void computerQuery.refetch()
      return
    }
    if (passwordQuery.isError || !password) {
      void passwordQuery.refetch()
      return
    }
    setAttempt((value) => value + 1)
  }

  function close() {
    if (document.fullscreenElement) {
      void document.exitFullscreen().catch(() => undefined)
    }
    onClose()
  }

  const pending = computerQuery.isPending || (running && passwordQuery.isPending)
  const loadError = computerQuery.isError
    ? safePasswordError(computerQuery.error)
    : passwordQuery.isError
      ? safePasswordError(passwordQuery.error)
      : null
  const notRunning = Boolean(computer) && !running && !computerQuery.isPending
  const failed = Boolean(loadError) || phase === 'error' || phase === 'disconnected' || notRunning
  const connecting = !failed && (pending || phase === 'idle' || phase === 'connecting')
  const title = computer?.name ?? '云电脑'
  const connectionLabel = viewerStatusText(phase, computer)

  const failureMessage = loadError
    ?? (notRunning ? '云电脑当前未运行，请先启动后再打开查看器。' : errorText ?? VIEWER_CONNECT_FAILED_TEXT)
  const showFailure = failed && !pending
  const showConnecting = connecting

  /* 覆盖层挂到 document.body：祖先页面的 .zaobot-enter 动画带 transform，
   * position: fixed 的包含块会退化成那个祖先（实测只有 772×331），侧栏会露出来。
   * portal 脱离变换包含块后，inset-0 才真正覆盖整个视口；卸载时 React 一并清理。 */
  return createPortal(
    <div
      ref={containerRef}
      role="dialog"
      aria-modal="true"
      aria-label={`云电脑 ${title} 的查看器`}
      data-testid="computer-viewer"
      className="fixed inset-0 z-50 flex min-h-0 min-w-0 flex-col bg-black text-white"
    >
      <header className="flex min-w-0 flex-wrap items-center gap-2 border-b border-white/10 bg-black/85 px-3 py-2">
        <MonitorIcon className="size-4 shrink-0 text-white/70" aria-hidden="true" />
        <span className="min-w-0 truncate text-sm font-medium">{title}</span>
        <span
          data-testid="computer-viewer-status"
          className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-white/15 px-2 py-0.5 text-xs text-white/80"
        >
          <span
            className={
              phase === 'connected'
                ? 'size-1.5 rounded-full bg-emerald-400'
                : phase === 'error' || notRunning
                  ? 'size-1.5 rounded-full bg-red-400'
                  : 'size-1.5 rounded-full bg-amber-300'
            }
            aria-hidden="true"
          />
          {connectionLabel}
        </span>
        <div className="ml-auto flex min-w-0 shrink-0 flex-wrap items-center gap-1">
          <Button
            variant="ghost"
            size="sm"
            className="text-white hover:bg-white/10 hover:text-white"
            aria-label={fullscreen ? '退出全屏' : '全屏'}
            onClick={() => void toggleFullscreen()}
          >
            {fullscreen
              ? <MinimizeIcon data-icon="inline-start" />
              : <MaximizeIcon data-icon="inline-start" />}
            {fullscreen ? '退出全屏' : '全屏'}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            className="text-white hover:bg-white/10 hover:text-white"
            disabled={phase !== 'connected' && phase !== 'connecting'}
            aria-label="断开查看器"
            onClick={disconnectSession}
          >
            <PlugZapIcon data-icon="inline-start" />
            断开
          </Button>
          <Button
            variant="ghost"
            size="sm"
            className="text-white hover:bg-white/10 hover:text-white"
            aria-label="关闭查看器"
            onClick={close}
          >
            <XIcon data-icon="inline-start" />
            关闭
          </Button>
        </div>
      </header>

      <div className="relative min-h-0 min-w-0 flex-1 overflow-hidden">
        <div
          ref={screenRef}
          data-testid="computer-viewer-screen"
          aria-label="云电脑桌面画面"
          className="h-full w-full overflow-hidden [&_canvas]:block [&_canvas]:max-h-full [&_canvas]:max-w-full"
        />

        {showConnecting ? (
          <div className="absolute inset-0 flex items-center justify-center bg-black/70 p-4">
            <p role="status" className="flex items-center gap-2 text-sm text-white/85">
              <Loader2Icon className="size-4 animate-spin" aria-hidden="true" />
              {passwordQuery.isPending || computerQuery.isPending ? '正在读取云电脑…' : '正在连接桌面…'}
            </p>
          </div>
        ) : null}

        {showFailure ? (
          <div className="absolute inset-0 flex items-center justify-center bg-black/75 p-4">
            <div
              role="alert"
              className="flex w-full max-w-sm min-w-0 flex-col gap-3 rounded-xl border border-white/15 bg-black/60 p-4"
            >
              <p className="flex items-start gap-2 text-sm leading-relaxed text-white/85">
                <MonitorIcon className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
                <span className="min-w-0 break-words">{failureMessage}</span>
              </p>
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <Button variant="secondary" size="sm" aria-label="重试连接" onClick={retry}>
                  <RotateCcwIcon data-icon="inline-start" />
                  重试
                </Button>
                <Button
                  variant="ghost"
                  size="sm"
                  className="text-white hover:bg-white/10 hover:text-white"
                  aria-label="关闭查看器并返回"
                  onClick={close}
                >
                  关闭
                </Button>
              </div>
            </div>
          </div>
        ) : null}
      </div>
    </div>,
    document.body,
  )
}
