#!/usr/bin/env node
/* 可重复构建校验：连续两次 `npm run build`，比较产物目录的逐文件 sha256。
 * 用法：
 *   node web-next/scripts/check-deterministic.mjs            # 构建两次并比较
 *   node web-next/scripts/check-deterministic.mjs --no-build # 只打印当前产物哈希
 * 退出码 0 = 两次产物字节一致（除无时间戳字段；本项目产物没有时间戳）。
 */
import fs from 'node:fs'
import path from 'node:path'
import crypto from 'node:crypto'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const WEB_NEXT = path.dirname(HERE)
const ROOT = path.dirname(WEB_NEXT)
const OUT = path.join(ROOT, 'crates', 'server', 'web', 'next')

function walk(dir, base = dir, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) walk(full, base, out)
    else if (entry.isFile()) out.push(path.relative(base, full).split(path.sep).join('/'))
  }
  return out.sort()
}

function snapshot() {
  const files = walk(OUT).map((rel) => {
    const data = fs.readFileSync(path.join(OUT, rel))
    return {
      rel,
      size: data.length,
      sha256: crypto.createHash('sha256').update(data).digest('hex'),
    }
  })
  const manifest = crypto
    .createHash('sha256')
    .update(files.map((file) => `${file.rel}:${file.sha256}\n`).join(''))
    .digest('hex')
  return { files, manifest }
}

function build(label) {
  console.log(`\n=== build ${label} ===`)
  const result = spawnSync('npm run build', {
    cwd: WEB_NEXT,
    stdio: 'inherit',
    shell: true,
    env: { ...process.env, npm_config_ignore_scripts: 'true' },
  })
  if (result.status !== 0) {
    console.error(`build ${label} 失败，退出码 ${result.status}`)
    process.exit(result.status || 1)
  }
}

function print(name, snap) {
  console.log(`\n${name} manifest sha256: ${snap.manifest}`)
  for (const file of snap.files) {
    console.log(`  ${file.sha256}  ${String(file.size).padStart(8)}  ${file.rel}`)
  }
}

if (process.argv.includes('--no-build')) {
  print('current', snapshot())
  process.exit(0)
}

build('1/2')
const first = snapshot()
print('build-1', first)

build('2/2')
const second = snapshot()
print('build-2', second)

let failed = false
if (first.manifest !== second.manifest) failed = true
const byRel = new Map(second.files.map((file) => [file.rel, file]))
for (const file of first.files) {
  const other = byRel.get(file.rel)
  if (!other) {
    console.error(`\nMISSING in build-2: ${file.rel}`)
    failed = true
  } else if (other.sha256 !== file.sha256) {
    console.error(`\nDIFF ${file.rel}\n  build-1 ${file.sha256}\n  build-2 ${other.sha256}`)
    failed = true
  }
}
for (const file of second.files) {
  if (!first.files.some((item) => item.rel === file.rel)) {
    console.error(`\nEXTRA in build-2: ${file.rel}`)
    failed = true
  }
}

if (failed) {
  console.error('\nDETERMINISTIC CHECK FAILED')
  process.exit(1)
}
console.log(`\nDETERMINISTIC OK  files=${first.files.length}  manifest=${first.manifest}`)