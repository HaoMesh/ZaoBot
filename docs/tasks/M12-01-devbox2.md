# M12-01 devbox 2.0：让构建机能被多个任务同时用

## 这是地基里的地基

接下来两个月会有几十个编码任务，其中很多要并行（前端一条线、后端一到两条线）。
它们全部通过 `scripts/devbox.py` 在 FRF 上编译和测试。现在这个脚本有五个问题，
每一个都在 M7~M11 里实际造成过事故或假象：

| # | 问题 | 后果 |
|---|---|---|
| 1 | 「打包 → 上传 → 解压 → 编译 → 测试」是 4~5 次独立的 ssh 调用，之间没有锁 | 两个任务同时跑，A 的解压会盖掉 B 刚上传的文件，B 编译的是旧代码却以为是新的（M7 的测试互相覆盖事故） |
| 2 | 解压只覆盖、不删除 | 本地删掉的文件在远端永远还在。前端文件是 `rust-embed` 整个目录嵌进去的——**删掉的旧脚本会一直留在二进制里** |
| 3 | 只能全量 `cargo test` | 别的任务把某个 crate 写到一半，你的测试就编译不过，哪怕你改的东西与它无关 |
| 4 | 没有 clippy / fmt 命令 | 每份任务书里都贴一行手写的 `ssh frf '…cargo clippy…'`；仓库至今不是 fmt-clean |
| 5 | 编译失败只打印日志最后 25 行 | 第一个错误常常在前面，看到的是连锁错误 |

另外两件顺手的事：仓库不是 git 仓库，没有任何回退点；规划者验收前端需要一个能在浏览器里打开的实例。

## 可改文件

**只有 `scripts/devbox.py`**（可以整体重写）。

例外：`fmt` 子命令第一次运行会把全仓库的 `.rs` 文件格式化——那是机械结果，允许。
除此之外不许改任何 `.rs`、不许改 `Cargo.toml`。clippy 报出既存问题时**不要修，原样列进回复**。

不许动：`scripts/deploy.py`、`scripts/smoke-agent.py`、`scripts/check-web.mjs`、`crates/` 下除格式化之外的任何内容。

## 命令面

```
python scripts/devbox.py build   [-p CRATE]...
python scripts/devbox.py test    [-p CRATE]... [--filter 子串]
python scripts/devbox.py clippy  [-p CRATE]...
python scripts/devbox.py fmt                    # 远端 cargo fmt --all，把改动拉回本地
python scripts/devbox.py fmt-check
python scripts/devbox.py check                  # fmt-check → clippy → 全量 test，验收一把梭
python scripts/devbox.py web-test               # 本地 node 跑前端测试，不碰远端
python scripts/devbox.py sync                   # 只做镜像同步
python scripts/devbox.py preview start|stop|status [--port N]
python scripts/devbox.py snapshot [标签]
python scripts/devbox.py snapshots              # 列出已有快照
python scripts/devbox.py push | deploy | run | dev | shell | status     # 保留，行为不变
```

不带 `-p` 时行为与现在一致（`build` 编 release 的 `zaobot-cli`；`test` 先 build 再 `cargo test --workspace`）。
带 `-p` 时只碰指定的 crate：`cargo build --release -p X` / `cargo test -p X` / `cargo clippy -p X --all-targets`。
`-p` 可以重复。crate 名先对照根 `Cargo.toml` 的 members 校验，写错了本地就报，不要等远端 cargo 报。

`--filter` 透传为 `cargo test … -- <子串>`。

## 一、临界区：一次 ssh，一把锁

