/* 告警纯函数：磁盘健康/温度指标、SSH 登录指标、条件文案、阈值边界与事件值格式化。
 *
 * 页面级行为在统一日志页的告警页签测试中；这里只测不依赖 DOM 的契约。 */

import { describe, expect, it } from 'vitest'
import {
  METRICS,
  conditionText,
  eventKindInfo,
  eventValueText,
  formatThreshold,
  isCertMetric,
  isDiskHealthMetric,
  isDiskTempMetric,
  isEventMetric,
  metricInfo,
  metricLabel,
  normalizeMetric,
  ruleErrors,
  type AlertRule,
  type RuleDraft,
} from './alerts'

function rule(patch: Partial<AlertRule>): AlertRule {
  return {
    id: 'a_rule',
    name: '规则',
    metric: 'cpu',
    op: 'gt',
    threshold: 80,
    duration_min: 10,
    aggregate: 'avg',
    channel: 'webhook',
    enabled: true,
    state: 'ok',
    ...patch,
  }
}

function draft(patch: Partial<RuleDraft>): RuleDraft {
  return {
    name: '规则',
    metric: 'cpu',
    op: 'gt',
    threshold: '80',
    duration: '10',
    aggregate: 'avg',
    target: '',
    ...patch,
  }
}

describe('磁盘健康/温度指标', () => {
  it('METRICS 包含两项，单位/占位/建议值/建议比较符与契约一致', () => {
    const health = METRICS.find((metric) => metric.id === 'disk_health')
    expect(health).toMatchObject({
      label: '磁盘健康',
      unit: '',
      placeholder: '0',
      suggested: '0',
      suggestedOp: 'gt',
    })
    expect(health?.hint).toContain('0=全部通过；>0=存在失败磁盘')
    expect(health?.hint).toContain('unknown/缺工具不告警')

    const temp = METRICS.find((metric) => metric.id === 'disk_temp')
    expect(temp).toMatchObject({
      label: '磁盘温度',
      unit: '°C',
      placeholder: '55',
      suggested: '55',
      suggestedOp: 'gt',
    })
    expect(temp?.hint).toContain('取所有可读盘的最高温度')
    expect(temp?.hint).toContain('HDD 55°C、NVMe 70°C')
  })

  it('normalizeMetric / metricInfo / metricLabel 自动包含新指标', () => {
    expect(normalizeMetric('disk_health')).toBe('disk_health')
    expect(normalizeMetric('disk_temp')).toBe('disk_temp')
    expect(metricInfo('disk_health').label).toBe('磁盘健康')
    expect(metricInfo('disk_temp').label).toBe('磁盘温度')
    expect(metricLabel('disk_health')).toBe('磁盘健康')
    expect(metricLabel('disk_temp')).toBe('磁盘温度')
    // 未知指标仍回 CPU，不复用磁盘分支。
    expect(normalizeMetric('smart')).toBe('cpu')
  })

  it('isDiskHealthMetric / isDiskTempMetric 互斥且不影响事件/证书判定', () => {
    expect(isDiskHealthMetric('disk_health')).toBe(true)
    expect(isDiskHealthMetric('disk_temp')).toBe(false)
    expect(isDiskTempMetric('disk_temp')).toBe(true)
    expect(isDiskTempMetric('disk_health')).toBe(false)
    for (const metric of ['cpu', 'mem', 'disk', 'load']) {
      expect(isDiskHealthMetric(metric)).toBe(false)
      expect(isDiskTempMetric(metric)).toBe(false)
    }
    expect(isEventMetric('disk_health')).toBe(false)
    expect(isEventMetric('disk_temp')).toBe(false)
    expect(isCertMetric('disk_health')).toBe(false)
    expect(isCertMetric('disk_temp')).toBe(false)
  })
})

