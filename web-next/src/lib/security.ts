/* 安全中心 v2 数据层（F-06a）：页签注册表、体检与系统防火墙的接口形状、
 * 纯函数与查询钩子。
 *
 * 判据与文案来自现行安全中心契约：
 * 1. 体检没有综合数字：计数与逐条事实原样来自后端，前端不重算，也不从
 *    findings 反推计数。页面只陈述计数与逐条事实，不引入任何量化等级。
 * 2. 防火墙接口只读；五个写操作（allow / deny / delete / enable / disable）
 *    只走内置剧本，页面不拼 ufw 命令。
 * 3. 删除 SSH / 面板端口的放行规则在 UI 层先拒绝一次（后端动作层还会硬拒绝）。
 * 4. 防火墙状态每 10 秒轮询；标签页隐藏时停，回来立即补一次。
 */

import { useCallback } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import { useServices } from './services'

/* ============================================================
 * 页签
 * ============================================================ */

/** 安全分组只保留主机安全能力：防火墙 → WAF → SSH管理 → 检测。
 * 「服务器安全」（TLS/两步验证/会话/IP 白名单）属于面板设置。 */
export const SECURITY_TABS = [
  { id: 'firewall', label: '防火墙' },
  { id: 'waf', label: 'WAF' },
  { id: 'ssh', label: 'SSH管理' },
  { id: 'audit', label: '检测' },
] as const

export type SecurityTab = (typeof SECURITY_TABS)[number]['id']

/** 直接打开安全中心先看主机防火墙。 */
export const DEFAULT_SECURITY_TAB: SecurityTab = 'firewall'

export function normalizeSecurityTab(value: unknown): SecurityTab {
  const text = value == null ? '' : String(value)
  return SECURITY_TABS.some((tab) => tab.id === text) ? (text as SecurityTab) : DEFAULT_SECURITY_TAB
}

/* 五个页签都在 v2；旧界面占位链接已全部删除。 */

/* ============================================================
 * 体检：接口形状与展示判据
 * ============================================================ */

export type SeverityKey = 'high' | 'medium' | 'low' | 'info'

export const LEVELS = [
  { key: 'high', label: '高危', tone: 'danger', lamp: 'danger' },
  { key: 'medium', label: '中危', tone: 'warn', lamp: 'warn' },
  { key: 'low', label: '低危', tone: 'muted', lamp: 'unknown' },
  { key: 'info', label: '提示', tone: 'muted', lamp: 'unknown' },
] as const

export const SEVERITIES: Record<SeverityKey, { label: string; tone: 'danger' | 'warn' | 'muted'; lamp: 'danger' | 'warn' | 'unknown' }> = {
  high: { label: '高危', tone: 'danger', lamp: 'danger' },
  medium: { label: '中危', tone: 'warn', lamp: 'warn' },
  low: { label: '低危', tone: 'muted', lamp: 'unknown' },
  info: { label: '提示', tone: 'muted', lamp: 'unknown' },
}

/** 后端只会有四种严重程度；多出来的值按「提示」处理，别让面板没有左边框。 */
export function normalizeSeverity(severity: unknown): SeverityKey {
  const text = typeof severity === 'string' ? severity : ''
  return text in SEVERITIES ? (text as SeverityKey) : 'info'
}

export function severityInfo(severity: unknown) {
  return SEVERITIES[normalizeSeverity(severity)]
}

/** 空值统一显示破折号。0 是有效值，不能当成空。 */
export function displayValue(value: unknown): string {
  return value === null || value === undefined || value === '' ? '—' : String(value)
}

/** SSH 的 Port 两类字段都可能是数组，用 " / " 连接；空数组按空值处理。 */
export function portsText(value: unknown): string | null {
  if (Array.isArray(value)) {
    return value.length ? value.map(String).join(' / ') : null
  }
  return value === null || value === undefined || value === '' ? null : String(value)
}

/** 「3 个（主配置 + 2 个 include）」。include 的数比文件数少一。 */
export function sourcesText(sources: unknown): string | null {
  const list = Array.isArray(sources) ? sources : []
  if (!list.length) return null
  return list.length === 1
    ? '1 个（只有主配置）'
    : list.length + ' 个（主配置 + ' + (list.length - 1) + ' 个 include）'
}

