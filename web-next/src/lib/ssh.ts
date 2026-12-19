/* SSH 安全与防爆破数据层（F-06c）。
 *
 * 判据来自 v1 `crates/server/web/js/pages/security/ssh.js` 与 store.js：
 * 1. 状态只读 GET /api/ssh/status；四个写动作（改端口 / 加固 / 加钥匙 / 删钥匙）
 *    全部走内置剧本，页面不拼 sshd/文件命令；
 * 2. 加固只提交与「生效值」不同的项；unset 按 OpenSSH 默认值作为基线；
 * 3. 关闭密码登录且 root 没有公钥时前端先拒绝；密码已关时最后一把钥匙不能删；
 * 4. 防爆破两套 jail（sshd / waf）共用 GET /api/fail2ban；状态与参数只在
 *    挂载/手动刷新/写后刷新，封禁列表 15 秒可见轮询；面板维护的信任 IP
 *    （trusted_ips）与状态同源，保存走 fail2ban_trusted 剧本；
 * 5. WAF jail 首次启用默认 20/5/60，sshd 5/10/120（与 fail2ban_enable 剧本一致）；
 * 6. SSH 来源白名单与状态同源（allowed_sources），保存走 ssh_harden 的
 *    allowed_sources（换行分隔；空列表发哨兵 `none` 清空，空串表示不改）；
 *    它与 fail2ban 信任 IP 语义相反：信任 IP 只豁免封禁，来源白名单真的限制
 *    SSH 登录来源。 */

import { useCallback } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

/* ============================================================
 * SSH 状态
 * ============================================================ */

export const SSH_PORT_ALT = 22
export const SSH_PORT_MIN = 1024
export const SSH_PORT_MAX = 65535

/** 返回 null 表示通过。22 是 OpenSSH 默认值，单独放行；其余从 1024 起。 */
export function sshPortError(value: unknown): string | null {
  const text = String(value == null ? '' : value).trim()
  if (!text) return '请输入端口'
  if (!/^\d+$/.test(text)) return '端口必须是整数'
  const port = Number(text)
  if (port === SSH_PORT_ALT) return null
  if (port >= SSH_PORT_MIN && port <= SSH_PORT_MAX) return null
  return '端口只能是 22 或 1024–65535'
}

/**
 * 公钥只显示前 12 与后 12 个字符，中间省略。
 * 24 个字符以内的行已经能一眼看全，不截。后端给的是整行原文。
 */
export function truncateKey(line: unknown): string {
  const text = String(line == null ? '' : line).trim()
  if (text.length <= 24) return text
  return text.slice(0, 12) + '…' + text.slice(-12)
}

/** 公钥类型：整行第一个空白分隔的字段。 */
export function keyType(line: unknown): string {
  const text = String(line == null ? '' : line).trim()
  if (!text) return ''
  return text.split(/\s+/)[0]
}

/** 只挡明显错误；长度与控制字符的最终判据在后端。 */
export function pubkeyError(value: unknown): string | null {
  const text = String(value == null ? '' : value).trim()
  if (!text) return '粘贴一整行公钥'
  if (/[\r\n]/.test(text)) return '公钥只能是一行'
  if (/[\u0000-\u001f\u007f]/.test(text)) return '公钥里不能有控制字符'
  if (!/^(ssh-|ecdsa-sha2-|sk-)/.test(text)) {
    return '公钥必须以 ssh-、ecdsa-sha2- 或 sk- 开头'
  }
  if (text.length > 4096) return '公钥太长（超过 4096 字符）'
  return null
}

export function rootLoginText(value: unknown): string {
  const text = String(value == null ? '' : value)
  if (text === 'yes') return '允许'
  if (text === 'no') return '禁止'
  /* OpenSSH 的 sshd -T 把 prohibit-password 规整成 without-password；两者同义。 */
  if (text === 'prohibit-password' || text === 'without-password') return 'prohibit-password'
  return '未设置'
}

export function authStateText(value: unknown): string {
  const text = String(value == null ? '' : value)
  if (text === 'yes') return '已开启'
  if (text === 'no') return '已关闭'
  return '未设置'
}

export interface HardenField {
  key: 'permit_root_login' | 'password_authentication' | 'pubkey_authentication'
  label: string
  fallback: string
  options: ReadonlyArray<{ value: string; label: string }>
}

/**
 * 加固表单的三个字段。fallback 是 OpenSSH 的生效默认值：
 * `sshd -T` 正常时后端直接给生效值；只有回退到 config 解析时才会出现 unset，
 * 这时以默认值为初始值，用户不碰它就不会被当成变化提交。
 */
