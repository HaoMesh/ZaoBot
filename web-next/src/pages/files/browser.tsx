/* 文件页的浏览器：命令栏、地址栏、左侧导航、表格、网格与行操作菜单。
 *
 * 列策略沿用 M14-07c：桌面不横向滚动、操作列可见；375 由 DataTable 的
 * overflow-x-auto 容器内部滚动（表格 minWidth 760）。第一列 sticky 40vw。
 * 名称单元格自己处理截断（目录 `/`、软链 `→ 目标`），勾选框放在名称列里，
 * 这样首列 sticky 的仍是名称而不是一个空的勾选列。 */

import type React from 'react'
import { Fragment, memo, useCallback, useEffect, useRef, useState } from 'react'
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  ArrowUpIcon,
  CheckIcon,
  ClipboardPasteIcon,
  CopyIcon,
  EyeIcon,
  FileIcon,
  FileTextIcon,
  FolderIcon,
  FolderOpenIcon,
  FolderPlusIcon,
  HardDriveIcon,
  HomeIcon,
  KeyboardIcon,
  LayoutGridIcon,
  LinkIcon,
  ListIcon,
  Loader2Icon,
  MoreHorizontalIcon,
  PencilIcon,
  RefreshCwIcon,
  ScissorsIcon,
  SearchIcon,
  Settings2Icon,
  SlidersHorizontalIcon,
  SquareTerminalIcon,
  Trash2Icon,
  UploadIcon,
  XIcon,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Badge } from '@/components/ui/badge'
import { KeyValue } from '@/components/key-value'
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbLink,
  BreadcrumbList,
  BreadcrumbSeparator,
} from '@/components/ui/breadcrumb'
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { cn } from '@/lib/utils'
import { toast } from '@/lib/toast'
import {
  archiveFormatOf,
  breadcrumbs,
  canOpenAsFile,
  downloadUrl,
  entryNameParts,
  FILES_LIST_LIMIT,
  formatMode,
  formatMtime,
  formatSize,
  imagePreviewInfo,
  invalidAbsolutePath,
  joinPath,
  kindLabel,
  normalizePath,
  parentPath,
  type FileEntry,
  type Listing,
  type UsageState,
} from '@/lib/files'
import { FileTypeIcon } from './file-icon'
import { isTextEditingTarget } from './context-menu'

export interface RenameState {
  name: string
  value: string
  busy: boolean
}

export interface NewFolderState {
  open: boolean
  value: string
  busy: boolean
}

/** 列表 / 大图标网格。 */
export type FilesViewMode = 'list' | 'grid'

/* ---------------- 列排序 ---------------- */

export type SortKey = 'name' | 'size' | 'mode' | 'owner' | 'mtime'
export type SortDirection = 'asc' | 'desc'

export interface SortState {
  key: SortKey
  direction: SortDirection
}

/* 固定 en 规则（含数字自然序），避免测试/服务端默认 locale 不同导致列表顺序漂移。
 * 目录优先在 sortFileEntries 里单独处理，和升降序无关。 */
const NAME_COLLATOR = new Intl.Collator('en', { numeric: true, sensitivity: 'variant' })

function compareEntries(key: SortKey, a: FileEntry, b: FileEntry): number {
  switch (key) {
    case 'name':
      return NAME_COLLATOR.compare(a.name, b.name)
    case 'size':
      return a.size - b.size
    case 'mode':
      return (a.mode & 0o7777) - (b.mode & 0o7777)
    case 'owner':
      /* 列展示 uid:gid，先比 uid，再比 gid。 */
      return a.uid - b.uid || a.gid - b.gid
    case 'mtime':
      return a.mtime - b.mtime
  }
}

/** 排当前已加载/过滤后的列表：目录始终在前，同级内按当前列排序；
 * 值相同时用名称升序收尾，保证顺序稳定。 */
export function sortFileEntries(entries: FileEntry[], sort: SortState): FileEntry[] {
  const sign = sort.direction === 'asc' ? 1 : -1
  const rank = (entry: FileEntry) => (entry.kind === 'dir' ? 0 : 1)
  return [...entries].sort((a, b) => {
    const group = rank(a) - rank(b)
    if (group) return group
    const primary = compareEntries(sort.key, a, b)
    if (primary) return primary * sign
    return NAME_COLLATOR.compare(a.name, b.name)
  })
}

const SORT_LABELS: Record<SortKey, string> = {
  name: '名称',
  size: '大小',
  mode: '权限/用户',
  owner: '所有者',
  mtime: '修改时间',
}

function ariaSortFor(key: SortKey, sort: SortState): 'ascending' | 'descending' | 'none' {
  if (sort.key !== key) return 'none'
  return sort.direction === 'asc' ? 'ascending' : 'descending'
}

interface SortHeaderProps {
  sortKey: SortKey
  sort: SortState
  onSort: (key: SortKey) => void
  align?: 'end'
}

/** 表头排序按钮：真 button（名称列与全选 checkbox 并列，不嵌套），
 * ▲/▼ 只做视觉提示（aria-hidden），方向由 th 的 aria-sort 表达。 */
function SortHeader({ sortKey, sort, onSort, align }: SortHeaderProps) {
  const active = sort.key === sortKey
  return (
    <button
      type="button"
      className={cn(
        'inline-flex items-center gap-1 rounded px-1 py-0.5 hover:bg-card focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary',
        align === 'end' && 'justify-end',
      )}
      onClick={() => onSort(sortKey)}
    >
      {SORT_LABELS[sortKey]}
      <span aria-hidden="true" className="w-[1em] text-center">
        {active ? (sort.direction === 'asc' ? '▲' : '▼') : ''}
      </span>
    </button>
  )
}

export interface RowActionsProps {
  entry: FileEntry
  currentPath: string
  /** roving tabindex：只有当前行的行内操作参与 Tab 序列。 */
  rowActive: boolean
  onMenuClose: () => void
  onOpen: (entry: FileEntry) => void
  onRename: (entry: FileEntry) => void
  onCopy: (entry: FileEntry) => void
  onMove: (entry: FileEntry) => void
  onChmod: (entry: FileEntry) => void
  onProperties: (entry: FileEntry) => void
  onOpenInNewTab: (entry: FileEntry) => void
  /** 在当前目录（目录条目则是该目录）打开终端对话框。 */
  onOpenTerminal: (entry: FileEntry) => void
  /** 页面提供的统一判断：真目录、软链目录，以及旧后端的已知目录软链。 */
  canOpenInNewTab: (entry: FileEntry) => boolean
  /** 行菜单里的「属性」文案：多选时由页面改成「N 项属性」。 */
  propertiesLabel: (entry: FileEntry) => string
  onCompress: (entry: FileEntry) => void
  onExtract: (entry: FileEntry) => void
  onDelete: (entry: FileEntry) => void
  onDownload: (entry: FileEntry) => void
  /** 目录行「计算大小」：按需请求 usage，结果只回填该行。 */
  onCalcSize: (entry: FileEntry) => void
}

/* 2000 行大目录里每行挂一个 Radix DropdownMenu 会让首屏/清空过滤多花约 0.9 s
 * （本机 jsdom 基准：2000 行 1093 ms，换成普通按钮 235 ms）。这里只给当前打开
 * 菜单的那一行挂 Radix；其余行是 FileRow 里的一个原生按钮。 */
