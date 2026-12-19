/* F-05 监控页纯函数：范围、读数、图形行、负载上限、范围回声与降采样说明。 */

import { describe, expect, it } from 'vitest'
import type { MetricsResponse } from './overview'
import {
  EMPTY_SENTENCE,
  RANGES,
  bucketNote,
  clock,
  countOf,
  displayRangeOf,
  emptySentence,
  formatLoadTick,
  formatMetric,
  hasSamples,
  loadPeak,
  loadRows,
  loadSummary,
  loadTicks,
  loadTop,
  mainRows,
  mainSummary,
  normalizeRange,
  pointsOf,
  rangeEcho,
  rangeLabel,
  readoutItems,
  usesDate,
  xDomainOf,
} from './metrics'

const NOW = 1795093200

function point(index: number, overrides: Record<string, unknown> = {}) {
  return {
    ts: NOW - 600 + index * 300,
    cpu: 4 + index,
    cpu_max: 4.5 + index,
    mem: 20 + index,
    mem_max: 22 + index,
    swap: 0,
    load1: 0.3 + index / 10,
    load5: 0.2 + index / 10,
    load15: 0.1 + index / 10,
    disk: 61.2,
    ...overrides,
  }
}

function sample(range = '1h', mutate?: (data: MetricsResponse) => void): MetricsResponse {
  const data: MetricsResponse = {
    range,
    step_secs: 60,
    since: NOW - 3600,
    now: NOW,
    count: 3,
    summary: { cpu_avg: 4.16, cpu_max: 4.5, mem_avg: 21.0, mem_max: 22.0, disk: 61.2 },
    points: [point(0), point(1, { cpu: 3.8, cpu_max: 4.3 }), point(2, { cpu: 4.6, cpu_max: 4.7 })],
  }
  if (mutate) mutate(data)
  return data
}

describe('范围与格式化', () => {
  it('四个合法值原样返回，非法值（含空串）一律当作 1h', () => {
    for (const item of RANGES) expect(normalizeRange(item.id)).toBe(item.id)
    for (const value of ['abc', '', null, undefined, '12h', '1H', 24]) {
      expect(normalizeRange(value)).toBe('1h')
    }
  })

  it('中文标签与界面一致', () => {
    expect(rangeLabel('1h')).toBe('1 小时')
    expect(rangeLabel('6h')).toBe('6 小时')
    expect(rangeLabel('24h')).toBe('24 小时')
    expect(rangeLabel('7d')).toBe('7 天')
    expect(rangeLabel('abc')).toBe('1 小时')
  })

  it('1h/6h 只标 HH:MM，24h/7d 带 MM-DD；非法时间给破折号', () => {
    expect(usesDate('1h')).toBe(false)
    expect(usesDate('6h')).toBe(false)
    expect(usesDate('24h')).toBe(true)
    expect(usesDate('7d')).toBe(true)
    expect(clock(1795092909, false)).toMatch(/^\d{2}:\d{2}$/)
    expect(clock(1795092909, true)).toMatch(/^\d{2}-\d{2} \d{2}:\d{2}$/)
    expect(clock('nope', true)).toBe('—')
  })

  it('数值保留一位小数；缺失或非数字写 —', () => {
    expect(formatMetric(4.1608)).toBe('4.2')
    expect(formatMetric(91)).toBe('91.0')
    expect(formatMetric(0)).toBe('0.0')
    expect(formatMetric(undefined)).toBe('—')
    expect(formatMetric(null)).toBe('—')
    expect(formatMetric('abc')).toBe('—')
  })
})

describe('读数与空态', () => {
  it('四格按 CPU 平均、CPU 峰值、内存、磁盘排列，值一位小数', () => {
    const items = readoutItems(sample(), '1h')
    expect(items.map((item) => item.label)).toEqual(['CPU 平均', 'CPU 峰值', '内存', '磁盘'])
    expect(items.map((item) => item.value)).toEqual(['4.2', '4.5', '21.0', '61.2'])
    for (const item of items) expect(item.unit).toBe('%')
  })

  it('内存说明写明「已用 / 总量」，磁盘是当前值，其余是过去范围', () => {
    const items = readoutItems(sample('6h'), '6h')
    expect(items[0].sub).toBe('过去 6 小时')
    expect(items[1].sub).toBe('过去 6 小时')
    expect(items[2].sub).toBe('已用 / 总量 · 过去 6 小时')
    expect(items[3].sub).toBe('当前（根分区）')
  })

  it('空数据四格都是 —、没有单位', () => {
    const items = readoutItems(
      sample('1h', (data) => {
        data.count = 0
        data.points = []
      }),
      '1h',
    )
    for (const item of items) {
      expect(item.value).toBe('—')
      expect(item.unit).toBeUndefined()
    }
  })

  it('count 缺失时退回点数；count=0 即便有点也算空', () => {
    const noCount = sample()
    delete noCount.count
    expect(countOf(noCount)).toBe(3)
    expect(countOf({ count: 0, points: [point(0)] } as MetricsResponse)).toBe(0)
    expect(countOf(null)).toBe(0)
    expect(hasSamples(sample())).toBe(true)
    expect(hasSamples(null)).toBe(false)
    expect(hasSamples({ ...sample(), count: 0 })).toBe(false)
  })

  it('空态文案：页面一句固定话；旧接口的空句子仍按范围生成', () => {
    expect(EMPTY_SENTENCE).toBe('还没有数据。采样器每 30 秒记一次，稍等再看。')
    expect(emptySentence('24h')).toBe('过去 24 小时还没有采样数据。')
  })
})

