import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { actionInfo as actionInfoFromOverview, ACTION_META } from './overview'
import { ACTION_META as SHARED_ACTIONS, actionInfo } from './audit-labels'
import {
  AUDIT_EMPTY_TEXT,
  AUDIT_PAGE_SIZE,
  AUDIT_TRUNCATED_TEXT,
  auditExportFilename,
  auditExportUrl,
  auditFooterText,
  auditListQuery,
  auditPageCount,
  auditRangeBounds,
  auditRetentionText,
  dateEndSecs,
  dateStartSecs,
  downloadAuditCsv,
  normalizeAuditRange,
} from './audit'

describe('审计纯函数', () => {
  it('时间范围只认五个值，非法值回 24 小时', () => {
    expect(normalizeAuditRange('1h')).toBe('1h')
    expect(normalizeAuditRange('custom')).toBe('custom')
    expect(normalizeAuditRange('nope')).toBe('24h')
    expect(normalizeAuditRange(null)).toBe('24h')
  })

  it('日期输入按本地当天 00:00:00 与 23:59:59 换算成秒', () => {
    expect(dateStartSecs('2026-01-01')).toBe(
      Math.floor(new Date(2026, 0, 1, 0, 0, 0, 0).getTime() / 1000),
    )
    expect(dateEndSecs('2026-01-31')).toBe(
      Math.floor(new Date(2026, 1, 1, 0, 0, 0, 0).getTime() / 1000) - 1,
    )
  })

  it('非法日期或滚动的日期（2026-02-31）返回 undefined', () => {
    expect(dateStartSecs('')).toBeUndefined()
    expect(dateStartSecs('2026/01/01')).toBeUndefined()
    expect(dateStartSecs('2026-02-31')).toBeUndefined()
    expect(dateEndSecs('not-a-date')).toBeUndefined()
  })

  it('预设范围只给 since，自定义两端都可空', () => {
    const now = 1_800_000_000
    expect(auditRangeBounds('1h', now)).toEqual({ since: now - 3600 })
    expect(auditRangeBounds('24h', now)).toEqual({ since: now - 86_400 })
    expect(auditRangeBounds('7d', now)).toEqual({ since: now - 7 * 86_400 })
    expect(auditRangeBounds('30d', now)).toEqual({ since: now - 30 * 86_400 })
    expect(auditRangeBounds('custom', now, '2026-01-01', '2026-01-31')).toEqual({
      since: dateStartSecs('2026-01-01'),
      until: dateEndSecs('2026-01-31'),
    })
    expect(auditRangeBounds('custom', now, '', '')).toEqual({
      since: undefined,
      until: undefined,
    })
  })

  it('查询参数省略空过滤，保留数值时间', () => {
    expect(auditListQuery({ limit: 100, offset: 200 })).toEqual({ limit: 100, offset: 200 })
    const query = auditListQuery({
      limit: 50,
      offset: 0,
      action: 'login_failed',
      username: 'ali',
      since: 100,
      until: 200,
    })
    expect(query).toEqual({
      limit: 50,
      offset: 0,
      action: 'login_failed',
      username: 'ali',
      since: 100,
      until: 200,
    })
    // since/until 为 0 是合法时间（1970），不能被当成空值丢掉。
    expect(auditListQuery({ since: 0, until: 0 })).toMatchObject({ since: 0, until: 0 })
  })

  it('页数至少 1，页脚夹住越界页码', () => {
    expect(AUDIT_PAGE_SIZE).toBe(100)
    expect(auditPageCount(0)).toBe(1)
    expect(auditPageCount(1)).toBe(1)
    expect(auditPageCount(100)).toBe(1)
    expect(auditPageCount(101)).toBe(2)
    expect(auditPageCount(250)).toBe(3)
    expect(auditFooterText(1, 250)).toBe('第 1 页 · 共 250 条')
    expect(auditFooterText(99, 250)).toBe('第 3 页 · 共 250 条')
    expect(auditFooterText(0, 0)).toBe('第 1 页 · 共 0 条')
  })

  it('保留期优先用设置值，值缺失时用 default，非法值不显示', () => {
    const item = { key: 'audit.retention_days', value: '365', default: '180' }
    expect(auditRetentionText([item])).toBe('审计日志保留 365 天，更早的记录会被自动删除')
    expect(auditRetentionText([{ ...item, value: '' }])).toBe(
      '审计日志保留 180 天，更早的记录会被自动删除',
    )
    expect(auditRetentionText([{ ...item, value: 'abc' }])).toBeNull()
    expect(auditRetentionText([{ ...item, value: '0' }])).toBeNull()
    expect(auditRetentionText([])).toBeNull()
    expect(auditRetentionText(undefined)).toBeNull()
  })

  it('导出 URL 带 since/until，不传就不带查询串', () => {
    expect(auditExportUrl()).toBe('/api/audit/export')
    expect(auditExportUrl(100)).toBe('/api/audit/export?since=100')
    expect(auditExportUrl(100, 200)).toBe('/api/audit/export?since=100&until=200')
    expect(auditExportUrl(0, 0)).toBe('/api/audit/export?since=0&until=0')
  })

  it('附件名从 Content-Disposition 解析，取不到时回退', () => {
    expect(auditExportFilename('attachment; filename=audit-2026-11-23.csv')).toBe(
      'audit-2026-11-23.csv',
    )
    expect(auditExportFilename('attachment; filename="audit.csv"')).toBe('audit.csv')
    expect(auditExportFilename(null)).toBe('audit.csv')
    expect(auditExportFilename('inline')).toBe('audit.csv')
  })

  it('动作表与概览共用同一份；未知动作原样且 neutral', () => {
    expect(ACTION_META).toBe(SHARED_ACTIONS)
    expect(actionInfoFromOverview('login')).toEqual({ label: '登录', tone: 'ok' })
    expect(actionInfo('login_failed')).toEqual({ label: '登录失败', tone: 'bad' })
    expect(actionInfo('brand_new_action')).toEqual({
      label: 'brand_new_action',
      tone: 'neutral',
    })
  })

  it('空结果与截断文案是页面约定的原文', () => {
    expect(AUDIT_EMPTY_TEXT).toBe('没有符合条件的记录')
    expect(AUDIT_TRUNCATED_TEXT).toContain('已截断')
    expect(AUDIT_TRUNCATED_TEXT).toContain('10 万')
  })
})

