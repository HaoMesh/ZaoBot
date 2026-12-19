# 开发期清理验收（2026-12-13）

## 结论

**已完成。** 项目退出“迁移链 + 兼容层”模式：schema 只有一份基线，旧库启动即删除重建；删除账号/多 Bot/租约/旧界面/旧协议残留，并完成零 legacy：MCP legacy SSE/transport、MySQL `.sql.gz`、备份明文格式、Agent `auto` 权限、历史不可调度行 UI 全部移除。后端 3739 测试、前端 2528 测试、clippy、标准构建通过。已部署 139 测试机，未部署生产；无 git 仓库。

## 变更

- **Schema**：`crates/core/src/schema.sql` 为唯一基线，`SCHEMA_VERSION = 1`。删除 `migrate_v1..v35`、`LATEST_SCHEMA_VERSION` 与全部迁移测试。`Db::open` 发现 `user_version` 不等于当前版本时删除 `panel.db`/`-wal`/`-shm` 并重建（`WARN` 日志）。
- **删除的表/列**：`users.is_admin`、`users.disabled`、`computer_leases`、`bot_knowledge`、`bot_profiles.archived`、`bot_routines.plan`。连带删除 `list_accounts/create_account/set_user_admin/set_user_disabled/active_admin_count`、租约 CRUD、多 Bot `create/delete`、`seed_assistants`、`bot_knowledge` 代码。
- **单 Bot 收敛**：`bot_profiles.user_id` 唯一；`agent_sessions.bot_id NOT NULL`；`GET /api/bots` 只列当前用户的 Bot；`PATCH /api/bots/{id}` 无 `archived`；`/api/v1/bots` 无 `include_archived`。
- **旧界面退场**：删除 `/legacy/`、`/legacy-redirect.js` 与 `PANEL_UI` 检查；CSP 固定 Strict，删除 `PANEL_CSP` 运行时覆盖与 `CspProfile::Legacy`。
- **垃圾清理**：删除本地 `target/`（2.5 GB）、Playwright 日志、`web-next/spike`、旧 dist 验证/日志/旧发布包、过期 memory 文件与缓存。
- **旧协议/旧入口**：删除 `POST /api/bot/chat` 的 `{messages}` 旧模式与前端 404 回退；删除 `legacy-hash` 跳转、`panel.dock` 旧存储键、`/processes` 重定向与容器 `?tab=images-remote` 深链；OpenAPI v1 移除 `archived` / `include_archived`。
- **前端迁移脚手架**：删除 `RouteMeta.migrated/ready`、`NotMigratedPage`、`migratedPage`；路由白名单 34 → 28；删除 `/audit`、`/alerts` 旧书签重定向、`/assistants/{presets,skills,connectors}` 旧路径、设置/Agent 旧页签重定向、容器旧 tab 兼容与例行任务 `execution_supported/dormant` 分支。
- **零 legacy 追加**：MCP 连接器只保留 Streamable HTTP（删除 `McpTransport::LegacySse`、SSE 解析/会话与 `transport` 字段/列）；MySQL 备份只认 `.sql`（删除 `.sql.gz` 清单/删除/校验分支与 gzip 校验）；`panel backup` 只生成/恢复 PANELENC（删除 `--plaintext`、`--encrypt`、旧 gzip 明文识别）；Agent 权限只保留 read/plan/bypass（删除 `auto`）；定时计划删除 `schedulable` 字段与历史不可调度行 UI；备份页删除 `encrypted`/明文分支。

## 验证

| 项 | 结果 |
|---|---|
| 后端全量 `cargo test --workspace` | **3739 passed / 0 failed / 3 ignored** |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过 |
| `cargo fmt --all --check` | 通过（0 变更） |
| 前端 `tsc --noEmit` | 通过 |
| 前端 `vitest run` | **111 文件 / 2528 passed** |
| 前端 `npm run build` | 通过，产物写入 `crates/server/web/next` |
| 二进制 | `dist/panel-linux-amd64` 20,356,840 B，`panel 1.11.3` |
| 开发发布包 | `dist/release/1.11.3/panel_1.11.3_linux_amd64.tar.gz` 10,643,266 B，sha256 `deafc296…`（宿主 glibc 2.41，仅开发/测试机；正式 RHEL9 包需 `--container` 重建） |
| 冒烟：全新数据目录 | `/api/health` 200；日志 `数据库已初始化（schema v1）` |
| 冒烟：伪造 v35 旧库 | 自动删除重建；日志 `schema 不一致 ... from=35 to=1`；`/api/health` 200 |
| UI 壳 | `GET /` 200，引用 `assets/index-dsdvyG5K.js` |
| 139 部署 | `python scripts/deploy.py --binary` 成功；`systemctl is-active panel` = active；`https://139.159.162.131:20000/api/health` = 200 / `1.11.3`；登录页、总览页真实渲染 |
| 139 数据 | 零 legacy 构建再次删除重建（初始 4 KB）；部署前备份 `/root/panel-db-pre-zero-legacy-20261213.tar.gz`（60 KB，含旧 `panel.db` + `master.key`，新二进制不会自动恢复它） |
| 139 管理员 | 重新生成初始密码，见交付消息中的临时密码；登录后应立即修改 |
