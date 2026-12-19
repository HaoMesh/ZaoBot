/* F-08a 数据层：分组、筛选、参数校验、敏感值打码、待批准与报告纯函数。 */

import { describe, expect, it } from 'vitest'
import { ApiError } from '@/lib/api'
import {
  approveQuestion,
  choiceOptions,
  draftStatusMeta,
  draftTitle,
  durationText,
  fieldErrorFromApiError,
  filterPlaybooks,
  flattenPlan,
  fmtTtl,
  groupByCategory,
  initialValues,
  isExpired,
  isSensitiveParam,
  kindOf,
  lastRunText,
  maskParamEntries,
  maskReport,
  maskText,
  paramNames,
  paramsText,
  rejectQuestion,
  reportCounts,
  reportDurationMs,
  reportText,
  secretError,
  secretValuesOf,
  sensitiveNames,
  sensitiveParams,
  ttlText,
  unwrapPlaybookDetail,
  validateValues,
  type PlaybookListItem,
} from './automation'
import type { RunRecord } from './runs'

const BOOKS: PlaybookListItem[] = [
  { id: 'backup_dir', name: '目录备份', description: '把目录打成 tar.gz', category: '备份', builtin: true, step_count: 5, params: [{ name: 'dir', kind: 'path', required: true }] },
  { id: 'service_restart', name: '重启服务', description: '记录状态 → 重启', category: '服务', builtin: true, step_count: 4 },
  { id: 'custom_clean', name: '清理临时文件', description: '清理 /tmp 旧文件', category: '备份', builtin: false, step_count: 1, params: [] },
  { id: 'mystery', name: '无分类', category: '', builtin: false, step_count: 0 },
]

describe('剧本库', () => {
  it('按首次出现顺序分组，无分类归到未分类', () => {
    const groups = groupByCategory(BOOKS)
    expect(groups.map((group) => group.category)).toEqual(['备份', '服务', '未分类'])
    expect(groups[0].items.map((item) => item.id)).toEqual(['backup_dir', 'custom_clean'])
    expect(groupByCategory([{ id: 'x', name: 'x', category: '' }])[0].category).toBe('未分类')
    expect(groupByCategory(null)).toEqual([])
  })

  it('参数名列表没有参数时写「无参数」', () => {
    expect(paramNames(BOOKS[0])).toBe('dir')
    expect(paramNames(BOOKS[2])).toBe('无参数')
    expect(paramNames(null)).toBe('无参数')
  })

  it('搜索命中名字 / id / 说明 / 分类；来源筛选区分内置与自定义', () => {
    expect(filterPlaybooks(BOOKS, { search: 'tar.gz' }).map((item) => item.id)).toEqual(['backup_dir'])
    expect(filterPlaybooks(BOOKS, { search: 'SERVICE'.toLowerCase() }).map((item) => item.id)).toEqual(['service_restart'])
    expect(filterPlaybooks(BOOKS, { search: '备份' }).map((item) => item.id)).toEqual(['backup_dir', 'custom_clean'])
    expect(filterPlaybooks(BOOKS, { origin: 'builtin' }).map((item) => item.id)).toEqual(['backup_dir', 'service_restart'])
    expect(filterPlaybooks(BOOKS, { origin: 'custom' }).map((item) => item.id)).toEqual(['custom_clean', 'mystery'])
    expect(filterPlaybooks(BOOKS, { search: '不存在' })).toEqual([])
  })

  it('上次结果区分预演与真跑', () => {
    expect(lastRunText({ dry_run: true, status: 'dry_run' })).toBe('预演：预演')
    expect(lastRunText({ dry_run: false, status: 'ok' })).toBe('上次：成功')
    expect(lastRunText({ status: 'failed' })).toBe('上次：失败')
    expect(lastRunText(null)).toBe('—')
  })

  it('详情响应两种形状都能拆开，builtin 默认 true', () => {
    const wrapped = unwrapPlaybookDetail({ playbook: BOOKS[0], builtin: false })
    expect(wrapped.playbook?.id).toBe('backup_dir')
    expect(wrapped.builtin).toBe(false)
    const plain = unwrapPlaybookDetail({ id: 'x', name: 'X', steps: [] })
    expect(plain.playbook?.id).toBe('x')
    expect(plain.builtin).toBe(true)
    expect(unwrapPlaybookDetail(null).playbook).toBeNull()
  })
})

