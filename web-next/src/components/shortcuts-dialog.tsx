import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DOCK_READY } from '@/lib/config'
import { shortcutRoutes } from '@/lib/routes'

export function ShortcutsDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-sm">
        <DialogHeader>
          <DialogTitle>快捷键</DialogTitle>
          <DialogDescription>焦点在输入框或对话框打开时不生效。</DialogDescription>
        </DialogHeader>
        <dl className="grid gap-2">
          {shortcutRoutes().map((route) => (
            <div key={route.path} className="flex items-center justify-between gap-4">
              <dt className="flex gap-1">
                <kbd className="mono rounded-sm border border-border bg-muted px-1 text-xs">g</kbd>
                <kbd className="mono rounded-sm border border-border bg-muted px-1 text-xs">{route.key}</kbd>
              </dt>
              <dd className="text-sm text-ink-2">{route.label}</dd>
            </div>
          ))}
          <div className="flex items-center justify-between gap-4">
            <dt><kbd className="mono rounded-sm border border-border bg-muted px-1 text-xs">?</kbd></dt>
            <dd className="text-sm text-ink-2">打开这份说明</dd>
          </div>
          <div className="flex items-center justify-between gap-4">
            <dt>
              <kbd className="mono rounded-sm border border-border bg-muted px-1 text-xs">Ctrl/⌘</kbd>{' '}
              <kbd className="mono rounded-sm border border-border bg-muted px-1 text-xs">K</kbd>
            </dt>
            <dd className="text-sm text-ink-2">全局搜索</dd>
          </div>
          {DOCK_READY ? (
            <div className="flex items-center justify-between gap-4">
              <dt><kbd className="mono rounded-sm border border-border bg-muted px-1 text-xs">a</kbd></dt>
              <dd className="text-sm text-ink-2">打开 / 收起 Bot 栏</dd>
            </div>
          ) : null}
          {DOCK_READY ? (
            <div className="flex items-center justify-between gap-4">
              <dt>
                <kbd className="mono rounded-sm border border-border bg-muted px-1 text-xs">Ctrl</kbd>{' '}
                <kbd className="mono rounded-sm border border-border bg-muted px-1 text-xs">/</kbd>
              </dt>
              <dd className="text-sm text-ink-2">聚焦 Bot 栏</dd>
            </div>
          ) : null}
        </dl>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>知道了</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}