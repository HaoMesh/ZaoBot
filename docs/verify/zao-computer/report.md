# 云电脑（隔离虚拟桌面 + 浏览器）验收记录

- 日期：2026-12-11
- 范围：ADR-065 阶段 C v1；worker 桌面模式（Xvfb + fluxbox + x11vnc + websockify/noVNC + headed Chromium）；面板「应用 › 云电脑」标签。
- 结论：**worker 在 FRF 用真实 Xvfb/noVNC/Chromium 通过桌面启动、查看器、进程清理与错误路径检查；面板侧 33 项测试通过。真实用户浏览器打开 noVNC 的整链 E2E 未做。**

## 概念修正

浏览器不是独立于云电脑的顶层能力：**云电脑是隔离虚拟桌面，浏览器在桌面内运行**。用户通过 noVNC 观看/操作桌面；Bot 的 browser_open/read/click/type/close 工具作用于同一桌面。worker 仍以 MCP 连接器接入，复用 allowlist、Bot grant、写工具逐次审批与审计。

## Worker 桌面模式（FRF 实测）

环境：Debian 13、Node v24.20.0、Chromium `/usr/bin/chromium`、playwright-core@1.56.0；FRF 默认 `:99/5900/6080` 属于其它项目，实测使用可配置的 `:114 / 5914 / 6094`。

启动栈：

1. `Xvfb :114 -screen 0 1280x800x24 -nolisten tcp`
2. `fluxbox`
3. `x11vnc -rfbport 5914 -rfbauth <0600 temp> -forever -shared -noxdamage -localhost`
4. `websockify --web=/usr/share/novnc 127.0.0.1:6094 127.0.0.1:5914`
5. Playwright `chromium.launch({ headless:false, args:['--start-maximized','--window-size=1280,800','--window-position=0,0'] })`

实测原文：

```
desktop ready display=:114 vncPort=6094 vncBind=127.0.0.1 viewer=/viewer
{"status":"ok",...,"desktop":true,"display":":114","vncPort":6094,"viewer":"/viewer"}
/vnc.html: HTTP 200 bytes=17810
initialize / tools/list / browser_open 正常
xwininfo -root -tree -display :114:
  0xe00003 "Example Domain - Chromium": ("chromium ...") 1279x799+0+0
/viewer?token=test-token -> 302 .../vnc.html?autoconnect=1&resize=scale
/viewer?token=wrong -> 401
```

- SIGTERM/SIGINT：browser、websockify、x11vnc、fluxbox、Xvfb 全部退出，临时 rfbauth 删除，无监听残留。
- 异常路径：x11vnc 端口被占、Chromium 被杀、Chromium 路径不存在、缺 VNC 密码：worker 非零退出并清理；headless `/viewer` 404。
- 密码/令牌不出现在日志或跳转 URL；日志 grep 计数 0。
- headless 回归套件 27 项全 PASS。

## 面板侧

- `web-next/src/pages/bot/computer.tsx`（由浏览器页改造）：
  - 连接器「内置云电脑」（兼容旧名「内置浏览器」，保存时改名）。
  - 保留创建/更新/测试/状态/工具数/授权数/自动测试/安全错误文案。
  - 桌面查看器：默认 `http://<面板主机>:<端口>/vnc.html?autoconnect=1&resize=scale`（host 取 `window.location.hostname`，端口默认 6080、可编辑并校验）；`window.open` 新标签打开；说明 VNC 密码在 worker、默认回环、远程需 `COMPUTER_VNC_BIND=0.0.0.0` + 防火墙/TLS。
  - 安装命令：`xvfb fluxbox x11vnc websockify novnc` 依赖 + `COMPUTER_ENABLE_DESKTOP=1 COMPUTER_VNC_PASSWORD=... BROWSER_TOKEN=... BROWSER_ALLOWED_HOSTS=...`。
- `apps.tsx`：第四个标签「云电脑」/`MonitorIcon`；旧 `?tab=browser` 映射到 `computer`。
- `skills.tsx`：云电脑已启用；浏览器卡片改为「浏览器（云电脑内）」；都指向 `?tab=computer`。
- 测试：`computer.test.tsx` + `apps.test.tsx` + `skills.test.tsx` + `connectors.test.tsx` 4 files / 33 tests passed；触碰文件 tsc 0 错误。
- 浏览器实测：云电脑标签、旧 `?tab=browser` 映射、查看器 URL 推导、375px 无横向溢出。
- 截图：`docs/verify/zao-computer/computer-tab.jpg`。

## 使用

1. 安装 worker 依赖与系统包；在服务器启动桌面模式（见 README）。
2. 面板「应用 › 云电脑」填 worker MCP URL/Token，保存并测试。
3. 「打开查看器」查看桌面；输入 worker 的 VNC 密码（x11vnc 仅前 8 位有效）。
4. 到连接器页允许浏览器工具、授权给 Bot；对话中使用，click/type 仍逐次审批。

## 未验证 / 风险

1. **真实用户浏览器打开 noVNC 的整链 E2E 未做**：worker 已用 curl/xwininfo 验证查看器与桌面窗口，面板页只用 mock 验证；未从真实浏览器完成一次 VNC 登录。
2. noVNC 为明文 HTTP；默认只绑回环，远程观看需 `COMPUTER_VNC_BIND=0.0.0.0` + 防火墙/TLS 反代 + 强密码；VNC 密码仅前 8 字符有效。
3. 一个 Xvfb 桌面被多个 Bot context 共享（窗口叠加）；用户 VNC 键鼠操作不经面板逐次审批/审计，MCP 工具调用仍经审批。
4. 无剪贴板/文件传输/音频/多显示器；无截图工具；headed Chromium 资源占用更高。
5. `BROWSER_NO_SANDBOX=1` 会关闭 Chromium 沙箱；生产应使用专用低权限用户并尽量启用沙箱。
6. 未提交 git，未部署生产。
