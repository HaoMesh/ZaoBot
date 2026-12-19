/* 公共工具（D1 扩）：format 与 validate 的既有语义。
 * v1 lib/format.js 与 lib/validate.js 的等价实现散在 v2 各 lib 模块里，
 * 这里按旧用例的输入逐条对照。 */

import { describe, expect, it } from 'vitest'
import { cn } from './utils'
import { actionInfo, auditTime, capacity, cpuReading, durationSecs, liveReadouts, validateShortcuts } from './overview'
import { formatMtime, formatMode, formatSize } from './files'
import { formatBytes as formatDbBytes } from './db'
import { formatAbsolute, relativeTime } from './alerts'
import { formatTimestamp } from './env'
import { fmtIn } from './schedules'
import { fmtTtl, formatDateTime } from './automation'
import { formatLoadTick, formatMetric, percentText } from './metrics'
import { validatePanelValue } from './settings'
import { isAbsPath, isDomain } from './sites'
import { isPort } from './security'
import { validateAllowList } from './access'

describe('公共工具', () => {
  it('cn 合并冲突类；容量/时长/CPU/动作/时间沿用 v1 规则', () => {
    expect(cn('px-2', 'px-4')).toBe('px-4')
    expect(cn('text-sm', false && 'hidden', 'text-ink-2')).toBe('text-sm text-ink-2')

    expect(capacity(8053063680)).toBe('7.5 GB')
    expect(capacity(0)).toBe('0 MB')
    expect(durationSecs(86400)).toBe('1 天 0 小时')
    expect(durationSecs(59 * 60)).toBe('59 分')
    expect(cpuReading(3.25)).toBe('3.3')
    expect(actionInfo('login')).toEqual({ label: '登录', tone: 'ok' })
    expect(actionInfo('something_new')).toEqual({ label: 'something_new', tone: 'neutral' })

    const ts = new Date(2026, 10, 19, 14, 2, 7).getTime() / 1000
    expect(auditTime(ts)).toBe('11-19 14:02:07')
  })
})

describe('format（v1 bytes / percent / duration / uptime / dateTime / relTime）', () => {
  it('bytes：0 与 1024 进制一位小数', () => {
    expect(formatSize(0)).toBe('0 B')
    expect(formatSize(512)).toBe('512 B')
    expect(formatSize(1536)).toBe('1.5 KB')
    expect(formatSize(1048576)).toBe('1.0 MB')
    expect(formatSize(-5)).toBe('—')
    expect(formatSize(2048, 'dir')).toBe('—')
    expect(formatDbBytes(0)).toBe('0 B')
    expect(formatDbBytes(1536)).toBe('1.5 KB')
    expect(formatDbBytes(null)).toBe('—')
    expect(formatDbBytes(-1)).toBe('—')
  })

  it('percent：一位小数与百分号；非法值给破折号', () => {
    expect(percentText(7.4)).toBe('7.4%')
    expect(percentText(63.2)).toBe('63.2%')
    expect(percentText('')).toBe('—')
    expect(formatMetric(3.25)).toBe('3.3')
    expect(formatMetric(null)).toBe('—')
  })

  it('duration：秒级时长分档，整点也写零', () => {
    expect(durationSecs(45)).toBe('0 分')
    expect(durationSecs(59 * 60)).toBe('59 分')
    expect(durationSecs(3600)).toBe('1 小时 0 分')
    expect(durationSecs(86400 + 4 * 3600)).toBe('1 天 4 小时')
    expect(fmtTtl(90)).toBe('1 分钟')
    expect(fmtTtl(45)).toBe('45 秒')
    expect(fmtTtl(0)).toBe('已过期')
  })

  it('uptime：天 + 小时、小时 + 分、只有分钟', () => {
    expect(durationSecs(3 * 86400 + 4 * 3600 + 12)).toBe('3 天 4 小时')
    expect(durationSecs(5 * 3600 + 12 * 60 + 5)).toBe('5 小时 12 分')
    expect(durationSecs(8 * 60 + 59)).toBe('8 分')
    expect(durationSecs(0)).toBe('0 分')
  })

  it('dateTime：本地时区输出到秒', () => {
    const ts = new Date(2026, 10, 19, 14, 2, 7).getTime() / 1000
    expect(formatAbsolute(ts)).toBe('2026-11-19 14:02:07')
    expect(formatTimestamp(ts)).toBe('2026-11-19 14:02:07')
    expect(formatDateTime(ts)).toBe('2026-11-19 14:02:07')
    expect(formatMtime(ts, new Date(2026, 10, 20))).toBe('11-19 14:02')
    expect(formatMtime(ts, new Date(2027, 0, 1))).toBe('2026-11-19 14:02')
    expect(formatAbsolute(0)).toBe('—')
  })

  it('relTime：60 秒内是「刚刚」，分钟与小时', () => {
    const now = 2000000000
    expect(relativeTime(now - 30, now)).toBe('刚刚')
    expect(relativeTime(now - 180, now)).toBe('3 分钟前')
    expect(relativeTime(now - 7200, now)).toBe('2 小时前')
    expect(relativeTime(now - 3 * 86400, now)).toBe('3 天前')
    expect(relativeTime(0, now)).toBe('—')
  })

  it('schedules：fmtIn 的即将/分钟/小时/天', () => {
    expect(fmtIn(0)).toBe('即将')
    expect(fmtIn(30)).toBe('1 分钟')
    expect(fmtIn(3600 + 120)).toBe('1 小时 2 分')
    expect(fmtIn(86400 + 3600)).toBe('1 天 1 小时')
  })

  it('mode 与负载刻度格式', () => {
    expect(formatMode(0o644)).toBe('0644')
    expect(formatMode(0o40755)).toBe('0755')
    expect(formatLoadTick(3.14159)).toBe('3.14')
    expect(formatLoadTick(12.6)).toBe('13')
  })
})