export function sourcesTitle(sources: unknown): string | null {
  const list = Array.isArray(sources) ? sources : []
  return list.length ? list.map(String).join('\n') : null
}

/** 计数原样取后端值；缺失按 0。绝不从 findings 反推。 */
export function countOf(counts: Record<string, unknown> | null | undefined, key: string): number {
  const value = counts && counts[key]
  return value === null || value === undefined || value === '' ? 0 : Number(value)
}

export const MISSING_CONF_TITLE = '配置里没有读到这条指令，实际生效值见右边那列（按 OpenSSH 默认值算）'
export const DEFAULT_TAG_TITLE = '配置里没有这一条，这个值是 OpenSSH 的默认值'

export interface Finding {
  id?: string
  severity?: string
  title?: string
  detail?: string
  advice?: string
  evidence?: string[]
}

export interface SshEffective {
  permit_root_login?: string | null
  password_auth?: string | null
  pubkey_auth?: string | null
  permit_empty?: string | null
  ports?: string[] | string | null
}

export interface SshFacts {
  sources?: string[]
  permit_root_login?: string | null
  password_auth?: string | null
  pubkey_auth?: string | null
  permit_empty?: string | null
  ports?: string[] | string | null
  effective?: SshEffective
  trails?: string[]
}

export interface PortFact {
  local?: string | null
  addr?: string | null
  port?: number | string | null
  process?: string | null
  exposed?: boolean
}

export interface FactFirewall {
  kind?: string
  enabled?: boolean
  summary?: string
  detail?: string
}

export interface ZaoBotFacts {
  bind?: string
  port?: number | string
  key_mode?: string | null
  db_mode?: string | null
  login_failures?: number | null
  login_success?: number | null
  must_change_password?: boolean | null
  users?: number | null
}

export interface SecurityFacts {
  ssh?: SshFacts
  ports?: PortFact[]
  firewall?: FactFirewall
  zaobot?: ZaoBotFacts
}

export interface SecurityReport {
  scanned_at?: number | string | null
  counts?: Record<string, unknown>
  findings?: Finding[]
  facts?: SecurityFacts
}

export interface SshRow {
  key: string
  item: string
  config?: string | null
  missing?: boolean
  live?: string | null
  title?: string | null
  sources?: boolean
  configText?: string | null
}

export function sshRows(ssh: SshFacts | null | undefined): SshRow[] {
  const s = ssh || {}
  const effective = s.effective || {}
  const trail = Array.isArray(s.trails) && s.trails.length ? s.trails.join('\n') : null

  function row(key: string, item: string, config: unknown, live: unknown): SshRow {
    const missing = config === null || config === undefined || config === ''
    return { key, item, config: missing ? null : String(config), missing, live: live === null || live === undefined || live === '' ? null : String(live), title: trail }
  }

  const rows: SshRow[] = [
    row('permit_root_login', 'PermitRootLogin', s.permit_root_login, effective.permit_root_login),
    row('password_auth', 'PasswordAuthentication', s.password_auth, effective.password_auth),
    row('pubkey_auth', 'PubkeyAuthentication', s.pubkey_auth, effective.pubkey_auth),
    row('permit_empty', 'PermitEmptyPasswords', s.permit_empty, effective.permit_empty),
    row('ports', 'Port', portsText(s.ports), portsText(effective.ports)),
  ]

  rows.push({
    key: 'sources',
    item: '配置来源',
    sources: true,
    configText: sourcesText(s.sources),
    title: sourcesTitle(s.sources),
  })
  return rows
}

