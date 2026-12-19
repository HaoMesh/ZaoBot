/* Bot 栏：<960 默认收起、≥960 展开、与整页共享 store、忙灯、Escape、a 快捷键。 */

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { MemoryRouter, Route, Routes, useLocation, useNavigate } from 'react-router'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { clearContextSelections } from '@/lib/context'
import { configureAgentStore, resetAgentStore, type AgentStore } from '@/lib/agent/store'
import { useShortcuts } from '@/hooks/use-shortcuts'
import {
  liveSse,
  makeFakeAgentApi,
  memoryStorage,
  sseResponse,
} from '@/test/agent-fixtures'

const env = vi.hoisted(() => ({ services: null as unknown }))
vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({
  toast: { success: vi.fn(), error: vi.fn() },
  Toaster: () => null,
}))

import { AgentDock } from './agent-dock'

function setup(options: { streams?: Array<Response | Error>; viewportWidth?: number; stored?: Record<string, string> } = {}): {
  store: AgentStore
  fake: ReturnType<typeof makeFakeAgentApi>
  storage: ReturnType<typeof memoryStorage>
} {
  setViewport('(min-width: 1280px)', (options.viewportWidth ?? 1440) >= 1280)
  const fake = makeFakeAgentApi(options)
  env.services = { status: 'authed', api: fake.api, runs: {} }
  resetAgentStore()
  const storage = memoryStorage(options.stored || {})
  const store = configureAgentStore({
    api: fake.api,
    storage,
    viewportWidth: options.viewportWidth ?? 1440,
  })
  void store.loadBots('bot_default_1')
  return { store, fake, storage }
}

function setViewport(query: string, matches: boolean) {
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    writable: true,
    value: (next: string) => ({
      matches: next === query ? matches : false,
      media: next,
      onchange: null,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => false,
    }),
  })
}

function renderDock() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(
    <QueryClientProvider client={client}>
      <MemoryRouter>
        <AgentDock />
      </MemoryRouter>
    </QueryClientProvider>,
  )
}

beforeAll(() => {
  class ResizeObserverMock {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  if (!('ResizeObserver' in globalThis)) {
    Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: ResizeObserverMock })
  }
  if (!HTMLElement.prototype.scrollTo) HTMLElement.prototype.scrollTo = () => {}
  if (!window.requestAnimationFrame) {
    window.requestAnimationFrame = (callback: FrameRequestCallback) => window.setTimeout(() => callback(Date.now()), 0)
    window.cancelAnimationFrame = (handle: number) => window.clearTimeout(handle)
  }
  if (!HTMLElement.prototype.hasPointerCapture) HTMLElement.prototype.hasPointerCapture = () => false
  if (!HTMLElement.prototype.setPointerCapture) HTMLElement.prototype.setPointerCapture = () => undefined
  if (!HTMLElement.prototype.releasePointerCapture) HTMLElement.prototype.releasePointerCapture = () => undefined
})

beforeEach(() => {
  clearContextSelections()
})

afterEach(() => {
  resetAgentStore()
  setViewport('__none__', false)
})

