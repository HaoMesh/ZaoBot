# ADR-052：Agent 运行时作为受管应用（pi 优先）

- 状态：**暂缓**（2026-12-09 设计完成；同日用户决定 ZaoBot 先保持简单模型接入，
  不引入外部 Agent 运行时。保留本 ADR 作为后续评估基础，未进入实现。）
- 关联：ADR-005（确认门）、ADR-045（MCP）、ADR-051（外部 Agent 提议）、
  `docs/评估-Agent内置还是外置.md`

## 0. 暂缓说明

用户最终判断 ZaoBot 是运维面板，不需要 pi/Rakazo 级别的 Agent 平台；
第一阶段只保留内置 Agent + 模型配置。本 ADR 不实施，文中 pin/运行时/插件
方案仅作参考。

## 1. 决策

ZaoBot 不把 pi/其他 Agent 的 TypeScript 代码复刻进 Rust，也不把通用 Agent 的
shell/文件工具内置进面板进程。ZaoBot 作为**控制面**，把外部 Agent 运行时当作
受管应用/服务：

- 安装、升级、启停、卸载运行时；
- 管理模型账号、默认模型、技能/插件目录、助手/角色；
- 代理聊天（RPC/HTTP），展示流式事件与会话；
- 执行仍走 ZaoBot 的工具/剧本/提案，批准在 ZaoBot UI；
- 运行时以独立用户/沙箱运行，不继承面板 root 权限。

第一个运行时是 pi；接口保持通用，后续可接 OpenClaw、hermes、deepseek-harness。

## 2. 运行时接口

统一抽象（后端 trait / 前端类型均按此建模）：

```text
status() -> installed/version/running/health/capabilities
install(version) / upgrade(version) / start() / stop() / uninstall()
chat(session, message, events) / abort()
sessions() / models() / skills() / plugins()
read_config() / write_config(patch)
```

能力按运行时实际支持显示；不支持的标签置灰或隐藏，不伪造状态。

## 3. pi 适配器

- **版本固定**：pi 官方 linux-x64 独立二进制（含运行时），例如 v1.8.0，
  安装包 SHA256 随 ZaoBot 发布内容固定，不从远端解析 `latest`。
- **通信**：`pi --mode rpc --no-session`，stdin/stdout JSONL；ZaoBot 作为 RPC
  客户端，事件流用于聊天/工具活动展示。
- **模型**：优先使用 pi 自带 provider 配置；ZaoBot 的模型账号可作为配置来源，
  但不把 API Key 写进日志/前端。
- **工具**：禁用 pi 自带的 shell/文件/编辑工具；只挂 ZaoBot 的 MCP 工具
  （read + propose）。需要执行时由 ZaoBot 生成提案，人批准后执行。
- **技能/插件**：pi skills/packages 放在运行时数据目录；安装前记录来源与信任
  级别；插件默认禁用，启用需要显式操作；不允许插件直接获得宿主 root。
- **目录**：`<data_dir>/agent-runtimes/pi/<version>/` 放二进制与配置，
  `<data_dir>/agent-runtimes/pi/data/` 放会话/技能；不写 `/usr/local`。

## 4. 安全边界

- 运行时使用独立系统用户（非 root）和 systemd 沙箱：
  `NoNewPrivileges=yes`、`ProtectSystem=strict`、`ProtectHome=yes`、
  `PrivateTmp=yes`、仅 `ReadWritePaths` 运行时数据目录；
- 只监听回环/Unix socket，ZaoBot 通过本机 RPC 驱动；不暴露公网端口；
- 不挂载宿主 `/etc`、`/root`、Docker socket；不继承面板的 master key；
- 插件/技能安装是显式动作，记录来源/哈希/信任级别；默认不自动更新；
- 模型 Key 只存在 ZaoBot 或运行时私有配置，权限 0600，不进入前端/日志/审计；
- 所有写操作仍走 ZaoBot 提案/剧本/再认证；运行时不得绕过。

## 5. UI

Agent 页统一为：

- 对话（默认）
- 助手列表：内置 Agent + 已安装运行时（pi 等），显示状态/版本/模型/能力
- 技能管理：内置工具与运行时技能/插件；按能力显示
- 设置：模型账号、预算、默认模型；运行时安装/升级入口

旧「能做什么」并入技能管理；系统设置不再保留模型/Agent 分段。

## 6. 分阶段

1. **运行时骨架**：pi 二进制安装/校验/启停/状态；Agent 页助手列表真实状态。
2. **聊天 RPC**：pi 会话、流式事件、取消；只读工具；失败回退内置 Agent。
3. **模型/助手**：模型账号、默认模型、助手/角色配置。
4. **技能/插件**：技能目录、启停、来源/信任；插件市场后置。
5. **审批闭环**：运行时提议 → ZaoBot 待批准 → 剧本执行；审计完整。

## 7. 不做什么

- 不把 pi 的 TS 源码逐行复刻成 Rust；
- 不让运行时以 root 或宿主 shell 权限运行；
- 不把插件/技能安装做成静默自动更新；
- 不在第一版做渠道（飞书/微信等）与完整插件市场。
## 8. Spike 结果（2026-12-09，FRF，非 root）

- 下载 pi v1.8.0 `pi-linux-x64.tar.gz`（59,026,468 B），SHA256
  `acb943e33e71fe6f4db786f869724d3f43fa20dccac5d6b6b7e0d7461831a2f0`，
  `sha256sum -c` 通过；解压后 `pi` 可执行文件约 123 MB（含运行时/资源）。
- 以普通用户 `zaoss` 运行 `./pi --version` 输出 `1.8.0`；`--help` 确认存在
  `--mode rpc`、`--no-session`、`--no-tools`、`--no-builtin-tools`、
  `--agent-dir`、`--session-dir`、`pi mcp` 等参数。
- `printf '{"id":"s1","type":"get_state"}\n' | ./pi --mode rpc --no-session
  --no-tools --agent-dir <tmp>` 返回成功响应；无模型时 model 为 unknown，
  stderr 只提示未配置 provider。
- 结论：官方独立二进制可在 Debian 13 非 root 运行，RPC 可用，
  `--no-builtin-tools` 可禁用 shell/文件工具；满足 ADR-052 的运行时形态。
- 待定：pi 包随 ZaoBot 离线包内置，还是安装时按固定 SHA 下载；需在运行时
  安装阶段单独决定。
