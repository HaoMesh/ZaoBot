/* Markdown → React。安全：不解析 HTML；链接只允许解析器认可的 http/https。
 * 标题整体降两级（回答嵌在对话里，不该出现 h1）。流式期间每帧重新解析。 */

import { createElement, useMemo } from 'react'
import {
  CodeBlock,
  CodeBlockActions,
  CodeBlockContent,
  CodeBlockCopyButton,
} from '@/components/ui/code-block'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { cn } from '@/lib/utils'
import {
  parseMarkdown,
  type Align,
  type BlockNode,
  type InlineNode,
} from '@/lib/agent/markdown'

function inlineNodes(nodes: InlineNode[], prefix: string): React.ReactNode[] {
  return (Array.isArray(nodes) ? nodes : []).map((node, index) => {
    const key = `${prefix}-${index}`
    switch (node.type) {
      case 'strong':
        return <strong key={key}>{inlineNodes(node.children, key)}</strong>
      case 'em':
        return <em key={key}>{inlineNodes(node.children, key)}</em>
      case 'code':
        return (
          <code key={key} className="mono rounded bg-muted px-1 py-0.5 text-[0.9em] text-ink">
            {node.value}
          </code>
        )
      case 'link':
        return (
          <a
            key={key}
            href={node.href}
            target="_blank"
            rel="noopener noreferrer"
            className="text-primary underline underline-offset-2 hover:text-primary/80"
          >
            {inlineNodes(node.children, key)}
          </a>
        )
      case 'br':
        return <br key={key} />
      case 'text':
      default:
        return <span key={key}>{node.value}</span>
    }
  })
}

const ALIGN_CLASS: Record<Exclude<Align, null>, string> = {
  left: 'text-left',
  center: 'text-center',
  right: 'text-right',
}

function alignClass(align: Align): string | undefined {
  return align ? ALIGN_CLASS[align] : undefined
}

function blockNodes(blocks: BlockNode[], prefix: string): React.ReactNode[] {
  return (Array.isArray(blocks) ? blocks : []).map((node, index) => {
    const key = `${prefix}-${index}`
    switch (node.type) {
      case 'heading': {
        const tag = `h${Math.min(6, Math.max(3, Number(node.level || 1) + 2))}` as 'h3' | 'h4' | 'h5' | 'h6'
        return createElement(tag, { key, className: 'md__heading pt-1 font-semibold text-foreground' }, inlineNodes(node.children, key))
      }
      case 'code_block':
        return (
          <CodeBlock key={key} className="md__code my-1.5">
            <CodeBlockActions>
              <CodeBlockCopyButton value={node.text} />
            </CodeBlockActions>
            <CodeBlockContent className="max-h-[360px]" language={node.lang}>
              {node.text}
            </CodeBlockContent>
          </CodeBlock>
        )
      case 'blockquote':
        return (
          <blockquote key={key} className="md__quote border-l-2 border-border pl-3 text-ink-2">
            {blockNodes(node.children, key)}
          </blockquote>
        )
      case 'list': {
        const List = node.ordered ? 'ol' : 'ul'
        return createElement(
          List,
          {
            key,
            className: cn('md__list flex flex-col gap-1 pl-5', node.ordered ? 'list-decimal' : 'list-disc'),
            ...(node.ordered && node.start && node.start !== 1 ? { start: node.start } : {}),
          },
          node.items.map((item, itemIndex) => (
            <li key={`${key}-${itemIndex}`} className="md__item">
              {blockNodes(item.children, `${key}-${itemIndex}`)}
            </li>
          )),
        )
      }
      case 'table':
        return (
          <Table key={key} className="md__table my-1.5">
            <TableHeader>
              <TableRow>
                {node.header.map((cell, cellIndex) => (
                  <TableHead key={`${key}-h${cellIndex}`} className={alignClass(node.align[cellIndex])}>
                    {inlineNodes(cell, `${key}-h${cellIndex}`)}
                  </TableHead>
                ))}
              </TableRow>
            </TableHeader>
            <TableBody>
              {node.rows.map((row, rowIndex) => (
                <TableRow key={`${key}-r${rowIndex}`}>
                  {row.map((cell, cellIndex) => (
                    <TableCell key={`${key}-r${rowIndex}-${cellIndex}`} className={alignClass(node.align[cellIndex])}>
                      {inlineNodes(cell, `${key}-r${rowIndex}-${cellIndex}`)}
                    </TableCell>
                  ))}
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )
      case 'hr':
        return <hr key={key} className="md__hr my-2 border-border" />
      case 'paragraph':
      default:
        return (
          <p key={key} className="md__p">
            {inlineNodes(node.children, key)}
          </p>
        )
    }
  })
}

export function Markdown({ text, className }: { text: string; className?: string }) {
  const ast = useMemo(() => parseMarkdown(text), [text])
  return (
    <div className={cn('md flex min-w-0 flex-col gap-2 leading-relaxed wrap-break-word', className)}>
      {blockNodes(ast.children, 'b')}
    </div>
  )
}