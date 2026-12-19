# ADR-023 阶段 D2：删除旧 web-tests、退役 `web-test`

> 前置：D1 验收通过且文件线 review 逐用例映射（登录/guards/tokens/markdown 抽查）通过；**D2 不删旧 UI 资产**。
> 删除前必须 `python scripts/devbox.py snapshot d2-before`；`/legacy/` 必须仍 200；`/v/` 与旧资产全部保留。
>
> 本任务只做：删旧测试夹具、删旧测试脚本、退役 devbox 的 web-test 子命令、更新文档/门禁。
> **不改 Rust、不改旧 UI、不改 v2 页面**；旧 UI 仍可回退。

## 可改文件

```
crates/server/web-tests/**                删除（93 test + 3 helper + 77 具名夹具 + 118 raw）
scripts/web-test.mjs                      删除
scripts/devbox.py                         删除 web-test 子命令/帮助/本地引用（仅与 web-test 相关）
docs/发布检查清单.md                       旧 web-test 门禁改为 v2 npm test + 冒烟
docs/安装与升级.md                         旧 web-test 引用
docs/前端-设计系统.md                      旧测试引用
docs/ADR-012-前端重构.md / ADR-023        阶段 D 记录
docs/tasks/M12-13-*.md                     --capture 目标移出 web-tests（历史任务书加注）
```

## 验收

```bash
python scripts/devbox.py check                 # 2119 或只多不少（本任务不改 Rust）
cd web-next && npm ci --ignore-scripts && npm run build && npm test   # 1333×2（D1 后）
node scripts/smoke-agent.py                   # 两轮 762/0（旧 UI 仍在）
curl -I http://127.0.0.1:<smoke>/legacy/      # 200，仍引用 /v/<hash>/
python scripts/devbox.py web-test             # 应报未知子命令
```

- 另跑一次 `node web-next/scripts/check-crosswalk.mjs`：旧测试文件已删除，脚本应能明确报「旧测试目录不存在」或改为读取快照中的 D1 备份——按实现说明；映射表保留在 docs。
- `grep -rn "web-test\|web-tests" scripts docs crates --exclude-dir=target`：只剩历史 ADR/任务书说明，不再有可执行引用。
- `/legacy/` 与 `/v/` 不动：本任务不触碰 `crates/server/web/**`、`assets.rs`、`ZAOBOT_UI`。

## 回滚

- 恢复 `crates/server/web-tests/**`、`scripts/web-test.mjs`、`scripts/devbox.py` 的 web-test 段（从 d2-before 快照）。
- 旧 UI 与 `/legacy/` 未动，无需数据回滚。

## 回复

删除数量、devbox 改动、文档引用清理、check/npm/smoke/legacy 验证、crosswalk 脚本处理、未验证项。
