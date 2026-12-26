const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const script = fs.readFileSync(path.join(__dirname, '../src/main/assets/embedded-guard/credentials.js'), 'utf8');

function start(options = {}) {
  const events = new Map(), timers = new Map(), ports = [], reads = [], sent = [];
  let sequence = 0, token = options.token ?? 'nfs_synthetic_session_alpha', readFails = false;
  const document = {
    visibilityState: options.hidden ? 'hidden' : 'visible',
    addEventListener(name, callback) { events.set(name, callback); },
  };
  const window = {addEventListener(name, callback) { events.set(name, callback); }};
  window.top = options.frame ? {} : window;
  const location = {href: 'https://fixture.invalid/nf/', protocol: options.protocol ?? 'https:'};
  const browser = {
    extension: {inIncognitoContext: options.private === true},
    runtime: {connectNative(name) {
      assert.equal(name, 'embedded_credentials');
      let receive, disconnected;
      const port = {
        closed: false,
        onMessage: {addListener(callback) { receive = callback; }},
        onDisconnect: {addListener(callback) { disconnected = callback; }},
        postMessage(value) { assert.equal(typeof value, 'string'); sent.push(value); },
        disconnect() { this.closed = true; disconnected?.(); },
        fromNative(value) { receive(value); },
      };
      ports.push(port);
      return port;
    }},
  };
  const context = vm.createContext({window, document, location, browser,
    localStorage: {getItem(key) { reads.push(key); if (readFails) throw new Error('synthetic read failure'); return token; }},
    setTimeout(callback) { const id = ++sequence; timers.set(id, callback); return id; },
    clearTimeout(id) { timers.delete(id); },
  });
  vm.runInContext(script, context);
  return {
    ports, reads, sent, events, document, location,
    change(value) { token = value; },
    failRead(value = true) { readFails = value; },
    send(type, version = 1, extra = {}) { ports.at(-1).fromNative({type, version, ...extra}); },
    tick() { const [id, callback] = timers.entries().next().value ?? []; if (callback) { timers.delete(id); callback(); } },
  };
}

test('fixed storage key is unread until a native grant, never a page message', () => {
  const fixture = start();
  fixture.tick(); fixture.tick();
  assert.equal(fixture.reads.length, 0);
  assert.deepEqual(fixture.sent, []);
  assert.equal(fixture.events.has('message'), false);
  fixture.send('read');
  assert.deepEqual(fixture.reads, ['narrafork_token']);
  assert.deepEqual(fixture.sent, ['nfs_synthetic_session_alpha']);
});

test('private shares, frames, hidden documents and non-network pages cannot open a source', () => {
  for (const options of [{private: true}, {frame: true}, {hidden: true}, {protocol: 'file:'}, {protocol: 'about:'}]) {
    const fixture = start(options);
    fixture.tick();
    assert.equal(fixture.ports.length, 0);
    assert.equal(fixture.reads.length, 0);
    assert.equal(fixture.sent.length, 0);
  }
});

test('authorized token changes emit only a hint until another one-shot grant', () => {
  const fixture = start();
  fixture.send('read'); fixture.send('watch'); fixture.tick();
  assert.deepEqual(fixture.sent, ['nfs_synthetic_session_alpha']);
  fixture.change('nfs_synthetic_session_beta'); fixture.tick();
  assert.deepEqual(fixture.sent, ['nfs_synthetic_session_alpha', 'changed']);
  fixture.tick();
  assert.equal(fixture.sent.length, 2);
  fixture.send('read');
  assert.equal(fixture.sent[2], 'nfs_synthetic_session_beta');
  fixture.send('watch'); fixture.tick();
  assert.equal(fixture.sent.length, 3);
  assert.ok(fixture.reads.every(key => key === 'narrafork_token'));
});

test('a duplicate read cannot copy the same candidate twice', () => {
  const fixture = start();
  fixture.send('read'); fixture.send('read');
  assert.equal(fixture.sent.length, 1);
  assert.equal(fixture.ports[0].closed, true);
});

test('JWT, OAuth, partial-prefix, malformed and oversized values are not candidates', () => {
  for (const token of [null, '', 'eyJhbGciOiJIUzI1NiJ9.synthetic.signature', 'oauth_synthetic', 'mfa_synthetic',
    'nfs_', 'nfs_has space', 'nfs_line\nbreak', 'nfs_\u0080', 'nfs_' + 'x'.repeat(4093)]) {
    const fixture = start({token: token === null ? '' : token});
    fixture.send('read');
    assert.deepEqual(fixture.sent, ['absent']);
  }
});

test('native pause stops reads and retains no watch authority', () => {
  const fixture = start();
  fixture.send('read'); fixture.send('watch'); fixture.send('pause');
  const count = fixture.reads.length;
  fixture.change('nfs_synthetic_new_session'); fixture.tick(); fixture.tick();
  assert.equal(fixture.reads.length, count);
  assert.equal(fixture.sent.length, 1);
});

