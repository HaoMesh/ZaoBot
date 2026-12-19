// Tests for the Zao browser MCP worker.
//
// These tests never import the zaobot. They use Node's built-in test runner, a
// local HTTP fixture and the system Chromium through playwright-core. Run from
// this directory with:
//
//   npm test
//
// Browser-backed cases are skipped when no system Chromium is found; schema,
// dispatch, argument-validation and URL-policy cases still run.

import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { existsSync } from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { after, before, test } from 'node:test';

const WORKER_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SERVER_PATH = path.join(WORKER_DIR, 'server.mjs');
const WORKER_TOKEN = 'zao-browser-worker-test-token-0123456789';
const ALLOWED_PRESS_KEYS = [
  'Enter',
  'Tab',
  'Escape',
  'Backspace',
  'Delete',
  'ArrowUp',
  'ArrowDown',
  'ArrowLeft',
  'ArrowRight',
  'PageUp',
  'PageDown',
  'Home',
  'End',
];

function findChromium() {
  const candidates = [];
  if (process.env.BROWSER_CHROMIUM) candidates.push(process.env.BROWSER_CHROMIUM);
  if (process.platform === 'win32') {
    candidates.push(
      'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
      'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe',
      'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
      'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe'
    );
  } else if (process.platform === 'darwin') {
    candidates.push('/Applications/Google Chrome.app/Contents/MacOS/Google Chrome');
  } else {
    candidates.push(
      '/usr/bin/chromium',
      '/usr/bin/chromium-browser',
      '/usr/bin/google-chrome',
      '/usr/bin/google-chrome-stable'
    );
  }
  return candidates.find((candidate) => candidate && existsSync(candidate)) || '';
}

const chromiumPath = findChromium();
const integrationSkip = chromiumPath
  ? false
  : 'system Chromium not found; install Chromium or set BROWSER_CHROMIUM';

// ---------------------------------------------------------------------------
// Local fixture pages
// ---------------------------------------------------------------------------

const MAIN_HTML = `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Zao Browser Test</title></head>
<body>
<h1>Zao Browser Worker Test Page</h1>
<p id="intro">hello from local test page</p>
<form id="form" onsubmit="event.preventDefault(); document.getElementById('form-status').textContent='form:submitted';">
  <input id="name" type="text" aria-label="name">
  <button id="btn" type="submit">Submit</button>
</form>
<label for="single">single</label>
<select id="single">
  <option value="a">Alpha</option>
  <option value="b">Bravo</option>
  <option value="c">Charlie</option>
</select>
<select id="multi" multiple>
  <option value="a">Alpha</option>
  <option value="b">Bravo</option>
  <option value="c">Charlie</option>
</select>
<div id="hover-target" style="width:240px;height:80px;background:#ddd">Hover target</div>
<div id="key-status">key:none</div>
<div id="select-status">select:none</div>
<div id="hover-status">hover:none</div>
<div id="form-status">form:none</div>
<div id="scroll-status">scroll-y:0</div>
<div style="height:4000px">tall spacer</div>
<script>
document.addEventListener('keydown', function (event) {
  document.getElementById('key-status').textContent = 'key:' + event.key;
});
document.getElementById('single').addEventListener('change', function (event) {
  document.getElementById('select-status').textContent = 'select:' + event.target.value;
});
document.getElementById('multi').addEventListener('change', function (event) {
  var values = Array.prototype.map.call(event.target.selectedOptions, function (option) {
    return option.value;
  });
  document.getElementById('select-status').textContent = 'select:' + values.join(',');
});
document.getElementById('hover-target').addEventListener('mouseenter', function () {
  document.getElementById('hover-status').textContent = 'hover:yes';
});
window.addEventListener('scroll', function () {
  document.getElementById('scroll-status').textContent = 'scroll-y:' + Math.round(window.scrollY);
});
</script>
</body>
</html>`;

const LATE_HTML = `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Zao Late Test</title></head>
<body>
<h1>Late content</h1>
<div id="late-visible" style="display:none">late marker text</div>
<script>
setTimeout(function () {
  document.getElementById('late-visible').style.display = 'block';
}, 1500);
</script>
</body>
</html>`;

