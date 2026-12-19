/* 本地镜像：仓库:标签 / 12 位 ID / 大小 / 创建时间 / 使用中容器数 / 备注 / 可清理。
 *
 * B-03 就绪时，used_by/used_count/note/keep/cleanable 都来自 GET /images；
 * 备注行内编辑直接 PUT /images/{id}/note（note ≤ 200，带 keep 开关）。
 * 清理不在表里批量删：走顶部「清理…」→ docker_cleanup 预演 + 执行。 */

import { useState } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { useQueryClient } from '@tanstack/react-query'
import { LayersIcon, PackageIcon, Trash2Icon } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { ListPager } from '@/components/list-pager'
import { ResourceView } from '@/components/resource-view'
import { useServices } from '@/lib/services'
import { useClientPage } from '@/lib/pagination'
import {
  IMAGE_FILTERS,
  IMAGE_NOTE_MAX,
  countImages,
  errorText,
  imageCleanable,
  imageLabel,
  imageMatchesFilter,
  imageNoteError,
  imageNoteLength,
  imageRefOf,
  imageUsedCount,
  shortId,
  type ImageFilter,
  type ImageItem,
  type ItemsResponse,
} from '@/lib/containers'
import { SectionCard } from './sections'

const TABLE_SKELETON = (
  <div className="flex flex-col gap-2 p-4">
    {Array.from({ length: 5 }).map((_, index) => <Skeleton key={index} className="h-7 w-full" />)}
  </div>
)

/** B-03 未就绪的旧响应：没有任何一条带 note/keep/used_count。 */
function noteSupported(items: ImageItem[]): boolean {
  if (items.length === 0) return true
  return items.some(
    (item) => typeof item.note === 'string' || typeof item.keep === 'boolean' || typeof item.used_count === 'number',
  )
}

function CleanableBadge({ image }: { image: ImageItem }) {
  if (image.keep === true) return <Badge variant="neutral">保留</Badge>
  if (imageUsedCount(image) > 0) return <Badge variant="muted">使用中</Badge>
  if (imageCleanable(image)) return <Badge variant="ok">可清理</Badge>
  return <Badge variant="muted">不可清理</Badge>
}

interface EditState {
  id: string
  note: string
  keep: boolean
}

