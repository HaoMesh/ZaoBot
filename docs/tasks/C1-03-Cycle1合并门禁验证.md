# C1-03：Cycle 1 合并门禁验证（FRF 全量）

> 状态：待派发。Cycle 1，2026-12-04。
> 依赖：**C1-01（含 R1/R2 修订）与 C1-02 都通过审查后**派发。
> 范围：**只跑验证，不改任何代码**。若门禁失败，把失败原样带回，由主模型分析后另派修复任务。
> **不部署生产**。

## 0. 为什么这次要跑全量

按 `docs/测试分级`（记忆 `zaobot-test-scope`）：

- C1-01 改了 `crates/playbook/src/f2b.rs`（`playbook` crate）；
- C1-02 改了 `web-next/src/lib/ssh.ts` 与 `web-next/src/lib/waf.ts`——**动了 `lib/**`，
  前端验收必须跑全量 `npm test`（含 `src/test/guards.test.ts` 分层守卫）**，不能只跑目标目录。

后端按 L2（跨 crate：`playbook` 的类型被 `server` 序列化）跑相关 crate 全量 + 全量 `check` 一次。

## 1. 硬性约束

- **只读验证**：不改任何文件、不改配置、不升级依赖、不部署。
  唯一例外：`devbox.py fmt` 若报格式问题——**不要自己跑 `fmt` 修**，把 `fmt-check` 的失败原样报回。
- 不在 Windows 本机跑 cargo；全部通过 `python scripts/devbox.py ...`（在 `E:\ROOT\ZaoBot` 下执行）。
- 不触碰 FRF 上 `/app/github` 下除 ZaoBot 外的任何项目。
- **不得**在 FRF 上真实启用/改写 fail2ban、不得真实启用防火墙、不得挂真实定时器。
- **不得**部署生产（139.159.162.131）。
- 冒烟若因环境失败（Docker Hub / Pebble / 网络），**记录后继续**，不为凑绿反复重跑；
  有效轮判定：SSH ACL 之类与本轮改动无关的既有失败不算回归。

## 2. 执行顺序与命令

### 2.1 前端（Windows 本机，`cd E:\ROOT\ZaoBot\web-next`）

```
npm ci --ignore-scripts          # 供应链约束；node_modules 已存在时可跳过，但要在报告里写明是否跳过
npx tsc --noEmit
npm test                         # 全量，含 guards.test.ts
npm run build
```

### 2.2 后端（FRF）

```
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py test -p zaobot-server --filter fail2ban
python scripts/devbox.py check                     # 全量 fmt + clippy + test
```

### 2.3 冒烟（FRF）

```
python scripts/smoke-agent.py --sections 18        # 第 18 段：防火墙 / SSH / fail2ban / WAF / 日志
```

**只跑第 18 段**，不跑全量 26 段（`zaobot-test-scope`：不为单个小功能跑全量冒烟）。
若 `--sections` 参数不存在，**不要改脚本**，改为报告「无按段过滤能力」并跳过冒烟。

### 2.4 产物体积（不构建，只记录现状）

```
python scripts/devbox.py status                    # 记录 FRF 上的「产物」大小与构建锁状态
```

**不要**为了量体积去跑 `build --fresh` 或 `release.py`。

## 3. 验收标准（报告必须逐项给出真实输出尾部）

| # | 项 | 通过判据 |
|---|---|---|
| 1 | `npm ci --ignore-scripts` | rc=0（或写明跳过及原因） |
| 2 | `npx tsc --noEmit` | 0 error |
| 3 | `npm test` | 0 failed；**files / tests 数字不低于基线 86 / 1970**；`guards.test.ts` 全绿 |
| 4 | `npm run build` | rc=0；报告入口 chunk 名与大小 |
| 5 | `fmt-check` | 通过 |
| 6 | `clippy` | 无新警告 |
| 7 | `test -p zaobot-playbook` | 0 failed；报告测试总数 |
| 8 | `test -p zaobot-server --filter fail2ban` | 0 failed；报告测试总数 |
| 9 | `check` | `CHECK OK`；报告 `test=` 数字 |
| 10 | 冒烟第 18 段 | 0 FAIL；若为环境失败，写明失败断言原文与归因 |
| 11 | `devbox status` | 记录产物大小、构建锁、FRF 磁盘剩余 |

## 4. 报告格式

对每一项：命令 → 真实输出尾部（保留 `test result:` 行、`CHECK OK` 行、失败断言原文）→ 判定。
失败的项**不要**尝试修复，原样带回。最后给一句总结：全绿 / 有 N 项失败（列出项号）。
