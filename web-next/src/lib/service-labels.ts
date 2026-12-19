/* 系统服务的常用中文名与用途。
 *
 * systemd 的 Description 是发行版/软件包写的英文，直接展示对不熟悉服务器的人
 * 不可读。这里只覆盖常见单元；未知单元保留原始单位名与描述，不编造用途。
 * 服务名本身仍以 mono 展示，中文名只作为辅助。 */

export interface ServiceLabel {
  title: string
  purpose: string
}

const EXACT: Record<string, ServiceLabel> = {
  'nginx.service': { title: 'Nginx', purpose: 'Web 服务器与反向代理，网站页依赖它' },
  'apache2.service': { title: 'Apache', purpose: 'Web 服务器' },
  'accounts-daemon.service': { title: '账户服务', purpose: '用户账户与权限管理' },
  'apparmor.service': { title: 'AppArmor', purpose: '应用安全策略（强制访问控制）' },
  'auditd.service': { title: 'auditd', purpose: '系统安全审计日志' },
  'avahi-daemon.service': { title: 'Avahi', purpose: '局域网设备与服务发现' },
  'cloudflared.service': { title: 'Cloudflare Tunnel', purpose: 'Cloudflare 隧道客户端' },
  'udisks2.service': { title: 'UDisks2', purpose: '磁盘设备管理' },
  'packagekit.service': { title: 'PackageKit', purpose: '软件包管理服务' },
  'irqbalance.service': { title: 'IRQBalance', purpose: '中断负载均衡' },
  'thermald.service': { title: 'thermald', purpose: 'CPU 温度管理' },
  'multipathd.service': { title: 'multipathd', purpose: '多路径存储管理' },
  'open-vm-tools.service': { title: 'VMware Tools', purpose: 'VMware 虚拟机工具' },
  'qemu-guest-agent.service': { title: 'QEMU Guest Bot', purpose: '虚拟机管理代理' },
  'bt.service': { title: '宝塔面板', purpose: '宝塔面板相关服务' },
  'BT-FirewallServices.service': { title: '宝塔防火墙', purpose: '宝塔防火墙服务' },
  'httpd.service': { title: 'Apache/httpd', purpose: 'Web 服务器' },
  'mysql.service': { title: 'MySQL', purpose: '关系型数据库' },
  'mysqld.service': { title: 'MySQL', purpose: '关系型数据库' },
  'mariadb.service': { title: 'MariaDB', purpose: 'MySQL 兼容数据库' },
  'postgresql.service': { title: 'PostgreSQL', purpose: '关系型数据库' },
  'redis.service': { title: 'Redis', purpose: '内存缓存 / 键值数据库' },
  'redis-server.service': { title: 'Redis', purpose: '内存缓存 / 键值数据库' },
  'docker.service': { title: 'Docker', purpose: '容器引擎，应用与 Docker 页依赖它' },
  'containerd.service': { title: 'containerd', purpose: 'Docker 使用的容器运行时' },
  'ssh.service': { title: 'SSH', purpose: '远程登录与安全远程运维' },
  'sshd.service': { title: 'SSH', purpose: '远程登录与安全远程运维' },
  'cron.service': { title: 'Cron', purpose: '系统定时任务' },
  'crond.service': { title: 'Cron', purpose: '系统定时任务' },
  'fail2ban.service': { title: 'Fail2Ban', purpose: '登录失败防护，自动封禁恶意 IP' },
  'ufw.service': { title: 'UFW', purpose: '简易防火墙' },
  'firewalld.service': { title: 'firewalld', purpose: '动态防火墙' },
  'certbot.timer': { title: 'Certbot 续期', purpose: '自动续期 HTTPS 证书' },
  'logrotate.timer': { title: 'Logrotate', purpose: '定期轮转系统日志' },
  'systemd-journald.service': { title: 'journald', purpose: '系统日志服务' },
  'systemd-resolved.service': { title: 'DNS 解析', purpose: '系统 DNS 解析服务' },
  'systemd-timesyncd.service': { title: '时间同步', purpose: '与网络时间服务器同步时钟' },
  'systemd-networkd.service': { title: '网络管理', purpose: 'systemd 网络配置服务' },
  'NetworkManager.service': { title: '网络管理', purpose: 'NetworkManager 网络配置服务' },
  'rsyslog.service': { title: 'rsyslog', purpose: '系统日志收集' },
  'unattended-upgrades.service': { title: '自动更新', purpose: '自动安装安全更新' },
  'polkit.service': { title: 'Polkit', purpose: '系统权限授权服务' },
  'dbus.service': { title: 'D-Bus', purpose: '系统进程间通信总线' },
  'udev.service': { title: 'udev', purpose: '设备事件管理' },
  'zaobot.service': { title: 'ZaoBot', purpose: '本运维面板自身' },
}

/** PHP-FPM 版本服务：php8.3-fpm.service / php-fpm.service。 */
function phpFpm(unit: string): ServiceLabel | null {
  const version = unit.match(/^php(\d+\.\d+)-fpm\.service$/)
  if (version) return { title: `PHP ${version[1]} FPM`, purpose: 'PHP 进程管理器，PHP 站点依赖它' }
  if (unit === 'php-fpm.service') return { title: 'PHP-FPM', purpose: 'PHP 进程管理器' }
  return null
}

/** 常见别名/模式。返回 null 表示未识别。 */
export function serviceLabel(unit: string | null | undefined): ServiceLabel | null {
  const text = String(unit ?? '').trim()
  if (!text) return null
  if (EXACT[text]) return EXACT[text]
  const php = phpFpm(text)
  if (php) return php
  if (text.startsWith('postgresql@')) return { title: 'PostgreSQL', purpose: '关系型数据库实例' }
  if (text.startsWith('getty@')) return { title: '本地终端', purpose: '系统本地控制台登录' }
  if (text.startsWith('user@')) return { title: '用户会话', purpose: 'systemd 用户会话管理' }
  if (text.endsWith('.timer')) return { title: text.replace(/\.timer$/, ''), purpose: '定时器，按计划触发任务' }
  if (text.endsWith('.socket')) return { title: text.replace(/\.socket$/, ''), purpose: '套接字激活单元' }
  if (text.endsWith('.mount')) return { title: text.replace(/\.mount$/, ''), purpose: '文件系统挂载单元' }
  if (text.endsWith('.target')) return { title: text.replace(/\.target$/, ''), purpose: 'systemd 启动目标' }
  return null
}

/** 表格中的用途文案；未识别时用中文类别兜底，不把英文描述当唯一信息。 */
export function servicePurpose(unit: string | null | undefined, rawDescription?: string | null): string {
  const known = serviceLabel(unit)
  if (known) return known.purpose
  const text = String(unit ?? '')
  if (text.endsWith('.timer')) return '定时器，按计划触发任务'
  if (text.endsWith('.socket')) return '套接字激活单元'
  if (text.endsWith('.mount')) return '文件系统挂载单元'
  if (text.endsWith('.target')) return 'systemd 启动目标'
  // 不把 systemd 的英文 Description 当成表格主文案；原始描述放在 title/详情里。
  const raw = String(rawDescription ?? '').trim()
  if (raw && /[一-龥]/.test(raw)) return raw
  return '系统服务'
}