export const RowActions = memo(function RowActions({
  entry,
  rowActive,
  onMenuClose,
  onOpen,
  onRename,
  onCopy,
  onMove,
  onChmod,
  onProperties,
  onOpenInNewTab,
  onOpenTerminal,
  canOpenInNewTab,
  propertiesLabel,
  onCompress,
  onExtract,
  onDelete,
  onDownload,
  onCalcSize,
}: RowActionsProps) {
  /* 与双击/Enter 同一判断：软链跟随 target 后是文件才给「编辑/下载」。
   * 软链目录用双击/Enter 进入，不再从菜单误走编辑器；断链与设备/管道不给。 */
  const canOpen = canOpenAsFile(entry)
  const canDownload = canOpen
  const canExtract = canOpen && archiveFormatOf(entry.name) !== null
  const isDirLike = canOpenInNewTab(entry)
  return (
    <DropdownMenu
      open
      onOpenChange={(open) => {
        if (!open) onMenuClose()
      }}
    >
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          size="icon-sm"
          className="size-[28px] max-[959px]:size-[36px]"
          aria-label={'操作：' + entry.name}
          aria-haspopup="menu"
          tabIndex={rowActive ? 0 : -1}
        >
          <MoreHorizontalIcon />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-44">
        <DropdownMenuGroup>
          {canOpen ? (
            <DropdownMenuItem onSelect={() => onOpen(entry)}>编辑</DropdownMenuItem>
          ) : null}
          {canDownload ? (
            <DropdownMenuItem onSelect={() => onDownload(entry)}>下载</DropdownMenuItem>
          ) : null}
          <DropdownMenuItem onSelect={() => onRename(entry)}>重命名</DropdownMenuItem>
          {isDirLike ? (
            <DropdownMenuItem onSelect={() => onOpenInNewTab(entry)}>在新标签页打开</DropdownMenuItem>
          ) : null}
          <DropdownMenuItem onSelect={() => onOpenTerminal(entry)}>在终端打开</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => onCopy(entry)}>复制到…</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => onMove(entry)}>移动…</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => onChmod(entry)}>权限</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => onProperties(entry)}>{propertiesLabel(entry)}</DropdownMenuItem>
          {entry.kind === 'dir' ? (
            <DropdownMenuItem onSelect={() => onCalcSize(entry)}>计算大小</DropdownMenuItem>
          ) : null}
          <DropdownMenuItem onSelect={() => onCompress(entry)}>压缩…</DropdownMenuItem>
          {canExtract ? (
            <DropdownMenuItem onSelect={() => onExtract(entry)}>解压…</DropdownMenuItem>
          ) : null}
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem variant="destructive" onSelect={() => onDelete(entry)}>
          删除
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
})

/* 快捷键说明：放在右侧栏，和详情一起构成固定分栏。 */
const FILE_SHORTCUTS = [
  { keys: 'Enter', label: '打开 / 编辑' },
  { keys: 'F2', label: '重命名' },
  { keys: 'Delete', label: '删除选中项' },
  { keys: 'Ctrl/Cmd+A', label: '全选当前结果' },
  { keys: 'Ctrl/Cmd+C / X / V', label: '复制 / 剪切 / 粘贴' },
  { keys: 'Ctrl/Cmd+T / W', label: '新建 / 关闭目录标签' },
  { keys: 'Ctrl/Cmd+L', label: '编辑地址栏' },
  { keys: 'Alt+↑ / ← / →', label: '上级 / 后退 / 前进' },
  { keys: 'F5', label: '刷新当前目录' },
  { keys: 'Space', label: '切换当前行选择' },
  { keys: 'Shift+↑ / ↓', label: '从锚点扩选' },
] as const

export function FileShortcutsCard() {
  return (
    <aside aria-label="快捷键说明" className="min-w-0 rounded-lg border bg-card p-3">
      <div className="flex items-center gap-2">
        <KeyboardIcon className="size-4 text-ink-3" aria-hidden="true" />
        <h2 className="text-sm font-medium">快捷键</h2>
      </div>
      <dl className="mt-2 flex flex-col gap-1.5">
        {FILE_SHORTCUTS.map((item) => (
          <div key={item.keys} className="flex items-baseline justify-between gap-3 text-xs">
            <dt className="text-ink-2">{item.label}</dt>
            <dd className="mono max-w-[62%] rounded bg-muted px-1.5 py-0.5 text-right text-[11px] break-words text-ink-3">{item.keys}</dd>
          </div>
        ))}
      </dl>
    </aside>
  )
}

/* ---------------- 命令栏与地址栏 ---------------- */

export interface FilesCommandBarProps {
  selectedCount: number
  singleEntry: FileEntry | null
  clipboardMode: 'copy' | 'cut' | null
  onNewFolderOpen: () => void
  onNewFileOpen: () => void
  onUploadClick: () => void
  onCut: () => void
  onCopy: () => void
  onPaste: () => void
  onRename: () => void
  onDelete: () => void
  onCopyPath: () => void
  onProperties: () => void
  onPermissions: () => void
  onCompress: () => void
  onDownload: () => void
  onOpenTerminal: () => void
  sort: SortState
  onSortChange: (key: SortKey) => void
  onToggleSortDirection: () => void
  viewMode: FilesViewMode
  onViewModeChange: (mode: FilesViewMode) => void
  showHidden: boolean
  onToggleHidden: () => void
  detailsOpen: boolean
  onToggleDetails: () => void
  navOpen: boolean
  onToggleNav: () => void
}

const COMMAND_BAR_BUTTON = 'gap-1.5 text-ink-2 max-[860px]:px-2'

