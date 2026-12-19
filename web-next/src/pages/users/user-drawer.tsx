/* 用户详情抽屉（M22-06）。
 *
 * 只显示 `/api/users/{name}` 与列表里的只读字段：UID / GID、GECOS、shell、
 * 家目录 metadata、所属组与 sudo/wheel 组成员标记。**不显示口令、密钥、
 * authorized_keys 或任何认证材料**；页面也不读取这些文件，后端只读
 * /etc/passwd 与 /etc/group。React 文本节点自动转义，没有 innerHTML。 */

import { LockIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { KeyValue } from '@/components/key-value'
import { SheetDrawer } from '@/components/sheet-drawer'
import { errorText } from '@/components/resource-view'
import {
  formatGecos,
  formatGroups,
  formatHome,
  formatId,
  formatMode,
  formatPrimaryGroup,
  formatShell,
  formatSudo,
  formatUserType,
  groupsOf,
  homeStatusLabel,
  useUser,
  userFlags,
  userName,
  type UserItem,
} from '@/lib/users'

function flagVariant(flag: string): 'danger' | 'warn' {
  return flag === 'UID 0' ? 'danger' : 'warn'
}

function DetailFields({ item }: { item: UserItem }) {
  const groups = groupsOf(item)
  const flags = userFlags(item)
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        <Badge variant={item.is_system === true ? 'muted' : 'neutral'}>{formatUserType(item)}</Badge>
        {item.sudo_member === true ? <Badge variant="warn">sudo/wheel</Badge> : null}
        {flags.map((flag) => (
          <Badge key={flag} variant={flagVariant(flag)}>{flag}</Badge>
        ))}
      </div>

      <KeyValue
        items={[
          { k: '用户名', v: userName(item) || '—', mono: true },
          { k: 'UID', v: formatId(item.uid), mono: true },
          { k: 'GID', v: formatId(item.gid), mono: true },
          { k: '主组', v: formatPrimaryGroup(item), mono: true },
          { k: 'GECOS', v: formatGecos(item) },
          { k: 'shell', v: formatShell(item), mono: true },
          { k: '家目录', v: formatHome(item), mono: true },
          { k: '家目录状态', v: homeStatusLabel(item) },
          {
            k: '家目录元数据',
            v: [
              'mode ' + formatMode(item.home_mode),
              'uid ' + formatId(item.home_uid),
              'gid ' + formatId(item.home_gid),
            ].join(' · '),
            mono: true,
          },
          {
            k: '账户类型',
            v: formatUserType(item) + '（按 UID < 1000 或 nologin/false 启发式，仅供参考）',
          },
          {
            k: 'sudo/wheel',
            v: formatSudo(item) + '；只表示组成员，不代表完整 sudo 权限',
          },
        ]}
      />

      <section className="flex min-w-0 flex-col gap-2">
        <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2">
          <h3 className="text-sm font-semibold text-ink-2">所属组</h3>
          <span className="text-xs text-ink-3">来自 /etc/group 的组成员关系</span>
        </div>
        {groups.length > 0 ? (
          <div className="flex min-w-0 flex-wrap gap-1.5" aria-label="所属组列表">
            {groups.map((group) => (
              <Badge key={group} variant="neutral" className="max-w-full">
                <span className="min-w-0 break-all">{group}</span>
              </Badge>
            ))}
          </div>
        ) : (
          <p className="text-sm text-ink-3">未在 /etc/group 中找到该用户的组（可能只有主组，或组文件不可读）。</p>
        )}
        <p className="min-w-0 break-words text-xs text-ink-3">共 {groups.length} 个组：{formatGroups(item)}</p>
      </section>

      <Alert>
        <LockIcon />
        <AlertTitle>只读详情</AlertTitle>
        <AlertDescription className="break-words">
          不读取 /etc/shadow、/etc/gshadow、/etc/sudoers、authorized_keys 或任何私钥，
          也不显示口令、密钥或令牌。sudo/wheel 仅表示组成员，不代表完整 sudo 权限。
          UID 0、重复用户名 / 重复 UID 等标记只按原样提示，面板不判断哪个账户是预期的。
        </AlertDescription>
      </Alert>
    </div>
  )
}

export function UserDrawer({
  name,
  fallback,
  onClose,
}: {
  name: string | null
  fallback: UserItem | null
  onClose: () => void
}) {
  const detail = useUser(name)
  const item = detail.data?.item ?? fallback
  const note = detail.data?.note

  if (!name) return null

  return (
    <SheetDrawer
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
      title={<span className="mono block truncate">{name}</span>}
      description="用户详情（只读）"
      meta={item ? formatUserType(item) + ' · UID ' + formatId(item.uid) : '只读账户字段'}
      widthClass="w-[560px] data-[side=right]:w-[560px]"
      bodyClassName="min-w-0"
    >
      {detail.isPending && !item ? (
        <div className="flex flex-col gap-2" role="status" aria-label="正在读取用户详情">
          {Array.from({ length: 8 }).map((_, index) => (
            <Skeleton key={index} className="h-5 w-full" />
          ))}
        </div>
      ) : null}

      {detail.isError ? (
        <Alert variant={item ? 'warning' : 'destructive'}>
          <AlertTitle>{item ? '详情刷新失败，显示的是列表中的数据' : '用户详情加载失败'}</AlertTitle>
          <AlertDescription className="break-words">{errorText(detail.error)}</AlertDescription>
        </Alert>
      ) : null}

      {note ? (
        <Alert variant="warning">
          <AlertTitle>账户附注</AlertTitle>
          <AlertDescription className="break-words">{note}</AlertDescription>
        </Alert>
      ) : null}

      {item ? <DetailFields item={item} /> : null}

      {!detail.isPending && !detail.isError && !item ? (
        <p className="text-sm text-ink-3">没有找到该用户的只读字段。</p>
      ) : null}
    </SheetDrawer>
  )
}
