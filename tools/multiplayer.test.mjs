import assert from 'node:assert/strict';
import { webcrypto } from 'node:crypto';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

test('gateway login waits for the renderer and preserves the wasm hello', () => {
  const pending = [], opened = [], values = new Map(), api = {};
  class Socket {
    static OPEN = 1;
    readyState = 1;
    bufferedAmount = 0;
    sent = [];
    constructor(url) { this.url = url; opened.push(this); }
    send(data) { this.sent.push(data); }
    close() { this.readyState = 3; }
  }
  runInNewContext(readFileSync(new URL('../web/multiplayer.js', import.meta.url), 'utf8'), {
    window: api, URL, URLSearchParams, Uint8Array, ArrayBuffer, WebSocket: Socket,
    location: { search: '?server=127.0.0.1' }, crypto: webcrypto, atob, btoa,
    localStorage: { getItem: k => values.get(k) ?? null, setItem: (k,v) => values.set(k,v) },
    setTimeout: (fn, delay) => { if (!delay) pending.push(fn); }, clearTimeout() {},
  });
  const hello = Uint8Array.of(2, 0, 0, 0, 33);
  const id = api.weftConnect(api.weftDirectJoin(), hello);
  assert.equal(api.weftDirectJoin(), undefined);
  assert.equal(api.weftSocketState(id), 0);
  assert.equal(opened.length, 0);
  hello.fill(0);
  pending.shift()();
  const socket = opened[0];
  assert.equal(socket.url, 'ws://127.0.0.1:27183/');
  socket.onopen();
  assert.equal(socket.sent[0].length, 32);
  assert.equal(socket.sent[1][4], 33);
  socket.onmessage({ data: new ArrayBuffer(4) });
  assert.equal(api.weftReceive(id).length, 4);
  assert.equal(api.weftReceive(id), undefined);
  api.weftClose(id);
  const cancelled = api.weftConnect('example.org', hello);
  api.weftClose(cancelled);
  pending.shift()();
  assert.equal(opened.length, 1);
  assert.throws(() => api.weftConnect('ws://example.org', hello));
  assert.throws(() => api.weftConnect('https://example.org', hello));
});
