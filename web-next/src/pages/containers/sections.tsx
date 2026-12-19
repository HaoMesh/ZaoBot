/* 容器页的五个分段。只负责表格/空态与动作按钮，数据查询由页面统一持有
 * （计数徽标要读同一份 query）。 */

import { useState } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import {
  HardDriveIcon,
  LayersIcon,
  LayoutGridIcon,
  ListIcon,
  NetworkIcon,
  PlusIcon,
  Trash2Icon,
} from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { ListCard } from '@/components/list-card'
import { ListPager } from '@/components/list-pager'
import { ResourceView } from '@/components/resource-view'
import { StatusLamp } from '@/components/status-lamp'
import {
  containerState,
  errorText,
  filterByName,
  filterByProject,
  NOTE_MAX,
  noteError,
  noteLength,
  portsText,
  resourceUsedBy,
  resourceUsedCount,
  sitesForContainer,
  type ContainerItem,
  type ItemsResponse,
  type NetworkItem,
  type SiteRef,
  type VolumeItem,
} from '@/lib/containers'
import { useClientPage } from '@/lib/pagination'
import { ContainerActions, type BusyState } from './container-actions'

const TABLE_SKELETON = (
  <div className="flex flex-col gap-2 p-4">
    {Array.from({ length: 5 }).map((_, index) => (
      <Skeleton key={index} className="h-7 w-full" />
    ))}
  </div>
)

export function SectionCard({
  title,
  meta,
  hint,
  actions,
  children,
}: {
  title: string
  meta?: string
  hint?: string
  actions?: React.ReactNode
  children: React.ReactNode
}) {
  /* 外观与旧实现一致；结构统一到 components/list-card。 */
  return (
    <ListCard title={title} meta={meta} hint={hint} actions={actions}>
      {children}
    </ListCard>
  )
}

function rowsOf<T>(query: UseQueryResult<ItemsResponse<T>>): T[] {
  const data = query.data
  return data && Array.isArray(data.items) ? data.items : []
}

/* ============================================================
 * 容器
 * ============================================================ */

function SiteBadge({ sites, name }: { sites: SiteRef[]; name: string }) {
  const linked = sitesForContainer(sites, name)
  if (!linked.length) return null
  return (
    <Badge
      variant="neutral"
      className="max-w-[18ch] shrink-0"
      title={linked.map((site) => site.domain).join('、')}
    >
      {linked[0].domain}
      {linked.length > 1 ? ' +' + (linked.length - 1) : ''}
    </Badge>
  )
}

const CONTAINERS_VIEW_KEY = 'zaobot.containers.view'
type ContainersView = 'list' | 'cards'

/** 视图偏好读取：存储不可用或值非法都回落列表。 */
function readContainersView(): ContainersView {
  try {
    return window.localStorage.getItem(CONTAINERS_VIEW_KEY) === 'cards' ? 'cards' : 'list'
  } catch {
    return 'list'
  }
}

function writeContainersView(value: ContainersView) {
  try {
    window.localStorage.setItem(CONTAINERS_VIEW_KEY, value)
  } catch {
    /* 存储被禁用时只影响本次会话，不影响切换。 */
  }
}

