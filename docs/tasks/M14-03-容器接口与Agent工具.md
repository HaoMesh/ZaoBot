# M14-03 容器接口与 Agent 工具

> 依赖 M14-01（`zaobot-docker` 已合入）、M14-02（动作与内置剧本已合入，内置剧本现为 26）。
> 先读：`docs/ADR-015-容器管理.md`、`crates/server/src/routes_site.rs` /
> `routes_firewall.rs`（只读接口的写法）、`crates/server/src/propose.rs`（AgentTools 的工具怎么加）、
> `crates/server/src/state.rs` 的 `set_zaobot_value` 注入点、`crates/server/src/lib.rs` 的路由表。
>
> **当前状态**：工具总数 14，本任务 +2（`container_inspect` / `container_logs`）→ 16；
> 内置剧本 26，本任务 +7 → 33（两处数量断言都要同步）；AppState 已注入
> `zaobot.data_dir` 与 `zaobot.nginx_include`，本任务还要注入
> `zaobot.compose_root = <data_dir>/compose`（M14-02 的 compose 校验依赖它）。

## 接口：只读，写操作没有接口

**容器页的所有写操作都通过剧本执行**（M14-02 的动作 + 本任务的内置剧本），
没有 `POST /api/containers/{name}/stop` 这类接口。理由：

- 写入只有一条路径（剧本 → 引擎 → 动作），guard、审计、超时、报告只有一套
- Agent 与人的写操作走同一条路径，只是入口不同
- 「谁能写」由剧本的 `requires` 与 draft 批准控制，不在路由层再发明一套

如果你觉得某个操作应该有直连接口，写进回复，**不要加**。

## 可改文件

```
Cargo.toml                              workspace 依赖（如有）
crates/server/Cargo.toml                加 zaobot-docker 依赖
crates/server/src/state.rs              DockerClient 的持有与探测缓存
crates/server/src/routes_containers.rs  新建：只读接口
crates/server/src/lib.rs                路由注册
crates/server/src/propose.rs            Agent 三个只读工具
crates/playbook/playbooks/container_ctl.yaml      内置剧本
crates/playbook/playbooks/container_remove.yaml   内置剧本
crates/playbook/playbooks/image_pull.yaml         内置剧本
crates/playbook/playbooks/image_remove.yaml       内置剧本
crates/playbook/playbooks/volume_remove.yaml      内置剧本
crates/playbook/playbooks/network_remove.yaml     内置剧本
crates/playbook/playbooks/docker_cleanup.yaml     内置剧本
crates/playbook/src/builtin.rs          内置清单加七个
scripts/smoke-agent.py                  仅「十四个工具」那一条数量断言（14 → 16）
```

不许碰：`crates/docker`、`crates/server/web/**`、`scripts/**`、M14-02 已定的动作实现。

## 一、状态与探测（`state.rs`）

```rust
/// 首次访问时才探测 docker。None 表示「还没探测过」或「探测过但没装」，
/// 用 detected 标志区分——不要用 Option 表达三态。
pub struct DockerState {
    inner: Mutex<DockerCache>,
}
struct DockerCache {
    detected: bool,
    client: Option<DockerClient>,      // NotInstalled / DaemonUnavailable 时为 None
    reason: Option<String>,            // 没装/连不上的原因，给界面看
}
impl DockerState {
    pub async fn get(&self, runner: Arc<dyn CommandRunner>) -> Option<DockerClient>;
    pub fn invalidate(&self);          // ?refresh=1 或用户点「重新检测」
}
```

- 探测 = `DockerClient::detect(runner)`，失败把 `DockerError` 的 Display 存进 `reason`
- 探测一次后缓存；daemon 中途挂了怎么办：**调用失败时不自动重探**，接口返回 503
  「Docker daemon 无法连接」+ hint，页面上「重新检测」按钮调 `?refresh=1` 重探。
  自动重探会让每个列表请求都可能变成 `docker --version` + 列表两次调用

## 二、只读接口

全部 `AuthUser` + M12-03 的「短」组。全部只读。

```
GET /api/containers/status           → { "installed": true, "daemon": true, "reason": null, "version": "27.1.1" }
     ?refresh=1 强制重探
GET /api/containers?all=1            → { "items": [Container], "df": DfReport|null }
GET /api/containers/{name}           → { "item": ContainerDetail }
GET /api/containers/{name}/stats     → { "item": ContainerStats }
GET /api/containers/{name}/logs?tail=200 → { "text": "…" }
     （超限时 runner 已在文本末尾追加「…（输出被截断，原始 N 字节）」，原样透传；
       M12-02 的 CmdOutput 没有 truncated 布尔字段，不要为它改 crates/tools）
GET /api/images                      → { "items": [Image] }
GET /api/volumes                     → { "items": [Volume] }
GET /api/networks                    → { "items": [Network] }
GET /api/compose/projects            → { "items": [ComposeProject] }
```

- `all` 缺省 1（容器页要看全部，包括已停止的）
- `logs` 的 `tail` 夹到 1~2000，缺省 200
- 响应体就是 M14-01 的结构体序列化（M14-01 的「序列化」一节要求它们都实现了 `Serialize`）。
  如果实际没有，写进回复，不在本任务改 `crates/docker`
- 名字进路由前过 `ContainerName::parse`，非法 → 400（不要传给 docker 让它报错）
- 错误映射：

| DockerError | HTTP | error 文案 | hint |
|---|---|---|---|
| `NotInstalled` | 400 | 这台机器没有安装 Docker | 环境页可以查看安装状态 |
| `DaemonUnavailable` | 503 | Docker daemon 无法连接 | 检查 docker 服务与面板进程的 docker 组权限 |
| `NotFound` | 404 | 该容器不存在 | 可能刚刚被删除，刷新列表 |
| `Timeout` | 504 | Docker 响应超时 | |
| 其它 | 500 | 内部错误 | 详情已记入面板日志 |

