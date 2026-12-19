/* 进程页数据层（M22-03）：格式化、排序与过滤。
 * 这些函数都是纯函数，页面与测试共用同一份规则。 */

import { describe, expect, it } from 'vitest'
import {
  PROCESS_CMD_DISPLAY_CHARS,
  PROCESS_LIMIT,
  PROCESS_NAME_MAX,
  PROCESS_POLL_MS,
  PROCESS_SORTS,
  commandText,
  compactCommand,
  compareProcesses,
  formatBytes,
  formatCpuPercent,
  formatMemPercent,
  formatRunTime,
  normalizeNameContains,
  normalizeSort,
  sortProcesses,
  totalMemoryBytes,
  type ProcessItem,
} from './processes'

const ITEMS: ProcessItem[] = [
  { pid: 30, name: 'nginx', cpu_percent: 2.5, mem_percent: 1.2, rss_bytes: 20 * 1024 * 1024, run_time_secs: 63, cmd: 'nginx: worker' },
  { pid: 10, name: 'sshd', cpu_percent: 0, mem_percent: 0.5, rss_bytes: 8 * 1024 * 1024, run_time_secs: 3600, cmd: '/usr/sbin/sshd -D' },
  { pid: 20, name: 'ZaoBot', cpu_percent: 12.3, mem_percent: 3.4, rss_bytes: 56 * 1024 * 1024, run_time_secs: 90_000, cmd: '/usr/local/bin/zaobot serve' },
]

function names(items: ProcessItem[]): string[] {
  return items.map((item) => String(item.name))
}

describe('常量与路由', () => {
  it('10 秒轮询、默认 100 条、名称上限 64', () => {
    expect(PROCESS_POLL_MS).toBe(10_000)
    expect(PROCESS_LIMIT).toBe(100)
    expect(PROCESS_NAME_MAX).toBe(64)
    expect(PROCESS_SORTS.map((sort) => sort.id)).toEqual(['cpu', 'mem', 'pid', 'name'])
  })

})

describe('参数归一', () => {
  it('sort 只接受四个值，其余回 CPU', () => {
    for (const sort of ['cpu', 'mem', 'pid', 'name'] as const) {
      expect(normalizeSort(sort)).toBe(sort)
    }
    expect(normalizeSort('CPU')).toBe('cpu')
    expect(normalizeSort('memory')).toBe('cpu')
    expect(normalizeSort(null)).toBe('cpu')
    expect(normalizeSort(undefined)).toBe('cpu')
  })

  it('名称过滤去空白并按字符截断到 64', () => {
    expect(normalizeNameContains('  nginx  ')).toBe('nginx')
    expect(normalizeNameContains(null)).toBe('')
    expect(normalizeNameContains('进'.repeat(80))).toBe('进'.repeat(64))
    expect([...normalizeNameContains('进'.repeat(80))]).toHaveLength(64)
  })
})

