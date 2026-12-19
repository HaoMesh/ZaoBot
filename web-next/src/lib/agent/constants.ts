/* Bot 页与 Dock 共用的固定文案与能力分类。文字照抄 v1，测试逐字对照。 */

export const DOCK_FOOT = '实际能力 = 请求模式 ∩ Bot 上限 · 默认 Bot 只观测与提案'

export const EMPTY_TITLE = '问点什么。'
export const EMPTY_BODY =
  '它可以观测这台机器。默认 Bot 还能创建待人类批准的提案，但不能直接执行剧本。实际能力始终取请求模式与 Bot 上限的交集。'

export const SUGGESTIONS = [
  { label: '体检', q: '这台机器现在有什么异常？先看概况，再决定深挖什么。' },
  { label: '磁盘', q: '磁盘快满了吗？哪个挂载点占用最高？' },
  { label: '失败服务', q: '有哪些 systemd 服务处于 failed 状态？' },
  { label: '内存', q: '占用内存最高的五个进程是什么？' },
]

/** 进阶运维场景（覆盖 RHEL / SELinux / 系统更新 / 环境巡检）。 */
export const EXTRA_SCENARIOS = [
  {
    label: '系统更新与重启',
    hint: '检查 apt/dnf 待升级包、安全更新与重启标记',
    q: '检查宿主机有哪些待升级的系统包和安全更新，是否需要重启？',
  },
  {
    label: '环境与 SELinux',
    hint: '查看发行版、SELinux 模式与托管组件状态',
    q: '查看当前宿主机发行版、SELinux 运行模式和已安装的 Nginx/PHP/Docker/数据库环境摘要。',
  },
  {
    label: '安全基线巡检',
    hint: '排查 SSH、暴露端口、防火墙与高危隐患',
    q: '做一次安全巡检，汇总高危和中危安全发现并给出针对当前发行版的修复建议。',
  },
]

export const NO_MODEL_TITLE = '还没有配置模型。'
export const NO_MODEL_BODY =
  'Bot 需要一个能调用工具的模型才能工作。填一个 base_url + api_key 就行，官方 API、中转站、自建 vLLM 都可以。'

/* ---------- 权限模式 ---------- */

export type AgentPermission = 'read' | 'plan' | 'bypass'

export const AGENT_PERMISSIONS: Array<{
  id: AgentPermission
  label: string
  hint: string
}> = [
  { id: 'read', label: '只读', hint: '请求只允许观测；不能创建提案或执行剧本。' },
  {
    id: 'plan',
    label: '标准',
    hint: '允许只读、低风险执行与为本机生成提案；危险/需再认证操作必须由你批准。',
  },
  {
    id: 'bypass',
    label: '高信任',
    hint: '允许执行全部内置剧本，但仍受 Bot 上限与再认证规则约束。',
  },
]

export function normalizeAgentPermission(value: unknown): AgentPermission {
  const text = String(value == null ? '' : value).trim().toLowerCase()
  if (text === 'read' || text === 'plan' || text === 'bypass') return text
  return 'plan'
}

/** 已有合法偏好原样保留；不覆盖用户显式选择的 bypass。 */
export function storedAgentPermission(value: unknown): AgentPermission {
  return normalizeAgentPermission(value)
}

export function permissionLabel(value: unknown): string {
  const id = normalizeAgentPermission(value)
  return AGENT_PERMISSIONS.find((item) => item.id === id)?.label || id
}

export const AGENT_PERMISSION_KEY = 'agent.permission'

/** 中止后留在半截回答下面的小字（v1 原文）。 */
export const STOPPED_NOTE = '（已停止）'
/** 连接断了但已收到半截文本时的说明；区别于用户主动停止。 */
export const INTERRUPTED_NOTE = '（连接中断）'
export const CONTINUE_TEXT = '继续'
export const SESSION_LIMIT = 50

/* Dock 宽度：v1 是 280~480 可拖；v2 外壳与 v1 一致，默认 380（F-01 的 --w-dock）。 */
export const DOCK_DEFAULT_WIDTH = 380
export const DOCK_MIN_WIDTH = 280
export const DOCK_MAX_WIDTH = 480
export const DOCK_NARROW_BREAKPOINT = 960
export const DOCK_STORAGE_KEY = 'dock.open'
export const DOCK_WIDTH_KEY = 'dock.width'

/* ---------- 能力页 ---------- */

/** 当前版本的硬边界。有效能力是请求模式与 Bot 上限的交集。 */
export const BOUNDARIES = [
  '实际能力 = 请求模式 ∩ Bot 上限；切换权限不能提升 Bot 上限',
  '默认 Bot 只允许只读工具与创建待人类批准的提案，不能直接执行剧本',
  'requires_reauth 始终不能由 Bot 直接执行，必须走人类再认证路径',
  '只能执行内置剧本；没有任意命令、写文件、改权限的工具',
  '每次执行都写执行记录与审计，失败会如实报告',
  '看不到 master.key 与 zaobot.db',
  '面板以 root 运行，Bot 的执行权限不超过面板进程的权限',
  'Bot 读到的文件内容会发给你配置的模型服务。凭据类文件（私钥、.env、shadow 等）它读不到，但这份清单挡不全——应用自己的配置文件里的口令仍可能被读到。',
]

/**
 * 工具名的单一来源是这里，不在渲染时猜。名字不在两张表里的工具显示「未归类」，
 * 不默认当成只读——宁可显眼，也不演出安全感。
 */
export const READ_ONLY_TOOLS = [
  'system_overview',
  'process_list',
  'service_status',
  'service_list',
  'docker_ps',
  'container_inspect',
  'container_logs',
  'file_list',
  'file_read',
  'database_list',
  'database_users',
  'system_updates',
  'host_environment',
  'log_read',
  'disk_usage',
  'playbook_list',
  'site_list',
  'metric_trend',
  'security_findings',
  'run_detail',
  'playbook_status',
]

