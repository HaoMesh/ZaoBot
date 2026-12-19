/* WAF 页签 v2 数据层（F-06b）：
 * 纯函数、字段校验与查询钩子，判据逐条对照旧实现
 * `crates/server/web/js/pages/security/store.js`（S-07）。
 *
 * 三条不能改的口径：
 * 1. 设置一律全量 PUT。服务端 `WafSettings` 带 `#[serde(default)]`，只提交
 *    变化项会把没提交的字段静默重置成默认值。
 * 2. 停用必须先 PUT `enabled=false`，再 POST `/waf/disable`；后者只把中性
 *    配置落盘并 reload，不写设置（`routes_waf::disable`）。
 * 3. 一键封禁走 fail2ban 的 waf jail（`POST /waf/ban`），不改写黑白名单；
 *    解封走内置剧本 `fail2ban_unban`（`POST /playbooks/fail2ban_unban/run`）。
 */

import { useCallback } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

/* ============================================================
 * 页签与固定文案
 * ============================================================ */

export const WAF_TABS = [
  { id: 'overview', label: '总览' },
  { id: 'settings', label: '防护设置' },
  { id: 'ip', label: 'IP 黑白名单' },
  { id: 'logs', label: '拦截日志' },
] as const

export type WafTab = (typeof WAF_TABS)[number]['id']

export const WAF_DEFAULT_TAB: WafTab = 'overview'

/** v1 `normalizeWafTab`：非法值与空值一律回总览。 */
export function normalizeWafTab(value: unknown): WafTab {
  const text = value == null ? '' : String(value)
  return WAF_TABS.some((tab) => tab.id === text) ? (text as WafTab) : WAF_DEFAULT_TAB
}

/** 能力边界：固定可见，不藏进 tooltip（S-07 / ADR-022）。 */
export const WAF_CAPABILITY_TEXT = '原生 nginx 规则：不检查 POST body，不提供 JS / 验证码挑战。'
export const WAF_AUTO_BAN_TEXT = '自动封禁由 fail2ban 的 zaobot-waf jail 读取 block.log 完成，面板不自行封禁；私网 IP 永不自动封禁。'
export const WAF_BOUNDARY_TEXT = WAF_CAPABILITY_TEXT + ' ' + WAF_AUTO_BAN_TEXT

export const WAF_INCLUDE_HINT = '应用配置时会自动写入 include（00-zaobot.conf），不需要手工编辑。'
export const WAF_UNMANAGED_TITLE = 'WAF 需要先纳管 nginx'
export const WAF_UNMANAGED_BODY = 'WAF 的 include 要写进 nginx 的 00-zaobot.conf，纳管这台机器的 nginx 后才能生成并应用配置。'
export const WAF_LOG_EMPTY = '最近没有拦截记录'
export const WAF_LOG_NO_FILE = 'WAF 启用后才会产生拦截日志'
export const WAF_F2B_INSTALL_HINT = '未安装 fail2ban：apt install fail2ban（Debian/Ubuntu）或 dnf/yum install fail2ban（RHEL 系）、zypper install fail2ban（openSUSE）'
export const WAF_IP_NOTE = '白名单优先于黑名单。日志与 Top IP 的「封禁」交给 fail2ban，不会改写这里的两份名单；需要长期封禁的 IP 请直接加入黑名单。'
export const WAF_PRIVATE_NOTE = 'fail2ban 的 ignoreip 覆盖私网网段：私网 IP 永不自动封禁，避免误伤内网与面板自己。'
export const WAF_STATS_META = '最近 5000 行日志'
export const WAF_LOG_NOTE = '页面可见时每 15 秒自动刷新，筛选条件保持不变。日志最多尾读 2000 行。'
export const WAF_LOG_STATUS_NOTE = '状态筛选在当前读到的行内生效（日志接口只按规则与 IP 过滤）。'

/* ============================================================
 * 状态组合
 * ============================================================ */

export const WAF_STATUS = {
  unmanaged: { label: '未纳管 nginx', tone: 'muted', lamp: 'unknown' },
  disabled: { label: '未启用', tone: 'muted', lamp: 'off' },
  pending: { label: '未应用', tone: 'warn', lamp: 'warn' },
  enabled: { label: '已启用', tone: 'ok', lamp: 'ok' },
} as const

export type WafStatusKey = keyof typeof WAF_STATUS

/**
 * 状态组合的唯一判据（与 v1 一致）：
 *   未纳管 → 整页 Empty；未启用看 settings.enabled；启用但配置没落盘看 applied。
 * include_present 不改变这四个状态，只决定是否额外提示「应用时会自动写入」。
 */
export function wafStatusKey(status: WafStatusResponse | null | undefined): WafStatusKey {
  const value = status || {}
  if (value.nginx_adopted !== true) return 'unmanaged'
  if (value.enabled !== true) return 'disabled'
  return value.applied === true ? 'enabled' : 'pending'
}

export interface WafStatusInfo {
  key: WafStatusKey
  label: string
  tone: 'muted' | 'warn' | 'ok'
  lamp: 'unknown' | 'off' | 'warn' | 'ok'
}

export function wafStatusInfo(status: WafStatusResponse | null | undefined): WafStatusInfo {
  const key = wafStatusKey(status)
  return { key, ...WAF_STATUS[key] }
}

/** 状态卡第二行：四种组合各自的解释。 */
export function wafStatusDetail(status: WafStatusResponse | null | undefined): string {
  const info = wafStatusInfo(status)
  if (info.key === 'enabled') return '配置已写入并 reload 过 nginx。'
  if (info.key === 'pending') return '设置已启用，但配置还没应用到 nginx。'
  if (status && status.applied === true) {
    return '设置已关闭，但旧的拦截配置仍在磁盘上；应用配置后会写成中性的关闭版。'
  }
  return '拦截规则尚未写入 nginx。'
}

