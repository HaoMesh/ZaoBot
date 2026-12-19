# C16-01：可疑 cron 持久化审计（只读）

> 状态：**待派发**。Cycle 16，2026-12-05。
> 范围：`crates/discover/src/security.rs`（含测试）。
> **只读安全审计；不写文件、不执行 cron、不部署。**

## 0. 为什么

现有体检覆盖 SSH、监听端口、防火墙、Docker 绕过，但**没有 cron 持久化线索**。
入侵者常用 `curl … | sh`、`wget`、base64 解码、`/dev/tcp` 反弹 shell 写进
`/etc/cron.d`、用户 crontab 或 `/tmp` 脚本。只读扫描这些位置并给出证据，属于
Phase 1 的「只读安全审计工具」，不会自动修复、不删除任何条目。

## 1. 扫描范围（生产根 `/`）

- `/etc/crontab`
- `/etc/cron.d/*`（普通文件）
- `/etc/anacrontab`（存在才读）
- `/etc/cron.hourly/*`、`/etc/cron.daily/*`、`/etc/cron.weekly/*`、`/etc/cron.monthly/*`
- `/var/spool/cron/crontabs/*`（Debian）；若该目录不存在，读 `/var/spool/cron/*`（RHEL）

规则：
- 跳过注释（trim 后 `#` 开头）、空行、形如 `NAME=value` 的环境赋值；
- 每个文件最多读 **64 KiB**；总条目上限 **500**；读不到/非 UTF-8/权限不足 **跳过**，不报错；
- 证据里的路径按实际读取路径；行号从 1 起；单行文本截 **200 字符**。

## 2. 可疑特征（大小写不敏感）

命中任一即记一条：
- 下载/执行：`curl `、`wget `、`| sh`、`| bash`、`sh -c`、`bash -c`
- 解码/混淆：`base64`、`openssl enc`、`xxd -r`、`eval `
- 反弹/网络：`nc `、`ncat`、`/dev/tcp/`、`mkfifo`
- 解释器内联：`python -c`、`python3 -c`、`perl -e`
- 临时目录执行：`/tmp/`、`/dev/shm/`、`/var/tmp/`
- 赋权：`chmod +x`

> 只做字符串特征判断，不解析 shell；误报由人工确认。

## 3. Finding

`build_findings` 之后追加（然后整体按 severity 排序）：

```rust
id: "cron-suspicious"
severity: Severity::Medium
title: "定时任务里有可疑命令"
detail: "在 {files} 个 cron 文件里发现 {n} 行包含下载/解码/反弹 shell 等特征。"
advice: "逐条核对 `crontab -l`、/etc/cron.d、/var/spool/cron/crontabs 与 /tmp 下的脚本；
         确认不是自己的任务后，先备份再注释/删除；检查对应脚本内容、网络连接与最近登录；
         如确认为入侵，轮换机器上所有凭据。面板不会自动修改 cron。"
evidence: ["/etc/cron.d/x:3: curl http://… | sh", …]  // 最多 10 条
```

- 没有任何命中 → 不产生 finding。
- 文件名/行号/原文都进 evidence；不执行、不删除。

## 4. 实现

- `fn read_cron(root: &Path) -> Vec<CronEntry>`（私有；测试传临时根）
- `fn cron_finding(entries: &[CronEntry]) -> Option<Finding>`
- `scan()` 里 `let cron = read_cron(Path::new("/")); ... findings.push` + 排序。
- 不新增公开 API（除非测试需要 `pub(crate)`）；不新增依赖。

## 5. 测试（≥ 7，`security.rs` 的 `mod tests`）

1. `/etc/crontab` 里 `curl http://x | sh` → finding 出现，evidence 含文件:行号。
2. `/etc/cron.d/backup` 里 `wget` → 命中；注释里的 `curl` 不算。
3. `/var/spool/cron/crontabs/app` 里 `@reboot /tmp/x` → 命中（临时目录执行）。
4. 只有 `run-parts /etc/cron.daily` 等正常行 → 不产生 finding。
5. 空文件/不可读文件/不存在目录 → 不 panic、不产生 finding。
6. 同一行多个特征只记一次；evidence 最多 10 条。
7. 超长行截 200 字符；行号准确。
8. `scan` 的既有 findings 顺序/内容不受影响（可复用现有测试）。

## 6. 验收

```bash
python scripts/devbox.py test -p zaobot-discover
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-discover
```

报告：`read_cron`/`cron_finding` 最终代码、finding 文案、测试名与计数（改前→改后）、命令尾部、任何偏离。

## 7. 硬约束

- 只改 `crates/discover/src/security.rs`；不碰 server/web/playbook/docs/scripts。
- 只读：不写文件、不执行 cron、不删除；命令只用文件读取。
- 不新增依赖；不改变既有 findings 语义；不部署。
