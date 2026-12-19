# C26-03：DOCKER-USER 顺序门禁与视觉

> 状态：**已完成**。Cycle 26，2026-12-06。
> 依赖：C26-01 后端、C26-02 前端。只验证，不改代码；不部署。

## 1. 门禁

1. `python scripts/devbox.py check`（fmt/clippy/全量 Rust test；记录 CHECK OK test=N）。
2. `cd web-next && npm test` 两次（记录文件/用例数，两次一致）。
3. `cd web-next && npm run build`；`python scripts/devbox.py build`。
4. `python scripts/smoke-agent.py --sections 18`（安全冲刺；C25-05 已全量 885 PASS，
   本轮只改只读防火墙诊断，跑第 18 段即可；记录 PASS/FAIL/NOTE）。

## 2. 预览与接口

1. `preview start --port 20090`，登录 admin。
2. `GET /api/firewall`：
   - 200；有 docker 发布端口时 `docker_user` 含新字段 `order_ok/order_note/forward_jumps`；
   - FRF 预览账号非 root 时 iptables 可能不可用：`available=false` 或 order_ok=null，**不能 500**；
   - 无 docker ports 时 docker_user=null；401 抽查。
3. `/security?tab=firewall` 1440 收起/展开、390：
   - Docker 提示、dockerUserText、orderText 正常；
   - order_ok=false 的 destructive Alert 用前端测试/Fetch 夹具验证；若预览无法制造该状态，
     记录“仅前端测试覆盖”，不伪造截图；
   - 页面无横向溢出、无写按钮、控制台无 JS 错误。
4. `preview stop`。

## 3. 报告

CHECK/前端/build/冒烟结果；API JSON 关键字段；截图/夹具证据；未达标/未覆盖。不贴大段代码。