/* ============================================================
 * 接口形状
 * ============================================================ */

export interface WafRuleValue {
  id: string
  name?: string
  target?: string
  pattern?: string
  enabled?: boolean
}

export interface WafSettingsPayload {
  enabled: boolean
  rate: { enabled: boolean; rps: number; burst: number; conn: number }
  allow_methods: string[]
  block_empty_ua: boolean
  blocked_uas: string[]
  sensitive_paths: string[]
  blocked_exts: string[]
  rules: Array<{ id: string; name: string; target: string; pattern: string; enabled: boolean }>
  custom_rules: Array<{ id: string; name: string; target: string; pattern: string; enabled: boolean }>
  exempt_uris: Array<{ host: string; path: string; match_kind: WafUriMatch }>
  ip_whitelist: string[]
  ip_blacklist: string[]
  http: { body_timeout: number; header_timeout: number; max_body_bytes: number }
  block_log_max_bytes: number
  block_log_keep: number
}

export interface WafSettings {
  enabled?: boolean
  rate?: { enabled?: boolean; rps?: number | string | null; burst?: number | string | null; conn?: number | string | null }
  allow_methods?: string[]
  block_empty_ua?: boolean
  blocked_uas?: string[]
  sensitive_paths?: string[]
  blocked_exts?: string[]
  rules?: WafRuleValue[]
  custom_rules?: WafRuleValue[]
  exempt_uris?: WafUriExemption[]
  ip_whitelist?: string[]
  ip_blacklist?: string[]
  http?: { body_timeout?: number | string | null; header_timeout?: number | string | null; max_body_bytes?: number | string | null }
  block_log_max_bytes?: number | string | null
  block_log_keep?: number | string | null
}

export interface F2bJail {
  enabled?: boolean
  file?: string
  filter?: string | null
  backend?: string | null
  port?: string | null
  logpath?: string | null
  maxretry?: number | null
  findtime?: string | null
  bantime?: string | null
}

export interface WafFail2ban {
  installed?: boolean
  running?: boolean
  message?: string
  jails?: { sshd?: F2bJail | null; waf?: F2bJail | null }
  banned?: { sshd?: string[]; waf?: string[] }
}

export interface WafCoverage {
  protected?: unknown[]
  unprotected?: unknown[]
}

export interface WafStatusResponse {
  enabled?: boolean
  applied?: boolean
  nginx_adopted?: boolean
  include_present?: boolean
  settings?: WafSettings
  settings_error?: string
  coverage?: WafCoverage
  fail2ban?: WafFail2ban | null
}

export interface WafPreview {
  http?: string | null
  server?: string | null
  ip_lists?: string | null
}

export interface WafLogItem {
  at?: string
  ip?: string
  host?: string
  request?: string
  status?: number | string | null
  rule?: string
  user_agent?: string | null
}

export interface WafLogsResponse {
  items?: WafLogItem[]
  truncated?: boolean
}

export interface WafStats {
  today?: unknown
  total?: unknown
  last_hour?: unknown
  by_rule?: unknown
  top_ips?: unknown
  top_paths?: unknown
  trend_24h?: unknown
}

/* ============================================================
 * 内置规则与规则名
 * ============================================================ */

export const WAF_METHODS = ['GET', 'POST', 'HEAD', 'PUT', 'DELETE', 'OPTIONS', 'PATCH'] as const

/** 六个内置签名。id 与 zaobot_waf::builtin_rules 一一对应，说明只用于界面。 */
export const WAF_BUILTIN_RULES = [
  { id: 'sqli', name: 'SQL 注入', target: 'args', desc: '查询串里的 union select、sleep()、information_schema 等注入特征。' },
  { id: 'xss', name: 'XSS', target: 'args', desc: 'script 标签、onerror= 等事件属性、javascript: 与 document.cookie。' },
  { id: 'lfi', name: '文件包含 / 穿越', target: 'both', desc: '../ 穿越、/etc/passwd、php:// 与 file:// 等读取尝试。' },
  { id: 'rce', name: '命令执行', target: 'args', desc: '反引号、$()、bash -c、nc -e 与 chmod +x 等命令拼接。' },
  { id: 'scanner', name: '扫描器 UA', target: 'ua', desc: 'sqlmap、nmap、nikto、gobuster、nuclei 等扫描器 UA。' },
  { id: 'sensitive', name: '敏感文件', target: 'uri', desc: '/.git、/.env、/.htpasswd、/id_rsa 等敏感文件路径。' },
] as const

/** 日志里的规则值来自 nginx 变量，只有这六个固定类别。 */
export const WAF_RULE_LABELS: Record<string, string> = {
  method: '方法白名单',
  ua: 'UA 规则',
  ext: '危险扩展名',
  path: '敏感路径',
  signature: '签名规则',
  uri: 'URI 规则',
}

export function wafRuleLabel(rule: unknown): string {
  const text = String(rule == null ? '' : rule).trim()
  return WAF_RULE_LABELS[text] || text || '—'
}

/* ============================================================
 * 表单：默认值 / 服务端 → 表单 / 表单 → 全量请求体
 * ============================================================ */

const WAF_MAX_PATTERN = 512
const WAF_MAX_CUSTOM_RULES = 50
const WAF_MAX_IP_ENTRIES = 500
const WAF_MAX_EXEMPT_HOST = 253
const WAF_MAX_EXEMPT_PATH = 512

/** 误报豁免的上限，与 zaobot_waf::MAX_URI_EXEMPTIONS 一致。 */
export const WAF_MAX_EXEMPTIONS = 50

export type WafUriMatch = 'exact' | 'prefix'

/** 服务端 `UriExemption` 的宽松形状（旧数据可能缺字段）。 */
export interface WafUriExemption {
  host?: string
  path?: string
  match_kind?: string
}

