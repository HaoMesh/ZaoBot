/* 应用页的数据层（F-14 / ADR-025）：catalog、实例、运行环境的类型与纯函数。
 *
 * 纪律与容器页相同：
 * 1. 接口只读；装/卸/运行时安装全部走内置剧本（lib/runs.ts），页面不拼 docker/apt 命令。
 * 2. 参数表单由 manifest 生成；前端校验镜像后端 `crates/appstore/src/manifest.rs`
 *    的类型规则（端口、字符集、长度、select 候选、整数范围），最终裁决仍在后端。
 * 3. 口令只在表单内存里；预演与报告由后端脱敏，页面不自行展示口令值。
 * 4. 端口预检调用宿主只读接口 GET /api/ports/check：占用则阻断提交；
 *    接口不可用（in_use:null，`ss` 缺失/受限）降级为「以后端为准」，不假装完整。 */

import { keepPreviousData, useQuery } from '@tanstack/react-query'
import type { LucideIcon } from 'lucide-react'
import {
  ActivityIcon,
  BoxIcon,
  BoxesIcon,
  DatabaseIcon,
  GaugeIcon,
  GlobeIcon,
  HardDriveIcon,
  LockIcon,
  PackageIcon,
  ServerIcon,
  TerminalIcon,
  ZapIcon,
} from 'lucide-react'
import { useVisibilityRefetch, useVisiblePolling } from '@/hooks/use-visible-polling'
import type { Api } from './api'
import { reportOf, type RunRecord } from './runs'
import { useServices } from './services'
import { dateTime } from './sites'

/* ---------------- catalog 与实例（GET /api/apps、/api/apps/instances） ---------------- */

export type AppCategory = 'website' | 'database' | 'tool' | 'cache' | 'other'

/** 分类顺序固定（ADR-025 §1.2）；空分类不渲染。 */
export const CATEGORY_ORDER: AppCategory[] = ['website', 'database', 'tool', 'cache', 'other']

export const CATEGORY_LABELS: Record<AppCategory, string> = {
  website: '网站',
  database: '数据库',
  tool: '工具',
  cache: '缓存',
  other: '其他',
}

/** 应用形态：Docker 编排应用，或系统包管理器/内置配方装出来的系统应用。 */
export type AppKind = 'docker' | 'system'

/** catalog 来源类型；与后端 AppSource.type 一致。 */
export type AppSourceType = 'official' | 'github' | 'mirror' | 'custom' | 'system'

export interface AppSource {
  type: AppSourceType
  name: string
  url: string
}

export const KIND_LABELS: Record<AppKind, string> = {
  docker: 'Docker 应用',
  system: '系统应用',
}

export const SOURCE_LABELS: Record<AppSourceType, string> = {
  official: '官方',
  github: 'GitHub',
  mirror: '镜像',
  custom: '自定义',
  system: '系统包',
}

export type AppParamType = 'port' | 'text' | 'password' | 'select' | 'number' | 'bool'
export type AppCharset = 'alnum' | 'alnum_dash' | 'alnum_underscore'

export interface AppParam {
  key: string
  label: string
  type: AppParamType
  required: boolean
  default?: string | null
  generate: boolean
  min_len?: number | null
  max_len?: number | null
  values: string[]
  min?: number | null
  max?: number | null
  charset?: AppCharset | null
  help: string
}

export interface AppHealthcheck {
  type: 'http' | 'tcp'
  port: string
  path: string
  timeout_secs: number
}

export interface AppManifest {
  id: string
  name: string
  /** Docker 应用或系统应用；catalog 当前全部是 docker。 */
  kind: AppKind
  source: AppSource
  category: AppCategory
  version: string
  zaobot_min: string
  description: string
  icon: string
  params: AppParam[]
  volumes: string[]
  ports: string[]
  healthcheck?: AppHealthcheck | null
  notes: string
}

export interface AppAvailability {
  zaobot_version: string
  zaobot_min_ok: boolean
  default_ports: number[]
  port_conflicts: number[]
  host_port_scan: boolean
}

export type AppInstanceStatus = 'running' | 'stopped' | 'missing' | 'conflict' | string

