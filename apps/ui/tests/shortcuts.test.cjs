'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const S = require('../shortcuts.js');
const key = (char='s', more={}) => ({key:char, keyCode:char.toUpperCase().charCodeAt(0), ctrlKey:true, isTrusted:true, ...more});

test('canonical grammar accepts six defaults and explicit unbind but rejects overrides of editor, legacy and OS keys', () => {
  for (const s of [...Object.values(S.defaults),'', 'Alt+Shift+Q','Ctrl+Shift+8']) assert.equal(S.valid(s), true, s);
  for (const s of [null,false,{},[], ' ', 'A','Ctrl+A','Ctrl+K','Ctrl+Shift+C','Alt+Tab','Alt+Shift+Tab','Alt+Shift+L','Ctrl+Alt+Q','Ctrl+F4','ctrl+s','Ctrl+KeyS','Shift+Ctrl+F','Ctrl+F\n','Ctrl+Å','Ctrl+0+S']) assert.equal(S.valid(s), false, String(s));
});
test('manager match uses active mapping, with no first-wins fallback on conflict', () => {
  assert.equal(S.match(key(), S.defaults, 'standard'), 'keySave');
  assert.equal(S.match(key('f'), {...S.defaults, keySearch:''}), null);
  assert.equal(S.match(key('f'), {...S.defaults, keySave:'Ctrl+F'}), null);
  assert.equal(S.match(key('j'), {...S.defaults, keySave:'Ctrl+F'}), null);
  assert.equal(S.match(key('j'), {...S.defaults, keySave:null}), null);
  assert.equal(S.match(key('Tab',{keyCode:9,shiftKey:true}), S.defaults), 'keyPrevTab');
  assert.equal(S.match(key('j'), S.defaults, 'disabled'), null);
  assert.equal(S.match(key('j'), {...S.defaults, shortcutMode:'disabled'}), null);
  assert.equal(S.chord(key('1',{code:'Digit1',keyCode:49,shiftKey:true})), 'Ctrl+Shift+1');
  assert.equal(S.chord(key('1',{code:'Numpad1',keyCode:97})), null);
});
test('IME, dead keys, terminal/editor focus, AltGr, untrusted keys and repeats remain with the focused application', () => {
  for (const mods of [{isTrusted:false},{isComposing:true},{keyCode:229},{key:'Dead'},{key:'Process'},
    {repeat:true},{defaultPrevented:true},{metaKey:true},{altKey:true},{getModifierState:k=>k==='AltGraph'},
    {target:{closest:s=>s.includes('.xterm')}},{composedPath:()=>[{isContentEditable:true}]},{target:{localName:'custom-terminal'}}]) {
    assert.equal(S.match(key('s',mods), S.defaults), null);
  }
});
test('a proposed explicit value or restored inherited value is compared to every effective row', () => {
  const rows = new Map(Object.entries(S.defaults).map(([k,value])=>[k,{value}]));
  assert.equal(S.conflict(rows,'keySave','Ctrl+F'),'keySearch');
  assert.equal(S.conflict(rows,'keySave','Ctrl+S'),null);
  assert.equal(S.conflict(rows,'keySearch',''),null);
  assert.equal(S.display((_,en)=>en,''),'Unbound');
});

