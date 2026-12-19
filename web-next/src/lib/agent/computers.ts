/* 云电脑 HTTP 契约（ADR-069 / ZAO-COMPUTER-P1）。
 *
 * 每台云电脑是一台隔离虚拟桌面（P1 为 process 运行时）：浏览器在桌面内运行，
 * 通过自动创建的 MCP 连接器接入工具；点击/输入仍逐次审批。列表、状态与资源
 * 全部来自后端，不在前端伪造。查看器由面板同源代理，不需要手填 VNC 端口。
 * PATCH 复用现有 api.raw + 显式 JSON，不修改全局传输层。 */

import { ApiError, type Api } from '@/lib/api'

export type ComputerRuntime = 'process' | 'podman'
export type ComputerStatus = 'stopped' | 'starting' | 'running' | 'stopping' | 'error'

export interface Computer {
  id: string
  name: string
  bot_id: string | null
  /** 非空表示由该 Bot 会话自动创建，仅该会话的 Bot 可见。 */
  session_id: string | null
  runtime: ComputerRuntime
  status: ComputerStatus
  display: string | null
  mcp_port: number | null
  vnc_port: number | null
  connector_id: string | null
  allowed_hosts: string
  memory_mb: number | null
  cpus: number | null
  last_started_at: number | null
  last_active_at: number | null
  last_error: string | null
  created_at: number
  updated_at: number
}

export interface ComputerInput {
  name: string
  bot_id?: string | null
  runtime: ComputerRuntime
  allowed_hosts: string
  memory_mb?: number | null
  cpus?: number | null
}

export type ComputerUpdate = Partial<Pick<ComputerInput, 'name' | 'bot_id' | 'allowed_hosts' | 'memory_mb' | 'cpus'>>

export interface ItemResponse<T> { item: T }
export interface ItemsResponse<T> { items: T[] }

export const COMPUTER_NAME_MAX = 60
export const COMPUTER_MEMORY_MIN = 128
export const COMPUTER_MEMORY_MAX = 8192
export const COMPUTER_CPUS_MIN = 0.1
export const COMPUTER_CPUS_MAX = 8

export const COMPUTERS_QUERY_KEY = ['agent', 'computers'] as const

export function computersPath(id?: string): string {
  return '/computers' + (id ? '/' + encodeURIComponent(id) : '')
}

export function computerActionPath(id: string, action: 'start' | 'stop' | 'restart'): string {
  return computersPath(id) + '/' + action
}

export function computerViewerPasswordPath(id: string): string {
  return computersPath(id) + '/viewer-password'
}

/** 查看器入口：后端校验 owner/运行状态后 302 到 SPA（?tab=computer&view=id），
 * SPA 用原生 noVNC 客户端经同源 WebSocket 代理连接。 */
export function computerViewerPath(id: string): string {
  return '/api/computers/' + encodeURIComponent(id) + '/viewer'
}

/* 与 bots.ts / connectors.ts 相同：复用同源 raw() 的认证/错误语义，
 * 只显式发送 JSON；不修改全局传输层，也不把 PATCH 伪装成 POST。 */
async function patchJson<T>(api: Api, path: string, input: unknown): Promise<T> {
  const response = await api.raw(path, {
    method: 'PATCH',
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

export function createComputerApi(api: Api) {
  return {
    list: () => api.get<ItemsResponse<Computer>>(computersPath()),
    get: (id: string) => api.get<ItemResponse<Computer>>(computersPath(id)),
    create: (input: ComputerInput) => api.post<ItemResponse<Computer>>(computersPath(), input),
    update: (id: string, input: ComputerUpdate) =>
      patchJson<ItemResponse<Computer>>(api, computersPath(id), input),
    remove: (id: string) => api.del<{ ok: boolean }>(computersPath(id)),
    start: (id: string) => api.post<ItemResponse<Computer>>(computerActionPath(id, 'start')),
    stop: (id: string) => api.post<ItemResponse<Computer>>(computerActionPath(id, 'stop')),
    restart: (id: string) => api.post<ItemResponse<Computer>>(computerActionPath(id, 'restart')),
    viewerPassword: (id: string) => api.get<{ password: string }>(computerViewerPasswordPath(id)),
  }
}

export type ComputerApi = ReturnType<typeof createComputerApi>

/** 域名列表：逗号/换行/空格分隔；空串表示拒绝所有导航。 */
export function normalizeAllowedHosts(value: string): string {
  return value
    .split(/[\s,]+/)
    .map((entry) => entry.trim())
    .filter(Boolean)
    .join(',')
}

/** 只做轻量校验：worker 的 allowlist 是主机名列表，不接受协议或路径。 */
export function allowedHostsProblem(value: string): string | null {
  if (value.length > 2000) return '允许访问的域名过长，请精简后再试。'
  const normalized = normalizeAllowedHosts(value)
  const entries = normalized ? normalized.split(',') : []
  if (entries.length > 64) return '允许访问的域名过多，请精简到 64 个以内。'
  for (const entry of entries) {
    if (entry.length > 255) return '单个域名过长，请检查后重试。'
    if (entry.includes('/') || entry.includes('://')) {
      return '域名只能填写主机名，用逗号或换行分隔，不要带协议或路径。'
    }
    if (!/^[a-z0-9.*_:-]+$/i.test(entry)) {
      return '域名只能包含字母、数字、点、连字符、下划线、冒号和通配符。'
    }
  }
  return null
}

/** 安全文案：不回显后端 message，避免把主机路径、凭据或内部细节带到界面。 */
export function safeComputerError(error: unknown, fallback = '操作失败，请重试。'): string {
  if (error instanceof ApiError) {
    if (error.code === 'computer_limit' || error.code === 'computer_limit_reached') {
      return '云电脑数量达到上限（每人最多 3 台），请先删除不再使用的电脑。'
    }
    if (error.code === 'computer_not_found' || error.code === 'not_found') {
      return '云电脑不存在或已被删除。'
    }
    if (error.code === 'invalid_computer') {
      return '云电脑信息不符合要求，请检查名称、域名与资源限额。'
    }
    if (error.code === 'computer_runtime_unavailable') {
      return '服务器运行环境未就绪，暂时无法启动云电脑。'
    }
    if (error.code === 'computer_busy') return '云电脑正在启停中，请稍后再试。'
    if (error.code === 'computer_not_stopped') return '请先停止云电脑再执行该操作。'
    if (error.code === 'computer_start_failed' || error.code === 'computer_stop_failed') {
      return '云电脑操作失败，请查看错误信息后重试。'
    }
    if (error.code === 'permission_denied') return '当前账号无权执行该操作。'
    if (error.kind === 'network' || error.kind === 'timeout') return error.display
  }
  return fallback
}
