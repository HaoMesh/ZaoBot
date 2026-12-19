/* Rust/WASM loader 的失败路径：CSP 拒绝编译、产物缺失、token 异常都必须
 * 返回 null，让预览继续走 Shiki。这里 mock 生成的 wasm 胶水，不执行真实
 * WebAssembly（jsdom 不需要 wasm 工具链）。 */

import { beforeEach, describe, expect, it, vi } from 'vitest'

const wasm = vi.hoisted(() => ({
  init: vi.fn(),
  highlight: vi.fn(),
}))

vi.mock('@/lib/editor-wasm/editor_wasm.js', () => ({
  default: wasm.init,
  highlight: wasm.highlight,
}))

describe('loadEditorWasm', () => {
  beforeEach(() => {
    vi.resetModules()
    wasm.init.mockReset()
    wasm.highlight.mockReset()
  })

  it('懒加载一次并归一化 token', async () => {
    wasm.init.mockResolvedValue({})
    wasm.highlight.mockReturnValue([
      {
        tokens: [
          { text: 'fn ', scope: 'storage.type.function.rust', color: '#c0c5ce' },
          { text: 'main', scope: 'entity.name.function.rust', color: null },
        ],
      },
    ])

    const { loadEditorWasm } = await import('./editor-wasm')
    expect(wasm.init).not.toHaveBeenCalled()

    const editor = await loadEditorWasm()
    expect(editor).not.toBeNull()
    expect(wasm.init).toHaveBeenCalledTimes(1)
    expect(editor?.highlight('fn main', 'rust')).toEqual([
      {
        tokens: [
          { text: 'fn ', scope: 'storage.type.function.rust', color: '#c0c5ce' },
          { text: 'main', scope: 'entity.name.function.rust', color: null },
        ],
      },
    ])

    expect(await loadEditorWasm()).toBe(editor)
    expect(wasm.init).toHaveBeenCalledTimes(1)
  })

  it('实例化被 CSP 拒绝时返回 null', async () => {
    wasm.init.mockRejectedValue(new Error('Wasm code generation disallowed by embedder'))

    const { loadEditorWasm } = await import('./editor-wasm')
    await expect(loadEditorWasm()).resolves.toBeNull()
  })

  it('不支持的语言不调用 wasm highlight', async () => {
    wasm.init.mockResolvedValue({})

    const { loadEditorWasm } = await import('./editor-wasm')
    const editor = await loadEditorWasm()
    expect(editor?.highlight('server {}', 'nginx')).toBeNull()
    expect(wasm.highlight).not.toHaveBeenCalled()
  })

  it('highlight 抛错或返回非数组时回退 null', async () => {
    wasm.init.mockResolvedValue({})
    wasm.highlight.mockImplementationOnce(() => {
      throw new Error('bad scope')
    })
    wasm.highlight.mockReturnValueOnce('not-an-array')

    const { loadEditorWasm } = await import('./editor-wasm')
    const editor = await loadEditorWasm()
    expect(editor?.highlight('let x', 'rust')).toBeNull()
    expect(editor?.highlight('let x', 'rust')).toBeNull()
  })

  it('过滤形状错误的 token，保留空行', async () => {
    wasm.init.mockResolvedValue({})
    wasm.highlight.mockReturnValue([
      { tokens: [{ text: 'ok', scope: 'keyword' }, { nope: true }, null] },
      { tokens: null },
      null,
    ])

    const { loadEditorWasm } = await import('./editor-wasm')
    const editor = await loadEditorWasm()
    expect(editor?.highlight('ok', 'rust')).toEqual([
      { tokens: [{ text: 'ok', scope: 'keyword', color: null }] },
      { tokens: [] },
      { tokens: [] },
    ])
  })
})