export const HARDEN_FIELDS: readonly HardenField[] = [
  {
    key: 'permit_root_login',
    label: 'root 登录',
    fallback: 'prohibit-password',
    options: [
      { value: 'prohibit-password', label: 'prohibit-password（仅密钥）' },
      { value: 'yes', label: 'yes（允许）' },
      { value: 'no', label: 'no（禁止）' },
    ],
  },
  {
    key: 'password_authentication',
    label: '密码登录',
    fallback: 'yes',
    options: [
      { value: 'yes', label: 'yes（开启）' },
      { value: 'no', label: 'no（关闭）' },
    ],
  },
  {
    key: 'pubkey_authentication',
    label: '公钥登录',
    fallback: 'yes',
    options: [
      { value: 'yes', label: 'yes（开启）' },
      { value: 'no', label: 'no（关闭）' },
    ],
  },
]

export interface SshStatus {
  service?: string
  port?: number
  permit_root_login?: string
  password_authentication?: string
  pubkey_authentication?: string
  config_file?: string
  dropin_used?: boolean
  keys?: string[]
  /** root 的 authorized_keys 读取失败原因（权限不足、软链、内容损坏等）。
   * 读取正常时为 null/缺失；失败时 keys 为空，但不影响状态接口的其余字段。 */
  keys_error?: string | null
  /** 面板维护的 SSH 来源白名单（写入面板 drop-in 的 CIDR 列表）。
   * 只包含面板自己的记录，不合并主机上的 AllowUsers/AllowGroups；缺失时按空列表。 */
  allowed_sources?: string[]
  source?: string
}

export interface SshStatusResponse {
  item?: SshStatus
}

/** 系统账号（GET /ssh/users）：root 与 UID ≥ 1000 的普通用户。 */
export interface SshUser {
  name?: string
  uid?: number
  gid?: number
  home?: string
}

export interface SshUsersResponse {
  items?: SshUser[]
}

export interface SshKeysResponse {
  user?: string
  keys?: string[]
}

export type HardenValues = Record<HardenField['key'], string>

function optionValid(field: HardenField, value: string): boolean {
  return field.options.some((option) => option.value === value)
}

/** 生效值的快照。只用于算差集，不是要提交的值。 */
export function hardenBaseline(item: SshStatus | null | undefined): HardenValues {
  const source = (item || {}) as Record<string, unknown>
  const baseline = {} as HardenValues
  for (const field of HARDEN_FIELDS) {
    const value = String(source[field.key] == null ? '' : source[field.key])
    baseline[field.key] = optionValid(field, value) ? value : field.fallback
  }
  return baseline
}

export interface HardenChange {
  key: HardenField['key']
  label: string
  from: string
  to: string
}

/** 只提交发生变化的项。比较的是「生效值」而不是「配置里有没有写」。 */
export function hardenChanges(
  baseline: HardenValues | null | undefined,
  values: HardenValues | null | undefined,
): HardenChange[] {
  const base = baseline || ({} as HardenValues)
  const next = values || ({} as HardenValues)
  return HARDEN_FIELDS.filter((field) => next[field.key] !== base[field.key]).map((field) => ({
    key: field.key,
    label: field.label,
    from: base[field.key],
    to: next[field.key],
  }))
}

export function hardenChangeText(changes: HardenChange[]): string {
  return (Array.isArray(changes) ? changes : [])
    .map((change) => change.label + '：' + change.from + ' → ' + change.to)
    .join('；')
}

export function hardenParams(changes: HardenChange[]): Record<string, string> {
  const params: Record<string, string> = {}
  for (const change of Array.isArray(changes) ? changes : []) params[change.key] = change.to
  return params
}

/** root 的 authorized_keys 是否为空。密码登录不能在没有公钥时关闭。 */
export function noRootKeys(item: SshStatus | null | undefined): boolean {
  return !(item && Array.isArray(item.keys) && item.keys.length > 0)
}

/** 密码登录已关闭且只剩一把公钥时，删掉它等于永久失去 root 登录。 */
export function lastKeyLocked(item: SshStatus | null | undefined): boolean {
  return Boolean(
    item
      && Array.isArray(item.keys)
      && item.keys.length === 1
      && item.password_authentication === 'no',
  )
}

export function portConfirmText(port: number | string): string {
  return '新端口 ' + port + ' 会先加入防火墙放行；改完会 reload sshd；旧端口规则不自动删除。'
}