describe('开合与共享状态', () => {
  it('≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在', async () => {
    const { store } = setup({
      streams: [sseResponse([{ type: 'done', content: '早就回答过了', stop: 'completed' }])],
    })
    await store.send('第一问')
    renderDock()

    const aside = screen.getByLabelText('Bot 栏')
    expect(aside.tagName).toBe('ASIDE')
    expect((aside as HTMLElement).style.width).toBe('380px')
    expect(screen.getByText('早就回答过了')).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: '收起 Bot 栏' }))
    expect(screen.queryByLabelText('Bot 栏')).not.toBeInTheDocument()
    const strip = screen.getByRole('button', { name: '打开 Bot 栏' })
    expect(strip.textContent).toContain('A')

    await userEvent.click(strip)
    expect(screen.getByLabelText('Bot 栏')).toBeInTheDocument()
    expect(screen.getByText('早就回答过了')).toBeInTheDocument()
  })

  it('<960 默认收起：只有 A 按钮，点开是右侧抽屉（Esc 关闭）', async () => {
    setViewport('(min-width: 1280px)', false)
    const { store } = setup({ viewportWidth: 800 })
    expect(store.get().open).toBe(false)
    renderDock()
    expect(screen.queryByLabelText('Bot 栏')).not.toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: '打开 Bot 栏' }))
    await screen.findByRole('dialog')
    expect(screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行')).toBeInTheDocument()

    fireEvent.keyDown(document.body, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
  })

  it('存储优先：<960 存了 dock.open=1 时默认展开抽屉；桌面存 0 时保持收起', () => {
    const narrow = setup({ viewportWidth: 375, stored: { 'dock.open': '1' } })
    expect(narrow.store.get().open).toBe(true)
    renderDock()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    cleanup()

    resetAgentStore()
    const wide = setup({ viewportWidth: 1440, stored: { 'dock.open': '0' } })
    expect(wide.store.get().open).toBe(false)
    renderDock()
    expect(screen.queryByLabelText('Bot 栏')).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: '打开 Bot 栏' })).toBeInTheDocument()
  })

  it('页面卸载再挂载，进行中的对话仍然保留（store 是单例）', async () => {
    const live = liveSse()
    const { store } = setup({ streams: [live.response] })
    const pending = store.send('进行中')
    await new Promise((resolve) => setTimeout(resolve, 5))
    live.push({ type: 'session', id: 's_live', chat_id: 'c_live', title: '进行中' })
    live.push({ type: 'delta', text: '后续事件' })
    const first = renderDock()
    await waitFor(() => expect(screen.getByText('后续事件')).toBeInTheDocument())
    first.unmount()
    renderDock()
    await waitFor(() => expect(screen.getByText('后续事件')).toBeInTheDocument())
    live.push({ type: 'done', content: '后续事件', stop: 'completed' })
    live.end()
    await pending
  })

  it('收起时进行中的回答点亮忙灯，结束后熄灭', async () => {
    const live = liveSse()
    const { store } = setup({ streams: [live.response] })
    store.setOpen(false)
    const pending = store.send('看看')
    renderDock()
    const lamp = document.querySelector('.dock-strip__lamp') as HTMLElement
    await waitFor(() => expect(document.querySelector('.dock-strip__lamp')?.getAttribute('data-busy')).toBe('true'))
    live.push({ type: 'session', id: 's_lamp', chat_id: 'c_lamp', title: '看看' })
    live.push({ type: 'done', content: '好', stop: 'completed' })
    live.end()
    await pending
    await waitFor(() => expect(lamp.getAttribute('data-busy')).toBe('false'))
  })

  it('Escape 收起展开的列；宽度拖拽被夹在 280~480', async () => {
    const { store, storage } = setup({ viewportWidth: 1440 })
    renderDock()
    const input = screen.getByPlaceholderText('Enter 发送，Shift+Enter 换行')
    input.focus()
    fireEvent.keyDown(input, { key: 'Escape' })
    expect(store.get().open).toBe(false)

    store.setOpen(true)
    const handle = await waitFor(() => {
      const element = document.querySelector('.dock__resize')
      expect(element).toBeTruthy()
      return element as HTMLElement
    })
    fireEvent.pointerDown(handle, { clientX: 500 })
    fireEvent.pointerMove(document, { clientX: 900 })
    fireEvent.pointerUp(document)
    expect(store.get().width).toBe(480)
    expect(storage.dump()['dock.width']).toBe('480')
  })
})

describe('快捷键 a', () => {
  function Harness({ toggles }: { toggles: { count: number } }) {
    useShortcuts({
      onHelp: () => {},
      focusDock: () => {},
      toggleDock: () => {
        toggles.count += 1
      },
    })
    return <LocationProbe />
  }

  function LocationProbe() {
    const location = useLocation()
    const navigate = useNavigate()
    void navigate
    return <div data-testid="location">{location.pathname}</div>
  }

  it('单按 a 开/收 Bot 栏；g a 仍然跳 /agent', async () => {
    const toggles = { count: 0 }
    render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="*" element={<Harness toggles={toggles} />} />
        </Routes>
      </MemoryRouter>,
    )
    fireEvent.keyDown(document, { key: 'a' })
    expect(toggles.count).toBe(1)

    fireEvent.keyDown(document, { key: 'g' })
    fireEvent.keyDown(document, { key: 'a' })
    expect(toggles.count).toBe(1)
    await waitFor(() => expect(screen.getByTestId('location').textContent).toBe('/bot'))
  })
})