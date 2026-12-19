/* Markdown 解析器（AST），纯函数，不碰 DOM。移植自 v1 `js/lib/markdown.js`。
 *
 * 只支持任务书列出的那一小撮语法。刻意不做 HTML 解析：原文里的 <b>x</b>
 * 只会变成一段文字。链接只接受 http/https，其余协议与相对地址降级成原文。
 *
 * 安全与性能：先扫描一遍记录定界符位置，闭合用二分；递归有深度上限；
 * `parseMarkdown` 不抛异常，最坏得到一个段落。没有可回溯的正则。 */

export interface InlineText { type: 'text'; value: string }
export interface InlineStrong { type: 'strong'; children: InlineNode[] }
export interface InlineEm { type: 'em'; children: InlineNode[] }
export interface InlineCode { type: 'code'; value: string }
export interface InlineLink { type: 'link'; href: string; children: InlineNode[] }
export interface InlineBr { type: 'br' }
export type InlineNode = InlineText | InlineStrong | InlineEm | InlineCode | InlineLink | InlineBr

export type Align = 'left' | 'center' | 'right' | null

export interface BlockHeading { type: 'heading'; level: number; children: InlineNode[] }
export interface BlockCode { type: 'code_block'; lang: string; text: string }
export interface BlockQuote { type: 'blockquote'; children: BlockNode[] }
export interface BlockList { type: 'list'; ordered: boolean; start?: number; items: Array<{ type: 'list_item'; children: BlockNode[] }> }
export interface BlockTable { type: 'table'; align: Align[]; header: InlineNode[][]; rows: InlineNode[][][] }
export interface BlockHr { type: 'hr' }
export interface BlockParagraph { type: 'paragraph'; children: InlineNode[] }
export type BlockNode = BlockHeading | BlockCode | BlockQuote | BlockList | BlockTable | BlockHr | BlockParagraph

export interface MarkdownAst { type: 'root'; children: BlockNode[] }

