// node tests/auth.cjs ABSOLUTE_PATH_TO_TEST_ADDON.node (mock Rust only; uses synthetic bytes)
const assert = require('node:assert/strict');
const path = require('node:path');
const { once } = require('node:events');
const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
const addon = isMainThread ? path.resolve(process.argv[2]) : workerData.addon;
const host = require(addon);
const id = '0123456789abcdef0123456789abcdef';
const e = Number.MAX_SAFE_INTEGER;
const bytes = (n, seed) => Uint8Array.from({ length: n }, (_, i) => seed + i);
const matches = (view, n, seed) => view instanceof Uint8Array && view.length === n &&
  view.byteOffset === 0 && view.buffer.byteLength === n && view.every((b, i) => b === ((seed + i) & 255));

async function invalidInputs(h) {
  const inputs = {
    auth: [h, id, e, bytes(1, 0xfe), bytes(1, 0xf1), true],
    mfa: [h, id, e, 1, bytes(1, 0xf2), true],
    restore: [h, id, e, bytes(1, 0xf3), true],
    cacheKey: [h, id, e, bytes(32, 0xf4), true],
    session: [h, id, e, true],
  };
  const before = await host.call(h, 'privileged-calls');
  const reject = async (name, args) => {
    const p = host[name](...args);
    assert.ok(p instanceof Promise);
    await assert.rejects(p);
  };
  for (const [name, args] of Object.entries(inputs)) {
    await reject(name, args.slice(0, -1));
    await reject(name, [...args, true]);
    for (const handle of [0, '', 'nf-01', 'nf-18446744073709551616']) await reject(name, args.with(0, handle));
    for (const bad of [id.toUpperCase(), id.slice(1), id + '0', '0'.repeat(15) + '\0' + 'a'.repeat(16),
      id + '\0hidden', id.slice(1) + '/', id.slice(1) + '\u00df', new String(id)]) await reject(name, args.with(1, bad));
    for (const epoch of [0, -1, 1.5, NaN, Infinity, e + 1, '1', 1n, new Number(1)])
      await reject(name, args.with(2, epoch));
    for (const consent of [false, 0, 1, 'true', new Boolean(true), null])
      await reject(name, args.with(-1, consent));
  }
  for (const method of [-1, 0, 3, 256, 1.5, NaN, 1n, '1']) await reject('mfa', inputs.mfa.with(3, method));
  const detached = new Uint8Array(32);
  structuredClone(detached.buffer, { transfer: [detached.buffer] });
  const resizable = new ArrayBuffer(64, { maxByteLength: 128 });
  const outside = new Uint8Array(resizable, 32, 32);
  resizable.resize(16);
  const wrong = [null, 'bytes', [], new Int8Array(32), new Uint8ClampedArray(32), new Uint16Array(32),
    new ArrayBuffer(32), new DataView(new ArrayBuffer(32)), new Uint8Array(new SharedArrayBuffer(32)),
    new Proxy(new Uint8Array(32), {}), detached, outside];
  for (const [name, index, max] of [['auth', 3, 128], ['auth', 4, 4096], ['mfa', 4, 128],
    ['restore', 3, 16384], ['cacheKey', 3, 32]]) {
    for (const value of [...wrong, new Uint8Array(0), new Uint8Array(max + 1)])
      await reject(name, inputs[name].with(index, value));
  }
  await reject('cacheKey', inputs.cacheKey.with(3, new Uint8Array(31)));
  assert.equal(await host.call(h, 'privileged-calls'), before, 'invalid inputs reached the native ABI');
}

async function test() {
  if (!isMainThread) {
    const local = await host.open('/worker');
    await assert.rejects(host.restore(workerData.foreign, id, e, bytes(1, 0xf3), true), /Unknown/);
    await assert.rejects(host.session(workerData.foreign, id, e, true), /Unknown/);
    host.call(local, 'slow');
    const data = bytes(16384, 0xf3);
    for (let i = 0; i < 32; ++i) host.restore(local, id, e, data, true);
    data.fill(0);
    parentPort.postMessage('queued');
    return;
  }
  const h = await host.open('/auth-fixture');
  await invalidInputs(h);

  let tick = false;
  setTimeout(() => { tick = true; }, 0);
  assert.equal(await host.auth(h, id, 14, bytes(1, 0xfe), bytes(1, 0xf1), true), 1);
  assert.ok(tick, 'native authentication blocked the JS loop');
  const order = [];
  const record = (name, p) => p.then(value => { order.push(name); return value; });
  const slow = record('slow', host.call(h, 'slow'));
  const pass = bytes(4103, 0xea).subarray(7); // Overlapping JS input views, independently owned on the Rust side.
  const user = pass.subarray(13, 13 + 128);
  const code = bytes(139, 0xe7).subarray(11), key = bytes(32, 0xf4);
  const pending = [slow, record('auth', host.auth(h, id, e, user, pass, true)),
    record('mfa', host.mfa(h, id, e, 2, code, true)), record('cacheKey', host.cacheKey(h, id, e, key, true)),
    record('session', host.session(h, id, e, true))];
  pass.fill(0); code.fill(0); key.fill(0);
  const result = await Promise.all(pending);
  assert.deepEqual(order, ['slow', 'auth', 'mfa', 'cacheKey', 'session']);
  assert.deepEqual(result.slice(0, 4), ['call:slow', 1, 2, 0]);
  assert.ok(matches(result[4], 5, 0xfe));
  // A new manual proof gets a fresh admission fence; a previously queued proof must not be silently refreshed.
  const blocking = host.call(h, 'slow'), token = bytes(16384, 0xf3);
  const restored = host.restore(h, id, e, token, true);
  structuredClone(token.buffer, { transfer: [token.buffer] });
  await blocking; assert.equal(await restored, 0);
  const otherSession = await host.session(h, id, e, true);
  result[4].fill(0);
  assert.ok(matches(otherSession, 5, 0xfe)); otherSession.fill(0);
  const full = await host.session(h, id, 4, true);
  assert.ok(matches(full, 16384, 0xfe)); full.fill(0);
  for (const epoch of [1, 2, 3]) await assert.rejects(host.session(h, id, epoch, true));

  assert.equal(await host.mfa(h, id, e, 1, bytes(1, 0xf2), true), 0);
  for (let rc = -8; rc <= 2; ++rc) assert.equal(await host.restore(h, id, rc + 9, bytes(1, 0xf3), true), rc);
  for (const epoch of [12, 13]) await assert.rejects(host.restore(h, id, epoch, bytes(1, 0xf3), true));
  const other = await host.open('/other');
  assert.equal(await host.restore(other, id, e, bytes(1, 0xf3), true), -2, 'wrong Rust handle');
  await host.close(other);
  const worker = new Worker(__filename, { workerData: { addon, foreign: h } });
  assert.deepEqual(await once(worker, 'message'), ['queued']);
  await worker.terminate();
  assert.equal(await host.call(h, 'stats'), '1:0');
  const closed = host.close(h);
  await assert.rejects(host.session(h, id, e, true), /Unknown/);
  await closed;
  console.log('Privileged Node-API fixture: PASS (mock Rust, not a HarmonyOS SDK/device test)');
}
test().catch(err => { console.error(err); process.exitCode = 1; });
