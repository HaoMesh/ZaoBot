# Zao 浏览器 MCP Worker

面板的隔离浏览器 worker：一个独立 Node 进程，通过 **Streamable HTTP MCP**（JSON 响应）
向面板暴露固定的 10 个浏览器工具。面板把它当作普通 MCP 连接器接入，因此每次工具调用
仍会经过面板的 allowlist、Bot grant、写工具逐次审批与审计；worker 自身再加一层
网络与浏览器隔离。

worker 不修改、也不 import 面板代码（`crates/`、`web-next/` 均不涉及）。

另含可选的**云电脑桌面模式**（`COMPUTER_ENABLE_DESKTOP=1`）：同一个 worker 把 Chromium
以有头方式跑在隔离的 Xvfb 虚拟桌面上，并启动 fluxbox + x11vnc + websockify/noVNC，
用户可用普通浏览器观看/操作该桌面。MCP 工具、allowlist、审批与审计逻辑完全不变。

## 文件与依赖

| 文件 | 说明 |
| --- | --- |
| `package.json` | `type: "module"`，固定依赖 `playwright-core@1.56.0` |
| `package-lock.json` | 锁文件（npm ci 使用） |
| `server.mjs` | 全部服务端实现 |
| `Dockerfile` / `.dockerignore` | rootless Podman 运行时镜像（Node 24 + Chromium + 桌面栈，非 root 用户） |
| `build-image.sh` | 以 `zao-box` 用户构建镜像并写入 `image.lock`（镜像 ID/digest） |
| `test/worker.test.mjs` | `node:test` 测试：本地 HTTP fixture + 系统 Chromium |
| `README.md` | 本文档 |

运行时要求：

- Node.js >= 20（FRF 实测 Node v24.20.0）
- 系统 Chromium（默认 `/usr/bin/chromium`；FRF 实测 Chromium 156）
- 无需 `playwright install`：只使用 `playwright-core` + 系统 Chromium
- 桌面模式额外需要（Debian/Ubuntu）：`xvfb fluxbox x11vnc websockify novnc`
  （`novnc` 静态文件位于 `/usr/share/novnc`）

## 安装

```bash
cd workers/browser
npm ci --omit=dev
```

桌面模式再安装系统依赖：

```bash
sudo apt-get install -y xvfb fluxbox x11vnc websockify novnc
```

如 Chromium 不在 `/usr/bin/chromium`，用 `BROWSER_CHROMIUM` 指向实际二进制。

## 配置（环境变量）

| 变量 | 必填 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `BROWSER_TOKEN` | 是 | — | 面板连接器 Bearer token。缺失时进程拒绝启动 |
| `BROWSER_ALLOWED_HOSTS` | 否 | 空 | 逗号分隔的主机 allowlist。**为空时拒绝所有打开/导航** |
| `BROWSER_ALLOW_PRIVATE_HOSTS` | 否 | 空 | 逗号分隔的精确主机/IP；豁免回环/私网/链路本地/元数据地址拦截，但仍必须在 `BROWSER_ALLOWED_HOSTS` 中。默认空即保持拒绝；仅供测试或明确可信的内网站点 |
| `BROWSER_BIND` | 否 | `127.0.0.1` | 监听地址 |
| `BROWSER_PORT` | 否 | `8790` | 监听端口 |
| `BROWSER_CHROMIUM` | 否 | `/usr/bin/chromium` | Chromium 可执行文件 |
| `BROWSER_NO_SANDBOX` | 否 | 空 | 设为 `1` 时给 Chromium 加 `--no-sandbox` |
| `COMPUTER_ENABLE_DESKTOP` | 否 | 空 | 设为 `1` 启用云电脑桌面模式；未设置时保持纯 headless 行为 |
| `COMPUTER_DISPLAY` | 否 | `:99` | Xvfb 显示号；被占用时换一个（如 `:101`） |
| `COMPUTER_VNC_PASSWORD` | 桌面模式必填 | — | VNC 密码；写入 0600 临时 rfbauth，不进入 URL/日志 |
| `COMPUTER_VNC_PORT` | 否 | `6080` | websockify/noVNC 监听端口（HTTP） |
| `COMPUTER_VNC_RFB_PORT` | 否 | `5900` | x11vnc 内部 RFB 端口（仅回环）；同机已有其它 VNC 服务时调整 |
| `COMPUTER_VNC_BIND` | 否 | `127.0.0.1` | websockify 绑定地址；远程观看需显式 `0.0.0.0` |
| `COMPUTER_PUBLIC_HOST` | 否 | 请求 Host | `/viewer` 重定向使用的主机；跨机观看时建议设置 |

