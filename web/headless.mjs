// Opens the game in headless Chrome, waits, saves a screenshot of the page and prints what the
// page logged (the game's log goes to the console). Real time, so the GPU can take its time.
//
//   node web/headless.mjs <url> <out.png> [seconds] [chrome]
//
// `chrome` is the browser's path (Chrome Beta on Windows by default, or the CHROME variable).
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const [url, out, seconds = '45', chrome = process.env.CHROME || 'C:\\Program Files\\Google\\Chrome Beta\\Application\\chrome.exe'] =
  process.argv.slice(2);
if (!url || !out) {
  console.error('usage: node web/headless.mjs <url> <out.png> [seconds] [chrome]');
  process.exit(2);
}
const port = 9400 + Math.floor(Math.random() * 400);
const profile = join(tmpdir(), 'weft-headless', String(port));
mkdirSync(profile, { recursive: true });
const browser = spawn(
  chrome,
  ['--headless=new', `--remote-debugging-port=${port}`, `--user-data-dir=${profile}`, '--no-first-run', '--disable-gpu-sandbox',
    '--enable-unsafe-webgpu', '--ignore-gpu-blocklist', '--window-size=1280,800', 'about:blank'],
  { stdio: 'ignore' },
);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function page() {
  for (let i = 0; i < 60; i++) {
    try {
      const pages = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
      const p = pages.find((p) => p.type === 'page');
      if (p) return p;
    } catch {
      // Not up yet.
    }
    await sleep(500);
  }
  throw new Error('the browser did not start');
}