describe('总览实时读数换算', () => {
  it('system/info 字节与负载数组换算为总览 MB/GiB/对象口径', () => {
    const data = liveReadouts({
      cpu_count: 2,
      cpu_usage: 55.25,
      mem_total: 2 * 1024 ** 3,
      mem_used: 512 * 1024 ** 2,
      swap_total: 1024 ** 3,
      swap_used: 256 * 1024 ** 2,
      load_avg: [0.5, 0.25, 0.1],
      disks: [{ mount: '/', fs: 'ext4', total: 40 * 1024 ** 3, available: 10 * 1024 ** 3 }],
    })
    expect(data.load).toEqual({ one: 0.5, five: 0.25, fifteen: 0.1 })
    expect(data.cpu).toEqual({ usage_percent: 55.25, cores: 2 })
    expect(data.memory).toEqual({ used: 512, total: 2048, swap_used: 256, swap_total: 1024 })
    expect(data.disk?.mounts).toEqual([{ mount: '/', fs: 'ext4', used: 30, total: 40 }])
  })

  it('缺字段与非法值不会泄漏 NaN', () => {
    const data = liveReadouts({ cpu_usage: Number.NaN, load_avg: [undefined as unknown as number] })
    expect(data.cpu?.usage_percent).toBe(0)
    expect(data.load?.one).toBe(0)
    expect(data.memory).toEqual({ used: 0, total: 0, swap_used: 0, swap_total: 0 })
    expect(data.disk?.mounts).toEqual([])
  })
})