allowlist 语义：

- 精确主机：`example.com` 只匹配 `example.com`。
- 通配：`*.example.com` 匹配**子域**（`a.example.com`、`a.b.example.com`），
  **不匹配根域** `example.com`。若根域也要访问，请写两条：
  `BROWSER_ALLOWED_HOSTS=example.com,*.example.com`。
- 不支持裸 `*`；非法条目会拒绝启动。
- 允许的页面子资源也只能来自 allowlist。外部 CDN、字体、统计脚本等会被浏览器层
  直接 abort，页面可能因此缺失样式或脚本，但主文档仍可读取。

`BROWSER_ALLOW_PRIVATE_HOSTS` 是默认「拒绝回环/私网/链路本地/元数据地址」策略的显式例外：

- 只接受**精确主机或 IP**（如 `127.0.0.1`、`zaobot.lan`），不支持 `*` 通配，非法条目拒绝启动。
- 列出的主机仍必须出现在 `BROWSER_ALLOWED_HOSTS` 中；两处都配置才生效。
- 该例外同时作用于打开前 URL 校验、DNS 解析结果检查与浏览器子资源拦截。
- 启动日志会记录警告（只打印数量，不打印主机名）。**不要在生产共享 worker 上对
  不可信页面开启**；它只用于本地测试或明确信任的内网站点。

生产建议：用专用低权限用户运行（见 systemd 示例），**不要以 root 长跑**。
`BROWSER_NO_SANDBOX=1` 只应在内核/用户命名空间不可用（例如部分容器）时使用；
它降低 Chromium 自身沙箱强度，应配合专用用户、只读文件系统与网络 allowlist。

## 启动

```bash
BROWSER_TOKEN=replace-with-long-random-token \
BROWSER_ALLOWED_HOSTS=example.com,*.iana.org \
node server.mjs
```

启动日志会打印监听地址、版本、allowlist 与沙箱状态；不会打印 token。

## 云电脑桌面模式

设置 `COMPUTER_ENABLE_DESKTOP=1` 后，worker 在开始监听 MCP 之前先启动一套隔离桌面：

1. `Xvfb <display> -screen 0 1280x800x24 -nolisten tcp`
2. `fluxbox`（窗口管理器，`DISPLAY` 指向 Xvfb）
3. `x11vnc -display <display> -rfbport <COMPUTER_VNC_RFB_PORT（默认 5900）> -rfbauth <0600 临时文件> -forever -shared -noxdamage -localhost`
   - x11vnc 只监听回环；VNC 密码由 `x11vnc -storepasswd` 写入 `mkdtemp` 目录下的
     0600 文件，worker 退出时连同目录一起删除。
4. `websockify --web=/usr/share/novnc <COMPUTER_VNC_BIND>:<COMPUTER_VNC_PORT> 127.0.0.1:<RFB 端口>`
5. Playwright `chromium.launch({ headless: false, ... })`，额外参数
   `--start-maximized --window-size=1280,800 --window-position=0,0`，`DISPLAY` 指向 Xvfb。

