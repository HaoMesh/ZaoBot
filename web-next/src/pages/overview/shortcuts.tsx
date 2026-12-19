/* 快捷入口：卡片网格 + 编辑对话框。
 *
 * 白名单：后端没有「允许清单」接口，允许的 path 清单由 `lib/overview.ts`
 * 逐条镜像 `routes_overview.rs`；前端先拦（validateShortcuts），后端 PUT
 * 仍是最终裁决，失败原因在对话框里就地显示。 */

import { useEffect, useState } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { Link } from 'react-router'
import {
  ArrowDownIcon,
  ArrowUpIcon,
  ArrowUpRightIcon,
  PencilIcon,
} from 'lucide-react'
import { Checkbox } from '@/components/ui/checkbox'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  Field,
  FieldDescription,
  FieldGroup,
  FieldLabel,
  FieldLegend,
  FieldSet,
} from '@/components/ui/field'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { EmptyState } from '@/components/empty-state'
import { Skeleton } from '@/components/ui/skeleton'
import { errorText } from '@/components/resource-view'
import { ROUTES } from '@/lib/routes'
import {
  MAX_SHORTCUTS,
  SHORTCUT_OPTIONS,
  validateShortcuts,
  type OverviewResponse,
  type Shortcut,
} from '@/lib/overview'
import { SectionCard } from './section'

const SKELETON = (
  <div className="grid grid-cols-2 gap-2">
    {Array.from({ length: 4 }).map((_, index) => <Skeleton key={index} className="h-9 w-full" />)}
  </div>
)

function shortcutIcon(path: string) {
  return ROUTES.find((route) => route.path === path)?.icon ?? ArrowUpRightIcon
}

function checkboxId(path: string): string {
  return `shortcut-${path.replace(/[^a-zA-Z0-9]+/g, '-')}`
}

