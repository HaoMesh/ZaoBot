# M15-01 `crates/files`：路径策略、读写、目录操作

> M15 的第一份。只做库与测试，不接 HTTP。

## 〇、修订（2026-11-21，对照当前代码后追加；与下文冲突时以本节为准）

任务书写于 11-19，之后落了安全冲刺、TLS、容器线。下面每条都是读代码核对过的事实或由此改的决定。

**派发时机**：R-04（0.4.0）出包之后。本任务要改根 `Cargo.toml`，R-04 也改它的 version 行，
而且发布包按当前工作树构建。

### 依赖与工程

1. 根 `Cargo.toml` 要改两处：`members` 加 `crates/files`，`[workspace.dependencies]` 加
   `zaobot-files = { path = "crates/files" }`（照 `zaobot-docker` 那一行）。只动这两行。
2. `sha2`、`hex` 已经是 workspace 依赖（core / server 在用）。**本任务没有任何新依赖**；
   `crates/files/Cargo.toml` 写法照 `crates/docker/Cargo.toml`（`*.workspace = true`，
   tokio 只进 dev-dependencies）。
3. 整个 crate 是 unix 专用（mode / uid / 软链）。在 `lib.rs` 顶部 gate 掉非 unix，
   不要留下只在 Linux 才暴露的编译错误或 clippy 警告。

### 命令执行器是异步的

4. `zaobot_tools::runner::CommandRunner::exec(spec).await` 是 async（`runner.rs:186`）。所以：
   - `compress` / `extract` 是 `async fn`，`FileSystem` 持有 `Arc<dyn CommandRunner>`
   - 其余函数（列目录、读、写、目录操作）保持同步——调用方（M15-02 / M15-04）用
     `spawn_blocking` 包。不要为了「统一」把它们也改成 async
5. `CmdSpec` 的缺省值对归档不够用，必须显式设：
   - 缺省超时 30 秒 → 列条目设 120 秒，压缩 / 解压设 30 分钟
   - 缺省 `max_output` 是每个流 512 KB，超出时 runner **不报错**，而是截断并在 stdout 末尾追加
     一行 `…（输出被截断，原始 N 字节）`（`runner.rs:694`）。10 万条目的清单远超 512 KB
   - 列条目时把 `max_output` 提到 32 MB；**只要输出里出现截断标记就整包拒绝**
     （「条目过多」）。绝不允许对一份被截断的清单做安全校验后放行——那等于后半个包没检查。
     这一条要有测试（用 `MockRunner` 喂一份带截断标记的清单）
6. 列条目与解压都设 `LC_ALL=C`（`CmdSpec::env`），清单格式不随机器语言变。
   GNU tar 列表里特殊字符是转义输出的（换行显示成 `\n`），按行解析前先确认这一点并写一条
   「文件名含换行 / 空格 / 中文」的测试；解析不了的行 → 整包拒绝，不猜。

### 策略（ADR-016 补充决策，先读那一节）

7. 禁区增加 `<data_dir>/tls/selfsigned.key`（`Config::selfsigned_paths()`，M18-01 的产物）。
   列目录时同样不出现。
   同理加 `<data_dir>/zaobot.lock`（R-04d 的单实例锁文件）：它被删掉重建后，第二个 serve 会锁住
   另一个 inode，互斥就失效了。
8. 新增 `classify_for_agent`：在 `classify` 之上叠加 ADR-016 决策九的凭据清单，命中返回
   新的 `FileError::Secret`。再加一个 `looks_like_private_key(content: &str) -> bool`
   （含 `-----BEGIN` 与 `PRIVATE KEY-----`）。凭据清单逐条照 ADR 实现，每条至少一个测试，
   外加「经软链访问仍命中」「`authorized_keys` / `*.pub` 不命中」两条对照。
   `read_text_for_agent` 走这条路径并做内容检查；`list_dir` 不变（Agent 列目录时照常看见名字）。
