/* 环境组件卡片（F-09）：已安装组件的归属、版本、路径、条目、能力边界与纳管动作。
 *
 * 判据来自 v1 `pages/env/ComponentPanel.js` 与 `AbsentFold.js`：
 * - 归属标签只对已安装组件出现；版本超 34 字符截断，完整值放 title。
 * - 纳管按钮只给后端支持纳管的组件（nginx）；动作失败时错误留在该卡片里，
 *   换行保留，数据不变。
 * - 条目最多 12 条，多出的用「…还有 N 条」。
 * - 未安装组件收在一个折叠区里。 */

import { useState } from 'react'
import { Link } from 'react-router'
import { ChevronDownIcon, ChevronUpIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { KeyValue } from '@/components/key-value'
import { StatusLamp } from '@/components/status-lamp'
import {
  canFixInclude,
  canManage,
  componentFileLinks,
  failureText,
  itemWindow,
  ownershipInfo,
  statusInfo,
  truncateVersion,
  versionTitle,
  type EnvComponent,
} from '@/lib/env'

export interface EnvActionFailure {
  kind: string
  action: 'adopt' | 'release'
  error: unknown
}

function PathItems({ component }: { component: EnvComponent }) {
  const items = [
    { k: '配置根目录', v: component.config_root || null, mono: true },
    { k: '主配置', v: component.main_config || null, mono: true },
    { k: '站点清单', v: component.site_dir || null, mono: true },
  ].filter((item) => item.v)
  if (!items.length) return null
  return <KeyValue items={items} className="text-xs" />
}

/** 文件页入口：只做导航，配置的实际修改在文件页里完成（备份 + 再认证）。 */
function FileLinks({ component }: { component: EnvComponent }) {
  const links = componentFileLinks(component)
  if (!links.length) return null
  return (
    <div className="flex flex-wrap items-center gap-1.5" aria-label="在文件页打开">
      {links.map((link) => (
        <Button key={link.href} size="xs" variant="outline" asChild>
          <Link to={link.href}>{link.label}</Link>
        </Button>
      ))}
    </div>
  )
}

function ComponentItems({ items }: { items: EnvComponent['items'] }) {
  const { shown, more } = itemWindow(items)
  if (!shown.length) return null
  return (
    <div className="flex flex-col gap-1.5" aria-label="组件条目">
      {shown.map((item, index) => {
        const info = statusInfo(item && item.status)
        return (
          <div key={(item && item.name) || 'item-' + index} className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 text-sm">
            <span className="mono max-w-full truncate" title={item && item.name ? String(item.name) : undefined}>
              {item && item.name}
            </span>
            <StatusLamp tone={info.tone} label={info.label} className="text-xs" />
            {item && item.detail ? (
              <span className="min-w-0 flex-1 text-xs text-ink-3">{item.detail}</span>
            ) : null}
          </div>
        )
      })}
      {more > 0 ? <p className="text-xs text-ink-3">…还有 {more} 条</p> : null}
    </div>
  )
}

function Capabilities({ can, cannot }: { can?: string[]; cannot?: string[] }) {
  const canList = Array.isArray(can) ? can : []
  const cannotList = Array.isArray(cannot) ? cannot : []
  if (!canList.length && !cannotList.length) return null
  return (
    <div className="grid gap-3 sm:grid-cols-2">
      {canList.length ? (
        <section className="flex flex-col gap-1">
          <h3 className="text-xs font-semibold text-ok">能做</h3>
          <ul className="flex list-disc flex-col gap-0.5 pl-4 text-xs text-ink-2">
            {canList.map((text, index) => <li key={'can-' + index}>{text}</li>)}
          </ul>
        </section>
      ) : null}
      {cannotList.length ? (
        <section className="flex flex-col gap-1">
          <h3 className="text-xs font-semibold text-danger">不能做</h3>
          <ul className="flex list-disc flex-col gap-0.5 pl-4 text-xs text-ink-2">
            {cannotList.map((text, index) => <li key={'cannot-' + index}>{text}</li>)}
          </ul>
        </section>
      ) : null}
    </div>
  )
}

function ComponentNotes({ notes }: { notes?: string[] }) {
  const list = Array.isArray(notes) ? notes : []
  if (!list.length) return null
  return (
    <div className="flex flex-col gap-1 text-xs text-ink-3">
      {list.map((note, index) => <p key={'note-' + index}>{note}</p>)}
    </div>
  )
}

function FailureBanner({
  failure,
  fixable,
  busy,
  onFixInclude,
  onDismiss,
}: {
  failure: EnvActionFailure
  fixable: boolean
  busy: boolean
  onFixInclude: () => void
  onDismiss: () => void
}) {
  const text = failureText(failure.error)
  return (
    <Alert variant="destructive">
      <AlertTitle>{failure.action === 'release' ? '解除纳管失败' : '纳管失败'}</AlertTitle>
      <AlertDescription className="whitespace-pre-wrap break-words">{text}</AlertDescription>
      {fixable ? (
        <div className="mt-1.5">
          <Button size="xs" variant="outline" disabled={busy} onClick={onFixInclude}>
            自动添加 include 并纳管
          </Button>
        </div>
      ) : null}
      <AlertAction>
        <Button size="xs" variant="ghost" onClick={onDismiss}>关闭</Button>
      </AlertAction>
    </Alert>
  )
}

export function ComponentCard({
  component,
  busy,
  failure,
  onAdopt,
  onRelease,
  onFixInclude,
  onDismissFailure,
}: {
  component: EnvComponent
  busy: boolean
  failure: EnvActionFailure | null
  onAdopt: (component: EnvComponent) => void
  onRelease: (component: EnvComponent) => void
  onFixInclude: (component: EnvComponent) => void
  onDismissFailure: () => void
}) {
  const ownership = ownershipInfo(component)
  const truncated = truncateVersion(component.version)
  const fullVersion = versionTitle(component.version)
  const run = component.running === true
    ? { tone: 'ok' as const, label: '运行中' }
    : component.running === false
      ? { tone: 'off' as const, label: '已停止' }
      : null
  const manage = canManage(component)
  const fixable = canFixInclude(component, failure)
  const actionText = component.managed ? '解除纳管' : '纳管'
  const manageHint = component.kind === 'nginx' && component.present && !component.managed
    ? '面板启动时会自动接管 nginx；这里仅在自动接管失败后作为重试入口。'
    : !manage && component.present && !component.managed
      ? '面板不会自动改写该组件的配置；需要修改时可在文件页手动编辑。'
      : null

  return (
    <Card className="gap-3">
      <CardHeader>
        <CardTitle className="flex flex-wrap items-center gap-2">
          <span className="min-w-0 break-words">{component.label}</span>
          <Badge variant={ownership.tone}>{ownership.label}</Badge>
          {truncated ? (
            <Badge variant="outline" className="mono max-w-full truncate" title={fullVersion}>
              {truncated}
            </Badge>
          ) : null}
        </CardTitle>
        <CardAction>
          <div className="flex flex-wrap items-center justify-end gap-2">
            {run ? <StatusLamp tone={run.tone} label={run.label} /> : null}
            {manage ? (
              <Button
                size="sm"
                variant={component.managed ? 'danger' : 'default'}
                disabled={busy}
                onClick={() => (component.managed ? onRelease(component) : onAdopt(component))}
              >
                {busy ? (component.managed ? '解除中…' : '纳管中…') : actionText}
              </Button>
            ) : null}
          </div>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        {failure ? (
          <FailureBanner
            failure={failure}
            fixable={fixable}
            busy={busy}
            onFixInclude={() => onFixInclude(component)}
            onDismiss={onDismissFailure}
          />
        ) : null}
        {component.summary ? <p className="text-sm text-ink-2">{component.summary}</p> : null}
        <PathItems component={component} />
        <FileLinks component={component} />
        <ComponentItems items={component.items} />
        <Capabilities can={component.can} cannot={component.cannot} />
        <ComponentNotes notes={component.notes} />
        {manageHint ? <p className="text-xs text-ink-3">{manageHint}</p> : null}
      </CardContent>
    </Card>
  )
}

export function AbsentFold({ components }: { components: EnvComponent[] }) {
  const [open, setOpen] = useState(false)
  const list = Array.isArray(components) ? components : []
  if (!list.length) return null

  return (
    <Collapsible open={open} onOpenChange={setOpen}>
      <section className="flex flex-col gap-2" aria-label="未安装的组件">
        <div className="flex flex-wrap items-center gap-2 border-b border-border pb-1.5">
          <CollapsibleTrigger asChild>
            <Button variant="ghost" size="sm" className="-ml-2" aria-expanded={open}>
              {open ? <ChevronUpIcon data-icon="inline-start" /> : <ChevronDownIcon data-icon="inline-start" />}
              未安装（{list.length}）
            </Button>
          </CollapsibleTrigger>
          <div className="flex flex-wrap gap-1.5">
            {list.map((component, index) => (
              <Badge key={(component && component.kind) || 'absent-' + index} variant="outline">
                {component && component.label}
              </Badge>
            ))}
          </div>
          <span className="text-xs text-ink-3">装好后点「重新扫描」即可识别</span>
        </div>
        <CollapsibleContent>
          <div className="grid gap-2 min-[1024px]:grid-cols-2">
            {list.map((component, index) => (
              <div
                key={(component && component.kind) || 'row-' + index}
                className="flex flex-col gap-0.5 rounded-lg border border-border bg-card px-3 py-2"
              >
                <span className="text-sm font-medium">{component && component.label}</span>
                <span className="text-xs text-ink-3">{component && component.summary}</span>
              </div>
            ))}
          </div>
        </CollapsibleContent>
      </section>
    </Collapsible>
  )
}