/* 定时任务只读页数据层（M22-08）：类型 / 格式化 / 搜索 / 过滤 / 排序 / 计数。
 * 只读边界由页面测试断言（全 GET、无写按钮）；这里验证纯函数。 */

import { describe, expect, it } from 'vitest'
import {
  COMMAND_DISPLAY_LIMIT,
  TIMERS_POLL_MS,
  blockNote,
  compareCron,
  compareTimers,
  cronIsScript,
  cronPeriodLabel,
  cronSourceLabel,
  filterCron,
  filterTimers,
  formatCronCommand,
  formatCronExecutable,
  formatCronMode,
  formatCronName,
  formatCronPeriod,
  formatCronSchedule,
  formatCronUser,
  formatTimerActivates,
  formatTimerLast,
  formatTimerLeft,
  formatTimerNext,
  formatTimerPassed,
  formatTimerUnit,
  matchesCronFilter,
  matchesTimerFilter,
  normalizeCronFilter,
  normalizeCronSort,
  normalizeTimerFilter,
  normalizeTimerSort,
  searchCron,
  searchTimers,
  skippedTotal,
  sortCron,
  sortTimers,
  timerIsScheduled,
  totalCron,
  totalTimers,
  truncatedTotal,
  type CronEntry,
  type SystemdTimer,
} from './timers'

const TIMERS: SystemdTimer[] = [
  { source: 'systemd', unit: 'b.timer', activates: 'b.service', next: 'Wed 10:00', last: 'n/a', left: '1h left', passed: 'n/a' },
  { source: 'systemd', unit: 'a.timer', activates: 'a.service', next: 'n/a', last: 'Tue 10:00', left: 'n/a', passed: '1d ago' },
  { source: 'systemd', unit: 'c.timer', activates: 'c.service', next: 'Thu 09:00', last: 'Wed 09:00', left: '2h left', passed: '2h ago' },
]

const CRON: CronEntry[] = [
  { source: 'user', kind: 'crontab', path: '/var/spool/cron/crontabs/alice', schedule: '@daily', user: null, command: 'job --password <redacted>' },
  { source: 'system', kind: 'crontab', path: '/etc/crontab', schedule: '17 * * * *', user: 'root', command: 'run-parts /etc/cron.hourly' },
  { source: 'cron.d', kind: 'crontab', path: '/etc/cron.d/app', schedule: '*/5 * * * *', user: 'www-data', command: 'app' },
  { source: 'run-parts', kind: 'script', path: '/etc/cron.daily/cleanup', name: 'cleanup', period: 'daily', mode: '0755', executable: true },
]

describe('常量与规范化', () => {
  it('30 秒轮询与命令展示上限与后端一致', () => {
    expect(TIMERS_POLL_MS).toBe(30_000)
    expect(COMMAND_DISPLAY_LIMIT).toBe(400)
  })

  it('过滤 / 排序值只接受已知值', () => {
    expect(normalizeTimerFilter('scheduled')).toBe('scheduled')
    expect(normalizeTimerFilter('unscheduled')).toBe('unscheduled')
    expect(normalizeTimerFilter('bad')).toBe('all')
    expect(normalizeTimerSort('next')).toBe('next')
    expect(normalizeTimerSort('bad')).toBe('unit')
    expect(normalizeCronFilter('cron.d')).toBe('cron.d')
    expect(normalizeCronFilter('run-parts')).toBe('run-parts')
    expect(normalizeCronFilter('bad')).toBe('all')
    expect(normalizeCronSort('path')).toBe('path')
    expect(normalizeCronSort('schedule')).toBe('schedule')
    expect(normalizeCronSort('bad')).toBe('source')
  })
})

