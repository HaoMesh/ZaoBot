/* 设置 → API（ADR-044）：公开 API Key 的列表、创建、一次性明文与撤销。
 *
 * 红线：
 * - 明文只在创建响应里出现一次；只存在一次性弹窗的 React state，
 *   关闭即清空，不进 toast / URL / localStorage / sessionStorage。
 * - 创建需要当前密码（走全局 reauth 对话框）；列表不做乐观更新。
 * - 撤销是软删除；列表保留已撤销行，只有有效 Key 能点「撤销」。
 * - API Key 自己不能访问本页接口，本页始终使用浏览器会话。 */

import { useEffect, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  AlertTriangleIcon,
  BanIcon,
  CheckIcon,
  CopyIcon,
  KeyRoundIcon,
  Loader2Icon,
  PlusIcon,
  RefreshCwIcon,
} from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Checkbox } from '@/components/ui/checkbox'
import { CodeBlock, CodeBlockContent, CodeBlockHeader, CodeBlockTitle } from '@/components/ui/code-block'
import { DataTable, type DataColumn } from '@/components/data-table'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { EmptyState } from '@/components/empty-state'
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { errorText } from '@/components/resource-view'
import { useConfirm } from '@/components/confirm-dialog'
import { formatTimestamp } from '@/lib/env'
import {
  API_KEYS_QUERY_KEY,
  API_KEY_EXPIRY_DAYS,
  API_KEY_NAME_MAX,
  API_KEY_SCOPES,
  API_KEY_SCOPE_LABELS,
  API_KEY_SCOPE_SHORT,
  apiKeyPrefixText,
  apiKeyStatus,
  createApiKey,
  expiryText,
  lastUsedText,
  revokeApiKey,
  useApiKeys,
  DEFAULT_API_KEY_EXPIRY_DAYS,
  type ApiKey,
  type ApiKeyScope,
  type CreateApiKeyResult,
} from '@/lib/api-keys'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'

const EXPIRY_LABELS: Record<number, string> = {
  0: '永不过期',
  30: '30 天',
  90: '90 天（默认）',
  365: '365 天',
}

/* ---------------- 创建 ---------------- */