export function FilesCommandBar({
  selectedCount,
  singleEntry,
  clipboardMode,
  onNewFolderOpen,
  onNewFileOpen,
  onUploadClick,
  onCut,
  onCopy,
  onPaste,
  onRename,
  onDelete,
  onCopyPath,
  onProperties,
  onPermissions,
  onCompress,
  onDownload,
  onOpenTerminal,
  sort,
  onSortChange,
  onToggleSortDirection,
  viewMode,
  onViewModeChange,
  showHidden,
  onToggleHidden,
  detailsOpen,
  onToggleDetails,
  navOpen,
  onToggleNav,
}: FilesCommandBarProps) {
  const hasSelection = selectedCount > 0
  const single = selectedCount === 1 && singleEntry !== null
  const singleFile = singleEntry?.kind === 'file'

  return (
    <div
      data-testid="files-command-bar"
      className="flex min-w-0 items-center gap-0.5 overflow-x-auto rounded-lg border bg-card px-1 py-1"
    >
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button variant="ghost" size="sm" className={COMMAND_BAR_BUTTON} aria-label="新建">
            <FolderPlusIcon data-icon="inline-start" />
            <span className="max-[860px]:sr-only">新建</span>
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="w-40">
          <DropdownMenuItem onSelect={onNewFolderOpen}>新建文件夹</DropdownMenuItem>
          <DropdownMenuItem onSelect={onNewFileOpen}>新建文件</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>

      <Button variant="ghost" size="sm" className={COMMAND_BAR_BUTTON} onClick={onUploadClick}>
        <UploadIcon data-icon="inline-start" />
        <span className="max-[860px]:sr-only">上传</span>
      </Button>

      <span className="mx-1 h-6 w-px shrink-0 bg-border" aria-hidden="true" />

      <Button
        variant="ghost"
        size="sm"
        className={COMMAND_BAR_BUTTON}
        disabled={!hasSelection}
        onClick={onCut}
      >
        <ScissorsIcon data-icon="inline-start" />
        <span className="max-[860px]:sr-only">剪切</span>
      </Button>
      <Button
        variant="ghost"
        size="sm"
        className={COMMAND_BAR_BUTTON}
        disabled={!hasSelection}
        onClick={onCopy}
      >
        <CopyIcon data-icon="inline-start" />
        <span className="max-[860px]:sr-only">复制</span>
      </Button>
      <Button
        variant="ghost"
        size="sm"
        className={COMMAND_BAR_BUTTON}
        disabled={!clipboardMode}
        title={clipboardMode === 'cut' ? '粘贴（移动）' : clipboardMode === 'copy' ? '粘贴（复制）' : '剪贴板为空'}
        onClick={onPaste}
      >
        <ClipboardPasteIcon data-icon="inline-start" />
        <span className="max-[860px]:sr-only">粘贴</span>
      </Button>

      <span className="mx-1 h-6 w-px shrink-0 bg-border" aria-hidden="true" />

      <Button
        variant="ghost"
        size="sm"
        className={COMMAND_BAR_BUTTON}
        disabled={!single}
        onClick={onRename}
      >
        <PencilIcon data-icon="inline-start" />
        <span className="max-[860px]:sr-only">重命名</span>
      </Button>
      <Button
        variant="ghost"
        size="sm"
        className={cn(COMMAND_BAR_BUTTON, 'text-danger disabled:text-ink-3')}
        disabled={!hasSelection}
        onClick={onDelete}
      >
        <Trash2Icon data-icon="inline-start" />
        <span className="max-[860px]:sr-only">删除</span>
      </Button>

      <span className="mx-1 h-6 w-px shrink-0 bg-border" aria-hidden="true" />

      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button variant="ghost" size="sm" className={COMMAND_BAR_BUTTON} aria-label="排序">
            <SlidersHorizontalIcon data-icon="inline-start" />
            <span className="max-[860px]:sr-only">排序</span>
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="w-44">
          <DropdownMenuLabel>排序方式</DropdownMenuLabel>
          {(['name', 'mtime', 'size'] as const).map((key) => (
            <DropdownMenuItem key={key} onSelect={() => onSortChange(key)}>
              <CheckIcon className={sort.key === key ? 'opacity-100' : 'opacity-0'} />
              {SORT_LABELS[key]}
            </DropdownMenuItem>
          ))}
          <DropdownMenuSeparator />
          <DropdownMenuItem onSelect={onToggleSortDirection}>
            {sort.direction === 'asc' ? '当前：升序，改为降序' : '当前：降序，改为升序'}
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>

      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button variant="ghost" size="sm" className={COMMAND_BAR_BUTTON} aria-label="查看">
            <EyeIcon data-icon="inline-start" />
            <span className="max-[860px]:sr-only">查看</span>
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="w-52">
          <DropdownMenuLabel>布局</DropdownMenuLabel>
          <DropdownMenuItem onSelect={() => onViewModeChange('list')}>
            <ListIcon className={viewMode === 'list' ? 'opacity-100' : 'opacity-0'} />
            列表
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={() => onViewModeChange('grid')}>
            <LayoutGridIcon className={viewMode === 'grid' ? 'opacity-100' : 'opacity-0'} />
            大图标
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuCheckboxItem checked={detailsOpen} onCheckedChange={onToggleDetails}>
            详细信息窗格
          </DropdownMenuCheckboxItem>
          <DropdownMenuCheckboxItem checked={navOpen} onCheckedChange={onToggleNav}>
            导航窗格
          </DropdownMenuCheckboxItem>
          <DropdownMenuCheckboxItem checked={showHidden} onCheckedChange={onToggleHidden}>
            显示隐藏文件
          </DropdownMenuCheckboxItem>
        </DropdownMenuContent>
      </DropdownMenu>

      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button variant="ghost" size="sm" className={COMMAND_BAR_BUTTON} aria-label="更多操作">
            <MoreHorizontalIcon data-icon="inline-start" />
            <span className="max-[860px]:sr-only">更多</span>
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="w-48">
          <DropdownMenuItem disabled={!hasSelection} onSelect={onCopyPath}>
            <CopyIcon />
            复制路径
          </DropdownMenuItem>
          <DropdownMenuItem disabled={!hasSelection} onSelect={onProperties}>
            <FileTextIcon />
            属性
          </DropdownMenuItem>
          <DropdownMenuItem disabled={!hasSelection} onSelect={onPermissions}>
            <Settings2Icon />
            权限
          </DropdownMenuItem>
          <DropdownMenuItem disabled={!hasSelection} onSelect={onCompress}>
            <FolderOpenIcon />
            压缩
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem disabled={!singleFile} onSelect={onDownload}>
            <FileIcon />
            下载
          </DropdownMenuItem>
          <DropdownMenuItem disabled={!single} onSelect={onOpenTerminal}>
            <SquareTerminalIcon />
            在终端打开
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>

      <span className="ml-auto shrink-0 pr-1 text-xs text-ink-3">
        {hasSelection ? `已选择 ${selectedCount} 项` : ''}
      </span>
    </div>
  )
}

export interface FilesAddressBarProps {
  path: string
  canGoBack: boolean
  canGoForward: boolean
  onBack: () => void
  onForward: () => void
  onGo: (path: string) => void
  onRefresh: () => void
  refreshing: boolean
  search: string
  onSearchChange: (value: string) => void
  onSearchSubmit: () => void
  recursiveSearch: boolean
}

export function FilesAddressBar({
  path,
  canGoBack,
  canGoForward,
  onBack,
  onForward,
  onGo,
  onRefresh,
  refreshing,
  search,
  onSearchChange,
  onSearchSubmit,
  recursiveSearch,
}: FilesAddressBarProps) {
  const parent = parentPath(path)
  const crumbs = breadcrumbs(path)
  const [editing, setEditing] = useState(false)
  const [address, setAddress] = useState(path)

  useEffect(() => {
    setAddress(path)
    setEditing(false)
  }, [path])

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (document.querySelector('[data-slot="dialog-content"]')) return
      if (isTextEditingTarget(event.target)) return
      if (
        (event.ctrlKey || event.metaKey) &&
        !event.altKey &&
        !event.shiftKey &&
        event.key.toLowerCase() === 'l'
      ) {
        event.preventDefault()
        setEditing(true)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [])

  function submitAddress() {
    const invalid = invalidAbsolutePath(address)
    if (invalid) {
      toast.error(invalid)
      return
    }
    const target = normalizePath(address)
    setEditing(false)
    if (target !== path) onGo(target)
  }

  return (
    <div
      data-testid="files-address-bar"
      className="flex min-w-0 flex-wrap items-center gap-1 rounded-lg border bg-card px-2 py-1.5"
    >
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="后退"
        disabled={!canGoBack}
        onClick={onBack}
      >
        <ArrowLeftIcon />
      </Button>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="前进"
        disabled={!canGoForward}
        onClick={onForward}
      >
        <ArrowRightIcon />
      </Button>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="上级"
        disabled={!parent}
        onClick={() => parent && onGo(parent)}
      >
        <ArrowUpIcon />
      </Button>

      <div className="flex h-8 min-w-0 flex-1 items-center rounded-md border bg-background px-1 max-[639px]:w-full max-[639px]:flex-none">
        {editing ? (
          <Input
            aria-label="地址栏"
            autoFocus
            spellCheck={false}
            className="mono h-7 border-0 bg-transparent px-1 shadow-none focus-visible:ring-0"
            value={address}
            onChange={(event) => setAddress(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault()
                submitAddress()
              } else if (event.key === 'Escape') {
                event.preventDefault()
                setAddress(path)
                setEditing(false)
              }
            }}
            onBlur={() => {
              setAddress(path)
              setEditing(false)
            }}
          />
        ) : (
          <>
            <Breadcrumb className="min-w-0 flex-1 overflow-x-auto">
              <BreadcrumbList className="flex-nowrap whitespace-nowrap">
                {crumbs.map((crumb, index) => (
                  <Fragment key={crumb.path}>
                    {index > 0 ? <BreadcrumbSeparator /> : null}
                    <BreadcrumbItem>
                      <BreadcrumbLink asChild>
                        <button
                          type="button"
                          className="mono max-w-[22ch] truncate rounded px-1 py-0.5 hover:bg-muted"
                          title={crumb.path}
                          aria-current={index === crumbs.length - 1 ? 'page' : undefined}
                          onClick={() => onGo(crumb.path)}
                        >
                          {crumb.label}
                        </button>
                      </BreadcrumbLink>
                    </BreadcrumbItem>
                  </Fragment>
                ))}
              </BreadcrumbList>
            </Breadcrumb>
            <button
              type="button"
              aria-label="编辑地址"
              title="编辑地址（Ctrl/Cmd+L）"
              className="ml-1 flex size-6 shrink-0 items-center justify-center rounded text-ink-3 hover:bg-muted hover:text-ink"
              onClick={() => setEditing(true)}
            >
              <PencilIcon className="size-3.5" />
            </button>
          </>
        )}
      </div>

      <div className="flex h-8 min-w-0 items-center gap-1 rounded-md border bg-background px-1.5 max-[639px]:flex-1">
        <SearchIcon className="size-3.5 shrink-0 text-ink-3" aria-hidden="true" />
        <Input
          aria-label={recursiveSearch ? '搜索子目录文件名' : '搜索当前目录'}
          placeholder={recursiveSearch ? '搜索子目录…' : '搜索（回车包含子目录）'}
          className="h-7 w-40 min-w-0 border-0 bg-transparent px-0 shadow-none focus-visible:ring-0 max-[639px]:w-28"
          value={search}
          onChange={(event) => onSearchChange(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && search.trim()) {
              event.preventDefault()
              onSearchSubmit()
            }
          }}
        />
        {search ? (
          <button
            type="button"
            aria-label="清空搜索"
            className="flex size-5 shrink-0 items-center justify-center rounded text-ink-3 hover:bg-muted hover:text-ink"
            onClick={() => onSearchChange('')}
          >
            <XIcon className="size-3" />
          </button>
        ) : null}
      </div>

      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="刷新"
        disabled={refreshing}
        onClick={onRefresh}
      >
        {refreshing ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
      </Button>
    </div>
  )
}

