import { describe, expect, it } from 'vitest'
import type { Api } from './api'
import { formatTimestamp } from './env'
import {
  API_KEYS_QUERY_KEY,
  API_KEY_SCOPE_LABELS,
  DEFAULT_API_KEY_EXPIRY_DAYS,
  apiKeyPrefixText,
  apiKeyStatus,
  createApiKey,
  expiryText,
  lastUsedText,
  normalizeApiKey,
  normalizeApiKeyScopes,
  normalizeApiKeysResponse,
  normalizeCreateApiKeyResult,
  revokeApiKey,
  scopeLabels,
} from './api-keys'

/* 固定「现在」：2027-01-15T08:00:00Z（毫秒）。 */
const NOW_MS = 1_800_000_000_000
const NOW_SECONDS = NOW_MS / 1000

function row(overrides: Record<string, unknown> = {}) {
  return {
    id: 'k1',
    name: 'CI Bot',
    prefix: 'abcd1234',
    scopes: ['read'],
    created_at: 1_700_000_000,
    created_by: 'admin',
    last_used_at: null,
    last_used_ip: null,
    expires_at: null,
    revoked_at: null,
    ...overrides,
  }
}

describe('API Key 归一化', () => {
  it('完整字段：字符串/数组收敛，null 时间戳保留，未知 scope 丢弃并去重', () => {
    const key = normalizeApiKey(
      row({
        id: 7,
        name: 42,
        scopes: ['read', 'bogus', 'read', 'backups', 'propose', 'execute'],
        last_used_at: null,
        last_used_ip: null,
        expires_at: 0,
      }),
    )
    expect(key).toEqual({
      id: '7',
      name: '42',
      prefix: 'abcd1234',
      scopes: ['read', 'backups', 'propose', 'execute'],
      created_at: 1_700_000_000,
      created_by: 'admin',
      last_used_at: null,
      last_used_ip: '',
      expires_at: null,
      revoked_at: null,
    })
  })

  it('缺字段与错类型不会抛出：id 为空、名字缺失、scopes 非数组都收敛为空值', () => {
    expect(normalizeApiKey(null)).toEqual({
      id: '',
      name: '',
      prefix: '',
      scopes: [],
      created_at: null,
      created_by: '',
      last_used_at: null,
      last_used_ip: '',
      expires_at: null,
      revoked_at: null,
    })
    expect(normalizeApiKey({ id: 'x', scopes: { read: true } }).scopes).toEqual([])
  })

  it('scopes 接受 JSON 字符串与逗号分隔字符串，只保留已知值', () => {
    expect(normalizeApiKeyScopes('["read","nope","backups"]')).toEqual(['read', 'backups'])
    expect(normalizeApiKeyScopes('["propose","read"]')).toEqual(['propose', 'read'])
    expect(normalizeApiKeyScopes('read,backups,propose,execute,admin')).toEqual([
      'read',
      'backups',
      'propose',
      'execute',
    ])
    expect(normalizeApiKeyScopes('read')).toEqual(['read'])
    expect(normalizeApiKeyScopes('not-json[')).toEqual([])
    expect(normalizeApiKeyScopes(null)).toEqual([])
  })

  it('时间戳兼容 Unix 秒、毫秒与 ISO 字符串；无效值保持 null', () => {
    expect(normalizeApiKey({ id: 'a', created_at: 1_700_000_000 }).created_at).toBe(1_700_000_000)
    expect(normalizeApiKey({ id: 'a', created_at: 1_700_000_000_000 }).created_at).toBe(1_700_000_000)
    expect(normalizeApiKey({ id: 'a', created_at: '1700000000' }).created_at).toBe(1_700_000_000)
    expect(normalizeApiKey({ id: 'a', created_at: '2026-12-08T00:00:00Z' }).created_at)
      .toBe(Math.floor(Date.parse('2026-12-08T00:00:00Z') / 1000))
    expect(normalizeApiKey({ id: 'a', created_at: 'nonsense' }).created_at).toBeNull()
    expect(normalizeApiKey({ id: 'a', revoked_at: null }).revoked_at).toBeNull()
  })

  it('列表响应：只接受 items 数组（或裸数组），丢弃没有 id 的行', () => {
    const payload = normalizeApiKeysResponse({
      items: [row(), { ...row({ id: 'k2' }), revoked_at: 1_700_000_100 }, { id: '' }, null],
    })
    expect(payload.items.map((item) => item.id)).toEqual(['k1', 'k2'])
    expect(payload.items[1].revoked_at).toBe(1_700_000_100)
    expect(normalizeApiKeysResponse(null)).toEqual({ items: [] })
    expect(normalizeApiKeysResponse([row({ id: 'solo' })]).items[0].id).toBe('solo')
  })

  it('创建响应：item 归一化，key 原样交给调用方', () => {
    const result = normalizeCreateApiKeyResult({
      item: row({ id: 'new' }),
      key: 'zb_abcd1234_' + 'a'.repeat(64),
    })
    expect(result.item.id).toBe('new')
    expect(result.key).toBe('zb_abcd1234_' + 'a'.repeat(64))
    expect(normalizeCreateApiKeyResult({}).item.id).toBe('')
  })
})

