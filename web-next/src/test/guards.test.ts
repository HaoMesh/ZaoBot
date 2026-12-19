/* 源码守卫与设计 token（D1）：把旧 web-tests 的 guards/tokens 规则折算到 v2。
 *
 * 与 v1 的差异（ADR-023 白名单）：
 * - 分层按 v2 架构：lib/hooks 不得向上依赖 components/pages；components 不得依赖 pages；
 *   pages 之间不得互引；跨层 import 一律走 `@/` 别名，不用相对路径。
 * - 十六进制颜色只允许出现在 `src/styles/globals.css`（token 源）与生成的
 *   `src/styles/shadcn-variants.css`（shadcn 工具类阴影兜底）。
 * - 字体/二维码的 sha256 来自 `web-next/VENDOR.md`，测试直接核对文件。
 */

import { createHash } from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { describe, expect, it } from 'vitest'

const ROOT = process.cwd()
const SRC = path.join(ROOT, 'src')

function walk(dir: string, out: string[] = []): string[] {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) walk(full, out)
    else out.push(full)
  }
  return out
}

function rel(file: string): string {
  return path.relative(ROOT, file).split(path.sep).join('/')
}

function read(file: string): string {
  return fs.readFileSync(file, 'utf8')
}

interface SourceEntry {
  path: string
  content: string
}

const PRODUCTION: SourceEntry[] = walk(SRC)
  .filter((file) => /\.(ts|tsx|js|jsx|css)$/.test(file))
  .filter((file) => !/\.test\.(ts|tsx)$/.test(file))
  .filter((file) => !rel(file).startsWith('src/test/'))
  .map((file) => ({ path: rel(file), content: read(file) }))

/* ---------------- 注释剥离与禁用 API ---------------- */

function stripComments(text: string): string {
  return text
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/(^|[^:\\])\/\/.*$/gm, '$1')
}