export function LocalImagesTab({
  query,
  onDelete,
  onCleanup,
}: {
  query: UseQueryResult<ItemsResponse<ImageItem>>
  onDelete: (image: ImageItem) => void
  onCleanup: () => void
}) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const [filter, setFilter] = useState<ImageFilter>('all')
  const [edit, setEdit] = useState<EditState | null>(null)
  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState<string | null>(null)

  const items = query.data && Array.isArray(query.data.items) ? query.data.items : []
  const shown = items.filter((image) => imageMatchesFilter(image, filter))
  const page = useClientPage(shown, filter)
  const supported = noteSupported(items)
  const refreshing = query.isFetching && Boolean(query.data)

  function startEdit(image: ImageItem) {
    if (!supported) return
    setEdit({ id: image.id || '', note: image.note || '', keep: image.keep === true })
    setSaveError(null)
  }

  async function saveEdit(image: ImageItem) {
    if (!edit || saving) return
    const invalid = imageNoteError(edit.note)
    if (invalid) {
      setSaveError(invalid)
      return
    }
    if (!image.id) {
      setSaveError('这一行没有完整镜像 ID，无法保存备注。')
      return
    }
    setSaving(true)
    setSaveError(null)
    try {
      await api.put('/images/' + encodeURIComponent(image.id) + '/note', {
        note: edit.note,
        keep: edit.keep,
      })
      setEdit(null)
      await queryClient.invalidateQueries({ queryKey: ['containers', 'images'], refetchType: 'all' })
    } catch (caught) {
      /* 保存失败就地显示，不关编辑框，条件不允许时用户可以直接重试。 */
      setSaveError(errorText(caught))
    } finally {
      setSaving(false)
    }
  }

  const columns: Array<DataColumn<ImageItem>> = [
    {
      key: 'repository',
      title: '仓库 / 标签',
      mono: true,
      truncate: 'mid',
      render: (image) => imageLabel(image),
      titleValue: (image) => imageRefOf(image),
    },
    {
      key: 'id',
      title: '镜像 ID',
      mono: true,
      truncate: 'short',
      render: (image) => shortId(image.id),
      titleValue: (image) => image.id || undefined,
    },
    {
      key: 'size',
      title: '大小',
      num: true,
      render: (image) => image.size_text || null,
    },
    {
      key: 'created',
      title: '创建时间',
      truncate: 'short',
      render: (image) => image.created_since || image.created_at || '—',
      titleValue: (image) => image.created_at || undefined,
    },
    {
      key: 'used',
      title: '使用中',
      num: true,
      render: (image) => {
        const count = imageUsedCount(image)
        const names = Array.isArray(image.used_by) ? image.used_by : []
        return (
          <span
            className="inline-flex items-center gap-1"
            title={names.length ? '容器：' + names.join('、') : '没有被容器引用'}
          >
            {count}
            <span className="text-xs text-ink-3">个</span>
          </span>
        )
      },
    },
    {
      key: 'note',
      title: '备注',
      render: (image) => {
        if (!supported) return <span className="text-xs text-ink-3">备注需后端支持</span>
        const editing = edit != null && image.id === edit.id
        if (editing) {
          const length = imageNoteLength(edit.note)
          return (
            <span className="flex min-w-[280px] flex-wrap items-center gap-1.5">
              <Input
                aria-label={'镜像备注：' + imageRefOf(image)}
                className="h-[28px] w-[190px] max-[959px]:h-[36px]"
                value={edit.note}
                disabled={saving}
                aria-invalid={length > IMAGE_NOTE_MAX}
                onChange={(event) => {
                  setEdit({ ...edit, note: event.target.value })
                  setSaveError(null)
                }}
              />
              <span className={length > IMAGE_NOTE_MAX ? 'num text-xs text-danger' : 'num text-xs text-ink-3'}>
                {length}/{IMAGE_NOTE_MAX}
              </span>
              <span className="flex items-center gap-1 text-xs">
                <Checkbox
                  aria-label="保留这个镜像"
                  checked={edit.keep}
                  disabled={saving}
                  onCheckedChange={(value) => setEdit({ ...edit, keep: value === true })}
                />
                保留
              </span>
              <Button
                size="sm"
                className="h-[28px] max-[959px]:h-[36px]"
                disabled={saving || length > IMAGE_NOTE_MAX}
                onClick={() => void saveEdit(image)}
              >
                {saving ? '保存中…' : '保存'}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                className="h-[28px] max-[959px]:h-[36px]"
                disabled={saving}
                onClick={() => { setEdit(null); setSaveError(null) }}
              >
                取消
              </Button>
              {saveError ? <span role="alert" className="w-full text-xs text-danger">{saveError}</span> : null}
            </span>
          )
        }
        return (
          <span className="flex min-w-0 items-center gap-1.5">
            {image.note ? (
              <span className="max-w-[28ch] truncate" title={image.note}>{image.note}</span>
            ) : (
              <span className="text-xs text-ink-3">—</span>
            )}
            {image.keep ? <Badge variant="neutral">保留</Badge> : null}
            <Button
              variant="ghost"
              size="sm"
              className="h-[28px] max-[959px]:h-[36px]"
              onClick={() => startEdit(image)}
            >
              {image.note ? '编辑' : '添加备注'}
            </Button>
          </span>
        )
      },
    },
    {
      key: 'cleanable',
      title: '可清理',
      render: (image) => <CleanableBadge image={image} />,
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-24',
      render: (image) => (
        <Button variant="ghost" size="sm" className="h-[28px] max-[959px]:h-[36px]" onClick={() => onDelete(image)}>
          <Trash2Icon data-icon="inline-start" />
          删除
        </Button>
      ),
    },
  ]

  const meta = filter === 'all'
    ? items.length + ' 个'
    : shown.length + ' / ' + items.length + ' 个'

  return (
    <SectionCard title="本地镜像" meta={meta} hint="备注保存在面板数据库；清理走 docker_cleanup">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2">
        <ToggleGroup
          type="single"
          value={filter}
          aria-label="镜像筛选"
          className="max-w-full overflow-x-auto [scrollbar-width:none]"
          onValueChange={(value) => setFilter((value || 'all') as ImageFilter)}
        >
          {IMAGE_FILTERS.map((item) => (
            <ToggleGroupItem
              key={item.id}
              value={item.id}
              className="h-[28px] shrink-0 max-[959px]:h-[36px]"
            >
              {item.label}
              <span className="num text-xs text-ink-3">{countImages(items, item.id)}</span>
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
        <div className="flex flex-wrap items-center gap-2">
          <Button variant="outline" size="sm" onClick={onCleanup}>
            <LayersIcon data-icon="inline-start" />
            清理…
          </Button>
        </div>
      </div>

      <ResourceView query={query} skeleton={TABLE_SKELETON}>
        {() => (items.length === 0 ? (
          <div className="p-4">
            <EmptyState title="没有镜像。" icon={PackageIcon} />
          </div>
        ) : shown.length === 0 ? (
          <div className="p-4">
            <EmptyState
              title="这个筛选下没有镜像。"
              body="换一个筛选，或先拉取/构建镜像。"
              icon={PackageIcon}
            />
          </div>
        ) : (
          <>
            <DataTable
              columns={columns}
              rows={page.pageItems}
              rowKey={(image) => (image.id || '') + '|' + imageRefOf(image)}
              empty="没有镜像。"
              caption="本地镜像列表"
              minWidth={920}
              refreshing={refreshing}
            />
            <ListPager
              page={page.page}
              pageCount={page.pageCount}
              total={page.total}
              onPageChange={page.setPage}
            />
          </>
        ))}
      </ResourceView>
    </SectionCard>
  )
}