export interface AppInstance {
  id: string
  app_key: string
  app_version: string
  dir: string
  ports: number[]
  created_at: number
  status: AppInstanceStatus
  dir_exists: boolean
  container_count?: number
  running_count?: number
  referenced_by?: string[]
}

export interface AppCatalogItem {
  app: AppManifest
  installed_instances: AppInstance[]
  availability: AppAvailability
}

export interface AppsCatalogResponse {
  items: AppCatalogItem[]
  zaobot_version: string
  host_port_scan: boolean
}

export interface AppInstancesResponse {
  items: AppInstance[]
  docker_available: boolean
}

/** GET /api/apps/instances/{instance}/config：values 只含非 password 参数，口令绝不返回。 */
export interface AppInstanceConfigResponse {
  app: AppManifest
  instance: AppInstance
  values: Record<string, string>
  secrets_set: string[]
  image_mirror: string
  /** false = 实例目录/.env 缺失，设置页要提示。 */
  env_exists: boolean
}

/** 实例状态 → 灯与文字。未知状态不编造颜色。 */
export const INSTANCE_STATUS: Record<string, { label: string; tone: string }> = {
  running: { label: '运行中', tone: 'ok' },
  stopped: { label: '已停止', tone: 'off' },
  missing: { label: '目录缺失', tone: 'warn' },
  conflict: { label: '项目冲突', tone: 'danger' },
}

export function instanceStatus(status: unknown): { label: string; tone: string } {
  const text = status == null ? '' : String(status)
  return INSTANCE_STATUS[text] ?? { label: text || '未知', tone: 'unknown' }
}

/** 只有运行中/已停止的实例能重新部署或停止；缺失/冲突交给后端守卫，不在 UI 里猜。 */
export function instanceOperable(status: unknown): boolean {
  return status === 'running' || status === 'stopped'
}

/**
 * 版本字符串的主版本号：取开头数字（允许 `v` 前缀），如 "19" → 19、
 * "8.12" → 8、"v1.12.0" → 1；无法解析返回 null。
 * 只用于界面提示，主版本升级的最终裁决仍在后端 app_deploy 守卫。
 */
export function appVersionMajor(raw: unknown): number | null {
  if (typeof raw !== 'string' && typeof raw !== 'number') return null
  const match = /^v?(\d+)/i.exec(String(raw).trim())
  if (!match) return null
  const major = Number(match[1])
  return Number.isSafeInteger(major) && major > 0 ? major : null
}

/**
 * catalog 版本与已安装版本主版本不同 → true；任一无法解析返回 false。
 * 解析失败按同主版本保守处理，走原来的「更新到 vX → 打开设置」。
 */
export function isMajorAppUpgrade(catalogVersion: unknown, installedVersion: unknown): boolean {
  const next = appVersionMajor(catalogVersion)
  const current = appVersionMajor(installedVersion)
  return next !== null && current !== null && next !== current
}

export function instanceNameError(raw: string | null | undefined): string | null {
  const name = (raw ?? '').trim()
  if (!name) return null
  if (name.length > 63) return `实例名过长（${name.length} 字节，上限 63）`
  if (!/^[a-z0-9]/.test(name)) return '实例名首字符必须是小写字母或数字'
  if (!/^[a-z0-9][a-z0-9_-]*$/.test(name)) return '实例名只允许小写字母/数字/下划线/连字符'
  return null
}

/**
 * 「再装一个」的建议实例名：没有实例时返回空（= 默认应用 id），
 * 已有实例时顺延到第一个空闲的 `<id>-N`。留空会撞已有实例目录。
 */
export function nextInstanceName(appId: string, existing: AppInstance[] | null | undefined): string {
  const ids = new Set((existing ?? []).map((item) => item.id))
  if (!ids.has(appId)) return ''
  let suffix = 2
  while (ids.has(`${appId}-${suffix}`)) suffix += 1
  return `${appId}-${suffix}`
}

/* ---------------- 图标 ---------------- */

const ICONS: Record<string, LucideIcon> = {
  activity: ActivityIcon,
  box: BoxIcon,
  boxes: BoxesIcon,
  database: DatabaseIcon,
  gauge: GaugeIcon,
  globe: GlobeIcon,
  'hard-drive': HardDriveIcon,
  lock: LockIcon,
  package: PackageIcon,
  server: ServerIcon,
  terminal: TerminalIcon,
  zap: ZapIcon,
}

