import { describe, expect, it } from 'vitest'
import {
  MAX_SHORTCUTS,
  NETWORK_FOOTNOTE,
  NETWORK_SINCE_LABEL,
  SHORTCUT_OPTIONS,
  allowedShortcutPath,
  diskMountView,
  exactBytes,
  humanBytes,
  mbText,
  METER_DANGER_AT,
  METER_WARN_AT,
  meterTone,
  shortcutLabelFor,
  sortedDisks,
  validateShortcuts,
  type Shortcut,
} from './overview'

describe('字节与容量格式（首页读数）', () => {
  it('humanBytes：B/KB/MB 边界与一位小数', () => {
    expect(humanBytes(0)).toBe('0 B')
    expect(humanBytes(1023)).toBe('1023 B')
    expect(humanBytes(1024)).toBe('1.0 KB')
    expect(humanBytes(1536)).toBe('1.5 KB')
    expect(humanBytes(1234567)).toBe('1.2 MB')
    expect(humanBytes(3 * 1024 ** 3)).toBe('3.0 GB')
  })

  it('humanBytes：非法值按 0 处理，负数不出现', () => {
    expect(humanBytes(undefined)).toBe('0 B')
    expect(humanBytes('nope')).toBe('0 B')
    expect(humanBytes(-5)).toBe('0 B')
  })

  it('exactBytes：千分位与原始单位', () => {
    expect(exactBytes(0)).toBe('0 B')
    expect(exactBytes(1234567)).toBe('1,234,567 B')
    expect(exactBytes(999)).toBe('999 B')
    expect(exactBytes(-1)).toBe('0 B')
  })

  it('mbText：≥1024 MB 换成 GB', () => {
    expect(mbText(512)).toBe('512 MB')
    expect(mbText(1024)).toBe('1.0 GB')
    expect(mbText(2048)).toBe('2.0 GB')
    expect(mbText(undefined)).toBe('0 MB')
  })

  it('磁盘：百分比、零总量与根分区优先', () => {
    const root = diskMountView({ mount: '/', fs: 'ext4', used: 30, total: 40 })
    expect(root.percent).toBe(75)
    expect(root.percentText).toBe('75%')
    expect(root.usedText).toBe('30.0 GB')
    expect(diskMountView({ mount: '/x', used: 1, total: 0 }).percent).toBe(0)

    const disks = sortedDisks({
      mounts: [
        { mount: '/data', fs: 'xfs', used: 1, total: 2 },
        { mount: '/', fs: 'ext4', used: 30, total: 40 },
      ],
    })
    expect(disks.map((disk) => disk.mount)).toEqual(['/', '/data'])
  })
})

describe('网络累计口径', () => {
  it('口径文案逐字为「自面板启动后首次读取以来」', () => {
    expect(NETWORK_SINCE_LABEL).toBe('自面板启动后首次读取以来')
    expect(NETWORK_SINCE_LABEL).not.toBe('自面板启动以来')
    expect(NETWORK_SINCE_LABEL.includes('面板启动以来')).toBe(false)
  })

  it('脚注说明重启归零与虚拟接口排除', () => {
    expect(NETWORK_FOOTNOTE).toContain('面板重启后归零')
    expect(NETWORK_FOOTNOTE).toContain('lo')
    expect(NETWORK_FOOTNOTE).toContain('veth')
  })
})

describe('快捷入口白名单与校验', () => {
  it('只接受固定页面清单，自动化组已移除', () => {
    for (const path of ['/', '/bot', '/sites', '/containers', '/files', '/databases', '/metrics', '/security', '/env', '/settings']) {
      expect(allowedShortcutPath(path)).toBe(true)
    }
    expect(allowedShortcutPath('/automation/runs')).toBe(false)
    expect(allowedShortcutPath('/automation/custom_v2')).toBe(false)
    expect(allowedShortcutPath('/nope')).toBe(false)
    expect(allowedShortcutPath('/automation/')).toBe(false)
  })

  it('默认四个入口都在允许清单里，标签来自页面名', () => {
    const defaults: Shortcut[] = [
      { path: '/bot', label: 'Bot' },
      { path: '/containers', label: '容器' },
      { path: '/sites', label: '网站' },
      { path: '/metrics', label: '监控' },
    ]
    expect(validateShortcuts(defaults)).toBeNull()
    for (const item of defaults) {
      expect(SHORTCUT_OPTIONS.some((option) => option.path === item.path)).toBe(true)
      expect(shortcutLabelFor(item.path)).toBe(item.label)
    }
    expect(shortcutLabelFor('/files')).toBe('文件')
  })

  it('超过 12 条、非白名单与空标签都被前端先拦', () => {
    const tooMany = Array.from({ length: MAX_SHORTCUTS + 1 }, () => ({ path: '/sites', label: '站' }))
    expect(validateShortcuts(tooMany)).toContain('最多 12 条')
    expect(validateShortcuts([{ path: '/nope', label: '坏' }])).toContain('不在允许清单')
    expect(validateShortcuts([{ path: '/sites', label: '   ' }])).toContain('1..12')
    expect(validateShortcuts([{ path: '/sites', label: 'x'.repeat(13) }])).toContain('1..12')
  })

  it('12 个汉字是合法的（按字符数）', () => {
    expect(validateShortcuts([{ path: '/sites', label: '一二三四五六七八九十一二' }])).toBeNull()
  })
})
describe('Meter 阈值（D1，旧 page-overview 阈值用例折算）', () => {
  it('Meter 阈值：75/76/91 与 v1 的 > 75 / > 90 一致', () => {
    expect(meterTone(0)).toBe('accent')
    expect(meterTone(75)).toBe('accent')
    expect(meterTone(76)).toBe('warn')
    expect(meterTone(90)).toBe('warn')
    expect(meterTone(91)).toBe('danger')
    expect(METER_WARN_AT).toBe(75)
    expect(METER_DANGER_AT).toBe(90)
  })
})
