/* CodeMirror 6 编辑内核（ShadowRoot 版）。
 *
 * 为什么放 ShadowRoot：CM6 的 style-mod 在 document 上会创建 <style>，被
 * `style-src 'self'` 拦截；ShadowRoot 没有 head 但有 adoptedStyleSheets，
 * style-mod 会自动改用构造样式表。spike 见 docs/spike/CodeMirror6-CSP-spike.md。
 *
 * 本组件只负责编辑内核：文本、选区、命令、语言、主题、行号/换行/Tab 设置。
 * 保存、再认证、预览、标签页、分屏仍由 editor.tsx/workspace.tsx 持有。 */

import { useEffect, useLayoutEffect, useRef } from 'react'
import {
  Compartment,
  EditorSelection,
  EditorState,
  type Extension,
} from '@codemirror/state'
import {
  EditorView,
  crosshairCursor,
  drawSelection,
  dropCursor,
  highlightActiveLine,
  keymap,
  lineNumbers,
  rectangularSelection,
} from '@codemirror/view'
import {
  copyLineDown,
  defaultKeymap,
  history,
  historyKeymap,
  indentWithTab,
  moveLineDown,
  moveLineUp,
  toggleComment,
} from '@codemirror/commands'
import {
  bracketMatching,
  foldGutter,
  foldKeymap,
  indentOnInput,
  indentUnit,
  syntaxHighlighting,
  HighlightStyle,
} from '@codemirror/language'
import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  completionKeymap,
} from '@codemirror/autocomplete'
import { oneDarkHighlightStyle } from '@codemirror/theme-one-dark'
import { tags as t } from '@lezer/highlight'
import type { EditorSettings, EditorTheme } from './editor-settings'
import type { PreviewLanguage } from '@/lib/files'
import type { TextEdit } from './editor-find'
import { loadLanguage } from './codemirror-languages'

export interface CodeMirrorCursor {
  line: number
  column: number
  selected: number
}

export interface CodeMirrorHandle {
  view: EditorView
  focus: () => void
  getValue: () => string
  getSelection: () => { from: number; to: number }
  setSelection: (from: number, to: number, focus?: boolean) => void
  gotoLine: (line: number) => void
  applyEdit: (edit: TextEdit) => void
}

export interface CodeMirrorEditorProps {
  value: string
  language: PreviewLanguage
  readOnly: boolean
  active: boolean
  dark: boolean
  settings: EditorSettings
  onChange: (value: string) => void
  onCursor: (cursor: CodeMirrorCursor) => void
  onReady?: (handle: CodeMirrorHandle) => void
  onFind?: () => void
  onGoto?: () => void
}

const views = new WeakMap<HTMLElement, EditorView>()

/** 测试/调试用：从编辑器 host 取到底层 EditorView。 */
export function editorViewFor(host: HTMLElement | null | undefined): EditorView | undefined {
  return host ? views.get(host) : undefined
}

const FONT_STACK = 'ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace'

interface ThemeSpec {
  dark: boolean
  background: string
  foreground: string
  gutterBg: string
  gutterFg: string
  selection: string
  activeLine: string
  caret: string
  highlight: HighlightStyle
}

const GITHUB_LIGHT = HighlightStyle.define([
  { tag: t.comment, color: 'var(--cm-ghl-comment)', fontStyle: 'italic' },
  { tag: [t.keyword, t.modifier, t.operatorKeyword], color: 'var(--cm-ghl-keyword)' },
  { tag: [t.string, t.special(t.string)], color: 'var(--cm-ghl-string)' },
  { tag: [t.number, t.bool, t.null], color: 'var(--cm-ghl-number)' },
  { tag: [t.function(t.variableName), t.function(t.propertyName)], color: 'var(--cm-ghl-function)' },
  { tag: [t.typeName, t.className, t.namespace], color: 'var(--cm-ghl-type)' },
  { tag: [t.variableName, t.propertyName, t.attributeName], color: 'var(--cm-ghl-variable)' },
  { tag: [t.tagName, t.angleBracket], color: 'var(--cm-ghl-type)' },
  { tag: t.heading, color: 'var(--cm-ghl-heading)', fontWeight: '600' },
  { tag: [t.link, t.url], color: 'var(--cm-ghl-link)', textDecoration: 'underline' },
])