9. `host_config_roots` 由调用方传入，crate 提供 `default_host_config_roots()`：
   `/etc/nginx /etc/ssh /etc/docker /etc/mysql /etc/postgresql /etc/php /etc/fail2ban /etc/ufw /etc/firewalld`
   （后四个是安全冲刺之后面板会写的地方）。不存在的根跳过，不报错。

### 备份

10. 剧本的 `file_write` 动作把备份放在原文件旁边，名字是 `<path>.bak-zaobot-<unix>`（S-04b）。
    文件页的备份放 `<data_dir>/backups/files/`。**这是两套机制，各管各的，不要合并，
    也不要去读 playbook crate。**
11. 把备份做成公共函数 `backup_host_config(&self, real: &Path) -> Result<Option<PathBuf>>`
    （非 HostConfig 或目标不存在返回 `None`）。M15-02 的上传覆盖要调它。

### 上传的落盘（给 M15-02 用，规则仍在本 crate）

12. 新增一对函数，HTTP 层只负责往临时文件里灌字节：

    ```rust
    pub fn begin_upload(&self, dest: &Path, overwrite: bool) -> Result<UploadSlot>;
    // classify（Forbidden / ReadOnly 拒绝）；!overwrite 且目标存在 → Conflict；
    // 返回同目录临时路径 `.zaobot-upload-<8 hex>` 与解析后的最终路径
    pub fn commit_upload(&self, slot: UploadSlot, backup_dir: &Path) -> Result<UploadOutcome>;
    // 再查一次冲突（防竞态）→ HostConfig 覆盖先备份 → rename → 返回字节数与备份路径
    pub fn abort_upload(&self, slot: UploadSlot);          // 删临时文件，幂等
    ```

    临时文件名以 `.zaobot-upload-` / `.zaobot-tmp-` 开头的条目，`list_dir` 不列出。

### 归档

13. 解压**只落普通文件与目录**。软链、硬链接、设备、管道条目全部跳过并写进 `skipped`
    （硬链接是新增的：它同样能指到目标目录之外）。做法是「只把通过校验的条目名单交给
    tar / unzip」（例如 `tar --null --verbatim-files-from -T -` 从 stdin 给名单，或等价做法）；
    **不允许「先全部解出来再删软链」**。解压后的越界扫描保留，作为第二道。
14. tar 解压加 `--no-same-owner`；`overwrite: false` 时已存在的文件跳过并列入 `skipped`
    （ADR-016 决策六），不是报错。
15. 压缩先写 `<dest>.zaobot-tmp-<8 hex>`，成功才 rename；`dest` 落在任一 `source` 之内 → 拒绝
    （把自己打进自己）。失败或被取消时不留半截包。
16. `zip` / `unzip` 在目标机器上可能没装（FRF 也可能没有，**不许在 FRF 装包**）。
    运行时缺失 → `FileError::Unavailable("未安装 unzip")`；测试里 zip 相关用例在缺失时
    `eprintln!` 一行「跳过：未安装 zip」后返回，并在回复里说明 FRF 上实际跑没跑。
17. `FileError` 增加 `Unavailable(String)` 与 `Secret(String)`。

### 测试环境

18. FRF 上跑测试的不是 root。`chown` 继承属主的测试只验证「同属主时不报错」；
    需要 root 的分支照 M12-05b 的做法 root-gated 并如实说明跳过。
19. 「rename 跨盘」用 `/dev/shm` 与临时目录；两者在同一设备时可见地跳过。
20. 测试数下限从 40 提到 **60**（凭据清单、截断清单、硬链接、上传槽位都是新增）。

### 回复里多说明三条

- 截断标记的检测写在哪，`MockRunner` 的那条测试叫什么
- 「只解出通过校验的条目」最终用的命令行（tar 与 unzip 各贴一行 argv）
- 凭据清单里你认为最容易漏的一类，以及 `.pem` 的内容检查在哪一步做
> 先读：`docs/ADR-016-文件管理.md`（全文，决策一到决策六）、
> `crates/playbook/src/guard.rs`（ADR-007 的既有边界实现，路径归一与白/黑名单的写法）、
> M12-02 的 `CmdSpec`（tar/zip 走它）。