const logs = [];
try {
  const target = await page();
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((ok, no) => {
    ws.onopen = ok;
    ws.onerror = () => no(new Error('no connection to the page'));
  });
  let id = 0;
  const send = (method, params = {}) =>
    new Promise((ok, no) => {
      const mine = ++id;
      const listen = (event) => {
        const data = JSON.parse(event.data);
        if (data.id === mine) {
          ws.removeEventListener('message', listen);
          data.error ? no(new Error(data.error.message)) : ok(data.result);
        }
      };
      ws.addEventListener('message', listen);
      ws.send(JSON.stringify({ id: mine, method, params }));
    });
  ws.addEventListener('message', (event) => {
    const data = JSON.parse(event.data);
    if (data.method === 'Runtime.consoleAPICalled') {
      logs.push(data.params.args.map((a) => a.value ?? a.description ?? '').join(' '));
    } else if (data.method === 'Runtime.exceptionThrown') {
      logs.push(`exception: ${data.params.exceptionDetails.text} ${data.params.exceptionDetails.exception?.description ?? ''}`);
    }
  });
  await send('Runtime.enable');
  await send('Page.enable');
  // `STORAGE=<json>` (an object of file key to text) is put in the page's storage before the
  // game loads, where it keeps what it wrote: `{"weft:weft/config/core.txt": "terrain_check = true\n"}`.
  if (process.env.STORAGE) {
    const items = process.env.STORAGE;
    await send('Page.addScriptToEvaluateOnNewDocument', {
      source: `try { for (const [k, v] of Object.entries(${items})) localStorage.setItem(k, v); } catch (e) {}`,
    });
  }
  // `PERMS=1`: the clipboard's leave, which a page needs to read it headlessly.
  if (process.env.PERMS) {
    await send('Emulation.setFocusEmulationEnabled', { enabled: true }).catch(() => {});
    await send('Browser.grantPermissions', { origin: new URL(url).origin, permissions: ['clipboardReadWrite', 'clipboardSanitizedWrite'] }).catch(() => {});
  }
  await send('Page.navigate', { url });
  // `CLICK=x,y` (after `CLICKS=seconds` from the start) clicks there, as a person would.
  const click = process.env.CLICK && process.env.CLICK.split(',').map(Number);
  // `KEY=<key>[@<seconds>]` presses a key as a person would, at that many seconds from the start
  // (12 by default): `e` the inventory, `f3` the debug screen, `t` the chat, `f5` the third person.
  if (process.env.KEY) {
    const [key, at = '12'] = process.env.KEY.split('@');
    const keys = { e: ['e', 'KeyE', 69], t: ['t', 'KeyT', 84], f3: ['F3', 'F3', 114], f5: ['F5', 'F5', 116], escape: ['Escape', 'Escape', 27] };
    const [name, code, vk] = keys[key.toLowerCase()] || [key, key.length === 1 ? `Key${key.toUpperCase()}` : key, 0];
    await sleep(Number(at) * 1000);
    for (const type of ['keyDown', 'keyUp']) {
      await send('Input.dispatchKeyEvent', { type, key: name, code, windowsVirtualKeyCode: vk || undefined, nativeVirtualKeyCode: vk || undefined, text: name.length === 1 ? name : undefined, unmodifiedText: name.length === 1 ? name : undefined });
    }
  }
  if (process.env.HOVER) {
    // Just move the pointer there: the menu highlights what it hovers.
    const [x, y] = process.env.HOVER.split(',').map(Number);
    await sleep(Number(process.env.CLICKS || 12) * 1000);
    await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    await sleep(1500);
    await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: x + 1, y: y + 1 });
  }
  if (click) {
    await sleep(Number(process.env.CLICKS || 12) * 1000);
    for (const type of ['mouseMoved', 'mousePressed', 'mouseReleased']) {
      await send('Input.dispatchMouseEvent', { type, x: click[0], y: click[1], button: 'left', clickCount: 1 });
    }
  }
  // `PAINT=<css>` (a `body { ... }` rule) tells a transparent canvas from one a capture can't see.
  if (process.env.PAINT || process.env.EVAL) {
    await send('Runtime.evaluate', {
      expression: `(async () => { for (let i = 0; i < 200; i++) { const s = document.getElementById('status'); if (s) { const c = document.createElement('style'); c.textContent = ${JSON.stringify(process.env.PAINT || '')}; document.head.appendChild(c); ${process.env.EVAL || ''} return; } await new Promise(r => setTimeout(r, 100)); } })()`,
      awaitPromise: true,
    });
  }
  if (process.env.REPORT) {
    // Printed at the end: `REPORT=<expression>`, for what the page saw of the input.
    process.env.REPORT = process.env.REPORT;
  }
  await sleep(Number(seconds) * 1000);
  const shot = await send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(out, Buffer.from(shot.data, 'base64'));
  const title = await send('Runtime.evaluate', { expression: 'document.querySelector("canvas") ? document.querySelector("canvas").width + "x" + document.querySelector("canvas").height + " " + (document.getElementById("status") || {textContent: ""}).textContent : "no canvas"', returnByValue: true });
  console.log(`saved ${out}; canvas/status: ${title.result.value}`);
  if (process.env.REPORT) {
    const report = await send('Runtime.evaluate', { expression: process.env.REPORT, returnByValue: true });
    console.log(`report: ${JSON.stringify(report.result.value)}`);
  }
} finally {
  browser.kill();
}
const text = logs.join('\n');
// A panic's stack names the Rust functions by symbol: printed in full, once per panic.
for (const message of logs.filter((m) => /panicked at/.test(m)).slice(0, 2)) {
  const frames = message
    .split('\n')
    .filter((line) => /^\s+at .*\.wasm/.test(line))
    .map((line) => line.replace(/^\s+at /, '').replace(/ \(http:\/\/127\.0\.0\.1:\d+\/pkg\//, ' ('))
    .filter((line) => !/wbg_|__wbg|js:|\.js\b/.test(line))
    .slice(0, 40);
  console.log('\nPANIC STACK (Rust frames):\n  ' + frames.join('\n  '));
}
// The game's log lines: what the engine did, without the per-frame chatter.
const lines = text.split('\n').filter((l) => !/hitbox|favicon|powerPreference/.test(l));
console.log(lines.slice(0, 60).map((l) => l.slice(0, 420)).join('\n'));
const errors = lines.filter((l) => /ERROR|Validation|panicked|unreachable|exception/.test(l));
console.log(`\n${errors.length} error lines`);
const norm = (l) => l.replace(/^\s*[\d.]+\s+/, '').replace(/\s+/g, ' ').slice(0, 200);
for (const kind of new Set(errors.map(norm))) {
  console.log(`  ${errors.filter((l) => norm(l) === kind).length}x ${kind}`);
}
// `SHOW=<regex>`: also the lines matching it, each kind once with its count.
if (process.env.SHOW) {
  const re = new RegExp(process.env.SHOW);
  const shown = lines.filter((l) => re.test(l));
  console.log(`\n${shown.length} lines match SHOW`);
  for (const kind of new Set(shown.map(norm))) console.log(`  ${shown.filter((l) => norm(l) === kind).length}x ${kind}`);
}
if (!existsSync(out)) process.exit(1);
