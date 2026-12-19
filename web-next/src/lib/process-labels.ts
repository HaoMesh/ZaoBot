/* 常见进程的中文用途说明。
 *
 * 进程名/命令行本身来自系统，不能翻译；这里只给常见服务进程补一行中文用途，
 * 帮不熟悉服务器的人判断「这个进程是干什么的」。未识别进程不显示用途，
 * 避免把猜测写成事实。 */

const EXACT: Record<string, string> = {
  nginx: 'Nginx Web 服务器 / 反向代理',
  apache2: 'Apache Web 服务器',
  httpd: 'Apache Web 服务器',
  php: 'PHP 脚本解释器',
  'php-fpm': 'PHP-FPM 进程管理器',
  'php-fpm8.1': 'PHP-FPM 进程管理器',
  node: 'Node.js 应用进程',
  mysqld: 'MySQL 数据库',
  mariadbd: 'MariaDB 数据库',
  postgres: 'PostgreSQL 数据库',
  'redis-server': 'Redis 缓存',
  docker: 'Docker 命令行客户端',
  dockerd: 'Docker 容器引擎',
  containerd: '容器运行时',
  sshd: 'SSH 远程登录服务',
  cron: '系统定时任务',
  crond: '系统定时任务',
  systemd: '系统初始化与服务管理',
  'systemd-journald': '系统日志服务',
  'systemd-resolved': 'DNS 解析服务',
  'systemd-timesyncd': '时间同步服务',
  rsyslogd: '系统日志收集',
  'fail2ban-server': '登录失败防护',
  ufw: 'UFW 防火墙',
  firewalld: 'firewalld 防火墙',
  certbot: 'HTTPS 证书管理',
  logrotate: '日志轮转',
  'unattended-upgr': '自动安全更新',
  zaobot: '本运维面板',
  bash: '命令行 Shell',
  sh: '命令行 Shell',
  python3: 'Python 程序',
  python: 'Python 程序',
  perl: 'Perl 程序',
  tmux: '终端复用器',
  screen: '终端复用器',
  top: '系统资源查看',
  htop: '系统资源查看',
  'fail2ban-client': 'Fail2Ban 管理命令',
}

function baseName(name: string): string {
  const text = name.trim()
  if (!text) return ''
  const cut = text.lastIndexOf('/')
  return cut >= 0 ? text.slice(cut + 1) : text
}

/** 常见进程中文用途；未知返回空串。 */
export function processPurpose(name: string | null | undefined): string {
  const base = baseName(String(name ?? '')).toLowerCase()
  if (!base) return ''
  if (EXACT[base]) return EXACT[base]
  if (/^php-fpm\d/.test(base)) return 'PHP-FPM 进程管理器'
  if (/^php\d/.test(base)) return 'PHP 脚本解释器'
  if (/^nginx:/.test(base)) return 'Nginx Web 服务器 / 反向代理'
  if (/^postgres:/.test(base)) return 'PostgreSQL 数据库工作进程'
  if (/^mysqld/.test(base)) return 'MySQL 数据库'
  if (/^java/.test(base)) return 'Java 应用进程'
  return ''
}
