/* 文件工作区的单个编辑标签页（原全屏 FileEditor 的行为保持不变）。
 *
 * - 编辑内核为 CodeMirror 6，挂在 `<div data-testid="editor-codemirror">` 的
 *   ShadowRoot 内；style-mod 因此使用构造样式表，不需要放开 Strict CSP。
 * - 行号、折叠、括号匹配、多光标、撤销、自动缩进/括号由 CM6 提供；查找/替换、
 *   跳行、设置、保存、冲突、预览、历史版本仍由本文件与 workspace 管理。
 * - 内容进编辑器前把 CRLF 统一成 LF；保存时按原文件 eol 还原（CRLF 保持 CRLF，
 *   LF 保持 LF）。混合换行保存为 LF，状态栏标「混合」。
 * - 保存带 expect(rev,mtime,size)。409 的 current 原样展示：
 *   「载入新内容」用它替换编辑器；「仍然覆盖」二次确认后用 current 作新 expect
 *   再写一次（服务端拒绝已有文件不带 expect，不能真的把 expect 去掉）。
 * - 二进制 / 非 UTF-8 / >2 MB 不是错误弹窗，而是只读说明；不显示乱码。
 * - PNG/JPEG/GIF/WebP/SVG 不进文本读取：用同源下载地址直接做只读 <img> 预览；
 *   浏览器不能解码时（当前下载接口对 SVG 返回 application/octet-stream）只显示
 *   文字说明，不伪造。PDF/Office 不做预览。
 * - access=host_config 常驻 Banner；只有 GET /playbooks 里真的存在 nginx_test
 *   时才渲染「去预演」按钮。
 * - 右侧预览是只读的；Markdown 文件默认展开预览，代码文件默认收起（可手动开）。
 *
 * 标签页由 workspace.tsx 管理：本组件只渲染一个文件，隐藏的标签页保持挂载，
 * 因此切换标签不会丢草稿；只有 active 的标签页响应 Ctrl/Cmd+S。
 *
 * 本批增强（全部在前端，不改 CSP/后端）：
 * - 编辑区内查找/替换条（editor-find.tsx）：Ctrl/Cmd+F 打开，Enter/Shift+Enter
 *   在匹配间移动；替换/全部替换走 CM6 事务，保留撤销历史。
 * - Ctrl/Cmd+G 跳到行；非法行号就地提示。
 * - 设置菜单（editor-settings.ts）：自动换行/字号/行号，持久化到 localStorage。
 * - 「保存全部」由 workspace 通过 registerSave 注册表调用本组件的保存函数；
 *   不再复制一份保存逻辑。单文件 Ctrl+S 仍然只作用于活动标签。
 * - 查找/跳到行条在文档流里，375px 下换行；打开时 Escape 优先关条（捕获阶段
 *   监听阻止 Radix Dialog 的 document 捕获监听把整个工作区关掉）。 */

