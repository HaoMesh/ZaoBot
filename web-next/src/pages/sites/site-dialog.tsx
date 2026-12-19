/* 新建 / 编辑站点对话框：按 kind 切换字段。
 *
 * 新建用 site_create（同名建站会被拒）；编辑一律用 site_apply（同名覆盖并备份）。
 * 「ZaoBot 站点目录」不显示：它的值永远取接口给的 root。
 * PHP 版本只来自 /sites/php-versions；列表为空时禁用提交，不猜默认版本。
 * 数据库（F-20）：仅 PHP 新建时显示，由 DatabasePicker 只读复用数据库页的数据模型。 */

import { useId } from 'react'
import { Link } from 'react-router'
import { Loader2Icon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Dialog,
  DialogContent,
  DialogDescription,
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
import { Skeleton } from '@/components/ui/skeleton'
import type { EditorState, PhpVersionsResponse } from '@/lib/sites'
import { configDir } from '@/lib/sites'
import type { Snippet } from '@/lib/site-ext'
import { DatabasePicker } from './database-picker'

const CREATE_DESC = '写配置 → 启用 → 校验 → 重载，任何一步失败都会自动回滚。'
const EDIT_DESC = '保存会先自动做一次只读预检：不动系统，站点根目录不存在这类问题会先报出来。'

export interface SiteDialogProps {
  editor: EditorState | null
  phpVersions?: PhpVersionsResponse
  phpVersionsLoading?: boolean
  phpVersionsError?: unknown
  onRetryPhpVersions?: () => void
  /** 概览编辑表单的片段多选（M16-05）。 */
  snippets?: Snippet[]
  snippetsLoading?: boolean
  snippetsError?: unknown
  onUpdate: (patch: Partial<EditorState>) => void
  onClose: () => void
  onSubmit: () => void
}

function versionsTitle(editor: EditorState): string {
  if (editor.mode === 'edit') return '编辑站点 ' + editor.domain
  if (editor.kind === 'proxy') return '新建反向代理'
  return '新建站点'
}

export function SiteDialog({
  editor,
  phpVersions,
  phpVersionsLoading,
  phpVersionsError,
  onRetryPhpVersions,
  snippets,
  snippetsLoading,
  snippetsError,
  onUpdate,
  onClose,
  onSubmit,
}: SiteDialogProps) {
  const prefix = useId()
  const domainId = prefix + '-domain'
  const remarkId = prefix + '-remark'
  const rootId = prefix + '-root'
  const listenId = prefix + '-listen'
  const phpId = prefix + '-php'
  const upstreamId = prefix + '-upstream'
  const sendHostId = prefix + '-send-host'
  const redirectTargetId = prefix + '-redirect-target'
  const redirectStatusId = prefix + '-redirect-status'
  const errorId = prefix + '-error'

  if (!editor) return null

  const editing = editor.mode === 'edit'
  const busy = Boolean(editor.phase)
  const external = editing && Boolean(editor.external)
  const locked = busy || external
  const loadingSpec = editor.phase === 'load'
  const configParent = external ? configDir(editor.site?.config_path) : null
  const configHref = configParent ? '/files?path=' + encodeURIComponent(configParent) : null
  const errors = editor.errors || {}
  const redirectEnabled = Boolean(editor.redirect)
  const spaAvailable = editor.kind === 'static' || editor.kind === 'html'
  const needsRoot = !redirectEnabled && (editor.kind === 'php' || editor.kind === 'html' || editor.kind === 'static')
  const isPhp = editor.kind === 'php'
  const isProxy = editor.kind === 'proxy'
  const isCreate = editor.mode === 'create'

  const options = phpVersions && Array.isArray(phpVersions.versions) ? phpVersions.versions : []
  const snippetOptions = Array.isArray(snippets) ? snippets.filter((item) => item && item.name) : []
  const selectedSnippets = Array.isArray(editor.snippets) ? editor.snippets : []
  const currentUnknown = Boolean(editor.phpVersion) && !options.some((item) => item.version === editor.phpVersion)
  const versionsEmpty = !phpVersionsLoading && !phpVersionsError && options.length === 0
  const phpMissing = isPhp && !redirectEnabled && !editor.phpVersion
  const submitBlocked = busy || external || Boolean(editor.specError) || (isPhp && !redirectEnabled && (phpMissing || (isCreate && versionsEmpty)))

  const content = (
    <>
        <DialogHeader>
          <DialogTitle>{versionsTitle(editor)}</DialogTitle>
          <DialogDescription className="sr-only">
            {editing ? '编辑已有站点的配置' : '创建一个新的 nginx 站点'}
          </DialogDescription>
        </DialogHeader>
        <p className="text-sm text-ink-3">{editing ? EDIT_DESC : CREATE_DESC}</p>

        {external ? (
          <Alert variant="warning">
            <AlertTitle>这是外部配置（没有 zaobot-meta）。</AlertTitle>
            <AlertDescription>面板只能启用/停用/删除；要结构化编辑请删除后重建。</AlertDescription>
            {configHref ? (
              <div className="mt-2">
                <Button asChild variant="outline" size="sm">
                  <Link to={configHref}>去文件页查看配置</Link>
                </Button>
              </div>
            ) : null}
          </Alert>
        ) : null}

        {loadingSpec ? (
          <div className="flex flex-col gap-2 py-2" aria-busy="true">
            <p className="text-sm text-ink-3">正在读取现有配置…</p>
            <Skeleton className="h-7 w-full" />
          </div>
        ) : (
          <FieldGroup>
            <div className="grid grid-cols-[minmax(0,1fr)_6.5rem] items-start gap-2">
              <Field data-invalid={errors.domain ? true : undefined}>
                <FieldLabel htmlFor={domainId}>
                  域名 {!editing ? <span className="text-danger" aria-hidden="true">*</span> : null}
                </FieldLabel>
                <Input
                  id={domainId}
                  className="mono"
                  value={editor.domain}
                  readOnly={editing}
                  disabled={busy}
                  autoComplete="off"
                  placeholder="example.com"
                  aria-invalid={Boolean(errors.domain)}
                  onChange={(event) => onUpdate({ domain: event.target.value })}
                />
                {errors.domain ? <FieldError>{errors.domain}</FieldError> : null}
              </Field>

              <Field data-invalid={errors.listen ? true : undefined}>
                <FieldLabel htmlFor={listenId}>端口</FieldLabel>
                <Input
                  id={listenId}
                  className="mono"
                  type="number"
                  min={1}
                  max={65535}
                  inputMode="numeric"
                  value={editor.listen}
                  disabled={locked}
                  aria-invalid={Boolean(errors.listen)}
                  onChange={(event) => onUpdate({ listen: event.target.value })}
                />
                <FieldDescription>缺省 80。</FieldDescription>
                {errors.listen ? <FieldError>{errors.listen}</FieldError> : null}
              </Field>
            </div>

            <Field>
              <FieldLabel htmlFor={remarkId}>备注</FieldLabel>
              <Input
                id={remarkId}
                value={editor.remark}
                disabled={locked}
                autoComplete="off"
                placeholder="例如：公司博客"
                onChange={(event) => onUpdate({ remark: event.target.value })}
              />
            </Field>

            {editing ? <Field>
              <label className="flex items-center gap-2 text-sm" htmlFor={prefix + '-redirect'}>
                <Checkbox
                  id={prefix + '-redirect'}
                  checked={redirectEnabled}
                  disabled={locked}
                  onCheckedChange={(value) => onUpdate({ redirect: value === true })}
                />
                启用整站重定向
              </label>
              <FieldDescription>
                所有普通请求返回 301/302；ACME 验证路径仍可用。站点原有类型、根目录与 PHP
                配置会保留，关闭后恢复。
              </FieldDescription>
            </Field> : null}

            {redirectEnabled ? (
              <>
                <Field data-invalid={errors.redirect ? true : undefined}>
                  <FieldLabel htmlFor={redirectTargetId}>
                    重定向目标 <span className="text-danger" aria-hidden="true">*</span>
                  </FieldLabel>
                  <Input
                    id={redirectTargetId}
                    className="mono"
                    value={editor.redirectTarget}
                    disabled={locked}
                    autoComplete="off"
                    placeholder="https://new.example.com/"
                    aria-invalid={Boolean(errors.redirect)}
                    onChange={(event) => onUpdate({ redirectTarget: event.target.value })}
                  />
                  <FieldDescription>
                    必须是绝对 http(s) 地址；不能含空白、引号、分号、花括号或 $。
                  </FieldDescription>
                  {errors.redirect ? <FieldError>{errors.redirect}</FieldError> : null}
                </Field>

                <Field>
                  <FieldLabel htmlFor={redirectStatusId}>重定向类型</FieldLabel>
                  <NativeSelect
                    id={redirectStatusId}
                    className="w-full max-[959px]:h-10"
                    value={editor.redirectStatus}
                    disabled={locked}
                    onChange={(event) => onUpdate({ redirectStatus: event.target.value === '302' ? '302' : '301' })}
                  >
                    <option value="301">301 永久</option>
                    <option value="302">302 临时</option>
                  </NativeSelect>
                </Field>

                <Alert>
                  <AlertTitle>重定向启用时，以下内容不会生效</AlertTitle>
                  <AlertDescription>
                    站点根目录、PHP/反代、WAF、片段与 SPA 回退都会被跳过；只保留监听、
                    域名、日志与 ACME 验证。关闭重定向后原有配置恢复生效。
                  </AlertDescription>
                </Alert>
              </>
            ) : null}

            {needsRoot ? (
              <Field data-invalid={errors.root ? true : undefined}>
                <FieldLabel htmlFor={rootId}>
                  站点根目录 <span className="text-danger" aria-hidden="true">*</span>
                </FieldLabel>
                <FieldDescription>
                  {editing && editor.domain
                    ? '必须已存在。剧本只写 nginx 配置，不替你建站点文件。'
                    : '默认 /var/www/域名；目录必须已存在，剧本不替你建站点文件。'}
                </FieldDescription>
                <Input
                  id={rootId}
                  className="mono"
                  value={editor.root}
                  disabled={locked}
                  autoFocus={editing}
                  placeholder={editor.domain ? '/var/www/' + editor.domain : '/var/www/example.com'}
                  aria-invalid={Boolean(errors.root)}
                  onChange={(event) => onUpdate({ root: event.target.value })}
                />
                {errors.root ? <FieldError>{errors.root}</FieldError> : null}
              </Field>
            ) : null}

            {spaAvailable && !redirectEnabled && !isCreate ? (
              <Field data-invalid={errors.spa ? true : undefined}>
                <label className="flex items-center gap-2 text-sm" htmlFor={prefix + '-spa'}>
                  <Checkbox
                    id={prefix + '-spa'}
                    checked={editor.spa}
                    disabled={locked}
                    onCheckedChange={(value) => onUpdate({ spa: value === true })}
                  />
                  SPA 回退到 index.html
                </label>
                <FieldDescription>
                  单页应用的伪静态：找不到的路径交给 <code className="mono">/index.html</code>，
                  而不是直接 404。PHP 站点已内置 <code className="mono">/index.php</code> 回退，无需开启。
                </FieldDescription>
                {errors.spa ? <FieldError>{errors.spa}</FieldError> : null}
              </Field>
            ) : null}

            {isPhp && !redirectEnabled ? (
              <Field data-invalid={errors.php ? true : undefined}>
                <FieldLabel htmlFor={phpId}>PHP 版本</FieldLabel>
                {phpVersionsLoading ? (
                  <p className="text-sm text-ink-3">正在读取 PHP-FPM 版本…</p>
                ) : phpVersionsError ? (
                  <div className="flex flex-col gap-2">
                    <p role="alert" className="text-sm text-danger">读取 PHP 版本失败：{String((phpVersionsError as { message?: unknown }).message || phpVersionsError)}</p>
                    {onRetryPhpVersions ? (
                      <Button type="button" variant="outline" size="sm" className="w-fit" onClick={onRetryPhpVersions}>
                        重试
                      </Button>
                    ) : null}
                  </div>
                ) : (
                  <NativeSelect
                    id={phpId}
                    className="w-full max-[959px]:h-10"
                    value={editor.phpVersion}
                    disabled={locked || (options.length === 0 && !currentUnknown)}
                    aria-invalid={Boolean(errors.php)}
                    onChange={(event) => onUpdate({ phpVersion: event.target.value })}
                  >
                    {options.length === 0 && !currentUnknown ? (
                      <option value="">未检测到 PHP-FPM</option>
                    ) : null}
                    {currentUnknown ? (
                      <option value={editor.phpVersion}>{editor.phpVersion}（当前）</option>
                    ) : null}
                    {options.map((item) => (
                      <option key={item.version} value={item.version}>
                        {item.version}
                        {item.fpm_running === false ? '（服务未运行）' : ''}
                      </option>
                    ))}
                  </NativeSelect>
                )}
                {versionsEmpty ? (
                  <p className="text-sm text-warn">
                    未检测到 PHP-FPM。读取 /etc/php 需要 root 权限，也可能这台机器没装 PHP；先确认后再建 PHP 站点。
                  </p>
                ) : null}
                {phpVersions && phpVersions.hint && !versionsEmpty ? (
                  <FieldDescription>{phpVersions.hint}</FieldDescription>
                ) : null}
                {editor.phpSocket ? (
                  <FieldDescription>
                    socket：<code className="mono break-all">{editor.phpSocket}</code>
                  </FieldDescription>
                ) : null}
                {!versionsEmpty && options.length > 0 ? (
                  <FieldDescription>版本来自本机 PHP-FPM 探测；提交后由剧本生成 fastcgi_pass。</FieldDescription>
                ) : null}
                <FieldDescription>
                  PHP 站点已内置 <code className="mono">try_files ... /index.php</code> 伪静态回退。
                </FieldDescription>
                {errors.php ? <FieldError>{errors.php}</FieldError> : null}
              </Field>
            ) : null}

            {isPhp && !redirectEnabled && !isCreate ? (
              <Field data-invalid={errors.rewrite ? true : undefined}>
                <FieldLabel htmlFor={prefix + '-rewrite'}>伪静态预设</FieldLabel>
                <NativeSelect
                  id={prefix + '-rewrite'}
                  className="w-full max-[959px]:h-10"
                  value={editor.rewrite}
                  disabled={locked}
                  aria-invalid={Boolean(errors.rewrite)}
                  onChange={(event) => onUpdate({ rewrite: event.target.value })}
                >
                  <option value="">无（默认 index.php 回退）</option>
                  <option value="wordpress">WordPress</option>
                  <option value="laravel">Laravel</option>
                  <option value="thinkphp">ThinkPHP</option>
                </NativeSelect>
                <FieldDescription>
                  固定模板，只影响 <code className="mono">location /</code> 的 try_files；
                  面板不接受任意 nginx 片段。
                </FieldDescription>
                {errors.rewrite ? <FieldError>{errors.rewrite}</FieldError> : null}
              </Field>
            ) : null}

            {isPhp && isCreate && !redirectEnabled ? (
              <DatabasePicker editor={editor} disabled={locked} onUpdate={onUpdate} />
            ) : null}

            {isProxy && !redirectEnabled ? (
              <>
                <Field data-invalid={errors.upstream ? true : undefined}>
                  <FieldLabel htmlFor={upstreamId}>
                    目标 <span className="text-danger" aria-hidden="true">*</span>
                  </FieldLabel>
                  <FieldDescription>只接受 host[:port]，例如 127.0.0.1:3000；不要写 http:// 或路径。</FieldDescription>
                  <Input
                    id={upstreamId}
                    className="mono"
                    value={editor.upstream}
                    disabled={locked}
                    autoComplete="off"
                    placeholder="127.0.0.1:3000"
                    aria-invalid={Boolean(errors.upstream)}
                    onChange={(event) => onUpdate({ upstream: event.target.value })}
                  />
                  {errors.upstream ? <FieldError>{errors.upstream}</FieldError> : null}
                </Field>

                <Field data-invalid={errors.send_host ? true : undefined}>
                  <FieldLabel htmlFor={sendHostId}>发送域名</FieldLabel>
                  <FieldDescription>
                    留空则把浏览器请求的 Host 原样转发；目标服务按域名分流时填写。
                  </FieldDescription>
                  <Input
                    id={sendHostId}
                    className="mono"
                    value={editor.sendHost}
                    disabled={locked}
                    autoComplete="off"
                    placeholder="$host"
                    aria-invalid={Boolean(errors.send_host)}
                    onChange={(event) => onUpdate({ sendHost: event.target.value })}
                  />
                  {errors.send_host ? <FieldError>{errors.send_host}</FieldError> : null}
                </Field>
              </>
            ) : null}

            {isCreate && !isPhp && !isProxy ? (
              <p className="text-sm text-ink-3">纯静态站点：只返回文件，不执行 PHP。</p>
            ) : null}
            {isCreate && !isProxy ? (
              <p className="text-xs text-ink-3">伪静态使用默认（PHP 为 index.php 回退）；创建后可在站点设置里修改。</p>
            ) : null}

            {editing && !redirectEnabled ? (
              <Field>
                <FieldLabel>片段</FieldLabel>
                <FieldDescription>
                  选中的片段会按顺序 include 进站点 server 块；保存后不自动重载，随本次站点保存一起生效。
                </FieldDescription>
                {snippetsLoading ? (
                  <p className="text-sm text-ink-3">正在读取片段…</p>
                ) : snippetsError ? (
                  <p className="text-sm text-danger">片段读取失败，本次保存会保留原有片段。</p>
                ) : snippetOptions.length === 0 ? (
                  <p className="text-sm text-ink-3">还没有片段；可在详情的「片段」页签新建。</p>
                ) : (
                  <div className="flex flex-col gap-1.5">
                    {snippetOptions.map((item) => {
                      const checked = selectedSnippets.includes(item.name)
                      return (
                        <label
                          key={item.name}
                          className="flex items-center gap-2 text-sm"
                          htmlFor={prefix + '-snippet-' + item.name}
                        >
                          <Checkbox
                            id={prefix + '-snippet-' + item.name}
                            checked={checked}
                            disabled={locked}
                            onCheckedChange={(value) => {
                              const next = value
                                ? [...selectedSnippets.filter((name) => name !== item.name), item.name]
                                : selectedSnippets.filter((name) => name !== item.name)
                              onUpdate({ snippets: next })
                            }}
                          />
                          <span className="mono">{item.name}</span>
                          {Array.isArray(item.used_by) && item.used_by.length ? (
                            <span className="text-xs text-ink-3">被 {item.used_by.length} 个站点引用</span>
                          ) : null}
                        </label>
                      )
                    })}
                  </div>
                )}
              </Field>
            ) : null}
          </FieldGroup>
        )}

        {editor.specError ? (
          <p role="alert" className="text-sm text-danger">{editor.specError}</p>
        ) : null}

        {editor.error ? (
          <p id={errorId} role="alert" className="text-sm text-danger">
            {editor.error}
          </p>
        ) : null}

        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
          <Button
            disabled={submitBlocked}
            title={
              external
                ? '外部配置只读，只能启用/停用/删除'
                : isCreate && isPhp && versionsEmpty
                  ? '未检测到 PHP-FPM'
                  : undefined
            }
            className="disabled:pointer-events-auto"
            onClick={onSubmit}
          >
            {busy && !loadingSpec ? (
              <>
                <Loader2Icon data-icon="inline-start" className="animate-spin" />
                {editing ? '预演中…' : '创建中…'}
              </>
            ) : '保存'}
          </Button>
        </div>
    </>
  )

  return (
    <Dialog open onOpenChange={(value) => { if (!value && !busy) onClose() }}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-lg" showCloseButton={false}>
        {content}
      </DialogContent>
    </Dialog>
  )
}