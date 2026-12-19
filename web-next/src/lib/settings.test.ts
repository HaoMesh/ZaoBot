import { describe, expect, it } from 'vitest'
import {
  SETTINGS_TABS,
  agentItems,
  choicesOf,
  collectChanges,
  fieldHelp,
  fieldLabel,
  groupBySection,
  isDirty,
  normalizeSettingsTab,
  panelGroups,
  validatePanelValue,
  valueOf,
  type SettingItem,
} from './settings'

const MAX_STEPS: SettingItem = {
  key: 'agent.max_steps',
  section: 'Bot',
  label: '最多步数',
  help: '一次提问最多调用几轮工具。调大能处理更复杂的排查，也更费 token',
  unit: '步',
  kind: 'int',
  min: 3,
  max: 20,
  value: '6',
  default: '6',
  is_default: true,
}

const MONITOR: SettingItem = {
  key: 'metrics.retention_days',
  section: '监控',
  label: '保留天数',
  help: '监控数据保留天数。30 秒一个点，每天约 290 KB',
  unit: '天',
  kind: 'int',
  min: 1,
  max: 90,
  value: '7',
  default: '7',
  is_default: true,
}

const COMPACT: SettingItem = {
  key: 'ui.compact_rows',
  section: '界面',
  label: '紧凑行',
  kind: 'bool',
  value: 'false',
  default: 'false',
  is_default: true,
}

const MODE: SettingItem = {
  key: 'runs.default_mode',
  section: '执行记录',
  label: '默认执行方式',
  kind: 'choice',
  options: ['dry', 'real'],
  value: 'dry',
  default: 'dry',
  is_default: true,
}

const NOTE: SettingItem = {
  key: 'audit.export_note',
  section: '审计',
  label: '导出备注',
  kind: 'text',
  max_len: 20,
  value: '',
  default: '',
  is_default: true,
}

const ITEMS = [MAX_STEPS, MONITOR, COMPACT, MODE, NOTE]

describe('设置纯函数', () => {
  it('页签：七档，设备紧随账户；缺省与非法值都落在账户；模型与 Bot 已迁走', () => {
    expect(SETTINGS_TABS.map((tab) => tab.id)).toEqual(['account', 'devices', 'api', 'zaobot', 'security', 'backup', 'system'])
    expect(normalizeSettingsTab('account')).toBe('account')
    expect(normalizeSettingsTab('members')).toBe('account')
    expect(normalizeSettingsTab('devices')).toBe('devices')
    expect(normalizeSettingsTab('api')).toBe('api')
    expect(normalizeSettingsTab('zaobot')).toBe('zaobot')
    expect(normalizeSettingsTab('security')).toBe('security')
    expect(normalizeSettingsTab('backup')).toBe('backup')
    expect(normalizeSettingsTab('system')).toBe('system')
    expect(normalizeSettingsTab('models')).toBe('account')
    expect(normalizeSettingsTab('agent')).toBe('account')
    expect(normalizeSettingsTab('nope')).toBe('account')
    expect(normalizeSettingsTab(undefined)).toBe('account')
  })

  it('分组：按 section 首次出现顺序，组内保持原序；缺 section 归其他', () => {
    const groups = groupBySection(ITEMS)
    expect(groups.map((group) => group.section)).toEqual(['Bot', '监控', '界面', '执行记录', '审计'])
    expect(groups[0].items.map((item) => item.key)).toEqual(['agent.max_steps'])
    expect(groupBySection(null)).toEqual([])
    expect(groupBySection([{ key: 'a', section: null }, { key: 'b' }])[0].section).toBe('其他')
  })

  it('Bot 四项与面板组互不重叠', () => {
    expect(agentItems(ITEMS).map((item) => item.key)).toEqual(['agent.max_steps'])
    expect(agentItems(null)).toEqual([])
    expect(panelGroups(ITEMS).map((group) => group.section)).toEqual(['监控', '界面', '执行记录', '审计'])
  })

  it('安全页拥有的设置不在泛用面板渲染', () => {
    const groups = panelGroups([
      { key: 'access.allow_cidrs', section: '访问' },
      { key: 'session.idle_hours', section: '访问' },
    ])
    expect(groups).toHaveLength(1)
    expect(groups[0].items.map((item) => item.key)).toEqual(['session.idle_hours'])
  })

  it('choice 选项：字符串与 { value, label } 都支持', () => {
    expect(choicesOf({ options: ['a', 'b'] })).toEqual([
      { value: 'a', label: 'a' },
      { value: 'b', label: 'b' },
    ])
    expect(choicesOf({ options: [{ value: 1, label: '一' }] })).toEqual([{ value: '1', label: '一' }])
    expect(choicesOf({})).toEqual([])
  })

  it('前端校验：int 边界与格式', () => {
    expect(validatePanelValue(MAX_STEPS, '3')).toBeNull()
    expect(validatePanelValue(MAX_STEPS, '20')).toBeNull()
    expect(validatePanelValue(MAX_STEPS, '2')).toBe('要在 3 到 20 之间')
    expect(validatePanelValue(MAX_STEPS, '21')).toBe('要在 3 到 20 之间')
    expect(validatePanelValue(MAX_STEPS, 'abc')).toBe('请输入整数')
    expect(validatePanelValue(MAX_STEPS, '1.5')).toBe('请输入整数')
    expect(validatePanelValue(MAX_STEPS, ' 10 ')).toBeNull()
  })

  it('前端校验：bool、choice、text', () => {
    expect(validatePanelValue(COMPACT, 'true')).toBeNull()
    expect(validatePanelValue(COMPACT, 'yes')).toBe('只能是 true 或 false')
    expect(validatePanelValue(MODE, 'real')).toBeNull()
    expect(validatePanelValue(MODE, 'other')).toBe('请选择一个有效值')
    expect(validatePanelValue(NOTE, '短')).toBeNull()
    expect(validatePanelValue(NOTE, 'x'.repeat(21))).toBe('最多 20 个字符')
  })

  it('草稿优先，改动判定与只提交改过的键', () => {
    expect(valueOf(MAX_STEPS, {})).toBe('6')
    expect(valueOf({ key: 'x', value: null }, {})).toBe('')
    expect(isDirty(MAX_STEPS, {})).toBe(false)
    expect(isDirty(MAX_STEPS, { 'agent.max_steps': '8' })).toBe(true)
    expect(isDirty(MAX_STEPS, { 'agent.max_steps': '6' })).toBe(false)

    const dirty = { 'agent.max_steps': '10', 'metrics.retention_days': '14' }
    expect(collectChanges([MAX_STEPS, MONITOR, NOTE], dirty)).toEqual({
      values: { 'agent.max_steps': '10', 'metrics.retention_days': '14' },
      errors: {},
    })
    expect(collectChanges([MAX_STEPS], { 'agent.max_steps': '50' })).toEqual({
      values: {},
      errors: { 'agent.max_steps': '要在 3 到 20 之间' },
    })
    expect(collectChanges(ITEMS, {})).toEqual({ values: {}, errors: {} })
  })

  it('字段文案：单位、范围与 help 合并且仍可单读', () => {
    expect(fieldLabel(MAX_STEPS)).toBe('最多步数（步）')
    expect(fieldLabel({ key: 'x', label: '无单位', unit: '' })).toBe('无单位')
    expect(fieldLabel({ key: 'y' })).toBe('y')
    expect(fieldHelp(MAX_STEPS)).toBe(MAX_STEPS.help + '；范围 3 到 20')
    expect(fieldHelp(NOTE)).toBeUndefined()
  })
})