export function deleteKeyConfirmBody(item: SshStatus | null | undefined, index: number): string {
  const list = item && Array.isArray(item.keys) ? item.keys : []
  const key = list[index - 1]
  return '将删除 authorized_keys 的第 ' + index + ' 行'
    + (key ? '：' + truncateKey(key) : '')
    + '。删除后这把公钥不能再用于登录。'
}

/* ============================================================
 * SSH 来源 IP 白名单（ssh_harden 的 allowed_sources）
 * ============================================================ */

/** 与后端一致的上限：最多 50 条 IP/CIDR。 */
export const ALLOWED_SOURCES_MAX = 50

/** 面板维护的来源白名单（GET /ssh/status 的 allowed_sources）。
 * 只认字符串项，去空白与空串；缺失/异常形状按空列表。
 * 列表只包含面板 drop-in 里的记录，不合并主机自己的 AllowUsers/AllowGroups。 */
export function allowedSourcesList(item: SshStatus | null | undefined): string[] {
  const raw = item ? item.allowed_sources : null
  const list = Array.isArray(raw) ? raw : []
  return list
    .map((entry) => String(entry == null ? '' : entry).trim())
    .filter(Boolean)
}

/** 单个来源条目：IPv4 / IPv6，可带 `/前缀`。返回 null 表示通过。
 * 与 fail2ban 信任 IP 用同一套格式校验（只挡明显错误；最终判据在 ssh_harden）。 */
export function allowedSourceError(value: unknown): string | null {
  return trustedIpError(value)
}

/** 添加前的完整校验：格式 → 重复（忽略大小写）→ 数量上限。null 表示可以加入。 */
export function allowedSourceAddError(list: unknown, value: unknown): string | null {
  const text = String(value == null ? '' : value).trim()
  const format = allowedSourceError(text)
  if (format) return format
  const entries = Array.isArray(list) ? list : []
  if (entries.some((entry) => String(entry).trim().toLowerCase() === text.toLowerCase())) {
    return '这个地址已经在来源白名单里'
  }
  if (entries.length >= ALLOWED_SOURCES_MAX) {
    return '来源白名单最多 ' + ALLOWED_SOURCES_MAX + ' 条'
  }
  return null
}

/** ssh_harden 的 allowed_sources 参数值：非空按换行连接；空列表发哨兵 `none` 清空。
 * 后端把空串当作「不改」，因此不能用空串清空白名单。 */
export function allowedSourcesParam(sources: string[]): string {
  const list = (Array.isArray(sources) ? sources : [])
    .map((entry) => String(entry == null ? '' : entry).trim())
    .filter(Boolean)
  return list.length ? list.join('\n') : 'none'
}

/** 保存确认文案：空列表明确说明移除限制；非空强调只允许这些来源、与 fail2ban
 * 信任 IP 的语义相反，并说明 ssh_harden 的防失联回滚。 */
export function allowedSourcesConfirmBody(sources: string[]): string {
  const list = (Array.isArray(sources) ? sources : [])
    .map((entry) => String(entry == null ? '' : entry).trim())
    .filter(Boolean)
  if (!list.length) {
    return '将移除面板维护的 SSH 来源白名单：SSH 登录不再按来源地址限制，'
      + '所有能通过认证的来源都可以登录。这与 fail2ban 的信任 IP 是两回事。'
  }
  return '将只允许以下来源登录 SSH：' + list.join('、') + '；其他地址的连接会被 sshd 拒绝。'
    + '这不是 fail2ban 的信任 IP（信任 IP 只豁免封禁，不限制登录来源）。'
    + '保存沿用 ssh_harden 的防失联回滚：配置窗口内没有新的面板登录或 SSH 登录，'
    + '会自动恢复原配置（默认 600 秒）。'
}

/* ============================================================
 * fail2ban：两套 jail
 * ============================================================ */

export const F2B_POLL_MS = 15000

export interface F2bDefaults {
  maxretry: number
  findtime: number
  bantime: number
}

export interface F2bJailDefinition {
  key: 'sshd' | 'waf'
  label: string
  jailName: string
  defaults: F2bDefaults
  description: string
  enableHint: string
}

