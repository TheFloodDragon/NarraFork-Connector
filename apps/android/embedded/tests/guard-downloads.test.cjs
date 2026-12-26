const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const script = fs.readFileSync(path.join(__dirname, '../src/main/assets/embedded-guard/background.js'), 'utf8');
const mount = 'https://fixture.invalid/nf/';

function guard(neighbours = []) {
  let request, receive;
  const port = {
    onMessage: {addListener(callback) { receive = callback; }},
    onDisconnect: {addListener() {}},
    postMessage() {}, disconnect() {},
  };
  const context = vm.createContext({URL, setTimeout() {}, clearTimeout() {}, browser: {
    webRequest: {onBeforeRequest: {addListener(callback) { request = callback; }}},
    runtime: {getURL: name => 'moz-extension://fixture/' + name, connectNative: () => port},
  }});
  vm.runInContext(script, context);
  receive(vm.runInContext(`(${JSON.stringify({type: 'configure', version: 1, nonce: 'a'.repeat(32), mount, neighbours})})`, context));
  return details => request({type: 'main_frame', tabId: 2, frameId: 0, method: 'GET',
    incognito: true, url: mount + 'api/shares/synthetic_A-z09', ...details}).cancel;
}

test('extension-less share attachments have a distinct exact public GET mode', () => {
  const cancel = guard();
  for (const id of ['a', '_', '-', 'synthetic_A-z09', 'a'.repeat(128)]) {
    assert.equal(cancel({url: mount + 'api/shares/' + id}), false);
  }
  for (const changed of [{incognito: false}, {incognito: undefined}, {method: 'POST'}, {method: 'HEAD'},
    {type: 'xmlhttprequest'}, {type: 'sub_frame'}, {type: 'image'}, {type: 'other'},
    {tabId: -1}, {frameId: 1}, {frameId: undefined}]) assert.equal(cancel(changed), true);
});

test('share URLs reject aliases, queries, fragments and static-extension fallbacks', () => {
  const cancel = guard();
  for (const route of ['api/shares', 'api/shares/', 'api/shares/id/', 'api/shares/id?', 'api/shares/id#',
    'api/shares/id?download=1', 'api/shares/id?ticket=synthetic_12345678', 'api/shares/id#x',
    'api/shares/id.pdf', 'api/shares/id/download', 'api/shares/id/preview.pdf', 'api/shares/%69d',
    '%61pi/shares/id', 'api/%73hares/id', 'API/shares/id', 'api/SHARES/id', 'api/shares/' + 'a'.repeat(129),
    'api/shares/id%2fmore', 'api/shares/id%252fmore', 'api/shares/../id', 'api/shares//id']) {
    assert.equal(cancel({url: mount + route}), true, route);
  }
  for (const url of ['https://outside.invalid/nf/api/shares/id', 'https://fixture.invalid/other/api/shares/id',
    'https://fixture.invalid:444/nf/api/shares/id', 'http://fixture.invalid/nf/api/shares/id',
    'https://fixture.invalid@outside.invalid/nf/api/shares/id']) assert.equal(cancel({url}), true, url);
});

test('public preview APIs remain subresources, never downloadable top-level grants', () => {
  const cancel = guard();
  for (const suffix of ['preview', 'preview-info']) {
    const url = mount + 'api/shares/id/' + suffix;
    assert.equal(cancel({url}), true);
    assert.equal(cancel({url, type: 'xmlhttprequest', documentUrl: mount + 'shared/id'}), false);
    assert.equal(cancel({url, type: 'xmlhttprequest', incognito: false, documentUrl: mount + 'thread'}), false);
    assert.equal(cancel({url, type: 'xmlhttprequest', incognito: false}), true);
    assert.equal(cancel({url, type: 'xmlhttprequest', incognito: false, documentUrl: 'https://elsewhere.invalid/'}), true);
    assert.equal(cancel({url, type: 'script', incognito: false, documentUrl: mount + 'thread'}), true);
  }
});

test('public exceptions cannot enter a more-specific configured mount', () => {
  const cancel = guard([mount, mount + 'api/']);
  assert.equal(cancel({}), true);
  assert.equal(cancel({url: mount + 'api/shares/id/preview', type: 'image'}), true);
});

test('authenticated tickets and public shares remain mutually exclusive', () => {
  const cancel = guard();
  for (const route of ['api/fs/download', 'api/storage/export/download']) {
    const url = mount + route + '?ticket=synthetic_download_ticket';
    assert.equal(cancel({url}), true);
    assert.equal(cancel({url, incognito: false}), false);
    assert.equal(cancel({url, incognito: false, type: 'xmlhttprequest'}), true);
  }
  assert.equal(cancel({url: mount + 'shared/id'}), false);
  assert.equal(cancel({url: mount + 'shared/id', incognito: false}), true);
  assert.equal(cancel({url: mount + 'account', incognito: true}), true);
  assert.equal(cancel({url: mount + 'account', incognito: false}), false);
});

test('content messaging adds no broad packaged-resource or background guard exemption', () => {
  const cancel = guard();
  assert.equal(cancel({url: 'moz-extension://fixture/credentials.js', type: 'script', tabId: -1}), true);
  assert.equal(cancel({url: 'moz-extension://fixture/background.js', type: 'script', tabId: -1}), false);
  assert.equal(cancel({url: 'moz-extension://other/background.js', type: 'script', tabId: -1}), true);
});


test('Blob downloads require an exact own-document top-level GET before native admission', () => {
  const cancel = guard();
  const base = {url: 'blob:https://fixture.invalid/synthetic-blob-id', incognito: false, documentUrl: mount + 'thread'};
  assert.equal(cancel(base), false);
  assert.equal(cancel({...base, documentUrl: undefined, originUrl: mount + 'thread'}), false);
  for (const changed of [{documentUrl: undefined}, {method: 'POST'}, {frameId: 1}, {tabId: -1},
    {documentUrl: 'https://outside.invalid/nf/thread'}, {documentUrl: 'https://fixture.invalid/other/thread'},
    {documentUrl: mount + 'shared/id'}, {initiator: 'https://outside.invalid/'},
    {url: 'blob:https://outside.invalid/synthetic-blob-id'}, {url: base.url + '?x=1'},
    {url: base.url + '#x'}, {url: 'blob:https://fixture.invalid/%73ynthetic'},
    {url: 'data:text/plain,synthetic'}]) assert.equal(cancel({...base, ...changed}), true);
});

test('Blob document proofs cannot mix private and normal page jars or neighbouring mounts', () => {
  const cancel = guard([mount, mount + 'other/']);
  const url = 'blob:https://fixture.invalid/synthetic-blob-id';
  assert.equal(cancel({url, documentUrl: mount + 'shared/id'}), false);
  assert.equal(cancel({url, documentUrl: mount + 'thread'}), true);
  assert.equal(cancel({url, incognito: false, documentUrl: mount + 'shared/id'}), true);
  assert.equal(cancel({url, incognito: false, documentUrl: mount + 'other/thread'}), true);
});