/** 单张容器卡；桌面卡片网格与 <960 卡片列表共用，内容/动作/aria 与旧窄屏卡片一致。 */
function ContainerCard({
  container,
  sites,
  busy,
  onVerb,
  onLogs,
  onDelete,
  onProxy,
}: {
  container: ContainerItem
  sites: SiteRef[]
  busy: BusyState | null
  onVerb: (container: ContainerItem, verb: string) => void
  onLogs: (container: ContainerItem) => void
  onDelete: (container: ContainerItem) => void
  onProxy: (container: ContainerItem) => void
}) {
  const info = containerState(container.state)
  const ports = portsText(container.ports)
  return (
    <div className="flex flex-col gap-2 rounded-lg border border-border bg-card p-3">
      <button
        type="button"
        className="flex min-w-0 flex-col gap-1.5 text-left"
        aria-label={'查看容器详情：' + container.name}
        onClick={() => onLogs(container)}
      >
        <span className="flex min-w-0 items-center justify-between gap-2">
          <span className="mono min-w-0 truncate font-medium" title={container.name}>
            {container.name}
          </span>
          <StatusLamp tone={info.lamp} label={info.label} />
        </span>
        <span className="flex min-w-0 items-baseline gap-1 text-xs">
          <span className="shrink-0 text-ink-3">镜像</span>
          <span className="mono min-w-0 truncate" title={container.image || undefined}>
            {container.image || '—'}
          </span>
        </span>
        <span className="flex min-w-0 items-baseline gap-1 text-xs">
          <span className="shrink-0 text-ink-3">端口</span>
          {ports ? (
            <span className="mono min-w-0 truncate" title={ports}>{ports}</span>
          ) : (
            <span className="text-ink-3">无发布端口</span>
          )}
        </span>
      </button>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="flex min-w-0 flex-wrap items-center gap-1.5">
          {container.compose_project ? (
            <Badge variant="neutral" className="mono max-w-[24ch] truncate" title={container.compose_project}>
              {container.compose_project}
            </Badge>
          ) : null}
          <SiteBadge sites={sites} name={container.name} />
        </span>
        <ContainerActions
          container={container}
          busy={busy}
          labelPrefix="卡片操作"
          onVerb={onVerb}
          onLogs={onLogs}
          onDelete={onDelete}
          onProxy={onProxy}
        />
      </div>
    </div>
  )
}

export function ContainersTab({
  query,
  project,
  name,
  busy,
  sites,
  onVerb,
  onLogs,
  onDelete,
  onProxy,
  onCleanup,
}: {
  query: UseQueryResult<ItemsResponse<ContainerItem>>
  project: string
  name: string
  busy: BusyState | null
  sites: SiteRef[]
  onVerb: (container: ContainerItem, verb: string) => void
  onLogs: (container: ContainerItem) => void
  onDelete: (container: ContainerItem) => void
  onProxy: (container: ContainerItem) => void
  onCleanup: () => void
}) {
  const [view, setView] = useState<ContainersView>(readContainersView)

  function changeView(next: string) {
    if (next !== 'list' && next !== 'cards') return
    setView(next)
    writeContainersView(next)
  }

  const items = rowsOf(query)
  const shown = filterByName(filterByProject(items, project), name)
  const refreshing = query.isFetching && Boolean(query.data)

  const columns: Array<DataColumn<ContainerItem>> = [
    {
      key: 'name',
      title: '名称',
      mono: true,
      truncate: false,
      /* 名称列是自定义渲染（名称 + 站点标签）；窄屏仍要把首列压在 40vw 内。 */
      className: 'max-[639px]:max-w-[40vw] max-[639px]:overflow-hidden',
      render: (container) => (
        <span className="flex min-w-0 items-center gap-1.5">
          <span className="min-w-0 truncate" title={container.name}>{container.name}</span>
          <SiteBadge sites={sites} name={container.name} />
        </span>
      ),
    },
    {
      key: 'image',
      title: '镜像',
      mono: true,
      flex: 30,
      truncate: true,
      render: (container) => container.image || null,
      titleValue: (container) => container.image || undefined,
    },
    {
      key: 'state',
      title: '状态',
      render: (container) => {
        const info = containerState(container.state)
        return <StatusLamp tone={info.lamp} label={info.label} />
      },
    },
    {
      key: 'ports',
      title: '端口',
      mono: true,
      flex: 45,
      truncate: true,
      render: (container) => portsText(container.ports) || null,
      titleValue: (container) => portsText(container.ports) || undefined,
    },
    {
      key: 'project',
      title: '项目',
      render: (container) => (container.compose_project ? (
        <Badge variant="neutral" className="mono max-w-[24ch] truncate" title={container.compose_project}>
          {container.compose_project}
        </Badge>
      ) : null),
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-24',
      render: (container) => (
        <ContainerActions
          container={container}
          busy={busy}
          onVerb={onVerb}
          onLogs={onLogs}
          onDelete={onDelete}
          onProxy={onProxy}
        />
      ),
    },
  ]

  const meta = project || name
    ? `${shown.length} 个（全部 ${items.length} 个）`
    : `${items.length} 个`
  const emptyText = project ? '这个 Compose 项目没有运行中的容器。' : '没有容器。'

  return (
    <SectionCard
      title={project ? '容器 · ' + project : '容器'}
      meta={meta}
      hint="自动刷新 · 每 5 秒"
      actions={
        <>
          <ToggleGroup
            type="single"
            value={view}
            aria-label="容器列表视图"
            onValueChange={changeView}
          >
            <ToggleGroupItem
              value="list"
              aria-label="列表视图"
              className="h-[28px] max-[959px]:h-[36px]"
            >
              <ListIcon className="size-4" />
            </ToggleGroupItem>
            <ToggleGroupItem
              value="cards"
              aria-label="卡片视图"
              className="h-[28px] max-[959px]:h-[36px]"
            >
              <LayoutGridIcon className="size-4" />
            </ToggleGroupItem>
          </ToggleGroup>
          <Button variant="outline" size="sm" onClick={onCleanup}>
            <LayersIcon data-icon="inline-start" />
            清理…
          </Button>
        </>
      }
    >
      <ResourceView query={query} skeleton={TABLE_SKELETON}>
        {() => (items.length === 0 && !project && !name ? (
          <div className="p-4">
            <EmptyState
              title="没有容器。"
              body="这台机器上还没有容器，或者都已经清理掉了。"
              icon={HardDriveIcon}
            />
          </div>
        ) : shown.length === 0 ? (
          <div className="p-4">
            <EmptyState
              title={name ? '没有名称匹配的容器。' : emptyText}
              body={
                name
                  ? '换一个名称，或点上方「显示全部」。'
                  : project
                    ? '可以回到容器列表查看全部容器。'
                    : '当前筛选下没有可显示的容器。'
              }
              icon={HardDriveIcon}
            />
          </div>
        ) : (
          <>
            {view === 'cards' ? (
              <div className="grid gap-3 p-3 max-[959px]:hidden sm:grid-cols-2 xl:grid-cols-3" aria-label="容器卡片">
                {shown.map((container) => (
                  <ContainerCard
                    key={container.name + '|' + (container.image || '')}
                    container={container}
                    sites={sites}
                    busy={busy}
                    onVerb={onVerb}
                    onLogs={onLogs}
                    onDelete={onDelete}
                    onProxy={onProxy}
                  />
                ))}
              </div>
            ) : (
              <DataTable
                className="max-[959px]:hidden"
                columns={columns}
                rows={shown}
                rowKey={(container) => container.name + '|' + (container.image || '')}
                onRowClick={onLogs}
                caption="容器列表"
                refreshing={refreshing}
              />
            )}

            {/* <960：宝塔式卡片列表，不横向挤压表格。 */}
            <div className="hidden max-[959px]:flex flex-col gap-2 p-3" aria-label="容器列表">
              {shown.map((container) => (
                <ContainerCard
                  key={container.name + '|' + (container.image || '')}
                  container={container}
                  sites={sites}
                  busy={busy}
                  onVerb={onVerb}
                  onLogs={onLogs}
                  onDelete={onDelete}
                  onProxy={onProxy}
                />
              ))}
            </div>
          </>
        ))}
      </ResourceView>
    </SectionCard>
  )
}