```
本地                                   远端（单次 ssh，整体在 flock 里）
1. 打包（内含 MANIFEST）        ─scp→  ~/.zaobot-devbox/in-<id>.tar.gz
2. 生成本次要跑的脚本           ─scp→  ~/.zaobot-devbox/run-<id>.sh
3. ssh frf "flock -w 1800 /app/github/ZaoBot/.devbox.lock bash ~/.zaobot-devbox/run-<id>.sh"
        ├─ 镜像同步（见二）
        ├─ 按动作执行：build / test / clippy / fmt
        ├─ 每个阶段输出一行哨兵：  ::phase <名字> <退出码> <秒>
        └─ 最后删掉 in-<id>.tar.gz 与 run-<id>.sh
4. 本地边读边打印，按哨兵行判断成败
```

要点：

- `<id>` 用 `时间戳-进程号-随机数`，两个任务同时上传不会撞名
- **同步、编译、测试必须在同一把锁里**。分开加锁等于没加：A 同步完、B 同步、A 再编译，A 编的还是 B 的树
- 拿不到锁时本地要说清楚在等谁。远端脚本进入临界区时把「动作、起始时间、发起的主机名」写进
  `/app/github/ZaoBot/.devbox.holder`，等待方每 5 秒打印一次
  `等待构建锁：<对方动作> 已运行 <N>s`。等待上限 30 分钟，超时退出码非 0
- 远端脚本用 `set -u`、`cd /app/github/ZaoBot || exit 97` 开头。**脚本里出现的每一个路径都必须在
  `/app/github/ZaoBot`、`~/.zaobot-devbox`、`/tmp` 之下**——同机 `/app/github` 里还有 6 个别人的项目
- 生成的 `.sh` 用 `newline='\n'` 写出。Windows 默认 CRLF，远端会报 `$'\r': command not found`
- 输出流式转发（`subprocess.Popen` 逐行读），不要等跑完再一次性打印——全量测试要一分多钟，
  调用方需要知道它没卡死
- 本地 `stdout` 开头就 `reconfigure(encoding='utf-8', errors='replace', line_buffering=True)`：
  Windows 控制台可能是 GBK，打印 `✓` 这类字符会抛 `UnicodeEncodeError`

## 二、镜像同步：删掉的文件要真的删掉

打包时生成 `.devbox-manifest`（每行一个相对路径，正斜杠），放进 tarball。

远端：解包，然后对 `crates/`、`scripts/`、`docs/` 三个目录，删掉**不在 manifest 里**的普通文件，
再删掉因此变空的目录。

- 只管这三个目录。`target/`、`dist/`、`.devbox.lock`、`.devbox.holder` 不在范围内，绝不碰
- 删除用「列出现有文件 → 与 manifest 求差集 → 逐个 `rm`」，**不要 `rm -rf crates` 再解包**。
  后者中途断线会留下一个空仓库
- tar 保留 mtime，所以没变的文件不会触发 cargo 重编译。验收里要测这一条：
  连续两次 `build`，第二次的编译阶段应在 3 秒内（只有链接检查）

打包规则在现有基础上改三处：

| 改动 | 原因 |
|---|---|
| `SKIP_DIRS` 加 `.claude`、`snapshots` | 本机工具目录，不该上传 |
| `.png` 的跳过只对仓库根目录生效 | 现在是全局跳过，`crates/server/web/` 下将来放图片会同步不过去 |
| `crates/server/web-tests/` 要同步 | 它是源码的一部分（前端测试），虽然不进二进制 |

## 三、`Cargo.lock` 拉回

现在本地的 `Cargo.lock` 是 11 月 18 日 14:52 的，而 `Cargo.toml` 之后加过依赖。
每次同步都拿旧 lock 盖掉远端，cargo 再重新解析——能跑，但发布时版本不可复现。

`build` / `test` 成功后比较远端与本地 `Cargo.lock` 的 sha256，不同就 scp 拉回，
打印一行 `Cargo.lock 已从构建机更新`。

## 四、失败时给有用的输出

**编译失败**：从日志里第一行以 `error` 开头的位置开始打印，最多 150 行；末尾给一行
`共 N 个错误，完整日志：ssh frf cat /tmp/zaobot-devbox-<id>.log`。