export interface WafExemptionForm {
  host: string
  path: string
  match_kind: WafUriMatch
}

/* 与 WafSettings::default / validate 对齐的轮转边界。 */
export const WAF_BLOCK_LOG_MIN_BYTES = 1024 * 1024
export const WAF_BLOCK_LOG_MAX_BYTES = 100 * 1024 * 1024
export const WAF_BLOCK_LOG_DEFAULT_BYTES = 10 * 1024 * 1024
export const WAF_BLOCK_LOG_MAX_KEEP = 10
export const WAF_BLOCK_LOG_DEFAULT_KEEP = 7

export interface WafRuleForm {
  id: string
  name: string
  target: string
  pattern: string
  enabled: boolean
}

export interface WafCustomRuleForm {
  id: string
  name: string
  target: 'args' | 'uri'
  pattern: string
  enabled: boolean
}

export interface WafForm {
  enabled: boolean
  rate: { enabled: boolean; rps: string; burst: string; conn: string }
  allow_methods: string[]
  block_empty_ua: boolean
  blocked_uas: string
  sensitive_paths: string
  blocked_exts: string
  rules: WafRuleForm[]
  custom_rules: WafCustomRuleForm[]
  exemptions: WafExemptionForm[]
  ip_whitelist: string
  ip_blacklist: string
  http: { body_timeout: string; header_timeout: string; max_body_bytes: string }
  block_log_max_bytes: string
  block_log_keep: string
}

function wafSplitLines(value: unknown): string[] {
  return String(value == null ? '' : value)
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line !== '')
}

function wafLinesText(value: unknown): string {
  return Array.isArray(value) ? value.map((item) => String(item)).join('\n') : ''
}

function wafNumberText(value: unknown, fallback: number | string): string {
  if (value === null || value === undefined || value === '') return String(fallback)
  return String(value)
}

function wafToInt(value: unknown): number {
  const text = String(value == null ? '' : value).trim()
  if (!/^\d+$/.test(text)) return NaN
  return Number(text)
}

/** WafSettings::default 的前端镜像（表单初值 / 恢复默认）。 */
export function defaultWafSettings(): WafForm {
  return {
    enabled: false,
    rate: { enabled: true, rps: '20', burst: '40', conn: '50' },
    allow_methods: ['GET', 'POST', 'HEAD'],
    block_empty_ua: true,
    blocked_uas: '',
    sensitive_paths: '/server-status\n/server-info',
    blocked_exts: ['.bak', '.sql', '.tar.gz', '.tgz', '.old', '.swp', '.orig', '.save'].join('\n'),
    rules: WAF_BUILTIN_RULES.map((rule) => ({
      id: rule.id,
      name: rule.name,
      target: rule.target,
      pattern: '',
      enabled: true,
    })),
    custom_rules: [],
    exemptions: [],
    ip_whitelist: '',
    ip_blacklist: '',
    http: { body_timeout: '30', header_timeout: '30', max_body_bytes: String(10 * 1024 * 1024) },
    block_log_max_bytes: String(WAF_BLOCK_LOG_DEFAULT_BYTES),
    block_log_keep: String(WAF_BLOCK_LOG_DEFAULT_KEEP),
  }
}

/**
 * 把 GET /api/waf 的 settings 转成表单值。只认已知字段；内置规则的名称/目标
 * 以内置清单为准（后端也这么做），模式原样保留——用户为空时生成器会补内置模式。
 */
export function wafFormFromSettings(settings: WafSettings | null | undefined): WafForm {
  const src = settings && typeof settings === 'object' ? settings : {}
  const defaults = defaultWafSettings()
  const rate = src.rate && typeof src.rate === 'object' ? src.rate : {}
  const http = src.http && typeof src.http === 'object' ? src.http : {}
  const serverRules = Array.isArray(src.rules) ? src.rules : []
  const byId: Record<string, WafRuleValue> = {}
  for (const rule of serverRules) {
    if (rule && rule.id) byId[String(rule.id)] = rule
  }
  const rules = WAF_BUILTIN_RULES.map((builtin) => {
    const stored = byId[builtin.id]
    return {
      id: builtin.id,
      name: stored && stored.name ? String(stored.name) : builtin.name,
      target: stored && stored.target ? String(stored.target) : builtin.target,
      pattern: stored && typeof stored.pattern === 'string' ? stored.pattern : '',
      enabled: stored ? stored.enabled !== false : true,
    }
  })
  const custom = Array.isArray(src.custom_rules) ? src.custom_rules : []
  const exempt = Array.isArray(src.exempt_uris) ? src.exempt_uris : []
  return {
    enabled: src.enabled === true,
    rate: {
      enabled: rate.enabled !== false,
      rps: wafNumberText(rate.rps, 20),
      burst: wafNumberText(rate.burst, 40),
      conn: wafNumberText(rate.conn, 50),
    },
    allow_methods: Array.isArray(src.allow_methods)
      ? src.allow_methods.map((method) => String(method))
      : defaults.allow_methods.slice(),
    block_empty_ua: src.block_empty_ua !== false,
    blocked_uas: wafLinesText(src.blocked_uas),
    sensitive_paths: wafLinesText(src.sensitive_paths),
    blocked_exts: wafLinesText(src.blocked_exts),
    rules,
    custom_rules: custom.map((rule, index) => ({
      id: rule && rule.id ? String(rule.id) : 'custom-' + (index + 1),
      name: rule && rule.name ? String(rule.name) : '',
      target: rule && rule.target === 'uri' ? 'uri' : 'args',
      pattern: rule && typeof rule.pattern === 'string' ? rule.pattern : '',
      enabled: rule ? rule.enabled !== false : true,
    })),
    exemptions: exempt.map((entry) => ({
      host: String((entry && entry.host) ?? ''),
      path: String((entry && entry.path) ?? ''),
      match_kind: entry && entry.match_kind === 'prefix' ? 'prefix' : 'exact',
    })),
    ip_whitelist: wafLinesText(src.ip_whitelist),
    ip_blacklist: wafLinesText(src.ip_blacklist),
    http: {
      body_timeout: wafNumberText(http.body_timeout, 30),
      header_timeout: wafNumberText(http.header_timeout, 30),
      max_body_bytes: wafNumberText(http.max_body_bytes, defaults.http.max_body_bytes),
    },
    block_log_max_bytes: wafNumberText(src.block_log_max_bytes, WAF_BLOCK_LOG_DEFAULT_BYTES),
    block_log_keep: wafNumberText(src.block_log_keep, WAF_BLOCK_LOG_DEFAULT_KEEP),
  }
}

