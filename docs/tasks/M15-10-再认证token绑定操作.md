# M15-10 文件再认证 token 绑定操作范围

> M15-08 的 token 一次性、60 秒、绑会话，但未绑定具体操作：拿到 token 可在窗口内做**任意**一次敏感文件写。
> 本任务把 token 绑定到操作 scope（write/mkdir/rename/copy/chmod/delete/upload/compress/extract/restore），
> 只能用于签发时指定的那类操作。仍不绑定具体路径（前端契约最小改动），路径残余继续记录。

## 后端（`crates/server/src/state.rs`、`routes_files.rs`）

1. `FileReauthGrant` 增 `scope: String`；`issue(user_id, session_hash, scope)`；`consume` 增加 op 参数，必须 `grant.scope == op` 才成功（取出即删；不匹配同样删除，防重试）。
2. `POST /api/files/reauth` 请求体 `{password, scope}`：
   - scope 必填，只接受 `write|mkdir|rename|copy|chmod|delete|upload|compress|extract|restore`；
   - 缺失/未知 → 400 `reauth_required`（不签发、不写审计）；
   - 成功签发绑定该 scope 的 token。
3. `check_reauth` 把 `op` 传给 consume；错误 `reauth_failed`；审计 scope `files.<op>` 不变。
4. 测试：正确/错误 scope、跨操作拒绝、一次性、过期、跨用户/会话、缺失/未知 scope、upload 错误 scope 不读 body。

## 前端（`lib/files.ts`、`pages/files/**`）

1. `FileReauth` 包装改成 `(operation, scope)`；`useFileReauth` 调 `/files/reauth` 时带 `{password, scope}`。
2. 所有写操作传对应 scope：编辑器 write、mkdir、rename、copy、chmod、delete（单/批）、upload、compress、extract、restore。
3. 测试：每类 scope 请求体正确；错误 scope 失败不重试；普通路径不弹；token 不进 state/URL/DOM。
4. 只跑 `npx tsc --noEmit && npx vitest run src/pages/files`；后端 `devbox test -p zaobot-server --filter files`。

## 验收

不跑全量/构建/冒烟；发布留后续 L3。仍记录路径未绑定、token 窗口、人类操作等残余。
