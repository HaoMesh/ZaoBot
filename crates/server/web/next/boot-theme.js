/* v1 的 js/boot-theme.js 等价物：首帧前写入 html.dark，避免白闪。
 * 必须是非模块的经典脚本（同步阻塞解析），且不能内联（CSP Strict）。
 * 持久化键沿用 v1 的 `zaobot.theme`，取值 light / dark / system。 */
(function () {
  try {
    var stored = null;
    try {
      stored = window.localStorage.getItem('zaobot.theme');
    } catch (e) {
      stored = null;
    }
    var mode = stored === 'light' || stored === 'dark' || stored === 'system' ? stored : 'system';
    var dark = mode === 'dark';
    if (mode === 'system') {
      try {
        dark = !!window.matchMedia('(prefers-color-scheme: dark)').matches;
      } catch (e) {
        dark = false;
      }
    }
    document.documentElement.classList.toggle('dark', dark);
  } catch (e) {
    /* 隐私模式下 localStorage 会抛；首屏主题失败不应该拖垮页面 */
  }
})();