const SOLARIZED_LIGHT = HighlightStyle.define([
  { tag: t.comment, color: 'var(--cm-sol-comment)', fontStyle: 'italic' },
  { tag: [t.keyword, t.modifier], color: 'var(--cm-sol-keyword)' },
  { tag: [t.string, t.special(t.string)], color: 'var(--cm-sol-string)' },
  { tag: [t.number, t.bool, t.null], color: 'var(--cm-sol-number)' },
  { tag: [t.function(t.variableName), t.function(t.propertyName)], color: 'var(--cm-sol-function)' },
  { tag: [t.typeName, t.className], color: 'var(--cm-sol-type)' },
  { tag: [t.variableName, t.propertyName, t.attributeName], color: 'var(--cm-sol-variable)' },
  { tag: t.heading, color: 'var(--cm-sol-heading)', fontWeight: '600' },
  { tag: [t.link, t.url], color: 'var(--cm-sol-link)', textDecoration: 'underline' },
])

const SOLARIZED_DARK = HighlightStyle.define([
  { tag: t.comment, color: 'var(--cm-sold-comment)', fontStyle: 'italic' },
  { tag: [t.keyword, t.modifier], color: 'var(--cm-sold-keyword)' },
  { tag: [t.string, t.special(t.string)], color: 'var(--cm-sold-string)' },
  { tag: [t.number, t.bool, t.null], color: 'var(--cm-sold-number)' },
  { tag: [t.function(t.variableName), t.function(t.propertyName)], color: 'var(--cm-sold-function)' },
  { tag: [t.typeName, t.className], color: 'var(--cm-sold-type)' },
  { tag: [t.variableName, t.propertyName, t.attributeName], color: 'var(--cm-sold-variable)' },
  { tag: t.heading, color: 'var(--cm-sold-heading)', fontWeight: '600' },
  { tag: [t.link, t.url], color: 'var(--cm-sold-link)', textDecoration: 'underline' },
])

const MONOKAI = HighlightStyle.define([
  { tag: t.comment, color: 'var(--cm-mono-comment)', fontStyle: 'italic' },
  { tag: [t.keyword, t.modifier], color: 'var(--cm-mono-keyword)' },
  { tag: [t.string, t.special(t.string)], color: 'var(--cm-mono-string)' },
  { tag: [t.number, t.bool, t.null], color: 'var(--cm-mono-number)' },
  { tag: [t.function(t.variableName), t.function(t.propertyName)], color: 'var(--cm-mono-function)' },
  { tag: [t.typeName, t.className], color: 'var(--cm-mono-type)' },
  { tag: [t.variableName, t.propertyName, t.attributeName], color: 'var(--cm-mono-variable)' },
  { tag: t.heading, color: 'var(--cm-mono-heading)', fontWeight: '600' },
  { tag: [t.link, t.url], color: 'var(--cm-mono-link)', textDecoration: 'underline' },
])