describe('SSH 登录指标', () => {
  it('METRICS 包含两项：中文标签、次数单位、整数占位与 sshd journal 说明', () => {
    const failed = METRICS.find((metric) => metric.id === 'ssh_login_failed')
    expect(failed).toMatchObject({
      label: 'SSH 登录失败',
      unit: '次',
      placeholder: '5',
      suggested: '5',
    })
    expect(failed?.hint).toContain('窗口内 sshd journal 的 Failed 行数')
    expect(failed?.hint).toContain('journal 不可用按 0')

    const success = METRICS.find((metric) => metric.id === 'ssh_login_success')
    expect(success).toMatchObject({
      label: 'SSH 登录成功',
      unit: '次',
      placeholder: '1',
      suggested: '1',
    })
    expect(success?.hint).toContain('窗口内 sshd journal 的 Accepted 行数')
    expect(success?.hint).toContain('journal 不可用按 0')
  })

  it('normalizeMetric / metricInfo / metricLabel 接受两个新指标', () => {
    expect(normalizeMetric('ssh_login_failed')).toBe('ssh_login_failed')
    expect(normalizeMetric('ssh_login_success')).toBe('ssh_login_success')
    expect(metricInfo('ssh_login_failed').label).toBe('SSH 登录失败')
    expect(metricInfo('ssh_login_success').label).toBe('SSH 登录成功')
    expect(metricLabel('ssh_login_failed')).toBe('SSH 登录失败')
    expect(metricLabel('ssh_login_success')).toBe('SSH 登录成功')
    // 旧审计事件指标原样保留；未知指标仍回 CPU。
    expect(normalizeMetric('login_failed')).toBe('login_failed')
    expect(normalizeMetric('ssh_login')).toBe('cpu')
  })

  it('isEventMetric 识别 SSH 指标；证书/磁盘判定不受影响', () => {
    expect(isEventMetric('ssh_login_failed')).toBe(true)
    expect(isEventMetric('ssh_login_success')).toBe(true)
    expect(isCertMetric('ssh_login_failed')).toBe(false)
    expect(isCertMetric('ssh_login_success')).toBe(false)
    expect(isDiskHealthMetric('ssh_login_failed')).toBe(false)
    expect(isDiskTempMetric('ssh_login_success')).toBe(false)
  })

  it('条件文案按事件窗口写「近 N 分钟」与「次」', () => {
    expect(conditionText(rule({ metric: 'ssh_login_failed', threshold: 5, duration_min: 10 })))
      .toBe('SSH 登录失败 近 10 分钟 > 5 次')
    expect(conditionText(rule({ metric: 'ssh_login_success', op: 'lt', threshold: 1, duration_min: 30 })))
      .toBe('SSH 登录成功 近 30 分钟 < 1 次')
  })

  it('阈值必须是非负整数（事件阈值边界），名称/时长通用校验不变', () => {
    const ok = { editing: true }
    expect(ruleErrors(draft({ metric: 'ssh_login_failed', threshold: '5' }), ok).threshold).toBeUndefined()
    expect(ruleErrors(draft({ metric: 'ssh_login_success', threshold: '0' }), ok).threshold).toBeUndefined()
    for (const bad of ['2.5', '-1', '1000001']) {
      expect(ruleErrors(draft({ metric: 'ssh_login_failed', threshold: bad }), ok).threshold)
        .toBe('事件阈值必须是 0 到 1000000 的整数（单位：次）')
    }
    expect(ruleErrors(draft({ metric: 'ssh_login_success', name: '  ' }), ok).name)
      .toBe('名称不能为空')
  })

  it('阈值与事件值按整数渲染，不补小数或单位', () => {
    expect(formatThreshold('ssh_login_failed', 5)).toBe('5')
    expect(formatThreshold('ssh_login_success', 1)).toBe('1')
    expect(eventValueText(12, 'ssh_login_failed')).toBe('12')
    expect(eventValueText(0, 'ssh_login_success')).toBe('0')
  })
})

describe('conditionText：磁盘健康/温度', () => {
  it('健康阈值 0 写「存在失败磁盘」，不带比较符与百分比', () => {
    expect(conditionText(rule({ metric: 'disk_health', threshold: 0, duration_min: 30 })))
      .toBe('磁盘健康存在失败磁盘 持续 30 分钟')
  })

  it('健康阈值非 0 时照常写比较符与阈值', () => {
    expect(conditionText(rule({ metric: 'disk_health', threshold: 1, duration_min: 30 })))
      .toBe('磁盘健康 > 1 持续 30 分钟')
    expect(conditionText(rule({ metric: 'disk_health', threshold: 0.5, op: 'lt' })))
      .toBe('磁盘健康 < 0.5 持续 10 分钟')
  })

  it('温度沿用聚合词并写 °C，不写 %', () => {
    expect(conditionText(rule({ metric: 'disk_temp', threshold: 55, aggregate: 'avg', duration_min: 15 })))
      .toBe('磁盘温度平均 > 55°C 持续 15 分钟')
    expect(conditionText(rule({ metric: 'disk_temp', threshold: 55, aggregate: 'all' })))
      .toBe('磁盘温度每个采样点 > 55°C 持续 10 分钟')
    expect(conditionText(rule({ metric: 'disk_temp', threshold: 55 }))).not.toContain('%')
  })

  it('旧指标文案保持不变', () => {
    expect(conditionText(rule({ metric: 'cpu' }))).toBe('CPU 平均 > 80% 持续 10 分钟')
    expect(conditionText(rule({ metric: 'mem', threshold: 90 }))).toBe('内存平均 > 90% 持续 10 分钟')
    expect(conditionText(rule({ metric: 'load', threshold: 1, aggregate: 'all', duration_min: 15 })))
      .toBe('负载每个采样点 > 1.0 倍 持续 15 分钟')
  })
})