describe('systemd timer 格式化', () => {
  it('unit / activates / next / last / left / passed 缺失显示 —，不伪造时间', () => {
    expect(formatTimerUnit(TIMERS[0])).toBe('b.timer')
    expect(formatTimerActivates(TIMERS[0])).toBe('b.service')
    expect(formatTimerNext(TIMERS[0])).toBe('Wed 10:00')
    expect(formatTimerNext(TIMERS[1])).toBe('无计划')
    expect(formatTimerLast(TIMERS[1])).toBe('Tue 10:00')
    expect(formatTimerLast(TIMERS[0])).toBe('从未运行')
    expect(formatTimerLeft(TIMERS[0])).toBe('1h left')
    expect(formatTimerLeft(TIMERS[1])).toBe('—')
    expect(formatTimerPassed(TIMERS[2])).toBe('2h ago')
    expect(formatTimerUnit(null)).toBe('—')
    expect(formatTimerNext({})).toBe('—')
    expect(formatTimerLast({})).toBe('—')
  })

  it('有计划判定只认具体 next，n/a / 空都不是计划', () => {
    expect(timerIsScheduled(TIMERS[0])).toBe(true)
    expect(timerIsScheduled(TIMERS[1])).toBe(false)
    expect(timerIsScheduled({ next: '' })).toBe(false)
    expect(timerIsScheduled({ next: 'N/A' })).toBe(false)
    expect(matchesTimerFilter(TIMERS[0], 'scheduled')).toBe(true)
    expect(matchesTimerFilter(TIMERS[0], 'unscheduled')).toBe(false)
    expect(matchesTimerFilter(TIMERS[1], 'unscheduled')).toBe(true)
  })
})

describe('timer 搜索 / 过滤 / 排序', () => {
  it('搜索 unit / activates / 时间字段且大小写不敏感', () => {
    expect(searchTimers(TIMERS, 'B.TIMER').map((item) => item.unit)).toEqual(['b.timer'])
    expect(searchTimers(TIMERS, 'a.service').map((item) => item.unit)).toEqual(['a.timer'])
    expect(searchTimers(TIMERS, '1h left').map((item) => item.unit)).toEqual(['b.timer'])
    expect(searchTimers(TIMERS, '  ')).toHaveLength(3)
  })

  it('过滤返回新数组；排序按 unit 或「有计划优先」', () => {
    const scheduled = filterTimers(TIMERS, 'scheduled')
    expect(scheduled.map((item) => item.unit)).toEqual(['b.timer', 'c.timer'])
    expect(filterTimers(TIMERS, 'all')).not.toBe(TIMERS)
    expect(sortTimers(TIMERS, 'unit').map((item) => item.unit)).toEqual(['a.timer', 'b.timer', 'c.timer'])
    expect(sortTimers(TIMERS, 'next').map((item) => item.unit)).toEqual(['c.timer', 'b.timer', 'a.timer'])
    expect(compareTimers(TIMERS[0], TIMERS[1], 'unit')).toBe(1)
  })
})

describe('cron 格式化', () => {
  it('来源与周期有中文标签，未知值原样显示', () => {
    expect(cronSourceLabel('system')).toBe('系统 crontab')
    expect(cronSourceLabel('cron.d')).toBe('cron.d')
    expect(cronSourceLabel('user')).toBe('用户 crontab')
    expect(cronSourceLabel('run-parts')).toBe('run-parts')
    expect(cronSourceLabel('other')).toBe('other')
    expect(cronPeriodLabel('hourly')).toBe('每小时')
    expect(cronPeriodLabel('daily')).toBe('每天')
    expect(cronPeriodLabel('weekly')).toBe('每周')
    expect(cronPeriodLabel('monthly')).toBe('每月')
    expect(cronPeriodLabel(null)).toBe('—')
  })

  it('@daily / @reboot / 5 段式原样展示；用户 crontab 标明文件属主', () => {
    expect(formatCronSchedule(CRON[0])).toBe('@daily')
    expect(formatCronSchedule({ schedule: '@reboot' })).toBe('@reboot')
    expect(formatCronSchedule(CRON[1])).toBe('17 * * * *')
    expect(formatCronSchedule({})).toBe('—')
    expect(formatCronUser(CRON[0])).toBe('文件属主')
    expect(formatCronUser(CRON[1])).toBe('root')
    expect(formatCronUser(CRON[3])).toBe('—')
  })

  it('脚本条目显示名称 / period / mode / 可执行位，命令位置明确说明不读内容', () => {
    expect(cronIsScript(CRON[3])).toBe(true)
    expect(cronIsScript(CRON[1])).toBe(false)
    expect(formatCronName(CRON[3])).toBe('cleanup')
    expect(formatCronPeriod(CRON[3])).toBe('每天')
    expect(formatCronMode(CRON[3])).toBe('0755')
    expect(formatCronExecutable(CRON[3])).toBe('可执行')
    expect(formatCronExecutable({ executable: false })).toBe('不可执行')
    expect(formatCronExecutable({})).toBe('—')
    expect(formatCronCommand(CRON[3])).toBe('不读取脚本内容')
    expect(formatCronCommand(CRON[1])).toBe('run-parts /etc/cron.hourly')
  })
})

