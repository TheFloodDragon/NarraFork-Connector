// Real POSIX file operations through the compiled N-API host; no HarmonyOS SDK/device coverage.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { once } = require('node:events');
const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
const addon = isMainThread ? path.resolve(process.argv[2]) : workerData.addon;
const host = require(addon);
fs.mkdirSync(path.join(__dirname, 'build'), { recursive: true });
const root = isMainThread ? fs.mkdtempSync(path.join(__dirname, 'build', 'files-fixture-')) : workerData.dir;
let sequence = 0;
function empty(name = `file-${++sequence}`) {
  const filename = path.join(root, name), fd = fs.openSync(filename, 'wx+', 0o600);
  fs.fchmodSync(fd, 0o660); // Emulate FileKit's documented default before securing it.
  return { filename, fd };
}
function descriptors(filename) {
  return fs.readdirSync('/proc/self/fd').filter(fd => {
    try {
      const target = fs.readlinkSync(`/proc/self/fd/${fd}`);
      return target === filename || target === `${filename} (deleted)`;
    } catch { return false; }
  }).length;
}
async function rejects(name, args) {
  const p = host[name](...args);
  assert.ok(p instanceof Promise);
  await assert.rejects(p, error => {
    assert.ok(error instanceof Error);
    assert.doesNotMatch(error.message, /DO_NOT_ECHO|files-fixture-/);
    return true;
  });
}
async function test() {
  if (!isMainThread) {
    await host.open('/files');
    host.createDownloadStage(root);
    parentPort.postMessage('submitted');
    // Block delivery, not the native worker. Termination must erase its completed-but-undelivered owned FD.
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
    return;
  }
  const h = await host.open('/files');
  try {
    for (const name of ['secureFile', 'createDownloadStage']) {
      await rejects(name, []);
      await rejects(name, [null, null]);
    }
    for (const fd of [-1, 0.5, NaN, Infinity, 2 ** 31, '1', 1n, new Number(1), null]) await rejects('secureFile', [fd]);
    for (const dir of [null, 0, '', 'relative', '/', '/DO_NOT_ECHO\0hidden', root + '/', root + '/.', root + '/..',
      root + '//new', root + '/../new', root + '/./new', '/' + 'x'.repeat(4096), new String(root)])
      await rejects('createDownloadStage', [dir]);
    await rejects('createDownloadStage', [path.join(root, 'DO_NOT_ECHO-missing')]);

    const file = empty();
    const original = file.fd, slow = host.call(h, 'slow');
    const secured = host.secureFile(original);
    fs.closeSync(original);
    const replacement = empty('replacement');
    assert.equal(replacement.fd, original, 'FD reuse precondition failed');
    fs.writeSync(replacement.fd, 'replacement must remain unchanged');
    assert.equal(await secured, 0); await slow;
    assert.equal(fs.statSync(file.filename).mode & 0o7777, 0o600, 'worker lost its independent FD');
    assert.equal(fs.statSync(file.filename).size, 0);
    assert.equal(descriptors(file.filename), 0, 'secureFile kept the owned duplicate after completion');
    assert.equal(fs.fstatSync(replacement.fd).mode & 0o7777, 0o660);
    assert.equal(fs.readFileSync(replacement.filename, 'utf8'), 'replacement must remain unchanged');
    fs.closeSync(replacement.fd);

    const nonempty = empty(), unlinked = empty(), shared = empty(), mutated = empty();
    fs.writeSync(nonempty.fd, 'synthetic secret must not be rewritten');
    fs.unlinkSync(unlinked.filename);
    fs.linkSync(shared.filename, shared.filename + '.link');
    const directory = fs.openSync(root, 'r'), device = fs.openSync('/dev/null', 'r');
    try {
      for (const fd of [nonempty.fd, unlinked.fd, shared.fd, directory, device]) assert.equal(await host.secureFile(fd), -1);
      assert.equal(fs.fstatSync(nonempty.fd).mode & 0o7777, 0o660);
      assert.equal(fs.fstatSync(unlinked.fd).mode & 0o7777, 0o660);
      assert.equal(fs.fstatSync(shared.fd).mode & 0o7777, 0o660);
      assert.equal(fs.readFileSync(nonempty.filename, 'utf8'), 'synthetic secret must not be rewritten');
      const wait = host.call(h, 'slow'), pending = host.secureFile(mutated.fd);
      fs.writeSync(mutated.fd, 'changed while queued');
      assert.equal(await pending, -1); await wait;
      assert.equal(fs.fstatSync(mutated.fd).mode & 0o7777, 0o660, 'file-state check happened only at admission');
    } finally {
      for (const fd of [nonempty.fd, unlinked.fd, shared.fd, mutated.fd, directory, device]) fs.closeSync(fd);
    }

    const stagingDir = path.join(root, 'private cache with spaces');
    fs.mkdirSync(stagingDir); fs.chmodSync(stagingDir, 0o770);
    const staged = await host.createDownloadStage(stagingDir);
    assert.equal(typeof staged, 'number'); assert.ok(Number.isSafeInteger(staged) && staged >= 0);
    const state = fs.fstatSync(staged);
    assert.ok(state.isFile()); assert.equal(state.size, 0); assert.equal(state.nlink, 0);
    assert.equal(state.uid, process.getuid()); assert.equal(state.mode & 0o7777, 0o600);
    assert.equal(fs.statSync(stagingDir).mode & 0o7777, 0o700);
    const flags = Number.parseInt(/^flags:\s+([0-7]+)$/m.exec(fs.readFileSync(`/proc/self/fdinfo/${staged}`, 'utf8'))[1], 8);
    assert.ok(flags & 0o2000000, 'caller-owned staging FD is not CLOEXEC');
    assert.deepEqual(fs.readdirSync(stagingDir), []);
    fs.rmdirSync(stagingDir); // The file survives only through its caller-owned descriptor.
    const payload = 'caller owns this descriptor';
    fs.writeSync(staged, payload);
    fs.fsyncSync(staged);
    const read = Buffer.alloc(Buffer.byteLength(payload));
    assert.equal(fs.readSync(staged, read, 0, read.length, 0), read.length);
    assert.equal(read.toString(), payload);
    fs.closeSync(staged);
    assert.equal(descriptors(path.join(stagingDir, 'stage')), 0);

    const collision = path.join(root, 'collision'); fs.mkdirSync(collision);
    const existing = path.join(collision, 'stage');
    fs.writeFileSync(existing, 'existing destination must not change', { mode: 0o640 });
    await rejects('createDownloadStage', [collision]);
    assert.equal(fs.readFileSync(existing, 'utf8'), 'existing destination must not change');
    assert.equal(fs.statSync(existing).mode & 0o777, 0o640);
    fs.unlinkSync(existing);
    const target = path.join(root, 'symlink-target'); fs.writeFileSync(target, 'do not follow');
    fs.symlinkSync(target, existing);
    await rejects('createDownloadStage', [collision]);
    assert.equal(fs.readFileSync(target, 'utf8'), 'do not follow');
    assert.ok(fs.lstatSync(existing).isSymbolicLink()); fs.unlinkSync(existing);
    fs.mkdirSync(existing);
    await rejects('createDownloadStage', [collision]);
    assert.ok(fs.statSync(existing).isDirectory());
    const directoryLink = path.join(root, 'directory-link'); fs.symlinkSync(collision, directoryLink);
    await rejects('createDownloadStage', [directoryLink]);
    await rejects('createDownloadStage', [directoryLink + '/']);
    await rejects('createDownloadStage', [target]);

    const workerDir = path.join(root, 'undelivered'); fs.mkdirSync(workerDir);
    const watcher = fs.watch(workerDir), changed = once(watcher, 'change');
    const worker = new Worker(__filename, { workerData: { addon, dir: workerDir } });
    let timeout;
    try {
      const deadline = new Promise((_, reject) => { timeout = setTimeout(() => reject(new Error('fixture worker timed out')), 15000); });
      assert.deepEqual(await Promise.race([once(worker, 'message'), deadline]), ['submitted']);
      await Promise.race([changed, deadline]);
      await worker.terminate();
      assert.equal(descriptors(path.join(workerDir, 'stage')), 0, 'shutdown leaked a completed but undelivered FD');
      assert.equal(await host.call(h, 'stats'), '1:0');
    } finally {
      clearTimeout(timeout); watcher.close(); await worker.terminate();
    }
    console.log('Private-file Node-API fixture: PASS (real O_EXCL/permissions/FD reuse/teardown; not HarmonyOS SDK/device)');
  } finally {
    await host.close(h);
    fs.rmSync(root, { recursive: true, force: true });
  }
}
test().catch(error => { console.error(error); process.exitCode = 1; });
