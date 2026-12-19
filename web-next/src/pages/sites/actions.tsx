/* 站点行与详情页共用的动作与展示件。
 *
 * 规则照抄 v1 SiteActions.js：
 * - 状态灯判据与按钮互斥共用 site.enabled。
 * - listen 是原始文本数组，照原样显示，不猜端口等价。
 * - 域名链接带「+N 别名」；数量只数主域名之外的项。
 * - 启用/停用由 siteAction 一个三元表达式决定，永远只出现一个。
 * - 显式 enabled_is_symlink=false（启用项是普通文件）时，停用、删除与编辑禁用并说明：
 *   剧本只处理软链，面板也不删宿主的普通文件；旧接口缺字段时不误判。
 *   编辑走 site_apply，会先写配置再建软链，同样会在普通文件上失败，只能去文件页手动编辑。
 * - config_is_symlink=true（配置文件本身是软链）时，编辑、启停、删除全部禁用：
 *   site_write 的 rename 会把软链替换成普通文件，启停删的 check_conf 则要求普通文件；
 *   只能去文件页手动处理。旧接口缺字段不拦截。
 * - 未纳管时写按钮 disabled 并给同一句原因，不隐藏。
 * - Strict CSP：DropdownMenu 必须 modal={false}。 */

import { Link } from 'react-router'
import { Loader2Icon, MoreHorizontalIcon } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { StatusLamp } from '@/components/status-lamp'
import { aliasCount, siteAction, type Site } from '@/lib/sites'

/** 启用目录里的同名条目是普通文件（不是面板建的软链）时的统一说明。
 * 停用与删除剧本只处理软链，点下去必然失败；面板也不该删宿主的普通文件。 */
export const ENABLED_FILE_NOTICE = '启用目录里是普通文件，面板不会删除；请到文件页手动处理'

/** 编辑走 site_apply：先写配置、再建软链。启用项是普通文件时 symlink 步骤必然失败，
 * 面板不改写宿主的普通文件，所以结构化编辑也应禁用，改去文件页手动编辑。 */
export const ENABLED_FILE_EDIT_NOTICE = '启用目录里是普通文件，面板的结构化编辑会失败；请到文件页手动编辑'

/** 配置文件本身是软链时的统一说明。site_write 的 rename 会把它替换成普通文件，
 * 启停/删除的 check_conf 也要求普通文件，所以结构化操作一律不可用。 */
export const CONFIG_SYMLINK_NOTICE = '配置文件是软链，面板的结构化操作会失败；请到文件页手动处理'

/** 只有后端明确说「启用项是普通文件」时才拦截；旧接口缺字段不误判。 */
function enabledFileIsPlain(site: Site | null | undefined): boolean {
  return Boolean(site && site.enabled === true && site.enabled_is_symlink === false)
}

/** 只有后端明确说「配置文件是软链」时才拦截；旧接口缺字段不误判。 */
function configIsSymlink(site: Site | null | undefined): boolean {
  return Boolean(site && site.config_is_symlink === true)
}

export function SiteStatus({ site, containerMissing }: { site: Site; containerMissing?: boolean }) {
  const enabled = Boolean(site && site.enabled)
  const plainEnabledFile = enabledFileIsPlain(site)
  const configSymlink = configIsSymlink(site)
  return (
    <span className="flex min-w-0 flex-wrap items-center gap-1.5 whitespace-nowrap">
      <StatusLamp tone={enabled ? 'ok' : 'off'} label={enabled ? '已启用' : '未启用'} />
      {configSymlink ? (
        <Badge variant="warn" className="shrink-0" title={CONFIG_SYMLINK_NOTICE}>
          配置是软链
        </Badge>
      ) : null}
      {plainEnabledFile ? (
        <Badge variant="warn" className="shrink-0" title={ENABLED_FILE_NOTICE}>
          启用文件非软链
        </Badge>
      ) : null}
      {containerMissing ? (
        <Badge variant="warn" title="上游容器不在 /api/containers 列表里：站点的目标可能已经不可达。">
          上游容器不存在
        </Badge>
      ) : null}
    </span>
  )
}

export function ListenCodes({ listen }: { listen?: string[] }) {
  const list = Array.isArray(listen) ? listen : []
  if (!list.length) return <span className="text-ink-3">—</span>
  return (
    <span className="flex items-center gap-1 whitespace-nowrap">
      {list.map((item, index) => (
        <code key={index} className="mono rounded bg-muted px-1 py-0.5 text-xs">
          {String(item)}
        </code>
      ))}
    </span>
  )
}

