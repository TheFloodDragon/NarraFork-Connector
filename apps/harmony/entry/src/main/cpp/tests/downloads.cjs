// Linux Node-API fixture: real addon/FDs, synthetic core, no HTTP and no HarmonyOS SDK/device.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { once } = require('node:events');
const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
const addon = isMainThread ? path.resolve(process.argv[2]) : workerData.addon;
const host = require(addon);
const id = '0123456789abcdef0123456789abcdef', profile = 'fedcba9876543210fedcba9876543210';
const e = Number.MAX_SAFE_INTEGER, maxLimit = 1 << 30;
const targetText = 'https://fixture.invalid/nf/api/shares/file?token=synthetic-download-capability';
const target = () => new TextEncoder().encode(targetText);
const bytes = (n, seed) => Uint8Array.from({ length: n }, (_, i) => seed + i);
const badIntegers = [0, -1, 1.5, NaN, Infinity, e + 1, '1', 1n, new Number(1)];
fs.mkdirSync(path.join(__dirname, 'build'), { recursive: true });
const dir = isMainThread ? fs.mkdtempSync(path.join(__dirname, 'build', 'download-fixture-')) : workerData.dir;
let sequence = 0;
function stage() {
  const name = path.join(dir, `stage-${++sequence}`);
  const fd = fs.openSync(name, 'wx+', 0o600);
  fs.unlinkSync(name);
  return { fd, name };
}
function close(file) { if (file.fd >= 0) { fs.closeSync(file.fd); file.fd = -1; } }
function descriptors(name) {
  return fs.readdirSync('/proc/self/fd').filter(fd => {
    try { return fs.readlinkSync(`/proc/self/fd/${fd}`) === `${name} (deleted)`; } catch { return false; }
  }).length;
}
async function rejects(name, args) {
  const p = host[name](...args);
  assert.ok(p instanceof Promise);
  await assert.rejects(p, error => {
    assert.ok(error instanceof Error);
    assert.doesNotMatch(error.message, /synthetic-download-capability|fixture\.invalid|DO_NOT_ECHO/);
    return true;
  });
}
async function invalidInputs(h) {
  const file = stage();
  const inputs = {
    downloadStart: [h, id, e, profile, target(), file.fd, 1024, true],
    exportMethods: [h, id, e, profile, true],
    exportDownload: [h, id, e, profile, 7, 1, bytes(1, 0xf1), bytes(1, 0xf2), bytes(1, 0xf5), file.fd, 1024, true],
    readerShareDownload: [h, id, e, profile, 'narrator-fixture', e, file.fd, 1024, true],
  };
  const before = await host.call(h, 'download-calls');
  try {
    for (const [name, args] of Object.entries(inputs)) {
      await rejects(name, args.slice(0, -1));
      await rejects(name, [...args, true]);
      for (const value of [0, '', 'nf-0', 'nf-01', 'nf-18446744073709551616', new String(h)])
        await rejects(name, args.with(0, value));
      for (const index of [1, 3]) {
        const value = args[index];
        for (const bad of [value.toUpperCase(), value.slice(1), value + '0', value + '\0DO_NOT_ECHO',
          'nf_share_' + value, new String(value)]) await rejects(name, args.with(index, bad));
      }
      for (const value of badIntegers) await rejects(name, args.with(2, value));
      for (const value of [false, 0, 1, 'true', new Boolean(true), null]) await rejects(name, args.with(-1, value));
      if (name !== 'exportMethods') {
        for (const value of [-1, 1.5, NaN, Infinity, 2 ** 31, '1', 1n, new Number(file.fd)])
          await rejects(name, args.with(-3, value));
        for (const value of [...badIntegers, maxLimit + 1]) await rejects(name, args.with(-2, value));
      }
    }
    for (const name of ['downloadStatus', 'downloadCancel', 'downloadRelease', 'downloadCommit']) {
      await rejects(name, [h]); await rejects(name, [h, 'dj-1', null]);
      for (const job of [0, 1n, '', 'nf-1', 'dj-0', 'dj-01', 'dj--1', 'dj-+1', 'dj-1 ', 'dj-1\0DO_NOT_ECHO',
        'dj-18446744073709551616', new String('dj-1')]) await rejects(name, [h, job]);
      await rejects(name, [0, 'dj-1']);
    }
    const detached = target(); structuredClone(detached.buffer, { transfer: [detached.buffer] });
    const backing = new ArrayBuffer(64, { maxByteLength: 128 }), outside = new Uint8Array(backing, 32, 32);
    backing.resize(16);
    const wrong = [null, targetText, [], new ArrayBuffer(32), new DataView(new ArrayBuffer(32)), new Int8Array(32),
      new Uint8ClampedArray(32), new Uint16Array(32), new Uint8Array(new SharedArrayBuffer(32)),
      new Proxy(target(), {}), detached, outside];
    for (const [name, index, max] of [['downloadStart', 4, 8192], ['exportDownload', 6, 4096],
      ['exportDownload', 7, 128], ['exportDownload', 8, 4096]]) {
      for (const value of [...wrong, new Uint8Array(), new Uint8Array(max + 1)])
        await rejects(name, inputs[name].with(index, value));
    }
    for (const value of [0, -1, 8, 256, 1.5, NaN, '7', 7n]) await rejects('exportDownload', inputs.exportDownload.with(4, value));
    for (const value of [0, -1, 3, 256, 1.5, NaN, '1', 1n]) await rejects('exportDownload', inputs.exportDownload.with(5, value));
    await rejects('exportDownload', inputs.exportDownload.with(4, 3));
    await rejects('exportDownload', inputs.exportDownload.with(4, 3).with(5, 0));
    for (const value of ['', 'n'.repeat(129), 'n\0DO_NOT_ECHO', new String('narrator-fixture')])
      await rejects('readerShareDownload', inputs.readerShareDownload.with(4, value));
    for (const value of badIntegers) await rejects('readerShareDownload', inputs.readerShareDownload.with(5, value));

    const linkedName = path.join(dir, 'linked');
    const linked = fs.openSync(linkedName, 'wx+', 0o600), directory = fs.openSync(dir, 'r'), device = fs.openSync('/dev/null', 'w');
    const nonempty = stage(), broad = stage();
    fs.writeSync(nonempty.fd, 'not empty'); fs.fchmodSync(broad.fd, 0o644);
    const readName = path.join(dir, 'read-only');
    fs.writeFileSync(readName, '', { flag: 'wx', mode: 0o600 });
    const readOnly = fs.openSync(readName, 'r'); fs.unlinkSync(readName);
    try {
      for (const fd of [linked, directory, device, nonempty.fd, broad.fd, readOnly])
        await rejects('downloadStart', inputs.downloadStart.with(5, fd));
    } finally {
      for (const fd of [linked, directory, device, readOnly]) fs.closeSync(fd);
      close(nonempty); close(broad); fs.unlinkSync(linkedName);
    }
    assert.equal(await host.call(h, 'download-calls'), before, 'invalid input/state crossed the native ABI');
    assert.equal(descriptors(file.name), 1, 'admission rejection leaked FD duplicates');
  } finally { close(file); }
}
async function test() {
  if (!isMainThread) {
    const h = await host.open('/download-fixture');
    await assert.rejects(host.downloadStatus(workerData.foreign, workerData.job), /Unknown/);
    const active = stage();
    await host.downloadStart(h, id, e, profile, target(), active.fd, 1024, true);
    close(active);
    host.call(h, 'slow');
    const queued = stage(), value = target();
    for (let i = 0; i < 32; ++i) host.downloadStart(h, id, e, profile, value, queued.fd, 1024, true);
    close(queued); value.fill(0);
    parentPort.postMessage('queued');
    return;
  }
  const h = await host.open('/download-fixture');
  try {
    await invalidInputs(h);
    assert.deepEqual(JSON.parse(await host.exportMethods(h, id, e, profile, true)), {
      ok: true, data: { totp: true, backupCode: true, passkey: false },
    });
    let ticked = false; setTimeout(() => { ticked = true; }, 0);
    const slow = host.call(h, 'slow'), original = stage();
    const observer = fs.openSync(`/proc/self/fd/${original.fd}`, 'r');
    const callerFd = original.fd, value = target();
    const pending = host.downloadStart(h, id, e, profile, value, callerFd, 1024, true);
    value.fill(0); close(original);
    const replacement = fs.openSync(path.join(dir, 'replacement'), 'wx+', 0o600);
    assert.equal(replacement, callerFd, 'FD reuse precondition failed');
    const job = await pending; await slow;
    assert.ok(ticked);
    assert.equal(job, 'dj-18446744073709551615', 'u64 download ID lost precision');
    assert.equal(descriptors(original.name), 2, 'bridge must close its duplicate after the ABI returns');
    const payload = Buffer.alloc(128);
    const n = fs.readSync(observer, payload, 0, payload.length, 0);
    assert.equal(payload.subarray(0, n).toString(), 'synthetic-staged-by-core\n');
    assert.equal(fs.fstatSync(replacement).size, 0, 'native worker used a closed/reused caller descriptor');
    fs.closeSync(replacement);
    const snapshot = await host.downloadStatus(h, job);
    assert.ok(snapshot.includes('18446744073709551615'));
    assert.doesNotMatch(snapshot, /fixture\.invalid|synthetic-download-capability|target|password|passphrase/);
    assert.equal(JSON.parse(snapshot).data.state, 'ready', 'staged must not be called saved');
    const other = await host.open('/download-fixture');
    assert.equal(JSON.parse(await host.downloadStatus(other, job)).error, 'unknownDownload');
    for (const action of ['downloadCancel', 'downloadRelease', 'downloadCommit']) assert.equal(await host[action](other, job), -1);
    await host.close(other);
    assert.equal(await host.downloadCommit(h, job), 0);
    assert.equal(JSON.parse(await host.downloadStatus(h, job)).data.state, 'completed');
    assert.equal(await host.downloadCommit(h, job), -1);
    assert.equal(await host.downloadRelease(h, job), 0);
    assert.equal(descriptors(original.name), 1, 'Rust fixture did not relinquish its owned FD');
    fs.closeSync(observer);
    assert.equal(descriptors(original.name), 0);
    assert.equal(await host.downloadRelease(h, job), -1);
    assert.equal(JSON.parse(await host.downloadStatus(h, job)).error, 'unknownDownload');

    for (const selection of [1, 2, 3, 4, 7]) {
      const file = stage();
      const backing = bytes(4100, 0xf1), providers = Boolean(selection & 4);
      const pass = providers ? backing.subarray(0, 4096) : new Uint8Array();
      const code = providers ? backing.subarray(1, 129) : new Uint8Array();
      const phrase = providers ? backing.subarray(4, 4100) : new Uint8Array();
      const wait = host.call(h, 'slow');
      const started = host.exportDownload(h, id, e, profile, selection, providers ? 2 : 0,
        pass, code, phrase, file.fd, maxLimit, true);
      backing.fill(0); close(file);
      const exported = await started; await wait;
      assert.match(exported, /^dj-[1-9][0-9]*$/);
      assert.equal(await host.downloadRelease(h, exported), 0);
      assert.equal(descriptors(file.name), 0);
    }
    const shared = stage();
    const share = await host.readerShareDownload(h, id, e, profile, 'narrator-fixture', e, shared.fd, 1024, true);
    close(shared);
    assert.equal(await host.downloadRelease(h, share), 0);

    const receiving = stage();
    const inFlight = await host.downloadStart(h, id, 6, profile, target(), receiving.fd, 1024, true);
    close(receiving);
    assert.equal(await host.downloadCommit(h, inFlight), -1);
    assert.equal(await host.downloadCancel(h, inFlight), 0);
    assert.equal(JSON.parse(await host.downloadStatus(h, inFlight)).data.state, 'cancelled');
    assert.equal(await host.downloadCommit(h, inFlight), -1);
    assert.equal(await host.downloadRelease(h, inFlight), 0);

    for (const epoch of [2, 3]) {
      const file = stage();
      const bad = await host.downloadStart(h, id, epoch, profile, target(), file.fd, 1024, true);
      close(file);
      await rejects('downloadStatus', [h, bad]);
      await rejects('exportMethods', [h, id, epoch, profile, true]);
      assert.equal(await host.downloadRelease(h, bad), 0);
      assert.equal(await host.call(h, 'stats'), '1:0', 'returned Rust allocation was not freed');
    }
    for (const epoch of [4, 5]) {
      const owner = await host.open('/download-fixture'), file = stage();
      const bad = await host.downloadStart(owner, id, epoch, profile, target(), file.fd, 1024, true);
      close(file);
      for (const action of ['downloadCancel', 'downloadRelease', 'downloadCommit']) await rejects(action, [owner, bad]);
      await host.close(owner);
      assert.equal(descriptors(file.name), 0);
    }
    for (const name of ['downloadStart', 'exportDownload', 'readerShareDownload']) {
      const file = stage();
      const args = name === 'downloadStart' ? [h, id, 1, profile, target(), file.fd, 1024, true] :
        name === 'exportDownload' ? [h, id, 1, profile, 1, 0, new Uint8Array(), new Uint8Array(), new Uint8Array(), file.fd, 1024, true] :
        [h, id, 1, profile, 'narrator-fixture', e, file.fd, 1024, true];
      await rejects(name, args);
      assert.equal(descriptors(file.name), 1, 'native refusal leaked bridge FD');
      close(file);
    }
    const changed = stage(), wait = host.call(h, 'slow');
    const changedStart = host.downloadStart(h, id, e, profile, target(), changed.fd, 1024, true);
    fs.writeSync(changed.fd, 'changed while queued');
    await assert.rejects(changedStart, /Download unavailable/); await wait;
    assert.equal(descriptors(changed.name), 1); close(changed);

    const queued = stage(), blocking = host.call(h, 'slow');
    const refused = Array.from({ length: 80 }, () => host.downloadStart('nf-999999999', id, e, profile, target(), queued.fd, 1024, true));
    const settled = await Promise.allSettled([blocking, ...refused]);
    assert.equal(settled.filter(row => row.status === 'rejected' && /busy/.test(row.reason.message)).length, 17);
    assert.equal(descriptors(queued.name), 1, 'queue rejection leaked owned descriptors'); close(queued);

    const workerDir = path.join(dir, 'worker'); fs.mkdirSync(workerDir);
    const worker = new Worker(__filename, { workerData: { addon, foreign: h, job, dir: workerDir } });
    assert.deepEqual(await once(worker, 'message'), ['queued']);
    await worker.terminate();
    assert.equal(await host.call(h, 'stats'), '1:0');
    assert.equal(await host.call(h, 'download-jobs'), '0', 'environment shutdown stranded a native job');
    for (const name of ['stage-1', 'stage-2']) assert.equal(descriptors(path.join(workerDir, name)), 0);
    const closed = host.close(h);
    await assert.rejects(host.downloadStatus(h, job), /Unknown/); await closed;
    console.log('Download/export/share Node-API fixture: PASS (mock Rust, real FD lifetime; not HarmonyOS SDK/device)');
  } finally {
    await host.close(h).catch(() => {});
    fs.rmSync(dir, { recursive: true, force: true });
  }
}
test().catch(error => { console.error(error); process.exitCode = 1; });