function themeSpec(theme: EditorTheme, darkApp: boolean): ThemeSpec {
  switch (theme) {
    case 'one-dark-pro':
      return {
        dark: true,
        background: 'var(--cm-od-bg)',
        foreground: 'var(--cm-od-fg)',
        gutterBg: 'var(--cm-od-gutter-bg)',
        gutterFg: 'var(--cm-od-gutter-fg)',
        selection: 'var(--cm-od-selection)',
        activeLine: 'var(--cm-od-active)',
        caret: 'var(--cm-od-caret)',
        highlight: oneDarkHighlightStyle,
      }
    case 'solarized-light':
      return {
        dark: false,
        background: 'var(--cm-sol-bg)',
        foreground: 'var(--cm-sol-fg)',
        gutterBg: 'var(--cm-sol-gutter-bg)',
        gutterFg: 'var(--cm-sol-gutter-fg)',
        selection: 'var(--cm-sol-selection)',
        activeLine: 'var(--cm-sol-active)',
        caret: 'var(--cm-sol-caret)',
        highlight: SOLARIZED_LIGHT,
      }
    case 'solarized-dark':
      return {
        dark: true,
        background: 'var(--cm-sold-bg)',
        foreground: 'var(--cm-sold-fg)',
        gutterBg: 'var(--cm-sold-gutter-bg)',
        gutterFg: 'var(--cm-sold-gutter-fg)',
        selection: 'var(--cm-sold-selection)',
        activeLine: 'var(--cm-sold-active)',
        caret: 'var(--cm-sold-caret)',
        highlight: SOLARIZED_DARK,
      }
    case 'monokai':
      return {
        dark: true,
        background: 'var(--cm-mono-bg)',
        foreground: 'var(--cm-mono-fg)',
        gutterBg: 'var(--cm-mono-gutter-bg)',
        gutterFg: 'var(--cm-mono-gutter-fg)',
        selection: 'var(--cm-mono-selection)',
        activeLine: 'var(--cm-mono-active)',
        caret: 'var(--cm-mono-caret)',
        highlight: MONOKAI,
      }
    case 'github':
    default:
      return darkApp
        ? {
            dark: true,
            background: 'var(--cm-ghd-bg)',
            foreground: 'var(--cm-ghd-fg)',
            gutterBg: 'var(--cm-ghd-gutter-bg)',
            gutterFg: 'var(--cm-ghd-gutter-fg)',
            selection: 'var(--cm-ghd-selection)',
            activeLine: 'var(--cm-ghd-active)',
            caret: 'var(--cm-ghd-caret)',
            highlight: oneDarkHighlightStyle,
          }
        : {
            dark: false,
            background: 'transparent',
            foreground: 'var(--foreground)',
            gutterBg: 'transparent',
            gutterFg: 'var(--ink-3)',
            selection: 'var(--cm-ghl-selection)',
            activeLine: 'color-mix(in srgb, var(--foreground) 4%, transparent)',
            caret: 'var(--foreground)',
            highlight: GITHUB_LIGHT,
          }
  }
}

function baseTheme(spec: ThemeSpec, settings: EditorSettings): Extension {
  return EditorView.theme(
    {
      '&': {
        height: '100%',
        fontSize: `${settings.fontSize}px`,
        backgroundColor: spec.background,
        color: spec.foreground,
      },
      '.cm-scroller': {
        fontFamily: FONT_STACK,
        lineHeight: `${Math.round(settings.fontSize * 1.55)}px`,
        overflow: 'auto',
      },
      '.cm-content': { padding: '8px 0', caretColor: spec.caret },
      '.cm-line': { padding: '0 10px' },
      '.cm-gutters': {
        backgroundColor: spec.gutterBg,
        color: spec.gutterFg,
        border: 'none',
      },
      '.cm-activeLine': { backgroundColor: spec.activeLine },
      '.cm-activeLineGutter': { backgroundColor: spec.activeLine },
      '.cm-selectionBackground, ::selection': { backgroundColor: spec.selection },
      '.cm-cursor, .cm-dropCursor': { borderLeftColor: spec.caret },
      '.cm-tooltip': {
        border: '1px solid var(--border)',
        backgroundColor: 'var(--popover)',
        color: 'var(--popover-foreground)',
      },
      '.cm-panels': { backgroundColor: 'var(--card)', color: 'var(--foreground)' },
      '.cm-searchMatch': {
        backgroundColor: 'color-mix(in srgb, var(--primary) 22%, transparent)',
      },
      '.cm-searchMatch.cm-searchMatch-selected': {
        backgroundColor: 'color-mix(in srgb, var(--primary) 40%, transparent)',
      },
    },
    { dark: spec.dark },
  )
}

function gutterExtensions(enabled: boolean): Extension {
  return enabled ? [lineNumbers(), foldGutter()] : []
}

