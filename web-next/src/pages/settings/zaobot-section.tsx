/* 面板设置分段（F-09）：保留期、访问与总览快捷入口等非 Bot 设置。
 *
 * 判据来自 v1 `pages/settings/zaobot.js` 与 store：
 * - 按 section 分组，顺序与接口一致；只提交改过的键；
 * - int 带 min/max、text 带 max_len、choice 是下拉、bool 是开关；
 * - 前端校验不通过就停在字段上、不发请求；后端 400 原文必须可见；
 * - 成功后用返回体整体替换，toast「已保存」。 */

import { useRef, useState } from 'react'
import { Link } from 'react-router'
import { Loader2Icon, SaveIcon } from 'lucide-react'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { FieldGroup } from '@/components/ui/field'
import { Skeleton } from '@/components/ui/skeleton'
import { EmptyState } from '@/components/empty-state'
import { errorText } from '@/components/resource-view'
import { toast } from '@/lib/toast'
import {
  ZAOBOT_SAVED_TEXT,
  collectChanges,
  isDirty,
  panelGroups,
  useSaveSettings,
  useSettings,
  valueOf,
  type SettingItem,
} from '@/lib/settings'
import { SettingsField } from '@/components/settings/settings-field'

export function ZaoBotSection() {
  const query = useSettings()
  const save = useSaveSettings()
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  const [errors, setErrors] = useState<Record<string, string>>({})
  const saveGuard = useRef(false)

  const items = query.data ?? []
  const groups = panelGroups(items)
  const dirty = items.some((item) => isDirty(item, drafts))

  function setValue(item: SettingItem, value: string) {
    setDrafts((current) => ({ ...current, [item.key]: value }))
    setErrors((current) => {
      if (!current[item.key]) return current
      const next = { ...current }
      delete next[item.key]
      return next
    })
    if (save.error) save.reset()
  }

  async function submit() {
    if (saveGuard.current || save.isPending) return
    saveGuard.current = true
    try {
      const result = collectChanges(items, drafts)
      setErrors(result.errors)
      if (Object.keys(result.errors).length) return
      if (!Object.keys(result.values).length) return
      try {
        await save.mutateAsync(result.values)
        setDrafts({})
        setErrors({})
        toast.success(ZAOBOT_SAVED_TEXT)
      } catch {
        /* 保存失败：错误原文显示在下方，草稿保留 */
      }
    } finally {
      saveGuard.current = false
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="min-w-0 flex-1 basis-[260px] text-sm text-ink-3">
          这些设置保存后立即生效；保留期到点由维护任务清理旧数据，删除后不可恢复。
        </p>
        <Button
          size="sm"
          className="max-[639px]:w-full"
          disabled={!dirty || save.isPending}
          title={dirty ? undefined : '没有改动'}
          onClick={() => void submit()}
        >
          {save.isPending ? (
            <Loader2Icon data-icon="inline-start" className="animate-spin" />
          ) : (
            <SaveIcon data-icon="inline-start" />
          )}
          {save.isPending ? '保存中…' : '保存'}
        </Button>
      </div>

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>设置读取失败</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次的设置</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="xs" variant="outline" onClick={() => void query.refetch()}>重试</Button>
          </AlertAction>
        </Alert>
      ) : null}

      {save.error ? (
        <Alert variant="destructive">
          <AlertTitle>保存失败</AlertTitle>
          <AlertDescription className="whitespace-pre-wrap break-words">{errorText(save.error)}</AlertDescription>
        </Alert>
      ) : null}

      {query.isPending && !query.data ? (
        <Card className="gap-0 py-0">
          <CardContent className="flex flex-col gap-2 p-4">
            <Skeleton className="h-5 w-1/4" />
            <Skeleton className="h-4 w-full" />
            <Skeleton className="h-4 w-2/3" />
          </CardContent>
        </Card>
      ) : null}

      {query.data && groups.length === 0 ? (
        <Card className="gap-0 py-0">
          <CardContent className="p-4">
            <EmptyState title="没有可配置的设置。" body="接口没有返回任何设置项。" />
          </CardContent>
        </Card>
      ) : null}

      {groups.map((group) => (
        <Card key={group.section} className="gap-0 py-0">
          <CardHeader className="border-b p-4">
            <CardTitle>{group.section}</CardTitle>
          </CardHeader>
          <CardContent className="p-4">
            <FieldGroup className="gap-4">
              {group.items.map((item) => (
                <SettingsField
                  key={item.key}
                  item={item}
                  value={valueOf(item, drafts)}
                  error={errors[item.key]}
                  disabled={save.isPending}
                  onChange={(value) => setValue(item, value)}
                />
              ))}
            </FieldGroup>
          </CardContent>
        </Card>
      ))}

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>会话与安全</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 p-4 text-sm text-ink-2">
          <p>两步验证、登录会话与 IP 白名单在「设置 → 安全」；修改密码会踢掉所有其他设备的会话。</p>
          <div className="flex flex-wrap gap-2">
            <Button size="xs" variant="outline" asChild>
              <Link to="/settings?tab=security">去安全设置</Link>
            </Button>
            <Button size="xs" variant="ghost" asChild>
              <Link to="/apps">软件市场安装入口</Link>
            </Button>
          </div>
        </CardContent>
      </Card>
    </div>
  )
}