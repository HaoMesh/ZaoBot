import * as React from "react"

// F-07b：shiki 只能按需进入。本文件顶层不 import 高亮实现，只在第一个
// 带白名单语言的代码块渲染时 `import()`；类型引用会被 TypeScript 擦除。
type HighlighterModule = typeof import("@/lib/highlighter")
type Highlighter = Awaited<ReturnType<HighlighterModule["loadHighlighter"]>>

// 白名单（与 ADR-023 一致）。`plaintext` 不在其中：它直接走无高亮渲染，
// 既不加载 shiki 也不加载任何语法。
export const HIGHLIGHT_LANGUAGES: ReadonlySet<string> = new Set([
  // fileLanguage() 的 preview 值（typescript/javascript），以及 ts/js 别名。
  "typescript",
  "javascript",
  "ts",
  "tsx",
  "js",
  "jsx",
  "json",
  "bash",
  "sh",
  "yaml",
  "rust",
  "nginx",
  "markdown",
  "html",
  "xml",
  "css",
  "scss",
  "php",
  "python",
  "go",
  "sql",
  "toml",
  "ini",
  "dockerfile",
  "makefile",
])

export function useHighlightedCode(value: string, language: string, theme = "github") {
  // A trailing newline would render as an extra empty line.
  const code = value.endsWith("\n") ? value.slice(0, -1) : value
  const name = language.toLowerCase().trim()
  // 主题是可选的；空值/缺省保持原来的 github 明暗双主题。主题 id 的合法性由
  // highlighter 自己兜底（未知值回退 github），这里只做缓存键。
  const themeName = theme.trim() || "github"
  const [loaded, setLoaded] = React.useState<{
    language: string
    theme: string
    highlighter: Highlighter
  } | null>(null)
  const [broken, setBroken] = React.useState(false)
  const highlighter =
    !broken && loaded?.language === name && loaded?.theme === themeName
      ? loaded.highlighter
      : null

  React.useEffect(() => {
    let cancelled = false

    setBroken(false)

    if (!HIGHLIGHT_LANGUAGES.has(name)) {
      setLoaded(null)
      return
    }

    import("@/lib/highlighter")
      .then(({ loadHighlighter }) => loadHighlighter(name, themeName))
      .then((next) => {
        if (!cancelled) {
          setLoaded({ language: name, theme: themeName, highlighter: next })
        }
      })
      .catch(() => {
        // 加载失败（断网/产物缺失）：停在无高亮状态，不向界面抛错。
        if (!cancelled) {
          setLoaded(null)
        }
      })

    return () => {
      cancelled = true
    }
  }, [name, themeName])

  // The complete lines, highlighted. While the code streams, only the new
  // lines are tokenized, starting from the grammar state of the last one.
  const [done, setDone] = React.useState<{
    highlighter: typeof highlighter
    text: string
    lines: React.ReactNode[]
    state?: Parameters<NonNullable<typeof highlighter>["highlight"]>[1]
  }>({ highlighter: null, text: "", lines: [] })

  let next = done
  const end = code.lastIndexOf("\n") + 1

  try {
    if (next.highlighter !== highlighter || !code.startsWith(next.text)) {
      next = { highlighter, text: "", lines: [] }
    }

    if (highlighter && end > next.text.length) {
      const result = highlighter.highlight(
        code.slice(next.text.length, end - 1),
        next.state
      )

      next = {
        highlighter,
        text: code.slice(0, end),
        lines: [...next.lines, ...result.lines],
        state: result.state,
      }
    }
  } catch {
    // 语法/引擎异常同样退化：丢弃 token，按纯文本渲染，且不再重试。
    setBroken(true)
    next = done
  }

  if (next !== done) {
    setDone(next)
  }

  // The last line is still being written, so it is tokenized on every render.
  const tail = code.slice(end)

  return React.useMemo(() => {
    if (!highlighter) {
      return code.split("\n")
    }

    try {
      return [...next.lines, highlighter.highlight(tail, next.state).lines[0]]
    } catch {
      return code.split("\n")
    }
  }, [code, highlighter, next, tail])
}
