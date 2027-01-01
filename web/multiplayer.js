// One binary WebSocket message per Weft frame. Rust owns the game codec.
let next = 1;
const sockets = new Map();
const query = new URLSearchParams(location.search);
let direct = query.has('world') ? null : query.get('server');
window.weftDirectJoin = () => {
  const address = direct;
  direct = null;
  return address || undefined;
};

function gateway(address) {
  if (!address || /[;\s]/.test(address)) throw 'Enter a WebSocket gateway address, not an iroh ticket.';
  const explicit = /^wss?:\/\//i.test(address);
  if (!explicit && address.includes('://')) throw 'Use ws:// or wss:// for WebSocket gateways.';
  let url;
  try {
    url = new URL(explicit ? address : `wss://${address}`);
  } catch {
    throw 'Invalid WebSocket address';
  }
  if (url.username || url.password || url.search || url.hash) throw 'Use a gateway URL without credentials or query parameters.';
  const local = ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname);
  if (!explicit && local) url.protocol = 'ws:';
  if (!explicit && !url.port && local) url.port = '27183';
  if (url.protocol === 'ws:' && !local) throw 'Use wss:// for remote servers.';
  return url.href;
}

function credential(url) {
  const key = `notWeft:gateway:${url}`;
  let value = localStorage.getItem(key);
  if (value === null) {
    value = btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(32))));
    localStorage.setItem(key, value);
  }
  const bytes = Uint8Array.from(atob(value), c => c.charCodeAt(0));
  if (bytes.length !== 32) throw 'Invalid saved gateway identity';
  return bytes;
}

window.weftConnect = (address, hello) => {
  const url = gateway(address);
  const token = credential(url);
  const first = hello.slice();
  const id = next++;
  const s = { socket: null, queue: [], head: 0, bytes: 0, closed: false };
  sockets.set(id, s);
  // Client::new compiles world pipelines synchronously. Don't start the
  // gateway's login timeout until this frame yields to the browser.
  setTimeout(() => {
    if (!sockets.has(id)) return;
    try {
      openSocket(s, url, token, first);
    } catch (error) {
      s.closed = true;
      console.error('Cannot open Weft WebSocket', error);
    }
  }, 0);
  return id;
};

function openSocket(s, url, token, first) {
  const socket = s.socket = new WebSocket(url);
  socket.binaryType = 'arraybuffer';
  const timer = setTimeout(() => socket.close(), 30000);
  socket.onopen = () => {
    socket.send(token);
    socket.send(first);
  };
  socket.onmessage = ({ data }) => {
    clearTimeout(timer);
    if (!(data instanceof ArrayBuffer) || data.byteLength < 4 ||
        s.bytes + data.byteLength > 96 * 1024 * 1024 || s.queue.length - s.head >= 65536) {
      socket.close(4001, 'Invalid or excessive data');
      return;
    }
    s.bytes += data.byteLength;
    s.queue.push(new Uint8Array(data));
  };
  socket.onclose = ({ code }) => {
    clearTimeout(timer);
    s.closed = true;
    console.info(`Weft WebSocket closed (${code})`);
  };
}

window.weftReceive = id => {
  const s = sockets.get(id);
  if (!s || s.head === s.queue.length) return undefined;
  const data = s.queue[s.head];
  s.queue[s.head++] = null;
  s.bytes -= data.byteLength;
  if (s.head >= 512 || s.head === s.queue.length) {
    s.queue = s.queue.slice(s.head);
    s.head = 0;
  }
  return data;
};
window.weftSocketState = id => {
  const s = sockets.get(id);
  if (!s || s.closed) return s?.bytes ? 0 : -1;
  return s.socket?.readyState === WebSocket.OPEN && s.socket.bufferedAmount < 1048576 ? 1 : 0;
};
window.weftSend = (id, bytes) => {
  const socket = sockets.get(id)?.socket;
  if (socket?.readyState !== WebSocket.OPEN) return false;
  socket.send(bytes);
  return true;
};
window.weftClose = id => {
  sockets.get(id)?.socket?.close();
  sockets.delete(id);
};
