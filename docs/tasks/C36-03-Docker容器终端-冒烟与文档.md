# C36-03：Docker 容器终端 · 冒烟与文档门禁

> 状态：**待派发**（依赖 C36-01、C36-02 完成并验收）。
> Cycle 36，2026-12-07。
> 范围：`scripts/smoke-agent.py` 第 19 段（按需）、`docs/使用手册.md`、`docs/安全说明.md`、
> `docs/ADR-040-容器终端.md`（补实测）。**不改业务代码/前端。** 不部署。

## 1. 冒烟

第 19 段已是真实 Docker 容器链路。本任务：
1. 先确认后端/前端单测覆盖容器终端（C36-01 8 类、C36-02 组件 URL/抽屉）；
2. 在第 19 段加一条**最小**真实检查：用现有一次性容器，若能拿到容器名，则
   `GET /api/terminal/ws?container=<name>` 的握手返回 101 并收到 ready（同一 origin/cookie），
   或至少验证非 WebSocket 的 400/426 行为；如果 smoke 没有 WS 客户端，改用
   `curl` 只验 HTTP 升级头/鉴权拒绝（401/403/400），并写 NOTE 说明完整 PTY 由 server 集成
   测试覆盖，不伪造 WS 交互。
3. 负向：不存在容器名、非运行容器名 → 400/503 可读错误；不能 500。
4. 第 19 段原有容器断言不得回归；宿主容器/卷/网络零残留。

## 2. 文档

1. `docs/使用手册.md` Docker 一节：删除「v1.0 不提供 docker exec、容器终端」旧句，
   改为「运行中容器可在抽屉打开容器终端；固定 `sh`，只支持有 /bin/sh 的镜像；
   同源/再认证沿用宿主终端；不提供任意 exec 命令、构建/推送/多机」。
2. `docs/安全说明.md`：补一段容器终端信任边界——zaobot root 与宿主终端同级；
   容器内命令不受面板审计（只审计 open/close 与 session/container），不要在里面放长期口令。
3. `docs/ADR-040-容器终端.md`：补「实测」——单测数量、第 19 段检查、未覆盖
   （distroless 无 sh、rootless Docker、WS 浏览器实测）。
4. `docs/发布检查清单.md` 暂不加 R-xx（1.10.20 发布门禁统一写）。

## 3. 门禁

```bash
python scripts/devbox.py check          # 全量 Rust
cd web-next && npm test                 # 全量前端
npm run build
cd .. && python scripts/devbox.py build
python scripts/smoke-agent.py --sections 19
```

- `CHECK OK`、npm 全绿、build 通过、第 19 段 0 FAIL；证据 `dist/verify/c36-03/`。
- 不跑全量 26 段（留给 1.10.20 发布门禁）；不部署、不访问生产。

## 4. 交回内容

第 19 段逐条 PASS/FAIL、check/npm/build 数字、文档 diff、未覆盖环境。
