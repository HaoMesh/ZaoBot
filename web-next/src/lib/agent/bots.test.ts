import { describe, expect, it, vi } from 'vitest'
import { ApiError, createApi } from '@/lib/api'
import {
  createBotApi,
  normalizeRoutineDeliveryStatus,
  normalizeRoutineNotification,
  routineBlockedLabel,
  routineDeliveryLabel,
  routineErrorText,
  routineIsActive,
  routineNotificationPath,
  routineNotificationQueryKey,
  routineNotificationTestPath,
  routineNotificationTestText,
  routineNotificationUrlError,
  routineSafetyText,
  routineStatusLabel,
  routineTaskLabel,
  safeBotError,
  safeDeliveryError,
  safeRoutineError,
  safeRoutineNotificationError,
} from './bots'
import { bot_default_1, memory_a, routine_inspect } from '@/test/bot-fixtures'

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })
}

describe('Bot HTTP client', () => {
  it('uses contract paths for list/memory/routine', async () => {
    const fetchImpl = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(json({ items: [bot_default_1] }))
      .mockResolvedValueOnce(json({ item: memory_a }, 201))
      .mockResolvedValueOnce(json({ item: memory_a }))
      .mockResolvedValueOnce(json({ ok: true }))
      .mockResolvedValueOnce(json({ items: [] }))
    const api = createBotApi(createApi({ fetchImpl, sleep: async () => {} }))
    await api.list()
    await api.createMemory(bot_default_1.id, { title: 't', content: 'c', source_session_id: null })
    await api.updateMemory(bot_default_1.id, memory_a.id, { title: 'next' })
    await api.deleteMemory(bot_default_1.id, memory_a.id)
    await api.routines(bot_default_1.id)
    expect(fetchImpl.mock.calls.map(([url]) => url)).toEqual([
      '/api/bots',
      '/api/bots/bot_default_1/memories',
      '/api/bots/bot_default_1/memories/mem_a',
      '/api/bots/bot_default_1/memories/mem_a',
      '/api/bots/bot_default_1/routines',
    ])
    const patch = fetchImpl.mock.calls[2][1]!
    expect(patch.method).toBe('PATCH')
    expect(JSON.parse(String(patch.body))).toEqual({ title: 'next' })
    expect(fetchImpl.mock.calls[3][1]!.method).toBe('DELETE')
    expect(fetchImpl.mock.calls[1][1]!.credentials).toBe('same-origin')
  })

  it('preserves stable ApiError.code for protected/has-sessions/mismatch', async () => {
    for (const [status, code] of [[409, 'default_bot_protected'], [409, 'bot_has_sessions'], [404, 'bot_mismatch']] as const) {
      const fetchImpl = vi.fn<typeof fetch>().mockResolvedValue(json({ error: 'original', code }, status))
      const api = createBotApi(createApi({ fetchImpl, sleep: async () => {} }))
      await expect(api.update('bot_x', { name: 'x' })).rejects.toMatchObject({ status, code })
    }
  })

  it('never echoes rejected memory input or secrets in safe errors', () => {
    const secret = 'sk-do-not-echo-123'
    const error = new ApiError({ kind: 'http', status: 400, code: 'invalid_memory', message: 'invalid: ' + secret })
    expect(safeBotError(error)).toContain('疑似密钥')
    expect(safeBotError(error)).not.toContain(secret)
    expect(safeBotError(new ApiError({ kind: 'http', status: 409, code: 'bot_has_sessions', message: 'raw' }))).toBe('该 Bot 仍有会话、运行或提案引用，请先处理这些记录后再删除。')
    expect(safeBotError(new ApiError({ kind: 'http', status: 409, code: 'bot_chat_active', message: 'raw' }))).toContain('进行中的对话')
    expect(safeBotError(new ApiError({ kind: 'http', status: 409, code: 'provider_in_use', message: 'raw' }))).toContain('仍被 Bot 使用')
  })
})

