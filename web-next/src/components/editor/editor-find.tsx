/* 编辑器内的查找/替换条与「跳到行」小条（纯前端，不引第三方库）。
 *
 * - 查找：Ctrl/Cmd+F 由 editor.tsx 打开；输入即时计算匹配。Enter 下一个、
 *   Shift+Enter 上一个。匹配通过 CodeMirror 6 选区显示，并滚动到可见位置；
 *   数量与当前序号显示在条内和状态栏。
 * - 替换：单次替换当前匹配；全部替换一次改完整段文本（一次 undo 步骤）。
 *   替换字符串按字面量处理，不解释 `$1`/`$&`，避免用户以为有捕获组语义。
 * - 大小写/正则/整词三个开关；非法正则显示错误并禁用替换，不执行任何改动。
 * - 零长度匹配（例如 `^`）跳过，避免空匹配循环和“替换掉所有空位”的意外。
 * - 条本身在文档流里（shrink-0），375px 下换行，不覆盖编辑区；按钮都有
 *   aria-label。Escape 的优先级由 editor.tsx 的捕获阶段监听处理，这里只负责
 *   输入框内的 Escape 兜底。
 * - 匹配上限 FIND_MATCH_LIMIT：大文件里单字符查询可能命中几十万处，超过上限
 *   只显示前 N 处并标 `+`，不会把编辑器卡死。 */

