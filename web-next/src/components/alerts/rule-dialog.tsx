/* 规则编辑器（M19-04 / ADR-020）。
 *
 * 字段与 `RuleReq` 一一对应：name / metric / op / threshold / duration_min /
 * aggregate / channel / target。界面显示 > 与 <，提交始终是 gt / lt。
 *
 * - 新建：target 必填；默认启用，保存即生效（说明写在对话框顶部）。
 * - 编辑：target 留空 = 沿用；对话框只显示接口给的 target_hint，从不预填 URL。
 * - 保存响应带 warn（内网地址）时，在框内黄色提示，不阻止保存；此时保留
 *   对话框让提示可读，列表已在后台刷新。普通保存成功后关闭；带 warn 时
 *   主按钮改成「关闭」，点击只关框、不再重复保存。
 * - 新建未保存时「发送测试通知」禁用并给 title。 */

import { useEffect, useId, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  Field,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import {
  METRICS,
  emptyRuleDraft,
  hasRuleErrors,
  isCertMetric,
  isDiskHealthMetric,
  isDiskTempMetric,
  isEventMetric,
  metricInfo,
  normalizeMetric,
  ruleBody,
  ruleDraftFrom,
  ruleErrors,
  type AlertRule,
  type AlertRuleResponse,
  type RuleDraft,
  type RuleErrors,
} from '@/lib/alerts'

export interface RuleDialogProps {
  open: boolean
  /** null = 新建。 */
  rule: AlertRule | null
  onOpenChange: (open: boolean) => void
}

export function RuleDialog({ open, rule, onOpenChange }: RuleDialogProps) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const formId = useId()

  const [draft, setDraft] = useState<RuleDraft>(() => emptyRuleDraft())
  const [errors, setErrors] = useState<RuleErrors>({})
  const [busy, setBusy] = useState<null | 'save' | 'test'>(null)
  const [warn, setWarn] = useState<string | null>(null)
  const [saved, setSaved] = useState(false)
  const [actionError, setActionError] = useState<string | null>(null)

  useEffect(() => {
    if (!open) return
    setDraft(rule ? ruleDraftFrom(rule) : emptyRuleDraft())
    setErrors({})
    setBusy(null)
    setWarn(null)
    setSaved(false)
    setActionError(null)
    // rule 的身份在打开时固定；列表刷新不会进来重置用户正在编辑的草稿。
  }, [open, rule?.id])

  const editing = rule != null
  const metric = metricInfo(draft.metric)
  const saving = busy === 'save'
  const testing = busy === 'test'
  /* 带内网提示的保存已经把规则写进去了：主按钮只剩关闭语义。 */
  const done = saved || warn != null

  const ids = {
    name: formId + '-name',
    metric: formId + '-metric',
    op: formId + '-op',
    threshold: formId + '-threshold',
    duration: formId + '-duration',
    aggregate: formId + '-aggregate',
    target: formId + '-target',
  }

  function update(patch: Partial<RuleDraft>) {
    setDraft((current) => ({ ...current, ...patch }))
  }

  async function refresh() {
    await queryClient.invalidateQueries({ queryKey: ['alerts', 'rules'], refetchType: 'all' })
  }

  async function save() {
    if (saving || testing || saved) return
    const nextErrors = ruleErrors(draft, { editing })
    setErrors(nextErrors)
    if (hasRuleErrors(nextErrors)) return
    setActionError(null)
    setBusy('save')
    try {
      const body = ruleBody(draft)
      const data = rule
        ? await api.put<AlertRuleResponse>(
            '/alerts/rules/' + encodeURIComponent(rule.id),
            body,
          )
        : await api.post<AlertRuleResponse>('/alerts/rules', body)
      await refresh()
      toast.success(editing ? '规则已更新' : '规则已创建')
      const nextWarn = typeof data?.warn === 'string' && data.warn ? data.warn : null
      if (nextWarn) {
        /* 内网地址提示要留在框内给人读；列表已在后台刷新。 */
        setWarn(nextWarn)
        setSaved(true)
      } else {
        onOpenChange(false)
      }
    } catch (error) {
      setActionError(errorText(error))
    } finally {
      setBusy(null)
    }
  }

  async function sendTest() {
    if (!rule || busy || saved) return
    setBusy('test')
    setActionError(null)
    try {
      await api.post('/alerts/rules/' + encodeURIComponent(rule.id) + '/test')
      toast.success('测试通知已发送')
    } catch (error) {
      setActionError('测试通知发送失败：' + errorText(error))
    } finally {
      setBusy(null)
    }
  }

  const loadHint = draft.metric === 'load'
    ? '1.0 = 单核满载；阈值按核数倍率填写。'
    : '常见起点：CPU 80%、内存 90%、磁盘 90%。不会预填阈值。'
  const eventMetric = isEventMetric(draft.metric)
  const certMetric = isCertMetric(draft.metric)
  const diskMetric = isDiskHealthMetric(draft.metric) || isDiskTempMetric(draft.metric)
  const thresholdHint = eventMetric || certMetric || diskMetric ? metric.hint : loadHint
  const durationHint = eventMetric
    ? '作为滚动窗口长度；每分钟评估一次，需连续满足该时长才触发。'
    : certMetric
      ? '1–1440 分钟；证书剩余天数需持续满足该时长才触发。'
      : diskMetric
        ? '1–1440 分钟；健康/温度按 15 分钟快照评估，持续 N 分钟需多轮快照满足。'
        : '1–1440 分钟；区间平均指这段时间的平均值，每个采样点指每 30 秒都超。'
  /* 阈值单位：次数/天数/倍数前留空格，°C 紧贴数字。 */
  const suggestedText = metric.unit === '°C' || !metric.unit
    ? metric.suggested + metric.unit
    : metric.suggested + ' ' + metric.unit

  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (busy) return
        onOpenChange(value)
      }}
    >
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{editing ? '编辑规则' : '新建规则'}</DialogTitle>
          <DialogDescription>
            保存后立即生效：评估器每分钟检查一次（系统指标读采样点，事件指标读审计/WAF/sshd 日志，
            证书指标读证书库，磁盘指标读 SMART 快照），持续满足设定时长才发送通知。
            {editing ? '不修改地址时留空即可沿用。' : '新规则默认启用。'}
          </DialogDescription>
        </DialogHeader>

        <div className="flex flex-col gap-4">
          <FieldGroup className="gap-3">
            <Field data-invalid={errors.name ? true : undefined}>
              <FieldLabel htmlFor={ids.name}>名称</FieldLabel>
              <Input
                id={ids.name}
                value={draft.name}
                disabled={saving}
                autoComplete="off"
                placeholder="例如 磁盘使用率"
                aria-invalid={errors.name ? true : undefined}
                aria-describedby={errors.name ? ids.name + '-error' : undefined}
                onChange={(event) => update({ name: event.target.value })}
              />
              {errors.name ? <FieldError id={ids.name + '-error'}>{errors.name}</FieldError> : null}
            </Field>

            <div className="grid gap-3 sm:grid-cols-2">
              <Field>
                <FieldLabel htmlFor={ids.metric}>指标</FieldLabel>
                <NativeSelect
                  id={ids.metric}
                  className="w-full max-[959px]:h-10"
                  value={draft.metric}
                  disabled={saving}
                  onChange={(event) => {
                    const next = normalizeMetric(event.target.value)
                    const info = metricInfo(next)
                    /* 证书指标的告警方向是「剩余天数低于阈值」：选到它时把
                     * 比较符带到建议值，用户仍可手动改回。旧指标不受影响。 */
                    update(info.suggestedOp ? { metric: next, op: info.suggestedOp } : { metric: next })
                  }}
                >
                  {METRICS.map((item) => (
                    <option key={item.id} value={item.id}>{item.label}</option>
                  ))}
                </NativeSelect>
              </Field>

              <Field>
                <FieldLabel htmlFor={ids.op}>比较</FieldLabel>
                <NativeSelect
                  id={ids.op}
                  className="w-full max-[959px]:h-10"
                  value={draft.op}
                  disabled={saving}
                  onChange={(event) => update({ op: event.target.value === 'lt' ? 'lt' : 'gt' })}
                >
                  <option value="gt">&gt;</option>
                  <option value="lt">&lt;</option>
                </NativeSelect>
              </Field>

              <Field data-invalid={errors.threshold ? true : undefined}>
                <FieldLabel htmlFor={ids.threshold}>阈值</FieldLabel>
                <div className="flex items-center gap-2">
                  <Input
                    id={ids.threshold}
                    type="number"
                    inputMode="decimal"
                    step="any"
                    className="num"
                    value={draft.threshold}
                    disabled={saving}
                    placeholder={metric.placeholder}
                    aria-invalid={errors.threshold ? true : undefined}
                    aria-describedby={errors.threshold ? ids.threshold + '-error' : ids.threshold + '-help'}
                    onChange={(event) => update({ threshold: event.target.value })}
                  />
                  <span className="shrink-0 text-sm text-ink-3">{metric.unit}</span>
                </div>
                <FieldDescription id={ids.threshold + '-help'}>
                  {thresholdHint} 建议阈值 {suggestedText}（不会预填）。
                </FieldDescription>
                {errors.threshold ? <FieldError id={ids.threshold + '-error'}>{errors.threshold}</FieldError> : null}
              </Field>

              <Field data-invalid={errors.duration ? true : undefined}>
                <FieldLabel htmlFor={ids.duration}>持续（分钟）</FieldLabel>
                <Input
                  id={ids.duration}
                  type="number"
                  inputMode="numeric"
                  min={1}
                  max={1440}
                  step={1}
                  className="num"
                  value={draft.duration}
                  disabled={saving}
                  aria-invalid={errors.duration ? true : undefined}
                  aria-describedby={errors.duration ? ids.duration + '-error' : ids.duration + '-help'}
                  onChange={(event) => update({ duration: event.target.value })}
                />
                <FieldDescription id={ids.duration + '-help'}>
                  {durationHint}
                </FieldDescription>
                {errors.duration ? <FieldError id={ids.duration + '-error'}>{errors.duration}</FieldError> : null}
              </Field>
            </div>

            <Field>
              <FieldLabel htmlFor={ids.aggregate}>聚合</FieldLabel>
              <NativeSelect
                id={ids.aggregate}
                className="w-full max-[959px]:h-10"
                value={draft.aggregate}
                disabled={saving}
                onChange={(event) => update({ aggregate: event.target.value === 'all' ? 'all' : 'avg' })}
              >
                <option value="avg">区间平均</option>
                <option value="all">每个采样点</option>
              </NativeSelect>
              <FieldDescription>
                {eventMetric
                  ? '事件指标每轮只有一个窗口计数，聚合方式不影响结果。'
                  : certMetric
                    ? '证书指标每轮只有一个剩余天数，聚合方式不影响结果。'
                    : diskMetric
                      ? '磁盘指标每轮只有一个快照值，聚合方式不影响结果。'
                      : '区间平均 / 每个采样点只影响系统指标。'}
              </FieldDescription>
            </Field>

            <Field>
              <FieldLabel>通道</FieldLabel>
              <div className="flex h-8 items-center gap-2 text-sm">
                <span className="font-medium">Webhook</span>
                <span className="text-xs text-ink-3">
                  v1.0 只支持 Webhook；邮件请用 webhook 接转发器。
                </span>
              </div>
            </Field>

            <Field data-invalid={errors.target ? true : undefined}>
              <FieldLabel htmlFor={ids.target}>地址</FieldLabel>
              <Input
                id={ids.target}
                type="url"
                className="mono"
                value={draft.target}
                disabled={saving}
                autoComplete="off"
                spellCheck={false}
                placeholder={editing ? '留空沿用当前地址' : 'https://example.com/hook'}
                aria-invalid={errors.target ? true : undefined}
                aria-describedby={errors.target ? ids.target + '-error' : ids.target + '-help'}
                onChange={(event) => update({ target: event.target.value })}
              />
              <FieldDescription id={ids.target + '-help'}>
                {editing
                  ? '当前地址：' + (rule?.target_hint || '—') + '。留空表示沿用；保存后只显示掩码。'
                  : 'URL 可能含 token：面板加密保存，界面只显示掩码，不进审计。'}
              </FieldDescription>
              {errors.target ? <FieldError id={ids.target + '-error'}>{errors.target}</FieldError> : null}
            </Field>
          </FieldGroup>

          {warn ? (
            <Alert variant="warning">
              <AlertTitle>规则已保存，但地址看起来是内网地址</AlertTitle>
              <AlertDescription>{warn}；确认你信任这个地址。提示不阻止保存，规则已生效。</AlertDescription>
            </Alert>
          ) : null}

          {actionError ? (
            <Alert variant="destructive">
              <AlertTitle>{editing ? '操作失败' : '保存失败'}</AlertTitle>
              <AlertDescription>{actionError}</AlertDescription>
            </Alert>
          ) : null}

          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              disabled={saving}
              onClick={() => onOpenChange(false)}
            >
              取消
            </Button>
            {editing ? (
              <Button
                type="button"
                variant="outline"
                disabled={busy != null || saved}
                onClick={() => void sendTest()}
              >
                {testing ? '发送中…' : '发送测试通知'}
              </Button>
            ) : (
              <Button
                type="button"
                variant="outline"
                disabled
                title="先保存规则，才能发送测试通知"
              >
                发送测试通知
              </Button>
            )}
            <Button
              type="button"
              disabled={busy != null}
              onClick={() => {
                if (done) onOpenChange(false)
                else void save()
              }}
            >
              {done ? '关闭' : saving ? '保存中…' : '保存'}
            </Button>
          </DialogFooter>
        </div>
      </DialogContent>
    </Dialog>
  )
}