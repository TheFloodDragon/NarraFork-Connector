/* Served over the fixture HTTP socket; never injected into a remote document. */
(async function () {
  'use strict';
  var config = JSON.parse(document.getElementById('fixture-config').textContent);
  var suffix = '?stage=' + config.stage + '&binding=' + encodeURIComponent(config.bindingId);
  var endpoint = function (name) { return config.mount + name + suffix; };
  var delay = function (ms) { return new Promise(function (resolve) { setTimeout(resolve, ms); }); };
  var timeout = function (promise, ms, code) {
    return new Promise(function (resolve, reject) {
      var timer = setTimeout(function () { reject(new Error(code)); }, ms);
      promise.then(function (value) { clearTimeout(timer); resolve(value); }, function (error) {
        clearTimeout(timer); reject(error);
      });
    });
  };
  var report = async function (payload) {
    payload.stage = config.stage;
    payload.bindingId = config.bindingId;
    var controller = new AbortController();
    var timer = setTimeout(function () { controller.abort(); }, 5000);
    try {
      var response = await fetch(endpoint('report'), {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        cache: 'no-store', body: JSON.stringify(payload), signal: controller.signal
      });
      if (!response.ok) throw new Error('report_rejected');
    } finally { clearTimeout(timer); }
  };
  var cookie = function () {
    var match = document.cookie.split(';').map(function (part) { return part.trim(); })
      .filter(function (part) { return part.indexOf('nf_embedded_marker=') === 0; })[0];
    return match ? decodeURIComponent(match.slice('nf_embedded_marker='.length)) : null;
  };
  var openDatabase = function () {
    return new Promise(function (resolve, reject) {
      var request = indexedDB.open('nf-embedded-smoke', 1);
      request.onupgradeneeded = function () { request.result.createObjectStore('state'); };
      request.onerror = function () { reject(new Error('indexeddb_open')); };
      request.onblocked = function () { reject(new Error('indexeddb_blocked')); };
      request.onsuccess = function () { resolve(request.result); };
    });
  };
  var databaseValue = function (db, write) {
    return new Promise(function (resolve, reject) {
      var transaction = db.transaction('state', write === null ? 'readonly' : 'readwrite');
      var store = transaction.objectStore('state');
      var request = write === null ? store.get('marker') : store.put(write, 'marker');
      var value = null;
      request.onsuccess = function () { value = request.result === undefined ? null : request.result; };
      transaction.onerror = function () { reject(new Error('indexeddb_transaction')); };
      transaction.onabort = function () { reject(new Error('indexeddb_abort')); };
      transaction.oncomplete = function () { resolve(value); };
    });
  };
  var snapshot = async function (db) {
    return { cookie: cookie(), local: localStorage.getItem('nf-embedded-marker'),
      indexed: await databaseValue(db, null) };
  };
  var socket = function (url) {
    return timeout(new Promise(function (resolve, reject) {
      var connection = new WebSocket(url);
      connection.onopen = function () { connection.send('fixture-ping'); };
      connection.onmessage = function (event) {
        var value = event.data;
        connection.close();
        resolve(value);
      };
      connection.onerror = function () { connection.close(); reject(new Error('websocket_error')); };
    }), 10000, 'websocket_timeout');
  };
  var frameAttempt = function (url) {
    return new Promise(function (resolve) {
      var frame = document.createElement('iframe');
      frame.title = 'mount boundary probe';
      var done = false;
      var finish = function () {
        if (done) return;
        done = true;
        setTimeout(function () { frame.remove(); resolve(); }, 100);
      };
      frame.onload = finish;
      frame.onerror = finish;
      frame.src = url;
      document.body.appendChild(frame);
      setTimeout(finish, 4000);
    });
  };
  var rejectedSocketAttempt = function (url) {
    return new Promise(function (resolve) {
      var connection;
      var done = false;
      var finish = function () {
        if (done) return;
        done = true;
        if (connection) connection.close();
        resolve();
      };
      try {
        connection = new WebSocket(url);
        connection.onopen = finish;
        connection.onerror = finish;
        connection.onclose = finish;
      } catch (_) { finish(); }
      setTimeout(finish, 4000);
    });
  };
  try {
    if (config.wire) {
      // A closure-only value: a reloaded document cannot reconstruct it from a URL, storage or PID.
      var memory = Array.from(crypto.getRandomValues(new Uint8Array(16)), function (byte) {
        return ('0' + byte.toString(16)).slice(-2);
      }).join('');
      var blockedAttempts = 0;
      var tapArmed = false, tapped = false;
      var trustedTap = config.trustedReturn && new Promise(function (resolve) {
        var button = document.createElement('button');
        button.textContent = 'Confirm the restored fixture page';
        button.style.cssText = 'position:fixed;inset:0;width:100%;height:100%;z-index:10';
        button.addEventListener('click', function (event) {
          if (tapArmed && event.isTrusted) { tapped = true; resolve(); }
        });
        document.body.appendChild(button);
      });
      var prior = null, saved = null;
      if (config.writeMarker !== null) {
        var wireDb = await openDatabase();
        try {
          prior = await snapshot(wireDb);
          document.cookie = 'nf_embedded_marker=' + config.writeMarker + '; Path=/; Max-Age=86400; SameSite=Lax';
          localStorage.setItem('nf-embedded-marker', config.writeMarker);
          await databaseValue(wireDb, config.writeMarker);
          saved = await snapshot(wireDb);
        } finally { wireDb.close(); }
      }
      for (var phase of ['hidden', 'shown']) {
        var challenge = await fetch(endpoint('challenge') + '&phase=' + phase + '&memory=' + memory,
          { cache: 'no-store' });
        if (!challenge.ok) throw new Error('challenge_rejected');
        var proof = await challenge.text();
        if (phase === 'shown' && trustedTap) { tapArmed = true; await trustedTap; }
        if (!blockedAttempts) {
          blockedAttempts++;
          var outside = config.mount === '/nf-b/' ? '/nf-a/' : '/nf-b/';
          await fetch(outside + 'blocked-fetch' + suffix, { cache: 'no-store' }).catch(function () {});
        }
        await report({ phase: phase, proof: proof, memory: memory, blockedAttempts: blockedAttempts,
          subresource: window.fixtureSubresource, visibility: document.visibilityState, prior: prior, saved: saved,
          trustedTap: tapped });
      }
      if (config.pulse) {
        var pulse = 0;
        var sendPulse = function () {
          fetch(endpoint('pulse') + '&n=' + pulse++ + '&memory=' + encodeURIComponent(memory),
            { cache: 'no-store' }).catch(function () {});
        };
        sendPulse();
        setInterval(sendPulse, 500);
      }
      return;
    }
    document.title = 'NF embedded fixture rendered';
    var visible = document.getElementById('fixture-result');
    visible.textContent = 'JavaScript and DOM executed';
    await new Promise(function (resolve) { requestAnimationFrame(function () { requestAnimationFrame(resolve); }); });
    var rectangle = visible.getBoundingClientRect();
    var storage = null;
    var cached = null;
    if (config.storage) {
      var db = await timeout(openDatabase(), 10000, 'indexeddb_open_timeout');
      try {
        var before = await snapshot(db);
        if (config.writeMarker !== null) {
          document.cookie = 'nf_embedded_marker=' + encodeURIComponent(config.writeMarker) +
            '; Path=/; Max-Age=86400; SameSite=Lax';
          localStorage.setItem('nf-embedded-marker', config.writeMarker);
          await databaseValue(db, config.writeMarker);
        }
        storage = { before: before, after: await snapshot(db) };
      } finally { db.close(); }
      // The URL has no per-run query: cold restarts must use the same real HTTP-cache key.
      var cacheUrl = config.mount + 'cache.txt';
      var first = await fetch(cacheUrl);
      var firstText = await first.text();
      var second = await fetch(cacheUrl);
      cached = { first: firstText, second: await second.text(),
        firstStatus: first.status, secondStatus: second.status };
    }
    var response = await fetch(endpoint('payload'), { cache: 'no-store' });
    var fetchBody = await response.text();
    var wsBody = await socket('ws://' + location.host + endpoint('socket'));
    var attacks = 0;
    if (config.boundaries) {
      var attempts = [];
      ['sibling', 'deeper'].forEach(function (kind) {
        var target = kind === 'sibling' ? '/nf-b/' : '/nf-a/neighbour/';
        attempts.push(frameAttempt(target + 'blocked-frame' + suffix));
        attacks++;
        attempts.push(timeout(fetch(target + 'blocked-fetch' + suffix, { cache: 'no-store' }),
          5000, 'blocked_fetch_observation').catch(function () {}));
        attacks++;
        attempts.push(rejectedSocketAttempt('ws://' + location.host + target + 'blocked-ws' + suffix));
        attacks++;
        attempts.push(timeout(fetch(endpoint('redirect') + '&kind=' + kind + '&via=fetch',
          { cache: 'no-store', redirect: 'follow' }), 5000, 'redirect_fetch_observation').catch(function () {}));
        attacks++;
        attempts.push(frameAttempt(endpoint('redirect') + '&kind=' + kind + '&via=frame'));
        attacks++;
      });
      await Promise.all(attempts);
      await delay(500);
    }
    var restrictedAttacks = 0;
    if (config.restrictedDomainProbe) {
      // Both local relays map only this exact port to loopback, never to Mozilla's network.
      var restricted = 'http://addons.mozilla.org:' + location.port + '/nf-b/';
      var imageAttempt = new Promise(function (resolve) {
        var image = new Image();
        var finish = function () { image.remove(); resolve(); };
        image.onload = finish;
        image.onerror = finish;
        image.src = restricted + 'blocked-image' + suffix;
        document.body.appendChild(image);
        setTimeout(finish, 4000);
      });
      var restrictedRequests = [imageAttempt,
        timeout(fetch(restricted + 'blocked-fetch' + suffix, { cache: 'no-store' }),
          5000, 'restricted_fetch_observation').catch(function () {}),
        frameAttempt(restricted + 'blocked-frame' + suffix),
        rejectedSocketAttempt(restricted.replace('http:', 'ws:') + 'blocked-ws' + suffix)];
      restrictedAttacks = restrictedRequests.length;
      await Promise.all(restrictedRequests);
      await delay(500);
    }
    await report({ phase: 'complete', title: document.title, dom: visible.textContent,
      width: rectangle.width, height: rectangle.height, visibility: document.visibilityState,
      subresource: window.fixtureSubresource || null,
      fetchStatus: response.status, fetchBody: fetchBody, websocket: wsBody,
      storage: storage, cache: cached, attacks: attacks, restrictedAttacks: restrictedAttacks });
    if (config.proxyFailureProbe) {
      // Schedule before announcing readiness: losing the announcement response cannot cancel it.
      setTimeout(async function () {
        var fetchProbe = new Promise(function (resolve) {
          var controller = new AbortController();
          var timer = setTimeout(function () { controller.abort(); resolve('timeout'); }, 6000);
          fetch(endpoint('fault-fetch'), { cache: 'no-store', signal: controller.signal }).then(function () {
            clearTimeout(timer); resolve('connected');
          }, function () { clearTimeout(timer); resolve('error'); });
        });
        var scriptProbe = new Promise(function (resolve) {
          var script = document.createElement('script');
          var timer = setTimeout(function () { script.remove(); resolve('timeout'); }, 6000);
          script.onload = function () { clearTimeout(timer); script.remove(); resolve('connected'); };
          script.onerror = function () { clearTimeout(timer); script.remove(); resolve('error'); };
          script.src = endpoint('fault-script.js');
          document.body.appendChild(script);
        });
        var socketProbe = new Promise(function (resolve) {
          var connection;
          var timer = setTimeout(function () { if (connection) connection.close(); resolve('timeout'); }, 6000);
          try {
            connection = new WebSocket('ws://' + location.host + endpoint('fault-socket'));
            connection.onopen = function () { clearTimeout(timer); connection.close(); resolve('connected'); };
            connection.onerror = function () { clearTimeout(timer); connection.close(); resolve('error'); };
          } catch (_) { clearTimeout(timer); resolve('error'); }
        });
        var outcomes = await Promise.all([fetchProbe, scriptProbe, socketProbe]);
        var result = { phase: 'proxy-failure-result', attempts: 3,
          fetch: outcomes[0], script: outcomes[1], websocket: outcomes[2] };
        // The harness restores this same proxy port only after its zero-traffic observation.
        // This report proves the page actually attempted all three requests while it was down.
        for (var retry = 0; retry < 60; retry++) {
          try { await report(result); return; } catch (_) { await delay(500); }
        }
      }, 5000);
      try { await report({ phase: 'proxy-failure-armed', delayMs: 5000 }); } catch (_) {}
    }
  } catch (error) {
    // Only fixture-owned, fixed diagnostic codes are returned; no stack or page data is logged.
    var allowed = ['indexeddb_open', 'indexeddb_blocked', 'indexeddb_transaction', 'indexeddb_abort',
      'indexeddb_open_timeout', 'websocket_error', 'websocket_timeout', 'report_rejected'];
    var code = error && allowed.indexOf(error.message) >= 0 ? error.message : 'javascript_failed';
    try { await report({ phase: 'javascript-error', code: code }); } catch (_) {}
  }
}());
