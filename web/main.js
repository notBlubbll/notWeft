import init, { prepare, start, start_world, mark_settings, paste, restore_save } from './pkg/weft_web_app.js';
import { mountSaves } from './saves.js';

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

// The layout the browser names keys by, where it has a map of it (Chrome's `navigator.keyboard`):
// `us`, `de`, or `null` for one the page has no table for.
async function browserKeyLayout() {
  try {
    const map = navigator.keyboard ? await navigator.keyboard.getLayoutMap() : null;
    if (!map || typeof map.get !== 'function') return null;
    const label = (code) => (map.get(code) || '').toLowerCase();
    if (label('BracketLeft') === 'ü') return { map, layout: 'de' };
    if (label('Semicolon') === ';' && label('BracketLeft') === '[') return { map, layout: 'us' };
    return { map, layout: null };
  } catch (_) {
    // No map in this browser: its characters are the page's only source.
    return null;
  }
}

// The keyboard the window itself seems to type with, once the browser's characters proved to
// come from another layout: a German-language browser a German keyboard, otherwise the other
// one from the browser's map, an English-language one a US keyboard.
function windowKeyLayout(language, browser) {
  if (language.startsWith('de')) return 'de';
  if (browser && browser.layout) return browser.layout === 'de' ? 'us' : 'de';
  return language.startsWith('en') ? 'us' : null;
}

// `forced`: a layout the page was opened with (`?keys=us`), always typed by. Otherwise the page
// watches the keys as they are typed: an unshifted character key whose character isn't the one
// the browser's own layout gives its position means the browser names keys from a layout the
// window doesn't type with, and from then on the page names them itself.
function typeByKeyPosition(forced) {
  const language = (navigator.language || '').toLowerCase();
  let browser; // undefined until known, null where there is no map
  let wrong = false;
  document.addEventListener('keydown', (event) => {
    // Its own corrections (marked), combinations with Alt (AltGr), Ctrl and Meta, and text being
    // composed go to the game as they are.
    if (event.weftTyped || event.ctrlKey || event.altKey || event.metaKey || event.isComposing) return;
    if (!forced && !wrong && browser && browser.map && !event.shiftKey && event.key.length === 1) {
      const label = browser.map.get(event.code);
      if (label && label.length === 1 && label.toLowerCase() !== event.key.toLowerCase()) wrong = true;
    }
    const layout = forced || (wrong && windowKeyLayout(language, browser));
    const text = layout ? characterAt(layout, event) : undefined;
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
  browserKeyLayout().then((b) => { browser = b; }, () => { browser = null; });
}

const forcedKeys = new URLSearchParams(location.search).get('keys');
typeByKeyPosition(KEY_POSITIONS[forcedKeys] ? forcedKeys : null);

// Pasting: a page reads the system's clipboard only during a gesture, and asynchronously, while
// the game asks for its clipboard as Ctrl+V reaches it. So Ctrl+V is held back, the clipboard is
// read and given to the game, and the key passed on. Where the browser can't read it (no
// permission, no API), the game pastes what was copied in it.
document.addEventListener('keydown', (event) => {
  if (event.weftTyped || !event.ctrlKey || event.altKey || event.metaKey) return;
  const canvas = gameCanvas();
  if (!canvas || event.target !== canvas) return;
  if (event.code !== 'KeyV' && (event.key || '').toLowerCase() !== 'v') return;
  event.stopPropagation();
  const on = () => {
    const next = new KeyboardEvent('keydown', {
      key: event.key, code: event.code, location: event.location, repeat: event.repeat,
      ctrlKey: true, shiftKey: event.shiftKey, altKey: event.altKey, metaKey: event.metaKey,
      bubbles: true, cancelable: true,
    });
    next.weftTyped = true;
    canvas.dispatchEvent(next);
  };
  const read = navigator.clipboard && navigator.clipboard.readText;
  if (!read || !window.weft) return on();
  navigator.clipboard.readText().then((text) => {
    if (text) window.weft.paste(text);
    on();
  }, on);
}, true);

// What the game copied in a text field goes to the system's clipboard too.
window.addEventListener('weft-copy', (event) => {
  const write = navigator.clipboard && navigator.clipboard.writeText;
  if (write && typeof event.detail === 'string') navigator.clipboard.writeText(event.detail).catch(() => {});
});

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
    // For tests from the page's console, and the page's own paste: the text it read from the
    // clipboard goes to the game through `paste` before the key is passed on.
    window.weft = { mark_settings, paste };
    showStatus('Waiting for the graphics card...');
    await prepare();
    showStatus('Opening saved worlds...');
    await mountSaves(restore_save);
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
