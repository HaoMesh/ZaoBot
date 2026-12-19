#!/usr/bin/env node
// Zao browser MCP worker.
//
// A standalone Streamable-HTTP MCP server that exposes a fixed set of browser
// tools backed by playwright-core and a system Chromium. It never imports the
// zaobot codebase: the zaobot treats this process as a normal MCP connector, so
// every tool call still passes through the zaobot's allowlist, Bot grants,
// per-write approval and audit trail.
//
// Security posture (v1):
//   - Fixed tools only: open / read / click / type / scroll / press / select /
//     wait / hover / close. No arbitrary JavaScript evaluation, screenshots,
//     uploads, downloads or printing are exposed.
//   - Only http(s) navigations are allowed, and only to hosts listed in
//     BROWSER_ALLOWED_HOSTS. Every request (including subresources) is
//     intercepted and non-allowlisted hosts are aborted.
//   - Private / loopback / link-local / metadata IP literals are rejected,
//     and hostnames are resolved with dns.lookup before opening. Exact hosts
//     listed in BROWSER_ALLOW_PRIVATE_HOSTS are exempt from that address check
//     (off by default, meant for tests or explicitly trusted intranet pages);
//     they must still pass BROWSER_ALLOWED_HOSTS.
//   - One isolated Chromium context per X-Zao-Bot key, serialized per key.
//
// Optional cloud-desktop mode (COMPUTER_ENABLE_DESKTOP=1) runs headed Chromium
// inside an isolated Xvfb display, published through fluxbox + x11vnc +
// websockify/noVNC for viewing in a normal browser. The MCP tool surface, URL
// allowlist, DNS policy and per-Bot isolation are unchanged.

import http from 'node:http';
import net from 'node:net';
import dns from 'node:dns/promises';
import crypto from 'node:crypto';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { spawn, spawnSync } from 'node:child_process';
import { chromium } from 'playwright-core';

const VERSION = '0.2.0';
const SERVER_NAME = 'zao-browser-worker';
const PROTOCOL_VERSION = '2025-06-18';

const MAX_BODY_BYTES = 1024 * 1024; // 1 MiB
const TOOL_TIMEOUT_MS = 30_000;
const NAV_TIMEOUT_MS = 20_000;
const ACTION_TIMEOUT_MS = 10_000;
const IDLE_MS = 10 * 60 * 1000;
const MAX_CONTEXTS = 8;
const OPEN_TEXT_LIMIT = 12_000;
const READ_DEFAULT_LIMIT = 20_000;
const READ_MAX_LIMIT = 30_000;
const MAX_TITLE_CHARS = 500;
const MAX_SELECTOR_CHARS = 2_000;
const MAX_TYPE_CHARS = 10_000;

// Fixed implementations for the additional navigation tools. These values are
// also documented in README.md; keep schema and runtime limits in sync.
const SCROLL_STEP_PX = 120;
const SCROLL_MIN_AMOUNT = 1;
const SCROLL_MAX_AMOUNT = 20;
const SCROLL_DEFAULT_AMOUNT = 3;
const SELECT_MAX_VALUES = 20;
const SELECT_MAX_VALUE_CHARS = 200;
const WAIT_MIN_TIMEOUT_MS = 100;
const WAIT_MAX_TIMEOUT_MS = 10_000;
const WAIT_DEFAULT_TIMEOUT_MS = 3_000;
const MAX_WAIT_TEXT_CHARS = 1_000;
const ALLOWED_PRESS_KEYS = Object.freeze([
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
]);

class ToolError extends Error {
  constructor(message) {
    super(message);
    this.name = 'ToolError';
  }
}

