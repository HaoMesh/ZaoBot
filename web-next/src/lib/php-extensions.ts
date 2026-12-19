/* PHP 扩展视图的数据层（C38-02 / ADR-043）。
 *
 * 两个只读数据源：
 *   GET /api/runtimes/php/extensions?version=8.2
 *   → { available, version, binary, note, modules, zend_modules, ini }
 *   GET /api/runtimes/php/extension-catalog?version=8.2
 *   → { version, family, supported, note, items: [{ id, label, package, ... }] }
 *
 * 前者固定 argv 跑 `php<version> -m` / `--ini`（失败回退 `php`），只回答
 * 「当前 CLI 加载了哪些模块、用了哪些 ini」。后者是 ADR-043 的固定扩展目录：
 * 只读，包名/模块名由后端目录生成，前端不拼包名，也不接受任意输入。
 * 启用 / 停用 / 安装 / 卸载全部走 `runs.dryThenRun('php_extension', …)`，
 * 本模块只提供查询，不直接写。
 *
 * `available=false`、`installed=null`、`enabled=null` 都是正常诊断结果
 * （机器没装 PHP、非 root、包查询失败等），原样保留，不把「读不到」
 * 写成「没有扩展 / 未安装」。
 *
 * 分层：lib 不依赖 components/pages（v2 guards），只依赖 `@/lib/*` 与 hooks。
 */

import { useQuery } from '@tanstack/react-query'
import { useServices } from './services'

export interface PhpExtensions {
  available: boolean
  version: string
  binary: string
  note: string | null
  modules: string[]
  zend_modules: string[]
  ini: { loaded: string | null; scan_dir: string | null }
}

function textOf(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

function optionalText(value: unknown): string | null {
  const text = textOf(value)
  return text === '' ? null : text
}

/** 数组字段：非字符串丢弃，trim、去空、去重、按码位排序。 */
function cleanNames(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  const names = new Set<string>()
  for (const entry of value) {
    const name = textOf(entry)
    if (name !== '') names.add(name)
  }
  return [...names].sort()
}

function objectOf(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === 'object' ? (value as Record<string, unknown>) : {}
}

/** 防御性归一：任何缺失/异常字段都退化为空值，界面不因响应残缺而崩。 */
export function normalizePhpExtensions(raw: unknown): PhpExtensions {
  const source = objectOf(raw)
  const ini = objectOf(source.ini)
  return {
    available: source.available === true,
    version: textOf(source.version),
    binary: textOf(source.binary),
    note: optionalText(source.note),
    modules: cleanNames(source.modules),
    zend_modules: cleanNames(source.zend_modules),
    ini: {
      loaded: optionalText(ini.loaded),
      scan_dir: optionalText(ini.scan_dir),
    },
  }
}

export function phpExtensionsQueryKey(version: string | null) {
  return ['php-extensions', version] as const
}

/** 只在 enabled（页签打开）且版本非空时请求；切换版本自动换 key。 */
export function usePhpExtensions(version: string | null, enabled: boolean) {
  const { api, status } = useServices()
  const target = textOf(version)
  return useQuery({
    queryKey: phpExtensionsQueryKey(target === '' ? null : target),
    queryFn: async () =>
      normalizePhpExtensions(
        await api.get<unknown>('/runtimes/php/extensions', {
          query: { version: target },
        }),
      ),
    enabled: status === 'authed' && enabled && target !== '',
    staleTime: 0,
    retry: false,
  })
}

/* ---------------- ADR-043：固定扩展目录（只读，写入走 php_extension 剧本） ---------------- */

export interface PhpExtensionCatalogItem {
  id: string
  label: string
  /** 发行版包名（后端按 php<version>-<suffix> 生成；前端只展示，不拼接）。 */
  package: string
  /** phpenmod / phpdismod 使用的模块名。 */
  module: string
  /** true/false 来自包查询；查询失败为 null（未知，不等于未安装）。 */
  installed: boolean | null
  /** true/false 来自 `php<version> -m`；命令失败为 null。 */
  enabled: boolean | null
  can_install: boolean
  can_toggle: boolean
  can_remove: boolean
}

export interface PhpExtensionCatalog {
  version: string
  /** debian / ubuntu / rhel / unknown。 */
  family: string
  supported: boolean
  note: string | null
  items: PhpExtensionCatalogItem[]
}

/** 三态：只有明确的 true/false 才保留；缺失、null、字符串等一律视为未知。 */
function triState(value: unknown): boolean | null {
  if (value === true) return true
  if (value === false) return false
  return null
}

/** can_* 只认 true；0/1、字符串等异常值都按不可用处理（宁可不给按钮）。 */
function flag(value: unknown): boolean {
  return value === true
}

/** 目录条目：丢弃非对象、空 id 与重复 id；缺失字段退化为空/未知。 */
function cleanCatalogItems(value: unknown): PhpExtensionCatalogItem[] {
  if (!Array.isArray(value)) return []
  const seen = new Set<string>()
  const items: PhpExtensionCatalogItem[] = []
  for (const entry of value) {
    if (entry === null || typeof entry !== 'object' || Array.isArray(entry)) continue
    const source = entry as Record<string, unknown>
    const id = textOf(source.id)
    if (id === '' || seen.has(id)) continue
    seen.add(id)
    items.push({
      id,
      label: textOf(source.label) || id,
      package: textOf(source.package),
      module: textOf(source.module),
      installed: triState(source.installed),
      enabled: triState(source.enabled),
      can_install: flag(source.can_install),
      can_toggle: flag(source.can_toggle),
      can_remove: flag(source.can_remove),
    })
  }
  return items
}

/** 防御性归一：目录响应残缺时退化为空目录，不因为后端字段异常崩掉页签。 */
export function normalizePhpExtensionCatalog(raw: unknown): PhpExtensionCatalog {
  const source = objectOf(raw)
  return {
    version: textOf(source.version),
    family: textOf(source.family),
    supported: source.supported === true,
    note: optionalText(source.note),
    items: cleanCatalogItems(source.items),
  }
}

export function phpExtensionCatalogQueryKey(version: string | null) {
  return ['php-extension-catalog', version] as const
}

/** 只在扩展页签打开且版本非空时请求；与模块视图各自独立缓存。 */
export function usePhpExtensionCatalog(version: string | null, enabled: boolean) {
  const { api, status } = useServices()
  const target = textOf(version)
  return useQuery({
    queryKey: phpExtensionCatalogQueryKey(target === '' ? null : target),
    queryFn: async () =>
      normalizePhpExtensionCatalog(
        await api.get<unknown>('/runtimes/php/extension-catalog', {
          query: { version: target },
        }),
      ),
    enabled: status === 'authed' && enabled && target !== '',
    staleTime: 0,
    retry: false,
  })
}