/** 与 `fail2ban_enable` 剧本的默认值一致：sshd 5/10/120，waf 20/5/60。 */
export const F2B_JAILS: readonly F2bJailDefinition[] = [
  {
    key: 'sshd',
    label: 'SSH 防爆破',
    jailName: 'zaobot-sshd',
    defaults: { maxretry: 5, findtime: 10, bantime: 120 },
    description: 'sshd 登录失败超过阈值时自动封禁来源 IP。',
    enableHint: '启用后写入面板自己的 00-zaobot-sshd.local，不影响其他 jail。',
  },
  {
    key: 'waf',
    label: 'WAF 自动封禁',
    jailName: 'zaobot-waf',
    defaults: { maxretry: 20, findtime: 5, bantime: 60 },
    description: '被 WAF 拦下的来源在重复触发后自动封禁。',
    enableHint: '启用后写入面板自己的 00-zaobot-waf.local，并读取 WAF 的 block.log。',
  },
]

/** sshd 的默认值常量（按 jail 取 defaults）。 */
export const F2B_DEFAULTS: F2bDefaults = F2B_JAILS[0].defaults

export function f2bJailDefinition(key: string): F2bJailDefinition {
  return F2B_JAILS.find((jail) => jail.key === key) || F2B_JAILS[0]
}

export const F2B_FIELDS = [
  { key: 'maxretry', label: '最大失败次数', min: 1, max: 100, unit: '次' },
  { key: 'findtime', label: '统计窗口', min: 1, max: 1440, unit: '分钟' },
  { key: 'bantime', label: '封禁时长', min: 1, max: 525600, unit: '分钟' },
] as const

export type F2bFieldKey = (typeof F2B_FIELDS)[number]['key']
export type F2bFormValues = Record<F2bFieldKey, string>

export interface F2bJail {
  enabled?: boolean
  maxretry?: unknown
  findtime?: unknown
  bantime?: unknown
  port?: unknown
  // —— 既有 TS 类型里缺、但后端一直在返回的两个字段 ——
  filter?: unknown
  backend?: unknown
  logpath?: unknown
  // —— C1-01 新增：健康状态与日志来源（全部可选，旧后端缺失时不得报错）——
  journalmatch?: string | null
  ignoreip?: string | null
  effective_journalmatch?: string | null
  effective_logpath?: string | null
  total_failed?: number | null
  currently_banned?: number | null
  healthy?: boolean | null
  health_detail?: string | null
}

export interface Fail2banStatus {
  installed?: boolean
  running?: boolean
  message?: string
  jails?: Partial<Record<'sshd' | 'waf', F2bJail | null>>
  banned?: Partial<Record<'sshd' | 'waf', unknown>>
  /** 面板维护的信任 IP 列表（写入 fail2ban ignoreip）。只包含面板自己的记录，
   * 不合并主机上其他 ignoreip 默认值；缺失时按空列表处理。 */
  trusted_ips?: string[]
}

export function fail2banInstalled(data: Fail2banStatus | null | undefined): boolean {
  return Boolean(data && data.installed === true)
}

export function fail2banRunning(data: Fail2banStatus | null | undefined): boolean {
  return Boolean(data && data.running === true)
}

export function fail2banJail(
  data: Fail2banStatus | null | undefined,
  key: 'sshd' | 'waf',
): F2bJail | null {
  const jail = data && data.jails ? data.jails[key] : null
  return jail || null
}

export function jailEnabled(data: Fail2banStatus | null | undefined, key: 'sshd' | 'waf'): boolean {
  const jail = fail2banJail(data, key)
  return Boolean(jail && jail.enabled === true)
}

export type F2bJailHealth = 'ok' | 'unhealthy' | 'unknown' | 'off'

/** 健康判定：只有后端明确说 healthy=true 才算生效；缺失一律「无法确认」，不许静默乐观。 */
export function f2bJailHealth(jail: F2bJail | null | undefined): F2bJailHealth {
  if (!jail || jail.enabled !== true) return 'off'
  if (jail.healthy === true) return 'ok'
  if (jail.healthy === false) return 'unhealthy'
  return 'unknown'
}

/** 健康说明：不健康时用后端给的中文原因；无法确认时用原因或固定文案；其余为空。 */
export function f2bHealthText(jail: F2bJail | null | undefined): string {
  const health = f2bJailHealth(jail)
  if (health !== 'unhealthy' && health !== 'unknown') return ''
  const detail = jail && typeof jail.health_detail === 'string' ? jail.health_detail : ''
  if (detail.trim()) return detail
  return health === 'unknown' ? '无法确认防爆破是否生效：读取 fail2ban 运行时状态失败' : ''
}