describe('格式化', () => {
  it('CPU% 保留 1 位且允许超过 100；MEM% 夹在 0-100', () => {
    expect(formatCpuPercent(12.34)).toBe('12.3%')
    expect(formatCpuPercent(250)).toBe('250.0%')
    expect(formatCpuPercent(-2)).toBe('0.0%')
    expect(formatCpuPercent(undefined)).toBe('—')
    expect(formatMemPercent(3.44)).toBe('3.4%')
    expect(formatMemPercent(150)).toBe('100.0%')
    expect(formatMemPercent(-1)).toBe('0.0%')
    expect(formatMemPercent('x')).toBe('—')
  })

  it('RSS / 内存总量用 B/KB/MB/GB', () => {
    expect(formatBytes(0)).toBe('0 B')
    expect(formatBytes(1023)).toBe('1023 B')
    expect(formatBytes(1024)).toBe('1.0 KB')
    expect(formatBytes(20 * 1024 * 1024)).toBe('20.0 MB')
    expect(formatBytes(16 * 1024 * 1024 * 1024)).toBe('16.0 GB')
    expect(formatBytes(-5)).toBe('0 B')
    expect(formatBytes(undefined)).toBe('0 B')
  })

  it('运行时长按秒/分/小时/天分级', () => {
    expect(formatRunTime(0)).toBe('0 秒')
    expect(formatRunTime(45)).toBe('45 秒')
    expect(formatRunTime(60)).toBe('1 分')
    expect(formatRunTime(63)).toBe('1 分 3 秒')
    expect(formatRunTime(3600)).toBe('1 小时')
    expect(formatRunTime(3660)).toBe('1 小时 1 分')
    expect(formatRunTime(86_400)).toBe('1 天')
    expect(formatRunTime(90_000)).toBe('1 天 1 小时')
    expect(formatRunTime(undefined)).toBe('—')
  })

  it('命令行按字符截断，完整值留给 title', () => {
    expect(compactCommand('short cmd')).toBe('short cmd')
    const long = 'x'.repeat(PROCESS_CMD_DISPLAY_CHARS + 10)
    const compact = compactCommand(long)
    expect([...compact]).toHaveLength(PROCESS_CMD_DISPLAY_CHARS + 1)
    expect(compact.endsWith('…')).toBe(true)
    expect(compactCommand('进程'.repeat(100))).toContain('进')
    expect(commandText('')).toBe('—')
    expect(commandText(null)).toBe('—')
  })

  it('总内存缺失或非法按 0', () => {
    expect(totalMemoryBytes({ total_memory_bytes: 1024 })).toBe(1024)
    expect(totalMemoryBytes({})).toBe(0)
    expect(totalMemoryBytes(null)).toBe(0)
    expect(totalMemoryBytes({ total_memory_bytes: -1 })).toBe(0)
  })
})

describe('排序', () => {
  it('CPU / 内存（RSS）降序，PID / 名称升序', () => {
    expect(names(sortProcesses(ITEMS, 'cpu'))).toEqual(['ZaoBot', 'nginx', 'sshd'])
    expect(names(sortProcesses(ITEMS, 'mem'))).toEqual(['ZaoBot', 'nginx', 'sshd'])
    expect(names(sortProcesses(ITEMS, 'pid'))).toEqual(['sshd', 'ZaoBot', 'nginx'])
    expect(names(sortProcesses(ITEMS, 'name'))).toEqual(['nginx', 'sshd', 'ZaoBot'])
  })

  it('同值按 PID 升序，两个方向都稳定', () => {
    const tied: ProcessItem[] = [
      { pid: 9, name: 'b', cpu_percent: 5, rss_bytes: 10 },
      { pid: 3, name: 'a', cpu_percent: 5, rss_bytes: 10 },
    ]
    expect(sortProcesses(tied, 'cpu').map((item) => item.pid)).toEqual([3, 9])
    expect(sortProcesses(tied, 'cpu', 'asc').map((item) => item.pid)).toEqual([3, 9])
    expect(sortProcesses(tied, 'mem').map((item) => item.pid)).toEqual([3, 9])
    expect(sortProcesses(tied, 'mem', 'asc').map((item) => item.pid)).toEqual([3, 9])
    expect(compareProcesses(tied[0], tied[1], 'pid')).toBeGreaterThan(0)
  })

  it('可反转主键方向，同值仍按 PID 升序', () => {
    expect(names(sortProcesses(ITEMS, 'cpu', 'asc'))).toEqual(['sshd', 'nginx', 'ZaoBot'])
    expect(names(sortProcesses(ITEMS, 'mem', 'asc'))).toEqual(['sshd', 'nginx', 'ZaoBot'])
    expect(names(sortProcesses(ITEMS, 'pid', 'desc'))).toEqual(['nginx', 'ZaoBot', 'sshd'])
    expect(names(sortProcesses(ITEMS, 'name', 'desc'))).toEqual(['ZaoBot', 'sshd', 'nginx'])
  })

  it('不修改接口数据；空值返回空数组', () => {
    const original = [...ITEMS]
    const sorted = sortProcesses(ITEMS, 'pid')
    expect(ITEMS).toEqual(original)
    expect(sorted).not.toBe(ITEMS)
    expect(sortProcesses(null, 'cpu')).toEqual([])
    expect(sortProcesses(undefined, 'mem')).toEqual([])
  })
})
