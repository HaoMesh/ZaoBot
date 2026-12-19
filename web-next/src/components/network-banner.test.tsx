import { act, render, screen } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { describe, expect, it, vi } from 'vitest'
import { NetworkBanner } from './network-banner'

function renderBanner() {
  const client = new QueryClient()
  const invalidate = vi.spyOn(client, 'invalidateQueries').mockResolvedValue(undefined)
  render(
    <QueryClientProvider client={client}>
      <NetworkBanner />
    </QueryClientProvider>,
  )
  return { client, invalidate }
}

describe('NetworkBanner（F-15b）', () => {
  it('离线显示顶部 Banner，恢复后消失并触发 invalidateQueries', () => {
    const { invalidate } = renderBanner()
    expect(screen.queryByRole('status')).toBeNull()

    act(() => {
      window.dispatchEvent(new Event('offline'))
    })
    expect(screen.getByRole('status')).toHaveTextContent('网络已断开，恢复后自动刷新')

    act(() => {
      window.dispatchEvent(new Event('online'))
    })
    expect(screen.queryByRole('status')).toBeNull()
    expect(invalidate).toHaveBeenCalledTimes(1)
  })

  it('初始 navigator.onLine=false 时直接显示 Banner', () => {
    const original = Object.getOwnPropertyDescriptor(window.navigator, 'onLine')
    Object.defineProperty(window.navigator, 'onLine', { configurable: true, value: false })
    try {
      renderBanner()
      expect(screen.getByRole('status')).toHaveTextContent('网络已断开，恢复后自动刷新')
    } finally {
      if (original) Object.defineProperty(window.navigator, 'onLine', original)
      else Object.defineProperty(window.navigator, 'onLine', { configurable: true, value: true })
    }
  })
})