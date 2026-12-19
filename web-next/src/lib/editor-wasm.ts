/* Rust/WASM 编辑核心的懒加载入口。
 *
 * 动态 import 放在这里：Vite 会把 wasm 胶水和 `.wasm` 单独打包，语言不匹配
 * 的页面不会加载它。任何失败（产物缺失、CSP 不允许编译 WASM、实例化异常）
 * 都返回 `null`，调用方继续用现有 Shiki，不向界面抛错。
 */

export interface EditorWasmToken {
  text: string
  scope: string
  color: string | null
}

export interface EditorWasmLine {
  tokens: EditorWasmToken[]
}

export interface EditorWasm {
  /** 不支持的返回 `null`；调用方应回退 Shiki。 */
  highlight(text: string, language: string): EditorWasmLine[] | null
}

/** 构建期总开关：`VITE_EDITOR_WASM=off` 时完全不尝试 wasm，只用 Shiki。 */
const WASM_ENABLED = import.meta.env.VITE_EDITOR_WASM !== 'off'

/** 与 `crates/editor-wasm` 的 `supported_language` 对齐；前端的预览语言是规范名。 */
const SUPPORTED_LANGUAGES: ReadonlySet<string> = new Set([
  'rust',
  'javascript',
  'typescript',
  'json',
  'yaml',
  'bash',
  'markdown',
  'shell',
])

export function wasmSupportedLanguage(language: string): boolean {
  return WASM_ENABLED && SUPPORTED_LANGUAGES.has(language.toLowerCase().trim())
}

let loading: Promise<EditorWasm | null> | undefined

function normalizeToken(value: unknown): EditorWasmToken | null {
  if (typeof value !== 'object' || value === null) return null
  const token = value as Record<string, unknown>
  if (typeof token.text !== 'string') return null
  return {
    text: token.text,
    scope: typeof token.scope === 'string' ? token.scope : '',
    color: typeof token.color === 'string' ? token.color : null,
  }
}

function normalizeLines(value: unknown): EditorWasmLine[] | null {
  if (!Array.isArray(value)) return null
  return value.map((line) => {
    if (typeof line !== 'object' || line === null) return { tokens: [] }
    const tokens = (line as Record<string, unknown>).tokens
    if (!Array.isArray(tokens)) return { tokens: [] }
    return {
      tokens: tokens
        .map(normalizeToken)
        .filter((token): token is EditorWasmToken => token !== null),
    }
  })
}

export function loadEditorWasm(): Promise<EditorWasm | null> {
  if (!WASM_ENABLED) return Promise.resolve(null)
  loading ??= (async () => {
    try {
      const module = await import('@/lib/editor-wasm/editor_wasm.js')
      await module.default()
      return {
        highlight(text, language) {
          const name = language.toLowerCase().trim()
          if (!SUPPORTED_LANGUAGES.has(name)) return null
          try {
            return normalizeLines(module.highlight(text, name))
          } catch {
            return null
          }
        },
      }
    } catch {
      /* 产物缺失或 CSP 拒绝 WebAssembly：静默降级，预览继续用 Shiki。 */
      return null
    }
  })()
  return loading
}
