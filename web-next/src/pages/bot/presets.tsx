/* 预设：管理员指令模板的 CRUD，嵌在「应用」页的预设标签里。
 *
 * 预设只保存名称与指令文本，不包含能力、上限或模型；本页也不提供“应用到
 * Bot”的写操作——载入发生在 Bot 管理弹窗，且保存后才生效。 */

import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Loader2Icon,
  PencilIcon,
  PlusIcon,
  SlidersHorizontalIcon,
  Trash2Icon,
} from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from '@/components/ui/item'
import { Textarea } from '@/components/ui/textarea'
import { useConfirm } from '@/components/confirm-dialog'
import { EmptyState } from '@/components/empty-state'
import { ApiError } from '@/lib/api'
import { formatTimestamp } from '@/lib/env'
import { useServices } from '@/lib/services'
import {
  PRESET_INSTRUCTIONS_MAX,
  PRESET_NAME_MAX,
  PRESETS_QUERY_KEY,
  createPresetApi,
  safePresetError,
  type BotPreset,
  type PresetInput,
} from '@/lib/agent/presets'

const EMPTY: PresetInput = { name: '', instructions: '' }

export function PresetsPanel() {
  const { api, status } = useServices()
  const client = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [editing, setEditing] = useState<BotPreset | 'new' | null>(null)
  const [form, setForm] = useState<PresetInput>(EMPTY)
  const [error, setError] = useState<string | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)

  const query = useQuery({
    queryKey: PRESETS_QUERY_KEY,
    queryFn: () => createPresetApi(api).list(),
    enabled: status === 'authed',
  })

  function begin(item?: BotPreset) {
    setForm(item ? { name: item.name, instructions: item.instructions } : EMPTY)
    setFormError(null)
    setEditing(item || 'new')
  }

  async function save() {
    if (!editing || saving) return
    if (!form.name.trim() || !form.instructions.trim()) {
      setFormError('请填写预设名称和指令。')
      return
    }
    setSaving(true)
    setFormError(null)
    try {
      if (editing === 'new') {
        await createPresetApi(api).create(form)
      } else {
        const input: Partial<PresetInput> = {
          ...(form.name !== editing.name ? { name: form.name } : {}),
          ...(form.instructions !== editing.instructions ? { instructions: form.instructions } : {}),
        }
        await createPresetApi(api).update(editing.id, input)
      }
      setEditing(null)
      await client.invalidateQueries({ queryKey: PRESETS_QUERY_KEY })
    } catch (reason) {
      setFormError(safePresetError(reason, '保存预设失败，请重试。'))
      // 被拒绝的输入可能含密钥：显示安全文案后清空表单，不回显原文。
      if (reason instanceof ApiError && reason.code === 'invalid_preset') setForm(EMPTY)
    } finally {
      setSaving(false)
    }
  }

  async function remove(item: BotPreset) {
    const ok = await confirm({
      title: `删除预设「${item.name}」`,
      body: '只删除模板，不影响已保存的 Bot。此操作无法撤销。',
      confirmLabel: '删除预设',
      tone: 'danger',
    })
    if (!ok) return
    setError(null)
    try {
      await createPresetApi(api).remove(item.id)
      await client.invalidateQueries({ queryKey: PRESETS_QUERY_KEY })
    } catch (reason) {
      setError(safePresetError(reason, '删除预设失败，请重试。'))
    }
  }

  const items = Array.isArray(query.data?.items) ? query.data.items.filter((item) => item?.id) : []

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <section className="flex min-w-0 flex-col gap-3 rounded-xl border border-border bg-card p-3 sm:p-4" aria-label="预设">
        <div className="flex min-w-0 flex-wrap items-start justify-between gap-3">
          <div className="min-w-0">
            <h2 className="text-base font-semibold">指令模板</h2>
            <p className="text-sm text-ink-3">每个账号最多保留 30 个预设。请勿填写密码、私钥或 API Key。</p>
          </div>
          <Button size="sm" onClick={() => begin()}>
            <PlusIcon data-icon="inline-start" />新建预设
          </Button>
        </div>

        {error ? (
          <Alert variant="destructive">
            <AlertTitle>操作未完成</AlertTitle>
            <AlertDescription role="alert">{error}</AlertDescription>
          </Alert>
        ) : null}

        {query.isError ? (
          <Alert variant="destructive">
            <AlertTitle>预设加载失败</AlertTitle>
            <AlertDescription>{safePresetError(query.error, '预设加载失败，请重试。')}</AlertDescription>
            <AlertAction><Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button></AlertAction>
          </Alert>
        ) : null}

        {query.isPending ? (
          <p role="status" className="flex items-center gap-2 text-sm text-ink-3">
            <Loader2Icon className="size-4 animate-spin" />正在加载预设…
          </p>
        ) : null}

        {query.data && !items.length ? (
          <EmptyState
            icon={SlidersHorizontalIcon}
            title="还没有预设"
            body="保存常用指令模板，创建或编辑 Bot 时可直接载入。预设只填指令文本，不改变能力或上限。"
            action={<Button onClick={() => begin()}>新建第一个预设</Button>}
          />
        ) : null}

        {items.length ? (
          <ul className="grid min-w-0 gap-2 md:grid-cols-2" aria-label="预设列表">
            {items.map((item) => (
              <Item asChild key={item.id} variant="outline" className="flex-col items-stretch gap-2.5 rounded-lg p-3">
                <li className="min-w-0" data-preset-id={item.id}>
                  <div className="flex min-w-0 items-start gap-2.5">
                    <ItemMedia variant="icon" className="mt-0.5 grid size-8 shrink-0 place-items-center rounded-lg bg-primary/10 text-primary">
                      <SlidersHorizontalIcon aria-hidden="true" />
                    </ItemMedia>
                    <ItemContent className="min-w-0 gap-0.5">
                      <ItemTitle className="line-clamp-none w-full break-words">{item.name}</ItemTitle>
                      <ItemDescription className="text-xs">更新于 {formatTimestamp(item.updated_at)}</ItemDescription>
                    </ItemContent>
                  </div>
                  <ItemDescription className="line-clamp-3 whitespace-pre-wrap text-sm text-ink-2">{item.instructions}</ItemDescription>
                  <ItemActions className="mt-auto flex-wrap gap-2">
                    <Button variant="outline" size="sm" aria-label={`编辑预设 ${item.name}`} onClick={() => begin(item)}>
                      <PencilIcon />编辑
                    </Button>
                    <Button variant="ghost" size="sm" className="text-danger" aria-label={`删除预设 ${item.name}`} onClick={() => void remove(item)}>
                      <Trash2Icon />删除
                    </Button>
                  </ItemActions>
                </li>
              </Item>
            ))}
          </ul>
        ) : null}
      </section>

      {editing ? (
        <Dialog open onOpenChange={(next) => { if (!next && !saving) setEditing(null) }}>
          <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
            <DialogHeader>
              <DialogTitle>{editing === 'new' ? '新建预设' : '编辑预设'}</DialogTitle>
              <DialogDescription>预设只保存指令文本，应用时不会修改 Bot 的能力、上限或模型。</DialogDescription>
            </DialogHeader>
            <div className="flex min-w-0 flex-col gap-3">
              <Field>
                <FieldLabel htmlFor="preset-name">名称</FieldLabel>
                <Input
                  id="preset-name"
                  maxLength={PRESET_NAME_MAX}
                  value={form.name}
                  onChange={(event) => setForm({ ...form, name: event.target.value })}
                />
                <FieldDescription>{form.name.length}/{PRESET_NAME_MAX}</FieldDescription>
              </Field>
              <Field>
                <FieldLabel htmlFor="preset-instructions">指令</FieldLabel>
                <Textarea
                  id="preset-instructions"
                  className="mono max-h-72 min-h-48 resize-y"
                  maxLength={PRESET_INSTRUCTIONS_MAX}
                  value={form.instructions}
                  onChange={(event) => setForm({ ...form, instructions: event.target.value })}
                />
                <FieldDescription>{form.instructions.length}/{PRESET_INSTRUCTIONS_MAX}</FieldDescription>
              </Field>
              <p className="text-xs text-ink-3">请勿填写密码、私钥或 API Key。疑似密钥内容会被安全拒绝。</p>
              {formError ? <Alert variant="destructive"><AlertDescription role="alert">{formError}</AlertDescription></Alert> : null}
            </div>
            <DialogFooter>
              <Button variant="outline" disabled={saving} onClick={() => setEditing(null)}>取消</Button>
              <Button disabled={saving} onClick={() => void save()}>{saving ? '保存中…' : '保存预设'}</Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      ) : null}
      {confirmDialog}
    </div>
  )
}