任一子进程提前退出（Xvfb/fluxbox/x11vnc/websockify/Chromium）都会记录错误、关闭全部
子进程并以非零码退出，不会把半启动状态当作健康。桌面初始为空桌面；首次
`browser_open` 后 Chromium 窗口才出现（每个 Bot 一个受控页面）。

启动示例：

```bash
COMPUTER_ENABLE_DESKTOP=1 COMPUTER_VNC_PASSWORD=<密码> \
BROWSER_TOKEN=<令牌> BROWSER_ALLOWED_HOSTS=example.com,*.example.org \
node server.mjs
```

启动日志只打印显示号、VNC 端口/绑定地址、allowlist，不打印 VNC 密码或 MCP token。

观看桌面（noVNC，需要输入 VNC 密码）：

```text
http://<服务器>:6080/vnc.html?autoconnect=1&resize=scale
```

或通过 worker 的 `/viewer` 快捷入口（校验 token 后 302 到上面的地址）：

```text
http://<服务器>:8790/viewer?token=<令牌>
```

`GET /viewer` 接受 `Authorization: Bearer <令牌>` 或查询参数 `?token=<令牌>`；
无效 token 返回 401。跳转 URL 只含主机、VNC 端口与 noVNC 查询参数，**不带 token
或 VNC 密码**。目标主机默认取请求的 `Host` 头（去掉端口）；跨机/反向代理场景用
`COMPUTER_PUBLIC_HOST` 指定对用户可见的主机名。

桌面模式下 `GET /health`（Bearer）额外返回：

```json
{"status":"ok","version":"0.2.0","allowedHosts":["example.com"],"activeContexts":0,
 "desktop":true,"display":":99","vncPort":6080,"viewer":"/viewer"}
```

headless 模式返回 `"desktop":false`，此时 `/viewer` 为 404。

安全要求：

- 默认 `COMPUTER_VNC_BIND=127.0.0.1`，noVNC 只在本机可达。远程观看必须显式设置
  `COMPUTER_VNC_BIND=0.0.0.0`，并同时配置防火墙白名单、TLS 反向代理（noVNC 本身是
  HTTP）和强 VNC 密码。x11vnc 始终 `-localhost`，内部 RFB 端口不直接暴露。
- 用专用低权限用户运行；`BROWSER_NO_SANDBOX=1` 仅用于测试/受限容器。
- 无持久化 profile；桌面内浏览器仍受 allowlist 与 DNS 策略约束，点击/输入等写操作
  仍由面板逐次审批与审计。
- `/viewer?token=` 会把 token 放进浏览器地址栏/历史；请使用长随机 token，并对面板
  与 worker 的访问链路做访问控制。

已知限制：无剪贴板、无文件传输、无音频、无多显示器；桌面里渲染的页面文本仍是
不可信输入；DNS rebinding 风险与 headless 模式相同。

## 接入面板连接器

1. 在面板中新增一个 MCP 连接器：
   - 类型：Streamable HTTP（JSON 响应，不使用 SSE）
   - URL：`http://127.0.0.1:8790/mcp`
   - Token / Authorization：填 `BROWSER_TOKEN` 的值（面板以
     `Authorization: Bearer <token>` 发送）
2. 面板服务必须能访问该地址。默认只绑定 `127.0.0.1`，因此面板与 worker 应同机
   （或同网络命名空间）；若跨容器/跨机部署，改 `BROWSER_BIND` 并用防火墙限制来源。
3. 面板会按 Bot 发送 `X-Zao-Bot` 请求头；worker 以该值隔离浏览器上下文，
   缺失时使用 `default`。
4. 在面板侧为 Bot 授予权限。面板按工具的 `readOnlyHint` 自动分类：
   - 只读（直接执行）：`browser_open`、`browser_read`、`browser_wait`、`browser_close`；
   - 写工具（逐次审批）：`browser_click`、`browser_type`、`browser_scroll`、
     `browser_press`、`browser_select`、`browser_hover`。
   worker 不替代面板的 allowlist、授权、审批与审计。

