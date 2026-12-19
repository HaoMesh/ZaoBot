# F-06c 安全中心 v2：日志 + SSH 与防爆破 + 访问

> 依赖 F-06a（外壳）。功能对照 `logs.js`（429 行）、`ssh.js`（656 行）、`access.js`（503 行）与
> `web-tests/page-security-{logs,ssh,access}.test.js`（共 142 条）。三个页签彼此独立，可同一次交付。

## 范围

1. **日志**：
   - 固定来源分组（10 类；以 `/api/logs/sources` 为准），移动端下拉
   - tail（1..2000 行）、行数/过滤/级别；自动刷新 5 秒、可见时；竞态防旧响应
   - 文本节点渲染（不 innerHTML）；下载（`/logs/download`，5 MB 上限）
   - 空态、错误重试；来源不可读的如实文案
2. **SSH 与防爆破**：
   - SSH 状态（配置值 vs 生效值两列、默认标记、密码登录/公钥/端口）、未安装/无权限（非 root 时 500）的展示
   - 加固只提交差集；关闭密码登录且无公钥时拒绝；删除最后一把 key 拒绝；改端口先放行防火墙再 sshd -t；
     失败恢复原文件（与后端一致，前端只负责调用与报告）
   - fail2ban：jail 状态、启用/停用、调参、封禁/解封；WAF jail 与 sshd jail 两组；15 秒可见轮询
   - 所有写操作走剧本（预演→执行），危险操作确认门
3. **访问**：
   - TLS 展示（Off/自签/文件；`location.protocol` 判定，不用 isSecureContext）；启用/证书操作归 M18 现状（若 v1 只展示就只展示）
   - 两步验证：开启流程（二维码/密钥、6 位码确认、恢复码只显示一次、未勾选不能关）、关闭（需输入 6 位码）
   - 会话列表（设备/IP/最后活动/当前标记）、踢单、踢全部（保留当前）
   - IP 白名单：CIDR 列表、回环说明、保存防自锁 400 原文、错误就地显示
   - 登录两因素由登录页负责（F-01 已做），本页只管管理
4. **页签**：三个页签单行可滚动、深链接、非法值回落；与 F-06a/b 的外壳一致。

## 验收

```bash
cd web-next && npm run build && npm test        # 基线 + 本任务 >= 35 条，两次连跑
cd .. && node scripts/web-test.mjs              # 1904
cd .. && python scripts/devbox.py build
python scripts/smoke-agent.py --keep            # 376 / 0
```

- 浏览器证据 `dist/verify/f-06c/`：日志（筛选/刷新/下载）、SSH（状态/加固差集/最后一 key 拒绝/fail2ban）、
  访问（TOTP 开启与恢复码、会话踢出、白名单自锁 400）、1440 开合与 1024/768/375、明暗；
  控制台 0 error / 0 CSP / 0 外部域名。
- 写操作只在冒烟沙箱的假 sshd/fail2ban/ufw 上跑；真实宿主 SSH 只读展示（FRF 非 root 读 /root/.ssh 会 500，如实展示）。
- TOTP 的二维码/密钥：真实流程会改变账号状态，验收时用冒烟实例的临时账号；测完关闭 TOTP，恢复原状。

## 可改文件

```
web-next/src/pages/security/**（logs/ssh/access 部分）
web-next/src/lib/**
web-next/src/components/**
web-next/src/**/*.test.*
dist/verify/f-06c/**
```

不碰 `crates/**`、`scripts/**`、旧前端。

## 回复里说明

- 功能清单对照（三页签逐条）
- SSH 加固的差集提交与三条拒绝在前端如何呈现
- TOTP 流程的恢复码一次性与关闭条件
- 测试数、两次输出；四宽度量化；截图清单；冒烟/旧测试数字；未验证项、需裁决的事