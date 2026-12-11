// node tests/bridge.cjs ABSOLUTE_PATH_TO_TEST_ADDON.node
const assert = require('node:assert/strict');
const path = require('node:path');
const { once } = require('node:events');
const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
const addon = isMainThread ? path.resolve(process.argv[2]) : workerData.addon;
const host = require(addon);
async function test() {
  if (!isMainThread) {
    const h = await host.open('/worker');
    await assert.rejects(host.call(workerData.foreign, 'stats'), /Unknown/);
    host.call(h, 'slow'); // Termination while this Rust call is in flight, with an open handle.
    parentPort.postMessage('ready');
    return;
  }
  for (const args of [[], [null], [0], [''], ['relative'], ['/x\0hidden'], ['/x', 1], ['/x', new Uint8Array(31)],
    ['/x', new Uint8Array(33)], ['/x', new Int8Array(32)], ['/x', new Uint8Array(32), null]]) {
    const p = host.open(...args); assert.ok(p instanceof Promise); await assert.rejects(p);
  }
  await assert.rejects(host.open('/invalid'));
  const h = await host.open('/files');
  assert.equal(typeof h, 'string');
  assert.equal(await host.call(h, 'a'), 'call:a');
  assert.equal(await host.callNative(h, 'a'), 'native:a');
  const serverId = 'a'.repeat(32), narratorId = 'story', paneHandle = Number.MAX_SAFE_INTEGER;
  for (const request of [
    { op: 'reader.open', narratorId, manual: false },
    { op: 'reader.preview', narratorId, paneHandle, beforeSeq: 4 },
    { op: 'reader.release', narratorId, paneHandle },
    { op: 'reader.recent' }, { op: 'reader.forget' }, { op: 'service.status' },
  ]) {
    const body = JSON.stringify({ ...request, serverId });
    assert.equal(await host.call(h, body), 'call:' + body);
  }
  for (const allow of [true, false]) {
    const body = JSON.stringify({ op: 'service.streaming', serverId, authEpoch: 7, allow });
    assert.equal(await host.callNative(h, body), 'native:' + body);
  }
  const backing = Uint8Array.from({length: 34}, (_, i) => 0x9f + i);
  const key = backing.subarray(1, 33);
  const pending = host.call(h, 'slow');
  const keyed = host.open('/key-fixture', key);
  key.fill(0);
  await pending;
  await host.close(await keyed);
  for (const key of [0, '', 'nf-0', 'nf-01', 'nf-18446744073709551616', 'nf--1']) await assert.rejects(host.call(key, 'a'));
  for (const input of ['null', 'large', 'a\0b', 'x'.repeat(32769), {}, 0, '']) await assert.rejects(host.call(h, input));
  assert.equal(await host.call(h, 'stats'), '1:0');
  let ticked = false;
  const slow = host.call(h, 'slow');
  setTimeout(() => { ticked = true; }, 5);
  const order = [slow, host.callNative(h, 'last'), host.close(h), host.call(h, 'late')];
  const settled = await Promise.allSettled(order);
  assert.ok(ticked); assert.deepEqual(settled.map(r => r.status), ['fulfilled', 'fulfilled', 'fulfilled', 'rejected']);
  assert.equal(settled[1].value, 'native:last'); assert.equal(settled[2].value, undefined);
  await assert.rejects(host.close(h));
  const next = await host.open('/next'); assert.notEqual(h, next);
  const filled = Array.from({length: 80}, () => host.call(next, 'x'));
  assert.equal((await Promise.allSettled(filled)).filter(r => r.status === 'rejected').length, 16);
  const worker = new Worker(__filename, { workerData: { addon, foreign: next }});
  assert.deepEqual(await once(worker, 'message'), ['ready']); await worker.terminate();
  assert.equal(await host.call(next, 'stats'), '1:0');
  await host.close(next); console.log('Node-API host fixture: PASS (not a HarmonyOS SDK/device test)');
}
test().catch(err => { console.error(err); process.exitCode = 1; });
