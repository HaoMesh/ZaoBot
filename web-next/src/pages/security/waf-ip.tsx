/* WAF IP 黑白名单：两份名单（全量 PUT）与 fail2ban 的封禁/解封入口。 */

import { Loader2Icon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Field, FieldError, FieldLabel } from '@/components/ui/field'
import { Textarea } from '@/components/ui/textarea'
import {
  WAF_IP_NOTE,
  wafListCounts,
  type WafForm,
  type WafStatusResponse,
} from '@/lib/waf'
import { LoadingCard } from '@/components/security/waf-common'
import { Fail2banCard } from './waf-fail2ban'

interface Props {
  form: WafForm | null
  errors: Record<string, string>
  busy: string | null
  status: WafStatusResponse
  onPatch: (updater: (form: WafForm) => WafForm) => void
  onSave: (apply: boolean) => void
  onBan: (ip: string) => Promise<boolean>
  onUnban: (ip: string) => Promise<boolean>
  onGoSsh: () => void
}

export function WafIpTab({
  form,
  errors,
  busy,
  status,
  onPatch,
  onSave,
  onBan,
  onUnban,
  onGoSsh,
}: Props) {
  if (!form) return <LoadingCard title="正在读取 WAF 设置…" />
  const disabled = busy !== null
  const counts = wafListCounts(form)

  return (
    <div className="flex flex-col gap-4">
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>IP 黑白名单</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <p className="rounded-md border border-border bg-muted/40 p-2.5 text-xs text-ink-2">{WAF_IP_NOTE}</p>
          <div className="grid gap-3 sm:grid-cols-2">
            <Field data-invalid={errors.ip_whitelist ? true : undefined}>
              <FieldLabel htmlFor="waf-ip-whitelist">白名单</FieldLabel>
              <Textarea
                id="waf-ip-whitelist"
                name="waf-ip-whitelist"
                rows={8}
                className="mono"
                value={form.ip_whitelist}
                placeholder="10.0.0.0/8"
                disabled={disabled}
                aria-invalid={Boolean(errors.ip_whitelist)}
                onChange={(event) => onPatch((current) => ({ ...current, ip_whitelist: event.target.value }))}
              />
              {errors.ip_whitelist ? (
                <FieldError>{errors.ip_whitelist}</FieldError>
              ) : (
                <span className="text-xs text-ink-3">一行一个 IP 或 CIDR，共 {counts.whitelist} / 500 条。</span>
              )}
            </Field>
            <Field data-invalid={errors.ip_blacklist ? true : undefined}>
              <FieldLabel htmlFor="waf-ip-blacklist">黑名单</FieldLabel>
              <Textarea
                id="waf-ip-blacklist"
                name="waf-ip-blacklist"
                rows={8}
                className="mono"
                value={form.ip_blacklist}
                placeholder="203.0.113.9"
                disabled={disabled}
                aria-invalid={Boolean(errors.ip_blacklist)}
                onChange={(event) => onPatch((current) => ({ ...current, ip_blacklist: event.target.value }))}
              />
              {errors.ip_blacklist ? (
                <FieldError>{errors.ip_blacklist}</FieldError>
              ) : (
                <span className="text-xs text-ink-3">一行一个 IP 或 CIDR，共 {counts.blacklist} / 500 条。</span>
              )}
            </Field>
          </div>
          {counts.total === 0 ? (
            <p className="text-sm text-ink-3">两份名单都是空的。这里只影响 nginx 的 allow / deny；临时封禁请用下面的 fail2ban。</p>
          ) : null}
        </CardContent>
      </Card>

      <Fail2banCard
        status={status}
        busy={busy}
        onBan={onBan}
        onUnban={onUnban}
        onGoSsh={onGoSsh}
      />

      <div className="sticky bottom-0 z-[1] flex flex-wrap items-center gap-2 rounded-lg border bg-background/95 p-3 backdrop-blur">
        <Button disabled={disabled} onClick={() => onSave(false)}>
          {busy === 'save' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
          {busy === 'save' ? '保存中…' : '保存'}
        </Button>
        <Button variant="secondary" disabled={disabled} onClick={() => onSave(true)}>
          {busy === 'save-apply' ? <Loader2Icon data-icon="inline-start" className="animate-spin" /> : null}
          {busy === 'save-apply' ? '保存并应用中…' : '保存并应用…'}
        </Button>
      </div>
    </div>
  )
}