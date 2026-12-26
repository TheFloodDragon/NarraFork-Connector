// Deterministic synthetic ABI barriers: queued/pre-entry/in-flight/undelivered results, no actual network.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { once } = require('node:events');
const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
const addon = isMainThread ? path.resolve(process.argv[2]) : workerData.addon;
const host = require(addon);
const id = '0123456789abcdef0123456789abcdef', e = Number.MAX_SAFE_INTEGER;
const bytes = (n, seed) => Uint8Array.from({ length: n }, (_, i) => seed + i);
const authenticate = h => host.auth(h, id, e, bytes(1, 0xfe), bytes(1, 0xf1), true);
const restore = h => host.restore(h, id, e, bytes(1, 0xf3), true);
async function within(promise, label, ms = 1500) {
  let timer;
  try {
    return await Promise.race([promise, new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(label)), ms);
    })]);
  } finally { clearTimeout(timer); }
}
function markerWatch(marker) {
  const watcher = fs.watch(path.dirname(marker));
  const promise = new Promise((resolve, reject) => {
    watcher.on('error', reject);
    watcher.on('change', (_kind, filename) => { if (filename === path.basename(marker)) resolve(); });
  });
  return { watcher, promise };
}
async function test() {
  if (!isMainThread) {
    const h = await host.open('/auth-fixture');
    if (workerData.mode === 'undelivered') {
      const pending = authenticate(h), session = host.session(h, id, e, true);
      const marked = host.call(h, 'mark:' + workerData.marker);
      parentPort.postMessage('submitted');
      Atomics.wait(new Int32Array(workerData.barrier), 0, 0);
      // The main thread has seen the worker finish auth + session while our JS loop was blocked.
      const cancel = host.cancelAuth(h, id, e);
      const results = await Promise.allSettled([pending, session, marked, cancel]);
      parentPort.postMessage({
        auth: results[0].status === 'fulfilled' ? results[0].value : 'rejected',
        session: results[1].status,
        cancel: results[3].status === 'fulfilled' ? results[3].value : 'rejected',
      });
      await host.close(h);
    } else {
      assert.equal(await host.call(h, 'race-bind:' + workerData.marker), 'armed');
      authenticate(h).catch(() => {});
      parentPort.postMessage('submitted');
    }
    return;
  }
  fs.mkdirSync(path.join(__dirname, 'build'), { recursive: true });
  const root = fs.mkdtempSync(path.join(__dirname, 'build', 'revocation-fixture-'));
  const h = await host.open('/auth-fixture');
  try {
    const before = Number(await host.call(h, 'proof-calls'));
    const blocked = host.call(h, 'slow');
    const pending = authenticate(h), token = restore(h), session = host.session(h, id, e, true);
    const outcome = Promise.allSettled([pending, token, session]);
    assert.equal(await within(host.cancelAuth(h, id, e), 'cancel queued behind slow work'), 0);
    await blocked;
    const queued = await outcome;
    assert.deepEqual(queued.slice(0, 2).map(row => row.value), [-2, -2]);
    assert.equal(queued[2].status, 'rejected', 'revoked session copy was published');
    assert.equal(Number(await host.call(h, 'proof-calls')), before, 'revoked queue entry reached credential ABI');
    assert.ok(Number(await host.call(h, 'fence-captures')) >= 2);

    // Both captures happen while a normal command holds the serial worker. Never refresh the second fence at execution.
    const serial = host.call(h, 'slow'), first = authenticate(h), stale = restore(h);
    await serial;
    assert.equal(await first, 1);
    assert.equal(await stale, -2, 'old captured fence was silently renewed in the worker');
    assert.equal(await restore(h), 0);
    assert.equal(await host.auth(h, id, 100, bytes(1, 0xfe), bytes(1, 0xf1), true), -2);
    await assert.rejects(host.auth(h, id, 101, bytes(1, 0xfe), bytes(1, 0xf1), true), /Invalid native fence/);
    assert.equal(await host.restore(h, id, 100, bytes(1, 0xf3), true), -2);
    await assert.rejects(host.restore(h, id, 101, bytes(1, 0xf3), true), /Invalid native fence/);

    let sequence = 0;
    for (const method of ['auth', 'restore']) for (const phase of ['entry', 'bind']) {
      const marker = path.join(root, `barrier-${++sequence}`), observed = markerWatch(marker);
      try {
        const proofs = Number(await host.call(h, 'proof-calls'));
        assert.equal(await host.call(h, `race-${phase}:` + marker), 'armed');
        const result = method === 'auth' ? authenticate(h) : restore(h);
        let settled = false; result.finally(() => { settled = true; }).catch(() => {});
        await within(observed.promise, 'ABI did not reach deterministic barrier');
        assert.equal(await host.cancelAuth(h, 'f'.repeat(32), e), -2);
        assert.equal(settled, false, 'another server scope revoked this operation');
        assert.equal(await within(host.cancelAuth(h, id, e), 'revocation waited behind credential network work'), 0);
        assert.equal(await within(result, 'cancelled credential operation did not finish'), -2);
        assert.equal(Number(await host.call(h, 'proof-calls')) - proofs, phase === 'entry' ? 0 : 1);
        assert.equal(await authenticate(h), 1, 'new explicit work was cancelled by an older revocation');
      } finally { observed.watcher.close(); }
    }

    // Filling the ordinary 64-job budget must not deny the reserved revocation lane.
    const saturated = path.join(root, 'saturated'), observing = markerWatch(saturated);
    try {
      assert.equal(await host.call(h, 'race-bind:' + saturated), 'armed');
      const active = authenticate(h);
      await within(observing.promise, 'saturation barrier not entered');
      const waiting = [restore(h), restore(h), ...Array.from({ length: 61 }, () => host.call(h, 'queued'))];
      await assert.rejects(host.call(h, 'overflow'), /busy/);
      assert.equal(await within(host.cancelAuth(h, id, e), 'full normal queue blocked revocation'), 0);
      assert.equal(await active, -2);
      const drained = await Promise.all(waiting);
      assert.deepEqual(drained.slice(0, 2), [-2, -2]);
      assert.ok(drained.slice(2).every(value => value === 'call:queued'));
    } finally { observing.watcher.close(); }

    const closing = await host.open('/auth-fixture');
    const closeMarker = path.join(root, 'explicit-close'), closeObserved = markerWatch(closeMarker);
    try {
      assert.equal(await host.call(closing, 'race-bind:' + closeMarker), 'armed');
      const active = authenticate(closing);
      await within(closeObserved.promise, 'close barrier not entered');
      await within(host.close(closing), 'explicit close failed to revoke active auth');
      assert.equal(await active, -2);
    } finally { closeObserved.watcher.close(); await host.close(closing).catch(() => {}); }

    for (const mode of ['undelivered', 'shutdown']) {
      const marker = path.join(root, mode), observation = markerWatch(marker);
      const barrier = new SharedArrayBuffer(4);
      const worker = new Worker(__filename, { workerData: { addon, marker, mode, barrier } });
      try {
        assert.deepEqual(await within(once(worker, 'message'), 'worker did not submit'), ['submitted']);
        await within(observation.promise, 'worker did not reach owned-result barrier');
        if (mode === 'undelivered') {
          const result = once(worker, 'message');
          Atomics.store(new Int32Array(barrier), 0, 1); Atomics.notify(new Int32Array(barrier), 0);
          assert.deepEqual(await within(result, 'undelivered result was not revoked'),
            [{ auth: -2, session: 'rejected', cancel: 0 }]);
        }
        await within(worker.terminate(), 'shutdown waited behind active network work');
        assert.equal(await host.call(h, 'stats'), '1:0', 'revocation/close leaked a core handle or Rust allocation');
      } finally { observation.watcher.close(); await worker.terminate(); }
    }
    console.log('Revocation Node-API fixture: PASS (admission fence, independent lane, late-result/close races; mock Rust only)');
  } finally {
    await host.close(h).catch(() => {});
    fs.rmSync(root, { recursive: true, force: true });
  }
}
test().catch(error => { console.error(error); process.exitCode = 1; });