describe('图形行与负载上限', () => {
  it('主图行按点映射，缺失值留 null 不伪造 0', () => {
    const data = sample('1h', (value) => {
      value.points[1].cpu = undefined as unknown as number
    })
    const rows = mainRows(data)
    expect(rows).toHaveLength(3)
    expect(rows[0]).toEqual({ ts: NOW - 600, cpu: 4, cpu_max: 4.5, mem: 20, disk: 61.2 })
    expect(rows[1].cpu).toBeNull()
    expect(loadRows(data).every((row) => typeof row.ts === 'number')).toBe(true)
    expect(pointsOf(data)).toHaveLength(3)
  })

  it('负载峰值取三条线的最大值，不只看 load15', () => {
    const data = sample('1h', (value) => {
      value.points.forEach((item, index) => {
        item.load1 = index === 0 ? 3.2 : 0
        item.load5 = 0
        item.load15 = 0
      })
    })
    expect(loadPeak(data)).toBe(3.2)
  })

  it('负载 Y 轴：全 0 上限为 1，峰值 3.2 时上限不低于 3.2；刻度三档', () => {
    const zeros = sample('1h', (value) => {
      for (const item of value.points) {
        item.load1 = 0
        item.load5 = 0
        item.load15 = 0
      }
    })
    expect(loadTop(zeros)).toBe(1)
    expect(loadTicks(zeros)).toEqual([0, 0.5, 1])
    const high = sample('1h', (value) => {
      for (const item of value.points) {
        item.load1 = 3.2
        item.load5 = 3.2
        item.load15 = 3.2
      }
    })
    expect(loadTop(high)).toBeGreaterThanOrEqual(3.2)
    expect(loadTicks(high)).toHaveLength(3)
  })

  it('负载刻度：≥10 取整，否则两位小数', () => {
    expect(formatLoadTick(10)).toBe('10')
    expect(formatLoadTick(12.5)).toBe('13')
    expect(formatLoadTick(1)).toBe('1.00')
    expect(formatLoadTick(0.5)).toBe('0.50')
    expect(formatLoadTick('x')).toBe('—')
  })

  it('时间域用响应的 since/now；不合法时交给图表自己推', () => {
    expect(xDomainOf(sample())).toEqual([NOW - 3600, NOW])
    expect(xDomainOf({ since: 10 } as MetricsResponse)).toBeUndefined()
    expect(xDomainOf(null)).toBeUndefined()
  })

  it('显示范围跟着数据走，数据没有合法范围才用选中值', () => {
    expect(displayRangeOf(sample('6h'), '24h')).toBe('6h')
    expect(displayRangeOf({ range: 'abc' } as MetricsResponse, '24h')).toBe('24h')
    expect(displayRangeOf(null, '7d')).toBe('7d')
  })

  it('读屏摘要说清是哪一段', () => {
    expect(mainSummary('1h')).toBe('过去 1 小时的 CPU、内存、磁盘占用')
    expect(loadSummary('7d')).toBe('过去 7 天的 1、5、15 分钟平均负载')
  })
})

describe('范围回声与降采样', () => {
  it('响应范围与请求一致且最后一个桶新鲜：不标旧数据，覆盖区间仍在', () => {
    const echo = rangeEcho(sample('1h', (data) => { data.now = data.points[2].ts + 30 }), '1h')
    expect(echo.stale).toBe(false)
    expect(echo.rangeMismatch).toBe(false)
    expect(echo.label).toBeNull()
    expect(echo.coverageStart).toBe(NOW - 600)
    expect(echo.coverageEnd).toBe(NOW)
    expect(echo.coverageText).toMatch(/^覆盖 \d{2}:\d{2} – \d{2}:\d{2}$/)
  })

  it('响应范围与请求不一致：标「旧数据」并给出实际范围', () => {
    const echo = rangeEcho(sample('1h'), '6h')
    expect(echo.stale).toBe(true)
    expect(echo.rangeMismatch).toBe(true)
    expect(echo.actual).toBe('1h')
    expect(echo.label).toBe('旧数据 · 1 小时')
  })

  it('最后一个桶落后 now 超过两个桶宽：标旧数据（采样器停更）', () => {
    const echo = rangeEcho(sample('1h', (data) => { data.now = data.points[2].ts + 200 }), '1h')
    expect(echo.lagging).toBe(true)
    expect(echo.stale).toBe(true)
    expect(echo.label).toBe('旧数据 · 1 小时')
  })

  it('空数据不算旧数据', () => {
    const empty = sample('1h', (data) => {
      data.count = 0
      data.points = []
    })
    expect(rangeEcho(empty, '6h').stale).toBe(false)
    expect(rangeEcho(null, '6h').stale).toBe(false)
  })

  it('降采样说明给桶宽与桶数；缺 step_secs 时不给', () => {
    expect(bucketNote(sample())).toBe('降采样：每 1 分钟一个桶 · 共 3 个桶（原始采样 30 秒）')
    expect(bucketNote({ step_secs: 900, count: 96 } as MetricsResponse)).toContain('每 15 分钟一个桶 · 共 96 个桶')
    expect(bucketNote({ step_secs: 3600, count: 168 } as MetricsResponse)).toContain('每 1 小时一个桶 · 共 168 个桶')
    expect(bucketNote({} as MetricsResponse)).toBeNull()
    expect(bucketNote(null)).toBeNull()
  })
})