function CreateApiKeyDialog({
  open,
  onOpenChange,
  onCreated,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onCreated: (result: CreateApiKeyResult) => void
}) {
  const { api, reauth } = useServices()
  const [name, setName] = useState('')
  const [scopes, setScopes] = useState<ApiKeyScope[]>(['read'])
  const [expiry, setExpiry] = useState(String(DEFAULT_API_KEY_EXPIRY_DAYS))
  const [fieldError, setFieldError] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (open) return
    setName('')
    setScopes(['read'])
    setExpiry(String(DEFAULT_API_KEY_EXPIRY_DAYS))
    setFieldError(null)
    setError(null)
    setBusy(false)
  }, [open])

  function toggleScope(scope: ApiKeyScope, checked: boolean) {
    setScopes((current) => {
      if (checked) return current.includes(scope) ? current : [...current, scope]
      return current.filter((item) => item !== scope)
    })
    setFieldError(null)
  }

  async function submit() {
    if (busy) return
    const trimmed = name.trim()
    if (!trimmed) {
      setFieldError('请填写名称（1-64 个字符）。')
      return
    }
    if (trimmed.length > API_KEY_NAME_MAX) {
      setFieldError('名称最多 ' + API_KEY_NAME_MAX + ' 个字符。')
      return
    }
    if (scopes.length === 0) {
      setFieldError('至少选择一个作用域。')
      return
    }
    setFieldError(null)
    setError(null)
    const password = await reauth.ask({
      title: '创建 API Key？',
      description:
        '创建后明文只显示一次，面板只保存哈希。需要验证当前密码；密码只用于这一次请求。',
    })
    if (password == null) return
    setBusy(true)
    try {
      const result = await createApiKey(api, {
        name: trimmed,
        scopes,
        expires_in_days: Number(expiry),
        password,
      })
      onCreated(result)
      onOpenChange(false)
    } catch (reason) {
      setError(errorText(reason))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (!value && busy) return
        onOpenChange(value)
      }}
    >
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!busy}>
        <form
          className="flex flex-col gap-4"
          onSubmit={(event) => {
            event.preventDefault()
            void submit()
          }}
        >
          <DialogHeader>
            <DialogTitle>创建 API Key</DialogTitle>
            <DialogDescription>
              给 Bot、CLI 或 MCP 使用的长期凭证。作用域决定它能做什么；有效期到期自动失效。
            </DialogDescription>
          </DialogHeader>

          <FieldGroup className="gap-4">
            <Field data-invalid={fieldError ? true : undefined}>
              <FieldLabel htmlFor="api-key-name">名称</FieldLabel>
              <Input
                id="api-key-name"
                value={name}
                disabled={busy}
                autoComplete="off"
                maxLength={API_KEY_NAME_MAX}
                placeholder="例如：CI Bot"
                aria-invalid={fieldError ? true : undefined}
                onChange={(event) => {
                  setName(event.target.value)
                  setFieldError(null)
                }}
              />
              <FieldDescription>1-64 个字符，用于在列表与审计里识别这把 Key。</FieldDescription>
            </Field>

            <Field>
              <span className="text-sm font-medium">作用域</span>
              <div className="flex flex-col gap-2">
                {API_KEY_SCOPES.map((scope) => (
                  <label
                    key={scope}
                    className="flex cursor-pointer items-start gap-2.5 rounded-md border border-border p-2.5 transition-colors hover:bg-muted/50"
                  >
                    <Checkbox
                      checked={scopes.includes(scope)}
                      disabled={busy}
                      aria-label={scope}
                      className="mt-0.5"
                      onCheckedChange={(checked) => toggleScope(scope, checked === true)}
                    />
                    <span className="flex min-w-0 flex-col gap-0.5 text-sm">
                      <span className="font-medium">
                        {API_KEY_SCOPE_SHORT[scope]}{' '}
                        <span className="mono text-xs font-normal text-ink-3">{scope}</span>
                      </span>
                      <span className="text-xs leading-normal text-ink-3">
                        {API_KEY_SCOPE_LABELS[scope]}
                      </span>
                    </span>
                  </label>
                ))}
              </div>
              <FieldDescription>
                至少选择一个。read 只读白名单；backups 只允许触发站点备份与数据库导出；
                propose 只能创建待人工批准的提案，不能执行、批准或拒绝；execute 额外允许通过
                MCP 执行低风险剧本（非 danger、无敏感参数、无需再认证）。批准/拒绝永远只由人在面板完成。
              </FieldDescription>
            </Field>

            <Field>
              <FieldLabel htmlFor="api-key-expiry">有效期</FieldLabel>
              <NativeSelect
                id="api-key-expiry"
                className="w-full max-[959px]:h-10"
                value={expiry}
                disabled={busy}
                onChange={(event) => setExpiry(event.target.value)}
              >
                {API_KEY_EXPIRY_DAYS.map((days) => (
                  <option key={days} value={String(days)}>
                    {EXPIRY_LABELS[days]}
                  </option>
                ))}
              </NativeSelect>
              <FieldDescription>到期后 Key 自动失效；永不过期仅建议在可信环境使用。</FieldDescription>
            </Field>

            {fieldError ? <FieldError>{fieldError}</FieldError> : null}
          </FieldGroup>

          {error ? (
            <Alert variant="destructive">
              <AlertTitle>创建失败</AlertTitle>
              <AlertDescription className="break-words">{error}</AlertDescription>
            </Alert>
          ) : null}

          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>
              取消
            </Button>
            <Button type="submit" disabled={busy || scopes.length === 0}>
              {busy ? (
                <Loader2Icon data-icon="inline-start" className="animate-spin" />
              ) : (
                <PlusIcon data-icon="inline-start" />
              )}
              {busy ? '创建中…' : '创建 Key'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 一次性明文 ---------------- */

function CopyKeyButton({ value }: { value: string }) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle')

  useEffect(() => {
    if (state !== 'copied') return undefined
    const timer = window.setTimeout(() => setState('idle'), 2000)
    return () => window.clearTimeout(timer)
  }, [state])

  async function copy() {
    try {
      if (!navigator.clipboard || typeof navigator.clipboard.writeText !== 'function') {
        setState('failed')
        return
      }
      await navigator.clipboard.writeText(value)
      setState('copied')
    } catch {
      setState('failed')
    }
  }

  return (
    <div className="flex flex-wrap items-center gap-2">
      <Button type="button" size="sm" variant="outline" onClick={() => void copy()}>
        {state === 'copied' ? (
          <CheckIcon data-icon="inline-start" />
        ) : (
          <CopyIcon data-icon="inline-start" />
        )}
        {state === 'copied' ? '已复制' : '复制 Key'}
      </Button>
      {state === 'failed' ? (
        <span className="text-xs text-danger" role="status">
          复制失败，请手动选择上面的 Key 复制。
        </span>
      ) : null}
    </div>
  )
}

