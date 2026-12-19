# C4-01：WAF jail 的 block.log 保障

> 状态：**待派发**。Cycle 4，2026-12-05。
> 范围：**只改 `crates/playbook/src/f2b.rs`**（含其内联测试）。
> **不部署生产**。

## 0. 问题

`F2bRoot::apply` 启用 `zaobot-waf` jail 时，jail 里写
`logpath = <data_dir>/waf/block.log`，但**从不创建这个文件**；`block.log` 要等 nginx
第一次真正拦截请求时才会被创建。全新安装上先开 WAF、还没被拦过任何请求时启用 WAF jail：

1. 写入 jail/filter；
2. `fail2ban-client -t` 检查配置；
3. fail2ban 对每个 jail 的 `logpath` 做存在性检查 → 文件不存在 →
   `Failed during configuration: Have not found any log file for zaobot-waf jail`；
4. 面板按既有逻辑回滚，WAF 自动封禁永远启用不了（在出现第一次拦截之前）。

上游证据（真实 issue）：
- fail2ban #1789（open，Enhancement Request: **Wait for log file to exist instead of failing to start**）
  https://github.com/fail2ban/fail2ban/issues/1789
- fail2ban #3567（closed，`Failed during configuration: Have not found any log file for sshd jail`）
  https://github.com/fail2ban/fail2ban/issues/3567

C1 已修过 `action_mwl` 在无 logpath 时拖垮 `-t` 的变体（`action = %(action_)s`）；本任务是同一类问题的最后一块。

## 1. 修法（只动 apply 的真实执行路径）

在 `F2bRoot::apply` 里、`client_installed()` 之后、`build_plan` / `backup_all` / 任何宿主写入
**之前**：若 `req.enabled && req.jail == Jail::Waf`，确保 `logpath` 文件存在。

### 1.1 路径必须与 jail 文本一致

把现有 `build_plan` 里的这段抽成一个私有函数，两处共用（防止漂移）：

```rust
/// WAF jail 的 logpath：调用方给了 data_dir 就用它，否则用构造 F2bRoot 时的目录。
fn waf_logpath(&self, data_dir: Option<&str>) -> PathBuf {
    data_dir
        .map(|d| PathBuf::from(d).join("waf/block.log"))
        .unwrap_or_else(|| self.waf_log())
}
```

`build_plan` 与保障函数都必须调用它。

### 1.2 保障函数（语义逐条）

```rust
/// 返回 (路径, 是否本次新建)。
fn ensure_waf_log(&self, req: &F2bApply) -> Result<(PathBuf, bool), String>
```

- 父目录不在 → `fs::create_dir_all`；**只有本次新建的目录**才 `set_mode(dir, 0o750)`。
- 文件已存在：
  - 普通文件 → 直接通过（**不截断、不写内容**），`created = false`；
  - 软链 / 目录 / FIFO / 设备 → 返回 `Err`（明确说“不是普通文件，拒绝写入”），
    不跟随软链、不写 jail。
- 文件不存在 → `OpenOptions::new().write(true).create_new(true).mode(0o640)` 创建，
  再 `set_mode(path, 0o640)` 兜底 umask；`created = true`。
- `create_new` 返回 `AlreadyExists`（并发）→ 重新 `symlink_metadata`：
  普通文件则通过，否则 `Err`。
- 任何失败都返回 `Err`，**此时尚未写 jail/filter**，apply 直接失败，不做“尽力而为”。

`set_mode` 用文件里已有的函数（`crates/playbook/src/f2b.rs:1300` 附近）。

### 1.3 报告

`F2bApplyReport.touched` 语义是“写入或删除的路径（按执行顺序）”。本次**新建**的
`block.log` 放在 `touched` 首位（先于 jail/filter）；文件本来就在则**不加入**。

**不删除**：若后续 `-t` / reload / 轮询失败，回滚只恢复 jail/filter，已创建的空
`block.log` 保留。理由：它是无害的 0640 空文件，且下一次重试正好需要它；
报告里如实列出 `touched` 即可。

### 1.4 不改变的行为

- `preview()` / dry-run **不创建任何文件**（它只调 `build_plan`，本任务不改这条路径）。
- `enabled=false`（停用）不创建、不删除 `block.log`。
- `Jail::Sshd` 完全不涉及 `block.log`。
- 不新增公开 API；`F2bApplyReport` 字段不变。

## 2. 测试（全部写在 `f2b.rs` 的 `mod tests`，≥ 8 条）

| # | 用例 | 断言 |
|---|---|---|
| 1 | WAF 启用、waf 目录/文件都不存在 | 创建成功；文件为空；`touched[0]` 是该路径；报告 `status` 正常 |
| 2 | 文件权限 | unix 下 `mode & 0o777 == 0o640` |
| 3 | waf 目录不存在 | 目录被创建；unix 下目录 `mode & 0o777 == 0o750` |
| 4 | 文件已存在且有内容 | 内容逐字节不变；`touched` 不含该路径 |
| 5 | 路径是软链 | `apply` 返回 `Err`；软链目标不被写；jail 文件不存在 |
| 6 | 路径是目录 | `apply` 返回 `Err`；jail 文件不存在 |
| 7 | `data_dir` 参数指定了另一目录 | 文件建在 `data_dir/waf/block.log`，默认 data_dir 下不出现 |
| 8 | `preview()`（dry） | 任何目录下都不创建文件 |
| 9 | `enabled=false` | 不创建、不删除已有文件 |
| 10 | SSH jail 启用 | 不创建任何 `block.log` |
| 11 | 父路径是普通文件（无法建目录） | `apply` 返回 `Err`，且没有写 jail 文件 |

测试用现成夹具：`temp_root(tag)` / `cfg(root, runner)` / `ready(Jail::Waf)`。
注意第 1/3 条的默认 data_dir 是 `root/var/lib/zaobot`（`cfg` 已建好该目录），
waf 子目录需要由本任务创建。

不得修改既有测试的语义；若某条既有测试因新增文件而失败，先判断是不是它断言了
“目录里只有这些文件”这类过强条件，**停下报告**，不要直接放宽。

## 3. 验收命令

```bash
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-playbook
```

报告：`ensure_waf_log` 与 `waf_logpath` 的最终代码、`apply` 中插入位置的前后各 5 行、
`touched` 处理代码、新增测试名与 `zaobot-playbook` 总数（改前 → 改后）、三条命令输出尾部、
任何与任务书不一致处。

## 4. 硬性约束

- 只改 `crates/playbook/src/f2b.rs`；不碰 server / web-next / docs / scripts / 其它 crate。
- 不新增依赖（只用 std；unix 权限用已有 `set_mode` 与 `std::os::unix::fs::OpenOptionsExt`）。
- 不写 shell 字符串；这是纯文件操作，在 playbook crate 内（符合硬线 A）。
- 不改变 `preview` / dry-run 的输出文本与行为。
- 不在 Windows 跑 cargo；测试在 FRF 经 `devbox.py`。
- 不部署；不碰 FRF 其它项目；不写宿主 `/etc/fail2ban`（测试全在临时根）。