/* ---------------- 左侧导航 ---------------- */

const NAV_PLACES = [
  { label: '主目录', path: '/root', icon: HomeIcon },
  { label: '用户目录', path: '/home', icon: FolderIcon },
  { label: '网站', path: '/var/www', icon: FolderOpenIcon },
  { label: '配置', path: '/etc', icon: Settings2Icon },
  { label: '日志', path: '/var/log', icon: FileTextIcon },
  { label: '临时文件', path: '/tmp', icon: FolderIcon },
] as const

function navActive(path: string, target: string): boolean {
  return target === '/' ? path === '/' : path === target || path.startsWith(target + '/')
}

export function FilesNavPane({
  path,
  onGo,
  homeDirs = [],
  className,
}: {
  path: string
  onGo: (path: string) => void
  /** /home 下真实存在的用户目录；由页面查询后传入，最多 8 个。 */
  homeDirs?: Array<{ label: string; path: string }>
  className?: string
}) {
  return (
    <aside
      data-testid="files-nav"
      aria-label="导航窗格"
      className={cn('w-52 shrink-0 flex-col gap-4 rounded-lg border bg-card p-2', className)}
    >
      <div>
        <p className="px-2 py-1 text-[11px] font-medium tracking-wide text-ink-3">快速访问</p>
        <nav className="flex flex-col gap-0.5" aria-label="快速访问">
          {NAV_PLACES.map((item) => {
            const Icon = item.icon
            const active = navActive(path, item.path)
            return (
              <button
                key={item.path}
                type="button"
                aria-current={active ? 'page' : undefined}
                className={cn(
                  'flex h-8 items-center gap-2 rounded-md px-2 text-left text-sm text-ink-2 hover:bg-muted',
                  active && 'bg-accent-ui font-medium text-primary',
                )}
                onClick={() => onGo(item.path)}
              >
                <Icon className="size-4 shrink-0" aria-hidden="true" />
                <span className="truncate">{item.label}</span>
              </button>
            )
          })}
        </nav>
      </div>
      {homeDirs.length ? (
        <div>
          <p className="px-2 py-1 text-[11px] font-medium tracking-wide text-ink-3">用户主目录</p>
          <nav className="flex flex-col gap-0.5" aria-label="用户主目录">
            {homeDirs.map((item) => {
              const active = navActive(path, item.path)
              return (
                <button
                  key={item.path}
                  type="button"
                  aria-current={active ? 'page' : undefined}
                  className={cn(
                    'flex h-8 items-center gap-2 rounded-md px-2 text-left text-sm text-ink-2 hover:bg-muted',
                    active && 'bg-accent-ui font-medium text-primary',
                  )}
                  title={item.path}
                  onClick={() => onGo(item.path)}
                >
                  <FolderIcon className="size-4 shrink-0" aria-hidden="true" />
                  <span className="truncate">{item.label}</span>
                </button>
              )
            })}
          </nav>
        </div>
      ) : null}
      <div>
        <p className="px-2 py-1 text-[11px] font-medium tracking-wide text-ink-3">此电脑</p>
        <nav className="flex flex-col gap-0.5" aria-label="此电脑">
          <button
            type="button"
            aria-current={path === '/' ? 'page' : undefined}
            className={cn(
              'flex h-8 items-center gap-2 rounded-md px-2 text-left text-sm text-ink-2 hover:bg-muted',
              path === '/' && 'bg-accent-ui font-medium text-primary',
            )}
            onClick={() => onGo('/')}
          >
            <HardDriveIcon className="size-4 shrink-0" aria-hidden="true" />
            <span className="truncate">文件系统</span>
          </button>
        </nav>
      </div>
    </aside>
  )
}

/* ---------------- 状态栏 ---------------- */

export function FileStatusBar({
  items,
  selected,
  viewMode,
}: {
  items: number
  selected: number
  viewMode: FilesViewMode
}) {
  return (
    <div
      data-testid="files-status"
      className="sticky bottom-0 z-20 flex items-center justify-between gap-3 border-t bg-card px-2 py-1.5 text-xs text-ink-3"
    >
      <span>{items} 个项目</span>
      <span className="flex items-center gap-3">
        {selected > 0 ? <span>已选择 {selected} 项</span> : null}
        <span>{viewMode === 'list' ? '列表' : '大图标'}</span>
      </span>
    </div>
  )
}

/* ---------------- 表格 ---------------- */

export interface FilesTableProps {
  path: string
  listing: Listing
  entries: FileEntry[]
  search: string
  selected: Set<string>
  sort: SortState
  /** 目录行按需统计结果：键是条目名；只有用户触发过的行有值，失败会删除。 */
  usage?: Record<string, UsageState>
  onSortChange: (key: SortKey) => void
  onRowClick: (
    entry: FileEntry,
    event:
      | React.MouseEvent<HTMLElement>
      | React.KeyboardEvent<HTMLElement>,
  ) => void
  /** 框选：一次写入整组名称；不传时框选只更新高亮不落选择。 */
  onSelectMany?: (names: Set<string>) => void
  /** 键盘导航用：裸方向键单选；Shift+方向键从锚点扩选。 */
  onSelect: (entry: FileEntry, shiftKey: boolean) => void
  onEscape: () => void
  onToggleOne: (entry: FileEntry) => void
  onToggleAll: (checked: boolean) => void
  onOpen: (entry: FileEntry) => void
  /* 右键菜单：行上选中后打开条目菜单；空白处打开目录菜单。 */
  onRowContextMenu?: (entry: FileEntry, x: number, y: number) => void
  onBlankContextMenu?: (x: number, y: number) => void
  rename: RenameState | null
  onRenameChange: (value: string) => void
  onRenameSubmit: () => void
  onRenameCancel: () => void
  actions: Omit<
    RowActionsProps,
    'entry' | 'currentPath' | 'rowActive' | 'onMenuClose'
  >
}

