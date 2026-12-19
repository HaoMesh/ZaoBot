/* 文件工作区容器：Winc 风格的「文件树 + 标签页 + 编辑/预览 + 状态栏」。
 *
 * - 标签页状态在 workspace 里；每个标签页的编辑器实例保持挂载，切换标签不会丢草稿。
 * - 文件树从打开文件的目录（或页面当前目录）开始，目录懒加载，不递归全盘。
 * - 打开文件只改工作区状态；页面 URL 的 ?path= 仍由文件页自己管理。
 * - 关闭标签页 / 关闭工作区前，有未保存修改都会确认；预览是 editor.tsx 的只读分栏。
 * - 「保存全部」通过 editor 注册的轻量保存注册表依次调用每个 dirty 且可写
 *   标签的既有保存函数（Ctrl/Cmd+Alt+S），再汇总成功/冲突/只读/失败；
 *   不复制保存逻辑，也不静默吞掉冲突。
 * - 全部交互都是现有 /api/files/* + 现有编辑器行为，没有新增后端。 */

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type React from 'react'
import {
  FolderTreeIcon,
  Maximize2Icon,
  Minimize2Icon,
  PinIcon,
  SaveAllIcon,
  XIcon,
} from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
} from '@/components/ui/dialog'
import { useConfirm } from '@/components/confirm-dialog'
import { cn } from '@/lib/utils'
import { toast } from '@/lib/toast'
import { basename, parentPath, type AccessLevel } from '@/lib/files'
import type { Playbook } from '@/lib/automation'
import { FileEditorPane, type EditorSaveHandle } from './editor'
import { FileTypeIcon } from './file-icon'
import { FileTree } from './tree'

const WORKSPACE_SESSION_KEY = 'zaobot.files.workspace.session.v1'

/* ---------- 可拖动 / 可缩放窗口 ---------- */

interface WindowRect {
  left: number
  top: number
  width: number
  height: number
}

type ResizeEdge = 'n' | 's' | 'e' | 'w' | 'ne' | 'nw' | 'se' | 'sw'

/* 标题栏拖动时从这些元素上按下不启动拖动：按钮、输入框、链接与显式标记。 */
const DRAG_EXCLUDE =
  'button, a, input, textarea, select, label, [role="button"], [contenteditable="true"], [data-no-drag]'

const RESIZE_HANDLES: Array<{ edge: ResizeEdge; outer: string; inner: string }> = [
  { edge: 'n', outer: 'inset-x-2 top-0 h-2 cursor-ns-resize items-start', inner: 'h-0.5 w-full' },
  { edge: 's', outer: 'inset-x-2 bottom-0 h-2 cursor-ns-resize items-end', inner: 'h-0.5 w-full' },
  { edge: 'w', outer: 'inset-y-2 left-0 w-2 cursor-ew-resize justify-start', inner: 'h-full w-0.5' },
  { edge: 'e', outer: 'inset-y-2 right-0 w-2 cursor-ew-resize justify-end', inner: 'h-full w-0.5' },
  { edge: 'nw', outer: 'left-0 top-0 size-3 cursor-nwse-resize items-center justify-center', inner: 'size-1.5 rounded-full' },
  { edge: 'ne', outer: 'right-0 top-0 size-3 cursor-nesw-resize items-center justify-center', inner: 'size-1.5 rounded-full' },
  { edge: 'se', outer: 'right-0 bottom-0 size-3 cursor-nwse-resize items-center justify-center', inner: 'size-1.5 rounded-full' },
  { edge: 'sw', outer: 'left-0 bottom-0 size-3 cursor-nesw-resize items-center justify-center', inner: 'size-1.5 rounded-full' },
]

function viewportSize(): { width: number; height: number } {
  return {
    width: typeof window === 'undefined' ? 1024 : window.innerWidth || 1024,
    height: typeof window === 'undefined' ? 768 : window.innerHeight || 768,
  }
}

