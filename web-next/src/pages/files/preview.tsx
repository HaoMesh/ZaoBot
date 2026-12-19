/* 文件工作区的只读预览分栏。
 *
 * - 代码：走现有 Shiki 高亮（`use-highlighted-code` / `lib/highlighter`），
 *   只读、随编辑内容更新；不在预览里写文件。
 * - Markdown：本文件内的小型、纯 React 渲染器。只产出 React 节点，不拼 HTML 字符串，
 *   因此不需要 dangerouslySetInnerHTML，也不会把文件内容当脚本执行。
 * - 其它文本：等宽纯文本。
 * - 图片：PNG/JPEG/GIF/WebP/SVG 用同源下载地址做只读 <img> 预览；不代理、不写后端。
 *   下载接口统一返回 application/octet-stream + attachment，浏览器对栅格图通常仍能
 *   解码，但 SVG 可能拒绝显示——失败时显示文字说明，不伪造预览。
 *   支持按钮/滚轮缩放、拖动平移与适应窗口；缩放只改 style prop，不注入 <style>。
 * - PDF：同源下载地址固定是 attachment + octet-stream，浏览器通常拒绝内嵌。
 *   因此默认只给「打开 / 下载」入口和说明；用户可显式点「尝试内嵌预览」，失败时
 *   如实提示，不伪造成功。
 * - Office / LaTeX：不做假渲染，只显示不支持说明与下载入口。
 * - Mermaid / 数学公式：本渲染器不引入新依赖（Strict CSP 下也不注入远程脚本），
 *   代码块按源码显示，Mermaid 额外标注「不渲染」。
 * - 大文件只渲染前 PREVIEW_MAX_LINES 行，并明确告知被截断。 */

import {
  createElement,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from 'react'
import {
  DownloadIcon,
  ExternalLinkIcon,
  FileTextIcon,
  FileWarningIcon,
  ImageIcon,
  Loader2Icon,
  Maximize2Icon,
  RefreshCwIcon,
  TriangleAlertIcon,
  ZoomInIcon,
  ZoomOutIcon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { useHighlightedCode } from '@/hooks/use-highlighted-code'
import {
  loadEditorWasm,
  wasmSupportedLanguage,
  type EditorWasmLine,
} from '@/lib/editor-wasm'
import {
  basename,
  downloadUrl,
  fileLanguage,
  startDownload,
  type ImagePreviewInfo,
} from '@/lib/files'
import { cn } from '@/lib/utils'

export const PREVIEW_MAX_LINES = 2000

interface ClippedText {
  text: string
  truncated: boolean
}

function clipPreview(text: string): ClippedText {
  const lines = text.split('\n')
  if (lines.length <= PREVIEW_MAX_LINES) return { text, truncated: false }
  return { text: lines.slice(0, PREVIEW_MAX_LINES).join('\n'), truncated: true }
}

/* ---------------- Markdown（安全子集） ---------------- */

const INLINE = /(`[^`\n]+`|\*\*[^*\n]+\*\*|__[^_\n]+__|\*[^*\n]+\*|_[^_\n]+_|\[[^\]]+\]\([^)]+\))/g

function safeHref(raw: string): string | null {
  const href = raw.trim()
  if (/^(https?:\/\/|\/|#|mailto:)/i.test(href)) return href
  return null
}

function renderInline(text: string): ReactNode[] {
  const nodes: ReactNode[] = []
  let last = 0
  let key = 0
  for (const match of text.matchAll(INLINE)) {
    if (match.index === undefined) continue
    if (match.index > last) nodes.push(text.slice(last, match.index))
    key += 1
    const token = match[0]
    if (token.startsWith('`')) {
      nodes.push(
        <code key={key} className="rounded bg-muted px-1 py-0.5 font-mono text-[0.92em]">
          {token.slice(1, -1)}
        </code>,
      )
    } else if (token.startsWith('**') || token.startsWith('__')) {
      nodes.push(<strong key={key} className="font-semibold">{renderInline(token.slice(2, -2))}</strong>)
    } else if (token.startsWith('*') || token.startsWith('_')) {
      nodes.push(<em key={key}>{renderInline(token.slice(1, -1))}</em>)
    } else {
      const link = /^\[([^\]]+)\]\(([^)]+)\)$/.exec(token)
      if (link) {
        const href = safeHref(link[2])
        nodes.push(
          href ? (
            <a key={key} href={href} target="_blank" rel="noreferrer noopener" className="text-primary underline underline-offset-2">
              {renderInline(link[1])}
            </a>
          ) : (
            <span key={key}>{renderInline(link[1])}</span>
          ),
        )
      } else {
        nodes.push(token)
      }
    }
    last = match.index + token.length
  }
  if (last < text.length) nodes.push(text.slice(last))
  return nodes
}