describe('Bot routine HTTP client (ZAO-02)', () => {
  it('uses routine detail/runs/manual paths and cursor query', async () => {
    const fetchImpl = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(json({ item: routine_inspect }))
      .mockResolvedValueOnce(json({ items: [], next_cursor: 'next_1' }))
      .mockResolvedValueOnce(json({ items: [], next_cursor: null }))
      .mockResolvedValueOnce(json({ item: { id: 'brr_x', execution_status: 'queued', execution_kind: 'manual' } }, 202))
    const api = createBotApi(createApi({ fetchImpl, sleep: async () => {} }))
    await api.routine(bot_default_1.id, routine_inspect.id)
    await api.routineRuns(bot_default_1.id, routine_inspect.id, { limit: 20, cursor: 'abc' })
    await api.routineRuns(bot_default_1.id, routine_inspect.id)
    await api.runRoutine(bot_default_1.id, routine_inspect.id)
    expect(fetchImpl.mock.calls.map(([url]) => url)).toEqual([
      '/api/bots/bot_default_1/routines/br_inspect',
      '/api/bots/bot_default_1/routines/br_inspect/runs?limit=20&cursor=abc',
      '/api/bots/bot_default_1/routines/br_inspect/runs?limit=20',
      '/api/bots/bot_default_1/routines/br_inspect/run',
    ])
    const manual = fetchImpl.mock.calls[3][1]!
    expect(manual.method).toBe('POST')
    expect(JSON.parse(String(manual.body))).toEqual({})
  })

  it('routineIsActive prefers backend active over last_status', () => {
    /* 手动执行进行中 + 计划 occurrence 因 overlap 记 skipped：active 必须仍然禁用操作。 */
    expect(routineIsActive({ active: true, last_status: 'skipped' })).toBe(true)
    expect(routineIsActive({ active: true, last_status: null })).toBe(true)
    /* 后端明确 active=false 时，不因陈旧的 last_status 继续禁用。 */
    expect(routineIsActive({ active: false, last_status: 'running' })).toBe(false)
    /* 旧响应没有 active：回退 last_status。 */
    expect(routineIsActive({ last_status: 'queued' })).toBe(true)
    expect(routineIsActive({ last_status: 'running' })).toBe(true)
    expect(routineIsActive({ last_status: 'skipped' })).toBe(false)
    expect(routineIsActive({})).toBe(false)
  })

  it('maps routine error codes to safe Chinese text without echoing backend messages', () => {
    const secret = 'sk-do-not-echo-routine'
    const active = new ApiError({ kind: 'http', status: 409, code: 'routine_active', message: 'raw ' + secret })
    expect(safeRoutineError(active)).toContain('排队或执行中')
    expect(safeRoutineError(active)).toContain('删除')
    expect(safeRoutineError(active)).not.toContain(secret)
    expect(safeRoutineError(new ApiError({ kind: 'http', status: 409, code: 'routine_policy_changed', message: 'raw' }))).toContain('策略已变化')
    expect(safeRoutineError(new ApiError({ kind: 'http', status: 409, code: 'routine_not_managed', message: 'raw' }))).toContain('不受面板管理')
    expect(safeRoutineError(new ApiError({ kind: 'http', status: 409, code: 'routine_not_managed', message: 'raw' }))).toContain('Docker')
    expect(safeRoutineError(new ApiError({ kind: 'http', status: 409, code: 'routine_busy', message: 'raw' }))).toContain('稍后重试')
    expect(safeRoutineError(new ApiError({ kind: 'http', status: 400, code: 'invalid_routine', message: 'bad: ' + secret }))).not.toContain(secret)
    expect(safeRoutineError(new ApiError({ kind: 'http', status: 500, message: 'raw /srv/secret/path' }))).toBe('操作失败，请重试。')
    const network = new ApiError({ kind: 'network', message: '网络连接中断', retries: 2 })
    expect(safeRoutineError(network)).toContain('已重试 2 次')
  })

  it('has stable labels for list/history and the required safety copy', () => {
    expect(routineTaskLabel('host_inspect')).toBe('主机巡检')
    expect(routineTaskLabel('site_backup')).toBe('站点备份')
    expect(routineTaskLabel('db_dump')).toBe('数据库导出')
    expect(routineStatusLabel('queued')).toBe('排队中')
    expect(routineStatusLabel('skipped')).toBe('已跳过')
    expect(routineDeliveryLabel('not_requested')).toBe('不发送通知')
    expect(routineBlockedLabel('policy_changed')).toContain('重新启用')
    expect(routineBlockedLabel(null)).toBeNull()
    expect(routineErrorText('gate_busy')).toContain('占用执行通道')
    expect(routineErrorText('timezone_changed')).toContain('时区已变化')
    expect(routineErrorText('weird<script>')).toBe('执行失败（未知）')
    expect(routineErrorText(null)).toBeNull()
    for (const type of ['host_inspect', 'site_backup', 'db_dump'] as const) {
      const text = routineSafetyText(type)
      expect(text).toContain('不会调用模型')
      expect(text).toContain('不会执行命令')
      expect(text).toContain('失败不自动重试')
      expect(text).toContain('停机不补跑')
    }
    expect(routineSafetyText('host_inspect')).toContain('只读采集')
    expect(routineSafetyText('site_backup')).toContain('固定备份目录')
  })
})