/**
 * 表单 → PUT /api/waf/settings 的完整请求体（字段顺序与 WafSettings 一致）。
 * 必须是全量：服务端结构体带 `#[serde(default)]`，只提交变化项会把没提交的
 * 字段静默重置成默认值。
 */
export function wafFormToSettings(form: WafForm | null | undefined): WafSettingsPayload {
  const value = form || defaultWafSettings()
  const rate = value.rate || {}
  const http = value.http || {}
  return {
    enabled: value.enabled === true,
    rate: {
      enabled: rate.enabled !== false,
      rps: wafToInt(rate.rps),
      burst: wafToInt(rate.burst),
      conn: wafToInt(rate.conn),
    },
    allow_methods: (Array.isArray(value.allow_methods) ? value.allow_methods : []).map((method) => String(method)),
    block_empty_ua: value.block_empty_ua !== false,
    blocked_uas: wafSplitLines(value.blocked_uas),
    sensitive_paths: wafSplitLines(value.sensitive_paths),
    blocked_exts: wafSplitLines(value.blocked_exts),
    rules: (Array.isArray(value.rules) ? value.rules : []).map((rule) => ({
      id: String(rule.id || ''),
      name: String(rule.name || ''),
      target: rule.target || 'args',
      pattern: typeof rule.pattern === 'string' ? rule.pattern : '',
      enabled: rule.enabled !== false,
    })),
    custom_rules: (Array.isArray(value.custom_rules) ? value.custom_rules : []).map((rule, index) => ({
      id: String(rule.id || 'custom-' + (index + 1)),
      name: String(rule.name || ''),
      target: rule.target === 'uri' ? 'uri' : 'args',
      pattern: typeof rule.pattern === 'string' ? rule.pattern : '',
      enabled: rule.enabled !== false,
    })),
    exempt_uris: (Array.isArray(value.exemptions) ? value.exemptions : []).map((entry) => ({
      host: String(entry.host || '').trim(),
      path: String(entry.path || '').trim(),
      match_kind: entry.match_kind === 'prefix' ? 'prefix' : 'exact',
    })),
    ip_whitelist: wafSplitLines(value.ip_whitelist),
    ip_blacklist: wafSplitLines(value.ip_blacklist),
    http: {
      body_timeout: wafToInt(http.body_timeout),
      header_timeout: wafToInt(http.header_timeout),
      max_body_bytes: wafToInt(http.max_body_bytes),
    },
    block_log_max_bytes: wafToInt(value.block_log_max_bytes),
    block_log_keep: wafToInt(value.block_log_keep),
  }
}

/* ============================================================
 * 校验
 * ============================================================ */

function wafRangeError(value: unknown, min: number, max: number, label: string): string | null {
  const text = String(value === null || value === undefined ? '' : value).trim()
  if (!text) return '请输入' + label
  if (!/^\d+$/.test(text)) return label + ' 必须是整数'
  const number = Number(text)
  if (number < min || number > max) return label + ' 必须在 ' + min + '–' + max + ' 之间'
  return null
}

function wafLineLengthError(text: unknown, label: string): string | null {
  const lines = wafSplitLines(text)
  for (let index = 0; index < lines.length; index += 1) {
    if (lines[index].length > WAF_MAX_PATTERN) {
      return label + '第 ' + (index + 1) + ' 行超过 ' + WAF_MAX_PATTERN + ' 字符'
    }
  }
  return null
}

