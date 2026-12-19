/* F-08b 定时纯函数：倒计时/下次执行、cron 校验与人类可读描述、敏感过滤、
 * 确认文案。 */

import { describe, expect, it } from 'vitest'
import {
  CRON_PRESETS,
  DB_DUMP_ENGINES,
  DEFAULT_CRON,
  SCHEDULABLE_JOB_IDS,
  SCHEDULE_SEMANTICS,
  cronDescription,
  dbDumpFileError,
  defaultDbDumpFile,
  deleteQuestion,
  fmtIn,
  isSchedulable,
  isSchedulableJobId,
  lastRunText,
  nextRunText,
  normalizeDbDumpEngine,
  normalizeTimersTab,
  parseCron,
  runQuestion,
  schedulableJobLabel,
  scheduleParamEntries,
  scheduleParamsText,
  scheduleSubmitParams,
  shortStamp,
  type ScheduleItem,
} from './schedules'

function schedule(overrides: Partial<ScheduleItem> = {}): ScheduleItem {
  return {
    id: 'sc_1',
    playbook_id: 'backup_dir',
    playbook_name: '目录备份',
    params: { dir: '/tmp/zaobot-smoke-fixture', dest: '/tmp/zaobot-smoke-sched', keep: '2' },
    cron: '*/30 * * * *',
    enabled: true,
    next_run_at: 1_795_092_840,
    next_run_in_secs: 90_000,
    last_run_at: 1_795_000_000,
    last_status: 'ok',
    created_by: 'admin',
    created_at: 1_794_000_000,
    ...overrides,
  }
}