/** manifest.icon 只接受 lucide 名；不认识的按通用盒子图标。 */
export function appIcon(name: unknown): LucideIcon {
  const key = typeof name === 'string' ? name.trim().toLowerCase() : ''
  return ICONS[key] ?? BoxIcon
}

/* ---------------- 分组与状态 ---------------- */

export interface AppCategoryGroup {
  category: AppCategory
  label: string
  items: AppCatalogItem[]
}

/** 按固定分类顺序分组；未知分类归入 other。没有应用的分类不返回。 */
export function groupApps(items: AppCatalogItem[] | null | undefined): AppCategoryGroup[] {
  const source = Array.isArray(items) ? items : []
  return CATEGORY_ORDER.map((category) => ({
    category,
    label: CATEGORY_LABELS[category],
    items: source.filter((item) => {
      const actual = item?.app?.category
      return category === 'other'
        ? !CATEGORY_ORDER.includes(actual) || actual === 'other'
        : actual === category
    }),
  })).filter((group) => group.items.length > 0)
}

export interface AppInstallSummary {
  installed: number
  running: number
  label: string
}

/** 卡片状态：0 个实例 = 未安装；N 个实例 + 运行中数量。 */
export function appInstallSummary(instances: AppInstance[] | null | undefined): AppInstallSummary {
  const list = Array.isArray(instances) ? instances : []
  const running = list.filter((item) => item.status === 'running').length
  return {
    installed: list.length,
    running,
    label: list.length === 0 ? '未安装' : `${list.length} 个实例`,
  }
}

/** 用实例接口的实时状态覆盖 catalog 里的登记状态；按 id 对齐。 */
export function mergeInstances(
  registered: AppInstance[] | null | undefined,
  live: AppInstance[] | null | undefined,
): AppInstance[] {
  const liveById = new Map((live ?? []).map((item) => [item.id, item]))
  return (registered ?? []).map((item) => liveById.get(item.id) ?? item)
}

/** catalog 里属于某个应用的实例（跨所有条目查找，避免只信条目自带的那份）。 */
export function instancesOfApp(
  items: AppCatalogItem[] | null | undefined,
  appId: string,
): AppInstance[] {
  const out: AppInstance[] = []
  for (const item of items ?? []) {
    for (const instance of item.installed_instances ?? []) {
      if (instance.app_key === appId) out.push(instance)
    }
  }
  return out
}

/* ---------------- 参数表单 ---------------- */

export const PASSWORD_CHARSET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#%^&*()_+=-'

/** ADR-017 字符集；长度 12..=64（与后端 generate_password 相同）。 */
export function generatePassword(length: number, randomInt?: (max: number) => number): string {
  const len = Math.min(64, Math.max(12, Math.trunc(Number.isFinite(length) ? length : 20)))
  const next = randomInt ?? secureRandomInt
  let out = ''
  for (let i = 0; i < len; i += 1) out += PASSWORD_CHARSET[next(PASSWORD_CHARSET.length)]
  return out
}

/** 无模偏的 [0,max) 随机整数；环境缺 crypto 时退回 Math.random（仅测试/旧浏览器）。 */
function secureRandomInt(max: number): number {
  if (max <= 0) return 0
  const cryptoApi = globalThis.crypto
  if (cryptoApi && typeof cryptoApi.getRandomValues === 'function') {
    const buf = new Uint32Array(1)
    const range = 0x1_0000_0000
    const limit = Math.floor(range / max) * max
    for (let i = 0; i < 16; i += 1) {
      cryptoApi.getRandomValues(buf)
      if (buf[0] < limit) return buf[0] % max
    }
    return buf[0] % max
  }
  return Math.floor(Math.random() * max)
}

/** 生成按钮用的长度：取至少 20 位，并落在 manifest 的 min_len..max_len 内。 */
export function generatedPasswordLength(param: Pick<AppParam, 'min_len' | 'max_len'>): number {
  const min = Math.max(12, param.min_len ?? 12)
  const max = Math.max(min, param.max_len ?? 64)
  return Math.min(max, Math.max(min, 20))
}