/** 误报豁免逐行校验，镜像 zaobot_waf::check_exempt_host / check_exempt_path。 */
function collectExemptionErrors(rows: WafExemptionForm[], errors: Record<string, string>) {
  if (rows.length > WAF_MAX_EXEMPTIONS) {
    errors.exemptions = '误报豁免最多 ' + WAF_MAX_EXEMPTIONS + ' 条'
  }
  const pathMessage = '路径必须以 / 开头，且不能包含空白、? # " ; { } \\ %'
  const seen = new Set<string>()
  rows.forEach((entry, index) => {
    const host = String(entry && entry.host ? entry.host : '').trim()
    const path = String(entry && entry.path ? entry.path : '').trim()
    const kind: WafUriMatch = entry && entry.match_kind === 'prefix' ? 'prefix' : 'exact'

    if (host !== '') {
      const bad = host.length > WAF_MAX_EXEMPT_HOST
        || !/^[a-z0-9.-]+$/.test(host)
        || host.startsWith('.')
        || host.endsWith('.')
        || host.includes('..')
      if (bad) errors['exemptions.' + index + '.host'] = '站点必须是小写域名（a-z、0-9、.、-）'
    }

    if (path === '') {
      errors['exemptions.' + index + '.path'] = '路径不能为空'
    } else if (!path.startsWith('/')) {
      errors['exemptions.' + index + '.path'] = pathMessage
    } else if (path.length > WAF_MAX_EXEMPT_PATH) {
      errors['exemptions.' + index + '.path'] = '路径不能超过 ' + WAF_MAX_EXEMPT_PATH + ' 字符'
    } else if (!/^[\x21-\x7E]+$/.test(path) || /[?#";{}\\%]/.test(path)) {
      errors['exemptions.' + index + '.path'] = pathMessage
    } else if (kind === 'prefix' && path === '/') {
      errors['exemptions.' + index + '.path'] = '前缀匹配不能是根路径 /（那等于整站关闭 WAF）'
    }

    const key = host + '\n' + path + '\n' + kind
    if (seen.has(key)) {
      errors['exemptions.' + index + '.path'] = '与前面的豁免重复'
    }
    seen.add(key)
  })
}

/* IPv4 / IPv6 的明显错误判断，与 v1 相同。 */
function validIPv4(address: string): boolean {
  const parts = address.split('.')
  if (parts.length !== 4) return false
  return parts.every((part) => /^\d{1,3}$/.test(part) && Number(part) <= 255)
}

function validIPv6(address: string): boolean {
  if (!address.includes(':')) return false
  if (!/^[0-9a-fA-F:]+$/.test(address)) return false
  if (address.includes(':::')) return false
  if (address.split('::').length - 1 > 1) return false
  const groups = address.split('::').join(':').split(':').filter(Boolean)
  if (groups.length > 8) return false
  return groups.every((group) => group.length <= 4)
}

/** 单个 IP / CIDR 的明显错误；null 表示通过。 */
export function wafIpError(value: unknown): string | null {
  const text = String(value === null || value === undefined ? '' : value).trim()
  if (text === '') return '不能为空'
  const parts = text.split('/')
  if (parts.length > 2) return '只能写一个 IP 或 CIDR'
  const address = parts[0]
  const prefix = parts.length === 2 ? parts[1] : null
  if (prefix !== null && !/^\d{1,3}$/.test(prefix)) return '网段前缀必须是整数'

  if (/^[0-9.]+$/.test(address)) {
    if (!validIPv4(address) || address.split('.').length !== 4) return 'IPv4 地址格式不正确'
    if (prefix !== null && Number(prefix) > 32) return 'IPv4 网段前缀必须在 0–32 之间'
    return null
  }
  if (!validIPv6(address)) return '不是合法的 IP 或 CIDR'
  if (prefix !== null && Number(prefix) > 128) return 'IPv6 网段前缀必须在 0–128 之间'
  return null
}

/** fail2ban 只收单个 IP，不接受 CIDR。 */
export function wafBanIpError(value: unknown): string | null {
  const text = String(value === null || value === undefined ? '' : value).trim()
  if (text === '') return '请输入要封禁的 IP'
  if (text.includes('/')) return '只能封禁单个 IP，不能写网段'
  return wafIpError(text)
}

/** 名单文本的校验结果：{ entries, error }。第一条错误足够指导修正。 */
export function validateIpList(text: unknown): { entries: string[]; error: string | null } {
  const entries = wafSplitLines(text)
  if (entries.length > WAF_MAX_IP_ENTRIES) {
    return { entries, error: '最多 ' + WAF_MAX_IP_ENTRIES + ' 条，当前 ' + entries.length + ' 条' }
  }
  for (let index = 0; index < entries.length; index += 1) {
    const error = wafIpError(entries[index])
    if (error) return { entries, error: '第 ' + (index + 1) + ' 行：' + error }
  }
  return { entries, error: null }
}

export interface WafValidation {
  valid: boolean
  errors: Record<string, string>
  payload: WafSettingsPayload | null
}

/**
 * 表单的明显校验。最终以后端 validate() 为准；这里只挡数字范围、每行长度、
 * 空方法与空模式这些不用请求就能说的错。
 */
export function validateWafForm(form: WafForm | null | undefined): WafValidation {
  const value: WafForm = form || defaultWafSettings()
  const errors: Record<string, string> = {}
  const rate = value.rate || { enabled: true, rps: '', burst: '', conn: '' }
  const http = value.http || { body_timeout: '', header_timeout: '', max_body_bytes: '' }

  const rps = wafRangeError(rate.rps, 1, 10000, 'rps')
  if (rps) errors['rate.rps'] = rps
  const burst = wafRangeError(rate.burst, 0, 10000, 'burst')
  if (burst) errors['rate.burst'] = burst
  const conn = wafRangeError(rate.conn, 0, 1000, 'conn')
  if (conn) errors['rate.conn'] = conn

  if (!Array.isArray(value.allow_methods) || value.allow_methods.length === 0) {
    errors.allow_methods = '至少要允许一种 HTTP 方法'
  }

  const ua = wafLineLengthError(value.blocked_uas, 'UA 黑名单')
  if (ua) errors.blocked_uas = ua
  const paths = wafLineLengthError(value.sensitive_paths, '敏感路径')
  if (paths) errors.sensitive_paths = paths
  const exts = wafLineLengthError(value.blocked_exts, '危险扩展名')
  if (exts) errors.blocked_exts = exts

  const custom = Array.isArray(value.custom_rules) ? value.custom_rules : []
  if (custom.length > WAF_MAX_CUSTOM_RULES) {
    errors.custom_rules = '自定义规则最多 ' + WAF_MAX_CUSTOM_RULES + ' 条'
  }
  custom.forEach((rule, index) => {
    const pattern = String(rule && rule.pattern ? rule.pattern : '')
    if (pattern.trim() === '') {
      errors['custom_rules.' + index + '.pattern'] = '模式不能为空'
    } else if (pattern.length > WAF_MAX_PATTERN) {
      errors['custom_rules.' + index + '.pattern'] = '模式超过 ' + WAF_MAX_PATTERN + ' 字符'
    }
  })

  collectExemptionErrors(Array.isArray(value.exemptions) ? value.exemptions : [], errors)

  const whitelist = validateIpList(value.ip_whitelist)
  if (whitelist.error) errors.ip_whitelist = whitelist.error
  const blacklist = validateIpList(value.ip_blacklist)
  if (blacklist.error) errors.ip_blacklist = blacklist.error

  const body = wafRangeError(http.body_timeout, 5, 120, '请求体超时')
  if (body) errors['http.body_timeout'] = body
  const header = wafRangeError(http.header_timeout, 5, 120, '请求头超时')
  if (header) errors['http.header_timeout'] = header
  const maxBody = wafRangeError(http.max_body_bytes, 1024, 100 * 1024 * 1024, '最大请求体')
  if (maxBody) errors['http.max_body_bytes'] = maxBody

  const logMax = wafRangeError(value.block_log_max_bytes, WAF_BLOCK_LOG_MIN_BYTES, WAF_BLOCK_LOG_MAX_BYTES, '拦截日志上限')
  if (logMax) errors.block_log_max_bytes = logMax
  const logKeep = wafRangeError(value.block_log_keep, 1, WAF_BLOCK_LOG_MAX_KEEP, '保留份数')
  if (logKeep) errors.block_log_keep = logKeep

  const valid = Object.keys(errors).length === 0
  return { valid, errors, payload: valid ? wafFormToSettings(value) : null }
}

/** 启用的内置规则 + 启用的自定义规则（有模式的）。 */
export function wafEnabledRuleCount(form: WafForm | null | undefined): number {
  if (!form) return 0
  const rules = Array.isArray(form.rules)
    ? form.rules.filter((rule) => rule && rule.enabled !== false).length
    : 0
  const custom = Array.isArray(form.custom_rules)
    ? form.custom_rules.filter((rule) => rule && rule.enabled !== false && String(rule.pattern || '').trim() !== '').length
    : 0
  return rules + custom
}

export function wafIpCount(form: WafForm | null | undefined): number {
  if (!form) return 0
  return wafSplitLines(form.ip_whitelist).length + wafSplitLines(form.ip_blacklist).length
}

export function wafListCounts(form: WafForm | null | undefined): { whitelist: number; blacklist: number; total: number } {
  const whitelist = wafSplitLines(form && form.ip_whitelist).length
  const blacklist = wafSplitLines(form && form.ip_blacklist).length
  return { whitelist, blacklist, total: whitelist + blacklist }
}

/** 保存并应用 / 应用前的确认文案：规则数、IP 数、限流开关，以及 reload nginx。 */
export function wafApplyConfirmText(form: WafForm | null | undefined): string {
  const limit = form && form.rate && form.rate.enabled !== false ? '限流已开启' : '限流已关闭'
  return '将写入 ' + wafEnabledRuleCount(form) + ' 条启用规则、' + wafIpCount(form)
    + ' 条 IP 名单（' + limit + '），并 reload nginx。'
}

/* ============================================================
 * 表单编辑（纯函数，返回新对象）
 * ============================================================ */

export function patchWafRate(form: WafForm, patch: Partial<WafForm['rate']>): WafForm {
  return { ...form, rate: { ...form.rate, ...patch } }
}

export function patchWafHttp(form: WafForm, patch: Partial<WafForm['http']>): WafForm {
  return { ...form, http: { ...form.http, ...patch } }
}

export function toggleWafMethod(form: WafForm, method: string, checked: boolean): WafForm {
  const name = String(method || '')
  const current = Array.isArray(form.allow_methods) ? form.allow_methods.slice() : []
  const has = current.some((item) => item.toUpperCase() === name.toUpperCase())
  let next: string[]
  if (checked && !has) next = current.concat(name)
  else if (!checked && has) next = current.filter((item) => item.toUpperCase() !== name.toUpperCase())
  else next = current
  return { ...form, allow_methods: next }
}

export function toggleWafBuiltinRule(form: WafForm, id: string, checked: boolean): WafForm {
  return {
    ...form,
    rules: form.rules.map((rule) => (rule.id === id ? { ...rule, enabled: checked === true } : rule)),
  }
}

export function nextCustomRuleId(rules: WafCustomRuleForm[]): string {
  let index = rules.length + 1
  let id = 'custom-' + index
  const used = new Set(rules.map((rule) => rule.id))
  while (used.has(id)) {
    index += 1
    id = 'custom-' + index
  }
  return id
}

export function addWafCustomRule(form: WafForm): { form: WafForm; rule: WafCustomRuleForm | null; limit: boolean } {
  if (form.custom_rules.length >= WAF_MAX_CUSTOM_RULES) return { form, rule: null, limit: true }
  const row: WafCustomRuleForm = {
    id: nextCustomRuleId(form.custom_rules),
    name: '',
    target: 'args',
    pattern: '',
    enabled: true,
  }
  return { form: { ...form, custom_rules: form.custom_rules.concat(row) }, rule: row, limit: false }
}

export function updateWafCustomRule(form: WafForm, index: number, patch: Partial<WafCustomRuleForm>): WafForm {
  const rows = form.custom_rules.slice()
  if (!rows[index]) return form
  rows[index] = { ...rows[index], ...patch }
  return { ...form, custom_rules: rows }
}

export function removeWafCustomRule(form: WafForm, index: number): WafForm {
  return { ...form, custom_rules: form.custom_rules.filter((_rule, at) => at !== index) }
}

/** 达到上限时原样返回（同一对象），调用方靠 count 判断按钮是否可点。 */
export function addWafExemption(form: WafForm): WafForm {
  const rows = Array.isArray(form.exemptions) ? form.exemptions : []
  if (rows.length >= WAF_MAX_EXEMPTIONS) return form
  return {
    ...form,
    exemptions: rows.concat({ host: '', path: '', match_kind: 'exact' }),
  }
}

export function updateWafExemption(
  form: WafForm,
  index: number,
  patch: Partial<WafExemptionForm>,
): WafForm {
  const rows = Array.isArray(form.exemptions) ? form.exemptions.slice() : []
  if (!rows[index]) return form
  rows[index] = { ...rows[index], ...patch }
  return { ...form, exemptions: rows }
}

export function removeWafExemption(form: WafForm, index: number): WafForm {
  const rows = Array.isArray(form.exemptions) ? form.exemptions : []
  return { ...form, exemptions: rows.filter((_row, at) => at !== index) }
}

export function wafExemptionCount(form: WafForm | null | undefined): number {
  return form && Array.isArray(form.exemptions) ? form.exemptions.length : 0
}

/* ============================================================
 * 统计 / 覆盖 / fail2ban / 日志
 * ============================================================ */

export function wafProtectedSites(status: WafStatusResponse | null | undefined): string[] {
  const coverage = status && status.coverage ? status.coverage : {}
  const list = Array.isArray(coverage.protected) ? coverage.protected : []
  return list.map((item) => String(item))
}

export interface WafUnprotectedSite {
  domain: string
  file: string
  missing: string
}

export function wafUnprotectedSites(status: WafStatusResponse | null | undefined): WafUnprotectedSite[] {
  const coverage = status && status.coverage ? status.coverage : {}
  const list = Array.isArray(coverage.unprotected) ? coverage.unprotected : []
  return list.map((item) => {
    if (item && typeof item === 'object') {
      const row = item as Record<string, unknown>
      return {
        domain: String(row.domain || row.name || '—'),
        file: row.file ? String(row.file) : '',
        missing: row.missing ? String(row.missing) : '',
      }
    }
    return { domain: String(item), file: '', missing: '' }
  })
}

export function wafStatCards(status: WafStatusResponse | null | undefined, stats: WafStats | null | undefined) {
  const data = stats && typeof stats === 'object' ? stats : {}
  const number = (value: unknown) => (value === null || value === undefined || value === '' ? 0 : value)
  return [
    { key: 'today', label: '今日拦截', value: number(data.today) },
    { key: 'total', label: '累计拦截', value: number(data.total) },
    { key: 'hour', label: '最近 1 小时', value: number(data.last_hour) },
    { key: 'sites', label: '受保护站点数', value: wafProtectedSites(status).length },
  ]
}

/** 固定 24 桶：末尾是当前小时。缺桶补 0，多的截掉，界面永远画 24 根。 */
export function wafTrend24h(stats: WafStats | null | undefined): number[] {
  const raw = stats && Array.isArray(stats.trend_24h) ? stats.trend_24h : []
  const out: number[] = []
  for (let index = 0; index < 24; index += 1) {
    const value = Number(raw[index])
    out.push(Number.isFinite(value) && value > 0 ? value : 0)
  }
  return out
}

export function wafTrendLabel(index: number): string {
  return index === 23 ? '当前小时' : 23 - index + ' 小时前'
}

export interface WafTrendRow {
  index: number
  label: string
  short: string
  count: number
}

export function wafTrendRows(stats: WafStats | null | undefined): WafTrendRow[] {
  return wafTrend24h(stats).map((count, index) => ({
    index,
    label: wafTrendLabel(index),
    short: index === 23 ? '现在' : '-' + (23 - index) + 'h',
    count,
  }))
}

function wafPairs(list: unknown, keyName: 'rule' | 'ip'): Array<Record<string, string | number>> {
  if (!Array.isArray(list)) return []
  return list
    .map((item) => {
      if (Array.isArray(item)) {
        return { [keyName]: String(item[0] == null ? '' : item[0]), count: Number(item[1]) || 0 }
      }
      if (item && typeof item === 'object') {
        const row = item as Record<string, unknown>
        return {
          [keyName]: String(row.name || row.rule || row.ip || ''),
          count: Number(row.count) || 0,
        }
      }
      return { [keyName]: String(item), count: 0 }
    })
    .filter((item) => item[keyName] !== '')
}

export function wafRuleDist(stats: WafStats | null | undefined): Array<{ rule: string; count: number; label: string }> {
  return wafPairs(stats && stats.by_rule, 'rule').map((item) => ({
    rule: String(item.rule),
    count: Number(item.count) || 0,
    label: wafRuleLabel(item.rule),
  }))
}

export function wafTopIps(stats: WafStats | null | undefined): Array<{ ip: string; count: number }> {
  return wafPairs(stats && stats.top_ips, 'ip')
    .slice(0, 10)
    .map((item) => ({ ip: String(item.ip), count: Number(item.count) || 0 }))
}

export interface WafPathHit {
  host: string
  path: string
  rule: string
  count: number
  label: string
}

/** 归一化 top_paths：只认对象数组，缺站点/路径的条目跳过；最多 10 条。 */
export function wafTopPaths(stats: WafStats | null | undefined): WafPathHit[] {
  const raw = stats && Array.isArray(stats.top_paths) ? stats.top_paths : []
  const rows: WafPathHit[] = []
  for (const item of raw) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue
    const row = item as Record<string, unknown>
    const host = String(row.host == null ? '' : row.host).trim()
    const path = String(row.path == null ? '' : row.path).trim()
    if (host === '' || path === '') continue
    const rule = String(row.rule == null ? '' : row.rule)
    const value = Number(row.count)
    const count = Number.isInteger(value) && value >= 0 ? value : 0
    rows.push({ host, path, rule, count, label: wafRuleLabel(rule) })
    if (rows.length === 10) break
  }
  return rows
}

