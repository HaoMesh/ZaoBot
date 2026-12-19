/* ADR-043：PHP 扩展目录 / 模块视图的纯归一测试（不渲染、不发请求）。 */

import { describe, expect, it } from 'vitest'
import {
  normalizePhpExtensionCatalog,
  normalizePhpExtensions,
  phpExtensionCatalogQueryKey,
  phpExtensionsQueryKey,
} from './php-extensions'

describe('normalizePhpExtensions', () => {
  it('null / 非对象退化为空值，available 只认 true', () => {
    expect(normalizePhpExtensions(null)).toEqual({
      available: false,
      version: '',
      binary: '',
      note: null,
      modules: [],
      zend_modules: [],
      ini: { loaded: null, scan_dir: null },
    })
    expect(normalizePhpExtensions([]).available).toBe(false)
  })

  it('模块名 trim、去空、去重、排序；note/ini 的异常类型退化为 null', () => {
    const data = normalizePhpExtensions({
      available: true,
      version: ' 8.2 ',
      binary: ' php8.2 ',
      note: '   ',
      modules: [' curl ', 'Core', 'curl', 7, '', null],
      zend_modules: 'not-an-array',
      ini: { loaded: ' /etc/php/8.2/php.ini ', scan_dir: 42 },
    })
    expect(data).toEqual({
      available: true,
      version: '8.2',
      binary: 'php8.2',
      note: null,
      modules: ['Core', 'curl'],
      zend_modules: [],
      ini: { loaded: '/etc/php/8.2/php.ini', scan_dir: null },
    })
  })
})

describe('normalizePhpExtensionCatalog', () => {
  it('null / 非对象退化为不支持的空目录', () => {
    expect(normalizePhpExtensionCatalog(null)).toEqual({
      version: '',
      family: '',
      supported: false,
      note: null,
      items: [],
    })
    const list = normalizePhpExtensionCatalog([])
    expect(list.items).toEqual([])
    expect(list.supported).toBe(false)
  })

  it('条目数组过滤非对象、空 id 与重复 id', () => {
    const data = normalizePhpExtensionCatalog({
      items: [
        null,
        'bcmath',
        [],
        { id: '   ' },
        { id: 42, label: '数字 id' },
        { id: ' bcmath ', label: ' BCMath ', package: ' php8.2-bcmath ', module: ' bcmath ' },
        { id: 'bcmath', label: '重复项' },
        { id: 'gd' },
      ],
    })
    expect(data.items.map((item) => item.id)).toEqual(['bcmath', 'gd'])
    expect(data.items[0]).toEqual({
      id: 'bcmath',
      label: 'BCMath',
      package: 'php8.2-bcmath',
      module: 'bcmath',
      installed: null,
      enabled: null,
      can_install: false,
      can_toggle: false,
      can_remove: false,
    })
  })

  it('installed/enabled 只保留 true/false/null，其他类型都算未知', () => {
    const data = normalizePhpExtensionCatalog({
      items: [
        { id: 'a', installed: true, enabled: false },
        { id: 'b', installed: false, enabled: true },
        { id: 'c', installed: null, enabled: null },
        { id: 'd', installed: 'yes', enabled: 1 },
      ],
    })
    expect(data.items.map((item) => [item.installed, item.enabled])).toEqual([
      [true, false],
      [false, true],
      [null, null],
      [null, null],
    ])
  })

  it('can_* 只认布尔 true；0/1 与字符串都按不可用处理', () => {
    const data = normalizePhpExtensionCatalog({
      items: [
        { id: 'a', can_install: true, can_toggle: 1, can_remove: 'true' },
        { id: 'b', can_install: false, can_toggle: false, can_remove: false },
      ],
    })
    expect(data.items[0]).toMatchObject({
      can_install: true,
      can_toggle: false,
      can_remove: false,
    })
    expect(data.items[1]).toMatchObject({
      can_install: false,
      can_toggle: false,
      can_remove: false,
    })
  })

  it('label 缺失回退 id，package/module 缺失退化为空串', () => {
    const data = normalizePhpExtensionCatalog({ items: [{ id: 'zip', label: '' }] })
    expect(data.items[0]).toMatchObject({ id: 'zip', label: 'zip', package: '', module: '' })
  })

  it('顶层字段防御：supported 只认 true，version/family trim，note 空串为 null', () => {
    expect(
      normalizePhpExtensionCatalog({
        version: ' 8.2 ',
        family: ' debian ',
        supported: 'yes',
        note: '   ',
        items: [],
      }),
    ).toMatchObject({ version: '8.2', family: 'debian', supported: false, note: null })

    expect(
      normalizePhpExtensionCatalog({
        version: '8.3',
        family: 'rhel',
        supported: true,
        note: ' RHEL 只读 ',
      }),
    ).toMatchObject({ version: '8.3', family: 'rhel', supported: true, note: 'RHEL 只读' })
  })

  it('items 不是数组时返回空目录而不是崩溃', () => {
    for (const items of [undefined, null, 'bcmath', 7, {}]) {
      expect(normalizePhpExtensionCatalog({ items }).items).toEqual([])
    }
  })
})

describe('查询 key', () => {
  it('目录与模块视图使用独立 key，版本切换即换 key', () => {
    expect(phpExtensionsQueryKey('8.2')).toEqual(['php-extensions', '8.2'])
    expect(phpExtensionCatalogQueryKey('8.2')).toEqual(['php-extension-catalog', '8.2'])
    expect(phpExtensionCatalogQueryKey('8.1')).not.toEqual(phpExtensionCatalogQueryKey('8.2'))
    expect(phpExtensionCatalogQueryKey(null)).toEqual(['php-extension-catalog', null])
  })
})