describe('CSV 下载', () => {
  const originalCreate = URL.createObjectURL
  const originalRevoke = URL.revokeObjectURL
  const createObjectURL = vi.fn(() => 'blob:audit')
  const revokeObjectURL = vi.fn()
  let clickSpy: ReturnType<typeof vi.spyOn>

  beforeEach(() => {
    Object.defineProperty(URL, 'createObjectURL', {
      configurable: true,
      writable: true,
      value: createObjectURL,
    })
    Object.defineProperty(URL, 'revokeObjectURL', {
      configurable: true,
      writable: true,
      value: revokeObjectURL,
    })
    createObjectURL.mockClear()
    revokeObjectURL.mockClear()
    clickSpy = vi
      .spyOn(HTMLAnchorElement.prototype, 'click')
      .mockImplementation(() => undefined)
  })

  afterEach(() => {
    clickSpy.mockRestore()
    Object.defineProperty(URL, 'createObjectURL', {
      configurable: true,
      writable: true,
      value: originalCreate,
    })
    Object.defineProperty(URL, 'revokeObjectURL', {
      configurable: true,
      writable: true,
      value: originalRevoke,
    })
  })

  function response(truncated: boolean, ok = true, status = 200): Response {
    return {
      ok,
      status,
      headers: new Headers({
        'content-disposition': 'attachment; filename=audit-2026-11-23.csv',
        ...(truncated ? { 'x-truncated': 'true' } : {}),
      }),
      blob: async () => new Blob(['ts,time'], { type: 'text/csv' }),
    } as unknown as Response
  }

  it('用 fetch 下载并读取 X-Truncated 与附件名', async () => {
    const fetchImpl = vi.fn(async () => response(true))
    const result = await downloadAuditCsv(100, 200, fetchImpl as unknown as typeof fetch)
    expect(fetchImpl).toHaveBeenCalledWith('/api/audit/export?since=100&until=200', {
      credentials: 'same-origin',
    })
    expect(result).toEqual({
      truncated: true,
      filename: 'audit-2026-11-23.csv',
    })
    expect(createObjectURL).toHaveBeenCalledTimes(1)
    expect(clickSpy).toHaveBeenCalledTimes(1)
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:audit')
  })

  it('没有截断头时 truncated=false；HTTP 失败抛错', async () => {
    const ok = vi.fn(async () => response(false))
    await expect(
      downloadAuditCsv(undefined, undefined, ok as unknown as typeof fetch),
    ).resolves.toEqual({ truncated: false, filename: 'audit-2026-11-23.csv' })

    const failed = vi.fn(async () => response(false, false, 500))
    await expect(
      downloadAuditCsv(undefined, undefined, failed as unknown as typeof fetch),
    ).rejects.toThrow('导出失败（HTTP 500）')
  })
})
