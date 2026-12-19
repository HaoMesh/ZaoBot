/* 编辑器高亮主题的权威列表（lib 层，供设置与 Shiki 共用，避免 lib 反向依赖 pages）。 */

export const EDITOR_THEMES = [
  'github',
  'one-dark-pro',
  'solarized-light',
  'solarized-dark',
  'monokai',
] as const

export type EditorTheme = (typeof EDITOR_THEMES)[number]

export const EDITOR_THEME_LABELS: Record<EditorTheme, string> = {
  github: 'GitHub（跟随明暗）',
  'one-dark-pro': 'One Dark Pro',
  'solarized-light': 'Solarized Light',
  'solarized-dark': 'Solarized Dark',
  monokai: 'Monokai',
}