let fixtureServer = null;
let fixturePort = 0;
let fixtureBase = '';

async function startFixtureServer() {
  fixtureServer = http.createServer((req, res) => {
    let pathname = '/';
    try {
      pathname = new URL(req.url || '/', 'http://127.0.0.1').pathname;
    } catch {
      pathname = '/';
    }
    if (pathname === '/' || pathname === '/index.html') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
      res.end(MAIN_HTML);
      return;
    }
    if (pathname === '/late') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
      res.end(LATE_HTML);
      return;
    }
    res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
    res.end('not found');
  });
  fixtureServer.listen(0, '127.0.0.1');
  await once(fixtureServer, 'listening');
  fixturePort = fixtureServer.address().port;
  fixtureBase = `http://127.0.0.1:${fixturePort}`;
}

// ---------------------------------------------------------------------------
// Worker process management
// ---------------------------------------------------------------------------

let worker = null;
let workerPort = 0;

function startWorker({ allowPrivate = true } = {}) {
  const env = {
    ...process.env,
    BROWSER_TOKEN: WORKER_TOKEN,
    BROWSER_BIND: '127.0.0.1',
    BROWSER_PORT: '0',
    BROWSER_ALLOWED_HOSTS: '127.0.0.1',
  };
  delete env.BROWSER_ALLOW_PRIVATE_HOSTS;
  if (allowPrivate) env.BROWSER_ALLOW_PRIVATE_HOSTS = '127.0.0.1';
  if (chromiumPath) env.BROWSER_CHROMIUM = chromiumPath;
  else delete env.BROWSER_CHROMIUM;
  if (process.getuid?.() === 0) env.BROWSER_NO_SANDBOX = '1';

  const child = spawn(process.execPath, [SERVER_PATH], {
    cwd: WORKER_DIR,
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  let stdout = '';
  let stderr = '';
  const portPromise = new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new Error(`worker did not start within 15s\nstdout:\n${stdout}\nstderr:\n${stderr}`));
    }, 15_000);
    timer.unref?.();
    child.stdout.on('data', (chunk) => {
      stdout += chunk.toString('utf8');
      const match = stdout.match(/listening on http:\/\/127\.0\.0\.1:(\d+)/);
      if (match) {
        clearTimeout(timer);
        resolve(Number(match[1]));
      }
    });
    child.stderr.on('data', (chunk) => {
      stderr += chunk.toString('utf8');
    });
    child.once('error', (error) => {
      clearTimeout(timer);
      reject(error);
    });
    child.once('exit', (code, signal) => {
      clearTimeout(timer);
      reject(
        new Error(
          `worker exited before listening (code=${code}, signal=${signal})\nstdout:\n${stdout}\nstderr:\n${stderr}`
        )
      );
    });
  });

  return { child, portPromise, output: () => ({ stdout, stderr }) };
}

async function stopWorker(handle) {
  const child = handle?.child;
  if (!child || child.exitCode !== null) return;
  if (process.platform === 'win32') {
    spawnSync('taskkill', ['/pid', String(child.pid), '/T', '/F'], { stdio: 'ignore' });
  } else {
    child.kill('SIGTERM');
  }
  await Promise.race([
    once(child, 'exit').catch(() => {}),
    new Promise((resolve) => setTimeout(resolve, 8_000)),
  ]);
}

// ---------------------------------------------------------------------------
// MCP client helpers
// ---------------------------------------------------------------------------

let nextRequestId = 1;

async function rpc(method, params, { bot = 'test-bot', token = WORKER_TOKEN, port = workerPort } = {}) {
  const headers = {
    'Content-Type': 'application/json',
    Authorization: `Bearer ${token}`,
  };
  if (bot) headers['X-Zao-Bot'] = bot;
  const response = await fetch(`http://127.0.0.1:${port}/mcp`, {
    method: 'POST',
    headers,
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: nextRequestId++,
      method,
      ...(params === undefined ? {} : { params }),
    }),
  });
  const body = await response.json();
  return { status: response.status, body };
}

