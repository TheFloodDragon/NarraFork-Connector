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
  return {send, blocked, receipts, disconnect};
}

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
