const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const script = fs.readFileSync(path.join(__dirname, '../embedded/src/main/assets/embedded-guard/background.js'), 'utf8');
const mount = 'https://fixture.invalid/nf/';
const nonce = '1'.repeat(32);
const configuration = {type: 'configure', version: 1, nonce, mount, neighbours: []};

function start() {
  const receipts = [];
  let request, disconnect, receive;
  const blocked = () => request({type: 'xmlhttprequest', tabId: 3, url: mount + 'report'}).cancel;
  const port = {
    onMessage: {addListener(callback) { receive = callback; }},
    onDisconnect: {addListener(callback) { disconnect = callback; }},
    postMessage(message) {
      receipts.push({type: message.type, nonce: message.nonce, version: message.version, blocked: blocked()});
    },
    disconnect() { disconnect(); },
  };
  const browser = {
    webRequest: {onBeforeRequest: {addListener(callback) { request = callback; }}},
    runtime: {getURL: name => 'moz-extension://fixture/' + name, connectNative: () => port},
  };
  const context = vm.createContext({browser, URL, setTimeout, clearTimeout});
  vm.runInContext(script, context);
  // Native messages arrive as ordinary objects in the extension's own realm.
  const send = message => receive(vm.runInContext(`(${JSON.stringify(message)})`, context));
  assert.equal(blocked(), true);
  send(configuration);
  assert.deepEqual(receipts, [{type: 'ready', version: 1, nonce, blocked: false}]);
  return {send, blocked, receipts, disconnect, request};
}

test('private shares and signed-in tabs cannot exchange top-level routes', () => {
  const {request} = start();
  const allowed = (url, incognito, type = 'main_frame') => !request({type, url, incognito, tabId: 2}).cancel;
  for (const route of ['share/a', 'public/a', 'shared/a', '%70ublic/a']) {
    assert.equal(allowed(mount + route, false), false);
    assert.equal(allowed(mount + route, undefined), false);
    assert.equal(allowed(mount + route, true), true);
    assert.equal(allowed(mount + route, false, 'xmlhttprequest'), false);
  }
  assert.equal(allowed(mount + 'index', true), false);
  assert.equal(allowed(mount + 'index', false), true);
  assert.equal(allowed(mount + 'assets/style.css', true, 'stylesheet'), true);
  assert.equal(allowed('https://outside.invalid/share/a', true), false);
  assert.equal(allowed(mount + 'shared/../private', true), false);
  assert.equal(allowed(mount + 'shared/%2e%2e/private', true), false);
});

test('ticket downloads are literal, top-level, non-private GETs only', () => {
  const {request} = start();
  for (const route of ['api/fs/download', 'api/storage/export/download']) {
    const url = `${mount}${route}?ticket=synthetic_download_ticket`;
    const target = {type: 'main_frame', tabId: 2, frameId: 0, method: 'GET', url};
    assert.equal(request(target).cancel, false);
    for (const changed of [{type: 'sub_frame'}, {type: 'xmlhttprequest'}, {method: 'POST'},
      {frameId: 1}, {tabId: -1}, {incognito: true}, {url: url + '&foo=1'}, {url: url + '#f'},
      {url: url.replace('api/', '%61pi/')}, {url: url.replace('synthetic_download_ticket', 'short')}]) {
      assert.equal(request({...target, ...changed}).cancel, true);
    }
  }
});

test('shutdown blocks new requests before the acknowledgement and remains terminal', () => {
  const guard = start();
  guard.send({type: 'stop', version: 1, nonce});
  assert.deepEqual(guard.receipts[1], {type: 'stopped', nonce, version: 1, blocked: true});
  guard.send(configuration);
  guard.disconnect();
  assert.equal(guard.blocked(), true);
  assert.equal(guard.receipts.length, 2);
});

test('invalid stops and duplicate configuration cannot acknowledge or reopen a page', () => {
  for (const message of [configuration, {type: 'stop', version: 2, nonce},
    {type: 'stop', version: 1, nonce: '2'.repeat(32)}, {type: 'stop', version: 1, nonce, extra: true}]) {
    const guard = start();
    guard.send(message);
    guard.send(configuration);
    assert.equal(guard.receipts.length, 1);
    assert.equal(guard.blocked(), true);
  }
});
