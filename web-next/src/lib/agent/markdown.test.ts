/* Markdown 解析器（D1）：覆盖旧 lib-markdown 的 27 条语义。
 * 只测 AST，不碰 DOM；渲染层在 agent-chat 测试里断言。 */

import { describe, expect, it } from 'vitest'
import {
  parseInline,
  parseMarkdown,
  type BlockNode,
  type InlineNode,
  type MarkdownAst,
} from './markdown'

function blocks(text: string): BlockNode[] {
  return (parseMarkdown(text) as MarkdownAst).children
}

function inlineText(nodes: InlineNode[]): string {
  return nodes
    .map((node) => {
      if (node.type === 'text') return node.value
      if (node.type === 'code') return node.value
      if (node.type === 'br') return '\n'
      return 'children' in node ? inlineText(node.children) : ''
    })
    .join('')
}

function blockText(node: BlockNode): string {
  if (node.type === 'heading' || node.type === 'paragraph') return inlineText(node.children)
  if (node.type === 'code_block') return node.text
  if (node.type === 'blockquote') return node.children.map(blockText).join('\n')
  if (node.type === 'list') return node.items.map((item) => item.children.map(blockText).join('\n')).join('\n')
  if (node.type === 'table') {
    return node.header.map(inlineText).join('|') + '\n' + node.rows.map((row) => row.map(inlineText).join('|')).join('\n')
  }
  return ''
}

function inline(text: string): InlineNode[] {
  return parseInline(text)
}

describe('Markdown 块级语法', () => {
  it('ATX 标题的六个级别', () => {
    for (let level = 1; level <= 6; level += 1) {
      const node = blocks(`${'#'.repeat(level)} 标题${level}`)[0]
      expect(node.type).toBe('heading')
      if (node.type === 'heading') {
        expect(node.level).toBe(level)
        expect(inlineText(node.children)).toBe(`标题${level}`)
      }
    }
    expect(blocks('#')[0]).toMatchObject({ type: 'heading', level: 1, children: [] })
  })

  it('段落与软换行合成空格', () => {
    const node = blocks('第一行\n第二行')[0]
    expect(node.type).toBe('paragraph')
    expect(blockText(node)).toBe('第一行 第二行')
  })

  it('无序列表与嵌套两层', () => {
    const node = blocks('- 一级\n  - 二级甲\n  - 二级乙\n- 另一项')[0]
    expect(node.type).toBe('list')
    if (node.type !== 'list') return
    expect(node.ordered).toBe(false)
    expect(node.items).toHaveLength(2)
    const first = node.items[0].children
    expect(first.map(blockText)).toContain('一级')
    const nested = first.find((child) => child.type === 'list')
    expect(nested).toBeDefined()
    if (nested && nested.type === 'list') expect(nested.items).toHaveLength(2)
  })

  it('有序列表保留起始序号', () => {
    const node = blocks('3. 丙\n4. 丁')[0]
    expect(node.type).toBe('list')
    if (node.type === 'list') {
      expect(node.ordered).toBe(true)
      expect(node.start).toBe(3)
      expect(node.items).toHaveLength(2)
    }
  })

  it('围栏代码块带语言名', () => {
    const node = blocks('```ts\nconst x = 1\n```')[0]
    expect(node).toEqual({ type: 'code_block', lang: 'ts', text: 'const x = 1' })
  })

  it('没闭合的围栏把剩下的都当代码', () => {
    const node = blocks('```bash\nline1\nline2')[0]
    expect(node).toMatchObject({ type: 'code_block', lang: 'bash', text: 'line1\nline2' })
  })

  it('引用块继续解析内部块', () => {
    const node = blocks('> # 标题\n>\n> 文本')[0]
    expect(node.type).toBe('blockquote')
    if (node.type === 'blockquote') {
      expect(node.children[0].type).toBe('heading')
      expect(node.children.some((child) => child.type === 'paragraph')).toBe(true)
    }
  })

  it('GFM 表格的表头、对齐与行', () => {
    const node = blocks('| 名称 | 数值 |\n|:--|--:|\n| 甲 | 1 |\n| 乙 | 2 |')[0]
    expect(node.type).toBe('table')
    if (node.type === 'table') {
      expect(node.align).toEqual(['left', 'right'])
      expect(node.header.map(inlineText)).toEqual(['名称', '数值'])
      expect(node.rows).toHaveLength(2)
      expect(node.rows[1].map(inlineText)).toEqual(['乙', '2'])
    }
  })

  it('分隔线', () => {
    expect(blocks('---')[0]).toEqual({ type: 'hr' })
    expect(blocks('* * *')[0]).toEqual({ type: 'hr' })
  })

  it('空输入与只有空白', () => {
    expect(blocks('')).toEqual([])
    expect(blocks('   \n\t\n')).toEqual([])
    expect(blocks(null as unknown as string)).toEqual([])
    expect(blocks(undefined as unknown as string)).toEqual([])
  })

  it('CRLF 换行', () => {
    const parsed = blocks('第一段\r\n\r\n第二段')
    expect(parsed).toHaveLength(2)
    expect(parsed.map(blockText)).toEqual(['第一段', '第二段'])
  })
})

