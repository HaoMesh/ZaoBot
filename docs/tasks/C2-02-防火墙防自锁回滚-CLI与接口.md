# C2-02：防火墙防自锁回滚的 CLI、接口与冒烟

> 状态：**已派发（2026-12-04）**。C2-01 已交付并通过审查（`zaobot-playbook` 651 全绿）。
>
> **任务书的一处不准确（已按 C2-01 实际导出的 API 订正）**：
> §2.2 第 1 步写「`zaobot_playbook::firewall_pending::is_valid_id(&id)`」——
> **C2-01 没有导出这个函数**（`validate_id` 是私有的）。请改用
> `zaobot_playbook::firewall_pending::record_path(&cfg.data_dir, &id).is_ok()`
> 或 `unit_name(&id).is_ok()` 做 16 位小写十六进制校验，并在报告里写明。
>
> C2-01 的实际导出面以 `crates/playbook/src/firewall_pending.rs` 为准：
> `DEFAULT_REVERT_SECS` / `MIN_REVERT_SECS` / `MAX_REVERT_SECS` / `MAX_ATTEMPTS` /
> `MAX_RECORD_BYTES` / `RECORD_VERSION` / `PendingRevert` / `RevertOp` /
> `is_lifeline_deny` / `needs_revert` / `inverse_of` / `pending_dir` / `record_path` /
> `new_id` / `unit_name` / `write_record` / `read_record` / `list_records` /
> `delete_record` / `bump_attempts` / `arm` / `disarm` / `timer_active` / `remaining_secs` /
> `pub(crate) atomic_write_0600`。
> 两个动作 `firewall_revert_confirm` / `firewall_revert_now`（参数 `id`、`data_dir`）已在
> `Action` / `TABLE` / `parse` / `dispatch` / `ACTION_REAUTH` 五处接齐，
> 正向规则已不在时只清理记录（`skipped = "forward_not_applied"`）。

> 设计依据：`docs/ADR-037-防火墙变更防自锁回滚.md`。
> 依赖：**C2-01（playbook crate）必须先完成并通过审查**——本任务调用它导出的
> `firewall_pending` 模块与两个新动作，不改 `crates/playbook/**`。
> 范围：`crates/cli/**`、`crates/server/**`、`scripts/smoke-agent.py`。**不含前端**（C2-03）。
> **不部署生产**。

## 0. 一句话

C2-01 落了记录与动作；本任务把三件事接上：
（1）一个**不依赖面板服务**的 CLI 子命令，让定时器到点能真的把规则退回去；
（2）只读列表 + 两个需要当前密码的写端点；（3）面板重启后的对账。

## 1. 可改文件（越界即打回）

```
crates/cli/Cargo.toml                        # 加 zaobot-playbook、zaobot-tools
crates/cli/src/main.rs                       # 新增 `firewall-revert` 子命令 + 其单测
crates/server/src/routes_firewall.rs         # 加 3 个 handler + 其单测
crates/server/src/lib.rs                     # 3 条路由注册
crates/server/src/maintenance.rs             # 每轮对账一项
crates/server/tests/start_run_allowlist.rs   # 登记新入口
scripts/smoke-agent.py                       # 仅新增断言与假二进制
```

**不得修改**：`crates/playbook/**`（C2-01 的范围）、`crates/core/**`、`crates/files/**`、
`crates/server/src/routes_playbook.rs`、`crates/server/src/auth.rs`、`crates/server/src/routes_waf.rs`、
`crates/server/src/state.rs`（对账放 `maintenance.rs`，不碰 state）、`web-next/**`、`docs/**`、
workspace 根 `Cargo.toml`、`Cargo.lock`、`scripts/devbox.py`、`scripts/release.py`、`scripts/install.sh`。

若你确信必须改上述某个文件，**停下来在报告里说明**，不要自行修改。

## 2. 实现规格

### 2.1 CLI 子命令 `firewall-revert <id>`

`crates/cli/Cargo.toml` 的 `[dependencies]` 加：

```toml
zaobot-playbook.workspace = true
zaobot-tools.workspace = true
```

`crates/cli/src/main.rs` 的 `enum Cmd`（`:80-152`）加一个变体：

```rust
/// 应用一条待回滚记录里的逆向操作。由 systemd 瞬时定时器触发；
/// 面板服务不可达时也必须能跑完。不读密码、不要求 TTY、不获取数据目录锁。
FirewallRevert {
    /// 待回滚记录 ID（16 位小写十六进制）
    id: String,
},
```