/** 面板事实的六项。只陈述，不判断；文件权限是否合规由发现说。 */
export function panelItems(zaobot: ZaoBotFacts | null | undefined) {
  const facts = zaobot || {}
  const parts = [facts.bind, facts.port].filter((value) => value !== null && value !== undefined && value !== '')
  const listen = parts.length ? parts.join(':') : null
  const changed = facts.must_change_password === null || facts.must_change_password === undefined
    ? null
    : (facts.must_change_password ? '是' : '否')

  return [
    { k: '监听', v: listen, mono: true },
    { k: '主密钥权限', v: facts.key_mode, mono: true },
    { k: '数据库权限', v: facts.db_mode, mono: true },
    {
      k: '近 24 小时登录成功 / 登录失败',
      v: displayValue(facts.login_success) + ' / ' + displayValue(facts.login_failures),
      mono: false,
    },
    { k: '管理员数', v: facts.users === null || facts.users === undefined ? '—' : String(facts.users), mono: false },
    { k: '仍是初始密码', v: changed, mono: false },
  ] as const
}

/* ============================================================
 * 系统防火墙：纯函数（与 v1 store.js 一致）
 * ============================================================ */

export const FIREWALL_POLL_MS = 10000
export const FIREWALL_EMPTY_TEXT = '系统里没有可管理的防火墙（ufw / firewalld）'
export const DOCKER_HINT = 'Docker 发布的端口不经过系统防火墙（DOCKER-USER 链），容器模块上线前请手动管理'
export const FIREWALL_ANYWHERE = 'Anywhere'
export const DISABLE_CONFIRM_TEXT = '停用后端口不再被拦截，SSH 与面板连接将改由系统其他配置决定。'
export const DEFAULT_POLICY_MISSING_TITLE = '接口没有给出默认策略；这里不推断。'

export interface FirewallRule {
  to?: string
  action?: string
  from?: string
  comment?: string
  note?: string
}

/** 没有 ufw / firewalld 时后端附带的一次 nftables 只读探测结论。
 * 面板不管理 nftables，这里只用于空态展示。 */
export interface FirewallNftables {
  available?: boolean
  tables?: number
  chains?: number
  rules?: number
  note?: string | null
}

/** Docker 把端口发布到所有网卡（0.0.0.0 / [::]）的只读清单。
 * 数据来自安全扫描缓存，`ports` 保留 docker ps 的原始串。 */
export interface FirewallDockerPort {
  container?: string
  ports?: string
}

export interface FirewallDockerPorts {
  count?: number
  items?: FirewallDockerPort[]
}

/** Docker 自动维护的 DOCKER-USER 链只读探测结论（C19-01）。
 * 只在有 Docker 暴露端口时由后端给出；面板不管理这条链。
 *
 * C26-01 追加 FORWARD 顺序事实：order_ok=false 说明 DOCKER-USER 缺失或排在
 * DOCKER* 跳转之后，此时链上的规则可能不生效；null 表示后端无法判定。
 * forward_jumps 只列 FORWARD 的 -j 目标（最多 12 个），不返回完整规则。 */
export interface FirewallDockerUser {
  available?: boolean
  backend?: string | null
  chain_exists?: boolean
  rules?: number
  note?: string | null
  order_ok?: boolean | null
  order_note?: string | null
  forward_jumps?: string[]
}

export interface FirewallItem {
  manager?: string | null
  active?: boolean
  running?: boolean
  rules?: FirewallRule[]
  permanent_rules?: FirewallRule[]
  diff?: unknown[]
  message?: string
  ssh_port?: number | string | null
  zaobot_port?: number | string | null
  default_policy?: string | null
  default_incoming?: string | null
  nftables?: FirewallNftables | null
  docker_ports?: FirewallDockerPorts | null
  docker_user?: FirewallDockerUser | null
}

export interface FirewallResponse {
  item?: FirewallItem
}

/** running 缺失时退回 active；两者都没有按未运行处理。 */
export function firewallRunning(item: FirewallItem | null | undefined): boolean {
  if (!item) return false
  if (item.running !== undefined && item.running !== null) return item.running === true
  return item.active === true
}

/** 管理器是唯一判据：没有 manager 就等于「没有可管理的防火墙」。 */
export function firewallInstalled(item: FirewallItem | null | undefined): boolean {
  return Boolean(item && item.manager)
}