const INTERACTIVE = 'button,a,input,select,textarea,label,summary,[role="menuitem"],[role="checkbox"]'

function isInteractiveTarget(target: EventTarget | null): boolean {
  return target instanceof Element && Boolean(target.closest(INTERACTIVE))
}

/* ---------------- 资源管理器式框选 ---------------- */

export interface MarqueeRect {
  left: number
  top: number
  width: number
  height: number
}

/** 两个视口矩形是否相交；导出给单测，不依赖 DOMRect。 */
export function marqueeIntersects(a: MarqueeRect, b: MarqueeRect): boolean {
  return a.left < b.left + b.width
    && a.left + a.width > b.left
    && a.top < b.top + b.height
    && a.top + a.height > b.top
}

function normalizedRect(x1: number, y1: number, x2: number, y2: number): MarqueeRect {
  return {
    left: Math.min(x1, x2),
    top: Math.min(y1, y2),
    width: Math.abs(x2 - x1),
    height: Math.abs(y2 - y1),
  }
}

/**
 * 在空白处按下并拖动时框选 `[data-file-name]` 元素。
 *
 * - 从行/网格项/按钮/输入框按下不接管，交给原有单击/双击；
 * - Ctrl/Cmd 按下时在已有选择上追加，否则从空集开始；
 * - 位移小于 4px 视为普通空白单击，清空选择；
 * - 覆盖层用 fixed 视口坐标，不依赖列表滚动容器。
 */
export function useMarqueeSelection(
  containerRef: React.RefObject<HTMLElement | null>,
  selected: Set<string>,
  onSelectMany?: (names: Set<string>) => void,
) {
  const [rect, setRect] = useState<MarqueeRect | null>(null)
  const selectedRef = useRef(selected)
  selectedRef.current = selected
  const selectRef = useRef(onSelectMany)
  selectRef.current = onSelectMany
  const gesture = useRef<{
    startX: number
    startY: number
    base: Set<string>
    moved: boolean
  } | null>(null)
  const listeners = useRef<{ move: (event: PointerEvent) => void; up: () => void } | null>(null)

  const cleanup = useCallback(() => {
    if (listeners.current) {
      window.removeEventListener('pointermove', listeners.current.move)
      window.removeEventListener('pointerup', listeners.current.up)
      window.removeEventListener('pointercancel', listeners.current.up)
      listeners.current = null
    }
  }, [])

  const onMove = useCallback((event: PointerEvent) => {
    const current = gesture.current
    if (!current) return
    const dx = event.clientX - current.startX
    const dy = event.clientY - current.startY
    if (!current.moved && Math.abs(dx) + Math.abs(dy) < 4) return
    current.moved = true
    const box = normalizedRect(current.startX, current.startY, event.clientX, event.clientY)
    setRect(box)
    const hits = new Set(current.base)
    const nodes = containerRef.current?.querySelectorAll<HTMLElement>('[data-file-name]') ?? []
    for (const node of nodes) {
      const name = node.dataset.fileName
      if (!name) continue
      const r = node.getBoundingClientRect()
      if (marqueeIntersects(box, { left: r.left, top: r.top, width: r.width, height: r.height })) {
        hits.add(name)
      }
    }
    selectRef.current?.(hits)
  }, [containerRef])

  const onUp = useCallback(() => {
    const current = gesture.current
    gesture.current = null
    setRect(null)
    cleanup()
    if (current && !current.moved && current.base.size === 0) {
      selectRef.current?.(new Set())
    }
    if (current?.moved && typeof document !== 'undefined') {
      /* 框选从行/网格项上开始时，pointerup 后浏览器还会补一个 click；
       * 吞掉这一次，避免它把整组选择覆盖成单个条目。 */
      const swallow = (event: MouseEvent) => {
        event.preventDefault()
        event.stopPropagation()
      }
      document.addEventListener('click', swallow, true)
      window.setTimeout(() => document.removeEventListener('click', swallow, true), 0)
    }
  }, [cleanup])

  const onPointerDown = useCallback((event: React.PointerEvent<HTMLElement>) => {
    if (event.button !== 0 || event.pointerType === 'touch') return
    const target = event.target
    if (!(target instanceof Element)) return
    if (target.closest('thead,button,a,input,select,textarea,label,[role="menuitem"]')) {
      return
    }
    const base = event.ctrlKey || event.metaKey ? new Set(selectedRef.current) : new Set<string>()
    gesture.current = {
      startX: event.clientX,
      startY: event.clientY,
      base,
      moved: false,
    }
    setRect(normalizedRect(event.clientX, event.clientY, event.clientX, event.clientY))
    listeners.current = { move: onMove, up: onUp }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
    window.addEventListener('pointercancel', onUp)
  }, [onMove, onUp])

  useEffect(() => () => {
    cleanup()
    gesture.current = null
  }, [cleanup])

  const overlay = rect ? (
    <div
      data-testid="files-marquee"
      aria-hidden="true"
      className="pointer-events-none fixed z-[60] border border-primary/70 bg-primary/10"
      style={{ left: rect.left, top: rect.top, width: rect.width, height: rect.height }}
    />
  ) : null

  return { rect, overlay, onPointerDown }
}

/* 列样式与 DataTable（M14-07c）逐类对齐；这里不用 DataTable 是因为它每行都
 * 现场建单元格，2000 行时无法按行 memo（见文件头性能说明）。 */
const HEAD_CLASS = 'h-9 border-b bg-muted px-3 text-xs font-semibold whitespace-nowrap text-ink-2'
const HEAD_STICKY = 'sticky left-0 z-[1] bg-muted max-[639px]:w-[40vw]'
const CELL_CLASS = 'h-[40px] border-b px-3 py-0 align-middle whitespace-nowrap'
const CELL_STICKY = 'sticky left-0 z-[1] bg-card max-[639px]:w-[40vw]'
const NAME_FLEX = 'w-[40%] max-w-0 max-[959px]:max-w-none max-[639px]:w-[40vw]'
/* 行内单元格的类名是固定拼接，不走 cn/twMerge：2000 行 × 6 格时这是 1.2 万次
 * tailwind-merge 调用，在长任务里很显眼。 */
const NAME_CELL = `${CELL_CLASS} ${CELL_STICKY} ${NAME_FLEX}`
const SIZE_CELL = `${CELL_CLASS} num w-[84px] text-right`
const MODE_USER_CELL = `${CELL_CLASS} w-[150px]`
const MTIME_CELL = `${CELL_CLASS} num w-[126px] text-right`
const ACTIONS_CELL = `${CELL_CLASS} w-[92px]`
const ROW_CLASS = 'h-[40px] cursor-pointer border-b transition-colors hover:bg-muted/50 has-aria-expanded:bg-muted/50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary'

function iconFor(entry: FileEntry) {
  if (entry.kind === 'dir') return FolderIcon
  if (entry.kind === 'symlink') return LinkIcon
  return FileIcon
}

/** 列表只展示能确定的用户名：root 固定映射；其它 uid 不猜名字。 */
export function ownerLabel(entry: Pick<FileEntry, 'uid' | 'gid'>): string {
  if (entry.uid === 0) return 'root'
  return entry.uid === entry.gid ? String(entry.uid) : `${entry.uid}:${entry.gid}`
}

