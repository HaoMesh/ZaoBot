# M14-01 `crates/docker`：只读查询层

> M14 的第一份，只做查询，不做任何写操作（写操作在 M14-02，以剧本动作的形式）。
> 先读：`docs/ADR-015-容器管理.md`（全文，尤其是决策一、四、六）、
> `crates/discover/src/container.rs`（现有探测，复用它的判断而不是重新发明）、
> `crates/tools/src/runner.rs`（`CommandRunner`，M12-02 之后是它的 v2）。

## 这个 crate 是什么

一个类型化的 Docker CLI 封装。**没有 HTTP 客户端**、**没有 socket**、**没有 shell**。
所有交互是 `CommandRunner::exec(CmdSpec)` 的一个 argv 数组加一个超时。

它不依赖 `crates/server`、不依赖 `crates/core`，只依赖 `crates/tools`（拿 runner 与错误类型）。
它不知道「面板」「剧本」「Agent」这些概念——M14-03 才把它接进去。

## 可改文件

```
Cargo.toml                        workspace members 加 crates/docker
crates/docker/Cargo.toml          新建
crates/docker/src/lib.rs          新建：DockerClient
crates/docker/src/types.rs        新建：newtype 与结构体
crates/docker/src/parse.rs        新建：输出解析
crates/docker/src/error.rs        新建：错误分类
```

不许碰：`crates/tools`（有需要就写进回复）、`crates/server`、`crates/discover`、`scripts/**`。

依赖：M12-02 已合入（`CmdSpec` 有 timeout 与有界输出）。

## 一、newtype（`types.rs`）

照 ADR-015 决策六：

```rust
/// docker 名字的公共规则：[a-zA-Z0-9][a-zA-Z0-9_.-]*，长度 1..=255。
/// 首字符必须是字母或数字——以 `-` 开头的「名字」会被 docker 当成选项。
macro_rules! docker_name { ($t:ident) => { … } }
docker_name!(ContainerName);
docker_name!(VolumeName);
docker_name!(NetworkName);

/// [a-z0-9][a-z0-9_-]*，≤ 63。compose 的项目名规则更严（只许小写）。
pub struct ProjectName(String);

/// name[:tag][@digest]；name 允许 registry:port/namespace/name。
/// tag 不含 `:`；digest 是 sha256:<64 hex>。
pub struct ImageRef(String);
/// 镜像删除也接受 id：sha256:<64 hex> 或 12 位以上的十六进制短 id。
pub struct ImageId(String);
```

每个 newtype：

- `parse(&str) -> Result<Self, DockerError>`
- `as_str(&self)`
- 拒绝：空串、以 `-` 开头、含空白、含控制字符、含 `..`（名字里出现 `..` 没有合法用途，
  多一道廉价的墙）
- 用它们做测试：`--privileged`、`foo bar`、空串、300 字符、中文名全部被拒

## 二、客户端（`lib.rs`）

```rust
pub struct DockerClient {
    runner: Arc<dyn CommandRunner>,
    bin: String,              // find_binary 的结果，缺省 "docker"
}

impl DockerClient {
    /// 探测不到 docker 时返回 DockerError::NotInstalled，而不是 panic
    pub async fn detect(runner: Arc<dyn CommandRunner>) -> Result<Self, DockerError>;

    pub async fn version(&self) -> Result<String, DockerError>;

    pub async fn list_containers(&self, all: bool) -> Result<Vec<Container>, DockerError>;
    pub async fn inspect(&self, name: &ContainerName) -> Result<ContainerDetail, DockerError>;
    pub async fn stats(&self, name: &ContainerName) -> Result<ContainerStats, DockerError>;
    pub async fn logs(&self, name: &ContainerName, tail: u32) -> Result<String, DockerError>;

    pub async fn list_images(&self) -> Result<Vec<Image>, DockerError>;
    pub async fn list_volumes(&self) -> Result<Vec<Volume>, DockerError>;
    pub async fn list_networks(&self) -> Result<Vec<Network>, DockerError>;
    pub async fn system_df(&self) -> Result<DfReport, DockerError>;

    /// 从容器标签反推的 compose 项目（只读）。没有 compose 容器时返回空表。
    /// `zaobot_compose_root` 是 data_dir/compose，用于判定 managed。
    pub async fn compose_projects(
        &self,
        zaobot_compose_root: &str,
    ) -> Result<Vec<ComposeProject>, DockerError>;
}
```