export function wafFail2ban(status: WafStatusResponse | null | undefined): WafFail2ban | null {
  return status && status.fail2ban ? status.fail2ban : null
}

export function wafBanJail(status: WafStatusResponse | null | undefined): F2bJail | null {
  const f2b = wafFail2ban(status)
  return f2b && f2b.jails && f2b.jails.waf ? f2b.jails.waf : null
}

export function wafJailEnabled(status: WafStatusResponse | null | undefined): boolean {
  const jail = wafBanJail(status)
  return Boolean(jail && jail.enabled === true)
}

export function wafBannedIps(status: WafStatusResponse | null | undefined): string[] {
  const f2b = wafFail2ban(status)
  const list = f2b && f2b.banned && Array.isArray(f2b.banned.waf) ? f2b.banned.waf : []
  return list.map((ip) => String(ip))
}

export function wafLogEmptyText(status: WafStatusResponse | null | undefined): string {
  return status && status.applied === true ? WAF_LOG_EMPTY : WAF_LOG_NO_FILE
}

export function truncateUa(value: unknown, max = 56): string {
  const text = String(value === null || value === undefined ? '' : value)
  if (text.length <= max) return text
  return text.slice(0, Math.max(1, max - 1)) + '…'
}

/* ============================================================
 * 日志筛选
 * ============================================================ */

