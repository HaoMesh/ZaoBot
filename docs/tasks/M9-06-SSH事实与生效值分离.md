# M9-06 SSH 事实与生效值分离

> 任务书。**依赖 M9-01**。前端部分依赖 M9-03。
> 上位文档：`docs/ADR-010-安全审计判据.md` 的「两条实现时发现的坑」第 2 条

## 背景：M9-03 在真机上发现的问题

前端拿到的真实响应里，`facts.ssh` 是这样的：

```json
{"permit_root_login": "yes", "password_auth": null, "pubkey_auth": null,
 "permit_empty": null, "ports": ["22"]}
```

三条 SSH 布尔项里两条是 `null`。但 finding 里明确说「PasswordAuthentication=yes」——
**判据用的是 OpenSSH 默认值，事实字段却保持 `null`**。

这是两个概念被塞进一个结构：

| 概念 | 含义 | 该是什么样 |
|---|---|---|
| **配置值** | 这台机器的配置文件里写了什么 | `Option<T>`，`None` = 没写 |
| **生效值** | sshd 实际按什么在跑（没写就是默认值） | 一定是确定的字符串 |

现在的 `SshFacts` 只有前者。后果：
- 前端显示 `—`（没配），用户看不出「没配 = 默认 yes = 有风险」
- 判据说 yes、事实说 null，**同一份响应自相矛盾**

## 可改动的文件

```
crates/discover/src/security.rs     加 SshEffective + 填充逻辑 + 单测
crates/server/src/routes_security.rs 只在合并时带出去（大概率不用改，事实是直接序列化的）
web/security.js                     SSH 区改成「配置 / 生效」两列
scripts/check-web.mjs               跟着改断言
```

**不要碰**：`crates/core`、`crates/playbook`、`crates/sites`、`crates/server/src/lib.rs`。

## 要做的

### 1. `SshFacts` 加 `effective`

```rust
/// 每个指令的生效值。配置里没写的，按 OpenSSH 默认值填补。
///
/// 为什么要和上面的配置值分开：`PasswordAuthentication` 没写时默认是 **yes**——
/// 配置值 `None` 加生效值 `"yes"` 才是完整的事实。只给 `None`，
/// 用户会以为「没开」，而实际上开了。
#[derive(Debug, Clone, Serialize)]
pub struct SshEffective {
    pub permit_root_login: String,
    pub password_auth: String,
    pub pubkey_auth: String,
    pub permit_empty: String,
    pub ports: Vec<String>,
    /// `None` = 没有限制（默认行为）
    pub allow_users: Option<String>,
}
```

填充规则（OpenSSH 手册的默认值）：

| 指令 | 默认值 |
|---|---|
| `PermitRootLogin` | `prohibit-password` |
| `PasswordAuthentication` | `yes` |
| `PubkeyAuthentication` | `yes` |
| `PermitEmptyPasswords` | `no` |
| `Port` | `22` |

`SshFacts` 加一个字段：`pub effective: SshEffective`。

**原有字段一个都不要改名**——前端与测试都按名字取值。

### 2. 判据改用 `effective`

现在判据里有一堆 `unwrap_or("yes")` 这类调用。改成读 `effective`，
让「默认值」只在一处定义（填充时），判据只管比较。

这样如果有人质疑「为什么没配 PasswordAuthentication 也算 yes」，答案在填充函数里，
不用翻遍判据。

### 3. 前端显示两列

SSH 事实区改成：

| 项 | 配置 | 生效 |
|---|---|---|
| PermitRootLogin | `yes` | `yes` |
| PasswordAuthentication | — | `yes` |
| PubkeyAuthentication | — | `yes` |
| PermitEmptyPasswords | — | `no` |
| Port | `22` | `22` |

**「配置」列为 `—` 时，「生效」列的值要加一个视觉标记**（比如浅色背景或一个 `默认`
小标签），让人一眼看出「这个不是我配的，是默认的」。

理由：默认值恰好是危险值（`PasswordAuthentication yes`）时，用户需要知道
「我从来没配过它，但它开着」——这和「我明确配了 yes」是两个不同的心理动作。

`Port` 的 `effective` 是数组（可能多个），配置列显示原样。

### 4. `trails` 与 `evidence` 不冲突

`trails` 里已经有「XX 未显式设置，按默认值 YY 处理」的说明。保留。
`effective` 是给结构化消费用的，`trails` 是给人读的。

## 单测

`crates/discover`：

- 配置里没写 `PasswordAuthentication` → `password_auth == None` 且 `effective.password_auth == "yes"`
- 配置里写了 `no` → 两者都是 `no`
- 配置里没写任何 SSH 指令（空文件） → `effective` 全是默认值
- `Port` 没写 → `effective.ports == ["22"]`
- `Port 2222` → 两者都是 `["2222"]`

`scripts/check-web.mjs`：

- SSH 表渲染出「配置」与「生效」两列
- 配置为 null 的行，生效单元格有「默认」标记
- 判据与事实不矛盾的场景：`password_auth=null` + `effective.password_auth="yes"`，
  页面上显示 `—` / `yes` + 默认标记

## 完成标准

1. `python scripts/devbox.py test` 全过（基线 370 + M9-04/M9-05 的新增）
2. clippy 零警告
3. `node scripts/check-web.mjs` 全过（当前 159 条），新加 ≥ 3 条
4. 部署后实测：`GET /api/security` 的 `facts.ssh` 里同时有 `password_auth: null`
   和 `effective.password_auth: "yes"`，**两者都在**

## 验收命令

```bash
python scripts/devbox.py test
ssh frf 'export PATH=$HOME/.cargo/bin:$PATH; cd /app/github/ZaoBot && cargo clippy --all-targets 2>&1 | grep -cE "^(warning|error)"'   # 0
node scripts/check-web.mjs | tail -2
```

## 回复里说明

- `effective` 的填充你写在哪（贴那个函数的前 5 行）
- 判据里原来的 `unwrap_or` 都改成读 `effective` 了吗，`grep -c "unwrap_or" crates/discover/src/security.rs` 前后对比
- 前端「默认」标记你用了什么样式
- 实测的 `facts.ssh` 贴一段（含 null 与 effective 并存）