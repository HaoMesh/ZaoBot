import { describe, expect, it } from 'vitest'
import {
  adoptDialog,
  blockedPaths,
  canManage,
  componentsOf,
  failureText,
  formatTimestamp,
  itemWindow,
  ownershipInfo,
  pendingHint,
  presentGroups,
  releaseDialog,
  scanSubtitle,
  scanSummary,
  splitComponents,
  statusInfo,
  truncateVersion,
  versionTitle,
  writablePaths,
  type EnvComponent,
  type EnvSnapshot,
} from './env'

function component(kind: string, overrides: Partial<EnvComponent> = {}): EnvComponent {
  return {
    kind,
    label: kind.toUpperCase(),
    present: true,
    running: true,
    version: '1.0',
    managed: false,
    summary: '',
    ...overrides,
  }
}

const NGINX = component('nginx', {
  label: 'Nginx',
  config_root: '/tmp/zaobot-smoke-ngx',
  version: 'nginx/1.24.0-smoke',
  notes: ['note'],
  can: ['读配置'],
  cannot: ['改 fpm 池配置'],
})

const SNAPSHOT: EnvSnapshot = {
  scanned_at: 1795092711,
  hostname: 'demo-host',
  distro: 'Debian GNU/Linux 13 (trixie)',
  init: 'systemd',
  kernel: '6.12.111+deb13-amd64',
  pending: false,
  boundary: { writable: ['/var/lib/zaobot/nginx'], blocked: ['/etc/nginx'] },
  components: [NGINX, component('mysql', { label: 'MariaDB' }), component('apache2', { present: false, running: null, version: null })],
}