/** 空态文案：nft 可用时说明数量；不可用/未探测时返回 null。数字缺失按 0。 */
export function firewallNftablesText(item: FirewallItem | null | undefined): string | null {
  const nft = item && item.nftables
  if (!nft || nft.available !== true) return null
  const tables = typeof nft.tables === 'number' && Number.isFinite(nft.tables) ? nft.tables : 0
  const chains = typeof nft.chains === 'number' && Number.isFinite(nft.chains) ? nft.chains : 0
  const rules = typeof nft.rules === 'number' && Number.isFinite(nft.rules) ? nft.rules : 0
  if (tables + chains + rules === 0) {
    return 'nft 可用，但当前没有规则（面板不管理 nftables）。'
  }
  return '检测到 nftables：' + tables + ' 张表 / ' + chains + ' 条链 / ' + rules + ' 条规则；面板不管理 nftables。'
}

/** 归一化容器端口清单：跳过空 container/ports；count 以实际列表长度为准（缺失时用 count）。
 * 只认对象数组，最多 20 条，防御异常响应。 */
export function firewallDockerPorts(item: FirewallItem | null | undefined): FirewallDockerPort[] {
  const raw = item && item.docker_ports
  const list = raw && Array.isArray(raw.items) ? raw.items : []
  const result: FirewallDockerPort[] = []
  for (const entry of list) {
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) continue
    const container = entry.container === null || entry.container === undefined ? '' : String(entry.container).trim()
    const ports = entry.ports === null || entry.ports === undefined ? '' : String(entry.ports).trim()
    if (!container || !ports) continue
    result.push({ container, ports })
    if (result.length >= 20) break
  }
  return result
}

/** DOCKER-USER 链状态文案；无 docker_user 时 null。
 * 只用后端给出的只读事实陈述链是否可读、是否存在与规则条数，不推断别的。 */
export function firewallDockerUserText(item: FirewallItem | null | undefined): string | null {
  const docker = item && item.docker_user
  if (!docker) return null
  if (docker.available === false) {
    const note = typeof docker.note === 'string' ? docker.note.trim() : ''
    // 后端 note 已经写明 DOCKER-USER 时不再套前缀，避免「无法读取 DOCKER-USER 链：无法读取 DOCKER-USER 链」。
    if (note && note.includes('DOCKER-USER')) return note
    return '无法读取 DOCKER-USER 链：' + (note || 'iptables/nft 不可用')
  }
  if (docker.chain_exists === false) {
    return 'DOCKER-USER 链不存在（Docker 的 nftables 模式可能没有该链）'
  }
  const rules = typeof docker.rules === 'number' && Number.isFinite(docker.rules) ? docker.rules : 0
  const backend = docker.backend || '未知后端'
  return 'DOCKER-USER 链：' + rules + ' 条规则（' + backend + '）'
    + (rules === 0 ? '，Docker 发布端口未在链上做额外限制' : '')
}

/** DOCKER-USER 顺序字段的归一化结果（C26-02）。 */
export interface FirewallDockerOrder {
  /** 仅布尔为有效判据；缺失或其它类型按无法判定（null）。 */
  ok: boolean | null
  /** 非空字符串才展示。 */
  note: string | null
  /** 只保留字符串项，去掉空串，最多 12 条。 */
  jumps: string[]
}

/** 归一化 C26-01 追加的顺序字段：后端给的数据一律按契约收窄，
 * 不把字符串 "false"、空串或超长列表带进界面。 */
export function firewallDockerOrder(item: FirewallItem | null | undefined): FirewallDockerOrder {
  const docker = item && item.docker_user
  if (!docker) return { ok: null, note: null, jumps: [] }

  const ok = typeof docker.order_ok === 'boolean' ? docker.order_ok : null
  const rawNote = docker.order_note
  const note = typeof rawNote === 'string' && rawNote.trim() ? rawNote.trim() : null

  const rawJumps = Array.isArray(docker.forward_jumps) ? docker.forward_jumps : []
  const jumps: string[] = []
  for (const entry of rawJumps) {
    if (typeof entry !== 'string') continue
    const jump = entry.trim()
    if (!jump) continue
    jumps.push(jump)
    if (jumps.length >= 12) break
  }

  return { ok, note, jumps }
}