describe('参数表单', () => {
  it('初值：preset → default → 空；bool 归一；敏感参数永远空', () => {
    const params = [
      { name: 'dir', kind: 'path', default: '/var/www' },
      { name: 'keep', kind: 'int', default: 7 },
      { name: 'flag', kind: 'bool', default: 'true' },
      { name: 'token', kind: 'string', default: 'builtin-secret', sensitive: true },
      { name: 'withPreset', kind: 'string', default: 'd' },
    ]
    expect(initialValues(params, { dir: '/srv', withPreset: 'p', token: 'history' })).toEqual({
      dir: '/srv',
      keep: '7',
      flag: 'true',
      token: '',
      withPreset: 'p',
    })
    // 敏感参数的 default 与 preset 都不回显。
    expect(initialValues(params, {}).token).toBe('')
  })

  it('校验：必填、整数、绝对路径、域名、单元名、选项', () => {
    const params = [
      { name: 'dir', kind: 'path', required: true },
      { name: 'keep', kind: 'int' },
      { name: 'domain', kind: 'domain' },
      { name: 'unit', kind: 'unit' },
      { name: 'mode', kind: 'choice', options: ['fast', 'safe'] },
    ]
    expect(validateValues(params, {})).toEqual({ dir: '必填' })
    const errors = validateValues(params, {
      dir: 'relative/path',
      keep: '7.5',
      domain: 'Bad_Domain',
      unit: '-nginx',
      mode: 'turbo',
    })
    expect(errors.dir).toContain('绝对路径')
    expect(errors.keep).toBe('必须是整数')
    expect(errors.domain).toContain('域名')
    expect(errors.unit).toContain('不能以 - 开头')
    expect(errors.mode).toContain('fast / safe')
    expect(validateValues(params, { dir: '/tmp', keep: '3', domain: 'example.com', unit: 'nginx.service', mode: 'safe' })).toEqual({})
  })

  it('单元名与域名规则与后端一致（长度/字符集/连续点）', () => {
    const params = [
      { name: 'unit', kind: 'unit' },
      { name: 'domain', kind: 'domain' },
    ]
    expect(validateValues(params, { unit: 'nginx@blue.service', domain: 'a.b-c.example' })).toEqual({})
    expect(validateValues(params, { unit: 'nginx service', domain: 'a..b' }).unit).toContain('非法字符')
    expect(validateValues(params, { unit: 'x', domain: 'a..b' }).domain).toContain('连续的点')
    expect(validateValues(params, { unit: '-'.repeat(1), domain: 'x' }).unit).toContain('不能以 - 开头')
  })

  it('choice 没有候选时按普通文本处理', () => {
    const param = { name: 'mode', kind: 'choice' }
    expect(choiceOptions(param)).toEqual([])
    expect(validateValues([param], { mode: '任意' })).toEqual({})
    expect(choiceOptions({ name: 'm', kind: 'choice', values: ['a', 'b'] })).toEqual(['a', 'b'])
  })

  it('后端 400 的「参数 `x`」错误落到对应字段；无法识别则只留通用错误', () => {
    const params = [{ name: 'dir' }]
    const parsed = fieldErrorFromApiError(
      new ApiError({ kind: 'http', status: 400, message: '参数 `dir`：路径必须是绝对路径', hint: '检查输入' }),
      params,
    )
    expect(parsed.field).toBe('dir')
    expect(parsed.message).toContain('参数 `dir`')
    expect(parsed.message).toContain('检查输入')
    expect(fieldErrorFromApiError(new ApiError({ kind: 'http', status: 400, message: '未知失败' }), params)).toEqual({
      field: null,
      message: '未知失败',
    })
  })

  it('敏感参数清单与值只按 sensitive 声明取', () => {
    const params = [
      { name: 'token', sensitive: true },
      { name: 'params', sensitive: true },
      { name: 'dir' },
    ]
    expect(sensitiveNames(params)).toEqual(['token', 'params'])
    expect(secretValuesOf({ token: 's1', params: '{"P":"pw","PORT":"6379"}', dir: '/tmp' }, sensitiveNames(params))).toEqual([
      's1',
      '{"P":"pw","PORT":"6379"}',
      'pw',
      '6379',
    ])
    expect(secretValuesOf({ token: '', dir: '/tmp' }, ['token'])).toEqual([])
  })

  it('kind:secret 隐式敏感：即使 API 的 sensitive 是 false 也不回显', () => {
    const secret = { name: 'password', label: '初始口令', kind: 'secret', default: 'builtin-sentinel' }
    const plain = { name: 'dir', default: '/tmp' }
    expect(kindOf(secret)).toBe('secret')
    expect(isSensitiveParam(secret)).toBe(true)
    expect(isSensitiveParam({ name: 'token', sensitive: true })).toBe(true)
    expect(isSensitiveParam(plain)).toBe(false)
    expect(sensitiveParams([secret, plain]).map((param) => param.name)).toEqual(['password'])
    expect(sensitiveNames([secret, plain])).toEqual(['password'])
    /* 初值一律空：default 也不回显。 */
    expect(initialValues([secret, plain])).toEqual({ password: '', dir: '/tmp' })
    expect(initialValues([secret], { password: 'preset-sentinel' })).toEqual({ password: '' })
    expect(paramsText({ password: 'builtin-sentinel', dir: '/tmp' }, sensitiveNames([secret]))).toBe(
      'password=<redacted> dir=/tmp',
    )
  })

  it('secret 口令规则与后端一致（8-64、限定字符集）；普通 sensitive 不受影响', () => {
    expect(secretError('Abc123!@')).toBeNull()
    expect(secretError('short')).toContain('8 到 64')
    expect(secretError('a'.repeat(65))).toContain('8 到 64')
    expect(secretError("has'quote")).toContain('只能包含')
    expect(validateValues([{ name: 'password', kind: 'secret', required: true }], { password: 'Abc123!@' })).toEqual({})
    expect(validateValues([{ name: 'password', kind: 'secret' }], { password: 'x' }).password).toContain('8 到 64')
    expect(validateValues([{ name: 'password', kind: 'secret', required: true }], { password: '' }).password).toBe('必填')
    expect(validateValues([{ name: 'token', sensitive: true }], { token: '任意值' })).toEqual({})
  })

  it('参数摘要与文本清洗都不回显敏感值', () => {
    const params = { dir: '/tmp', token: 'sentinel-123', params: '{"P":"pw"}' }
    const sensitive = ['token', 'params']
    expect(maskParamEntries(params, sensitive)).toEqual([
      ['dir', '/tmp'],
      ['token', '<redacted>'],
      ['params', '<redacted>'],
    ])
    expect(paramsText(params, sensitive)).toBe('dir=/tmp token=<redacted> params=<redacted>')
    expect(maskText('token=sentinel-123 and {"P":"pw"}', ['sentinel-123', '{"P":"pw"}'])).toBe(
      'token=<redacted> and <redacted>',
    )
    const report = [{ text: 'leak sentinel-123', plan: ['echo sentinel-123'] }]
    expect(maskReport(report, ['sentinel-123'])).toEqual([
      { text: 'leak <redacted>', plan: ['echo <redacted>'] },
    ])
  })
})

