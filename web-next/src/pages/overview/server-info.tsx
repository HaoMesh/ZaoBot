/* 服务器信息：主机、IP、网络累计。主机与网络是聚合响应里的两个独立块，
 * 任一块为 null 时只降级那一块。 */

import { useState } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { CheckIcon, CopyIcon, NetworkIcon, ShieldCheckIcon } from 'lucide-react'
import { KeyValue } from '@/components/key-value'
import { Badge } from '@/components/ui/badge'
import { Separator } from '@/components/ui/separator'
import { Skeleton } from '@/components/ui/skeleton'
import {
  NETWORK_FOOTNOTE,
  NETWORK_SINCE_LABEL,
  dateTime,
  exactBytes,
  humanBytes,
  type OverviewResponse,
} from '@/lib/overview'
import { SectionCard, UnavailableBlock } from './section'

const SKELETON = (
  <div className="flex flex-col gap-3">
    {Array.from({ length: 4 }).map((_, index) => (
      <Skeleton key={index} className="h-4 w-full" />
    ))}
    <Skeleton className="h-16 w-full" />
  </div>
)

function selinuxBadge(mode?: string) {
  if (!mode || mode === 'not_installed') return null
  if (mode === 'enforcing') {
    return (
      <Badge variant="ok" className="gap-1">
        <ShieldCheckIcon className="size-3" aria-hidden="true" />
        SELinux 强制
      </Badge>
    )
  }
  if (mode === 'permissive') {
    return <Badge variant="warn">SELinux 宽容</Badge>
  }
  if (mode === 'disabled') {
    return <Badge variant="neutral">SELinux 已禁用</Badge>
  }
  return null
}

function CopyableIpBadge({ ip }: { ip: string }) {
  const [copied, setCopied] = useState(false)

  async function copy() {
    try {
      await navigator.clipboard?.writeText(ip)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1600)
    } catch {
      /* 忽略无剪贴板权限时的降级 */
    }
  }

  return (
    <button
      type="button"
      onClick={() => void copy()}
      title="点击复制 IP 地址"
      className="zaobot-pill inline-flex items-center gap-1 rounded-md border border-border bg-muted/60 px-2 py-0.5 text-xs font-medium text-ink-2 hover:bg-muted hover:text-foreground"
    >
      <span className="mono">{ip}</span>
      {copied ? (
        <CheckIcon className="size-3 text-ok" aria-hidden="true" />
      ) : (
        <CopyIcon className="size-3 opacity-60" aria-hidden="true" />
      )}
    </button>
  )
}

function HostDetails({ data }: { data: OverviewResponse }) {
  const host = data.host
  if (!host) return null
  const ips = Array.isArray(host.ips) ? host.ips.filter(Boolean) : []
  const kernel = [host.kernel, host.arch].filter(Boolean).join(' · ')
  const seBadge = selinuxBadge(host.selinux)
  return (
    <div className="flex flex-col gap-2.5">
      <KeyValue
        columns={1}
        items={[
          { k: '主机名', v: host.hostname, mono: true },
          { k: '时区', v: host.timezone || '—', mono: true },
          {
            k: '操作系统',
            v: (
              <span className="inline-flex flex-wrap items-center gap-1.5">
                <span>{host.os || '—'}</span>
                {seBadge}
              </span>
            ),
          },
          { k: '内核与架构', v: kernel || '—', mono: true },
        ]}
      />
      <div className="flex flex-col gap-1.5">
        <span className="text-sm text-ink-3">IP 地址</span>
        <div className="flex flex-wrap gap-1.5">
          {ips.length ? (
            ips.map((ip) => <CopyableIpBadge key={ip} ip={ip} />)
          ) : (
            <span className="text-sm text-ink-3">—</span>
          )}
        </div>
      </div>
    </div>
  )
}

/** 字节字段可能缺失或非数字：缺失时返回 null，由调用方显示「—」，
 * 不能经过 finite() 兜底成 0 B，否则会把「没读到」伪装成「零流量」。 */
function bytePair(value: unknown): { human: string; exact: string } | null {
  if (value == null || value === '') return null
  const number = Number(value)
  if (!Number.isFinite(number) || number < 0) return null
  return { human: humanBytes(number), exact: exactBytes(number) }
}

/** `since` 非法时显示「—」，避免 dateTime(NaN) 产出 NaN-NaN-NaN。 */
function sinceText(value: unknown): string {
  if (value == null || value === '') return '—'
  const number = Number(value)
  return Number.isFinite(number) ? dateTime(number) : '—'
}

function NetworkDetails({ data }: { data: OverviewResponse }) {
  const network = data.network
  if (!network) return null
  const ifaces = Array.isArray(network.ifaces) ? network.ifaces : []
  const rx = bytePair(network.rx_bytes)
  const tx = bytePair(network.tx_bytes)
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <span className="text-sm font-medium">网络累计</span>
        <span className="text-xs text-ink-3">{NETWORK_SINCE_LABEL}</span>
      </div>
      <dl className="grid grid-cols-1 gap-2 min-[480px]:grid-cols-2">
        <div className="rounded-lg bg-muted/60 px-3 py-2">
          <dt className="text-xs text-ink-3">下行</dt>
          <dd className="num text-base font-semibold">{rx ? rx.human : '—'}</dd>
          {rx ? <dd className="mono text-xs text-ink-3">{rx.exact}</dd> : null}
        </div>
        <div className="rounded-lg bg-muted/60 px-3 py-2">
          <dt className="text-xs text-ink-3">上行</dt>
          <dd className="num text-base font-semibold">{tx ? tx.human : '—'}</dd>
          {tx ? <dd className="mono text-xs text-ink-3">{tx.exact}</dd> : null}
        </div>
      </dl>
      <p className="text-xs text-ink-3">
        首次读取 {sinceText(network.since)}；{NETWORK_FOOTNOTE}。
      </p>
      {ifaces.length ? (
        <p className="text-xs text-ink-3">
          接口 <span className="mono">{ifaces.join(', ')}</span>
        </p>
      ) : null}
    </div>
  )
}

export function ServerInfoCard({ query }: { query: UseQueryResult<OverviewResponse> }) {
  return (
    <SectionCard
      query={query}
      title="服务器信息"
      description={
        <span className="inline-flex items-center gap-1.5">
          <NetworkIcon className="size-3.5" aria-hidden="true" />
          主机与网络
        </span>
      }
      skeleton={SKELETON}
    >
      {(data) => (
        <div className="flex flex-col gap-3">
          {data.host ? (
            <HostDetails data={data} />
          ) : (
            <UnavailableBlock
              query={query}
              note={data.notes?.host}
              title="主机信息暂不可用"
            />
          )}
          <Separator />
          {data.network ? (
            <NetworkDetails data={data} />
          ) : (
            <UnavailableBlock
              query={query}
              note={data.notes?.network}
              title="网络累计暂不可用"
            />
          )}
        </div>
      )}
    </SectionCard>
  )
}