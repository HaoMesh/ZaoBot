import path from 'node:path'
import { defineConfig, type Plugin } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

/* @novnc/novnc 1.6.0 的 npm 产物把 WebCodecs 检测写成了 CommonJS 顶层 await：
 * `exports.supportsWebCodecsH264Decode = ... = await ...`。Rollup 的 CommonJS
 * 解析不允许这种写法，生产构建会直接失败。这里在 commonjs 插件之前把检测改为
 * 异步回填：先用 false（不提供 H.264 编码，其它编码不受影响），Promise 完成
 * 后更新同一个导出属性。运行期只是少一种可选编码，不影响 VNC 连接。 */
function novncTopLevelAwaitFix(): Plugin {
  return {
    name: 'novnc-tla-fix',
    enforce: 'pre',
    transform(code, id) {
      if (!id.replace(/\\/g, '/').endsWith('@novnc/novnc/lib/util/browser.js')) return null
      const needle =
        'exports.supportsWebCodecsH264Decode = supportsWebCodecsH264Decode = await _checkWebCodecsH264DecodeSupport();'
      if (!code.includes(needle)) return null
      return code.replace(
        needle,
        'exports.supportsWebCodecsH264Decode = supportsWebCodecsH264Decode = false;\n' +
          '_checkWebCodecsH264DecodeSupport().then(function (supported) { exports.supportsWebCodecsH264Decode = supportsWebCodecsH264Decode = supported; });',
      )
    },
  }
}

// 产物直接落到 Rust 的 rust-embed 目录；`base` 与 assets.rs 的 `/next/` 分支一一对应。
export default defineConfig({
  base: '/next/',
  plugins: [novncTopLevelAwaitFix(), react(), tailwindcss()],
  resolve: {
    alias: { '@': path.resolve(__dirname, './src') },
  },
  build: {
    outDir: '../crates/server/web/next',
    emptyOutDir: true,
    sourcemap: false,
    assetsDir: 'assets',
    rollupOptions: {
      output: {
        entryFileNames: 'assets/[name]-[hash].js',
        chunkFileNames: 'assets/[name]-[hash].js',
        assetFileNames: 'assets/[name]-[hash][extname]',
        // F-07b：Recharts 及其图表依赖单独成 chunk，避免主 chunk 超过 1.05 MB。
        // 只影响打包分组，不改运行行为；shiki 走动态 import，天然独立成 chunk。
        // F-07c：React 运行时与 clsx 单独成 vendor。clsx 同时被 recharts 和
        // 全站 `cn()` 使用；若 Rollup 把它并进 charts，入口与每个页面 chunk 都会
        // 静态 import charts，index.html 就会出现 charts 的 modulepreload。
        manualChunks(id) {
          if (/node_modules[\\/](react-dom|react|scheduler|clsx)[\\/]/.test(id)) {
            return 'vendor'
          }
          if (/node_modules[\\/](recharts|d3-[^\\/]+|victory-vendor|decimal\.js-light|es-toolkit|@reduxjs[\\/]toolkit|immer)[\\/]/.test(id)) {
            return 'charts'
          }
        },
      },
    },
  },
  // 开发用 `npm run dev`：浏览器开 http://127.0.0.1:5174/next/，
  // 同源代理到本机面板（cookie 是 host-only，127.0.0.1 与面板一致）。
  server: {
    port: 5174,
    proxy: {
      '/api': { target: process.env.ZAOBOT_DEV_API || 'http://127.0.0.1:20000', changeOrigin: false },
    },
  },
})