describe('ruleErrors：磁盘阈值边界', () => {
  it('健康允许 0 到 1 的数字（0 表示只看是否存在失败）', () => {
    const ok = { editing: true }
    expect(ruleErrors(draft({ metric: 'disk_health', threshold: '0' }), ok).threshold).toBeUndefined()
    expect(ruleErrors(draft({ metric: 'disk_health', threshold: '1' }), ok).threshold).toBeUndefined()
    expect(ruleErrors(draft({ metric: 'disk_health', threshold: '0.5' }), ok).threshold).toBeUndefined()
    expect(ruleErrors(draft({ metric: 'disk_health', threshold: '-0.1' }), ok).threshold)
      .toBe('磁盘健康阈值必须在 0 到 1 之间（0 表示只看是否存在失败）')
    expect(ruleErrors(draft({ metric: 'disk_health', threshold: '1.1' }), ok).threshold)
      .toBe('磁盘健康阈值必须在 0 到 1 之间（0 表示只看是否存在失败）')
  })

  it('温度要求 0 < x ≤ 120', () => {
    const ok = { editing: true }
    expect(ruleErrors(draft({ metric: 'disk_temp', threshold: '55' }), ok).threshold).toBeUndefined()
    expect(ruleErrors(draft({ metric: 'disk_temp', threshold: '0.5' }), ok).threshold).toBeUndefined()
    expect(ruleErrors(draft({ metric: 'disk_temp', threshold: '120' }), ok).threshold).toBeUndefined()
    expect(ruleErrors(draft({ metric: 'disk_temp', threshold: '0' }), ok).threshold)
      .toBe('磁盘温度阈值必须大于 0 且不超过 120（单位：°C）')
    expect(ruleErrors(draft({ metric: 'disk_temp', threshold: '-1' }), ok).threshold)
      .toBe('磁盘温度阈值必须大于 0 且不超过 120（单位：°C）')
    expect(ruleErrors(draft({ metric: 'disk_temp', threshold: '120.1' }), ok).threshold)
      .toBe('磁盘温度阈值必须大于 0 且不超过 120（单位：°C）')
  })

  it('新指标仍受名称/持续时间通用校验约束', () => {
    expect(ruleErrors(draft({ metric: 'disk_temp', name: '  ' }), { editing: true }).name)
      .toBe('名称不能为空')
    expect(ruleErrors(draft({ metric: 'disk_health', duration: '0' }), { editing: true }).duration)
      .toBe('持续时间必须是 1 到 1440 分钟的整数')
  })
})

describe('formatThreshold / eventValueText：磁盘值', () => {
  it('阈值格式：健康整数、温度保留两位内小数', () => {
    expect(formatThreshold('disk_health', 0)).toBe('0')
    expect(formatThreshold('disk_temp', 55)).toBe('55')
    expect(formatThreshold('disk_temp', 55.25)).toBe('55.25')
  })

  it('健康事件值 0/1 翻译为通过/存在失败，其余值不臆造', () => {
    expect(eventValueText(0, 'disk_health')).toBe('通过')
    expect(eventValueText(1, 'disk_health')).toBe('存在失败')
    expect(eventValueText(0.5, 'disk_health')).toBe('0.50')
    expect(eventValueText(null, 'disk_health')).toBe('—')
  })

  it('温度事件值补 °C；未知指标维持原格式', () => {
    expect(eventValueText(55, 'disk_temp')).toBe('55°C')
    expect(eventValueText(57.5, 'disk_temp')).toBe('57.50°C')
    expect(eventValueText(93.2)).toBe('93.20')
    expect(eventValueText(93.2, 'cpu')).toBe('93.20')
    expect(eventValueText(5, 'login_failed')).toBe('5')
    expect(eventValueText('abc', 'disk_temp')).toBe('abc')
  })

  it('未知事件 kind 仍原样显示', () => {
    expect(eventKindInfo('probe')).toEqual({ label: 'probe', variant: 'neutral' })
  })
})
