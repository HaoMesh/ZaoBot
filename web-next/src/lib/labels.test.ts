import { describe, expect, it } from 'vitest'
import { serviceLabel, servicePurpose } from './service-labels'
import { processPurpose } from './process-labels'

describe('服务/进程中文说明', () => {
  it('常见 systemd 单元有中文名称与用途', () => {
    expect(serviceLabel('nginx.service')).toEqual({ title: 'Nginx', purpose: expect.stringContaining('Web') })
    expect(serviceLabel('php8.3-fpm.service')?.title).toBe('PHP 8.3 FPM')
    expect(serviceLabel('docker.service')?.purpose).toContain('容器')
    expect(serviceLabel('certbot.timer')?.purpose).toContain('证书')
  })

  it('未知服务保留原始描述/给出类别，不编造具体用途', () => {
    expect(serviceLabel('custom-thing.service')).toBeNull()
    expect(servicePurpose('custom-thing.service', 'Some vendor daemon')).toBe('系统服务')
    expect(servicePurpose('foo.timer')).toContain('定时器')
  })

  it('常见进程给出中文用途，未知返回空串', () => {
    expect(processPurpose('nginx')).toContain('Nginx')
    expect(processPurpose('/usr/sbin/mysqld')).toContain('MySQL')
    expect(processPurpose('php-fpm8.3')).toContain('PHP-FPM')
    expect(processPurpose('unknown-proc-xyz')).toBe('')
  })
})
