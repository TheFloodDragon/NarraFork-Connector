const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');
const { webcrypto } = require('node:crypto');

const sourceFile = path.resolve(__dirname, '../app/src/main/java/dev/narrafork/connector/WebDocumentScript.kt');
const source = fs.readFileSync(sourceFile, 'utf8');
const bootstrap = source.match(/private val bootstrap = """([\s\S]*?)"""/)?.[1];
assert.ok(bootstrap, 'document-start script is embedded as the reviewed Kotlin raw string');

function harness(initialToken) {
  const listeners = new Map();
  class Storage {
    constructor() { this.values = new Map(); }
    getItem(key) { return this.values.has(key) ? this.values.get(key) : null; }
    setItem(key, value) { this.values.set(String(key), String(value)); }
    removeItem(key) { this.values.delete(String(key)); }
    clear() { this.values.clear(); }
  }
  class Anchor {
    constructor() { this.href = ''; this.download = 'export.html'; this.downloadAttribute = true; this.clicks = 0; }
    hasAttribute(name) { return name === 'download' && this.downloadAttribute; }
    click() { this.clicks++; }
  }
  class TestURL extends URL {}
  let objectUrl = 0;
  TestURL.createObjectURL = () => `blob:https://server.test/${++objectUrl}`;
  TestURL.revokeObjectURL = () => {};
  const hostPosts = [];
  const secretPosts = [];
  const host = { postMessage: value => hostPosts.push(JSON.parse(value)), onmessage: null };
  const secret = { postMessage: value => secretPosts.push(value) };
  const storage = new Storage();
  if (initialToken !== null) storage.setItem('narrafork_token', initialToken);
  const win = { top: null, open: () => null };
  win.top = win;
  const document = { addEventListener: (name, callback) => listeners.set(`document:${name}`, callback) };
  const timeouts = new Map();
  let timerId = 0;
  const context = {
    window: win, document, location: { origin: 'https://server.test', pathname: '/nf/home' },
    localStorage: storage, Storage, HTMLAnchorElement: Anchor, NarraForkHost: host, NarraForkSession: secret,
    URL: TestURL, Blob, crypto: webcrypto, btoa: value => Buffer.from(value, 'binary').toString('base64'),
    addEventListener: (name, callback) => listeners.set(name, callback),
    queueMicrotask: callback => queueMicrotask(callback),
    setTimeout: callback => { const id = ++timerId; timeouts.set(id, callback); return id; },
    clearTimeout: id => timeouts.delete(id),
    setInterval: callback => { const id = ++timerId; timeouts.set(id, callback); return id; },
    clearInterval: id => timeouts.delete(id),
  };
  vm.runInNewContext(`(${bootstrap})('https://server.test/nf/')`, context, { timeout: 1000 });
  win.__nfHostDocumentReady('a'.repeat(32));
  const hello = hostPosts.at(-1);
  host.onmessage({ data: JSON.stringify({ op: 'ready', nonce: hello.nonce, document: hello.document }) });
  return { host, secretPosts, hostPosts, storage, Anchor, TestURL, win, timeouts };
}

test('present, absent and read-failed token changes stay observable during an outstanding candidate', async () => {
  const h = harness('nfs_tokenA');
  const initial = h.hostPosts.filter(item => item.op === 'sessionChanged').at(-1);
  assert.equal(initial.state, 'present');
  h.host.onmessage({ data: JSON.stringify({ op: 'session', permit: 'b'.repeat(32), nonce: initial.nonce, document: initial.document }) });
  const secret = h.secretPosts.at(-1).split('\n');
  assert.equal(secret[3], 'present');
  assert.equal(secret[4], 'nfs_tokenA');

  h.storage.setItem('narrafork_token', 'nfs_tokenB');
  await new Promise(resolve => setImmediate(resolve));
  const changed = h.hostPosts.filter(item => item.op === 'sessionChanged').at(-1);
  assert.equal(changed.state, 'present');
  assert.ok(changed.revision > initial.revision);

  h.storage.removeItem('narrafork_token');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.hostPosts.filter(item => item.op === 'sessionChanged').at(-1).state, 'absent');

  h.storage.setItem('narrafork_token', 'nfs_tokenC');
  await new Promise(resolve => setImmediate(resolve));
  h.storage.getItem = () => { throw new Error('synthetic blocked storage'); };
  // A native read challenges the fixed key again; the result distinguishes failure from absence.
  const latest = h.hostPosts.filter(item => item.op === 'sessionChanged').at(-1);
  h.host.onmessage({ data: JSON.stringify({ op: 'verifySession', permit: 'c'.repeat(32), nonce: latest.nonce, document: latest.document }) });
  assert.equal(h.secretPosts.at(-1).split('\n')[3], 'failed');
});

test('every post-candidate verification permit reads the current fixed key again', async () => {
  const h = harness('nfs_tokenA');
  const changed = h.hostPosts.filter(item => item.op === 'sessionChanged').at(-1);
  const read = permit => h.host.onmessage({ data: JSON.stringify({
    op: 'verifySession', permit, nonce: changed.nonce, document: changed.document,
  }) });
  read('d'.repeat(32));
  assert.equal(h.secretPosts.at(-1).split('\n')[4], 'nfs_tokenA');
  read('e'.repeat(32));
  assert.equal(h.secretPosts.at(-1).split('\n')[4], 'nfs_tokenA');
  h.storage.setItem('narrafork_token', 'nfs_tokenB');
  await new Promise(resolve => setImmediate(resolve));
  read('f'.repeat(32));
  const final = h.secretPosts.at(-1).split('\n');
  assert.equal(final[3], 'present');
  assert.equal(final[4], 'nfs_tokenB');
  assert.ok(Number(final[2]) > Number(changed.revision));
});

test('a rejected Blob reaches a terminal finish and a later export can start', () => {
  const h = harness(null);
  const blobUrl = h.TestURL.createObjectURL(new Blob(['safe export']));
  const anchor = new h.Anchor();
  anchor.href = blobUrl;
  anchor.click();
  const first = h.hostPosts.filter(item => item.op === 'blob').at(-1);
  assert.ok(first);
  h.host.onmessage({ data: JSON.stringify({ op: 'finish', id: first.id, nonce: first.nonce, document: first.document }) });

  anchor.click();
  const transfers = h.hostPosts.filter(item => item.op === 'blob');
  assert.equal(transfers.length, 2);
  assert.notEqual(transfers[0].id, transfers[1].id);
});