**测试失败**：打印 `failures:` 段（失败用例的输出与名字清单），最多 200 行；
再给一行 `失败 N 个：a::b::c, d::e::f`。

**成功**：每个 crate 一行 `test result`，最后一行 `全部通过，共 N 个测试`（与现在一致，
冒烟和任务书都在引用这个格式）。

任何失败退出码非 0。**不允许出现「打印了错误但退出码是 0」**。

## 五、`fmt` 与 `check`

`fmt`：镜像同步 → `cargo fmt --all` → 把内容变了的 `.rs` 拉回本地（tar 打包回传，按内容哈希比较，
只覆盖变了的）→ 打印改了哪些文件。整个过程在锁里。

`fmt-check`：`cargo fmt --all --check`，有差异时列出文件名（不要把整段 diff 打出来）并退出码非 0。

`clippy`：`cargo clippy --all-targets -- -D warnings`（带 `-p` 时加 `-p X`）。

`check`：依次 `fmt-check` → `clippy`（全量）→ `test`（全量），任一失败即停。成功时最后一行：

```
CHECK OK  fmt clippy test=455
```

这一行是给规划者验收用的，格式固定。

## 六、`web-test`

`node scripts/web-test.mjs`。那个文件由 M12-10（前端地基）创建，现在还不存在：
不存在时打印 `scripts/web-test.mjs 不存在（由 M12-10 创建）` 并以退出码 0 结束。
`check` **不**包含它——前端测试不依赖远端，前端任务自己跑。

## 七、`preview`：给浏览器看的实例

规划者验收前端要在真实浏览器里打开。在 FRF 上起一个独立实例：

```
preview start   同步 + build → 起实例 → 等健康检查 → 设管理员口令 → 打印地址与口令
preview stop    按 pid 文件停掉
preview status  在不在跑、端口、已运行多久
```

- 数据目录 `/tmp/zaobot-preview`，端口默认 `20090`，`--bind 0.0.0.0`（局域网里要能从 Windows 打开）
- 带 `--dev-web /app/github/ZaoBot/crates/server/web`：之后跑一次 `devbox.py sync`，浏览器自动刷新
- 用 `setsid nohup … &` 脱离 ssh 会话，pid 写 `/tmp/zaobot-preview/zaobot.pid`，日志 `/tmp/zaobot-preview/zaobot.log`
- 口令固定 `Preview-ZaoBot-12345`。设口令的做法照 `scripts/smoke-agent.py` 第 464~497 行：
  先起服务（首启会自动建 admin），等 `/api/health` 通了再调 `zaobot passwd --user admin --password …`
- `start` 之前先 `stop`，保证幂等
- 起不来时把 `zaobot.log` 最后 30 行打出来

这个实例以 `zaoss` 身份跑、读的是 FRF 真实的环境（宝塔的 nginx、真实的 docker）。
它只在局域网可达。**不要让它监听 20000（那是用户自己的开发实例）、也不要动 `~/.zaobot-dev`。**

## 八、`snapshot`：没有 git 时的回退点

`snapshot [标签]` 按同一套打包规则在本地生成
`dist/snapshots/zaobot-<YYYYmmdd-HHMMSS>[-标签].tar.gz`，只保留最新的 40 个，打印路径与大小。
`snapshots` 列出已有的。恢复是手工的（解包覆盖），在 `--help` 里写一句怎么做。

不碰远端，不需要锁。

## 九、其余

- `dev` 的 `web_stamp()` 现在只看 `web/` 顶层文件。改成递归——前端重构后源码在 `web/js/**` 里
- `push_web()` 现在是 `scp -r`，只增不删。改成与二相同的镜像语义（范围限 `crates/server/web/`）
- `status` 追加三行：当前锁持有者（没有就写「空闲」）、`/app` 所在分区剩余空间、预览实例状态
- 顶部文档字符串按新命令面重写

## 验收

按顺序跑，全部要过。**把每条命令的最后几行输出贴进回复。**