// VM-only receipt state machine. These objects are not browser or native keyboard events.
const vm = require('node:vm');
const nativePage = require('node:fs').readFileSync(require('node:path').resolve(__dirname, '../../windows/shell/src/native/shortcut_page.js'), 'utf8');
function receiptFixture(path = 'settings/appearance') {
  const listeners = new Map(), used = [], h = {time:0, focused:true, siteHandles:false, roots:[], saves:[], fields:[], buttons:[]};
  let doc;
  const node = (id, tag = 'button', owner = null, attributes = {}) => ({
    id, localName:tag, owner, attributes, type:'text', autocomplete:'', isConnected:true,
    hidden:false, disabled:false, protected:false, floating:false,
    closest(selector) {
      if (selector === 'main,[role="main"]') return this.localName === 'main' ? this : this.owner;
      if (selector === '.mantine-Affix-root') return this.floating ? this : null;
      if (selector === '[hidden],[inert],[aria-hidden="true"]') return this.hidden ? this : null;
      if (selector.startsWith('iframe,object')) return this.protected || ['textarea','select','iframe'].includes(this.localName) ? this : null;
      return null;
    },
    getClientRects() { return this.isConnected && !this.hidden ? [0] : []; },
    checkVisibility() { return !this.hidden; },
    matches() { return this.disabled; },
    hasAttribute(name) { return Object.hasOwn(this.attributes, name); },
    getAttribute(name) { return this.attributes[name] ?? null; },
    click() { used.push(this.id); },
    focus() { doc.activeElement = this; fire('focusin', {}); }
  });
  function listen(kind, callback, options) {
    const entry = {callback, active:true};
    listeners.set(kind, [...(listeners.get(kind) || []), entry]);
    options?.signal?.addEventListener('abort', () => { entry.active = false; });
  }
  function fire(kind, event) {
    for (const entry of listeners.get(kind) || []) if (entry.active && !event.stopped) entry.callback(event);
  }
  doc = {
    hidden:false, addEventListener:listen, hasFocus:() => h.focused,
    querySelectorAll(selector) {
      if (selector === 'main,[role="main"]') return h.roots;
      if (selector.startsWith('button[data-nf-shortcut="settings-save"]')) return h.saves;
      if (selector.startsWith('input[data-nf-shortcut="narrator-search"]')) return h.fields;
      if (selector === 'button[data-nf-shortcut="narrator-search"]') return h.buttons;
      return [];
    }
  };
  const win = {addEventListener:listen};
  const context = {window:win, top:win, document:doc, location:new URL('https://fixture.invalid/sub/'+path),
    URL, AbortController, performance:{now:() => h.time}};
  const install = vm.runInNewContext(nativePage, context);
  const main = node('main', 'main'), neutral = node('neutral', 'button', main), save = node('save', 'button', main);
  h.roots = [main]; h.saves = [save]; doc.activeElement = neutral;
  const installed = install('__fixture', Object.values(S.defaults), 'https://fixture.invalid/sub/');
  const press = (char = 's', rest = {}) => {
    const event = {key:char, keyCode:char.toUpperCase().charCodeAt(0), ctrlKey:true, isTrusted:true, defaultPrevented:false,
      getModifierState:() => false, composedPath:() => [doc.activeElement],
      preventDefault() { this.defaultPrevented = true; }, stopImmediatePropagation() { this.stopped = true; }, ...rest};
    fire('keydown', event);
    if (!event.stopped && h.siteHandles) event.preventDefault();
    return event;
  };
  return Object.assign(h, {context, doc, main, neutral, save, node, used, press, fire, installed,
    take:(index = 0, mode = 0) => win.__fixture?.(mode, index) ?? 0});
}

test('native receipt uses the original target exactly once and preserves a plain settings field', () => {
  const h = receiptFixture('settings/appearance///?tab=main#preferences');
  const input = h.node('field', 'input', h.main); h.doc.activeElement = input;
  h.press(); assert.equal(h.take(), 1); assert.equal(h.take(), 0);
  assert.deepEqual(h.used, ['save']); assert.equal(h.doc.activeElement, input);
});
test('a replaced, disabled or newly appearing save cannot redeem an earlier receipt', () => {
  for (const change of [h => { h.saves = [h.node('replacement', 'button', h.main)]; }, h => { h.save.disabled = true; }]) {
    const h = receiptFixture(); h.press(); change(h);
    assert.equal(h.take(), 2); assert.deepEqual(h.used, []);
  }
  const h = receiptFixture(); h.saves = []; h.press(); h.saves = [h.save];
  assert.equal(h.take(), 2); assert.deepEqual(h.used, []);
});
test('same-route query or hash changes, focus changes and expiry invalidate native receipts', () => {
  for (const change of [h => { h.context.location.search = '?different=1'; }, h => { h.context.location.hash = '#different'; },
    h => { h.doc.activeElement = h.node('new-focus', 'button', h.main); }, h => { h.time = 551; }]) {
    const h = receiptFixture(); h.press(); change(h);
    assert.equal(h.take(), 2); assert.deepEqual(h.used, []);
  }
});
test('unsupported keys remain with the site while visible ambiguity and off-scope controls never save', () => {
  const own = receiptFixture(); own.saves = []; own.siteHandles = true; own.press();
  assert.equal(own.take(), 2); assert.deepEqual(own.used, []);
  const absent = receiptFixture(); absent.saves = []; absent.press(); assert.equal(absent.take(), 3);
  const duplicate = receiptFixture(); duplicate.saves.push(duplicate.node('other', 'button', duplicate.main)); duplicate.press();
  assert.equal(duplicate.take(), 3); assert.deepEqual(duplicate.used, []);
  const outside = receiptFixture(); outside.saves = [outside.node('outside')]; outside.press();
  assert.equal(outside.take(), 3); assert.deepEqual(outside.used, []);
});
test('native targets ignore hidden declarations but never choose among multiple live main regions', () => {
  const h = receiptFixture(); const hidden = h.node('hidden', 'button', h.main); hidden.hidden = true; h.saves.push(hidden);
  h.press(); assert.equal(h.take(), 1); assert.deepEqual(h.used, ['save']);
  const ambiguous = receiptFixture(); ambiguous.roots.push(ambiguous.node('second-main', 'main')); ambiguous.press();
  assert.equal(ambiguous.take(), 3); assert.deepEqual(ambiguous.used, []);
});
test('an already-open declared search field wins over its toggle and open toggles never close', () => {
  const h = receiptFixture('narrators/demo'); h.fields = [h.node('query', 'input', h.main)];
  h.buttons = [h.node('toggle', 'button', h.main, {'aria-expanded':'true'})];
  h.press('f'); assert.equal(h.take(1), 1); assert.equal(h.doc.activeElement.id, 'query'); assert.deepEqual(h.used, []);
  const open = receiptFixture('narrators/demo'); open.buttons = [open.node('toggle', 'button', open.main, {'aria-pressed':'true'})];
  open.press('f'); assert.equal(open.take(1), 3); assert.deepEqual(open.used, []);
  const unknown = receiptFixture('tools'); unknown.fields = [unknown.node('query', 'input', unknown.main)]; unknown.press('f');
  assert.equal(unknown.take(1), 0); assert.deepEqual(unknown.used, []);
});
test('native receipts keep protected editors, credentials, composition and untrusted input out', () => {
  for (const tag of ['textarea','select','iframe','custom-editor']) {
    const h = receiptFixture(); h.doc.activeElement = h.node('protected', tag, h.main); h.press();
    assert.equal(h.take(), 0); assert.deepEqual(h.used, []);
  }
  for (const rest of [{isTrusted:false}, {repeat:true}, {isComposing:true}, {keyCode:229}, {altKey:true}, {metaKey:true}]) {
    const h = receiptFixture(); h.press('s', rest); assert.equal(h.take(), 0); assert.deepEqual(h.used, []);
  }
  const password = receiptFixture(); const input = password.node('password', 'input', password.main); input.type = 'password';
  password.doc.activeElement = input; password.press(); assert.equal(password.take(), 0);
  for (const path of ['settings/account', 'settings/account/#connected-apps', 'settings/security']) {
    const h = receiptFixture(path); h.doc.activeElement = h.node('identity', 'input', h.main);
    h.press(); assert.equal(h.take(), 0); assert.deepEqual(h.used, []);
  }
  const composing = receiptFixture(); composing.fire('compositionstart', {}); composing.press(); assert.equal(composing.take(), 0);
  for (const path of ['login?next=settings', 'oauth/authorize', 'settings/providers/tokendance/callback#return']) {
    assert.equal(receiptFixture(path).installed, 0);
  }
});

