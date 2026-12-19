/* 编辑器偏好（本批扩到）：自动换行、字号、显示行号、语法高亮、Tab 宽度、
 * 高亮主题。
 *
 * - 存在 localStorage 的 `zaobot.files.editor.settings`，按字段逐个校验；
 *   读取/JSON 解析失败或存储不可用（隐私模式、配额）都回退默认值，
 *   不抛错、不影响编辑器打开。
 * - 旧版本只存了 wrap/fontSize/lineNumbers：缺失的新字段（highlight/tabSize/
 *   theme）按默认值补齐，旧配置不会因为多出字段被整体丢弃。
 * - 字号决定行高：行号列和 textarea 必须用同一个 lineHeight，否则行号会错位；
 *   `editorLineHeight` 是唯一来源，滚动定位也用它。
 * - 自动换行打开后，固定行号列与视觉换行后的行不再一一对应（原生 textarea
 *   的已知限制）；这里不伪造行号，关掉换行即恢复对齐。
 * - 这是纯前端偏好，不改全局主题，也不进后端。 */

export const EDITOR_SETTINGS_KEY = 'zaobot.files.editor.settings'

export const EDITOR_FONT_SIZES = [12, 13, 14, 16] as const

export type EditorFontSize = (typeof EDITOR_FONT_SIZES)[number]

/** Tab 宽度（空格数）；Tab/Shift+Tab 与自动缩进都用它。 */
export const EDITOR_TAB_SIZES = [2, 4, 8] as const

export type EditorTabSize = (typeof EDITOR_TAB_SIZES)[number]

import {
  EDITOR_THEMES,
  EDITOR_THEME_LABELS,
  type EditorTheme,
} from '@/lib/editor-theme'

export { EDITOR_THEMES, EDITOR_THEME_LABELS, type EditorTheme }

export interface EditorSettings {
  /** 自动换行；关闭时保持横向滚动（原来的 wrap="off"）。 */
  wrap: boolean
  fontSize: EditorFontSize
  /** 显示左侧行号列。 */
  lineNumbers: boolean
  /** 编辑区语法高亮覆盖层；自动换行/大文件/纯文本时会自动停用。 */
  highlight: boolean
  /** Tab / 自动缩进使用几个空格。 */
  tabSize: EditorTabSize
  /** 语法高亮主题；未知值回退 github。 */
  theme: EditorTheme
}

export const DEFAULT_EDITOR_SETTINGS: EditorSettings = {
  wrap: false,
  fontSize: 13,
  lineNumbers: true,
  highlight: true,
  tabSize: 4,
  theme: 'github',
}

/** 字号 → 行高（px）。13px 仍是 20px，与旧的 leading-5 视觉一致。 */
export function editorLineHeight(fontSize: EditorFontSize): number {
  return Math.round(fontSize * 1.55)
}

function defaultStorage(): Storage | undefined {
  try {
    return typeof window === 'undefined' ? undefined : window.localStorage
  } catch {
    /* 某些隐私模式下访问 localStorage 本身就会抛 */
    return undefined
  }
}

/** 读取偏好；任何异常或非法字段都回退默认值（合法字段仍采用）。 */
export function loadEditorSettings(storage: Storage | undefined = defaultStorage()): EditorSettings {
  try {
    const raw = storage?.getItem(EDITOR_SETTINGS_KEY)
    if (!raw) return DEFAULT_EDITOR_SETTINGS
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object') return DEFAULT_EDITOR_SETTINGS
    const data = parsed as Record<string, unknown>
    const fontSize = EDITOR_FONT_SIZES.includes(data.fontSize as EditorFontSize)
      ? (data.fontSize as EditorFontSize)
      : DEFAULT_EDITOR_SETTINGS.fontSize
    const tabSize = EDITOR_TAB_SIZES.includes(data.tabSize as EditorTabSize)
      ? (data.tabSize as EditorTabSize)
      : DEFAULT_EDITOR_SETTINGS.tabSize
    const theme = EDITOR_THEMES.includes(data.theme as EditorTheme)
      ? (data.theme as EditorTheme)
      : DEFAULT_EDITOR_SETTINGS.theme
    return {
      wrap: typeof data.wrap === 'boolean' ? data.wrap : DEFAULT_EDITOR_SETTINGS.wrap,
      fontSize,
      lineNumbers:
        typeof data.lineNumbers === 'boolean'
          ? data.lineNumbers
          : DEFAULT_EDITOR_SETTINGS.lineNumbers,
      highlight:
        typeof data.highlight === 'boolean'
          ? data.highlight
          : DEFAULT_EDITOR_SETTINGS.highlight,
      tabSize,
      theme,
    }
  } catch {
    return DEFAULT_EDITOR_SETTINGS
  }
}

/** 写入偏好；失败只影响持久化，不打断本次编辑。 */
export function saveEditorSettings(
  settings: EditorSettings,
  storage: Storage | undefined = defaultStorage(),
): void {
  try {
    storage?.setItem(EDITOR_SETTINGS_KEY, JSON.stringify(settings))
  } catch {
    /* 隐私模式/配额不足：设置只在本次会话生效 */
  }
}
