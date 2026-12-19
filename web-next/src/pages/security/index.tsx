/* 安全分组外壳：防火墙 / WAF / SSH管理 / 检测。
 * 四个能力各有独立 clean URL。TLS、两步验证、会话与 IP 白名单在设置页。 */

import { useEffect } from 'react'
import { useLocation, useNavigate, useParams } from 'react-router'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import {
  SECURITY_TABS,
  normalizeSecurityTab,
  useSecurityReport,
  useSecurityRescan,
  type SecurityTab,
} from '@/lib/security'
import { AuditTab } from './audit-tab'
import { FirewallTab } from './firewall-tab'
import { WafTab } from './waf-tab'
import { SshTab } from './ssh-tab'

const SUBTITLES: Record<SecurityTab, string> = {
  waf: '原生 nginx 规则；不检查 POST body，不提供 JS/验证码挑战',
  firewall: '管理 ufw 或 firewalld 的规则；启用前会保留 SSH 与面板端口',
  ssh: '查看 SSH 生效配置、改端口、加固与管理 root 公钥；下方是 fail2ban 防爆破',
  audit: '这台机器现在能被怎么打进来',
}

export function SecurityPage() {
  const params = useParams()
  const location = useLocation()
  const navigate = useNavigate()
  const pathSection = location.pathname.replace(/\/+$/, '').split('/').at(-1)
  const rawTab = params.section ?? (pathSection !== 'security' ? pathSection : undefined)
  const section = normalizeSecurityTab(rawTab)
  const canonical = `/security/${section}`
  const needsCanonical = location.pathname !== canonical

  useEffect(() => {
    if (needsCanonical) navigate(canonical, { replace: true })
  }, [canonical, navigate, needsCanonical])

  const report = useSecurityReport(section === 'audit')
  const rescan = useSecurityRescan()

  useEffect(() => {
    queueMicrotask(() => {
      document.title = '安全 · ZaoBot'
    })
  }, [section])

  if (needsCanonical) return null

  const scanning = section === 'audit' && report.isLoading && !report.data
  const sub = scanning ? '正在扫描这台机器…' : SUBTITLES[section]

  return (
    <div className="flex flex-col gap-4">
      <div className="min-w-0">
        <h1>安全</h1>
        <p className="mt-1 text-sm text-ink-3">{sub}</p>
      </div>

      <Tabs value={section} onValueChange={(next) => navigate(`/security/${normalizeSecurityTab(next)}`)}>
        <TabsList
          variant="line"
          aria-label="安全页签"
          className="h-auto w-full max-w-full justify-start gap-0 overflow-x-auto rounded-none border-b border-border bg-transparent p-0 [scrollbar-width:none] max-[959px]:min-h-[40px]"
        >
          {SECURITY_TABS.map((item) => (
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

      {section === 'audit' ? (
        <AuditTab
          report={report.data}
          loading={report.isLoading}
          error={report.error}
          rescanError={rescan.error}
          rescanning={rescan.isPending}
          onRescan={() => {
            if (rescan.isPending) return
            rescan.mutate()
          }}
          onRetryLoad={() => {
            void report.refetch()
          }}
        />
      ) : null}

      {section === 'firewall' ? <FirewallTab active /> : null}
      {section === 'waf' ? <WafTab active /> : null}
      {section === 'ssh' ? <SshTab active /> : null}
    </div>
  )
}