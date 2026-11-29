(function (op, run, mount) {
    'use strict';
    const origin = 'https://appassets.androidplatform.net';
    if (window !== window.top || location.origin !== origin || !['a', 'b'].includes(mount) ||
        location.href !== origin + '/nf-' + mount + '/page.html' || !/^[a-f0-9]{32}$/.test(run) ||
        !document.getElementById('nf-m0-local-fixture') || !['read', 'write-a', 'write-b'].includes(op)) return 'wrong-document';
    const key = 'narrafork.m0.partition', a = 'm0-a-' + run, b = 'm0-b-' + run;
    const marker = op === 'write-a' ? a : b, write = op !== 'read';
    const category = x => x == null ? 'empty' : x === a ? 'A' : x === b ? 'B' : 'unexpected';
    const out = Object.create(null);
    window.__nfResult = null;
    const measure = async (name, fn) => {
        let timer;
        try {
            out[name] = await Promise.race([Promise.resolve().then(fn), new Promise(resolve => {
                timer = setTimeout(() => resolve('timeout'), 9000);
            })]);
        } catch (_) { out[name] = 'error'; }
        finally { clearTimeout(timer); }
    };
    async function idb() {
        if (!self.indexedDB) return 'unavailable';
        const result = await new Promise((resolve, reject) => {
            const opening = indexedDB.open(key);
            let absent = false;
            opening.onupgradeneeded = () => {
                // Abort a read of a missing DB: a cold read must not create a database.
                if (!write) { absent = true; opening.transaction.abort(); }
                else opening.result.createObjectStore('markers');
            };
            opening.onerror = () => absent ? resolve('empty') : reject();
            opening.onblocked = () => reject();
            opening.onsuccess = () => {
                const db = opening.result;
                try {
                    const tx = db.transaction('markers', write ? 'readwrite' : 'readonly');
                    const store = tx.objectStore('markers');
                    if (write) store.put(marker, key);
                    const read = store.get(key);
                    tx.oncomplete = () => { db.close(); resolve(category(read.result)); };
                    tx.onabort = tx.onerror = () => { db.close(); reject(); };
                } catch (_) { db.close(); reject(); }
            };
        });
        return result;
    }
    async function cacheStorage() {
        if (!self.caches) return 'unavailable';
        const path = origin + '/__nf_marker/value';
        if (write) await (await caches.open(key)).put(path, new Response(marker));
        const response = await caches.match(path, {cacheName: key});
        return category(response ? await response.text() : null);
    }
    async function serviceWorker() {
        if (!navigator.serviceWorker) return 'unavailable';
        const scope = origin + '/fixture/marker-scope/';
        if (write) {
            const reg = await navigator.serviceWorker.register('/fixture/worker.js?marker=' + marker, {scope});
            const worker = reg.installing || reg.waiting || reg.active;
            if (!worker) return 'error';
            if (worker.state !== 'activated') await new Promise((resolve, reject) => {
                const changed = () => {
                    if (worker.state === 'activated') { worker.removeEventListener('statechange', changed); resolve(); }
                    else if (worker.state === 'redundant') { worker.removeEventListener('statechange', changed); reject(); }
                };
                worker.addEventListener('statechange', changed); changed();
            });
        }
        const reg = await navigator.serviceWorker.getRegistration(scope);
        if (!reg) return 'empty';
        if (reg.scope !== scope || !reg.active) return 'unexpected';
        const url = new URL(reg.active.scriptURL);
        if (url.origin !== origin || url.pathname !== '/fixture/worker.js') return 'unexpected';
        return category(url.searchParams.get('marker'));
    }
    Promise.all([
        measure('localStorage', () => { if (write) localStorage.setItem(key, marker); return category(localStorage.getItem(key)); }),
        measure('cookie', () => {
            if (write) document.cookie = key + '=' + marker + '; Max-Age=86400; Path=/; SameSite=Strict; Secure';
            const matches = document.cookie.split(/;\s*/).filter(x => x.startsWith(key + '='));
            return matches.length > 1 ? 'unexpected' : category(matches.length ? matches[0].slice(key.length + 1) : null);
        }),
        measure('indexedDB', idb), measure('cacheStorage', cacheStorage), measure('serviceWorker', serviceWorker)
    ]).then(() => { window.__nfResult = out; });
    return 'started';
})
