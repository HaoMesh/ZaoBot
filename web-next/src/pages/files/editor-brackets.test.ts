import { describe, expect, it } from 'vitest'
import { autoPairEdit, backspacePairEdit, matchingBracket } from './editor-brackets'

describe('自动括号/引号', () => {
  it('无选区插入一对并移动光标；有选区包裹', () => {
    expect(autoPairEdit('', 0, 0, '(')).toMatchObject({ insert: '()', selectionStart: 1 })
    expect(autoPairEdit('abc', 1, 3, '"')).toMatchObject({
      insert: '"bc"',
      selectionStart: 2,
      selectionEnd: 4,
    })
  })

  it('输入闭括号时跳过已存在的闭括号', () => {
    expect(autoPairEdit('()', 1, 1, ')')).toMatchObject({ insert: '', selectionStart: 2 })
    expect(autoPairEdit('()', 0, 0, ')')).toBeNull()
  })

  it('Backspace 删除一对；括号匹配正反向可用', () => {
    expect(backspacePairEdit('()', 1, 1)).toMatchObject({ start: 0, end: 2, insert: '' })
    expect(matchingBracket('a(b[c]d)e', 1)).toBe(7)
    expect(matchingBracket('a(b[c]d)e', 7)).toBe(1)
    expect(matchingBracket('a(b', 1)).toBeNull()
  })
})