```bash
# 0. 基线：动手之前先确认现状，记下测试数
python scripts/devbox.py test

# 1. 新命令面
python scripts/devbox.py status
python scripts/devbox.py test -p zaobot-tools
python scripts/devbox.py test -p zaobot-core --filter migrate
python scripts/devbox.py test -p zaobot-nope                 # 本地就该报「没有这个 crate」，退出码非 0

# 2. 一次性全量格式化，然后全套检查
python scripts/devbox.py fmt
python scripts/devbox.py check                               # 最后一行必须是 CHECK OK …

# 3. 增量编译没被镜像同步破坏
python scripts/devbox.py build && python scripts/devbox.py build     # 第二次编译阶段 < 3s

# 4. 镜像：删除能传过去
echo "// probe" > crates/tools/src/__probe.rs
python scripts/devbox.py sync && ssh frf 'ls /app/github/ZaoBot/crates/tools/src/__probe.rs'      # 存在
rm crates/tools/src/__probe.rs
python scripts/devbox.py sync && ssh frf 'ls /app/github/ZaoBot/crates/tools/src/__probe.rs'      # 不存在

# 5. 锁：两个同时跑，后到的要打印「等待构建锁」，两个都成功
python scripts/devbox.py test -p zaobot-tools & python scripts/devbox.py test -p zaobot-llm & wait

# 6. 失败路径：故意在 crates/tools/src/lib.rs 末尾加一行 `fn broken( {`，
#    跑 test -p zaobot-tools，确认：打印了第一个 error、退出码非 0。然后把那一行删掉、再跑一次确认恢复。

# 7. 预览与快照
python scripts/devbox.py preview start
curl -s http://192.168.5.105:20090/api/health                # {"ok":true,…}
python scripts/devbox.py preview stop
python scripts/devbox.py snapshot m12-01 && python scripts/devbox.py snapshots

# 8. 没把别的东西弄坏
node scripts/check-web.mjs                                   # 308 条仍然全过
python scripts/smoke-agent.py                                # 16 段 208 用例仍然全过（约 5 分钟）
ssh frf 'ls /app/github'                                     # 目录清单与动手前逐项相同
```

第 6 步结束后务必确认 `crates/tools/src/lib.rs` 恢复原状（`check` 再跑一次是绿的）。

## 硬约束

1. **不在 Windows 上跑 cargo，不装 WSL / Docker。** 编译只发生在 FRF
2. FRF 上 `/app/github` 下除 `ZaoBot` 外还有 6 个项目（cloudflare、ggmad、luci-app-3proxy-ui、
   magpie-luci、pi-web-agent、workbuddy）。**脚本生成的任何远端命令都不得触及它们**。
   写完后自己把生成的 `run-*.sh` 打印出来读一遍，逐行确认路径
3. 不要在 FRF 上装系统包。`rustfmt` / `clippy` 组件缺失时用 `rustup component add`（那是用户目录内的事），
   并在回复里说明装了什么
4. 不要在 FRF 上真跑 `systemctl reload nginx` 或任何改系统服务状态的命令（那台 nginx 服务着 6 个项目）
5. 只用 Python 标准库。不要 `pip install` 任何东西
6. 本机若同时有别的任务在改 `crates/server/web/` 下的新文件（前端地基 M12-10 与本任务并行），那是正常的，
   不要动它们、不要因为它们的存在报错

## 回复里说明

- 基线测试数、`check` 的最后一行、冒烟的结果行
- `fmt` 改了多少个文件；clippy 有没有既存问题（有就列出来，不要修）
- 锁等待那一条的实际输出
- 连续两次 `build` 的第二次耗时
- 生成的远端脚本贴一份完整的（`test -p zaobot-tools` 那次的即可）
- FRF 上 `rustfmt`、`clippy`、`flock`、`node` 各自的版本；有没有装任何东西
- 你觉得这份设计里哪一条是多余的、哪一条还缺（**给判断，不要只说「都合理」**）
