# S-02 SSH 安全：状态、加固、端口与公钥

> 上线冲刺（ADR-022 决策四）。参考实现：KunPanel `internal/secmgr/ssh.go`（MIT），
> 只借鉴行为，不整段复制。
> 先读：`docs/ADR-022-上线冲刺与安全中心.md` 决策四、`docs/ADR-019-面板访问控制与防火墙.md` 决策六、
> `docs/tasks/M9-06-SSH事实与生效值分离.md`（`sshd -T` 的用法）、
> `crates/playbook/src/actions.rs`（`service_reload`、`file_write`、`nginx_test` 的写法）、
> `crates/playbook/src/guard.rs`、`crates/server/src/routes_env.rs`（只读接口风格）。

## 做到什么

安全管理页的「SSH 安全」页签有真实可用的后端：读取生效配置、关闭密码登录、
限制 root 登录、改端口、管理 root 的公钥。所有写操作走剧本动作，可预演、进审计、
失败自动回滚。**任何时候都不能把管理员锁在服务器外。**

## 可改文件

```
crates/playbook/src/sshconf.rs            新建：配置读写、备份、校验、回滚
crates/playbook/src/actions.rs            ssh_status / ssh_harden / ssh_port_set /
                                          ssh_key_add / ssh_key_remove
crates/playbook/src/lib.rs                pub mod sshconf;
crates/playbook/playbooks/ssh_*.yaml      四个内置剧本
crates/playbook/src/builtin.rs            清单 +N
crates/server/src/routes_ssh.rs           新建：只读状态接口
crates/server/src/lib.rs                  路由注册
```

不许碰：`crates/server/web/**`（页面在 S-01）、`crates/discover`、`crates/tools`、
`crates/core`（除非确实需要迁移，写进回复再等确认）、`scripts/**`。

## 一、`sshconf.rs`（核心，纯逻辑可测）

```rust
pub struct SshConfigRoot { root: PathBuf }   // 生产 "/"，测试传临时目录
impl SshConfigRoot {
    pub fn status(&self) -> Result<SshStatus, String>;
    pub fn apply(&self, changes: &SshChanges) -> Result<SshApplyReport, String>;
    pub fn keys(&self) -> Result<Vec<String>, String>;
    pub fn add_key(&self, pubkey: &str) -> Result<(), String>;
    pub fn remove_key(&self, index: usize) -> Result<(), String>;
}
```

`SshStatus`（响应直接给前端）：

```rust
pub struct SshStatus {
    pub service: String,            // ssh / sshd（systemctl is-active 探测）
    pub port: u16,                  // 生效值（sshd -T 优先）
    pub permit_root_login: String,  // yes / no / prohibit-password / unset
    pub password_authentication: String, // yes / no / unset
    pub pubkey_authentication: String,
    pub config_file: String,
    pub dropin_used: bool,          // 是否写了 /etc/ssh/sshd_config.d/00-zaobot.conf
    pub keys: Vec<String>,          // root 的 authorized_keys（只读展示）
    pub source: String,             // "sshd -T" 或 "config"
}
```

规则：

1. **生效值优先 `sshd -T`**（按 PATH 找 `sshd`，找不到再试 `/usr/sbin/sshd`、
   `/usr/local/sbin/sshd`；非 root 可能失败）。按 PATH 调用是为了冒烟能用假二进制
   替换；生产 PATH 里本来就有 `/usr/sbin`。失败再解析 `sshd_config` 与
   `sshd_config.d/*.conf`（首个出现的值生效，Include 通常在前）。
   `sshd -T` 只在读取时调用；`sshd -t` 用于写前校验，同样按 PATH
2. 写配置优先 drop-in：`/etc/ssh/sshd_config.d/00-zaobot.conf`，但必须先确认主配置
   真的 Include 了该目录；否则在主配置顶部插入
   `# --- zaobot begin ---` / `# --- zaobot end ---` 标记块
3. 每次写：备份被改文件（同目录 `.bak-zaobot-<unix秒>`，0600）→ 原子写 →
   `sshd -t` → `systemctl reload ssh|sshd`；任一步失败：恢复备份（含删除新建的
   drop-in）→ 再 `sshd -t` → 返回错误，消息里写明「已回滚」
4. **锁死防护**：`password_authentication: no` 时要求 root 的 authorized_keys
   至少有 1 条合法公钥；`remove_key` 若会删到 0 条且密码登录已关闭 → 拒绝