/** 一行说明 jail 实际在读什么；完整 journalmatch 很长，留给 title 属性。 */
export function f2bSourceText(jail: F2bJail | null | undefined): string {
  if (!jail) return '日志来源未知'
  const backend = typeof jail.backend === 'string' ? jail.backend.trim().toLowerCase() : ''
  if (backend === 'systemd') return '读取 systemd journal'
  const logpath = typeof jail.effective_logpath === 'string' ? jail.effective_logpath.trim() : ''
  if (logpath) return '读取文件 ' + logpath
  const journalmatch = typeof jail.effective_journalmatch === 'string' ? jail.effective_journalmatch.trim() : ''
  if (journalmatch) return '读取 systemd journal'
  return '日志来源未知'
}

/** 计数展示：数字按千分位；缺失或非有限数用「—」。 */
export function f2bCountText(value: unknown): string {
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—'
  return value.toLocaleString('en-US')
}

/** 封禁列表按 jail 读；兼容后端将来把条目写成 { ip } 的形状。 */
export function banList(data: Fail2banStatus | null | undefined, key: 'sshd' | 'waf'): string[] {
  const raw = data && data.banned ? data.banned[key] : null
  const list = Array.isArray(raw) ? raw : []
  return list
    .map((entry) => {
      if (entry && typeof entry === 'object') {
        const record = entry as { ip?: unknown; address?: unknown }
        return String(record.ip || record.address || '')
      }
      return String(entry)
    })
    .filter(Boolean)
}

/** fail2ban 的时长可能写成 10 / "10m" / "2h"（jail 文件里就是这种写法）。 */
export function f2bNumber(value: unknown): number | null {
  if (typeof value === 'number' && Number.isFinite(value)) return value
  if (typeof value === 'string') {
    const text = value.trim()
    const plain = /^(\d+)$/.exec(text)
    if (plain) return Number(plain[1])
    const minutes = /^(\d+)m$/i.exec(text)
    if (minutes) return Number(minutes[1])
    const hours = /^(\d+)h$/i.exec(text)
    if (hours) return Number(hours[1]) * 60
  }
  return null
}

export function f2bParamText(value: unknown, unit: string): string {
  const number = f2bNumber(value)
  if (number === null) return value == null || value === '' ? '—' : String(value)
  return number + ' ' + unit
}

/** 表单值取 jail 当前参数；缺字段用该 jail 的默认值。 */
export function f2bFormValues(
  jail: F2bJail | null | undefined,
  key: 'sshd' | 'waf' = 'sshd',
): F2bFormValues {
  const defaults = f2bJailDefinition(key).defaults
  const values = {} as F2bFormValues
  for (const field of F2B_FIELDS) {
    const number = f2bNumber(jail && jail[field.key])
    values[field.key] = String(number === null ? defaults[field.key] : number)
  }
  return values
}

export interface F2bValidation {
  errors: Record<string, string>
  params: F2bDefaults | null
}

export function validateF2bForm(form: Partial<F2bFormValues> = {}): F2bValidation {
  const errors: Record<string, string> = {}
  const params: Partial<F2bDefaults> = {}
  for (const field of F2B_FIELDS) {
    const text = String(form[field.key] == null ? '' : form[field.key]).trim()
    if (!text) {
      errors[field.key] = '请输入' + field.label
      continue
    }
    if (!/^\d+$/.test(text)) {
      errors[field.key] = field.label + '必须是整数'
      continue
    }
    const number = Number(text)
    if (number < field.min || number > field.max) {
      errors[field.key] = field.label + '必须在 ' + field.min + '–' + field.max + ' 之间'
      continue
    }
    params[field.key] = number
  }
  if (Object.keys(errors).length) return { errors, params: null }
  return { errors, params: params as F2bDefaults }
}

export function f2bConfirmBody(
  params: F2bDefaults,
  mode: 'enable' | 'adjust',
  key: 'sshd' | 'waf' = 'sshd',
): string {
  const jail = f2bJailDefinition(key)
  const head = mode === 'adjust' ? '将把 ' + jail.jailName + ' 的防爆破参数调整为' : '将为 ' + jail.jailName + ' 开启防爆破'
  return head + '：最大失败次数 ' + params.maxretry + ' 次，统计窗口 ' + params.findtime
    + ' 分钟，封禁时长 ' + params.bantime + ' 分钟。'
}

export function f2bDisableBody(key: 'sshd' | 'waf' = 'sshd'): string {
  const jail = f2bJailDefinition(key)
  return '将删除面板的 ' + jail.jailName + ' 配置并重载 fail2ban；其他 jail 不受影响。'
    + (key === 'sshd' ? '停用后 SSH 失败登录不再自动封禁 IP。' : '停用后 WAF 拦截不再自动封禁 IP。')
}

