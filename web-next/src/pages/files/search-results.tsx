/* 子目录递归搜索结果面板（GET /files/search）。
 *
 * 在地址栏搜索框按回车后渲染，替代普通文件表格：
 * - 300ms 防抖，query 变化时取消上一次请求；序号 + abort 防止旧结果覆盖新结果；
 * - 后端只按文件名做大小写不敏感子串匹配，递归但不跟随软链、不读内容；
 *   上限 100,000 条目 / 20 秒，命中达到 limit 或扫描超限时 truncated。
 * - 结果来自任意子目录，因此不提供批量/删除/重命名（这些接口按当前目录
 *   拼路径）；行内只给单目标的打开/编辑/下载/所在目录入口。
 *
 * 375px 用纵向卡片行，不横向滚动；严格 CSP，只用 Tailwind 类。 */

import { useEffect, useRef, useState } from 'react'
import {
  FileIcon,
  FolderIcon,
  LinkIcon,
  Loader2Icon,
  SearchIcon,
} from 'lucide-react'
import {
  Alert,
  AlertAction,
  AlertDescription,
  AlertTitle,
} from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { ApiError } from '@/lib/api'
import type { Api } from '@/lib/api'
import {
  fileErrorInfo,
  formatMtime,
  formatSize,
  kindLabel,
  relativeToRoot,
  searchFiles,
  SEARCH_LIMIT_DEFAULT,
  type SearchItem,
  type SearchReport,
} from '@/lib/files'

/** 防抖时长：输入稳定 300ms 后才发请求。 */
export const SEARCH_DEBOUNCE_MS = 300

export interface SearchResultsProps {
  api: Api
  /** 当前目录（搜索根）。目录/标签切换时页面会退出搜索，组件随之卸载。 */
  root: string
  query: string
  /** 目录「打开」/普通文件「编辑」。 */
  onOpenItem: (item: SearchItem) => void
  /** 「所在目录」：导航到 item 的父目录（可能是搜索根本身）。 */
  onOpenParent: (item: SearchItem) => void
  /** 普通文件「下载」：直接走同源附件地址。 */
  onDownload: (item: SearchItem) => void
  /** 退出递归搜索，回到当前目录列表。 */
  onExit: () => void
}

type SearchState =
  | { status: 'idle' }
  | { status: 'loading'; query: string }
  | { status: 'done'; query: string; report: SearchReport }
  | { status: 'error'; query: string; message: string; hint?: string }

function iconFor(item: SearchItem) {
  if (item.kind === 'dir') return FolderIcon
  if (item.kind === 'symlink') return LinkIcon
  return FileIcon
}

function resultItems(report: SearchReport): SearchItem[] {
  return Array.isArray(report.items) ? report.items.filter((item) => item && item.path) : []
}

export function SearchResults({
  api,
  root,
  query,
  onOpenItem,
  onOpenParent,
  onDownload,
  onExit,
}: SearchResultsProps) {
  const [state, setState] = useState<SearchState>({ status: 'idle' })
  /* 失败后的「重试」：同一 query 再跑一次。 */
  const [attempt, setAttempt] = useState(0)
  const seq = useRef(0)

  useEffect(() => {
    const text = query.trim()
    seq.current += 1
    const current = seq.current
    if (!text) {
      setState({ status: 'idle' })
      return
    }
    setState({ status: 'loading', query: text })
    const controller = new AbortController()
    let alive = true
    const timer = setTimeout(() => {
      searchFiles(api, root, text, SEARCH_LIMIT_DEFAULT, controller.signal)
        .then((report) => {
          if (!alive || seq.current !== current) return
          setState({ status: 'done', query: text, report })
        })
        .catch((error: unknown) => {
          if (!alive || seq.current !== current) return
          if (error instanceof ApiError && error.kind === 'aborted') return
          const info = fileErrorInfo(error)
          setState({ status: 'error', query: text, message: info.message, hint: info.hint })
        })
    }, SEARCH_DEBOUNCE_MS)
    return () => {
      alive = false
      clearTimeout(timer)
      controller.abort()
    }
  }, [api, attempt, query, root])

  return (
    <section
      data-testid="files-search-results"
      aria-label="子目录搜索结果"
      className="flex flex-col gap-2"
    >
      <div className="flex items-center gap-2 rounded-lg border bg-card px-3 py-2 text-sm">
        <SearchIcon className="size-4 shrink-0 text-ink-3" aria-hidden="true" />
        <span className="min-w-0 flex-1 truncate">
          在 <span className="mono">{root}</span> 中搜索
        </span>
        <Button size="sm" variant="outline" onClick={onExit}>
          返回目录
        </Button>
      </div>

      {state.status === 'idle' ? (
        <div className="flex flex-col items-center gap-2 rounded-lg border bg-card px-4 py-8 text-center text-sm text-ink-3">
          <SearchIcon className="size-5" aria-hidden="true" />
          <p>输入关键词，按文件名搜索当前目录的子目录（不读文件内容）。</p>
        </div>
      ) : null}

      {state.status === 'loading' ? (
        <div
          role="status"
          className="flex items-center justify-center gap-2 rounded-lg border bg-card px-4 py-8 text-sm text-ink-3"
        >
          <Loader2Icon className="size-4 animate-spin" aria-hidden="true" />
          正在搜索 “{state.query}”…
        </div>
      ) : null}

      {state.status === 'error' ? (
        <Alert variant="destructive">
          <AlertTitle>搜索失败</AlertTitle>
          <AlertDescription>
            <p>搜索 “{state.query}” 失败：{state.message}</p>
            {state.hint ? <p className="mt-1">{state.hint}</p> : null}
          </AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => setAttempt((value) => value + 1)}>
              重试
            </Button>
          </AlertAction>
        </Alert>
      ) : null}

      {state.status === 'done' ? (
        <ReportView
          query={state.query}
          report={state.report}
          fallbackRoot={root}
          onOpenItem={onOpenItem}
          onOpenParent={onOpenParent}
          onDownload={onDownload}
        />
      ) : null}
    </section>
  )
}

