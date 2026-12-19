/* 模型选择：快速切换当前 Bot 的固定模型（provider），不改变 Bot 能力。
 * 输入框内的紧凑形态用 ghost 触发；页面头部使用带边框的按钮。 */

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { ChevronDownIcon, CpuIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { createBotApi } from '@/lib/agent/bots'
import { useAgentState, useAgentStore } from '@/lib/agent/store'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

interface ProviderItem {
  id?: string
  name?: string
  model?: string | null
  is_default?: boolean
}

export function AgentModelSelector({ compact = false }: { compact?: boolean }) {
  const { api, status } = useServices()
  const store = useAgentStore()
  const state = useAgentState()
  const client = useQueryClient()
  const bot = state.bots.items.find((item) => item.id === state.bots.currentBotId)

  const providers = useQuery({
    queryKey: ['agent', 'bot-providers'],
    queryFn: () => api.get<{ items?: ProviderItem[] }>('/providers'),
    enabled: status === 'authed',
    retry: false,
  })

  const items = (Array.isArray(providers.data?.items) ? providers.data.items : [])
    .filter((item): item is ProviderItem & { id: string } => Boolean(item?.id))
  const current = items.find((item) => item.id === bot?.provider_id)
  const globalDefault = items.find((item) => item.is_default)
  const value = bot?.provider_id || 'global'
  const label = !items.length
    ? '未配置模型'
    : bot?.provider_id
      ? (current?.name || current?.id || '固定模型')
      : `跟随全局${globalDefault?.name ? ` · ${globalDefault.name}` : ''}`
  // 输入框底栏只放模型名；「跟随全局」留在 title/菜单里，窄屏才放得下。
  const compactLabel = !items.length
    ? '未配置模型'
    : bot?.provider_id
      ? (current?.name || current?.id || '固定模型')
      : (globalDefault?.name || '默认模型')
  const disabled = !bot || state.chat.busy || state.bots.status === 'loading'

  async function change(next: string) {
    if (!bot || disabled || next === value) return
    try {
      const data = await createBotApi(api).update(bot.id, {
        provider_id: next === 'global' ? null : next,
      })
      if (data?.item?.id) await store.refreshBots(data.item)
      else await store.refreshBots()
      await client.invalidateQueries({ queryKey: ['agent', 'bots'] })
      toast.success(next === 'global' ? '模型已改为跟随全局' : '已切换固定模型')
    } catch {
      toast.error('切换模型失败，请重试。')
    }
  }

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          type="button"
          variant={compact ? 'ghost' : 'outline'}
          size="sm"
          className={compact
            ? 'max-w-[10rem] gap-1 rounded-full px-2 text-xs text-ink-2'
            : 'max-w-[220px] gap-1.5 text-xs'}
          aria-label="选择模型"
          disabled={disabled || !items.length}
          title={disabled ? '对话进行中，暂时不能切换模型' : label}
        >
          <CpuIcon data-icon="inline-start" />
          <span className="truncate">{compact ? compactLabel : label}</span>
          <ChevronDownIcon data-icon="inline-end" className="text-ink-3" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" side={compact ? 'top' : 'bottom'} className="w-64">
        <DropdownMenuLabel>当前 Bot 的模型</DropdownMenuLabel>
        <DropdownMenuSeparator />
        <DropdownMenuRadioGroup value={value} onValueChange={(next) => void change(next)}>
          <DropdownMenuRadioItem value="global" disabled={disabled}>
            <span className="min-w-0 flex-1">
              <span className="block">跟随全局</span>
              <span className="block truncate text-xs text-ink-3">{globalDefault?.model || '使用默认模型'}</span>
            </span>
          </DropdownMenuRadioItem>
          {items.map((provider) => (
            <DropdownMenuRadioItem key={provider.id} value={provider.id} disabled={disabled}>
              <span className="min-w-0 flex-1">
                <span className="block truncate">{provider.name || provider.id}</span>
                <span className="block truncate text-xs text-ink-3">{provider.model || '固定模型'}</span>
              </span>
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
        {!items.length ? (
          <p className="px-2 py-2 text-xs text-ink-3">还没有配置模型账号，请到 Bot 设置添加。</p>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