export function f2bBanConfirmBody(key: 'sshd' | 'waf', ip: string): string {
  const jail = f2bJailDefinition(key)
  return '将把 ' + ip + ' 加入 ' + jail.jailName + ' 的封禁列表（fail2ban-client set ... banip）。'
}

/** 手动封禁只接受单个 IP（fail2ban 不接受 CIDR）。 */
export function f2bBanIpError(value: unknown): string | null {
  const text = String(value == null ? '' : value).trim()
  if (!text) return '请输入 IP'
  if (text.includes('/')) return '只接受单个 IP，不接受 CIDR'
  const v4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(text)
  if (v4) {
    return v4.slice(1).every((part) => Number(part) <= 255) ? null : 'IPv4 地址格式不正确'
  }
  if (!text.includes(':') || !/^[0-9a-fA-F:]+$/.test(text) || text.includes(':::')) {
    return '不是合法的 IPv4 / IPv6 地址'
  }
  if (text.split('::').length - 1 > 1) return '不是合法的 IPv4 / IPv6 地址'
  const groups = text.split('::').join(':').split(':').filter(Boolean)
  if (groups.length > 8 || groups.some((group) => group.length > 4)) {
    return '不是合法的 IPv4 / IPv6 地址'
  }
  return null
}

/* ============================================================
 * fail2ban 信任 IP（面板维护的 ignoreip）
 * ============================================================ */

/** 信任列表只认字符串项，去空白与空串；缺失/异常形状按空列表。 */
export function trustedIpList(data: Fail2banStatus | null | undefined): string[] {
  const raw = data ? data.trusted_ips : null
  const list = Array.isArray(raw) ? raw : []
  return list
    .map((entry) => String(entry == null ? '' : entry).trim())
    .filter(Boolean)
}

/** 信任 IP 条目：单个 IPv4 / IPv6，可带 `/前缀`。返回 null 表示通过。
 * 只挡明显错误；最终以 fail2ban_trusted 剧本的校验为准。 */
export function trustedIpError(value: unknown): string | null {
  const text = String(value == null ? '' : value).trim()
  if (!text) return '请输入 IP 或 CIDR'
  if (/[\s,;]/.test(text)) return '一次只能添加一个 IP 或 CIDR'

  const parts = text.split('/')
  if (parts.length > 2) return '只能有一个 / 前缀'
  const address = parts[0]
  let prefix: number | null = null
  if (parts.length === 2) {
    if (!/^\d{1,3}$/.test(parts[1])) return '网段前缀必须是整数'
    prefix = Number(parts[1])
  }

  if (/^[0-9.]+$/.test(address)) {
    const octets = address.split('.')
    if (octets.length !== 4 || octets.some((part) => !/^\d{1,3}$/.test(part) || Number(part) > 255)) {
      return 'IPv4 地址格式不正确'
    }
    if (prefix !== null && prefix > 32) return 'IPv4 网段前缀必须在 0–32 之间'
    return null
  }

  if (
    !address.includes(':')
    || !/^[0-9a-fA-F:]+$/.test(address)
    || address.includes(':::')
    || address.split('::').length - 1 > 1
  ) {
    return '不是合法的 IP 或 CIDR'
  }
  const groups = address.split('::').join(':').split(':').filter(Boolean)
  if (groups.length > 8 || groups.some((group) => group.length > 4)) return '不是合法的 IP 或 CIDR'
  if (prefix !== null && prefix > 128) return 'IPv6 网段前缀必须在 0–128 之间'
  return null
}

/** 保存信任 IP 的确认文案；空列表必须明确说清空。 */
export function trustedConfirmBody(ips: string[]): string {
  const list = Array.isArray(ips) ? ips : []
  if (!list.length) {
    return '将清空面板维护的 fail2ban 信任 IP，之后所有来源都会按已启用的 jail 规则处理。'
      + '这些地址只影响 fail2ban，不是 SSH 访问白名单。'
  }
  return '将把 fail2ban 信任 IP 改写为：' + list.join('、')
    + '。保存后会重新应用已启用的 jail；这些地址只豁免 fail2ban 封禁，不是 SSH 访问白名单，也不授予访问权限。'
}

/* ============================================================
 * 来源私网判定
 * ============================================================ */

/** IPv4 前两段是否落在私网/回环/链路本地/CGNAT/0.0.0.0/8。 */
function ipv4PrivateOctets(a: number, b: number): boolean {
  return a === 0
    || a === 10
    || a === 127
    || (a === 100 && b >= 64 && b <= 127)
    || (a === 169 && b === 254)
    || (a === 172 && b >= 16 && b <= 31)
    || (a === 192 && b === 168)
}