function ReportView({
  query,
  report,
  fallbackRoot,
  onOpenItem,
  onOpenParent,
  onDownload,
}: {
  query: string
  report: SearchReport
  fallbackRoot: string
  onOpenItem: (item: SearchItem) => void
  onOpenParent: (item: SearchItem) => void
  onDownload: (item: SearchItem) => void
}) {
  const items = resultItems(report)
  const relativeRoot = typeof report.root === 'string' && report.root ? report.root : fallbackRoot
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1 text-sm">
        <span className="font-medium">搜索 “{query}”：{items.length} 条</span>
        <span className="text-xs text-ink-3">扫描 {report.scanned} 项</span>
        <span className="text-xs text-ink-3">{report.errors} 项无法读取</span>
      </div>
      {report.truncated ? (
        <p className="text-xs text-warn">
          结果可能不完整：已达到 {SEARCH_LIMIT_DEFAULT} 条上限或扫描达到时间/条目上限。
        </p>
      ) : null}
      {items.length === 0 ? (
        <div className="rounded-lg border bg-card px-4 py-8 text-center text-sm text-ink-3">
          没有匹配 “{query}” 的文件或目录。
        </div>
      ) : (
        <ul
          aria-label="子目录搜索结果列表"
          className="overflow-hidden rounded-lg border bg-card"
        >
          {items.map((item) => (
            <ResultRow
              key={item.path}
              item={item}
              root={relativeRoot}
              onOpenItem={onOpenItem}
              onOpenParent={onOpenParent}
              onDownload={onDownload}
            />
          ))}
        </ul>
      )}
    </div>
  )
}

function ResultRow({
  item,
  root,
  onOpenItem,
  onOpenParent,
  onDownload,
}: {
  item: SearchItem
  root: string
  onOpenItem: (item: SearchItem) => void
  onOpenParent: (item: SearchItem) => void
  onDownload: (item: SearchItem) => void
}) {
  const Icon = iconFor(item)
  const relative = relativeToRoot(root, item.path)
  return (
    <li
      data-testid="search-result"
      data-path={item.path}
      className="flex flex-col gap-2 border-b px-3 py-2 last:border-b-0 sm:flex-row sm:items-center"
    >
      <div className="flex min-w-0 flex-1 items-start gap-2">
        <Icon className="mt-0.5 size-4 shrink-0 text-ink-3 sm:mt-0" aria-hidden="true" />
        <div className="min-w-0">
          <p className="truncate text-sm" title={item.path}>
            <span className="mono">{item.name}</span>
            {item.kind === 'dir' ? <span className="text-ink-3">/</span> : null}
          </p>
          <p className="mono truncate text-xs text-ink-3" title={item.path}>
            {relative}
          </p>
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 pl-6 text-xs text-ink-3 sm:justify-end sm:pl-0">
        <span className="num whitespace-nowrap">{formatSize(item.size, item.kind)}</span>
        <span className="num whitespace-nowrap">{formatMtime(item.mtime)}</span>
        <span className="whitespace-nowrap">{kindLabel(item.kind)}</span>
        <span className="flex flex-wrap items-center gap-1">
          {item.kind === 'dir' ? (
            <Button size="xs" variant="outline" onClick={() => onOpenItem(item)}>
              打开
            </Button>
          ) : null}
          {item.kind === 'file' ? (
            <>
              <Button size="xs" variant="outline" onClick={() => onOpenItem(item)}>
                编辑
              </Button>
              <Button size="xs" variant="outline" onClick={() => onDownload(item)}>
                下载
              </Button>
            </>
          ) : null}
          <Button size="xs" variant="ghost" onClick={() => onOpenParent(item)}>
            所在目录
          </Button>
        </span>
      </div>
    </li>
  )
}
