/* 一键部署（已安装实例）：应用的启动/停止、重新部署与卸载都在这里。
 *
 * 安装入口在「官方应用」标签的详情对话框；本标签只管理已有实例。 */

import { useCallback, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import type { AppInstance, AppManifest } from '@/lib/apps'
import { fetchPortCheck, useAppInstances, useAppsCatalog } from '@/lib/apps'
import type { RunRecord } from '@/lib/runs'
import { useServices } from '@/lib/services'
import { AppInstallDialog } from './install-dialog'
import { InstancesSection } from './instances-section'

export function DeploySection({
  onShowReport,
  onOpenRuntimes,
}: {
  onShowReport: (run: RunRecord) => void
  onOpenRuntimes: () => void
}) {
  const { api } = useServices()
  const queryClient = useQueryClient()
  const catalogQuery = useAppsCatalog()
  const instancesQuery = useAppInstances()
  const [target, setTarget] = useState<{ manifest: AppManifest; instance: AppInstance } | null>(null)

  const refreshAll = useCallback(async () => {
    await Promise.allSettled([
      queryClient.invalidateQueries({ queryKey: ['apps'] }),
      queryClient.invalidateQueries({ queryKey: ['containers'] }),
    ])
  }, [queryClient])

  const portCheck = useCallback((port: number) => fetchPortCheck(api, port), [api])

  // 实例列表成功后为空时整段隐藏：顶部「已安装」筛选与空态已覆盖该场景，
  // 底部不再重复「已安装实例 0 个」。加载中显示骨架、失败显示错误，都必须保留本段。
  // 有实例时保留 #apps-installed 锚点，应用行的「管理」仍可滚动到这里。
  const hideInstances =
    instancesQuery.data !== undefined &&
    instancesQuery.data.items.length === 0 &&
    !instancesQuery.isError

  return (
    <>
      {hideInstances ? null : (
        <div className="flex flex-col gap-4" id="apps-installed">
          <InstancesSection
            catalogQuery={catalogQuery}
            instancesQuery={instancesQuery}
            onShowReport={onShowReport}
            onChanged={refreshAll}
            onOpenRuntimes={onOpenRuntimes}
            onRedeploy={(manifest, instance) => setTarget({ manifest, instance })}
          />
        </div>
      )}

      {target ? (
        <AppInstallDialog
          open
          manifest={target.manifest}
          mode="redeploy"
          fixedInstance={target.instance.id}
          onOpenChange={(open) => { if (!open) setTarget(null) }}
          onInstalled={() => void refreshAll()}
          onShowReport={onShowReport}
          portCheck={portCheck}
        />
      ) : null}
    </>
  )
}
