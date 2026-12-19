/* 容器详情抽屉：详情 / 挂载 / Stats（2 秒）/ 日志（首次滚到底、上翻后不抢位置）。
 * 抽屉关闭时 hooks 的 name 传 null，查询停用；Stats 组件随抽屉卸载/停用即停轮询。 */

import { useEffect, useRef } from 'react'
import { DownloadIcon, RefreshCwIcon, TerminalIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { ResourceView } from '@/components/resource-view'
import { SheetDrawer } from '@/components/sheet-drawer'
import { StatusLamp } from '@/components/status-lamp'
import {
  LOG_TAIL,
  containerState,
  itemOf,
  logLineCount,
  mountReadLabel,
  scrollLogOnce,
  shortId,
  statsItems,
  useContainerDetail,
  useContainerLogs,
  useContainerStats,
  type ContainerDetail,
  type ContainerItem,
} from '@/lib/containers'
import { ContainerActions, type BusyState } from './container-actions'
import { DrawerSection, downloadText } from './shared'
import { KeyValue } from '@/components/key-value'

function DetailFields({ item }: { item: ContainerDetail }) {
  const items = [
    { k: 'ID', v: shortId(item.id), mono: true },
    { k: '镜像', v: item.image || null, mono: true },
    { k: '命令', v: (Array.isArray(item.command) ? item.command.join(' ') : '') || null, mono: true },
    { k: '重启次数', v: String(item.restart_count == null ? 0 : item.restart_count) },
  ]
  if (item.state !== 'running' && item.exit_code != null) {
    items.push({ k: '退出码', v: String(item.exit_code) })
  }
  if (item.health) items.push({ k: '健康', v: item.health })
  items.push({ k: '启动时间', v: item.started_at || null, mono: true })
  items.push({
    k: '环境变量',
    v: (item.env_count == null ? 0 : item.env_count) + ' 项（值不展示）',
  })
  return <KeyValue items={items} />
}

function Mounts({ mounts }: { mounts?: ContainerDetail['mounts'] }) {
  const list = Array.isArray(mounts) ? mounts : []
  if (list.length === 0) return <p className="text-sm text-ink-3">无挂载</p>
  return (
    <ul className="flex flex-col gap-1.5">
      {list.map((mount, index) => (
        <li key={index} className="flex min-w-0 items-center gap-2 text-sm">
          <span className="mono min-w-0 flex-1 truncate" title={mount.source}>{mount.source}</span>
          <span className="shrink-0 text-ink-3" aria-hidden="true">→</span>
          <span className="mono min-w-0 flex-1 truncate" title={mount.destination}>{mount.destination}</span>
          <Badge variant={mount.read_only ? 'muted' : 'neutral'}>{mountReadLabel(mount)}</Badge>
        </li>
      ))}
    </ul>
  )
}

function StatsBlock({ name }: { name: string }) {
  const query = useContainerStats(name)
  const stats = itemOf(query.data)
  return (
    <DrawerSection title="资源占用" meta="每 2 秒刷新">
      <ResourceView query={query} skeleton={<Skeleton className="h-24 w-full" />}>
        {() => (stats ? (
          <div className="grid grid-cols-2 gap-x-4 gap-y-1.5 text-sm">
            {statsItems(stats).map((item) => (
              <div key={item.k} className="flex min-w-0 items-baseline justify-between gap-2">
                <span className="shrink-0 text-ink-3">{item.k}</span>
                <span className="num min-w-0 truncate text-right" title={item.v}>{item.v}</span>
              </div>
            ))}
          </div>
        ) : (
          <p className="text-sm text-ink-3">没有读到统计数据。容器可能刚刚停止。</p>
        ))}
      </ResourceView>
    </DrawerSection>
  )
}

function LogsBlock({ name }: { name: string }) {
  const query = useContainerLogs(name)
  const ref = useRef<HTMLPreElement>(null)
  const scrolled = useRef(false)
  const text = query.data?.text ?? ''
  const count = logLineCount(text)

  /* 每次拿到新日志都试一次；滚过一次之后就不再抢滚动位置。 */
  useEffect(() => {
    scrollLogOnce(ref.current, scrolled)
  })

  return (
    <DrawerSection
      title="日志"
      meta={'最近 ' + LOG_TAIL + ' 行 · ' + count + ' 行'}
      actions={
        <>
          <Button
            variant="outline"
            size="sm"
            className="h-[28px] max-[959px]:h-[40px]"
            disabled={!text}
            onClick={() => downloadText(name + '.log', text)}
          >
            <DownloadIcon data-icon="inline-start" />
            下载
          </Button>
          <Button
            variant="outline"
            size="sm"
            className="h-[28px] max-[959px]:h-[40px]"
            onClick={() => void query.refetch()}
            disabled={query.isFetching}
          >
            <RefreshCwIcon data-icon="inline-start" className={query.isFetching ? 'animate-spin' : undefined} />
            刷新
          </Button>
        </>
      }
    >
      <ResourceView query={query} skeleton={<Skeleton className="h-32 w-full" />}>
        {() => (text ? (
          <pre
            ref={ref}
            tabIndex={0}
            aria-label="容器日志"
            className="max-h-[320px] overflow-auto rounded-md border bg-muted p-3 font-mono text-xs whitespace-pre-wrap"
          >
            {text}
          </pre>
        ) : (
          <p className="text-sm text-ink-3">{'最近 ' + LOG_TAIL + ' 行里没有输出。'}</p>
        ))}
      </ResourceView>
    </DrawerSection>
  )
}

export interface ContainerDrawerProps {
  open: boolean
  name: string | null
  container: ContainerItem | null
  busy: BusyState | null
  onOpenChange: (open: boolean) => void
  onVerb: (container: ContainerItem, verb: string) => void
  onDelete: (container: ContainerItem) => void
  onProxy?: (container: ContainerItem) => void
  /** 打开容器终端；只有运行中的容器可用。 */
  onTerminal?: (container: ContainerItem) => void
}

export function ContainerDrawer({
  open,
  name,
  container,
  busy,
  onOpenChange,
  onVerb,
  onDelete,
  onProxy,
  onTerminal,
}: ContainerDrawerProps) {
  const detailQuery = useContainerDetail(open ? name : null)
  const detail = itemOf(detailQuery.data)
  const shown: ContainerItem = (detail as ContainerItem | null) || container || { name: name || '' }
  const info = containerState(shown.state)

  return (
    <SheetDrawer
      open={open}
      onOpenChange={onOpenChange}
      title={
        <span className="flex min-w-0 items-center gap-2">
          <span className="mono min-w-0 truncate" title={name || undefined}>{name}</span>
          <StatusLamp tone={info.lamp} label={info.label} />
        </span>
      }
      description={'容器 ' + (name || '') + ' 的详情'}
      actions={
        <div className="flex min-w-0 flex-wrap items-center justify-end gap-1">
          <Button
            variant="outline"
            size="sm"
            className="h-[28px] shrink-0 max-[959px]:h-[40px]"
            disabled={shown.state !== 'running'}
            title={shown.state === 'running' ? undefined : '容器未运行'}
            onClick={() => onTerminal?.(shown)}
          >
            <TerminalIcon data-icon="inline-start" />
            终端
          </Button>
          <ContainerActions
            container={shown}
            busy={busy}
            includeLogs={false}
            labelPrefix="容器操作"
            onVerb={onVerb}
            onDelete={onDelete}
            onProxy={onProxy}
          />
        </div>
      }
    >
      <DrawerSection title="详情">
        <ResourceView query={detailQuery} skeleton={<Skeleton className="h-32 w-full" />}>
          {() => (detail ? <DetailFields item={detail} /> : <p className="text-sm text-ink-3">没有读到容器详情。</p>)}
        </ResourceView>
      </DrawerSection>

      <DrawerSection
        title="挂载"
        meta={Array.isArray(detail?.mounts) && detail?.mounts.length ? detail.mounts.length + ' 个' : undefined}
      >
        {detail ? <Mounts mounts={detail.mounts} /> : <p className="text-sm text-ink-3">—</p>}
      </DrawerSection>

      {open && name ? <StatsBlock name={name} /> : null}
      {open && name ? <LogsBlock name={name} /> : null}
    </SheetDrawer>
  )
}