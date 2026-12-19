#!/usr/bin/env node
/* 重新生成 Rust/WASM 编辑器产物。
 *
 * 普通 `npm run build` 不需要 wasm-pack：产物已经提交在
 * `src/lib/editor-wasm/`，Vite 直接打包。只有改 Rust 代码后才运行本脚本。
 *
 * 依赖：
 *   rustup target add wasm32-unknown-unknown
 *   cargo install wasm-pack
 *
 * 在 FRF 构建机上同样执行（cargo 不在非登录 shell 的 PATH 时用
 * `~/.cargo/bin/cargo install wasm-pack`，并把 `~/.cargo/bin` 加进 PATH）。
 */
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
const crateDir = path.resolve(here, '../../crates/editor-wasm')
const outDir = '../../web-next/src/lib/editor-wasm'
const absoluteOutDir = path.resolve(here, '../src/lib/editor-wasm')
const wasmPack = process.env.WASM_PACK || 'wasm-pack'

const command = [wasmPack, 'build', '--target', 'web', '--out-dir', outDir, '--release']
console.log(`$ cd ${crateDir}\n$ ${command.join(' ')}`)

const result = spawnSync(command[0], command.slice(1), {
  cwd: crateDir,
  stdio: 'inherit',
  // Windows 上 wasm-pack 是 .exe，Node 也允许直接启动；shell 只用于处理 PATHEXT 差异。
  shell: process.platform === 'win32',
})

if (result.error) {
  console.error(`\n无法启动 ${wasmPack}：${result.error.message}`)
  console.error('先安装工具链：rustup target add wasm32-unknown-unknown && cargo install wasm-pack')
  process.exit(1)
}

if (result.status === 0) {
  // wasm-pack 默认在 out-dir 写一个内容为 `*` 的 .gitignore；本产物要入库，
  // 不能让它把整个目录藏起来。
  fs.rmSync(path.join(absoluteOutDir, '.gitignore'), { force: true })
}

process.exit(result.status ?? 1)