async function callTool(name, args = {}, options = {}) {
  const { port, ...rpcOptions } = options;
  const { status, body } = await rpc(
    'tools/call',
    { name, arguments: args },
    port === undefined ? rpcOptions : { ...rpcOptions, port }
  );
  assert.equal(status, 200, `HTTP ${status}: ${JSON.stringify(body)}`);
  assert.ok(body.result && Array.isArray(body.result.content), `missing tool result: ${JSON.stringify(body)}`);
  const text = body.result.content[0]?.text ?? '';
  let data = null;
  try {
    data = JSON.parse(text);
  } catch {
    data = null;
  }
  return { isError: Boolean(body.result.isError), text, data };
}

function assertSafeError(result, fragment) {
  assert.equal(result.isError, true, `expected an error, got: ${result.text.slice(0, 300)}`);
  if (fragment) {
    assert.ok(result.text.includes(fragment), `expected "${fragment}" in error: ${result.text}`);
  }
  assert.doesNotMatch(
    result.text,
    /<!doctype|<html|<body|<div|playwright-core|node:internal|at async /i,
    `error leaked page HTML or an internal stack: ${result.text}`
  );
}

function assertOk(result) {
  assert.equal(result.isError, false, `unexpected tool error: ${result.text}`);
  assert.ok(result.data, `tool result is not JSON: ${result.text}`);
  return result.data;
}

async function openPage(t, name, pathname = '/') {
  const bot = `it-${name}-${nextRequestId++}`;
  t.after(async () => {
    await callTool('browser_close', {}, { bot }).catch(() => {});
  });
  const opened = await callTool('browser_open', { url: `${fixtureBase}${pathname}` }, { bot });
  assertOk(opened);
  return { bot, data: opened.data };
}

function scrollY(summary) {
  const match = /scroll-y:(\d+)/.exec(summary?.text || '');
  assert.ok(match, `scroll status not found in: ${summary?.text?.slice(0, 300)}`);
  return Number(match[1]);
}

// ---------------------------------------------------------------------------
// Suite lifecycle
// ---------------------------------------------------------------------------

before(async () => {
  await startFixtureServer();
  worker = startWorker();
  try {
    workerPort = await worker.portPromise;
  } catch (error) {
    const output = worker.output();
    throw new Error(`${error.message}\n--- worker stdout ---\n${output.stdout}\n--- worker stderr ---\n${output.stderr}`);
  }
});

after(async () => {
  await stopWorker(worker);
  if (fixtureServer) {
    fixtureServer.close();
    await once(fixtureServer, 'close').catch(() => {});
  }
});

// ---------------------------------------------------------------------------
// MCP surface
// ---------------------------------------------------------------------------

test('initialize returns the worker identity and protocol version', async () => {
  const { status, body } = await rpc('initialize', {
    protocolVersion: '2025-06-18',
    capabilities: {},
    clientInfo: { name: 'node-test', version: '0' },
  });
  assert.equal(status, 200);
  assert.equal(body.jsonrpc, '2.0');
  assert.equal(body.result.protocolVersion, '2025-06-18');
  assert.equal(body.result.serverInfo.name, 'zao-browser-worker');
  assert.equal(body.result.serverInfo.version, '0.2.0');
  assert.deepEqual(body.result.capabilities, { tools: {} });
});