`df` 附带在列表响应里，但只在该请求带了 `?df=1` 时才查（`docker system df` 要 1~3 秒）。
页面首屏带 `df=1`，之后 5 秒轮询不带。

### Compose 项目的 managed 标记

`compose_projects(zaobot_compose_root)` 的根是 `<cfg.data_dir>/compose`。
非 managed 项目在列表里也返回，`managed: false`，前端只展示不给操作。

同一个根要注入剧本引擎：`state.rs` 创建/持有 Engine 的地方调
`engine.set_compose_root(cfg.data_dir.join("compose"))`（M14-02 加的 setter）。
不注入的话 compose 动作会以「未配置」拒绝——这是 fail-closed，不是 bug。

## 三、七个内置剧本

名字与文件：

| id | 名称 | danger | 参数 |
|---|---|---|---|
| `container_ctl` | 容器启停 | false | `name`(string), `verb`(choice: start/stop/restart/pause/unpause) |
| `container_remove` | 删除容器 | **true** | `name`(string), `force`(bool 缺省 false) |
| `image_pull` | 拉取镜像 | false | `image`(string) |
| `image_remove` | 删除镜像 | **true** | `image`(string), `force`(bool 缺省 false) |
| `volume_remove` | 删除数据卷 | **true** | `volume`(string) |
| `network_remove` | 删除网络 | **true** | `network`(string) |
| `docker_cleanup` | 清理未使用对象 | **true** | `scope`(choice: dangling_images/stopped_containers/unused_networks/build_cache) |

都是单步剧本，动作即上面那张表。除 `container_ctl` 与 `image_pull` 外全部 `danger: true`
（删容器、删镜像、删卷、删网络、清理），审批与前端确认按既有规则走（ADR-005）。

`builtin.rs` 的内置数量断言跟着改（现在 9，M14-02 的 `compose_apply` / `compose_down`
加这里的七个，合起来核对，以实际为准，不要按本文件的数字硬编码）。

## 四、Agent 两个新只读工具（`propose.rs` 的 `AgentTools`）

**列表复用已有的 `docker_ps`**（14 个工具里的那个，已能列出容器与状态），
不要新增重复的 `container_list`——两个列表工具只会让模型选错。ADR-015 的
「后果」一节也只承诺 inspect 与 logs 两个。

| 工具 | 参数 | 返回 |
|---|---|---|
| `container_inspect` | `name` | M14-01 的 `ContainerDetail`（**不含 env 值**） |
| `container_logs` | `name`, `tail?: 1..500`（缺省 100） | 日志文本，整体再受 `max_tool_result_chars` 截断 |

- 工具在 docker 不存在时返回 `ok:false, kind:"unavailable", error:"这台机器没有安装 Docker"`，
  不让 Agent 猜
- **不加任何写工具**。用户要停容器，Agent 提议 `container_ctl` 剧本——那是 draft 通道
- 工具 schema 与现有的一样用 schemars 生成；工具总数 14 → 16，
  `scripts/smoke-agent.py` 里那条断言与文案一起改（「十四个工具」→「十六个工具」）

## 五、测试（≥ 20，`crates/server`）

用 `MockRunner` 喂 M14-01 测试里同款的 JSON 输出。`AppState::for_test` 需要能注入
runner（现有测试辅助是否已支持，见 `state.rs`；不支持就加一个 `with_runner`，别改生产路径）。

| 组 | 用例 |
|---|---|
| status | 没装 → `installed:false` 且 reason 非空；装了 → version 正确；`?refresh=1` 重新探测（计数桩断言两次 detect） |
| 列表 | 三个容器；`all=0` 时命令带 `--filter status=running`？——按 M14-01 的 `list_containers(all)` 语义断言；`?df=1` 才调用 `system df` |
| 详情 | 正常返回；名字非法 400 且没有起子进程；不存在 404 |
| 日志 | tail 越界被夹；超长输出的截断提示行原样透传 |
| compose | 返回 managed 与外部项目各一，字段正确 |
| 错误映射 | 五类 DockerError 各一条，状态码与文案按上表 |
| 剧本 | 七个内置剧本能被列出且参数定义正确；`container_remove` / `docker_cleanup` 是 danger |
| Agent | `container_inspect` 结果里不含 `DB_PASSWORD`（沿用 M14-01 的夹具）；`container_logs` 的 tail 被夹到 1..500；docker 不存在时 `kind:"unavailable"`；`specs()` 里没有写工具；没有新增 `container_list`（列表仍由 `docker_ps` 提供） |

## 验收

```bash
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py check
python scripts/smoke-agent.py
```

冒烟会在 FRF 的真实 Docker 上跑。**只读**部分可以直接跑；任何写操作（启停、pull、prune）
冒烟里**不许碰现有的容器**，只能在 M14-06 里用一次性容器做。

## 硬约束

1. 不新增写接口。四个剧本里的动作是唯一写路径
2. `crates/docker` 不改；缺 `Serialize` 就在回复里列出来
3. 接口只读、只返回 M14-01 定义过的字段，不自己拼 docker 命令
4. `crates/server/web/**` 不动（旧前端没有容器页，新页面在 M14-04）
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- 探测缓存的三态你是怎么表达的，为什么不用 Option 一种
- `?df=1` 的取舍（首屏慢 1~3 秒换一次数据）
- 七个剧本的 danger 标记你调整了哪一个没有，为什么
- 内置剧本总数的前后数字
- Agent 工具返回里有没有任何 docker 原始 stderr 可能泄露宿主路径
