const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const offer = fs.readFileSync(path.join(__dirname, 'sound_offer.js'), 'utf8');

function page({protocol = 'https:', topLevel = true, delegate = []} = {}) {
  const window = new EventTarget();
  window.top = topLevel ? window : {};
  const yielded = new Set();
  const received = [];
  if (delegate.length) window.addEventListener('narrafork:connector-sound-owner-v1', event => {
    received.push(event.detail);
    if (delegate.includes(event.detail)) {
      yielded.add(event.detail);
      event.preventDefault();
    }
  });
  const before = Object.keys(window);
  const ack = vm.runInNewContext(offer, {window, CustomEvent, location: {protocol}});
  assert.deepEqual(Object.keys(window), before, 'no callable host API or globals');
  return {ack, yielded, received};
}

test('a legacy page keeps all its business sounds', () => {
  assert.equal(page().ack, 0);
});
test('a cooperating top document yields only the categories it silenced', () => {
  const supported = ['waiting', 'chat'];
  const {ack, yielded, received} = page({delegate:supported});
  assert.deepEqual(received, ['done', 'waiting', 'chat', 'review']);
  assert.equal(ack, 6);
  assert.deepEqual([...yielded], supported);
  for (const [i, kind] of received.entries()) {
    const host = (ack & (1 << i)) !== 0;
    const web = !yielded.has(kind);
    assert.equal(Number(host) + Number(web), 1, 'one owner per category');
  }
});
test('neither a frame nor an insecure top page receives offers', () => {
  for (const ctx of [{topLevel:false}, {protocol:'http:'}]) {
    const {ack, received} = page({...ctx, delegate:['done','waiting','chat','review']});
    assert.equal(ack, 0);
    assert.deepEqual(received, []);
  }
});