export const PROPOSAL_TOOLS = ['propose_playbook']
export const EXECUTION_TOOLS = ['run_playbook']

const READ_ONLY_SET = new Set(READ_ONLY_TOOLS)
const PROPOSAL_SET = new Set(PROPOSAL_TOOLS)
const EXECUTION_SET = new Set(EXECUTION_TOOLS)

export type ToolKind = 'readonly' | 'execute' | 'proposal' | 'unknown'

export const KIND_LABEL: Record<ToolKind, string> = {
  readonly: '只读',
  execute: '可执行',
  proposal: '可提议',
  unknown: '未归类',
}

export const KIND_TONE: Record<ToolKind, 'neutral' | 'ok' | 'warn' | 'danger'> = {
  readonly: 'neutral',
  execute: 'warn',
  proposal: 'ok',
  unknown: 'danger',
}

export function toolKind(name: unknown): ToolKind {
  const text = String(name == null ? '' : name)
  if (EXECUTION_SET.has(text)) return 'execute'
  if (PROPOSAL_SET.has(text)) return 'proposal'
  if (READ_ONLY_SET.has(text)) return 'readonly'
  return 'unknown'
}

export function toolKindLabel(name: unknown): string {
  return KIND_LABEL[toolKind(name)]
}

/** 用途只取第一句：描述最长几行，整段塞进表格会看不完。 */
export function firstSentence(text: unknown): string {
  const source = String(text == null ? '' : text).trim()
  if (!source) return ''
  const stop = source.indexOf('。')
  return stop === -1 ? source : source.slice(0, stop + 1)
}

export interface ToolRow {
  name: string
  use: string
  kind: ToolKind
}

export function toolRows(payload: unknown): ToolRow[] {
  const tools = payload && typeof payload === 'object' && Array.isArray((payload as { tools?: unknown }).tools)
    ? ((payload as { tools: Array<{ name?: unknown; description?: unknown }> }).tools)
    : []
  return tools.map((tool) => ({
    name: String(tool && tool.name ? tool.name : ''),
    use: firstSentence(tool && tool.description),
    kind: toolKind(tool && tool.name),
  }))
}

/** 后端自己报的计数优先；缺了才数返回项。两者不一致时页面会明说。 */
export function toolCount(payload: unknown): number {
  if (payload && typeof payload === 'object') {
    const count = (payload as { count?: unknown }).count
    if (typeof count === 'number' && Number.isInteger(count)) return count
    const tools = (payload as { tools?: unknown }).tools
    return Array.isArray(tools) ? tools.length : 0
  }
  return 0
}

export function countMismatch(payload: unknown): { reported: number; shown: number } | null {
  if (!payload || typeof payload !== 'object') return null
  const count = (payload as { count?: unknown }).count
  if (typeof count !== 'number' || !Number.isInteger(count)) return null
  const tools = (payload as { tools?: unknown }).tools
  const shown = Array.isArray(tools) ? tools.length : 0
  return count === shown ? null : { reported: count, shown }
}

export const BUDGET_KEYS = {
  steps: 'agent.max_steps',
  chars: 'agent.max_tool_result_chars',
  history: 'agent.max_history_messages',
  retention: 'agent.retention_days',
}

export interface AgentBudget {
  steps: string
  chars: string
  history: string
  retention: string
}

function itemOf(items: unknown, key: string): { value?: unknown } | null {
  if (!Array.isArray(items)) return null
  const found = items.find((item) => item && typeof item === 'object' && (item as { key?: unknown }).key === key)
  return found && typeof found === 'object' ? (found as { value?: unknown }) : null
}

/** 只读后端当前值，不用前端缺省——用户在设置里改过就要看见改后的数。 */
export function budgetOf(items: unknown): AgentBudget {
  const out = { steps: '—', chars: '—', history: '—', retention: '—' }
  for (const name of Object.keys(BUDGET_KEYS) as Array<keyof AgentBudget>) {
    const item = itemOf(items, BUDGET_KEYS[name])
    const value = item && item.value !== null && item.value !== undefined ? String(item.value) : '—'
    out[name] = value
  }
  return out
}

export function budgetText(budget: AgentBudget): string {
  return `最多 ${budget.steps} 步 · 单结果 ${budget.chars} 字符 · 历史 ${budget.history} 条`
}

export interface ProviderRow {
  id?: string
  name?: string
  protocol?: string | null
  model?: string | null
  is_default?: boolean | null
  supports_tools?: boolean | null
}

/** 当前模型 = `is_default === true` 的那个；缺字段/null 都不算。 */
export function currentProvider(providers: unknown): ProviderRow | null {
  if (!Array.isArray(providers)) return null
  return (providers as ProviderRow[]).find((provider) => provider && provider.is_default === true) || null
}

export function protocolLabel(protocol: unknown): string {
  if (protocol === 'openai') return 'openai 兼容'
  return protocol === null || protocol === undefined ? '' : String(protocol)
}

/** supports_tools 必须三态：true / false / 还没探测过（null）不能混为一谈。 */
export function toolsSupport(value: unknown): { label: string; tone: 'ok' | 'danger' | 'neutral'; note: string | null } {
  if (value === true) return { label: '支持工具调用', tone: 'ok', note: null }
  if (value === false) {
    return {
      label: '不支持工具调用',
      tone: 'danger',
      note: '它只能聊天：这一轮不会调用上面的任何工具。',
    }
  }
  return {
    label: '未探测',
    tone: 'neutral',
    note: '在「Bot → 设置 → 模型账号」里点一次「探测」，才能确认它会不会用工具。',
  }
}