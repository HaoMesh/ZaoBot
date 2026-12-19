/* F-08c：Strict CSP 回归测试。
 *
 * 断言两类东西：
 *   1) 浮层组件（Dialog/Sheet/DropdownMenu/Tooltip）挂载时不往 <head> 注入
 *      <style> —— style-src 'self' 下那会被浏览器拦截并记一条 CSP 违规；
 *   2) 受控对话框关闭后焦点回到打开它的按钮。
 *
 * 另外用真实的 shiki 高亮跑一遍 token 渲染，确认样式走 React 的 CSSOM
 * style 对象，而不是内联 <style>。 */

import { act, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useState } from 'react'
import { describe, expect, it } from 'vitest'

import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from '@/components/ui/tooltip'
import { CodeBlockContent } from '@/components/ui/code-block'
import { Toaster, toast } from '@/lib/toast'
import { highlightCode } from '@/lib/highlighter'

// jsdom 没有 ResizeObserver；Radix 的 Tooltip/popper 在挂载时用它量尺寸。
if (typeof globalThis.ResizeObserver === 'undefined') {
  globalThis.ResizeObserver = class ResizeObserver {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof globalThis.ResizeObserver
}

function injectedStyleCount() {
  return document.querySelectorAll('style').length
}

function DialogHarness() {
  const [open, setOpen] = useState(false)
  return (
    <>
      <button onClick={() => setOpen(true)}>打开对话框</button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent>
          <DialogTitle>测试对话框</DialogTitle>
          <DialogDescription>标题与说明都存在</DialogDescription>
          <button onClick={() => setOpen(false)}>关闭</button>
        </DialogContent>
      </Dialog>
    </>
  )
}

function SheetHarness() {
  const [open, setOpen] = useState(false)
  return (
    <>
      <button onClick={() => setOpen(true)}>打开抽屉</button>
      <Sheet open={open} onOpenChange={setOpen}>
        <SheetContent>
          <SheetTitle>测试抽屉</SheetTitle>
          <SheetDescription>抽屉说明</SheetDescription>
          <button onClick={() => setOpen(false)}>关闭</button>
        </SheetContent>
      </Sheet>
    </>
  )
}

function MenuHarness() {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button>打开菜单</button>
      </DropdownMenuTrigger>
      <DropdownMenuContent>
        <DropdownMenuItem>第一项</DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

describe('DialogContent 默认尺寸与滚动', () => {
  it('默认最高 90vh、内容超出时滚动，并阻断滚动链', async () => {
    render(
      <Dialog open>
        <DialogContent>
          <DialogTitle>默认约束</DialogTitle>
          <DialogDescription>默认约束说明</DialogDescription>
        </DialogContent>
      </Dialog>,
    )
    const dialog = await screen.findByRole('dialog')
    expect(dialog.className).toContain('max-h-[90vh]')
    expect(dialog.className).toContain('overflow-y-auto')
    expect(dialog.className).toContain('overscroll-contain')
    expect(dialog.className).toContain('max-w-[calc(100%-2rem)]')
  })

  it('调用方的高度与 overflow 覆盖默认值（cn 顺序）', async () => {
    render(
      <Dialog open>
        <DialogContent className="max-h-[88vh] overflow-hidden">
          <DialogTitle>自定义约束</DialogTitle>
          <DialogDescription>自定义约束说明</DialogDescription>
        </DialogContent>
      </Dialog>,
    )
    const dialog = await screen.findByRole('dialog')
    expect(dialog.className).toContain('max-h-[88vh]')
    expect(dialog.className).not.toContain('max-h-[90vh]')
    expect(dialog.className).toContain('overflow-hidden')
    expect(dialog.className).not.toContain('overflow-y-auto')
  })
})

describe('Strict CSP：浮层不注入内联 <style>', () => {
  it('Dialog 打开/关闭不注入 <style>，焦点归还打开按钮', async () => {
    const user = userEvent.setup()
    const initial = injectedStyleCount()
    render(<DialogHarness />)
    const opener = screen.getByRole('button', { name: '打开对话框' })

    await user.click(opener)
    const dialog = await screen.findByRole('dialog')
    expect(dialog).toHaveTextContent('测试对话框')
    expect(injectedStyleCount()).toBe(initial)

    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(opener).toHaveFocus()
  })

  it('Sheet 打开/关闭不注入 <style>，焦点归还打开按钮', async () => {
    const user = userEvent.setup()
    const initial = injectedStyleCount()
    render(<SheetHarness />)
    const opener = screen.getByRole('button', { name: '打开抽屉' })

    await user.click(opener)
    const dialog = await screen.findByRole('dialog')
    expect(dialog).toHaveTextContent('测试抽屉')
    expect(injectedStyleCount()).toBe(initial)

    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(opener).toHaveFocus()
  })

  it('DropdownMenu 默认 modal=false：打开不注入 <style>', async () => {
    const user = userEvent.setup()
    const initial = injectedStyleCount()
    render(<MenuHarness />)
    const trigger = screen.getByRole('button', { name: '打开菜单' })

    await user.click(trigger)
    expect(await screen.findByRole('menu')).toHaveTextContent('第一项')
    expect(injectedStyleCount()).toBe(initial)

    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument())
    expect(trigger).toHaveFocus()
  })

  it('Tooltip 打开不注入 <style>', async () => {
    const initial = injectedStyleCount()
    render(
      <TooltipProvider delayDuration={0}>
        <Tooltip open>
          <TooltipTrigger asChild>
            <button>提示按钮</button>
          </TooltipTrigger>
          <TooltipContent>提示内容</TooltipContent>
        </Tooltip>
      </TooltipProvider>,
    )
    expect(await screen.findByRole('tooltip')).toHaveTextContent('提示内容')
    expect(injectedStyleCount()).toBe(initial)
  })

  it('仓库 toast 由 class 渲染，不注入 <style>', async () => {
    const initial = injectedStyleCount()
    render(<Toaster />)
    act(() => {
      toast.success('已保存')
    })
    expect(await screen.findByRole('status')).toHaveTextContent('已保存')
    expect(injectedStyleCount()).toBe(initial)
  })
})

describe('Strict CSP：shiki 代码块', () => {
  it('token 样式走 CSSOM style 对象，不生成 <style>', async () => {
    const initial = injectedStyleCount()
    const lines = await highlightCode('const strict = true\nexport default strict\n', 'ts')
    expect(lines).not.toBeNull()
    expect(lines!.length).toBeGreaterThan(0)

    const { container } = render(
      <pre data-testid="highlighted">
        {lines!.map((line, index) => (
          <span key={index}>{line}</span>
        ))}
      </pre>,
    )
    expect(container.querySelector('span[style]')).not.toBeNull()
    expect(injectedStyleCount()).toBe(initial)
  })

  it('CodeBlockContent 带语言时完成高亮且不注入 <style>', async () => {
    const initial = injectedStyleCount()
    const { container } = render(
      <CodeBlockContent language="ts">{'const strict = true\n'}</CodeBlockContent>,
    )
    const pre = container.querySelector('[data-language="ts"]')
    expect(pre).not.toBeNull()
    await waitFor(
      () => expect(container.querySelector('[data-slot="code-block-line"] span[style]')).not.toBeNull(),
      { timeout: 8000 },
    )
    expect(injectedStyleCount()).toBe(initial)
  })
})