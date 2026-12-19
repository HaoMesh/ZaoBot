/* 设置页 v2：账户 / 设备 / API / 面板 / 安全 / 备份 / 系统。
 *
 * 分段照任务书顺序；地址沿用 `?tab=`（account | devices | api |
 * zaobot | security | backup | system），非法值落在账户。/settings/:section
 * 也能直达同一分段。「设备」是管理员自己的客户端接入，不是多用户管理；
 * 设置页只在登录后渲染。
 * 每段自己取数据、自己就地重试；未激活的分段不发请求。 */

import { useParams, useSearchParams } from 'react-router'
import { SettingsIcon } from 'lucide-react'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { PageHeader } from '@/components/page-header'
import { normalizeSettingsTab, SETTINGS_TABS, type SettingsTab } from '@/lib/settings'
import { useServices } from '@/lib/services'
import { AccountSection } from './account-section'
import { ApiSection } from './api-section'
import { ZaoBotSection } from './zaobot-section'
import { BackupSection } from './backup-section'
import { SystemSection } from './system-section'
import { DevicesSection } from './devices-section'
import { AccessTab } from '@/components/security/access-tab'

const SUBTITLES: Record<SettingsTab, string> = {
  account: '当前用户与密码；登录会话、两步验证与 IP 白名单在「安全」设置',
  devices: 'ZAO 客户端设备：创建一次性配对码、批准或拒绝配对、撤销设备访问',
  api: '公开 API 的 Key、作用域与有效期；明文只显示一次，创建与撤销都记审计',
  zaobot: '保留期、会话空闲超时与总览快捷入口；保存需要当前密码',
  security: 'TLS 状态、两步验证、登录会话与来源 IP 白名单；这些设置只作用于面板访问',
  backup: '面板完整备份的创建、校验与下载；恢复必须停面板后在终端执行',
  system: '主机名与时区；修改需要当前密码，立即作用于整台服务器',
}

export function SettingsPage() {
  const [searchParams, setSearchParams] = useSearchParams()
  const params = useParams()
  const { status } = useServices()
  const rawTab = searchParams.get('tab') ?? params.section

  /* 设置页只对已登录账号开放：未登录时不渲染页签，也就不会请求任何设置接口。 */
  if (status !== 'authed') return null

  const tab = normalizeSettingsTab(rawTab)

  function setTab(next: SettingsTab) {
    setSearchParams({ tab: next })
  }

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="设置"
        icon={SettingsIcon}
        description={SUBTITLES[tab]}
        actions={null}
      />

      <Tabs value={tab} onValueChange={(value) => setTab(normalizeSettingsTab(value))}>
        <TabsList
          variant="line"
          aria-label="设置分段"
          className="h-auto w-full max-w-full justify-start gap-0 overflow-x-auto rounded-none border-b border-border bg-transparent p-0 [scrollbar-width:none] max-[959px]:h-[40px] max-[959px]:min-h-[40px]"
        >
          {SETTINGS_TABS.map((item) => (
            <TabsTrigger
              key={item.id}
              value={item.id}
              className="h-10 flex-none rounded-none border-0 px-4 text-sm whitespace-nowrap after:bottom-[-1px] after:h-[2px] max-[959px]:h-[40px]"
            >
              {item.label}
            </TabsTrigger>
          ))}
        </TabsList>
      </Tabs>

      {tab === 'account' ? <AccountSection /> : null}
      {tab === 'devices' ? <DevicesSection /> : null}
      {tab === 'api' ? <ApiSection /> : null}
      {tab === 'zaobot' ? <ZaoBotSection /> : null}
      {tab === 'security' ? <AccessTab active /> : null}
      {tab === 'backup' ? <BackupSection /> : null}
      {tab === 'system' ? <SystemSection /> : null}
    </div>
  )
}
