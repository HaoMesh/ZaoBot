import { describe, expect, it } from 'vitest'
import {
  SERVICE_ACTIONS,
  SERVICE_QUERY_KEYS,
  compactUnit,
  filterServices,
  hasNote,
  journalText,
  normalizeFilter,
  serviceActionAvailability,
  serviceActionCommand,
  serviceActionNeedsConfirmUnit,
  serviceActionPlaybook,
  shortUnit,
  statusInfo,
} from './system-services'

describe('系统服务：状态映射', () => {
  it('active/running → 运行中 (ok)', () => {
    expect(statusInfo({ active: 'active', sub: 'running' })).toEqual({ label: '运行中', tone: 'ok' })
  })

  it('oneshot 完成 → 已完成 (ok)', () => {
    expect(statusInfo({ active: 'active', sub: 'exited' })).toEqual({ label: '已完成', tone: 'ok' })
  })

  it('failed → 失败 (danger)', () => {
    expect(statusInfo({ active: 'failed', sub: 'failed' })).toEqual({ label: '失败', tone: 'danger' })
  })

  it('inactive → 未运行 (muted)', () => {
    expect(statusInfo({ active: 'inactive', sub: 'dead' })).toEqual({ label: '未运行', tone: 'muted' })
  })

  it('过渡态与未知值都有可读标签', () => {
    expect(statusInfo({ active: 'activating' })).toEqual({ label: '启动中', tone: 'warn' })
    expect(statusInfo({ active: 'reloading' })).toEqual({ label: '重载中', tone: 'warn' })
    expect(statusInfo({ active: 'deactivating' })).toEqual({ label: '停止中', tone: 'warn' })
    expect(statusInfo({ active: 'weird' })).toEqual({ label: 'weird', tone: 'unknown' })
    expect(statusInfo(null)).toEqual({ label: '未知', tone: 'unknown' })
  })

  it('LoadState=not-found 时显示不存在，不冒充未运行', () => {
    expect(statusInfo({ active: 'inactive', load: 'not-found' })).toEqual({ label: '不存在', tone: 'muted' })
  })
})

describe('系统服务：筛选与展示辅助', () => {
  const items = [
    { unit: 'nginx.service', active: 'active', sub: 'running', description: 'A high performance web server' },
    { unit: 'ssh.service', active: 'active', sub: 'running', description: 'OpenBSD Secure Shell server' },
    { unit: 'bad.service', active: 'failed', sub: 'failed', description: 'Something broke' },
  ]

  it('normalizeFilter 只接受三个合法值', () => {
    expect(normalizeFilter('running')).toBe('running')
    expect(normalizeFilter('failed')).toBe('failed')
    expect(normalizeFilter('all')).toBe('all')
    expect(normalizeFilter('bogus')).toBe('all')
    expect(normalizeFilter(undefined)).toBe('all')
  })

  it('状态筛选：运行中只留 active，失败只留 failed', () => {
    expect(filterServices(items, 'running').map((item) => item.unit)).toEqual(['nginx.service', 'ssh.service'])
    expect(filterServices(items, 'failed').map((item) => item.unit)).toEqual(['bad.service'])
    expect(filterServices(items, 'all')).toHaveLength(3)
  })

  it('搜索匹配单位名与描述，大小写不敏感，与状态筛选叠加', () => {
    expect(filterServices(items, 'all', 'NGINX').map((item) => item.unit)).toEqual(['nginx.service'])
    expect(filterServices(items, 'all', 'secure shell').map((item) => item.unit)).toEqual(['ssh.service'])
    expect(filterServices(items, 'running', 'broke')).toHaveLength(0)
    expect(filterServices(items, 'all', '   ')).toHaveLength(3)
    expect(filterServices(undefined, 'all', 'x')).toEqual([])
  })

  it('compactUnit 截断超长名称，shortUnit 去掉 .service 后缀', () => {
    expect(compactUnit('nginx.service')).toBe('nginx.service')
    expect(compactUnit('a'.repeat(40))).toBe('a'.repeat(34) + '…')
    expect(shortUnit('nginx.service')).toBe('nginx')
    expect(shortUnit('php8.2-fpm')).toBe('php8.2-fpm')
  })

  it('日志与 note 只认非空字符串', () => {
    expect(journalText('a\nb')).toBe('a\nb')
    expect(journalText('')).toBe('')
    expect(journalText(null)).toBe('')
    expect(hasNote('非 systemd')).toBe(true)
    expect(hasNote('  ')).toBe(false)
    expect(hasNote(undefined)).toBe(false)
  })

  it('查询键按筛选/单位分开，筛选切换不会读到上一个列表', () => {
    expect(SERVICE_QUERY_KEYS.list('all')).not.toEqual(SERVICE_QUERY_KEYS.list('failed'))
    expect(SERVICE_QUERY_KEYS.detail('nginx.service')).toEqual(['services', 'detail', 'nginx.service'])
    expect(SERVICE_QUERY_KEYS.logs('nginx.service')).toEqual(['services', 'logs', 'nginx.service'])
  })
})

