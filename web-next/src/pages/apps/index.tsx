/* 软件市场（F-14 / ADR-025）：只管理系统级软件 PHP / Node / Nginx。
 *
 * Docker 引擎与 Docker 应用移到 Docker 页（容器页的「应用」页签），这里不再展示
 * catalog、已安装实例或 Docker 引擎。执行报告对话框由页面持有，运行时安装共用一份。 */

import { useEffect, useState } from 'react'
import { BoxesIcon } from 'lucide-react'
import { RunReportDialog } from '@/components/run-report-dialog'
import type { RunRecord } from '@/lib/runs'
import { StoreSection } from '@/components/apps/store-section'


export function AppsPage() {
  const [runReport, setRunReport] = useState<RunRecord | null>(null)

  useEffect(() => {
    queueMicrotask(() => {
      document.title = '软件市场 · ZaoBot'
    })
  }, [])

  function scrollTo(id: string) {
    document.getElementById(id)?.scrollIntoView({ behavior: 'smooth', block: 'start' })
  }

  return (
    <div className="flex flex-col gap-5">
      <header className="flex flex-wrap items-start justify-between gap-4">
        <div className="min-w-0">
          <h1 className="flex items-center gap-2">
            <BoxesIcon className="size-5 text-ink-3" aria-hidden="true" />
            软件市场
          </h1>
          <p className="mt-1 max-w-[75ch] text-sm text-ink-3">
            安装与管理系统级软件：PHP、Node 与 Nginx。安装、设置、更新与卸载都走内置剧本，默认直接执行；
            后端先做只读预检，预演可随时查看。Docker 引擎与 Docker 应用在 Docker 页管理。
          </p>
        </div>
      </header>

      <StoreSection
        scope="system"
        onShowReport={setRunReport}
        onOpenDeploy={() => scrollTo('apps-catalog')}
      />

      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
    </div>
  )
}