function log(message) {
  // Log only operational metadata. Never log page text, request bodies or the
  // bearer token.
  console.log(`[${new Date().toISOString()}] ${message}`);
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

let config;

function failStartup(message) {
  console.error(`[zao-browser-worker] ${message}`);
  process.exit(1);
}

function normalizeHost(value) {
  return String(value ?? '')
    .trim()
    .toLowerCase()
    .replace(/^\[|\]$/g, '')
    .replace(/\.+$/, '');
}

function isValidHostname(host) {
  if (!host || host.length > 253) return false;
  if (net.isIP(host) !== 0) return true;
  return /^(?=.{1,253}$)[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$/.test(host);
}

function loadDesktopConfig(env) {
  const display = String(env.COMPUTER_DISPLAY || ':99').trim() || ':99';
  if (!/^:\d{1,4}$/.test(display)) {
    failStartup(`COMPUTER_DISPLAY must look like ":99", got ${JSON.stringify(display)}`);
  }

  const password = String(env.COMPUTER_VNC_PASSWORD || '');
  if (!password) {
    failStartup('COMPUTER_VNC_PASSWORD is required when COMPUTER_ENABLE_DESKTOP=1');
  }

  const portRaw = String(env.COMPUTER_VNC_PORT || '6080').trim();
  const vncPort = Number(portRaw);
  if (!Number.isInteger(vncPort) || vncPort < 1 || vncPort > 65535) {
    failStartup(`COMPUTER_VNC_PORT must be an integer between 1 and 65535, got ${JSON.stringify(portRaw)}`);
  }

  // Internal x11vnc RFB port. Fixed at 5900 unless another VNC service on the
  // host already owns it (multiple desktops on one machine); it is always
  // bound to loopback and proxied by websockify.
  const rfbPortRaw = String(env.COMPUTER_VNC_RFB_PORT || '5900').trim();
  const rfbPort = Number(rfbPortRaw);
  if (!Number.isInteger(rfbPort) || rfbPort < 1 || rfbPort > 65535) {
    failStartup(`COMPUTER_VNC_RFB_PORT must be an integer between 1 and 65535, got ${JSON.stringify(rfbPortRaw)}`);
  }
  if (rfbPort === vncPort) {
    failStartup('COMPUTER_VNC_RFB_PORT must differ from COMPUTER_VNC_PORT (websockify cannot proxy to itself)');
  }

  const vncBind = String(env.COMPUTER_VNC_BIND || '127.0.0.1').trim() || '127.0.0.1';
  if (net.isIP(vncBind) !== 4) {
    failStartup(
      `COMPUTER_VNC_BIND must be an IPv4 address (e.g. 127.0.0.1 or 0.0.0.0), got ${JSON.stringify(vncBind)}`
    );
  }

  let publicHost = String(env.COMPUTER_PUBLIC_HOST || '').trim();
  if (publicHost) {
    if (publicHost.startsWith('[') && publicHost.endsWith(']') && net.isIP(publicHost.slice(1, -1)) === 6) {
      // Already a bracketed IPv6 literal; keep as-is.
    } else if (net.isIP(publicHost) === 6) {
      publicHost = `[${publicHost}]`;
    } else if (net.isIP(publicHost) !== 4 && !/^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$/i.test(publicHost)) {
      failStartup(`COMPUTER_PUBLIC_HOST is not a valid host name, got ${JSON.stringify(env.COMPUTER_PUBLIC_HOST)}`);
    }
  }

  return { display, password, vncPort, vncBind, rfbPort, publicHost };
}

function loadConfig(env) {
  const token = String(env.BROWSER_TOKEN || '').trim();
  if (!token) failStartup('BROWSER_TOKEN is required (the zaobot MCP connector sends it as a Bearer token)');

  const bind = String(env.BROWSER_BIND || '127.0.0.1').trim() || '127.0.0.1';
  const portRaw = String(env.BROWSER_PORT || '8790').trim();
  const port = Number(portRaw);
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    failStartup(`BROWSER_PORT must be an integer between 0 and 65535, got ${JSON.stringify(portRaw)}`);
  }

  const exactHosts = new Set();
  const wildcardHosts = [];
  const allowedHosts = [];
  const rawHosts = String(env.BROWSER_ALLOWED_HOSTS || '').trim();
  if (rawHosts) {
    for (const raw of rawHosts.split(',')) {
      const entry = normalizeHost(raw);
      if (!entry) continue;
      if (entry === '*') {
        failStartup('BROWSER_ALLOWED_HOSTS does not support bare "*"; list exact hosts and/or *.suffix entries');
      }
      if (entry.startsWith('*.')) {
        const base = normalizeHost(entry.slice(2));
        if (!base || base.includes('*') || !isValidHostname(base)) {
          failStartup(`invalid BROWSER_ALLOWED_HOSTS entry: ${JSON.stringify(raw)}`);
        }
        wildcardHosts.push(base);
        allowedHosts.push(`*.${base}`);
      } else {
        if (entry.includes('*') || !isValidHostname(entry)) {
          failStartup(`invalid BROWSER_ALLOWED_HOSTS entry: ${JSON.stringify(raw)}`);
        }
        exactHosts.add(entry);
        allowedHosts.push(entry);
      }
    }
  }

  const chromiumPath = String(env.BROWSER_CHROMIUM || '/usr/bin/chromium').trim() || '/usr/bin/chromium';
  const noSandbox = String(env.BROWSER_NO_SANDBOX || '').trim() === '1';
  const desktop = String(env.COMPUTER_ENABLE_DESKTOP || '').trim() === '1' ? loadDesktopConfig(env) : null;

  // Explicit exemptions from the loopback/private/link-local/metadata address
  // block. Empty by default. Each entry is an exact host or IP literal and is
  // still subject to BROWSER_ALLOWED_HOSTS. Wildcards are rejected so an
  // exemption can never widen into a whole domain.
  const privateHosts = new Set();
  const rawPrivateHosts = String(env.BROWSER_ALLOW_PRIVATE_HOSTS || '').trim();
  if (rawPrivateHosts) {
    for (const raw of rawPrivateHosts.split(',')) {
      const entry = normalizeHost(raw);
      if (!entry) continue;
      if (entry.includes('*') || !isValidHostname(entry)) {
        failStartup(`invalid BROWSER_ALLOW_PRIVATE_HOSTS entry: ${JSON.stringify(raw)}`);
      }
      privateHosts.add(entry);
    }
  }

  return {
    token,
    bind,
    port,
    exactHosts,
    wildcardHosts,
    allowedHosts,
    privateHosts,
    chromiumPath,
    noSandbox,
    desktop,
  };
}

function isPrivateHostExempt(host) {
  const value = normalizeHost(host);
  return Boolean(value) && config.privateHosts.has(value);
}

function isHostAllowed(host) {
  const value = normalizeHost(host);
  if (!value) return false;
  if (config.exactHosts.has(value)) return true;
  // "*.example.com" matches subdomains only (a.example.com, a.b.example.com),
  // never the apex "example.com". Add both entries if the apex is needed.
  return config.wildcardHosts.some((base) => value.endsWith(`.${base}`));
}

// ---------------------------------------------------------------------------
// Address / hostname policy
// ---------------------------------------------------------------------------

const BLOCKED_HOST_SUFFIXES = ['.localhost', '.local', '.internal', '.home.arpa'];

function isBlockedHostname(host) {
  const value = normalizeHost(host);
  if (!value) return true;
  if (value === 'localhost' || value === 'metadata' || value === 'metadata.google.internal') return true;
  return BLOCKED_HOST_SUFFIXES.some((suffix) => value.endsWith(suffix));
}

function parseIPv4(host) {
  if (!/^\d{1,3}(\.\d{1,3}){3}$/.test(host)) return null;
  const parts = host.split('.').map(Number);
  if (parts.some((part) => part > 255)) return null;
  return parts;
}

function isBlockedIPv4(parts) {
  const [a, b, c] = parts;
  if (a === 0) return true; // 0.0.0.0/8
  if (a === 10) return true; // 10.0.0.0/8
  if (a === 100 && b >= 64 && b <= 127) return true; // 100.64.0.0/10 CGNAT
  if (a === 127) return true; // 127.0.0.0/8 loopback
  if (a === 169 && b === 254) return true; // 169.254.0.0/16 link-local + metadata
  if (a === 172 && b >= 16 && b <= 31) return true; // 172.16.0.0/12
  if (a === 192 && b === 0 && c === 0) return true; // 192.0.0.0/24 IETF
  if (a === 192 && b === 0 && c === 2) return true; // 192.0.2.0/24 TEST-NET-1
  if (a === 192 && b === 88 && c === 99) return true; // 192.88.99.0/24 6to4 relay
  if (a === 192 && b === 168) return true; // 192.168.0.0/16
  if (a === 198 && (b === 18 || b === 19)) return true; // 198.18.0.0/15 benchmarking
  if (a === 198 && b === 51 && c === 100) return true; // 198.51.100.0/24 TEST-NET-2
  if (a === 203 && b === 0 && c === 113) return true; // 203.0.113.0/24 TEST-NET-3
  if (a >= 224) return true; // multicast, reserved, broadcast
  return false;
}

function parseIPv6(input) {
  let value = String(input || '').trim().toLowerCase();
  if (value.startsWith('[') && value.endsWith(']')) value = value.slice(1, -1);
  if (!value || value.includes('%')) return null;

  // Rewrite a trailing embedded IPv4 ("::ffff:127.0.0.1") as two hex groups.
  const embedded = value.match(/^(.*:)(\d{1,3}(?:\.\d{1,3}){3})$/);
  if (embedded) {
    const v4 = parseIPv4(embedded[2]);
    if (!v4) return null;
    const hi = ((v4[0] << 8) | v4[1]).toString(16);
    const lo = ((v4[2] << 8) | v4[3]).toString(16);
    value = `${embedded[1]}${hi}:${lo}`;
  }

  const halves = value.split('::');
  if (halves.length > 2) return null;

  const parseGroups = (part) => {
    if (part === '') return [];
    const groups = part.split(':');
    const out = [];
    for (const group of groups) {
      if (!/^[0-9a-f]{1,4}$/.test(group)) return null;
      out.push(parseInt(group, 16));
    }
    return out;
  };

  const left = parseGroups(halves[0]);
  const right = halves.length === 2 ? parseGroups(halves[1]) : [];
  if (!left || !right) return null;

  const total = left.length + right.length;
  const bytes = [];
  if (halves.length === 1) {
    if (total !== 8) return null;
    for (const group of left) bytes.push(group >> 8, group & 0xff);
  } else {
    if (total > 7) return null;
    for (const group of left) bytes.push(group >> 8, group & 0xff);
    for (let i = 0; i < 8 - total; i += 1) bytes.push(0, 0);
    for (const group of right) bytes.push(group >> 8, group & 0xff);
  }
  return bytes.length === 16 ? bytes : null;
}

function isBlockedIPv6(bytes) {
  if (bytes.every((byte) => byte === 0)) return true; // ::
  if (bytes.slice(0, 15).every((byte) => byte === 0) && bytes[15] === 1) return true; // ::1

  // IPv4-mapped / IPv4-compatible addresses.
  const firstTenZero = bytes.slice(0, 10).every((byte) => byte === 0);
  if (firstTenZero && bytes[10] === 0xff && bytes[11] === 0xff) {
    return isBlockedIPv4([bytes[12], bytes[13], bytes[14], bytes[15]]);
  }
  if (bytes.slice(0, 12).every((byte) => byte === 0)) {
    const v4 = [bytes[12], bytes[13], bytes[14], bytes[15]];
    if (v4.some((byte) => byte !== 0)) return isBlockedIPv4(v4);
  }

  // NAT64 64:ff9b::/96.
  if (
    bytes[0] === 0x00 &&
    bytes[1] === 0x64 &&
    bytes[2] === 0xff &&
    bytes[3] === 0x9b &&
    bytes.slice(4, 12).every((byte) => byte === 0)
  ) {
    return isBlockedIPv4([bytes[12], bytes[13], bytes[14], bytes[15]]);
  }

  if (bytes[0] === 0xfc || bytes[0] === 0xfd) return true; // fc00::/7 ULA (incl. fd00:ec2::254)
  if (bytes[0] === 0xfe && (bytes[1] & 0xc0) === 0x80) return true; // fe80::/10 link-local
  if (bytes[0] === 0xff) return true; // ff00::/8 multicast
  if (bytes[0] === 0x20 && bytes[1] === 0x01 && bytes[2] === 0x0d && bytes[3] === 0xb8) return true; // 2001:db8::/32
  if (bytes[0] === 0x20 && bytes[1] === 0x01 && bytes[2] === 0x00 && bytes[3] === 0x00) return true; // 2001::/32 Teredo
  return false;
}

function isBlockedIpLiteral(host) {
  const value = normalizeHost(host);
  const v4 = parseIPv4(value);
  if (v4) return isBlockedIPv4(v4);
  if (net.isIP(value) === 6) {
    const bytes = parseIPv6(value);
    return bytes ? isBlockedIPv6(bytes) : true;
  }
  return false;
}

async function assertPublicDns(hostname) {
  let addresses;
  try {
    addresses = await dns.lookup(hostname, { all: true, verbatim: true });
  } catch {
    throw new ToolError('host could not be resolved');
  }
  if (!addresses.length) throw new ToolError('host could not be resolved');
  for (const entry of addresses) {
    if (isBlockedIpLiteral(entry.address)) {
      throw new ToolError('host resolves to a blocked address');
    }
  }
}

async function assertUrlAllowed(rawUrl, { dnsCheck = false } = {}) {
  if (typeof rawUrl !== 'string' || !rawUrl.trim()) throw new ToolError('url is required');
  let parsed;
  try {
    parsed = new URL(rawUrl.trim());
  } catch {
    throw new ToolError('invalid URL');
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new ToolError('only http and https URLs are allowed');
  }
  if (!parsed.hostname) throw new ToolError('URL is missing a host');
  const host = normalizeHost(parsed.hostname);
  const privateExempt = isPrivateHostExempt(host);
  if (!privateExempt) {
    if (isBlockedHostname(host)) throw new ToolError('host is not allowed');
    if (isBlockedIpLiteral(host)) throw new ToolError('address is not allowed');
  }
  if (!isHostAllowed(host)) throw new ToolError('host is not in the allowlist');
  if (dnsCheck && !privateExempt && net.isIP(host) === 0) await assertPublicDns(host);
  return parsed;
}

// ---------------------------------------------------------------------------
// Browser and per-Bot sessions
// ---------------------------------------------------------------------------

const sessions = new Map(); // bot key -> { context, page, timer }
const locks = new Map(); // bot key -> tail promise (serializes calls per Bot)
let browserPromise = null;
let shuttingDown = false;

function botKeyFrom(req) {
  const raw = req.headers['x-zao-bot'];
  const value = Array.isArray(raw) ? raw[0] : raw;
  const key = String(value ?? '').trim();
  return key ? key.slice(0, 200) : 'default';
}

function withBotLock(key, task) {
  const previous = locks.get(key) || Promise.resolve();
  const run = previous.then(task, task);
  const tail = run.then(
    () => undefined,
    () => undefined
  );
  locks.set(key, tail);
  tail.then(() => {
    if (locks.get(key) === tail) locks.delete(key);
  });
  return run;
}

function touchSession(key, session) {
  if (session.timer) clearTimeout(session.timer);
  session.timer = setTimeout(() => {
    if (sessions.get(key) === session) {
      log(`idle-close bot=${JSON.stringify(key)}`);
      destroySession(key, session).catch(() => {});
    }
  }, IDLE_MS);
  session.timer.unref?.();
}

async function destroySession(key, session) {
  if (session.timer) {
    clearTimeout(session.timer);
    session.timer = null;
  }
  if (sessions.get(key) === session) sessions.delete(key);
  const context = session.context;
  session.context = null;
  session.page = null;
  if (context) {
    try {
      await withTimeout(context.close(), 5_000, 'browser context close timed out');
    } catch {
      // Best effort; the browser may already be gone.
    }
  }
}

function withTimeout(promise, ms, message) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      const error = new ToolError(message);
      error.timeout = true;
      reject(error);
    }, ms);
    timer.unref?.();
    promise.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error) => {
        clearTimeout(timer);
        reject(error);
      }
    );
  });
}

