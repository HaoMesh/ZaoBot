/* 站点备份（M16-06 修订接口）：
 *   GET  /api/sites/{domain}/backups → { items }
 *   POST /api/sites/{domain}/backups → { run }   （后端自己算目录）
 *   POST /api/sites/{domain}/restore { file } → { run }
 *   DELETE /api/sites/{domain}/backups/{file} { confirm }
 * 立即备份/恢复都由接口同步返回 run（失败可能走 400 + { run }）；报告用公共对话框。
 * 外部站没有 zaobot-meta 时后端会失败，前端不臆断，原样展示报告。 */

import { useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { ArchiveIcon, Loader2Icon, RotateCcwIcon, ShieldCheckIcon, Trash2Icon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { DataTable, type DataColumn } from '@/components/data-table'
import { EmptyState } from '@/components/empty-state'
import { ResourceView } from '@/components/resource-view'
import { Skeleton } from '@/components/ui/skeleton'
import { useConfirm } from '@/components/confirm-dialog'
import { ApiError } from '@/lib/api'
import { failureText, type RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import { errorText, verifySiteBackup } from '@/lib/sites'
import {
  backupTimeText,
  formatBytes,
  useSiteBackups,
  type SiteBackup,
} from '@/lib/site-ext'

export interface DetailBackupProps {
  domain: string
  /** 详情接口明确说配置文件本身是软链：备份/恢复后端会拒绝，前端先禁用。缺字段按可用处理。 */
  configIsSymlink?: boolean
  onReport: (run: RunRecord) => void
}

/** 配置文件本身是软链时的统一说明：site_backup_set / site_restore 都要求普通配置。 */
const BACKUP_SYMLINK_NOTICE = '配置文件是软链，面板无法备份/恢复；请到文件页手动处理'

function runFromError(error: unknown): RunRecord | null {
  if (!(error instanceof ApiError)) return null
  const body = error.body as { run?: RunRecord } | null | undefined
  return body && body.run ? body.run : null
}

interface SiteVerifyState {
  file: string
  ok: boolean
  note: string
  entries?: number
}

/** 成功时 title 至少给出 tar 条目数；失败时 title 就是后端 note。 */
function verifyTitle(state: SiteVerifyState): string {
  if (!state.ok) return state.note || '归档不可读。'
  const entries = Number(state.entries)
  const count = Number.isFinite(entries) ? entries + ' 个条目' : '条目数未知'
  return '已校验：' + count + (state.note ? '；' + state.note : '')
}

export function DetailBackup({ domain, configIsSymlink, onReport }: DetailBackupProps) {
  const { api, reauth } = useServices()
  const queryClient = useQueryClient()
  const { confirm, dialog } = useConfirm()
  const backups = useSiteBackups(domain, true)
  const [busy, setBusy] = useState<'backup' | 'restore' | 'delete' | null>(null)
  const [verifying, setVerifying] = useState<string | null>(null)
  const [verifyResult, setVerifyResult] = useState<SiteVerifyState | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  /* 只有详情明确返回 true 才拦截；旧接口缺字段按可用处理，不误判。 */
  const configSymlink = configIsSymlink === true

  const items = backups.data && Array.isArray(backups.data.items) ? backups.data.items : []
  const refreshing = backups.isFetching && Boolean(backups.data)

  async function refreshAfterWrite() {
    await Promise.allSettled([
      queryClient.invalidateQueries({ queryKey: ['sites', domain, 'backups'] }),
      queryClient.invalidateQueries({ queryKey: ['sites', 'detail', domain] }),
      queryClient.invalidateQueries({ queryKey: ['sites', 'preview', domain] }),
      queryClient.invalidateQueries({ queryKey: ['sites', 'list'] }),
    ])
  }

  async function backupNow() {
    /* 软链配置后端必然拒绝：入口处短路，挡住程序化点击。 */
    if (configSymlink) return
    if (busy) return
    const confirmed = await confirm({
      title: '立即备份 ' + domain,
      body: '会把站点配置、规格与片段打包到备份目录。备份是真实执行；报告里能看到每一步。',
      confirmLabel: '备份',
    })
    if (!confirmed) return
    setBusy('backup')
    setActionError(null)
    try {
      const data = await api.post<{ run?: RunRecord }>(
        '/sites/' + encodeURIComponent(domain) + '/backups',
        undefined,
        { timeoutMs: 0 },
      )
      const run = data?.run || null
      if (run) onReport(run)
      setBusy(null)
      if (run && run.status && run.status !== 'ok') {
        /* 失败不刷新：盘面没有新备份，刷新只会给出旧列表。 */
        toast.error('备份失败：' + failureText(run))
        return
      }
      toast.success('备份完成')
      await refreshAfterWrite()
    } catch (caught) {
      const run = runFromError(caught)
      if (run) onReport(run)
      setActionError('备份失败：' + (run ? failureText(run) : errorText(caught)))
    } finally {
      setBusy(null)
    }
  }

  async function verify(backup: SiteBackup) {
    /* 只读校验：不预演、不确认、不触碰当前配置。 */
    if (busy || verifying) return
    setVerifying(backup.file)
    setActionError(null)
    setVerifyResult(null)
    try {
      const result = await verifySiteBackup(api, domain, backup.file)
      setVerifyResult({
        file: backup.file,
        ok: result?.ok === true,
        note: typeof result?.note === 'string' ? result.note : '',
        entries: typeof result?.entries === 'number' ? result.entries : undefined,
      })
    } catch (caught) {
      setVerifyResult({ file: backup.file, ok: false, note: errorText(caught) })
    } finally {
      setVerifying(null)
    }
  }

  async function restore(backup: SiteBackup) {
    /* 同 backupNow：恢复也会被后端拒绝，入口处短路。 */
    if (configSymlink) return
    if (busy) return
    const confirmed = await confirm({
      title: '恢复 ' + backup.file,
      body: '会用备份覆盖当前配置并重载 nginx；失败不会自动还原。',
      confirmLabel: '恢复',
      tone: 'danger',
      requireText: backup.file,
    })
    if (!confirmed) return
    const password = await reauth.ask({
      title: '恢复站点配置？',
      description: '会用备份覆盖当前配置并重载 nginx，需要验证当前密码。',
    })
    if (password == null) return
    setBusy('restore')
    setActionError(null)
    try {
      const data = await api.post<{ run?: RunRecord }>(
        '/sites/' + encodeURIComponent(domain) + '/restore',
        { file: backup.file, password },
        { timeoutMs: 0 },
      )
      const run = data?.run || null
      if (run) onReport(run)
      if (run && run.status && run.status !== 'ok') {
        toast.error('恢复失败：' + failureText(run))
        return
      }
      toast.success('已从备份恢复')
      await refreshAfterWrite()
    } catch (caught) {
      const run = runFromError(caught)
      if (run) onReport(run)
      setActionError('恢复失败：' + (run ? failureText(run) : errorText(caught)))
    } finally {
      setBusy(null)
    }
  }

  async function remove(backup: SiteBackup) {
    if (busy) return
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除备份 ' + backup.file,
      body: '只删这一份备份文件，不影响当前配置。',
      requireText: backup.file,
      confirmLabel: '删除',
    })
    if (!confirmed) return
    setBusy('delete')
    setActionError(null)
    try {
      await api.del(
        '/sites/' + encodeURIComponent(domain) + '/backups/' + encodeURIComponent(backup.file),
        { confirm: backup.file },
      )
      toast.success('备份已删除')
      await queryClient.invalidateQueries({ queryKey: ['sites', domain, 'backups'] })
    } catch (caught) {
      setActionError('删除失败：' + errorText(caught))
    } finally {
      setBusy(null)
    }
  }

  const columns: Array<DataColumn<SiteBackup>> = [
    {
      key: 'created_at',
      title: '时间',
      truncate: 'short',
      titleValue: (backup) => String(backup.created_at ?? ''),
      render: (backup) => <span className="num">{backupTimeText(backup.created_at)}</span>,
    },
    {
      key: 'bytes',
      title: '大小',
      num: true,
      truncate: 'short',
      render: (backup) => formatBytes(backup.bytes),
    },
    {
      key: 'file',
      title: '文件',
      mono: true,
      flex: 100,
      truncate: 'mid',
      titleValue: (backup) => backup.file,
      render: (backup) => {
        const result = verifyResult && verifyResult.file === backup.file ? verifyResult : null
        return (
          <span className="flex min-w-0 items-center gap-2">
            <span className="mono min-w-0 truncate" title={backup.file}>{backup.file}</span>
            {result ? (
              <Badge
                variant={result.ok ? 'ok' : 'danger'}
                className="shrink-0"
                title={verifyTitle(result)}
              >
                {result.ok ? '已校验' : '校验失败'}
              </Badge>
            ) : null}
          </span>
        )
      },
    },
    {
      key: 'actions',
      title: '操作',
      truncate: false,
      className: 'w-48',
      render: (backup) => (
        <span className="flex flex-wrap items-center gap-1">
          <Button
            type="button"
            size="icon-sm"
            variant="outline"
            className="size-7 shrink-0 p-0 max-[959px]:size-9 disabled:pointer-events-auto"
            aria-label={'校验 ' + backup.file}
            aria-busy={verifying === backup.file || undefined}
            title="校验备份完整性（只读）"
            disabled={busy != null || verifying != null}
            onClick={() => void verify(backup)}
          >
            {verifying === backup.file ? (
              <Loader2Icon className="animate-spin" />
            ) : (
              <ShieldCheckIcon />
            )}
          </Button>
          <Button
            size="sm"
            variant="outline"
            className="h-[28px] max-[959px]:h-[36px] disabled:pointer-events-auto"
            disabled={busy != null || verifying != null || configSymlink}
            title={configSymlink ? BACKUP_SYMLINK_NOTICE : undefined}
            onClick={() => void restore(backup)}
          >
            {busy === 'restore' ? (
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
            ) : (
              <RotateCcwIcon data-icon="inline-start" />
            )}
            恢复…
          </Button>
          <Button
            size="sm"
            variant="outline"
            className="h-[28px] max-[959px]:h-[36px]"
            disabled={busy != null || verifying != null}
            onClick={() => void remove(backup)}
          >
            <Trash2Icon data-icon="inline-start" />
            删除…
          </Button>
        </span>
      ),
    },
  ]

  return (
    <Card className="gap-0 py-0">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2">
        <div className="flex min-w-0 items-baseline gap-2">
          <h2>备份</h2>
          {backups.data ? <span className="text-xs text-ink-3">{items.length} 份</span> : null}
        </div>
        <div className="flex items-center gap-2">
          <Button variant="outline" size="sm" disabled={refreshing} onClick={() => void backups.refetch()}>
            {refreshing ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
            刷新
          </Button>
          <Button
            variant="default"
            size="sm"
            className="disabled:pointer-events-auto"
            disabled={busy != null || configSymlink}
            title={configSymlink ? BACKUP_SYMLINK_NOTICE : undefined}
            onClick={() => void backupNow()}
          >
            {busy === 'backup' ? (
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
            ) : (
              <ArchiveIcon data-icon="inline-start" />
            )}
            立即备份
          </Button>
        </div>
      </div>

      {configSymlink ? (
        <div className="px-4 pt-3">
          <Alert variant="warning">
            <AlertTitle>配置文件是软链，备份与恢复不可用</AlertTitle>
            <AlertDescription>
              后端只处理普通配置文件；历史备份仍可查看和删除，需要备份或恢复请到文件页手动处理。
            </AlertDescription>
          </Alert>
        </div>
      ) : null}

      {verifyResult && !verifyResult.ok ? (
        <div className="px-4 pt-3">
          <Alert variant="destructive">
            <AlertTitle>备份校验未通过</AlertTitle>
            <AlertDescription>
              <span className="mono break-all">{verifyResult.file}</span>
              <span className="mt-1 block">{verifyResult.note || '归档不可读。'}</span>
            </AlertDescription>
          </Alert>
        </div>
      ) : null}

      {actionError ? (
        <div className="px-4 pt-3">
          <Alert variant="destructive">
            <AlertTitle>操作没有完成</AlertTitle>
            <AlertDescription>{actionError}</AlertDescription>
          </Alert>
        </div>
      ) : null}

      <ResourceView query={backups} skeleton={<div className="p-4"><Skeleton className="h-32 w-full" /></div>}>
        {() =>
          items.length === 0 ? (
            <div className="p-4">
              <EmptyState
                icon={ArchiveIcon}
                title="还没有备份"
                body="点「立即备份」打包一份；备份目录由后端根据站点根目录决定。"
              />
            </div>
          ) : (
            <DataTable
              columns={columns}
              rows={items}
              rowKey={(backup) => backup.file}
              caption="站点备份"
              minWidth={620}
              refreshing={refreshing}
            />
          )
        }
      </ResourceView>

      {dialog}
    </Card>
  )
}