健康检查（同样需要 Bearer）：

```bash
curl -s -H "Authorization: Bearer $BROWSER_TOKEN" http://127.0.0.1:8790/health
# {"status":"ok","version":"0.2.0","allowedHosts":["example.com","*.iana.org"],"activeContexts":0,"desktop":false}
```

## MCP 接口

- `POST /mcp`：`Content-Type: application/json`，JSON-RPC 2.0，响应为 JSON
  （不是 SSE）。请求中的 `Mcp-Session-Id` 会被忽略；`initialize` 响应会返回一个。
- `GET /health`：Bearer 校验；桌面模式附带 `desktop/display/vncPort/viewer`。
- `GET /viewer`：仅桌面模式；Bearer 或 `?token=` 校验后 302 到 noVNC。
- 无 token / 错误 token → `401`（`/mcp` 与 `/health` 都校验）。
- 请求体上限 1 MiB；超过返回 `413`。
- 工具调用 30 秒超时，页面导航 20 秒超时。
- `notifications/*` → `202` 空 body。

curl 示例：

```bash
# initialize
curl -s -X POST http://127.0.0.1:8790/mcp \
  -H "Authorization: Bearer $BROWSER_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"curl","version":"0"}}}'

# tools/list
curl -s -X POST http://127.0.0.1:8790/mcp \
  -H "Authorization: Bearer $BROWSER_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'

# browser_open（Bot 隔离用 X-Zao-Bot 头）
curl -s -X POST http://127.0.0.1:8790/mcp \
  -H "Authorization: Bearer $BROWSER_TOKEN" \
  -H "X-Zao-Bot: bot-1" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":"https://example.com"}}}'
```

成功结果：

```json
{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"{\"title\":\"Example Domain\",\"url\":\"https://example.com/\",\"text\":\"...\",\"truncated\":false}"}]}}
```

失败结果：

```json
{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"host is not in the allowlist"}],"isError":true}}
```

错误文案只包含受控的短消息，不包含堆栈、内部路径、cookie、storage 或请求头。

## 工具清单

| 工具 | 参数 | `annotations.readOnlyHint` |
| --- | --- | --- |
| `browser_open` | `{url: string}` | `true` |
| `browser_read` | `{max_chars?: integer}` | `true` |
| `browser_click` | `{selector: string}` | `false`（面板逐次审批） |
| `browser_type` | `{selector: string, text: string, submit?: boolean}` | `false`（面板逐次审批） |
| `browser_scroll` | `{direction: "up"\|"down", amount?: integer}` | `false`（面板逐次审批） |
| `browser_press` | `{key: string}`（固定 13 键） | `false`（面板逐次审批） |
| `browser_select` | `{selector: string, values: string[]}` | `false`（面板逐次审批） |
| `browser_wait` | `{selector?: string, text?: string, timeout_ms?: integer}` | `true` |
| `browser_hover` | `{selector: string}` | `false`（面板逐次审批） |
| `browser_close` | 无 | `true` |

审批语义：面板连接器按 `readOnlyHint` 自动分类，worker 不参与面板的审批逻辑。
只读工具（`open`/`read`/`wait`/`close`）直接执行；写工具（`click`/`type`/`scroll`/
`press`/`select`/`hover`）每次调用都会在对话里生成审批卡。`browser_open` 虽标注只读，
但仍受 allowlist 与 URL 策略约束。

### 新增工具的固定语义

所有新增工具只调用 Playwright 的固定 API，不接受脚本、表达式或任意 JS；参数对象严格
拒绝未声明字段（`additionalProperties: false`）。

- `browser_scroll`：把鼠标移到视口中心后发送固定 wheel 事件。`amount` 是轮齿数
  （1-20，默认 3），每齿 120 CSS px；不调用 `window.scrollTo` 或 `evaluate`。
