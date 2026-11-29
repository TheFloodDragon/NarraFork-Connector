(() => {
  'use strict';
  // Identical keys and Path=/ in both views. No per-account prefix, host messages or network calls.
  const key = 'm0_marker';
  const store = 'marker';
  let active = null;
  document.getElementById('url').textContent = location.href;

  async function indexed(op, value) {
    const db = await new Promise((resolve, reject) => {
      const open = indexedDB.open('nf_connector_m0', 1);
      open.onupgradeneeded = () => open.result.createObjectStore(store);
      open.onsuccess = () => resolve(open.result);
      open.onerror = () => reject(open.error);
      open.onblocked = () => reject(new Error('IndexedDB open blocked'));
    });
    try {
      return await new Promise((resolve, reject) => {
        const tx = db.transaction(store, op === 'read' ? 'readonly' : 'readwrite');
        const items = tx.objectStore(store);
        if (op === 'write') items.put(value, key);
        if (op === 'clear') items.delete(key);
        const read = items.get(key);
        tx.oncomplete = () => resolve(read.result === undefined ? null : read.result);
        tx.onabort = () => reject(tx.error || new Error('IndexedDB transaction aborted'));
      });
    } finally { db.close(); }
  }

  async function sample(op, marker) {
    if (!['read', 'write', 'clear'].includes(op)) throw new Error('Unknown operation');
    if (op === 'write') {
      if (!/^m0-[ab]-[0-9a-f]{32}$/.test(marker)) throw new Error('Invalid fixture marker');
      document.cookie = `${key}=${marker}; Path=/; Secure; SameSite=Strict; Max-Age=3600`;
      localStorage.setItem(key, marker);
    } else if (op === 'clear') {
      document.cookie = `${key}=; Path=/; Secure; SameSite=Strict; Max-Age=0`;
      localStorage.removeItem(key);
    }
    const stored = await indexed(op, marker);
    const pair = document.cookie.split(';').map(v => v.trim()).find(v => v.startsWith(`${key}=`));
    const values = { cookie: pair === undefined ? null : pair.slice(key.length + 1),
      localStorage: localStorage.getItem(key), indexedDB: stored };
    for (const [name, value] of Object.entries(values)) {
      document.getElementById(name).textContent = value === null ? '无标记' : value;
    }
    return { href: location.href, origin: location.origin, topLevel: window.top === window,
      secureContext: window.isSecureContext, values };
  }

  // ExecuteScriptAsync returns JSON snapshots; do not let a JS Promise stringify to {} and pass as an empty read.
  window.m0 = Object.freeze({
    begin(id, op, marker) {
      if (active && !active.done) return false;
      const job = { id, done: false, result: null, error: null };
      active = job;
      sample(op, marker).then(result => { job.result = result; }, e => { job.error = String(e); })
        .finally(() => { job.done = true; });
      return true;
    },
    result(id) { return active && active.id === id && active.done ? active : null; }
  });
})();
