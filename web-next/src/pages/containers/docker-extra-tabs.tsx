/* Docker 设置页签：只读 daemon 版本 / 存储驱动 / 日志驱动 / compose 路径；
 * 不写 daemon.json。仓库凭据与镜像加速在 registries-tab.tsx。 */

import type { UseQueryResult } from '@tanstack/react-query'
import { FileCogIcon, PackageSearchIcon } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { KeyValue } from '@/components/key-value'
import { ResourceView } from '@/components/resource-view'
import type { DockerSettings } from '@/lib/containers'
import { SectionCard } from './sections'

const SETTINGS_SKELETON = <Skeleton className="mx-4 my-4 h-24 w-auto" />

const UNSUPPORTED: Array<{ key: string; label: string; note: string }> = [
  { key: 'registry-mirrors', label: '加速 URL', note: '需要修改 daemon.json（registry-mirrors）' },
  { key: 'log-driver', label: '日志切割', note: '需要修改 daemon.json（log-driver / log-opts）' },
  { key: 'ipv6', label: 'IPv6', note: '需要修改 daemon.json（ipv6）' },
]

export function DockerSettingsTab({ query }: { query: UseQueryResult<DockerSettings> }) {
  return (
    <div className="flex flex-col gap-4">
      <SectionCard title="Docker 设置" meta="只读" hint="面板不写 daemon.json">
        <ResourceView query={query} skeleton={SETTINGS_SKELETON}>
          {(data) => (
            <div className="p-4">
              <KeyValue
                items={[
                  { k: 'daemon 版本', v: data.version || null, mono: true },
                  { k: '存储驱动', v: data.storage_driver || null, mono: true },
                  { k: '日志驱动', v: data.logging_driver || null, mono: true },
                  { k: 'cgroup 驱动', v: data.cgroup_driver || null, mono: true },
                  { k: 'compose 路径', v: data.compose_root || null, mono: true },
                ]}
              />
            </div>
          )}
        </ResourceView>
      </SectionCard>

      <Card size="sm">
        <div className="flex flex-col gap-3 p-4">
          <div className="flex items-center gap-2">
            <FileCogIcon className="size-4 text-ink-3" aria-hidden="true" />
            <h2>未上线：需要修改 daemon.json</h2>
          </div>
          <p className="text-xs text-ink-3">
            这些项属于宿主配置写入，需要备份与回滚，后续任务单独做；本页不提供写入。
          </p>
          <ul className="flex flex-col gap-1.5">
            {UNSUPPORTED.map((item) => (
              <li key={item.key} className="flex items-center justify-between gap-3">
                <span className="flex items-center gap-2 text-sm">
                  <PackageSearchIcon className="size-3.5 text-ink-3" aria-hidden="true" />
                  {item.label}
                </span>
                <Badge variant="muted">未上线</Badge>
              </li>
            ))}
          </ul>
          <p className="text-xs text-ink-3">{UNSUPPORTED.map((item) => item.note).join('；')}。</p>
        </div>
      </Card>
    </div>
  )
}