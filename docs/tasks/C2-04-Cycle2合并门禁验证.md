# C2-04：Cycle 2 合并门禁验证（FRF 全量）

> 状态：待派发。Cycle 2，2026-12-04。
> 依赖：**C2-01（含 R1 修正）、C2-02、C2-03 都通过审查后**派发。
> 范围：**只跑验证，不改任何代码**。
> **不部署生产**。

## 0. 覆盖范围

Cycle 2 = 防火墙变更防自锁回滚（ADR-037）：
- `crates/playbook`：`firewall_pending` 模块、两个新写动作、触发集接入、`written_paths`、四个剧本；
- `crates/cli`：`firewall-revert` 子命令（不依赖面板服务）；
- `crates/server`：`GET /api/firewall/pending` 只读列表 + 维护对账（确认/回滚复用通用剧本入口，不新增写端点）；
- `scripts/smoke-agent.py`：假 `systemd-run`、假 `systemctl` 的 timer 分支、第 18 段新增断言；
- `web-next`：防火墙页常驻横幅（倒计时 / 保留 / 立即回滚）+ `lib/security.ts` 的 hooks；
- `crates/playbook/src/model.rs`：`ACTION_REAUTH` 契约 34 → 36。

## 1. 硬性约束

- **只读验证**：不改任何文件、不改配置、不部署。`fmt-check` 失败时**不要**跑 `devbox.py fmt`，原样报回。
- 不在 Windows 本机跑 cargo；全部通过 `python scripts/devbox.py ...`（在 `E:\ROOT\ZaoBot` 下）。
- 不触碰 FRF 上 `/app/github` 下除 ZaoBot 外的任何项目。
- **不得**在 FRF 上真实启用/改写 fail2ban、真实启用防火墙、**真实挂 systemd 定时器**。
- **不得**部署生产（139.159.162.131）。
- 冒烟只跑第 18 段（`--sections 18`）；环境失败记录后继续，不反复重跑。

## 2. 执行顺序与命令

### 2.1 前端（Windows 本机，`cd E:\ROOT\ZaoBot\web-next`）

```
npx tsc --noEmit
npm test
npm run build
```

（`npm ci --ignore-scripts` 可跳过：`node_modules` 已存在且与锁文件一致；**跳过要写明**。）

### 2.2 后端（FRF）

```
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py test -p zaobot-cli
python scripts/devbox.py test -p zaobot-server --filter firewall
python scripts/devbox.py test -p zaobot-server --filter start_run_allowlist
python scripts/devbox.py test -p zaobot-server --filter maintenance
python scripts/devbox.py check
```

### 2.3 冒烟（FRF）

**先构建 release 二进制**——冒烟脚本直接跑 `./target/release/zaobot`，**不会自己构建**；
用旧二进制跑会把「产品没生效」误报成断言失败（C1-04 的复跑就撞到过：二进制 mtime 早于源码）。

```
python scripts/devbox.py build
PYTHONIOENCODING=utf-8 python scripts/smoke-agent.py --sections 18
```


### 2.4 产物体积与磁盘（只记录，不构建）

```
python scripts/devbox.py status
```

## 3. 验收标准

| # | 项 | 通过判据 |
|---|---|---|
| 1 | `npx tsc --noEmit` | 0 error |
| 2 | `npm test` | 0 failed；**不得少于** Cycle 1 后的基线 **86 files / 1979 tests**（C2-03 会再加） |
| 3 | `npm run build` | rc=0；记录入口 chunk 名与大小 |
| 4 | `fmt-check` / `clippy` | 通过 / 无新警告 |
| 5 | `zaobot-playbook` | 0 failed；记录测试总数（C2-01 全部 R1 后基线 **657**） |
| 6 | `zaobot-cli` | 0 failed |
| 7 | `zaobot-server --filter firewall` | 0 failed |
| 8 | `zaobot-server --filter start_run_allowlist` | 0 failed |
| 9 | `zaobot-server --filter maintenance` | 0 failed |
| 10 | `check` | `CHECK OK`；记录 `test=` |
| 11 | 冒烟第 18 段 | exit 0、0 FAIL；记录新增断言的 PASS 数；`PASS 沙箱已清理`、宿主 nginx 快照未变 |
| 12 | `devbox status` | 记录产物大小、构建锁、`/app` 剩余空间 |

## 4. 报告格式

每项：命令 → 真实输出尾部（保留 `test result:`、`CHECK OK`、`Test Files`/`Tests`、失败断言原文）→ 判定。
失败项**不要**尝试修复。最后一句总结：全绿 / 有 N 项失败（列项号）。
