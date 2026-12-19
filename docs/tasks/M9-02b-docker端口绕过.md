# M9-02b `docker-port-bypass` 判据

> 任务书。小改动，**依赖 M9-01**（`crates/discover/src/security.rs`）。
> 上位文档：`docs/ADR-010-安全审计判据.md` 的「Medium 补充」

## 背景

M9-01 在 FRF 上实跑时发现的真问题：那台机器有 15+ 个 Docker published 端口。
Docker 的端口发布走 `DOCKER` 链的 DNAT，**不进 INPUT**，所以 ufw 的「默认拒绝入站」
对它完全无效。

后果是安全工具最不该有的结果：用户照着 finding 的建议装了 ufw，`no-firewall`
消失了，**但风险一点没降**——容器照样从公网可达。

## 可改动的文件

```
crates/discover/src/security.rs   加取数函数 + 一条判据 + 单测
```

**不要碰**：其它任何文件。

## 要做的

### 1. 取数

```rust
/// `docker ps` 里发布到所有网卡的端口。返回 (容器名, 原始端口串)。
/// docker 不存在或没权限时返回空——不是错误。
async fn docker_exposed_ports(runner: &Arc<dyn CommandRunner>) -> Vec<(String, String)>;
```

命令：

```
docker ps --format {{.Names}}|{{.Ports}}
```

输出形如：

```
redis|0.0.0.0:6379->6379/tcp
web|0.0.0.0:80->80/tcp, [::]:80->80/tcp
internal|6379/tcp
```

判定「发布到所有网卡」：端口串里含 `0.0.0.0:` 或 `[::]:`。
`internal|6379/tcp` 这种（只 EXPOSE 没发布）不算。

**注意**：`--format` 里的 `{{.Names}}` 在 Rust 字符串里是普通字符，不用转义。
但要用 argv 传参，不要拼 shell。

### 2. 判据

```rust
// 只在防火墙已启用时报。没防火墙时 no-firewall 已经覆盖，
// 再报一条是重复计数——用户会被要求处理两个其实是同一个的问题。
if firewall.enabled && !exposed.is_empty() {
    findings.push(Finding {
        id: "docker-port-bypass",
        severity: Severity::Medium,
        title: "Docker 发布的端口绕过了防火墙",
        detail: format!("{} 个容器把端口发布到所有网卡：{}", n, names),
        advice: "两条路选一条：① 把 publish 改成只绑回环（`-p 127.0.0.1:6379:6379`），\
                 由 nginx 反代对外；② 在 DOCKER-USER 链里加规则，Docker 的 DNAT 之前先过滤。",
        evidence: vec![...每个容器一行...],
    });
}
```

### 3. 加进 `FirewallFacts`? 

不需要。这条 finding 的 evidence 就够了。

但如果想让人知道「防火墙开了但被绕过」，可以在 `firewall.summary` 后面追加一句
（仅当有 bypass 时）：`（注意：Docker 发布的端口不经过这里的规则）`。

**可选**，做了更好，不做不影响验收。

## 单测

- `docker ps` 输出含 `0.0.0.0:6379->6379/tcp` → 判定 exposed
- 含 `127.0.0.1:6379->6379/tcp` → 不算
- 只有 `6379/tcp`（未发布）→ 不算
- 多个容器，部分 exposed → 只报 exposed 的
- 防火墙未启用时，即使有 exposed 端口也**不报** `docker-port-bypass`
- 防火墙启用 + 无 exposed → 不报
- docker 命令失败 → 空结果，不 panic

## 完成标准

1. `python scripts/devbox.py test` 全过（基线 361）
2. clippy 零警告
3. 单测 ≥ 6（上表）
4. `grep -n "fs::write\|remove_file" crates/discover/src/security.rs` 仍为空（保持只读）
5. 在 FRF 上实跑一次（它有 15+ 个 published 端口），确认这条 finding 出现且 evidence 对得上

## 验收命令

```bash
python scripts/devbox.py test
ssh frf 'export PATH=$HOME/.cargo/bin:$PATH; cd /app/github/ZaoBot && cargo clippy --all-targets 2>&1 | grep -cE "^(warning|error)"'   # 0
```

## 回复里说明

- FRF 上实跑时这条 finding 报了吗，evidence 里列了几个容器
- 有没有遇到 `docker ps` 输出格式与你预期不同（比如没有 `->` 的条目）
- 「防火墙未启用时不报」这条，你写在哪一行