test('a watch cannot create permission without a native read', () => {
  const fixture = start(); fixture.send('watch');
  assert.equal(fixture.reads.length, 0);
  assert.equal(fixture.ports[0].closed, true);
});

test('native message shape is exact and generic account messages are rejected', () => {
  for (const message of [{type: 'read', version: 2}, {type: 'read', version: 1, key: 'password'},
    {type: 'account.get', version: 1}, {type: 'read'}, [], null]) {
    const fixture = start(); fixture.ports[0].fromNative(message);
    assert.equal(fixture.reads.length, 0);
    assert.equal(fixture.ports[0].closed, true);
  }
});

test('visibility and navigation revoke old ports before a storage read', () => {
  for (const change of [fixture => { fixture.document.visibilityState = 'hidden'; },
    fixture => { fixture.location.href = 'https://fixture.invalid/nf/new-document'; }]) {
    const fixture = start(); change(fixture); fixture.send('read');
    assert.equal(fixture.reads.length, 0);
    assert.equal(fixture.ports[0].closed, true);
  }
});

test('a delayed old-port message cannot disconnect a newer document port', () => {
  const fixture = start();
  const old = fixture.ports[0]; old.disconnect(); fixture.tick();
  const fresh = fixture.ports[1];
  assert.ok(fresh && !fresh.closed);
  old.fromNative({type: 'read', version: 1});
  assert.equal(fresh.closed, false);
  assert.equal(fixture.reads.length, 0);
  fresh.fromNative({type: 'read', version: 1});
  assert.equal(fixture.sent.length, 1);
});

test('pagehide is terminal until an authentic persisted pageshow', () => {
  const fixture = start(); fixture.events.get('pagehide')(); fixture.tick();
  assert.equal(fixture.ports[0].closed, true);
  fixture.events.get('pageshow')({isTrusted: false, persisted: true}); fixture.tick();
  assert.equal(fixture.ports.length, 1);
  fixture.events.get('pageshow')({isTrusted: true, persisted: true});
  assert.equal(fixture.ports.length, 2);
  assert.equal(fixture.reads.length, 0);
});


test('token A to B while verification is busy revokes before sending B', () => {
  const fixture = start();
  fixture.send('read');
  fixture.change('nfs_synthetic_session_beta'); fixture.tick();
  assert.deepEqual(fixture.sent, ['nfs_synthetic_session_alpha', 'changed']);
  fixture.send('read');
  assert.equal(fixture.sent.at(-1), 'nfs_synthetic_session_beta');
});

test('absence and read failure remain observable while a candidate is busy', () => {
  const fixture = start();
  fixture.send('read');
  fixture.change(null); fixture.tick();
  assert.equal(fixture.sent.at(-1), 'absent');
  fixture.send('watch');
  fixture.failRead(); fixture.tick();
  assert.equal(fixture.sent.at(-1), 'failed');
  fixture.send('watch');
  fixture.failRead(false); fixture.change('nfs_synthetic_session_beta'); fixture.tick();
  assert.equal(fixture.sent.at(-1), 'changed');
});

test('final readback checks the fixed key again and cannot approve a changed token', () => {
  const fixture = start();
  fixture.send('read');
  const before = fixture.reads.length;
  fixture.change('nfs_synthetic_session_beta');
  fixture.send('verify');
  assert.equal(fixture.reads.length, before + 1);
  assert.deepEqual(fixture.sent, ['nfs_synthetic_session_alpha', 'changed']);
});

test('final readback reports absent and failed rather than echoing a captured value', () => {
  for (const change of [fixture => fixture.change(null), fixture => fixture.failRead()]) {
    const fixture = start(); fixture.send('read'); change(fixture); fixture.send('verify');
    assert.equal(fixture.sent.length, 2);
    assert.ok(['absent', 'failed'].includes(fixture.sent[1]));
  }
});

test('successful readback remains monitored until the native vault operation completes', () => {
  const fixture = start(); fixture.send('read'); fixture.send('verify');
  assert.deepEqual(fixture.sent, ['nfs_synthetic_session_alpha', 'nfs_synthetic_session_alpha']);
  fixture.change(null); fixture.tick();
  assert.equal(fixture.sent.at(-1), 'absent');
});

test('unauthorized and duplicate readback cannot obtain additional copies', () => {
  const unauthorized = start(); unauthorized.send('verify');
  assert.equal(unauthorized.reads.length, 0);
  const fixture = start(); fixture.send('read'); fixture.send('verify'); fixture.send('verify');
  assert.equal(fixture.sent.length, 2);
  assert.equal(fixture.ports[0].closed, true);
});

test('only trusted storage events for the fixed key accelerate revocation', () => {
  const fixture = start(); fixture.send('read'); fixture.change(null);
  fixture.events.get('storage')({isTrusted: false, key: 'narrafork_token'});
  fixture.events.get('storage')({isTrusted: true, key: 'some_other_key'});
  assert.equal(fixture.sent.length, 1);
  fixture.events.get('storage')({isTrusted: true, key: null});
  assert.equal(fixture.sent.at(-1), 'absent');
});