export function defaultParamValues(manifest: AppManifest | null | undefined): Record<string, string> {
  const out: Record<string, string> = {}
  for (const param of manifest?.params ?? []) {
    out[param.key] = param.default == null ? (param.type === 'bool' ? 'false' : '') : String(param.default)
  }
  return out
}

const CHARSET_PATTERN: Record<AppCharset, RegExp> = {
  alnum: /^[A-Za-z0-9]+$/,
  alnum_dash: /^[A-Za-z0-9._-]+$/,
  alnum_underscore: /^[A-Za-z0-9_]+$/,
}

const CHARSET_TEXT: Record<AppCharset, string> = {
  alnum: 'A-Za-z0-9',
  alnum_dash: 'A-Za-z0-9._-',
  alnum_underscore: 'A-Za-z0-9_',
}

/** 单个参数校验。返回归一后的值或错误；与后端 validate_value 对齐。 */
export function validateParam(param: AppParam, raw: string): { value?: string; error?: string } {
  const text = raw ?? ''
  if (param.type === 'bool') return { value: text === 'false' ? 'false' : 'true' }
  if (param.type === 'password') {
    if (text === '') {
      return param.required ? { error: `${param.label}是必填的` } : { value: '' }
    }
    const min = param.min_len ?? 12
    const max = param.max_len ?? 64
    const len = Array.from(text).length
    if (len < min || len > max) return { error: `长度必须在 ${min}..=${max}，收到 ${len}` }
    for (const ch of text) {
      if (!PASSWORD_CHARSET.includes(ch)) {
        return { error: '含不允许的字符：口令只允许 [A-Za-z0-9!@#%^&*()_+=-]' }
      }
    }
    return { value: text }
  }

  const trimmed = text.trim()
  if (trimmed === '') {
    return param.required ? { error: `${param.label}是必填的` } : { value: '' }
  }

  if (param.type === 'port') {
    if (!/^\d+$/.test(trimmed)) return { error: `需要 1..65535 的端口，收到 \`${trimmed}\`` }
    const port = Number(trimmed)
    if (port < 1 || port > 65535) return { error: `需要 1..65535 的端口，收到 \`${trimmed}\`` }
    return { value: String(port) }
  }
  if (param.type === 'text') {
    const max = param.max_len ?? 64
    const len = Array.from(trimmed).length
    if (len < 1 || len > max) return { error: `长度必须在 1..=${max}，收到 ${len}` }
    const charset = param.charset ?? 'alnum_dash'
    if (!CHARSET_PATTERN[charset].test(trimmed)) {
      return { error: `含不允许的字符（允许 ${CHARSET_TEXT[charset]}）` }
    }
    return { value: trimmed }
  }
  if (param.type === 'select') {
    if (!param.values.includes(trimmed)) {
      return { error: `只能是 ${param.values.join(' / ')} 之一，收到 \`${trimmed}\`` }
    }
    return { value: trimmed }
  }
  if (param.type === 'number') {
    if (!/^[+-]?\d+$/.test(trimmed)) return { error: `需要整数，收到 \`${trimmed}\`` }
    const value = Number(trimmed)
    if (!Number.isSafeInteger(value)) return { error: `需要整数，收到 \`${trimmed}\`` }
    if (param.min != null && value < param.min) return { error: `不能小于 ${param.min}，收到 ${value}` }
    if (param.max != null && value > param.max) return { error: `不能大于 ${param.max}，收到 ${value}` }
    return { value: String(value) }
  }
  return { value: trimmed }
}

export interface AppParamValidation {
  values: Record<string, string>
  errors: Record<string, string>
}

/** 整组参数校验；错误按 envKey 返回，表单就地显示。 */
export function validateAppParams(
  manifest: AppManifest | null | undefined,
  raw: Record<string, string> | null | undefined,
  options: { keepSecrets?: boolean } = {},
): AppParamValidation {
  const values: Record<string, string> = {}
  const errors: Record<string, string> = {}
  for (const param of manifest?.params ?? []) {
    if (options.keepSecrets && param.type === 'password' && (raw?.[param.key] ?? '') === '') {
      values[param.key] = ''
      continue
    }
    const result = validateParam(param, raw?.[param.key] ?? '')
    if (result.error) errors[param.key] = result.error
    else values[param.key] = result.value ?? ''
  }
  return { values, errors }
}

