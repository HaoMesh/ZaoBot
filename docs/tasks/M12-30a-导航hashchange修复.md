# M12-30a 导航：hashchange 监听到正确的对象上

> M12-30 的切换执行者在真实浏览器里发现：**点击侧栏导航不切页**。
> `app/router.js:33` 写的是 `location.addEventListener('hashchange', sync)`，
> 而浏览器里 `Location` 不实现 `EventTarget`——`typeof window.location.addEventListener`
> 是 `undefined`，条件不成立，监听器从未挂上。只有首屏带 hash 的深链接能用。
> web-tests 的假 location 带 `addEventListener`，所以测试全绿掩盖了它。
> 这是 v1.0 的阻断级 bug，必须先修，再继续 M12-30。

## 要改什么

1. `createAppServices` 增加 `window` 参数（main.js 传 `window`，测试传假对象）；
   services 里暴露它
2. `createRouter({ location, window, routes })`：
   - 优先在 `window` 上监听 `hashchange`（真实浏览器唯一正确的对象）
   - 兼容：没有 window 但 location 自支持 addEventListener 时退回旧路径（现有测试）
   - `navigate()` 行为不变
3. `main.js` 把 `window` 传给 `createAppServices`
4. **回归测试要能抓住原 bug**：构造一个「location 没有 addEventListener、window 有」的
   环境，触发 window 的 hashchange，断言 store 路径变化；旧实现会失败
5. 检查其它地方有没有同类「在 Location 上监听/调用不存在的方法」的写法（grep）

## 可改文件

```
crates/server/web/js/app/router.js
crates/server/web/js/app/services.js
crates/server/web/js/main.js
crates/server/web-tests/app-router.test.js
crates/server/web-tests/app-testkit.test.js   （如假环境构造在这里）
```

不许碰其它页面、组件、lib、`next.html`、任何 `.rs`、`scripts/`。

## 验收

```bash
node scripts/web-test.mjs     # 全绿（当前 1271，只增不减）
node scripts/check-web.mjs    # 308
```

真实浏览器复核（预览实例已在跑）：`http://192.168.5.105:20090`，admin / `Preview-ZaoBot-12345`。
打开后点击侧栏「网站」「监控」「设置」，地址与正文都要变；浏览器后退要回上一页。
把三项的真实结果贴进回复。

## 回复里说明

- 最终监听挂在哪个对象上，旧测试为什么没抓到
- 预览实例浏览器复核的三项结果
- 还有没有其它 Location/History 的错误假设