describe('cron 搜索 / 过滤 / 排序', () => {
  it('搜索路径 / 计划 / 用户 / 来源 / 命令', () => {
    expect(searchCron(CRON, 'crontabs').map((item) => item.path)).toEqual(['/var/spool/cron/crontabs/alice'])
    expect(searchCron(CRON, 'www-data').map((item) => item.source)).toEqual(['cron.d'])
    expect(searchCron(CRON, '@daily').map((item) => item.source)).toEqual(['user'])
    expect(searchCron(CRON, 'run-parts').map((item) => item.source)).toEqual(['system', 'run-parts'])
    expect(searchCron(CRON, '')).toHaveLength(4)
  })

  it('过滤按来源，排序按来源 / 路径 / 计划', () => {
    expect(matchesCronFilter(CRON[0], 'user')).toBe(true)
    expect(matchesCronFilter(CRON[0], 'system')).toBe(false)
    expect(filterCron(CRON, 'run-parts')).toHaveLength(1)
    expect(filterCron(CRON, 'all')).not.toBe(CRON)
    expect(sortCron(CRON, 'source').map((item) => item.source)).toEqual([
      'system',
      'cron.d',
      'user',
      'run-parts',
    ])
    expect(sortCron(CRON, 'path').map((item) => item.path)).toEqual([
      '/etc/cron.d/app',
      '/etc/cron.daily/cleanup',
      '/etc/crontab',
      '/var/spool/cron/crontabs/alice',
    ])
    expect(compareCron(CRON[0], CRON[1], 'source')).toBeGreaterThan(0)
  })
})

describe('计数与说明', () => {
  it('total 只统计数组；null 是未读取，不是 0 条的真实结果', () => {
    expect(totalTimers({ timers: TIMERS })).toBe(3)
    expect(totalTimers({ timers: null })).toBe(0)
    expect(totalTimers({})).toBe(0)
    expect(totalCron({ cron: CRON })).toBe(4)
    expect(totalCron({ cron: null })).toBe(0)
  })

  it('notes / skipped / truncated 安全取值', () => {
    expect(blockNote({ notes: { timers: 'systemctl 不可用', cron: ' /etc/crontab 缺失 ' } }, 'timers')).toBe('systemctl 不可用')
    expect(blockNote({ notes: { cron: ' /etc/crontab 缺失 ' } }, 'cron')).toBe('/etc/crontab 缺失')
    expect(blockNote({ notes: null }, 'timers')).toBe('')
    expect(blockNote({ notes: { cron: 1 as unknown as string } }, 'cron')).toBe('')
    expect(skippedTotal({ skipped: 3 })).toBe(3)
    expect(skippedTotal({ skipped: -1 })).toBe(0)
    expect(skippedTotal({})).toBe(0)
    expect(truncatedTotal({ truncated: 2 })).toBe(2)
    expect(truncatedTotal({ truncated: null })).toBe(0)
  })
})
