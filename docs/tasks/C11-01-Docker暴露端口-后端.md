# C11-01：防火墙接口暴露 Docker 发布端口（后端只读）

> 状态：**待派发**。Cycle 11，2026-12-05。
> 范围：`crates/discover/src/security.rs`、`crates/server/src/routes_security.rs`（测试夹具）、
> `crates/server/src/routes_firewall.rs`（含测试）。
> **不部署生产**。

## 0. 为什么

`M9-02b` 已在安全体检里计算 `docker-port-bypass`，但用户通常先看「系统防火墙」页，
那里只有一句静态提示，不知道**哪些容器端口**实际绕过了 ufw/firewalld。把已有的探测结果
（`docker ps` 中发布到 `0.0.0.0` / `[::]` 的端口）带到 `/api/firewall`，页面就能列出
容器与端口清单；**不新增命令、不新增写能力**。

## 1. 数据模型

`crates/discover/src/security.rs`：

```rust
pub struct SecurityReport {
    pub scanned_at: i64,
    pub ssh: SshFacts,
    pub ports: Vec<PortBinding>,
    pub firewall: FirewallFacts,
    pub findings: Vec<Finding>,
    /// `docker ps` 里发布到所有网卡的 (容器名, 原始端口串)；docker 不可用时为空。
    /// M9-02b 用它生成 docker-port-bypass；现在也随报告返回给防火墙页。
    pub docker_ports: Vec<(String, String)>,
}
```

- `scan()` 里已有 `let docker_ports = docker_exposed_ports(&runner).await;`，把它填进报告。
- 不改变 `docker_exposed_ports` 的判定（只认 `0.0.0.0:` / `[::]:`；只 running）。
- `routes_security.rs` 的测试夹具 `report_with` 增加 `docker_ports: vec![]`。

## 2. 防火墙接口

`routes_firewall::item()` 已拿到 `report: &SecurityReport`，在返回的 `item` 里增加：

```json
"docker_ports": {
  "count": 2,
  "items": [
    {"container":"redis","ports":"0.0.0.0:6379->6379/tcp"},
    {"container":"web","ports":"0.0.0.0:80->80/tcp, [::]:80->80/tcp"}
  ]
}
```

- 顺序与 `report.docker_ports` 一致；空时 `count:0, items:[]`。
- 新增字段，不改既有 `manager/active/rules/...` 语义；不新增 HTTP 端点。
- `show` 与 `recheck` 都走 `item()`，自动带字段；使用同一份 60 秒扫描缓存，**不额外跑 docker**。

## 3. 测试

### 3.1 `crates/server/src/routes_firewall.rs`（≥ 3）

| # | 用例 | 断言 |
|---|---|---|
| 1 | ufw + docker 发布 2 个容器 | `item.docker_ports.count == 2`；items 含 redis 的原始端口串 |
| 2 | 无 docker 桩（现有 `with_ufw`） | `count == 0`、`items == []`，接口仍 200 |
| 3 | 只绑回环 / 未发布的容器 | 不计入（用 docker ps 输出 `127.0.0.1:...` 与 `6379/tcp` 验证） |

- 用 `MockRunner::stub_args("docker", &["ps", "--format"], CmdOutput::ok(...))`；
  输出格式与 M9-02b 相同：`redis|0.0.0.0:6379->6379/tcp`。
- 既有 `with_ufw` 测试不改语义。

### 3.2 `crates/discover`（如有必要 ≥ 1）

- `scan` 的测试若已有 docker 桩，断言报告里的 `docker_ports` 与 findings 一致；没有则不加。

## 4. 验收

```bash
python scripts/devbox.py test -p zaobot-server --filter firewall
python scripts/devbox.py test -p zaobot-discover
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-server -p zaobot-discover
```

报告：字段/接口 JSON 改动、测试名与计数（改前→改后）、命令尾部、任何偏离。

## 5. 硬约束

- 只改上述三个文件；不碰前端/playbook/docs/scripts。
- 不新增命令、不新增依赖；只读；不改变 M9-02b 判定。
- 既有测试语义不放宽；不部署；不碰 FRF 其它项目。