/** 顺序说明文案；没有 docker_user、链状态不可读或没有可用的 order_note 时为 null。
 * available=false 时顺序本就无法判定，不再重复提示，交给 firewallDockerUserText。
 * order_ok 为 false 时不在这里判断，交给 firewallDockerOrderBad。 */
export function firewallDockerOrderText(item: FirewallItem | null | undefined): string | null {
  const docker = item && item.docker_user
  if (!docker || docker.available === false) return null
  return firewallDockerOrder(item).note
}

/** 仅 order_ok === false 才算顺序异常；null / true / 缺失都不弹错误。 */
export function firewallDockerOrderBad(item: FirewallItem | null | undefined): boolean {
  return firewallDockerOrder(item).ok === false
}

/** 来源列：Anywhere 与空值都写「所有地址」。 */
export function sourceText(from: unknown): string {
  if (from === null || from === undefined || from === '' || from === FIREWALL_ANYWHERE) return '所有地址'
  return String(from)
}

/** 状态卡的端口写法：22 → 22/tcp；拿不到端口写破折号。 */
export function portText(value: unknown): string {
  if (value === null || value === undefined || value === '') return '—'
  return String(value) + '/tcp'
}

/**
 * 把规则表的 to 拆成端口与协议。ufw 的 porcelain 是 `22/tcp`，
 * firewalld 的 rich rule 由后端归一成同样形状；没有协议按 tcp。
 * 解析不了的规则不让删——参数对不上，删掉的可能是另一条。
 */
export function parseRuleTarget(to: unknown): { port: number | null; protocol: string } {
  const text = String(to === null || to === undefined ? '' : to).trim().replace(/\s*\(v6\)\s*$/i, '')
  const match = /^(\d{1,5})(?:\/(tcp|udp))?$/i.exec(text)
  const protocol = match && match[2] ? match[2].toLowerCase() : 'tcp'
  const port = match ? Number(match[1]) : null
  if (!match || !(port && port >= 1 && port <= 65535)) return { port: null, protocol }
  return { port, protocol }
}

export function ruleKey(rule: FirewallRule | null | undefined, index = 0): string {
  if (!rule) return 'rule-' + index
  return [rule.to, rule.action, rule.from, rule.comment || rule.note, index].join('|')
}

/** 删除 SSH / 面板端口放行规则时 UI 先拒绝；后端动作层仍会硬拒绝。 */
export function protectedRuleReason(rule: FirewallRule | null | undefined, item: FirewallItem | null | undefined): string | null {
  const target = parseRuleTarget(rule && rule.to)
  if (!target.port || target.protocol !== 'tcp') return null
  const ssh = Number(item && item.ssh_port)
  if (Number.isInteger(ssh) && ssh === target.port) {
    return '不能删除 SSH 端口 ' + target.port + ' 的放行规则，删除后你将失去远程访问'
  }
  const zaobot = Number(item && item.zaobot_port)
  if (Number.isInteger(zaobot) && zaobot === target.port) {
    return '不能删除面板端口 ' + target.port + ' 的放行规则，删除后你将失去面板访问'
  }
  return null
}

/** 接口给了默认策略才显示；没给就写破折号，不根据规则反推。 */
export function defaultPolicyText(item: FirewallItem | null | undefined): string | null {
  const raw = item && (item.default_policy ?? item.default_incoming)
  return raw === null || raw === undefined || raw === '' ? null : String(raw)
}

/* ============================================================
 * 系统防火墙：防自锁回滚（C2-03）
 *
 * 后端在「拒绝生命线端口」或「启用防火墙」后挂定时回滚，记录由
 * GET /firewall/pending 只读列出。面板必须有人点「保留」，否则到点自动退回。
 * 这里只做展示与文案；确认/回滚仍走通用剧本入口（runs.dryThenRun）。
 * ============================================================ */

export interface FirewallPendingOp {
  action?: 'firewall_rule' | 'firewall_toggle' | string
  operation?: string
  port?: number
  protocol?: string
  from?: string | null
  enable?: boolean
}