handler 要求（**顺序固定**，参考同文件 `reset_password`（`:347-387`）的写法）：

1. `cfg.ensure_dirs()?`。**不**获取 `DataDirLock`——`serve()` 才需要（`:263`）；
   回滚必须能在面板停机、或面板正持有锁时完成。
2. `let path = zaobot_playbook::firewall_pending::record_path(&cfg.data_dir, &id)?;`
   - `id` 非法 → `eprintln!` 原文，**退出 1**（不碰文件系统）。
3. `match zaobot_playbook::firewall_pending::read_record(&path)`：
   - `Err` 且 `path` 不存在（`std::fs::symlink_metadata` 是 `NotFound`）→ `eprintln!("待回滚记录 {id} 不存在，无需回滚")`，**退出 0**。
     理由：定时器可能已被手动停过、或记录已被确认删除；这不是失败。
   - `Err`（坏 JSON / 软链 / 超大 / 版本不符）→ `bump_attempts`（失败只 `eprintln!`）→ `eprintln!` 原文 → **退出 1**。
   - `Ok(rec)` → 继续。
4. 构造执行上下文：
   ```rust
   let runner: Arc<dyn zaobot_tools::CommandRunner> = Arc::new(zaobot_tools::SystemRunner::new());
   let engine = zaobot_playbook::Engine::new(runner.clone());
   engine.set_zaobot_value("data_dir", cfg.data_dir.to_string_lossy().to_string());
   engine.set_ownership(zaobot_playbook::Ownership::permissive());
   ```
   `permissive()` 仍拒绝宿主敏感路径（C2c P0），与生产一致。
5. **用 `Action::execute` 直接调类型化动作**，**不经过 `Engine::run`**（后者需要 `Playbook` 与 `RunResult`，
   而回滚只要一个动作的成败；`start_run_allowlist.rs` 只约束 server crate）：
   ```rust
   let args = BTreeMap::from([
       ("id".to_string(), id.clone()),
       ("data_dir".to_string(), cfg.data_dir.to_string_lossy().to_string()),
   ]);
   let out = zaobot_playbook::Action::FirewallRevertNow
       .execute(&args, &runner, false)
       .await;
   ```
   **不要**手写 `ufw` / `firewall-cmd` 命令；**不要**拼 shell。
6. `Ok(out)` → 打开库写审计（`Db::open(&cfg.db_path())`；
   `db.audit(None, Some("zaobot"), Some("local"), "firewall_auto_revert", Some(&detail))`，
   `detail` 含 `id=… trigger=… applied=… skipped=…`）。
   **审计失败只 `eprintln!`，不影响退出码**——回滚优先于记账。
7. `Err(e)` → `bump_attempts`（失败只 `eprintln!`）→ `eprintln!("自动回滚失败：{e}")` → **退出 1**。
8. **不得**读密码、不得要求 TTY、不得读任何口令环境变量、不得交互、不得 `println!` 敏感值。
9. 退出码用 `std::process::exit` 还是让 `main` 返回 `Err`？——**返回 `Err` 即可**（`main` 是
   `Result<(), Box<dyn Error>>`，`Err` 时 Rust 打印 `Error: …` 并以 1 退出，已核对 `:154-155`）。
   「记录不存在」这条要**正常返回 `Ok(())`**（退出 0）。

`Cfg` 的 `--data-dir` 已是全局参数（`:24-26`，`env = "ZAOBOT_DATA_DIR"`），**不需要**给子命令再加一份。

### 2.2 server 侧路由

**只新增一条只读路由**：`GET /api/firewall/pending`（short 组，`AuthUser` 即可），
**直接组合 `zaobot_playbook::firewall_pending` 的公开函数**（C2-01 **没有** `firewall_pending_list` 动作）：
`list_records(&state.cfg.data_dir)` + 每条 `timer_active(&state.runner, &rec.unit).await` +
`remaining_secs(&rec, now)`，返回 `{"items": [ {id, unit, manager, trigger, forward, inverse,
created_at, deadline_at, attempts, remaining_secs, timer_active} ]}`。`PendingRevert` / `RevertOp`
已派生 `Serialize`，可直接 `json!(rec.forward)`。

