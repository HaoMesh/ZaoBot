/* 文件页目录标签页（资源管理器式，第二批）。
 *
 * 每个标签的路径与前进/后退栈由页面（index.tsx）持有；这里只渲染标签条，
 * 把选择、关闭、新建事件交回页面。375px 下标签条横向滚动，新建按钮固定在
 * 右侧；标签标题是目录 basename，`title` 给完整路径。
 *
 * 关闭按钮是真按钮（Tab 可达、aria-label 含完整路径）；中键在标签上按下也
 * 关闭。不注入 <style>，仍只用 Tailwind 类。 */

import { FolderIcon, PlusIcon, XIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { basename } from '@/lib/files'

/** 页面传给标签条的只读视图：id 稳定，path 是标签当前目录。 */
export interface DirectoryTabView {
  id: number
  path: string
}

export interface DirectoryTabsProps {
  tabs: DirectoryTabView[]
  activeId: number
  onSelect: (id: number) => void
  onClose: (id: number) => void
  onNew: () => void
}

export function DirectoryTabs({ tabs, activeId, onSelect, onClose, onNew }: DirectoryTabsProps) {
  return (
    <div
      className="flex min-w-0 items-center gap-1 rounded-lg border bg-card px-1 py-1"
      data-testid="files-dir-tabs"
    >
      <div
        role="tablist"
        aria-label="目录标签页"
        className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto"
      >
        {tabs.map((tab) => {
          const active = tab.id === activeId
          return (
            <div
              key={tab.id}
              className={cn(
                'flex shrink-0 items-center rounded-md border',
                active ? 'border-primary/40 bg-accent-ui' : 'border-transparent hover:bg-muted',
              )}
              onAuxClick={(event) => {
                /* 中键关闭；左右键仍由内部按钮处理。 */
                if (event.button !== 1) return
                event.preventDefault()
                onClose(tab.id)
              }}
            >
              <button
                type="button"
                role="tab"
                aria-selected={active}
                title={tab.path}
                className="flex min-w-0 items-center gap-1.5 rounded-l-md py-1.5 pr-1 pl-2 text-sm focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary"
                onClick={() => onSelect(tab.id)}
              >
                <FolderIcon className="size-3.5 shrink-0 text-ink-3" aria-hidden="true" />
                <span className="mono max-w-[14ch] truncate">{basename(tab.path)}</span>
              </button>
              <button
                type="button"
                aria-label={`关闭标签页 ${tab.path}`}
                className="mr-1 flex size-6 shrink-0 items-center justify-center rounded text-ink-3 hover:bg-muted hover:text-ink-1 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary"
                onClick={(event) => {
                  event.stopPropagation()
                  onClose(tab.id)
                }}
              >
                <XIcon className="size-3.5" aria-hidden="true" />
              </button>
            </div>
          )
        })}
      </div>
      <Button
        variant="ghost"
        size="icon-sm"
        className="shrink-0 max-[639px]:size-[36px]"
        aria-label="新建标签页"
        onClick={onNew}
      >
        <PlusIcon />
      </Button>
    </div>
  )
}