function OneTimeKeyDialog({
  result,
  onOpenChange,
}: {
  result: CreateApiKeyResult | null
  onOpenChange: (open: boolean) => void
}) {
  return (
    <Dialog open={result != null} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>
            {result?.item.name ? 'API Key「' + result.item.name + '」已创建' : 'API Key 已创建'}
          </DialogTitle>
          <DialogDescription>
            这是唯一一次显示明文。请立即复制并保存到安全的地方。
          </DialogDescription>
        </DialogHeader>

        {result ? (
          <div className="flex flex-col gap-3">
            <Alert variant="warning">
              <AlertTriangleIcon />
              <AlertTitle>关闭后无法再次查看</AlertTitle>
              <AlertDescription className="flex flex-col gap-1">
                <span>面板只保存哈希，关闭后列表只显示前缀，无法找回明文。</span>
                <span>泄露后立即撤销这把 Key；不要把 Key 放进 URL、查询参数、日志或聊天记录。</span>
              </AlertDescription>
            </Alert>

            <CodeBlock>
              <CodeBlockHeader>
                <CodeBlockTitle>完整 Key（仅此一次）</CodeBlockTitle>
              </CodeBlockHeader>
              <CodeBlockContent wrap className="text-xs" data-testid="api-key-plaintext">
                {result.key}
              </CodeBlockContent>
            </CodeBlock>

            <CopyKeyButton value={result.key} />
            <p className="text-xs text-ink-3">
              前缀 {apiKeyPrefixText(result.item.prefix)}；之后只能凭记录里的这把 Key 调用。
            </p>
          </div>
        ) : null}

        <DialogFooter>
          <Button onClick={() => onOpenChange(false)}>我已保存，关闭</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ---------------- 页面 ---------------- */

export function ApiSection() {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const query = useApiKeys(true)
  const { confirm, dialog: confirmDialog } = useConfirm()
  const [createOpen, setCreateOpen] = useState(false)
  const [created, setCreated] = useState<CreateApiKeyResult | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [busyId, setBusyId] = useState<string | null>(null)

  const items = query.data?.items ?? []
  const activeCount = items.filter((item) => apiKeyStatus(item) === 'active').length

  async function refresh() {
    setActionError(null)
    await query.refetch()
  }

  async function revoke(item: ApiKey) {
    if (busyId) return
    setActionError(null)
    const label = item.name || apiKeyPrefixText(item.prefix)
    const approved = await confirm({
      tone: 'danger',
      title: '撤销 API Key「' + label + '」？',
      body: (
        <div className="flex flex-col gap-1">
          <p>
            前缀 <code className="mono break-all">{apiKeyPrefixText(item.prefix)}</code>{' '}
            的 Key 将立即失效；使用它的 Bot/CLI 下一次请求就会被拒绝。
          </p>
          <p>撤销是软删除：列表保留这条记录用于审计，但无法恢复为可用状态。</p>
        </div>
      ),
      confirmLabel: '撤销 Key',
    })
    if (!approved) return

    setBusyId(item.id)
    try {
      await revokeApiKey(api, item.id)
      toast.success('已撤销 API Key「' + label + '」')
      await queryClient.invalidateQueries({ queryKey: API_KEYS_QUERY_KEY })
    } catch (reason) {
      setActionError(errorText(reason))
    } finally {
      setBusyId(null)
    }
  }

  const columns: Array<DataColumn<ApiKey>> = [
    {
      key: 'name',
      title: '名称',
      truncate: 'short',
      render: (row) => <span className="font-medium">{row.name || '未命名'}</span>,
      titleValue: (row) => row.name,
    },
    {
      key: 'prefix',
      title: '前缀',
      mono: true,
      render: (row) => <span className="text-xs">{apiKeyPrefixText(row.prefix)}</span>,
      titleValue: (row) => apiKeyPrefixText(row.prefix),
    },
    {
      key: 'scopes',
      title: '作用域',
      render: (row) =>
        row.scopes.length ? (
          <span className="flex flex-wrap items-center gap-1">
            {row.scopes.map((scope) => (
              <Badge key={scope} variant="neutral" title={API_KEY_SCOPE_LABELS[scope]}>
                {API_KEY_SCOPE_SHORT[scope]}
              </Badge>
            ))}
          </span>
        ) : (
          <span className="text-ink-3">—</span>
        ),
    },
    {
      key: 'created',
      title: '创建',
      render: (row) => (
        <span className="flex flex-col leading-tight">
          <span className="text-xs">{formatTimestamp(row.created_at)}</span>
          {row.created_by ? <span className="text-[11px] text-ink-3">{row.created_by}</span> : null}
        </span>
      ),
    },
    {
      key: 'last_used',
      title: '最近使用',
      truncate: true,
      render: (row) => lastUsedText(row.last_used_at, row.last_used_ip),
      titleValue: (row) => lastUsedText(row.last_used_at, row.last_used_ip),
    },
    {
      key: 'expiry',
      title: '有效期',
      render: (row) => expiryText(row.expires_at),
    },
    {
      key: 'status',
      title: '状态',
      render: (row) => {
        const status = apiKeyStatus(row)
        if (status === 'revoked') return <Badge variant="muted">已撤销</Badge>
        if (status === 'expired') return <Badge variant="warn">已过期</Badge>
        return <Badge variant="ok">有效</Badge>
      },
    },
    {
      key: 'actions',
      title: '操作',
      className: 'w-[120px]',
      render: (row) => {
        if (apiKeyStatus(row) !== 'active') return <span className="text-ink-3">—</span>
        return (
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={busyId != null}
            onClick={() => void revoke(row)}
          >
            {busyId === row.id ? (
              <Loader2Icon data-icon="inline-start" className="animate-spin" />
            ) : (
              <BanIcon data-icon="inline-start" />
            )}
            {busyId === row.id ? '撤销中…' : '撤销'}
          </Button>
        )
      },
    },
  ]

  return (
    <div className="flex flex-col gap-4">
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle className="flex flex-wrap items-center justify-between gap-2">
            <span>API Key</span>
            <span className="flex flex-wrap gap-2">
              <Button
                size="sm"
                variant="outline"
                disabled={query.isFetching || busyId != null}
                onClick={() => void refresh()}
              >
                <RefreshCwIcon
                  data-icon="inline-start"
                  className={query.isFetching ? 'animate-spin' : undefined}
                />
                刷新
              </Button>
              <Button size="sm" onClick={() => setCreateOpen(true)}>
                <PlusIcon data-icon="inline-start" />
                创建 API Key
              </Button>
            </span>
          </CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <p className="text-sm text-ink-2">
            {items.length
              ? '共 ' + items.length + ' 把，' + activeCount + ' 把有效。'
              : '供 Bot、CLI 或 MCP 调用的长期凭证。'}
            明文只在创建时显示一次，服务端只保存哈希。
          </p>
          {actionError ? (
            <Alert variant="destructive">
              <AlertTitle>操作失败</AlertTitle>
              <AlertDescription className="break-words">{actionError}</AlertDescription>
            </Alert>
          ) : null}
        </CardContent>
      </Card>

      {query.isPending && !query.data ? <Skeleton className="h-48 w-full" /> : null}

      {query.isError && !query.data ? (
        <Alert variant="destructive">
          <AlertTitle>读取 API Key 列表失败</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <Button size="sm" variant="outline" className="mt-2" onClick={() => void refresh()}>
            重试
          </Button>
        </Alert>
      ) : null}

      {query.isError && query.data ? (
        <Alert variant="warning">
          <AlertTitle>刷新失败，显示的是上次清单</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
        </Alert>
      ) : null}

      {query.data ? (
        items.length ? (
          <DataTable
            columns={columns}
            rows={items}
            rowKey={(row) => row.id}
            rowClassName={(row) => (apiKeyStatus(row) === 'revoked' ? 'opacity-60' : undefined)}
            minWidth={920}
            refreshing={query.isFetching || Boolean(busyId)}
            empty="还没有 API Key"
          />
        ) : (
          <EmptyState
            icon={KeyRoundIcon}
            title="还没有 API Key"
            body="创建一把带作用域和有效期的 Key，供 Bot、CLI 或 MCP 调用面板 API；明文只显示一次。"
            action={<Button onClick={() => setCreateOpen(true)}>创建第一把 Key</Button>}
          />
        )
      ) : null}

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>安全边界</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 p-4 text-sm text-ink-2">
          <p>服务端只保存整把 Key 的 SHA-256 哈希；列表、审计与日志都不会返回明文或哈希。</p>
          <p>明文只在创建成功时出现一次；关闭弹窗后无法再次查看。</p>
          <p>
            作用域只授予 read / backups / propose / execute 白名单；propose 只能通过 MCP 创建待人工批准的
            提案，不能执行、批准或拒绝；execute 只能执行非 danger、无敏感参数、无需再认证的低风险剧本，
            批准与拒绝仍只由人在面板完成；Key 不能访问设置、文件、日志、终端，也不能管理 API Key 本身。
          </p>
          <p>创建需要当前密码；撤销立即生效（下一次请求就 401），并保留已撤销记录用于审计。</p>
          <p>不要把 Key 放进 URL、查询参数、日志或聊天；泄露后立即撤销。</p>
        </CardContent>
      </Card>

      <CreateApiKeyDialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        onCreated={(result) => {
          setCreated(result)
          toast.success(
            '已创建 API Key' + (result.item.name ? '「' + result.item.name + '」' : ''),
          )
          void queryClient.invalidateQueries({ queryKey: API_KEYS_QUERY_KEY })
        }}
      />
      <OneTimeKeyDialog
        result={created}
        onOpenChange={(open) => {
          if (!open) setCreated(null)
        }}
      />
      {confirmDialog}
    </div>
  )
}