/** 桌面居中 min(1120, vw-48) × min(800, vh-48)；窄屏( < 960 )留 8px 边。 */
function defaultWindowRect(): WindowRect {
  const { width: vw, height: vh } = viewportSize()
  if (vw < 960) {
    return { left: 8, top: 8, width: Math.max(0, vw - 16), height: Math.max(0, vh - 16) }
  }
  const width = Math.min(1120, vw - 48)
  const height = Math.min(800, vh - 48)
  return {
    left: Math.round((vw - width) / 2),
    top: Math.round((vh - height) / 2),
    width,
    height,
  }
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), max)
}

/** 拖动只改位置：视口内至少保留 80px 标题栏（横向 && 纵向）。 */
function moveWindowRect(start: WindowRect, dx: number, dy: number): WindowRect {
  const { width: vw, height: vh } = viewportSize()
  const minLeft = Math.min(0, 80 - start.width)
  const maxLeft = Math.max(minLeft, vw - 80)
  return {
    ...start,
    left: clamp(start.left + dx, minLeft, maxLeft),
    top: clamp(start.top + dy, 0, Math.max(0, vh - 80)),
  }
}

/** 按边/角缩放：最小 720×420（窄屏 320×400），最大不超过视口。 */
function resizeWindowRect(edge: ResizeEdge, start: WindowRect, dx: number, dy: number): WindowRect {
  const { width: vw, height: vh } = viewportSize()
  const narrow = vw < 960
  const minWidth = narrow ? 320 : 720
  const minHeight = narrow ? 400 : 420
  const right = start.left + start.width
  const bottom = start.top + start.height
  let { left, top, width, height } = start
  if (edge.includes('e')) width = clamp(start.width + dx, minWidth, vw - start.left)
  if (edge.includes('s')) height = clamp(start.height + dy, minHeight, vh - start.top)
  if (edge.includes('w')) {
    width = clamp(start.width - dx, minWidth, right)
    left = right - width
  }
  if (edge.includes('n')) {
    height = clamp(start.height - dy, minHeight, bottom)
    top = bottom - height
  }
  return { left, top, width, height }
}


interface WorkspaceSession {
  rootPath: string
  tabs: string[]
  activePath: string | null
  pinned: string[]
}

function readJson<T>(key: string): T | null {
  try {
    const raw = window.localStorage.getItem(key)
    return raw ? (JSON.parse(raw) as T) : null
  } catch {
    return null
  }
}

function writeJson(key: string, value: unknown): void {
  try {
    window.localStorage.setItem(key, JSON.stringify(value))
  } catch {
    /* 隐私模式/配额：会话只在本次打开期间保留 */
  }
}

function loadSession(rootPath: string): WorkspaceSession | null {
  const value = readJson<WorkspaceSession>(WORKSPACE_SESSION_KEY)
  if (!value || value.rootPath !== rootPath || !Array.isArray(value.tabs)) return null
  const tabs = value.tabs.filter((path) => typeof path === 'string' && path.startsWith('/'))
  if (!tabs.length) return null
  return {
    rootPath,
    tabs,
    activePath:
      typeof value.activePath === 'string' && tabs.includes(value.activePath)
        ? value.activePath
        : tabs[0],
    pinned: Array.isArray(value.pinned)
      ? value.pinned.filter((path) => typeof path === 'string' && tabs.includes(path))
      : [],
  }
}

export interface FileWorkspaceProps {
  open: boolean
  /** 从文件页打开的文件；标签页切换时由本组件回写。 */
  initialPath: string | null
  /** 文件页当前目录：没有初始文件时的树根。 */
  pagePath: string
  onOpenChange: (open: boolean) => void
  onActivePathChange: (path: string | null) => void
  onAccessChange: (access: AccessLevel | null) => void
  onSaved: () => void
  nginxPlaybook: Playbook | null
  onPreviewNginx: () => void
}