test('tools/list exposes ten fixed tools with strict schemas and approval hints', async () => {
  const { status, body } = await rpc('tools/list', {});
  assert.equal(status, 200);
  const tools = body.result.tools;
  assert.equal(tools.length, 10);

  const expected = {
    browser_open: true,
    browser_read: true,
    browser_click: false,
    browser_type: false,
    browser_scroll: false,
    browser_press: false,
    browser_select: false,
    browser_wait: true,
    browser_hover: false,
    browser_close: true,
  };
  const byName = new Map(tools.map((tool) => [tool.name, tool]));
  assert.deepEqual([...byName.keys()].sort(), Object.keys(expected).sort());

  for (const [name, readOnlyHint] of Object.entries(expected)) {
    const tool = byName.get(name);
    assert.ok(tool, `missing tool ${name}`);
    assert.equal(tool.annotations?.readOnlyHint, readOnlyHint, `${name} readOnlyHint`);
    assert.equal(tool.inputSchema?.type, 'object', `${name} schema type`);
    assert.equal(tool.inputSchema?.additionalProperties, false, `${name} additionalProperties`);
    assert.equal(typeof tool.description, 'string');
    assert.ok(tool.description.length > 20, `${name} description`);
  }

  const open = byName.get('browser_open').inputSchema;
  assert.deepEqual(open.required, ['url']);
  assert.equal(open.properties.url.type, 'string');

  const read = byName.get('browser_read').inputSchema;
  assert.deepEqual(read.properties.max_chars, {
    type: 'integer',
    minimum: 1,
    maximum: 30000,
    description: 'Maximum characters of visible text to return (default 20000, max 30000).',
  });

  const scroll = byName.get('browser_scroll').inputSchema;
  assert.deepEqual(scroll.required, ['direction']);
  assert.deepEqual(scroll.properties.direction.enum, ['up', 'down']);
  assert.equal(scroll.properties.amount.type, 'integer');
  assert.equal(scroll.properties.amount.minimum, 1);
  assert.equal(scroll.properties.amount.maximum, 20);
  assert.equal(scroll.properties.amount.default, 3);

  const press = byName.get('browser_press').inputSchema;
  assert.deepEqual(press.required, ['key']);
  assert.deepEqual(press.properties.key.enum, ALLOWED_PRESS_KEYS);

  const select = byName.get('browser_select').inputSchema;
  assert.deepEqual(select.required, ['selector', 'values']);
  assert.equal(select.properties.values.type, 'array');
  assert.equal(select.properties.values.minItems, 1);
  assert.equal(select.properties.values.maxItems, 20);
  assert.equal(select.properties.values.items.type, 'string');
  assert.equal(select.properties.values.items.maxLength, 200);
  assert.equal(select.properties.selector.maxLength, 2000);

  const wait = byName.get('browser_wait').inputSchema;
  assert.deepEqual(wait.anyOf, [{ required: ['selector'] }, { required: ['text'] }]);
  assert.equal(wait.properties.selector.maxLength, 2000);
  assert.equal(wait.properties.text.maxLength, 1000);
  assert.equal(wait.properties.timeout_ms.minimum, 100);
  assert.equal(wait.properties.timeout_ms.maximum, 10000);
  assert.equal(wait.properties.timeout_ms.default, 3000);

  const hover = byName.get('browser_hover').inputSchema;
  assert.deepEqual(hover.required, ['selector']);
  assert.equal(hover.properties.selector.maxLength, 2000);
});

test('unknown tools are rejected with a safe error', async () => {
  const result = await callTool('browser_evaluate', { script: 'document.cookie' });
  assertSafeError(result, 'unknown tool');
});

// ---------------------------------------------------------------------------
// Argument validation and dispatch errors (no browser needed)
// ---------------------------------------------------------------------------

test('browser_scroll validates direction, amount and extra arguments', async () => {
  const invalid = [
    {},
    { direction: 'left' },
    { direction: 'DOWN' },
    { direction: 'down', amount: 0 },
    { direction: 'down', amount: 21 },
    { direction: 'down', amount: 1.5 },
    { direction: 'down', amount: '3' },
    { direction: 'down', extra: true },
  ];
  for (const args of invalid) {
    const result = await callTool('browser_scroll', args);
    assert.equal(result.isError, true, `expected error for ${JSON.stringify(args)}`);
  }
});

test('browser_press accepts only the fixed key set', async () => {
  for (const key of ALLOWED_PRESS_KEYS) {
    const result = await callTool('browser_press', { key });
    assertSafeError(result, 'no page is open');
  }
  for (const key of ['F5', 'enter', 'Control', 'Meta', 'Space', '', null, 13]) {
    const result = await callTool('browser_press', { key });
    assertSafeError(result, 'key is not allowed');
  }
  assertSafeError(await callTool('browser_press', {}), 'key is not allowed');
  assertSafeError(await callTool('browser_press', { key: 'Enter', extra: 1 }), 'unknown argument');
});

