/* Bot 上下文选择：模块级 store，整页、Dock 与各业务页共用。
 *
 * v1 的语义（`js/app/agentDock.js` 的 M13-04 段）：
 * - 同时最多 2 个对象；同 kind 覆盖，不同 kind 追加，超出丢最早；
 * - 切页清空（由外壳调用 `setPage` 时触发 `clearContextSelections()`）；
 * - 离开详情页只清自己那个 kind，不误伤另一个仍在页面上的对象；
 * - 发送时交给服务端拼 `<context>`（新协议 `context` 字段），前端不拼文本。
 *
 * `getContextSelection()` 仍返回最后一个对象——F-04 的既有调用方不需要改。 */

import { useSyncExternalStore } from 'react'

export type ContextKind = 'site' | 'run' | 'draft' | 'container'

export interface ContextSelection {
  kind: ContextKind
  id: string
  label: string
}

export const MAX_CONTEXT_SELECTIONS = 2
export const CONTEXT_KINDS: ContextKind[] = ['site', 'run', 'draft', 'container']
export const CONTEXT_KIND_LABELS: Record<ContextKind, string> = {
  site: '站点',
  run: '执行记录',
  draft: '提案',
  container: '容器',
}
export const CONTEXT_LIMITS = { page: 40, objects: MAX_CONTEXT_SELECTIONS, id: 200, label: 100 }

let selections: ContextSelection[] = []
const listeners = new Set<() => void>()

function emit() {
  for (const listener of listeners) listener()
}

function sameSelection(left: ContextSelection, right: ContextSelection): boolean {
  return left.kind === right.kind && left.id === right.id && left.label === right.label
}

/** 同 kind 覆盖、不同 kind 追加、超过上限丢最早。纯函数，供测试与页面复用。 */
export function mergeContextSelection(
  current: ContextSelection[],
  incoming: ContextSelection,
): ContextSelection[] {
  const next = (Array.isArray(current) ? current : []).filter((entry) => entry.kind !== incoming.kind)
  next.push(incoming)
  while (next.length > MAX_CONTEXT_SELECTIONS) next.shift()
  return next
}

export function getContextSelections(): ContextSelection[] {
  return selections
}

export function getContextSelection(): ContextSelection | null {
  return selections.length ? selections[selections.length - 1] : null
}

export function setContextSelection(next: ContextSelection): void {
  const merged = mergeContextSelection(selections, next)
  if (merged.length === selections.length && merged.every((entry, index) => sameSelection(entry, selections[index]))) {
    return
  }
  selections = merged
  emit()
}

/** 只清指定 kind；不传就清空全部。 */
export function clearContextSelection(kind?: ContextKind): void {
  if (!selections.length) return
  if (kind) {
    if (!selections.some((entry) => entry.kind === kind)) return
    selections = selections.filter((entry) => entry.kind !== kind)
  } else {
    selections = []
  }
  emit()
}

export function clearContextSelections(): void {
  clearContextSelection()
}

/** 上下文条上的 ×：按 kind 移除；同 kind 只有一个槽位。 */
export function removeContextSelection(kind: ContextKind): void {
  clearContextSelection(kind)
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export const contextStore = {
  get: getContextSelection,
  getAll: getContextSelections,
  set: setContextSelection,
  clear: clearContextSelection,
  subscribe,
}

export function useContextSelection(): ContextSelection | null {
  return useSyncExternalStore(subscribe, getContextSelection, getContextSelection)
}

export function useContextSelections(): ContextSelection[] {
  return useSyncExternalStore(subscribe, getContextSelections, getContextSelections)
}

/* ---------- 与 v1 的文本/字段拼装（服务端仍是唯一拼 `<context>` 的地方） ---------- */

function clipChars(text: string, max: number): string {
  const chars = Array.from(text)
  return chars.length > max ? chars.slice(0, max).join('') : text
}

/** 没有 label 时的兜底显示名：「站点 example.com」。 */
export function defaultSelectionLabel(selection: { kind: ContextKind; id: string; label?: string }): string {
  if (selection.label && selection.label.trim()) return selection.label.trim()
  const prefix = CONTEXT_KIND_LABELS[selection.kind]
  return selection.id ? `${prefix} ${selection.id}` : prefix
}

export interface AgentContextPayload {
  page?: string
  objects: Array<{ kind: ContextKind; id: string; label: string }>
}

/**
 * 新协议 `context` 字段。没有页面也没有对象时返回 null（请求体里就不出现）。
 * 与 v1 `contextPayload` 同义：只发四种已知 kind，字段按服务端上限预先收口。
 */
export function contextPayload(page: string | null | undefined, list: ContextSelection[] = getContextSelections()): AgentContextPayload | null {
  const objects: AgentContextPayload['objects'] = []
  for (const item of Array.isArray(list) ? list : []) {
    if (!CONTEXT_KINDS.includes(item.kind)) continue
    if (objects.length >= CONTEXT_LIMITS.objects) break
    objects.push({
      kind: item.kind,
      id: clipChars(item.id, CONTEXT_LIMITS.id),
      label: clipChars(item.label || defaultSelectionLabel(item), CONTEXT_LIMITS.label),
    })
  }
  const pageText = page ? clipChars(page, CONTEXT_LIMITS.page) : ''
  if (!pageText && objects.length === 0) return null
  return { ...(pageText ? { page: pageText } : {}), objects }
}