describe('API Key 状态与文案', () => {
  it('撤销优先于过期；到期按秒比较', () => {
    expect(apiKeyStatus({ revoked_at: null, expires_at: null }, NOW_MS)).toBe('active')
    expect(apiKeyStatus({ revoked_at: null, expires_at: NOW_SECONDS + 1 }, NOW_MS)).toBe('active')
    expect(apiKeyStatus({ revoked_at: null, expires_at: NOW_SECONDS }, NOW_MS)).toBe('expired')
    expect(apiKeyStatus({ revoked_at: null, expires_at: NOW_SECONDS - 1 }, NOW_MS)).toBe('expired')
    expect(apiKeyStatus({ revoked_at: NOW_SECONDS - 10, expires_at: NOW_SECONDS - 1 }, NOW_MS))
      .toBe('revoked')
  })

  it('前缀只显示 zb_<prefix>…，缺失时给破折号', () => {
    expect(apiKeyPrefixText('abcd1234')).toBe('zb_abcd1234…')
    expect(apiKeyPrefixText(' abcd1234 ')).toBe('zb_abcd1234…')
    expect(apiKeyPrefixText(null)).toBe('—')
    expect(apiKeyPrefixText('')).toBe('—')
  })

  it('有效期：永不过期、已过期与具体到期时间', () => {
    expect(expiryText(null, NOW_MS)).toBe('永不过期')
    expect(expiryText(0, NOW_MS)).toBe('永不过期')
    const past = NOW_SECONDS - 60
    expect(expiryText(past, NOW_MS)).toBe('已过期 · ' + formatTimestamp(past))
    const future = NOW_SECONDS + 86_400
    expect(expiryText(future, NOW_MS)).toBe(formatTimestamp(future) + ' 到期')
  })

  it('最近使用：从未使用；有时间时附带 IP', () => {
    expect(lastUsedText(null, '10.0.0.1')).toBe('从未使用')
    expect(lastUsedText(1_700_000_000, null)).toBe(formatTimestamp(1_700_000_000))
    expect(lastUsedText(1_700_000_000, '10.0.0.1')).toBe(
      formatTimestamp(1_700_000_000) + ' · 10.0.0.1',
    )
  })

  it('作用域文案使用统一常量', () => {
    expect(API_KEY_SCOPE_LABELS.read).toBe('读取概览/站点/应用/数据库来源/运行时/运行记录')
    expect(API_KEY_SCOPE_LABELS.backups).toBe('触发站点备份/数据库导出并读取运行记录')
    expect(API_KEY_SCOPE_LABELS.propose).toBe('提议剧本（只能创建提案，不能执行/批准/拒绝）')
    expect(API_KEY_SCOPE_LABELS.execute).toBe('执行低风险剧本（非危险、无敏感参数、无需再认证）')
    expect(scopeLabels(['read', 'backups', 'propose', 'execute'])).toEqual([
      API_KEY_SCOPE_LABELS.read,
      API_KEY_SCOPE_LABELS.backups,
      API_KEY_SCOPE_LABELS.propose,
      API_KEY_SCOPE_LABELS.execute,
    ])
  })
})

describe('API Key 请求', () => {
  it('创建：POST /api-keys 的字段名与契约一致，返回归一化结果', async () => {
    const calls: Array<{ method: string; path: string; body?: unknown }> = []
    const api = {
      post: async (path: string, body?: unknown) => {
        calls.push({ method: 'POST', path, body })
        return { item: row({ id: 'new' }), key: 'zb_abcd1234_secret' }
      },
      del: async (path: string) => {
        calls.push({ method: 'DELETE', path })
        return { ok: true }
      },
    } as unknown as Api

    const result = await createApiKey(api, {
      name: 'CI Bot',
      scopes: ['read', 'backups'],
      expires_in_days: DEFAULT_API_KEY_EXPIRY_DAYS,
      password: 'current-password',
    })
    expect(calls).toEqual([
      {
        method: 'POST',
        path: '/api-keys',
        body: {
          name: 'CI Bot',
          scopes: ['read', 'backups'],
          expires_in_days: 90,
          password: 'current-password',
        },
      },
    ])
    expect(result.item.id).toBe('new')
    expect(result.key).toBe('zb_abcd1234_secret')
    expect(API_KEYS_QUERY_KEY).toEqual(['api-keys'])
  })

  it('撤销：DELETE /api-keys/{id}，id 经过 URL 编码；不发密码', async () => {
    const calls: Array<{ method: string; path: string; body?: unknown }> = []
    const api = {
      del: async (path: string, body?: unknown) => {
        calls.push({ method: 'DELETE', path, body })
        return { ok: true }
      },
    } as unknown as Api

    await revokeApiKey(api, 'k/with space')
    expect(calls).toEqual([{ method: 'DELETE', path: '/api-keys/k%2Fwith%20space', body: undefined }])
  })
})
