# S-06 安全中心：SSH 安全页签（含防爆破）

> 上线冲刺（ADR-022）。依赖 S-01（安全中心外壳）、S-02（SSH 后端）、S-03（fail2ban 后端）。
> 先读：`docs/tasks/S-02-SSH安全.md`、`docs/tasks/S-03-fail2ban.md` 的接口段、
> `crates/server/web/js/pages/security/index.js`（S-01 的外壳）、`docs/前端-设计系统.md`。

## 做到什么

安全中心新增「SSH 安全」页签：查看生效配置、改端口、加固开关、管理 root 公钥；
同页下半部分是「防爆破」（fail2ban sshd jail）的状态、参数、封禁列表与解封。

## 可改文件

```
crates/server/web/js/pages/security/ssh.js       新建
crates/server/web/js/pages/security/index.js     只加页签注册与 import（一行级）
crates/server/web/js/pages/security/store.js     按需加纯函数
crates/server/web/assets/css/pages/security.css  SSH 段样式
crates/server/web-tests/page-security-*.test.js  新增/更新
crates/server/web-tests/fixtures/ssh-status.json、fail2ban-status.json  新建
```

不许碰：其他页面、组件库、任何 `.js` 之外的后端、`scripts/**`。

## 一、SSH 配置区

数据：`GET /api/ssh/status` → `SshStatus`（见 S-02）。挂载即取 + 手动刷新。

```
状态卡   SSH 服务 sshd · 端口 22 · 配置来源 sshd -T
         允许 root 登录：prohibit-password · 密码登录：已开启 · 公钥登录：已开启
         [刷新]
[修改端口…] [加固设置…]
公钥表   # | 类型/指纹（截断） | [删除]
[添加公钥…]
```

- 「修改端口…」：输入 22 或 1024-65535，确认框写明「新端口会先加入防火墙放行；
  改完会 reload sshd；旧端口规则不自动删除」→ `runs.runDirect('ssh_port_set', { port })`
- 「加固设置…」：三个 choice（root 登录 yes/no/prohibit-password；密码登录 yes/no；
  公钥登录 yes/no），只提交发生变化的项；确认框列出变更 → `runDirect('ssh_harden', {...})`
  - 若把密码登录设为 no 且当前公钥为空：前端先阻止并提示（后端也会拒）
- 公钥表：每行显示前缀 + 指纹（后端给原文，前端只截前 12 与后 12 字符，中间省略）；
  「添加公钥…」文本框粘贴，前端校验以 `ssh-`/`ecdsa-sha2-`/`sk-` 开头 →
  `runDirect('ssh_key_add', { pubkey })`
  - 「删除」：确认框要求输入序号；若当前只剩 1 把且密码登录已关闭 → 前端阻止并提示
    → `runDirect('ssh_key_remove', { index })`
- 失败用 `failureText` toast + 打开报告；成功后刷新状态

## 二、防爆破区（fail2ban sshd）

数据：`GET /api/fail2ban` → `{ installed, running, jails: { sshd }, banned: { sshd } }`。

- 未安装：Empty「这台机器没有安装 fail2ban」，正文给安装命令
  （`apt install fail2ban` / `dnf install epel-release fail2ban`），不提供按钮
- 未启用 jail：状态 + 「启用防爆破…」按钮 → 对话框（最大失败次数 1..100、
  统计窗口 1..1440 分钟、封禁时长 1..525600 分钟，默认 5/10/120）→ 确认 →
  `runDirect('fail2ban_enable', { jail:'sshd', maxretry, findtime, bantime })`
- 已启用：显示参数 + 「调整参数…」「停用」（确认）→
  `runDirect('fail2ban_disable', { jail:'sshd' })`
- 封禁列表：IP 表 + 每行「解封」→ `runDirect('fail2ban_unban', { jail:'sshd', ip })`；
  空态「当前没有封禁的 IP」
- 页面可见时每 15 秒刷新一次封禁列表（状态与参数只在挂载/手动刷新时取）

## 三、测试（≥ 32）

夹具：`ssh-status.json`（端口 22、prohibit-password、密码开、2 把公钥）、
`ssh-status-locked.json`（密码关、1 把公钥）、`fail2ban-status.json`（已装/运行/jail 启用/2 个 IP）、
`fail2ban-missing.json`。

| 组 | 用例 |
|---|---|
| 状态卡 | 三种组合文案；配置来源显示；刷新重取 |
| 端口 | 22 与 1024 通过；23 前端拦截；确认文案；`runDirect` 参数 |
| 加固 | 只提交变化项；密码关+无公钥前端阻止；确认框列变更；失败展示 |
| 公钥 | 指纹截断；添加校验；删除要序号；最后一 key + 密码关阻止；参数正确 |
| 防爆破 | 未安装 Empty 与命令；未启用启用对话框默认值；参数越界拦截；停用确认；解封调用；15s 轮询 |
| 错误 | 接口失败 Banner；动作失败 toast |

## 验收

```bash
node scripts/web-test.mjs
```

全绿；新增页面测试 ≥32；键盘可达（对话框焦点闭环）；控制台零错误。

## 回复里说明

- 加固表单「只提交变化项」的实现（怎么比较生效值/未设置）
- 公钥指纹截断规则与「最后一 key」判断
- 防爆破轮询与状态刷新为何分开
- 与后端实际接口的任何差异及兼容方式
