# ADR-050：Nginx 主配置 include 一键修复

- 状态：**已采纳**（2026-12-09，宿主 Nginx 缺少 `include conf.d/*.conf`）
- 关联：ADR-007（环境接管边界）

## 1. 背景

ADR-007 规定纳管只新增 `conf.d/00-zaobot.conf`，不修改任何已有文件；主配置必须
已经 include `conf.d`。BT 等宿主常把站点放在 `vhost` 目录，主配置没有这一行，
纳管只能失败并要求用户手工编辑 nginx.conf。这违背“直接可用”的产品目标。

## 2. 决策

新增显式的一键修复路径，只在用户点击并输入当前密码后执行：

- `POST /api/env/adopt` 增加可选字段 `fix_include: true`、`password`；
  仅 nginx、未纳管、且主配置确实缺 include 时生效。
- 顺序：
  1. `require_reauth`（`env.nginx_include`）；
  2. 备份主配置为同目录 `<main>.zaobot-bak-<UTC>`（`create_new`，绝不覆盖）；
  3. 在第一个 `http {` 行后插入 `include <config_root>/conf.d/*.conf;`，
     保留原缩进与 CRLF；找不到 `http` 块则不写；
  4. 原子写回并保留原文件模式；
  5. 固定 argv `nginx -t -c <main>`；失败原子还原原文件并返回有界错误；
  6. 继续原有纳管流程；纳管失败也还原本次修改；
  7. 成功额外审计 `env_nginx_include`（含备份路径）。
- 启动自动纳管、`runtime_nginx` 安装后的自动纳管仍只走原路径，绝不编辑主配置。
- 解除纳管不删除这行 include，也不删除备份；只删 `00-zaobot.conf`。

### 2.1 “已启用”的判定规则

判定目标只有一个：**nginx 是否会读取 `{config_root}/conf.d/00-zaobot.conf`**。
仅凭 include 目标里出现 `conf.d` 子串不算——`include .../conf.d/legacy.conf;`
（单文件）和 `include .../nginx.d/*.conf;`（别的目录）都不会读面板文件。
对每个非注释的 `include` 目标（按第一个 `#` 截断、只认 `include ` 前缀）：

- 目标带引号时先去掉引号，去掉结尾 `;`；
- 相对路径按 nginx 前缀（即 `config_root`）解析，例如 `conf.d/*.conf`
  → `{config_root}/conf.d/*.conf`；
- 目标目录必须恰好等于 `{config_root}/conf.d`；
- 文件名必须精确等于 `00-zaobot.conf`，或是含 `*` 且能匹配 `00-zaobot.conf`
  的通配（`*.conf`、`00-zaobot*.conf` 等）；单文件 include 其他 conf 不算。

任一条不满足即视为“未启用”。拿不准时返回 false，走修复或报错，
绝不静默放行。修复插入的行 `include {config_root}/conf.d/*.conf;` 必须
满足该规则，保证修复幂等。

## 3. 安全边界

- 修改的是宿主 nginx 主配置，因此必须显式点击 + 当前密码 + 审计；
- 自动修复前检查 `conf.d`：目录不存在或为空、或只含面板自己的 `00-zaobot.conf` 才继续；
  存在其他配置时拒绝，避免把 nginx 原本没读的文件一并启用；
- 只插入一行，不删除/重排任何已有内容；已有 include 时不做任何写；
- 有备份、有 `nginx -t`、失败自动还原；不做任意配置编辑；
- 不新增“编辑 nginx.conf”的通用入口，文件页仍按既有敏感宿主写策略处理。

## 4. 后果

- BT/Nginx 宿主可一键纳管，不再需要手工改主配置；
- 主配置会出现一行 ZaoBot 添加的 include，卸载面板不会自动移除；
- 备份文件保留在 nginx 配置目录，需要用户自行清理。

## 5. 测试

- 插入/缩进/CRLF、已有 include 幂等（插入后判定为已启用）、无 http 块拒绝且不写；
- 判定规则：单文件 include、`nginx.d/*.conf`、注释行、空文本 → 未启用；
  绝对/相对 `conf.d/*.conf`、精确 `conf.d/00-zaobot.conf` → 已启用；
- `nginx -t` 失败按字节还原、纳管失败回滚；
- `fix_include=false`、非 nginx、自动纳管均不修改主配置；
- 前端按钮只在 include 缺失错误时出现，取消不发请求，密码不进 DOM/状态。
