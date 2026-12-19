/* 文件页 v2（F-16）：/files?path=/var/www，地址即状态。
 *
 * 结构（Windows 11 资源管理器风格）：
 *   目录标签页（每个标签独立路径与前进/后退栈；Ctrl+T/W、中键关闭）
 *   命令栏（新建/上传/剪切/复制/粘贴/重命名/删除/排序/查看/更多）
 *   地址栏（后退/前进/上级、面包屑/可编辑地址、搜索、刷新）
 *   左侧导航（快速访问与此电脑） + 文件列表/大图标 + 详细信息窗格
 *   状态栏（项目数、已选择、视图）
 *   文件工作区（左侧文件树、多文件标签页、编辑/预览、状态栏）、各类对话框与上传队列
 *
 * 搜索框默认只过滤当前目录；按 Enter 才用 /files/search 递归搜索子目录文件名。
 * 所有写操作都走同源 /api/files/*；目录列表用 react-query，写成功后只刷新
 * 当前 path 的列表。目录大小只在用户触发时统计（属性对话框或行菜单「计算大小」）。 */

import { lazy, Suspense, useCallback, useDeferredValue, useEffect, useMemo, useRef, useState } from 'react'
import type React from 'react'
import { useSearchParams } from 'react-router'
import { useQueryClient } from '@tanstack/react-query'
import { RefreshCwIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { useConfirm } from '@/components/confirm-dialog'
import { PlaybookRunDialog } from '@/components/playbook-run-dialog'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import { cn } from '@/lib/utils'
import {
  BATCH_DELETE_CONFIRM,
  NGINX_TEST_PLAYBOOK,
  canOpenAsFile,
  copyPath,
  deletePath,
  fetchUsage,
  fileErrorInfo,
  filterEntries,
  formatSize,
  invalidEntryName,
  isArchive,
  joinPath,
  kindLabel,
  mkdirPath,
  normalizePath,
  parentPath,
  renamePath,
  startDownload,
  useFileReauth,
  useFilesListing,
  useHomeDirs,
  usePlaybookPresence,
  type AccessLevel,
  type DeleteStats,
  type FileEntry,
  type SearchItem,
  type UsageState,
} from '@/lib/files'
import {
  FileDetailsPane,
  FileShortcutsCard,
  FilesAddressBar,
  FilesCommandBar,
  FilesGrid,
  FilesNavPane,
  FilesTable,
  FileStatusBar,
  sortFileEntries,
  type FilesViewMode,
  type NewFolderState,
  type RenameState,
  type SortKey,
  type SortState,
} from './browser'
import {
  CompressDialog,
  CopyDialog,
  ExtractDialog,
  MoveDialog,
  NewFileDialog,
  UploadQueue,
} from './dialogs'
import {
  FilesContextMenu,
  isTextEditingTarget,
  type ContextMenuEntry,
} from './context-menu'
import { DirectoryTabs, type DirectoryTabView } from './tabs'
import { PropertiesDialog, type PropertiesTab } from './properties'
import { SearchResults } from './search-results'
import { useUploadQueue } from './upload'
import { FileWorkspace } from './workspace'

/* 终端只在用户点「在终端打开」时加载：xterm/WebGL 单独成 chunk，避免把
 * 文件页主 chunk 拖大。组件本身仍在 ./terminal，行为/测试不变。 */
const TerminalDialog = lazy(() =>
  import('./terminal').then((module) => ({ default: module.TerminalDialog })),
)

const LIST_SKELETON = (
  <Card className="gap-0 py-0">
    <div className="flex flex-col gap-2 p-4">
      {Array.from({ length: 7 }).map((_, index) => (
        <Skeleton key={index} className="h-8 w-full" />
      ))}
    </div>
  </Card>
)

/** 未统计任何目录时的稳定空引用：避免表格每帧拿到新对象导致行 memo 失效。 */
const NO_USAGE: Record<string, UsageState> = {}

function deleteStatsText(stats: DeleteStats): string {
  const parts: string[] = []
  if (stats.files) parts.push(`${stats.files} 个文件`)
  if (stats.dirs) parts.push(`${stats.dirs} 个目录`)
  parts.push(formatSize(stats.bytes))
  return parts.join('，')
}

/** 内部文件剪贴板：只记路径，不碰系统剪贴板里的文件对象。 */
interface FileClipboard {
  mode: 'copy' | 'cut'
  entries: FileEntry[]
  sourcePath: string
}

type ContextMenuTarget =
  | { kind: 'entry'; entry: FileEntry; entries: FileEntry[] }
  | { kind: 'blank' }

interface NavHistory {
  stack: string[]
  index: number
}

/** 一个目录标签：id 只用于 React key/定位；history 是该标签自己的路径栈。 */
interface DirTab {
  id: number
  history: NavHistory
}

/** 键盘监听器只注册一次；每次渲染把最新状态与回调放进这个 ref。 */
interface ShortcutState {
  workspaceOpen: boolean
  menuOpen: boolean
  renameOpen: boolean
  /** 子目录搜索模式：命令栏中的选择动作不作用于旧列表。 */
  searchMode: boolean
  selected: Set<string>
  selectedEntries: FileEntry[]
  path: string
  clipboard: FileClipboard | null
  openEntry: (entry: FileEntry) => void
  removeEntry: (entry: FileEntry) => Promise<void>
  removeSelected: () => void
  setRename: (value: RenameState | null) => void
  toggleAll: (checked: boolean) => void
  stashClipboard: (mode: 'copy' | 'cut') => boolean
  pasteClipboard: () => void
  goTo: (next: string) => void
  goBack: () => void
  goForward: () => void
  refresh: () => void
  closeContextMenu: () => void
  clearSelection: () => void
  newTab: () => void
  closeTab: () => void
}

export function FilesPage() {
  const [searchParams, setSearchParams] = useSearchParams()
  const path = normalizePath(searchParams.get('path'))
  const listingQuery = useFilesListing(path)
  const homeDirsQuery = useHomeDirs()
  const { api } = useServices()
  /* 敏感路径写入（cron/systemd/sudoers/authorized_keys/nginx 等）的再认证包装：
   * 普通路径原样直发；只有 400 reauth_required 才询问一次密码并带 token 重试。 */
  const withReauth = useFileReauth()
  const queryClient = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()

  const [search, setSearch] = useState('')
  /* 「子目录」开关：开启后搜索框走 /files/search 递归文件名搜索。 */
  const [recursiveSearch, setRecursiveSearch] = useState(false)
  const [selected, setSelected] = useState<Set<string>>(new Set())
  const [anchor, setAnchor] = useState<string | null>(null)
  const [rename, setRename] = useState<RenameState | null>(null)
  const [newFolder, setNewFolder] = useState<NewFolderState>({ open: false, value: '', busy: false })
  const [copyState, setCopyState] = useState<{ mode: 'single' | 'batch'; entries: FileEntry[] } | null>(null)
  const [moveEntries, setMoveEntries] = useState<FileEntry[] | null>(null)
  const [propertiesTargets, setPropertiesTargets] = useState<FileEntry[] | null>(null)
  const [propertiesTab, setPropertiesTab] = useState<PropertiesTab>('general')
  /* 列排序偏好放在页面级：切目录/切标签不重置，也不写 localStorage。 */
  const [sort, setSort] = useState<SortState>({ key: 'name', direction: 'asc' })
  /* 资源管理器视图：默认列表；大缩略图/详细信息窗格是纯展示切换。 */
  const [viewMode, setViewMode] = useState<FilesViewMode>('list')
  const [detailsOpen, setDetailsOpen] = useState(true)
  const [navOpen, setNavOpen] = useState(true)
  const [compressEntries, setCompressEntries] = useState<FileEntry[] | null>(null)
  const [extractEntry, setExtractEntry] = useState<FileEntry | null>(null)
  const [editorPath, setEditorPath] = useState<string | null>(null)
  const [editorAccess, setEditorAccess] = useState<AccessLevel | null>(null)
  const [workspaceOpen, setWorkspaceOpen] = useState(false)
  const [runNginxOpen, setRunNginxOpen] = useState(false)
  /* 终端对话框同一时刻只开一个：非 null 即打开，关闭时清回 null。 */
  const [terminalCwd, setTerminalCwd] = useState<string | null>(null)
  /* 资源管理器式桌面交互（第一批）：隐藏文件过滤、右键菜单、内部剪贴板、
   * 本地前进/后退栈、拖拽上传状态。 */
  const [showHidden, setShowHidden] = useState(true)
  const [newFileOpen, setNewFileOpen] = useState(false)
  const [contextMenu, setContextMenu] = useState<
    { x: number; y: number; target: ContextMenuTarget } | null
  >(null)
  /* 行内「计算大小」：结果按 (目录标签, 路径) 作用域缓存，只有用户点过的
   * 行有值；失败删除回原占位。切目录/切标签时清空并取消在途请求。 */
  const [usageState, setUsageState] = useState<{
    tabId: number
    path: string
    results: Record<string, UsageState>
  }>({ tabId: 0, path: '', results: {} })
  const usageRequests = useRef(new Map<string, AbortController>())
  const [clipboard, setClipboard] = useState<FileClipboard | null>(null)
  const clipboardRef = useRef<FileClipboard | null>(null)
  /* 目录标签页（第二批）：每个标签独立保存路径与前进/后退栈；URL ?path=
   * 始终是当前标签的地址。tabsRef/activeTabIdRef 供只注册一次的键盘监听器
   * 和事件回调读取最新值。 */
  const [tabs, setTabs] = useState<DirTab[]>(() => [
    { id: 1, history: { stack: [path], index: 0 } },
  ])
  const [activeTabId, setActiveTabId] = useState(1)
  const tabIdSeq = useRef(2)
  const tabsRef = useRef(tabs)
  tabsRef.current = tabs
  const activeTabIdRef = useRef(activeTabId)
  activeTabIdRef.current = activeTabId
  /* 切换/关闭标签时 URL 导航与 activeTabId 由两个状态源更新，提交次序不保证。
   * 这里登记「这个目标路径属于哪个标签」，路径 effect 只改它，避免把目标路径
   * 误压进切换前标签的栈。 */
  const navOwnerRef = useRef<{ path: string; tabId: number } | null>(null)
  const activeTab = tabs.find((tab) => tab.id === activeTabId) ?? tabs[0]
  const navHistory = activeTab.history
  const directoryTabs: DirectoryTabView[] = tabs.map((tab) => ({
    id: tab.id,
    path: tab.history.stack[tab.history.index],
  }))
  /* 统计结果只对触发的目录/标签有效；作用域不一致时按未统计处理。 */
  const usageResults =
    usageState.tabId === activeTabId && usageState.path === path
      ? usageState.results
      : NO_USAGE
  const [dragActive, setDragActive] = useState(false)
  const dragDepth = useRef(0)
  const uploadInput = useRef<HTMLInputElement>(null)
  /* 行组件靠回调引用稳定来跳过重渲染；Shift 扩选需要的锚点/过滤结果放进 ref，
   * 避免每次选择变化都重建 2000 行的 onRowClick。 */
  const renameRef = useRef<RenameState | null>(null)
  renameRef.current = rename
  /* 稳定回调（行 memo）里读最新路径/API；两者都只在外部环境变化时更新。 */
  const pathRef = useRef(path)
  pathRef.current = path
  const apiRef = useRef(api)
  apiRef.current = api

  const refresh = useCallback(async () => {
    await queryClient.invalidateQueries({ queryKey: ['files', 'list', path], refetchType: 'active' })
  }, [path, queryClient])

  const upload = useUploadQueue(path, () => {
    void refresh()
  }, withReauth)

  const entries = listingQuery.data?.entries ?? []
  /* 过滤放到下一帧（deferred）：输入框先响应，2000 行的重排不挡键盘。 */
  const deferredSearch = useDeferredValue(search)
  const filtered = useMemo(() => {
    const searched = filterEntries(entries, deferredSearch)
    if (showHidden) return searched
    return searched.filter((entry) => !entry.name.startsWith('.'))
  }, [entries, deferredSearch, showHidden])
  /* 排序只作用于已加载/过滤后的列表，不发请求；一次 useMemo 算完 2000 行。 */
  const sorted = useMemo(() => sortFileEntries(filtered, sort), [filtered, sort])
  const changeSort = useCallback((key: SortKey) => {
    setSort((current) => current.key === key
      ? { key, direction: current.direction === 'asc' ? 'desc' : 'asc' }
      : { key, direction: 'asc' })
  }, [])
  /* 命令栏「排序」选列只换列，不偷偷翻转方向；方向由单独的菜单项控制。 */
  const changeSortKey = useCallback((key: SortKey) => {
    setSort((current) => (current.key === key ? current : { key, direction: 'asc' }))
  }, [])
  const toggleSortDirection = useCallback(() => {
    setSort((current) => ({ ...current, direction: current.direction === 'asc' ? 'desc' : 'asc' }))
  }, [])
  const selectedEntries = useMemo(
    () => entries.filter((entry) => selected.has(entry.name)),
    [entries, selected],
  )
  /* 用户主目录：只取 /home 下真实目录，按名称排序，最多 8 个，避免侧栏无限长。 */
  const homeDirs = useMemo(() => {
    const items = homeDirsQuery.data?.entries ?? []
    return items
      .filter((entry) => entry.kind === 'dir' && !entry.name.startsWith('.'))
      .sort((a, b) => a.name.localeCompare(b.name, 'en'))
      .slice(0, 8)
      .map((entry) => ({ label: entry.name, path: joinPath('/home', entry.name) }))
  }, [homeDirsQuery.data])
  const selectionState = useRef({ anchor, filtered: sorted })
  selectionState.current = { anchor, filtered: sorted }
  /* 行菜单里的批量目标/「N 项属性」文案要读最新选中，但回调本身必须保持
   * 稳定，否则 2000 行的 memo 会在每次选择变化时全部失效。 */
  const selectedRef = useRef(selected)
  selectedRef.current = selected
  const entriesRef = useRef(entries)
  entriesRef.current = entries
  const targetsForEntry = useCallback((entry: FileEntry): FileEntry[] => {
    const sel = selectedRef.current
    if (!sel.has(entry.name)) return [entry]
    const targets = entriesRef.current.filter((item) => sel.has(item.name))
    return targets.length ? targets : [entry]
  }, [])
  const propertiesLabel = useCallback((entry: FileEntry): string => {
    const count = targetsForEntry(entry).length
    return count > 1 ? `${count} 项属性` : '属性'
  }, [targetsForEntry])

  const editorIsHostConfig = Boolean(editorPath && editorAccess === 'host_config')
  const nginx = usePlaybookPresence(NGINX_TEST_PLAYBOOK, editorIsHostConfig)

  /* 环境页等入口带 ?edit=<绝对文件路径> 直达工作区。只在初次挂载或 edit
   * 真正变化时打开一次，随后把它从地址里去掉（保留 path），避免用户关闭
   * 工作区后又被同一个参数重新弹开。相对路径不是合法入口，忽略。 */
  const editParam = searchParams.get('edit')
  const handledEdit = useRef<string | null>(null)
  useEffect(() => {
    if (!editParam) {
      handledEdit.current = null
      return
    }
    if (!editParam.startsWith('/')) return
    if (handledEdit.current === editParam) return
    handledEdit.current = editParam
    setEditorPath(normalizePath(editParam))
    setWorkspaceOpen(true)
    setSearchParams({ path }, { replace: true })
  }, [editParam, path, setSearchParams])

  useEffect(() => {
    queueMicrotask(() => {
      document.title = '文件 · ZaoBot'
    })
  }, [])

  /* 目录变了或切换了标签：清掉本地搜索、递归搜索、选择、行内输入、目录
   * 统计结果和各类对话框；文件工作区不关。 */
  useEffect(() => {
    setSearch('')
    setRecursiveSearch(false)
    setSelected(new Set())
    setAnchor(null)
    setRename(null)
    setNewFolder({ open: false, value: '', busy: false })
    setCopyState(null)
    setMoveEntries(null)
    setPropertiesTargets(null)
    setCompressEntries(null)
    setExtractEntry(null)
    setContextMenu(null)
    setNewFileOpen(false)
    setDragActive(false)
    dragDepth.current = 0
    for (const controller of usageRequests.current.values()) controller.abort()
    usageRequests.current.clear()
    setUsageState({ tabId: activeTabId, path, results: {} })
    /* 文件工作区不随目录变而关闭：模态框挡住页面时，浏览器后退/快捷键仍可能改
     * 地址；未保存的修改不能因此无声丢失。工作区有自己的未保存关闭确认。 */
  }, [path, activeTabId])

  /* 页面卸载时取消仍在途的目录统计请求。 */
  useEffect(() => () => {
    for (const controller of usageRequests.current.values()) controller.abort()
  }, [])

  const goTo = useCallback((next: string) => {
    const target = normalizePath(next)
    if (target === path) return
    setSearchParams({ path: target })
  }, [path, setSearchParams])

  /* 每个标签的本地前进/后退栈：不依赖 history.state，也不猜测浏览器历史。
   * path 的每次变化都只进应归属标签的栈；如果新 path 正好是该标签栈里的前一项/
   * 后一项（浏览器后退或前进、地址栏回到刚看过的目录），就移动指针而不是再压
   * 一条。切换标签本身不改栈，只把 URL 同步到该标签的当前路径。 */
  useEffect(() => {
    const owner = navOwnerRef.current
    const ownedTabId = owner && owner.path === path ? owner.tabId : null
    if (ownedTabId !== null) navOwnerRef.current = null
    const tabId = ownedTabId ?? activeTabIdRef.current
    setTabs((current) => {
      let tabIndex = current.findIndex((tab) => tab.id === tabId)
      if (tabIndex < 0) {
        /* 归属标签在导航落地前已被关闭：退回当前激活标签，避免 URL 与
         * 激活标签脱节。 */
        tabIndex = current.findIndex((tab) => tab.id === activeTabIdRef.current)
        if (tabIndex < 0) return current
      }
      const tab = current[tabIndex]
      const history = tab.history
      if (history.stack[history.index] === path) return current
      const previous = history.index > 0 ? history.stack[history.index - 1] : null
      const next = history.index < history.stack.length - 1
        ? history.stack[history.index + 1]
        : null
      let updated: NavHistory
      if (path === previous) {
        updated = { ...history, index: history.index - 1 }
      } else if (path === next) {
        updated = { ...history, index: history.index + 1 }
      } else {
        const stack = [...history.stack.slice(0, history.index + 1), path]
        updated = { stack, index: stack.length - 1 }
      }
      const nextTabs = [...current]
      nextTabs[tabIndex] = { ...tab, history: updated }
      return nextTabs
    })
  }, [path])

  /* 前进/后退只负责导航；栈指针由上面的 path effect 根据「是否正好是前一项/
   * 后一项」移动，避免状态源提交次序造成重复压栈/双次移动。 */
  const goBack = useCallback(() => {
    const tab = tabsRef.current.find((item) => item.id === activeTabIdRef.current)
    if (!tab || tab.history.index <= 0) return
    goTo(tab.history.stack[tab.history.index - 1])
  }, [goTo])

  const goForward = useCallback(() => {
    const tab = tabsRef.current.find((item) => item.id === activeTabIdRef.current)
    if (!tab || tab.history.index >= tab.history.stack.length - 1) return
    goTo(tab.history.stack[tab.history.index + 1])
  }, [goTo])

  /* ---------- 目录标签页 ---------- */

  /* 切到某标签的当前路径：登记归属标签后再导航，路径 effect 只更新该标签。 */
  const showTabPath = useCallback((target: string, tabId: number) => {
    if (target === path) return
    navOwnerRef.current = { path: target, tabId }
    setSearchParams({ path: target })
  }, [path, setSearchParams])

  const activateTab = useCallback((id: number) => {
    const tab = tabsRef.current.find((item) => item.id === id)
    if (!tab) return
    if (id !== activeTabIdRef.current) setActiveTabId(id)
    showTabPath(tab.history.stack[tab.history.index], id)
  }, [showTabPath])

  /* 在当前（或指定）目录开一个新标签并激活；目标不是当前路径时登记归属，
   * 路径 effect 只把地址记到新标签自己的栈里。 */
  const addTabAt = useCallback((target: string) => {
    const normalized = normalizePath(target)
    const id = tabIdSeq.current
    tabIdSeq.current += 1
    setTabs((current) => [...current, { id, history: { stack: [normalized], index: 0 } }])
    setActiveTabId(id)
    if (normalized !== path) {
      navOwnerRef.current = { path: normalized, tabId: id }
      setSearchParams({ path: normalized })
    }
  }, [path, setSearchParams])

  /* Ctrl/Cmd+T：复制当前目录作为起点，新标签立即激活；URL 已经是这个路径，
   * 不需要额外导航。 */
  const newTab = useCallback(() => addTabAt(path), [addTabAt, path])

  /* 目录行/右键的「在新标签页打开」：新标签直接指向该目录。 */
  const openDirectoryInNewTab = useCallback((entry: FileEntry) => {
    addTabAt(joinPath(path, entry.name))
  }, [addTabAt, path])

  /* Ctrl/Cmd+W 与标签中键：关闭指定标签。关掉最后一个时保留一个位于 / 的
   * 新标签（永远至少一个标签）。关闭后台标签不改变当前地址。 */
  const closeTab = useCallback((id: number) => {
    const current = tabsRef.current
    const index = current.findIndex((item) => item.id === id)
    if (index < 0) return
    if (current.length === 1) {
      const freshId = tabIdSeq.current
      tabIdSeq.current += 1
      setTabs([{ id: freshId, history: { stack: ['/'], index: 0 } }])
      setActiveTabId(freshId)
      showTabPath('/', freshId)
      return
    }
    const remaining = current.filter((item) => item.id !== id)
    setTabs(remaining)
    if (id !== activeTabIdRef.current) return
    /* 优先激活右侧邻居，没有就回到左侧。 */
    const neighbor = remaining[Math.min(index, remaining.length - 1)]
    setActiveTabId(neighbor.id)
    showTabPath(neighbor.history.stack[neighbor.history.index], neighbor.id)
  }, [showTabPath])

  const toggleOne = useCallback((entry: FileEntry) => {
    setAnchor(entry.name)
    setSelected((current) => {
      const next = new Set(current)
      if (next.has(entry.name)) next.delete(entry.name)
      else next.add(entry.name)
      return next
    })
  }, [])

  const selectRow = useCallback((
    entry: FileEntry,
    modifiers: { shiftKey?: boolean; ctrlKey?: boolean; metaKey?: boolean },
  ) => {
    const { anchor, filtered } = selectionState.current
    if (modifiers.shiftKey && anchor) {
      const names = filtered.map((item) => item.name)
      const from = names.indexOf(anchor)
      const to = names.indexOf(entry.name)
      if (from >= 0 && to >= 0) {
        const [low, high] = from < to ? [from, to] : [to, from]
        setSelected(new Set(names.slice(low, high + 1)))
        return
      }
    }
    if (modifiers.ctrlKey || modifiers.metaKey) {
      toggleOne(entry)
      return
    }
    setAnchor(entry.name)
    setSelected(new Set([entry.name]))
  }, [toggleOne])

  const selectForKeyboard = useCallback(
    (entry: FileEntry, shiftKey: boolean) => selectRow(entry, { shiftKey }),
    [selectRow],
  )

  /* 旧后端（没有 `link_kind` 字段）的回退：目标是不是当前目录里已列出的目录
   * （链到目录时 Enter 应进入而不是开编辑器）。新后端的判断直接用 link_kind，
   * 指向目录外的软链目录也能进入。 */
  const symlinkTargetsKnownDir = useCallback((entry: FileEntry) => {
    const target = entry.link_target
    if (!target) return false
    const resolved = normalizePath(target.startsWith('/') ? target : joinPath(path, target))
    return entries.some(
      (item) => item.kind === 'dir' && joinPath(path, item.name) === resolved,
    )
  }, [entries, path])

  /* 行菜单/右键菜单共用的「目录类」判断，保证新标签入口两处一致。 */
  const entryIsDirLike = useCallback((entry: FileEntry) => (
    entry.kind === 'dir' ||
    entry.link_kind === 'dir' ||
    (entry.kind === 'symlink' && entry.link_kind === undefined && symlinkTargetsKnownDir(entry))
  ), [symlinkTargetsKnownDir])

  const openEditorFile = useCallback((full: string) => {
    setEditorPath(full)
    setWorkspaceOpen(true)
  }, [])

  /* 行菜单/右键/空白菜单共用：目录进入该目录，文件与其他条目用当前目录。
   * 多选时也只取触发菜单的那一条，不把选中集合误当成多个终端。 */
  const openTerminalForEntry = useCallback((entry: FileEntry) => {
    setTerminalCwd(entryIsDirLike(entry) ? joinPath(path, entry.name) : path)
  }, [entryIsDirLike, path])

  const openEntry = useCallback((entry: FileEntry) => {
    const full = joinPath(path, entry.name)
    if (entry.kind === 'dir') {
      goTo(full)
      return
    }
    if (entry.kind === 'symlink') {
      /* 字段缺失（旧后端）保留旧回退，混跑版本不退化为「一律开编辑器」。 */
      if (entry.link_kind === undefined) {
        if (!entry.link_target || !entry.access) return
        if (symlinkTargetsKnownDir(entry)) {
          goTo(full)
          return
        }
        openEditorFile(full)
        return
      }
      /* 断链、ELOOP、无权限：读写都只会得到错误，不动作。 */
      if (!entry.link_target || entry.link_kind === null) return
      if (entry.link_kind === 'dir') {
        goTo(full)
        return
      }
      if (entry.link_kind === 'file') {
        openEditorFile(full)
        return
      }
      toast.error('链接目标是设备/管道，不能在文件页打开')
      return
    }
    if (entry.kind === 'file') {
      openEditorFile(full)
      return
    }
    toast.error(`${kindLabel(entry.kind)}不能当文本编辑`)
  }, [path, goTo, openEditorFile, symlinkTargetsKnownDir])

  /* 鼠标单击选行；键盘 Enter 由行组件转到这里，改为「打开」。 */
  const onRowClick = useCallback((
    entry: FileEntry,
    event:
      | React.MouseEvent<HTMLElement>
      | React.KeyboardEvent<HTMLElement>,
  ) => {
    if (event.type === 'keydown') {
      openEntry(entry)
      return
    }
    selectRow(entry, event)
  }, [openEntry, selectRow])

  const toggleAll = useCallback((checked: boolean) => {
    setSelected(checked ? new Set(sorted.map((entry) => entry.name)) : new Set())
    setAnchor(null)
  }, [sorted])

  const downloadEntry = useCallback((entry: FileEntry) => {
    startDownload(joinPath(path, entry.name))
  }, [path])

  /* ---------- 目录大小（用户按需触发） ---------- */

  /* 行菜单/右键菜单的「计算大小」：只发这一行的 usage 请求，结果也只回填
   * 这一行；失败删除条目并 toast，行恢复原占位。请求按条目名去重/取消，
   * 目录或标签变化时由上面的 effect 统一 abort。 */
  const calcSize = useCallback((entry: FileEntry) => {
    if (entry.kind !== 'dir') return
    const scope = { tabId: activeTabIdRef.current, path: pathRef.current }
    const name = entry.name
    const full = joinPath(scope.path, name)
    usageRequests.current.get(name)?.abort()
    const controller = new AbortController()
    usageRequests.current.set(name, controller)
    setUsageState((current) => {
      const sameScope = current.tabId === scope.tabId && current.path === scope.path
      return {
        tabId: scope.tabId,
        path: scope.path,
        results: { ...(sameScope ? current.results : {}), [name]: { status: 'loading' } },
      }
    })
    fetchUsage(apiRef.current, full, controller.signal)
      .then((report) => {
        if (controller.signal.aborted) return
        setUsageState((current) => {
          if (current.tabId !== scope.tabId || current.path !== scope.path) return current
          return {
            ...current,
            results: { ...current.results, [name]: { status: 'done', report } },
          }
        })
      })
      .catch((error) => {
        if (controller.signal.aborted) return
        /* 已经切走目录/标签：不把旧目录的失败 toast 带进新页面。 */
        if (activeTabIdRef.current !== scope.tabId || pathRef.current !== scope.path) return
        setUsageState((current) => {
          if (current.tabId !== scope.tabId || current.path !== scope.path) return current
          if (!(name in current.results)) return current
          const results = { ...current.results }
          delete results[name]
          return { ...current, results }
        })
        toast.error('计算大小失败：' + errorText(error))
      })
      .finally(() => {
        if (usageRequests.current.get(name) === controller) usageRequests.current.delete(name)
      })
  }, [])

  /* ---------- 子目录递归搜索 ---------- */

  /* 回车才开始递归搜索：普通输入仍只过滤当前目录，避免每敲一个字扫全盘。
   * 进入搜索模式先清空选择：搜索结果是独立面板，批量/删除/重命名都按当前
   * 目录拼路径，不能作用在任意子目录的命中上。 */
  const startRecursiveSearch = useCallback(() => {
    if (!search.trim()) return
    setRecursiveSearch(true)
    setSelected(new Set())
    setAnchor(null)
    setRename(null)
    setContextMenu(null)
  }, [search])

  const exitRecursiveSearch = useCallback(() => {
    setRecursiveSearch(false)
    setSearch('')
    setSelected(new Set())
    setAnchor(null)
    setRename(null)
  }, [])

  const changeSearch = useCallback((value: string) => {
    setSearch(value)
    if (!value.trim()) setRecursiveSearch(false)
  }, [])

  const openSearchItem = useCallback((item: SearchItem) => {
    if (item.kind === 'dir') {
      goTo(item.path)
      return
    }
    if (item.kind === 'file') openEditorFile(item.path)
  }, [goTo, openEditorFile])

  /* 「所在目录」：普通导航；父目录正好是搜索根时退出搜索，直接显示列表。 */
  const openSearchParent = useCallback((item: SearchItem) => {
    const parent = parentPath(item.path)
    if (!parent) return
    if (parent === path) {
      setRecursiveSearch(false)
      setSearch('')
      setSelected(new Set())
      setAnchor(null)
      return
    }
    goTo(parent)
  }, [goTo, path])

  const downloadSearchItem = useCallback((item: SearchItem) => {
    startDownload(item.path)
  }, [])

  /* Esc：先关行内重命名，否则清空选中。焦点在行上时由 FilesTable 调用。 */
  const handleEscape = useCallback(() => {
    if (renameRef.current) {
      setRename(null)
      return
    }
    setSelected(new Set())
    setAnchor(null)
  }, [])

  /* ---------- 新建文件夹（内联） ---------- */

  function submitNewFolder() {
    if (newFolder.busy) return
    const invalid = invalidEntryName(newFolder.value.trim())
    if (invalid) {
      toast.error(invalid)
      return
    }
    const name = newFolder.value.trim()
    setNewFolder((current) => ({ ...current, busy: true }))
    void withReauth((options) => mkdirPath(api, joinPath(path, name), options), 'mkdir')
      .then(async () => {
        toast.success(`已新建文件夹 ${name}`)
        setNewFolder({ open: false, value: '', busy: false })
        await refresh()
      })
      .catch((error) => {
        toast.error('新建失败：' + errorText(error))
        setNewFolder((current) => ({ ...current, busy: false }))
      })
  }

  /* ---------- 重命名（行内） ---------- */

  const submitRename = useCallback(() => {
    const active = renameRef.current
    if (!active || active.busy) return
    const value = active.value.trim()
    const invalid = invalidEntryName(value)
    if (invalid) {
      toast.error(invalid)
      return
    }
    if (value === active.name) {
      setRename(null)
      return
    }
    const from = joinPath(path, active.name)
    setRename((current) => (current ? { ...current, busy: true } : current))
    void withReauth((options) => renamePath(api, from, joinPath(path, value), options), 'rename')
      .then(async () => {
        toast.success(`已重命名为 ${value}`)
        setRename(null)
        setSelected(new Set())
        await refresh()
      })
      .catch((error) => {
        toast.error('重命名失败：' + errorText(error))
        setRename((current) => (current ? { ...current, busy: false } : current))
      })
  }, [api, path, refresh])

  /* ---------- 删除 ---------- */

  const removeEntry = useCallback(async (entry: FileEntry) => {
    const directory = entry.kind === 'dir'
    const approved = await confirm({
      tone: 'danger',
      title: '删除 ' + entry.name,
      body: directory
        ? '这是一个目录，会连同其中所有内容被递归删除。这一步不可恢复。'
        : '文件会被永久删除。这一步不可恢复。',
      confirmLabel: '删除',
      requireText: entry.name,
    })
    if (!approved) return
    try {
      const stats = await withReauth((options) =>
        deletePath(api, joinPath(path, entry.name), entry.name, options),
        'delete',
      )
      toast.success(`已删除 ${entry.name}（${deleteStatsText(stats)}）`)
      setSelected((current) => {
        if (!current.has(entry.name)) return current
        const next = new Set(current)
        next.delete(entry.name)
        return next
      })
      await refresh()
    } catch (error) {
      toast.error('删除失败：' + errorText(error))
    }
  }, [api, confirm, path, refresh])

  async function removeSelected() {
    if (!selectedEntries.length) return
    const names = selectedEntries.map((entry) => entry.name)
    const preview = names.slice(0, 12)
    const approved = await confirm({
      tone: 'danger',
      title: `删除 ${selectedEntries.length} 项`,
      body: (
        <div className="flex flex-col gap-2">
          <span>这些条目会被永久删除，目录会递归删除，不可恢复：</span>
          <ul className="mono max-h-40 overflow-y-auto rounded border bg-card p-2 text-xs">
            {preview.map((name) => <li key={name} className="break-all">{name}</li>)}
            {names.length > preview.length ? <li>…还有 {names.length - preview.length} 项</li> : null}
          </ul>
        </div>
      ),
      confirmLabel: '删除',
      /* 批量删除统一输入「删除」；接口仍逐项校验各自的 basename。 */
      requireText: BATCH_DELETE_CONFIRM,
    })
    if (!approved) return
    let ok = 0
    const failures: string[] = []
    for (const entry of selectedEntries) {
      try {
        await withReauth((options) =>
          deletePath(api, joinPath(path, entry.name), entry.name, options),
          'delete',
        )
        ok += 1
      } catch (error) {
        failures.push(`${entry.name}：${errorText(error)}`)
      }
    }
    if (ok) toast.success(`已删除 ${ok} 项`)
    if (failures.length) toast.error(`有 ${failures.length} 项删除失败：${failures.slice(0, 3).join('；')}`)
    setSelected(new Set())
    setAnchor(null)
    await refresh()
  }

  /* 行操作的回调整包 memo：FilesTable 里每个 RowActions 都接收同一份引用，
   * 选中/过滤变化时 memo 能跳过没变的行。 */
  const changeRename = useCallback((value: string) => {
    setRename((current) => (current ? { ...current, value } : current))
  }, [])

  const cancelRename = useCallback(() => setRename(null), [])

  /** 属性/权限共用同一个标签对话框，只切换默认页签。 */
  const openProperties = useCallback((targets: FileEntry[], tab: PropertiesTab = 'general') => {
    setPropertiesTab(tab)
    setPropertiesTargets(targets)
  }, [])

  const rowActions = useMemo(() => ({
    onOpen: openEntry,
    onRename: (entry: FileEntry) => setRename({ name: entry.name, value: entry.name, busy: false }),
    onCopy: (entry: FileEntry) => setCopyState({ mode: 'single' as const, entries: [entry] }),
    onMove: (entry: FileEntry) => setMoveEntries(targetsForEntry(entry)),
    onChmod: (entry: FileEntry) => openProperties([entry], 'permissions'),
    onProperties: (entry: FileEntry) => openProperties(targetsForEntry(entry)),
    onOpenInNewTab: openDirectoryInNewTab,
    onOpenTerminal: openTerminalForEntry,
    canOpenInNewTab: entryIsDirLike,
    propertiesLabel,
    onCompress: (entry: FileEntry) => setCompressEntries([entry]),
    onExtract: (entry: FileEntry) => setExtractEntry(entry),
    onDelete: (entry: FileEntry) => { void removeEntry(entry) },
    onDownload: downloadEntry,
    onCalcSize: calcSize,
  }), [
    calcSize,
    downloadEntry,
    entryIsDirLike,
    openDirectoryInNewTab,
    openEntry,
    openProperties,
    openTerminalForEntry,
    propertiesLabel,
    removeEntry,
    targetsForEntry,
  ])

  /* ---------- 内部剪贴板 / 复制路径 ---------- */

  const updateClipboard = useCallback((next: FileClipboard | null) => {
    clipboardRef.current = next
    setClipboard(next)
  }, [])

  const stashClipboard = useCallback((mode: 'copy' | 'cut') => {
    if (!selectedEntries.length) return false
    updateClipboard({ mode, entries: selectedEntries, sourcePath: path })
    return true
  }, [path, selectedEntries, updateClipboard])

  const copyPathText = useCallback(async (targets: FileEntry[]) => {
    const text = targets.map((entry) => joinPath(path, entry.name)).join('\n')
    try {
      if (!navigator.clipboard || typeof navigator.clipboard.writeText !== 'function') {
        throw new Error('浏览器不支持剪贴板')
      }
      await navigator.clipboard.writeText(text)
      toast.info(targets.length > 1 ? `已复制 ${targets.length} 条路径` : '已复制路径')
    } catch (error) {
      toast.error('复制路径失败：' + errorText(error))
    }
  }, [path])

  /* 粘贴：复制用 /files/copy（overwrite=false），剪切用 /files/rename。
   * 目标已存在时由后端报错，绝不静默覆盖。剪切成功后从剪贴板移除成功的
   * 条目；全部失败时保留，方便处理后重试。 */
  const pasteClipboard = useCallback(async () => {
    const clip = clipboardRef.current
    if (!clip || !clip.entries.length) return
    let ok = 0
    const failed: FileEntry[] = []
    for (const entry of clip.entries) {
      const from = joinPath(clip.sourcePath, entry.name)
      const to = joinPath(path, entry.name)
      try {
        if (clip.mode === 'cut') {
          await withReauth((options) => renamePath(api, from, to, options), 'rename')
        } else {
          await withReauth((options) => copyPath(api, from, to, false, options), 'copy')
        }
        ok += 1
      } catch (error) {
        failed.push(entry)
        const message = `${entry.name}：${errorText(error)}`
        if (failed.length <= 3) toast.error(`粘贴失败：${message}`)
      }
    }
    if (ok) {
      toast.success(clip.mode === 'cut' ? `已移动 ${ok} 项` : `已复制 ${ok} 项`)
      await refresh()
    }
    if (clip.mode === 'cut') {
      updateClipboard(failed.length ? { ...clip, entries: failed } : null)
    }
  }, [api, path, refresh, updateClipboard, withReauth])

  /* ---------- 右键菜单 ---------- */

  const closeContextMenu = useCallback(() => setContextMenu(null), [])

  const openRowContextMenu = useCallback((entry: FileEntry, x: number, y: number) => {
    let targets: FileEntry[]
    if (selected.has(entry.name)) {
      targets = entries.filter((item) => selected.has(item.name))
      if (!targets.length) targets = [entry]
    } else {
      targets = [entry]
      setSelected(new Set([entry.name]))
      setAnchor(entry.name)
    }
    setContextMenu({ x, y, target: { kind: 'entry', entry, entries: targets } })
  }, [entries, selected])

  const openBlankContextMenu = useCallback((x: number, y: number) => {
    setContextMenu({ x, y, target: { kind: 'blank' } })
  }, [])

  function entryContextItems(target: {
    entry: FileEntry
    entries: FileEntry[]
  }): ContextMenuEntry[] {
    const { entry, entries: targets } = target
    const single = targets.length === 1
    const dirLike = entryIsDirLike(entry)
    const canOpen = single && (dirLike || canOpenAsFile(entry))
    const canDownload = single && canOpenAsFile(entry)
    const canExtract = single && canOpenAsFile(entry) && isArchive(entry.name)
    const multiLabel = `${targets.length} 项属性`
    const items: ContextMenuEntry[] = [
      {
        key: 'open',
        label: dirLike ? '打开' : '编辑',
        shortcut: 'Enter',
        disabled: !canOpen,
        onSelect: () => { if (single) openEntry(entry) },
      },
      {
        key: 'download',
        label: '下载',
        disabled: !canDownload,
        onSelect: () => { if (single) downloadEntry(entry) },
      },
      { key: 'sep-open', separator: true },
      {
        key: 'rename',
        label: '重命名',
        shortcut: 'F2',
        disabled: !single,
        onSelect: () => {
          if (single) setRename({ name: entry.name, value: entry.name, busy: false })
        },
      },
      ...(dirLike
        ? [{
            key: 'new-tab',
            label: '在新标签页打开',
            disabled: !single,
            onSelect: () => { if (single) openDirectoryInNewTab(entry) },
          } satisfies ContextMenuEntry]
        : []),
      {
        key: 'terminal',
        label: '在终端打开',
        onSelect: () => openTerminalForEntry(entry),
      },
      {
        key: 'copy',
        label: '复制到…',
        onSelect: () => setCopyState({ mode: single ? 'single' : 'batch', entries: targets }),
      },
      {
        key: 'move',
        label: '移动…',
        onSelect: () => setMoveEntries(targets),
      },
      {
        key: 'copy-path',
        label: '复制路径',
        onSelect: () => { void copyPathText(targets) },
      },
      {
        key: 'chmod',
        label: '权限',
        disabled: !single,
        onSelect: () => { if (single) openProperties([entry], 'permissions') },
      },
      {
        key: 'properties',
        label: single ? '属性' : multiLabel,
        onSelect: () => openProperties(targets),
      },
      ...(single && entry.kind === 'dir'
        ? [{
            key: 'calc-size',
            label: '计算大小',
            onSelect: () => calcSize(entry),
          } satisfies ContextMenuEntry]
        : []),
      {
        key: 'compress',
        label: '压缩…',
        onSelect: () => setCompressEntries(targets),
      },
    ]
    if (canExtract) {
      items.push({
        key: 'extract',
        label: '解压…',
        onSelect: () => setExtractEntry(entry),
      })
    }
    items.push(
      { key: 'sep-actions', separator: true },
      {
        key: 'delete',
        label: '删除',
        shortcut: 'Delete',
        destructive: true,
        onSelect: () => {
          if (single) void removeEntry(entry)
          else void removeSelected()
        },
      },
    )
    return items
  }

  function blankContextItems(): ContextMenuEntry[] {
    return [
      {
        key: 'new-folder',
        label: '新建文件夹',
        onSelect: () => {
          setSelected(new Set())
          setAnchor(null)
          setNewFolder({ open: true, value: '', busy: false })
        },
      },
      {
        key: 'new-file',
        label: '新建文件',
        onSelect: () => setNewFileOpen(true),
      },
      {
        key: 'upload',
        label: '上传',
        onSelect: () => uploadInput.current?.click(),
      },
      { key: 'sep-tools', separator: true },
      {
        key: 'refresh',
        label: '刷新',
        onSelect: () => { void listingQuery.refetch() },
      },
      {
        key: 'terminal',
        label: '在终端打开',
        onSelect: () => setTerminalCwd(path),
      },
      {
        key: 'select-all',
        label: '全选',
        shortcut: 'Ctrl/Cmd+A',
        disabled: !filtered.length,
        onSelect: () => toggleAll(true),
      },
      {
        key: 'hidden',
        label: showHidden ? '隐藏隐藏文件' : '显示隐藏文件',
        onSelect: () => setShowHidden((value) => !value),
      },
      { key: 'sep-paste', separator: true },
      {
        key: 'paste',
        label: '粘贴',
        shortcut: 'Ctrl/Cmd+V',
        disabled: !clipboard,
        onSelect: () => { void pasteClipboard() },
      },
    ]
  }

  const contextMenuItems = contextMenu
    ? contextMenu.target.kind === 'entry'
      ? entryContextItems(contextMenu.target)
      : blankContextItems()
    : []

  /* ---------- 键盘快捷键 ----------
   * 监听器只注册一次；每次渲染把最新状态放进 ref，避免闭包拿到旧选中。
   * 输入框/文本域/select/contenteditable、文件工作区、任何对话框打开时都不
   * 接管。↑↓/Home/End 与行上 Enter/Escape 仍由 FilesTable 自己处理。 */
  const shortcuts = useRef<ShortcutState | null>(null)
  shortcuts.current = {
    workspaceOpen,
    menuOpen: contextMenu !== null,
    renameOpen: rename !== null,
    searchMode: recursiveSearch,
    selected,
    selectedEntries,
    path,
    clipboard,
    openEntry,
    removeEntry,
    removeSelected: () => { void removeSelected() },
    setRename,
    toggleAll,
    stashClipboard,
    pasteClipboard: () => { void pasteClipboard() },
    goTo,
    goBack,
    goForward,
    refresh: () => { void listingQuery.refetch() },
    closeContextMenu,
    clearSelection: () => {
      setSelected(new Set())
      setAnchor(null)
    },
    newTab,
    closeTab: () => closeTab(activeTabId),
  }

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const s = shortcuts.current
      if (!s) return
      if (event.defaultPrevented || event.isComposing) return
      if (s.workspaceOpen) return
      if (document.querySelector('[data-slot="dialog-content"]')) return
      if (isTextEditingTarget(event.target)) return

      if (event.key === 'Escape') {
        if (s.menuOpen) {
          event.preventDefault()
          s.closeContextMenu()
          return
        }
        if (s.renameOpen) {
          event.preventDefault()
          s.setRename(null)
          return
        }
        if (s.selected.size) {
          event.preventDefault()
          s.clearSelection()
        }
        return
      }
      /* 菜单打开时只处理 Escape；其余按键留给菜单自己的键盘导航。 */
      if (s.menuOpen) return

      if (event.key === 'F5' && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey) {
        event.preventDefault()
        s.refresh()
        return
      }

      /* 与资源管理器一致：Alt+↑ 上级，Alt+←/→ 后退/前进。 */
      if (event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey) {
        if (event.key === 'ArrowUp') {
          const parent = parentPath(s.path)
          if (parent) {
            event.preventDefault()
            s.goTo(parent)
          }
        } else if (event.key === 'ArrowLeft') {
          event.preventDefault()
          s.goBack()
        } else if (event.key === 'ArrowRight') {
          event.preventDefault()
          s.goForward()
        }
        return
      }

      const mod = (event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey
      if (mod) {
        /* 标签页快捷键与剪贴板同一套监听；输入框/对话框/右键菜单/工作区
         * 已在上方提前返回，不会抢走它们自己的 Ctrl+T/W。 */
        if (event.key === 't' || event.key === 'T') {
          event.preventDefault()
          s.newTab()
        } else if (event.key === 'w' || event.key === 'W') {
          event.preventDefault()
          s.closeTab()
        } else if (event.key === 'c' || event.key === 'C') {
          if (s.stashClipboard('copy')) event.preventDefault()
        } else if (event.key === 'x' || event.key === 'X') {
          if (s.stashClipboard('cut')) event.preventDefault()
        } else if (event.key === 'v' || event.key === 'V') {
          if (s.clipboard) {
            event.preventDefault()
            s.pasteClipboard()
          }
        } else if (event.key === 'a' || event.key === 'A') {
          /* 搜索模式下表格被结果面板替代：不能对看不见的旧列表全选。 */
          event.preventDefault()
          if (!s.searchMode) s.toggleAll(true)
        }
        return
      }
      if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return

      const target = event.target instanceof Element ? event.target : null
      if (event.key === 'Delete') {
        if (s.searchMode || !s.selectedEntries.length) return
        event.preventDefault()
        if (s.selectedEntries.length === 1) void s.removeEntry(s.selectedEntries[0])
        else s.removeSelected()
        return
      }
      if (event.key === 'F2') {
        if (s.searchMode || s.selectedEntries.length !== 1) return
        event.preventDefault()
        const entry = s.selectedEntries[0]
        s.setRename({ name: entry.name, value: entry.name, busy: false })
        return
      }
      if (event.key === 'Enter') {
        /* 行上的 Enter 由 FilesTable 负责；按钮/链接保留自己的 Enter 行为。 */
        if (s.searchMode) return
        if (target?.closest('button, a, tr, [role="checkbox"], [role="menuitem"]')) return
        if (s.selectedEntries.length !== 1) return
        event.preventDefault()
        s.openEntry(s.selectedEntries[0])
        return
      }
      if (event.key === 'Backspace') {
        const parent = parentPath(s.path)
        if (!parent) return
        event.preventDefault()
        s.goTo(parent)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [])

  /* ---------- 拖拽上传 ---------- */

  const dragHasFiles = (event: React.DragEvent<HTMLDivElement>) =>
    Array.from(event.dataTransfer?.types ?? []).includes('Files')

  const onDragEnter = (event: React.DragEvent<HTMLDivElement>) => {
    if (!dragHasFiles(event)) return
    event.preventDefault()
    dragDepth.current += 1
    setDragActive(true)
  }

  const onDragOver = (event: React.DragEvent<HTMLDivElement>) => {
    if (!dragHasFiles(event)) return
    event.preventDefault()
    if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy'
  }

  const onDragLeave = (event: React.DragEvent<HTMLDivElement>) => {
    /* 有些浏览器在 dragleave 时已拿不到 types；只要 enter 计数仍 >0 就继续
     * 递减，避免覆盖层卡住。内部拖拽从未计数，不受影响。 */
    if (!dragHasFiles(event) && dragDepth.current === 0) return
    dragDepth.current = Math.max(0, dragDepth.current - 1)
    if (dragDepth.current === 0) setDragActive(false)
  }

  const onDrop = (event: React.DragEvent<HTMLDivElement>) => {
    if (!dragHasFiles(event)) return
    event.preventDefault()
    dragDepth.current = 0
    setDragActive(false)
    const files = Array.from(event.dataTransfer.files ?? [])
    if (files.length) void upload.add(files)
  }

  /* ---------- 页面本体 ---------- */

  const data = listingQuery.data
  const refreshing = listingQuery.isFetching
  const info = listingQuery.error ? fileErrorInfo(listingQuery.error) : null
  /* list 接口对不存在的目录已返回结构化 404（F-16b）；这里保留 hint/message
   * 识别，兼容旧版服务端与竞态里目录刚好被删的情况。 */
  const missingDirectory = Boolean(info) && (
    info?.status === 404 ||
    /路径不存在/.test(info?.message ?? '') ||
    /No such file or directory|Not a directory/.test(info?.hint ?? '')
  )
  const errorTitle = info?.status === 403
    ? '该路径受面板保护'
    : missingDirectory
      ? '目录不存在或已被删除'
      : '无法打开目录'

  return (
    <div
      className="relative flex flex-col gap-4"
      data-testid="files-page"
      onDragEnter={onDragEnter}
      onDragOver={onDragOver}
      onDragLeave={onDragLeave}
      onDrop={onDrop}
    >
      {dragActive ? (
        <div
          data-testid="files-drop-overlay"
          role="status"
          className="pointer-events-none absolute inset-0 z-30 flex items-center justify-center rounded-lg border-2 border-dashed border-primary bg-background/80 p-4 text-sm font-medium"
        >
          松开上传到 <span className="mono ml-1 break-all">{path}</span>
        </div>
      ) : null}
      <div className="sticky top-0 z-30 -mx-1 flex flex-col gap-2 rounded-xl border border-border/70 bg-background/95 p-1.5 shadow-sm backdrop-blur supports-[backdrop-filter]:bg-background/85">
        <DirectoryTabs
          tabs={directoryTabs}
          activeId={activeTabId}
          onSelect={activateTab}
          onClose={closeTab}
          onNew={newTab}
        />

        <FilesAddressBar
          path={path}
          canGoBack={navHistory.index > 0}
          canGoForward={navHistory.index < navHistory.stack.length - 1}
          onBack={goBack}
          onForward={goForward}
          onGo={goTo}
          onRefresh={() => void listingQuery.refetch()}
          refreshing={refreshing}
          search={search}
          onSearchChange={changeSearch}
          onSearchSubmit={startRecursiveSearch}
          recursiveSearch={recursiveSearch}
        />

        <FilesCommandBar
          selectedCount={selectedEntries.length}
          singleEntry={selectedEntries.length === 1 ? selectedEntries[0] : null}
          clipboardMode={clipboard?.mode ?? null}
          onNewFolderOpen={() => {
            setSelected(new Set())
            setAnchor(null)
            setNewFolder({ open: true, value: '', busy: false })
          }}
          onNewFileOpen={() => setNewFileOpen(true)}
          onUploadClick={() => uploadInput.current?.click()}
          onCut={() => stashClipboard('cut')}
          onCopy={() => stashClipboard('copy')}
          onPaste={() => void pasteClipboard()}
          onRename={() => {
            const entry = selectedEntries[0]
            if (entry) setRename({ name: entry.name, value: entry.name, busy: false })
          }}
          onDelete={() => void removeSelected()}
          onCopyPath={() => void copyPathText(selectedEntries)}
          onProperties={() => openProperties(selectedEntries)}
          onPermissions={() => openProperties(selectedEntries, 'permissions')}
          onCompress={() => setCompressEntries(selectedEntries)}
          onDownload={() => {
            const entry = selectedEntries[0]
            if (entry?.kind === 'file') downloadEntry(entry)
          }}
          onOpenTerminal={() => {
            const entry = selectedEntries[0]
            if (entry) openTerminalForEntry(entry)
          }}
          sort={sort}
          onSortChange={changeSortKey}
          onToggleSortDirection={toggleSortDirection}
          viewMode={viewMode}
          onViewModeChange={setViewMode}
          showHidden={showHidden}
          onToggleHidden={() => setShowHidden((value) => !value)}
          detailsOpen={detailsOpen}
          onToggleDetails={() => setDetailsOpen((value) => !value)}
          navOpen={navOpen}
          onToggleNav={() => setNavOpen((value) => !value)}
        />

        {newFolder.open ? (
          <div className="flex items-center gap-1 rounded-lg border bg-card px-2 py-1.5">
            <Input
              aria-label="新文件夹名"
              placeholder="文件夹名"
              className="h-8 min-w-0 flex-1"
              autoFocus
              value={newFolder.value}
              disabled={newFolder.busy}
              onChange={(event) =>
                setNewFolder((current) => ({ ...current, value: event.target.value }))
              }
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault()
                  submitNewFolder()
                } else if (event.key === 'Escape') {
                  event.preventDefault()
                  setNewFolder({ open: false, value: '', busy: false })
                }
              }}
            />
            <Button
              size="sm"
              variant="outline"
              disabled={newFolder.busy}
              onClick={submitNewFolder}
            >
              创建
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={newFolder.busy}
              onClick={() => setNewFolder({ open: false, value: '', busy: false })}
            >
              取消
            </Button>
          </div>
        ) : null}
      </div>

      <Input
        ref={uploadInput}
        type="file"
        multiple
        className="hidden"
        data-testid="files-upload-input"
        aria-label="选择上传文件"
        onChange={(event) => {
          const files = Array.from(event.target.files ?? [])
          event.target.value = ''
          if (files.length) void upload.add(files)
        }}
      />

      <UploadQueue
        tasks={upload.tasks}
        onPause={upload.pause}
        onResume={upload.resume}
        onRetry={upload.retry}
        onPrioritize={upload.prioritize}
        onCancel={upload.cancel}
        onRemove={upload.remove}
        onOverwrite={upload.overwrite}
        onSkip={upload.skip}
        onRename={upload.rename}
        onClearFinished={upload.clearFinished}
      />

      {listingQuery.isError && data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的数据</AlertTitle>
          <AlertDescription>{errorText(listingQuery.error)}</AlertDescription>
        </Alert>
      ) : null}

      {!data && listingQuery.isPending ? LIST_SKELETON : null}

      {!data && listingQuery.isError && info ? (
        <Card className="gap-0 py-0">
          <div className="p-4">
            <Alert variant={info.status === 403 ? 'warning' : 'destructive'}>
              <AlertTitle>{errorTitle}</AlertTitle>
              <AlertDescription>
                <p className="mono break-all">{path}</p>
                {info.message !== errorTitle ? <p className="mt-1">{info.message}</p> : null}
                {info.hint ? <p className="mt-1">{info.hint}</p> : null}
              </AlertDescription>
              <AlertAction>
                <span className="flex gap-1">
                  {parentPath(path) ? (
                    <Button
                      size="sm"
                      variant="outline"
                      onClick={() => goTo(parentPath(path) || '/')}
                    >
                      返回上级
                    </Button>
                  ) : null}
                  <Button size="sm" variant="outline" onClick={() => void listingQuery.refetch()}>
                    <RefreshCwIcon data-icon="inline-start" />
                    重试
                  </Button>
                </span>
              </AlertAction>
            </Alert>
          </div>
        </Card>
      ) : null}

      {data && !recursiveSearch ? (
        <div className="flex min-w-0 items-start gap-3">
          {navOpen ? (
            <FilesNavPane
              path={path}
              onGo={goTo}
              homeDirs={homeDirs}
              className="sticky top-40 hidden min-[1440px]:flex"
            />
          ) : null}
          <div className="@container min-w-0 flex-1">
          <div
            className={cn(
              'relative grid min-w-0 gap-3',
              detailsOpen && '@min-[940px]:grid-cols-[minmax(0,1fr)_300px]',
            )}
          >
          <div className="min-w-0">
            {viewMode === 'list' ? (
              <FilesTable
                path={path}
                listing={data}
                entries={sorted}
                search={deferredSearch}
                selected={selected}
                sort={sort}
                usage={usageResults}
                onSortChange={changeSort}
                onRowClick={onRowClick}
                onSelectMany={setSelected}
                onSelect={selectForKeyboard}
                onEscape={handleEscape}
                onToggleOne={toggleOne}
                onToggleAll={toggleAll}
                onOpen={openEntry}
                onRowContextMenu={openRowContextMenu}
                onBlankContextMenu={openBlankContextMenu}
                rename={rename}
                onRenameChange={changeRename}
                onRenameSubmit={submitRename}
                onRenameCancel={cancelRename}
                actions={rowActions}
              />
            ) : (
              <FilesGrid
                path={path}
                entries={sorted}
                selected={selected}
                onRowClick={onRowClick}
                onSelectMany={setSelected}
                onOpen={openEntry}
                onRowContextMenu={openRowContextMenu}
                onBlankContextMenu={openBlankContextMenu}
                onEscape={handleEscape}
                rename={rename}
                onRenameChange={changeRename}
                onRenameSubmit={submitRename}
                onRenameCancel={cancelRename}
                onToggleOne={toggleOne}
                actions={rowActions}
              />
            )}
          </div>
          {detailsOpen ? (
            <div
              className={cn(
                'absolute top-0 right-0 z-20 w-[min(300px,calc(100vw-2rem))] min-w-0 flex-col gap-3 shadow-lg @min-[940px]:shadow-none',
                selectedEntries.length === 1
                  ? 'flex @min-[940px]:sticky @min-[940px]:top-40 @min-[940px]:flex @min-[940px]:w-auto @min-[940px]:self-start'
                  : 'hidden @min-[940px]:sticky @min-[940px]:top-40 @min-[940px]:flex @min-[940px]:w-auto @min-[940px]:self-start',
              )}
            >
              <FileDetailsPane
                path={path}
                entry={selectedEntries.length === 1 ? selectedEntries[0] : null}
                fallbackAccess={data?.access}
                onOpen={openEntry}
                onProperties={(entry) => openProperties([entry])}
                onClose={() => setDetailsOpen(false)}
              />
              <div className="hidden @min-[940px]:block">
                <FileShortcutsCard />
              </div>
            </div>
          ) : null}
          </div>
          </div>
        </div>
      ) : null}

      {data && !recursiveSearch ? (
        <FileStatusBar
          items={sorted.length}
          selected={selected.size}
          viewMode={viewMode}
        />
      ) : null}

      {recursiveSearch ? (
        <SearchResults
          api={api}
          root={path}
          query={search}
          onOpenItem={openSearchItem}
          onOpenParent={openSearchParent}
          onDownload={downloadSearchItem}
          onExit={exitRecursiveSearch}
        />
      ) : null}

      {confirmDialog}

      {contextMenu ? (
        <FilesContextMenu
          x={contextMenu.x}
          y={contextMenu.y}
          label={contextMenu.target.kind === 'entry' ? '文件操作' : '目录操作'}
          items={contextMenuItems}
          onClose={closeContextMenu}
        />
      ) : null}

      <NewFileDialog
        open={newFileOpen}
        currentPath={path}
        onOpenChange={setNewFileOpen}
        onDone={() => void refresh()}
      />

      <CopyDialog
        open={copyState !== null}
        mode={copyState?.mode ?? 'single'}
        currentPath={path}
        entries={copyState?.entries ?? []}
        onOpenChange={(open) => { if (!open) setCopyState(null) }}
        onDone={() => void refresh()}
      />

      <MoveDialog
        open={moveEntries !== null}
        currentPath={path}
        entries={moveEntries ?? []}
        onOpenChange={(open) => { if (!open) setMoveEntries(null) }}
        onDone={() => {
          setSelected(new Set())
          setAnchor(null)
          void refresh()
        }}
      />

      <PropertiesDialog
        open={propertiesTargets !== null}
        currentPath={path}
        entries={propertiesTargets ?? []}
        fallbackAccess={data?.access}
        initialTab={propertiesTab}
        onOpenChange={(open) => { if (!open) setPropertiesTargets(null) }}
        onDone={() => void refresh()}
      />

      <CompressDialog
        open={compressEntries !== null}
        currentPath={path}
        entries={compressEntries ?? []}
        onOpenChange={(open) => { if (!open) setCompressEntries(null) }}
      />

      <ExtractDialog
        open={extractEntry !== null}
        currentPath={path}
        entry={extractEntry}
        onOpenChange={(open) => { if (!open) setExtractEntry(null) }}
      />

      <FileWorkspace
        open={workspaceOpen}
        initialPath={editorPath}
        pagePath={path}
        onOpenChange={(open) => {
          setWorkspaceOpen(open)
          if (!open) {
            setEditorPath(null)
            setEditorAccess(null)
          }
        }}
        onActivePathChange={setEditorPath}
        onAccessChange={setEditorAccess}
        onSaved={() => void refresh()}
        nginxPlaybook={nginx.playbook}
        onPreviewNginx={() => setRunNginxOpen(true)}
      />

      <PlaybookRunDialog
        open={runNginxOpen}
        playbook={nginx.playbook}
        mode="dry"
        onOpenChange={setRunNginxOpen}
        onFinished={() => void refresh()}
      />

      {terminalCwd !== null ? (
        <Suspense
          fallback={
            <div
              role="status"
              className="fixed inset-0 z-50 flex items-center justify-center bg-background/80 text-sm text-ink-3"
            >
              正在加载终端…
            </div>
          }
        >
          <TerminalDialog
            open
            cwd={terminalCwd}
            onOpenChange={(open) => { if (!open) setTerminalCwd(null) }}
          />
        </Suspense>
      ) : null}
    </div>
  )
}
