/* Bot 预算块（Bot 页「设置」页签，原设置页 Bot 分段）：预算四项 +
 * 默认模型快捷选择。
 *
 * 判据来自 v1 `pages/settings/AgentSection.js`：
 * - 预算只取 section === 'Bot' 的四项，保存走 PUT /settings，
 *   提示「已保存，下一次对话生效」；
 * - 默认模型是 providers.is_default 的快捷方式，不在设置表里另存；
 *   没有 provider 时给「去配置模型」。 */

import { useRef, useState } from 'react'
import { BotIcon, SettingsIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { FieldGroup } from '@/components/ui/field'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { EmptyState } from '@/components/empty-state'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import {
  AGENT_HINT,
  AGENT_SAVED_TEXT,
  agentItems,
  collectChanges,
  isDirty,
  useSaveSettings,
  useSettings,
  valueOf,
  type SettingItem,
} from '@/lib/settings'
import {
  defaultProviderOf,
  modelOptions,
  providerOptionLabel,
  useProviders,
  type ProviderView,
} from '@/lib/providers'
import { useServices } from '@/lib/services'
import { SELECT_CLASS, SettingsField } from './settings-field'

function AgentBudget() {
  const query = useSettings()
  const save = useSaveSettings()
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  const [errors, setErrors] = useState<Record<string, string>>({})
  const saveGuard = useRef(false)

  const items = agentItems(query.data)
  const dirty = items.some((item) => isDirty(item, drafts))

  function setValue(item: SettingItem, value: string) {
    setDrafts((current) => ({ ...current, [item.key]: value }))
    setErrors((current) => {
      if (!current[item.key]) return current
      const next = { ...current }
      delete next[item.key]
      return next
    })
    if (save.error) save.reset()
  }

  async function submit() {
    if (saveGuard.current || save.isPending) return
    saveGuard.current = true
    try {
      const result = collectChanges(items, drafts)
      setErrors(result.errors)
      if (Object.keys(result.errors).length) return
      if (!Object.keys(result.values).length) return
      try {
        await save.mutateAsync(result.values)
        setDrafts({})
        setErrors({})
        toast.success(AGENT_SAVED_TEXT)
      } catch {
        /* 错误原文显示在下方，草稿保留 */
      }
    } finally {
      saveGuard.current = false
    }
  }

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="min-w-0 flex-1 basis-[260px] text-sm text-ink-3">{AGENT_HINT}</p>
        <Button
          size="sm"
          className="max-[639px]:w-full"
          disabled={!dirty || save.isPending}
          title={dirty ? undefined : '没有改动'}
          onClick={() => void submit()}
        >
          {save.isPending ? '保存中…' : '保存'}
        </Button>
      </div>

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>设置读取失败</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的设置</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {save.error ? (
        <Alert variant="destructive">
          <AlertTitle>保存失败</AlertTitle>
          <AlertDescription className="whitespace-pre-wrap break-words">{errorText(save.error)}</AlertDescription>
        </Alert>
      ) : null}

      {query.isPending && !query.data ? (
        <Card className="gap-0 py-0">
          <CardContent className="flex flex-col gap-2 p-4">
            <Skeleton className="h-5 w-1/4" />
            <Skeleton className="h-4 w-full" />
            <Skeleton className="h-4 w-2/3" />
          </CardContent>
        </Card>
      ) : null}

      {query.data && items.length === 0 ? (
        <Card className="gap-0 py-0">
          <CardContent className="p-4">
            <EmptyState title="没有 Bot 预算项。" body="接口没有返回 section 为 Bot 的设置项。" />
          </CardContent>
        </Card>
      ) : null}

      {items.length > 0 ? (
        <Card className="gap-0 py-0">
          <CardHeader className="border-b p-4">
            <CardTitle>
              Bot 预算
              <span className="ml-1.5 text-xs font-normal text-ink-3">{items.length} 项</span>
            </CardTitle>
          </CardHeader>
          <CardContent className="p-4">
            <FieldGroup className="gap-4">
              {items.map((item) => (
                <SettingsField
                  key={item.key}
                  item={item}
                  value={valueOf(item, drafts)}
                  error={errors[item.key]}
                  disabled={save.isPending}
                  onChange={(value) => setValue(item, value)}
                />
              ))}
            </FieldGroup>
          </CardContent>
        </Card>
      ) : null}
    </div>
  )
}