async function getBrowser() {
  if (!browserPromise) {
    browserPromise = (async () => {
      const headless = !config.desktop;
      const args = [
        '--disable-dev-shm-usage',
        '--disable-extensions',
        '--disable-component-extensions-with-background-pages',
      ];
      if (config.desktop) {
        // Desktop mode renders into the Xvfb display; launch headed with a
        // defined window geometry so the noVNC viewer has a stable canvas.
        args.push('--start-maximized', '--window-size=1280,800', '--window-position=0,0');
      }
      if (config.noSandbox) args.push('--no-sandbox');
      const launchOptions = {
        executablePath: config.chromiumPath,
        headless,
        timeout: 30_000,
        args,
        // The worker owns signal handling: it must close the browser, the
        // desktop stack and the temporary rfbauth before exiting. Playwright's
        // default SIGINT handler calls process.exit(130) on its own, which
        // would abort that cleanup halfway.
        handleSIGINT: false,
        handleSIGTERM: false,
        handleSIGHUP: false,
      };
      if (config.desktop) {
        launchOptions.env = { ...process.env, DISPLAY: config.desktop.display };
      }
      const browser = await chromium.launch(launchOptions);
      browser.on('disconnected', () => {
        log('chromium disconnected; dropping all browser contexts');
        browserPromise = null;
        for (const [key, session] of [...sessions]) {
          if (session.timer) clearTimeout(session.timer);
          sessions.delete(key);
        }
        if (config.desktop && !shuttingDown) {
          desktopFail('chromium exited unexpectedly');
        }
      });
      return browser;
    })().catch((error) => {
      browserPromise = null;
      throw error;
    });
  }
  return browserPromise;
}

// ---------------------------------------------------------------------------
// Cloud desktop stack (Xvfb + fluxbox + x11vnc + websockify/noVNC)
// ---------------------------------------------------------------------------

const DESKTOP_WIDTH = 1280;
const DESKTOP_HEIGHT = 800;
const DESKTOP_DEPTH = 24;

const desktopState = {
  children: [],
  tmpDir: null,
  authFile: null,
  stopping: false,
  failing: false,
  failureReason: '',
  failurePromise: null,
  stopPromise: null,
};

const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function displayNumber(display) {
  return display.slice(1).split('.')[0];
}

function canConnect(options) {
  return new Promise((resolve) => {
    const socket = net.connect(options);
    let settled = false;
    const finish = (ok) => {
      if (settled) return;
      settled = true;
      socket.removeAllListeners();
      socket.destroy();
      resolve(ok);
    };
    socket.setTimeout(1_000);
    socket.once('connect', () => finish(true));
    socket.once('timeout', () => finish(false));
    socket.once('error', () => finish(false));
  });
}

function unexpectedExitDetail(entry) {
  const info = entry.exitInfo || {};
  return `desktop process ${entry.name} exited unexpectedly (code=${info.code ?? 'null'}, signal=${
    info.signal ?? 'none'
  })`;
}

function startupProcessFailure() {
  for (const entry of desktopState.children) {
    if (entry.spawnError) {
      return `desktop process ${entry.name} failed to start: ${String(
        entry.spawnError.message || entry.spawnError
      ).slice(0, 200)}`;
    }
    if (entry.exited && !entry.expected) return unexpectedExitDetail(entry);
  }
  return null;
}

async function waitForCondition(check, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (desktopState.failing) throw new Error(desktopState.failureReason || 'desktop stack failed');
    const failure = startupProcessFailure();
    if (failure) throw new Error(failure);
    if (await check()) return;
    await delay(100);
  }
  throw new Error(`timed out waiting for ${label}`);
}

