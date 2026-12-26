// Synthetic VM tests of the real native expression; not WebView2, /me or WinCred tests.
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';

const rust = readFileSync(new URL('../src/native/session.rs', import.meta.url), 'utf8');
const match = /fn expression\(source: &str\) -> String \{[\s\S]*?r#"([\s\S]*?)"#/.exec(rust);
assert.ok(match, 'the native single-key expression must be extracted, not duplicated');
const template = match[1].replaceAll('{{', '{').replaceAll('}}', '}');
assert.equal(template.split('{source}').length, 2, 'exactly one host-authored source binding');
const bound = 'https://fixture.invalid/nf/settings/security?tab=backup#current';
const tokenA = 'nfs_synthetic_fixture_A_0123456789';
const tokenB = 'nfs_synthetic_fixture_B_9876543210';
const script = source => template.replace('{source}', () => JSON.stringify(source));

function fixture({source = bound, href = source, top = true, token = tokenA} = {}) {
  const state = {token, broken: false, reads: [], forbidden: []};
  const deny = name => { state.forbidden.push(name); throw new Error(`forbidden ${name}`); };
  const window = {};
  window.top = top ? window : {};
  Object.defineProperty(window, '__TAURI__', {get() { return deny('tauri bridge'); }});
  Object.defineProperty(window, 'chrome', {get() { return deny('web-message bridge'); }});
  const location = {href};
  const storage = new Proxy({getItem(key) {
    state.reads.push(key);
    assert.equal(key, 'narrafork_token');
    if (state.broken) throw new Error('synthetic storage unavailable');
    return state.token;
  }}, {
    get(target, key) {
      if (key !== 'getItem') return deny(`storage.${String(key)}`);
      return target[key];
    },
    ownKeys() { return deny('storage enumeration'); },
    set() { return deny('storage write'); }
  });
  const context = vm.createContext({
    window, location, localStorage: storage,
    document: new Proxy({}, {get(_, key) { return deny(`document.${String(key)}`); }}),
    sessionStorage: new Proxy({}, {get() { return deny('session storage'); }}),
    fetch() { return deny('fetch'); },
    XMLHttpRequest() { return deny('xhr'); },
    navigator: {sendBeacon() { return deny('beacon'); }},
    pwned: false
  });
  return {
    state, window, location, context,
    read: () => vm.runInContext(script(source), context, {timeout: 1000})
  };
}

test('the exact host-owned top document reads only narrafork_token once', () => {
  const f = fixture();
  assert.equal(f.read(), tokenA);
  assert.deepEqual(f.state.reads, ['narrafork_token']);
  assert.deepEqual(f.state.forbidden, []);
});

test('child frames cannot read even an identical top-level URL or origin', () => {
  const f = fixture({top: false});
  assert.equal(f.read(), -1);
  assert.deepEqual(f.state.reads, []);
});

test('origin, mount, path, query and fragment mismatches fail before storage access', () => {
  for (const href of [
    'https://other.invalid/nf/settings/security?tab=backup#current',
    'https://fixture.invalid/other/settings/security?tab=backup#current',
    'https://fixture.invalid/nf/settings/usage?tab=backup#current',
    'https://fixture.invalid/nf/settings/security?tab=other#current',
    'https://fixture.invalid/nf/settings/security?tab=backup#other'
  ]) {
    const f = fixture({href});
    assert.equal(f.read(), -1, href);
    assert.deepEqual(f.state.reads, [], href);
  }
});

test('absent or non-first-party values are not converted into a session', () => {
  for (const token of [null, undefined, '', 'nfs_', 'Bearer ' + tokenA, 'nfs_bad.token',
    'nfs_bad token', 'nfs_bad\n', 'oauth_synthetic', 'mfa_synthetic', 'eyJ.synthetic.jwt', {}, 1]) {
    const f = fixture({token});
    // Passing undefined selects the fixture default, so explicitly replace it as well.
    f.state.token = token;
    assert.equal(f.read(), 0);
    assert.deepEqual(f.state.reads, ['narrafork_token']);
    assert.deepEqual(f.state.forbidden, []);
  }
});

test('the 4096-character bound is enforced without clipping or guessing a value', () => {
  const allowed = 'nfs_' + 'A'.repeat(4092);
  assert.equal(fixture({token: allowed}).read(), allowed);
  assert.equal(fixture({token: allowed + 'A'}).read(), 0);
});

test('storage and document-access failures are distinct from an absent key', () => {
  const storage = fixture();
  storage.state.broken = true;
  assert.equal(storage.read(), -1);
  assert.deepEqual(storage.state.reads, ['narrafork_token']);
  const document = fixture();
  Object.defineProperty(document.location, 'href', {get() { throw new Error('synthetic document gone'); }});
  assert.equal(document.read(), -1);
  assert.deepEqual(document.state.reads, []);
});

test('same-document A to absent to B and failed reads produce fresh independent samples', () => {
  const f = fixture();
  assert.equal(f.read(), tokenA);
  f.state.token = null;
  assert.equal(f.read(), 0);
  f.state.token = tokenB;
  assert.equal(f.read(), tokenB);
  f.state.broken = true;
  assert.equal(f.read(), -1);
  assert.deepEqual(f.state.reads, Array(4).fill('narrafork_token'));
  assert.deepEqual(f.state.forbidden, []);
  // Cancellation, independent /me verification and vault writes are native responsibilities.
});

test('binding serialization cannot inject script through a hostile source string', () => {
  const source = 'https://fixture.invalid/nf/?text=";globalThis.pwned=true;//{source}{{}}\\';
  const f = fixture({source});
  assert.equal(f.read(), tokenA);
  assert.equal(f.context.pwned, false);
  assert.deepEqual(f.state.forbidden, []);
});

test('the expression does not enumerate storage, inspect cookies, inject secrets or communicate', () => {
  assert.equal((template.match(/getItem\(/g) || []).length, 1);
  for (const forbidden of ['document.cookie', 'setItem', 'removeItem', 'postMessage',
    'fetch(', 'XMLHttpRequest', 'sendBeacon', 'sessionStorage', '__TAURI__', 'Object.keys']) {
    assert.equal(template.includes(forbidden), false, forbidden);
  }
});