export const WAF_LOG_DEFAULT_LINES = '200'
export const WAF_LOG_LINE_OPTIONS = [
  { value: '200', label: '200' },
  { value: '500', label: '500' },
  { value: '1000', label: '1000' },
] as const

export const WAF_LOG_STATUS_OPTIONS = [
  { value: '', label: '全部状态' },
  { value: '403', label: '403' },
  { value: '4xx', label: '4xx' },
  { value: '5xx', label: '5xx' },
] as const

export interface WafLogFilters {
  lines: string
  rule: string
  ip: string
  status: string
}

export function defaultWafLogFilters(): WafLogFilters {
  return { lines: WAF_LOG_DEFAULT_LINES, rule: '', ip: '', status: '' }
}

export function normalizeWafLogFilters(value: Partial<WafLogFilters> | null | undefined): WafLogFilters {
  const source = value || {}
  const lines = WAF_LOG_LINE_OPTIONS.some((option) => option.value === String(source.lines))
    ? String(source.lines)
    : WAF_LOG_DEFAULT_LINES
  return {
    lines,
    rule: String(source.rule || ''),
    ip: String(source.ip || '').trim(),
    status: WAF_LOG_STATUS_OPTIONS.some((option) => option.value === String(source.status || ''))
      ? String(source.status || '')
      : '',
  }
}