## 这个 crate 是什么

文件操作的全部规则都在这里：**哪些路径能碰、怎么写、删之前算什么**。
HTTP 层（M15-02）与 Agent 工具（M15-04）调用它，自己不实现规则——
这是 ADR-016「禁区判断做成一个函数，三处共用」的落法。

不依赖 `crates/server`、`crates/playbook`。依赖 `crates/tools`（runner 与错误）。

## 可改文件

```
Cargo.toml                    workspace members 加 crates/files
crates/files/Cargo.toml       新建
crates/files/src/lib.rs       FileSystem 门面
crates/files/src/policy.rs    路径策略
crates/files/src/read.rs      列目录与读文本
crates/files/src/write.rs     原子写、备份、并发校验
crates/files/src/ops.rs       改名、复制、删除、权限
crates/files/src/archive.rs   压缩解压
crates/files/src/error.rs
```

不许碰其它 crate、`scripts/**`、`crates/server/web/**`。

## 一、路径策略（`policy.rs`）

```rust
pub struct Policy {
    pub data_dir: PathBuf,          // canonical
    pub host_config_roots: Vec<PathBuf>,  // /etc/nginx /etc/ssh /etc/docker /etc/mysql /etc/postgresql
}

pub enum Access {
    /// 可以读写
    Free,
    /// 可以读写，但保存要备份并提示
    HostConfig,
    /// 任何角色都不可见（连列表里都不出现）
    Forbidden(&'static str),
    /// 可读不可写
    ReadOnly(&'static str),
}
```

`classify(&self, path: &Path) -> Result<Resolved, FileError>`：

1. 解析真实路径：目标不存在时解析**父目录**再拼上末段名（新文件/待创建目录都要能判断）。
   解析失败（父目录不存在等）→ `NotFound`
2. 禁区，按解析后的路径判断：
   - `master.key`（恰好等于 `<data_dir>/master.key`）
   - `zaobot.db`、`zaobot.db-wal`、`zaobot.db-shm`
   - 返回 `Forbidden`，错误文案统一「该路径受面板保护」，**不暴露为什么**
3. `/proc`、`/sys`、`/dev`：读 `ReadOnly("这是内核接口…")`；写拒绝
4. 在 `host_config_roots` 之下 → `HostConfig`
5. 其余 → `Free`

`Resolved { real: PathBuf, access: Access }`。所有公开操作第一步都是 `classify`。

软链：解析后的真实路径落在禁区 → `Forbidden`（软链绕不过去）。列表时条目本身可以显示，
点进去再报错——但 `master.key` 与 `zaobot.db*` 连条目都不列（决策一）。

## 二、列目录与读文本（`read.rs`）

```rust
pub struct FileEntry {
    pub name: String,
    pub kind: EntryKind,        // file | dir | symlink | socket | pipe | device | other
    pub size: u64,
    pub mode: u32,              // 权限位（不含类型）
    pub uid: u32, pub gid: u32,
    pub mtime: i64,
    pub link_target: Option<String>,
    /// symlink 时解析后的访问等级，供界面标「链到禁区」
    pub access: Option<String>,
}

pub fn list_dir(&self, path: &Path, limit: usize) -> Result<Listing, FileError>;
pub struct Listing {
    pub entries: Vec<FileEntry>,
    pub total: usize,
    pub truncated: bool,
    /// 这个目录本身的访问等级：free / host_config / readonly（序列化成这些字符串）
    pub access: String,
}
```

- 排序：目录在前，然后按名字（不区分大小写）排
- `limit` 缺省 2000，超出 `truncated: true` 并给总数（`read_dir` 全量数一遍是 O(n)，
  大目录只数不 stat）
- 单个条目的 `stat` 失败（竞态：列完被删）→ 跳过该条，不整体失败
- 隐藏文件照常列出（文件管理器没有「隐藏」概念）