5. 公钥校验：`ssh-ed25519` / `ssh-rsa` / `ecdsa-sha2-*` / `sk-*` 开头，
   长度 ≤ 4096，拒绝换行与控制字符；authorized_keys 原子写、0600、目录 0700
6. 端口：22 或 1024..=65535；改端口前**先**在运行中的 ufw / firewalld 放行新端口
   （尽力而为；没有防火墙就跳过）；改完 `sshd -t` 通过后 reload，再用
   `ss -ltn` 确认新端口在听，否则回滚。旧端口的放行规则**不自动删除**
7. 所有外部命令走 `CommandRunner`（argv，无 shell）；测试用 `MockRunner`

## 二、动作

| 动作 | 写? | 参数 | 说明 |
|---|---|---|---|
| `ssh_status` | 否 | — | 返回 `SshStatus` 的字段（`fields` 里 JSON 字符串，或专用输出结构） |
| `ssh_harden` | 是 | `permit_root_login?`(yes/no/prohibit-password), `password_authentication?`(yes/no), `pubkey_authentication?`(yes/no) | 至少一项；预演输出将写入的行与命令 |
| `ssh_port_set` | 是 | `port`(int) | 见上；预演输出防火墙放行与新端口 |
| `ssh_key_add` | 是 | `pubkey`(string) | 只写 root 的 authorized_keys |
| `ssh_key_remove` | 是 | `index`(int, 从 1 起) | 预演显示将被删除的那一行（脱敏到类型+注释） |

- 动作层不接收路径参数（防止把 drop-in 指到别处）；`SshConfigRoot` 生产固定 `/`
- `ssh_status` 在 `dry` 下也真实读取（读不是写）
- 预演**绝不**触碰文件系统：只渲染将写入的内容与命令

## 三、内置剧本（`crates/playbook/playbooks/`）

| id | danger | 参数 |
|---|---|---|
| `ssh_harden` | true | 同上 |
| `ssh_port_set` | true | `port` |
| `ssh_key_add` | true | `pubkey` |
| `ssh_key_remove` | true | `index` |

全部单步。理由写进 YAML 注释：SSH 改坏了可能丢掉远程访问，必须走危险确认。

## 四、接口（只读）

```
GET /api/ssh/status → { item: SshStatus }
```

- `AuthUser` + M12-03 短组；不提供任何写接口（写全走剧本）
- 直接调用 `zaobot_playbook::sshconf` 的只读函数，不产生执行记录

## 五、测试（≥ 22）

| 组 | 用例 |
|---|---|
| 解析 | `sshd -T` 正常输出；`sshd -T` 失败回退配置；Include 目录检测（有/无）；首个 Port 生效；注释行不算 |
| drop-in | 有 Include 写 `00-zaobot.conf`；无 Include 在主配置顶部插标记块；重复 apply 不重复插块 |
| 回滚 | `sshd -t` 失败 → 恢复备份且删除新 drop-in；reload 失败 → 同样回滚 |
| 锁死 | 无公钥时 `password_authentication=no` 拒绝；删最后一把钥匙且密码关闭拒绝；有公钥时允许 |
| 端口 | 22 通过；1023 拒绝；65536 拒绝；先放行防火墙再改配置（MockRunner 记录顺序）；新端口未监听 → 回滚 |
| 公钥 | 合法四类通过；带换行/超长/非法前缀拒绝；add 后文件权限 0600；remove 序号越界拒绝 |
| 预演 | 四个写动作 dry 模式不调用写文件、不执行 reload；输出包含将写入的行 |
| 剧本 | 四个内置剧本可加载、danger 正确、参数定义正确 |
| 接口 | status 形状与失败文案 |

## 验收

```bash
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py check
```

**不要在 FRF 上真实改 sshd 配置**（那是构建机，改了可能丢连接）。真实演练留给用户服务器；
单测全部用临时根 + MockRunner。

## 硬约束

1. 无密码登录无公钥 → 拒绝；删最后一key 且密码关闭 → 拒绝
2. 每次写都有备份与 `sshd -t`，失败自动回滚
3. 只写 drop-in 或带标记的主配置块，不整文件重写别人内容
4. 不提供直连写接口，全部经剧本
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- `sshd -T` 失败时你的回退顺序，以及 `Include` 判定怎么做
- drop-in 与主配置两条路径的测试怎么隔离（临时根）
- 端口切换时「先防火墙、后 sshd」的顺序在 MockRunner 里怎么证明
- 为什么 `ssh_status` 不产生执行记录
- 有没有发现 `crates/discover` 里已有可复用的 SSH 解析（有就复用，没有别强搬）
