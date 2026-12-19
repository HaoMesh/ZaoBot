# M17-02 MySQL 写动作与「秘密参数」

> 依赖 M17-01（`crates/dbadmin`）。先读 `docs/ADR-018-数据库管理.md`（含决策五之二）、
> `crates/playbook/src/engine.rs`（参数解析与渲染）、`crates/playbook/src/actions.rs`、
> `crates/server/src/propose.rs`（草稿创建）。
> 本任务只实现 **MySQL** 分支；`engine: postgres` 的参数被接受但返回「PostgreSQL 写操作将在 M17-03 提供」。

## 〇、修订（2026-11-21，对照当前代码后追加；与下文冲突时以本节为准）

原任务书的清洗只覆盖了「报告」与 `params_json`。读代码后，口令实际会从**六个出口**离开引擎，
每一个都要堵，每一个都要有测试。硬约束第 2 条相应扩成「口令不进 argv、临时文件、草稿、报告、
**运行记录、审计、进度流、定时计划、日志**」。

| 出口 | 代码位置 | 现状 | 要求 |
|---|---|---|---|
| 运行记录入库时的 params | `routes_playbook.rs:251` | 在**执行之前**就把全部参数原样写进 `runs.params` | secret 参数在入库前替换成 `<redacted>`，库里从头到尾没有明文 |
| 审计 detail | `routes_playbook.rs:448` 起 | 把全部参数拼成 `k=v` 写进审计（交接文档安全 backlog 第 6 条） | secret 参数写成 `k=<redacted>` |
| 进度流（SSE）与进度落库 | `routes_playbook.rs:556` 的 `DbObserver::on_event` | 引擎每完成一步发 `RunEvent::StepFinished { report }`，观察者把步骤报告**同时**写进 `runs.report`（`update_run_report`）并推给浏览器（可重放） | 清洗必须在引擎发出 `RunEvent` **之前**完成：观察者拿到的报告已经是干净的。只在「最终报告」处清洗是不够的——那时中间态早已入库并推流 |
| 定时计划 | `routes_schedule.rs:123`、`:169` | 参数以 JSON 存进 `schedules.params` | 带 secret 参数的剧本**拒绝创建与更新定时计划**（400：「该剧本需要口令，不能定时执行」） |
| 草稿 | `propose.rs` | — | 原任务书第五节已覆盖 |
| tracing 日志 | 各处 `tracing::` 调用 | — | grep 确认没有把 params 整体打进日志的地方；有就改 |

实现要点：

1. `Redactor` 由引擎提供（`Engine` 的公开方法，按剧本定义与参数表构造），server 层在上面
   五个出口复用同一个，不各写一份替换逻辑。
2. 进度流推的是**整步的报告**（不是逐行输出），所以不存在「口令被拆在两个分块里」的问题；
   要保证的是顺序：`Started { steps }` 里的步骤定义、`StepFinished` / `RollbackFinished` 的报告，
   三种事件离开引擎前都过一遍 `Redactor`。写一条测试：挂一个记录全部 `RunEvent` 的观察者，
   跑带哨兵口令的剧本（含一步失败触发回滚），断言收到的事件序列化后搜不到哨兵。
3. 精确子串替换有一个已知弱点：口令如果是别的输出里常见的短串会误伤，如果被程序换了
   编码输出（URL 编码、十六进制）则漏掉。`Secret` 的长度下限 8 能挡住大部分误伤；
   后一种写进回复的「未覆盖」里，不要假装解决了。
4. **`CmdSpec` 没有 `stdin_file` 与 `stdout_to_file`**（`crates/tools/src/runner.rs:76`，
   只有内存里的 `stdin: Option<Vec<u8>>`）。所以：
   - `dump` 用 `mysqldump -r <file>`（原文已作为备选，现在是唯一做法）
   - `restore` 不能把几百 MB 读进内存再喂 stdin。用 `mysql --execute="source <file>"` 是把
     路径拼进语句，不行。正确做法是给 runner 加流式 stdin：**这超出本任务**——本任务的
     `db_restore` 限制备份文件 ≤ 64 MB（超出报「备份过大，请在命令行恢复」），
     流式 stdin 另开一份任务（M17-02b，改 `crates/tools`）。可改文件不因此扩大。