**不开专用写端点。** 确认 / 立即回滚复用通用入口 `POST /playbooks/{id}/run`：
两个内置剧本都是 `danger: true` + `reauth: true`，`routes_playbook::run` 已对
`requires_reauth()` 为真的剧本强制当前密码（`require_reauth`），落 run 记录与 `playbook_run` 审计，
并支持 `dry_run`。这与 `routes_firewall.rs` 顶部「写操作只走内置剧本，不在这里开转发端点」一致。

`crates/server/src/lib.rs` 只加一行（short 组，与现有 `/firewall` 三条并列）：

```rust
.route("/firewall/pending", get(routes_firewall::pending))
```

`crates/server/tests/start_run_allowlist.rs` **只加**维护循环的系统任务一项：

```rust
// 防火墙防自锁：维护循环对账（系统任务，参数只有记录 ID）
("maintenance", "revert_firewall_pending"),
```

**不要**为 `routes_firewall` 添加任何 allowlist 条目——它不再有 `start_run` 调用点。


### 2.3 维护循环对账

`crates/server/src/maintenance.rs`：在 `run_with` 里、`cert_renewal::spawn_due` 旁边加一项
`revert_firewall_pending(state, now)`（`maintenance::spawn` 的 `FIRST_DELAY_SECS = 60` 已覆盖「重启后 60 秒内对账」）。

```rust
/// 对账待回滚记录。定时器在 /run（tmpfs），重启会丢；记录在盘上。
/// 过期 → 立即回滚；未过期但定时器不在 → 按剩余秒数重挂；attempts 用尽 → 只 warn。
async fn revert_firewall_pending(state: &AppState, now: i64) { /* … */ }
```

对每条 `zaobot_playbook::firewall_pending::list_records(&state.cfg.data_dir)`：

| 条件 | 动作 |
|---|---|
| `rec.attempts >= MAX_ATTEMPTS` | `tracing::warn!`，**不再重试**（避免一个坏记录每小时刷一次） |
| `now >= rec.deadline_at` | 走 `start_run`（`find_playbook("firewall_revert_now")`，`params = {id}`，`dry: false`，`username: "zaobot"`，`ip: "127.0.0.1"`，`trigger: "firewall_revert_reconcile"`，`reauth: ReauthProof::Verified`），再 `await_done`；失败只 `warn!`（下一轮再试，直到 `attempts` 用尽） |
| 未到期且 `!timer_active(unit)` | `arm(runner, data_dir, &rec, current_exe, remaining_secs)`；失败 `warn!` |
| 未到期且定时器在 | 什么都不做 |

`current_exe` 用 `std::env::current_exe()`，失败 → `warn!` 并跳过重挂（不 panic）。

**`revert_firewall_pending` 是 `async fn`**，而 `run_with` 是同步的（`:106-108`）——照 `cert_renewal::spawn_due`
的既有做法用 `tokio::spawn` 起一个任务，**不要**把 `run_with` 改成 async。

### 2.4 冒烟（`scripts/smoke-agent.py` 第 18 段）

**只新增断言与假二进制；不得修改或删除既有断言。** 先读 `:108-166`（假二进制定义）与 `:1433-1444`
（段 18 的安装代码）与 `FAKE_SEC_SYSTEMCTL` 原文，再动手。

新增假二进制 `FAKE_SYSTEMD_RUN`（与 `FAKE_UFW` 同风格：argv 落 `FW_LOG`，退出 0）：

```sh
#!/bin/sh
echo "systemd-run $*" >> __LOG__
exit 0
```

**必须扩展现有假 `systemctl`（`scripts/smoke-agent.py:239-256`）**——我读过原文，它现在这样：

```sh
case "$1" in
  reload|restart|start|stop)
    if [ -f __ALLOW__ ]; then … exit 0; fi
    echo "zaobot-smoke: 拒绝改写宿主服务状态（systemctl $*）" >&2; exit 1 ;;
  is-active)
    if [ -f __ALLOW__ ] && [ "$2" = "nginx" ]; then echo active; exit 0; fi ;;
esac
exec __REAL__ "$@"
```

两个问题必须处理，否则本任务的新断言会失败：

1. **`stop` 默认被拒绝**（`__ALLOW__` 文件不存在时 `exit 1`），而 `firewall_revert_confirm` / `firewall_revert_now`
   会调 `systemctl stop zaobot-fw-revert-<id>.timer`。要求：在 `stop` 分支里，
   **当 `$2` 以 `zaobot-fw-revert-` 开头且以 `.timer` 结尾时，无条件 `exit 0`**（定时器是我们自己的瞬时单元，
   不是宿主服务，不该被这条保护挡住）。其余 `stop` 行为保持不变。