/** 点分 IPv4 判定；不是合法点分地址时返回 null（区别于「合法但公网」）。 */
function ipv4PrivateDotted(text: string): boolean | null {
  const match = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(text)
  if (!match) return null
  const parts = match.slice(1).map(Number)
  if (parts.some((part) => part > 255)) return null
  return ipv4PrivateOctets(parts[0], parts[1])
}

/**
 * 是否为私网/回环/链路本地 IP（用于隐藏 fail2ban 一键封禁）。
 * fail2ban 的 ignoreip 默认包含这些网段，banip 对它们不生效。
 * 非 IP（主机名、CIDR 等）一律 false，交给 f2bBanIpError 拒绝。
 */
export function sshHostPrivate(host: unknown): boolean {
  const text = String(host == null ? '' : host).trim().toLowerCase()
  if (!text) return false
  const v4 = ipv4PrivateDotted(text)
  if (v4 !== null) return v4
  if (text === '::' || text === '::1') return true
  if (text.startsWith('::ffff:')) {
    const rest = text.slice('::ffff:'.length)
    const mapped = ipv4PrivateDotted(rest)
    if (mapped !== null) return mapped
    /* 也接受 ::ffff:7f00:1 这种十六进制写法。 */
    const hex = /^([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(rest)
    if (!hex) return false
    const high = parseInt(hex[1], 16)
    const low = parseInt(hex[2], 16)
    return ipv4PrivateOctets((high >> 8) & 0xff, high & 0xff)
      || ipv4PrivateOctets((low >> 8) & 0xff, low & 0xff)
  }
  if (!text.includes(':') || !/^[0-9a-f:]+$/.test(text) || text.includes(':::')) return false
  const groups = text.split('::').join(':').split(':').filter(Boolean)
  if (groups.length > 8 || groups.some((group) => group.length > 4)) return false
  const first = groups[0] || ''
  return first.startsWith('fc') || first.startsWith('fd') || /^fe[89ab]/.test(first)
}

/* ============================================================
 * 登录会话（只读）
 * ============================================================ */

export const SSH_SESSIONS_POLL_MS = 15000

export interface SshSession {
  user?: string
  tty?: string
  login_at?: string
  idle?: string
  pid?: number | null
  host?: string | null
}

export interface SshSessionsResponse {
  available?: boolean
  note?: string | null
  sessions?: SshSession[]
}

/** 来源是否在 zaobot-sshd 封禁列表里。host 为空（本地控制台）或列表为空一律 false。 */
export function sshSessionBanned(
  session: SshSession | null | undefined,
  bannedIps: string[],
): boolean {
  const host = String(session && session.host != null ? session.host : '').trim()
  if (!host || !Array.isArray(bannedIps) || bannedIps.length === 0) return false
  return bannedIps.includes(host)
}

/** 会话来源是合法公网 IP、且不在 zaobot-sshd 封禁列表中 → 可一键封禁。 */
export function sshSessionBannable(
  session: SshSession | null | undefined,
  bannedIps: string[],
): boolean {
  const host = String(session && session.host != null ? session.host : '').trim()
  if (!host) return false
  if (f2bBanIpError(host) !== null) return false
  if (sshHostPrivate(host)) return false
  if (!Array.isArray(bannedIps)) return false
  return !bannedIps.includes(host)
}

/* ============================================================
 * 最近登录事件（只读）
 * ============================================================ */

export const SSH_LOGINS_POLL_MS = 30000

export interface SshLoginEvent {
  at?: string
  kind?: string
  user?: string
  ip?: string
  port?: number | null
  method?: string | null
}

export interface SshLoginsResponse {
  available?: boolean
  note?: string | null
  events?: SshLoginEvent[]
}

/** 事件归类：只认 success/failed，其它（含缺失）按 unknown。 */
export function sshLoginKind(
  event: SshLoginEvent | null | undefined,
): 'success' | 'failed' | 'unknown' {
  const kind = event && event.kind
  return kind === 'success' || kind === 'failed' ? kind : 'unknown'
}

/** 失败事件且来源是合法公网 IP、未在 zaobot-sshd 封禁列表中 → 可一键封禁。 */
export function sshLoginBannable(
  event: SshLoginEvent | null | undefined,
  bannedIps: string[],
): boolean {
  if (sshLoginKind(event) !== 'failed') return false
  const ip = String(event && event.ip != null ? event.ip : '').trim()
  if (!ip) return false
  if (sshHostPrivate(ip)) return false
  if (!Array.isArray(bannedIps)) return false
  return !bannedIps.includes(ip)
}

/* ============================================================
 * 查询钩子
 * ============================================================ */

/** SSH 状态。页签激活时取一次；刷新/写后由调用方 refetch。 */
export function useSshStatus(active: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['ssh', 'status'],
    queryFn: () => api.get<SshStatusResponse>('/ssh/status'),
    enabled: status === 'authed' && active,
    retry: false,
    staleTime: 30_000,
    refetchInterval: false,
  })
}