describe('定时时间文案', () => {
  it('倒计时：天/小时/分钟，0 与负数「即将」，59 秒至少 1 分钟', () => {
    expect(fmtIn(90_000)).toBe('1 天 1 小时')
    expect(fmtIn(3_660)).toBe('1 小时 1 分')
    expect(fmtIn(125)).toBe('2 分钟')
    expect(fmtIn(59)).toBe('1 分钟')
    expect(fmtIn(0)).toBe('即将')
    expect(fmtIn(-3)).toBe('即将')
    expect(fmtIn('abc')).toBe('即将')
  })

  it('下次执行：停用固定「已暂停，不会触发」；启用时 MM-DD HH:MM:SS（本地）', () => {
    expect(nextRunText(schedule({ enabled: false, next_run_in_secs: 0 }))).toBe('已暂停，不会触发')
    const text = nextRunText(schedule({ enabled: true, next_run_in_secs: 90_000 }))
    expect(text.startsWith('下次 ')).toBe(true)
    expect(text.endsWith('（1 天 1 小时后）')).toBe(true)
    expect(shortStamp(1_795_092_840)).toMatch(/^\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    expect(shortStamp(Number.NaN)).toBe('—')
  })

  it('上次执行：无时间写「上次 —」', () => {
    expect(lastRunText(schedule({ last_run_at: null }))).toBe('上次 —')
    expect(lastRunText(schedule())).toMatch(/^上次 \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
  })

  it('参数摘要：空参数「无参数」，敏感键打码', () => {
    expect(scheduleParamsText(null)).toBe('无参数')
    expect(scheduleParamsText({ dir: '/tmp' })).toBe('dir=/tmp')
    expect(scheduleParamsText({ dir: '/tmp', token: 'secret' }, ['token'])).toBe('dir=/tmp token=<redacted>')
    expect(scheduleParamEntries({ token: 'secret' }, ['token'])).toEqual([['token', '<redacted>']])
  })
})

describe('cron 前端校验', () => {
  it('接受五个预置、别名与范围/步长/列表', () => {
    for (const preset of CRON_PRESETS) expect(parseCron(preset.cron).ok).toBe(true)
    expect(parseCron('@hourly').ok).toBe(true)
    expect(parseCron('@daily').ok).toBe(true)
    expect(parseCron('@weekly').ok).toBe(true)
    expect(parseCron('@monthly').ok).toBe(true)
    expect(parseCron('@yearly').ok).toBe(true)
    for (const expr of ['0 9 * * 1-5', '10-30/10 * * * *', '0 0 1,15 * *', '5/10 * * * *', '0 0 * * 7']) {
      expect(parseCron(expr).ok, expr).toBe(true)
    }
  })

  it('拒绝空、段数不对、范围越界、坏步长、倒序范围、非数字与空项', () => {
    const cases: Array<[string, RegExp]> = [
      ['', /不能为空/],
      ['* * *', /5 段/],
      ['* * * * * *', /5 段/],
      ['60 * * * *', /超出范围 0-59/],
      ['* 24 * * *', /超出范围 0-23/],
      ['* * 0 * *', /超出范围 1-31/],
      ['* * * 13 *', /超出范围 1-12/],
      ['* * * * 8', /超出范围 0-7/],
      ['*/0 * * * *', /步长不能为 0/],
      ['*/x * * * *', /步长不是数字/],
      ['10-5 * * * *', /范围颠倒了/],
      ['a * * * *', /不是数字/],
      ['1,,2 * * * *', /有空项/],
      ['* * 1-2-3 * *', /范围不是数字/],
    ]
    for (const [expr, pattern] of cases) {
      const result = parseCron(expr)
      expect(result.ok, expr).toBe(false)
      if (!result.ok) expect(result.error, expr).toMatch(pattern)
    }
  })

  it('拒绝日历上不存在的月日组合；2 月 29 日保留（闰年存在）', () => {
    const impossible = parseCron('0 0 31 2 *')
    expect(impossible.ok).toBe(false)
    if (!impossible.ok) expect(impossible.error).toMatch(/日历上不存在/)
    expect(parseCron('0 0 30 2 *').ok).toBe(false)
    expect(parseCron('0 0 31 4 *').ok).toBe(false)
    expect(parseCron('0 0 29 2 *').ok).toBe(true)
  })

  it('人类可读描述：五个预置、别名、每周与每月', () => {
    expect(cronDescription('*/30 * * * *')).toBe('每 30 分钟')
    expect(cronDescription('0 * * * *')).toBe('每小时整点')
    expect(cronDescription('30 3 * * *')).toBe('每天 03:30')
    expect(cronDescription('0 4 * * 0')).toBe('每周日 04:00')
    expect(cronDescription('0 5 1 * *')).toBe('每月 1 号 05:00')
    expect(cronDescription('0 9 * * 1')).toBe('每周一 09:00')
    expect(cronDescription('@daily')).toBe('每天 00:00')
    expect(cronDescription('@hourly')).toBe('每小时整点')
    expect(cronDescription('0 0 1 * 1')).toBe('每月 1 号或每周一 00:00')
    expect(cronDescription('0 0 1 3 *')).toBe('每年 3 月 1 日 00:00')
    expect(cronDescription('0 0 1,15 * *')).toBe('每月 1、15 号 00:00')
  })

  it('复杂表达式给逐段描述；非法表达式 null', () => {
    expect(cronDescription('5 1 2 3 4')).toMatch(/^复杂表达式：分 5 · 时 1 · 日 2 · 月 3 · 周 4$/)
    expect(cronDescription('bad cron')).toBeNull()
  })

  it('默认 cron 合法且描述是每天 03:00', () => {
    expect(parseCron(DEFAULT_CRON).ok).toBe(true)
    expect(cronDescription(DEFAULT_CRON)).toBe('每天 03:00')
  })
})

describe('固定文案', () => {
  it('立即执行/删除确认文案与 v1 一致', () => {
    expect(runQuestion(schedule()).title).toBe('立即执行一次「目录备份」？这不会改变原有的定时节奏。')
    const deletion = deleteQuestion(schedule())
    expect(deletion.title).toBe('删除定时任务「目录备份」？')
    expect(deletion.body).toContain('历史会保留')
    expect(deletion.tone).toBe('danger')
  })

  it('三条排程语义是固定文案', () => {
    expect(SCHEDULE_SEMANTICS.map((item) => item.title)).toEqual(['重叠跳过', '失败不重试', '迟到不补跑'])
    expect(SCHEDULE_SEMANTICS[1].body).toBe('执行失败不自动重试，下个周期照常。')
    expect(SCHEDULE_SEMANTICS[2].body).toContain('超过 10 分钟')
  })
})

describe('ADR-042 可调度范围与 db_dump 文件名', () => {
  it('allowlist 只有站点备份与数据库导出', () => {
    expect([...SCHEDULABLE_JOB_IDS]).toEqual(['site_backup', 'db_dump'])
    expect(isSchedulableJobId('site_backup')).toBe(true)
    expect(isSchedulableJobId('db_dump')).toBe(true)
    expect(isSchedulableJobId('firewall_allow')).toBe(false)
    expect(isSchedulableJobId(null)).toBe(false)
    expect(schedulableJobLabel('site_backup')).toBe('站点备份')
    expect(schedulableJobLabel('db_dump')).toBe('数据库导出')
    expect(schedulableJobLabel('backup_dir')).toBe('backup_dir')
  })

  it('只有 allowlist 内的任务可调度', () => {
    expect(isSchedulable(schedule({ playbook_id: 'site_backup' }))).toBe(true)
    expect(isSchedulable(schedule({ playbook_id: 'db_dump' }))).toBe(true)
    expect(isSchedulable(schedule({ playbook_id: 'backup_dir' }))).toBe(false)
    expect(isSchedulable(null)).toBe(false)
    expect(isSchedulable(undefined)).toBe(false)
  })

  it('默认导出文件名按引擎区分 .sql / .dump，未知引擎回退 MySQL', () => {
    expect(defaultDbDumpFile('mysql')).toBe('{database}-{timestamp}.sql')
    expect(defaultDbDumpFile('postgres')).toBe('{database}-{timestamp}.dump')
    expect(defaultDbDumpFile('POSTGRES')).toBe('{database}-{timestamp}.dump')
    expect(defaultDbDumpFile('sqlite')).toBe('{database}-{timestamp}.sql')
    expect(normalizeDbDumpEngine('postgres')).toBe('postgres')
    expect(normalizeDbDumpEngine('mysql')).toBe('mysql')
    expect(DB_DUMP_ENGINES.map((item) => item.id)).toEqual(['mysql', 'postgres'])
  })

  it('db_dump 文件名：必须含 {timestamp}、basename、不是 . / ..、长度上限', () => {
    expect(dbDumpFileError('mydb-{timestamp}.sql')).toBeNull()
    expect(dbDumpFileError('{database}-{timestamp}.dump')).toBeNull()
    expect(dbDumpFileError('  mydb-{timestamp}.sql  ')).toBeNull()
    expect(dbDumpFileError('')).toMatch(/不能为空/)
    expect(dbDumpFileError('   ')).toMatch(/不能为空/)
    expect(dbDumpFileError('mydb.sql')).toMatch(/\{timestamp\}/)
    expect(dbDumpFileError('dir/mydb-{timestamp}.sql')).toMatch(/basename/)
    expect(dbDumpFileError('dir\\mydb-{timestamp}.sql')).toMatch(/basename/)
    expect(dbDumpFileError('.')).toMatch(/不能是 \. 或 \.\./)
    expect(dbDumpFileError('..')).toMatch(/不能是 \. 或 \.\./)
    expect(dbDumpFileError('a'.repeat(245) + '-{timestamp}.sql')).toMatch(/255/)
    expect(dbDumpFileError('a'.repeat(239) + '-{timestamp}.sql')).toBeNull()
  })

  it('计划参数提交统一为 Record<string,string>，空值不发送', () => {
    expect(scheduleSubmitParams(null)).toEqual({})
    expect(scheduleSubmitParams({ domain: 'a.com', keep: 2, enabled: true, empty: null })).toEqual({
      domain: 'a.com',
      keep: '2',
      enabled: 'true',
    })
  })

  it('页签默认计划任务，只有 system 落到系统定时器', () => {
    expect(normalizeTimersTab(null)).toBe('plans')
    expect(normalizeTimersTab('')).toBe('plans')
    expect(normalizeTimersTab('plans')).toBe('plans')
    expect(normalizeTimersTab('system')).toBe('system')
    expect(normalizeTimersTab('nope')).toBe('plans')
  })
})