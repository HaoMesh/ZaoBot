/* ZAO-NOTIFY-01 例行任务通知设置。
 *
 * 边界：
 * - Webhook URL 只写：输入框永不回填，提交后只保留“已配置”布尔值；
 *   URL 不进入 toast、localStorage、页面地址或 query cache。
 * - 服务端响应只按已知字段归一化；任何错误都按稳定 code 映射为安全文案。
 * - 单 Bot 模式：通知设置随时可编辑；不改动 routine 的创建/编辑/启停/active 语义。
 * - 测试发送使用已保存的配置；输入了未保存的新地址时禁用测试，避免误解。 */

import { useEffect, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Loader2Icon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { formatDateTime } from '@/lib/automation'
import { useServices } from '@/lib/services'
import {
  createBotApi,
  normalizeRoutineNotification,
  routineDeliveryLabel,
  routineNotificationQueryKey,
  routineNotificationTestText,
  routineNotificationUrlError,
  safeRoutineNotificationError,
  type BotRoutine,
  type ItemResponse,
  type RoutineNotification,
  type RoutineNotificationInput,
} from '@/lib/agent/bots'
import { toast } from '@/lib/toast'

interface NotificationDraft {
  enabled: boolean
  url: string
  on_success: boolean
  on_failure: boolean
  on_skipped: boolean
  clear_url: boolean
}

const EVENT_OPTIONS = [
  { key: 'on_success', label: '成功' },
  { key: 'on_failure', label: '失败' },
  { key: 'on_skipped', label: '跳过' },
] as const

function draftFrom(config: RoutineNotification): NotificationDraft {
  return {
    enabled: config.enabled,
    /* 接口不回 URL；这里永远是空串，留空即沿用。 */
    url: '',
    on_success: config.on_success,
    on_failure: config.on_failure,
    on_skipped: config.on_skipped,
    clear_url: false,
  }
}

function attemptedText(value: number | null | undefined): string | null {
  if (value == null) return null
  const number = Number(value)
  if (!Number.isFinite(number) || number <= 0) return null
  return formatDateTime(number)
}

export function RoutineNotificationDialog({
  botId,
  routine,
  onClose,
}: {
  botId: string
  routine: BotRoutine
  onClose: () => void
}) {
  const { api, status } = useServices()
  const client = useQueryClient()
  const queryKey = routineNotificationQueryKey(botId, routine.id)
  const query = useQuery({
    queryKey,
    queryFn: () => createBotApi(api).routineNotification(botId, routine.id),
    enabled: status === 'authed',
    staleTime: 0,
    refetchOnMount: 'always',
    refetchOnWindowFocus: false,
  })
  const config = query.data ? normalizeRoutineNotification(query.data.item) : null

  const [draft, setDraft] = useState<NotificationDraft | null>(null)
  const [busy, setBusy] = useState<null | 'save' | 'test'>(null)
  const [error, setError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null)
  const hydrated = useRef(false)

  /* 只在水合首次成功响应时初始化草稿；列表轮询刷新不会覆盖正在编辑的输入。 */
  useEffect(() => {
    if (!query.data || hydrated.current) return
    setDraft(draftFrom(normalizeRoutineNotification(query.data.item)))
    hydrated.current = true
  }, [query.data])

  const saving = busy === 'save'
  const testing = busy === 'test'
  const disabled = busy !== null
  const urlDirty = Boolean(draft?.url.trim())
  const lastAttempt = attemptedText(routine.last_run_at)

  function update(patch: Partial<NotificationDraft>) {
    setDraft((current) => (current ? { ...current, ...patch } : current))
    setNotice(null)
    setResult(null)
  }

  async function save() {
    if (!draft || disabled || query.isError) return
    const url = draft.url.trim()
    const clearing = draft.clear_url
    const reason = clearing
      ? null
      : routineNotificationUrlError(url, { required: draft.enabled && !config?.configured })
    if (reason) {
      setError(reason)
      return
    }
    if (!clearing && draft.enabled && !draft.on_success && !draft.on_failure && !draft.on_skipped) {
      setError('启用通知时请至少选择一种通知事件。')
      return
    }
    const input: RoutineNotificationInput = {
      enabled: clearing ? false : draft.enabled,
      on_success: draft.on_success,
      on_failure: draft.on_failure,
      on_skipped: draft.on_skipped,
    }
    if (clearing) input.webhook_url = ''
    else if (url) input.webhook_url = url

    setBusy('save')
    setError(null)
    setResult(null)
    setNotice(null)
    try {
      await createBotApi(api).updateRoutineNotification(botId, routine.id, input)
      /* PUT 响应形状未在任务书中固定；用提交值更新“已配置”布尔，URL 本身不进缓存。 */
      const current = config ?? normalizeRoutineNotification({})
      const next: RoutineNotification = {
        enabled: input.enabled === true,
        configured: clearing ? false : Boolean(url) || current.configured,
        on_success: input.on_success === true,
        on_failure: input.on_failure === true,
        on_skipped: input.on_skipped === true,
        last_status: current.last_status ?? null,
        last_error: current.last_error ?? null,
      }
      client.setQueryData<ItemResponse<RoutineNotification>>(queryKey, { item: next })
      void client.invalidateQueries({ queryKey, refetchType: 'none' })
      setDraft({ ...draft, enabled: next.enabled, url: '', clear_url: false })
      setNotice('通知设置已保存。')
      toast.success('通知设置已保存')
    } catch (caught) {
      setError(safeRoutineNotificationError(caught, '保存通知设置失败，请重试。'))
    } finally {
      setBusy(null)
    }
  }

  async function sendTest() {
    if (!draft || disabled || query.isError || !config?.configured) return
    if (draft.clear_url || urlDirty) return
    setBusy('test')
    setError(null)
    setNotice(null)
    setResult(null)
    try {
      const data = await createBotApi(api).testRoutineNotification(botId, routine.id)
      setResult(routineNotificationTestText(data))
    } catch (caught) {
      setResult({
        ok: false,
        text: safeRoutineNotificationError(caught, '测试发送失败，请检查 Webhook 地址与接收端。'),
      })
    } finally {
      setBusy(null)
    }
  }

  const testDisabledReason = !config?.configured
    ? '请先保存通知配置后再测试'
    : urlDirty || draft?.clear_url
      ? '测试使用已保存的地址，请先保存修改'
      : undefined

  return (
    <Dialog open onOpenChange={(next) => { if (!next && !busy) onClose() }}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle className="break-words">通知设置 · {routine.name}</DialogTitle>
          <DialogDescription>
            执行结果先落库，通知随后独立发送；发送失败不会改变执行结果，也不会重跑任务。
            Webhook URL 只写不读，保存后界面不会回显。
          </DialogDescription>
        </DialogHeader>

        <div className="flex min-w-0 flex-col gap-3" data-routine-notification>
          {query.isError ? (
            <Alert variant="destructive">
              <AlertTitle>通知配置加载失败</AlertTitle>
              <AlertDescription>
                {safeRoutineNotificationError(query.error, '通知配置读取失败，请重试。')}
              </AlertDescription>
              <AlertAction>
                <Button variant="outline" size="sm" onClick={() => void query.refetch()}>重试</Button>
              </AlertAction>
            </Alert>
          ) : null}

          {query.isPending ? (
            <p role="status" className="flex items-center gap-2 text-sm text-ink-3">
              <Loader2Icon className="size-4 animate-spin" />正在读取通知配置…
            </p>
          ) : null}

          {draft ? (
            <>
              <Field orientation="horizontal" className="items-center gap-3 rounded-lg border border-border p-3">
                <div className="min-w-0 flex-1">
                  <FieldLabel htmlFor="routine-notification-enabled">启用通知</FieldLabel>
                  <FieldDescription>
                    仅对该例行任务生效；不使用全局告警规则，也不写入告警事件。
                  </FieldDescription>
                </div>
                <Switch
                  id="routine-notification-enabled"
                  aria-label="启用通知"
                  checked={draft.enabled && !draft.clear_url}
                  disabled={busy !== null || draft.clear_url}
                  onCheckedChange={(checked) => update({ enabled: checked === true })}
                />
              </Field>

              <Field>
                <FieldLabel htmlFor="routine-notification-url">Webhook URL</FieldLabel>
                <Input
                  id="routine-notification-url"
                  type="url"
                  className="mono min-w-0"
                  autoComplete="off"
                  spellCheck={false}
                  value={draft.url}
                  disabled={busy !== null || draft.clear_url}
                  placeholder={config?.configured ? '已配置，留空不修改' : 'https://example.com/hook'}
                  onChange={(event) => update({ url: event.target.value })}
                />
                <FieldDescription>
                  URL 可能包含 token：面板加密保存，界面只回显“已配置”。
                  {config?.configured ? ' 留空表示沿用当前地址。' : ' 启用通知前必须提供地址。'}
                </FieldDescription>
              </Field>

              <fieldset className="min-w-0 rounded-lg border border-border p-3">
                <legend className="px-1 text-sm font-medium">通知事件</legend>
                <div className="grid min-w-0 gap-1 sm:grid-cols-3">
                  {EVENT_OPTIONS.map((option) => (
                    <label key={option.key} className="flex min-w-0 items-center gap-2 py-1 text-sm">
                      <Checkbox
                        checked={draft[option.key]}
                        disabled={busy !== null}
                        aria-label={option.label}
                        onCheckedChange={(checked) => update({ [option.key]: checked === true })}
                      />
                      <span className="min-w-0 break-words">{option.label}</span>
                    </label>
                  ))}
                </div>
                <p className="mt-1 break-words text-xs text-ink-3">
                  只发送固定的小型 payload：Bot、任务与回执状态；不含报告正文、参数、路径、URL 或密钥。
                </p>
              </fieldset>

              {config?.configured ? (
                <label className="flex min-w-0 items-start gap-2 text-sm">
                  <Checkbox
                    checked={draft.clear_url}
                    disabled={busy !== null}
                    aria-label="清除已保存的 Webhook 地址"
                    onCheckedChange={(checked) => {
                      const clearing = checked === true
                      setDraft((current) => current
                        ? {
                            ...current,
                            clear_url: clearing,
                            enabled: clearing ? false : current.enabled,
                            url: clearing ? '' : current.url,
                          }
                        : current)
                      setNotice(null)
                      setResult(null)
                    }}
                  />
                  <span className="min-w-0 break-words">清除已保存的 Webhook 地址（保存后停用通知）</span>
                </label>
              ) : null}

              {config?.configured ? (
                <div className="min-w-0 rounded-lg border border-border p-3 text-xs text-ink-3">
                  <p className="min-w-0 break-words">
                    最近投递：{config.last_status ? routineDeliveryLabel(config.last_status) : '尚无记录'}
                    {lastAttempt ? ' · 最近执行 ' + lastAttempt : ''}
                  </p>
                  {config.last_error ? (
                    <p className="mt-1 min-w-0 break-words text-danger">最近错误：{config.last_error}</p>
                  ) : null}
                </div>
              ) : null}
            </>
          ) : null}

          {error ? (
            <Alert variant="destructive">
              <AlertDescription role="alert">{error}</AlertDescription>
            </Alert>
          ) : null}
          {notice ? (
            <Alert>
              <AlertDescription role="status">{notice}</AlertDescription>
            </Alert>
          ) : null}
          {result ? (
            <Alert variant={result.ok ? 'default' : 'destructive'}>
              <AlertDescription role={result.ok ? 'status' : 'alert'}>{result.text}</AlertDescription>
            </Alert>
          ) : null}
        </div>

        <DialogFooter className="flex-wrap justify-between gap-2">
          <Button variant="outline" disabled={busy !== null} onClick={onClose}>关闭</Button>
          <div className="flex min-w-0 flex-wrap gap-2">
            <Button
              variant="outline"
              disabled={disabled || query.isError || !config?.configured || urlDirty || draft?.clear_url === true}
              title={testDisabledReason}
              onClick={() => void sendTest()}
            >
              {testing ? '发送中…' : '测试发送'}
            </Button>
            <Button disabled={disabled || query.isError || !draft} onClick={() => void save()}>
              {saving ? '保存中…' : '保存通知设置'}
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

export default RoutineNotificationDialog