function spawnTracked(name, command, args, env) {
  // Command lines are never logged: the x11vnc storepasswd call (run
  // separately) receives the VNC password as an argument. Only the process
  // name, exit status and a short stderr tail are ever reported.
  const child = spawn(command, args, { stdio: ['ignore', 'ignore', 'pipe'], env });
  const entry = {
    name,
    child,
    exited: false,
    expected: false,
    exitInfo: null,
    spawnError: null,
    stderrTail: '',
  };
  entry.exitPromise = new Promise((resolve) => {
    child.once('exit', (code, signal) => {
      entry.exited = true;
      entry.exitInfo = { code, signal };
      resolve();
      if (entry.expected || desktopState.stopping || shuttingDown) return;
      let detail = unexpectedExitDetail(entry);
      const tail = entry.stderrTail.trim().slice(-200);
      if (tail) detail += ` stderr=${JSON.stringify(tail)}`;
      log(detail);
      desktopFail(detail);
    });
  });
  child.on('error', (error) => {
    entry.spawnError = error;
    if (entry.expected || desktopState.stopping || shuttingDown) return;
    const detail = `desktop process ${name} failed to start: ${String(error?.message || error).slice(0, 200)}`;
    log(detail);
    desktopFail(detail);
  });
  child.stderr?.on('data', (chunk) => {
    entry.stderrTail = (entry.stderrTail + chunk.toString('utf8')).slice(-2_000);
  });
  desktopState.children.push(entry);
  return entry;
}

async function startDesktop() {
  const { display, password, vncPort, vncBind, rfbPort } = config.desktop;
  desktopState.tmpDir = await fsp.mkdtemp(path.join(os.tmpdir(), 'zao-vnc-'));
  desktopState.authFile = path.join(desktopState.tmpDir, 'rfbauth');

  const stored = spawnSync('x11vnc', ['-storepasswd', password, desktopState.authFile], {
    timeout: 10_000,
    env: { ...process.env, DISPLAY: display },
    stdio: ['ignore', 'ignore', 'pipe'],
  });
  if (stored.error || stored.status !== 0) {
    const detail = String(stored.stderr || stored.error?.message || '')
      .trim()
      .slice(0, 200);
    throw new Error(`x11vnc -storepasswd failed${detail ? ` (${detail})` : ''}`);
  }
  await fsp.chmod(desktopState.authFile, 0o600);
  await fsp.access(desktopState.authFile);

  log(`desktop: starting Xvfb display=${display} screen=${DESKTOP_WIDTH}x${DESKTOP_HEIGHT}x${DESKTOP_DEPTH}`);
  spawnTracked(
    'Xvfb',
    'Xvfb',
    [display, '-screen', '0', `${DESKTOP_WIDTH}x${DESKTOP_HEIGHT}x${DESKTOP_DEPTH}`, '-nolisten', 'tcp'],
    { ...process.env }
  );
  await waitForCondition(
    () => canConnect({ path: `/tmp/.X11-unix/X${displayNumber(display)}` }),
    10_000,
    'X display socket'
  );

  const displayEnv = { ...process.env, DISPLAY: display };
  log('desktop: starting fluxbox window manager');
  spawnTracked('fluxbox', 'fluxbox', [], displayEnv);
  await delay(300);

  log('desktop: starting x11vnc (loopback only)');
  spawnTracked(
    'x11vnc',
    'x11vnc',
    [
      '-display',
      display,
      '-rfbport',
      String(rfbPort),
      '-rfbauth',
      desktopState.authFile,
      '-forever',
      '-shared',
      '-noxdamage',
      '-localhost',
    ],
    displayEnv
  );
  await waitForCondition(() => canConnect({ host: '127.0.0.1', port: rfbPort }), 10_000, 'x11vnc RFB port');

  log(`desktop: starting websockify on ${vncBind}:${vncPort}`);
  spawnTracked(
    'websockify',
    'websockify',
    ['--web=/usr/share/novnc', `${vncBind}:${vncPort}`, `127.0.0.1:${rfbPort}`],
    { ...process.env }
  );
  await waitForCondition(() => canConnect({ host: '127.0.0.1', port: vncPort }), 10_000, 'websockify port');

  log('desktop: starting headed Chromium');
  await getBrowser();
  if (desktopState.failing) throw new Error(desktopState.failureReason || 'desktop stack failed');

  log(`desktop ready display=${display} vncPort=${vncPort} vncBind=${vncBind} viewer=/viewer`);
  if (password.length > 8) {
    log('warning: COMPUTER_VNC_PASSWORD is longer than 8 characters; x11vnc only uses the first 8');
  }
  if (vncBind !== '127.0.0.1' && vncBind !== '::1') {
    log(
      'warning: COMPUTER_VNC_BIND is not loopback; the VNC viewer is exposed on the network; use a firewall, TLS reverse proxy and a strong password'
    );
  }
}

function stopDesktopStack() {
  if (desktopState.stopPromise) return desktopState.stopPromise;
  desktopState.stopping = true;
  desktopState.stopPromise = (async () => {
    const entries = [...desktopState.children];
    for (const entry of entries) {
      if (entry.exited || entry.spawnError) continue;
      entry.expected = true;
      try {
        entry.child.kill('SIGTERM');
      } catch {
        // The process may already be gone.
      }
    }
    const termDeadline = Date.now() + 3_000;
    for (const entry of entries) {
      if (entry.exited || entry.spawnError) continue;
      await Promise.race([entry.exitPromise, delay(Math.max(termDeadline - Date.now(), 0))]);
    }
    for (const entry of entries) {
      if (entry.exited || entry.spawnError) continue;
      try {
        entry.child.kill('SIGKILL');
      } catch {
        // The process may already be gone.
      }
    }
    await Promise.race([
      Promise.all(entries.filter((entry) => !entry.exited && !entry.spawnError).map((entry) => entry.exitPromise)),
      delay(2_000),
    ]);
    if (desktopState.tmpDir) {
      await fsp.rm(desktopState.tmpDir, { recursive: true, force: true }).catch(() => {});
      desktopState.tmpDir = null;
      desktopState.authFile = null;
    }
  })();
  return desktopState.stopPromise;
}

async function closeBrowserQuietly() {
  const pending = browserPromise;
  browserPromise = null;
  if (!pending) return;
  try {
    const browser = await withTimeout(pending, 4_000, 'browser launch timed out during shutdown');
    await withTimeout(browser.close(), 4_000, 'browser close timed out');
  } catch {
    // The browser (or its display) may already be gone; keep cleaning up.
  }
}

function desktopFail(reason) {
  if (shuttingDown || desktopState.failing) return;
  desktopState.failing = true;
  desktopState.failureReason = reason;
  shuttingDown = true;
  process.exitCode = 1;
  log(`desktop failure: ${reason}; shutting down`);
  const force = setTimeout(() => process.exit(1), 15_000);
  force.unref?.();
  desktopState.failurePromise = (async () => {
    try {
      server.close();
    } catch {
      // ignore
    }
    await Promise.allSettled([...sessions].map(([key, session]) => destroySession(key, session)));
    await closeBrowserQuietly();
    await stopDesktopStack();
  })();
  desktopState.failurePromise
    .catch(() => {})
    .finally(() => process.exit(1));
}

async function routeRequest(route) {
  let parsed;
  try {
    parsed = new URL(route.request().url());
  } catch {
    return route.abort('blockedbyclient').catch(() => {});
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    return route.abort('blockedbyclient').catch(() => {});
  }
  const host = normalizeHost(parsed.hostname);
  const privateExempt = host ? isPrivateHostExempt(host) : false;
  if (
    !host ||
    !isHostAllowed(host) ||
    (!privateExempt && (isBlockedHostname(host) || isBlockedIpLiteral(host)))
  ) {
    return route.abort('blockedbyclient').catch(() => {});
  }
  return route.continue().catch(() => {});
}

async function createPage(session) {
  const browser = await getBrowser();
  const context = await browser.newContext({
    acceptDownloads: false,
    serviceWorkers: 'block',
    javaScriptEnabled: true,
    permissions: [],
    // In desktop mode the page fills the headed window on the virtual display;
    // headless mode keeps a deterministic 1280x800 viewport.
    viewport: config.desktop ? null : { width: 1280, height: 800 },
  });
  try {
    await context.route('**/*', routeRequest);
    const page = await context.newPage();
    page.setDefaultTimeout(ACTION_TIMEOUT_MS);
    page.setDefaultNavigationTimeout(NAV_TIMEOUT_MS);
    page.on('dialog', (dialog) => {
      dialog.dismiss().catch(() => {});
    });
    context.on('page', (candidate) => {
      // Popups are not part of the contract; close everything except the
      // tracked page so each Bot has exactly one controllable tab.
      if (candidate !== page) candidate.close().catch(() => {});
    });
    session.context = context;
    session.page = page;
  } catch (error) {
    await context.close().catch(() => {});
    throw error;
  }
}

