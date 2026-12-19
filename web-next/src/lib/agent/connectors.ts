/* MCP 连接器 HTTP 契约（ADR-068，前端评审版）。
 *
 * 连接器是账号级配置：默认停用，工具需显式允许，Bot 仍需单独授权。
 * 后端使用 Streamable HTTP。只读工具直接调用；可写入/未知风险工具允许后仍需在每次调用时于对话内审批。
 * 凭据只保存引用；响应只有 auth_mode，前端不回显、不记录明文。
 * PATCH 复用 bots.ts 的 patchJson 同款实现（api.raw + 显式 JSON），不修改传输层。 */

import { ApiError, type Api } from '@/lib/api'

export type ConnectorStatus = 'connected' | 'error' | 'untested'
export type ConnectorAuthMode = 'none' | 'bearer' | 'header'

export interface ConnectorSummary {
  id: string
  name: string
  endpoint: string
  enabled: boolean
  status: ConnectorStatus
  auth_mode: ConnectorAuthMode
  tools_count: number
  allowed_count: number
  /** 已启用 Bot grant 的数量（ADR-068 的 Bot 级授权）。 */
  grant_count: number
  last_checked_at: number | null
  last_error: string | null
}

export interface ConnectorGrant {
  bot_id: string
  enabled: boolean
}

export interface ConnectorTool {
  name: string
  description: string
  /** null 表示服务端未声明风险注解：一律按未知风险处理，需逐次审批。 */
  read_only: boolean | null
  allowed: boolean
}

/** 手动测试/健康检查返回的摘要（ADR-068 v1.1）。只含工具名与计数，
 * 不回传 description、schema 原文或凭据。 */
export interface ConnectorHealth {
  status: ConnectorStatus
  /** 失败时的安全文案；成功为 null。 */
  error: string | null
  checked_at: number
  latency_ms: number
  tools_count: number
  /** 新增、移除、定义变化的工具名；每类最多 100 个。 */
  added: string[]
  removed: string[]
  changed: string[]
  /** 任一名称数组因上限被截断。 */
  truncated: boolean
}

export interface ConnectorDetail extends ConnectorSummary {
  tools: ConnectorTool[]
  grants: ConnectorGrant[]
  /** 最近一次测试响应携带的健康信息；普通 GET 或旧后端可能没有。 */
  health?: ConnectorHealth
}

/** `POST /connectors/{id}/test`：健康信息是响应顶层字段，旧后端可能缺失。 */
export interface ConnectorTestResult extends ItemResponse<ConnectorDetail> {
  health?: ConnectorHealth
}

export interface ConnectorAuthInput {
  mode: ConnectorAuthMode
  /** 只存在于提交请求；响应从不返回。 */
  token?: string
  header_name?: string
}

export interface ConnectorInput {
  name: string
  endpoint: string
  auth: ConnectorAuthInput
  enabled?: boolean
}

export type ConnectorUpdate = Partial<ConnectorInput>

export interface ItemResponse<T> { item: T }
export interface ItemsResponse<T> { items: T[] }

export const CONNECTOR_NAME_MAX = 60
export const CONNECTOR_ENDPOINT_MAX = 300

export const CONNECTORS_QUERY_KEY = ['agent', 'connectors'] as const

export function connectorsPath(id?: string): string {
  return '/connectors' + (id ? '/' + encodeURIComponent(id) : '')
}

export function connectorTestPath(id: string): string {
  return connectorsPath(id) + '/test'
}

export function connectorToolPath(id: string, toolName: string): string {
  return connectorsPath(id) + '/tools/' + encodeURIComponent(toolName)
}

export function connectorGrantPath(id: string, botId: string): string {
  return connectorsPath(id) + '/grants/' + encodeURIComponent(botId)
}

/* 现有 Api 没有 patch()/put() 的 JSON 辅助。与 bots.ts 相同：复用同源 raw()
 * 的认证/错误语义，只显式发送 JSON；不修改全局传输层。 */
async function sendJson<T>(api: Api, method: 'PATCH' | 'PUT', path: string, input: unknown): Promise<T> {
  const response = await api.raw(path, {
    method,
    body: JSON.stringify(input),
    headers: { 'content-type': 'application/json' },
  })
  const text = await response.text()
  if (!text.trim()) throw new Error('响应不是 JSON')
  try {
    return JSON.parse(text) as T
  } catch {
    throw new Error('响应不是 JSON')
  }
}

function patchJson<T>(api: Api, path: string, input: unknown): Promise<T> {
  return sendJson<T>(api, 'PATCH', path, input)
}

export function createConnectorApi(api: Api) {
  return {
    list: () => api.get<ItemsResponse<ConnectorSummary>>(connectorsPath()),
    get: (id: string) => api.get<ItemResponse<ConnectorDetail>>(connectorsPath(id)),
    create: (input: ConnectorInput) => api.post<ItemResponse<ConnectorDetail>>(connectorsPath(), input),
    update: (id: string, input: ConnectorUpdate) =>
      patchJson<ItemResponse<ConnectorDetail>>(api, connectorsPath(id), input),
    remove: (id: string) => api.del<{ ok: boolean }>(connectorsPath(id)),
    test: (id: string) => api.post<ConnectorTestResult>(connectorTestPath(id)),
    setToolAllowed: (id: string, toolName: string, allowed: boolean) =>
      patchJson<ItemResponse<ConnectorDetail>>(api, connectorToolPath(id, toolName), { allowed }),
    setGrant: (id: string, botId: string, enabled: boolean) =>
      sendJson<{ ok: boolean }>(api, 'PUT', connectorGrantPath(id, botId), { enabled }),
  }
}

export type ConnectorApi = ReturnType<typeof createConnectorApi>

/** 安全文案：不回显后端 message，避免把端点、凭据或内部细节带到界面。 */
export function safeConnectorError(error: unknown, fallback = '操作失败，请重试。'): string {
  if (error instanceof ApiError) {
    if (error.code === 'invalid_connector') return '连接器信息不符合要求，请检查名称、端点与认证方式。'
    if (error.code === 'connector_not_found' || error.code === 'not_found') return '连接器不存在或已被删除。'
    if (error.code === 'tool_not_found') return '工具不存在或已在服务端移除。'
    if (error.code === 'bot_not_found') return 'Bot 不存在，无法授权。'
    if (error.code === 'credential_invalid' || error.code === 'invalid_credential') return '凭据无效或已过期，请重新填写。'
    if (error.code === 'connector_limit_reached') return '连接器数量达到上限，请先删除不再使用的连接器。'
    if (error.code === 'permission_denied') return '当前账号无权执行该操作。'
    if (error.kind === 'network' || error.kind === 'timeout') return error.display
  }
  return fallback
}