describe('Markdown 行内语法与安全', () => {
  it('原始 HTML 不解析，成为一段文本', () => {
    expect(blockText(blocks('<b>x</b>')[0])).toBe('<b>x</b>')
    expect(blockText(blocks('<img src=x onerror=alert(1)>')[0])).toBe('<img src=x onerror=alert(1)>')
  })

  it('围栏里的 HTML 也是文本', () => {
    const node = blocks('```\n<script>alert(1)</script>\n```')[0]
    expect(node).toEqual({ type: 'code_block', lang: '', text: '<script>alert(1)</script>' })
  })

  it('加粗与斜体', () => {
    const nodes = inline('**粗体** 与 *斜体* 与 _下划线斜体_')
    expect(nodes).toContainEqual({ type: 'strong', children: [{ type: 'text', value: '粗体' }] })
    expect(nodes).toContainEqual({ type: 'em', children: [{ type: 'text', value: '斜体' }] })
    expect(nodes).toContainEqual({ type: 'em', children: [{ type: 'text', value: '下划线斜体' }] })
  })

  it('行内代码', () => {
    expect(inline('`const x = 1`')).toEqual([{ type: 'code', value: 'const x = 1' }])
    expect(inline('``a ` b``')).toEqual([{ type: 'code', value: 'a ` b' }])
  })

  it('链接只接受 http/https', () => {
    expect(inline('[文档](https://example.com/a)')).toEqual([
      { type: 'link', href: 'https://example.com/a', children: [{ type: 'text', value: '文档' }] },
    ])
  })

  it('javascript / data / vbscript / 相对地址都降级成原文', () => {
    for (const href of ['javascript:alert(1)', 'data:text/html,x', 'vbscript:msgbox(1)', '/relative', './x']) {
      const nodes = inline(`[点我](${href})`)
      expect(nodes.some((node) => node.type === 'link'), href).toBe(false)
      expect(inlineText(nodes)).toContain('点我')
    }
  })

  it('裸的 http(s) 地址自动成链', () => {
    const nodes = inline('见 https://example.com/a?b=1 的说明')
    const link = nodes.find((node) => node.type === 'link')
    expect(link).toMatchObject({ type: 'link', href: 'https://example.com/a?b=1' })
  })

  it('裸链接末尾的句点不吞进地址', () => {
    const nodes = inline('见 https://example.com/a.')
    expect(nodes.find((node) => node.type === 'link')).toMatchObject({ href: 'https://example.com/a' })
  })

  it('硬换行（两个空格与反斜杠）', () => {
    expect(inline('第一行  \n第二行')).toEqual([
      { type: 'text', value: '第一行' },
      { type: 'br' },
      { type: 'text', value: '第二行' },
    ])
    expect(inline('第一行\\\n第二行')).toEqual([
      { type: 'text', value: '第一行' },
      { type: 'br' },
      { type: 'text', value: '第二行' },
    ])
  })

  it('反斜杠转义强调符', () => {
    expect(inline('\\*不是斜体\\*')).toEqual([{ type: 'text', value: '*不是斜体*' }])
  })

  it('代码块里不产生链接或强调', () => {
    const node = blocks('```\n**x** [a](https://x)\n```')[0]
    expect(node).toEqual({ type: 'code_block', lang: '', text: '**x** [a](https://x)' })
  })
})

describe('Markdown 健壮性', () => {
  function timed(source: string): number {
    const started = performance.now()
    const result = parseMarkdown(source)
    const elapsed = performance.now() - started
    expect(result.type).toBe('root')
    return elapsed
  }

  it('5 万个 * 在 200ms 内返回', () => {
    expect(timed('*'.repeat(50000))).toBeLessThan(200)
  })

  it('5 万个 [ 在 200ms 内返回', () => {
    expect(timed('['.repeat(50000))).toBeLessThan(200)
  })

  it('深度嵌套的引用在 200ms 内返回', () => {
    const source = Array.from({ length: 200 }, (_, index) => '>'.repeat(index + 1) + ' x').join('\n')
    expect(timed(source)).toBeLessThan(200)
  })

  it('5 万个强调符中间夹文字也不退化', () => {
    expect(timed('*a'.repeat(50000))).toBeLessThan(350)
  })

  it('解析器不抛异常', () => {
    const samples = ['`', '[', '![', '**', '|', '>', '```', '\u0000', '{'.repeat(1000)]
    for (const sample of samples) {
      expect(() => parseMarkdown(sample)).not.toThrow()
    }
    expect(parseMarkdown(42 as unknown as string)).toEqual({ type: 'root', children: [{ type: 'paragraph', children: [{ type: 'text', value: '42' }] }] })
    expect(parseInline(null)).toEqual([])
  })
})
