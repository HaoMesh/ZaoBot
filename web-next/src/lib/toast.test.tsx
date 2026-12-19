/* 全局 toast：五状态渲染、顶部居中定位、自动消失与 update/dismiss。 */

import { act, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { Toaster, toast } from '@/lib/toast'

/** 取某条消息对应的 toast 条目（role=status/alert 的容器）。 */
function itemFor(message: string): HTMLElement {
  return screen.getByText(message).closest('[role]') as HTMLElement
}

describe('全局 toast', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    // 清掉本测试留下的普通消息，避免模块级 items 串到下一个用例。
    act(() => {
      vi.advanceTimersByTime(5001)
    })
    vi.useRealTimers()
  })

  it('容器位于页面顶部居中', () => {
    render(<Toaster />)
    act(() => {
      toast.info('提示')
    })
    expect(screen.getByTestId('toaster')).toHaveClass(
      'fixed',
      'top-3',
      'left-1/2',
      'z-[60]',
      '-translate-x-1/2',
      'w-[min(420px,calc(100vw-24px))]',
      'flex-col',
    )
  })

  it('渲染五种状态：图标、颜色与 role', () => {
    render(<Toaster />)
    let loadingId = 0
    act(() => {
      toast.success('成功消息')
      toast.info('提示消息')
      toast.warning('警告消息')
      toast.error('错误消息')
      loadingId = toast.loading('加载消息')
    })

    expect(itemFor('成功消息')).toHaveAttribute('role', 'status')
    expect(itemFor('成功消息')).toHaveClass('text-ok')
    expect(itemFor('提示消息')).toHaveAttribute('role', 'status')
    expect(itemFor('提示消息')).toHaveClass('text-primary')
    expect(itemFor('警告消息')).toHaveAttribute('role', 'status')
    expect(itemFor('警告消息')).toHaveClass('text-warn')
    expect(itemFor('错误消息')).toHaveAttribute('role', 'alert')
    expect(itemFor('错误消息')).toHaveClass('text-danger')
    expect(itemFor('加载消息')).toHaveAttribute('role', 'status')
    expect(itemFor('加载消息')).toHaveClass('text-ink-3')

    // 每条都有 lucide 图标；loading 图标旋转。
    expect(itemFor('成功消息').querySelector('svg')).not.toBeNull()
    expect(itemFor('提示消息').querySelector('svg')).not.toBeNull()
    expect(itemFor('警告消息').querySelector('svg')).not.toBeNull()
    expect(itemFor('错误消息').querySelector('svg')).not.toBeNull()
    expect(itemFor('加载消息').querySelector('svg')).toHaveClass('animate-spin')

    act(() => toast.dismiss(loadingId))
  })

  it('普通状态 5 秒后自动消失', () => {
    render(<Toaster />)
    act(() => {
      toast.success('五秒后消失')
    })
    expect(screen.getByText('五秒后消失')).toBeInTheDocument()

    act(() => {
      vi.advanceTimersByTime(4999)
    })
    expect(screen.getByText('五秒后消失')).toBeInTheDocument()

    act(() => {
      vi.advanceTimersByTime(2)
    })
    expect(screen.queryByText('五秒后消失')).not.toBeInTheDocument()
  })

  it('loading 不自动消失，直到 dismiss', () => {
    render(<Toaster />)
    let id = 0
    act(() => {
      id = toast.loading('处理中')
    })

    act(() => {
      vi.advanceTimersByTime(60_000)
    })
    expect(screen.getByText('处理中')).toBeInTheDocument()

    act(() => toast.dismiss(id))
    expect(screen.queryByText('处理中')).not.toBeInTheDocument()
  })

  it('update 修改文案与状态，并按新状态重新计时', () => {
    render(<Toaster />)
    let id = 0
    act(() => {
      id = toast.loading('正在保存')
    })
    expect(itemFor('正在保存')).toHaveAttribute('role', 'status')

    act(() => toast.update(id, { tone: 'error', message: '保存失败' }))
    expect(screen.queryByText('正在保存')).not.toBeInTheDocument()
    expect(itemFor('保存失败')).toHaveAttribute('role', 'alert')
    expect(itemFor('保存失败')).toHaveClass('text-danger')

    act(() => toast.update(id, { tone: 'success', message: '保存成功' }))
    expect(itemFor('保存成功')).toHaveAttribute('role', 'status')
    expect(itemFor('保存成功')).toHaveClass('text-ok')

    // 重新从 update 时刻起算 5 秒。
    act(() => {
      vi.advanceTimersByTime(4999)
    })
    expect(screen.getByText('保存成功')).toBeInTheDocument()
    act(() => {
      vi.advanceTimersByTime(2)
    })
    expect(screen.queryByText('保存成功')).not.toBeInTheDocument()
  })

  it('success 的 link 仍可点击并走 SPA 跳转', () => {
    render(<Toaster />)
    act(() => {
      toast.success('站点已创建', { label: '查看站点', to: '/sites?type=proxy' })
    })

    const link = screen.getByRole('link', { name: '查看站点' })
    expect(link).toHaveAttribute('href', '/sites?type=proxy')

    fireEvent.click(link)
    expect(window.location.pathname).toBe('/sites')
    expect(window.location.search).toBe('?type=proxy')
  })
})