- `browser_press`：只接受 `Enter`、`Tab`、`Escape`、`Backspace`、`Delete`、
  `ArrowUp`/`ArrowDown`/`ArrowLeft`/`ArrowRight`、`PageUp`/`PageDown`、`Home`、`End`
  （区分大小写）。按键发送给当前焦点元素；`Enter` 可能提交表单或触发导航。
- `browser_select`：用 `page.selectOption` 按 option 的 `value` 选择；`values` 1-20 项，
  每项最多 200 字符；多选 `<select multiple>` 传数组。
- `browser_wait`：等待 CSS selector 对应元素可见，或可见文本出现（Playwright 文本引擎，
  空白归一化、子串匹配）。至少提供一个条件；两个都给时必须在同一个 `timeout_ms` 内都满足。
  `timeout_ms` 100-10000，默认 3000。只等待、不修改页面，因此标注为只读。
- `browser_hover`：`page.hover` 固定调用；悬停可能触发页面交互，因此按写工具审批。
- CSS selector 最长 2000 字符；wait 文本最长 1000 字符；超出或类型错误在触达页面前拒绝。
- 错误文案只含固定短句（如 `hover failed`、`wait failed: condition not met within 300ms`），
  不包含页面 HTML、cookie、storage 或 secret。

摘要固定为 `{title, url, text, truncated}`：

- `text` 是 `body` 的可见文本（`innerText`），空白已归一化。
- `browser_open`/`click`/`type`/`scroll`/`press`/`select`/`wait`/`hover` 截断到
  12000 字符；`browser_read` 默认 20000，上限 30000。
- `truncated` 表示文本是否被截断。标题最多 500 字符。

## 会话与隔离

- 每个 `X-Zao-Bot` 一个独立 Chromium context + page；无持久化 profile、无扩展、
  无已保存密码、`acceptDownloads: false`。Chromium 启动参数包含
  `--disable-extensions` 与 `--disable-component-extensions-with-background-pages`。
- 同一 Bot 的调用串行（promise 队列），不同 Bot 可并行。
- 空闲 10 分钟自动关闭上下文；最多 8 个活动上下文，超出时新 `browser_open`
  会被拒绝并提示先 `browser_close`。
- `browser_close` 关闭并删除当前 Bot 的上下文（幂等）。
- Chromium 进程只启动一次；进程退出（SIGINT/SIGTERM/SIGHUP）时关闭全部上下文。
- 点击产生的弹窗（`target=_blank`）会被关闭，每个 Bot 只保留一个受控页面；
  `alert`/`confirm` 自动 dismiss。

## 安全边界

- 仅 `http`/`https`。`file:`、`data:`、`mailto:`、`tel:` 等一律拒绝。
  `BROWSER_ALLOWED_HOSTS` 为空时拒绝所有打开/导航。
- 每次 `browser_open` 以及 `click`/`type`/`scroll`/`press`/`select`/`wait`/`hover` 之后的
  最终 URL 都会重新校验：scheme、allowlist、主机名黑名单与 IP 字面量。若页面通过 SPA
  `pushState` 离开 allowlist，worker 会关闭该 Bot 的上下文并返回错误。
- 打开前对主机做 `dns.lookup`（`all: true`）；任一解析结果落在私有/回环/
  链路本地/元数据范围即拒绝（`BROWSER_ALLOW_PRIVATE_HOSTS` 中列出的精确主机除外），包括：
  `0.0.0.0/8`、`10/8`、`100.64/10`、`127/8`、`169.254/16`、`172.16/12`、
  `192.0.0.0/24`、`192.0.2.0/24`、`192.88.99.0/24`、`192.168/16`、
  `198.18/15`、`198.51.100/24`、`203.0.113/24`、`224/4` 及保留段；
  `::`、`::1`、IPv4-mapped/compatible、NAT64、`fc00::/7`（含 `fd00:ec2::254`）、
  `fe80::/10`、`ff00::/8`、`2001:db8::/32`、`2001::/32`。
  主机名 `localhost`、`metadata.google.internal` 以及 `.localhost`、`.local`、
  `.internal`、`.home.arpa` 后缀同样拒绝。