export function CodeMirrorEditor({
  value,
  language,
  readOnly,
  active,
  dark,
  settings,
  onChange,
  onCursor,
  onReady,
  onFind,
  onGoto,
}: CodeMirrorEditorProps) {
  const hostRef = useRef<HTMLDivElement>(null)
  const viewRef = useRef<EditorView | null>(null)
  const valueRef = useRef(value)
  valueRef.current = value
  const settingsRef = useRef(settings)
  settingsRef.current = settings
  const darkRef = useRef(dark)
  darkRef.current = dark
  const readOnlyRef = useRef(readOnly)
  readOnlyRef.current = readOnly
  const onChangeRef = useRef(onChange)
  onChangeRef.current = onChange
  const onCursorRef = useRef(onCursor)
  onCursorRef.current = onCursor
  const onFindRef = useRef(onFind)
  onFindRef.current = onFind
  const onGotoRef = useRef(onGoto)
  onGotoRef.current = onGoto
  const languageConf = useRef(new Compartment()).current
  const readOnlyConf = useRef(new Compartment()).current
  const wrapConf = useRef(new Compartment()).current
  const gutterConf = useRef(new Compartment()).current
  const tabConf = useRef(new Compartment()).current
  const themeConf = useRef(new Compartment()).current

  const initialExtensions = (): Extension[] => {
    const spec = themeSpec(settingsRef.current.theme, darkRef.current)
    return [
      history(),
      drawSelection(),
      dropCursor(),
      EditorState.allowMultipleSelections.of(true),
      rectangularSelection(),
      crosshairCursor(),
      highlightActiveLine(),
      indentOnInput(),
      bracketMatching(),
      closeBrackets(),
      autocompletion(),
      keymap.of([
        ...closeBracketsKeymap,
        ...defaultKeymap,
        ...historyKeymap,
        ...foldKeymap,
        ...completionKeymap,
        indentWithTab,
        { key: 'Mod-d', run: copyLineDown },
        { key: 'Alt-ArrowUp', run: moveLineUp },
        { key: 'Alt-ArrowDown', run: moveLineDown },
        { key: 'Mod-/', run: toggleComment },
        { key: 'Mod-f', run: () => { onFindRef.current?.(); return true } },
        { key: 'Mod-g', run: () => { onGotoRef.current?.(); return true } },
      ]),
      gutterConf.of(gutterExtensions(settingsRef.current.lineNumbers)),
      wrapConf.of(settingsRef.current.wrap ? EditorView.lineWrapping : []),
      readOnlyConf.of([
        EditorState.readOnly.of(readOnlyRef.current),
        EditorView.editable.of(!readOnlyRef.current),
      ]),
      tabConf.of([
        EditorState.tabSize.of(settingsRef.current.tabSize),
        indentUnit.of(' '.repeat(settingsRef.current.tabSize)),
        EditorView.theme({ '.cm-content': { tabSize: String(settingsRef.current.tabSize) } }),
      ]),
      themeConf.of([
        baseTheme(spec, settingsRef.current),
        settingsRef.current.highlight ? syntaxHighlighting(spec.highlight) : [],
      ]),
      languageConf.of([]),
    ]
  }

  useLayoutEffect(() => {
    const host = hostRef.current
    if (!host) return
    const shadow = host.shadowRoot ?? host.attachShadow({ mode: 'open' })
    shadow.replaceChildren()
    const mount = document.createElement('div')
    mount.setAttribute('data-codemirror-mount', '')
    mount.style.height = '100%'
    shadow.appendChild(mount)
    const view = new EditorView({
      parent: mount,
      state: EditorState.create({
        doc: valueRef.current,
        extensions: [
          ...initialExtensions(),
          EditorView.contentAttributes.of({
            'aria-label': '文件内容',
            'aria-multiline': 'true',
            spellcheck: 'false',
            autocapitalize: 'off',
            autocorrect: 'off',
          }),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) {
              const text = update.state.doc.toString()
              valueRef.current = text
              onChangeRef.current(text)
            }
            if (update.docChanged || update.selectionSet) {
              const range = update.state.selection.main
              const line = update.state.doc.lineAt(range.head)
              onCursorRef.current({
                line: line.number,
                column: range.head - line.from + 1,
                selected: range.to - range.from,
              })
            }
          }),
        ],
      }),
    })
    viewRef.current = view
    views.set(host, view)
    onReady?.({
      view,
      focus: () => view.focus(),
      getValue: () => view.state.doc.toString(),
      getSelection: () => {
        const range = view.state.selection.main
        return { from: range.from, to: range.to }
      },
      setSelection: (from, to, focus = true) => {
        const doc = view.state.doc
        const safeFrom = Math.max(0, Math.min(from, doc.length))
        const safeTo = Math.max(safeFrom, Math.min(to, doc.length))
        if (focus) view.focus()
        view.dispatch({
          selection: EditorSelection.range(safeFrom, safeTo),
          scrollIntoView: true,
        })
      },
      gotoLine: (line) => {
        const target = Math.max(1, Math.min(line, view.state.doc.lines))
        const info = view.state.doc.line(target)
        view.focus()
        view.dispatch({
          selection: EditorSelection.range(info.from, info.to),
          scrollIntoView: true,
        })
      },
      applyEdit: (edit) => {
        const doc = view.state.doc
        const from = Math.max(0, Math.min(edit.start, doc.length))
        const to = Math.max(from, Math.min(edit.end, doc.length))
        const max = doc.length - (to - from) + edit.insert.length
        view.dispatch({
          changes: { from, to, insert: edit.insert },
          selection: EditorSelection.range(
            Math.max(0, Math.min(edit.selectionStart, max)),
            Math.max(0, Math.min(edit.selectionEnd, max)),
          ),
          scrollIntoView: true,
        })
        view.focus()
      },
    })
    return () => {
      views.delete(host)
      view.destroy()
      shadow.replaceChildren()
      viewRef.current = null
    }
    // 只创建一次；后续变化走 compartment reconfigure。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  useEffect(() => {
    const view = viewRef.current
    if (!view) return
    if (value !== view.state.doc.toString()) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: value } })
    }
  }, [value])

  useEffect(() => {
    const view = viewRef.current
    if (!view) return
    let cancelled = false
    void loadLanguage(language).then((extension) => {
      if (cancelled || !viewRef.current) return
      viewRef.current.dispatch({ effects: languageConf.reconfigure(extension ?? []) })
    })
    return () => {
      cancelled = true
    }
  }, [language, languageConf])

  useEffect(() => {
    const view = viewRef.current
    if (!view) return
    view.dispatch({
      effects: readOnlyConf.reconfigure([
        EditorState.readOnly.of(readOnly),
        EditorView.editable.of(!readOnly),
      ]),
    })
  }, [readOnly, readOnlyConf])

  useEffect(() => {
    const view = viewRef.current
    if (!view) return
    const spec = themeSpec(settings.theme, dark)
    view.dispatch({
      effects: [
        themeConf.reconfigure([
          baseTheme(spec, settings),
          settings.highlight ? syntaxHighlighting(spec.highlight) : [],
        ]),
        wrapConf.reconfigure(settings.wrap ? EditorView.lineWrapping : []),
        gutterConf.reconfigure(gutterExtensions(settings.lineNumbers)),
        tabConf.reconfigure([
          EditorState.tabSize.of(settings.tabSize),
          indentUnit.of(' '.repeat(settings.tabSize)),
          EditorView.theme({ '.cm-content': { tabSize: String(settings.tabSize) } }),
        ]),
      ],
    })
  }, [dark, settings, gutterConf, tabConf, themeConf, wrapConf])

  useEffect(() => {
    if (!active) return
    const view = viewRef.current
    if (!view) return
    view.requestMeasure()
    view.focus()
  }, [active])

  return <div ref={hostRef} className="h-full w-full min-w-0" data-testid="editor-codemirror" />
}