/** 行内「计算大小」的悬停说明：files/dirs/errors/truncated 都要能读到。 */
function usageTitle(state: UsageState): string {
  if (state.status === 'loading') return '正在统计目录大小…'
  const { report } = state
  const parts = [`${report.files} 个文件 / ${report.dirs} 个目录`]
  if (report.errors > 0) parts.push(`${report.errors} 项无法读取`)
  if (report.truncated) parts.push('达到统计上限，结果可能不完整')
  return parts.join('；')
}

interface NameCellProps {
  entry: FileEntry
  path: string
  active: boolean
  rename: RenameState | null
  onRenameChange: (value: string) => void
  onRenameSubmit: () => void
  onRenameCancel: () => void
}

/* 名称列单独 memo：选中/过滤导致表格重渲染时，只有真的变了的那几行更新。 */
const NameCell = memo(function NameCell({
  entry,
  path,
  active,
  rename,
  onRenameChange,
  onRenameSubmit,
  onRenameCancel,
}: NameCellProps) {
  const Icon = iconFor(entry)
  const parts = entryNameParts(entry)
  if (rename) {
    return (
      <div className="flex min-w-0 items-center gap-1">
        <Input
          aria-label="新名称"
          className="mono h-6 min-w-0 flex-1"
          autoFocus
          tabIndex={active ? 0 : -1}
          value={rename.value}
          disabled={rename.busy}
          onChange={(event) => onRenameChange(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {
              event.preventDefault()
              onRenameSubmit()
            } else if (event.key === 'Escape') {
              event.preventDefault()
              onRenameCancel()
            }
          }}
        />
        <Button
          size="icon-xs"
          variant="outline"
          aria-label="确认重命名"
          tabIndex={active ? 0 : -1}
          disabled={rename.busy}
          onClick={onRenameSubmit}
        >
          <CheckIcon />
        </Button>
        <Button
          size="icon-xs"
          variant="ghost"
          aria-label="取消重命名"
          tabIndex={active ? 0 : -1}
          disabled={rename.busy}
          onClick={onRenameCancel}
        >
          <XIcon />
        </Button>
      </div>
    )
  }
  return (
    <div className="flex min-w-0 items-center gap-2">
      <Icon className="size-3.5 shrink-0 text-ink-3" aria-hidden="true" />
      <span className="min-w-0 truncate" title={joinPath(path, entry.name)}>
        <span className="mono">{parts.base}</span>
        {parts.suffix ? (
          <span className={parts.tone === 'danger' ? 'text-danger' : 'text-ink-3'}>
            {' '}{parts.suffix}
          </span>
        ) : null}
      </span>
    </div>
  )
})

interface FileRowProps {
  entry: FileEntry
  path: string
  selected: boolean
  active: boolean
  menuOpen: boolean
  rename: RenameState | null
  /** 该行目录的按需统计；undefined 时保持原来的大小占位。 */
  usage?: UsageState
  onRowClick: FilesTableProps['onRowClick']
  onOpen: (entry: FileEntry) => void
  onRenameChange: (value: string) => void
  onRenameSubmit: () => void
  onRenameCancel: () => void
  onMenuOpen: (name: string) => void
  onMenuClose: () => void
  onRowContextMenu?: (entry: FileEntry, x: number, y: number) => void
  actions: FilesTableProps['actions']
}

/* 一行一个 memo：选中、菜单、行内重命名都只影响相关行。 */
const FileRow = memo(function FileRow({
  entry,
  path,
  selected,
  active,
  menuOpen,
  rename,
  usage,
  onRowClick,
  onOpen,
  onRenameChange,
  onRenameSubmit,
  onRenameCancel,
  onMenuOpen,
  onMenuClose,
  onRowContextMenu,
  actions,
}: FileRowProps) {
  return (
    <tr
      aria-selected={selected}
      data-file-row="true"
      data-file-name={entry.name}
      tabIndex={active ? 0 : -1}
      className={selected ? ROW_CLASS + ' bg-muted/60' : ROW_CLASS}
      onClick={(event) => {
        if (isInteractiveTarget(event.target)) return
        onRowClick(entry, event)
      }}
      onDoubleClick={(event) => {
        if (isInteractiveTarget(event.target)) return
        onOpen(entry)
      }}
      onContextMenu={(event) => {
        if (!onRowContextMenu || isTextEditingTarget(event.target)) return
        event.preventDefault()
        onRowContextMenu(entry, event.clientX, event.clientY)
      }}
      onKeyDown={(event) => {
        if (event.key !== 'Enter' || event.target !== event.currentTarget) return
        event.preventDefault()
        onRowClick(entry, event)
      }}
    >
      <td className={NAME_CELL}>
        <NameCell
          entry={entry}
          path={path}
          active={active}
          rename={rename}
          onRenameChange={onRenameChange}
          onRenameSubmit={onRenameSubmit}
          onRenameCancel={onRenameCancel}
        />
      </td>
      <td className={SIZE_CELL} title={usage ? usageTitle(usage) : undefined}>
        {usage
          ? usage.status === 'loading'
            ? <span className="text-ink-3">计算中…</span>
            : formatSize(usage.report.bytes)
          : formatSize(entry.size, entry.kind)}
      </td>
      <td className={MODE_USER_CELL}>
        <span className="inline-flex min-w-0 items-baseline gap-2">
          <span className="mono">{formatMode(entry.mode)}</span>
          <span className="truncate text-ink-3" title={`${entry.uid}:${entry.gid}`}>{ownerLabel(entry)}</span>
        </span>
      </td>
      <td className={MTIME_CELL}>{formatMtime(entry.mtime)}</td>
      <td className={ACTIONS_CELL}>
        {menuOpen ? (
          <RowActions
            entry={entry}
            currentPath={path}
            rowActive={active}
            onMenuClose={onMenuClose}
            {...actions}
          />
        ) : (
          <Button
            variant="ghost"
            size="icon-sm"
            className="size-[28px] max-[959px]:size-[36px]"
            aria-label={'操作：' + entry.name}
            aria-haspopup="menu"
            aria-expanded={false}
            tabIndex={active ? 0 : -1}
            onClick={() => onMenuOpen(entry.name)}
          >
            <MoreHorizontalIcon />
          </Button>
        )}
      </td>
    </tr>
  )
})

/* ---------------- 详细信息窗格 ---------------- */

function accessLabel(access: FileEntry['access'] | string | null | undefined): string {
  switch (access) {
    case 'free':
      return '可读写'
    case 'host_config':
      return '宿主配置'
    case 'readonly':
      return '只读'
    case 'forbidden':
      return '禁止访问'
    default:
      return '未知'
  }
}

export interface FileDetailsPaneProps {
  path: string
  entry: FileEntry | null
  fallbackAccess?: string | null
  onOpen: (entry: FileEntry) => void
  onProperties: (entry: FileEntry) => void
  onClose?: () => void
}