5. 可改文件增加 `crates/server/src/routes_schedule.rs`（定时计划的拒绝）。`run_hub.rs` 不需要改。
6. 内置剧本总数现在是 35（M14-04b 之后），本任务之后是 44；断言照实际数字改。
7. 迁移编号见 M17-01 的修订，本任务不涉及迁移。
8. 测试数下限从 26 提到 **36**：上表每个出口至少一条「明文搜不到」的断言，
   做法统一为——用一个固定的哨兵口令跑完整流程，然后在库文件的字节、审计接口、
   SSE 重放、运行详情接口里逐个搜这个哨兵。

### 回复里多说明两条

- 六个出口各自的清洗发生在哪一行；有没有你发现的第七个
- 哨兵搜索覆盖了哪些存储与接口，哪些没覆盖（例如 SQLite 的 WAL 文件）

## 可改文件

```
crates/playbook/Cargo.toml              加 zaobot-dbadmin
crates/playbook/src/engine.rs           ParamKind::Secret、渲染与清洗
crates/playbook/src/actions.rs          九个 db_* 动作
crates/playbook/playbooks/db_*.yaml     九个内置剧本
crates/playbook/src/builtin.rs          清单
crates/server/src/propose.rs            带 secret 参数的剧本拒绝被提议
crates/server/src/routes_playbook.rs     运行记录里 params 的清洗（若记录逻辑在此）
```

不许碰 `crates/dbadmin`（写方法不存在的，在 dbadmin 里加？——**不**：本任务给 dbadmin 增加
写方法，见第一节，允许修改 `crates/dbadmin/src/mysql.rs` 与 `lib.rs`）。
其它 crate 不动。

## 一、`crates/dbadmin` 增加写方法（MySQL）

```rust
impl Client {
    pub async fn create_database(&self, db: &DbName, charset: &str) -> Result<(), DbError>;
    pub async fn drop_database(&self, db: &DbName) -> Result<(), DbError>;
    pub async fn create_user(&self, user: &DbUser, host: GrantHost, password: &Secret) -> Result<(), DbError>;
    pub async fn set_password(&self, user: &DbUser, host: GrantHost, password: &Secret) -> Result<(), DbError>;
    pub async fn drop_user(&self, user: &DbUser, host: GrantHost) -> Result<(), DbError>;
    pub async fn grant(&self, user: &DbUser, host: GrantHost, db: &DbName, privs: &[Privilege]) -> Result<(), DbError>;
    pub async fn revoke(&self, ...) -> Result<(), DbError>;
    pub async fn dump(&self, db: &DbName, dest: &Path) -> Result<u64, DbError>;
    pub async fn restore(&self, db: &DbName, src: &Path) -> Result<(), DbError>;
}
```

- 语句从模板生成；`db`/`user`/`host`/`privs` 全部来自已校验的 newtype，**没有未校验字符串进入 SQL**
- 口令经 **stdin** 喂给客户端（`CmdSpec.stdin`），不进 argv、不进临时文件：
  `mysql ... ` 的 stdin 内容是 `CREATE USER 'u'@'h' IDENTIFIED BY '<p>';`
  口令进语句前先过 `Secret` 校验（字符集限制，见下），所以单引号不可能出现
- `dump`：`mysqldump --single-transaction --routines --triggers --databases <db>`，
  stdout 直接重定向到文件（`CmdSpec.stdout_to_file`，M12-02 若有；没有就用 `-r <file>` 参数——
  `mysqldump -r` 是官方支持的输出文件参数，优先用它，避免把几百 MB 读进内存）
- `restore`：`mysql <db>`，stdin 从文件流式喂入（M12-02 的 `stdin_file`）
- 所有写方法返回前校验返回码；错误分类沿用 M17-01

`Secret` 类型：

```rust
/// 口令：[A-Za-z0-9!@#%^&*()_+=-]{8,64}
pub struct Secret(String);
```

## 二、秘密参数（engine）

`ParamKind` 增加 `Secret`：

```rust
pub enum ParamKind { Path, Int, Bool, Domain, Unit, String, Choice(...), Secret }
```

- 从 YAML `kind: secret` 解析
- 校验规则：长度 8..=64、字符集同上；错误消息不说「含非法字符」，说
  「口令只能包含字母、数字与 !@#%^&*()_+=-」
- 渲染：与 string 一样参与模板渲染
- **清洗**：`run` 开始时收集所有 secret 参数的值，构造 `Redactor`；
  在写报告前对 `StepOutput` 的 `plan`、`stdout`、`stderr` 以及最终的 `params_json`
  做「精确子串替换为 `<redacted>`」
- 预演：secret 值同样参与渲染，但预演的计划输出要清洗

## 三、九个动作

统一参数约定：

