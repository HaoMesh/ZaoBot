/* 工作区左侧文件树：懒加载，只按需请求展开的目录。
 *
 * 数据来自现有 GET /api/files/list?path=（useFilesListing 的共享 query key），
 * 从工作区根目录开始展开；折叠的目录不请求，展开过的目录复用 react-query 缓存。
 * 只把普通文件与目录放进树：断链、设备/管道/套接字不进树，仍然可以在页面列表里看到。
 * 目录点击展开/折叠，文件点击在中央打开（由 workspace 决定标签页）。 */

import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import {
  ChevronRightIcon,
  FolderIcon,
  FolderOpenIcon,
  Loader2Icon,
  RefreshCwIcon,
} from 'lucide-react'
import { errorText } from '@/components/resource-view'
import { useServices } from '@/lib/services'
import { cn } from '@/lib/utils'
import {
  basename,
  FILES_LIST_LIMIT,
  joinPath,
  linkTargetKind,
  type FileEntry,
  type Listing,
} from '@/lib/files'
import { FileTypeIcon } from './file-icon'

/* 与页面列表共用 query key，但只有目录展开时才 enabled。 */
function useTreeListing(path: string, enabled: boolean) {
  const { api, status } = useServices()
  return useQuery<Listing>({
    queryKey: ['files', 'list', path],
    queryFn: () => api.get<Listing>('/files/list', { query: { path } }),
    enabled: enabled && status === 'authed',
    staleTime: 5_000,
  })
}

const INDENT = ['pl-2', 'pl-6', 'pl-10', 'pl-14', 'pl-[4.5rem]', 'pl-20']

function indentClass(depth: number): string {
  return INDENT[Math.min(depth, INDENT.length - 1)]
}

function entryIsDir(entry: FileEntry): boolean {
  const kind = linkTargetKind(entry)
  return kind === 'dir'
}

function entryIsFile(entry: FileEntry): boolean {
  const kind = linkTargetKind(entry)
  if (kind === 'file') return true
  /* 旧后端缺 link_kind 的软链沿用页面列表的旧回退：目标存在且可访问时交给编辑器；
   * 断链（access 为空）不进树。 */
  if (kind === undefined) {
    return entry.kind !== 'symlink' || Boolean(entry.link_target && entry.access)
  }
  return false
}

function sortEntries(entries: FileEntry[]): FileEntry[] {
  const usable = entries.filter((entry) => entryIsDir(entry) || entryIsFile(entry))
  return usable.sort((a, b) => {
    const dirA = entryIsDir(a) ? 0 : 1
    const dirB = entryIsDir(b) ? 0 : 1
    if (dirA !== dirB) return dirA - dirB
    return a.name.localeCompare(b.name, 'zh-Hans-CN')
  })
}

export interface FileTreeProps {
  rootPath: string
  activePath: string | null
  onOpenFile: (path: string) => void
}

export function FileTree({ rootPath, activePath, onOpenFile }: FileTreeProps) {
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="file-tree">
      <div className="flex h-8 shrink-0 items-center gap-2 border-b bg-muted/30 px-3 text-xs text-ink-3">
        <span className="font-medium text-ink-2">文件树</span>
        <span className="mono min-w-0 truncate" title={rootPath}>{rootPath}</span>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto py-1" role="tree" aria-label="文件树">
        <DirectoryNode
          path={rootPath}
          name={basename(rootPath)}
          depth={0}
          defaultOpen
          activePath={activePath}
          onOpenFile={onOpenFile}
        />
      </div>
    </div>
  )
}

interface DirectoryNodeProps {
  path: string
  name: string
  depth: number
  defaultOpen?: boolean
  activePath: string | null
  onOpenFile: (path: string) => void
}

