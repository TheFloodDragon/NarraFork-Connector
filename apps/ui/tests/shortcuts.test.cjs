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