const HEADING_CLASS = [
  'text-xl font-semibold',
  'text-lg font-semibold',
  'text-base font-semibold',
  'text-sm font-semibold',
  'text-sm font-semibold',
  'text-sm font-semibold',
]

function isBlockStart(line: string): boolean {
  return (
    /^\s*$/.test(line) ||
    /^```/.test(line) ||
    /^(#{1,6})\s+/.test(line) ||
    /^\s*([-*_])\s*\1\s*\1/.test(line) ||
    /^\s*>/.test(line) ||
    /^\s*[-*+]\s+/.test(line) ||
    /^\s*\d+[.)]\s+/.test(line)
  )
}

export function MarkdownPreview({ text }: { text: string }) {
  const blocks = useMemo(() => {
    const lines = text.split('\n')
    const out: ReactNode[] = []
    let i = 0
    let key = 0
    while (i < lines.length) {
      const line = lines[i]
      if (/^\s*$/.test(line)) {
        i += 1
        continue
      }

      const fence = /^```\s*(\S*)\s*$/.exec(line)
      if (fence) {
        i += 1
        const code: string[] = []
        while (i < lines.length && !/^```\s*$/.test(lines[i])) {
          code.push(lines[i])
          i += 1
        }
        i += 1
        key += 1
        out.push(
          <pre
            key={key}
            data-lang={fence[1] || undefined}
            className="overflow-x-auto rounded-md border bg-muted/40 p-3 font-mono text-xs whitespace-pre"
          >
            {code.join('\n')}
          </pre>,
        )
        /* Mermaid 需要额外运行时和样式注入；Strict CSP 下不做，明确标注为源码。 */
        if (fence[1]?.toLowerCase() === 'mermaid') {
          key += 1
          out.push(
            <p key={key} className="mt-1 text-xs text-ink-3">
              Mermaid 图暂不渲染，这里只显示源码。
            </p>,
          )
        }
        continue
      }

      const heading = /^(#{1,6})\s+(.+?)\s*#*\s*$/.exec(line)
      if (heading) {
        const level = heading[1].length
        key += 1
        out.push(
          createElement(
            `h${level}`,
            {
              key,
              className: cn('mt-1 mb-1 leading-snug text-ink', HEADING_CLASS[level - 1]),
            },
            renderInline(heading[2]),
          ),
        )
        i += 1
        continue
      }

      if (/^\s*([-*_])\s*\1\s*\1/.test(line)) {
        key += 1
        out.push(<hr key={key} className="my-3 border-border" />)
        i += 1
        continue
      }

      if (/^\s*>/.test(line)) {
        const quoted: string[] = []
        while (i < lines.length && /^\s*>/.test(lines[i])) {
          quoted.push(lines[i].replace(/^\s*>\s?/, ''))
          i += 1
        }
        key += 1
        out.push(
          <blockquote key={key} className="my-2 border-l-2 border-primary/40 pl-3 text-ink-2">
            {renderInline(quoted.join(' '))}
          </blockquote>,
        )
        continue
      }

      const unordered = /^\s*[-*+]\s+(.*)$/.exec(line)
      if (unordered) {
        const items: string[] = []
        while (i < lines.length) {
          const item = /^\s*[-*+]\s+(.*)$/.exec(lines[i])
          if (!item) break
          items.push(item[1])
          i += 1
        }
        key += 1
        out.push(
          <ul key={key} className="my-2 list-disc space-y-1 pl-5">
            {items.map((item, index) => <li key={index}>{renderInline(item)}</li>)}
          </ul>,
        )
        continue
      }

      const ordered = /^\s*\d+[.)]\s+(.*)$/.exec(line)
      if (ordered) {
        const items: string[] = []
        while (i < lines.length) {
          const item = /^\s*\d+[.)]\s+(.*)$/.exec(lines[i])
          if (!item) break
          items.push(item[1])
          i += 1
        }
        key += 1
        out.push(
          <ol key={key} className="my-2 list-decimal space-y-1 pl-5">
            {items.map((item, index) => <li key={index}>{renderInline(item)}</li>)}
          </ol>,
        )
        continue
      }

      const paragraph: string[] = []
      while (i < lines.length && !isBlockStart(lines[i])) {
        paragraph.push(lines[i].trim())
        i += 1
      }
      if (paragraph.length) {
        key += 1
        out.push(<p key={key} className="my-1.5 leading-relaxed">{renderInline(paragraph.join(' '))}</p>)
      } else {
        /* 理论上不会到这里；防御性前进一行，避免死循环。 */
        i += 1
      }
    }
    return out
  }, [text])

  return <div data-testid="markdown-preview" className="text-sm text-ink-2">{blocks}</div>
}

/* ---------------- 代码 / 纯文本 ---------------- */

interface WasmHighlightState {
  code: string
  language: string
  lines: EditorWasmLine[]
}

/** 优先用 Rust/WASM；加载中、失败或不支持的语言都返回 null，由 Shiki 接手。 */
function useWasmHighlight(code: string, language: string): EditorWasmLine[] | null {
  const [state, setState] = useState<WasmHighlightState | null>(null)

  useEffect(() => {
    if (!wasmSupportedLanguage(language)) {
      setState(null)
      return
    }

    let cancelled = false
    loadEditorWasm()
      .then((editor) => {
        if (!editor || cancelled) return
        const lines = editor.highlight(code, language)
        if (!cancelled) setState(lines ? { code, language, lines } : null)
      })
      .catch(() => {
        if (!cancelled) setState(null)
      })

    return () => {
      cancelled = true
    }
  }, [code, language])

  if (!state || state.code !== code || state.language !== language) return null
  return state.lines
}

/** syntect scope -> Tailwind 颜色。暗色由 `dark:` 变体处理，不依赖主题 RGB。 */
function scopeClass(scope: string): string | undefined {
  if (!scope) return undefined
  if (scope.includes('comment')) return 'text-ink-3 italic'
  if (scope.includes('markup.heading')) return 'font-semibold text-ink'
  if (scope.includes('markup.bold')) return 'font-semibold'
  if (scope.includes('markup.italic')) return 'italic'
  if (scope.includes('markup.raw') || scope.includes('string')) {
    return 'text-emerald-700 dark:text-emerald-400'
  }
  if (scope.includes('keyword') || scope.includes('storage')) {
    return 'text-violet-700 dark:text-violet-400'
  }
  if (scope.includes('constant') || scope.includes('numeric')) {
    return 'text-amber-700 dark:text-amber-400'
  }
  if (scope.includes('entity.name.function') || scope.includes('support.function')) {
    return 'text-blue-700 dark:text-blue-400'
  }
  if (
    scope.includes('entity.name.type') ||
    scope.includes('support.class') ||
    scope.includes('entity.name.tag')
  ) {
    return 'text-cyan-700 dark:text-cyan-400'
  }
  if (
    scope.includes('variable') ||
    scope.includes('support.type.property-name') ||
    scope.includes('meta.object-literal.key')
  ) {
    return 'text-sky-700 dark:text-sky-300'
  }
  if (scope.includes('invalid')) return 'text-red-600 underline decoration-wavy'
  return undefined
}

function PreviewLine({ number, children }: { number: number; children: ReactNode }) {
  return (
    <span className="flex min-w-0">
      <span aria-hidden="true" className="w-10 shrink-0 select-none pr-3 text-right text-ink-3/70">
        {number}
      </span>
      <span className="min-w-0 whitespace-pre">{children}</span>
    </span>
  )
}

function CodePreview({ code, language }: { code: string; language: string }) {
  const wasmLines = useWasmHighlight(code, language)
  const shikiLines = useHighlightedCode(code, language)

  return (
    <div className="relative">
      {wasmLines ? (
        <span
          data-testid="wasm-highlight-badge"
          title="Rust/WASM 语法高亮"
          className="pointer-events-none absolute top-0 right-0 z-10 rounded border border-border bg-card/90 px-1.5 py-0.5 font-mono text-[10px] text-ink-3 shadow-sm"
        >
          Rust/WASM
        </span>
      ) : null}
      <pre data-testid="code-preview" className="font-mono text-xs leading-5 whitespace-pre text-ink-2">
        <code>
          {wasmLines
            ? wasmLines.map((line, index) => (
                <PreviewLine key={index} number={index + 1}>
                  {line.tokens.length ? (
                    line.tokens.map((token, tokenIndex) => (
                      <span key={tokenIndex} className={scopeClass(token.scope)}>
                        {token.text}
                      </span>
                    ))
                  ) : (
                    '\u200b'
                  )}
                </PreviewLine>
              ))
            : shikiLines.map((line, index) => (
                <PreviewLine key={index} number={index + 1}>
                  {line}
                </PreviewLine>
              ))}
        </code>
      </pre>
    </div>
  )
}

function PlainPreview({ text }: { text: string }) {
  return (
    <pre data-testid="plain-preview" className="font-mono text-xs leading-5 whitespace-pre-wrap break-words text-ink-2">
      {text}
    </pre>
  )
}

/* ---------------- 按扩展名分派的只读预览 ---------------- */

function extensionOfPath(path: string): string {
  const base = basename(path).toLowerCase()
  const dot = base.lastIndexOf('.')
  return dot > 0 ? base.slice(dot + 1) : ''
}

/** PDF 用同源下载地址尝试内嵌；是否成功由浏览器与服务端响应共同决定。 */
export function isPdfPreviewPath(path: string): boolean {
  return extensionOfPath(path) === 'pdf'
}

export interface UnsupportedPreviewInfo {
  kind: 'office' | 'latex'
  label: string
  detail: string
}

const UNSUPPORTED_BY_EXT: Record<string, UnsupportedPreviewInfo> = {
  doc: {
    kind: 'office',
    label: 'Word 文档（.doc）',
    detail: '面板不解析旧版 Word 二进制格式，不会伪造渲染结果。请下载后用本地 Office / WPS / LibreOffice 打开。',
  },
  docx: {
    kind: 'office',
    label: 'Word 文档（.docx）',
    detail: '面板不解析 Office 压缩包，不会伪造渲染结果。请下载后用本地 Office / WPS / LibreOffice 打开。',
  },
  odt: {
    kind: 'office',
    label: 'OpenDocument 文本（.odt）',
    detail: '面板不解析 OpenDocument 压缩包，不会伪造渲染结果。请下载后用 LibreOffice / WPS 打开。',
  },
  rtf: {
    kind: 'office',
    label: 'RTF 文档（.rtf）',
    detail: '面板不渲染富文本排版，只提供原文件下载。请下载后用本地文字处理软件打开。',
  },
  xls: {
    kind: 'office',
    label: 'Excel 工作簿（.xls）',
    detail: '面板不解析旧版 Excel 二进制格式，不会伪造表格预览。请下载后用本地 Office / WPS / LibreOffice 打开。',
  },
  xlsx: {
    kind: 'office',
    label: 'Excel 工作簿（.xlsx）',
    detail: '面板不解析 Office 压缩包，不会伪造表格预览。请下载后用本地 Office / WPS / LibreOffice 打开。',
  },
  ods: {
    kind: 'office',
    label: 'OpenDocument 表格（.ods）',
    detail: '面板不解析 OpenDocument 压缩包，不会伪造表格预览。请下载后用 LibreOffice / WPS 打开。',
  },
  ppt: {
    kind: 'office',
    label: 'PowerPoint 演示文稿（.ppt）',
    detail: '面板不解析旧版演示文稿格式，不会伪造幻灯片预览。请下载后用本地 Office / WPS / LibreOffice 打开。',
  },
  pptx: {
    kind: 'office',
    label: 'PowerPoint 演示文稿（.pptx）',
    detail: '面板不解析 Office 压缩包，不会伪造幻灯片预览。请下载后用本地 Office / WPS / LibreOffice 打开。',
  },
  odp: {
    kind: 'office',
    label: 'OpenDocument 演示文稿（.odp）',
    detail: '面板不解析 OpenDocument 压缩包，不会伪造幻灯片预览。请下载后用 LibreOffice / WPS 打开。',
  },
  tex: {
    kind: 'latex',
    label: 'LaTeX 源文件（.tex）',
    detail: '面板不渲染 LaTeX 公式与版面；左侧编辑区仍可查看源码。请下载后用 TeX 工具编译。',
  },
  latex: {
    kind: 'latex',
    label: 'LaTeX 源文件（.latex）',
    detail: '面板不渲染 LaTeX 公式与版面；左侧编辑区仍可查看源码。请下载后用 TeX 工具编译。',
  },
  ltx: {
    kind: 'latex',
    label: 'LaTeX 源文件（.ltx）',
    detail: '面板不渲染 LaTeX 公式与版面；左侧编辑区仍可查看源码。请下载后用 TeX 工具编译。',
  },
  sty: {
    kind: 'latex',
    label: 'LaTeX 样式文件（.sty）',
    detail: '面板不渲染 LaTeX 内容；左侧编辑区仍可查看源码。请下载后用 TeX 工具编译。',
  },
  cls: {
    kind: 'latex',
    label: 'LaTeX 文档类（.cls）',
    detail: '面板不渲染 LaTeX 内容；左侧编辑区仍可查看源码。请下载后用 TeX 工具编译。',
  },
}

/** Office / LaTeX 不走内联预览；只按扩展名判断，不读取文件内容。 */
export function unsupportedPreviewInfo(path: string): UnsupportedPreviewInfo | null {
  return UNSUPPORTED_BY_EXT[extensionOfPath(path)] ?? null
}

/** Office / LaTeX：明确说明不支持，只提供同源下载与说明。 */
export function UnsupportedFilePreview({
  path,
  info,
  className,
}: {
  path: string
  info: UnsupportedPreviewInfo
  className?: string
}) {
  const name = basename(path)
  return (
    <section
      data-testid="unsupported-preview"
      aria-label="不支持内联预览"
      className={cn('flex min-h-0 min-w-0 flex-1 flex-col bg-card', className)}
    >
      <header className="flex h-8 shrink-0 items-center gap-2 border-b bg-muted/40 px-3 text-xs text-ink-3">
        <FileWarningIcon className="size-3.5" aria-hidden="true" />
        <span className="font-medium text-ink-2">文件预览</span>
        <span className="min-w-0 truncate">{info.label}</span>
        <Badge variant="neutral">只读</Badge>
        <Button
          variant="outline"
          size="xs"
          className="ml-auto shrink-0"
          title={`下载 ${name}`}
          onClick={() => startDownload(path)}
        >
          <DownloadIcon data-icon="inline-start" />
          下载
        </Button>
      </header>
      <div className="min-h-0 flex-1 overflow-auto p-4">
        <div className="mx-auto flex w-full max-w-xl flex-col gap-3">
          <Alert variant="warning">
            <FileWarningIcon />
            <AlertTitle>不支持内联预览</AlertTitle>
            <AlertDescription>
              <p>{info.detail}</p>
              <p className="mt-1">面板不会伪造预览结果；原文件不会被修改。</p>
            </AlertDescription>
          </Alert>
          <div className="flex flex-wrap gap-2">
            <Button variant="outline" size="sm" onClick={() => startDownload(path)}>
              <DownloadIcon data-icon="inline-start" />
              下载原文件
            </Button>
            <Button asChild variant="ghost" size="sm">
              <a href={downloadUrl(path)} target="_blank" rel="noreferrer noopener">
                <ExternalLinkIcon data-icon="inline-start" />
                在新标签打开
              </a>
            </Button>
          </div>
        </div>
      </div>
    </section>
  )
}

/** PDF：默认不自动内嵌（attachment 会触发下载），只给说明与入口；
 * 用户显式点击后才尝试 `<object>`，失败时如实提示。 */
export function PdfFilePreview({ path, className }: { path: string; className?: string }) {
  const src = downloadUrl(path, true)
  const name = basename(path)
  const [embed, setEmbed] = useState(true)
  return (
    <section
      data-testid="pdf-preview"
      aria-label="PDF 预览"
      className={cn('flex min-h-0 min-w-0 flex-1 flex-col bg-card', className)}
    >
      <header className="flex h-8 shrink-0 items-center gap-2 border-b bg-muted/40 px-3 text-xs text-ink-3">
        <FileTextIcon className="size-3.5" aria-hidden="true" />
        <span className="font-medium text-ink-2">PDF 预览</span>
        <span className="mono">PDF</span>
        <Badge variant="neutral">只读</Badge>
        <Button
          variant="outline"
          size="xs"
          className="ml-auto shrink-0"
          title={`下载 ${name}`}
          onClick={() => startDownload(path)}
        >
          <DownloadIcon data-icon="inline-start" />
          下载
        </Button>
      </header>
      <div className="min-h-0 flex-1 overflow-auto p-4">
        <div className="mx-auto flex w-full max-w-2xl flex-col gap-3">
          <Alert data-testid="pdf-preview-note">
            <FileTextIcon />
            <AlertTitle>PDF 内嵌预览</AlertTitle>
            <AlertDescription>
              <p>
                面板对 PDF 使用 <code className="font-mono">inline</code> 返回；若浏览器仍下载或显示空白，
                这是浏览器/PDF 查看器限制，不代表文件损坏。
              </p>
              <p className="mt-1">可改用新标签打开或下载。</p>
            </AlertDescription>
          </Alert>
          <div className="flex flex-wrap gap-2">
            <Button asChild variant="outline" size="sm">
              <a href={src} target="_blank" rel="noreferrer noopener">
                <ExternalLinkIcon data-icon="inline-start" />
                在新标签打开
              </a>
            </Button>
            <Button variant="outline" size="sm" onClick={() => startDownload(path)}>
              <DownloadIcon data-icon="inline-start" />
              下载 PDF
            </Button>
            <Button
              variant={embed ? 'secondary' : 'ghost'}
              size="sm"
              aria-expanded={embed}
              onClick={() => setEmbed((value) => !value)}
            >
              {embed ? '收起内嵌预览' : '尝试内嵌预览'}
            </Button>
          </div>
          {embed ? (
            <div data-testid="pdf-embed" className="flex flex-col gap-2">
              <object
                data={src}
                type="application/pdf"
                aria-label={`PDF 预览：${name}`}
                className="h-[65vh] min-h-80 w-full rounded-md border bg-card"
              >
                <p className="p-4 text-sm text-ink-2">
                  浏览器无法内嵌此 PDF。请使用上方「在新标签打开」或「下载 PDF」。
                </p>
              </object>
              <p className="text-xs text-ink-3">
                空白或开始下载通常是浏览器 PDF 查看器限制；文件本身未损坏。
              </p>
            </div>
          ) : (
            <p className="text-xs text-ink-3">
              内嵌预览只读；收起后仍可下载或在新标签打开。
            </p>
          )}
        </div>
      </div>
    </section>
  )
}

export interface FilePreviewProps {
  path: string
  text: string
  className?: string
}

/** 右侧只读预览。只在编辑器处于 ready 时由 editor.tsx 挂载。 */
export function FilePreview({ path, text, className }: FilePreviewProps) {
  const language = fileLanguage(path)
  const clipped = useMemo(() => clipPreview(text), [text])
  if (isPdfPreviewPath(path)) return <PdfFilePreview path={path} className={className} />
  const unsupported = unsupportedPreviewInfo(path)
  if (unsupported) return <UnsupportedFilePreview path={path} info={unsupported} className={className} />
  return (
    <section
      data-testid="editor-preview"
      aria-label="只读预览"
      className={cn('flex min-h-0 min-w-0 flex-col bg-card', className)}
    >
      <header className="flex h-8 shrink-0 items-center gap-2 border-b bg-muted/40 px-3 text-xs text-ink-3">
        <span className="font-medium text-ink-2">预览</span>
        <span className="mono">{language.label}</span>
        <span className="ml-auto min-w-0 truncate">只读，随编辑更新</span>
      </header>
      <div className="min-h-0 flex-1 overflow-auto p-3">
        {language.preview === 'markdown' ? (
          <MarkdownPreview text={clipped.text} />
        ) : language.preview === 'plaintext' ? (
          <PlainPreview text={clipped.text} />
        ) : (
          <CodePreview code={clipped.text} language={language.preview} />
        )}
        {clipped.truncated ? (
          <p className="mt-3 text-xs text-ink-3">预览只显示前 {PREVIEW_MAX_LINES} 行，完整内容请下载查看。</p>
        ) : null}
      </div>
    </section>
  )
}

/* ---------------- 图片 ---------------- */

const MIN_ZOOM = 0.25
const MAX_ZOOM = 8
const ZOOM_STEP = 1.25
const ZOOM_WHEEL_FACTOR = 1.2
/** 预览容器的 p-4 内边距；适应窗口时从可用尺寸里扣掉。 */
const VIEWPORT_PADDING = 32

function clampZoom(value: number): number {
  return Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, value))
}

export interface ImageFilePreviewProps {
  path: string
  info: ImagePreviewInfo
  className?: string
}

/** 图片只读预览：直接使用现有同源下载地址，不经过前端代理，也不新增接口。
 * 加载失败（过大、格式不受支持、无权限、session 过期）时只显示文字说明。
 * 缩放/平移只改 viewport 滚动位置与 img 的 style prop，不注入 <style>。 */
export function ImageFilePreview({ path, info, className }: ImageFilePreviewProps) {
  const [status, setStatus] = useState<'loading' | 'ready' | 'error'>('loading')
  const [dimensions, setDimensions] = useState<{ width: number; height: number } | null>(null)
  const [attempt, setAttempt] = useState(0)
  const [zoom, setZoom] = useState(1)
  const viewportRef = useRef<HTMLDivElement>(null)
  /** 缩放前后保持的焦点（相对内容的比例）；下一次布局后换算回滚动位置。 */
  const focusRef = useRef<{ fx: number; fy: number } | null>(null)
  const dragRef = useRef<{ x: number; y: number; left: number; top: number } | null>(null)
  const name = basename(path)
  const src = downloadUrl(path)

  function computeFitZoom(dims: { width: number; height: number }): number {
    const viewport = viewportRef.current
    /* jsdom / 尚未布局时拿不到尺寸：保持 100%，不猜测。 */
    if (!viewport || viewport.clientWidth <= 0 || viewport.clientHeight <= 0) return 1
    const availableWidth = Math.max(1, viewport.clientWidth - VIEWPORT_PADDING)
    const availableHeight = Math.max(1, viewport.clientHeight - VIEWPORT_PADDING)
    return clampZoom(
      Math.min(availableWidth / dims.width, availableHeight / dims.height, 1),
    )
  }

  function applyZoom(next: number) {
    const viewport = viewportRef.current
    if (viewport) {
      focusRef.current = {
        fx: (viewport.scrollLeft + viewport.clientWidth / 2) / Math.max(1, viewport.scrollWidth),
        fy: (viewport.scrollTop + viewport.clientHeight / 2) / Math.max(1, viewport.scrollHeight),
      }
    }
    setZoom(clampZoom(next))
  }

  function fitToWindow() {
    if (!dimensions) return
    applyZoom(computeFitZoom(dimensions))
  }

  function retry() {
    setStatus('loading')
    setDimensions(null)
    setZoom(1)
    focusRef.current = null
    dragRef.current = null
    setAttempt((value) => value + 1)
  }

  /* 滚轮必须用非 passive 监听才能 preventDefault；React 的 onWheel 在部分浏览器是 passive。 */
  useEffect(() => {
    const viewport = viewportRef.current
    if (!viewport) return
    const el = viewport
    function handleWheel(event: WheelEvent) {
      if (!dimensions || event.deltaY === 0) return
      event.preventDefault()
      const rect = el.getBoundingClientRect()
      focusRef.current = {
        fx:
          (el.scrollLeft + event.clientX - rect.left) /
          Math.max(1, el.scrollWidth),
        fy:
          (el.scrollTop + event.clientY - rect.top) /
          Math.max(1, el.scrollHeight),
      }
      const factor = event.deltaY < 0 ? ZOOM_WHEEL_FACTOR : 1 / ZOOM_WHEEL_FACTOR
      setZoom((current) => clampZoom(current * factor))
    }
    el.addEventListener('wheel', handleWheel, { passive: false })
    return () => el.removeEventListener('wheel', handleWheel)
  }, [dimensions])

  /* 缩放后按焦点比例恢复滚动位置；只操作 DOM 滚动，不写文件。 */
  useLayoutEffect(() => {
    const viewport = viewportRef.current
    const focus = focusRef.current
    if (!viewport || !focus) return
    focusRef.current = null
    viewport.scrollLeft = Math.max(
      0,
      focus.fx * viewport.scrollWidth - viewport.clientWidth / 2,
    )
    viewport.scrollTop = Math.max(
      0,
      focus.fy * viewport.scrollHeight - viewport.clientHeight / 2,
    )
  }, [zoom])

  function startPan(event: ReactPointerEvent<HTMLDivElement>) {
    if (event.button !== 0 || !dimensions) return
    const viewport = viewportRef.current
    if (!viewport) return
    dragRef.current = {
      x: event.clientX,
      y: event.clientY,
      left: viewport.scrollLeft,
      top: viewport.scrollTop,
    }
    viewport.setPointerCapture?.(event.pointerId)
  }

  function movePan(event: ReactPointerEvent<HTMLDivElement>) {
    const drag = dragRef.current
    const viewport = viewportRef.current
    if (!drag || !viewport) return
    viewport.scrollLeft = Math.max(0, drag.left - (event.clientX - drag.x))
    viewport.scrollTop = Math.max(0, drag.top - (event.clientY - drag.y))
  }

  function endPan() {
    dragRef.current = null
  }

  const displaySize = dimensions
    ? {
        width: `${Math.max(1, Math.round(dimensions.width * zoom))}px`,
        height: `${Math.max(1, Math.round(dimensions.height * zoom))}px`,
      }
    : undefined

  return (
    <section
      data-testid="image-preview"
      aria-label="图片预览"
      aria-busy={status === 'loading'}
      className={cn('flex min-h-0 min-w-0 flex-1 flex-col bg-card', className)}
    >
      <header className="flex h-8 shrink-0 items-center gap-2 border-b bg-muted/40 px-3 text-xs text-ink-3">
        <ImageIcon className="size-3.5" aria-hidden="true" />
        <span className="font-medium text-ink-2">图片预览</span>
        <span className="mono">{info.label}</span>
        <Badge variant="neutral">只读</Badge>
        {dimensions ? (
          <span className="mono" data-testid="image-dimensions">
            {dimensions.width} × {dimensions.height}
          </span>
        ) : null}
        <Button
          variant="outline"
          size="xs"
          className="ml-auto shrink-0"
          title="下载原文件"
          onClick={() => startDownload(path)}
        >
          <DownloadIcon data-icon="inline-start" />
          下载
        </Button>
      </header>
      <div
        data-testid="image-zoom-toolbar"
        className="flex h-8 shrink-0 items-center gap-1 border-b bg-card px-2 text-xs text-ink-3"
      >
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="缩小"
          title="缩小"
          disabled={!dimensions || zoom <= MIN_ZOOM}
          onClick={() => applyZoom(zoom / ZOOM_STEP)}
        >
          <ZoomOutIcon />
        </Button>
        <span
          data-testid="image-zoom-level"
          aria-live="polite"
          className="mono w-12 shrink-0 text-center text-ink-2"
        >
          {Math.round(zoom * 100)}%
        </span>
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="放大"
          title="放大"
          disabled={!dimensions || zoom >= MAX_ZOOM}
          onClick={() => applyZoom(zoom * ZOOM_STEP)}
        >
          <ZoomInIcon />
        </Button>
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="适应窗口"
          title="适应窗口"
          disabled={!dimensions}
          onClick={fitToWindow}
        >
          <Maximize2Icon />
        </Button>
        <span className="ml-auto hidden truncate sm:inline">滚轮缩放 · 拖动平移</span>
      </div>
      <div
        ref={viewportRef}
        data-testid="image-zoom-viewport"
        className="relative min-h-0 flex-1 cursor-grab touch-none overflow-auto bg-muted/20 p-4 active:cursor-grabbing"
        onPointerDown={startPan}
        onPointerMove={movePan}
        onPointerUp={endPan}
        onPointerCancel={endPan}
        onPointerLeave={endPan}
      >
        {status === 'error' ? (
          <div className="mx-auto flex w-full max-w-xl flex-col gap-3">
            <Alert variant="warning" data-testid="image-preview-error">
              <TriangleAlertIcon />
              <AlertTitle>无法在面板内显示这张图片</AlertTitle>
              <AlertDescription>
                <p>可能文件过大、图片格式不受支持、浏览器拒绝解码，或当前没有读取权限。</p>
                <p className="mt-1">面板不会伪造预览；可以下载后用本地图片查看器打开。</p>
              </AlertDescription>
              <AlertAction>
                <Button size="xs" variant="outline" onClick={retry}>
                  <RefreshCwIcon data-icon="inline-start" />
                  重试
                </Button>
              </AlertAction>
            </Alert>
          </div>
        ) : (
          <div className="flex min-h-full min-w-full">
            <figure className="m-auto flex flex-col items-center gap-3">
              <img
                key={attempt}
                data-testid="image-preview-img"
                src={src}
                alt={name}
                loading="lazy"
                decoding="async"
                draggable={false}
                style={displaySize}
                className={cn(
                  'select-none rounded border bg-card shadow-sm',
                  dimensions
                    ? 'max-h-none max-w-none'
                    : 'max-h-[calc(100dvh-11rem)] max-w-full object-contain',
                )}
                onLoad={(event) => {
                  const image = event.currentTarget
                  setStatus('ready')
                  const dims =
                    image.naturalWidth > 0 && image.naturalHeight > 0
                      ? { width: image.naturalWidth, height: image.naturalHeight }
                      : null
                  setDimensions(dims)
                  setZoom(dims ? computeFitZoom(dims) : 1)
                }}
                onError={() => {
                  setStatus('error')
                  setDimensions(null)
                }}
              />
              {status === 'loading' ? (
                <p className="flex items-center gap-1.5 text-xs text-ink-3" role="status">
                  <Loader2Icon className="size-3 animate-spin" aria-hidden="true" />
                  正在加载图片…
                </p>
              ) : null}
              <figcaption className="max-w-[60ch] text-center text-xs text-ink-3">
                只读预览，不修改原文件。可使用按钮或滚轮缩放、拖动平移；超大图片可能加载较慢或超出浏览器解码上限，显示失败时请下载查看。
              </figcaption>
            </figure>
          </div>
        )}
      </div>
    </section>
  )
}
