import '@testing-library/jest-dom/vitest'
import { cleanup } from '@testing-library/react'
import { afterEach } from 'vitest'

// jsdom 没有 matchMedia；测试里可以按需覆盖。
if (typeof window.matchMedia !== 'function') {
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => false,
    }),
  })
}

afterEach(() => {
  cleanup()
  try {
    window.localStorage.clear()
  } catch {
    /* 隐私模式 */
  }
  document.documentElement.className = ''
  // BrowserRouter 读 pathname：测试之间把地址（含 hash）恢复到根，避免互相污染。
  window.history.replaceState(null, '', '/')
})

// CodeMirror 6 在 jsdom 下会调用这些浏览器 API；只补最小空实现，不改变产品代码。
if (typeof document.execCommand !== 'function') {
  Object.defineProperty(document, 'execCommand', {
    configurable: true,
    writable: true,
    value: () => false,
  })
}
if (typeof Element.prototype.scrollIntoView !== 'function') {
  Element.prototype.scrollIntoView = () => {}
}
if (typeof Range.prototype.getClientRects !== 'function') {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList
}