describe('环境纯函数', () => {
  it('条目状态：五种已知状态映射到文字与灯', () => {
    expect(statusInfo('running')).toEqual({ label: '运行', tone: 'ok' })
    expect(statusInfo('stopped')).toEqual({ label: '停止', tone: 'off' })
    expect(statusInfo('enabled')).toEqual({ label: '启用', tone: 'ok' })
    expect(statusInfo('disabled')).toEqual({ label: '未启用', tone: 'off' })
    expect(statusInfo('unknown')).toEqual({ label: '未知', tone: 'unknown' })
  })

  it('条目状态：没见过的值原样显示，空值写未知', () => {
    expect(statusInfo('starting')).toEqual({ label: 'starting', tone: 'unknown' })
    expect(statusInfo(null).label).toBe('未知')
    expect(statusInfo('').label).toBe('未知')
  })

  it('版本：34 个字符以内原样，超过则截断并加省略号，title 给全文', () => {
    expect(truncateVersion('nginx/1.24.0-smoke')).toBe('nginx/1.24.0-smoke')
    expect(truncateVersion('x'.repeat(34))).toBe('x'.repeat(34))
    expect(truncateVersion('x'.repeat(35))).toBe('x'.repeat(34) + '…')
    expect(versionTitle('x'.repeat(34))).toBeUndefined()
    expect(versionTitle('x'.repeat(35))).toBe('x'.repeat(35))
    expect(truncateVersion(null)).toBe('')
  })

  it('组件分组：present/absent 分开，present 再按归属分组', () => {
    const split = splitComponents(SNAPSHOT.components)
    expect(split.present.map((item) => item.kind)).toEqual(['nginx', 'mysql'])
    expect(split.absent.map((item) => item.kind)).toEqual(['apache2'])
    expect(splitComponents(null)).toEqual({ present: [], absent: [] })

    const adopted = splitComponents([
      component('nginx', { managed: true }),
      component('mysql'),
      component('php', { present: false }),
    ])
    expect(adopted.present).toHaveLength(2)
    const groups = presentGroups([component('nginx', { managed: true }), component('mysql')])
    expect(groups.map((group) => group.id)).toEqual(['managed', 'unmanaged'])
    expect(groups[0].components.map((item) => item.kind)).toEqual(['nginx'])
    expect(presentGroups([])).toEqual([])
  })

  it('条目截断：13 条只给前 12 条，余 1 条', () => {
    const window = itemWindow(new Array(13).fill({ name: 'x' }))
    expect(window.shown).toHaveLength(12)
    expect(window.more).toBe(1)
    expect(itemWindow(null)).toEqual({ shown: [], more: 0 })
  })

  it('归属标签与纳管判据：只有已安装的 nginx 能纳管', () => {
    expect(ownershipInfo({ managed: true })).toEqual({ label: 'ZaoBot 纳管', tone: 'ok' })
    expect(ownershipInfo({ managed: false })).toEqual({ label: '宿主管理', tone: 'neutral' })
    expect(canManage({ present: true, kind: 'nginx' })).toBe(true)
    expect(canManage({ present: true, kind: 'docker' })).toBe(false)
    expect(canManage({ present: false, kind: 'nginx' })).toBe(false)
    expect(canManage(null)).toBe(false)
  })

  it('错误文案：保留换行，hint 另起一行', () => {
    const error = new Error('第一行\ninclude /x/conf.d/*.conf;')
    ;(error as Error & { hint?: string }).hint = '加完重新扫描'
    expect(failureText(error)).toBe('第一行\ninclude /x/conf.d/*.conf;\n加完重新扫描')
    expect(failureText(null)).toBe('')
    expect(failureText('plain')).toBe('plain')
  })

  it('纳管确认文案：三句，逐条说明会发生什么', () => {
    const dialog = adoptDialog(NGINX)
    expect(dialog.title).toBe('纳管 Nginx')
    expect(dialog.confirmLabel).toBe('纳管')
    expect(dialog.tone).toBe('default')
    expect(dialog.body).toHaveLength(3)
    expect(dialog.body[0]).toContain('/tmp/zaobot-smoke-ngx/conf.d/00-zaobot.conf')
    expect(dialog.body[0]).toContain('不改动 nginx.conf 的任何一行')
    expect(dialog.body[1]).toBe('写完立刻 nginx -t，不通过就自动撤回。')
    expect(dialog.body[2]).toBe('站点文件会写在面板自己的数据目录里，与系统原有的站点物理隔离。')
  })

  it('解除确认文案：danger，说明保留站点文件', () => {
    const dialog = releaseDialog(NGINX)
    expect(dialog.tone).toBe('danger')
    expect(dialog.confirmLabel).toBe('解除纳管')
    expect(dialog.body).toEqual([
      '会删除 include 文件，之后剧本不能再往面板的站点目录写。',
      '已有的站点文件会保留，不会删任何东西。',
    ])
  })

  it('写入边界与组件取数都容错', () => {
    expect(writablePaths(SNAPSHOT)).toEqual(['/var/lib/zaobot/nginx'])
    expect(blockedPaths(SNAPSHOT)).toEqual(['/etc/nginx'])
    expect(writablePaths(null)).toEqual([])
    expect(blockedPaths({ scanned_at: 0, pending: false })).toEqual([])
    expect(componentsOf(SNAPSHOT)).toHaveLength(3)
    expect(componentsOf(null)).toEqual([])
  })

  it('扫描摘要、副标题与 pending 说明', () => {
    expect(scanSummary(SNAPSHOT)).toBe('扫描完成：发现 2 个组件')
    expect(scanSummary({ ...SNAPSHOT, components: [component('nginx', { managed: true })] }))
      .toBe('扫描完成：发现 1 个组件（已纳管 1 个）')
    expect(scanSubtitle(true)).toBe('正在扫描：读配置、问版本、看服务状态…')
    expect(scanSubtitle(false)).toBe('面板启动时自动扫描并接管 nginx；这里查看归属与自动接管结果')
    expect(pendingHint()).toContain('写入边界尚未确定')
    expect(pendingHint()).toContain('自动刷新')
  })

  it('时间：秒级时间戳转本地时间，空值给破折号', () => {
    expect(formatTimestamp(1795092711)).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    expect(formatTimestamp(null)).toBe('—')
    expect(formatTimestamp(0)).toBe('—')
  })
})