export interface FirewallPendingItem {
  id: string
  unit?: string
  manager?: string
  trigger?: string
  forward?: FirewallPendingOp
  inverse?: FirewallPendingOp
  created_at?: number
  deadline_at?: number
  attempts?: number
  remaining_secs?: number
  timer_active?: boolean
}

export interface FirewallPendingResponse {
  items?: FirewallPendingItem[]
}

/** 剩余秒数：优先后端算好的 remaining_secs，其次用 deadline_at 与本地时钟；都没有按 0。
 * remaining_secs 是取回响应时的快照，elapsedSec 是从那次响应到现在的秒数（dataUpdatedAt），
 * 两者都用客户端时钟，避免浏览器与服务器时钟偏差。已过期一律显示 0，交给「即将回滚」。 */
export function pendingCountdown(item: FirewallPendingItem | null | undefined, nowSec: number, elapsedSec = 0): number {
  if (!item) return 0
  if (typeof item.remaining_secs === 'number' && Number.isFinite(item.remaining_secs)) {
    return Math.max(0, Math.round(item.remaining_secs - elapsedSec))
  }
  if (typeof item.deadline_at === 'number' && Number.isFinite(item.deadline_at)) {
    return Math.max(0, Math.round(item.deadline_at - nowSec))
  }
  return 0
}

/** 倒计时文案：不足一分钟只写秒，0 秒写「即将回滚」。 */
export function pendingCountdownText(secs: number): string {
  const total = Number.isFinite(secs) ? Math.max(0, Math.round(secs)) : 0
  if (total >= 60) return Math.floor(total / 60) + ' 分 ' + (total % 60) + ' 秒'
  if (total > 0) return total + ' 秒'
  return '即将回滚'
}

/** 触发原因：只认后端两种 trigger，其它按通用文案。 */
export function pendingTriggerText(item: FirewallPendingItem | null | undefined): string {
  if (item && item.trigger === 'firewall_deny') return '拒绝端口'
  if (item && item.trigger === 'firewall_enable') return '启用防火墙'
  return '防火墙变更'
}

/** 变更内容：规则写「操作 端口/协议（来源 …）」，启停写「启用/停用」。 */
export function pendingForwardText(item: FirewallPendingItem | null | undefined): string {
  const op = item && item.forward
  if (!op || !op.action) return '未知变更'
  if (op.action === 'firewall_toggle') return op.enable ? '启用' : '停用'
  if (op.action !== 'firewall_rule') return '未知变更'

  const operation = op.operation == null ? '' : String(op.operation)
  const verb = operation === 'deny'
    ? '拒绝'
    : operation === 'allow'
      ? '放行'
      : operation === 'delete'
        ? '删除放行'
        : operation
  const port = op.port === null || op.port === undefined ? '—' : String(op.port)
  const protocol = op.protocol === null || op.protocol === undefined || op.protocol === '' ? '—' : String(op.protocol)
  const from = op.from === null || op.from === undefined ? '' : String(op.from).trim()
  return [verb, port + '/' + protocol].filter(Boolean).join(' ') + (from ? '（来源 ' + from + '）' : '')
}

/** 自动回滚已经失败过（attempts > 0），界面要提醒人工检查。 */
export function pendingRevertFailed(item: FirewallPendingItem | null | undefined): boolean {
  return Boolean(item && typeof item.attempts === 'number' && item.attempts > 0)
}

/* ---------- 规则列表的只读汇总（不新增请求） ---------- */

export interface FirewallRuleStats {
  total: number
  allow: number
  deny: number
  protected: number
}

/** 统计只来自已经读到的规则；动作缺省按允许（与规则表的标签一致）。 */
export function firewallRuleStats(item: FirewallItem | null | undefined): FirewallRuleStats {
  const rules = item && Array.isArray(item.rules) ? item.rules : []
  let allow = 0
  let deny = 0
  let guards = 0
  for (const rule of rules) {
    if (!rule) continue
    if (rule.action === 'deny') deny += 1
    else allow += 1
    if (protectedRuleReason(rule, item)) guards += 1
  }
  return { total: rules.length, allow, deny, protected: guards }
}