async function summarize(page, limit) {
  let title = '';
  let text = '';
  try {
    title = await page.title();
  } catch {
    title = '';
  }
  try {
    text = await page.evaluate(() => (document.body ? document.body.innerText : ''));
  } catch {
    text = '';
  }
  const normalized = String(text ?? '')
    .replace(/\s+/g, ' ')
    .trim();
  const truncated = normalized.length > limit;
  const normalizedTitle = String(title ?? '')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, MAX_TITLE_CHARS);
  return {
    title: normalizedTitle,
    url: page.url(),
    text: truncated ? normalized.slice(0, limit) : normalized,
    truncated,
  };
}

function navigationToolError(error) {
  if (error instanceof ToolError) return error;
  const message = String(error?.message || '');
  if (message.includes('ERR_BLOCKED_BY_CLIENT') || message.includes('ERR_ABORTED')) {
    return new ToolError('navigation blocked by the allowlist');
  }
  if (error?.name === 'TimeoutError') return new ToolError('navigation timed out');
  return new ToolError('navigation failed');
}

function actionToolError(error, action) {
  if (error instanceof ToolError) return error;
  if (error?.name === 'TimeoutError') {
    return new ToolError(`${action} failed: element not found or not interactable within ${ACTION_TIMEOUT_MS}ms`);
  }
  return new ToolError(`${action} failed`);
}

