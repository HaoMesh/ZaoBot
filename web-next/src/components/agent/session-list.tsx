/* 会话列表：整页左栏与窄屏抽屉共用。分组/标题/相对时间照 v1。
 * 刷新时保留旧列表（不清空再重画）；加载失败就地显示错误与重试。 */

import { useState } from 'react'
import { Loader2Icon, PlusIcon, RefreshCwIcon, SearchIcon, Trash2Icon, XIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from '@/components/ui/input-group'
import { Item, ItemActions, ItemContent } from '@/components/ui/item'
import { Skeleton } from '@/components/ui/skeleton'
import { EmptyState } from '@/components/empty-state'
import { relTime } from '@/lib/sites'
import { cn } from '@/lib/utils'
import {
  groupSessions,
  sessionTitle,
  type AgentSession,
  type AgentSessions,
} from '@/lib/agent/store'

export interface SessionListProps {
  sessions: AgentSessions
  activeId: string | null
  onSelect: (id: string) => void
  onDelete: (item: AgentSession) => void
  onRefresh: () => void
  onCreate?: () => void
  createDisabled?: boolean
  createTitle?: string
  idPrefix?: string
  className?: string
}

export function SessionList({
  sessions,
  activeId,
  onSelect,
  onDelete,
  onRefresh,
  onCreate,
  createDisabled = false,
  createTitle,
  idPrefix = 'agent',
  className,
}: SessionListProps) {
  const [query, setQuery] = useState('')
  const items = Array.isArray(sessions.items) ? sessions.items : []
  const needle = query.trim().toLowerCase()
  const searching = needle.length > 0
  const visibleItems = searching
    ? items.filter((item) => sessionTitle(item).toLowerCase().includes(needle))
    : items
  const groups = groupSessions(visibleItems)
  const loading = sessions.status === 'loading'
  const error = sessions.error
  const noMatches = searching && !loading && !error && items.length > 0 && visibleItems.length === 0

  function clearSearch() {
    setQuery('')
  }

  return (
    <div className={cn('agent-sessions__panel flex h-full min-h-0 flex-col', className)}>
      <header className="agent-sessions__head flex items-center justify-between border-b border-border px-3 py-2">
        <span className="agent-sessions__title text-sm font-semibold">会话</span>
        <div className="flex items-center gap-0.5">
          {onCreate ? (
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              aria-label="新建对话"
              title={createTitle || '新建对话'}
              className="agent-sessions__create"
              disabled={createDisabled}
              onClick={onCreate}
            >
              <PlusIcon />
            </Button>
          ) : null}
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label="刷新会话列表"
            className="agent-sessions__refresh"
            onClick={onRefresh}
          >
            {loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
          </Button>
        </div>
      </header>

      <div className="agent-sessions__search border-b border-border px-2 py-2">
        <InputGroup className="h-8">
          <InputGroupAddon align="inline-start" className="pl-2">
            <SearchIcon aria-hidden="true" className="size-3.5" />
          </InputGroupAddon>
          <InputGroupInput
            type="text"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Escape' && query) {
                event.preventDefault()
                event.stopPropagation()
                clearSearch()
              }
            }}
            placeholder="搜索会话"
            aria-label="搜索会话"
            className="h-8 text-sm"
          />
          {query ? (
            <InputGroupAddon align="inline-end" className="pr-1">
              <InputGroupButton
                size="icon-xs"
                aria-label="清除搜索"
                title="清除搜索"
                className="agent-sessions__search-clear"
                onClick={clearSearch}
              >
                <XIcon />
              </InputGroupButton>
            </InputGroupAddon>
          ) : null}
        </InputGroup>
      </div>

      <div className="agent-sessions__body flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-2">
        {error ? (
          <Alert variant="warning" className="agent-sessions__error">
            <AlertTitle>会话列表加载失败</AlertTitle>
            <AlertDescription>{error}</AlertDescription>
            <AlertAction>
              <Button type="button" size="sm" variant="outline" onClick={onRefresh}>
                <RefreshCwIcon data-icon="inline-start" />
                重试
              </Button>
            </AlertAction>
          </Alert>
        ) : null}

        {loading && items.length === 0 ? (
          <div className="flex flex-col gap-2 p-1" aria-label="正在加载会话">
            <Skeleton className="h-8 w-full" />
            <Skeleton className="h-8 w-full" />
            <Skeleton className="h-8 w-3/4" />
          </div>
        ) : null}

        {!loading && !error && items.length === 0 ? (
          <EmptyState
            title="还没有会话"
            body="在右侧提问之后，会话会留在这里。"
            className="agent-sessions__empty"
          />
        ) : null}

        {noMatches ? (
          <div
            role="status"
            className="agent-sessions__no-match flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-dashed border-border px-2 py-2 text-sm text-ink-3"
          >
            <span>没有匹配的会话</span>
            <Button type="button" variant="outline" size="sm" onClick={clearSearch}>
              清除搜索
            </Button>
          </div>
        ) : null}

        {groups.map((group) => (
          <section className="agent-sessions__group flex flex-col gap-1" key={idPrefix + '-' + group.id}>
            <h3 className="agent-sessions__group-title px-2 pt-1 text-xs font-medium text-ink-3">{group.label}</h3>
            <ul className="agent-sessions__list flex flex-col gap-0.5">
              {group.items.map((item) => {
                const active = item.id === activeId
                return (
                  <li
                    key={item.id}
                    className={cn('agent-session group min-w-0 rounded-md', active && 'is-active')}
                    data-session-id={item.id}
                  >
                    <Item
                      variant={active ? 'muted' : 'default'}
                      size="sm"
                      className={cn(
                        'items-center gap-1 rounded-md px-1 py-0.5',
                        active ? 'bg-accent text-accent-foreground' : 'hover:bg-muted',
                      )}
                    >
                      <ItemContent className="min-w-0 gap-0">
                        <button
                          type="button"
                          className="agent-session__main flex min-w-0 w-full flex-col items-start gap-0.5 px-2 py-1.5 text-left"
                          data-session-id={item.id}
                          aria-current={active ? 'true' : undefined}
                          onClick={() => onSelect(item.id)}
                        >
                          <span className="agent-session__title w-full truncate text-sm">{sessionTitle(item)}</span>
                          <span className="agent-session__meta flex items-center gap-2 text-xs text-ink-3">
                            <span className="num">{Number(item.message_count) || 0} 条</span>
                            <time dateTime={item.updated_at ? new Date(Number(item.updated_at) * 1000).toISOString() : undefined}>
                              {item.updated_at ? relTime(Number(item.updated_at)) : ''}
                            </time>
                          </span>
                        </button>
                      </ItemContent>
                      <ItemActions className="shrink-0">
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon-sm"
                          className="agent-session__delete mr-1 shrink-0 opacity-100 min-[960px]:opacity-0 min-[960px]:group-hover:opacity-100 focus-visible:opacity-100"
                          aria-label={'删除会话 ' + sessionTitle(item)}
                          onClick={() => onDelete(item)}
                        >
                          <Trash2Icon />
                        </Button>
                      </ItemActions>
                    </Item>
                  </li>
                )
              })}
            </ul>
          </section>
        ))}
      </div>
    </div>
  )
}