/** 规则表的协议列：优先读 `端口/协议`，裸端口按 tcp（ufw 的默认）。 */
export function ruleProtocolText(to: unknown): string {
  const text = String(to === null || to === undefined ? '' : to).trim().replace(/\s*\(v6\)\s*$/i, '')
  const match = /\/(tcp|udp)$/i.exec(text)
  if (match) return match[1].toLowerCase()
  return parseRuleTarget(to).port ? 'tcp' : '—'
}

/** 规则表的端口列：能解析就只显示端口；解析不了就原样显示目标，避免藏信息。 */
export function rulePortText(to: unknown): string {
  const text = String(to === null || to === undefined ? '' : to).trim()
  const target = parseRuleTarget(to)
  if (target.port) return String(target.port)
  return text || '—'
}

/* ---------- 来源校验（只挡明显错误） ---------- */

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

/** 返回 null 表示通过，否则一句中文原因。空值合法（来源可空）。 */
export function isCidr(value: unknown): string | null {
  if (value === null || value === undefined) return null
  const text = String(value).trim()
  if (text === '') return null

  const parts = text.split('/')
  if (parts.length > 2) return '来源只能写一个 IP 或 CIDR'
  const address = parts[0]
  let prefix: number | null = null
  if (parts.length === 2) {
    if (!/^\d{1,3}$/.test(parts[1])) return '网段前缀必须是整数'
    prefix = Number(parts[1])
  }

  if (/^[0-9.]+$/.test(address)) {
    if (!validIPv4(address)) return 'IPv4 地址格式不正确'
    if (prefix !== null && prefix > 32) return 'IPv4 网段前缀必须在 0–32 之间'
    return null
  }

  if (!validIPv6(address)) return '来源不是合法的 IP 或 CIDR'
  if (prefix !== null && prefix > 128) return 'IPv6 网段前缀必须在 0–128 之间'
  return null
}

export function isPort(value: unknown): string | null {
  let n = value
  if (typeof n === 'string') {
    const trimmed = n.trim()
    if (!/^\d+$/.test(trimmed)) return '端口必须是整数'
    n = Number(trimmed)
  }
  if (typeof n !== 'number' || !Number.isInteger(n)) return '端口必须是整数'
  if (n < 1 || n > 65535) return '端口必须在 1–65535 之间'
  return null
}

export interface RuleForm {
  action?: string
  port?: string | number | null
  protocol?: string
  from?: string | null
}

export interface RuleParams {
  port: number
  protocol: string
  from?: string
  action: 'allow' | 'deny'
}

/** 表单校验。params 为 null 表示有错；action 只认 allow / deny。 */
export function validateRuleForm(form: RuleForm = {}): { errors: Record<string, string>; params: RuleParams | null } {
  const action: 'allow' | 'deny' = form.action === 'deny' ? 'deny' : 'allow'
  const protocol = form.protocol === 'udp' ? 'udp' : 'tcp'
  const portTextValue = String(form.port === null || form.port === undefined ? '' : form.port).trim()
  const fromText = action === 'allow'
    ? String(form.from === null || form.from === undefined ? '' : form.from).trim()
    : ''

  const errors: Record<string, string> = {}
  const portError = isPort(portTextValue)
  if (portError) errors.port = portError
  const cidrError = isCidr(fromText)
  if (cidrError) errors.from = cidrError

  if (Object.keys(errors).length) return { errors, params: null }

  const params: RuleParams = { port: Number(portTextValue), protocol, action }
  if (fromText) params.from = fromText
  return { errors, params }
}

/** 新增规则的确认文案：端口与来源都要出现。 */
export function addConfirmText(rule: RuleParams): string {
  const verb = rule.action === 'deny' ? '拒绝' : '允许'
  return '将在系统防火墙上' + verb + ' ' + rule.port + '/' + rule.protocol
    + '（来源：' + sourceText(rule.from) + '）。'
}

/** 启用的确认文案：两个端口都要写明，以及失败会自动停用。 */
export function enableConfirmText(item: FirewallItem | null | undefined): string {
  const ssh = item && item.ssh_port !== null && item.ssh_port !== undefined && item.ssh_port !== ''
    ? item.ssh_port
    : 22
  return '将放行 SSH ' + portText(ssh) + ' 与面板 ' + portText(item && item.zaobot_port)
    + '，失败会自动停用。'
}