describe('Bot routine notification client (ZAO-NOTIFY-01)', () => {
  it('uses notification GET/PUT/test paths; URL is write-only in the PUT body', async () => {
    const fetchImpl = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(json({
        item: {
          enabled: true, configured: true, on_success: true, on_failure: true,
          on_skipped: false, last_status: 'sent', last_error: null,
        },
      }))
      .mockResolvedValueOnce(json({ item: { enabled: true, configured: true, on_success: true, on_failure: true, on_skipped: true } }))
      .mockResolvedValueOnce(json({ ok: true, status: 200 }))
    const api = createBotApi(createApi({ fetchImpl, sleep: async () => {} }))
    const first = await api.routineNotification(bot_default_1.id, routine_inspect.id)
    expect(first.item.configured).toBe(true)
    await api.updateRoutineNotification(bot_default_1.id, routine_inspect.id, {
      enabled: true,
      webhook_url: 'https://hooks.example.com/token-123',
      on_success: true,
      on_failure: true,
      on_skipped: true,
    })
    const tested = await api.testRoutineNotification(bot_default_1.id, routine_inspect.id)
    expect(tested.ok).toBe(true)

    expect(fetchImpl.mock.calls.map(([url]) => url)).toEqual([
      '/api/bots/bot_default_1/routines/br_inspect/notification',
      '/api/bots/bot_default_1/routines/br_inspect/notification',
      '/api/bots/bot_default_1/routines/br_inspect/notification/test',
    ])
    const put = fetchImpl.mock.calls[1][1]!
    expect(put.method).toBe('PUT')
    expect(JSON.parse(String(put.body))).toEqual({
      enabled: true,
      webhook_url: 'https://hooks.example.com/token-123',
      on_success: true,
      on_failure: true,
      on_skipped: true,
    })
    const test = fetchImpl.mock.calls[2][1]!
    expect(test.method).toBe('POST')
    expect(test.body).toBeUndefined()
  })

  it('normalizes old/partial responses and never exposes URL/ciphertext fields', () => {
    const secret = 'https://hooks.example.com/secret-token'
    const normalized = normalizeRoutineNotification({
      enabled: true,
      configured: true,
      webhook_url: secret,
      notify_webhook_enc: 'deadbeef',
      last_status: 'sent',
      last_error: 'HTTP 500：' + secret,
    })
    expect(normalized).toEqual({
      enabled: true,
      configured: true,
      on_success: true,
      on_failure: true,
      on_skipped: false,
      last_status: 'sent',
      last_error: 'HTTP 500：（地址已隐藏）',
    })
    expect(JSON.stringify(normalized)).not.toContain('secret-token')
    expect(JSON.stringify(normalized)).not.toContain('deadbeef')
    expect(normalizeRoutineNotification({})).toEqual({
      enabled: false, configured: false,
      on_success: true, on_failure: true, on_skipped: false,
      last_status: null, last_error: null,
    })
    expect(normalizeRoutineNotification(null).enabled).toBe(false)
    expect(normalizeRoutineNotification({ last_status: 'weird', last_error: '<script>' }).last_status).toBeNull()
    expect(normalizeRoutineDeliveryStatus('sent')).toBe('sent')
    expect(normalizeRoutineDeliveryStatus('toString')).toBeNull()
    expect(normalizeRoutineDeliveryStatus(null)).toBeNull()
  })

  it('bounds and redacts delivery errors; validates webhook URLs like the alert dialog', () => {
    expect(safeDeliveryError('HTTP 500 https://hooks.example.com/token abc')).toBe('HTTP 500 （地址已隐藏） abc')
    expect(safeDeliveryError('a\n\tb')).toBe('a b')
    expect(safeDeliveryError('   ')).toBeNull()
    expect(safeDeliveryError(null)).toBeNull()
    const long = safeDeliveryError('x'.repeat(400))!
    expect(long.length).toBeLessThanOrEqual(301)
    expect(long.endsWith('…')).toBe(true)

    expect(routineNotificationUrlError('')).toBeNull()
    expect(routineNotificationUrlError('', { required: true })).toContain('请填写')
    expect(routineNotificationUrlError('ftp://example.com/hook')).toContain('http')
    expect(routineNotificationUrlError('not-a-url')).toContain('合法')
    expect(routineNotificationUrlError('https://' + 'a'.repeat(2050))).toContain('2048')
    expect(routineNotificationUrlError('https://example.com/hook')).toBeNull()
    expect(routineNotificationUrlError(' http://localhost:3000/hook ')).toBeNull()
  })

  it('test result text only uses ok/known status and ignores arbitrary server text', () => {
    expect(routineNotificationTestText({ ok: true })).toEqual({ ok: true, text: '测试发送成功。' })
    expect(routineNotificationTestText({ ok: true, status: 204 })).toEqual({ ok: true, text: '测试发送成功（HTTP 204）。' })
    expect(routineNotificationTestText({ status: 'sent' })).toEqual({ ok: true, text: '测试发送成功。' })
    expect(routineNotificationTestText({ ok: false, status: 500 })).toEqual({
      ok: false,
      text: '测试发送失败（HTTP 500）。请检查地址与接收端。',
    })
    expect(routineNotificationTestText({ ok: false, status: 'sent' }).ok).toBe(false)
    const unknown = routineNotificationTestText({ ok: false, status: '<script>alert(1)</script>' })
    expect(unknown.ok).toBe(false)
    expect(unknown.text).not.toContain('script')
    expect(routineNotificationTestText(null).ok).toBe(false)
  })

  it('notification errors map stable codes without echoing URL or backend text', () => {
    const secret = 'https://hooks.example.com/secret-token'
    const invalid = new ApiError({ kind: 'http', status: 400, code: 'invalid_notification', message: 'bad ' + secret })
    expect(safeRoutineNotificationError(invalid)).toContain('Webhook 地址与通知事件')
    expect(safeRoutineNotificationError(invalid)).not.toContain('secret-token')
    expect(safeRoutineNotificationError(new ApiError({ kind: 'http', status: 400, code: 'invalid_routine', message: 'raw' })))
      .toContain('Webhook 地址与通知事件')
    expect(safeRoutineNotificationError(new ApiError({ kind: 'http', status: 409, code: 'notification_not_configured', message: 'raw' })))
      .toContain('请先保存')
    expect(safeRoutineNotificationError(new ApiError({ kind: 'http', status: 502, code: 'notification_test_failed', message: 'raw ' + secret })))
      .toContain('不会自动重试')
    expect(safeRoutineNotificationError(new ApiError({ kind: 'http', status: 404, code: 'not_found', message: 'raw' })))
      .toContain('例行任务不存在')
    expect(safeRoutineNotificationError(new ApiError({ kind: 'http', status: 403, code: 'permission_denied', message: 'raw' })))
      .toContain('无权')
    expect(safeRoutineNotificationError(new ApiError({ kind: 'http', status: 500, message: 'raw ' + secret })))
      .toBe('通知设置操作失败，请重试。')
    const network = new ApiError({ kind: 'network', message: '网络连接中断', retries: 1 })
    expect(safeRoutineNotificationError(network)).toContain('已重试 1 次')
    expect(safeRoutineNotificationError(new ApiError({ kind: 'aborted', message: 'x' }))).toBe('请求已取消。')
  })

  it('exposes shared notification path and query key helpers', () => {
    expect(routineNotificationPath('bot_x', 'br_1')).toBe('/bots/bot_x/routines/br_1/notification')
    expect(routineNotificationTestPath('bot_x', 'br_1')).toBe('/bots/bot_x/routines/br_1/notification/test')
    expect(routineNotificationQueryKey('bot_x', 'br_1')).toEqual(['agent', 'routine-notification', 'bot_x', 'br_1'])
  })
})