describe('待批准', () => {
  const draft = {
    id: 'dr_1',
    playbook_id: 'backup_dir',
    playbook_name: '目录备份',
    title: '备份 /tmp',
    reason: '磁盘告警',
    params: { dir: '/tmp', keep: '2' },
    expires_in_secs: 125,
    status: 'draft',
    created_by: 'admin',
    danger: false,
  }

  it('倒计时与过期判断', () => {
    expect(fmtTtl(125)).toBe('2 分钟')
    expect(fmtTtl(59)).toBe('59 秒')
    expect(fmtTtl(0)).toBe('已过期')
    expect(ttlText(125)).toBe('剩余 2 分钟')
    expect(ttlText(0)).toBe('已过期')
    expect(isExpired({ id: 'dr_x', expires_in_secs: 0 })).toBe(true)
    expect(isExpired({ id: 'dr_x', expires_in_secs: -1 })).toBe(true)
    expect(isExpired({ id: 'dr_x' })).toBe(false)
  })

  it('标题回退与状态灯；过期优先于 draft', () => {
    expect(draftTitle({ id: 'dr_x', title: '' , playbook_name: '目录备份' })).toBe('目录备份')
    expect(draftTitle(null)).toBe('待批准提案')
    expect(draftStatusMeta(draft)).toEqual({ label: '待批准', tone: 'pending', actionable: true })
    expect(draftStatusMeta({ ...draft, expires_in_secs: 0 })).toEqual({ label: '已过期', tone: 'warn', actionable: false })
    expect(draftStatusMeta({ ...draft, status: 'approved' })).toEqual({ label: '已批准', tone: 'ok', actionable: false })
    expect(draftStatusMeta({ ...draft, status: 'rejected' }).tone).toBe('off')
    expect(draftStatusMeta({ ...draft, status: 'expired' }).label).toBe('已过期')
  })

  it('批准确认文案：普通带参数，谨慎带 danger', () => {
    const normal = approveQuestion(draft)
    expect(normal.title).toContain('dir=/tmp')
    expect(normal.title).toContain('继续？')
    expect(normal.tone).toBeUndefined()
    const danger = approveQuestion({ ...draft, danger: true })
    expect(danger.title).toContain('谨慎剧本')
    expect(danger.tone).toBe('danger')
    const masked = approveQuestion(
      { ...draft, params: { dir: '/tmp', token: 's' } },
      ['token'],
    )
    expect(masked.title).toContain('token=<redacted>')
    expect(masked.title).not.toContain('token=s')
    const reauth = approveQuestion({ ...draft, requires_reauth: true })
    expect(reauth.title).toContain('需要输入当前密码')
    const reauthDanger = approveQuestion({ ...draft, danger: true, requires_reauth: true })
    expect(reauthDanger.title).toContain('谨慎剧本')
    expect(reauthDanger.body).toContain('需要输入当前密码')
    expect(rejectQuestion(draft).title).toBe('拒绝「备份 /tmp」？')
  })
})

