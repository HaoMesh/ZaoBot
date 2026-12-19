/* 自动括号/引号与括号匹配的纯函数。 */

import type { TextEdit } from '@/components/editor/editor-find'

const OPEN_TO_CLOSE: Record<string, string> = {
  '(': ')',
  '[': ']',
  '{': '}',
  '"': '"',
  "'": "'",
  '`': '`',
}

const CLOSE_TO_OPEN: Record<string, string> = Object.fromEntries(
  Object.entries(OPEN_TO_CLOSE).map(([open, close]) => [close, open]),
)

/** 输入开括号/引号：无选区插入一对并把光标放到中间；有选区包裹选区。
 * 输入闭括号且后面正好是同一个闭括号：只移动光标，不重复插入。 */
export function autoPairEdit(
  value: string,
  start: number,
  end: number,
  key: string,
): TextEdit | null {
  if (key.length !== 1) return null
  const close = OPEN_TO_CLOSE[key]
  if (close) {
    if (start !== end) {
      return {
        start,
        end,
        insert: key + value.slice(start, end) + close,
        selectionStart: start + 1,
        selectionEnd: end + 1,
      }
    }
    const caret = start + 1
    return { start, end, insert: key + close, selectionStart: caret, selectionEnd: caret }
  }
  if (start === end && CLOSE_TO_OPEN[key] && value[start] === key) {
    return { start: start + 1, end: start + 1, insert: '', selectionStart: start + 1, selectionEnd: start + 1 }
  }
  return null
}

/** 光标在两个成对字符之间按 Backspace：一次删掉一对。 */
export function backspacePairEdit(value: string, start: number, end: number): TextEdit | null {
  if (start !== end || start < 1) return null
  const open = value[start - 1]
  const close = value[start]
  if (!open || !close || OPEN_TO_CLOSE[open] !== close) return null
  return { start: start - 1, end: start + 1, insert: '', selectionStart: start - 1, selectionEnd: start - 1 }
}

/** 找与 offset 处（或前一个字符）括号配对的字符索引；不是括号/未配对返回 null。 */
export function matchingBracket(value: string, offset: number): number | null {
  if (!value) return null
  let index = offset
  if (!OPEN_TO_CLOSE[value[index]] && !CLOSE_TO_OPEN[value[index]]) index -= 1
  const char = value[index]
  if (!char) return null
  const close = OPEN_TO_CLOSE[char]
  if (close) {
    let depth = 0
    for (let i = index; i < value.length; i += 1) {
      if (value[i] === char) depth += 1
      else if (value[i] === close) {
        depth -= 1
        if (depth === 0) return i
      }
    }
    return null
  }
  const open = CLOSE_TO_OPEN[char]
  if (!open) return null
  let depth = 0
  for (let i = index; i >= 0; i -= 1) {
    if (value[i] === char) depth += 1
    else if (value[i] === open) {
      depth -= 1
      if (depth === 0) return i
    }
  }
  return null
}