function DefaultModel({ onConfigure }: { onConfigure?: () => void }) {
  const { api } = useServices()
  const query = useProviders()
  const [busy, setBusy] = useState(false)
  const busyGuard = useRef(false)
  const providers = query.data ?? []
  const current = defaultProviderOf(providers)

  async function choose(provider: ProviderView | undefined) {
    if (!provider || busyGuard.current) return
    busyGuard.current = true
    setBusy(true)
    try {
      await api.post('/providers/' + encodeURIComponent(provider.id) + '/default')
      toast.success('已把「' + provider.name + '」设为默认')
      await query.refetch()
    } catch (error) {
      toast.error(errorText(error))
    } finally {
      busyGuard.current = false
      setBusy(false)
    }
  }

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b p-4">
        <CardTitle>
          默认模型
          {current ? <Badge variant="ok" className="ml-2">当前默认</Badge> : null}
        </CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 p-4">
        {query.isError && !query.data ? (
          <Alert variant="destructive">
            <AlertTitle>模型列表加载失败</AlertTitle>
            <AlertDescription>{errorText(query.error)}</AlertDescription>
            <AlertAction>
              <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
            </AlertAction>
          </Alert>
        ) : null}

        {query.isError && query.data ? (
          <Alert variant="warning">
            <AlertTitle>刷新失败，显示的是上次的模型列表</AlertTitle>
            <AlertDescription>{errorText(query.error)}</AlertDescription>
            <AlertAction>
              <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
            </AlertAction>
          </Alert>
        ) : null}

        {query.isPending && !query.data ? (
          <div className="flex flex-col gap-2">
            <Skeleton className="h-8 w-full" />
            <Skeleton className="h-4 w-1/2" />
          </div>
        ) : null}

        {query.data && providers.length === 0 ? (
          <EmptyState
            icon={BotIcon}
            title="还没有模型。"
            body="Bot 的每次回答都要经过模型。先配置一个，它才有东西可用。"
            action={onConfigure ? <Button size="sm" onClick={onConfigure}>去配置模型</Button> : undefined}
          />
        ) : null}

        {providers.length > 0 ? (
          <div className="flex flex-col gap-2">
            <label className="flex flex-col gap-1 text-sm" htmlFor="agent-default-model">
              <span className="text-ink-2">默认模型</span>
              <NativeSelect
                id="agent-default-model"
                className={SELECT_CLASS}
                wrapperClassName="max-w-[420px]"
                value={current ? current.id : ''}
                disabled={busy}
                onChange={(event) => {
                  const provider = providers.find((item) => item.id === event.target.value)
                  void choose(provider)
                }}
              >
                {modelOptions(providers, current).map((option) => (
                  <option key={option.value} value={option.value}>{option.label}</option>
                ))}
              </NativeSelect>
            </label>
            {current ? (
              <p className="text-sm text-ink-2">{providerOptionLabel(current)}</p>
            ) : (
              <div className="flex flex-wrap items-center gap-2">
                <p className="text-xs text-ink-3">
                  当前没有标记为默认的模型。选一个就会设为默认；Bot 走的就是这个模型。
                </p>
                {onConfigure ? (
                  <Button size="xs" variant="outline" onClick={onConfigure}>
                    <SettingsIcon data-icon="inline-start" />
                    去配置模型
                  </Button>
                ) : null}
              </div>
            )}
            <p className="text-xs text-ink-3">
              默认模型就是「模型账号」里标记为默认（is_default）的那一条，不在设置表里另存一份。下一次对话生效。
            </p>
          </div>
        ) : null}
      </CardContent>
    </Card>
  )
}

export function AgentSection({ onConfigureModels }: { onConfigureModels?: () => void }) {
  return (
    <div className="flex flex-col gap-4">
      <AgentBudget />
      <DefaultModel onConfigure={onConfigureModels} />
    </div>
  )
}