```yaml
engine: mysql          # mysql | postgres
connection: local      # 目前只接受 local（本地 socket / peer）
database: mydb
user: appuser
host: localhost        # localhost | loopback | any
password: <secret>
privileges: [select, insert]     # 或 [all]
dump_file: <backup_dir 下的文件名>
```

| 动作 | 参数 | MySQL 语句 | 预演计划 |
|---|---|---|---|
| `db_create` | engine, connection, database, charset? | `CREATE DATABASE <db> CHARACTER SET <charset>` | 同语句 |
| `db_drop` | engine, connection, database | `DROP DATABASE <db>` | 同 |
| `db_user_create` | …user, host, password | `CREATE USER '<u>'@'<h>' IDENTIFIED BY '<p>'` | 口令打码 |
| `db_user_password` | …user, host, password | `ALTER USER … IDENTIFIED BY '<p>'` | 打码 |
| `db_user_drop` | …user, host | `DROP USER '<u>'@'<h>'` | 同 |
| `db_grant` | …user, host, database, privileges | `GRANT <P> ON <db>.* TO '<u>'@'<h>'` | 同 |
| `db_revoke` | 同上 | `REVOKE …` | 同 |
| `db_dump` | …database, dump_file | `mysqldump … -r <backup_dir>/<file>` | 命令 |
| `db_restore` | …database, dump_file | `mysql <db> < <file>`（stdin_file） | 命令 |

- `charset` 白名单：`utf8mb4` / `utf8mb4_unicode_ci`（给 `COLLATE`？只给 CHARACTER SET，sort 默认）
- `host` 映射：`localhost` → `localhost`，`loopback` → `127.0.0.1`，`any` → `%`
- `dump_file` 必须是 basename（无 `/`），拼到 `<backup_dir>/db/<engine>/<file>`；
  `backup_dir` 是动作参数（来自剧本），目录不存在则创建 0700
- 所有动作 `is_known_action` 为真、`written_paths`：`db_dump` 记备份文件路径，
  `db_restore` 不写路径（读文件）

## 四、九个内置剧本

`db_create`（非 danger）、`db_drop`（danger）、`db_user_create`（非 danger，secret）、
`db_user_password`（非 danger，secret）、`db_user_drop`（danger）、`db_grant`（danger：
权限可大可小，统一谨慎）、`db_revoke`（非 danger）、`db_dump`（非 danger）、
`db_restore`（danger）。

剧本参数里 `engine` 用 `choice`、`host` 用 `choice`，缺省 mysql/localhost。
`backup_dir` 缺省 `/var/lib/zaobot/backups/db`。

## 五、propose 的限制

`propose_playbook` 在创建草稿前检查剧本定义：任何 `kind: secret` 的参数存在 →
返回错误「该剧本需要口令，只能由人直接执行；可以建议用户去「数据库」页操作」。
Agent 仍可提议 `db_dump`、`db_create` 等无口令剧本。

## 六、测试（≥ 26）

| 组 | 用例 |
|---|---|
| Secret 类型 | 合法；7 位/65 位拒绝；含引号/空格/反斜杠拒绝 |
| 引擎 | `kind: secret` 解析；预演计划里口令被替换；报告 stdout 里的口令被替换；`params_json` 里是 `<redacted>`；同一口令出现多次全替换 |
| 动作·argv | 九个动作的命令与语句逐字；口令不在 argv；口令经 stdin；host 映射三种 |
| dump/restore | dump 用 `-r` 指向备份路径；restore 用 stdin_file；目录自动创建 0700 |
| 校验 | 非法库名/用户名在解析期拒绝；`dump_file` 带 `/` 拒绝 |
| propose | 带 secret 的剧本被拒；不带的通过 |
| 内置 | 九个剧本可加载；danger 标记正确；总数前后变化 |

## 验收

```bash
python scripts/devbox.py test -p zaobot-dbadmin
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py check
```

## 硬约束

1. 没有任意 SQL 动作
2. 口令不进 argv、不进临时文件、不进草稿、不进报告
3. `engine: postgres` 的写操作明确报「M17-03 提供」，不静默当作 mysql
4. v10 迁移不在本任务（M17-01 已做）
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- 清洗是对「参数值」做子串替换，还是对输出做结构化清洗；口令短且常见（如 `password1`）
  会不会误伤正常输出
- `Secret` 的字符集限制拦住哪些真实用户可能想用的口令，你认为值得吗
- `mysqldump -r` 与 shell 重定向的差异
- 内置剧本数前后变化
