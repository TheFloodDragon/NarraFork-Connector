(() => {
  'use strict';
  const w = window;
  const allowed = new Set([
    'https://appassets.androidplatform.net/assets/ui/index.html',
    'resource://rawfile/ui/index.html'
  ]);
  const local = () => w.self === w.top && w.location && allowed.has(w.location.href);
  if (!local()) return;
  const transport = w.NFMobileTransport;
  if (!transport || typeof transport.postMessage !== 'function') return;

  const pending = new Map();
  let serial = 0, closed = false;
  const fail = code => Object.assign(new Error(code), {code});
  const settle = (raw, rejectAll = false) => {
    if (rejectAll) {
      closed = true;
      for (const entry of pending.values()) {
        clearTimeout(entry.timer);
        entry.reject(fail('hostUnavailable'));
      }
      pending.clear();
      return;
    }
    if (closed || !local() || typeof raw !== 'string' || raw.length > 131072) return;
    let reply;
    try { reply = JSON.parse(raw); } catch { return; }
    if (!reply || typeof reply !== 'object' || Array.isArray(reply) ||
        typeof reply.id !== 'string' || !Object.hasOwn(reply, 'reply')) return;
    const entry = pending.get(reply.id);
    if (!entry) return;
    pending.delete(reply.id); clearTimeout(entry.timer); entry.resolve(reply.reply);
  };
  Object.defineProperty(w, '__nfMobileReply', { configurable: false, writable: false, value: raw => settle(raw) });
  w.addEventListener('pagehide', () => settle('', true));
  w.addEventListener('pageshow', event => { if (event?.persisted) closed = false; });

  const bridge = Object.freeze({
    invoke(command, payload) {
      if (closed || !local() || command !== 'connector' || !payload || typeof payload !== 'object' || Array.isArray(payload) ||
          Object.keys(payload).length !== 1 || !Object.hasOwn(payload,'request') ||
          !payload.request || typeof payload.request !== 'object' || Array.isArray(payload.request))
        return Promise.reject(fail('invalidRequest'));
      if (pending.size >= 64) return Promise.reject(fail('hostBusy'));
      const id = String(++serial);
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => { pending.delete(id); reject(fail('hostTimeout')); }, 30000);
        pending.set(id, { resolve, reject, timer });
        try { transport.postMessage(JSON.stringify({ id, command, request: payload.request })); }
        catch { clearTimeout(timer); pending.delete(id); reject(fail('hostUnavailable')); }
      });
    }
  });
  Object.defineProperty(w, 'NFMobileHost', { configurable: false, writable: false, value: bridge });
})();
