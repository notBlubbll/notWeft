import init, { prepare, start, start_world, mark_settings } from './pkg/weft_web_app.js';

// `?gl=1` starts on WebGL2 even where the browser has WebGPU (to compare, or when its WebGPU fails).
if (/[?&]gl=1(&|$)/.test(location.search)) {
  try {
    Object.defineProperty(Navigator.prototype, 'gpu', { get: () => undefined, configurable: true });
  } catch (_) {
    // The browser doesn't let the page hide it: WebGPU it is.
  }
}

const overlay = document.getElementById('overlay');
const play = document.getElementById('play');
const status = document.getElementById('status');
const host = document.getElementById('game');

let started = false;

function showStatus(text) {
  status.textContent = text;
}

function gameCanvas() {
  return host.querySelector('canvas') || document.querySelector('canvas');
}

// Typing by the key's position. A browser names each key from its own idea of the keyboard
// layout, which can differ from the one the window types with on a machine with several layouts:
// a key then comes out as another character (`:` as `Ü`). With `?keys=us` or `?keys=de` the page
// names each key itself, from where it is on the keyboard, and the game gets that character.
// Each entry is [as typed, with Shift].
const KEY_POSITIONS = {
  us: {
    Backquote: '`~', Digit1: '1!', Digit2: '2@', Digit3: '3#', Digit4: '4$', Digit5: '5%', Digit6: '6^',
    Digit7: '7&', Digit8: '8*', Digit9: '9(', Digit0: '0)', Minus: '-_', Equal: '=+',
    BracketLeft: '[{', BracketRight: ']}', Backslash: '\\|', IntlBackslash: '\\|', Semicolon: ';:',
    Quote: '\'"', Comma: ',<', Period: '.>', Slash: '/?',
  },
  de: {
    Backquote: '^°', Digit1: '1!', Digit2: '2"', Digit3: '3§', Digit4: '4$', Digit5: '5%', Digit6: '6&',
    Digit7: '7/', Digit8: '8(', Digit9: '9)', Digit0: '0=', Minus: 'ß?', Equal: '´`',
    BracketLeft: 'üÜ', BracketRight: '+*', Backslash: '#\'', IntlBackslash: '<>', Semicolon: 'öÖ',
    Quote: 'äÄ', Comma: ',;', Period: '.:', Slash: '-_',
  },
};

// The character of the key `event` pressed, typed on a `layout` keyboard; `undefined` for a key
// the game names itself (Enter, Tab, the arrow keys, the numeric pad).
function characterAt(layout, event) {
  const letter = /^Key([A-Z])$/.exec(event.code);
  const pair = letter ? null : KEY_POSITIONS[layout][event.code];
  if (!letter && !pair) return undefined;
  // German keyboards have Z where others have Y.
  const lower = letter ? (layout === 'de' ? { Y: 'z', Z: 'y' }[letter[1]] || letter[1] : letter[1]).toLowerCase() : pair[0];
  return event.shiftKey && !event.ctrlKey ? (letter ? lower.toUpperCase() : pair[1]) : lower;
}

function typeByKeyPosition(layout) {
  document.addEventListener('keydown', (event) => {
    // Its own corrections (marked), combinations with Alt (AltGr), Ctrl and Meta, and text being
    // composed go to the game as they are.
    if (event.weftTyped || event.ctrlKey || event.altKey || event.metaKey || event.isComposing) return;
    const text = characterAt(layout, event);
    const canvas = text !== undefined && text !== event.key ? gameCanvas() : null;
    if (!canvas) return;
    event.preventDefault();
    event.stopPropagation();
    const again = new KeyboardEvent('keydown', {
      key: text, code: event.code, location: event.location, repeat: event.repeat,
      shiftKey: event.shiftKey, ctrlKey: event.ctrlKey, altKey: event.altKey, metaKey: event.metaKey,
      bubbles: true, cancelable: true,
    });
    again.weftTyped = true;
    canvas.dispatchEvent(again);
  }, true);
}

const keyLayout = new URLSearchParams(location.search).get('keys');
if (KEY_POSITIONS[keyLayout]) typeByKeyPosition(keyLayout);

// Browsers grant the pointer lock to a page that holds it already or is inside a click; the game
// asks for it when it is played, from its own frame, which is neither. So the page takes the lock
// once, to be granted it later, and gives it straight back so the menu keeps its cursor.
let primed = false;

function primePointerLock(canvas) {
  if (primed || !canvas.requestPointerLock || /[?&]nolock=1(&|$)/.test(location.search)) return;
  const locked = () => {
    document.removeEventListener('pointerlockchange', locked);
    primed = true;
    if (document.pointerLockElement === canvas) document.exitPointerLock();
  };
  document.addEventListener('pointerlockchange', locked);
  try {
    const pending = canvas.requestPointerLock();
    // Browsers that return a promise refuse the lock once the click's gesture has run out, which
    // it has by the time the game has started: the next click on the canvas tries again.
    if (pending && typeof pending.catch === 'function') pending.catch(() => document.removeEventListener('pointerlockchange', locked));
  } catch (_) {
    // Older browsers throw instead.
    document.removeEventListener('pointerlockchange', locked);
  }
}

function focusCanvas() {
  const canvas = gameCanvas();
  if (!canvas) return;
  canvas.setAttribute('tabindex', '0');
  canvas.focus();
  primePointerLock(canvas);
}

play.addEventListener('click', async () => {
  if (started) return;
  started = true;
  play.disabled = true;
  showStatus('Loading...');
  try {
    await init({ module_or_path: './pkg/weft_web_app_bg.wasm' });
    // For tests from the page's console.
    window.weft = { mark_settings };
    showStatus('Waiting for the graphics card...');
    await prepare();
    showStatus('Starting...');
    // `?world=<name>&seed=<n>` skips the menu and opens that world, as `weft --world` does.
    const query = new URLSearchParams(location.search);
    try {
      if (query.get('world')) {
        await start_world(query.get('world'), query.get('seed') || '');
      } else {
        await start();
      }
    } catch (e) {
      // winit's web event loop leaves Rust by throwing a JS exception to keep its handlers;
      // that is control flow, not a failure.
      const message = e && e.message ? e.message : String(e);
      if (!message.includes('Using exceptions for control flow')) {
        throw e;
      }
    }
    overlay.hidden = true;
    showStatus('');
    focusCanvas();
    const canvas = gameCanvas();
    if (canvas) {
      canvas.addEventListener('click', focusCanvas);
      // The game draws at the canvas's pixel size, which winit leaves at the browser's default:
      // keep it at the size the page shows the canvas, on the screen's own scale.
      const fit = () => {
        const scale = window.devicePixelRatio || 1;
        canvas.width = Math.max(1, Math.round(canvas.clientWidth * scale));
        canvas.height = Math.max(1, Math.round(canvas.clientHeight * scale));
      };
      fit();
      new ResizeObserver(fit).observe(canvas);
    }
  } catch (e) {
    started = false;
    play.disabled = false;
    const message = e && e.message ? e.message : String(e);
    showStatus(message);
    console.error(e);
  }
});

// A test or a screenshot can start without a click: open the page with `?auto=1`.
if (/[?&]auto=1(&|$)/.test(location.search)) {
  play.click();
}