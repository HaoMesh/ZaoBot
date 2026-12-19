# C3-03：WAF 误报豁免的合并门禁与冒烟

> 状态：**待派发**。Cycle 3，2026-12-04。
> 依赖：C3-01（后端）与 C3-02（前端）都已交付且通过主模型审查。
> 范围：**只加冒烟断言**（`scripts/smoke-agent.py`）；跑门禁；**不改产品代码**。
> **不部署生产**。

## 0. 一句话

WAF 配置生成是生产核心路径；本轮必须跑全量 Rust 门禁、前端全量测试与构建，
并在 26 段冒烟里补一条「豁免设置 → 预览生成」的端到端断言，确认既有 WAF 流程零回归。

## 1. 顺序（固定）

1. **先构建**：`python scripts/devbox.py build`
   （冒烟脚本不会自己构建；旧二进制会把「没生效」误报成断言失败——C2 已有教训）。
2. 后端全量：`python scripts/devbox.py check`
3. 前端：
   ```
   cd web-next && npm test        # 两轮
   cd web-next && npx tsc --noEmit
   cd web-next && npm run build
   ```
4. 冒烟：先加断言（§2），再跑全量 26 段。
5. 汇报；**不停留在中间态**。

## 2. 冒烟新增断言（`scripts/smoke-agent.py`，WAF 线性段）

位置：`# ---- 4. WAF ----` 里，**首次 `PUT /api/waf/settings` 成功并断言完 preview 之后、
`bad_waf`（rps=0 的 400 用例）之前**。

不改任何既有断言、不改 `waf_settings` 原对象。用深拷贝做一次「临时带豁免」的保存与还原：

```python
waf_exempt = copy.deepcopy(waf_settings)
waf_exempt["exempt_uris"] = [
    {"host": "smoke.example", "path": "/smoke-exempt/", "match_kind": "prefix"}
]
code_e, put_e = api_http("PUT", "/api/waf/settings", waf_exempt, label="waf-exempt")
prev_e = put_e.get("preview") or {}
check("WAF 豁免保存成功", code_e == 200, str(code_e))
check("豁免进入预览的 $waf_exempt map",
      'map "$host$uri" $waf_exempt {' in (prev_e.get("http") or "")
      and r"~^smoke\.example/smoke-exempt/ 1;" in (prev_e.get("http") or ""),
      (prev_e.get("http") or "")[:200])
check("豁免时 server 改用 block 变量",
      "$waf_method_block" in (prev_e.get("server") or "")
      and "$waf_method_hit" not in (prev_e.get("server") or ""),
      (prev_e.get("server") or "")[:200])
check("状态回读含豁免条目",
      ((put_e.get("settings") or {}).get("exempt_uris") or [{}])[0].get("path")
      == "/smoke-exempt/",
      str((put_e.get("settings") or {}).get("exempt_uris"))[:120])

# 还原：后续既有断言（如 server.conf 含 if ($waf_args_hit)）依赖无豁免的输出
code_r, put_r = api_http("PUT", "/api/waf/settings", waf_settings, label="waf-exempt-reset")
check("豁免还原后预览不再出现 $waf_exempt",
      code_r == 200 and "$waf_exempt" not in ((put_r.get("preview") or {}).get("http") or ""),
      str(code_r))
```

注意：
- `api_http` / `check` / `copy` 都已在该文件里可用，沿用现有风格。
- 字符串里的 `~^smoke\.example/...` 要用原始字符串，避免 Python 转义。
- 不改冒烟的分段、计数横幅、退出码逻辑。

## 3. 运行冒烟（全量 26 段）

```
python scripts/smoke-agent.py
```

- 预计超过 10 分钟：用 `run_in_background` 启动，把输出重定向到
  `dist/verify/c3-03/smoke.log`，然后轮询该文件（不要重复启动第二次）。
- 判据：退出码 0、`0 FAIL`；新增 4 条断言必须 PASS。
- 若出现与本次改动无关的环境性失败（例如宿主临时状态），保留原始日志，
  重跑一次并在报告里并列两次结果；**不允许**为变绿而改断言。

## 4. 验收与报告

报告必须包含：
1. `devbox.py build` 与 `check` 的结论行（`CHECK OK … test=N`）；
2. 两轮 `npm test` 的文件/用例数、`tsc` 退出码、`build` 入口文件与体积；
3. 冒烟：总 PASS/FAIL、26 段是否全部执行、新增 4 条断言的原文与结果、日志路径；
4. 冒烟脚本的精确改动 diff；
5. 任何失败、跳过、NOTE 或与预期不符之处（原样引用日志）。

## 5. 硬性约束（违反即打回）

- **只改 `scripts/smoke-agent.py` 的测试断言**；不碰产品代码、不碰 docs、不改构建脚本。
- 不部署；不碰 FRF `/app/github` 下除 ZaoBot 外的项目；不碰生产 139.159.162.131。
- 冒烟前必须 `devbox.py build`，且确认 build 时间晚于源码改动。
- 全量 `npm test` 与 `check` 不允许跳过；失败就如实报告，不得放宽断言。