test('browser_select validates selector and values bounds', async () => {
  const tooMany = Array.from({ length: 21 }, (_, index) => `v${index}`);
  const invalid = [
    { values: ['a'] },
    { selector: '', values: ['a'] },
    { selector: 'x'.repeat(2001), values: ['a'] },
    { selector: '#single', values: [] },
    { selector: '#single', values: tooMany },
    { selector: '#single', values: 'a' },
    { selector: '#single', values: [1] },
    { selector: '#single', values: ['ok', null] },
    { selector: '#single', values: ['x'.repeat(201)] },
    { selector: '#single', values: ['a'], extra: true },
  ];
  for (const args of invalid) {
    const result = await callTool('browser_select', args);
    assert.equal(result.isError, true, `expected error for ${JSON.stringify(args).slice(0, 200)}`);
  }
  const valid = await callTool('browser_select', { selector: '#single', values: ['a'] });
  assertSafeError(valid, 'no page is open');
});

test('browser_wait validates conditions, text bounds and timeout', async () => {
  const invalid = [
    {},
    { timeout_ms: 1000 },
    { selector: '', text: undefined },
    { text: '   ' },
    { text: 'x'.repeat(1001) },
    { selector: '#late', timeout_ms: 99 },
    { selector: '#late', timeout_ms: 10001 },
    { selector: '#late', timeout_ms: 1.5 },
    { selector: '#late', timeout_ms: '3000' },
    { selector: '#late', extra: true },
  ];
  for (const args of invalid) {
    const result = await callTool('browser_wait', args);
    assert.equal(result.isError, true, `expected error for ${JSON.stringify(args).slice(0, 200)}`);
  }
  const valid = await callTool('browser_wait', { text: 'hello' });
  assertSafeError(valid, 'no page is open');
});

test('browser_hover validates selector and extra arguments', async () => {
  for (const args of [{}, { selector: '' }, { selector: 'x'.repeat(2001) }, { selector: '#x', extra: true }]) {
    const result = await callTool('browser_hover', args);
    assert.equal(result.isError, true, `expected error for ${JSON.stringify(args).slice(0, 200)}`);
  }
  assertSafeError(await callTool('browser_hover', { selector: '#x' }), 'no page is open');
});

// ---------------------------------------------------------------------------
// URL policy (no browser needed: all requests fail before launch)
// ---------------------------------------------------------------------------

test('non-allowlisted hosts are rejected', async () => {
  const result = await callTool('browser_open', { url: 'http://example.com/' });
  assertSafeError(result, 'host is not in the allowlist');
});

test('loopback names and non-exempt loopback literals are rejected', async () => {
  const localhost = await callTool('browser_open', { url: `http://localhost:${fixturePort}/` });
  assertSafeError(localhost, 'host is not allowed');
  const otherLoopback = await callTool('browser_open', { url: `http://127.0.0.2:${fixturePort}/` });
  assertSafeError(otherLoopback, 'address is not allowed');
});

test('non-http(s) URLs are rejected', async () => {
  for (const url of ['file:///etc/passwd', 'data:text/html,hello', 'mailto:test@example.com']) {
    const result = await callTool('browser_open', { url });
    assertSafeError(result, 'only http and https URLs are allowed');
  }
});

test('loopback stays blocked without BROWSER_ALLOW_PRIVATE_HOSTS', async () => {
  const blocked = startWorker({ allowPrivate: false });
  try {
    const port = await blocked.portPromise;
    const result = await callTool(
      'browser_open',
      { url: `${fixtureBase}/` },
      { port, bot: 'no-private-exemption' }
    );
    assertSafeError(result, 'address is not allowed');
  } finally {
    await stopWorker(blocked);
  }
});

// ---------------------------------------------------------------------------
// Browser-backed tools (system Chromium required)
// ---------------------------------------------------------------------------

test(
  'browser_open and browser_read work against the local page',
  { skip: integrationSkip, timeout: 60_000 },
  async (t) => {
    const { bot, data } = await openPage(t, 'open-read');
    assert.equal(data.title, 'Zao Browser Test');
    assert.ok(data.url.startsWith(`${fixtureBase}/`), `unexpected url ${data.url}`);
    assert.ok(data.text.includes('hello from local test page'));
    assert.equal(data.truncated, false);

    const read = await callTool('browser_read', { max_chars: 4000 }, { bot });
    const summary = assertOk(read);
    assert.equal(summary.title, 'Zao Browser Test');
    assert.ok(summary.text.includes('hello from local test page'));

    const closed = await callTool('browser_close', {}, { bot });
    assertOk(closed);
    const afterClose = await callTool('browser_read', {}, { bot });
    assertSafeError(afterClose, 'no page is open');
  }
);

