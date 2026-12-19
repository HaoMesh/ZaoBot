# C18-01：opt-level z 的性能回归基准

> 状态：**待派发**。Cycle 18，2026-12-05。
> 范围：**只跑基准，不改代码**。**不部署生产**。

## 0. 为什么

C8 把 `[profile.release] opt-level` 从 `"s"` 改成 `"z"`，stripped 二进制从 18.04MB 降到
16.90MB，但**没有量化热路径代价**。Argon2id 登录、TLS、JSON 与静态资产解压都可能受影响。
在打包 1.10.16 前用数据决定：保留 `z`、对特定 crate 做 per-package 覆盖，还是回退 `s`。

对比对象：
- **旧**：`dist/release/1.10.15/zaobot_1.10.15_linux_amd64.tar.gz` 内的二进制（opt-level=s，无资产压缩）；
- **新**：当前源码构建的 `/app/github/ZaoBot/target/release/zaobot`（opt-level=z + `rust-embed` compression）。

两者版本号都是 1.10.15；只比较构建配置。

## 1. 环境（FRF，全部在 /tmp）

1. 把旧包解出的 `zaobot` 与当前 `target/release/zaobot` 分别复制到
   `/tmp/zaobot-bench-old/zaobot`、`/tmp/zaobot-bench-new/zaobot`；chmod 0755。
2. 数据目录 `/tmp/zaobot-bench-old-data`、`/tmp/zaobot-bench-new-data`（清空重建）。
3. 用各自二进制初始化同一管理员口令：
   `zaobot --data-dir <dir> passwd --user admin --password '<固定测试口令>'`
4. 分别启动（不要 systemd/TLS）：
   `./zaobot --data-dir <dir> --port 20073 --bind 127.0.0.1 serve`（旧）
   `./zaobot --data-dir <dir> --port 20074 --bind 127.0.0.1 serve`（新）
   等待 `/api/health` 返回 `"ok":true`；记录从 exec 到健康的**冷启动毫秒**（轮询 20ms，3 次取中位数）。
5. 结束后停止两个进程、删除 /tmp 数据与二进制；不改宿主配置。

## 2. 基准（Python 3 标准库 urllib + CookieJar，串行）

每个实例、每个指标跑足够次数，记录 **median / p95 / max**：

| 指标 | 方法 | 次数 |
|---|---|---|
| 登录（Argon2id） | `POST /api/auth/login` 正确口令，每次新 cookie jar | 10 |
| 概览 API | 登录后 `GET /api/overview` | 20 |
| 静态资产 | `GET /next/assets/<index-*.js>`（从 `/` HTML 里取真实文件名） | 20 |
| 健康检查 | `GET /api/health` | 20 |

- 资产请求要读完整 body；登录失败（429/401）立即报告，不要用错误口令反复触发锁定。
- 同时记录登录响应体是否为成功、asset 的 Content-Length 与本地源文件一致。
- 先跑旧、再跑新；每台实例开始前确认端口空闲。
- 若某指标受缓存/限流影响（如登录 15 分钟锁定），用同一正确口令即可；不要并发。

## 3. 报告

1. 两二进制的 size、sha256、`zaobot --version`、构建配置（旧 s / 新 z）；
2. 冷启动毫秒；
3. 四项指标的 median/p95/max 表（旧 vs 新），以及 **新/旧 比值**；
4. 登录成功、asset 字节一致性的核对结果；
5. 任何异常（端口占用、429、body 不符）；
6. 不给出“该不该保留”的结论——把数据交给主模型决策。

## 4. 硬约束

- 只读/基准：不改代码/文档/脚本；不写宿主配置；不部署。
- 只用 `/tmp` 数据与 127.0.0.1；不碰生产与 FRF 其它项目。
- 不使用 `ab`/`wrk` 等外部压测工具（可用 Python 标准库）；不并发送压。
