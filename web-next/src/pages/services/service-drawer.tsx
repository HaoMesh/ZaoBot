/* 服务详情抽屉（M22-02）：只读状态字段 + journal 原文 + 六个受控动作入口。
 *
 * 日志用 `<pre>` 的文本子节点渲染，React 会自动转义；没有 innerHTML。
 * 动作按钮只打开 ServiceActionDialog；真实写入只走 `POST /playbooks/{id}/run`，
 * 这里没有直连 `/services/...` 的写请求。 */

import { useState } from 'react'
import { LockIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { KeyValue } from '@/components/key-value'
import { SheetDrawer } from '@/components/sheet-drawer'
import { errorText } from '@/components/resource-view'
import {
  SERVICE_ACTIONS,
  hasNote,
  journalText,
  serviceActionAvailability,
  statusInfo,
  useServiceDetail,
  useServiceLogs,
  type ServiceActionOp,
  type ServiceDetail,
  type ServiceTone,
} from '@/lib/system-services'
import { serviceLabel, servicePurpose } from '@/lib/service-labels'
import { ServiceActionDialog } from '@/components/services/service-action-dialog'

type BadgeVariant = 'ok' | 'warn' | 'danger' | 'muted' | 'neutral'

function badgeVariant(tone: ServiceTone): BadgeVariant {
  if (tone === 'ok' || tone === 'warn' || tone === 'danger' || tone === 'muted') return tone
  return 'neutral'
}

function DetailFields({ item }: { item: ServiceDetail }) {
  const state = statusInfo({ active: item.active_state, sub: item.sub_state, load: item.load_state })
  return (
    <div className="flex flex-col gap-2">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <span className="text-xs text-ink-3">状态</span>
        <Badge variant={badgeVariant(state.tone)}>{state.label}</Badge>
        {item.exists === false ? <Badge variant="neutral">单元不存在</Badge> : null}
      </div>
      <KeyValue
        items={[
          { k: 'Load', v: item.load_state || '—', mono: true },
          { k: 'Active', v: item.active_state || '—', mono: true },
          { k: 'Sub', v: item.sub_state || '—', mono: true },
          { k: 'UnitFileState', v: item.unit_file_state || '—', mono: true },
          { k: 'MainPID', v: item.main_pid == null ? '—' : String(item.main_pid), mono: true },
          { k: 'ActiveSince', v: item.active_since || '—', mono: true },
          { k: 'FragmentPath', v: item.fragment_path || '—', mono: true },
        ]}
      />
    </div>
  )
}

export function ServiceDrawer({ unit, onClose }: { unit: string | null; onClose: () => void }) {
  const detail = useServiceDetail(unit)
  const logs = useServiceLogs(unit)
  const item = detail.data?.item ?? null
  const text = journalText(logs.data?.text)
  const note = detail.data?.note
  const [action, setAction] = useState<ServiceActionOp | null>(null)

  if (!unit) return null
  const known = serviceLabel(unit)

  return (
    <SheetDrawer
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
      title={
        <span className="flex min-w-0 flex-col gap-0.5">
          <span className="truncate">{known?.title ?? '服务详情'}</span>
          <span className="mono block truncate text-xs font-normal text-ink-3">{unit}</span>
        </span>
      }
      description={known?.purpose ?? servicePurpose(unit, item?.description)}
      meta={item?.description || '状态、journal 日志与受控动作'}
      widthClass="w-[560px] data-[side=right]:w-[560px]"
      bodyClassName="min-w-0"
    >
      <section className="flex min-w-0 flex-col gap-2">
        <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2">
          <h3 className="text-sm font-semibold text-ink-2">受控动作</h3>
          <span className="text-xs text-ink-3">每次真实执行都需要当前密码</span>
        </div>

        {item?.protected ? (
          <Alert variant="warning">
            <LockIcon />
            <AlertTitle>该服务受保护</AlertTitle>
            <AlertDescription className="break-words">
              {item.protected_reason || '面板不允许对这个单元执行启动、停止、重启、重载或开机自启。'}
            </AlertDescription>
          </Alert>
        ) : null}

        <div className="grid grid-cols-2 gap-2 min-[520px]:grid-cols-3" role="group" aria-label="服务受控动作">
          {SERVICE_ACTIONS.map((def) => {
            const availability = serviceActionAvailability(def.op, item, {
              loading: detail.isPending,
              note,
            })
            return (
              <Button
                key={def.op}
                type="button"
                size="sm"
                variant="outline"
                className="min-w-0"
                disabled={!availability.enabled}
                title={availability.reason}
                aria-label={def.label + ' ' + unit}
                onClick={() => setAction(def.op)}
              >
                <span className="min-w-0 truncate">{def.label}</span>
              </Button>
            )
          })}
        </div>

        {item && !item.protected && !detail.isPending ? (
          <p className="text-xs text-ink-3">
            执行会先自动做只读预检，通过后才真正修改这台机器。受保护单元在任何
            systemctl 之前被动作层拒绝。
          </p>
        ) : null}
      </section>

      {detail.isPending ? (
        <div className="flex flex-col gap-2" role="status" aria-label="正在读取服务状态">
          {Array.from({ length: 5 }).map((_, index) => <Skeleton key={index} className="h-5 w-full" />)}
        </div>
      ) : null}

      {detail.isError ? (
        <Alert variant="destructive">
          <AlertTitle>服务状态加载失败</AlertTitle>
          <AlertDescription className="break-words">{errorText(detail.error)}</AlertDescription>
        </Alert>
      ) : null}

      {hasNote(detail.data?.note) ? (
        <Alert variant="warning">
          <AlertTitle>状态附注</AlertTitle>
          <AlertDescription className="break-words">{detail.data?.note}</AlertDescription>
        </Alert>
      ) : null}

      {item ? <DetailFields item={item} /> : null}

      <section className="flex min-w-0 flex-col gap-2">
        <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2">
          <h3 className="text-sm font-semibold text-ink-2">journal 日志</h3>
          <span className="text-xs text-ink-3">最近 {logs.data?.line_count ?? 200} 行 · 只读</span>
        </div>

        {logs.isPending ? (
          <div className="flex flex-col gap-2" role="status" aria-label="正在读取日志">
            {Array.from({ length: 4 }).map((_, index) => <Skeleton key={index} className="h-4 w-full" />)}
          </div>
        ) : null}

        {logs.isError ? (
          <Alert variant="destructive">
            <AlertTitle>journal 日志加载失败</AlertTitle>
            <AlertDescription className="break-words">{errorText(logs.error)}</AlertDescription>
          </Alert>
        ) : null}

        {hasNote(logs.data?.note) ? (
          <Alert variant="warning">
            <AlertTitle>日志附注</AlertTitle>
            <AlertDescription className="break-words">{logs.data?.note}</AlertDescription>
          </Alert>
        ) : null}

        {text ? (
          <pre
            aria-label="journal 日志内容"
            className="mono max-h-[420px] min-w-0 overflow-auto whitespace-pre-wrap break-words rounded-md border bg-muted/40 p-3 text-xs"
          >
            {text}
          </pre>
        ) : null}

        {!logs.isPending && !logs.isError && !hasNote(logs.data?.note) && !text ? (
          <p className="text-sm text-ink-3">暂无 journal 日志。</p>
        ) : null}
      </section>

      <ServiceActionDialog
        open={action !== null}
        unit={unit}
        op={action}
        detail={item}
        onOpenChange={(open) => {
          if (!open) setAction(null)
        }}
        onFinished={() => {
          void detail.refetch()
          void logs.refetch()
        }}
      />
    </SheetDrawer>
  )
}
