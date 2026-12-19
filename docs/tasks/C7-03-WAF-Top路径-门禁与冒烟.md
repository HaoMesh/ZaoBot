# C7-03：WAF Top 路径的合并门禁与冒烟

> 状态：**待派发**。Cycle 7，2026-12-05。
> 依赖：C7-01（后端）、C7-02（前端）已交付并通过审查。
> 范围：**只改 `scripts/smoke-agent.py` 的测试断言**；跑门禁；不改产品代码。
> **不部署生产**。

## 1. 顺序

1. `python scripts/devbox.py build`（先构建；冒烟用 release 二进制）。
2. `python scripts/devbox.py check` → `CHECK OK fmt clippy test=N`。
3. `cd web-next && npm test`（两轮）、`npx tsc --noEmit`、`npm run build`。
4. 冒烟：先加断言（§2），再跑 `python scripts/smoke-agent.py --sections 18`。

## 2. 冒烟新增（第 18 段 WAF 统计）

在 `wstats = api("GET", "/api/waf/stats", ...)` 的既有断言之后加：

```python
tp = wstats.get("top_paths") or []
check("WAF Top 路径按 站点+路径+规则 聚合",
      any(p.get("host") == "example.com" and p.get("path") == "/"
          and p.get("rule") == "signature" and p.get("count") == 1 for p in tp),
      str(tp)[:200])
check("WAF Top 路径不含查询串",
      all("?" not in str(p.get("path") or "") for p in tp), str(tp)[:200])
```

- 只加断言，不改既有断言；段内 block.log 样例仍是两条（path 均为 `/`，规则 ua/signature），
  所以上面的精确断言成立。
- 若 `top_paths` 为空或字段不符，按 FAIL 报告，不要放宽。

## 3. 运行冒烟

```
python scripts/smoke-agent.py --sections 18
```

判据：exit 0、`0 FAIL`；新增 2 条 PASS。日志 `dist/verify/c7-03/smoke-18.log`。

## 4. 报告

build 结论与二进制 mtime；`CHECK OK … test=N`；两轮 npm 文件/用例数、tsc、build 入口；
第 18 段 PASS/FAIL 与新增 2 条结果；smoke 精确 diff；任何失败/NOTE。

## 5. 硬约束

- 只改冒烟断言；不碰产品代码/docs/构建脚本；不部署；不碰 FRF 其它项目。
- 失败如实报告，不得放宽断言。