2. **`is-active` 对非 `nginx` 的参数落到 `exec __REAL__`**（真实 systemctl），而 `timer_active` 会调
   `systemctl is-active zaobot-fw-revert-<id>.timer`——在 FRF 上会真的去查一个不存在的单元并返回非 0
   （这恰好是 `timer_active` 应有的行为）。为让断言可确定，要求：`is-active` 遇到 `$2` 以 `zaobot-fw-revert-`
   开头时，**由 `__ALLOW__` 文件是否存在决定**——存在则 `echo active; exit 0`，不存在则 `echo inactive; exit 3`，
   **不落到真实 systemctl**。

这两处改动都**不得**影响现有断言（`stop` / `is-active` 对 `nginx` 等既有参数的行为逐字不变）。

新增断言（≥ 9 条，全部 `check(...)`）：

1. `GET /api/firewall/pending` 未登录 → 401。
2. deny 非生命线端口（18080）→ 成功，且 `FW_LOG` 里**没有** `systemd-run`。
3. deny 假 sshd 端口（段 18 的假 sshd 报 2222）→ 成功；`FW_LOG` 出现 `systemd-run` 且 argv 含
   `--on-active=300s`、`--timer-property=AccuracySec=1s`、`--unit=zaobot-fw-revert-`（后跟 16hex）、`--collect`、
   `firewall-revert`、同一个 16hex；`GET /api/firewall/pending` 的 `items` 含这条记录且 `trigger == "firewall_deny"`。
4. `POST /playbooks/firewall_revert_confirm/run` 不带 `password` → 400（reauth 错误码；照抄段 18 现有
   `firewall_allow` 缺密码那条的断言方式）；且 `FW_LOG` **没有**新增 `systemctl stop`。
5. 同上带正确密码 → `run.status == "ok"`；`FW_LOG` 出现 `systemctl stop zaobot-fw-revert-<id>.timer`；
   之后 `GET /api/firewall/pending` 的 `items` 不再含该 `id`。
6. 再 deny 一次 2222 → `POST /playbooks/firewall_revert_now/run` 带正确密码 → `run.status == "ok"`；
   `FW_LOG` 出现 **`ufw delete deny 2222/tcp`**（逆操作是**删除 deny 规则**，不是补 `allow`——见 ADR-037：
   ufw 顺序求值、firewalld `_deny` 先于 `_allow`，补 `allow` 会「报告成功但仍锁死」）；`items` 不再含该 `id`。
   **前提**：`FAKE_UFW` 要按 deny 规则维护一个状态文件（`deny` 追加、`delete deny` 删除、`status` 输出），
   否则 revert 会看到「正向规则已不在」而跳过逆向，这条断言验不到真实路径。既有固定输出行保持不变。
   **顺序要求**：playbook crate 的 R1-6 规定「变更前已有同端口 blanket deny → 不挂回滚」。
   因此必须先测「立即回滚」（它会把假 ufw 状态里的 deny 行删掉），再测第二次 deny + 确认保留；
   反过来做，第二次 deny 会因为规则已存在而不挂定时器，后续断言全崩。
7. `revert_after_secs` 传 `10`（越界）deny 2222 → 400；`FW_LOG` **没有**新增 `ufw deny`、**没有**新增 `systemd-run`。
8. `GET /api/firewall/pending` 全程没有产生任何 `fail2ban-client reload` / `set` / `ufw` 写调用（只读）。
9. **不要**为 `firewall_enable` 写「会挂回滚」的断言：假 `ufw` 报 `Status: active`，
   「防火墙本来就已启用」时按设计**不挂回滚**（那次 enable 只补放行规则，挂回滚会在超时后关掉本来开着的防火墙）。



## 3. 测试要求

### 3.1 `crates/cli`（≥ 4 个，写在 `crates/cli/src/main.rs` 的 `mod tests`）

