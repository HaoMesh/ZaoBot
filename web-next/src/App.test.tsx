/* 路由外壳回归：clean URL 的参数段必须映射到与父路由相同的页面组件。
 *
 * 这里直接调用 App 的映射函数并渲染结果；只 mock 目标页面，避免把整棵应用
 * 和所有懒加载页面拉进测试。 */

import { Suspense } from 'react'
import { render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

vi.mock('@/pages/security', () => ({
  SecurityPage: () => <div>安全页面内容</div>,
}))

import { routeElement } from './App'

describe('App 路由映射', () => {
  it.each(['/security', '/security/firewall', '/security/waf', '/security/ssh', '/security/audit', '/security/:section'])(
    '%s 渲染同一个安全页面组件',
    async (path) => {
      const element = routeElement(path)
      expect(element).not.toBeNull()
      render(<Suspense fallback={<div>加载中</div>}>{element}</Suspense>)
      expect(await screen.findByText('安全页面内容')).toBeInTheDocument()
    },
  )
})
