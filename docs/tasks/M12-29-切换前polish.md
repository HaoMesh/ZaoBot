# M12-29 切换前的前端 polish

> 页面任务验收时留下的几处小债，改完就进 M12-30。范围小但都是真实缺陷或一致性。
> 先读相关页面与 M12-30 任务书（确认不在切换任务范围内）。

## 四项

1. **新建站点统一为先预演**（M12-24 的设计取舍，规划者采纳执行者的意见）
   - `pages/sites/index.js` 的新建流程从 `runDirect` 改为 `dryThenRun`；
     文案「预演没有通过，未改动系统。」与编辑一致
   - 更新 page-sites 对应断言（原「只发一个请求」改为「先 dry_run 再执行」）
2. **定时页空状态文案**对齐菜单项：把「在剧本卡片上点『定时』即可创建」
   改为「在剧本卡片的更多菜单里点『定时…』即可创建」（page-schedules 断言跟随）
3. **改密对话框唯一化**（M12-27 指出的重复 DOM id）
   - `app/services.js` 增加 `dialogs.openChangePassword()`；`app/Shell.js` 挂唯一一份
     `ChangePasswordDialog` 并通过服务控制开关
   - `pages/settings/account.js` 改为调用该服务，删除页面内自渲染的那一份
   - 测试：设置页点「修改密码」打开的是外壳那份（DOM 里只有一个 `cpd-*` 集合）；
     外壳顶栏按钮仍工作
4. **`confirm` 支持 `message` 别名**（M12-27 指出的契约差异）
   - `ui/confirm.js`：`message` 等价于 `body`（`body` 优先），无其它行为变化
   - 一条测试

## 可改文件

```
crates/server/web/js/pages/sites/index.js
crates/server/web/js/pages/schedules/index.js
crates/server/web/js/pages/settings/account.js
crates/server/web/js/app/Shell.js
crates/server/web/js/app/services.js
crates/server/web/js/ui/confirm.js
crates/server/web-tests/page-sites.test.js
crates/server/web-tests/page-schedules.test.js
crates/server/web-tests/page-settings*.test.js
crates/server/web-tests/ui-*.test.js
crates/server/web-tests/app-shell.test.js
```

不许碰其它文件；`routes.js` 不动；任何 `.rs`、`scripts/`、旧前端不动。

## 验收

```bash
node scripts/web-test.mjs     # 全绿，条数只增不减（当前 1268）
node scripts/check-web.mjs    # 308
```

## 回复里说明

- 新建站点的预演失败/执行失败分别走哪条文案，与编辑是否完全一致
- 改密对话框唯一化后，外壳与设置页的行为差异（焦点、Esc）
- confirm 的 `message`/`body` 优先级
- 每一步改了哪些断言、为什么不是代码错
