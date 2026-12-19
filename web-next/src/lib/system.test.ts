import { describe, expect, it } from 'vitest'
import { hostnameError, normalizeTimezones, timezoneError } from './system'

describe('系统身份校验', () => {
  it('主机名：标签、长度与字符集', () => {
    expect(hostnameError('srv-1.example.com')).toBeNull()
    expect(hostnameError('zaobot')).toBeNull()
    for (const value of ['', ' ', '-a', 'a-', 'a..b', 'a_b', 'a/b', 'a b', 'a'.repeat(64)]) {
      expect(hostnameError(value), value).not.toBeNull()
    }
  })

  it('时区：只允许 zoneinfo 形态的字符/', () => {
    expect(timezoneError('UTC')).toBeNull()
    expect(timezoneError('Asia/Shanghai')).toBeNull()
    expect(timezoneError('Etc/GMT+8')).toBeNull()
    for (const value of ['', '/etc/passwd', 'Asia/../UTC', 'Asia//Shanghai', 'Asia/Shang hai']) {
      expect(timezoneError(value), value).not.toBeNull()
    }
    expect(normalizeTimezones(['UTC', 'Asia/Shanghai', 'bad zone', 'Asia//X', 3])).toEqual([
      'Asia/Shanghai',
      'UTC',
    ])
  })
})