所有调用统一：

- 超时：查询 10 秒，`system df` 30 秒，`logs` 10 秒，`stats` 20 秒（它要采两次）
- 输出上限 512 KB（`CmdSpec::max_output`，M12-02 的有界读）。**截断由 runner 负责**：
  超限时 stdout 末尾会被追加一行「…（输出被截断，原始 N 字节）」。本 crate 不自己
  截断、不解析这一行（`logs` 原样返回给上层展示）。注意 M12-02 的 `CmdOutput`
  **没有** `truncated` 布尔字段，也不要为它去改 `crates/tools`
- `bin` 里放 `"docker"`（本 crate 不依赖 `crates/discover` 的 `find_binary`）——
  能不能用由 `detect()` 跑 `docker --version` 判定
- 失败时把 stderr 第一行带进错误（`DockerError::Command { code, stderr_first_line }`）

## 三、输出解析（`parse.rs`）

### 容器列表

`docker ps -a --format '{{json .}}'`，一行一个 JSON 对象。取这些键（缺失不报错）：

| docker 字段 | 结体字段 | 处理 |
|---|---|---|
| `Names` | `name` | docker 会拼 `a,b`（`--format` 在 `ps` 里是单个）；取第一个，其余丢弃 |
| `Image` | `image` | 原样 |
| `State` | `state` | `running` / `exited` / `paused` / `restarting` / `created` / `dead` |
| `Status` | `status_text` | 展示句，如 `Up 3 hours` |
| `Ports` | `ports` | **字符串原样保留**，不在这一层解析端口映射（M14-03 需要时再拆） |
| `CreatedAt` | `created_at_text` | 原样。需要排序时用 `{{.CreatedAt}}` 的 ISO 字符串，不自己转 |
| `Labels` | — | 解析成 `HashMap<String,String>`（`k=v,k=v`），供 compose 反推 |

`Container` 结构体里带 `compose_project: Option<String>`，从
`com.docker.compose.project` 标签取；同时 `compose_service`、`compose_working_dir`。
没有标签则为 `None`。

### inspect

完整 JSON（`docker inspect <name>` 返回一个数组，长度为 1）。**不要为每个字段建结构体**——
只反序列化需要的子树，其余忽略：

```rust
pub struct ContainerDetail {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub started_at: Option<String>,
    pub restart_count: u64,
    pub exit_code: Option<i64>,
    pub health: Option<String>,          // State.Health.Status
    pub mounts: Vec<MountInfo>,
    pub env_count: usize,                // 只给数量，不返回环境变量值（可能含密钥）
    pub command: Vec<String>,
    pub ports: Vec<PortBinding>,
}
```

`Config.Env` 的值可能含数据库口令、API Key——**只计数，不返回**。这是硬约束。

### stats

`docker stats --no-stream --format '{{json .}}' <name>`。字段是字符串，要解析：

- `CPUPerc: "0.12%"` → `f64`
- `MemUsage: "1.2MiB / 2GiB"` → 解析两段（`B`、`KiB`、`MiB`、`GiB`、`kB`？docker 用二进制单位）
- `MemPerc`、`NetIO: "1.2kB / 3.4kB"`、`BlockIO`、`PIDs: "12"`

解析失败返回原始字符串并存进 `raw` 字段，不报错（不同 docker 版本的单位写法有差异）。

### 镜像 / 卷 / 网络 / df

都用各自的 `--format '{{json .}}'`。字段集合按 docker 25~27 的并集取，缺的用默认值。
`docker system df --format '{{json .}}'` 每行一个类型（Images / Containers / Local Volumes / Build Cache），
字段 `TotalCount`、`Size`、`Reclaimable`。尺寸解析复用 stats 的同一个函数。

### compose 项目

从 `list_containers(true)` 的结果按 `compose_project` 聚合：

```rust
pub struct ComposeProject {
    pub name: ProjectName,
    pub services: Vec<String>,         // compose_service，去重
    pub container_count: usize,
    pub running_count: usize,
    pub working_dir: Option<String>,
    /// working_dir 非空时固定为 `<working_dir>/compose.yaml`，否则 None。
    /// 前端不许自己拼这个路径——拼法只有这一处。
    pub file: Option<String>,
    pub managed: bool,                 // working_dir 是否在 data_dir/compose 下（ADR-015 决策三）
}
```