test(
  'browser_scroll uses fixed wheel amounts',
  { skip: integrationSkip, timeout: 60_000 },
  async (t) => {
    const { bot, data } = await openPage(t, 'scroll');
    assert.equal(scrollY(data), 0);

    const down = assertOk(await callTool('browser_scroll', { direction: 'down', amount: 3 }, { bot }));
    const afterDown = scrollY(down);
    assert.ok(afterDown > 0, `expected downward scroll, got ${afterDown}`);

    const up = assertOk(await callTool('browser_scroll', { direction: 'up', amount: 1 }, { bot }));
    assert.ok(scrollY(up) < afterDown, `expected upward scroll, got ${scrollY(up)}`);

    const defaultAmount = await callTool('browser_scroll', { direction: 'down' }, { bot });
    assertOk(defaultAmount);
  }
);

test(
  'browser_press dispatches the fixed keys',
  { skip: integrationSkip, timeout: 60_000 },
  async (t) => {
    const { bot } = await openPage(t, 'press');
    const enter = assertOk(await callTool('browser_press', { key: 'Enter' }, { bot }));
    assert.ok(enter.text.includes('key:Enter'), `Enter not observed: ${enter.text.slice(0, 300)}`);
    const pageDown = assertOk(await callTool('browser_press', { key: 'PageDown' }, { bot }));
    assert.ok(pageDown.text.includes('key:PageDown'), `PageDown not observed: ${pageDown.text.slice(0, 300)}`);
  }
);

test(
  'browser_select selects single and multiple option values',
  { skip: integrationSkip, timeout: 60_000 },
  async (t) => {
    const { bot } = await openPage(t, 'select');
    const single = assertOk(await callTool('browser_select', { selector: '#single', values: ['b'] }, { bot }));
    assert.ok(single.text.includes('select:b'), `single select not observed: ${single.text.slice(0, 300)}`);

    const multi = assertOk(
      await callTool('browser_select', { selector: '#multi', values: ['a', 'c'] }, { bot })
    );
    assert.ok(multi.text.includes('select:a,c'), `multi select not observed: ${multi.text.slice(0, 300)}`);
  }
);

test(
  'browser_hover triggers hover interactions',
  { skip: integrationSkip, timeout: 60_000 },
  async (t) => {
    const { bot } = await openPage(t, 'hover');
    const hovered = assertOk(await callTool('browser_hover', { selector: '#hover-target' }, { bot }));
    assert.ok(hovered.text.includes('hover:yes'), `hover not observed: ${hovered.text.slice(0, 300)}`);
  }
);

test(
  'browser_wait waits for a visible selector and text',
  { skip: integrationSkip, timeout: 60_000 },
  async (t) => {
    const { bot } = await openPage(t, 'wait-success', '/late');
    const selectorWait = assertOk(
      await callTool('browser_wait', { selector: '#late-visible', timeout_ms: 6000 }, { bot })
    );
    assert.ok(selectorWait.text.includes('late marker text'));

    const textWait = await callTool('browser_wait', { text: 'late marker text', timeout_ms: 6000 }, { bot });
    assertOk(textWait);

    const both = await callTool(
      'browser_wait',
      { selector: '#late-visible', text: 'late marker text', timeout_ms: 6000 },
      { bot }
    );
    assertOk(both);
  }
);

test(
  'browser_wait times out with a safe message',
  { skip: integrationSkip, timeout: 60_000 },
  async (t) => {
    const { bot } = await openPage(t, 'wait-timeout');
    const result = await callTool('browser_wait', { text: 'this text never appears', timeout_ms: 300 }, { bot });
    assertSafeError(result, 'wait failed');
  }
);

test(
  'malformed selectors produce safe action errors',
  { skip: integrationSkip, timeout: 60_000 },
  async (t) => {
    const { bot } = await openPage(t, 'malformed-selector');
    const result = await callTool('browser_hover', { selector: '!!!' }, { bot });
    assertSafeError(result, 'hover failed');
  }
);