function DirectoryNode({
  path,
  name,
  depth,
  defaultOpen = false,
  activePath,
  onOpenFile,
}: DirectoryNodeProps) {
  const [open, setOpen] = useState(defaultOpen)
  const listing = useTreeListing(path, open)
  const entries = useMemo(() => sortEntries(listing.data?.entries ?? []), [listing.data])

  return (
    <div role="treeitem" aria-expanded={open} aria-label={name}>
      <div
        className={cn(
          'group flex h-7 min-w-0 items-center gap-1 pr-2 text-[13px] text-ink-2 max-[959px]:h-9',
          indentClass(depth),
          'hover:bg-muted/60',
        )}
      >
        <button
          type="button"
          aria-label={(open ? '折叠 ' : '展开 ') + name}
          className="flex size-5 shrink-0 items-center justify-center rounded text-ink-3 hover:bg-muted max-[959px]:size-7"
          onClick={() => setOpen((value) => !value)}
        >
          <ChevronRightIcon
            className={cn('size-3.5 transition-transform', open && 'rotate-90')}
            aria-hidden="true"
          />
        </button>
        {open ? (
          <FolderOpenIcon className="size-4 shrink-0 text-ink-3" aria-hidden="true" />
        ) : (
          <FolderIcon className="size-4 shrink-0 text-ink-3" aria-hidden="true" />
        )}
        <button
          type="button"
          className="mono min-w-0 flex-1 truncate rounded px-1 py-0.5 text-left hover:bg-muted/70"
          title={path}
          onClick={() => setOpen((value) => !value)}
        >
          {name}
        </button>
        {listing.isFetching && open ? (
          <Loader2Icon className="size-3 animate-spin text-ink-3" aria-hidden="true" />
        ) : null}
      </div>

      {open ? (
        <div role="group">
          {listing.isPending ? (
            <p className={cn('py-1 text-xs text-ink-3', indentClass(depth + 1))}>读取中…</p>
          ) : null}
          {listing.isError ? (
            <div className={cn('flex items-center gap-2 py-1 pr-2 text-xs text-danger', indentClass(depth + 1))}>
              <span className="min-w-0 truncate" title={errorText(listing.error)}>
                {errorText(listing.error)}
              </span>
              <button
                type="button"
                aria-label={'重试读取 ' + name}
                className="shrink-0 rounded p-0.5 hover:bg-muted"
                onClick={() => void listing.refetch()}
              >
                <RefreshCwIcon className="size-3" aria-hidden="true" />
              </button>
            </div>
          ) : null}
          {!listing.isPending && !listing.isError && entries.length === 0 ? (
            <p className={cn('py-1 text-xs text-ink-3', indentClass(depth + 1))}>没有可显示的文件或目录</p>
          ) : null}
          {entries.map((entry) => {
            const full = joinPath(path, entry.name)
            if (entryIsDir(entry)) {
              return (
                <DirectoryNode
                  key={entry.name}
                  path={full}
                  name={entry.name}
                  depth={depth + 1}
                  activePath={activePath}
                  onOpenFile={onOpenFile}
                />
              )
            }
            return (
              <FileNode
                key={entry.name}
                entry={entry}
                path={full}
                depth={depth + 1}
                active={activePath === full}
                onOpenFile={onOpenFile}
              />
            )
          })}
          {listing.data?.truncated ? (
            <p className={cn('py-1 text-xs text-ink-3', indentClass(depth + 1))}>
              只显示前 {FILES_LIST_LIMIT} 项（共 {listing.data.total} 项）
            </p>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

interface FileNodeProps {
  entry: FileEntry
  path: string
  depth: number
  active: boolean
  onOpenFile: (path: string) => void
}

function FileNode({ entry, path, depth, active, onOpenFile }: FileNodeProps) {
  return (
    <button
      type="button"
      role="treeitem"
      aria-selected={active}
      title={path}
      className={cn(
        'flex h-7 w-full min-w-0 items-center gap-2 pr-2 text-left text-[13px] max-[959px]:h-9',
        indentClass(depth),
        active ? 'bg-accent-ui text-accent-ui-foreground' : 'text-ink-2 hover:bg-muted/60',
      )}
      onClick={() => onOpenFile(path)}
    >
      <FileTypeIcon name={entry.name} className="size-[15px]" />
      <span className="mono min-w-0 truncate">{entry.name}</span>
    </button>
  )
}
