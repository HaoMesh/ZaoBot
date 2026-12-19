# ZAO-COMPUTER-P1：云电脑资源与多用户编排（实现任务书）

- 日期：2026-12-11
- 依据：`docs/ADR-069-云电脑资源与多用户编排.md`
- 状态：**P1 + P1.1 已实现并验收（`docs/verify/zao-computer-p1/report.md`）；P1.2 共享租约已撤销（ADR-071，2026-12-12），P2 容器化已另行实现。**

## 契约

### Computer

```ts
type ComputerRuntime = 'process' // P2 预留 podman
type ComputerStatus = 'stopped'|'starting'|'running'|'stopping'|'error'

interface Computer {
  id: string
  name: string
  bot_id: string | null
  runtime: ComputerRuntime
  status: ComputerStatus
  display: string | null
  mcp_port: number | null
  vnc_port: number | null
  connector_id: string | null
  allowed_hosts: string
  memory_mb: number | null
  cpus: number | null
  last_started_at: number | null
  last_active_at: number | null
  last_error: string | null
  created_at: number
  updated_at: number
}
```

- owner 是当前用户；跨用户 404。每用户最多 3 台，整机最多 8 台。
- `allowed_hosts` 逗号分隔，写入 worker `BROWSER_ALLOWED_HOSTS`；空 = 拒绝所有导航。
- 创建时分配 display/mcp_port/vnc_port，创建自动连接器（`owner_kind='computer'`），status=stopped。
- start：写 env（0600）、`systemd-run` 启动、轮询 health 至 running/error；stop：`systemctl stop`、清理 env、connector 禁用；restart=stop→start。
- 绑定 bot_id 时自动为该 Bot 建 connector grant；改绑时移除旧 grant（或至少不把工具暴露给旧 Bot）。
- 连接器在连接器列表中隐藏（`owner_kind='computer'`），但按 id 可读/测试/工具 allow/grant。
- 查看器：`GET /computers/{id}/viewer` 302 到面板代理的 noVNC 页面；noVNC 只绑回环；VNC 密码每台随机，owner 可通过 `GET /computers/{id}/viewer-password` 读取（审计）。
- 启动失败返回 item.status='error' + last_error（安全文案）；运行时不满足（用户/worker 目录不存在）返回 `computer_runtime_unavailable` 与 hint。

### API

```
GET    /computers
POST   /computers                {name, bot_id?, runtime:'process', allowed_hosts, memory_mb?, cpus?}
GET    /computers/{id}
PATCH  /computers/{id}           {name?, bot_id?, allowed_hosts?, memory_mb?, cpus?}
DELETE /computers/{id}
POST   /computers/{id}/start
POST   /computers/{id}/stop
POST   /computers/{id}/restart
GET    /computers/{id}/viewer
GET    /computers/{id}/viewer-password
GET    /computers/{id}/vnc/*      noVNC 静态资源代理（session）
WS     /computers/{id}/vnc/websockify
```

工具/授权复用现有 `/connectors/{connector_id}/...`。

## 后端进程运行时

- 配置（环境变量，缺省值）：
  - `ZAOBOT_COMPUTER_USER=zao-computer`
  - `ZAOBOT_COMPUTER_WORKER_DIR=/opt/zao/workers/browser`
  - `ZAOBOT_COMPUTER_NODE=node`
- 启动（固定参数，不执行任意 shell）：
  - env 文件 `/run/zao/computers/{id}.env`（0600，root）。
  - `systemd-run --unit=zao-computer-{id} --collect --uid={user} --gid={user} --property=EnvironmentFile=/run/zao/computers/{id}.env --property=MemoryMax={memory_mb}M --property=TasksMax=512 --property=NoNewPrivileges=yes --property=PrivateTmp=yes --property=ProtectSystem=strict --property=ProtectHome=read-only --property=ReadWritePaths=/run/zao/computers/{id} --property=KillMode=control-group {node} {worker_dir}/server.mjs`
  - 启动前检查 user（`id -u`）、worker 目录、node；缺失返回 hint。
  - 启动后轮询 `http://127.0.0.1:{mcp_port}/health`（Bearer token，最多 20s）；成功 running + connector enabled/connected；失败 error + stop 清理。