async function validateCurrentPage(key, session) {
  try {
    await assertUrlAllowed(session.page.url(), { dnsCheck: true });
  } catch {
    await destroySession(key, session);
    throw new ToolError('page left the allowlist; browser context closed');
  }
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function runActionAndSettle(page, action) {
  const beforeUrl = page.url();
  const navigation = page
    .waitForNavigation({ waitUntil: 'domcontentloaded', timeout: NAV_TIMEOUT_MS })
    .then(() => true)
    .catch(() => false);
  await action();
  const started = await Promise.race([navigation, sleep(1_200).then(() => false)]);
  if (started || page.url() !== beforeUrl) {
    await navigation;
    await page.waitForLoadState('domcontentloaded', { timeout: 5_000 }).catch(() => {});
  }
}

function requireSelector(value) {
  if (typeof value !== 'string' || !value.trim()) throw new ToolError('selector is required');
  if (value.length > MAX_SELECTOR_CHARS) {
    throw new ToolError(`selector is too long (max ${MAX_SELECTOR_CHARS} characters)`);
  }
  return value;
}

// The new fixed tools reject unknown arguments so tools/call matches their
// strict inputSchema (additionalProperties: false). Existing tools keep their
// previous permissive behavior.
function assertOnlyArguments(args, allowed) {
  if (!args || typeof args !== 'object' || Array.isArray(args)) {
    throw new ToolError('arguments must be an object');
  }
  for (const name of Object.keys(args)) {
    if (!allowed.includes(name)) throw new ToolError('unknown argument');
  }
}

function optionalInteger(args, name, min, max, fallback) {
  const value = args[name];
  if (value === undefined) return fallback;
  if (!Number.isInteger(value) || value < min || value > max) {
    throw new ToolError(`${name} must be an integer between ${min} and ${max}`);
  }
  return value;
}

function requireSession(session) {
  if (!session) throw new ToolError('no page is open for this Bot; call browser_open first');
  return session;
}

const emptySummary = () => ({ title: '', url: '', text: '', truncated: false });

async function toolOpen(key, args) {
  const target = args?.url;
  const parsed = await assertUrlAllowed(target, { dnsCheck: true });

  let session = sessions.get(key);
  if (!session) {
    if (sessions.size >= MAX_CONTEXTS) {
      throw new ToolError(
        `too many active browser contexts (max ${MAX_CONTEXTS}); call browser_close for an idle Bot first`
      );
    }
    session = { context: null, page: null, timer: null };
    sessions.set(key, session);
    try {
      await createPage(session);
    } catch (error) {
      sessions.delete(key);
      log(`context-create-failed bot=${JSON.stringify(key)} error=${JSON.stringify(String(error?.message || error).slice(0, 200))}`);
      throw new ToolError('failed to start browser context');
    }
  }

  touchSession(key, session);

  try {
    await session.page.goto(parsed.href, { waitUntil: 'domcontentloaded', timeout: NAV_TIMEOUT_MS });
  } catch (error) {
    await destroySession(key, session);
    throw navigationToolError(error);
  }

  await validateCurrentPage(key, session);
  return summarize(session.page, OPEN_TEXT_LIMIT);
}

async function toolRead(key, args, session) {
  if (!session) throw new ToolError('no page is open for this Bot; call browser_open first');
  let limit = READ_DEFAULT_LIMIT;
  if (args?.max_chars !== undefined) {
    if (!Number.isInteger(args.max_chars)) throw new ToolError('max_chars must be an integer');
    limit = Math.min(Math.max(args.max_chars, 1), READ_MAX_LIMIT);
  }
  await validateCurrentPage(key, session);
  touchSession(key, session);
  return summarize(session.page, limit);
}

async function toolClick(key, args, session) {
  if (!session) throw new ToolError('no page is open for this Bot; call browser_open first');
  const selector = requireSelector(args?.selector);
  touchSession(key, session);
  try {
    await runActionAndSettle(session.page, () =>
      session.page.click(selector, { timeout: ACTION_TIMEOUT_MS })
    );
  } catch (error) {
    throw actionToolError(error, 'click');
  }
  await validateCurrentPage(key, session);
  return summarize(session.page, OPEN_TEXT_LIMIT);
}

async function toolType(key, args, session) {
  if (!session) throw new ToolError('no page is open for this Bot; call browser_open first');
  const selector = requireSelector(args?.selector);
  if (typeof args?.text !== 'string') throw new ToolError('text must be a string');
  if (args.text.length > MAX_TYPE_CHARS) {
    throw new ToolError(`text is too long (max ${MAX_TYPE_CHARS} characters)`);
  }
  if (args.submit !== undefined && typeof args.submit !== 'boolean') {
    throw new ToolError('submit must be a boolean');
  }
  touchSession(key, session);
  try {
    await session.page.fill(selector, args.text, { timeout: ACTION_TIMEOUT_MS });
    if (args.submit === true) {
      await runActionAndSettle(session.page, () =>
        session.page.press(selector, 'Enter', { timeout: ACTION_TIMEOUT_MS })
      );
    }
  } catch (error) {
    throw actionToolError(error, 'type');
  }
  await validateCurrentPage(key, session);
  return summarize(session.page, OPEN_TEXT_LIMIT);
}

async function toolScroll(key, args, session) {
  assertOnlyArguments(args, ['direction', 'amount']);
  const direction = args?.direction;
  if (direction !== 'up' && direction !== 'down') {
    throw new ToolError('direction must be "up" or "down"');
  }
  const amount = optionalInteger(
    args,
    'amount',
    SCROLL_MIN_AMOUNT,
    SCROLL_MAX_AMOUNT,
    SCROLL_DEFAULT_AMOUNT
  );
  requireSession(session);
  touchSession(key, session);
  const delta = (direction === 'down' ? 1 : -1) * amount * SCROLL_STEP_PX;
  try {
    // Fixed wheel-based scrolling over the viewport center. No page script is
    // injected or evaluated; the page sees a normal wheel event.
    const viewport = session.page.viewportSize();
    await session.page.mouse.move(
      viewport ? Math.floor(viewport.width / 2) : 640,
      viewport ? Math.floor(viewport.height / 2) : 400
    );
    await runActionAndSettle(session.page, () => session.page.mouse.wheel(0, delta));
  } catch (error) {
    throw actionToolError(error, 'scroll');
  }
  await validateCurrentPage(key, session);
  return summarize(session.page, OPEN_TEXT_LIMIT);
}

async function toolPress(key, args, session) {
  assertOnlyArguments(args, ['key']);
  const pressKey = args?.key;
  if (typeof pressKey !== 'string' || !ALLOWED_PRESS_KEYS.includes(pressKey)) {
    throw new ToolError(`key is not allowed; use one of: ${ALLOWED_PRESS_KEYS.join(', ')}`);
  }
  requireSession(session);
  touchSession(key, session);
  try {
    await runActionAndSettle(session.page, () => session.page.keyboard.press(pressKey));
  } catch (error) {
    throw actionToolError(error, 'press');
  }
  await validateCurrentPage(key, session);
  return summarize(session.page, OPEN_TEXT_LIMIT);
}

async function toolSelect(key, args, session) {
  assertOnlyArguments(args, ['selector', 'values']);
  const selector = requireSelector(args?.selector);
  const values = args?.values;
  if (!Array.isArray(values) || values.length < 1 || values.length > SELECT_MAX_VALUES) {
    throw new ToolError(`values must be an array of 1 to ${SELECT_MAX_VALUES} strings`);
  }
  for (let index = 0; index < values.length; index += 1) {
    if (typeof values[index] !== 'string' || values[index].length > SELECT_MAX_VALUE_CHARS) {
      throw new ToolError(`values[${index}] must be a string of at most ${SELECT_MAX_VALUE_CHARS} characters`);
    }
  }
  requireSession(session);
  touchSession(key, session);
  try {
    await runActionAndSettle(session.page, () =>
      session.page.selectOption(selector, values, { timeout: ACTION_TIMEOUT_MS })
    );
  } catch (error) {
    throw actionToolError(error, 'select');
  }
  await validateCurrentPage(key, session);
  return summarize(session.page, OPEN_TEXT_LIMIT);
}

async function toolWait(key, args, session) {
  assertOnlyArguments(args, ['selector', 'text', 'timeout_ms']);
  const hasSelector = args?.selector !== undefined;
  const hasText = args?.text !== undefined;
  if (!hasSelector && !hasText) {
    throw new ToolError('at least one of selector or text is required');
  }
  const selector = hasSelector ? requireSelector(args.selector) : null;
  let text = null;
  if (hasText) {
    if (typeof args.text !== 'string' || !args.text.trim()) {
      throw new ToolError('text must be a non-empty string');
    }
    if (args.text.length > MAX_WAIT_TEXT_CHARS) {
      throw new ToolError(`text is too long (max ${MAX_WAIT_TEXT_CHARS} characters)`);
    }
    text = args.text.trim();
  }
  const timeoutMs = optionalInteger(
    args,
    'timeout_ms',
    WAIT_MIN_TIMEOUT_MS,
    WAIT_MAX_TIMEOUT_MS,
    WAIT_DEFAULT_TIMEOUT_MS
  );
  requireSession(session);
  await validateCurrentPage(key, session);
  touchSession(key, session);
  const deadline = Date.now() + timeoutMs;
  const remaining = () => Math.max(1, deadline - Date.now());
  try {
    // When both conditions are supplied both must become visible within the
    // single overall timeout. Playwright's text engine matches the smallest
    // visible element containing the text, so hidden nodes do not satisfy it.
    if (selector) {
      await session.page.locator(selector).first().waitFor({ state: 'visible', timeout: remaining() });
    }
    if (text) {
      await session.page.getByText(text, { exact: false }).first().waitFor({
        state: 'visible',
        timeout: remaining(),
      });
    }
  } catch (error) {
    if (error?.name === 'TimeoutError') {
      throw new ToolError(`wait failed: condition not met within ${timeoutMs}ms`);
    }
    throw new ToolError('wait failed');
  }
  await validateCurrentPage(key, session);
  return summarize(session.page, OPEN_TEXT_LIMIT);
}

async function toolHover(key, args, session) {
  assertOnlyArguments(args, ['selector']);
  const selector = requireSelector(args?.selector);
  requireSession(session);
  touchSession(key, session);
  try {
    await runActionAndSettle(session.page, () =>
      session.page.hover(selector, { timeout: ACTION_TIMEOUT_MS })
    );
  } catch (error) {
    throw actionToolError(error, 'hover');
  }
  await validateCurrentPage(key, session);
  return summarize(session.page, OPEN_TEXT_LIMIT);
}

async function toolClose(key, session) {
  if (session) await destroySession(key, session);
  return emptySummary();
}

async function dispatchTool(key, name, args) {
  const session = sessions.get(key) || null;
  switch (name) {
    case 'browser_open':
      return toolOpen(key, args);
    case 'browser_read':
      return toolRead(key, args, session);
    case 'browser_click':
      return toolClick(key, args, session);
    case 'browser_type':
      return toolType(key, args, session);
    case 'browser_scroll':
      return toolScroll(key, args, session);
    case 'browser_press':
      return toolPress(key, args, session);
    case 'browser_select':
      return toolSelect(key, args, session);
    case 'browser_wait':
      return toolWait(key, args, session);
    case 'browser_hover':
      return toolHover(key, args, session);
    case 'browser_close':
      return toolClose(key, session);
    default:
      throw new ToolError(`unknown tool: ${String(name).slice(0, 100)}`);
  }
}

async function runTool(key, name, args) {
  const startedAt = Date.now();
  const execution = withBotLock(key, () => dispatchTool(key, name, args));
  try {
    const summary = await withTimeout(execution, TOOL_TIMEOUT_MS, 'tool call timed out after 30s');
    log(`tool=${name} bot=${JSON.stringify(key)} duration=${Date.now() - startedAt}ms ok`);
    return { content: [{ type: 'text', text: JSON.stringify(summary) }] };
  } catch (error) {
    if (error?.timeout) {
      const active = sessions.get(key);
      if (active) await destroySession(key, active).catch(() => {});
    }
    const safe = error instanceof ToolError ? error.message : 'browser operation failed';
    log(`tool=${name} bot=${JSON.stringify(key)} duration=${Date.now() - startedAt}ms error=${JSON.stringify(safe)}`);
    return { content: [{ type: 'text', text: safe }], isError: true };
  }
}

// ---------------------------------------------------------------------------
// MCP tool catalog
// ---------------------------------------------------------------------------

const TOOLS = [
  {
    name: 'browser_open',
    description:
      "Open an http(s) URL in the current Bot's isolated browser page, or navigate the existing page. Only hosts in the worker allowlist are reachable. Returns the page title, URL and visible text.",
    inputSchema: {
      type: 'object',
      properties: {
        url: { type: 'string', description: 'Absolute http(s) URL to open.' },
      },
      required: ['url'],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: true },
  },
  {
    name: 'browser_read',
    description:
      'Return the current page title, URL and visible text. Read-only; cookies, storage and request headers are never exposed.',
    inputSchema: {
      type: 'object',
      properties: {
        max_chars: {
          type: 'integer',
          minimum: 1,
          maximum: 30000,
          description: 'Maximum characters of visible text to return (default 20000, max 30000).',
        },
      },
      additionalProperties: false,
    },
    annotations: { readOnlyHint: true },
  },
  {
    name: 'browser_click',
    description:
      "Click the first element matching a CSS selector in the current Bot's page, then return the new page summary. The zaobot treats this as a write tool and asks for per-call approval.",
    inputSchema: {
      type: 'object',
      properties: {
        selector: { type: 'string', minLength: 1, description: 'CSS selector of the element to click.' },
      },
      required: ['selector'],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: false },
  },
  {
    name: 'browser_type',
    description:
      "Fill a text field matching a CSS selector in the current Bot's page, optionally press Enter to submit, then return the page summary. Text only; no script or advanced actions.",
    inputSchema: {
      type: 'object',
      properties: {
        selector: { type: 'string', minLength: 1, description: 'CSS selector of the input or textarea.' },
        text: { type: 'string', description: 'Text to fill in.' },
        submit: { type: 'boolean', description: 'Press Enter after filling (default false).' },
      },
      required: ['selector', 'text'],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: false },
  },
  {
    name: 'browser_scroll',
    description:
      "Scroll the current Bot's page up or down by a fixed number of wheel steps (120 CSS px each) and return the page summary. Fixed mouse-wheel scrolling only; no script is injected. The zaobot treats this as a write tool and asks for per-call approval.",
    inputSchema: {
      type: 'object',
      properties: {
        direction: {
          type: 'string',
          enum: ['up', 'down'],
          description: 'Scroll direction.',
        },
        amount: {
          type: 'integer',
          minimum: 1,
          maximum: 20,
          default: 3,
          description: 'Number of wheel steps (1-20, default 3).',
        },
      },
      required: ['direction'],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: false },
  },
  {
    name: 'browser_press',
    description:
      "Press one fixed keyboard key in the current Bot's page (Enter, Tab, Escape, Backspace, Delete, arrows, PageUp, PageDown, Home, End) and return the page summary. Only the listed keys are accepted. The zaobot treats this as a write tool and asks for per-call approval.",
    inputSchema: {
      type: 'object',
      properties: {
        key: {
          type: 'string',
          enum: ALLOWED_PRESS_KEYS,
          description: 'Key to press; must be one of the fixed allowed keys.',
        },
      },
      required: ['key'],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: false },
  },
  {
    name: 'browser_select',
    description:
      "Select option values in a <select> element matching a CSS selector in the current Bot's page, then return the page summary. Uses fixed selectOption semantics; no script execution. The zaobot treats this as a write tool and asks for per-call approval.",
    inputSchema: {
      type: 'object',
      properties: {
        selector: {
          type: 'string',
          minLength: 1,
          maxLength: MAX_SELECTOR_CHARS,
          description: 'CSS selector of the select element.',
        },
        values: {
          type: 'array',
          items: { type: 'string', maxLength: SELECT_MAX_VALUE_CHARS },
          minItems: 1,
          maxItems: SELECT_MAX_VALUES,
          description: 'Option values to select (1-20 items, each at most 200 characters).',
        },
      },
      required: ['selector', 'values'],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: false },
  },
  {
    name: 'browser_wait',
    description:
      "Wait until a CSS selector is visible and/or visible text appears in the current Bot's page, then return the page summary. At least one of selector or text is required; when both are given both must be satisfied within one timeout. Read-only: the page is not modified.",
    inputSchema: {
      type: 'object',
      properties: {
        selector: {
          type: 'string',
          minLength: 1,
          maxLength: MAX_SELECTOR_CHARS,
          description: 'Wait until an element matching this CSS selector is visible.',
        },
        text: {
          type: 'string',
          minLength: 1,
          maxLength: MAX_WAIT_TEXT_CHARS,
          description: 'Wait until this text is visible (substring match, whitespace-normalized).',
        },
        timeout_ms: {
          type: 'integer',
          minimum: WAIT_MIN_TIMEOUT_MS,
          maximum: WAIT_MAX_TIMEOUT_MS,
          default: WAIT_DEFAULT_TIMEOUT_MS,
          description: 'Overall timeout in milliseconds (100-10000, default 3000).',
        },
      },
      anyOf: [{ required: ['selector'] }, { required: ['text'] }],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: true },
  },
  {
    name: 'browser_hover',
    description:
      "Move the mouse over the first element matching a CSS selector in the current Bot's page, then return the page summary. Hover can trigger page interactions, so the zaobot treats this as a write tool and asks for per-call approval.",
    inputSchema: {
      type: 'object',
      properties: {
        selector: {
          type: 'string',
          minLength: 1,
          maxLength: MAX_SELECTOR_CHARS,
          description: 'CSS selector of the element to hover.',
        },
      },
      required: ['selector'],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: false },
  },
  {
    name: 'browser_close',
    description: "Close and discard the current Bot's browser context. Idempotent.",
    inputSchema: { type: 'object', properties: {}, additionalProperties: false },
    annotations: { readOnlyHint: true },
  },
];

// ---------------------------------------------------------------------------
// HTTP / JSON-RPC plumbing
// ---------------------------------------------------------------------------

let tokenDigest = null;

function tokenMatches(candidate) {
  if (!tokenDigest || typeof candidate !== 'string' || !candidate) return false;
  const digest = crypto.createHash('sha256').update(candidate).digest();
  return digest.length === tokenDigest.length && crypto.timingSafeEqual(digest, tokenDigest);
}

function authorized(req) {
  const header = req.headers.authorization;
  if (typeof header !== 'string') return false;
  const match = /^Bearer\s+(.+)$/i.exec(header.trim());
  if (!match) return false;
  return tokenMatches(match[1]);
}

function viewerHost(req) {
  if (config.desktop.publicHost) return config.desktop.publicHost;
  const raw = req.headers.host;
  if (typeof raw !== 'string' || !raw.trim()) throw new Error('missing Host header');
  let hostname;
  try {
    hostname = new URL(`http://${raw.trim()}`).hostname;
  } catch {
    throw new Error('invalid Host header');
  }
  // URL.hostname keeps IPv6 brackets ("[::1]"), so the value can be pasted
  // straight into the redirect URL. It is always just a host, never a path.
  if (!hostname) throw new Error('invalid Host header');
  return hostname;
}

function sendJson(res, status, payload, extraHeaders = {}) {
  if (res.writableEnded) return;
  const body = JSON.stringify(payload);
  res.statusCode = status;
  for (const [name, value] of Object.entries(extraHeaders)) res.setHeader(name, value);
  res.setHeader('Content-Type', 'application/json');
  res.setHeader('Cache-Control', 'no-store');
  res.end(body);
}

function readJsonBody(req, limit) {
  return new Promise((resolve, reject) => {
    let size = 0;
    let settled = false;
    const chunks = [];
    req.on('data', (chunk) => {
      if (settled) return;
      size += chunk.length;
      if (size > limit) {
        settled = true;
        const error = new Error('request body too large');
        error.code = 'BODY_TOO_LARGE';
        reject(error);
        return;
      }
      chunks.push(chunk);
    });
    req.on('end', () => {
      if (settled) return;
      settled = true;
      try {
        resolve(JSON.parse(Buffer.concat(chunks).toString('utf8')));
      } catch {
        const error = new Error('invalid JSON');
        error.code = 'INVALID_JSON';
        reject(error);
      }
    });
    req.on('error', (error) => {
      if (settled) return;
      settled = true;
      reject(error);
    });
  });
}

async function handleRequest(req, res) {
  let parsedUrl;
  try {
    parsedUrl = new URL(req.url || '/', 'http://localhost');
  } catch {
    return sendJson(res, 400, { error: 'bad request' });
  }
  const pathname = parsedUrl.pathname;

  if (pathname === '/health') {
    if (req.method !== 'GET') {
      res.setHeader('Allow', 'GET');
      return sendJson(res, 405, { error: 'method not allowed' });
    }
    if (!authorized(req)) {
      res.setHeader('WWW-Authenticate', 'Bearer');
      return sendJson(res, 401, { error: 'unauthorized' });
    }
    const health = {
      status: 'ok',
      version: VERSION,
      allowedHosts: config.allowedHosts,
      activeContexts: sessions.size,
      desktop: Boolean(config.desktop),
    };
    if (config.desktop) {
      health.display = config.desktop.display;
      health.vncPort = config.desktop.vncPort;
      health.viewer = '/viewer';
    }
    return sendJson(res, 200, health);
  }

  if (pathname === '/viewer') {
    if (req.method !== 'GET') {
      res.setHeader('Allow', 'GET');
      return sendJson(res, 405, { error: 'method not allowed' });
    }
    if (!config.desktop) {
      return sendJson(res, 404, { error: 'desktop mode is not enabled' });
    }
    // Browsers cannot attach an Authorization header on a plain navigation, so
    // a query token is accepted for this route only. Bearer still works.
    const queryToken = parsedUrl.searchParams.get('token');
    if (!authorized(req) && !tokenMatches(queryToken)) {
      res.setHeader('WWW-Authenticate', 'Bearer');
      return sendJson(res, 401, { error: 'unauthorized' });
    }
    let host;
    try {
      host = viewerHost(req);
    } catch {
      return sendJson(res, 400, { error: 'invalid Host header' });
    }
    res.statusCode = 302;
    res.setHeader(
      'Location',
      `http://${host}:${config.desktop.vncPort}/vnc.html?autoconnect=1&resize=scale`
    );
    res.setHeader('Cache-Control', 'no-store');
    res.end();
    return;
  }

  if (pathname !== '/mcp') return sendJson(res, 404, { error: 'not found' });

  if (req.method !== 'POST') {
    res.setHeader('Allow', 'POST');
    return sendJson(res, 405, {
      jsonrpc: '2.0',
      error: { code: -32600, message: 'method not allowed; use POST /mcp' },
      id: null,
    });
  }

  if (!authorized(req)) {
    res.setHeader('WWW-Authenticate', 'Bearer');
    return sendJson(res, 401, {
      jsonrpc: '2.0',
      error: { code: -32001, message: 'unauthorized' },
      id: null,
    });
  }

  const contentType = String(req.headers['content-type'] || '')
    .split(';')[0]
    .trim()
    .toLowerCase();
  if (contentType !== 'application/json') {
    return sendJson(res, 415, {
      jsonrpc: '2.0',
      error: { code: -32600, message: 'Content-Type must be application/json' },
      id: null,
    });
  }

  let message;
  try {
    message = await readJsonBody(req, MAX_BODY_BYTES);
  } catch (error) {
    if (error?.code === 'BODY_TOO_LARGE') {
      res.setHeader('Connection', 'close');
      res.on('finish', () => {
        try {
          req.destroy();
        } catch {
          // ignore
        }
      });
      return sendJson(res, 413, {
        jsonrpc: '2.0',
        error: { code: -32600, message: 'request body too large (max 1 MiB)' },
        id: null,
      });
    }
    return sendJson(res, 400, {
      jsonrpc: '2.0',
      error: { code: -32700, message: 'parse error' },
      id: null,
    });
  }

  if (Array.isArray(message)) {
    return sendJson(res, 400, {
      jsonrpc: '2.0',
      error: { code: -32600, message: 'JSON-RPC batches are not supported' },
      id: null,
    });
  }
  if (!message || typeof message !== 'object' || message.jsonrpc !== '2.0' || typeof message.method !== 'string') {
    return sendJson(res, 400, {
      jsonrpc: '2.0',
      error: { code: -32600, message: 'invalid request' },
      id: message && typeof message === 'object' && 'id' in message ? message.id : null,
    });
  }

  // Notifications (notifications/initialized and friends) always get an empty
  // 202, including for unknown notification methods.
  if (message.method.startsWith('notifications/') || !Object.prototype.hasOwnProperty.call(message, 'id')) {
    res.statusCode = 202;
    res.end();
    return;
  }

  const id = message.id;

  if (message.method === 'initialize') {
    return sendJson(
      res,
      200,
      {
        jsonrpc: '2.0',
        id,
        result: {
          protocolVersion: PROTOCOL_VERSION,
          capabilities: { tools: {} },
          serverInfo: { name: SERVER_NAME, version: VERSION },
        },
      },
      { 'Mcp-Session-Id': crypto.randomUUID() }
    );
  }

  if (message.method === 'ping') {
    return sendJson(res, 200, { jsonrpc: '2.0', id, result: {} });
  }

  if (message.method === 'tools/list') {
    return sendJson(res, 200, { jsonrpc: '2.0', id, result: { tools: TOOLS } });
  }

  if (message.method === 'tools/call') {
    const params = message.params;
    if (!params || typeof params !== 'object' || typeof params.name !== 'string' || !params.name) {
      return sendJson(res, 200, {
        jsonrpc: '2.0',
        id,
        result: {
          content: [{ type: 'text', text: 'invalid tools/call params: name is required' }],
          isError: true,
        },
      });
    }
    if (
      params.arguments !== undefined &&
      (params.arguments === null || typeof params.arguments !== 'object' || Array.isArray(params.arguments))
    ) {
      return sendJson(res, 200, {
        jsonrpc: '2.0',
        id,
        result: {
          content: [{ type: 'text', text: 'invalid tools/call params: arguments must be an object' }],
          isError: true,
        },
      });
    }
    const result = await runTool(botKeyFrom(req), params.name, params.arguments || {});
    return sendJson(res, 200, { jsonrpc: '2.0', id, result });
  }

  return sendJson(res, 200, {
    jsonrpc: '2.0',
    id,
    error: { code: -32601, message: 'method not found' },
  });
}

const server = http.createServer((req, res) => {
  handleRequest(req, res).catch((error) => {
    log(`request-error ${String(error?.message || error).slice(0, 300)}`);
    if (!res.writableEnded) {
      sendJson(res, 500, {
        jsonrpc: '2.0',
        error: { code: -32603, message: 'internal error' },
        id: null,
      });
    }
  });
});
server.requestTimeout = 30_000;
server.headersTimeout = 10_000;
server.keepAliveTimeout = 5_000;

async function shutdown(signal) {
  if (shuttingDown) return;
  shuttingDown = true;
  log(`received ${signal}; shutting down`);
  const force = setTimeout(() => process.exit(0), config?.desktop ? 15_000 : 5_000);
  force.unref?.();
  try {
    server.close();
  } catch {
    // ignore
  }
  await Promise.allSettled([...sessions].map(([key, session]) => destroySession(key, session)));
  await closeBrowserQuietly();
  await stopDesktopStack();
  process.exit(0);
}

for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
  process.on(signal, () => {
    shutdown(signal).catch(() => process.exit(1));
  });
}

