import { describe, expect, it } from 'vitest'
import { ApiError, networkError } from './api'
import {
  DEFAULT_PAIRING_POLL_SECONDS,
  deviceStatusInfo,
  hasOpenPairings,
  normalizeClientDevice,
  normalizeCreatePairingResult,
  normalizeDeviceList,
  normalizePairingList,
  normalizePollSeconds,
  pairingPollMs,
  pairingStatusInfo,
  platformLabel,
  safeDeviceError,
  validateDeviceName,
  type DevicePairing,
} from './devices'

function pairing(overrides: Partial<DevicePairing> = {}): DevicePairing {
  return {
    id: 'pair_1',
    name: '办公 Mac',
    status: 'claimed',
    created_at: 1_760_000_000,
    expires_at: 1_760_000_600,
    device_name: 'MacBook Pro',
    platform: 'desktop',
    approved_at: null,
    consumed_at: null,
    ...overrides,
  }
}

describe('设备数据归一化', () => {
  it('配对列表：pairing_id、毫秒时间与未知状态都安全处理', () => {
    const items = normalizePairingList({
      items: [
        {
          pairing_id: 'pair_1',
          name: '办公 Mac',
          status: 'future_status',
          created_at: 1_760_000_000_000,
          expires_at: '2026-01-02T03:04:05Z',
          device_name: 'MacBook Pro',
          platform: 'desktop',
        },
        { name: '没有 id' },
      ],
    })
    expect(items).toHaveLength(1)
    expect(items[0].id).toBe('pair_1')
    expect(items[0].created_at).toBe(1_760_000_000)
    expect(items[0].expires_at).toBe(Date.parse('2026-01-02T03:04:05Z') / 1000)
    expect(items[0].status).toBe('future_status')
    expect(pairingStatusInfo('future_status')).toEqual({ label: 'future_status', tone: 'neutral' })
  })

  it('创建设备配对：item 包装、poll_after_seconds 与缺失项回落', () => {
    const result = normalizeCreatePairingResult({
      item: { pairing_id: 'pair_2', code: 'ABCD-1234', expires_at: 1_760_000_600, poll_after_seconds: 3 },
    })
    expect(result).toEqual({
      pairingId: 'pair_2',
      code: 'ABCD-1234',
      expiresAt: 1_760_000_600,
      pollAfterSeconds: 3,
    })
    expect(normalizeCreatePairingResult({}).pollAfterSeconds).toBe(DEFAULT_PAIRING_POLL_SECONDS)
  })

  it('设备列表：scope 数组、状态与撤销字段', () => {
    const items = normalizeDeviceList({
      items: [
        {
          id: 'dev_1',
          name: '办公 Mac',
          platform: 'desktop',
          client_version: '1.0.0',
          scopes: ['bot.chat', 42, ''],
          status: 'revoked',
          approved_at: 1_760_000_000,
          last_seen_at: 1_760_000_100,
          revoked_at: 1_760_000_200,
          revoke_reason: 'user_revoked',
          access_token: 'zao_at_secret',
        },
      ],
    })
    expect(items).toHaveLength(1)
    expect(items[0].scopes).toEqual(['bot.chat', '42'])
    expect(items[0].revoked_at).toBe(1_760_000_200)
    expect(items[0].revoke_reason).toBe('user_revoked')
    expect(items[0]).not.toHaveProperty('access_token')
    expect(normalizeClientDevice({ id: '' }).id).toBe('')
  })

  it('状态/平台文案：已知枚举本地化，未知文本原样保留', () => {
    expect(pairingStatusInfo('pending').label).toBe('等待客户端')
    expect(pairingStatusInfo('claimed').label).toBe('待批准')
    expect(pairingStatusInfo('approved').label).toBe('已批准')
    expect(pairingStatusInfo('consumed').label).toBe('已完成')
    expect(pairingStatusInfo('rejected').label).toBe('已拒绝')
    expect(pairingStatusInfo('expired').label).toBe('已过期')
    expect(deviceStatusInfo('active').label).toBe('已配对')
    expect(deviceStatusInfo('revoked').label).toBe('已撤销')
    expect(platformLabel('desktop')).toBe('桌面端')
    expect(platformLabel('mobile')).toBe('移动端')
    expect(platformLabel('test')).toBe('test')
    expect(platformLabel(null)).toBe('—')
  })
})

describe('设备校验与轮询', () => {
  it('设备名 1-80 个字符，trim 后为空报错', () => {
    expect(validateDeviceName('  ')).not.toBeNull()
    expect(validateDeviceName('办公 Mac')).toBeNull()
    expect(validateDeviceName('x'.repeat(80))).toBeNull()
    expect(validateDeviceName('x'.repeat(81))).not.toBeNull()
  })

  it('轮询间隔：按服务端秒数、缺失 5 秒，限制 1-60 秒', () => {
    expect(normalizePollSeconds(3)).toBe(3)
    expect(normalizePollSeconds('7')).toBe(7)
    expect(normalizePollSeconds(0)).toBe(DEFAULT_PAIRING_POLL_SECONDS)
    expect(normalizePollSeconds('nope')).toBe(DEFAULT_PAIRING_POLL_SECONDS)
    expect(normalizePollSeconds(999)).toBe(60)
    expect(normalizePollSeconds(-1)).toBe(DEFAULT_PAIRING_POLL_SECONDS)
    expect(pairingPollMs(3)).toBe(3000)
    expect(pairingPollMs(undefined)).toBe(DEFAULT_PAIRING_POLL_SECONDS * 1000)
  })

  it('只有 pending / claimed 触发轮询', () => {
    expect(hasOpenPairings([pairing({ status: 'pending' })])).toBe(true)
    expect(hasOpenPairings([pairing({ status: 'claimed' })])).toBe(true)
    for (const status of ['approved', 'consumed', 'rejected', 'expired', 'future']) {
      expect(hasOpenPairings([pairing({ status })])).toBe(false)
    }
    expect(hasOpenPairings(null)).toBe(false)
    expect(hasOpenPairings([])).toBe(false)
  })
})

describe('设备错误文案', () => {
  it('固定 code 映射到稳定文案，不暴露服务端原文', () => {
    const cases: Array<[string, string]> = [
      ['pairing_invalid', '配对已失效：可能已过期、已被处理或不存在。请刷新后重试，或重新创建配对码。'],
      ['pairing_rate_limited', '操作过于频繁，请稍后再试。'],
      ['not_found', '设备或配对不存在，可能已被移除。'],
      ['device_revoked', '该设备已撤销，不能再操作。'],
      ['invalid_request', '请求内容不合法，请检查设备名称后重试。'],
      ['internal_error', '服务器暂时无法处理，请稍后重试。'],
    ]
    for (const [code, text] of cases) {
      const error = new ApiError({ kind: 'http', status: 400, code, message: 'raw server text' })
      expect(safeDeviceError(error)).toBe(text)
      expect(safeDeviceError(error)).not.toContain('raw server text')
    }
  })

  it('网络错误保留可操作提示；未知 500 / 普通异常使用安全文案', () => {
    const network = networkError({ retries: 2 })
    expect(safeDeviceError(network)).toBe(network.display)
    expect(safeDeviceError(new ApiError({ kind: 'http', status: 500, message: 'panic: secret' })))
      .toBe('服务器暂时无法处理，请稍后重试。')
    expect(safeDeviceError(new Error('secret detail'))).toBe('操作失败，请稍后重试。')
    expect(safeDeviceError(new ApiError({ kind: 'http', status: 404, message: 'raw' })))
      .toBe('设备或配对不存在，可能已被移除。')
  })
})