test('manager save allows only native fields inside the registered live editor', () => {
  for (const [localName, type] of [['select','select-one'], ['input','number'], ['input','time'], ['input','range']]) {
    const field = {localName, type, closest:selector => selector === 'input, select' ? field : null};
    const owner = {isConnected:true, contains:element => element === field};
    const event = key('s', {target:field});
    assert.equal(S.match(event, S.defaults, 'standard'), null);
    assert.equal(S.match(event, S.defaults, 'standard', owner), 'keySave');
    assert.equal(S.match(key('j', {target:field}), S.defaults, 'standard', owner), null);
    for (const invalid of [{...owner,isConnected:false}, {...owner,contains:() => false}]) {
      assert.equal(S.match(event, S.defaults, 'standard', invalid), null);
    }
    field.disabled = true; assert.equal(S.match(event, S.defaults, 'standard', owner), null);
  }
  for (const type of ['text','password','email','search']) {
    const field = {localName:'input', type, closest:selector => selector === 'input, select' ? field : null};
    Object.defineProperty(field, 'value', {get:() => assert.fail('matching must not read input values')});
    assert.equal(S.match(key('s', {target:field}), S.defaults, 'standard', {isConnected:true,contains:() => true}), null);
  }
});
test('owned manager fields still obey disabled, unbound and conflicting effective mappings', () => {
  const field = {localName:'input',type:'number',closest:selector => selector === 'input, select' ? field : null};
  const owner = {isConnected:true,contains:element => element === field};
  assert.equal(S.match(key('q',{shiftKey:true,target:field}), {...S.defaults,keySave:'Ctrl+Shift+Q'}, 'standard', owner), 'keySave');
  assert.equal(S.match(key('s',{target:field}), {...S.defaults,keySave:''}, 'standard', owner), null);
  assert.equal(S.match(key('s',{target:field}), S.defaults, 'disabled', owner), null);
  assert.equal(S.match(key('f',{target:field}), {...S.defaults,keySave:'Ctrl+F'}, 'standard', owner), null);
  field.readOnly = true; assert.equal(S.match(key('s',{target:field}), S.defaults, 'standard', owner), null);
  field.readOnly = false; field.closest = selector => selector.includes('[data-shortcut-editor]') ? field : null;
  assert.equal(S.match(key('s',{target:field}), S.defaults, 'standard', owner), null);
});
