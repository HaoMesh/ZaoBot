import { describe, expect, it } from 'vitest'
import {
  applyNginxPerformance,
  groupNginxConfigs,
  insertNginxDirective,
  replaceNginxDirective,
  type NginxConfigFile,
} from './nginx'

const MAIN = [
  'user www-data;',
  'worker_processes auto;',
  'events {',
  '  worker_connections 1024;',
  '}',
  'http {',
  '  keepalive_timeout 65;',
  '  client_max_body_size 1m;',
  '  gzip on; # keep comment',
  '}',
].join('\n')

describe('Nginx 配置文本替换', () => {
  it('只替换同名简单指令并保留缩进/行尾注释', () => {
    const next = replaceNginxDirective(MAIN, 'gzip', 'off')
    expect(next).toContain('  gzip off; # keep comment')
    expect(next).toContain('worker_processes auto;')
    expect(replaceNginxDirective(MAIN, 'missing', 'x')).toBeNull()
  })

  it('性能字段一次性替换，缺失指令不写半套配置', () => {
    const ok = applyNginxPerformance(MAIN, {
      worker_processes: '4',
      worker_connections: '4096',
      keepalive_timeout: '30',
      client_max_body_size: '16m',
      gzip: 'off',
    })
    expect(ok.missing).toEqual([])
    expect(ok.content).toContain('worker_processes 4;')
    expect(ok.content).toContain('worker_connections 4096;')
    expect(ok.content).toContain('keepalive_timeout 30;')
    expect(ok.content).toContain('client_max_body_size 16m;')
    expect(ok.content).toContain('gzip off; # keep comment')

    const missing = applyNginxPerformance(MAIN, { worker_processes: '4', gzip: 'off', client_max_body_size: '2m' })
    expect(missing.missing).toEqual([])
    const absent = applyNginxPerformance('worker_processes auto;\n', { worker_connections: '1' })
    expect(absent.missing).toEqual(['worker_connections'])
  })

  it('同一行多个指令也能精确替换', () => {
    const inline = `http { gzip on; client_max_body_size 1m; }
`
    const next = replaceNginxDirective(inline, 'gzip', 'off')
    expect(next).toContain('gzip off;')
    expect(next).toContain('client_max_body_size 1m;')
  })

  it('CRLF 文本保持 CRLF', () => {
    const crlf = 'worker_processes auto;\r\nevents { worker_connections 1; }\r\n'
    const next = replaceNginxDirective(crlf, 'worker_processes', '2')
    expect(next).toContain('\r\n')
    expect(next).not.toMatch(/[^\r]\n/)
  })
})

describe('Nginx 配置分组', () => {
  it('按主配置、片段、站点、ZaoBot 站点排序', () => {
    const files: NginxConfigFile[] = [
      { path: '/p.conf', name: 'p.conf', scope: 'zaobot-site', enabled: true, editable: true, bytes: 1, mtime: 1 },
      { path: '/s.conf', name: 's.conf', scope: 'site', enabled: false, editable: true, bytes: 1, mtime: 1 },
      { path: '/nginx.conf', name: 'nginx.conf', scope: 'main', enabled: true, editable: true, bytes: 1, mtime: 1 },
    ]
    expect(groupNginxConfigs(files).map((group) => group.scope)).toEqual(['main', 'site', 'zaobot-site'])
  })

  it('缺失指令按主/events/http 上下文插入', () => {
    const base = `events {
}
http {
}
`
    const next = applyNginxPerformance(base, {
      worker_processes: 'auto',
      worker_connections: '51200',
      gzip_min_length: '1k',
      gzip_comp_level: '5',
      server_names_hash_bucket_size: '512',
      client_header_buffer_size: '32k',
      client_body_buffer_size: '512k',
    })
    expect(next.missing).toEqual([])
    expect(next.content).toContain('worker_processes auto;')
    expect(next.content).toContain('worker_connections 51200;')
    expect(next.content).toContain('gzip_min_length 1k;')
    expect(next.content).toContain('gzip_comp_level 5;')
    expect(next.content).toContain('server_names_hash_bucket_size 512;')
    expect(next.content).toContain('client_header_buffer_size 32k;')
    expect(next.content).toContain('client_body_buffer_size 512k;')
  })

  it('没有 events 块时为 worker_connections 创建 events', () => {
    const next = insertNginxDirective(`http {
}
`, 'worker_connections', '1024')
    expect(next).toContain('events {')
    expect(next).toContain('worker_connections 1024;')
  })

})