describe('validate（v1 isDomain / isAbsPath / isPort）', () => {
  it('域名：常见合法值通过', () => {
    for (const value of ['example.com', 'a', 'localhost', '1.2.3.4', 'xn--fiq228c.com', 'a-b.co']) {
      expect(isDomain(value), value).toBeNull()
    }
    expect(isDomain('Example.COM')).toBeNull()
  })

  it('域名：空、首尾点是错误', () => {
    expect(isDomain('')).toMatch(/不能为空/)
    expect(isDomain('.example.com')).toMatch(/点/)
    expect(isDomain('example.com.')).toMatch(/点/)
  })

  it('域名：连续的点是错误', () => {
    expect(isDomain('a..b')).toMatch(/连续的点/)
  })

  it('域名：连字符不能在段首段尾', () => {
    expect(isDomain('-a.com')).toMatch(/连字符/)
    expect(isDomain('a-.com')).toMatch(/连字符/)
  })

  it('域名：下划线与非 ASCII 是错误', () => {
    expect(isDomain('a_b.com')).toMatch(/字母、数字和连字符/)
    expect(isDomain('例.com')).toMatch(/字母、数字和连字符/)
  })

  it('域名：单段最多 63 个字符、总长最多 253 个字符', () => {
    expect(isDomain('a'.repeat(64) + '.com')).toMatch(/63/)
    expect(isDomain('a'.repeat(63) + '.com')).toBeNull()
    const long = Array(4).fill('a'.repeat(63)).join('.')
    expect(long.length).toBeGreaterThan(253)
    expect(isDomain(long)).toMatch(/过长/)
  })

  it('绝对路径：合法值通过，首尾空白先 trim', () => {
    for (const value of ['/', '/var', '/var/www', '  /var/www  ']) {
      expect(isAbsPath(value), JSON.stringify(value)).toBeNull()
    }
  })

  it('绝对路径：空与相对路径是错误', () => {
    expect(isAbsPath('')).toMatch(/不能为空/)
    expect(isAbsPath('   ')).toMatch(/不能为空/)
    expect(isAbsPath('var/www')).toMatch(/绝对路径/)
  })

  it('绝对路径：.. 段与 NUL 是错误，超过 4096 字节是错误', () => {
    expect(isAbsPath('/var/../etc')).toMatch(/\.\./)
    expect(isAbsPath('/var/\0x')).toMatch(/NUL/)
    expect(isAbsPath('/' + 'a'.repeat(4096))).toMatch(/过长/)
  })

  it('端口：1–65535 的整数通过；0、越界、小数、非数字是错误', () => {
    expect(isPort(1)).toBeNull()
    expect(isPort(65535)).toBeNull()
    expect(isPort('8080')).toBeNull()
    expect(isPort(0)).toMatch(/1–65535/)
    expect(isPort(65536)).toMatch(/1–65535/)
    expect(isPort(80.5)).toMatch(/整数/)
    expect(isPort('8a')).toMatch(/整数/)
    expect(isPort(true)).toMatch(/整数/)
  })

  it('面板设置值：int 范围、text 长度、bool 与 choice', () => {
    expect(validatePanelValue({ kind: 'int', min: 3, max: 20, max_len: null, options: [] }, '6')).toBeNull()
    expect(validatePanelValue({ kind: 'int', min: 3, max: 20, max_len: null, options: [] }, 'x')).toBe('请输入整数')
    expect(validatePanelValue({ kind: 'int', min: 3, max: 20, max_len: null, options: [] }, '2')).toContain('3 到 20')
    expect(validatePanelValue({ kind: 'int', min: 3, max: 20, max_len: null, options: [] }, '21')).toContain('3 到 20')
    expect(validatePanelValue({ kind: 'text', min: null, max: null, max_len: 3, options: [] }, 'abcd')).toBe('最多 3 个字符')
    expect(validatePanelValue({ kind: 'bool', min: null, max: null, max_len: null, options: [] }, 'true')).toBeNull()
    expect(validatePanelValue({ kind: 'bool', min: null, max: null, max_len: null, options: [] }, 'yes')).toBe('只能是 true 或 false')
    expect(validatePanelValue(null, 'anything')).toBeNull()
  })

  it('访问白名单：逗号/空白分隔，非法项带序号；快捷入口 JSON 与条数', () => {
    expect(validateAllowList('10.0.0.0/8, 192.168.1.0/24').error).toBeNull()
    const bad = validateAllowList('10.0.0.0/8, nope')
    expect(bad.error).toContain('第 2 项')
    expect(bad.error).toContain('nope')

    expect(validateShortcuts([{ path: '/containers', label: '容器' }])).toBeNull()
    expect(validateShortcuts([{ path: '/nope', label: '坏' }])).toContain('不在允许清单里')
    expect(validateShortcuts(Array.from({ length: 13 }, () => ({ path: '/', label: 'x' })))).toContain('最多')
  })
})
