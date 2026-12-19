/* F-16b 大目录长任务探针（阶段二真实浏览器用）。
 *
 * 用法（CDP Runtime.evaluate 或手贴 DevTools console）：
 *   1) 求值 LONG_TASK_PROBE_JS，注册 window.__panelLongTask；
 *   2) 进入 2000 行目录（many/ 夹具）等表尾「只显示前 2000 项」出现；
 *   3) start() → await filter('f-2099') → stop()，记录过滤一条的长任务；
 *      再 start() → await filter('') → stop()，记录清空搜索重排 2000 行的长任务。
 *
 * 阈值：任务书目标单次 < 500 ms。M15-06 基线（0.8.0 发布物）：
 *   交互轮 [141, 1356, 858] ms，最大 1356 ms；首屏等待 2506 ms。
 *
 * 纯前端、零依赖；不引 PerformanceObserver 之外的浏览器 API。 */

/** 装到页面里的探针源码。用 String.raw 保持正则/反斜杠原样。 */
export const LONG_TASK_PROBE_JS = String.raw`
(() => {
  const state = { samples: [], observer: null };
  const summarize = () => ({
    samples: state.samples.slice(),
    max: state.samples.reduce((a, b) => Math.max(a, b), 0),
    total: state.samples.reduce((a, b) => a + b, 0),
  });
  const api = {
    start() {
      state.samples = [];
      try { state.observer && state.observer.disconnect(); } catch (error) {}
      state.observer = new PerformanceObserver((list) => {
        for (const entry of list.getEntries()) state.samples.push(Math.round(entry.duration));
      });
      state.observer.observe({ type: 'longtask', buffered: false });
      return true;
    },
    stop() {
      try { state.observer && state.observer.disconnect(); } catch (error) {}
      state.observer = null;
      return summarize();
    },
    /** 改搜索框的值并等两帧，让 React 的 deferred 渲染提交完。 */
    async filter(value) {
      const input = document.querySelector('input[aria-label="搜索当前目录"]');
      if (!input) throw new Error('找不到搜索框');
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
      setter.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      return document.querySelectorAll('table tbody tr').length;
    },
  };
  window.__panelLongTask = api;
  return true;
})()
`

/** 长任务样本的汇总；阶段二报告里直接用这几个数。 */
export function longTaskSummary(samples: number[]): {
  count: number
  max: number
  total: number
  over500: number
} {
  return {
    count: samples.length,
    max: samples.reduce((a, b) => Math.max(a, b), 0),
    total: samples.reduce((a, b) => a + b, 0),
    over500: samples.filter((duration) => duration >= 500).length,
  }
}