export function DomainCell({ site }: { site: Site }) {
  const aliases = aliasCount(site)
  const names = Array.isArray(site.server_names) ? site.server_names : []
  const container = site.container && site.container.name ? site.container.name : ''
  return (
    <span className="flex min-w-0 flex-col gap-1">
      <span className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        <Link
          to={'/sites/' + encodeURIComponent(site.domain)}
          className="mono min-w-0 truncate font-medium text-primary underline-offset-4 hover:underline"
          title={site.domain}
        >
          {site.domain}
        </Link>
        {aliases ? (
          <Badge variant="neutral" className="mono shrink-0" title={names.join('、')}>
            +{aliases} 别名
          </Badge>
        ) : null}
        {site.origin === 'docker' && container ? (
          <Badge variant="neutral" asChild className="shrink-0 max-w-[14rem]">
            <Link
              to="/containers?tab=containers"
              title={'来自容器 ' + container + '；点击去 Docker 页'}
              className="min-w-0 truncate hover:underline"
            >
              来自容器 <span className="mono truncate">{container}</span>
            </Link>
          </Badge>
        ) : null}
        {site.created_by_zaobot ? (
          <Badge variant="neutral" className="shrink-0" title="由面板创建">
            面板创建
          </Badge>
        ) : null}
      </span>
      {site.remark ? (
        <span className="min-w-0 truncate text-xs text-ink-3" title={site.remark}>
          {site.remark}
        </span>
      ) : null}
    </span>
  )
}

export interface SiteBusy {
  key: string
  domain: string
  action: 'enable' | 'disable' | 'delete'
}

export interface SiteActionsProps {
  site: Site
  gateReason: string | null
  busy: SiteBusy | null
  /** 列表行传详情地址；详情页本身不传，避免出现指向当前页的「详情」。 */
  detailHref?: string
  onEnable: (site: Site) => void
  onDisable: (site: Site) => void
  onEdit: (site: Site) => void
  onRemove: (site: Site) => void
}

export function SiteActions({
  site,
  gateReason,
  busy,
  detailHref,
  onEnable,
  onDisable,
  onEdit,
  onRemove,
}: SiteActionsProps) {
  const action = siteAction(site)
  const plainEnabledFile = enabledFileIsPlain(site)
  const configSymlink = configIsSymlink(site)
  const actionBusy = Boolean(busy && busy.domain === site.domain && busy.action === action)
  const otherBusy = Boolean(busy)
  const reason = gateReason || (otherBusy && !actionBusy ? '另一个操作正在进行。' : undefined)
  /* 普通文件的停用与删除都会失败（剧本要求启用项是软链）：禁用并说明原因。
   * 编辑同样走 site_apply，失败点一样；普通文件时用编辑提示覆盖 gateReason/busy 文案。
   * 配置文件本身是软链时三条路都走不通，用一句统一说明覆盖其它原因。 */
  const actionReason = configSymlink
    ? CONFIG_SYMLINK_NOTICE
    : plainEnabledFile
      ? ENABLED_FILE_NOTICE
      : reason
  const editReason = configSymlink
    ? CONFIG_SYMLINK_NOTICE
    : plainEnabledFile
      ? ENABLED_FILE_EDIT_NOTICE
      : gateReason || (otherBusy ? '另一个操作正在进行。' : undefined)
  const enable = action === 'enable'

  return (
    <div className="flex flex-wrap items-center gap-1">
      {detailHref ? (
        <Button asChild size="sm" variant="outline" className="h-[28px] max-[959px]:h-[36px]">
          <Link to={detailHref}>详情</Link>
        </Button>
      ) : null}
      <Button
        size="sm"
        className="h-[28px] max-[959px]:h-[36px] disabled:pointer-events-auto"
        disabled={otherBusy || Boolean(gateReason) || plainEnabledFile || configSymlink}
        title={editReason}
        onClick={() => onEdit(site)}
      >
        编辑
      </Button>
      <Button
        size="sm"
        className="h-[28px] max-[959px]:h-[36px] disabled:pointer-events-auto"
        disabled={Boolean(gateReason) || (otherBusy && !actionBusy) || plainEnabledFile || configSymlink}
        title={actionReason}
        onClick={() => (enable ? onEnable(site) : onDisable(site))}
      >
        {actionBusy ? (
          <>
            <Loader2Icon data-icon="inline-start" className="animate-spin" />
            {enable ? '启用中…' : '停用中…'}
          </>
        ) : enable ? '启用' : '停用'}
      </Button>
      <DropdownMenu modal={false}>
        <DropdownMenuTrigger asChild>
          <Button
            variant="ghost"
            size="icon-sm"
            className="size-[28px] max-[959px]:size-[36px]"
            aria-label={'更多操作：' + site.domain}
          >
            <MoreHorizontalIcon />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-40">
          <DropdownMenuGroup>
            <DropdownMenuItem
              variant="destructive"
              disabled={Boolean(gateReason) || otherBusy || plainEnabledFile || configSymlink}
              title={configSymlink ? CONFIG_SYMLINK_NOTICE : plainEnabledFile ? ENABLED_FILE_NOTICE : reason}
              className="disabled:pointer-events-auto"
              onSelect={() => onRemove(site)}
            >
              删除
            </DropdownMenuItem>
          </DropdownMenuGroup>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  )
}