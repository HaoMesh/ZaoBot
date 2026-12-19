/* 数据表格：shadcn Table + M14-07c 的列策略（U-02 / 设计系统 v2 §12.4）。
 *
 * 列语义（与 v1 Table 一致，后续页面复用）：
 *   truncate: 'id' | 'mid' | 'short' | 'long' | true | false
 *       文字单行 + 省略号；种类决定 CSS 安全上限；render 列也适用，
 *       title 由 titleValue 补；false 不截断。
 *   flex: number   弹性列份额（百分比，20~100）。该列吃掉剩余宽度，不够才省略。
 *   minWidth: 表格最小宽度（px）；只在 <960px 生效——桌面上让表格压缩而不是横向滚动。
 *   className: 追加到该列 th/td（例如操作列 w-24）。
 *
 * 窄屏：外包 shadcn Table 的 overflow-x-auto 容器内部滚动；首列 sticky 且上限 40vw。
 * 桌面：不横向滚动、操作列始终可见。行高统一 36px，行内按钮用 xs/icon-sm。
 */

import type { ReactNode } from 'react'
import type React from 'react'
import { cn } from '@/lib/utils'
import {
  Table,
  TableBody,
  TableCaption,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'

export type TruncateKind = 'id' | 'mid' | 'short' | 'long' | true | false

export interface DataColumn<T> {
  key: string
  title: ReactNode
  render?: (row: T) => ReactNode
  titleValue?: (row: T) => string | undefined
  mono?: boolean
  num?: boolean
  truncate?: TruncateKind
  /** 弹性列份额（百分比）。 */
  flex?: number
  /** 追加到 th/td 的类名，例如操作列的 w-24。 */
  className?: string
}

export interface DataTableProps<T> {
  columns: Array<DataColumn<T>>
  rows: T[]
  rowKey: (row: T, index: number) => string
  onRowClick?: (
    row: T,
    event:
      | React.MouseEvent<HTMLTableRowElement>
      | React.KeyboardEvent<HTMLTableRowElement>,
  ) => void
  /** 双击行（F-16 文件页：双击目录进入、双击文件打开编辑器）。 */
  onRowDoubleClick?: (row: T) => void
  rowClassName?: (row: T, index: number) => string | undefined
  empty?: ReactNode
  caption?: string
  minWidth?: number
  /** 首次加载完成后的后台刷新：保留旧数据，仅标记 aria-busy。 */
  refreshing?: boolean
  className?: string
}

const TRUNCATE_CLASS: Record<string, string> = {
  id: 'max-w-[34ch]',
  mid: 'max-w-[32ch]',
  short: 'max-w-[24ch]',
  long: 'max-w-[min(48ch,40vw)]',
  default: 'max-w-[36ch]',
}

/* 静态映射：Tailwind 扫源码才会生成对应类。 */
const FLEX_CLASS: Record<number, string> = {
  20: 'w-[20%] max-w-0',
  25: 'w-[25%] max-w-0',
  30: 'w-[30%] max-w-0',
  35: 'w-[35%] max-w-0',
  40: 'w-[40%] max-w-0',
  42: 'w-[42%] max-w-0',
  45: 'w-[45%] max-w-0',
  50: 'w-[50%] max-w-0',
  55: 'w-[55%] max-w-0',
  58: 'w-[58%] max-w-0',
  60: 'w-[60%] max-w-0',
  65: 'w-[65%] max-w-0',
  70: 'w-[70%] max-w-0',
  75: 'w-[75%] max-w-0',
  80: 'w-[80%] max-w-0',
  100: 'w-[100%] max-w-0',
}

const MIN_WIDTH_CLASS: Record<number, string> = {
  480: 'max-[959px]:min-w-[480px]',
  560: 'max-[959px]:min-w-[560px]',
  620: 'max-[959px]:min-w-[620px]',
  720: 'max-[959px]:min-w-[720px]',
  760: 'max-[959px]:min-w-[760px]',
  820: 'max-[959px]:min-w-[820px]',
  920: 'max-[959px]:min-w-[920px]',
  960: 'max-[959px]:min-w-[960px]',
}

const INTERACTIVE = 'button,a,input,select,textarea,label,summary,[role="menuitem"],[role="checkbox"]'

function isInteractive(target: EventTarget | null): boolean {
  return target instanceof Element && Boolean(target.closest(INTERACTIVE))
}

function truncateClass(kind: TruncateKind | undefined): string | null {
  if (kind === false) return null
  if (kind === true) return TRUNCATE_CLASS.default
  if (typeof kind === 'string') return TRUNCATE_CLASS[kind] ?? TRUNCATE_CLASS.default
  return null
}

function cellText<T>(row: T, column: DataColumn<T>, value: ReactNode, fallbackTitle?: string): ReactNode {
  const kind = truncateClass(column.truncate)
  if (kind === null) return value
  const title = column.titleValue ? column.titleValue(row) : fallbackTitle
  return (
    <span
      className={cn(
        'block truncate',
        kind,
        column.flex != null && 'max-w-none',
        'max-[639px]:max-w-[calc(40vw-24px)]',
      )}
      title={title}
    >
      {value}
    </span>
  )
}

export function DataTable<T>({
  columns,
  rows,
  rowKey,
  onRowClick,
  onRowDoubleClick,
  rowClassName,
  empty = '没有数据',
  caption,
  minWidth,
  refreshing = false,
  className,
}: DataTableProps<T>) {
  const minClass = minWidth == null ? undefined : MIN_WIDTH_CLASS[minWidth]

  return (
    <Table
      className={cn('border-collapse', minClass, className)}
      aria-busy={refreshing ? 'true' : undefined}
    >
      {caption ? <TableCaption className="sr-only">{caption}</TableCaption> : null}
      <TableHeader>
        <TableRow className="hover:bg-transparent">
          {columns.map((column, index) => (
            <TableHead
              key={column.key}
              scope="col"
              className={cn(
                'h-10 border-b border-border/60 bg-muted px-4 py-2.5 text-xs font-semibold whitespace-nowrap text-ink-2',
                column.num && 'num text-right',
                index === 0 && 'sticky left-0 z-[1] bg-muted max-[639px]:w-[40vw]',
                column.flex != null && FLEX_CLASS[column.flex],
                column.className,
              )}
            >
              {column.title}
            </TableHead>
          ))}
        </TableRow>
      </TableHeader>
      <TableBody>
        {rows.length === 0 ? (
          <TableRow className="hover:bg-transparent">
            <TableCell colSpan={Math.max(1, columns.length)} className="px-4 py-6 text-center text-ink-3">
              {empty}
            </TableCell>
          </TableRow>
        ) : (
          rows.map((row, rowIndex) => (
            <TableRow
              key={rowKey(row, rowIndex)}
              className={cn(
                'group zaobot-row-hover h-[50px] border-border/60 hover:bg-muted/45',
                onRowClick && 'cursor-pointer focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary',
                rowClassName?.(row, rowIndex),
              )}
              tabIndex={onRowClick ? 0 : undefined}
              onClick={
                onRowClick
                  ? (event) => {
                      if (isInteractive(event.target)) return
                      onRowClick(row, event)
                    }
                  : undefined
              }
              onDoubleClick={
                onRowDoubleClick
                  ? (event) => {
                      if (isInteractive(event.target)) return
                      onRowDoubleClick(row)
                    }
                  : undefined
              }
              onKeyDown={
                onRowClick
                  ? (event) => {
                      if (event.key !== 'Enter' || event.target !== event.currentTarget) return
                      event.preventDefault()
                      onRowClick(row, event)
                    }
                  : undefined
              }
            >
              {columns.map((column, columnIndex) => {
                const raw = column.render
                  ? column.render(row)
                  : (row as Record<string, unknown>)[column.key]
                const isEmpty = !column.render && (raw == null || raw === '')
                const content = isEmpty
                  ? <span className="text-ink-3">—</span>
                  : cellText(row, column, raw as ReactNode, column.render ? undefined : String(raw))
                return (
                  <TableCell
                    key={column.key}
                    className={cn(
                      'h-[50px] border-b border-border/60 px-4 py-2.5 align-middle whitespace-nowrap',
                      column.mono && 'font-mono',
                      column.num && 'num text-right',
                      columnIndex === 0 && 'sticky left-0 z-[1] bg-card group-hover:bg-muted max-[639px]:w-[40vw]',
                      column.flex != null && FLEX_CLASS[column.flex],
                      column.className,
                    )}
                  >
                    {content}
                  </TableCell>
                )
              })}
            </TableRow>
          ))
        )}
      </TableBody>
    </Table>
  )
}