/** 状态筛选只作用于当前读到的行；空值全部通过。 */
export function wafLogStatusMatch(status: unknown, filter: string): boolean {
  if (!filter) return true
  const code = Number(status)
  if (!Number.isFinite(code)) return false
  if (filter === '403') return code === 403
  if (filter === '4xx') return code >= 400 && code < 500
  if (filter === '5xx') return code >= 500 && code < 600
  return true
}

export function wafLogRuleOptions(settings: WafSettings | null | undefined) {
  const options: Array<{ value: string; label: string }> = [{ value: '', label: '全部规则' }]
  for (const [value, label] of Object.entries(WAF_RULE_LABELS)) options.push({ value, label })
  const custom = settings && Array.isArray(settings.custom_rules) ? settings.custom_rules : []
  for (const rule of custom) {
    if (rule && rule.name) options.push({ value: rule.name, label: rule.name })
  }
  return options
}

/* ============================================================
 * 查询钩子
 * ============================================================ */

export const WAF_LOG_POLL_MS = 15000
export const WAF_STATUS_KEY = ['waf', 'status'] as const
export const WAF_STATS_KEY = ['waf', 'stats'] as const
export const wafLogsKey = (filters: WafLogFilters) =>
  ['waf', 'logs', filters.lines, filters.rule, filters.ip] as const

/** WAF 状态。只在 WAF 页签挂载时请求；不轮询（v1 同样只在动作后刷新）。 */
export function useWafStatus(active = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: WAF_STATUS_KEY,
    queryFn: () => api.get<WafStatusResponse>('/waf'),
    enabled: status === 'authed' && active,
    placeholderData: keepPreviousData,
    staleTime: 0,
  })
}

/** 拦截统计。只有已纳管 nginx 才取；挂载一次，手动刷新（v1 同）。 */
export function useWafStats(active: boolean, adopted: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: WAF_STATS_KEY,
    queryFn: () => api.get<WafStats>('/waf/stats'),
    enabled: status === 'authed' && active && adopted,
    placeholderData: keepPreviousData,
    staleTime: Infinity,
    refetchInterval: false,
  })
}

/**
 * 拦截日志。15 秒可见轮询（v1 POLL_MS），筛选条件进入 query key；
 * 只有在「拦截日志」二级页签可见且 WAF 页签存在时请求。
 */
export function useWafLogs(filters: WafLogFilters, active: boolean) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(WAF_LOG_POLL_MS)
  const query = useQuery({
    queryKey: wafLogsKey(filters),
    queryFn: () => api.get<WafLogsResponse>('/waf/logs', {
      query: {
        lines: Number(filters.lines) || 200,
        rule: filters.rule || undefined,
        ip: filters.ip ? String(filters.ip).trim() || undefined : undefined,
      },
    }),
    enabled: status === 'authed' && active,
    placeholderData: keepPreviousData,
    staleTime: 0,
    refetchInterval: interval,
  })
  /* refetch() 不受 enabled 约束：切走「拦截日志」后页面重新可见，也不能
   * 偷偷补拉一次。只有页签可见时才把可见性补拉接到查询上。 */
  const refetchIfVisible = useCallback(() => {
    if (active) void query.refetch()
  }, [active, query.refetch])
  useVisibilityRefetch(refetchIfVisible)
  return query
}

/** 响应可能是 `{run}`，也可能直接是 run（v1 `wafRunOf` 同义）。 */
export function wafRunOf<T extends { run?: unknown } | null | undefined>(data: T): unknown {
  return data && typeof data === 'object' && 'run' in data ? data.run : data
}