| # | 用例 | 断言 |
|---|---|---|
| 1 | `firewall-revert` 解析 | `zaobot firewall-revert 0193b2c4d5e6f708` 解析成功；缺 `id` 报错 |
| 2 | 记录不存在 | `read_record` 路径 `NotFound` → 退出 0（函数返回 `Ok(())`），不 panic |
| 3 | 坏记录 | 写入坏 JSON → `bump_attempts` 后 `attempts == 1`（或 `bump` 失败也被容忍）；函数返回 `Err` |
| 4 | 不获取数据目录锁 | 先 `DataDirLock::acquire(&data_dir)` 占用，再在同一个 `data_dir` 上跑 `firewall_revert`（记录不存在分支）→ 返回 `Ok(())`，**不 hang**、不报锁错误 |
| 5 | 非法 id | `zaobot firewall-revert ../etc` → 返回 `Err`，且 `data_dir` 下没有新建任何文件 |

### 3.2 `crates/server`（≥ 6 个）

| # | 用例 | 断言 |
|---|---|---|
| 1 | `GET /api/firewall/pending` 未登录 | 401 |
| 2 | `GET /pending` 已登录 | 返回 `{"items": [...]}`；`runner.calls()` 里**没有**任何写命令 |
| 3 | 两个新剧本可被发现 | `find_playbook("firewall_revert_confirm")` 与 `("firewall_revert_now")` 成功；详情 `requires_reauth == true`（照抄 `routes_playbook.rs` 测试里 `find("firewall_enable")["requires_reauth"]` 的写法） |
| 4 | 既有不回归 | `post_firewall_is_method_not_allowed` 仍过（`POST /api/firewall` 405）；`recheck_has_no_side_effects` 仍过 |
| 5 | `start_run_allowlist` | `("maintenance", "revert_firewall_pending")` 已在 allowlist，测试通过 |
| 6 | `maintenance` 对账（过期） | 过期记录 → 触发 `firewall_revert_now`（断言 run 记录或 runner 调用） |
| 7 | `maintenance` 对账（未过期、定时器不在） | 出现 `systemd-run` 重挂 |
| 8 | `maintenance` 对账（`attempts >= 5`） | **没有** `systemd-run`、**没有** run 记录 |

**不再有**专用端点的 id 校验测试、缺密码 400 测试、确认/回滚端点测试——这些行为由通用
`/playbooks/{id}/run` 承担，且已有既有测试覆盖。


**不得**为了让测试通过而放宽断言、删测试或改现有测试的语义。

## 4. 验收标准

1. `python scripts/devbox.py test -p zaobot-cli` 全绿。
2. `python scripts/devbox.py test -p zaobot-server --filter firewall` 全绿。
3. `python scripts/devbox.py test -p zaobot-server --filter start_run_allowlist` 全绿。
4. `python scripts/devbox.py test -p zaobot-server --filter maintenance` 全绿。
5. `python scripts/devbox.py fmt-check` 通过；`python scripts/devbox.py clippy` 无新警告。
6. **不跑**全量 `check`、不跑 `npm`、**不跑冒烟**（冒烟由 C2-03 与全量门禁一起跑；本任务只改冒烟脚本）。
7. 报告逐条列出：改动文件清单与一句理由；`firewall-revert` handler 的完整最终代码；
   `lib.rs` 新增的那一行路由；`start_run_allowlist.rs` 新增的那一行；
   `revert_firewall_pending` 的完整最终代码；冒烟新增的假二进制与 9 条断言的原文；
   每个新测试名与断言要点；各命令的真实输出尾部；以及任何与本任务书不一致的地方。

## 5. 硬性约束（违反即打回）

- **不开任何绕过剧本的写路径**：不新增写端点；确认/回滚只通过通用 `POST /playbooks/{id}/run`
  （已有 `require_reauth` + run 记录 + 审计）。`GET /pending` 只读。维护循环的系统任务走
  `start_run(ReauthProof::Verified)` 并登记 `start_run_allowlist`。

- **回滚不依赖面板服务**：CLI 子命令不获取 `DataDirLock`、不读密码、不要求 TTY、不交互。
- **CLI 不手写防火墙命令**：只调 `Action::FirewallRevertNow.execute(...)`，命令拼装留在 playbook crate。
- **外部命令一律 argv**，禁止 `sh -c` / 字符串拼接命令。
- **不新增 schema 迁移**；不新增依赖（除 CLI 加 `zaobot-playbook` / `zaobot-tools` 两个 workspace 成员）。
- **不修改 `crates/playbook/**`**——发现 C2-01 的问题就在报告里写，不要顺手改。
- 不在 Windows 本机跑 cargo；构建测试只在 FRF。
- 不触碰 FRF 上 `/app/github` 下除 ZaoBot 外的任何项目；**不在 FRF 真实启用防火墙或真实挂定时器**。
- **不部署生产**。
