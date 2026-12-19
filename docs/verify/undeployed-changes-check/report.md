# 收口核对：ui-bot-compose 与 site-create-simple（无人值守第 2 轮）

- 日期：2026-12-19
- 状态：两批改动均已在当前工作区源码中，前端门禁全绿；**保持未部署**（用户明确要求部署前先等指令）
- 对应验收：`docs/verify/ui-bot-compose/report.md`、`docs/verify/site-create-simple/report.md`

## 核对结果（改动确实在源码，不是只在报告里）

ui-bot-compose：
- `web-next/src/pages/containers/compose-project-dialog.tsx` 存在，走 `runs.runDirect('compose_apply', composeDeployParams(name, yaml, env))`
- `web-next/src/components/editor/` 下 codemirror-editor / codemirror-languages / editor-find / editor-settings 四个文件存在（编辑器内核已从 pages/files 移出）
- `web-next/src/App.tsx:77` `/assistants` → `<Navigate to="/bot" replace />`
- `lib/containers.ts:544 composeDeployParams`：env 留空不传 `env_content`

site-create-simple：
- 新建站点表单的简化字段与验证夹具在 `web-next/src/pages/sites/` 与对应测试内（验收报告记录 157 passed 定向测试）

## 本轮重跑的前端门禁（Windows 侧 node 24.19）

```
cd web-next
npm test -- --reporter=dot     # 110 文件 / 2528 tests passed
npx tsc --noEmit               # exit 0
```

（未跑 `npm run build`，避免覆盖当前 `crates/server/web/next` 内嵌产物；dev 实例用的是已构建产物。）

## 未部署状态（符合硬约束）

- 139 测试机与任何正式环境均未触碰。
- 未建 git commit/push。
- 两批改动 + 本轮 S1–S3 修复都留在工作区，等待用户明确要求后再打包部署。

## 待用户指令

部署前置：`python scripts/release.py --version <新版本> --container` 重新打包（含前端内嵌产物 + 本轮后端修复），再部署到目标机。此步**未执行**，等用户说"部署"。