```rust
pub struct TextFile {
    pub content: String,
    pub size: u64,
    pub mtime: i64,
    pub mode: u32,
    pub bom: bool,
    pub eol: Eol,               // Lf | Crlf | Mixed
    /// 打开时算的内容哈希，保存时回传
    pub rev: String,
    /// free / host_config / readonly。前端据此决定要不要显示「宿主配置」提示。
    pub access: String,
}
pub fn read_text(&self, path: &Path, max_bytes: u64) -> Result<TextFile, FileError>;
```

- 超过 `max_bytes`（调用方传 2 MB）→ `TooLarge`
- 前 8 KB 含 NUL → `Binary`
- 非法 UTF-8 → `BadEncoding`（带一个「看起来像 GBK」的提示？不做编码探测，
  只说「不是 UTF-8」，把原始字节数给出来）
- BOM 保留；`eol` 按 `\r\n` 占比判断：全是 CRLF → Crlf，没有 CRLF → Lf，都有 → Mixed
- `rev` = 内容 SHA-256 十六进制（这里用 SHA 不用 fnv：它是并发校验的判断依据，
  碰撞不可接受；sha2 是否已在依赖树里，不在就加 `sha2`，这是本任务唯一允许的新依赖）

## 三、原子写（`write.rs`）

```rust
pub struct WriteOutcome {
    pub rev: String,
    pub backup: Option<PathBuf>,   // HostConfig 时非空
}

pub fn write_text(
    &self, path: &Path, content: &str,
    expect: Option<&Expect>,       // None = 强制覆盖（新建时用）
    backup_dir: &Path,             // <data_dir>/backups/files
) -> Result<WriteOutcome, FileError>;

pub struct Expect { pub rev: String, pub mtime: i64, pub size: u64 }
```

流程：

1. `classify`：`Forbidden` / `ReadOnly` → 拒绝
2. 目标已存在且给了 `expect`：重算 rev、比 mtime/size → 任一不符 → `Conflict { current: TextFile }`
   （把当前内容带回去，前端展示「已被改过」）
3. `HostConfig` 且目标存在：先备份到
   `backup_dir/<路径转义>-<YYYYmmdd-HHMMSS>`（目录不存在则创建 0700）。
   转义规则：`/` → `%2F`，其它非 `[A-Za-z0-9._-]` → `%XX`。同名份数超过 10 删最旧
4. 写临时文件 `<dir>/.zaobot-tmp-<8 hex>`，mode/uid/gid 继承原文件（新建则 0644），
   写入、`sync_all`
5. `rename` 覆盖；`File::open(dir).sync_all()`（尽力而为，失败只 warn）
6. 返回新 rev

失败时删除临时文件。写 CRLF：调用方给的 content 原样写（换行风格由上层按 `eol` 还原）。

## 四、目录操作（`ops.rs`）

```rust
pub fn create_dir(&self, path: &Path) -> Result<()>;              // 单层，父必须存在
pub fn rename(&self, from: &Path, to: &Path) -> Result<()>;       // 同盘 rename；跨盘 → 明确报错（不偷偷复制）
pub fn copy(&self, from: &Path, to: &Path, overwrite: bool) -> Result<u64>;
pub fn delete(&self, path: &Path) -> Result<DeleteStats>;         // 递归；统计文件数与字节
pub struct DeleteStats { pub files: u64, pub dirs: u64, pub bytes: u64 }
pub fn chmod(&self, path: &Path, mode: u32) -> Result<()>;        // 只接受 0o000..=0o7777
```

- `delete`：**不跟随软链**（删链接本身，不删目标）；拒绝删 `/` 与 `data_dir` 根
- `copy`：目录递归；`overwrite: false` 时目标存在 → `Conflict`；软链复制链接本身
- `chmod`：拒绝 `master.key` / `zaobot.db*`；宿主配置根允许（ADR-016 决策一）
- 所有操作前 `classify`；`ReadOnly` 一律拒

## 五、压缩解压（`archive.rs`）

走系统命令（M12-02 的 `CmdSpec`）：`tar -czf` / `tar -xzf`、`zip -r` / `unzip -q`。