/* ---------------- 端口预检（GET /api/ports/check，后端为准） ---------------- */

/** 后端 `parse_listeners` 的形状：地址已去掉 IPv6 方括号，端口只在顶层。 */
export interface PortListener {
  address: string
  process?: string
}

export interface PortCheckResponse {
  port: number
  /** true 占用 / false 空闲 / null 表示 `ss` 不可用，没查成。 */
  in_use: boolean | null
  listeners?: PortListener[]
  note?: string
}

export type PortCheckStatus = 'free' | 'occupied' | 'unknown'

export interface PortCheckOutcome {
  status: PortCheckStatus
  /** 直接给界面显示的一行文字；occupied 时含端口与监听地址。 */
  message: string
  addresses: string[]
}

/**
 * 归一 /api/ports/check 的结果。与后端保持同一条纪律：
 * `in_use:null` 是「没查成」，不是「冲突」也不是「空闲」——界面禁用提交的
 * 条件只看 occupied，unknown 一律降级为安装时以后端为准。
 */
export function portCheckOutcome(data: PortCheckResponse | null | undefined): PortCheckOutcome {
  const port = Number(data?.port)
  if (!data || !Number.isFinite(port)) {
    return { status: 'unknown', message: '端口检查不可用；安装时以后端为准', addresses: [] }
  }
  if (data.in_use === true) {
    const listeners = Array.isArray(data.listeners) ? data.listeners : []
    const addresses: string[] = []
    const processes: string[] = []
    for (const listener of listeners) {
      const address = String(listener?.address ?? '').trim()
      if (address && !addresses.includes(address)) addresses.push(address)
      const process = String(listener?.process ?? '').trim()
      if (process && !processes.includes(process)) processes.push(process)
    }
    const where = addresses.length ? `监听地址 ${addresses.join('、')}` : '监听地址未知'
    const who = processes.length ? `；进程 ${processes.join(', ')}` : ''
    return { status: 'occupied', message: `端口 ${port} 已被占用（${where}${who}）`, addresses }
  }
  if (data.in_use === false) {
    return { status: 'free', message: `端口 ${port} 未被监听`, addresses: [] }
  }
  const note = typeof data.note === 'string' ? data.note.trim() : ''
  return {
    status: 'unknown',
    message: `端口检查不可用${note ? `：${note}` : ''}；安装时以后端为准`,
    addresses: [],
  }
}

/** 安装对话框的唯一端口预检入口；降级与 400 由调用方按 PortCheckOutcome 处理。 */
export async function fetchPortCheck(api: Api, port: number): Promise<PortCheckResponse> {
  return api.get<PortCheckResponse>('/ports/check', { query: { port } })
}

/* ---------------- 镜像下载源 ---------------- */

export interface ImageMirrorPreset {
  id: 'official' | 'daocloud' | '1ms'
  prefix: string
  label: string
  note: string
}

/** 固定预设：官方 Docker Hub（空前缀）与两个公开加速前缀；其它走「自定义」。 */
export const IMAGE_MIRRORS: ImageMirrorPreset[] = [
  {
    id: 'official',
    prefix: '',
    label: 'Docker Hub 官方',
    note: '直接使用 Docker Hub（docker.io），不经过第三方代理。',
  },
  {
    id: 'daocloud',
    prefix: 'docker.m.daocloud.io',
    label: 'DaoCloud 加速',
    note: 'DaoCloud 公开加速代理；只改写 Docker Hub 镜像前缀。',
  },
  {
    id: '1ms',
    prefix: 'docker.1ms.run',
    label: '1ms 加速',
    note: '1ms.run 公开加速代理；只改写 Docker Hub 镜像前缀。',
  },
]

export const IMAGE_MIRROR_HELP =
  '加速仅改写 Docker Hub 镜像前缀，非 Docker Hub 镜像不改写；第三方代理不校验镜像内容。'