`managed` 需要 `data_dir` 参数——`compose_projects(&self, zaobot_compose_root: &str)`。
不是 managed 的项目在 UI 上标「由外部创建」，本 crate 不给它们任何操作入口（那是 server 层的事）。

## 四、错误分类（`error.rs`）

```rust
pub enum DockerError {
    NotInstalled,
    /// 常见于面板进程不在 docker 组：stderr 含 "permission denied" 或 "connect: no such file"
    DaemonUnavailable(String),
    /// 容器/镜像/网络不存在
    NotFound(String),
    Command { code: i32, stderr: String },
    BadOutput(String),
    Timeout,
}
```

分类规则（全部基于 stderr 文本，写进测试）：

| stderr 特征 | 分类 |
|---|---|
| `command not found` / 二进制不存在 | `NotInstalled` |
| `permission denied while trying to connect` / `Cannot connect to the Docker daemon` | `DaemonUnavailable` |
| `No such container` / `No such image` / `No such volume` / `No such network` | `NotFound` |
| 其它非零退出 | `Command` |
| 超过超时 | `Timeout` |

`Display` 实现给一句人话，供上层直接展示。

## 五、序列化

所有公共结构体（`Container`、`ContainerDetail`、`ContainerStats`、`Image`、`Volume`、
`Network`、`DfReport`、`ComposeProject`、`MountInfo`、`PortBinding`）都要
`#[derive(Debug, Clone, Serialize)]`，字段名用 snake_case 原样输出。
M14-03 的接口直接返回它们，不在 server 层再定义一套 view 类型——
这些数据本来就是给界面看的，没有需要隐藏的字段（env 值已经在解析层就丢掉了）。

## 六、测试（≥ 26，全部用 `MockRunner`）

夹具 JSON 手写在测试模块里（照 docker 25 的真实输出形状）。**不启动 docker**。

| 组 | 用例 |
|---|---|
| newtype | 合法名字通过；`-f`、`--all`、空串、「a b」、带 `\n`、`a/../../b` 被拒；image 的 tag 与 digest 形态 |
| 列表 | 三行 JSON 解析出三个容器；缺 `State` 时不 panic、state 为空；`Labels` 解析出 compose 三元组；没有标签则为 None |
| inspect | 取到 restart_count / exit_code / health；**返回结构里没有任何 env 值**（写一条断言：调试格式化后不含夹具里的 `DB_PASSWORD=…`） |
| stats | `0.12%` → 0.12；`1.2MiB / 2GiB` → 1258291 / 2147483648；`PIDs "12"` → 12；非法单位回退到 raw |
| 尺寸 | `1.5GB`？docker 用 `GiB` 与 `kB` 两种，两种都测；`0B` |
| compose | 两个容器同项目聚合、服务去重、running_count 正确；managed 判定 |
| 错误 | 五类 stderr 各一条映射；超时映射；非零退出带第一行 |
| 调用规格 | 用 `MockRunner::specs()` 断言：列表/查询超时 10s、`system df` 30s、`stats` 20s、`logs` 10s，`max_output` 都是 512KB；名字作为独立 argv，没有 shell 拼接 |
| 探测 | `docker --version` 失败 → `NotInstalled` |

## 验收

```bash
python scripts/devbox.py test -p zaobot-docker
python scripts/devbox.py check                     # 其它 crate 不受影响
```

## 硬约束

1. 一个新 crate，不改别的 crate。`Cargo.toml` 的 workspace members 加一行
2. 不引第三方 crate（serde 与既有的 workspace 依赖除外）
3. 不启动容器、不连 daemon 的测试——全部 MockRunner
4. 环境变量值永远不离开这个 crate（只计数）
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- `docker ps --format '{{json .}}'` 的字段里，你实际依赖了哪些、哪些用不到
- `MemUsage` 的单位集合你是按什么确定的（贴一条 docker 源码或文档的依据）
- `compose_projects` 为什么放在这个 crate 而不是 server 层
- 新 crate 让 `check` 的测试总数从多少到了多少
