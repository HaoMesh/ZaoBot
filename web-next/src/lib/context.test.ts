/* 上下文 store：最多 2 个、同 kind 覆盖、切页清空、去重；payload 与 v1 文本逐字节一致。 */

import { beforeEach, describe, expect, it } from 'vitest'
import {
  clearContextSelection,
  clearContextSelections,
  contextPayload,
  defaultSelectionLabel,
  getContextSelection,
  getContextSelections,
  mergeContextSelection,
  removeContextSelection,
  setContextSelection,
  type ContextSelection,
} from './context'

function site(id: string, label = '站点 ' + id): ContextSelection {
  return { kind: 'site', id, label }
}
function run(id: string): ContextSelection {
  return { kind: 'run', id, label: '执行记录 ' + id }
}
function container(id: string): ContextSelection {
  return { kind: 'container', id, label: '容器 ' + id }
}

beforeEach(() => {
  clearContextSelections()
})

describe('合并', () => {
  it('同 kind 覆盖，不追加第二个槽位', () => {
    const merged = mergeContextSelection([run('r1')], run('r2'))
    expect(merged.map((item) => item.id)).toEqual(['r2'])
  })

  it('不同 kind 追加，超过 2 个丢最早', () => {
    let list = mergeContextSelection([], site('a.com'))
    list = mergeContextSelection(list, run('r1'))
    expect(list.map((item) => item.kind)).toEqual(['site', 'run'])
    list = mergeContextSelection(list, container('c1'))
    expect(list.map((item) => item.kind)).toEqual(['run', 'container'])
  })

  it('相同内容重复设置不改变列表（去重）', () => {
    setContextSelection(site('a.com'))
    setContextSelection(site('a.com'))
    expect(getContextSelections()).toHaveLength(1)
    expect(getContextSelection()?.kind).toBe('site')
  })

  it('× 只移除指定 kind；不碰另一个对象', () => {
    setContextSelection(site('a.com'))
    setContextSelection(run('r1'))
    removeContextSelection('site')
    expect(getContextSelections().map((item) => item.kind)).toEqual(['run'])
  })

  it('clear 传 kind 只清那一类；不传全清', () => {
    setContextSelection(site('a.com'))
    setContextSelection(run('r1'))
    clearContextSelection('run')
    expect(getContextSelections()).toHaveLength(1)
    clearContextSelections()
    expect(getContextSelections()).toEqual([])
  })
})

describe('payload', () => {
  it('没有页面也没有对象时是 null（请求体里不出现 context）', () => {
    expect(contextPayload(null)).toBeNull()
    expect(contextPayload('')).toBeNull()
  })

  it('页面与对象按上报顺序；只发已知 kind', () => {
    setContextSelection(site('example.com'))
    setContextSelection(run('r_1'))
    expect(contextPayload('网站')).toEqual({
      page: '网站',
      objects: [
        { kind: 'site', id: 'example.com', label: '站点 example.com' },
        { kind: 'run', id: 'r_1', label: '执行记录 r_1' },
      ],
    })
  })

  it('字段超上限时按服务端上限截断（page 40 / id 200 / label 100）', () => {
    const long = 'x'.repeat(300)
    setContextSelection({ kind: 'site', id: long, label: long })
    const payload = contextPayload(long)
    expect(payload?.page).toHaveLength(40)
    expect(payload?.objects[0].id).toHaveLength(200)
    expect(payload?.objects[0].label).toHaveLength(100)
  })

  it('默认显示名与 v1 相同', () => {
    expect(defaultSelectionLabel({ kind: 'site', id: 'a.com' })).toBe('站点 a.com')
    expect(defaultSelectionLabel({ kind: 'container', id: 'c1' })).toBe('容器 c1')
  })
})

