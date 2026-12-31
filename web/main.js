import init, { start } from './pkg/weft_web_app.js';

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

function focusCanvas() {
  const canvas = gameCanvas();
  if (!canvas) return;
  canvas.setAttribute('tabindex', '0');
  canvas.focus();
  if (canvas.requestPointerLock) {
    try {
      canvas.requestPointerLock();
    } catch (_) {
      // Pointer lock needs a gesture; the canvas click below asks again.
    }
  }
}

play.addEventListener('click', async () => {
  if (started) return;
  started = true;
  play.disabled = true;
  showStatus('Loading...');
  try {
    await init({ module_or_path: './pkg/weft_web_app_bg.wasm' });
    showStatus('Starting...');
    try {
      await start();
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
    }
  } catch (e) {
    started = false;
    play.disabled = false;
    const message = e && e.message ? e.message : String(e);
    showStatus(message);
    console.error(e);
  }
});