process.on('unhandledRejection', (error) => {
  log(`unhandled-rejection ${String(error?.message || error).slice(0, 300)}`);
});

process.on('uncaughtException', (error) => {
  log(`uncaught-exception ${String(error?.message || error).slice(0, 300)}`);
  if (config?.desktop) {
    desktopFail(`uncaught exception: ${String(error?.message || error).slice(0, 200)}`);
  } else {
    process.exit(1);
  }
});

async function main() {
  config = loadConfig(process.env);
  tokenDigest = crypto.createHash('sha256').update(config.token).digest();

  if (config.desktop) {
    try {
      await startDesktop();
    } catch (error) {
      log(`desktop startup failed: ${String(error?.message || error).slice(0, 300)}`);
      if (desktopState.failurePromise) {
        await desktopState.failurePromise.catch(() => {});
      } else {
        await closeBrowserQuietly();
        await stopDesktopStack();
      }
      log('desktop mode did not start; exiting');
      process.exit(1);
    }
  }

  server.listen(config.port, config.bind, () => {
    const address = server.address();
    const actualPort = address && typeof address === 'object' ? address.port : config.port;
    log(
      `listening on http://${config.bind}:${actualPort} version=${VERSION} allowedHosts=${JSON.stringify(
        config.allowedHosts
      )} sandbox=${config.noSandbox ? 'disabled' : 'enabled'} desktop=${config.desktop ? 'on' : 'off'}`
    );
    if (!config.allowedHosts.length) {
      log('warning: BROWSER_ALLOWED_HOSTS is empty; every browser_open/navigation will be rejected');
    }
    if (config.privateHosts.size) {
      log(
        `warning: BROWSER_ALLOW_PRIVATE_HOSTS exempts ${config.privateHosts.size} host(s) from loopback/private address blocking; only use with trusted hosts`
      );
    }
    if (config.token.length < 16) {
      log('warning: BROWSER_TOKEN is short; use a long random token');
    }
    if (config.desktop) {
      log(`desktop viewer: /viewer (noVNC on ${config.desktop.vncBind}:${config.desktop.vncPort})`);
    }
  });

  server.on('error', (error) => {
    console.error(`[zao-browser-worker] server error: ${String(error?.message || error)}`);
    process.exit(1);
  });
}

main().catch((error) => {
  console.error(`[zao-browser-worker] fatal: ${String(error?.message || error).slice(0, 300)}`);
  process.exit(1);
});