- 浏览器层用 `context.route('**/*')` 拦截**所有**请求（主文档与子资源）：
  只允许 allowlist 主机；`file:`、`data:`、私有 IP 字面量与其它主机一律 abort
  （`BROWSER_ALLOW_PRIVATE_HOSTS` 中列出的精确主机除外，且仍须在 allowlist 内）。
  因此允许页面上的外部 CDN 资源会被阻断。
- 不提供任意 JS 注入/evaluate、文件上传/下载、打印、截图、外部协议调用；
  `browser_type` 只做文本填充与可选的 Enter 提交；新增工具也只调用
  `mouse.wheel`、`keyboard.press`、`selectOption`、`locator.waitFor`/`getByText`、
  `hover` 等固定 Playwright API。
- 工具结果只含标题、URL 与可见文本；不返回 cookie、localStorage、请求头或 secret。

## 已知风险与限制

- **DNS rebinding**：v1 在打开前做一次 `dns.lookup`，不做 IP 固定（不把连接锁定到
  已校验的 IP）。隔离进程 + 严格 allowlist + 面板审批是主要缓解；allowlist 应只
  放可信域名。后续版本可考虑「解析结果与连接 IP 绑定」。
- 页面内容本身不可信：工具返回的是网页可见文本，可能包含针对模型的提示注入；
  面板侧仍需按不可信输入处理。
- 无截图、无下载、无宿主浏览器 cookie/密码；需要登录态的场景 v1 不支持。
- 外部 CDN 资源被阻断，部分页面可能样式/脚本不完整。
- 不做 IP 固定、不支持代理、SOCKS、非 http(s) 协议。
- 以 root 运行会削弱隔离；生产必须以专用低权限用户运行。
- `BROWSER_NO_SANDBOX=1` 会关闭 Chromium 沙箱；仅在无法启用沙箱的环境使用。

## 测试

`workers/browser` 自带不依赖面板的 Node 测试（`node:test`）：

```bash
cd workers/browser
npm ci
npm test
```

- 使用本地 HTTP fixture 页面与系统 Chromium（自动探测，或用 `BROWSER_CHROMIUM` 指定），
  覆盖 `tools/list` 的 10 个工具与严格 schema、`open`/`read`/`scroll`/`press`/`select`/
  `wait`/`hover`、非法 key/selector/values/timeout，以及非 allowlist 主机与私网地址拒绝。
- 无系统 Chromium 时浏览器用例自动跳过；schema、参数校验、dispatch 与 URL 策略用例仍会执行。
- 测试用 `BROWSER_ALLOW_PRIVATE_HOSTS=127.0.0.1` 访问本地 fixture，并另起一个**无豁免**
  的 worker 进程验证回环地址默认仍被拒绝。
- 不运行前端 build，也不触碰面板代码或面板 E2E。

## systemd 示例（专用用户）

```ini
[Unit]
Description=Zao Browser MCP Worker
After=network.target

[Service]
Type=simple
User=zao-browser
Group=zao-browser
WorkingDirectory=/opt/zao-browser-worker
Environment=BROWSER_TOKEN=replace-with-long-random-token
Environment=BROWSER_ALLOWED_HOSTS=example.com,*.iana.org
Environment=BROWSER_BIND=127.0.0.1
Environment=BROWSER_PORT=8790
Environment=BROWSER_CHROMIUM=/usr/bin/chromium
Environment=BROWSER_NO_SANDBOX=1
# 桌面模式（可选）：
# Environment=COMPUTER_ENABLE_DESKTOP=1
# Environment=COMPUTER_VNC_PASSWORD=replace-with-vnc-password
# Environment=COMPUTER_VNC_PORT=6080
# Environment=COMPUTER_VNC_BIND=127.0.0.1
# Environment=COMPUTER_PUBLIC_HOST=zaobot.example.com
ExecStart=/usr/bin/node /opt/zao-browser-worker/server.mjs
Restart=on-failure
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ProtectKernelTunables=true
ProtectKernelModules=true
ProtectControlGroups=true
RestrictSUIDSGID=true
LockPersonality=true
MemoryMax=1G
TasksMax=512

[Install]
WantedBy=multi-user.target
```