/* ============================================================
 * 网络 / 数据卷共用：使用中 / 行内备注
 * ============================================================ */

/** 旧接口（无 used_by/used_count/note）不提供备注编辑，避免 PUT 必失败。 */
function resourceNoteSupported(
  items: Array<{ note?: string; used_by?: string[]; used_count?: number }>,
): boolean {
  if (items.length === 0) return true
  return items.some(
    (item) =>
      typeof item.note === 'string' ||
      typeof item.used_count === 'number' ||
      Array.isArray(item.used_by),
  )
}

/** 使用中：首个容器名 + 「+N」，完整名单放 title；没有使用方显示 —。 */
function UsedByCell({ item }: { item: { used_by?: string[]; used_count?: number } }) {
  const names = resourceUsedBy(item)
  const count = resourceUsedCount(item)
  if (count === 0 && names.length === 0) return <span className="text-ink-3">—</span>
  const first = names[0]
  const extra = Math.max(0, count - (first ? 1 : 0))
  const usageTitle = names.length ? '容器：' + names.join('、') : '被 ' + count + ' 个容器使用'
  return (
    <span className="inline-flex min-w-0 items-center gap-1" title={usageTitle}>
      <Badge variant="neutral" className="mono max-w-[16ch] truncate">
        {first ?? count + ' 个'}
      </Badge>
      {extra > 0 ? <span className="text-xs text-ink-3">+{extra}</span> : null}
    </span>
  )
}

