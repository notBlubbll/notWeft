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
  await send('Page.navigate', { url });
  // `PAINT=<css>` (a `body { ... }` rule) tells a transparent canvas from one a capture can't see.
  if (process.env.PAINT) {
    await send('Runtime.evaluate', {
      expression: `(async () => { for (let i = 0; i < 200; i++) { const s = document.getElementById('status'); if (s) { s.textContent = 'paint test'; const c = document.createElement('style'); c.textContent = ${JSON.stringify(process.env.PAINT)}; document.head.appendChild(c); return; } await new Promise(r => setTimeout(r, 100)); } })()`,
      awaitPromise: true,
    });
  }
  await sleep(Number(seconds) * 1000);
  const shot = await send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(out, Buffer.from(shot.data, 'base64'));
  const title = await send('Runtime.evaluate', { expression: 'document.querySelector("canvas") ? document.querySelector("canvas").width + "x" + document.querySelector("canvas").height + " " + (document.getElementById("status") || {textContent: ""}).textContent : "no canvas"', returnByValue: true });
  console.log(`saved ${out}; canvas/status: ${title.result.value}`);
} finally {
  browser.kill();
}
const text = logs.join('\n');
// The game's log lines: what the engine did, without the per-frame chatter.
const lines = text.split('\n').filter((l) => !/hitbox|favicon|powerPreference/.test(l));
console.log(lines.slice(0, 60).map((l) => l.slice(0, 200)).join('\n'));
const errors = lines.filter((l) => /ERROR|Validation|panicked|unreachable|exception/.test(l));
console.log(`\n${errors.length} error lines`);
const norm = (l) => l.replace(/^\s*[\d.]+\s+/, '').replace(/\s+/g, ' ').slice(0, 200);
for (const kind of new Set(errors.map(norm))) {
  console.log(`  ${errors.filter((l) => norm(l) === kind).length}x ${kind}`);
}
if (!existsSync(out)) process.exit(1);