export const SSH_USERS_POLL_MS = 60000
export const SSH_KEYS_POLL_MS = 30000

/** 系统账号列表（root + UID ≥ 1000 用户）。60 秒可见轮询。 */
export function useSshUsers(active: boolean) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(SSH_USERS_POLL_MS)
  const query = useQuery({
    queryKey: ['ssh', 'users'],
    queryFn: () => api.get<SshUsersResponse>('/ssh/users'),
    enabled: status === 'authed' && active,
    retry: false,
    placeholderData: keepPreviousData,
    staleTime: 0,
    refetchInterval: active ? interval : false,
  })
  const refetchIfVisible = useCallback(() => {
    if (active) void query.refetch()
  }, [active, query])
  useVisibilityRefetch(refetchIfVisible)
  return query
}

/** 指定用户的公钥。root 走状态接口，这里只查非 root；30 秒可见轮询。
 * 不保留上一个用户的数据：切换用户时宁可显示加载态，也不短暂显示别人的公钥。 */
export function useSshKeys(user: string | null, active: boolean) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(SSH_KEYS_POLL_MS)
  const query = useQuery({
    queryKey: ['ssh', 'keys', user],
    queryFn: () => api.get<SshKeysResponse>('/ssh/keys', { query: { user } }),
    enabled: status === 'authed' && active && Boolean(user),
    retry: false,
    staleTime: 0,
    refetchInterval: active && user ? interval : false,
  })
  const refetchIfVisible = useCallback(() => {
    if (active && user) void query.refetch()
  }, [active, user, query])
  useVisibilityRefetch(refetchIfVisible)
  return query
}

/** fail2ban 状态（参数卡）。只在写后/手动刷新时更新，不参与轮询。 */
export function useFail2banStatus(active: boolean) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['fail2ban', 'status'],
    queryFn: () => api.get<Fail2banStatus>('/fail2ban'),
    enabled: status === 'authed' && active,
    retry: false,
    staleTime: 0,
    refetchInterval: false,
  })
}

/** 封禁列表。15 秒可见轮询；与状态卡分开，参数不会在后台悄悄变化。 */
export function useFail2banBanned(active: boolean) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(F2B_POLL_MS)
  const query = useQuery({
    queryKey: ['fail2ban', 'banned'],
    queryFn: () => api.get<Fail2banStatus>('/fail2ban'),
    enabled: status === 'authed' && active,
    retry: false,
    placeholderData: keepPreviousData,
    staleTime: 0,
    refetchInterval: active ? interval : false,
  })
  const refetchIfVisible = useCallback(() => {
    if (active) void query.refetch()
  }, [active, query])
  useVisibilityRefetch(refetchIfVisible)
  return query
}

/** 最近登录事件。30 秒可见轮询；keepPreviousData；切回页签立即补一次。 */
export function useSshLogins(active: boolean) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(SSH_LOGINS_POLL_MS)
  const query = useQuery({
    queryKey: ['ssh', 'logins'],
    queryFn: () => api.get<SshLoginsResponse>('/ssh/logins'),
    enabled: status === 'authed' && active,
    retry: false,
    placeholderData: keepPreviousData,
    staleTime: 0,
    refetchInterval: active ? interval : false,
  })
  const refetchIfVisible = useCallback(() => {
    if (active) void query.refetch()
  }, [active, query])
  useVisibilityRefetch(refetchIfVisible)
  return query
}

/** 登录会话。15 秒可见轮询；keepPreviousData；切回页签立即补一次。 */
export function useSshSessions(active: boolean) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(SSH_SESSIONS_POLL_MS)
  const query = useQuery({
    queryKey: ['ssh', 'sessions'],
    queryFn: () => api.get<SshSessionsResponse>('/ssh/sessions'),
    enabled: status === 'authed' && active,
    retry: false,
    placeholderData: keepPreviousData,
    staleTime: 0,
    refetchInterval: active ? interval : false,
  })
  const refetchIfVisible = useCallback(() => {
    if (active) void query.refetch()
  }, [active, query])
  useVisibilityRefetch(refetchIfVisible)
  return query
}