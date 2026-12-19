# C36-01：Docker 容器终端（后端 WebSocket/PTY）

> 状态：**待执行**。Cycle 36，2026-12-07。
> 范围：`crates/server/src/routes_terminal.rs`、`docs/ADR-040-容器终端.md`（新）。
> **不得改** 前端、其它路由、Docker crate 的类型/命令、冒烟脚本；不部署。
> 生产当前 **1.10.19 候选未部署**，生产运行 1.10.18；本任务不碰生产。

## 0. 目标与边界

文件页已有宿主机 PTY 终端（`GET /api/terminal/ws`）。本任务给**运行中的 Docker 容器**
增加终端：WebSocket 握手带 `container=<name>`，后端校验容器后以 PTY 启动
`docker exec -e TERM=xterm-256color -it <name> sh`。不提供任意 `exec` 命令、不提供
容器构建/推送/多机；不改宿主 shell 路径。

**硬线**：
- 只接受 `container` 查询参数；容器名必须过 `zaobot_docker::ContainerName::parse`，
  并通过 `DockerClient::inspect` 确认 `state == "running"`。不存在/未运行/非法名 → 4xx，
  不启动 PTY。
- 固定 argv：`docker exec -e TERM=xterm-256color -it <name> sh`；不经 shell、不接受用户命令；
  不把 `container` 拼进任何宿主路径。容器内没有 `sh` 时由 Docker 报错，PTY 退出，
  UI 显示退出；不静默换成宿主 shell。
- `container` 与 `path` 同时出现 → 400（语义冲突）；容器模式不使用宿主机 `path`/`shell`。
- 继续复用现有同源 Origin 校验、登录鉴权、每用户/全局终端配额、输入帧上限、空闲/最长
  生命周期、审计；终端审计 `terminal_open` / `terminal_close` 的 detail 在容器模式写
  `session=<id> container=<name>`（不写宿主 cwd、不写输入内容）。
- dry/只读无关：终端本身就是执行；容器终端不新增任何 HTTP 写端点。
- 不修改 Docker 容器；`docker exec` 只在容器内运行管理员输入的 shell。

## 1. ADR-040

新建 `docs/ADR-040-容器终端.md`，状态「已采纳」：
- 背景：文件页宿主机终端已存在；Docker 页只有日志/详情，没有容器内 shell；
  v1.0 曾明确不提供 `docker exec`/容器终端，本 ADR 解除该边界。
- 决策：仅运行中容器、固定 `sh`、容器名白名单、inspect 校验、同源/配额/审计复用；
  不提供任意命令、构建、推送、多机。
- 后果：管理员获得容器内排障能力；容器没有 `sh`（distroless）时不可用；仍以 root 执行，
  与宿主终端同等信任级别；不改变 Docker 隔离模型。

## 2. 后端实现

### 2.1 查询与目标

`TerminalQuery` 增加 `container: Option<String>`。在 `ws_handler` 中：
- 若 `container` 存在：
  - 若 `path` 也存在且非空 → 400「container 与 path 不能同时使用」。
  - `ContainerName::parse` 失败 → 400（不要回显原始超长输入）。
  - `state.docker.get(state.runner.clone()).await` 为 `None` → 503「Docker 不可用」。
  - `client.inspect(&name)`：失败 → 400/503（按 DockerError 映射，给出可读原因）；
    `state != "running"` → 400「容器 <name> 当前不在运行」。
  - 构造容器目标；`cols/rows` 仍按现有 `parse_size`。
- 否则保持现有 host 分支完全不变。

### 2.2 PTY 启动

把 `SessionCtx` 的 `cwd/shell` 改为目标枚举（或增加 `container: Option<ContainerName>`）：
```rust
enum TerminalTarget {
    Host { cwd: PathBuf, shell: PathBuf },
    Container { name: ContainerName },
}
```
- 把 `spawn_pty(shell, cwd, cols, rows)` 重构成可传入 `CommandBuilder` 的形式，例如
  `spawn_pty_command(command: CommandBuilder, cols, rows)`；宿主分支构造
  `CommandBuilder::new(shell).cwd(cwd)`，容器分支构造
  `CommandBuilder::new("docker")`，args `["exec","-e","TERM=xterm-256color","-it",name,"sh"]`，
  `env("TERM","xterm-256color")`、`env("COLORTERM","truecolor")`，不设 `cwd`/`SHELL`。
- 其余 reader/writer/退出/关闭/清理逻辑原样复用；不要复制两份 PTY 回收代码。

### 2.3 审计与 ready

- `terminal_open` detail：
  - host：`session=<id> cwd=<path>`（保持旧格式）；
  - container：`session=<id> container=<name>`。
- `terminal_close` 同样带上目标标识（host cwd / container name），再加 `exit_code`/原因。
- ready JSON 增加可选字段：`target: "host"|"container"`、`container: <name>`；
  host 保持 `cwd/shell`，container 给 `shell: "sh"`、`cwd: null` 或不给 cwd。
  前端只需识别 `container`；旧客户端不受影响。

## 3. 测试（server crate）

沿用 `routes_terminal.rs` 现有 WS 测试夹具；新增至少 8 个：
1. `container` 名非法（含 `/`、空格、超长）→ 400，不启动 PTY。
2. `container` + `path` → 400。
3. Docker 不可用（runner 探测失败）→ 503，不启动 PTY。
4. `inspect` 返回非 running → 400，不启动 PTY。
5. 运行中容器：用 PATH 里的假 `docker`（处理 `--version`/`inspect`，并对 `exec ... sh`
   `exec sh`）建立 WS，收到 ready（含 container），发送 `echo ok` 看到输出，关闭后
   `terminal_close` 审计含 `container=<name>`。
6. 审计 `terminal_open` 含 `container=<name>`，不含宿主 `cwd=`；容器名不写进日志以外的敏感字段。
7. 宿主终端既有测试全部不回归（`path` 分支、Origin、配额、超时）。
8. 配额：容器终端与宿主终端共用每用户/全局上限（达到上限 → Busy/429）。

> 测试不得在 FRF 上真实 `docker exec` 任意生产容器；用临时假 docker 脚本或确定不存在的
> 容器名；宿主 `/etc`、systemd、nginx 不变。

## 4. 验收

```bash
python scripts/devbox.py test -p zaobot-server --filter terminal
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py clippy -p zaobot-server
python scripts/devbox.py fmt-check
```

- 新增测试全过、server 全量不回归、clippy/fmt 绿。
- 证据 `dist/verify/c36-01/`；不跑前端/冒烟/release.py；不部署。
- 快照 `c36-01-pre`。

## 5. 交回内容

改动文件、ADR-040、测试数量与 8 类结果、假 docker 夹具说明、任何未覆盖环境
（无 Docker/无 sh 容器/rootless Docker）。
