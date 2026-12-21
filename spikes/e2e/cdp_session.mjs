#!/usr/bin/env node
/**
 * Persistent CDP session driver for the e2e UI flow (replaces the retired
 * bsk bridge). Talks Chrome DevTools Protocol over one WebSocket to ONE page
 * target of the headed ego lite browser on gs-mac (reached through an SSH
 * port forward, e.g. http://127.0.0.1:19223 -> gs-mac:9223).
 *
 * Protocol: newline-delimited JSON on stdin
 *   -> {"id":1,"op":"navigate","url":"http://..."}
 *   -> {"id":2,"op":"eval","expression":"...","awaitPromise":true}
 *   -> {"id":3,"op":"shot","path":"/abs/x.png"}
 *   -> {"id":4,"op":"window","width":1440,"height":900}
 *   -> {"id":5,"op":"console"}
 *   -> {"id":6,"op":"dom","maxLen":4000}
 *   -> {"id":0,"op":"close"}
 * Responses: one JSON line each  {"id":n,"ok":true,"result":...} | {"id":n,"ok":false,"error":"..."}
 * Notices (load/navigation):     {"notice":"load","url":"..."} / {"notice":"ws-closed"}
 *
 * stdlib only (node >= 22 global WebSocket/fetch).
 */

import { writeFileSync, mkdirSync } from 'node:fs';
import { dirname } from 'node:path';
import * as readline from 'node:readline';

function arg(name, fallback) {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 ? process.argv[i + 1] : fallback;
}

const CDP_HTTP = arg('cdp', 'http://127.0.0.1:19223');
const WANT_URL = arg('url', ''); // reuse an existing page target with this url prefix when present

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function listTargets() {
  const res = await fetch(`${CDP_HTTP}/json/list`);
  if (!res.ok) throw new Error(`GET /json/list -> HTTP ${res.status}`);
  return res.json();
}

async function newTab(url) {
  // Chrome >=111 requires PUT for /json/new
  const suffix = url ? encodeURIComponent(url) : 'about:blank';
  let res = await fetch(`${CDP_HTTP}/json/new?${suffix}`, { method: 'PUT' });
  if (res.status === 405) res = await fetch(`${CDP_HTTP}/json/new?${suffix}`);
  if (!res.ok) throw new Error(`PUT /json/new -> HTTP ${res.status}`);
  return res.json();
}

function pickTarget(targets) {
  const pages = targets.filter((t) => t.type === 'page');
  if (WANT_URL) return pages.find((t) => t.url.startsWith(WANT_URL)); // miss -> caller opens a fresh tab
  return pages[0];
}

const conn = { ws: null, nextId: 1, pending: new Map(), events: [], consoleBuf: [], exceptions: [] };

function send(method, params = {}, sessionId) {
  const id = conn.nextId++;
  const msg = { id, method, params };
  if (sessionId) msg.sessionId = sessionId;
  return new Promise((resolve, reject) => {
    conn.pending.set(id, { resolve, reject, method });
    conn.ws.send(JSON.stringify(msg));
  });
}

function reply(out) {
  process.stdout.write(JSON.stringify(out) + '\n');
}

let currentUrl = '';

async function main() {
  const targets = await listTargets();
  let target = pickTarget(targets);
  if (!target) target = await newTab(null);
  conn.ws = new WebSocket(target.webSocketDebuggerUrl);
  conn.ws.addEventListener('error', (e) => reply({ notice: 'ws-error', error: String(e.message || e) }));
  conn.ws.addEventListener('close', () => reply({ notice: 'ws-closed' }));
  await new Promise((resolve, reject) => {
    conn.ws.addEventListener('open', resolve, { once: true });
    conn.ws.addEventListener('error', reject, { once: true });
  });

  conn.ws.addEventListener('message', (raw) => {
    let msg;
    try { msg = JSON.parse(raw.data); } catch { return; }
    if (msg.id && conn.pending.has(msg.id)) {
      const p = conn.pending.get(msg.id);
      conn.pending.delete(msg.id);
      if (msg.error) p.reject(new Error(`${p.method}: ${msg.error.message || JSON.stringify(msg.error)}`));
      else p.resolve(msg.result);
      return;
    }
    if (msg.method === 'Page.loadEventFired') reply({ notice: 'load', url: currentUrl });
    if (msg.method === 'Runtime.consoleAPICalled' && msg.params) {
      const text = (msg.params.args || []).map((a) => a.value !== undefined ? String(a.value) : (a.description || a.type)).join(' ');
      conn.consoleBuf.push({ type: msg.params.type, text: text.slice(0, 500) });
      if (conn.consoleBuf.length > 300) conn.consoleBuf.shift();
    }
    if (msg.method === 'Runtime.exceptionThrown' && msg.params) {
      const d = msg.params.exceptionDetails || {};
      conn.exceptions.push(String(d.exception?.description || d.text || 'exception').slice(0, 500));
      if (conn.exceptions.length > 100) conn.exceptions.shift();
    }
  });

  await send('Page.enable');
  await send('Runtime.enable');
  const info = await send('Runtime.evaluate', { expression: 'location.href', returnByValue: true });
  currentUrl = info?.result?.value || target.url;

  reply({ notice: 'ready', targetId: target.id, url: currentUrl });

  // ---------------- command loop ----------------
  const rl = readline.createInterface({ input: process.stdin, terminal: false });
  rl.on('line', (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let cmd;
    try { cmd = JSON.parse(trimmed); } catch (e) { reply({ id: -1, ok: false, error: `bad json: ${e.message}` }); return; }
    handle(cmd).then(
      (result) => reply({ id: cmd.id, ok: true, result }),
      (error) => reply({ id: cmd.id, ok: false, error: String(error.message || error) }),
    );
  });
  rl.on('close', () => { try { conn.ws.close(); } catch {} setTimeout(() => process.exit(0), 150); });
}