部署步骤：

```bash
useradd --system --home-dir /opt/zao-browser-worker --shell /usr/sbin/nologin zao-browser
install -d -o zao-browser -g zao-browser /opt/zao-browser-worker
# 复制本目录文件后
cd /opt/zao-browser-worker && sudo -u zao-browser npm ci --omit=dev
# 写入 /etc/systemd/system/zao-browser-worker.service 后
systemctl daemon-reload
systemctl enable --now zao-browser-worker
```

## rootless Podman 运行时（ADR-069 P2）

面板也可以把同一份 worker 放进 rootless Podman 容器运行（`computers.runtime=podman`）。
容器由面板以 root 通过 `systemd-run --uid=zao-box --gid=zao-box` 启动；宿主不挂载任何
目录或容器 socket，只把 MCP 与 VNC 端口发布到 `127.0.0.1`。镜像内仍是这套
`server.mjs`，只是 `BROWSER_BIND`/`COMPUTER_VNC_BIND` 为 `0.0.0.0`（仅容器网络），
x11vnc 继续 `-localhost`。

前置条件（Debian/Ubuntu）：

```bash
apt-get install -y podman uidmap slirp4netns
useradd --system --create-home --shell /usr/sbin/nologin zao-box
# 选一个未被占用的 subuid/subgid 范围（示例 200000-265535）
usermod --add-subuids 200000-265535 --add-subgids 200000-265535 zao-box
```

构建镜像并记录摘要（固定 tag，不自动更新）：

```bash
sudo workers/browser/build-image.sh
# 输出并写入 workers/browser/image.lock：
# ZAOBOT_PODMAN_IMAGE=localhost/zao-browser-worker:0.2.0
# ZAOBOT_PODMAN_IMAGE_DIGEST=<podman image inspect .Id 的值>
```

面板进程环境变量：

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `ZAOBOT_PODMAN_IMAGE` | `localhost/zao-browser-worker:0.2.0` | 固定镜像 tag |
| `ZAOBOT_PODMAN_IMAGE_DIGEST` | 空 | 可选；设置后启动前校验镜像 ID，不匹配拒绝启动 |
| `ZAOBOT_PODMAN_USER` | `zao-box` | rootless 专用用户 |
| `ZAOBOT_PODMAN_HOME` | `/home/zao-box` | 该用户的 home（Podman storage） |
| `ZAOBOT_PODMAN_RUNTIME_DIR` | `/run/zao-box` | `XDG_RUNTIME_DIR` |
| `ZAOBOT_PODMAN_ENV_ROOT` | `/run/zao/computers` | 0600 env 文件与每电脑运行目录 |
| `ZAOBOT_PODMAN_BIN` / `ZAOBOT_PODMAN_RUNUSER` | `podman` / `runuser` | 可执行文件名 |

启动前预检（缺失返回 `computer_runtime_unavailable` 与可操作提示）：`podman --version`、
`zao-box` 用户、`/etc/subuid` 与 `/etc/subgid`、`newuidmap`/`newgidmap`、`slirp4netns`、
镜像存在性与可选摘要、运行目录可写。