import { useEffect, useMemo, useRef, useState } from 'react'
import type React from 'react'
import {
  CaseSensitiveIcon,
  ChevronDownIcon,
  ChevronUpIcon,
  RegexIcon,
  ReplaceAllIcon,
  ReplaceIcon,
  WholeWordIcon,
  XIcon,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'

export const FIND_MATCH_LIMIT = 10_000

export interface FindOptions {
  caseSensitive: boolean
  regex: boolean
  wholeWord: boolean
}

export interface FindMatch {
  start: number
  end: number
}

export interface FindResult {
  matches: FindMatch[]
  error: string | null
  truncated: boolean
}

/** 给状态栏用的摘要；查询为空时 query 为空串。 */
export interface FindInfo {
  query: string
  total: number
  current: number
  error: string | null
  truncated: boolean
}

/** 一次文本改动：用 textarea 的原生编辑路径应用，尽量保留浏览器撤销栈。 */
export interface TextEdit {
  start: number
  end: number
  insert: string
  selectionStart: number
  selectionEnd: number
}

export function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

/** 编译查询；非法正则返回 error 且 regex=null。空查询返回 null（不匹配任何内容）。 */
export function buildFindRegExp(
  query: string,
  options: FindOptions,
): { regex: RegExp | null; error: string | null } {
  if (!query) return { regex: null, error: null }
  let source = options.regex ? query : escapeRegExp(query)
  if (options.wholeWord) source = `\\b(?:${source})\\b`
  try {
    const regex = new RegExp(source, 'g' + (options.caseSensitive ? '' : 'i'))
    return { regex, error: null }
  } catch (error) {
    return { regex: null, error: error instanceof Error ? error.message : String(error) }
  }
}

/** 在 text 里找出全部非空匹配；达到上限时标记 truncated。 */
export function findMatches(text: string, query: string, options: FindOptions): FindResult {
  const { regex, error } = buildFindRegExp(query, options)
  if (error) return { matches: [], error, truncated: false }
  if (!regex) return { matches: [], error: null, truncated: false }
  const matches: FindMatch[] = []
  let match: RegExpExecArray | null = regex.exec(text)
  while (match) {
    if (match[0].length === 0) {
      /* 零长度匹配（^、a* 等）没有可替换的文本；推进 lastIndex 防止死循环。 */
      regex.lastIndex += 1
    } else {
      matches.push({ start: match.index, end: match.index + match[0].length })
      if (matches.length >= FIND_MATCH_LIMIT) return { matches, error: null, truncated: true }
    }
    match = regex.exec(text)
  }
  return { matches, error: null, truncated: false }
}

export interface FindReplaceBarProps {
  text: string
  readOnly: boolean
  inputRef: React.RefObject<HTMLInputElement | null>
  /** 打开时带入的初始查询（当前选区，可为空）。 */
  initialQuery: string
  onClose: () => void
  onReveal: (match: FindMatch) => void
  onApplyEdit: (edit: TextEdit) => void
  onInfoChange: (info: FindInfo | null) => void
}

export function FindReplaceBar({
  text,
  readOnly,
  inputRef,
  initialQuery,
  onClose,
  onReveal,
  onApplyEdit,
  onInfoChange,
}: FindReplaceBarProps) {
  const [query, setQuery] = useState(initialQuery)
  const [replacement, setReplacement] = useState('')
  const [caseSensitive, setCaseSensitive] = useState(false)
  const [regex, setRegex] = useState(false)
  const [wholeWord, setWholeWord] = useState(false)
  const [current, setCurrent] = useState(0)
  const replaceRef = useRef<HTMLInputElement>(null)

  const result = useMemo(
    () => findMatches(text, query, { caseSensitive, regex, wholeWord }),
    [text, query, caseSensitive, regex, wholeWord],
  )
  const total = result.matches.length
  const index = total === 0 ? 0 : Math.min(current, total - 1)
  const info = useMemo<FindInfo>(
    () => ({ query, total, current: index, error: result.error, truncated: result.truncated }),
    [query, total, index, result.error, result.truncated],
  )

  useEffect(() => {
    onInfoChange(info)
  }, [info, onInfoChange])

  useEffect(() => () => onInfoChange(null), [onInfoChange])

  useEffect(() => {
    inputRef.current?.focus()
    inputRef.current?.select()
  }, [inputRef])

  /* 查询或选项变化：回到第一个匹配并选中。文本变化（编辑/替换）不触发，
   * 否则替换后光标会被拽到下一处。 */
  const optionsKey = `${query}\u0000${caseSensitive}\u0000${regex}\u0000${wholeWord}`
  const lastOptions = useRef<string | null>(null)
  useEffect(() => {
    if (lastOptions.current === optionsKey) return
    lastOptions.current = optionsKey
    setCurrent(0)
    if (result.matches.length) onReveal(result.matches[0])
  }, [optionsKey, result.matches, onReveal])

  function step(delta: number) {
    if (!total) return
    const next = (index + delta + total) % total
    setCurrent(next)
    onReveal(result.matches[next])
  }

  function replaceOne() {
    if (readOnly || result.error || !total) return
    const match = result.matches[index]
    const caret = match.start + replacement.length
    onApplyEdit({
      start: match.start,
      end: match.end,
      insert: replacement,
      selectionStart: caret,
      selectionEnd: caret,
    })
  }

  function replaceAll() {
    if (readOnly || result.error || !total) return
    let output = ''
    let last = 0
    for (const match of result.matches) {
      output += text.slice(last, match.start) + replacement
      last = match.end
    }
    output += text.slice(last)
    onApplyEdit({
      start: 0,
      end: text.length,
      insert: output,
      selectionStart: output.length,
      selectionEnd: output.length,
    })
  }

  function onKeyDown(event: React.KeyboardEvent<HTMLElement>) {
    const target = event.target as HTMLElement | null
    if (!target || target.tagName !== 'INPUT') return
    if (event.key === 'Escape') {
      event.preventDefault()
      event.stopPropagation()
      onClose()
      return
    }
    if (event.key !== 'Enter') return
    event.preventDefault()
    event.stopPropagation()
    if (target === replaceRef.current) {
      replaceOne()
      return
    }
    step(event.shiftKey ? -1 : 1)
  }

  const countText = result.error
    ? '正则无效'
    : !query
      ? '—'
      : total === 0
        ? '无匹配'
        : `第 ${index + 1} / 共 ${total}${result.truncated ? '+' : ''}`

  const replaceDisabled = readOnly || Boolean(result.error) || total === 0

  return (
    <div
      data-testid="find-bar"
      role="search"
      aria-label="查找和替换"
      className="flex shrink-0 flex-col gap-1.5 border-b bg-muted/30 px-2 py-1.5"
      onKeyDown={onKeyDown}
    >
      <div className="flex flex-wrap items-center gap-1.5">
        <div className="flex min-w-0 flex-[1_1_240px] items-center gap-1">
          <Input
            ref={inputRef}
            aria-label="查找"
            placeholder="查找"
            value={query}
            spellCheck={false}
            autoComplete="off"
            className="h-7 min-w-0 flex-1 text-xs max-[959px]:h-10"
            onChange={(event) => setQuery(event.target.value)}
          />
          <span
            data-testid="find-count"
            role="status"
            className="min-w-16 shrink-0 text-center text-[11px] whitespace-nowrap text-ink-3"
          >
            {countText}
          </span>
          <Button
            size="icon-sm"
            variant="ghost"
            className="max-[959px]:size-10"
            aria-label="上一个匹配"
            title="上一个匹配（Shift+Enter）"
            disabled={!total}
            onClick={() => step(-1)}
          >
            <ChevronUpIcon />
          </Button>
          <Button
            size="icon-sm"
            variant="ghost"
            className="max-[959px]:size-10"
            aria-label="下一个匹配"
            title="下一个匹配（Enter）"
            disabled={!total}
            onClick={() => step(1)}
          >
            <ChevronDownIcon />
          </Button>
        </div>
        <div className="flex shrink-0 items-center gap-0.5">
          <Button
            size="icon-sm"
            variant={caseSensitive ? 'secondary' : 'ghost'}
            className="max-[959px]:size-10"
            aria-label="区分大小写"
            aria-pressed={caseSensitive}
            title="区分大小写"
            onClick={() => setCaseSensitive((value) => !value)}
          >
            <CaseSensitiveIcon />
          </Button>
          <Button
            size="icon-sm"
            variant={regex ? 'secondary' : 'ghost'}
            className="max-[959px]:size-10"
            aria-label="使用正则"
            aria-pressed={regex}
            title="使用正则表达式"
            onClick={() => setRegex((value) => !value)}
          >
            <RegexIcon />
          </Button>
          <Button
            size="icon-sm"
            variant={wholeWord ? 'secondary' : 'ghost'}
            className="max-[959px]:size-10"
            aria-label="整词匹配"
            aria-pressed={wholeWord}
            title="整词匹配"
            onClick={() => setWholeWord((value) => !value)}
          >
            <WholeWordIcon />
          </Button>
          <Button
            size="icon-sm"
            variant="ghost"
            className="max-[959px]:size-10"
            aria-label="关闭查找"
            title="关闭查找（Esc）"
            onClick={onClose}
          >
            <XIcon />
          </Button>
        </div>
      </div>

      <div className="flex flex-wrap items-center gap-1.5">
        <Input
          ref={replaceRef}
          aria-label="替换为"
          placeholder="替换为"
          value={replacement}
          spellCheck={false}
          autoComplete="off"
          className="h-7 min-w-0 flex-[1_1_200px] text-xs max-[959px]:h-10"
          onChange={(event) => setReplacement(event.target.value)}
        />
        <Button
          size="sm"
          variant="outline"
          disabled={replaceDisabled}
          title={readOnly ? '文件只读，不能替换' : '替换当前匹配'}
          onClick={replaceOne}
        >
          <ReplaceIcon data-icon="inline-start" />
          替换
        </Button>
        <Button
          size="sm"
          variant="outline"
          disabled={replaceDisabled}
          title={readOnly ? '文件只读，不能替换' : '一次替换全部匹配'}
          onClick={replaceAll}
        >
          <ReplaceAllIcon data-icon="inline-start" />
          全部替换
        </Button>
      </div>

      {result.error ? (
        <p role="alert" className="text-[11px] break-all text-destructive">
          正则表达式无效：{result.error}
        </p>
      ) : null}
    </div>
  )
}

export interface GotoLineBarProps {
  totalLines: number
  inputRef: React.RefObject<HTMLInputElement | null>
  onGo: (line: number) => void
  onClose: () => void
}

/** Ctrl/Cmd+G 的跳到行小条；非法行号就地提示，不改选区。 */
export function GotoLineBar({ totalLines, inputRef, onGo, onClose }: GotoLineBarProps) {
  const [value, setValue] = useState('')
  const [error, setError] = useState<string | null>(null)
  const maxLine = Math.max(1, totalLines)

  useEffect(() => {
    inputRef.current?.focus()
    inputRef.current?.select()
  }, [inputRef])

  function submit() {
    const raw = value.trim()
    if (!/^\d+$/.test(raw)) {
      setError(`请输入 1–${maxLine} 之间的行号`)
      return
    }
    const line = Number(raw)
    if (!Number.isSafeInteger(line) || line < 1 || line > maxLine) {
      setError(`行号超出范围（1–${maxLine}）`)
      return
    }
    setError(null)
    onGo(line)
  }

  return (
    <div
      data-testid="goto-bar"
      className="flex shrink-0 flex-wrap items-center gap-1.5 border-b bg-muted/30 px-2 py-1.5"
    >
      <span className="text-xs whitespace-nowrap text-ink-3">跳到行</span>
      <Input
        ref={inputRef}
        aria-label="跳转到行"
        inputMode="numeric"
        placeholder={String(maxLine)}
        value={value}
        className="h-7 w-24 text-xs max-[959px]:h-10"
        onChange={(event) => {
          setValue(event.target.value)
          setError(null)
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter') {
            event.preventDefault()
            event.stopPropagation()
            submit()
            return
          }
          if (event.key === 'Escape') {
            event.preventDefault()
            event.stopPropagation()
            onClose()
          }
        }}
      />
      <span className="text-[11px] whitespace-nowrap text-ink-3">/ 共 {maxLine} 行</span>
      <Button size="sm" variant="outline" onClick={submit}>
        跳转
      </Button>
      <Button size="sm" variant="ghost" aria-label="关闭跳到行" onClick={onClose}>
        <XIcon data-icon="inline-start" />
        取消
      </Button>
      {error ? (
        <span role="alert" className="text-[11px] text-destructive">
          {error}
        </span>
      ) : null}
    </div>
  )
}