```rust
pub fn compress(&self, sources: &[PathBuf], dest: &Path, format: Format) -> Result<()>;
pub fn extract(&self, archive: &Path, dest_dir: &Path, opts: ExtractOpts) -> Result<ExtractReport>;
pub struct ExtractOpts { pub overwrite: bool }
pub struct ExtractReport { pub files: u64, pub bytes: u64, pub skipped: Vec<String>, pub warnings: Vec<String> }
```

解压前必须：

1. `tar -tzf` / `unzip -l` 列出条目（有界读，最多 10 万行）
2. 逐条校验：绝对路径拒绝；含 `..` 段拒绝；解析后（相对 `dest_dir`）必须在 `dest_dir` 内；
   软链条目（tar 的 `l` 类型 / zip 的 unix mode 0xA000）跳过并计入 `skipped`
3. 总量限制：条目 10 万、解压后 10 GB、单条目压缩比 > 1000:1 中止——**总大小从列表的输出估算**，
   tar 列表带尺寸，zip 列表带未压缩尺寸
4. 任何一条校验失败 → 整包拒绝，错误里给出第一个坏条目

解压时的 TOCTOU（列完再解，中间包被换掉）：用同一份文件先复制到临时文件再解？v1.0 接受这个窗口，
但**解压目标目录先创建、解压后再扫一遍有没有跑出 dest_dir 的条目**（`find` 结果归我们，
不跟随软链），发现越界即删除越界产物并报错。写进测试。

## 六、错误（`error.rs`）

```rust
pub enum FileError {
    Forbidden(String), NotFound(String), Conflict { path: String, current: Option<String> },
    TooLarge { size: u64, max: u64 }, Binary(String), BadEncoding(String),
    Io(String), Command { code: i32, stderr: String },
}
```

`Display` 全部是中文化的一句人话。

## 七、测试（≥ 40，全部用临时目录）

| 组 | 用例 |
|---|---|
| 策略 | 禁区三件套 Forbidden（含通过软链访问）；/proc 读 ReadOnly；宿主配置根 HostConfig；普通路径 Free；不存在的父目录 NotFound |
| 列表 | 目录在前；隐藏文件出现；limit 截断与总数；竞态删除被跳过（先建后删来不及模拟就跳过本条） |
| 读 | UTF-8 正常；带 BOM 保留；CRLF 判定；Mixed；含 NUL → Binary；非 UTF-8 → BadEncoding；超限 TooLarge |
| 写 | 新建成功且内容正确；覆盖保留 mode；`expect` 不符 → Conflict 且 current 带新内容；HostConfig 产生备份；备份超过 10 份删最旧；临时文件不残留 |
| 目录 | create_dir；rename 跨盘（用 /dev/shm vs tmp）→ 明确错误；copy 目录递归；delete 递归统计正确；软链删除不动目标；拒绝删 / 与 data_dir 根 |
| chmod | 0640 生效；07777 拒绝；禁区拒绝 |
| 压缩 | tar.gz 压缩解压往返内容一致 |
| 解压安全 | `../evil` 条目整包拒绝；绝对路径拒绝；软链条目跳过；超 10 万条目拒绝；解压后越界扫描（构造 tar 里指向外部的软链 + 经软链写入的条目） |
| 错误文案 | 每种错误 Display 非空且不含 panic 痕迹 |

## 验收

```bash
python scripts/devbox.py test -p zaobot-files
python scripts/devbox.py check
```

## 硬约束

1. 唯一的允许新依赖：`sha2`（内容哈希）。其它用 workspace 现有
2. 所有公开函数入口先 `classify`；没有「跳过策略」的捷径函数
3. 原子写不允许退化成正则 `fs::write`
4. 解压的安全校验先于任何写盘
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- `classify` 对「目标不存在」的解析方式，以及软链在列目录与访问时的一致性
- 备份保留 10 份的实现（按什么排序、并发写两份会怎样）
- 解压 TOCTOU 你最终的窗口有多大，越界扫描怎么做的
- `rename` 跨盘为什么不做「复制 + 删除」
- 测试总数