const BANNED_RULES: Array<{ rule: string; re: RegExp }> = [
  { rule: 'innerHTML', re: /innerHTML/ },
  { rule: 'dangerouslySetInnerHTML', re: /dangerouslySetInnerHTML/ },
  { rule: 'eval', re: /\beval\s*\(/ },
  { rule: 'new Function', re: /\bnew\s+Function\s*\(/ },
  { rule: 'document.write', re: /document\.write(?:ln)?\s*\(/ },
]

function scanBanned(entries: SourceEntry[]): Array<{ path: string; rule: string }> {
  const violations: Array<{ path: string; rule: string }> = []
  for (const entry of entries) {
    const text = stripComments(entry.content)
    for (const { rule, re } of BANNED_RULES) {
      if (re.test(text)) violations.push({ path: entry.path, rule })
    }
  }
  return violations
}

/* ---------------- 分层 import ---------------- */

const IMPORT_RE = /(?:from\s*|import\s*\(\s*|import\s+)['"]([^'"]+)['"]/g

function layerOf(file: string): 'lib' | 'components' | 'pages' | 'hooks' | 'other' {
  if (file.startsWith('src/lib/')) return 'lib'
  if (file.startsWith('src/components/')) return 'components'
  if (file.startsWith('src/pages/')) return 'pages'
  if (file.startsWith('src/hooks/')) return 'hooks'
  return 'other'
}

function scanLayering(entries: SourceEntry[]): Array<{ path: string; spec: string; reason: string }> {
  const violations: Array<{ path: string; spec: string; reason: string }> = []
  for (const entry of entries) {
    const layer = layerOf(entry.path)
    if (layer === 'other') continue
    for (const match of entry.content.matchAll(IMPORT_RE)) {
      const spec = match[1]
      if (spec.startsWith('@/')) {
        const target = layerOf('src/' + spec.slice(2))
        if (layer === 'lib' && (target === 'components' || target === 'pages' || target === 'other')) {
          violations.push({ path: entry.path, spec, reason: 'lib 不能向上依赖 ' + spec })
        } else if (layer === 'hooks' && (target === 'components' || target === 'pages' || target === 'other')) {
          violations.push({ path: entry.path, spec, reason: 'hooks 不能向上依赖 ' + spec })
        } else if (layer === 'components' && (target === 'pages' || target === 'other')) {
          violations.push({ path: entry.path, spec, reason: 'components 不能依赖 ' + spec })
        } else if (layer === 'pages' && target === 'pages') {
          violations.push({ path: entry.path, spec, reason: 'pages 之间不能互相 import' })
        }
      } else if (spec.startsWith('.')) {
        const resolved = rel(path.resolve(path.dirname(entry.path), spec))
        const target = layerOf(resolved)
        if (target !== layer) {
          violations.push({ path: entry.path, spec, reason: '相对路径跨层（' + layer + ' → ' + target + '），应使用 @/ 别名' })
        }
      }
    }
  }
  return violations
}

/* ---------------- 十六进制颜色 ---------------- */

const HEX_RE = /#[0-9a-fA-F]{3,8}\b/g
/* 白名单不是“放过”，每一条都写清楚为什么不是配色硬编码。 */
const HEX_ALLOWED = new Map<string, string>([
  ['src/styles/globals.css', '设计 token 源'],
  ['src/styles/shadcn-variants.css', 'shadcn 生成的 Tailwind 工具类（阴影兜底 #000）'],
  ['src/components/ui/chart.tsx', 'shadcn 生成的 Recharts 默认 stroke 选择器，不参与配色'],
  ['src/lib/qrcode-generator.js', 'vendored MIT 库未调用的 createSvgTag 分支'],
  ['src/components/security/qr-code.tsx', '二维码必须纯黑/白才可扫描'],
])

function scanHex(entries: SourceEntry[]): Array<{ path: string; color: string }> {
  const violations: Array<{ path: string; color: string }> = []
  for (const entry of entries) {
    if (HEX_ALLOWED.has(entry.path)) continue
    if (!/\.(css|tsx|ts|js|jsx)$/.test(entry.path)) continue
    const text = stripComments(entry.content)
    for (const match of text.matchAll(HEX_RE)) violations.push({ path: entry.path, color: match[0] })
  }
  return violations
}

/* ---------------- HTML（CSP） ---------------- */

function scanHtml(text: string): string[] {
  const violations: string[] = []
  const stripped = text.replace(/<!--[\s\S]*?-->/g, '')
  if (/<script(?![^>]*\bsrc=)[^>]*>/i.test(stripped)) violations.push('内联脚本')
  if (/(^|[\s"'])style\s*=/i.test(stripped)) violations.push('内联 style')
  if (/\son[a-z]+\s*=/i.test(stripped)) violations.push('on…=')
  for (const match of stripped.matchAll(/(?:src|href)\s*=\s*["']([^"']+)["']/gi)) {
    if (/^(?:https?:)?\/\//i.test(match[1])) violations.push('外部域名 ' + match[1])
  }
  return violations
}

/* ---------------- VENDOR.md / sha256 ---------------- */

interface VendorEntry {
  name: string
  size?: number
  sha: string
}

interface VendorViolation {
  name: string
  reason: 'missing' | 'size' | 'sha' | 'unregistered'
}

function verifyVendor(
  entries: VendorEntry[],
  readFile: (name: string) => Buffer | null,
  actualFiles: string[] = [],
): VendorViolation[] {
  const violations: VendorViolation[] = []
  for (const entry of entries) {
    const buffer = readFile(entry.name)
    if (!buffer) {
      violations.push({ name: entry.name, reason: 'missing' })
      continue
    }
    if (entry.size !== undefined && buffer.length !== entry.size) {
      violations.push({ name: entry.name, reason: 'size' })
      continue
    }
    const digest = createHash('sha256').update(buffer).digest('hex')
    if (digest !== entry.sha) violations.push({ name: entry.name, reason: 'sha' })
  }
  const registered = new Set(entries.map((entry) => entry.name))
  for (const file of actualFiles) {
    if (!registered.has(file)) violations.push({ name: file, reason: 'unregistered' })
  }
  return violations
}

function mdSection(markdown: string, heading: string): string {
  const start = markdown.indexOf(heading)
  if (start < 0) throw new Error('VENDOR.md 缺少章节 ' + heading)
  const end = markdown.indexOf('\n## ', start + heading.length)
  return markdown.slice(start, end < 0 ? undefined : end)
}

function vendorManifest(): VendorEntry[] {
  const markdown = read(path.join(ROOT, 'VENDOR.md'))
  const fonts = mdSection(markdown, '## B612 / B612 Mono')
  const entries: VendorEntry[] = []
  for (const match of fonts.matchAll(/^\| (b612[\w-]+\.woff2) \| (\d+) \| ([0-9a-f]{64}) \|$/gm)) {
    entries.push({ name: 'src/assets/fonts/' + match[1], size: Number(match[2]), sha: match[3] })
  }
  if (entries.length !== 4) throw new Error('VENDOR.md 字体清单不是 4 条：' + entries.length)

  const qrcode = mdSection(markdown, '## qrcode-generator')
  const size = /[（(]([\d,]+) 字节[）)]/.exec(qrcode)
  const sha = /`([0-9a-f]{64})`/.exec(qrcode)
  if (!size || !sha) throw new Error('VENDOR.md 的 qrcode 条目缺少字节数或 sha256')
  entries.push({ name: 'src/lib/qrcode-generator.js', size: Number(size[1].replace(/,/g, '')), sha: sha[1] })
  return entries
}

/* ---------------- CSS tokens / 对比度 ---------------- */

type TokenTable = Record<string, string>

function parseTokenBlock(css: string, selector: string): TokenTable {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  const match = new RegExp('(?:^|\\n)' + escaped + '\\s*\\{([\\s\\S]*?)\\n\\}', 'm').exec(css)
  if (!match) throw new Error('globals.css 里找不到 ' + selector + ' 块')
  const tokens: TokenTable = {}
  for (const decl of match[1].matchAll(/--([\w-]+)\s*:\s*([^;]+);/g)) tokens[decl[1]] = decl[2].trim()
  return tokens
}

function tokenOf(themeName: string, tokens: TokenTable, name: string): string {
  if (!(name in tokens)) throw new Error(themeName + ' 缺少 token --' + name)
  const value = tokens[name]
  if (!/^#[0-9a-fA-F]{6}$/.test(value)) throw new Error(themeName + ' 的 --' + name + ' 不是六位十六进制颜色：' + value)
  return value
}

function channel(value: number): number {
  const c = value / 255
  return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4)
}

function luminance(hex: string): number {
  const r = parseInt(hex.slice(1, 3), 16)
  const g = parseInt(hex.slice(3, 5), 16)
  const b = parseInt(hex.slice(5, 7), 16)
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

function contrast(a: string, b: string): number {
  const x = luminance(a)
  const y = luminance(b)
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05)
}

const GLOBALS = read(path.join(SRC, 'styles', 'globals.css'))
const LIGHT = parseTokenBlock(GLOBALS, ':root')
const DARK = parseTokenBlock(GLOBALS, '.dark')
const THEMES: Array<[string, TokenTable]> = [
  ['light', LIGHT],
  ['dark', DARK],
]

function contrastTest(name: string, themeName: string, foreground: string, background: string, minimum: number) {
  it(name, () => {
    const tokens = themeName === 'light' ? LIGHT : DARK
    const ratio = contrast(tokenOf(themeName, tokens, foreground), tokenOf(themeName, tokens, background))
    expect(ratio, name + ' = ' + ratio.toFixed(2) + ':1').toBeGreaterThanOrEqual(minimum)
  })
}

/* ---------------- 测试 ---------------- */

describe('禁用 API / XSS 入口', () => {
  it('禁用 API：生产源码与 public/index.html 零违规（innerHTML / dangerouslySetInnerHTML / eval / new Function / document.write）', () => {
    const publicEntries: SourceEntry[] = [
      { path: 'public/boot-theme.js', content: read(path.join(ROOT, 'public', 'boot-theme.js')) },
    ]
    expect(scanBanned([...PRODUCTION, ...publicEntries])).toEqual([])
  })

  it('禁用 API：样本里的五种写法全部被报出来', () => {
    const hits = scanBanned([
      { path: 'src/a.tsx', content: "el.innerHTML = '<b>x</b>'" },
      { path: 'src/b.tsx', content: '<div dangerouslySetInnerHTML={{ __html: x }} />' },
      { path: 'src/c.ts', content: 'eval("1+1")' },
      { path: 'src/d.ts', content: 'new Function("return 1")' },
      { path: 'src/e.ts', content: 'document.write("<p>x</p>")' },
      { path: 'src/f.ts', content: '// innerHTML 只是注释' },
    ])
    expect(hits.map((hit) => hit.rule).sort()).toEqual([
      'dangerouslySetInnerHTML',
      'document.write',
      'eval',
      'innerHTML',
      'new Function',
    ])
  })
})

describe('分层 import', () => {
  it('分层：生产源码零违规（lib→components/pages、components→pages、pages 互引）', () => {
    expect(scanLayering(PRODUCTION)).toEqual([])
  })

  it('分层：lib 不能向上依赖 components/pages，跨层必须用 @/ 别名', () => {
    const hits = scanLayering([
      { path: 'src/lib/bad.ts', content: "import { Button } from '@/components/ui/button'" },
      { path: 'src/lib/worse.ts', content: "import('@/pages/settings')" },
      { path: 'src/components/relative.tsx', content: "import '../pages/settings'" },
    ])
    expect(hits.map((hit) => hit.path)).toEqual(['src/lib/bad.ts', 'src/lib/worse.ts', 'src/components/relative.tsx'])
  })

  it('分层：紧凑写法（没有空格）也能被解析', () => {
    const hits = scanLayering([
      { path: 'src/lib/compact.ts', content: 'import{Button}from"@/components/ui/button"' },
    ])
    expect(hits).toHaveLength(1)
    expect(hits[0].spec).toBe('@/components/ui/button')
  })

  it('分层：components 不能依赖 pages；pages 之间不能互相 import', () => {
    const hits = scanLayering([
      { path: 'src/components/bad.tsx', content: "import { SettingsPage } from '@/pages/settings'" },
      { path: 'src/pages/a.tsx', content: "import { B } from '@/pages/b'" },
      { path: 'src/pages/ok.tsx', content: "import { Button } from '@/components/ui/button'" },
    ])
    expect(hits).toHaveLength(2)
    expect(hits.map((hit) => hit.reason)).toEqual([
      'components 不能依赖 @/pages/settings',
      'pages 之间不能互相 import',
    ])
  })
})

describe('颜色与 CSP', () => {
  it('颜色：生产源码除 globals.css 与生成的 shadcn-variants.css 外没有十六进制颜色', () => {
    expect(scanHex(PRODUCTION)).toEqual([])
  })

  it('颜色：样本里的 #rgb / #rrggbb 会被抓出来，白名单文件豁免', () => {
    const hits = scanHex([
      { path: 'src/pages/bad.tsx', content: '<div className="text-[#fff] bg-[#123456]">x</div>' },
      { path: 'src/styles/globals.css', content: ':root { --ink: #1A202C; }' },
      { path: 'src/styles/shadcn-variants.css', content: '.x { box-shadow: 0 0 #000; }' },
    ])
    expect(hits.map((hit) => hit.color)).toEqual(['#fff', '#123456'])
  })

  it('HTML：真实 index.html 零内联脚本 / style= / on…= / 外部域名', () => {
    const html = read(path.join(ROOT, 'index.html'))
    expect(scanHtml(html)).toEqual([])
    expect(html).toContain('src="/boot-theme.js"')
  })

  it('HTML：内联脚本、style=、on…=、外部域名都会被报出来', () => {
    const hits = scanHtml([
      '<script>alert(1)</script>',
      '<div style="color:red">x</div>',
      '<button onclick="go()">x</button>',
      '<script src="https://cdn.example.com/x.js"></script>',
    ].join('\n'))
    expect(hits).toEqual(['内联脚本', '内联 style', 'on…=', '外部域名 https://cdn.example.com/x.js'])
  })

  it('HTML：data-style 不算内联样式', () => {
    expect(scanHtml('<div data-style="color:red">x</div>')).toEqual([])
  })
})

describe('内嵌库完整性', () => {
  it('内嵌库完整性：VENDOR.md 的 qrcode 与四个字体 sha256 与文件一致', () => {
    const entries = vendorManifest()
    const fonts = fs.readdirSync(path.join(SRC, 'assets', 'fonts')).filter((name) => name.endsWith('.woff2'))
    const actual = fonts.map((name) => 'src/assets/fonts/' + name).concat('src/lib/qrcode-generator.js')
    const violations = verifyVendor(entries, (name) => {
      const full = path.join(ROOT, name)
      return fs.existsSync(full) ? fs.readFileSync(full) : null
    }, actual)
    expect(violations).toEqual([])
  })

  it('内嵌库完整性：哈希不符、未登记、登记但文件不存在都会被报出来', () => {
    const files: Record<string, string> = {
      'a.js': 'alpha',
      'extra.js': 'extra',
    }
    const entries: VendorEntry[] = [
      { name: 'a.js', size: 5, sha: '0'.repeat(64) },
      { name: 'missing.js', sha: '1'.repeat(64) },
    ]
    const violations = verifyVendor(
      entries,
      (name) => (name in files ? Buffer.from(files[name]) : null),
      ['a.js', 'extra.js'],
    )
    expect(violations).toEqual([
      { name: 'a.js', reason: 'sha' },
      { name: 'missing.js', reason: 'missing' },
      { name: 'extra.js', reason: 'unregistered' },
    ])
  })
})

describe('设计 token', () => {
  it('两组主题都能解析，§2.2.1 用到的 token 全部存在', () => {
    expect(LIGHT['bg-app']).toBeDefined()
    expect(DARK['bg-app']).toBeDefined()
    expect(Object.keys(LIGHT).length).toBeGreaterThan(40)
    expect(Object.keys(DARK).length).toBeGreaterThan(20)
    for (const [themeName, tokens] of THEMES) {
      for (const name of [
        'bg-app', 'bg-sheet', 'line-strong', 'ink', 'ink-2', 'ink-3',
        'accent', 'accent-line', 'ok', 'ok-soft', 'warn', 'warn-soft',
        'danger', 'danger-soft', 'tone-muted', 'muted-soft', 'on-accent',
      ]) {
        tokenOf(themeName, tokens, name)
      }
    }
  })

  it('找不到 token 时直接失败，不静默跳过', () => {
    expect(() => tokenOf('light', LIGHT, 'no-such-token')).toThrow('缺少 token --no-such-token')
    expect(() => tokenOf('light', { ...LIGHT, ink: 'rgb(0,0,0)' }, 'ink')).toThrow('不是六位十六进制颜色')
  })

  it('修订后的字号与触控 token 已落地', () => {
    expect(GLOBALS).toMatch(/--h-touch:\s*40px/)
    expect(GLOBALS).toMatch(/--h-sm:\s*28px/)
    expect(GLOBALS).toMatch(/--radius:\s*12px/)
    expect(GLOBALS).toMatch(/--w-dock:\s*380px/)
    expect(GLOBALS).toMatch(/font-size:\s*14px/)
  })

  it('U-01 对齐后的 token 值（对比度不足处按同色系调深，见 globals.css 注释）', () => {
    expect(LIGHT['bg-app']).toBe('#F8F9FC')
    expect(LIGHT['accent']).toBe('#3D5CE0')
    expect(LIGHT['on-accent']).toBe('#FFFFFF')
    expect(LIGHT['ok-soft']).toBe('#F0FDF4')
    expect(LIGHT['warn-soft']).toBe('#FFFBEB')
    expect(LIGHT['muted-soft']).toBe('#F1F5F9')
    expect(LIGHT['danger-soft']).toBe('#FEF2F2')
    expect(DARK['ink-3']).toBe('#8E988F')
    expect(DARK['accent-line']).toBe('#6E86D6')
    expect(DARK['line-strong']).toBe('#6B7570')
  })

  it('工作区吃满剩余列，不在大屏限制 1180px 造成右侧空白', () => {
    const block = /\.app-workspace-inner\s*\{([\s\S]*?)\n\}/.exec(GLOBALS)
    expect(block).not.toBeNull()
    expect(block![1]).toMatch(/width:\s*100%/)
    expect(block![1]).not.toMatch(/max-width:\s*1180px/)
  })

  it('base 样式在 <960px 断点接入 --h-touch 与触控尺寸', () => {
    expect(GLOBALS).toMatch(/@media\s*\(max-width:\s*959px\)/)
    const touch = /@media\s*\(max-width:\s*959px\)\s*\{([\s\S]*?)\n\}/.exec(GLOBALS)
    expect(touch).not.toBeNull()
    expect(touch![1]).toMatch(/\.app-nav\s*\{[\s\S]*?display:\s*none/)
    expect(GLOBALS).toMatch(/--h-touch:\s*40px/)
    expect(GLOBALS).toMatch(/--h-lg:\s*36px/)
  })

  contrastTest('对比度 light：ink / bg-sheet ≥ 4.5:1', 'light', 'ink', 'bg-sheet', 4.5)
  contrastTest('对比度 light：ink / bg-app ≥ 4.5:1', 'light', 'ink', 'bg-app', 4.5)
  contrastTest('对比度 light：ink-2 / bg-sheet ≥ 4.5:1', 'light', 'ink-2', 'bg-sheet', 4.5)
  contrastTest('对比度 light：ink-2 / bg-app ≥ 4.5:1', 'light', 'ink-2', 'bg-app', 4.5)
  contrastTest('对比度 light：ink-3 / bg-sheet ≥ 4.5:1', 'light', 'ink-3', 'bg-sheet', 4.5)
  contrastTest('对比度 light：ink-3 / bg-app ≥ 4.5:1', 'light', 'ink-3', 'bg-app', 4.5)
  contrastTest('对比度 light：ok / ok-soft ≥ 4.5:1', 'light', 'ok', 'ok-soft', 4.5)
  contrastTest('对比度 light：warn / warn-soft ≥ 4.5:1', 'light', 'warn', 'warn-soft', 4.5)
  contrastTest('对比度 light：danger / danger-soft ≥ 4.5:1', 'light', 'danger', 'danger-soft', 4.5)
  contrastTest('对比度 light：tone-muted / muted-soft ≥ 4.5:1', 'light', 'tone-muted', 'muted-soft', 4.5)
  contrastTest('对比度 light：line-strong / bg-sheet ≥ 3:1', 'light', 'line-strong', 'bg-sheet', 3)
  contrastTest('对比度 light：line-strong / bg-app ≥ 3:1', 'light', 'line-strong', 'bg-app', 3)
  contrastTest('对比度 light：accent-line / bg-sheet ≥ 3:1', 'light', 'accent-line', 'bg-sheet', 3)
  contrastTest('对比度 light：accent / bg-sheet ≥ 3:1', 'light', 'accent', 'bg-sheet', 3)

  contrastTest('对比度 dark：ink / bg-sheet ≥ 4.5:1', 'dark', 'ink', 'bg-sheet', 4.5)
  contrastTest('对比度 dark：ink / bg-app ≥ 4.5:1', 'dark', 'ink', 'bg-app', 4.5)
  contrastTest('对比度 dark：ink-2 / bg-sheet ≥ 4.5:1', 'dark', 'ink-2', 'bg-sheet', 4.5)
  contrastTest('对比度 dark：ink-2 / bg-app ≥ 4.5:1', 'dark', 'ink-2', 'bg-app', 4.5)
  contrastTest('对比度 dark：ink-3 / bg-sheet ≥ 4.5:1', 'dark', 'ink-3', 'bg-sheet', 4.5)
  contrastTest('对比度 dark：ink-3 / bg-app ≥ 4.5:1', 'dark', 'ink-3', 'bg-app', 4.5)
  contrastTest('对比度 dark：ok / ok-soft ≥ 4.5:1', 'dark', 'ok', 'ok-soft', 4.5)
  contrastTest('对比度 dark：warn / warn-soft ≥ 4.5:1', 'dark', 'warn', 'warn-soft', 4.5)
  contrastTest('对比度 dark：danger / danger-soft ≥ 4.5:1', 'dark', 'danger', 'danger-soft', 4.5)
  contrastTest('对比度 dark：tone-muted / muted-soft ≥ 4.5:1', 'dark', 'tone-muted', 'muted-soft', 4.5)
  contrastTest('对比度 dark：line-strong / bg-sheet ≥ 3:1', 'dark', 'line-strong', 'bg-sheet', 3)
  contrastTest('对比度 dark：line-strong / bg-app ≥ 3:1', 'dark', 'line-strong', 'bg-app', 3)
  contrastTest('对比度 dark：accent-line / bg-sheet ≥ 3:1', 'dark', 'accent-line', 'bg-sheet', 3)
  contrastTest('对比度 dark：accent / bg-sheet ≥ 3:1', 'dark', 'accent', 'bg-sheet', 3)
})
