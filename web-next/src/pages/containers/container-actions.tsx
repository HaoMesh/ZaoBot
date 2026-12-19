/* 一行容器（列表与抽屉共用）的动作菜单。
 *
 * 菜单项按状态启用：运行中才有停止/暂停，已停止才有启动，重启总是有。
 * 动作进行中时对应项显示「执行中…」并禁用；同一时间只跑一个容器动作，
 * 其余项给原因。Strict CSP：DropdownMenu 必须 modal={false}（见设计系统 §12.7）。 */

import { MoreHorizontalIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { containerVerbs, proxyEligible, proxyOffReason } from '@/lib/containers'
import type { ContainerItem } from '@/lib/containers'

export interface BusyState {
  key: string
  name?: string
  verb?: string
}

export interface ContainerActionsProps {
  container: ContainerItem
  busy: BusyState | null
  onVerb: (container: ContainerItem, verb: string) => void
  onLogs?: (container: ContainerItem) => void
  onDelete: (container: ContainerItem) => void
  /** F-12：接入网站（反向代理）。运行中且有发布端口时可用。 */
  onProxy?: (container: ContainerItem) => void
  includeLogs?: boolean
  labelPrefix?: string
}

export function ContainerActions({
  container,
  busy,
  onVerb,
  onLogs,
  onDelete,
  onProxy,
  includeLogs = true,
  labelPrefix = '操作',
}: ContainerActionsProps) {
  const flags = containerVerbs(container.state)
  const mine = Boolean(busy && busy.name === container.name)
  const another = Boolean(busy && !mine)
  const globalReason = another ? '另一个操作正在进行。' : mine ? '这个容器正在执行动作。' : undefined
  const labelFor = (verb: string, fallback: string) => (mine && busy?.verb === verb ? '执行中…' : fallback)
  const reasonFor = (enabled: boolean, offReason: string) => (enabled ? globalReason : offReason)
  const proxyOk = proxyEligible(container)
  const proxyReason = globalReason || proxyOffReason(container)

  const pauseItem = container.state === 'paused'
    ? {
        label: labelFor('unpause', '恢复'),
        disabled: !flags.unpause || Boolean(globalReason),
        reason: reasonFor(flags.unpause, '只有已暂停的容器可以恢复'),
        verb: 'unpause',
      }
    : {
        label: labelFor('pause', '暂停'),
        disabled: !flags.pause || Boolean(globalReason),
        reason: reasonFor(flags.pause, '只有运行中的容器可以暂停'),
        verb: 'pause',
      }

  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          size="icon-sm"
          className="size-[28px] max-[959px]:size-[36px]"
          aria-label={labelPrefix + '：' + container.name}
        >
          <MoreHorizontalIcon />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-56">
        <DropdownMenuGroup>
          <DropdownMenuItem
            disabled={!flags.start || Boolean(globalReason)}
            title={reasonFor(flags.start, '只有已停止的容器可以启动')}
            onSelect={() => onVerb(container, 'start')}
          >
            {labelFor('start', '启动')}
          </DropdownMenuItem>
          <DropdownMenuItem
            disabled={!flags.stop || Boolean(globalReason)}
            title={reasonFor(flags.stop, '只有运行中的容器可以停止')}
            onSelect={() => onVerb(container, 'stop')}
          >
            {labelFor('stop', '停止')}
          </DropdownMenuItem>
          <DropdownMenuItem
            disabled={Boolean(globalReason)}
            title={globalReason}
            onSelect={() => onVerb(container, 'restart')}
          >
            {labelFor('restart', '重启')}
          </DropdownMenuItem>
          <DropdownMenuItem
            disabled={pauseItem.disabled}
            title={pauseItem.reason}
            onSelect={() => onVerb(container, pauseItem.verb)}
          >
            {pauseItem.label}
          </DropdownMenuItem>
          {includeLogs ? (
            <DropdownMenuItem onSelect={() => onLogs?.(container)}>查看日志</DropdownMenuItem>
          ) : null}
          {onProxy ? (
            <DropdownMenuItem
              disabled={!proxyOk || Boolean(busy)}
              title={proxyReason || undefined}
              onSelect={() => onProxy(container)}
            >
              接入网站（反向代理）
            </DropdownMenuItem>
          ) : null}
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem
          variant="destructive"
          disabled={Boolean(busy)}
          title={globalReason}
          onSelect={() => onDelete(container)}
        >
          {mine && busy?.verb === 'delete' ? '执行中…' : '删除'}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

export interface ComposeActionsProps {
  project: { name: string; container_count?: number }
  operable: boolean
  busy: BusyState | null
  onStart: () => void
  onPull: () => void
  onStop: () => void
  onView: () => void
}

export function ComposeActions({ project, operable, busy, onStart, onPull, onStop, onView }: ComposeActionsProps) {
  if (!operable) {
    return (
      <Button variant="outline" size="sm" className="h-[28px] max-[959px]:h-[36px]" onClick={onView}>
        查看容器
      </Button>
    )
  }

  const mine = Boolean(busy && busy.name === project.name)
  const another = Boolean(busy && !mine)
  const reason = another ? '另一个操作正在进行。' : mine ? '这个项目正在执行动作。' : undefined
  const stopped = Number(project.container_count) === 0
  const stopReason = stopped ? '项目已经停止' : reason
  const labelFor = (action: string, fallback: string) => (mine && busy?.verb === action ? '执行中…' : fallback)

  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          size="icon-sm"
          className="size-[28px] max-[959px]:size-[36px]"
          aria-label={'Compose 操作：' + project.name}
        >
          <MoreHorizontalIcon />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-40">
        <DropdownMenuGroup>
          <DropdownMenuItem disabled={Boolean(busy)} title={reason} onSelect={onStart}>
            {labelFor('start', '启动')}
          </DropdownMenuItem>
          <DropdownMenuItem disabled={Boolean(busy)} title={reason} onSelect={onPull}>
            {labelFor('pull', '拉取')}
          </DropdownMenuItem>
          <DropdownMenuItem disabled={Boolean(busy) || stopped} title={stopReason} onSelect={onStop}>
            {labelFor('stop', '停止')}
          </DropdownMenuItem>
        </DropdownMenuGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}