export function FileWorkspace({
  open,
  initialPath,
  pagePath,
  onOpenChange,
  onActivePathChange,
  onAccessChange,
  onSaved,
  nginxPlaybook,
  onPreviewNginx,
}: FileWorkspaceProps) {
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [tabs, setTabs] = useState<string[]>([])
  const [activePath, setActivePath] = useState<string | null>(null)
  const [dirty, setDirty] = useState<Record<string, boolean>>({})
  const [saving, setSaving] = useState<Record<string, boolean>>({})
  const [access, setAccess] = useState<Record<string, AccessLevel | null>>({})
  const [saveAllBusy, setSaveAllBusy] = useState(false)
  /* 窗口位置/尺寸只在组件内保留：关闭再打开回到默认居中。 */
  const [windowRect, setWindowRect] = useState<WindowRect>(() => defaultWindowRect())
  const [fullscreen, setFullscreen] = useState(false)
  const windowRectRef = useRef(windowRect)
  windowRectRef.current = windowRect
  const fullscreenRef = useRef(fullscreen)
  fullscreenRef.current = fullscreen
  const pointerSession = useRef<{ cleanup: () => void } | null>(null)
  const [rootPath, setRootPath] = useState(pagePath)
  const [treeOpen, setTreeOpen] = useState(false)
  const [pinned, setPinned] = useState<string[]>([])
  const dragIndex = useRef<number | null>(null)
  const [revealLines, setRevealLines] = useState<Record<string, number>>({})
  const wasOpen = useRef(false)
  const lastInitial = useRef<string | null>(null)
  const tabsRef = useRef(tabs)
  tabsRef.current = tabs
  const dirtyRef = useRef(dirty)
  dirtyRef.current = dirty
  const accessRef = useRef(access)
  accessRef.current = access
  /** path → 该标签 editor 注册的保存函数；保存全部只走这一份逻辑。 */
  const saveHandles = useRef(new Map<string, EditorSaveHandle>())
  const saveAllBusyRef = useRef(false)
  const notifyActive = useRef(false)
  const tabRefs = useRef(new Map<string, HTMLButtonElement>())

  /* ---------- 窗口拖动 / 缩放 / 网页全屏 ---------- */

  const endPointerSession = useCallback(() => {
    pointerSession.current?.cleanup()
    pointerSession.current = null
  }, [])

  /* 指针会话用 window 监听完成，不依赖 React 合成事件；卸载/关闭时统一清理。 */
  const beginPointerSession = useCallback(
    (event: React.PointerEvent<HTMLElement>, kind: 'move' | 'resize', edge?: ResizeEdge) => {
      if (event.button !== 0 || fullscreenRef.current) return
      const target = event.target as HTMLElement | null
      if (kind === 'move' && target?.closest(DRAG_EXCLUDE)) return
      if (kind === 'resize') event.preventDefault()
      endPointerSession()
      const start = windowRectRef.current
      const startX = event.clientX
      const startY = event.clientY
      const onMove = (moveEvent: PointerEvent) => {
        const dx = moveEvent.clientX - startX
        const dy = moveEvent.clientY - startY
        setWindowRect(
          kind === 'move' ? moveWindowRect(start, dx, dy) : resizeWindowRect(edge!, start, dx, dy),
        )
      }
      function cleanup() {
        window.removeEventListener('pointermove', onMove)
        window.removeEventListener('pointerup', finish)
        window.removeEventListener('pointercancel', finish)
      }
      function finish() {
        cleanup()
        if (pointerSession.current?.cleanup === cleanup) pointerSession.current = null
      }      window.addEventListener('pointermove', onMove)
      window.addEventListener('pointerup', finish)
      window.addEventListener('pointercancel', finish)
      pointerSession.current = { cleanup }
    },
    [endPointerSession],
  )

  /* 打开时回到默认居中；关闭时停掉可能残留的拖动/缩放监听。 */
  useEffect(() => {
    if (open) {
      setWindowRect(defaultWindowRect())
      setFullscreen(false)
    } else {
      endPointerSession()
    }
  }, [endPointerSession, open])

  useEffect(() => endPointerSession, [endPointerSession])

  const toggleFullscreen = useCallback(() => {
    setFullscreen((value) => !value)
  }, [])

  const onTitleBarDoubleClick = useCallback(
    (event: React.MouseEvent<HTMLDivElement>) => {
      const target = event.target as HTMLElement | null
      if (target?.closest(DRAG_EXCLUDE)) return
      toggleFullscreen()
    },
    [toggleFullscreen],
  )

  const focusTab = useCallback((path: string) => {
    setActivePath(path)
    tabRefs.current.get(path)?.focus()
  }, [])

  const onTabKeyDown = useCallback((event: React.KeyboardEvent<HTMLButtonElement>, index: number) => {
    const keys = ['ArrowLeft', 'ArrowRight', 'Home', 'End']
    if (!keys.includes(event.key)) return
    event.preventDefault()
    const last = tabs.length - 1
    let next = index
    if (event.key === 'ArrowLeft') next = index <= 0 ? last : index - 1
    else if (event.key === 'ArrowRight') next = index >= last ? 0 : index + 1
    else if (event.key === 'Home') next = 0
    else next = last
    if (next >= 0) focusTab(tabs[next])
  }, [focusTab, tabs])

  /* 打开时从初始文件建立第一个标签页；已打开时只把外部请求的新文件追加成标签。
   * 只响应 initialPath 本身的变化：关闭最后一个标签后父组件短暂回写旧 initialPath，
   * 不能把它当成一次新的打开请求。关闭时清空标签，重开不会闪现上一轮的内容。 */
  useEffect(() => {
    if (!open) {
      if (wasOpen.current) {
        setTabs([])
        setActivePath(null)
        setDirty({})
        setSaving({})
        setAccess({})
        setTreeOpen(false)
        setPinned([])
      }
      wasOpen.current = false
      lastInitial.current = null
      notifyActive.current = false
      return
    }
    if (!wasOpen.current) {
      wasOpen.current = true
      lastInitial.current = initialPath
      const sessionRoot = initialPath ? parentPath(initialPath) ?? '/' : pagePath
      const session = loadSession(sessionRoot)
      const restoredTabs = session?.tabs ?? []
      const nextTabs = initialPath
        ? [initialPath, ...restoredTabs.filter((path) => path !== initialPath)]
        : restoredTabs
      setTabs(nextTabs)
      setActivePath(initialPath ?? session?.activePath ?? null)
      setPinned(session?.pinned ?? [])
      setDirty({})
      setSaving({})
      setAccess({})
      setRootPath(session?.rootPath ?? sessionRoot)
      setTreeOpen(false)
      return
    }
    if (initialPath !== lastInitial.current) {
      lastInitial.current = initialPath
      if (initialPath && !tabsRef.current.includes(initialPath)) {
        setTabs((current) => (current.includes(initialPath) ? current : [...current, initialPath]))
        setActivePath(initialPath)
      }
    }
  }, [initialPath, open, pagePath])

  useEffect(() => {
    if (!open) return
    /* 打开后的第一帧 activePath 还是上一轮的 null；跳过它，避免把父组件的
     * editorPath 短暂改回 null。 */
    if (!notifyActive.current) {
      notifyActive.current = true
      return
    }
    onActivePathChange(activePath)
  }, [activePath, onActivePathChange, open])

  useEffect(() => {
    if (open) onAccessChange(activePath ? access[activePath] ?? null : null)
  }, [access, activePath, onAccessChange, open])

  const handleDirtyChange = useCallback((path: string, value: boolean) => {
    setDirty((current) => (current[path] === value ? current : { ...current, [path]: value }))
  }, [])

  const handleAccessChange = useCallback((path: string, value: AccessLevel | null) => {
    setAccess((current) => (current[path] === value ? current : { ...current, [path]: value }))
  }, [])

  const handleSavingChange = useCallback((path: string, value: boolean) => {
    setSaving((current) => (current[path] === value ? current : { ...current, [path]: value }))
  }, [])

  /* 每个 editor 注册/注销自己的保存函数；workspace 不持有保存实现。 */
  const registerSave = useCallback((path: string, handle: EditorSaveHandle | null) => {
    if (handle) saveHandles.current.set(path, handle)
    else saveHandles.current.delete(path)
  }, [])

  const saveAll = useCallback(async () => {
    if (saveAllBusyRef.current) return
    const unsaved = tabsRef.current.filter((path) => dirtyRef.current[path])
    if (!unsaved.length) return
    saveAllBusyRef.current = true
    setSaveAllBusy(true)
    let saved = 0
    const readonly: string[] = []
    const conflicts: string[] = []
    const failures: string[] = []
    try {
      /* 依次保存：同一时刻只发一个写请求，避免宿主配置/权限问题叠加。 */
      for (const path of unsaved) {
        const handle = saveHandles.current.get(path)
        if (!handle) {
          failures.push(`${basename(path)}（编辑器未就绪）`)
          continue
        }
        if (accessRef.current[path] === 'readonly') {
          readonly.push(basename(path))
          continue
        }
        const outcome = await handle({ silent: true })
        switch (outcome.status) {
          case 'saved':
            saved += 1
            break
          case 'conflict':
            conflicts.push(basename(path))
            break
          case 'readonly':
            readonly.push(basename(path))
            break
          case 'error':
            failures.push(`${basename(path)}（${outcome.message}）`)
            break
          case 'busy':
            failures.push(`${basename(path)}（正在保存）`)
            break
          default:
            /* clean/unavailable：dirty 状态已过期，没有需要提示的失败。 */
            break
        }
      }
    } finally {
      saveAllBusyRef.current = false
      setSaveAllBusy(false)
    }
    const parts: string[] = []
    if (saved) parts.push(`已保存 ${saved} 个文件`)
    if (conflicts.length) parts.push(`${conflicts.length} 个冲突：${conflicts.join('、')}`)
    if (readonly.length) parts.push(`${readonly.length} 个只读：${readonly.join('、')}`)
    if (failures.length) parts.push(`${failures.length} 个失败：${failures.join('、')}`)
    if (!parts.length) return
    if (conflicts.length || readonly.length || failures.length) {
      toast.error('保存全部：' + parts.join('；'))
    } else {
      toast.success(parts.join('；'))
    }
  }, [])

  /* Ctrl/Cmd+Alt+S 保存全部；单文件 Ctrl/Cmd+S 仍由活动 editor 处理。 */
  useEffect(() => {
    if (!open) return undefined
    const handler = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.altKey && event.key.toLowerCase() === 's') {
        event.preventDefault()
        void saveAll()
      }
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [open, saveAll])

  const openFile = useCallback((path: string, line?: number) => {
    setTabs((current) => (current.includes(path) ? current : [...current, path]))
    setActivePath(path)
    if (line && line > 0) setRevealLines((current) => ({ ...current, [path]: line }))
    setTreeOpen(false)
  }, [])

  /* 关掉一个编辑器后清掉它按路径保存的 dirty/access/saving 状态。 */
  const forgetPathState = useCallback((path: string) => {
    setDirty((current) => {
      if (!(path in current)) return current
      const copy = { ...current }
      delete copy[path]
      return copy
    })
    setAccess((current) => {
      if (!(path in current)) return current
      const copy = { ...current }
      delete copy[path]
      return copy
    })
    setSaving((current) => {
      if (!(path in current)) return current
      const copy = { ...current }
      delete copy[path]
      return copy
    })
  }, [])

  /* 会话恢复：打开期间持久化标签、活动标签与固定标签。 */
  useEffect(() => {
    if (!open || !tabs.length) return
    writeJson(WORKSPACE_SESSION_KEY, {
      rootPath,
      tabs,
      activePath,
      pinned,
    } satisfies WorkspaceSession)
  }, [activePath, open, pinned, rootPath, tabs])

  const togglePin = useCallback((path: string) => {
    setPinned((current) =>
      current.includes(path) ? current.filter((item) => item !== path) : [...current, path],
    )
  }, [])

  const reorderTabs = useCallback((from: number, to: number) => {
    if (from === to) return
    setTabs((current) => {
      if (from < 0 || to < 0 || from >= current.length || to >= current.length) return current
      const next = [...current]
      const [moved] = next.splice(from, 1)
      next.splice(to, 0, moved)
      return next
    })
  }, [])

  const closeTab = useCallback(async (path: string) => {
    if (saving[path]) return
    if (dirty[path]) {
      const approved = await confirm({
        title: '放弃未保存的修改？',
        body: `${basename(path)} 的改动会丢失。`,
        confirmLabel: '放弃修改',
        cancelLabel: '继续编辑',
        tone: 'danger',
      })
      if (!approved) return
    }
    const index = tabs.indexOf(path)
    if (index < 0) return
    const next = tabs.filter((item) => item !== path)
    setTabs(next)
    if (activePath === path) {
      setActivePath(next[Math.min(index, next.length - 1)] ?? null)
    }
    forgetPathState(path)
  }, [activePath, confirm, dirty, forgetPathState, saving, tabs])

  const requestCloseWorkspace = useCallback(async () => {
    if (tabs.some((path) => saving[path])) return
    const unsaved = tabs.filter((path) => dirty[path])
    if (unsaved.length) {
      const approved = await confirm({
        title: '关闭文件工作区？',
        body: `还有 ${unsaved.length} 个文件未保存，关闭后这些修改会丢失。`,
        confirmLabel: '关闭工作区',
        cancelLabel: '继续编辑',
        tone: 'danger',
      })
      if (!approved) return
    }
    onOpenChange(false)
  }, [confirm, dirty, onOpenChange, saving, tabs])

  const dirtyCount = useMemo(() => tabs.filter((path) => dirty[path]).length, [dirty, tabs])
  const anySaving = useMemo(() => tabs.some((path) => saving[path]), [saving, tabs])

  return (
    <>
      <Dialog
        open={open}
        onOpenChange={(value) => {
          if (!value) void requestCloseWorkspace()
        }}
      >
        <DialogContent
          data-testid="workspace-window"
          showCloseButton={false}
          style={
            fullscreen
              ? { left: 0, top: 0, width: '100vw', height: '100dvh', borderRadius: 0 }
              : {
                  left: windowRect.left,
                  top: windowRect.top,
                  width: windowRect.width,
                  height: windowRect.height,
                }
          }
          onEscapeKeyDown={(event) => {
            event.preventDefault()
            void requestCloseWorkspace()
          }}
          onInteractOutside={(event) => event.preventDefault()}
          className={
            /* 大面积模态工作区：位置/尺寸由 inline style 决定（CSP 允许 CSSOM），
             * 保留边框、圆角与阴影；去掉 DialogContent 默认的居中与宽度上限。 */
            'fixed left-0 top-0 flex translate-x-0 translate-y-0 max-h-none max-w-none flex-col gap-0 overflow-hidden rounded-xl border border-border bg-popover p-0 shadow-[var(--shadow-overlay)] sm:max-w-none'
          }
        >
          <div
            data-testid="workspace-titlebar"
            className="flex h-10 shrink-0 cursor-grab touch-none select-none items-center gap-2 border-b bg-card px-2 active:cursor-grabbing"
            onPointerDown={(event) => beginPointerSession(event, 'move')}
            onDoubleClick={onTitleBarDoubleClick}
          >
            <Button
              variant="ghost"
              size="icon-sm"
              className="min-[960px]:hidden max-[959px]:size-10"
              aria-label={treeOpen ? '收起文件树' : '打开文件树'}
              aria-expanded={treeOpen}
              onClick={() => setTreeOpen((value) => !value)}
            >
              <FolderTreeIcon />
            </Button>
            <FolderTreeIcon className="hidden size-4 text-ink-3 min-[960px]:block" aria-hidden="true" />
            <DialogTitle className="shrink-0 text-xs font-semibold">文件工作区</DialogTitle>
            <DialogDescription className="sr-only">
              左侧文件树，中央编辑区与只读预览，底部状态栏
            </DialogDescription>
            <span className="mono min-w-0 flex-1 truncate text-[11px] text-ink-3" title={activePath ?? rootPath}>
              {activePath ?? rootPath}
            </span>
            {dirtyCount ? <Badge variant="warn">{dirtyCount} 个未保存</Badge> : null}
            <Button
              variant="outline"
              size="sm"
              className="shrink-0"
              aria-label="保存全部"
              title="依次保存所有已修改且可写的标签（Ctrl/Cmd+Alt+S）"
              disabled={dirtyCount === 0 || saveAllBusy}
              onClick={() => void saveAll()}
            >
              <SaveAllIcon data-icon="inline-start" />
              <span className="max-[959px]:hidden">保存全部</span>
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              className="shrink-0"
              aria-label={fullscreen ? '退出全屏' : '网页全屏'}
              title={fullscreen ? '退出网页全屏' : '网页全屏（双击标题栏切换）'}
              onClick={toggleFullscreen}
            >
              {fullscreen ? <Minimize2Icon /> : <Maximize2Icon />}
            </Button>
            <Button
              variant="outline"
              size="sm"
              className="shrink-0"
              disabled={anySaving}
              onClick={() => void requestCloseWorkspace()}
            >
              <XIcon data-icon="inline-start" />
              关闭工作区
            </Button>
          </div>

          <div className="relative flex min-h-0 flex-1 overflow-hidden">
            {treeOpen ? (
              <button
                type="button"
                aria-label="收起文件树"
                className="absolute inset-0 z-10 bg-black/20 min-[960px]:hidden"
                onClick={() => setTreeOpen(false)}
              />
            ) : null}
            <aside
              className={cn(
                'min-h-0 w-[248px] shrink-0 border-r bg-card',
                'max-[959px]:absolute max-[959px]:inset-y-0 max-[959px]:left-0 max-[959px]:z-20 max-[959px]:w-[280px] max-[959px]:shadow-xl',
                treeOpen ? 'flex flex-col' : 'max-[959px]:hidden min-[960px]:flex min-[960px]:flex-col',
              )}
              aria-label="文件树侧栏"
            >
              <FileTree rootPath={rootPath} activePath={activePath} onOpenFile={openFile} />
            </aside>

            <main className="flex min-h-0 min-w-0 flex-1 flex-col">
              <div className="flex h-9 shrink-0 items-stretch border-b bg-muted/30">
                <div role="tablist" aria-label="打开的文件" className="flex min-w-0 flex-1 overflow-x-auto">
                  {tabs.map((path, index) => {
                    const name = basename(path)
                    const active = path === activePath
                    const unsaved = Boolean(dirty[path])
                    return (
                      <div
                        key={path}
                        role="presentation"
                        draggable
                        onDragStart={() => { dragIndex.current = index }}
                        onDragOver={(event) => event.preventDefault()}
                        onDrop={() => {
                          if (dragIndex.current != null) reorderTabs(dragIndex.current, index)
                          dragIndex.current = null
                        }}
                        onDragEnd={() => { dragIndex.current = null }}
                        className={cn(
                          'relative flex h-full min-w-0 shrink-0 items-center border-r',
                          active ? 'bg-background' : 'bg-muted/40 hover:bg-muted/60',
                        )}
                      >
                        <button
                          type="button"
                          role="tab"
                          aria-selected={active}
                          tabIndex={active ? 0 : -1}
                          aria-label={name + (unsaved ? '，未保存' : '')}
                          title={path}
                          ref={(element) => {
                            if (element) tabRefs.current.set(path, element)
                            else tabRefs.current.delete(path)
                          }}
                          className={cn(
                            'flex h-full min-w-0 max-w-[220px] items-center gap-1.5 pl-3 text-xs',
                            active ? 'text-ink' : 'text-ink-3',
                          )}
                          onClick={() => {
                            setActivePath(path)
                          }}
                          onKeyDown={(event) => onTabKeyDown(event, index)}
                        >
                          <FileTypeIcon name={name} className="size-3.5" />
                          <span className="mono min-w-0 truncate">{name}</span>
                          {unsaved ? (
                            <span
                              data-testid="dirty-dot"
                              title="未保存"
                              aria-hidden="true"
                              className="size-1.5 shrink-0 rounded-full bg-warn"
                            />
                          ) : null}
                        </button>
                        <button
                          type="button"
                          aria-label={pinned.includes(path) ? '取消固定 ' + name : '固定标签 ' + name}
                          title={pinned.includes(path) ? '取消固定' : '固定标签'}
                          className="flex size-5 shrink-0 items-center justify-center rounded text-ink-3 hover:bg-muted hover:text-ink max-[959px]:size-7"
                          onClick={() => togglePin(path)}
                        >
                          <PinIcon className={'size-3 ' + (pinned.includes(path) ? 'fill-current text-primary' : '')} />
                        </button>
                        <button
                          type="button"
                          aria-label={'关闭标签页 ' + name}
                          className="mr-1 flex size-5 shrink-0 items-center justify-center rounded text-ink-3 hover:bg-muted hover:text-ink max-[959px]:size-7 disabled:pointer-events-none disabled:opacity-40"
                          disabled={Boolean(saving[path]) || pinned.includes(path)}
                          title={pinned.includes(path) ? '已固定，先取消固定再关闭' : undefined}
                          onClick={() => void closeTab(path)}
                        >
                          <XIcon className="size-3" />
                        </button>
                        {active ? (
                          <span className="absolute inset-x-0 bottom-0 h-0.5 bg-primary" aria-hidden="true" />
                        ) : null}
                      </div>
                    )
                  })}
                </div>
              </div>

              {tabs.length === 0 ? (
                <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 p-6 text-center text-sm text-ink-3">
                  <FolderTreeIcon className="size-8" aria-hidden="true" />
                  <p>从左侧文件树选择文件开始编辑</p>
                  <p className="mono max-w-full truncate text-xs" title={rootPath}>{rootPath}</p>
                  <Button
                    variant="outline"
                    size="sm"
                    className="min-[960px]:hidden"
                    onClick={() => setTreeOpen(true)}
                  >
                    打开文件树
                  </Button>
                </div>
              ) : (
                <div data-testid="workspace-panes" className="flex min-h-0 flex-1 flex-col">
                  <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
                    {tabs.map((path) => (
                      <FileEditorPane
                        key={path}
                        path={path}
                        active={path === activePath}
                        onDirtyChange={handleDirtyChange}
                        onAccessChange={handleAccessChange}
                        onSavingChange={handleSavingChange}
                        onSaved={onSaved}
                        onRequestClose={(target) => void closeTab(target)}
                        nginxPlaybook={nginxPlaybook}
                        onPreviewNginx={onPreviewNginx}
                        revealLine={revealLines[path] ?? null}
                        registerSave={registerSave}
                      />
                    ))}
                  </div>
                </div>
              )}
            </main>
          </div>
          {/* 八向缩放 handle：绝对定位 + cursor，宽度/位置全靠 CSS；窄屏隐藏。 */}
          {fullscreen
            ? null
            : RESIZE_HANDLES.map(({ edge, outer, inner }) => (
                <div
                  key={edge}
                  data-resize={edge}
                  aria-hidden="true"
                  className={cn(
                    'group absolute z-30 flex touch-none bg-transparent max-[959px]:hidden',
                    outer,
                  )}
                  onPointerDown={(event) => beginPointerSession(event, 'resize', edge)}
                >
                  <span
                    className={cn(
                      'pointer-events-none bg-transparent transition-colors group-hover:bg-primary',
                      inner,
                    )}
                  />
                </div>
              ))}
        </DialogContent>
      </Dialog>
      {confirmDialog}
    </>
  )
}
