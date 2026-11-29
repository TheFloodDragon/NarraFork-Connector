(() => {
  'use strict';
  // Identical keys and Path=/ in both views. No per-account prefix, host messages or network calls.
  const key = 'm0_marker';
  const store = 'marker';
  let active = null;
  document.getElementById('url').textContent = location.href;

  async function indexed(op, value) {
    if (op === 'read' && !(await indexedDB.databases()).some(db => db.name === 'nf_connector_m0')) return null;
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
        const read = items.get(key);
        tx.oncomplete = () => resolve(read.result === undefined ? null : read.result);
        tx.onabort = () => reject(tx.error || new Error('IndexedDB transaction aborted'));
      });
    } finally { db.close(); }
  }

  async function cacheSample(op, marker) {
    const name = 'nf_connector_m0';
    if (op === 'read' && !(await caches.has(name))) return null;
    const cache = await caches.open(name);
    const url = new URL('/m0-cache-key', location.origin);
    if (op === 'write') await cache.put(url, new Response(marker));
    const hit = await cache.match(url);
    return hit === undefined ? null : await hit.text();
  }

  // This worker is scoped away from the tested documents. Registration persistence does not prove fetch ownership.
  async function workerSample(op, marker) {
    if (!navigator.serviceWorker) return { status: 'unavailable', value: null };
    const scope = '/worker-only/';
    try {
      if (op === 'write') {
        const reg = await navigator.serviceWorker.register(`/worker.js?marker=${marker}`, { scope, updateViaCache: 'none' });
        const target = reg.installing || reg.waiting || reg.active;
        if (!target) return { status: 'no-worker', value: null };
        for (let i = 0; i < 40 && target.state !== 'activated' && target.state !== 'redundant'; i++) {
          await new Promise(resolve => setTimeout(resolve, 50));
        }
        if (target.state !== 'activated') return { status: 'not-activated', value: null };
      }
      const reg = await navigator.serviceWorker.getRegistration(scope);
      return { status: 'observed', value: reg && reg.active ? new URL(reg.active.scriptURL).searchParams.get('marker') : null };
    } catch (err) { return { status: 'registration-' + err.name, value: null }; }
  }

  async function sample(op, marker) {
    if (!['read', 'write'].includes(op)) throw new Error('Unknown operation');
    if (op === 'write') {
      if (!/^m0-[ab]-[0-9a-f]{32}$/.test(marker)) throw new Error('Invalid fixture marker');
      document.cookie = `${key}=${marker}; Path=/; Secure; SameSite=Strict; Max-Age=3600`;
      localStorage.setItem(key, marker);
    }
    const stored = await indexed(op, marker);
    const pair = document.cookie.split(';').map(v => v.trim()).find(v => v.startsWith(`${key}=`));
    const values = { cookie: pair === undefined ? null : pair.slice(key.length + 1),
      localStorage: localStorage.getItem(key), indexedDB: stored, cacheStorage: await cacheSample(op, marker) };
    const serviceWorker = await workerSample(op, marker);
    document.getElementById('serviceWorker').textContent = serviceWorker.status === 'observed' ? (serviceWorker.value || '无标记') : serviceWorker.status;
    for (const [name, value] of Object.entries(values)) {
      document.getElementById(name).textContent = value === null ? '无标记' : value;
    }
    return { href: location.href, origin: location.origin, topLevel: window.top === window,
      secureContext: window.isSecureContext, values, serviceWorker };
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