/** Windows 资源管理器式右侧详细信息：单击条目即时更新，不打开对话框。 */
export function FileDetailsPane({ path, entry, fallbackAccess, onOpen, onProperties, onClose }: FileDetailsPaneProps) {
  if (!entry) {
    return (
      <aside
        aria-label="详细信息"
        className="flex min-h-[220px] flex-col items-center justify-center gap-2 rounded-lg border bg-card p-4 text-center text-sm text-ink-3"
      >
        <FolderIcon className="size-8 opacity-40" aria-hidden="true" />
        <p>选择一个文件或文件夹查看详细信息</p>
      </aside>
    )
  }
  const full = joinPath(path, entry.name)
  const access = entry.access ?? fallbackAccess
  const image = entry.kind === 'file' ? imagePreviewInfo(entry.name) : null
  return (
    <aside aria-label="详细信息" className="flex min-w-0 flex-col gap-3 rounded-lg border bg-card p-3 shadow-sm">
      <div className="flex min-w-0 items-start gap-3">
        {image ? (
          <img
            src={downloadUrl(full)}
            alt=""
            className="size-14 shrink-0 rounded-md border object-cover"
            draggable={false}
          />
        ) : (
          <FileTypeIcon name={entry.name} className="size-12 shrink-0" />
        )}
        <div className="min-w-0">
          <p className="break-all text-sm font-medium">{entry.name}</p>
          <p className="mono mt-0.5 line-clamp-2 break-all text-[11px] text-ink-3" title={full}>
            {full}
          </p>
          <div className="mt-1 flex flex-wrap gap-1">
            <Badge variant="neutral">{kindLabel(entry.kind)}</Badge>
            <Badge variant={access === 'forbidden' ? 'danger' : access === 'readonly' ? 'warn' : 'outline'}>
              {accessLabel(access)}
            </Badge>
          </div>
        </div>
      </div>
      <KeyValue
        items={[
          { k: '类型', v: kindLabel(entry.kind) },
          { k: '大小', v: entry.kind === 'dir' ? '—' : formatSize(entry.size) },
          { k: '修改时间', v: formatMtime(entry.mtime) },
          { k: '权限', v: formatMode(entry.mode), mono: true },
          { k: '所有者', v: ownerLabel(entry), mono: true },
          ...(entry.link_target ? [{ k: '软链目标', v: entry.link_target, mono: true }] : []),
        ]}
      />
      <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" onClick={() => onOpen(entry)}>
          {entry.kind === 'dir' ? '打开' : '编辑'}
        </Button>
        <Button size="sm" variant="outline" onClick={() => onProperties(entry)}>
          属性
        </Button>
        {onClose ? (
          <Button size="sm" variant="ghost" className="ml-auto" aria-label="关闭详细信息" onClick={onClose}>
            <XIcon />
          </Button>
        ) : null}
      </div>
    </aside>
  )
}

/* ---------------- 大缩略图网格 ---------------- */

function GridThumb({ name }: { name: string }) {
  const [failed, setFailed] = useState(false)
  if (failed) return <FileTypeIcon name={name} className="size-14" />
  return (
    <img
      src={downloadUrl(name)}
      alt=""
      loading="lazy"
      draggable={false}
      onError={() => setFailed(true)}
      className="size-14 rounded-md border object-cover"
    />
  )
}

export interface FilesGridProps {
  path: string
  entries: FileEntry[]
  selected: Set<string>
  onRowClick: FilesTableProps['onRowClick']
  onOpen: (entry: FileEntry) => void
  onSelectMany?: (names: Set<string>) => void
  onRowContextMenu?: (entry: FileEntry, x: number, y: number) => void
  onBlankContextMenu?: (x: number, y: number) => void
  onEscape: () => void
  rename: RenameState | null
  onRenameChange: (value: string) => void
  onRenameSubmit: () => void
  onRenameCancel: () => void
  onToggleOne: (entry: FileEntry) => void
  actions: FilesTableProps['actions']
}

/** 大缩略图视图：图标/图片预览 + 名称；右键菜单与列表一致。 */
export function FilesGrid({
  path,
  entries,
  selected,
  onRowClick,
  onOpen,
  onSelectMany,
  onRowContextMenu,
  onBlankContextMenu,
  onEscape,
  rename,
  onRenameChange,
  onRenameSubmit,
  onRenameCancel,
  onToggleOne,
}: FilesGridProps) {
  const gridRef = useRef<HTMLDivElement>(null)
  const marquee = useMarqueeSelection(gridRef, selected, onSelectMany)
  return (
    <div
      ref={gridRef}
      role="listbox"
      aria-label="文件"
      aria-multiselectable="true"
      data-testid="files-grid"
      className={cn('relative grid gap-2 rounded-lg border bg-card p-3 [grid-template-columns:repeat(auto-fill,minmax(118px,1fr))]', marquee.rect && 'select-none')}
      onClick={(event) => {
        if (
          event.target instanceof Element &&
          event.target.closest(
            '[data-file-name], button, a, input, [role="menu"], [role="menuitem"], [role="menuitemcheckbox"], [role="menuitemradio"]',
          )
        ) return
        onEscape()
      }}
      onPointerDown={marquee.onPointerDown}
      onKeyDown={(event) => {
        if (event.key === 'Escape') {
          event.preventDefault()
          onEscape()
        }
      }}
      onContextMenu={(event) => {
        if (event.target instanceof Element && event.target.closest('[data-file-name]')) return
        if (!onBlankContextMenu) return
        event.preventDefault()
        onBlankContextMenu(event.clientX, event.clientY)
      }}
    >
      {marquee.overlay}
      {entries.map((entry) => {
        const full = joinPath(path, entry.name)
        const active = selected.has(entry.name)
        const renaming = rename?.name === entry.name
        return (
          <div
            key={entry.name}
            role="option"
            aria-selected={active}
            tabIndex={0}
            data-file-name={entry.name}
            className={cn(
              'group relative flex min-w-0 cursor-pointer flex-col items-center gap-2 rounded-lg border p-2 outline-none transition-colors',
              'hover:bg-muted/50 focus-visible:ring-2 focus-visible:ring-primary',
              active ? 'border-primary bg-accent-ui' : 'border-transparent',
            )}
            onClick={(event) => {
              if (isInteractiveTarget(event.target)) return
              onRowClick(entry, event)
            }}
            onDoubleClick={(event) => {
              if (isInteractiveTarget(event.target)) return
              onOpen(entry)
            }}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault()
                onOpen(entry)
              } else if (event.key === ' ') {
                event.preventDefault()
                onToggleOne(entry)
              }
            }}
            onContextMenu={(event) => {
              if (isTextEditingTarget(event.target)) return
              event.preventDefault()
              onRowContextMenu?.(entry, event.clientX, event.clientY)
            }}
          >
            {renaming ? (
              <div className="flex w-full min-w-0 items-center gap-1">
                <Input
                  aria-label="新名称"
                  className="mono h-7 min-w-0 flex-1"
                  autoFocus
                  value={rename.value}
                  disabled={rename.busy}
                  onChange={(event) => onRenameChange(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault()
                      onRenameSubmit()
                    } else if (event.key === 'Escape') {
                      event.preventDefault()
                      onRenameCancel()
                    }
                  }}
                />
                <Button size="icon-xs" variant="outline" aria-label="确认重命名" disabled={rename.busy} onClick={onRenameSubmit}>
                  <CheckIcon />
                </Button>
              </div>
            ) : (
              <>
                {entry.kind === 'file' && imagePreviewInfo(entry.name) ? (
                  <GridThumb name={full} />
                ) : (
                  <FileTypeIcon name={entry.name} className="size-14" />
                )}
                <span className="line-clamp-2 w-full break-words text-center text-xs" title={full}>
                  {entry.name}
                </span>
              </>
            )}
            <div className="absolute top-1 right-1 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
              <Button
                variant="ghost"
                size="icon-xs"
                aria-label={'操作：' + entry.name}
                onClick={(event) => {
                  event.stopPropagation()
                  onRowContextMenu?.(entry, event.clientX, event.clientY)
                }}
              >
                <MoreHorizontalIcon />
              </Button>
            </div>
          </div>
        )
      })}
      {entries.length === 0 ? (
        <p className="col-span-full py-8 text-center text-sm text-ink-3">这个目录是空的</p>
      ) : null}
    </div>
  )
}


