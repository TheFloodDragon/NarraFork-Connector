// node tests/startup.cjs ADDON.node -- compiled N-API + synthetic C ABI, not HarmonyOS/Rust integration.
const assert = require('node:assert/strict');
const path = require('node:path');
const { once } = require('node:events');
const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
const addon = isMainThread ? path.resolve(process.argv[2]) : workerData.addon;
const host = require(addon);
const id = '0123456789abcdef0123456789abcdef';
const e = Number.MAX_SAFE_INTEGER;
const bytes = (n, seed) => Uint8Array.from({ length: n }, (_, i) => seed + i);
const badIntegers = [0, -1, 1.5, NaN, Infinity, -Infinity, e + 1, '1', 1n, new Number(1)];
async function rejects(name, args) {
  const promise = host[name](...args);
  assert.ok(promise instanceof Promise);
  await assert.rejects(promise, error => {
    assert.ok(error instanceof Error);
    assert.doesNotMatch(error.message, /DO_NOT_ECHO|synthetic-secret/);
    return true;
  });
}
async function invalidInputs(h) {
  const inputs = {
    startupRestore: [h, id, e, e, bytes(1, 0xf3)],
    startupAuth: [h, id, e, e, bytes(1, 0xfe), bytes(1, 0xf1)],
    credentialsSaved: [h, id, e, true, true, true],
    cancelAuth: [h, id, e],
  };
  const before = await host.call(h, 'privileged-calls');
  for (const [name, args] of Object.entries(inputs)) {
    await rejects(name, args.slice(0, -1));
    await rejects(name, [...args, true]);
    for (const value of [0, '', 'nf-0', 'nf-01', 'nf-18446744073709551616', new String(h)])
      await rejects(name, args.with(0, value));
    for (const value of [id.toUpperCase(), id.slice(1), id + '0', id + '\0DO_NOT_ECHO', new String(id)])
      await rejects(name, args.with(1, value));
    for (const value of badIntegers) await rejects(name, args.with(2, value));
    if (name.startsWith('startup')) {
      for (const value of badIntegers) await rejects(name, args.with(3, value));
    }
  }
  for (const value of [false, 0, 1, 'true', new Boolean(true), null])
    await rejects('credentialsSaved', inputs.credentialsSaved.with(5, value));
  for (const index of [3, 4]) {
    for (const value of [false, 0, 1, 'true', null, new Boolean(true)])
      await rejects('credentialsSaved', inputs.credentialsSaved.with(index, value));
  }
  const detached = bytes(32, 0xf3);
  structuredClone(detached.buffer, { transfer: [detached.buffer] });
  const resizable = new ArrayBuffer(64, { maxByteLength: 128 });
  const outside = new Uint8Array(resizable, 32, 32);
  resizable.resize(16);
  const wrong = [null, 'synthetic-secret', [], new Int8Array(32), new Uint8ClampedArray(32),
    new Uint16Array(32), new DataView(new ArrayBuffer(32)), new ArrayBuffer(32),
    new Uint8Array(new SharedArrayBuffer(32)), new Uint8Array(new SharedArrayBuffer(0)),
    new Proxy(new Uint8Array(32), {}), detached, outside];
  for (const [name, index, max] of [['startupRestore', 4, 16384], ['startupAuth', 4, 128], ['startupAuth', 5, 4096]]) {
    for (const value of [...wrong, new Uint8Array(max + 1)]) await rejects(name, inputs[name].with(index, value));
    if (name === 'startupAuth') await rejects(name, inputs[name].with(index, new Uint8Array()));
  }
  // Empty is an explicit absent-session sentinel, not a zero-length slice of other vault data.
  await rejects('startupRestore', inputs.startupRestore.with(4, new Uint8Array(8).subarray(8)));
  assert.equal(await host.call(h, 'privileged-calls'), before, 'rejected arguments reached the ABI');
}
async function test() {
  if (!isMainThread) {
    const h = await host.open('/auth-fixture');
    for (const [name, args] of [
      ['startupRestore', [workerData.foreign, id, e, e, new Uint8Array()]],
      ['startupAuth', [workerData.foreign, id, e, e, bytes(1, 0xfe), bytes(1, 0xf1)]],
      ['credentialsSaved', [workerData.foreign, id, e, true, true, true]],
      ['cancelAuth', [workerData.foreign, id, e]],
    ]) await assert.rejects(host[name](...args), /Unknown/);
    host.call(h, 'slow');
    const token = bytes(16384, 0xf3);
    for (let i = 0; i < 32; ++i) host.startupRestore(h, id, e, e, token);
    token.fill(0);
    parentPort.postMessage('queued');
    return;
  }
  const h = await host.open('/auth-fixture');
  await invalidInputs(h);
  let ticked = false;
  setTimeout(() => { ticked = true; }, 0);
  const slow = host.call(h, 'slow');
  const token = bytes(16384, 0xf3);
  const restored = host.startupRestore(h, id, e, e, token);
  structuredClone(token.buffer, { transfer: [token.buffer] });
  await slow;
  assert.equal(await restored, 0);
  assert.ok(ticked, 'startup work blocked the JS loop');

  const pass = bytes(4103, 0xea).subarray(7), user = pass.subarray(13, 13 + 128);
  const fallback = host.startupRestore(h, id, e, e, new Uint8Array());
  const authenticated = host.startupAuth(h, id, e, e, user, pass);
  pass.fill(0);
  assert.equal(await fallback, 3);
  assert.equal(await authenticated, 0, 'startup arguments were borrowed, reordered or truncated');
  assert.equal(await host.startupAuth(h, id, e, e, bytes(1, 0xfe), bytes(1, 0xf1)), -2, 'fallback reused');
  assert.equal(await host.credentialsSaved(h, id, e, true, true, true), 0);
  assert.equal(await host.credentialsSaved(h, id, e, false, false, true), 0);

  for (let rc = -8; rc <= 3; ++rc)
    assert.equal(await host.startupRestore(h, id, rc + 9, e, bytes(1, 0xf3)), rc);
  for (const epoch of [13, 14]) await rejects('startupRestore', [h, id, epoch, e, bytes(1, 0xf3)]);
  for (let rc = -8; rc <= 2; ++rc) {
    const attempt = rc + 9;
    assert.equal(await host.startupRestore(h, id, e, attempt, new Uint8Array()), 3);
    assert.equal(await host.startupAuth(h, id, e, attempt, bytes(1, 0xfe), bytes(1, 0xf1)), rc);
  }
  for (const attempt of [12, 13]) {
    assert.equal(await host.startupRestore(h, id, e, attempt, new Uint8Array()), 3);
    await rejects('startupAuth', [h, id, e, attempt, bytes(1, 0xfe), bytes(1, 0xf1)]);
  }
  for (let rc = -8; rc <= 0; ++rc) {
    assert.equal(await host.credentialsSaved(h, id, rc + 9, true, true, true), rc);
    assert.equal(await host.cancelAuth(h, id, rc + 9), rc);
  }
  for (const epoch of [10, 11]) {
    await rejects('credentialsSaved', [h, id, epoch, true, true, true]);
    await rejects('cancelAuth', [h, id, epoch]);
  }
  assert.equal(await host.startupRestore(h, id, e, e, new Uint8Array()), 3);
  assert.equal(await host.cancelAuth(h, id, e), 0);
  assert.equal(await host.startupAuth(h, id, e, e, bytes(1, 0xfe), bytes(1, 0xf1)), -2);
  const other = await host.open('/other');
  assert.equal(await host.startupRestore(other, id, e, e, new Uint8Array()), -2);
  assert.equal(await host.credentialsSaved(other, id, e, true, true, true), -2);
  assert.equal(await host.cancelAuth(other, id, e), -2);
  await host.close(other);
  const worker = new Worker(__filename, { workerData: { addon, foreign: h } });
  assert.deepEqual(await once(worker, 'message'), ['queued']);
  await worker.terminate();
  assert.equal(await host.call(h, 'stats'), '1:0');
  const closed = host.close(h);
  await assert.rejects(host.startupRestore(h, id, e, e, new Uint8Array()), /Unknown/);
  await closed;
  console.log('Startup/credential receipt Node-API fixture: PASS (mock Rust, not HarmonyOS SDK/device)');
}
test().catch(error => { console.error(error); process.exitCode = 1; });
