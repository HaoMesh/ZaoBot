/* 富预览行为测试：图片缩放/平移、PDF 与 Office/LaTeX 的诚实提示。
 * 只挂载 preview.tsx 导出的组件，不依赖 services / 网络。 */

import { fireEvent, render, screen, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { imagePreviewInfo } from '@/lib/files'
import {
  FilePreview,
  ImageFilePreview,
  MarkdownPreview,
  PdfFilePreview,
  PREVIEW_MAX_LINES,
} from './preview'

const IMAGE_INFO = imagePreviewInfo('/img/photo.png')
if (!IMAGE_INFO) throw new Error('测试前置：photo.png 应识别为图片')

function loadImage(img: HTMLElement, width = 400, height = 300) {
  Object.defineProperty(img, 'naturalWidth', { configurable: true, value: width })
  Object.defineProperty(img, 'naturalHeight', { configurable: true, value: height })
  fireEvent.load(img)
}

function sizeViewport(viewport: HTMLElement, width: number, height: number) {
  Object.defineProperty(viewport, 'clientWidth', { configurable: true, value: width })
  Object.defineProperty(viewport, 'clientHeight', { configurable: true, value: height })
}

describe('ImageFilePreview 缩放与平移', () => {
  it('加载后显示尺寸，按钮/滚轮缩放、拖动平移、适应窗口都可用', () => {
    render(<ImageFilePreview path="/img/photo.png" info={IMAGE_INFO} />)
    const viewport = screen.getByTestId('image-zoom-viewport')
    /* 容器 432×332，减掉 p-4（32px）后正好容纳 400×300，适应窗口为 100%。 */
    sizeViewport(viewport, 432, 332)
    const img = screen.getByTestId('image-preview-img')

    loadImage(img)
    expect(screen.getByTestId('image-dimensions')).toHaveTextContent('400 × 300')
    expect(screen.getByTestId('image-zoom-level')).toHaveTextContent('100%')
    expect(img).toHaveStyle({ width: '400px', height: '300px' })

    fireEvent.click(screen.getByRole('button', { name: '放大' }))
    expect(screen.getByTestId('image-zoom-level')).toHaveTextContent('125%')
    expect(img).toHaveStyle({ width: '500px', height: '375px' })

    /* 放大后拖动改变滚动位置（平移）。 */
    fireEvent.pointerDown(viewport, { button: 0, clientX: 100, clientY: 100, pointerId: 1 })
    fireEvent.pointerMove(viewport, { clientX: 60, clientY: 80, pointerId: 1 })
    expect(viewport.scrollLeft).toBe(40)
    expect(viewport.scrollTop).toBe(20)
    fireEvent.pointerUp(viewport, { pointerId: 1 })

    /* 滚轮上滚：125% × 1.2 = 150%。 */
    fireEvent.wheel(viewport, { deltaY: -100, clientX: 60, clientY: 60 })
    expect(screen.getByTestId('image-zoom-level')).toHaveTextContent('150%')

    fireEvent.click(screen.getByRole('button', { name: '适应窗口' }))
    expect(screen.getByTestId('image-zoom-level')).toHaveTextContent('100%')
    expect(img).toHaveStyle({ width: '400px', height: '300px' })
  })

  it('加载失败仍显示文字说明，重试回到加载态', () => {
    render(<ImageFilePreview path="/img/photo.png" info={IMAGE_INFO} />)
    const img = screen.getByTestId('image-preview-img')
    fireEvent.error(img)

    const failure = screen.getByTestId('image-preview-error')
    expect(failure).toHaveTextContent('无法在面板内显示这张图片')
    expect(failure).toHaveTextContent('面板不会伪造预览')
    expect(screen.queryByTestId('image-preview-img')).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(screen.getByTestId('image-preview-img')).toHaveAttribute(
      'src',
      '/api/files/download?path=%2Fimg%2Fphoto.png',
    )
    expect(screen.getByTestId('image-zoom-level')).toHaveTextContent('100%')
  })
})

describe('PDF 预览', () => {
  it('说明 attachment 限制，提供打开/下载入口，内嵌需显式尝试', () => {
    render(<PdfFilePreview path="/docs/manual.pdf" />)
    const pdf = screen.getByTestId('pdf-preview')

    expect(within(pdf).getByTestId('pdf-preview-note')).toHaveTextContent('inline')
    expect(within(pdf).getByTestId('pdf-preview-note')).toHaveTextContent('浏览器')

    expect(within(pdf).getByRole('link', { name: /在新标签打开/ })).toHaveAttribute(
      'href',
      '/api/files/download?path=%2Fdocs%2Fmanual.pdf&inline=1',
    )
    expect(within(pdf).getByRole('button', { name: '下载 PDF' })).toBeInTheDocument()

    expect(within(pdf).getByTestId('pdf-embed')).toBeInTheDocument()
    const embed = within(pdf).getByTestId('pdf-embed')
    const object = embed.querySelector('object')
    expect(object).toHaveAttribute('data', '/api/files/download?path=%2Fdocs%2Fmanual.pdf&inline=1')
    expect(object).toHaveAttribute('type', 'application/pdf')
    expect(embed).toHaveTextContent('空白或开始下载')
    expect(embed).toHaveTextContent('文件本身未损坏')

    fireEvent.click(within(pdf).getByRole('button', { name: '收起内嵌预览' }))
    expect(within(pdf).queryByTestId('pdf-embed')).toBeNull()
  })

  it('FilePreview 遇到 .pdf 时委托给 PDF 预览', () => {
    render(<FilePreview path="/docs/manual.pdf" text="" />)
    expect(screen.getByTestId('pdf-preview')).toBeInTheDocument()
    expect(screen.queryByTestId('plain-preview')).toBeNull()
  })
})

describe('Office / LaTeX 不支持内联预览', () => {
  it('Word 文档显示不支持说明与下载入口，不伪造内容', () => {
    render(<FilePreview path="/docs/report.docx" text="" />)
    const unsupported = screen.getByTestId('unsupported-preview')

    expect(unsupported).toHaveTextContent('不支持内联预览')
    expect(unsupported).toHaveTextContent('Word 文档（.docx）')
    expect(unsupported).toHaveTextContent('面板不会伪造预览结果')
    expect(within(unsupported).getByRole('button', { name: '下载原文件' })).toBeInTheDocument()
    expect(within(unsupported).getByRole('link', { name: /在新标签打开/ })).toHaveAttribute(
      'href',
      '/api/files/download?path=%2Fdocs%2Freport.docx',
    )
  })

  it('LaTeX 源文件不渲染版面，提示源码仍在编辑区', () => {
    render(<FilePreview path="/docs/paper.tex" text="\\documentclass{article}" />)
    const unsupported = screen.getByTestId('unsupported-preview')
    expect(unsupported).toHaveTextContent('LaTeX 源文件（.tex）')
    expect(unsupported).toHaveTextContent('左侧编辑区仍可查看源码')
    expect(screen.queryByTestId('plain-preview')).toBeNull()
  })
})

describe('Markdown 富预览边界', () => {
  it('Mermaid 代码块只显示源码并明确标注不渲染', () => {
    render(<MarkdownPreview text={'```mermaid\ngraph TD\n  A --> B\n```\n'} />)
    const preview = screen.getByTestId('markdown-preview')
    expect(preview.querySelector('pre')).toHaveAttribute('data-lang', 'mermaid')
    expect(preview).toHaveTextContent('graph TD')
    expect(preview).toHaveTextContent('Mermaid 图暂不渲染，这里只显示源码。')
    expect(preview.querySelector('style')).toBeNull()
  })

  it('大文件仍按 PREVIEW_MAX_LINES 截断', () => {
    const text = Array.from({ length: PREVIEW_MAX_LINES + 3 }, (_, index) => `line ${index + 1}`).join('\n')
    render(<FilePreview path="/docs/large.txt" text={text} />)
    const preview = screen.getByTestId('editor-preview')
    expect(preview).toHaveTextContent('预览只显示前 ' + PREVIEW_MAX_LINES + ' 行')
    expect(preview).not.toHaveTextContent(`line ${PREVIEW_MAX_LINES + 1}`)
  })
})