import { useEffect, useMemo, useRef, useState } from 'react'
import {
  DownloadIcon,
  HistoryIcon,
  Loader2Icon,
  PanelRightIcon,
  RefreshCwIcon,
  SearchIcon,
  Settings2Icon,
  TriangleAlertIcon,
  XIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { useConfirm } from '@/components/confirm-dialog'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import type { Playbook } from '@/lib/automation'
import {
  basename,
  conflictTextFile,
  countLines,
  cursorColumn,
  cursorLine,
  editorTextFromFile,
  eolLabel,
  fileErrorInfo,
  fileLanguage,
  formatText,
  formatSize,
  imagePreviewInfo,
  isBinaryOrEncoding,
  isTooLarge,
  readTextFile,
  serializeEditorText,
  startDownload,
  useFileReauth,
  utf8Bytes,
  writeTextFile,
  type AccessLevel,
  type ExpectInput,
  type TextFile,
} from '@/lib/files'
import { BackupHistoryDialog } from './backups'
import { FindReplaceBar, GotoLineBar, type FindInfo, type FindMatch, type TextEdit } from '@/components/editor/editor-find'
import { matchingBracket } from './editor-brackets'
import {
  EDITOR_FONT_SIZES,
  EDITOR_TAB_SIZES,
  EDITOR_THEMES,
  EDITOR_THEME_LABELS,
  loadEditorSettings,
  saveEditorSettings,
  type EditorFontSize,
  type EditorSettings,
  type EditorTabSize,
  type EditorTheme,
} from '@/components/editor/editor-settings'
import { FilePreview, ImageFilePreview, isPdfPreviewPath, unsupportedPreviewInfo } from './preview'
import { FileTypeIcon } from './file-icon'
import { CodeMirrorEditor, type CodeMirrorHandle } from '@/components/editor/codemirror-editor'

type Phase = 'loading' | 'ready' | 'image' | 'file-preview' | 'unavailable' | 'error'

interface Unavailable {
  title: string
  message: string
  hint?: string
  tooLarge: boolean
}

interface EditorState {
  phase: Phase
  file: TextFile | null
  text: string
  baseText: string
  readOnly: boolean
  notice: Unavailable | null
  error: unknown | null
  conflict: TextFile | null
  saving: boolean
}

const INITIAL: EditorState = {
  phase: 'loading',
  file: null,
  text: '',
  baseText: '',
  readOnly: false,
  notice: null,
  error: null,
  conflict: null,
  saving: false,
}

export interface FileEditorPaneProps {
  path: string
  /** 只有活动标签页响应 Ctrl/Cmd+S。 */
  active: boolean
  onDirtyChange: (path: string, dirty: boolean) => void
  onAccessChange: (path: string, access: AccessLevel | null) => void
  onSavingChange: (path: string, saving: boolean) => void
  onSaved: () => void
  onRequestClose: (path: string) => void
  nginxPlaybook: Playbook | null
  onPreviewNginx: () => void
  /** 打开后跳到指定行（内容搜索/快速打开用）；变化时重新定位。 */
  revealLine?: number | null
  /** 把本标签的保存函数注册给 workspace 的「保存全部」；卸载时传 null 注销。 */
  registerSave?: (path: string, handle: EditorSaveHandle | null) => void
}

/** 一次保存的结果；单文件保存忽略返回值，保存全部据此汇总提示。 */
export type EditorSaveOutcome =
  | { status: 'saved'; backup: boolean }
  | { status: 'clean' }
  | { status: 'readonly' }
  | { status: 'conflict' }
  | { status: 'busy' }
  | { status: 'unavailable' }
  | { status: 'error'; message: string }

/** workspace 保存全部时调用的句柄；silent 表示不逐条 toast（由汇总统一提示）。 */
export type EditorSaveHandle = (options?: { silent?: boolean }) => Promise<EditorSaveOutcome>

export function FileEditorPane({
  path,
  active,
  onDirtyChange,
  onAccessChange,
  onSavingChange,
  onSaved,
  onRequestClose,
  nginxPlaybook,
  onPreviewNginx,
  revealLine,
  registerSave,
}: FileEditorPaneProps) {
  const { api } = useServices()
  const withReauth = useFileReauth()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [darkApp, setDarkApp] = useState(() => document.documentElement.classList.contains('dark'))
  useEffect(() => {
    if (typeof MutationObserver === 'undefined') return undefined
    const observer = new MutationObserver(() => {
      setDarkApp(document.documentElement.classList.contains('dark'))
    })
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] })
    return () => observer.disconnect()
  }, [])
  /* 图片与语言都在挂载时确定：每个标签页的 path 不会变。 */
  const imageInfo = useMemo(() => imagePreviewInfo(path), [path])
  const unsupported = useMemo(() => unsupportedPreviewInfo(path), [path])
  const filePreview = isPdfPreviewPath(path) || unsupported?.kind === 'office'
  const language = useMemo(() => fileLanguage(path), [path])
  const name = basename(path)
  const [state, setState] = useState<EditorState>(() =>
    imageInfo
      ? { ...INITIAL, phase: 'image', readOnly: true }
      : filePreview
        ? { ...INITIAL, phase: 'file-preview', readOnly: true }
        : INITIAL,
  )
  const [cursor, setCursor] = useState({ line: 1, column: 1, selected: 0 })
  const [reloadKey, setReloadKey] = useState(0)
  const [historyOpen, setHistoryOpen] = useState(false)
  /* Markdown 默认展开右侧预览；代码/普通文本默认收起，避免大文件立即高亮卡顿。 */
  const [previewOpen, setPreviewOpen] = useState(() => language.preview === 'markdown')
  /* 编辑器偏好：自动换行/字号/行号/高亮/Tab 宽度，来自 localStorage（读取失败用默认值）。 */
  const [settings, setSettings] = useState<EditorSettings>(() => loadEditorSettings())
  /* 从内容搜索/快速打开进入时跳到指定行；只在活动标签且文本就绪时执行。 */
  const [cmHandle, setCmHandle] = useState<CodeMirrorHandle | null>(null)
  /* 从内容搜索/快速打开进入时跳到指定行；只在活动标签、文本与 CM 都就绪时执行。 */
  useEffect(() => {
    if (!active || !revealLine || revealLine < 1 || state.phase !== 'ready' || !cmHandle) return
    cmHandle.gotoLine(revealLine)
  }, [active, cmHandle, revealLine, state.phase, reloadKey])
  /* 查找/跳到行只属于当前活动标签；切换标签时在下面的 effect 里关闭。 */
  const [findOpen, setFindOpen] = useState(false)
  const [findSeed, setFindSeed] = useState('')
  const [findInfo, setFindInfo] = useState<FindInfo | null>(null)
  const [gotoOpen, setGotoOpen] = useState(false)
  const paneRef = useRef<HTMLDivElement>(null)
  const findInputRef = useRef<HTMLInputElement>(null)
  const gotoInputRef = useRef<HTMLInputElement>(null)
  const settingsRef = useRef(settings)
  settingsRef.current = settings
  const findOpenRef = useRef(findOpen)
  findOpenRef.current = findOpen
  const gotoOpenRef = useRef(gotoOpen)
  gotoOpenRef.current = gotoOpen

  useEffect(() => {
    let cancelled = false
    setCursor({ line: 1, column: 1, selected: 0 })
    /* 重新载入时编辑区会卸载，查找/跳行条一并收起，避免指向旧文本。 */
    setFindOpen(false)
    setFindInfo(null)
    setGotoOpen(false)
    /* 图片不请求 /files/read：二进制读取只会得到 400；直接走只读 <img>。 */
    if (imageInfo) {
      setState({ ...INITIAL, phase: 'image', readOnly: true })
      return () => {
        cancelled = true
      }
    }
    if (filePreview) {
      setState({ ...INITIAL, phase: 'file-preview', readOnly: true })
      return () => {
        cancelled = true
      }
    }
    setState(INITIAL)
    void readTextFile(api, path)
      .then((file) => {
        if (cancelled) return
        const text = editorTextFromFile(file.content)
        setState({
          phase: 'ready',
          file,
          text,
          baseText: text,
          readOnly: file.access === 'readonly',
          notice: null,
          error: null,
          conflict: null,
          saving: false,
        })
      })
      .catch((error) => {
        if (cancelled) return
        const info = fileErrorInfo(error)
        if (isBinaryOrEncoding(error)) {
          setState({
            ...INITIAL,
            phase: 'unavailable',
            readOnly: true,
            notice: {
              title: '只读：不能当文本编辑',
              message: info.message,
              hint: info.hint,
              tooLarge: false,
            },
          })
        } else if (isTooLarge(error)) {
          setState({
            ...INITIAL,
            phase: 'unavailable',
            readOnly: true,
            notice: {
              title: '只读：文件超过 2 MB',
              message: info.message,
              hint: info.hint,
              tooLarge: true,
            },
          })
        } else {
          setState({ ...INITIAL, phase: 'error', error })
        }
      })
    return () => {
      cancelled = true
    }
  }, [api, filePreview, imageInfo, path, reloadKey])

  useEffect(() => {
    onAccessChange(path, state.phase === 'ready' && state.file ? state.file.access : null)
  }, [onAccessChange, path, state.file, state.phase])

  const hasChanges = state.phase === 'ready' && state.text !== state.baseText

  useEffect(() => {
    onDirtyChange(path, hasChanges)
  }, [hasChanges, onDirtyChange, path])

  useEffect(() => {
    onSavingChange(path, state.saving)
  }, [onSavingChange, path, state.saving])

  const hostConfig = state.phase === 'ready' && state.file?.access === 'host_config'
  const bytes = useMemo(
    () => (state.file ? utf8Bytes(serializeEditorText(state.text, state.file.eol)) : 0),
    [state.file, state.text],
  )
  const totalLines = state.phase === 'ready' ? countLines(state.text) : 0

  /* CM6 同时支持自动换行与语法高亮，不再因换行关闭高亮。 */
  const highlightSupported = language.preview !== 'plaintext'
  const highlightLabel = !highlightSupported
    ? '纯文本'
    : settings.highlight
      ? '高亮'
      : '高亮关闭'

  /* 光标在括号上/旁边时给出配对位置，状态栏展示；不做语法着色。 */
  const bracketMatch = useMemo(() => {
    if (state.phase !== 'ready') return null
    let offset = 0
    for (let line = 1; line < cursor.line; line += 1) {
      const next = state.text.indexOf('\n', offset)
      if (next < 0) { offset = state.text.length; break }
      offset = next + 1
    }
    offset += Math.max(0, cursor.column - 1)
    const matched = matchingBracket(state.text, offset)
    if (matched == null) return null
    return { line: cursorLine(state.text, matched), column: cursorColumn(state.text, matched) }
  }, [cursor.column, cursor.line, state.phase, state.text])

  const stateRef = useRef(state)
  stateRef.current = state
  const saveRef = useRef<EditorSaveHandle>(async () => ({ status: 'unavailable' }))

  async function save(
    expectOverride?: ExpectInput,
    options: { silent?: boolean } = {},
  ): Promise<EditorSaveOutcome> {
    const current = stateRef.current
    if (current.phase !== 'ready' || !current.file) return { status: 'unavailable' }
    if (current.readOnly) return { status: 'readonly' }
    if (current.conflict && !expectOverride) return { status: 'conflict' }
    if (!expectOverride && current.text === current.baseText) return { status: 'clean' }
    if (current.saving) return { status: 'busy' }
    const file = current.file
    const savedText = current.text
    const content = serializeEditorText(savedText, file.eol)
    const expect = expectOverride ?? {
      rev: file.rev,
      mtime: file.mtime,
      size: file.size,
    }
    setState((prev) => ({ ...prev, saving: true, error: null }))
    try {
      /* 敏感宿主配置文件（cron/systemd/sudoers/nginx 等）的保存会先要当前密码：
       * 400 reauth_required 才弹框，换成 token 后带 X-ZaoBot-Reauth 重试一次；
       * 409 冲突等其它错误仍走下面的原有分支。 */
      const out = await withReauth(
        (options) => writeTextFile(api, path, content, expect, options),
        'write',
      )
      setState((prev) => {
        if (!prev.file) return prev
        return {
          ...prev,
          saving: false,
          conflict: null,
          error: null,
          file: {
            ...prev.file,
            rev: out.rev,
            mtime: out.mtime,
            size: out.size,
            content,
          },
          baseText: savedText,
        }
      })
      if (!options.silent) toast.success(out.backup ? '已保存，宿主配置已备份' : '已保存')
      onSaved()
      return { status: 'saved', backup: Boolean(out.backup) }
    } catch (error) {
      const currentFile = conflictTextFile(error)
      setState((prev) => ({
        ...prev,
        saving: false,
        conflict: currentFile ?? prev.conflict,
        error: currentFile ? null : error,
      }))
      if (!currentFile && !options.silent) toast.error('保存失败：' + errorText(error))
      return currentFile
        ? { status: 'conflict' }
        : { status: 'error', message: errorText(error) }
    }
  }
  saveRef.current = (options) => save(undefined, options)

  /* 把保存函数注册给 workspace 的「保存全部」；标签卸载/重载时注销。 */
  useEffect(() => {
    if (!registerSave) return undefined
    registerSave(path, (options) => saveRef.current(options))
    return () => registerSave(path, null)
  }, [path, registerSave])

  /* 切到别的标签时收起查找/跳行条：它们只对当前活动标签生效。 */
  useEffect(() => {
    if (active) return
    setFindOpen(false)
    setFindInfo(null)
    setGotoOpen(false)
  }, [active])

  function openFind() {
    const selection = cmHandle?.getSelection()
    const selectedText = selection
      ? stateRef.current.text.slice(selection.from, selection.to)
      : ''
    setFindSeed(
      selectedText && !selectedText.includes('\n') && selectedText.length <= 200
        ? selectedText
        : '',
    )
    setGotoOpen(false)
    setFindOpen(true)
  }

  /* Ctrl/Cmd+F 查找、Ctrl/Cmd+G 跳到行；只有活动标签页响应。
   * Alt 组合留给 workspace 的保存全部（Ctrl/Cmd+Alt+S）。 */
  useEffect(() => {
    if (!active) return undefined
    const handler = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.altKey) return
      if (stateRef.current.phase !== 'ready') return
      const key = event.key.toLowerCase()
      if (key === 'f' && !event.shiftKey) {
        event.preventDefault()
        if (findOpenRef.current) {
          findInputRef.current?.focus()
          findInputRef.current?.select()
        } else {
          openFind()
        }
      } else if (key === 'g') {
        event.preventDefault()
        setFindOpen(false)
        setFindInfo(null)
        if (gotoOpenRef.current) {
          gotoInputRef.current?.focus()
          gotoInputRef.current?.select()
        } else {
          setGotoOpen(true)
        }
      }
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [active, cmHandle])

  /* 查找/跳行条打开时，Escape 优先关条而不是关工作区。
   * Radix Dialog 在 document 捕获阶段监听 Escape；这里在 window 捕获阶段先
   * 处理并阻止传播。焦点在确认框/菜单等浮层里时放行，交给浮层自己处理。 */
  useEffect(() => {
    if (!active || (!findOpen && !gotoOpen)) return undefined
    const handler = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return
      const target = event.target
      const pane = paneRef.current
      if (target instanceof Node && target !== document.body && pane && !pane.contains(target)) {
        return
      }
      event.preventDefault()
      event.stopPropagation()
      if (findOpen) {
        setFindOpen(false)
        setFindInfo(null)
      } else {
        setGotoOpen(false)
      }
      cmHandle?.focus()
    }
    window.addEventListener('keydown', handler, true)
    return () => window.removeEventListener('keydown', handler, true)
  }, [active, cmHandle, findOpen, gotoOpen])

  /* Ctrl/Cmd+S：只有活动标签页拦截浏览器保存；带 Alt 的组合是保存全部。 */
  useEffect(() => {
    if (!active) return undefined
    const handler = (event: KeyboardEvent) => {
      if (event.altKey) return
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
        event.preventDefault()
        void saveRef.current()
      }
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [active])

  function loadCurrent() {
    const current = stateRef.current.conflict
    if (!current) return
    const text = editorTextFromFile(current.content)
    setState({
      phase: 'ready',
      file: current,
      text,
      baseText: text,
      readOnly: current.access === 'readonly',
      notice: null,
      error: null,
      conflict: null,
      saving: false,
    })
    setCursor({ line: 1, column: 1, selected: 0 })
    toast.success('已载入磁盘上的新内容，你的修改已丢弃')
  }

  async function forceOverwrite() {
    const current = stateRef.current.conflict
    if (!current) return
    const approved = await confirm({
      title: '仍然覆盖磁盘上的新内容？',
      body: '这会用你编辑器里的内容替换磁盘上刚被改过的版本。覆盖后无法从面板恢复普通文件。',
      confirmLabel: '仍然覆盖',
      tone: 'danger',
    })
    if (!approved) return
    void save({ rev: current.rev, mtime: current.mtime, size: current.size })
  }

  /** 查找/替换与格式化统一走 CM6 事务。 */
  function applyEdit(edit: TextEdit) {
    cmHandle?.applyEdit(edit)
  }

  /** 跳到第 line 行（1 起），选中整行文本并滚动定位。 */
  function gotoLine(line: number) {
    cmHandle?.gotoLine(line)
  }

  async function formatSelection(selectionOnly: boolean) {
    const current = stateRef.current
    if (!cmHandle || current.phase !== 'ready' || current.readOnly) return
    const selection = cmHandle.getSelection()
    const start = selection.from
    const end = selection.to
    if (selectionOnly && start === end) {
      toast.error('请先选择要格式化的文本')
      return
    }
    const source = selectionOnly ? current.text.slice(start, end) : current.text
    try {
      const result = await formatText(api, path, source, language.preview)
      if (!result.changed) {
        toast.success('内容已经是格式化后的样子')
        return
      }
      applyEdit({
        start: selectionOnly ? start : 0,
        end: selectionOnly ? end : current.text.length,
        insert: result.content,
        selectionStart: selectionOnly ? start : 0,
        selectionEnd: (selectionOnly ? start : 0) + result.content.length,
      })
      toast.success('已用 ' + result.formatter + ' 格式化' + (selectionOnly ? '选区' : '文档'))
    } catch (error) {
      toast.error(errorText(error))
    }
  }

  function updateSettings(patch: Partial<EditorSettings>) {
    const next = { ...settingsRef.current, ...patch }
    settingsRef.current = next
    setSettings(next)
    saveEditorSettings(next)
  }

  function closeFind() {
    setFindOpen(false)
    setFindInfo(null)
    cmHandle?.focus()
  }

  return (
    <div
      ref={paneRef}
      data-testid="file-pane"
      data-path={path}
      data-active={active ? 'true' : 'false'}
      hidden={!active}
      className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background"
    >
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b bg-card px-3 py-1.5">
        <FileTypeIcon name={name} />
        <span className="mono min-w-0 flex-1 truncate text-xs text-ink-2" title={path}>{path}</span>
        {hasChanges ? <Badge variant="warn">未保存</Badge> : null}
        {state.phase === 'ready' ? (
          <Badge
            variant={state.readOnly ? 'neutral' : 'ok'}
            data-testid="edit-access"
            title={state.readOnly ? '此路径只读，保存按钮不可用' : '此路径可写；保存时会检查磁盘版本'}
          >
            {state.readOnly ? '只读' : '可编辑'}
          </Badge>
        ) : state.phase === 'image' || state.phase === 'file-preview' || state.phase === 'unavailable' ? (
          <Badge variant="neutral" data-testid="edit-access" title="此文件不能当文本编辑">
            只读
          </Badge>
        ) : null}
        <div className="flex shrink-0 items-center gap-1">
          {state.phase === 'ready' ? (
            <>
              <Button
                variant="outline"
                size="sm"
                aria-label="查找和替换"
                title="查找/替换（Ctrl/Cmd+F）"
                onClick={openFind}
              >
                <SearchIcon data-icon="inline-start" />
                <span className="max-[959px]:hidden">查找</span>
              </Button>
              <Button
                variant="outline"
                size="sm"
                aria-pressed={previewOpen}
                title={previewOpen ? '收起只读预览' : '打开只读预览'}
                onClick={() => setPreviewOpen((value) => !value)}
              >
                <PanelRightIcon data-icon="inline-start" />
                {previewOpen ? '隐藏预览' : '预览'}
              </Button>
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <Button
                    variant="outline"
                    size="icon-sm"
                    className="max-[959px]:size-10"
                    aria-label="编辑器设置"
                    title="编辑器设置"
                  >
                    <Settings2Icon />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="w-44">
                  <DropdownMenuLabel>编辑器设置</DropdownMenuLabel>
                  <DropdownMenuCheckboxItem
                    checked={settings.wrap}
                    onCheckedChange={(value) => updateSettings({ wrap: value === true })}
                  >
                    自动换行
                  </DropdownMenuCheckboxItem>
                  <DropdownMenuCheckboxItem
                    checked={settings.lineNumbers}
                    onCheckedChange={(value) => updateSettings({ lineNumbers: value === true })}
                  >
                    显示行号
                  </DropdownMenuCheckboxItem>
                  <DropdownMenuCheckboxItem
                    checked={settings.highlight}
                    onCheckedChange={(value) => updateSettings({ highlight: value === true })}
                  >
                    语法高亮
                  </DropdownMenuCheckboxItem>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem onSelect={() => void formatSelection(false)}>
                    格式化文档
                  </DropdownMenuItem>
                  <DropdownMenuItem onSelect={() => void formatSelection(true)}>
                    格式化选区
                  </DropdownMenuItem>
                  <DropdownMenuSeparator />
                  <DropdownMenuLabel>编辑器主题</DropdownMenuLabel>
                  <DropdownMenuRadioGroup
                    value={settings.theme}
                    onValueChange={(value) =>
                      updateSettings({ theme: value as EditorTheme })
                    }
                  >
                    {EDITOR_THEMES.map((theme) => (
                      <DropdownMenuRadioItem key={theme} value={theme}>
                        {EDITOR_THEME_LABELS[theme]}
                      </DropdownMenuRadioItem>
                    ))}
                  </DropdownMenuRadioGroup>
                  <DropdownMenuSeparator />
                  <DropdownMenuLabel>字号</DropdownMenuLabel>
                  <DropdownMenuRadioGroup
                    value={String(settings.fontSize)}
                    onValueChange={(value) =>
                      updateSettings({ fontSize: Number(value) as EditorFontSize })
                    }
                  >
                    {EDITOR_FONT_SIZES.map((size) => (
                      <DropdownMenuRadioItem key={size} value={String(size)}>
                        {size} px
                      </DropdownMenuRadioItem>
                    ))}
                  </DropdownMenuRadioGroup>
                  <DropdownMenuSeparator />
                  <DropdownMenuLabel>Tab 宽度</DropdownMenuLabel>
                  <DropdownMenuRadioGroup
                    value={String(settings.tabSize)}
                    onValueChange={(value) =>
                      updateSettings({ tabSize: Number(value) as EditorTabSize })
                    }
                  >
                    {EDITOR_TAB_SIZES.map((size) => (
                      <DropdownMenuRadioItem key={size} value={String(size)}>
                        {size} 空格
                      </DropdownMenuRadioItem>
                    ))}
                  </DropdownMenuRadioGroup>
                </DropdownMenuContent>
              </DropdownMenu>
            </>
          ) : null}
          {state.phase !== 'image' ? (
            <Button
              variant="outline"
              size="sm"
              disabled={state.saving}
              title="查看保存时自动生成的历史备份"
              onClick={() => setHistoryOpen(true)}
            >
              <HistoryIcon data-icon="inline-start" />
              历史版本
            </Button>
          ) : null}
          {state.phase !== 'image' ? (
            <Button
              size="sm"
              title="Ctrl/Cmd+S"
              disabled={
                state.phase !== 'ready' ||
                state.readOnly ||
                state.saving ||
                !hasChanges ||
                Boolean(state.conflict)
              }
              onClick={() => void save()}
            >
              {state.saving ? (
                <>
                  <Loader2Icon data-icon="inline-start" className="animate-spin" />
                  保存中…
                </>
              ) : '保存'}
            </Button>
          ) : null}
          <Button
            variant="ghost"
            size="icon-sm"
            className="max-[959px]:size-10"
            aria-label={'关闭 ' + name}
            title="关闭标签页"
            disabled={state.saving}
            onClick={() => onRequestClose(path)}
          >
            <XIcon />
          </Button>
        </div>
      </div>

      {hostConfig ? (
        <Alert variant="warning" className="mx-2 mt-2 w-auto shrink-0">
          <TriangleAlertIcon />
          <AlertTitle>你改的是宿主配置</AlertTitle>
          <AlertDescription>
            面板不会自动重载——nginx 需要 nginx -t 通过后重载，sshd 需要 sshd -t。保存前会先备份原文件。
          </AlertDescription>
          {nginxPlaybook ? (
            <AlertAction>
              <Button size="xs" variant="outline" onClick={onPreviewNginx}>
                去预演 nginx_test
              </Button>
            </AlertAction>
          ) : null}
        </Alert>
      ) : null}

      {state.phase === 'file-preview' ? (
        <FilePreview path={path} text="" />
      ) : null}
      {state.phase === 'image' && imageInfo ? (
        <ImageFilePreview path={path} info={imageInfo} />
      ) : null}

      {state.phase === 'loading' ? (
        <div className="grid flex-1 place-items-center py-12 text-sm text-ink-3" role="status">
          <Loader2Icon className="mb-2 size-5 animate-spin" />
          正在读取文件…
        </div>
      ) : null}

      {state.phase === 'unavailable' && state.notice ? (
        <div className="flex min-h-0 flex-1 flex-col items-center overflow-y-auto p-5">
          <div className="flex w-full max-w-xl flex-col gap-3">
            <Alert variant={state.notice.tooLarge ? 'warning' : 'destructive'}>
              <AlertTitle>{state.notice.title}</AlertTitle>
              <AlertDescription>
                <p>{state.notice.message}</p>
                {state.notice.hint ? <p className="mt-1">{state.notice.hint}</p> : null}
                {state.notice.tooLarge ? (
                  <p className="mt-2">
                    要替换整份文件请用「上传」（会覆盖原文件）；只改几行可以下载后本地编辑。
                  </p>
                ) : (
                  <p className="mt-2">只读打开，不显示乱码；可以下载后本地查看。</p>
                )}
              </AlertDescription>
            </Alert>
            <div className="flex flex-wrap gap-2">
              <Button variant="outline" size="sm" onClick={() => startDownload(path)}>
                <DownloadIcon data-icon="inline-start" />
                下载
              </Button>
              <Button size="sm" onClick={() => onRequestClose(path)}>关闭</Button>
            </div>
          </div>
        </div>
      ) : null}

      {state.phase === 'error' ? (
        <div className="flex min-h-0 flex-1 flex-col items-center overflow-y-auto p-5">
          <div className="flex w-full max-w-xl flex-col gap-3">
            <Alert variant="destructive">
              <AlertTitle>无法打开文件</AlertTitle>
              <AlertDescription>{errorText(state.error)}</AlertDescription>
            </Alert>
            <div className="flex flex-wrap gap-2">
              <Button variant="outline" size="sm" onClick={() => setReloadKey((value) => value + 1)}>
                <RefreshCwIcon data-icon="inline-start" />
                重试
              </Button>
              <Button size="sm" onClick={() => onRequestClose(path)}>关闭</Button>
            </div>
          </div>
        </div>
      ) : null}

      {state.phase === 'ready' ? (
        <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
          {state.error ? (
            <div className="shrink-0 p-2">
              <Alert variant="destructive">
                <AlertTitle>保存失败</AlertTitle>
                <AlertDescription>{errorText(state.error)}</AlertDescription>
              </Alert>
            </div>
          ) : null}
          {state.conflict ? (
            <div className="shrink-0 p-2">
              <Alert variant="destructive">
                <AlertTitle>文件在你编辑期间被改过了</AlertTitle>
                <AlertDescription className="flex flex-col gap-2">
                  <span>
                    磁盘上的当前版本（{formatSize(state.conflict.size)}，rev {state.conflict.rev.slice(0, 8)}…）
                    与打开时不同。可以载入它（丢弃你的修改），或二次确认后仍然覆盖。
                  </span>
                  <span className="flex flex-wrap gap-2">
                    <Button size="sm" variant="outline" onClick={loadCurrent}>
                      载入新内容
                    </Button>
                    <Button size="sm" variant="danger" onClick={() => void forceOverwrite()}>
                      仍然覆盖
                    </Button>
                  </span>
                </AlertDescription>
              </Alert>
            </div>
          ) : null}

          {findOpen ? (
            <FindReplaceBar
              text={state.text}
              readOnly={state.readOnly}
              inputRef={findInputRef}
              initialQuery={findSeed}
              onClose={closeFind}
              onReveal={(match: FindMatch) => cmHandle?.setSelection(match.start, match.end, false)}
              onApplyEdit={applyEdit}
              onInfoChange={setFindInfo}
            />
          ) : null}
          {gotoOpen ? (
            <GotoLineBar
              totalLines={totalLines}
              inputRef={gotoInputRef}
              onGo={gotoLine}
              onClose={() => {
                setGotoOpen(false)
                cmHandle?.focus()
              }}
            />
          ) : null}

          <div
            className={
              'flex min-h-0 min-w-0 flex-1 overflow-hidden ' +
              (previewOpen ? 'max-[959px]:flex-col' : '')
            }
          >
            <div className="flex min-h-0 min-w-0 flex-1 overflow-hidden">
              <CodeMirrorEditor
                value={state.text}
                language={language.preview}
                readOnly={state.readOnly}
                active={active}
                dark={darkApp}
                settings={settings}
                onChange={(value) => setState((prev) => ({ ...prev, text: value }))}
                onCursor={setCursor}
                onReady={setCmHandle}
                onFind={openFind}
                onGoto={() => {
                  setFindOpen(false)
                  setFindInfo(null)
                  setGotoOpen(true)
                }}
              />
            </div>
            {previewOpen ? (
              <FilePreview
                path={path}
                text={state.text}
                className="max-[959px]:h-[45%] max-[959px]:w-full max-[959px]:shrink-0 max-[959px]:border-t min-[960px]:w-[46%] min-[960px]:shrink-0 min-[960px]:border-l"
              />
            ) : null}
          </div>
        </div>
      ) : null}

      <div
        data-testid="editor-status"
        className="flex h-7 shrink-0 items-center gap-3 overflow-x-auto border-t bg-muted/40 px-3 text-[11px] whitespace-nowrap text-ink-3"
      >
        {state.phase === 'file-preview' ? (
          <>
            <span>{isPdfPreviewPath(path) ? 'PDF' : unsupported?.label ?? '文档'}</span>
            <span>只读</span>
            <span>只读预览</span>
            <span className="ml-auto">不修改原文件</span>
          </>
        ) : state.phase === 'image' && imageInfo ? (
          <>
            <span>{imageInfo.label}</span>
            <span>只读</span>
            <span>图片预览</span>
            <span className="ml-auto">不修改原文件</span>
          </>
        ) : state.phase === 'ready' && state.file ? (
          <>
            <span>{language.label}</span>
            <span>UTF-8{state.file.bom ? ' BOM' : ''}</span>
            <span title={state.file.eol === 'mixed' ? '混合换行；保存后统一为 LF' : undefined}>
              {eolLabel(state.file.eol)}
            </span>
            <span>{formatSize(bytes)}</span>
            <span>第 {cursor.line} 行</span>
            <span>第 {cursor.column} 列</span>
            <span>共 {totalLines} 行</span>
            {bracketMatch ? (
              <span data-testid="bracket-match">括号匹配 {bracketMatch.line}:{bracketMatch.column}</span>
            ) : null}
            <span data-testid="highlight-status" title="语法高亮状态">
              {highlightLabel}
            </span>
            <span data-testid="tab-size-status">Tab {settings.tabSize}</span>
            {cursor.selected > 0 ? (
              <span data-testid="selected-chars">已选 {cursor.selected} 字符</span>
            ) : null}
            {findOpen && findInfo ? (
              <span data-testid="find-status">
                {findInfo.error
                  ? '查找：正则无效'
                  : !findInfo.query
                    ? '查找：等待输入'
                    : findInfo.total === 0
                      ? '查找：无匹配'
                      : `查找：第 ${findInfo.current + 1} / 共 ${findInfo.total}${findInfo.truncated ? '+' : ''}`}
              </span>
            ) : null}
            <span className={hasChanges ? 'text-warn' : 'text-ok'}>
              {hasChanges ? '未保存' : '已保存'}
            </span>
            <span className="ml-auto">Ctrl/Cmd+S 保存</span>
          </>
        ) : (
          <span>{state.phase === 'loading' ? '读取中…' : '只读'}</span>
        )}
      </div>

      <BackupHistoryDialog
        open={historyOpen}
        path={path}
        onOpenChange={setHistoryOpen}
        onRestored={() => {
          /* 恢复后的内容由后端落盘；重新 GET read，不信任本地拼接。 */
          setReloadKey((value) => value + 1)
          onSaved()
        }}
      />
      {confirmDialog}
    </div>
  )
}
