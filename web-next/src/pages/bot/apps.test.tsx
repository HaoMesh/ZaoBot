import { cleanup, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, useLocation } from 'react-router'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'

vi.mock('./presets', () => ({ PresetsPanel: () => <div data-testid="zaobot-presets">预设面板</div> }))
vi.mock('./skills', () => ({ SkillsPanel: () => <div data-testid="zaobot-skills">技能面板</div> }))
vi.mock('./connectors', () => ({ ConnectorsPanel: () => <div data-testid="zaobot-connectors">连接器面板</div> }))
vi.mock('./computer', () => ({ ComputerPanel: () => <div data-testid="zaobot-computer">云电脑面板</div> }))

import { BotAppsPage } from './apps'

function LocationProbe() {
  const location = useLocation()
  return <output data-testid="location">{location.pathname + location.search}</output>
}

function wrap(initialEntry = '/assistants/apps') {
  return (
    <MemoryRouter initialEntries={[initialEntry]}>
      <LocationProbe />
      <BotAppsPage />
    </MemoryRouter>
  )
}

beforeAll(() => {
  if (!('ResizeObserver' in globalThis)) Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })
  if (!HTMLElement.prototype.scrollTo) Object.defineProperty(HTMLElement.prototype, 'scrollTo', { configurable: true, value: () => {} })
  if (!HTMLElement.prototype.scrollIntoView) Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', { configurable: true, value: () => {} })
  if (!HTMLElement.prototype.hasPointerCapture) Object.defineProperty(HTMLElement.prototype, 'hasPointerCapture', { configurable: true, value: () => false })
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
  Object.defineProperty(window, 'matchMedia', { configurable: true, value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) })
})

afterEach(() => { cleanup() })

describe('应用页', () => {
  it('默认渲染预设，标题与四个标签都在', () => {
    render(wrap())
    expect(screen.getByRole('heading', { level: 1, name: '应用' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '预设' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('tab', { name: '技能' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '连接器' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '云电脑' })).toBeInTheDocument()
    expect(screen.getByTestId('zaobot-presets')).toBeInTheDocument()
    expect(screen.queryByTestId('zaobot-skills')).toBeNull()
    expect(screen.queryByTestId('zaobot-connectors')).toBeNull()
    expect(screen.queryByTestId('zaobot-computer')).toBeNull()
  })

  it('点技能/连接器/云电脑切换内容，并把 ?tab= 写进地址', async () => {
    const user = userEvent.setup()
    render(wrap())

    await user.click(screen.getByRole('tab', { name: '技能' }))
    expect(await screen.findByTestId('zaobot-skills')).toBeInTheDocument()
    expect(screen.queryByTestId('zaobot-presets')).toBeNull()
    expect(screen.getByTestId('location')).toHaveTextContent('/assistants/apps?tab=skills')

    await user.click(screen.getByRole('tab', { name: '连接器' }))
    expect(await screen.findByTestId('zaobot-connectors')).toBeInTheDocument()
    expect(screen.getByTestId('location')).toHaveTextContent('/assistants/apps?tab=connectors')

    await user.click(screen.getByRole('tab', { name: '云电脑' }))
    expect(await screen.findByTestId('zaobot-computer')).toBeInTheDocument()
    expect(screen.queryByTestId('zaobot-connectors')).toBeNull()
    expect(screen.getByTestId('location')).toHaveTextContent('/assistants/apps?tab=computer')

    await user.click(screen.getByRole('tab', { name: '预设' }))
    expect(await screen.findByTestId('zaobot-presets')).toBeInTheDocument()
    expect(screen.getByTestId('location')).toHaveTextContent('/assistants/apps?tab=presets')
  })

  it('深链 ?tab=computer 直接打开云电脑', () => {
    render(wrap('/assistants/apps?tab=computer'))
    expect(screen.getByRole('tab', { name: '云电脑' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByTestId('zaobot-computer')).toBeInTheDocument()
    expect(screen.queryByTestId('zaobot-presets')).toBeNull()
    expect(screen.queryByTestId('zaobot-connectors')).toBeNull()
  })

  it('查看器深链 ?tab=computer&view=pc_main 仍选中云电脑', () => {
    render(wrap('/assistants/apps?tab=computer&view=pc_main'))
    expect(screen.getByRole('tab', { name: '云电脑' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByTestId('zaobot-computer')).toBeInTheDocument()
    expect(screen.getByTestId('location')).toHaveTextContent('view=pc_main')
    expect(screen.queryByTestId('zaobot-presets')).toBeNull()
  })


  it('深链 ?tab=connectors 直接打开连接器', () => {
    render(wrap('/assistants/apps?tab=connectors'))
    expect(screen.getByRole('tab', { name: '连接器' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByTestId('zaobot-connectors')).toBeInTheDocument()
    expect(screen.queryByTestId('zaobot-presets')).toBeNull()
  })

  it('非法 tab 回落预设', () => {
    render(wrap('/assistants/apps?tab=unknown'))
    expect(screen.getByRole('tab', { name: '预设' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByTestId('zaobot-presets')).toBeInTheDocument()
    expect(screen.queryByTestId('zaobot-connectors')).toBeNull()
  })

  it('切标签保留其他查询参数', async () => {
    const user = userEvent.setup()
    render(wrap('/assistants/apps?bot=bot_default_1&tab=skills'))
    expect(screen.getByTestId('zaobot-skills')).toBeInTheDocument()
    await user.click(screen.getByRole('tab', { name: '连接器' }))
    expect(await screen.findByTestId('zaobot-connectors')).toBeInTheDocument()
    const location = screen.getByTestId('location').textContent || ''
    expect(location).toContain('/assistants/apps?')
    expect(location).toContain('bot=bot_default_1')
    expect(location).toContain('tab=connectors')
  })
})