export function FilesTable({
  path,
  listing,
  entries,
  search,
  selected,
  sort,
  usage,
  onSortChange,
  onRowClick,
  onSelectMany,
  onSelect,
  onEscape,
  onToggleOne,
  onOpen,
  onRowContextMenu,
  onBlankContextMenu,
  rename,
  onRenameChange,
  onRenameSubmit,
  onRenameCancel,
  actions,
}: FilesTableProps) {
  const wrapRef = useRef<HTMLDivElement>(null)
  /* 同一时刻只挂一个行操作菜单（Radix）：2000 个 DropdownMenu 是首屏长任务的大头。 */
  const [menuName, setMenuName] = useState<string | null>(null)
  /* roving tabindex：表格只有一个 Tab 停靠点，方向键移动 activeIndex。 */
  const [activeIndex, setActiveIndex] = useState(0)
  const closeMenu = useCallback(() => setMenuName(null), [])
  const marquee = useMarqueeSelection(wrapRef, selected, onSelectMany)

  const visibleNames = entries.map((entry) => entry.name)
  const selectedVisible = visibleNames.filter((name) => selected.has(name)).length
  const activeRow = entries.length
    ? Math.min(Math.max(activeIndex, 0), entries.length - 1)
    : -1

  const dataRows = () =>
    Array.from(
      wrapRef.current?.querySelectorAll<HTMLTableRowElement>('tbody tr') ?? [],
    ).slice(0, entries.length)

  const handleFocus = (event: React.FocusEvent<HTMLDivElement>) => {
    const row = (event.target as HTMLElement).closest('tr') as HTMLTableRowElement | null
    if (!row) return
    const index = dataRows().indexOf(row)
    if (index >= 0 && index !== activeIndex) setActiveIndex(index)
  }

  const handleKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    /* 只接管「焦点在行本身」的按键；搜索框、重命名输入框和行内按钮都不劫持。 */
    if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return
    const target = event.target as HTMLElement
    const row = target.closest('tr') as HTMLTableRowElement | null
    if (!row || target !== row || !wrapRef.current?.contains(row)) return
    const rows = dataRows()
    const index = rows.indexOf(row)
    if (index < 0) return
    const last = entries.length - 1
    const move = (next: number) => {
      event.preventDefault()
      const targetIndex = Math.max(0, Math.min(next, last))
      setActiveIndex(targetIndex)
      onSelect(entries[targetIndex], event.shiftKey)
      const focusRow = dataRows()[targetIndex]
      focusRow?.focus()
      focusRow?.scrollIntoView?.({ block: 'nearest' })
    }
    switch (event.key) {
      case 'ArrowDown':
        move(index + 1)
        break
      case 'ArrowUp':
        move(index - 1)
        break
      case 'Home':
        move(0)
        break
      case 'End':
        move(last)
        break
      case ' ':
      case 'Spacebar':
        event.preventDefault()
        onToggleOne(entries[index])
        break
      case 'Escape':
        event.preventDefault()
        onEscape()
        break
      default:
        break
    }
  }

  const empty = search.trim()
    ? '没有匹配的条目'
    : '这个目录是空的'

  return (
    <div
      ref={wrapRef}
      className={cn('relative flex flex-col gap-2', marquee.rect && 'select-none')}
      onKeyDown={handleKeyDown}
      onFocus={handleFocus}
      onClick={(event) => {
        if (
          event.target instanceof Element &&
          event.target.closest(
            'tr[data-file-row], button, a, input, [role="menu"], [role="menuitem"], [role="menuitemcheckbox"], [role="menuitemradio"]',
          )
        ) return
        onEscape()
      }}
      onPointerDown={marquee.onPointerDown}
      onContextMenu={(event) => {
        /* 行菜单在 FileRow 里已 preventDefault；这里只处理表格空白处。
         * 输入框（行内重命名）保留浏览器原生菜单。 */
        if (!onBlankContextMenu || isTextEditingTarget(event.target)) return
        const element = event.target instanceof Element ? event.target : null
        /* 真实行已在 FileRow 里打开条目菜单；空目录的占位行没有 data-file-row，
         * 右键它应当给目录级菜单。 */
        if (element?.closest('tr[data-file-row]')) return
        event.preventDefault()
        onBlankContextMenu(event.clientX, event.clientY)
      }}
    >
      {marquee.overlay}
      <div data-slot="table-container" className="relative w-full overflow-x-auto">
        <table
          data-slot="table"
          className="w-full caption-bottom border-collapse text-sm max-[959px]:min-w-[760px]"
        >
          <caption className="sr-only">文件列表</caption>
          <thead data-slot="table-header" className="[&_tr]:border-b">
            <tr className="border-b">
              <th
                scope="col"
                aria-sort={ariaSortFor('name', sort)}
                className={cn(HEAD_CLASS, HEAD_STICKY, NAME_FLEX)}
              >
                <span className="flex items-center gap-2">
                  <SortHeader sortKey="name" sort={sort} onSort={onSortChange} />
                </span>
              </th>
              <th
                scope="col"
                aria-sort={ariaSortFor('size', sort)}
                className={cn(HEAD_CLASS, 'num w-[84px] text-right')}
              >
                <SortHeader sortKey="size" sort={sort} onSort={onSortChange} align="end" />
              </th>
              <th scope="col" aria-sort={ariaSortFor('mode', sort)} className={cn(HEAD_CLASS, 'w-[150px]')}>
                <SortHeader sortKey="mode" sort={sort} onSort={onSortChange} />
              </th>
              <th
                scope="col"
                aria-sort={ariaSortFor('mtime', sort)}
                className={cn(HEAD_CLASS, 'num w-[126px] text-right')}
              >
                <SortHeader sortKey="mtime" sort={sort} onSort={onSortChange} align="end" />
              </th>
              <th scope="col" className={cn(HEAD_CLASS, 'w-[92px]')}>操作</th>
            </tr>
          </thead>
          <tbody data-slot="table-body" className="[&_tr:last-child]:border-0">
            {entries.length === 0 ? (
              <tr className="border-b hover:bg-transparent">
                <td
                  colSpan={5}
                  className="h-[64px] border-b px-3 text-center text-ink-3"
                >
                  {empty}
                </td>
              </tr>
            ) : (
              entries.map((entry, index) => (
                <FileRow
                  key={entry.name}
                  entry={entry}
                  path={path}
                  selected={selected.has(entry.name)}
                  active={index === activeRow}
                  menuOpen={menuName === entry.name}
                  rename={rename && rename.name === entry.name ? rename : null}
                  usage={usage?.[entry.name]}
                  onRowClick={onRowClick}
                  onOpen={onOpen}
                  onRenameChange={onRenameChange}
                  onRenameSubmit={onRenameSubmit}
                  onRenameCancel={onRenameCancel}
                  onMenuOpen={setMenuName}
                  onMenuClose={closeMenu}
                  onRowContextMenu={onRowContextMenu}
                  actions={actions}
                />
              ))
            )}
          </tbody>
        </table>
      </div>
      {listing.truncated ? (
        <p className="text-xs text-ink-3">
          只显示前 {FILES_LIST_LIMIT} 项（共 {listing.total} 项），用搜索缩小范围。
        </p>
      ) : null}
      {listing.access === 'host_config' ? (
        <p className="text-xs text-ink-3">
          当前目录在宿主配置根下：在编辑器里保存会先备份原文件，面板不会自动重载服务。
        </p>
      ) : null}
      {selected.size > 0 ? (
        <p className="text-xs text-ink-3">
          已选 {selected.size} 项
          {selectedVisible < selected.size ? `（当前过滤结果中 ${selectedVisible} 项）` : ''}。
        </p>
      ) : null}
    </div>
  )
}