const FENCE_RE = /^ {0,3}(`{3,}|~{3,})[ \t]*(.*)$/
const HEADING_RE = /^ {0,3}(#{1,6})(?:[ \t]+(.*?))?[ \t]*$/
const QUOTE_RE = /^ {0,3}>[ \t]?(.*)$/
const LIST_RE = /^( *)([-*+]|\d{1,9}[.)])(?:[ \t]+(.*))?$/
const ALIGN_RE = /^:?-+:?$/
const ESCAPABLE_RE = /[\\`*_{}\[\]()#+\-.!>|~]/

const MAX_DEPTH = 12

function isBlank(line: string): boolean {
  return /^[ \t]*$/.test(line)
}

function indentOf(line: string): number {
  const match = /^ */.exec(line)
  return match ? match[0].length : 0
}

function isWordChar(char: string | undefined): boolean {
  return !!char && /[A-Za-z0-9_]/.test(char)
}

function isSpace(char: string | undefined): boolean {
  return char === undefined || /\s/.test(char)
}

/** 分隔线：三个及以上同一种 -*_，中间只许空白。手写而不是正则，避免回溯。 */
function isHr(line: string): boolean {
  const text = line.trim()
  if (text.length < 3) return false
  const mark = text[0]
  if (mark !== '*' && mark !== '-' && mark !== '_') return false
  let count = 0
  for (let i = 0; i < text.length; i++) {
    const char = text[i]
    if (char === mark) count++
    else if (char !== ' ' && char !== '\t') return false
  }
  return count >= 3
}

/** 按未转义的 | 切一行表格；首尾的 | 可有可无。 */
function splitRow(line: string): string[] {
  let text = line.trim()
  if (text.startsWith('|')) text = text.slice(1)
  if (text.endsWith('|') && !text.endsWith('\\|')) text = text.slice(0, -1)
  const cells: string[] = []
  let current = ''
  for (let i = 0; i < text.length; i++) {
    const char = text[i]
    if (char === '\\' && text[i + 1] === '|') {
      current += '|'
      i++
    } else if (char === '|') {
      cells.push(current.trim())
      current = ''
    } else {
      current += char
    }
  }
  cells.push(current.trim())
  return cells
}

function isAlignRow(line: string): boolean {
  if (!line.includes('|')) return false
  const cells = splitRow(line)
  return cells.length > 0 && cells.every((cell) => ALIGN_RE.test(cell))
}

function cellAlign(cell: string): Align {
  const text = cell.trim()
  if (text.startsWith(':') && text.endsWith(':')) return 'center'
  if (text.endsWith(':')) return 'right'
  if (text.startsWith(':')) return 'left'
  return null
}

function startsBlock(lines: string[], index: number): boolean {
  const line = lines[index]
  if (FENCE_RE.test(line)) return true
  if (HEADING_RE.test(line)) return true
  if (isHr(line)) return true
  if (QUOTE_RE.test(line)) return true
  if (LIST_RE.test(line)) return true
  if (line.includes('|') && index + 1 < lines.length && isAlignRow(lines[index + 1])) return true
  return false
}

function parseBlocks(lines: string[], depth: number): BlockNode[] {
  const blocks: BlockNode[] = []
  let i = 0

  while (i < lines.length) {
    const line = lines[i]
    if (isBlank(line)) {
      i++
      continue
    }

    /* 围栏代码块。没闭合：剩下的全部当代码（流式输出时回答会一段段到达）。 */
    const fence = FENCE_RE.exec(line)
    if (fence) {
      const marker = fence[1]
      const char = marker[0]
      const length = marker.length
      const lang = (fence[2] || '').trim().split(/\s+/)[0] || ''
      const body: string[] = []
      i++
      while (i < lines.length) {
        const close = FENCE_RE.exec(lines[i])
        if (close && close[1][0] === char && close[1].length >= length && !(close[2] || '').trim()) {
          i++
          break
        }
        body.push(lines[i])
        i++
      }
      blocks.push({ type: 'code_block', lang, text: body.join('\n') })
      continue
    }

    const heading = HEADING_RE.exec(line)
    if (heading) {
      blocks.push({
        type: 'heading',
        level: heading[1].length,
        children: parseInline(heading[2] === undefined ? '' : heading[2].trim(), depth + 1, false),
      })
      i++
      continue
    }

    if (isHr(line)) {
      blocks.push({ type: 'hr' })
      i++
      continue
    }

    if (QUOTE_RE.test(line)) {
      const inner: string[] = []
      while (i < lines.length) {
        const quote = QUOTE_RE.exec(lines[i])
        if (!quote) break
        inner.push(quote[1])
        i++
      }
      if (depth + 1 > MAX_DEPTH) {
        blocks.push({ type: 'paragraph', children: parseInline(inner.join('\n'), MAX_DEPTH + 1, false) })
      } else {
        blocks.push({ type: 'blockquote', children: parseBlocks(inner, depth + 1) })
      }
      continue
    }

    if (line.includes('|') && i + 1 < lines.length && isAlignRow(lines[i + 1])) {
      const header = splitRow(line)
      const align = splitRow(lines[i + 1]).map(cellAlign)
      i += 2
      const rows: InlineNode[][][] = []
      while (i < lines.length && !isBlank(lines[i]) && lines[i].includes('|')) {
        const cells = splitRow(lines[i])
        const row: InlineNode[][] = []
        for (let column = 0; column < header.length; column++) {
          row.push(parseInline(cells[column] === undefined ? '' : cells[column], depth + 1, false))
        }
        rows.push(row)
        i++
      }
      blocks.push({
        type: 'table',
        align,
        header: header.map((cell) => parseInline(cell, depth + 1, false)),
        rows,
      })
      continue
    }

    if (LIST_RE.test(line)) {
      const parsed = parseList(lines, i, depth)
      blocks.push(parsed.node)
      i = parsed.next
      continue
    }

    const paragraph = [line]
    i++
    while (i < lines.length && !isBlank(lines[i]) && !startsBlock(lines, i)) {
      paragraph.push(lines[i])
      i++
    }
    blocks.push({ type: 'paragraph', children: parseInline(paragraph.join('\n'), depth + 1, false) })
  }

  return blocks
}

function parseList(lines: string[], start: number, depth: number): { node: BlockList; next: number } {
  const first = LIST_RE.exec(lines[start]) as RegExpExecArray
  const baseIndent = first[1].length
  const ordered = /\d/.test(first[2][0])
  const startNumber = ordered ? parseInt(first[2], 10) : undefined
  const items: BlockList['items'] = []
  let i = start

  while (i < lines.length) {
    const match = LIST_RE.exec(lines[i])
    if (!match) break
    if (match[1].length !== baseIndent) break
    if (/\d/.test(match[2][0]) !== ordered) break

    const content = [match[3] === undefined ? '' : match[3]]
    i++

    while (i < lines.length) {
      const next = lines[i]
      if (isBlank(next)) {
        let look = i + 1
        while (look < lines.length && isBlank(lines[look])) look++
        if (look < lines.length && indentOf(lines[look]) > baseIndent) {
          content.push('')
          i++
          continue
        }
        break
      }
      const nextMatch = LIST_RE.exec(next)
      const indent = indentOf(next)
      if (nextMatch && indent === baseIndent) break
      if (indent > baseIndent) {
        const remove = Math.min(indent, baseIndent + 2)
        content.push(next.slice(remove))
        i++
        continue
      }
      if (!startsBlock(lines, i)) {
        content.push(next)
        i++
        continue
      }
      break
    }

    const children: BlockNode[] =
      depth + 1 > MAX_DEPTH
        ? [{ type: 'paragraph', children: parseInline(content.join('\n'), MAX_DEPTH + 1, false) }]
        : parseBlocks(content, depth + 1)
    items.push({ type: 'list_item', children })
  }

  return { node: { type: 'list', ordered, start: startNumber, items }, next: i }
}

/* ---------- 行内 ---------- */

interface Run {
  start: number
  len: number
}

function lowerBound(runs: Array<{ start: number }>, start: number): number {
  let lo = 0
  let hi = runs.length
  while (lo < hi) {
    const mid = (lo + hi) >> 1
    if (runs[mid].start < start) lo = mid + 1
    else hi = mid
  }
  return lo
}

function findRunAt(runs: Run[], start: number): Run | null {
  const at = lowerBound(runs, start)
  return runs[at] && runs[at].start === start ? runs[at] : null
}

function findRunAfter(runs: Run[], start: number): Run | null {
  const at = lowerBound(runs, start + 1)
  return runs[at] || null
}

function safeHref(href: string): boolean {
  if (!href) return false
  if (/[\s\u0000-\u001f]/.test(href)) return false
  return /^https?:\/\/[^\s]+$/i.test(href)
}

function mergeText(nodes: InlineNode[]): InlineNode[] {
  const merged: InlineNode[] = []
  for (const node of nodes) {
    if (node && node.type === 'text' && node.value === '') continue
    const previous = merged[merged.length - 1]
    if (node && node.type === 'text' && previous && previous.type === 'text') {
      previous.value += node.value
    } else {
      merged.push(node)
    }
  }
  return merged
}

export function parseInline(source: string | null | undefined, depth = 0, inLink = false): InlineNode[] {
  const text = source == null ? '' : String(source)
  if (!text) return []
  if (depth > MAX_DEPTH) return [{ type: 'text', value: text }]

  const n = text.length
  const stars: Run[] = []
  const starsClose: Run[] = []
  const starsClose2: Run[] = []
  const unders: Run[] = []
  const undersClose: Run[] = []
  const undersClose2: Run[] = []
  const ticks: Run[] = []
  const ticksByLength = new Map<number, Run[]>()
  const linkCloses: Array<{ start: number }> = []
  const parens: Array<{ start: number }> = []

  /* 一遍扫描：记录所有定界符位置。之后找闭合只做二分，不再回头扫字符串。 */
  for (let i = 0; i < n; i++) {
    const char = text[i]
    if (char === '\\') {
      i++
      continue
    }
    if (char === '*' || char === '_' || char === '`') {
      let end = i
      while (end < n && text[end] === char) end++
      const run = { start: i, len: end - i }
      if (char === '*') {
        stars.push(run)
        if (!isSpace(text[run.start - 1])) {
          starsClose.push(run)
          if (run.len >= 2) starsClose2.push(run)
        }
      } else if (char === '_') {
        unders.push(run)
        if (!isSpace(text[run.start - 1]) && !isWordChar(text[run.start + run.len])) {
          undersClose.push(run)
          if (run.len >= 2) undersClose2.push(run)
        }
      } else {
        ticks.push(run)
        const list = ticksByLength.get(run.len)
        if (list) list.push(run)
        else ticksByLength.set(run.len, [run])
      }
      i = end - 1
    } else if (char === ']' && text[i + 1] === '(') {
      linkCloses.push({ start: i })
    } else if (char === ')') {
      parens.push({ start: i })
    }
  }

  const out: InlineNode[] = []
  let buffer = ''

  function flush() {
    if (!buffer) return
    out.push({ type: 'text', value: buffer })
    buffer = ''
  }

  let i = 0
  while (i < n) {
    const char = text[i]

    if (char === '\n') {
      let spaces = 0
      while (buffer.endsWith(' ')) {
        buffer = buffer.slice(0, -1)
        spaces++
      }
      if (spaces >= 2) {
        flush()
        out.push({ type: 'br' })
      } else {
        buffer += ' '
      }
      i++
      continue
    }

    if (char === '\\') {
      const next = text[i + 1]
      if (next === '\n') {
        flush()
        out.push({ type: 'br' })
        i += 2
        continue
      }
      if (next && ESCAPABLE_RE.test(next)) {
        buffer += next
        i += 2
        continue
      }
      buffer += '\\'
      i++
      continue
    }

    if (char === '`') {
      const run = findRunAt(ticks, i)
      if (run) {
        const closers = ticksByLength.get(run.len) || []
        const closer = findRunAfter(closers, i + run.len)
        if (closer) {
          flush()
          out.push({
            type: 'code',
            value: text.slice(i + run.len, closer.start).replace(/\n/g, ' '),
          })
          i = closer.start + run.len
          continue
        }
        buffer += text.slice(i, i + run.len)
        i += run.len
        continue
      }
      buffer += '`'
      i++
      continue
    }

    if (char === '*' || char === '_') {
      const runs = char === '*' ? stars : unders
      const run = findRunAt(runs, i)
      if (run) {
        const useLength = run.len >= 2 ? 2 : 1
        const after = text[i + run.len]
        const before = text[i - 1]
        const opens = !isSpace(after) && !(char === '_' && isWordChar(before))
        if (opens) {
          const closers = char === '*'
            ? (useLength === 2 ? starsClose2 : starsClose)
            : (useLength === 2 ? undersClose2 : undersClose)
          const closer = findRunAfter(closers, i + useLength)
          if (closer && closer.start > i + useLength) {
            const content = text.slice(i + useLength, closer.start)
            if (content && !/^\s|\s$/.test(content)) {
              flush()
              out.push({
                type: useLength === 2 ? 'strong' : 'em',
                children: parseInline(content, depth + 1, inLink),
              })
              i = closer.start + useLength
              continue
            }
          }
        }
        buffer += text.slice(i, i + run.len)
        i += run.len
        continue
      }
      buffer += char
      i++
      continue
    }

    if (char === '[') {
      const closeAt = lowerBound(linkCloses, i)
      const closeRun = linkCloses[closeAt]
      if (closeRun !== undefined) {
        const close = closeRun.start
        const parenAt = lowerBound(parens, close + 2)
        const parenRun = parens[parenAt]
        if (parenRun !== undefined) {
          const paren = parenRun.start
          const label = text.slice(i + 1, close)
          const rawHref = text.slice(close + 2, paren).trim()
          const href = rawHref.split(/\s+/)[0]
          if (safeHref(href)) {
            flush()
            out.push({ type: 'link', href, children: parseInline(label, depth + 1, true) })
            i = paren + 1
            continue
          }
          buffer += text.slice(i, paren + 1)
          i = paren + 1
          continue
        }
      }
      buffer += '['
      i++
      continue
    }

    if (!inLink && (char === 'h' || char === 'H') && isSpace(text[i - 1])) {
      const match = /^https?:\/\/[^\s<>"'`]+/i.exec(text.slice(i))
      if (match) {
        let url = match[0]
        while (url.length > 8 && /[.,;:!?)\]}，。；：！？]$/.test(url)) url = url.slice(0, -1)
        flush()
        out.push({ type: 'link', href: url, children: [{ type: 'text', value: url }] })
        i += url.length
        continue
      }
    }

    buffer += char
    i++
  }

  flush()
  return mergeText(out)
}

/** 文本 → AST。永远返回 { type: 'root', children }，不抛异常。 */
export function parseMarkdown(text: unknown): MarkdownAst {
  try {
    const source = String(text == null ? '' : text).replace(/\r\n?/g, '\n')
    return { type: 'root', children: parseBlocks(source.split('\n'), 0) }
  } catch {
    const fallback = String(text == null ? '' : text)
    return {
      type: 'root',
      children: fallback ? [{ type: 'paragraph', children: [{ type: 'text', value: fallback }] }] : [],
    }
  }
}