/**
 * 备注单元格：默认显示文本 +「添加备注/编辑」，点开后行内编辑。
 * Enter 或「保存」提交，Esc 或「取消」退出；超过 200 字符禁用保存。
 */
function NoteCell({
  note,
  label,
  onSave,
}: {
  note?: string
  label: string
  onSave: (note: string) => Promise<void>
}) {
  const [editing, setEditing] = useState(false)
  const [draft, setDraft] = useState('')
  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState<string | null>(null)

  function startEdit() {
    setEditing(true)
    setDraft(note || '')
    setSaveError(null)
  }

  function cancelEdit() {
    if (saving) return
    setEditing(false)
    setSaveError(null)
  }

  async function save() {
    if (saving) return
    const invalid = noteError(draft)
    if (invalid) {
      setSaveError(invalid)
      return
    }
    setSaving(true)
    setSaveError(null)
    try {
      await onSave(draft)
      setEditing(false)
    } catch (caught) {
      /* 保存失败不关编辑框，条件允许时可以直接重试。 */
      setSaveError(errorText(caught))
    } finally {
      setSaving(false)
    }
  }

  if (editing) {
    const length = noteLength(draft)
    return (
      <span className="flex min-w-[240px] flex-wrap items-center gap-1.5">
        <Input
          aria-label={label}
          className="h-[28px] w-[170px] max-[959px]:h-[36px]"
          value={draft}
          disabled={saving}
          aria-invalid={length > NOTE_MAX}
          onChange={(event) => {
            setDraft(event.target.value)
            setSaveError(null)
          }}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {
              event.preventDefault()
              void save()
            } else if (event.key === 'Escape') {
              event.preventDefault()
              cancelEdit()
            }
          }}
        />
        <span className={length > NOTE_MAX ? 'num text-xs text-danger' : 'num text-xs text-ink-3'}>
          {length}/{NOTE_MAX}
        </span>
        <Button
          size="sm"
          className="h-[28px] max-[959px]:h-[36px]"
          disabled={saving || length > NOTE_MAX}
          onClick={() => void save()}
        >
          {saving ? '保存中…' : '保存'}
        </Button>
        <Button
          variant="ghost"
          size="sm"
          className="h-[28px] max-[959px]:h-[36px]"
          disabled={saving}
          onClick={cancelEdit}
        >
          取消
        </Button>
        {saveError ? <span role="alert" className="w-full text-xs text-danger">{saveError}</span> : null}
      </span>
    )
  }

  return (
    <span className="flex min-w-0 items-center gap-1.5">
      {note ? (
        <span className="max-w-[24ch] truncate" title={note}>{note}</span>
      ) : (
        <span className="text-ink-3">—</span>
      )}
      <Button
        variant="ghost"
        size="sm"
        className="h-[28px] max-[959px]:h-[36px]"
        onClick={startEdit}
      >
        {note ? '编辑' : '添加备注'}
      </Button>
    </span>
  )
}

/* ============================================================
 * 卷
 * ============================================================ */

