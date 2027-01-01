// Mount before starting the synchronous engine. Each save tick writes its
// changed regions, player and palette together in a single transaction.
export async function mountSaves(restore) {
  const db = await new Promise((resolve, reject) => {
    const request = indexedDB.open('notWeft-worlds', 1);
    request.onupgradeneeded = () => request.result.createObjectStore('files');
    request.onerror = () => reject(request.error);
    request.onsuccess = () => resolve(request.result);
  });
  await new Promise((resolve, reject) => {
    const tx = db.transaction('files');
    const request = tx.objectStore('files').openCursor();
    request.onsuccess = () => {
      const cursor = request.result;
      if (!cursor) return;
      try {
        if (!cursor.key.startsWith('weft/saves/.trash/')) restore(cursor.key, cursor.value);
        cursor.continue();
      } catch (e) {
        tx.abort();
        reject(e);
      }
    };
    tx.oncomplete = resolve;
    tx.onabort = () => reject(tx.error);
  });
  const pending = new Map();
  let busy = false;
  const warning = document.createElement('div');
  warning.setAttribute('role', 'alert');
  warning.style.cssText = 'position:fixed;top:0;left:0;z-index:100;background:#711;color:white;padding:8px';
  function flush() {
    if (busy || !pending.size) return;
    busy = true;
    const batch = new Map(pending);
    function failed(error) {
      busy = false;
      console.error('World save failed', error);
      warning.textContent = 'World save failed. Check browser storage. Changes are still in this tab.';
      document.body.append(warning);
    }
    let tx;
    try {
      tx = db.transaction('files', 'readwrite');
      const store = tx.objectStore('files');
      tx.onabort = () => failed(tx.error);
      tx.oncomplete = () => {
        warning.remove();
        for (const [key, value] of batch) {
          if (pending.get(key) === value) pending.delete(key);
        }
        busy = false;
        flush();
      };
      for (const [key, value] of batch) {
        if (value == null) store.delete(key);
        else store.put(value, key);
      }
    } catch (error) {
      if (tx) tx.abort();
      failed(error);
    }
  }
  window.weftSave = (key, bytes) => {
    // Rust lends this view only until we return.
    pending.set(key, bytes?.slice());
    if (!busy) queueMicrotask(flush);
  };
  window.addEventListener('beforeunload', event => {
    if (pending.size) event.preventDefault();
  });
}