export function deleteConfirmBody(rule: FirewallRule): string {
  return '删除后这条规则不再生效。动作：' + (rule.action === 'deny' ? '拒绝' : '允许')
    + '；来源：' + sourceText(rule.from) + '。'
}

/** 界面用的一行错误：优先 api 的 display（含 hint）。 */
export function errorText(error: unknown): string {
  if (!error) return '请求失败'
  const value = error as { display?: unknown; message?: unknown }
  if (typeof value.display === 'string') return value.display
  if (typeof value.message === 'string') return value.message
  return String(error)
}

export function errorMessage(error: unknown): string {
  if (!error) return '请求失败'
  const value = error as { message?: unknown }
  return typeof value.message === 'string' ? value.message : String(error)
}

export function errorHint(error: unknown): string | null {
  const hint = error && (error as { hint?: unknown }).hint
  return typeof hint === 'string' && hint ? hint : null
}

/* ============================================================
 * 查询与动作
 * ============================================================ */

/** 后端长组：`/security` 体检会扫站点、探测 Docker 与安全项，可能远超 Api 默认的
 * 30s；与 `/env` 一致，`timeoutMs: 0` 表示不设客户端上限，避免扫描中途被 abort。 */
export const SECURITY_LONG_REQUEST = { timeoutMs: 0 } as const

/** 体检报告。用 placeholderData 保证重新扫描期间旧数据仍在。
 * 只有体检页签处于激活状态才请求——直接打开防火墙不应触发扫描。 */
export function useSecurityReport(enabled = true) {
  const { api, status } = useServices()
  return useQuery({
    queryKey: ['security', 'report'],
    queryFn: () => api.get<SecurityReport>('/security', SECURITY_LONG_REQUEST),
    enabled: status === 'authed' && enabled,
    placeholderData: keepPreviousData,
    staleTime: 30_000,
  })
}

/** 重新扫描带 refresh=1；成功后把结果写回同一缓存键。 */
export function useSecurityRescan() {
  const { api } = useServices()
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: () => api.get<SecurityReport>('/security', { query: { refresh: 1 }, ...SECURITY_LONG_REQUEST }),
    onSuccess: (data) => {
      queryClient.setQueryData(['security', 'report'], data)
    },
  })
}

/** 防火墙状态。只有页签处于激活状态才请求与轮询。 */
export function useFirewallStatus(active: boolean) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(FIREWALL_POLL_MS)
  const query = useQuery({
    queryKey: ['security', 'firewall'],
    queryFn: () => api.get<FirewallResponse>('/firewall'),
    enabled: status === 'authed' && active,
    refetchInterval: interval,
    placeholderData: keepPreviousData,
    staleTime: 0,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/** 待确认的自动回滚记录。读取失败不冒泡到整页：调用方只把横幅隐藏。
 * 与状态接口同样的 10 秒可见轮询；倒计时由组件本地每秒刷新，不再请求后端。 */
export function useFirewallPending(active: boolean) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(FIREWALL_POLL_MS)
  const query = useQuery({
    queryKey: ['firewall', 'pending'],
    queryFn: () => api.get<FirewallPendingResponse>('/firewall/pending'),
    enabled: status === 'authed' && active,
    refetchInterval: interval,
    placeholderData: keepPreviousData,
    staleTime: 0,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/** 手动刷新：先强制重新探测，再取一次状态。 */
export function useFirewallRecheck() {
  const { api } = useServices()
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: async () => {
      await api.post('/firewall/recheck')
      return api.get<FirewallResponse>('/firewall')
    },
    onSuccess: (data) => {
      queryClient.setQueryData(['security', 'firewall'], data)
    },
  })
}

/** 写操作成功后重取状态；失败由调用方展示，不把旧数据清掉。 */
export function useFirewallRefresh() {
  const queryClient = useQueryClient()
  return useCallback(
    () => queryClient.invalidateQueries({ queryKey: ['security', 'firewall'], refetchType: 'all' }),
    [queryClient],
  )
}