describe('执行报告', () => {
  const run: RunRecord = {
    id: 'r_1',
    playbook_id: 'backup_dir',
    playbook_name: '目录备份',
    status: 'failed',
    dry_run: false,
    started_at: 100,
    finished_at: 103,
    trigger: 'manual',
    username: 'admin',
    params: { dir: '/tmp', token: '<redacted>' },
    report: [
      { id: 'a', name: '检查目录', status: 'ok', duration_ms: 10, text: '目录存在' },
      { id: 'b', name: '打包', status: 'failed', duration_ms: 20, error: '磁盘已满', plan: ['tar -czf x'] },
      { id: 'c', name: '清理', status: 'skipped', duration_ms: 0, text: '前一步失败' },
      { id: 'undo_b', name: '回滚打包', status: 'rolled_back', duration_ms: 5, text: '已撤销' },
    ],
  }

  it('耗时优先时间差，其次步骤 duration_ms 之和', () => {
    expect(reportDurationMs(run)).toBe(3000)
    expect(reportDurationMs({ ...run, finished_at: null })).toBe(35)
    expect(durationText(120)).toBe('120 ms')
    expect(durationText(1200)).toBe('1.2 秒')
    expect(durationText(65000)).toBe('1 分 05 秒')
    expect(durationText(0)).toBe('0 ms')
  })

  it('统计成功/失败/跳过/回滚', () => {
    expect(reportCounts(run)).toEqual({ total: 4, ok: 1, failed: 1, skipped: 1, rollbacks: 1 })
    expect(reportCounts(null)).toEqual({ total: 0, ok: 0, failed: 0, skipped: 0, rollbacks: 0 })
  })

  it('复制文本：真实/预演两套措辞，失败与回滚都在，参数已脱敏', () => {
    const text = reportText(run)
    expect(text).toContain('执行结果：目录备份')
    expect(text).toContain('状态：失败')
    expect(text).toContain('用时：3.0 秒')
    expect(text).toContain('打包 [失败]')
    expect(text).toContain('错误：磁盘已满')
    expect(text).toContain('计划：tar -czf x')
    expect(text).toContain('清理 [已跳过]')
    expect(text).toContain('回滚 回滚打包 [已回滚]')
    expect(text).toContain('token=<redacted>')
    const dryText = reportText({ ...run, dry_run: true, status: 'dry_run' })
    expect(dryText).toContain('预演结果：目录备份')
    expect(dryText).toContain('（未改动系统）')
    expect(reportText(null)).toBe('没有执行记录。')
  })

  it('预演计划只取每步的 plan', () => {
    expect(flattenPlan(run.report)).toEqual(['tar -czf x'])
    expect(flattenPlan({ plan: ['x'] })).toEqual([])
    expect(flattenPlan([{ text: '不算' }, { plan: ['算'] }])).toEqual(['算'])
    expect(flattenPlan(null)).toEqual([])
  })
})