export function VolumesTab({
  query,
  onDelete,
  onCleanup,
  onAdd,
  onSaveNote,
}: {
  query: UseQueryResult<ItemsResponse<VolumeItem>>
  onDelete: (volume: VolumeItem) => void
  onCleanup: () => void
  onAdd: () => void
  onSaveNote: (volume: VolumeItem, note: string) => Promise<void>
}) {
  const items = rowsOf(query)
  const paged = useClientPage(items, '')
  const notesSupported = resourceNoteSupported(items)
  const columns: Array<DataColumn<VolumeItem>> = [
    { key: 'name', title: '名称', mono: true, truncate: 'id', titleValue: (volume) => volume.name },
    { key: 'driver', title: '驱动', render: (volume) => volume.driver || null },
    {
      key: 'mountpoint',
      title: '挂载点',
      mono: true,
      flex: 45,
      truncate: true,
      render: (volume) => volume.mountpoint || null,
      titleValue: (volume) => volume.mountpoint || undefined,
    },
    {
      key: 'used',
      title: '使用中',
      render: (volume) => <UsedByCell item={volume} />,
    },
    {
      key: 'note',
      title: '备注',
      render: (volume) => (notesSupported ? (
        <NoteCell
          note={volume.note}
          label={'数据卷备注：' + volume.name}
          onSave={(note) => onSaveNote(volume, note)}
        />
      ) : (
        <span className="text-xs text-ink-3">备注需后端支持</span>
      )),
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-24',
      render: (volume) => (
        <Button variant="ghost" size="sm" className="h-[28px] max-[959px]:h-[36px]" onClick={() => onDelete(volume)}>
          <Trash2Icon data-icon="inline-start" />
          删除
        </Button>
      ),
    },
  ]

  return (
    <SectionCard
      title="数据卷"
      meta={items.length + ' 个'}
      actions={
        <>
          <Button variant="outline" size="sm" onClick={onAdd}>
            <PlusIcon data-icon="inline-start" />
            添加数据卷
          </Button>
          <Button variant="outline" size="sm" onClick={onCleanup}>
            <LayersIcon data-icon="inline-start" />
            清理未使用卷
          </Button>
        </>
      }
    >
      <ResourceView query={query} skeleton={TABLE_SKELETON}>
        {() => (items.length === 0 ? (
          <div className="p-4">
            <EmptyState
              title="没有数据卷。"
              body="可以添加一个数据卷、逐条删除，或点上方「清理未使用卷」清理未被任何容器使用的卷。"
              icon={HardDriveIcon}
            />
          </div>
        ) : (
          <>
            <DataTable
              columns={columns}
              rows={paged.pageItems}
              rowKey={(volume) => volume.name}
              empty="没有数据卷。"
              caption="数据卷列表"
              minWidth={920}
            />
            <ListPager
              page={paged.page}
              pageCount={paged.pageCount}
              total={paged.total}
              onPageChange={paged.setPage}
            />
          </>
        ))}
      </ResourceView>
    </SectionCard>
  )
}

/* ============================================================
 * 网络
 * ============================================================ */

export function NetworksTab({
  query,
  onDelete,
  onCleanup,
  onAdd,
  onSaveNote,
}: {
  query: UseQueryResult<ItemsResponse<NetworkItem>>
  onDelete: (network: NetworkItem) => void
  onCleanup: () => void
  onAdd: () => void
  onSaveNote: (network: NetworkItem, note: string) => Promise<void>
}) {
  const items = rowsOf(query)
  const notesSupported = resourceNoteSupported(items)
  const columns: Array<DataColumn<NetworkItem>> = [
    { key: 'name', title: '名称', mono: true, truncate: 'id', titleValue: (network) => network.name },
    { key: 'driver', title: '驱动', render: (network) => network.driver || null },
    { key: 'scope', title: '范围', render: (network) => network.scope || '—' },
    {
      key: 'used',
      title: '使用中',
      render: (network) => <UsedByCell item={network} />,
    },
    {
      key: 'note',
      title: '备注',
      render: (network) => (notesSupported ? (
        <NoteCell
          note={network.note}
          label={'网络备注：' + network.name}
          onSave={(note) => onSaveNote(network, note)}
        />
      ) : (
        <span className="text-xs text-ink-3">备注需后端支持</span>
      )),
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-24',
      render: (network) => (
        <Button variant="ghost" size="sm" className="h-[28px] max-[959px]:h-[36px]" onClick={() => onDelete(network)}>
          <Trash2Icon data-icon="inline-start" />
          删除
        </Button>
      ),
    },
  ]

  return (
    <SectionCard
      title="网络"
      meta={items.length + ' 个'}
      actions={
        <>
          <Button variant="outline" size="sm" onClick={onAdd}>
            <PlusIcon data-icon="inline-start" />
            添加网络
          </Button>
          <Button variant="outline" size="sm" onClick={onCleanup}>
            <LayersIcon data-icon="inline-start" />
            清理未使用网络
          </Button>
        </>
      }
    >
      <ResourceView query={query} skeleton={TABLE_SKELETON}>
        {() => (items.length === 0 ? (
          <div className="p-4">
            <EmptyState
              title="没有网络。"
              body="可以添加一个自定义网络，或点上方「清理未使用网络」清理未被容器使用的网络。"
              icon={NetworkIcon}
            />
          </div>
        ) : (
          <DataTable
            columns={columns}
            rows={items}
            rowKey={(network) => (network.id || '') + '|' + network.name}
            empty="没有网络。"
            caption="网络列表"
            minWidth={820}
          />
        ))}
      </ResourceView>
    </SectionCard>
  )
}
