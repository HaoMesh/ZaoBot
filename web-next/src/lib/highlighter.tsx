import * as React from "react"
import {
  createHighlighterCore,
  type GrammarState,
  type HighlighterCore,
} from "shiki/core"
import { createJavaScriptRegexEngine } from "shiki/engine/javascript"
import type { EditorTheme } from "@/lib/editor-theme"

// F-07b 白名单：只注册这几种语言，新增要先改任务书与 ADR-023。
// `plaintext` 不注册语法（渲染层直接走无高亮的 <pre><code>）。
const languages = {
  bash: () => import("shiki/langs/shellscript.mjs"),
  javascript: () => import("shiki/langs/javascript.mjs"),
  json: () => import("shiki/langs/json.mjs"),
  jsx: () => import("shiki/langs/jsx.mjs"),
  nginx: () => import("shiki/langs/nginx.mjs"),
  rust: () => import("shiki/langs/rust.mjs"),
  tsx: () => import("shiki/langs/tsx.mjs"),
  typescript: () => import("shiki/langs/typescript.mjs"),
  yaml: () => import("shiki/langs/yaml.mjs"),
  markdown: () => import("shiki/langs/markdown.mjs"),
  html: () => import("shiki/langs/html.mjs"),
  xml: () => import("shiki/langs/xml.mjs"),
  css: () => import("shiki/langs/css.mjs"),
  scss: () => import("shiki/langs/scss.mjs"),
  php: () => import("shiki/langs/php.mjs"),
  python: () => import("shiki/langs/python.mjs"),
  go: () => import("shiki/langs/go.mjs"),
  sql: () => import("shiki/langs/sql.mjs"),
  toml: () => import("shiki/langs/toml.mjs"),
  ini: () => import("shiki/langs/ini.mjs"),
  dockerfile: () => import("shiki/langs/dockerfile.mjs"),
  makefile: () => import("shiki/langs/makefile.mjs"),
}

const aliases: Record<string, keyof typeof languages> = {
  js: "javascript",
  sh: "bash",
  shell: "bash",
  shellscript: "bash",
  ts: "typescript",
  yml: "yaml",
  py: "python",
  golang: "go",
  md: "markdown",
  docker: "dockerfile",
  make: "makefile",
}

/* 编辑器主题 → shiki 主题名。github 保留原来的明/暗双主题；其余固定主题
 * 用同一个主题填满两个槽位，这样现有渲染层的 `text-(--shiki-light)
 * dark:text-(--shiki-dark)` 类不用改，明暗模式下的颜色也保持一致。
 * 主题 id 的权威列表在 editor-settings.ts（这里只做 type-only 引用）。 */
const themeSlots: Record<EditorTheme, { light: string; dark: string }> = {
  github: { light: "github-light", dark: "github-dark" },
  "one-dark-pro": { light: "one-dark-pro", dark: "one-dark-pro" },
  "solarized-light": { light: "solarized-light", dark: "solarized-light" },
  "solarized-dark": { light: "solarized-dark", dark: "solarized-dark" },
  monokai: { light: "monokai", dark: "monokai" },
}

/* 未知/损坏的主题 id 一律回退 github，绝不抛错。 */
function resolveTheme(theme: string): EditorTheme {
  return Object.prototype.hasOwnProperty.call(themeSlots, theme)
    ? (theme as EditorTheme)
    : "github"
}

let highlighter: Promise<HighlighterCore> | undefined

function getHighlighter() {
  highlighter ??= createHighlighterCore({
    themes: [
      import("shiki/themes/github-light.mjs"),
      import("shiki/themes/github-dark.mjs"),
      import("shiki/themes/one-dark-pro.mjs"),
      import("shiki/themes/solarized-light.mjs"),
      import("shiki/themes/solarized-dark.mjs"),
      import("shiki/themes/monokai.mjs"),
    ],
    langs: [],
    engine: createJavaScriptRegexEngine({ forgiving: true }),
  })

  return highlighter
}

function getLanguage(language: string) {
  const name = language.toLowerCase().trim()

  if (!name || name === "plaintext" || name === "text") {
    return null
  }

  if (name in languages) {
    return name as keyof typeof languages
  }

  return aliases[name] ?? null
}

// Loads a language and returns a highlighter for it, or null for a language
// that is not listed. The caller imports this module with `import()` so shiki
// stays out of the main chunk. `theme` is optional and defaults to the
// existing github light/dark pair, so older callers keep working unchanged.
export async function loadHighlighter(language: string, theme = "github") {
  const lang = getLanguage(language)

  if (!lang) {
    return null
  }

  const shiki = await getHighlighter()
  const slots = themeSlots[resolveTheme(theme)]

  if (!shiki.getLoadedLanguages().includes(lang)) {
    await shiki.loadLanguage(languages[lang])
  }

  return {
    // Returns one React node per line, and the grammar state after the last
    // line. Pass that state back to continue where the code left off.
    highlight(code: string, state?: GrammarState) {
      const tokens = shiki.codeToTokens(code, {
        lang,
        themes: slots,
        defaultColor: false,
        grammarState: state,
      }).tokens

      return {
        lines: tokens.map((line) =>
          line.map((token, index) => (
            <span
              key={index}
              style={token.htmlStyle as React.CSSProperties}
              className="text-(--shiki-light) dark:text-(--shiki-dark)"
            >
              {token.content}
            </span>
          ))
        ),
        state: shiki.getLastGrammarState(tokens),
      }
    },
  }
}

// Returns one React node per line, or null for a language that is not listed.
export async function highlightCode(code: string, language: string, theme = "github") {
  const highlighter = await loadHighlighter(language, theme)

  return highlighter ? highlighter.highlight(code).lines : null
}
