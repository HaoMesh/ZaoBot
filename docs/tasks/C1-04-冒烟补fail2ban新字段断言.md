# C1-04：冒烟第 18 段补 fail2ban 新字段的端到端断言

> 状态：待派发。Cycle 1 收尾，2026-12-04。
> 依赖：C2-01 的 `model.rs` 补丁完成后派发（同 crate，避免并发）。
> 范围：**只改 `scripts/smoke-agent.py`**（假 `fail2ban-client` + 第 18 段新增断言）。
> **不部署生产**。

## 0. 为什么

Cycle 1 给 `GET /api/fail2ban` 的每个 jail 加了 8 个字段（`journalmatch` / `ignoreip` /
`effective_journalmatch` / `effective_logpath` / `total_failed` / `currently_banned` /
`healthy` / `health_detail`），单测覆盖了它们，但**端到端一次都没验过**：

- 第 18 段现有的 fail2ban 断言（`scripts/smoke-agent.py:1641-1650` 附近）只查
  `installed` / `running` / `banned.{sshd,waf}` / `jails` 形状 / 只读无 reload。
- 假 `fail2ban-client`（`FAKE_F2B`，约 `:150-166`）的 `case "$1"` 只处理 `--version|-h` / `ping` / `status`，
  **`get` 落到 `exit 0` 且无输出** → 后端把 `effective_*` 判为「读不到」，
  `healthy` 走 `runtime_readable == false` 分支返回 `null`。

所以冒烟里这 8 个字段**永远只走降级路径**，「正常路径能返回正确值」这件事从未在真实二进制上验证过。
2026-12-04 的第 18 段实跑（82 PASS / 0 FAIL）证实了这个缺口：旧字段全绿，新字段零断言。

## 1. 要做的改动

### 1.1 扩展假 `fail2ban-client`（`FAKE_F2B`）

保持既有分支（`--version|-h` / `ping` / `status`）**逐字不变**，新增 `get` 分支。
输出必须**逐字复现真实 fail2ban 1.1.1 的 beautifier 装饰**（后端要剥掉它，冒烟正好验证这一层）：

```sh
  get)
    case "$3" in
      journalmatch)
        case "$2" in
          zaobot-sshd) printf 'Current match filter:\n_SYSTEMD_UNIT=ssh.service + _SYSTEMD_UNIT=sshd.service + _COMM=sshd + _COMM=sshd-session\n' ;;
          zaobot-waf)  printf 'No journal match filter set\n' ;;
        esac ;;
      logpath)
        case "$2" in
          zaobot-sshd) printf 'No file is currently monitored\n' ;;
          zaobot-waf)  printf 'Current monitored log file(s):\n|- /var/lib/zaobot/waf/block.log\n' ;;
        esac ;;
    esac ;;
```

**为什么这样设计**（与后端 `crates/playbook/src/f2b.rs` 的判定一一对应）：

| jail | backend | journalmatch | logpath | 期望 `healthy` |
|---|---|---|---|---|
| `zaobot-sshd` | `systemd` | 含 `sshd-session` | 哨兵（无文件） | `true` |
| `zaobot-waf` | `auto` | 哨兵（无） | 有文件 | `true` |

`sshd` 走 journal、`waf` 走文件，两条路径都被覆盖；哨兵串同时验证了「哨兵是有效回答、不是坏输出」。

### 1.2 新增断言（≥ 8 条，全部 `check(...)`）

在第 18 段现有 fail2ban 块之后追加（**不得修改或删除既有断言**）：

1. `jails.sshd.effective_journalmatch` 恰好等于 `_SYSTEMD_UNIT=ssh.service + _SYSTEMD_UNIT=sshd.service + _COMM=sshd + _COMM=sshd-session`——**不含** `Current match filter:` 前缀。
2. `jails.sshd.effective_logpath` 为 `None`（哨兵被识别为「没有配置」，不是把提示文字当值）。
3. `jails.sshd.healthy is True` 且 `health_detail == ""`。
4. `jails.waf.effective_logpath` 恰好等于 `/var/lib/zaobot/waf/block.log`——**不含** `Current monitored log file(s):` 与 `|- `。
5. `jails.waf.effective_journalmatch` 为 `None`。
6. `jails.waf.healthy is True`。
7. `jails.sshd.total_failed` 与 `currently_banned` 都是**整数**（假 `status` 输出里没有这两行 → 应为 `0`；断言 `isinstance(x, int)` 且 `== 0`）。
8. 只读仍然成立：`GET /api/fail2ban` 之后 `FW_LOG` 里出现 `fail2ban-client get` 调用，但**没有** `reload` / `set` / `-t`。

### 1.3 一条「读不到就不误报」的负向断言（可选但推荐）

临时把假 `get` 改成 `exit 1`（可用环境变量或第二份假二进制），再 `GET /api/fail2ban`，
断言 `healthy is None` 且 `health_detail` 非空、**不是** `False`。
若实现成本高于收益（需要第二份假二进制），在报告里说明并跳过——**不要**为了做这条把段 18 的既有结构改乱。

## 2. 可改文件（越界即打回）

```
scripts/smoke-agent.py    # 仅 FAKE_F2B 与第 18 段新增断言
```

**不得修改**：`crates/**`、`web-next/**`、`docs/**`、其它 `scripts/*.py`、任何 YAML。

## 3. 验收标准

1. `python -c "import ast;ast.parse(open('scripts/smoke-agent.py',encoding='utf-8').read())"` 通过。
2. `PYTHONIOENCODING=utf-8 python scripts/smoke-agent.py --sections 18` **exit 0**，
   第 18 段 0 FAIL；报告 PASS/FAIL 计数与新增断言的原文。
3. 既有断言一条不少、语义未变（diff 里只能有新增行 + `FAKE_F2B` 的 `get` 分支）。
4. 报告写明：假 `get` 的完整 sh 代码、新增断言的完整 Python 代码、实跑输出尾部、
   以及是否有负向断言（做了/跳过及原因）。

## 4. 硬性约束

- **不改任何既有断言**；不重排段 18 的结构；不改假二进制的既有分支。
- 不跑其它段、不跑全量冒烟、不用 `--capture` / `--keep`。
- 不改 Rust / 前端 / 文档。
- 不在 FRF 上真实改写 fail2ban 或防火墙（段 18 全程用假二进制）。
- **不部署生产**。