async function handle(cmd) {
  switch (cmd.op) {
    case 'navigate': {
      const done = waitForLoad(30000);
      await send('Page.navigate', { url: cmd.url });
      currentUrl = cmd.url;
      await done; // resolves even on timeout (flagged)
      await sleep(cmd.settleMs ?? 1200); // SPA hydration settle
      const info = await send('Runtime.evaluate', { expression: 'location.href+"|"+document.readyState', returnByValue: true });
      return { url: info?.result?.value ?? '' };
    }
    case 'eval': {
      const r = await send('Runtime.evaluate', {
        expression: cmd.expression,
        returnByValue: true,
        awaitPromise: Boolean(cmd.awaitPromise),
        timeout: cmd.timeoutMs ?? 20000,
      });
      if (r?.exceptionDetails) {
        const d = r.exceptionDetails;
        throw new Error(`eval exception: ${d.exception?.description || d.text || 'unknown'}`);
      }
      return { value: r?.result?.value, type: r?.result?.type };
    }
    case 'shot': {
      const shot = await send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
      if (!shot?.data) throw new Error('captureScreenshot returned no data');
      mkdirSync(dirname(cmd.path), { recursive: true });
      writeFileSync(cmd.path, Buffer.from(shot.data, 'base64'));
      return { path: cmd.path, bytes: Buffer.from(shot.data, 'base64').length };
    }
    case 'window': {
      try {
        const w = await send('Browser.getWindowForTarget', {});
        await send('Browser.setWindowBounds', {
          windowId: w.windowId,
          bounds: { width: cmd.width ?? 1440, height: cmd.height ?? 900, windowState: 'normal' },
        });
        return { windowId: w.windowId };
      } catch (e) {
        return { skipped: String(e.message) }; // default window size is fine
      }
    }
    case 'type': {
      // Real keyboard-ish input into the focused element (works with React
      // controlled components where synthetic value-set + input event fails).
      await send('Input.insertText', { text: String(cmd.text ?? '') });
      return { typed: String(cmd.text ?? '').length };
    }
    case 'key': {
      const keyCode = cmd.keyCode ?? (cmd.key === 'Enter' ? 13 : 0);
      const base = { key: cmd.key, code: cmd.code ?? cmd.key,
                     windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode };
      if (cmd.key === 'Enter') base.text = '\r';
      await send('Input.dispatchKeyEvent', { type: 'keyDown', ...base });
      if (keyCode && cmd.key !== 'Escape') await send('Input.dispatchKeyEvent', { type: 'char', ...base, key: cmd.key });
      await send('Input.dispatchKeyEvent', { type: 'keyUp', ...base });
      return { key: cmd.key };
    }
    case 'clickxy': {
      // Real mouse press/release at viewport coordinates.
      const { x, y } = cmd;
      for (const type of ['mousePressed', 'mouseReleased']) {
        await send('Input.dispatchMouseEvent', {
          type, x, y, button: 'left', clickCount: 1,
        });
      }
      return { x, y };
    }
    case 'console':
      return { console: conn.consoleBuf, exceptions: conn.exceptions };
    case 'dom': {
      const r = await send('Runtime.evaluate', {
        expression: `(document.documentElement.outerHTML||'').slice(0,${cmd.maxLen ?? 4000})`,
        returnByValue: true,
      });
      return { html: r?.result?.value ?? '' };
    }
    case 'close':
      setTimeout(() => process.exit(0), 50);
      return { bye: true };
    default:
      throw new Error(`unknown op ${cmd.op}`);
  }
}

function waitForLoad(timeoutMs) {
  return new Promise((resolve) => {
    const onMsg = (raw) => {
      try {
        const msg = JSON.parse(raw.data);
        if (msg.method === 'Page.loadEventFired') { cleanup(); resolve({ loaded: true }); }
      } catch {}
    };
    const timer = setTimeout(() => { cleanup(); resolve({ loaded: false, timeout: true }); }, timeoutMs);
    function cleanup() {
      clearTimeout(timer);
      conn.ws.removeEventListener('message', onMsg);
    }
    conn.ws.addEventListener('message', onMsg);
  });
}

main().catch((e) => { reply({ notice: 'fatal', error: String(e.message || e) }); process.exit(2); });