- 停止：`systemctl stop zao-computer-{id}`；删除 env；connector enabled=false/status untested。
- 端口分配：MCP 8800–8899，VNC 6080–6179，display 120–199；绑定检查 + 数据库冲突检查；失败换下一个。
- 状态查询：`systemctl is-active` + health；页面 GET 可触发轻量刷新。
- reconcile：面板启动后对 running/starting 电脑检查，恢复或 error（可在后续补，但接口预留）。
- 空闲停止：后续补。

## 数据模型 v25

```sql
CREATE TABLE computers (
  id TEXT PRIMARY KEY,
  owner_user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  bot_id TEXT REFERENCES bot_profiles(id) ON DELETE SET NULL,
  name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 60),
  runtime TEXT NOT NULL DEFAULT 'process' CHECK(runtime IN ('process','podman')),
  status TEXT NOT NULL DEFAULT 'stopped'
    CHECK(status IN ('stopped','starting','running','stopping','error')),
  display TEXT,
  mcp_port INTEGER,
  vnc_port INTEGER,
  connector_id TEXT REFERENCES mcp_connectors(id) ON DELETE SET NULL,
  allowed_hosts TEXT NOT NULL DEFAULT '',
  memory_mb INTEGER,
  cpus REAL,
  last_started_at INTEGER,
  last_active_at INTEGER,
  last_error TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX idx_computers_owner ON computers(owner_user_id);

CREATE TABLE computer_leases (...) -- 历史兼容表；共享租约已撤销，不开放 API/UI（ADR-071）

ALTER TABLE mcp_connectors ADD COLUMN owner_kind TEXT NOT NULL DEFAULT 'manual'
  CHECK(owner_kind IN ('manual','computer'));
ALTER TABLE mcp_connectors ADD COLUMN owner_ref TEXT;
```

- 迁移幂等；旧测试全部保持；新增 owner_kind 列时逐列判断（夹具会回退 user_version）。
- `list_mcp_connectors` 默认过滤 `owner_kind='manual'`；computer 自动连接器按 id 仍可取。
- 创建电脑时：生成 32 hex token、VNC 密码（8 字符，x11vnc 限制），加密保存；自动连接器 endpoint `http://127.0.0.1:{mcp_port}/mcp`、auth bearer、enabled=false、status untested。

## 前端

- 「应用 › 云电脑」从单实例设置页变为：
  - 顶部说明 + 「新建云电脑」。
  - 列表：名称、绑定 Bot、状态灯、运行时、资源、最后活动、启动/停止/打开查看器/详情。
  - 新建对话框：名称、绑定 Bot（可选，来自 `/bots`）、允许域名（逗号/换行）、内存/CPU（可选）。
  - 详情抽屉/对话框：状态/错误、启动/停止/重启、查看器（新标签 `/api/computers/{id}/viewer`）、查看密码（`/viewer-password`，复制）、删除、连接器工具 allow 与 Bot 授权（用 `connector_id` + 现有连接器 API）。
  - 启动后自动测试连接器并刷新工具；失败显示安全文案。
  - 旧「内置云电脑」手动连接器不自动迁移；页面空态提示新建；连接器页仍可管理手动连接器。
  - 运行时未就绪（start 返回 `computer_runtime_unavailable`）时显示面板提供的 hint。
- 375px 无横向溢出；测试用 fake API。

## 验收

- Rust：zaobot-core 全量、`zaobot-server --filter computer`、fmt-check、clippy。
- 前端：computer/apps/skills/connectors 测试；tsc 触碰文件 0 错误。
- 真实 systemd E2E：在 FRF 建 `zao-computer` 用户/worker 目录，手动跑一次 supervisor 生成命令（或集成脚本），确认 start/stop、端口、env 0600、清理；如无法在本次完成，明确记录。
