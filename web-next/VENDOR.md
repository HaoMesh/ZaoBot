# Vendored assets — web-next

本文件记录 `web-next/` 里随产物走的第三方资产（不是 npm 依赖）。所有资产都由构建
写进 `crates/server/web/next/`，运行期不从外部域名加载。

## B612 / B612 Mono

| 项 | 值 |
|---|---|
| 文件 | `src/assets/fonts/b612-400.woff2`、`b612-700.woff2`、`b612-mono-400.woff2`、`b612-mono-700.woff2` |
| 来源 | `web-next/src/assets/fonts/`（v2 自托管副本；旧 `crates/server/web/assets/` 已在 ADR-023 D4 删除） |
| 字体版本 | 空客驾驶舱显示字体，OFL-1.1 |
| 许可证 | `src/assets/fonts/OFL.txt` |
| sha256 | 见下表（`sha256sum` 于 2026-11-21 记录） |

| 文件 | 字节 | sha256 |
|---|---:|---|
| b612-400.woff2 | 21160 | a96e47feaec40f5b53b6c8e941e87ba7732d7935d47f2a554223585f36c6785d |
| b612-700.woff2 | 13244 | 95f39db174588831100e7e32a0329d4f91952a6c28f2fd91f207951e3a8c6788 |
| b612-mono-400.woff2 | 19048 | 36316fb226f98c51db117b8ba357316013a610a1d0f7607d2af73ea3f9194848 |
| b612-mono-700.woff2 | 18984 | 4994d0b2f403b6805d8b918c01b0d5122808373373795f8149ccc231ebd197f3 |

字体在 `globals.css` 里用相对 URL 引用，Vite 会给文件名加内容哈希并输出到
`/next/assets/`，因此享受一年 immutable 缓存。

## CJK 正文

F-01 **没有**引入自托管 CJK 字体。正文 CJK 走 `--font-ui` 的系统字体栈
（PingFang SC / Microsoft YaHei / Noto Sans CJK SC）。原因与待裁决项：

- 一套覆盖常用汉字的 woff2 通常 1–3 MB，会直接突破本任务「二进制增长不超过 1 MB」
  的预算；而 Latin-only 的 B612 只有约 72 KB。
- ADR-023 §5 建议另加一款 OFL CJK 字体。是否加、加哪一款（如 Noto Sans SC 子集 /
  文泉驿等）留给规划者裁决；引入时须在此补来源、版本、sha256 与许可证。

## qrcode-generator（两步验证二维码，F-06c 引入）

| 项 | 值 |
|---|---|
| 文件 | `src/lib/qrcode-generator.js`（51,907 字节）+ `src/lib/qrcode-generator.d.ts` |
| 版本 | 2.0.4 |
| 来源 | npm `qrcode-generator@2.0.4`，上游 <https://github.com/kazuhikoarase/qrcode-generator>（作者 Kazuhiko Arase） |
| 许可证 | MIT（文件头保留原版权与许可声明） |
| sha256 | `ea91d7118a5395289170da848b7c6758b996163bfbccf312591ab65a4911b7c0` |
| tarball 完整性 | `sha512-mZSiP6RnbHl4xL2Ap5HfkjLnmxfKcPWpWe/c+5XxCuetEenqmNFf1FH/ftXPCtFG5/TDobjsjz6sSNL0Sr8Z9g==` |

改动说明：

- 去掉 UMD/CommonJS 包装，改为 ESM（`export default qrcode`）并额外导出
  `stringToBytes`，供 `#/security?tab=access` 的 TOTP 二维码在 Vite 里静态导入；
- 只使用 `qrcode(0, 'M')` + `addData` + `make` + `isDark` 生成模块矩阵，React 自己画 SVG；
  未调用库的 `createSvgTag` / `createDataURL`（后者会生成 `data:` URL）；
- 算法与常量表未改。MIT 许可与文件头声明原样保留。

## 构建工具生成的源码

`src/components/ui/**` 由 `npx shadcn@latest add` 生成，属于本仓库源码（可读可改）。
`src/styles/shadcn-variants.css` 复制自 `shadcn@4.23.0` 的 `dist/tailwind.css`
（MIT），目的是移除对 `shadcn` 这个 CLI 包的运行时依赖；内容只有 Tailwind v4 的
`@custom-variant` 与 `no-scrollbar` 等工具类。

## 测试依赖（F-01b）

仅 devDependencies，不进发布产物；`npm ci --ignore-scripts` 安装，五个包均无 install/postinstall。

| 包 | 版本 | 用途 |
|---|---|---|
| `vitest` | 5.1.1 | 测试运行器（Vite 原生） |
| `@testing-library/react` | 16.3.3 | React 组件/hook 渲染 |
| `@testing-library/jest-dom` | 8.0.0 | DOM 断言 |
| `jsdom` | 31.0.1 | 测试 DOM 环境 |
| `@testing-library/user-event` | 14.6.13 | 真实用户交互 |

lock 中仍只有传递依赖 `esbuild`（Vite/Vitest 使用）与 macOS 可选的 `fsevents` 标记
`hasInstallScript`；它们从未执行（`--ignore-scripts`）。Vitest 配置在 `vitest.config.ts`。