export function ShortcutDialog({
  open,
  onOpenChange,
  current,
  onSave,
  onSaved,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  current: Shortcut[]
  onSave: (items: Shortcut[]) => Promise<Shortcut[]>
  onSaved: (items: Shortcut[]) => void
}) {
  const [selected, setSelected] = useState<Shortcut[]>(current)
  const [error, setError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)

  useEffect(() => {
    if (!open) return
    setSelected(current)
    setError(null)
    setSaving(false)
    // 只在打开的那一刻从当前值初始化；打开期间父组件刷新不应覆盖人的勾选。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open])

  const options = SHORTCUT_OPTIONS.slice()
  for (const item of selected) {
    if (!options.some((option) => option.path === item.path)) {
      options.push({ path: item.path, label: item.label })
    }
  }

  function toggle(path: string, label: string) {
    setError(null)
    if (selected.some((item) => item.path === path)) {
      setSelected(selected.filter((item) => item.path !== path))
      return
    }
    if (selected.length >= MAX_SHORTCUTS) {
      setError(`最多 ${MAX_SHORTCUTS} 个快捷入口`)
      return
    }
    setSelected([...selected, { path, label }])
  }

  function move(index: number, delta: number) {
    const next = selected.slice()
    const target = index + delta
    if (target < 0 || target >= next.length) return
    ;[next[index], next[target]] = [next[target], next[index]]
    setSelected(next)
  }

  async function save() {
    const problem = validateShortcuts(selected)
    if (problem) {
      setError(problem)
      return
    }
    setSaving(true)
    setError(null)
    try {
      const saved = await onSave(selected)
      onSaved(saved)
      onOpenChange(false)
    } catch (cause) {
      setError(errorText(cause))
    } finally {
      setSaving(false)
    }
  }

  const atMax = selected.length >= MAX_SHORTCUTS

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>编辑快捷入口</DialogTitle>
          <DialogDescription>从允许的页面里勾选，最多 {MAX_SHORTCUTS} 个；顺序即首页卡片顺序。</DialogDescription>
        </DialogHeader>
        <div className="grid gap-4 sm:grid-cols-2">
          <FieldSet>
            <FieldLegend variant="label">允许的页面</FieldLegend>
            <FieldDescription>勾选要显示的页面；不在这份清单里的 path 会先在前端被拦下。</FieldDescription>
            <FieldGroup className="gap-1.5">
              {options.map((option) => {
                const checked = selected.some((item) => item.path === option.path)
                const id = checkboxId(option.path)
                return (
                  <Field key={option.path} orientation="horizontal" data-disabled={!checked && atMax ? true : undefined}>
                    <Checkbox
                      id={id}
                      checked={checked}
                      disabled={!checked && atMax}
                      onCheckedChange={() => toggle(option.path, option.label)}
                    />
                    <FieldLabel htmlFor={id} className="min-w-0 font-normal">
                      <span className="min-w-0 truncate">{option.label}</span>
                      <span className="mono shrink-0 text-xs text-ink-3">{option.path}</span>
                    </FieldLabel>
                  </Field>
                )
              })}
            </FieldGroup>
          </FieldSet>
          <div className="flex flex-col gap-2">
            <p className="text-sm font-medium">已选 {selected.length}/{MAX_SHORTCUTS}</p>
            {selected.length === 0 ? (
              <p className="text-sm text-ink-3">还没有选择页面。保存空列表会隐藏所有快捷入口。</p>
            ) : (
              <ol className="flex flex-col gap-1.5">
                {selected.map((item, index) => (
                  <li
                    key={item.path}
                    className="flex items-center gap-2 rounded-md border border-border px-2 py-1.5"
                  >
                    <span className="num w-5 shrink-0 text-xs text-ink-3">{index + 1}</span>
                    <span className="min-w-0 flex-1 truncate text-sm">{item.label}</span>
                    <span className="mono hidden max-w-[12ch] truncate text-xs text-ink-3 sm:inline">{item.path}</span>
                    <Button
                      size="icon-xs"
                      variant="ghost"
                      aria-label={`上移 ${item.label}`}
                      disabled={index === 0}
                      onClick={() => move(index, -1)}
                    >
                      <ArrowUpIcon />
                    </Button>
                    <Button
                      size="icon-xs"
                      variant="ghost"
                      aria-label={`下移 ${item.label}`}
                      disabled={index === selected.length - 1}
                      onClick={() => move(index, 1)}
                    >
                      <ArrowDownIcon />
                    </Button>
                  </li>
                ))}
              </ol>
            )}
            {atMax ? <p className="text-xs text-warn">已达上限，先取消一项才能再选。</p> : null}
          </div>
        </div>
        {error ? (
          <Alert variant="destructive">
            <AlertTitle>保存失败</AlertTitle>
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : null}
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)} disabled={saving}>
            取消
          </Button>
          <Button onClick={() => void save()} disabled={saving}>
            {saving ? '保存中…' : '保存'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

export function ShortcutsCard({
  query,
  shortcuts,
  note,
  onSave,
  onSaved,
}: {
  query: UseQueryResult<OverviewResponse>
  shortcuts: Shortcut[]
  note?: string
  onSave: (items: Shortcut[]) => Promise<Shortcut[]>
  onSaved: (items: Shortcut[]) => void
}) {
  const [open, setOpen] = useState(false)
  return (
    <>
      <SectionCard
        query={query}
        title="快捷入口"
        description={`最多 ${MAX_SHORTCUTS} 个，保存后立即生效`}
        action={
          <Button variant="outline" size="sm" onClick={() => setOpen(true)}>
            <PencilIcon data-icon="inline-start" />
            编辑
          </Button>
        }
        skeleton={SKELETON}
      >
        {() => (
          <div className="flex flex-1 flex-col gap-2">
            {note ? <p className="text-xs text-warn">{note}</p> : null}
            {shortcuts.length ? (
              <div className="grid grid-cols-2 gap-2.5">
                {shortcuts.map((item) => {
                  const Icon = shortcutIcon(item.path)
                  return (
                    <Link
                      key={item.path}
                      to={item.path}
                      className="zaobot-card-interactive group flex min-w-0 items-center gap-2.5 rounded-xl border border-border bg-card px-3.5 py-2.5 text-sm no-underline hover:bg-muted/40 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
                    >
                      <span
                        className="grid size-7 shrink-0 place-items-center rounded-lg bg-muted text-ink-2 transition-colors group-hover:bg-accent group-hover:text-accent-foreground"
                        aria-hidden="true"
                      >
                        <Icon className="size-3.5" />
                      </span>
                      <span className="min-w-0 flex-1 truncate font-medium text-foreground">{item.label}</span>
                      <ArrowUpRightIcon
                        className="size-3.5 shrink-0 text-ink-3 opacity-50 transition-transform duration-150 group-hover:translate-x-0.5 group-hover:-translate-y-0.5 group-hover:text-primary group-hover:opacity-100"
                        aria-hidden="true"
                      />
                    </Link>
                  )
                })}
              </div>
            ) : (
              <EmptyState
                title="还没有快捷入口"
                body="从允许的页面里挑选几个，最多 12 个。"
                action={
                  <Button size="sm" variant="outline" onClick={() => setOpen(true)}>
                    编辑
                  </Button>
                }
              />
            )}
          </div>
        )}
      </SectionCard>
      <ShortcutDialog
        open={open}
        onOpenChange={setOpen}
        current={shortcuts}
        onSave={onSave}
        onSaved={onSaved}
      />
    </>
  )
}