describe('系统服务：受控动作（M22-02）', () => {
  const active = {
    unit: 'nginx.service',
    exists: true,
    load_state: 'loaded',
    active_state: 'active',
    sub_state: 'running',
    unit_file_state: 'enabled',
    protected: false,
  }
  const stopped = {
    ...active,
    active_state: 'inactive',
    sub_state: 'dead',
    unit_file_state: 'disabled',
  }

  it('六个 op 映射到各自的 per-op 剧本，命令固定 systemctl <op> <unit>', () => {
    expect(SERVICE_ACTIONS.map((action) => action.op)).toEqual([
      'start',
      'stop',
      'restart',
      'reload',
      'enable',
      'disable',
    ])
    expect(SERVICE_ACTIONS.map((action) => action.playbook)).toEqual([
      'service_start',
      'service_stop',
      'service_restart',
      'service_reload',
      'service_enable',
      'service_disable',
    ])
    expect(serviceActionPlaybook('restart')).toBe('service_restart')
    expect(serviceActionCommand('restart', 'nginx.service')).toBe('systemctl restart nginx.service')
    expect(serviceActionNeedsConfirmUnit('enable')).toBe(true)
    expect(serviceActionNeedsConfirmUnit('disable')).toBe(true)
    for (const op of ['start', 'stop', 'restart', 'reload'] as const) {
      expect(serviceActionNeedsConfirmUnit(op)).toBe(false)
    }
  })

  it('运行中 + 已启用：start/enable 禁用，stop/restart/reload/disable 可用', () => {
    expect(serviceActionAvailability('start', active)).toEqual({ enabled: false, reason: '服务已在运行' })
    expect(serviceActionAvailability('stop', active).enabled).toBe(true)
    expect(serviceActionAvailability('restart', active).enabled).toBe(true)
    expect(serviceActionAvailability('reload', active).enabled).toBe(true)
    expect(serviceActionAvailability('enable', active)).toEqual({ enabled: false, reason: '已设置开机自启' })
    expect(serviceActionAvailability('disable', active).enabled).toBe(true)
  })

  it('未运行 + 未启用：start/enable 可用，stop/reload/disable 禁用', () => {
    expect(serviceActionAvailability('start', stopped).enabled).toBe(true)
    expect(serviceActionAvailability('stop', stopped)).toEqual({ enabled: false, reason: '服务未在运行' })
    expect(serviceActionAvailability('reload', stopped)).toEqual({ enabled: false, reason: '只有运行中的服务可以重载' })
    expect(serviceActionAvailability('enable', stopped).enabled).toBe(true)
    expect(serviceActionAvailability('disable', stopped)).toEqual({ enabled: false, reason: '当前未设置开机自启' })
  })

  it('受保护 / 不存在 / 非 systemd / 非 .service 一律禁用并给出原因', () => {
    expect(serviceActionAvailability('stop', { ...active, protected: true, protected_reason: 'SSH 受保护' })).toEqual({
      enabled: false,
      reason: 'SSH 受保护',
    })
    expect(serviceActionAvailability('stop', { ...active, exists: false })).toEqual({
      enabled: false,
      reason: '单元不存在',
    })
    expect(serviceActionAvailability('stop', { ...active, load_state: 'not-found' })).toEqual({
      enabled: false,
      reason: '单元不存在',
    })
    expect(serviceActionAvailability('stop', null, { note: '没有 systemd' })).toEqual({
      enabled: false,
      reason: '这台机器没有可用的 systemd 服务状态（见上方附注）',
    })
    expect(serviceActionAvailability('stop', { ...active, unit: 'nginx.socket' })).toEqual({
      enabled: false,
      reason: '只支持 .service 单元',
    })
    expect(serviceActionAvailability('stop', null, { loading: true })).toEqual({
      enabled: false,
      reason: '正在读取服务状态，稍后再试',
    })
  })

  it('static / masked 单元不能 enable；过渡态不能 restart', () => {
    expect(serviceActionAvailability('enable', { ...active, unit_file_state: 'static' })).toEqual({
      enabled: false,
      reason: '该单元不支持 enable',
    })
    expect(serviceActionAvailability('enable', { ...active, unit_file_state: 'masked' })).toEqual({
      enabled: false,
      reason: '单元已被 mask，无法设置开机自启',
    })
    expect(serviceActionAvailability('restart', { ...active, active_state: 'activating' })).toEqual({
      enabled: false,
      reason: '服务状态切换中，稍后再试',
    })
  })
})