容器参数固定（无 shell 拼接）：`--rm --name zao-computer-{id} --pull=never
--network=slirp4netns`，只发布 `127.0.0.1:{mcp}:{mcp}` 与 `127.0.0.1:{vnc}:{vnc}`；
`--read-only`、`/tmp` `/run` `/home/zao` tmpfs、`--user=1001:1001`、`--cap-drop=ALL`、
`--security-opt=no-new-privileges`、`--memory`、`--cpus`、`--pids-limit`；systemd 单元另有
`MemoryMax`/`CPUQuota`/`TasksMax`/`NoNewPrivileges`/`ProtectSystem=strict`/
`ProtectHome=read-only`/`Delegate=yes`/`DelegateSubgroup=init`（需要 systemd >= 254）。
容器 cgroup 通过 `podman --cgroup-parent=/system.slice/zao-computer-{id}.service`
留在单元 cgroup 内，因此单元限额与容器内限额同时生效；`init` 子组承载 podman 客户端，
避免 cgroup v2 的 no-internal-process 限制。secrets 只经 systemd `EnvironmentFile`（0600）
→ `podman --env NAME` 继承，不出现在 argv 或日志。停止时同时 `systemctl stop`、
`podman rm -f` 并清理 env 与运行目录。

镜像升级/回滚是显式操作：重新构建（或切换 tag）、更新 digest、停止后重启电脑。
升级 Podman/镜像后建议先跑一次 `npm test`（镜像内不需要）与面板
`cargo test -p zaobot-server --filter computer`。

## 排障

- `401 unauthorized`：`Authorization: Bearer` 与 `BROWSER_TOKEN` 不一致。
- `host is not in the allowlist`：目标主机未加入 `BROWSER_ALLOWED_HOSTS`；
  根域与子域要分别写。
- `page left the allowlist; browser context closed`：点击/提交后的最终 URL 不在
  allowlist（例如 example.com 的 “Learn more” 现在指向
  `https://iana.org/help/example-domains` 这个根域，而 `*.iana.org` 不匹配根域；
  需要时把 `iana.org` 作为精确条目加入）。
- `host resolves to a blocked address`：域名解析到私有/回环/链路本地/元数据地址；
  确需访问可信内网时，把精确主机同时加入 `BROWSER_ALLOWED_HOSTS` 与
  `BROWSER_ALLOW_PRIVATE_HOSTS`。
- `key is not allowed; use one of: ...`：`browser_press` 只接受固定键列表，且区分大小写。
- `wait failed: condition not met within <ms>ms`：在 `timeout_ms` 内 selector 未可见或文本
  未出现；检查文本是否被隐藏元素包裹，或适当增大 `timeout_ms`（上限 10000）。
- `navigation blocked by the allowlist`：重定向或子资源命中非 allowlist 主机。
- `too many active browser contexts`：先对空闲 Bot 调用 `browser_close`。
- 启动即退出：检查 `BROWSER_TOKEN`、`BROWSER_PORT` 与 allowlist 条目格式；
  错误信息会指出具体变量。
- Chromium 启动失败：检查 `BROWSER_CHROMIUM` 路径、系统依赖与
  `BROWSER_NO_SANDBOX=1`（容器内）。
- 桌面模式启动失败且日志含 `desktop process Xvfb exited unexpectedly`：显示号被占用，
  换 `COMPUTER_DISPLAY`（如 `:101`）。
- `desktop process x11vnc exited unexpectedly`：本机 RFB 端口已被其它 VNC 服务占用，
  调整 `COMPUTER_VNC_RFB_PORT`（默认 5900）。
- `desktop process websockify exited unexpectedly`：`COMPUTER_VNC_PORT` 被占用，或
  `/usr/share/novnc` 不存在（未安装 `novnc` 包）。
- `/viewer` 返回 404：未启用 `COMPUTER_ENABLE_DESKTOP=1`。
- noVNC 提示密码错误：x11vnc 的 VNC 密码最多使用前 8 个字符；请使用不超过 8 位的
  密码。`COMPUTER_VNC_PASSWORD` 缺失时进程拒绝在桌面模式下启动。
