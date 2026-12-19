/* 仓库页签：Docker 登录凭据管理 + daemon 镜像加速的只读展示。
 *
 * 凭据由面板调用 Docker 登录接口写入（docker login），不改写 daemon.json，
 * 也不与 App Store 的仓库配置联动。已保存的密码永不回显；输入框里的密码
 * 只随本次请求发送，关闭对话框即清空。 */

import { useEffect, useId, useRef, useState } from 'react'
import { useQueryClient, type UseQueryResult } from '@tanstack/react-query'
import { KeyRoundIcon, PlusIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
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
import { Skeleton } from '@/components/ui/skeleton'
import { EmptyState } from '@/components/empty-state'
import { KeyValue } from '@/components/key-value'
import { ResourceView } from '@/components/resource-view'
import { errorText, type DockerSettings } from '@/lib/containers'
import {
  createRegistry,
  logoutRegistry,
  registryCurrentPasswordError,
  registryHostError,
  registryPasswordError,
  registryTimeText,
  registryUsernameError,
  updateRegistry,
  type RegistriesResponse,
  type RegistryItem,
} from '@/lib/registries'
import { useServices } from '@/lib/services'
import { toast } from '@/lib/toast'
import { SectionCard } from './sections'

const SETTINGS_SKELETON = <Skeleton className="mx-4 my-4 h-24 w-auto" />
const LIST_SKELETON = (
  <div className="flex flex-col gap-2 p-4">
    {Array.from({ length: 2 }).map((_, index) => <Skeleton key={index} className="h-12 w-full" />)}
  </div>
)

type Editor = { mode: 'add' } | { mode: 'edit'; item: RegistryItem }

/* ============================================================
 * 添加 / 编辑仓库
 * ============================================================ */

function RegistryEditorDialog({
  editor,
  onClose,
  onSaved,
}: {
  editor: Editor | null
  onClose: () => void
  onSaved: (message: string) => void
}) {
  const { api } = useServices()
  const open = editor != null
  const item = editor?.mode === 'edit' ? editor.item : null
  const editing = item != null

  const [host, setHost] = useState('')
  const [username, setUsername] = useState('')
  const [errors, setErrors] = useState<{ host?: string; username?: string; password?: string; current?: string }>({})
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const passwordRef = useRef<HTMLInputElement>(null)
  const currentRef = useRef<HTMLInputElement>(null)
  const hostErrorId = useId()
  const usernameErrorId = useId()
  const passwordErrorId = useId()
  const currentErrorId = useId()

  function clearSecrets() {
    if (passwordRef.current) passwordRef.current.value = ''
    if (currentRef.current) currentRef.current.value = ''
  }

  useEffect(() => {
    if (!open) return
    setHost(item ? item.host : '')
    setUsername(item ? item.username : '')
    setErrors({})
    setError(null)
    setBusy(false)
    clearSecrets()
  }, [open, item])

  function close() {
    clearSecrets()
    onClose()
  }

  async function submit() {
    if (!open || busy) return
    const hostText = host.trim()
    const usernameText = username.trim()
    const password = passwordRef.current?.value ?? ''
    const current = currentRef.current?.value ?? ''
    const hostError = editing ? null : registryHostError(hostText)
    const usernameError = registryUsernameError(usernameText)
    const passwordError = editing ? null : registryPasswordError(password)
    const currentError = registryCurrentPasswordError(current)
    if (hostError || usernameError || passwordError || currentError) {
      setErrors({
        ...(hostError ? { host: hostError } : {}),
        ...(usernameError ? { username: usernameError } : {}),
        ...(passwordError ? { password: passwordError } : {}),
        ...(currentError ? { current: currentError } : {}),
      })
      return
    }

    setErrors({})
    setError(null)
    setBusy(true)
    try {
      if (item) {
        await updateRegistry(api, item.id, {
          username: usernameText,
          ...(password ? { password } : {}),
          current_password: current,
        })
        clearSecrets()
        onSaved('已更新仓库 ' + item.host)
      } else {
        await createRegistry(api, {
          host: hostText,
          username: usernameText,
          password,
          current_password: current,
        })
        clearSecrets()
        onSaved('已添加仓库 ' + hostText)
      }
    } catch (reason) {
      setError(errorText(reason))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !busy) close() }}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-md" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{editing ? '编辑仓库 ' + (item?.host ?? '') : '添加仓库'}</DialogTitle>
          <DialogDescription>
            登录凭据由面板写入 Docker（docker login）；不修改 daemon.json，也不影响 App Store。
          </DialogDescription>
        </DialogHeader>

        <FieldGroup className="gap-4">
          {editing ? (
            <KeyValue items={[{ k: '仓库地址', v: item?.host ?? '', mono: true }]} />
          ) : (
            <Field data-invalid={errors.host ? true : undefined}>
              <FieldLabel htmlFor="registry-host">仓库地址</FieldLabel>
              <FieldDescription>
                host 或 host:port，例如 registry.example.com:5000；不带 https:// 和路径。
              </FieldDescription>
              <Input
                id="registry-host"
                className="mono"
                autoFocus
                autoComplete="off"
                spellCheck={false}
                value={host}
                placeholder="registry.example.com"
                aria-invalid={Boolean(errors.host)}
                aria-describedby={errors.host ? hostErrorId : undefined}
                onChange={(event) => {
                  setHost(event.target.value)
                  setErrors((current) => ({ ...current, host: undefined }))
                  setError(null)
                }}
              />
              {errors.host ? <FieldError id={hostErrorId}>{errors.host}</FieldError> : null}
            </Field>
          )}

          <Field data-invalid={errors.username ? true : undefined}>
            <FieldLabel htmlFor="registry-username">用户名</FieldLabel>
            <Input
              id="registry-username"
              autoComplete="username"
              spellCheck={false}
              value={username}
              aria-invalid={Boolean(errors.username)}
              aria-describedby={errors.username ? usernameErrorId : undefined}
              onChange={(event) => {
                setUsername(event.target.value)
                setErrors((current) => ({ ...current, username: undefined }))
                setError(null)
              }}
            />
            {errors.username ? <FieldError id={usernameErrorId}>{errors.username}</FieldError> : null}
          </Field>

          <Field data-invalid={errors.password ? true : undefined}>
            <FieldLabel htmlFor="registry-password">{editing ? '新密码（可选）' : '仓库密码'}</FieldLabel>
            <Input
              id="registry-password"
              ref={passwordRef}
              type="password"
              autoComplete="new-password"
              spellCheck={false}
              aria-invalid={Boolean(errors.password)}
              aria-describedby={errors.password ? passwordErrorId : undefined}
              onChange={() => {
                setErrors((current) => ({ ...current, password: undefined }))
                setError(null)
              }}
            />
            <FieldDescription>
              {editing ? '留空保持现有密码；填写后替换。' : '只随本次请求发送，页面不会回显已保存的密码。'}
            </FieldDescription>
            {errors.password ? <FieldError id={passwordErrorId}>{errors.password}</FieldError> : null}
          </Field>

          <Field data-invalid={errors.current ? true : undefined}>
            <FieldLabel htmlFor="registry-current-password">当前密码</FieldLabel>
            <Input
              id="registry-current-password"
              ref={currentRef}
              type="password"
              autoComplete="current-password"
              spellCheck={false}
              aria-invalid={Boolean(errors.current)}
              aria-describedby={errors.current ? currentErrorId : undefined}
              onChange={() => {
                setErrors((current) => ({ ...current, current: undefined }))
                setError(null)
              }}
              onKeyDown={(event) => {
                if (event.key !== 'Enter') return
                event.preventDefault()
                void submit()
              }}
            />
            <FieldDescription>用于验证是你在操作，只随本次请求发送。</FieldDescription>
            {errors.current ? <FieldError id={currentErrorId}>{errors.current}</FieldError> : null}
          </Field>
        </FieldGroup>

        {error ? (
          <Alert variant="destructive">
            <AlertTitle>操作失败</AlertTitle>
            <AlertDescription className="break-words">{error}</AlertDescription>
          </Alert>
        ) : null}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={close}>取消</Button>
          <Button disabled={busy} onClick={() => void submit()}>
            {busy ? '保存中…' : editing ? '保存' : '添加'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ============================================================
 * 退出登录
 * ============================================================ */

function RegistryLogoutDialog({
  item,
  onClose,
  onDone,
}: {
  item: RegistryItem | null
  onClose: () => void
  onDone: (message: string) => void
}) {
  const { api } = useServices()
  const open = item != null
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const currentRef = useRef<HTMLInputElement>(null)
  const errorId = useId()

  function clearSecret() {
    if (currentRef.current) currentRef.current.value = ''
  }

  useEffect(() => {
    if (!open) return
    setError(null)
    setBusy(false)
    clearSecret()
  }, [open, item])

  function close() {
    clearSecret()
    onClose()
  }

  async function submit() {
    if (!item || busy) return
    const current = currentRef.current?.value ?? ''
    const invalid = registryCurrentPasswordError(current)
    if (invalid) {
      setError(invalid)
      return
    }
    setError(null)
    setBusy(true)
    try {
      await logoutRegistry(api, item.id, current)
      clearSecret()
      onDone('已退出仓库 ' + item.host)
    } catch (reason) {
      setError(errorText(reason))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(value) => { if (!value && !busy) close() }}>
      <DialogContent className="sm:max-w-sm" showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{item ? '退出仓库登录 ' + item.host : '退出仓库登录'}</DialogTitle>
          <DialogDescription>
            会从 Docker 凭据里移除这个仓库的登录；正在运行的容器不受影响，之后再拉取私有镜像需要重新登录。
          </DialogDescription>
        </DialogHeader>

        <Field data-invalid={error ? true : undefined}>
          <FieldLabel htmlFor="registry-logout-password">当前密码</FieldLabel>
          <Input
            id="registry-logout-password"
            ref={currentRef}
            type="password"
            autoComplete="current-password"
            spellCheck={false}
            autoFocus
            aria-invalid={Boolean(error)}
            aria-describedby={error ? errorId : undefined}
            onChange={() => setError(null)}
            onKeyDown={(event) => {
              if (event.key !== 'Enter') return
              event.preventDefault()
              void submit()
            }}
          />
          <FieldDescription>用于验证是你在操作，只随本次请求发送。</FieldDescription>
          {error ? <FieldError id={errorId}>{error}</FieldError> : null}
        </Field>

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={close}>取消</Button>
          <Button variant="destructive" disabled={busy} onClick={() => void submit()}>
            {busy ? '退出中…' : '退出登录'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/* ============================================================
 * 仓库页签
 * ============================================================ */

export function RegistriesTab({
  query,
  registries,
}: {
  query: UseQueryResult<DockerSettings>
  registries: UseQueryResult<RegistriesResponse>
}) {
  const queryClient = useQueryClient()
  const [editor, setEditor] = useState<Editor | null>(null)
  const [logoutTarget, setLogoutTarget] = useState<RegistryItem | null>(null)

  function refreshAll() {
    /* 登录/退出会改变 Docker 凭据与其他 Docker 查询的展示，整域失效。 */
    return queryClient.invalidateQueries({ queryKey: ['containers'], refetchType: 'all' })
  }

  async function saved(message: string) {
    setEditor(null)
    toast.success(message)
    await refreshAll()
  }

  async function loggedOut(message: string) {
    setLogoutTarget(null)
    toast.success(message)
    await refreshAll()
  }

  const items = registries.data && Array.isArray(registries.data.items) ? registries.data.items : []

  return (
    <div className="flex flex-col gap-4">
      <SectionCard
        title="已登录仓库"
        meta={registries.data ? items.length + ' 个' : undefined}
        hint="密码不会显示"
        actions={
          <Button size="sm" variant="outline" onClick={() => setEditor({ mode: 'add' })}>
            <PlusIcon data-icon="inline-start" />
            添加仓库
          </Button>
        }
      >
        <ResourceView query={registries} skeleton={LIST_SKELETON}>
          {(data) => {
            const list = Array.isArray(data.items) ? data.items : []
            if (!list.length) {
              return (
                <div className="p-4">
                  <EmptyState
                    icon={KeyRoundIcon}
                    title="还没有登录的仓库。"
                    body="添加后，拉取这个仓库的私有镜像时会使用这里的登录凭据。"
                  />
                </div>
              )
            }
            return (
              <ul className="divide-y divide-border" aria-label="已登录仓库">
                {list.map((item) => (
                  <li
                    key={String(item.id)}
                    className="flex flex-wrap items-center justify-between gap-3 px-4 py-3"
                  >
                    <div className="min-w-0">
                      <div className="mono truncate text-sm" title={item.host}>{item.host}</div>
                      <div className="text-xs text-ink-3">
                        用户名 <span className="mono">{item.username}</span>
                        <span aria-hidden="true"> · </span>
                        更新于 {registryTimeText(item.updated_at)}
                      </div>
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      <Button
                        size="sm"
                        variant="outline"
                        aria-label={'编辑仓库 ' + item.host}
                        onClick={() => setEditor({ mode: 'edit', item })}
                      >
                        编辑
                      </Button>
                      <Button
                        size="sm"
                        variant="outline"
                        aria-label={'退出登录 ' + item.host}
                        onClick={() => setLogoutTarget(item)}
                      >
                        退出登录
                      </Button>
                    </div>
                  </li>
                ))}
              </ul>
            )
          }}
        </ResourceView>
      </SectionCard>

      <SectionCard title="daemon 与镜像加速" meta="只读" hint="不写 daemon.json">
        <ResourceView query={query} skeleton={SETTINGS_SKELETON}>
          {(data) => {
            const mirrors = Array.isArray(data.registry_mirrors) ? data.registry_mirrors.filter(Boolean) : []
            return (
              <div className="flex flex-col gap-4 p-4">
                <KeyValue
                  items={[
                    { k: 'daemon 版本', v: data.version || null, mono: true },
                    { k: '配置文件', v: data.daemon_config || null, mono: true },
                  ]}
                />
                <div className="flex flex-col gap-2">
                  <span className="text-sm text-ink-3">镜像加速（registry-mirrors）</span>
                  {mirrors.length ? (
                    <div className="flex flex-wrap gap-1">
                      {mirrors.map((mirror) => (
                        <Badge key={mirror} variant="neutral" className="mono max-w-[44ch] truncate" title={mirror}>
                          {mirror}
                        </Badge>
                      ))}
                    </div>
                  ) : (
                    <div className="rounded-md border border-dashed border-border bg-muted/40 p-3">
                      <p className="text-sm font-medium">未上线</p>
                      <p className="text-xs text-ink-3">
                        还没有读到 registry-mirrors。配置镜像加速需要修改 daemon.json，后续任务单独做。
                      </p>
                    </div>
                  )}
                </div>
                <p className="text-xs text-ink-3">
                  这里只展示 daemon 已配置的镜像加速地址。上面的登录凭据由面板写入 Docker（docker login），
                  不会修改 daemon.json，也不与 App Store 的仓库配置联动。
                </p>
              </div>
            )
          }}
        </ResourceView>
      </SectionCard>

      <RegistryEditorDialog
        editor={editor}
        onClose={() => setEditor(null)}
        onSaved={(message) => void saved(message)}
      />
      <RegistryLogoutDialog
        item={logoutTarget}
        onClose={() => setLogoutTarget(null)}
        onDone={(message) => void loggedOut(message)}
      />
    </div>
  )
}