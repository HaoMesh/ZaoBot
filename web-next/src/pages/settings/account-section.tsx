/* 账户分段（F-09）：当前用户、修改密码与安全入口。
 *
 * 判据照 v1 `pages/settings/account.js` 与 `app/ChangePasswordDialog.js`：
 * - 用户名从会话读取，不另发请求；
 * - 修改密码用同一个对话框（当前/新/确认、策略提示），成功后 toast
 *   「密码已修改，其他设备已下线」；当前浏览器由后端换发新会话，不需要重登；
 * - 页面只说明「修改后所有设备的登录状态都会失效」。 */

import { useState } from 'react'
import { Link } from 'react-router'
import { KeyRoundIcon, ShieldCheckIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { ChangePasswordDialog } from '@/components/change-password-dialog'
import { useServices } from '@/lib/services'

export function AccountSection() {
  const { user } = useServices()
  const [open, setOpen] = useState(false)

  return (
    <div className="flex flex-col gap-4">
      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>账户</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 p-4">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex items-baseline gap-2">
              <span className="text-xs text-ink-3">当前用户</span>
              <span className="mono text-sm">{user?.username || '—'}</span>
            </div>
            <Button size="sm" onClick={() => setOpen(true)}>
              <KeyRoundIcon data-icon="inline-start" />
              修改密码
            </Button>
          </div>
          <p className="text-sm text-ink-2">修改后所有设备的登录状态都会失效。</p>
          <p className="text-xs text-ink-3">
            当前浏览器会换发新会话，不需要重新登录；其他设备需要重新输入新密码。
          </p>
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b p-4">
          <CardTitle>登录与两步验证</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 p-4 text-sm text-ink-2">
          <p>两步验证、登录会话与来源 IP 白名单在「设置 → 安全」管理。</p>
          <div>
            <Button size="xs" variant="outline" asChild>
              <Link to="/settings?tab=security">
                <ShieldCheckIcon data-icon="inline-start" />
                去安全设置
              </Link>
            </Button>
          </div>
        </CardContent>
      </Card>

      <ChangePasswordDialog open={open} onOpenChange={setOpen} />
    </div>
  )
}