/** 统一成后端接受的形式：去空白、去 http(s)://、去末尾斜杠。 */
export function normalizeImageMirror(raw: string | null | undefined): string {
  let text = (raw ?? '').trim()
  text = text.replace(/^https?:\/\//i, '')
  text = text.replace(/\/+$/, '')
  return text
}

/** 前缀 → 展示名：命中预设用预设名，自定义显示前缀本身，空 = Docker Hub 官方。 */
export function imageMirrorLabel(prefix: string | null | undefined): string {
  const text = normalizeImageMirror(prefix)
  if (text === '') return 'Docker Hub 官方'
  const preset = IMAGE_MIRRORS.find((item) => item.prefix === text)
  return preset ? preset.label : text
}

const IMAGE_MIRROR_PATTERN = /^[A-Za-z0-9._\-:/]+$/

/** 与后端规则一致：可空；仅主机[:端口][/路径]，不允许空白/@/..。返回错误文案或 null。 */
export function validateImageMirror(prefix: string | null | undefined): string | null {
  const text = normalizeImageMirror(prefix)
  if (text === '') return null
  if (text.length > 128) return `镜像源过长（${text.length} 字符，上限 128）`
  if (/\s/.test(text)) return '镜像源不能包含空白字符'
  if (text.includes('@')) return '镜像源不能包含 @'
  if (!IMAGE_MIRROR_PATTERN.test(text)) return '镜像源只允许 [A-Za-z0-9._-] 以及 : / 分隔符'
  const segments = text.split('/')
  if (segments.some((segment) => segment === '' || segment === '.' || segment === '..')) {
    return '镜像源不能包含空的、. 或 .. 路径段'
  }
  return null
}

/* ---------------- 剧本参数与预演 ---------------- */

export type AppDeployMode = 'deploy' | 'redeploy'

/** `app_deploy` 的参数：params 是 JSON 字符串，整体在剧本里标记 sensitive。
 * image_mirror 为空 = Docker Hub 官方源；非空只改写 Docker Hub 镜像前缀。 */
export function appDeployParams(
  appId: string,
  instance: string,
  values: Record<string, string>,
  mode: AppDeployMode = 'deploy',
  imageMirror = '',
): Record<string, string> {
  return {
    app: appId,
    instance: (instance ?? '').trim(),
    params: JSON.stringify(values ?? {}),
    mode,
    image_mirror: normalizeImageMirror(imageMirror),
  }
}

/** `app_update`：对实例 docker compose pull + up -d；参数只有 app 与 instance。 */
export function appUpdateParams(appId: string, instance: string): Record<string, string> {
  return { app: appId, instance: (instance ?? '').trim() }
}

export function appDestroyParams(
  appId: string,
  instance: string,
  purge: boolean,
): Record<string, string> {
  return { app: appId, instance, purge: purge ? 'true' : 'false' }
}

/**
 * `app_start` / `app_stop` 的参数：只有 app 与 instance。
 * data_dir 由剧本用 `{{ zaobot.data_dir }}` 注入，前端不提供路径；
 * instance 留空 = 应用 id（与 app_deploy 的约定一致）。
 */
export function appStartParams(appId: string, instance: string): Record<string, string> {
  return { app: appId, instance: (instance ?? '').trim() }
}

export function appStopParams(appId: string, instance: string): Record<string, string> {
  return { app: appId, instance: (instance ?? '').trim() }
}

export interface StepPreview {
  summary: string
  plan: string[]
}

/** 预演报告只有一步；摘要与计划都来自后端（口令值已被脱敏）。 */
export function previewOf(run: RunRecord | null | undefined): StepPreview {
  const step = reportOf(run)[0]
  return {
    summary: step?.text || '',
    plan: Array.isArray(step?.plan) ? step.plan : [],
  }
}

/* ---------------- 运行环境（GET /api/runtimes） ---------------- */

export type RuntimeId = 'docker' | 'php' | 'node' | 'nginx'

export interface MultiVersionNote {
  supported: boolean
  note: string
}

export interface RuntimeInstallable {
  supported: boolean
  reason?: string
  versions: string[]
  default_version?: string
  playbook: string
  multi_version?: MultiVersionNote
  notes: string[]
}

export interface DockerStatus {
  installed: boolean
  client_version?: string | null
  server_version?: string | null
  daemon_running: boolean
  compose_available: boolean
  compose_version?: string | null
  notes: string[]
}

export interface PhpVersionStatus {
  version: string
  fpm_unit: string
  fpm_state: string
  fpm_running: boolean
  sockets: string[]
}

export interface PhpStatus {
  installed: boolean
  cli_version?: string | null
  fpm_version?: string | null
  versions: PhpVersionStatus[]
  socket_dir?: string | null
  notes: string[]
}

export interface NodeManaged {
  version: string
  dir: string
  bin_present: boolean
  archive_present: boolean
}

export interface NodeStatus {
  installed: boolean
  root: string
  versions: NodeManaged[]
  notes: string[]
}

export interface NginxStatus {
  installed: boolean
  version?: string | null
  running: boolean
  notes: string[]
}

export interface RuntimeDistro {
  id: string
  version_id: string
  pretty_name: string
  family: string
  supported: boolean
}

export interface RuntimeItem {
  runtime: RuntimeId
  label: string
  status: DockerStatus | PhpStatus | NodeStatus | NginxStatus
  installable: RuntimeInstallable
}

export interface RuntimesResponse {
  distro: RuntimeDistro
  items: RuntimeItem[]
  hints: string[]
  source: string
}

/** 每段卡片的「为什么需要它 / 装了能做什么」。 */
export const RUNTIME_COPY: Record<RuntimeId, { title: string; why: string }> = {
  docker: {
    title: 'Docker 引擎',
    why: '应用商店的每个应用都是一个 compose 项目；Docker 页的容器、镜像与编排也依赖它。没装引擎时应用只能浏览、不能部署。',
  },
  php: {
    title: 'PHP 运行环境',
    why: 'PHP 站点由 Nginx 交给 PHP-FPM 执行；可选发行版单版本，或在 Debian 上从 SURY 安装多个版本。',
  },
  node: {
    title: 'Node（托管版本）',
    why: 'Node 站点以后端进程运行、Nginx 反代到本地端口；版本解包到面板数据目录，不用系统包、不写 /usr/local。',
  },
  nginx: {
    title: 'Nginx',
    why: '站点页需要 Nginx；安装只来自发行版仓库，可选启动服务。',
  },
}

export function runtimeOf(
  data: RuntimesResponse | null | undefined,
  runtime: RuntimeId,
): RuntimeItem | undefined {
  return data?.items?.find((item) => item.runtime === runtime)
}

export interface RuntimeSummary {
  tone: string
  label: string
}

export function dockerSummary(status: DockerStatus | null | undefined): RuntimeSummary {
  if (!status?.installed) return { tone: 'off', label: '未安装' }
  if (!status.daemon_running) return { tone: 'warn', label: 'daemon 不可达' }
  return { tone: 'ok', label: 'daemon 运行中' }
}

export function phpSummary(status: PhpStatus | null | undefined): RuntimeSummary {
  if (!status?.installed) return { tone: 'off', label: '未安装' }
  if (status.versions?.some((version) => version.fpm_running)) return { tone: 'ok', label: 'FPM 运行中' }
  return { tone: 'warn', label: '已安装，FPM 未运行' }
}

export function nodeSummary(status: NodeStatus | null | undefined): RuntimeSummary {
  const versions = status?.versions ?? []
  if (!status?.installed || versions.length === 0) return { tone: 'off', label: '未安装' }
  const usable = versions.filter((version) => version.bin_present).length
  return usable > 0
    ? { tone: 'ok', label: `${usable} 个版本可用` }
    : { tone: 'warn', label: '已解包，bin 缺失' }
}

export function nginxSummary(status: NginxStatus | null | undefined): RuntimeSummary {
  if (!status?.installed) return { tone: 'off', label: '未安装' }
  if (status.running) return { tone: 'ok', label: '运行中' }
  return { tone: 'warn', label: '已安装，未运行' }
}

export function runtimeSummary(item: RuntimeItem | null | undefined): RuntimeSummary {
  if (!item) return { tone: 'unknown', label: '未知' }
  if (item.runtime === 'docker') return dockerSummary(item.status as DockerStatus)
  if (item.runtime === 'php') return phpSummary(item.status as PhpStatus)
  if (item.runtime === 'nginx') return nginxSummary(item.status as NginxStatus)
  return nodeSummary(item.status as NodeStatus)
}

/** 系统应用是否已装：统一列表的「已安装」筛选与操作文案用。 */
export function runtimeInstalled(item: RuntimeItem | null | undefined): boolean {
  if (!item) return false
  return Boolean((item.status as { installed?: boolean }).installed)
}

/** 系统应用的版本摘要；没有版本时返回空串，由界面显示「—」。 */
export function runtimeVersionLabel(item: RuntimeItem | null | undefined): string {
  if (!item) return ''
  if (item.runtime === 'docker') {
    const s = item.status as DockerStatus
    return s.server_version || s.client_version || ''
  }
  if (item.runtime === 'php') {
    const s = item.status as PhpStatus
    if (s.versions.length) return s.versions.map((v) => v.version).join(' / ')
    return s.cli_version || s.fpm_version || ''
  }
  if (item.runtime === 'node') {
    const s = item.status as NodeStatus
    return s.versions.map((v) => v.version).join(' / ')
  }
  const s = item.status as NginxStatus
  return s.version || ''
}

/** `runtime_*` 剧本：Docker/PHP 单版本/Nginx 无参数；Node 只接受固定清单里的版本；
 * PHP 指定版本时还必须显式同意 SURY 第三方仓库。 */
export function runtimeInstallRequest(
  runtime: RuntimeId,
  version?: string,
  options: { phpRepoConsent?: boolean } = {},
): { playbook: string; params: Record<string, string> } {
  const playbook =
    runtime === 'docker'
      ? 'runtime_docker'
      : runtime === 'php'
        ? 'runtime_php'
        : runtime === 'nginx'
          ? 'runtime_nginx'
          : 'runtime_node'
  if (runtime === 'node' && version) return { playbook, params: { version } }
  if (runtime === 'php' && version) {
    return {
      playbook,
      params: {
        version,
        repo_consent: options.phpRepoConsent ? 'true' : 'false',
      },
    }
  }
  return { playbook, params: {} }
}

/* ---------------- 查询钩子 ---------------- */

/** catalog 15 秒轮询；安装/卸载后由页面 invalidate ['apps'] 立即刷新。
 *  `enabled=false` 时供软件市场（只含系统应用）跳过 catalog 请求。 */
export function useAppsCatalog(enabled = true) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(15000)
  const query = useQuery({
    queryKey: ['apps', 'catalog'],
    queryFn: () => api.get<AppsCatalogResponse>('/apps'),
    enabled: status === 'authed' && enabled,
    refetchInterval: interval,
    placeholderData: keepPreviousData,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/** 实例设置：只读非敏感参数；口令绝不返回。实例目录缺失时 env_exists=false。 */
export function useAppInstanceConfig(instanceId: string | null) {
  const { api, status } = useServices()
  const id = instanceId ?? ''
  return useQuery({
    queryKey: ['apps', 'instance-config', id],
    queryFn: () => api.get<AppInstanceConfigResponse>(`/apps/instances/${encodeURIComponent(id)}/config`),
    enabled: status === 'authed' && id !== '',
  })
}

/** 实例状态由 compose 项目/容器实时计算；5 秒轮询。
 *  `enabled=false` 时供软件市场跳过实例请求。 */
export function useAppInstances(enabled = true) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(5000)
  const query = useQuery({
    queryKey: ['apps', 'instances'],
    queryFn: () => api.get<AppInstancesResponse>('/apps/instances'),
    enabled: status === 'authed' && enabled,
    refetchInterval: interval,
    placeholderData: keepPreviousData,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

/** 运行时状态要问 docker / php / systemctl；后端放在长组，安装后手动 invalidate。 */
export const RUNTIMES_LONG_REQUEST = { timeoutMs: 0 } as const

export function useRuntimes(enabled = true) {
  const { api, status } = useServices()
  const interval = useVisiblePolling(30000)
  const query = useQuery({
    queryKey: ['runtimes'],
    queryFn: () => api.get<RuntimesResponse>('/runtimes', RUNTIMES_LONG_REQUEST),
    enabled: status === 'authed' && enabled,
    refetchInterval: interval,
    placeholderData: keepPreviousData,
  })
  useVisibilityRefetch(query.refetch)
  return query
}

export { dateTime as formatDateTime }
