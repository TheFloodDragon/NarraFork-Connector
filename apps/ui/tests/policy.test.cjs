"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
require("../policy.js");
const { renderSettings, renderInbox } = globalThis.NFPolicy;

// Text-only DOM with parentage, focus and async event dispatch; no renderer package or native host.
class Element {
  constructor(doc, tag) {
    this.ownerDocument = doc;
    this.tagName = tag.toUpperCase();
    this.parentNode = null;
    this.children = [];
    this.listeners = new Map();
    this.attributes = new Map();
    this.text = this.value = "";
    this.open = this.disabled = false;
  }
  set innerHTML(_) { assert.fail("markup injection is not a rendering API"); }
  set style(_) { assert.fail("no inline style"); }
  set textContent(text) { this.replaceChildren(); this.text = String(text); }
  get textContent() { return this.text + this.children.map(c => c.textContent).join(""); }
  append(...children) {
    for (const c of children) { c.remove(); c.parentNode = this; this.children.push(c); }
  }
  replaceChildren(...children) {
    for (const c of this.children) c.parentNode = null;
    this.children = [];
    this.text = "";
    this.append(...children);
  }
  remove() {
    if (this.parentNode) this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1);
    this.parentNode = null;
  }
  replaceWith(...nodes) {
    const parent=this.parentNode;if(!parent)return;const index=parent.children.indexOf(this);
    for(const node of nodes)node.remove();this.remove();for(const node of nodes)node.parentNode=parent;
    parent.children.splice(index,0,...nodes);
  }
  contains(el) { return this === el || this.children.some(c => c.contains(el)); }
  setAttribute(k, v) { this.attributes.set(k, String(v)); }
  getAttribute(k) { return this.attributes.get(k); }
  addEventListener(type, fn) { this.listeners.set(type, [...(this.listeners.get(type) || []), fn]); }
  removeEventListener(type, fn) { this.listeners.set(type, (this.listeners.get(type) || []).filter(f=>f!==fn)); }
  focus() { this.ownerDocument.activeElement = this; }
  async fire(type, props = {}) {
    if (type === "click" && this.disabled) return;
    await Promise.all((this.listeners.get(type) || []).map(fn => fn({ target: this, ...props })));
  }
}
const all = root => [root, ...root.children.flatMap(all)];
function element(root, tag, label) {
  const result = all(root).find(el => el.tagName === tag && (label === undefined || el.textContent === label || el.getAttribute("aria-label") === label));
  assert.ok(result, `missing ${tag} ${label ?? ""}`);
  return result;
}
const instant=(h,label)=>all(h.root).find(n=>n.getAttribute('data-setting-instant')==='true'&&n.getAttribute('aria-label')===label);
async function edit(h, label) {
  let direct=instant(h,label), b=btns(h.root).find(n=>n.getAttribute('aria-label')===`Edit ${label}`);
  if(!direct&&!b) for(const category of btns(h.root).filter(n=>n.getAttribute('data-setting-category'))) {
    await categoryButton(h,category.getAttribute('data-setting-category')).fire('click');
    direct=instant(h,label);b=btns(h.root).find(n=>n.getAttribute('aria-label')===`Edit ${label}`);if(direct||b)break;
  }
  assert.ok(direct||b,`missing setting ${label}`);
  let parent=(direct||b).parentNode;while(parent&&parent.tagName!=='DETAILS')parent=parent.parentNode;if(parent)parent.open=true;
  h.instant=!!direct;if(direct)return direct;
  await b.fire('click');return element(h.root,'SELECT',label);
}
async function option(h,label,value) {
  const control=await edit(h,label);
  if(control.type==='checkbox') {
    if(value==='')return element(h.root,'BUTTON','Restore built-in default: '+label).fire('click');
    control.checked=value==='true';return control.fire('change');
  }
  control.value=value;return control.fire('change');
}
async function save(h) {if(h.instant)return;await element(h.root,'BUTTON','Save').fire('click');}
const btns = root => all(root).filter(el => el.tagName === "BUTTON");
const pending = () => { let resolve; const promise = new Promise(r => { resolve = r; }); return { resolve, promise }; };
const a = { id: "a".repeat(32), name: "Work NF", url: "https://host.invalid/office/", userId: "owner", authEpoch: 4 };
const b = { id: "b".repeat(32), name: "Home NF", url: "https://host.invalid/home/", userId: "reader", authEpoch: 6 };
const sid = s => ({ scope: "server", serverId: s.id });
const globalScope = { scope: "global" };
const row = (value, rest = {}) => ({ value, parentValue: value, override: null, source: "builtin", scope: "both", active: true, blockedReasons: [], type: "boolean", ...rest });
const deviceRow = (v, rest = {}) => row(v, { scope: "globalOnly", ...rest });
const choice = (v, options, rest = {}) => deviceRow(v, { type: "choice", choices: options, ...rest });
const integer = (v, min, max, rest = {}) => deviceRow(v, { type: "integer", min, max, ...rest });
const model = (s, revision, settings, blockedReasons = []) => ({ scope: s ? "server" : "global", serverId: s?.id ?? null, revision, settings, blockedReasons });
const themes = ["system", "light", "dark"];
const deviceRows = () => ({ language: choice("system", ["system", "zh-CN", "en"]), theme: choice("system", themes), reduceMotion: deviceRow(false), shortcutMode: choice("standard", ["standard", "disabled"]), restoreLayout: deviceRow(true), maxPanes: integer(6, 1, 6) });
function fixture(responses = [], props = {}) {
  const doc = { createElement(tag) { return new Element(this, tag); } };
  const root = doc.createElement("main");
  const title = doc.createElement("h1");
  title.textContent = "Manager header";
  root.append(title);
  const calls = [], notifications = [], appearance = [], confirmations = [], opens = [];
  const ctx = { root, native: true, server: a, t: (_, en) => en, current: () => true,
    call: async (op, args) => {
      calls.push([op, structuredClone(args)]);
      assert.ok(responses.length, `unexpected ${op}`);
      const response = responses.shift();
      if (response instanceof Error) throw response;
      return response;
    },
    notify: (...v) => notifications.push(v), onAppearance: v => appearance.push(v),
    confirm: async (...v) => { confirmations.push(v); return true; },
    openOriginal: async (...v) => { opens.push(v); },
    error: e => e?.code === "invalidCoreReply" ? "Invalid native response" : "Host unavailable", ...props };
  return { ctx, root, calls, notifications, appearance, confirmations, opens };
}

test("classic script exports only the views; no native host means no IPC or invented state", async () => {
  assert.deepEqual(Object.keys(globalThis.NFPolicy).sort(), ["renderInbox", "renderSettings"]);
  const h = fixture([], { native: false, server: null, t: zh => zh });
  await renderSettings(h.ctx);
  assert.match(h.root.textContent, /未连接原生宿主/);
  await renderInbox(h.ctx);
  assert.equal(h.root.children.length, 2);
  assert.equal(h.root.children[0].textContent, "Manager header");
  assert.doesNotMatch(h.root.textContent, /尚无已确认|已锁定/);
  assert.equal(btns(h.root).length, 0);
  assert.deepEqual(h.calls, []);
});

test('the desktop catalogue explicitly separates available and retired native policy keys', async () => {
  const {readFileSync}=require('node:fs'), path=require('node:path');
  const rust=readFileSync(path.resolve(__dirname,'../../../crates/policy/src/settings.rs'),'utf8');
  const defs=rust.match(/const DEFS: &\[Def\] = &\[([\s\S]+?)\];/)[1];
  const keys=[...defs.matchAll(/\b(global|both|cap)\(\s*"([A-Za-z]+)"/g)];
assert.equal(keys.length,73,'Every shared policy stays classified when the catalogue changes');
  const retired=new Set(['git','tasks','prefetch','gitLimit','gitIntervalSeconds','taskIntervalSeconds',
    'accelerate','publicBudgetMiB','notifyReview',
    'soundVolumeReview','soundToneReview','restoreLayout','quietEnabled','quietStart','quietEnd']);
  const rows=Object.fromEntries(keys.map(([,scope,key])=>[key,row(false,{scope:scope==='global'?'globalOnly':'both'})]));
  assert.ok([...retired].every(key=>Object.hasOwn(rows,key)), 'Retired keys stay readable on the native wire');
  const h=fixture([model(null,1,rows)],{server:null});
  await renderSettings(h.ctx);
  const categories=btns(h.root).map(n=>n.getAttribute('data-setting-category')).filter(Boolean);
  assert.deepEqual(categories,['appearance','network','workspace','sync','notifications','storage','about']);
  assert.deepEqual(btns(h.root).filter(n=>n.getAttribute('data-setting-category')).map(n=>n.getAttribute('aria-label')),
    ['Appearance','Connections and proxy','Windows and web pages','Sync and tracking','Notifications and sound','Privacy and storage','About and maintenance']);
  const placed=[];
  for(const category of categories) {
    await btns(h.root).find(n=>n.getAttribute('data-setting-category')===category).fire('click');
    placed.push(...all(h.root).map(n=>n.getAttribute('data-setting-key')).filter(Boolean));
  }
  const nativePlaced=placed.flatMap(key=>key==='askOnClose'?['askOnClose','keepRunningOnClose']:[key]);
  const globalOnlyHidden=new Set(['quickOutline','quickPlan']);
  assert.deepEqual(nativePlaced.sort(),Object.keys(rows).filter(key=>!retired.has(key)&&!globalOnlyHidden.has(key)).sort());
  assert.equal(placed.filter(key=>key==='askOnClose').length,1);
  assert.ok(!placed.includes('keepRunningOnClose'));
  assert.ok(placed.every(key=>!retired.has(key)));
});

test('the core selects supported settings and advanced placement independently of live permissions', async () => {
  const rows={autoFollowUnread:row(true,{supported:true,category:'sync',advanced:true}),
    background:row(false,{supported:true,category:'sync',advanced:false,active:false,blockedReasons:['ineligible']}),
    messages:row(true,{supported:false,override:true,source:'server'}),
    status:row(true,{supported:'yes',override:true,source:'server'})};
  const h=fixture([model(a,1,rows)],{settingsView:{group:'sync'}});await renderSettings(h.ctx);
  assert.ok(isAdvanced(settingNode(h,'autoFollowUnread')));
  assert.ok(settingNode(h,'background'));assert.ok(!settingNode(h,'messages'));assert.ok(!settingNode(h,'status'));
  assert.equal(element(h.root,'BUTTON','Reset available server overrides').disabled,true);
});
const closeRows=(ask,keep,explicit=true,rest={})=>({
  askOnClose:deviceRow(ask,{parentValue:true,override:explicit?ask:null,source:explicit?'global':'builtin',...rest.ask}),
  keepRunningOnClose:deviceRow(keep,{parentValue:false,override:explicit?keep:null,source:explicit?'global':'builtin',...rest.keep})
});

const settingNode=(h,key)=>all(h.root).find(n=>n.getAttribute('data-setting-key')===key);
const isAdvanced=node=>{for(let p=node?.parentNode;p;p=p.parentNode)if(p.tagName==='DETAILS')return true;return false;};
const categoryButton=(h,id)=>btns(h.root).find(n=>n.getAttribute('data-setting-category')===id);

test('notification catalogue keeps the device master global, event toggles shared, and quick actions server-only',async()=>{
  const notifications={notifyServer:row(true),notifyWaiting:row(true),notifyChat:row(true),notifyOutline:row(true),notifyPlan:row(false),sound:row(true),
    quickOutline:row(false),quickPlan:row(false)};
  const globalInitial={systemNotifications:deviceRow(true),...notifications};
  const globalChanged={...globalInitial,systemNotifications:deviceRow(false,{parentValue:true,override:false,source:'global'})};
  const device=fixture([model(null,1,globalInitial),model(null,2,globalChanged)],{server:null,settingsView:{group:'notifications'}});
  await renderSettings(device.ctx);
  for(const key of ['systemNotifications','notifyServer','notifyWaiting','notifyChat','notifyOutline','notifyPlan','sound'])assert.ok(settingNode(device,key),key);
  assert.equal(isAdvanced(settingNode(device,'systemNotifications')),false);
  assert.equal(settingNode(device,'quickOutline'),undefined);assert.equal(settingNode(device,'quickPlan'),undefined);
  const master=instant(device,'System notifications');master.checked=false;await master.fire('change');
  assert.deepEqual(device.calls[1],['policy.set',{scope:'global',expectedRevision:1,patch:{systemNotifications:false}}]);
  assert.match(device.root.textContent,/device-wide switch/);

  const verifiedServer={...a,selected:true,cleanup:null,loginMode:'native',loginState:'verified',verifiedAt:1700000000000};
  const initial={...notifications,quickOutline:row(false),quickPlan:row(false)};
  const enabled={...initial,quickOutline:row(true,{parentValue:false,override:true,source:'server'})};
  const single=fixture([model(verifiedServer,4,initial),model(verifiedServer,5,enabled)],{server:verifiedServer,settingsView:{group:'notifications'}});
  await renderSettings(single.ctx);
  for(const key of ['notifyServer','notifyWaiting','notifyChat','notifyOutline','notifyPlan','sound','quickOutline','quickPlan'])assert.ok(settingNode(single,key),key);
  assert.doesNotMatch(single.root.textContent,/owner/);assert.match(single.root.textContent,/Login status: Verified/);
  const quick=instant(single,'Allow outline approval from notifications');assert.equal(quick.disabled,false);quick.value='true';await quick.fire('change');
  assert.match(single.confirmations[0][1],/summary/i);
  assert.match(single.confirmations[0][1],/submit directly.*without a second confirmation/);
  assert.match(single.confirmations[0][1],/Execute draft starts the work/);
  assert.deepEqual(single.calls[1],['policy.set',{...sid(verifiedServer),expectedRevision:4,patch:{quickOutline:true}}]);
});

test('a native-verified web account may explicitly enable scoped quick actions, but a web source alone cannot',async()=>{
  const verified={...a,selected:true,cleanup:null,loginMode:'web',loginState:'verified',verifiedAt:1700000000000};
  const rows={quickOutline:row(false)},enabled={quickOutline:row(true,{parentValue:false,override:true,source:'server'})};
  const h=fixture([model(verified,1,rows),model(verified,2,enabled)],{server:verified,settingsView:{group:'notifications'}});await renderSettings(h.ctx);
  const quick=instant(h,'Allow outline approval from notifications');assert.equal(quick.disabled,false);quick.value='true';await quick.fire('change');
  assert.equal(h.confirmations.length,1);assert.deepEqual(h.calls[1],['policy.set',{...sid(verified),expectedRevision:1,patch:{quickOutline:true}}]);
  for(const patch of [{loginState:'webUnknown'},{loginState:'offline'},{userId:null},{authEpoch:0}]){
    const server={...verified,...patch,credentialSource:'webViewSession',credentialsSaved:true};
    const blocked=fixture([model(server,1,rows)],{server,settingsView:{group:'notifications'}});await renderSettings(blocked.ctx);
    assert.equal(instant(blocked,'Allow outline approval from notifications').disabled,true);assert.equal(blocked.calls.length,1);
  }
});
test('new notification policies reject a response with the wrong native scope',async()=>{
  for(const [server,setting] of [[null,['systemNotifications',row(true)]],[a,['notifyServer',deviceRow(true)]],[a,['quickPlan',deviceRow(false)]]]) {
    const h=fixture([model(server,1,{[setting[0]]:setting[1]})],{server,settingsView:{group:'notifications'}});
    await renderSettings(h.ctx);assert.match(h.root.textContent,/Invalid native response/);
    assert.equal(h.calls.length,1);
  }
});

test('unverified server can disable an existing quick action but cannot enable one',async()=>{
  const unverified={...a,loginMode:'web',loginState:'unverified',verifiedAt:null};
  const rows={quickOutline:row(false),quickPlan:row(true,{parentValue:false,override:true,source:'server'})};
  const disabled={...rows,quickPlan:row(false,{parentValue:false,override:false,source:'server'})};
  const h=fixture([model(unverified,2,rows),model(unverified,3,disabled)],{server:unverified,settingsView:{group:'notifications'}});
  await renderSettings(h.ctx);
  assert.equal(instant(h,'Allow outline approval from notifications').disabled,true);
  const plan=instant(h,'Allow plan approval from notifications');assert.equal(plan.disabled,false);plan.value='false';await plan.fire('change');
  assert.deepEqual(h.calls,[['policy.get',sid(unverified)],['policy.set',{...sid(unverified),expectedRevision:2,patch:{quickPlan:false}}]]);
  assert.equal(h.confirmations.length,0);  assert.match(h.root.textContent,/cannot be enabled before identity verification/i);
});

test('quick action consent is cancelled if the server identity changes before the write',async()=>{
  const verifiedServer={...a,selected:true,cleanup:null,loginMode:'native',loginState:'verified',verifiedAt:1700000000000};
  const rows={quickOutline:row(false)};
  const h=fixture([model(verifiedServer,4,rows)],{server:verifiedServer,settingsView:{group:'notifications'}});
  h.ctx.confirm=async(...args)=>{h.confirmations.push(args);h.ctx.server={...verifiedServer,loginState:'unverified',verifiedAt:null};return true;};
  await renderSettings(h.ctx);const quick=instant(h,'Allow outline approval from notifications');quick.value='true';await quick.fire('change');
  assert.equal(h.calls.filter(([op])=>op==='policy.set').length,0);
  assert.equal(h.confirmations.length,1);
});

test('legacy page-loading and account category links resolve to current categories without writes',async()=>{
  for(const [alias,group,title,rows] of [
    ['webLoading','workspace','Windows and web pages',{preloadWebPage:deviceRow(false)}],
    ['account','storage','Privacy and storage',{cacheMessages:row(true)}]
  ]) {
    const view={group:alias},h=fixture([model(null,1,rows)],{server:null,settingsView:view});
    await renderSettings(h.ctx);assert.equal(view.group,group);assert.ok(element(h.root,'H2',title));
    assert.ok(!categoryButton(h,alias));assert.deepEqual(h.calls,[['policy.get',globalScope]]);
  }
});

test('frequent controls stay primary while technical preferences are in their category advanced section',async()=>{
  const rows={...deviceRows(),...closeRows(true,false,false),
    openMode:choice('tab',['tab','window'],{scope:'both'}),preloadWebPage:deviceRow(false),backgroundWebRendering:choice('off',['off','current','all']),
    keySave:row(false),background:row(false),autoFollowActive:row(true),pauseAll:deviceRow(false),hotLimit:integer(12,1,50,{scope:'both'}),activityLimit:integer(48,0,99,{scope:'both'}),
    notifyWaiting:row(true),sound:row(true),soundMasterMuted:deviceRow(false),soundMasterVolume:integer(80,0,100),
    quietStart:integer(1320,0,1439),soundToneWaiting:choice('bell',['chime','bell','pulse'],{scope:'both'}),
    cacheMessages:row(true),privateBudgetMiB:integer(500,0,500),messageBudgetMiB:integer(128,0,128,{scope:'both'}),retentionDays:integer(30,0,30,{scope:'both'}),offlineLeaseMinutes:integer(15,0,15,{scope:'both'})};
  const h=fixture([model(null,1,rows)],{server:null});await renderSettings(h.ctx);
  const checks=[['workspace',['askOnClose','openMode','preloadWebPage','backgroundWebRendering','shortcutMode'],['maxPanes','keySave']],
    ['sync',['background','autoFollowActive'],['pauseAll','hotLimit','activityLimit']],
    ['notifications',['notifyWaiting','sound','soundMasterMuted','soundMasterVolume'],['soundToneWaiting']],
    ['storage',['cacheMessages','offlineLeaseMinutes'],['privateBudgetMiB','messageBudgetMiB','retentionDays']]];
  for(const [group,primary,advancedKeys] of checks) {
    await categoryButton(h,group).fire('click');
    for(const key of primary){assert.ok(settingNode(h,key));assert.equal(isAdvanced(settingNode(h,key)),false,key);}
    for(const key of advancedKeys){assert.ok(settingNode(h,key));assert.equal(isAdvanced(settingNode(h,key)),true,key);}
    assert.equal(element(h.root,'SUMMARY','Advanced settings').parentNode.open,false);
  }
  assert.match(h.root.textContent,/Quotas are ceilings, not preallocated space/);
});

test('search finds a closed advanced item and expands only the matching available settings',async()=>{
  const h=fixture([model(null,1,{cacheMessages:row(true),messageBudgetMiB:integer(128,0,128,{scope:'both'}),offlineLeaseMinutes:integer(15,0,15,{scope:'both'})})],
    {server:null,settingsView:{group:'storage'}});await renderSettings(h.ctx);
  assert.equal(element(h.root,'SUMMARY','Advanced settings').parentNode.open,false);
  const search=all(h.root).find(n=>n.type==='search');search.value='messageBudgetMiB';await search.fire('input');
  assert.equal(element(h.root,'SUMMARY','Advanced settings').parentNode.open,true);
  assert.ok(settingNode(h,'messageBudgetMiB'));assert.equal(settingNode(h,'cacheMessages'),undefined);assert.equal(settingNode(h,'offlineLeaseMinutes'),undefined);
  assert.deepEqual(h.calls,[['policy.get',globalScope]]);
});

test('tracking hints show actual desktop runtime caps and include the message budget in the total',async()=>{
  for(const [hot,total,messages,tracking] of [[50,0,12,48],[3,0,3,3],[2,99,2,48],[1,1,1,1]]) {
    const h=fixture([model(a,1,{hotLimit:integer(hot,1,50,{scope:'both',source:'global'}),activityLimit:integer(total,0,99,{scope:'both',source:'global'})})]);
    await renderSettings(h.ctx);
    assert.match(h.root.textContent,/12 message sessions and 48 total tracked sessions/);
    assert.match(h.root.textContent,/The total includes the message budget/);
    assert.ok(h.root.textContent.includes(`Current runtime budget: ${messages} message sessions and ${tracking} total tracked sessions.`));
    assert.deepEqual(h.calls,[['policy.get',sid(a)]]);
  }
});

test('incomplete or noninteger tracking rows never invent a current runtime budget',async()=>{
  for(const rows of [{hotLimit:integer(50,1,50,{scope:'both'})},{activityLimit:integer(0,0,99,{scope:'both'})},
    {hotLimit:integer(50,1,50,{scope:'both'}),activityLimit:row(false)}]) {
    const h=fixture([model(a,1,rows)]);await renderSettings(h.ctx);
    assert.match(h.root.textContent,/Desktop runtime caps/);assert.doesNotMatch(h.root.textContent,/Current runtime budget/);
  }
});

test('privacy keeps the existing public-assets action lazy, scoped and invalidated with its view',async()=>{
  let opened=0;const h=fixture([model(a,1,{cacheMessages:row(true)})],{settingsView:{group:'storage'},openAssets:()=>{opened++;}});
  await renderSettings(h.ctx);const open=element(h.root,'BUTTON','Inspect and clear public assets');
  assert.equal(opened,0);assert.deepEqual(h.calls,[['policy.get',sid(a)]]);
  await open.fire('click');assert.equal(opened,1);assert.equal(h.calls.length,1);
  await renderInbox({...h.ctx,server:null});await open.fire('click');assert.equal(opened,1);
  const global=fixture([model(null,1,{cacheMessages:row(true)})],{server:null,settingsView:{group:'storage'},openAssets:()=>{opened++;}});
  await renderSettings(global.ctx);assert.ok(!btns(global.root).some(n=>n.getAttribute('aria-label')==='Inspect and clear public assets'));
});

test('a visible-settings reset includes editable advanced overrides but preserves retired and unknown fields',async()=>{
  const rows={cacheMessages:row(false,{override:false,source:'server',parentValue:true}),
    messageBudgetMiB:integer(16,0,128,{scope:'both',override:16,source:'server',parentValue:128}),
    git:row(true,{override:true,source:'server'}),unknown:'ignored-private-marker'};
  const next={...rows,cacheMessages:row(true),messageBudgetMiB:integer(128,0,128,{scope:'both'})};
  const h=fixture([model(a,4,rows),model(a,5,next)],{settingsView:{group:'storage'}});await renderSettings(h.ctx);
  assert.equal(element(h.root,'SUMMARY','Advanced settings').parentNode.open,false);
  await element(h.root,'BUTTON','Reset available server overrides').fire('click');
  assert.deepEqual(h.calls[1],['policy.set',{...sid(a),expectedRevision:4,patch:{cacheMessages:null,messageBudgetMiB:null}}]);
  assert.match(h.confirmations[0][1],/Message limit per server/);assert.doesNotMatch(h.root.textContent,/ignored-private-marker/);
});

test('one close behavior projects all legacy combinations without changing remembered preferences',async()=>{
  for(const [ask,keep,label] of [[true,false,'Ask every time'],[true,true,'Ask every time'],[false,false,'Exit app'],[false,true,'Keep in tray']]) {
    const h=fixture([model(null,5,closeRows(ask,keep))],{server:null});await renderSettings(h.ctx);
    assert.match(h.root.textContent,new RegExp(`Effective value: ${label}`));
    assert.equal(all(h.root).filter(n=>n.getAttribute('data-setting-key')==='askOnClose').length,1);
    assert.ok(!all(h.root).some(n=>n.getAttribute('data-setting-key')==='keepRunningOnClose'));
    assert.doesNotMatch(h.root.textContent,/Restricted/);
    await edit(h,'When closing the last window');await save(h);
    assert.deepEqual(h.calls,[['policy.get',globalScope]]);
  }
});

test('all close choices write both original boolean settings once under the same revision',async()=>{
  for(const [mode,ask,keep] of [['ask',true,false],['exit',false,false],['tray',false,true]]) {
    const before=mode==='exit'?closeRows(true,false):closeRows(false,false);
    const h=fixture([model(null,8,before),model(null,9,closeRows(ask,keep))],{server:null});
    await renderSettings(h.ctx);await option(h,'When closing the last window',mode);await save(h);
    assert.deepEqual(h.calls,[['policy.get',globalScope],['policy.set',{scope:'global',expectedRevision:8,patch:{askOnClose:ask,keepRunningOnClose:keep}}]]);
    assert.equal(h.root.ownerDocument.activeElement.getAttribute('aria-label'),'When closing the last window');
  }
});

test('restoring close defaults clears both original overrides and the reset names the merged setting once',async()=>{
  for(const reset of [false,true]) {
    const h=fixture([model(null,2,closeRows(false,true)),model(null,3,closeRows(true,false,false))],{server:null});
    await renderSettings(h.ctx);
    if(reset) await element(h.root,'BUTTON','Reset available device overrides').fire('click');
    else {await option(h,'When closing the last window','');await save(h);}
    assert.deepEqual(h.calls[1],['policy.set',{scope:'global',expectedRevision:2,patch:{askOnClose:null,keepRunningOnClose:null}}]);
    assert.match(h.root.textContent,/Effective value: Ask every time/);
    if(reset) assert.equal((h.confirmations[0][1].match(/When closing the last window/g)||[]).length,1);
  }
});

test('an incomplete or read-only close pair cannot be edited or selectively reset',async()=>{
  const pair=closeRows(false,true);
  for(const rows of [
    {askOnClose:pair.askOnClose}, {keepRunningOnClose:pair.keepRunningOnClose},
    closeRows(false,true,true,{ask:{readOnly:true}}),closeRows(false,true,true,{keep:{editable:false}}),
    closeRows(false,true,true,{keep:{scope:'both'}})
  ]) {
    const h=fixture([model(null,1,rows)],{server:null});await renderSettings(h.ctx);
    const editButton=instant(h,'When closing the last window');
    assert.ok(!editButton||editButton.disabled);
    assert.equal(element(h.root,'BUTTON','Reset available device overrides').disabled,true);
    assert.deepEqual(h.calls,[['policy.get',globalScope]]);
  }
  const h=fixture([model(a,1,{...pair,messages:row(false)})]);await renderSettings(h.ctx);
  assert.ok(!all(h.root).some(n=>['askOnClose','keepRunningOnClose'].includes(n.getAttribute('data-setting-key'))));
});

test('a late close choice cannot update another scope and revision conflicts are never replayed',async()=>{
  const late=pending();let live=true;
  const h=fixture([model(null,4,closeRows(false,false)),late.promise],{server:null,current:()=>live});
  await renderSettings(h.ctx);const write=option(h,'When closing the last window','tray');
  await Promise.resolve();assert.equal(h.calls.at(-1)[0],'policy.set');
  live=false;late.resolve(model(null,5,closeRows(false,true)));await write;
  assert.deepEqual(h.notifications,[]);assert.deepEqual(h.appearance,[]);
  const conflict=Object.assign(new Error(),{code:'revisionConflict'});
  const g=fixture([model(null,1,closeRows(false,false)),conflict,model(null,2,closeRows(true,true))],{server:null});
  await renderSettings(g.ctx);await option(g,'When closing the last window','tray');await save(g);
  assert.deepEqual(g.calls.map(([op])=>op),['policy.get','policy.set','policy.get']);
  assert.match(g.root.textContent,/Values were reloaded/);assert.ok(element(g.root,'BUTTON','Apply this draft'));
  assert.match(g.root.textContent,/Effective value: Ask every time/);
});

test('search stays in the selected scope and proxy is read only on entering its category', async () => {
  const previous=globalThis.NFNetwork, reads=[];
  globalThis.NFNetwork={renderNetwork:async ctx=>{ reads.push(ctx); }};
  try {
    const h=fixture([model(null,1,{theme:choice('system',themes),background:row(false)})],{server:null});
    await renderSettings(h.ctx);
    const search=all(h.root).find(n=>n.type==='search');
    search.value='SOCKS5';await search.fire('input');
    assert.equal(reads.length,0);
    const matches=btns(h.root).filter(n=>n.getAttribute('data-setting-category'));
    assert.deepEqual(matches.map(n=>n.getAttribute('data-setting-category')),['network']);
    await matches[0].fire('click');
    assert.equal(reads.length,1);
    search.value='background';await search.fire('input');
    assert.equal(reads[0].current(),false);
    const single=fixture([model(a,1,{theme:choice('system',themes),background:row(false),restoreSelected:deviceRow(false)})]);
    await renderSettings(single.ctx);
    const searchOne=all(single.root).find(n=>n.type==='search');
    searchOne.value='SOCKS5';await searchOne.fire('input');
    assert.ok(!btns(single.root).some(n=>n.getAttribute('data-setting-category')));
    assert.equal(reads.length,1);
  } finally { globalThis.NFNetwork=previous; }
});

test('standalone uses one global policy and skips the unused restore-selection preference even on reset', async () => {
  const restoreSelected=deviceRow(true,{parentValue:false,override:true,source:'global'});
  const saved=deviceRow(true,{parentValue:false,override:true,source:'global'});
  const snapshot=(revision,reduceMotion)=>model(null,revision,{restoreSelected,reduceMotion});
  const h=fixture([snapshot(1,deviceRow(false)),snapshot(2,saved),snapshot(3,deviceRow(false))],{standalone:true,servers:[a]});
  await renderSettings(h.ctx);
  assert.ok(!all(h.root).some(n=>['settings-device-scope','settings-instance-scope'].includes(n.id)));
  await option(h,'Reduce motion','true');
  await categoryButton(h,'network').fire('click');
  assert.match(h.root.textContent,/direct local connection/);
  assert.ok(!all(h.root).some(n=>n.getAttribute('data-setting-key')==='restoreSelected'));
  await element(h.root,'BUTTON','Restore available settings to defaults').fire('click');
  assert.deepEqual(h.calls,[['policy.get',globalScope],['policy.set',{...globalScope,expectedRevision:1,patch:{reduceMotion:true}}],
    ['policy.set',{...globalScope,expectedRevision:2,patch:{reduceMotion:null}}]]);
  assert.equal(element(h.root,'BUTTON','Restore available settings to defaults').disabled,true);
  const regular=fixture([snapshot(1,deviceRow(false))],{server:null});
  await renderSettings(regular.ctx);await categoryButton(regular,'network').fire('click');
  assert.equal(instant(regular,'Restore selected servers on startup').checked,true);
});

test("an explicit false differs from inheritance even when the effective value is already false", async () => {
  const initial = row(false, { source: "global", active: false, blockedReasons: ["backgroundOff"] });
  const rows = { messages: initial, theme: deviceRow("dark"), allowApprove: row(false) };
  const h = fixture([model(a, 6, rows, ["backgroundOff"]), model(a, 7, { ...rows, messages: { ...initial, override: false, source: "server" } }), model(a, 8, rows)]);
  await renderSettings(h.ctx);
  assert.match(h.root.textContent, /Device default/);
  assert.match(h.root.textContent, /Background sync is off/);
  assert.doesNotMatch(h.root.textContent, /Theme/);
  await option(h, "Narrator messages", "false");
  await save(h);
  assert.match(h.root.textContent, /Server override/);
  const select = await edit(h, "Narrator messages");
  assert.equal(select.value, "false");
  assert.match(select.textContent, /Inherit device value: Off/);
  select.value = "";
  await select.fire("change");
  await save(h);
  assert.deepEqual(h.calls, [["policy.get", sid(a)], ["policy.set", { ...sid(a), expectedRevision: 6, patch: { messages: false } }], ["policy.set", { ...sid(a), expectedRevision: 7, patch: { messages: null } }]]);
  assert.deepEqual(h.appearance, []);
  assert.equal(h.confirmations.length, 0);
});

test("automatic narrator discovery is editable separately from disabled background and message sync", async () => {
  const rows={background:row(false),messages:row(false),autoFollowActive:row(true)};
  const changed={...rows,autoFollowActive:row(false,{parentValue:true,override:false,source:"server"})};
  const h=fixture([model(a,3,rows),model(a,4,changed)]);
  await renderSettings(h.ctx);
  assert.match(h.root.textContent,/Controls automatic discovery of active narrators/);
  const control=await edit(h,"Automatically follow active narrators");
  assert.match(control.textContent,/Inherit device value: On/);
  control.value="false";await control.fire("change");await save(h);
  assert.deepEqual(h.calls,[["policy.get",sid(a)],["policy.set",{...sid(a),expectedRevision:3,patch:{autoFollowActive:false}}]]);
});

test("scope quotas distinguish the saved and effective limits and send zero as an integer", async () => {
  const q = row(8, { parentValue: 8, override: 16, source: "server", blockedReasons: ["globalCeiling"], type: "integer", min: 0, max: 8 });
  const h = fixture([model(a, 0, { messageBudgetMiB: q }), model(a, 1, { messageBudgetMiB: { ...q, value: 0, override: 0, blockedReasons: [] } })]);
  await renderSettings(h.ctx);
  assert.match(h.root.textContent, /Saved override: 16/);
  assert.match(h.root.textContent, /Limited by the device ceiling/);
  await edit(h, "Message limit per server (MiB)");
  const input = all(h.root).find(n=>n.tagName==="INPUT"&&n.type!=="search");
  assert.equal(input.max, "8");
  for (const bad of ["", "-1", "7.5", "1e0", "9", "Infinity"]) {
    input.value = bad;
    await input.fire("input");
    assert.equal(element(h.root, "BUTTON", "Save").disabled, true);
  }
  input.value = "0";
  await input.fire("input");
  await save(h);
  assert.deepEqual(h.calls[1], ["policy.set", { ...sid(a), expectedRevision: 0, patch: { messageBudgetMiB: 0 } }]);
});

test("global success delivers the actual five appearance values, omitting serverId and defaults on write", async () => {
  const next = { ...deviceRows(), theme: choice("dark", themes, { override: "dark", source: "global", parentValue: "system" }) };
  const h = fixture([model(null, 0, deviceRows()), model(null, 1, next)], { server: null });
  await renderSettings(h.ctx);
  assert.deepEqual(h.appearance, []);
  await option(h, "Theme", "dark");
  assert.equal(instant(h,'Theme').value,'dark');
  assert.ok(!btns(h.root).some(n=>n.getAttribute('aria-label')==='Save'));
  assert.deepEqual(h.calls, [["policy.get", globalScope], ["policy.set", { scope: "global", expectedRevision: 0, patch: { theme: "dark" } }]]);
  assert.deepEqual(h.appearance, [{ theme: "dark", language: "system", reduceMotion: false, maxPanes: 6, shortcutMode: "standard" }]);
  assert.equal(h.notifications.length, 1);
});

test('global switches commit once on change and restore defaults with a separate null action',async()=>{
  const initial={cacheMessages:row(true)},changed={cacheMessages:row(false,{parentValue:true,override:false,source:'global'})};
  const h=fixture([model(null,1,initial),model(null,2,changed),model(null,3,initial)],{server:null,settingsView:{group:'storage'}});
  await renderSettings(h.ctx);const toggle=instant(h,'Cache message bodies');assert.equal(toggle.type,'checkbox');assert.equal(toggle.getAttribute('role'),'switch');
  assert.equal(toggle.checked,true);assert.ok(!btns(h.root).some(n=>n.getAttribute('aria-label')==='Edit Cache message bodies'||n.getAttribute('aria-label')==='Save'));
  toggle.checked=false;await toggle.fire('change');assert.deepEqual(h.calls[1],['policy.set',{scope:'global',expectedRevision:1,patch:{cacheMessages:false}}]);
  await toggle.fire('change');assert.equal(h.calls.length,2);assert.equal(instant(h,'Cache message bodies').checked,false);
  await element(h.root,'BUTTON','Restore built-in default: Cache message bodies').fire('click');
  assert.deepEqual(h.calls[2],['policy.set',{scope:'global',expectedRevision:2,patch:{cacheMessages:null}}]);assert.equal(instant(h,'Cache message bodies').checked,true);
});

test('enum selection commits immediately and explicit same-value choices differ from inheritance',async()=>{
  const base={theme:choice('system',themes)},explicit={theme:choice('system',themes,{override:'system',source:'global'})};
  const h=fixture([model(null,1,base),model(null,2,explicit),model(null,3,base)],{server:null});await renderSettings(h.ctx);
  const select=instant(h,'Theme');assert.equal(select.value,'');await select.fire('change');assert.equal(h.calls.length,1);
  select.value='system';await select.fire('change');assert.deepEqual(h.calls[1],['policy.set',{scope:'global',expectedRevision:1,patch:{theme:'system'}}]);
  const saved=instant(h,'Theme');await saved.fire('change');assert.equal(h.calls.length,2);saved.value='';await saved.fire('change');
  assert.deepEqual(h.calls[2],['policy.set',{scope:'global',expectedRevision:2,patch:{theme:null}}]);
});

test('server tri-state controls ignore initialization and invalid values but preserve explicit false',async()=>{
  const inherited=row(false,{source:'global'}),explicit=row(false,{parentValue:false,override:false,source:'server'});
  const h=fixture([model(a,4,{messages:inherited}),model(a,5,{messages:explicit}),model(a,6,{messages:inherited})]);await renderSettings(h.ctx);
  const initial=instant(h,'Narrator messages');assert.deepEqual(initial.children.map(n=>n.value),['','true','false']);
  await initial.fire('change');initial.value='invalid';await initial.fire('change');assert.equal(h.calls.length,1);
  initial.value='false';await initial.fire('change');assert.deepEqual(h.calls[1],['policy.set',{...sid(a),expectedRevision:4,patch:{messages:false}}]);
  const current=instant(h,'Narrator messages');await current.fire('change');assert.equal(h.calls.length,2);current.value='';await current.fire('change');
  assert.deepEqual(h.calls[2],['policy.set',{...sid(a),expectedRevision:5,patch:{messages:null}}]);
});

test('changing a dependent preference does not auto-enable background, cached messages or sound',async()=>{
  const rows={background:row(false),messages:row(true,{active:false,blockedReasons:['backgroundOff']}),chat:row(true),sound:row(false),
    soundToneWaiting:choice('bell',['bell','chime','pulse'],{scope:'both'})};
  const h=fixture([model(a,1,rows),model(a,2,{...rows,soundToneWaiting:choice('chime',['bell','chime','pulse'],{scope:'both',override:'chime',source:'server',parentValue:'bell'})})]);
  await renderSettings(h.ctx);assert.match(h.root.textContent,/will not enable background sync or change other settings/);
  await categoryButton(h,'notifications').fire('click');assert.match(h.root.textContent,/editing them does not unmute alerts/);
  const tone=instant(h,'Waiting tone');tone.value='chime';await tone.fire('change');
  assert.deepEqual(h.calls[1],['policy.set',{...sid(a),expectedRevision:1,patch:{soundToneWaiting:'chime'}}]);
});

test('integer settings still wait for explicit valid save and cannot enable disabled cache as a side effect',async()=>{
  const rows={cacheMessages:row(false),messageBudgetMiB:integer(16,0,128,{scope:'both'})};
  const next={...rows,messageBudgetMiB:integer(0,0,128,{scope:'both',parentValue:16,override:0,source:'server'})};
  const h=fixture([model(a,2,rows),model(a,3,next)],{settingsView:{group:'storage'}});await renderSettings(h.ctx);
  await option(h,'Message limit per server (MiB)','custom');const value=all(h.root).find(n=>n.type==='number');assert.ok(value);value.value='0';await value.fire('input');
  assert.equal(h.calls.length,1);assert.match(h.root.textContent,/editing them does not enable caching/);await save(h);
  assert.deepEqual(h.calls[1],['policy.set',{...sid(a),expectedRevision:2,patch:{messageBudgetMiB:0}}]);
});

test('an active integer draft disables instant controls until the explicit edit is cancelled',async()=>{
  const rows={cacheMessages:row(true),messageBudgetMiB:integer(16,0,128,{scope:'both'})},changed={...rows,cacheMessages:row(false,{parentValue:true,override:false,source:'server'})};
  const h=fixture([model(a,1,rows),model(a,2,changed)],{settingsView:{group:'storage'}});await renderSettings(h.ctx);
  await edit(h,'Message limit per server (MiB)');const blocked=instant(h,'Cache message bodies');assert.equal(blocked.disabled,true);
  blocked.value='false';await blocked.fire('change');assert.equal(h.calls.length,1);await element(h.root,'BUTTON','Cancel').fire('click');
  const enabled=instant(h,'Cache message bodies');assert.equal(enabled.disabled,false);enabled.value='false';await enabled.fire('change');
  assert.deepEqual(h.calls[1],['policy.set',{...sid(a),expectedRevision:1,patch:{cacheMessages:false}}]);
});

test('pending writes keep the current detail, query, expanded section and effective values mounted',async()=>{
  const rows={...closeRows(false,false),maxPanes:integer(6,1,6)},late=pending();
  const h=fixture([model(null,1,rows),late.promise],{server:null,settingsView:{group:'workspace'}});await renderSettings(h.ctx);
  const heading=element(h.root,'H2','Windows and web pages'),search=all(h.root).find(n=>n.type==='search'),more=element(h.root,'SUMMARY','Advanced settings').parentNode,max=settingNode(h,'maxPanes');
  more.open=true;await more.fire('toggle');const write=option(h,'When closing the last window','tray');await Promise.resolve();
  assert.equal(h.calls.at(-1)[0],'policy.set');assert.equal(instant(h,'When closing the last window').disabled,true);
  assert.ok(h.root.contains(heading)&&h.root.contains(search)&&h.root.contains(more)&&h.root.contains(max));
  assert.match(h.root.textContent,/Effective value: Exit app/);assert.match(h.root.textContent,/Saving settings/);
  late.resolve(model(null,2,{...closeRows(false,true),maxPanes:rows.maxPanes}));await write;
  assert.equal(element(h.root,'H2','Windows and web pages'),heading);assert.equal(all(h.root).find(n=>n.type==='search'),search);
  assert.equal(element(h.root,'SUMMARY','Advanced settings').parentNode,more);assert.equal(more.open,true);assert.equal(settingNode(h,'maxPanes'),max);
  assert.equal(instant(h,'When closing the last window').disabled,false);assert.match(h.root.textContent,/Settings saved and confirmed/);
});

test('ordinary failure reads actual values, retains a draft across same-scope remount and never replays it',async()=>{
  const rows={messages:row(false)},failure=Object.assign(new Error(),{code:'hostUnavailable'}),view={group:'sync'};
  const h=fixture([model(a,1,rows),failure,model(a,1,rows),model(a,1,rows),model(b,1,rows)],{settingsView:view});await renderSettings(h.ctx);
  await option(h,'Narrator messages','true');assert.deepEqual(h.calls.map(([op])=>op),['policy.get','policy.set','policy.get']);
  assert.match(h.root.textContent,/Current values were checked/);assert.match(h.root.textContent,/Unsaved: On/);assert.equal(instant(h,'Narrator messages').value,'');
  await renderSettings(h.ctx);assert.match(h.root.textContent,/Unsaved: On/);assert.equal(h.calls.filter(([op])=>op==='policy.set').length,1);
  await renderSettings({...h.ctx,server:b});assert.doesNotMatch(h.root.textContent,/Unsaved: On/);assert.equal(h.calls.filter(([op])=>op==='policy.set').length,1);
});

test('postcommit errors read matching persisted values without claiming application success or replaying',async()=>{
  const initial={cacheMessages:row(true)},saved={cacheMessages:row(false,{override:false,source:'global',parentValue:true})};
  const h=fixture([model(null,1,initial),Object.assign(new Error(),{code:'serviceUnavailable'}),model(null,2,saved)],{server:null,settingsView:{group:'storage'}});
  await renderSettings(h.ctx);await option(h,'Cache message bodies','false');
  assert.deepEqual(h.calls.map(([op])=>op),['policy.get','policy.set','policy.get']);assert.equal(instant(h,'Cache message bodies').checked,false);
  assert.match(h.root.textContent,/application was not confirmed/);assert.doesNotMatch(h.root.textContent,/Unsaved:|Settings saved and confirmed/);assert.equal(h.notifications.length,0);
});

test('unavailable readback preserves last-read values and disables writes until explicit reload',async()=>{
  const rows={messages:row(false)},error=Object.assign(new Error(),{code:'hostUnavailable'});
  const h=fixture([model(a,1,rows),error,error,model(a,2,rows)]);await renderSettings(h.ctx);await option(h,'Narrator messages','true');
  assert.match(h.root.textContent,/Last-read values and the draft are kept/);assert.equal(instant(h,'Narrator messages').disabled,true);
  assert.equal(element(h.root,'BUTTON','Apply this draft').disabled,true);assert.match(h.root.textContent,/Unsaved: On/);
  await element(h.root,'BUTTON','Reload settings').fire('click');assert.equal(instant(h,'Narrator messages').disabled,false);
  assert.match(h.root.textContent,/Unsaved: On/);assert.equal(h.calls.filter(([op])=>op==='policy.set').length,1);
});

test('wrong-scope or stale readback cannot replace the current confirmed values',async()=>{
  for(const data of [model(b,3,{messages:row(true)}),model(a,0,{messages:row(true)})]) {
    const h=fixture([model(a,1,{messages:row(false)}),new Error(),data]);await renderSettings(h.ctx);await option(h,'Narrator messages','true');
    assert.match(h.root.textContent,/Work NF/);assert.doesNotMatch(h.root.textContent,/Home NF|Effective value: On/);
    assert.equal(instant(h,'Narrator messages').disabled,true);assert.match(h.root.textContent,/Unsaved: On/);
  }
});

test('multiple failed preferences keep independent drafts, and discarding one does not write or erase the other',async()=>{
  const rows={background:row(false),autoFollowActive:row(true)},error=new Error(),view={group:'sync'};
  const h=fixture([model(a,1,rows),error,model(a,1,rows),error,model(a,1,rows)],{settingsView:view});await renderSettings(h.ctx);
  await option(h,'Allow background sync','true');await option(h,'Automatically follow active narrators','false');
  assert.deepEqual(Object.keys(view.drafts).sort(),['autoFollowActive','background']);assert.equal(h.calls.filter(([op])=>op==='policy.set').length,2);
  await element(settingNode(h,'autoFollowActive'),'BUTTON','Discard draft').fire('click');
  assert.deepEqual(Object.keys(view.drafts),['background']);assert.equal(h.calls.filter(([op])=>op==='policy.set').length,2);
});

test('a draft that exceeds refreshed numeric limits stays visible and cannot be replayed',async()=>{
  const initial={messageBudgetMiB:integer(16,0,128,{scope:'both'})},read={messageBudgetMiB:integer(16,0,32,{scope:'both',override:16,source:'server',parentValue:32})};
  const h=fixture([model(a,1,initial),new Error(),model(a,2,read)],{settingsView:{group:'storage'}});await renderSettings(h.ctx);
  await option(h,'Message limit per server (MiB)','custom');let value=all(h.root).find(n=>n.type==='number');value.value='64';await value.fire('input');await save(h);
  assert.match(h.root.textContent,/Unsaved: 64/);assert.equal(element(h.root,'BUTTON','Apply this draft').disabled,true);
  await edit(h,'Message limit per server (MiB)');value=all(h.root).find(n=>n.type==='number');assert.equal(value.value,'64');assert.equal(value.max,'32');
  assert.equal(element(h.root,'BUTTON','Save').disabled,true);assert.equal(h.calls.filter(([op])=>op==='policy.set').length,1);
});

test("available device reset preserves retired overrides and applies appearance even after a nonappearance key", async () => {
  const git=row(true,{override:true,source:'global'});
  const rows={messages:row(true,{override:true,source:'global',parentValue:false}),...deviceRows(),
    theme:choice('dark',themes,{override:'dark',source:'global',parentValue:'system'}),git};
  const h=fixture([model(null,2,rows),model(null,3,{...deviceRows(),messages:row(false),git})],{server:null});
  await renderSettings(h.ctx);
  await element(h.root,'BUTTON','Reset available device overrides').fire('click');
  assert.deepEqual(h.calls[1],['policy.set',{scope:'global',expectedRevision:2,patch:{messages:null,theme:null}}]);
  assert.deepEqual(h.appearance,[{theme:'system',language:'system',reduceMotion:false,maxPanes:6,shortcutMode:'standard'}]);
  assert.doesNotMatch(h.confirmations[0][1],/Git/);
  assert.equal(element(h.root,'BUTTON','Reset available device overrides').disabled,true);
});

test("web page loading edits and defaults are device-only and independent of alerts", async () => {
  const modes = ["off", "current", "all"];
  const rows = { preloadWebPage: deviceRow(false), backgroundWebRendering: choice("off", modes), sound: row(true) };
  const preloaded = { ...rows, preloadWebPage: deviceRow(true, { override: true, source: "global", parentValue: false }) };
  const rendering = { ...preloaded, backgroundWebRendering: choice("current", modes, { override: "current", source: "global", parentValue: "off" }) };
  const h = fixture([model(null, 0, rows), model(null, 1, preloaded), model(null, 2, rendering)], { server: null });
  await renderSettings(h.ctx);
  const category = btns(h.root).find(el => el.getAttribute("data-setting-category") === "workspace");
  assert.ok(category);
  await category.fire("click");
  const group = element(h.root, "H2", "Windows and web pages").parentNode;
  assert.match(group.textContent, /without enabling notifications or audio/);
  assert.equal(all(group).filter(el => el.textContent === "Effective value: Off").length, 2);
  await option(h, "Preload web pages", "true");
  await save(h);
  const select = await edit(h, "Background rendering");
  assert.deepEqual(select.children.map(el => [el.value, el.textContent]), [
    ["", "Use built-in value: Off"], ["off", "Off"], ["current", "Current page only"], ["all", "All open pages"]
  ]);
  select.value = "current";
  await select.fire("change");
  await save(h);
  assert.deepEqual(h.calls, [
    ["policy.get", globalScope],
    ["policy.set", { ...globalScope, expectedRevision: 0, patch: { preloadWebPage: true } }],
    ["policy.set", { ...globalScope, expectedRevision: 1, patch: { backgroundWebRendering: "current" } }]
  ]);
  const server = fixture([model(a, 2, rows)]);
  await renderSettings(server.ctx);
  assert.doesNotMatch(server.root.textContent, /Web page loading|Preload web pages|Background rendering/);
  assert.match(server.root.textContent, /Notification sound/);
});
test('platform pane cap follows native bounds while retired quiet-hours rows have no editor',async()=>{
  const rows={maxPanes:integer(2,1,2),quietEnabled:deviceRow(true,{override:true,source:'global'}),quietStart:integer(1320,0,1439,{override:1320,source:'global'}),quietEnd:integer(420,0,1439,{override:420,source:'global'})};
  const h=fixture([model(null,0,rows)],{server:null});await renderSettings(h.ctx);await edit(h,'Live pane limit');assert.equal(all(h.root).find(n=>n.tagName==='INPUT'&&n.type!=='search').max,'2');
  await element(h.root,'BUTTON','Cancel').fire('click');assert.ok(!all(h.root).some(n=>n.type==='time'));assert.ok(!btns(h.root).some(n=>/Quiet hours/.test(n.getAttribute('aria-label')??'')));
  assert.deepEqual(h.calls,[['policy.get',globalScope]]);
});

test("stale revision blocks all further writes; reload is an explicit read only", async () => {
  const conflict = Object.assign(new Error("untrusted wording"), { code: "revisionConflict" });
  const h = fixture([model(a,3,{background:row(false)}),conflict,model(a,12,{background:row(true,{source:'global'})}),model(a,13,{background:row(true,{source:'global'})})]);
  await renderSettings(h.ctx);
  const oldControl = await edit(h, 'Allow background sync');oldControl.value='true';
  await oldControl.fire('change');await oldControl.fire('change');await oldControl.fire('change');
  assert.match(h.root.textContent, /Settings changed elsewhere/);
  assert.doesNotMatch(h.root.textContent, /untrusted wording/);
  assert.deepEqual(h.calls.map(x=>x[0]),['policy.get','policy.set','policy.get']);
  await element(h.root,'BUTTON','Reload settings').fire('click');
  assert.deepEqual(h.calls.map(x=>x[0]),['policy.get','policy.set','policy.get','policy.get']);
  assert.match(h.root.textContent, /Device default/);
  assert.match(h.root.textContent, /Unsaved: On/);
  assert.ok(element(h.root,'BUTTON','Apply this draft'));
  assert.equal(h.notifications.length, 0);
});

test("reset names just this scope and its affected overrides; cancel never writes", async () => {
  const rows = { messages: row(false, { override: false, source: "server" }), git: row(false) };
  const h = fixture([model(a, 9, rows), model(a, 10, { ...rows, messages: row(false) })]);
  await renderSettings(h.ctx);
  const reset = element(h.root, "BUTTON", "Reset available server overrides");
  h.ctx.confirm = async (...args) => { h.confirmations.push(args); return false; };
  await reset.fire("click");
  assert.equal(h.calls.length, 1);
  assert.match(h.confirmations[0][1], /Work NF/);
  assert.match(h.confirmations[0][1], /Narrator messages/);
  assert.match(h.confirmations[0][1], /Credentials, site data, caches/);
  assert.doesNotMatch(h.confirmations[0][1], /Git summaries|Home NF/);
  await reset.fire('click');assert.equal(h.calls.length,1); // Cancellation keeps the same visible control and never writes.
  h.ctx.confirm=async()=>true;await reset.fire('click');
  assert.deepEqual(h.calls[1],['policy.set',{...sid(a),expectedRevision:9,patch:{messages:null}}]);
  await reset.fire('click');assert.equal(h.calls.length,2); // The replaced old control is now invalid.
  assert.equal(element(h.root, "BUTTON", "Reset available server overrides").disabled, true);
});

test("retired and read-only overrides remain untouched by a single available-settings patch", async () => {
  const rows = {
    messages: row(false, { override: false, source: "server" }),
    chat: row(true, { override: true, source: "server" }),
    status: row(true, { override: true, source: "server", readOnly: true }),
    git: row(true, { override: true, source: "server" }),
    notifyReview: row(true, { override: true, source: "server" })
  };
  const h = fixture([model(a, 8, rows), model(a, 9, { ...rows, messages: row(false), chat: row(true) })]);
  await renderSettings(h.ctx);
  assert.equal(instant(h, 'Status and alerts').disabled, true);
  assert.ok(!all(h.root).some(n=>['git','notifyReview'].includes(n.getAttribute('data-setting-key'))));
  await element(h.root, "BUTTON", "Reset available server overrides").fire("click");
  assert.deepEqual(h.calls[1], ["policy.set", { ...sid(a), expectedRevision: 8, patch: { messages: null, chat: null } }]);
  assert.doesNotMatch(h.confirmations[0][1], /Git summaries|approval|Status and alerts/);
  assert.equal(element(h.root, "BUTTON", "Reset available server overrides").disabled, true);
});

test("read-only policy replies and retired-only overrides cannot trigger a reset", async () => {
  for (const flags of [{ readOnly: true }, { editable: false }, { editable: 'unexpected' }, { readOnly: null }]) {
    const data = { ...model(a, 1, { messages: row(true, { override: true, source: "server" }) }), ...flags };
    const h = fixture([data]);
    await renderSettings(h.ctx);
    assert.equal(instant(h, 'Narrator messages').disabled, true);
    assert.equal(element(h.root, "BUTTON", "Reset available server overrides").disabled, true);
    await element(h.root, "BUTTON", "Reset available server overrides").fire("click");
    assert.equal(h.calls.length, 1);
  }
  const h = fixture([model(a, 1, { messages: row(false), git: row(true, { override: true, source: "server" }) })]);
  await renderSettings(h.ctx);
  assert.equal(element(h.root, "BUTTON", "Reset available server overrides").disabled, true);
});

test("a late read from A cannot replace B; a stale reset dialog cannot write", async () => {
  const late = pending();
  const h = fixture([late.promise, model(b, 2, { messages: row(false, { source: "server", override: false }) })]);
  const first = renderSettings(h.ctx);
  const dialog = pending();
  const cb = { ...h.ctx, server: b, confirm: () => dialog.promise };
  await renderSettings(cb);
  late.resolve(model(a, 1, { messages: row(true) }));
  await first;
  assert.match(h.root.textContent, /Home NF/);
  assert.doesNotMatch(h.root.textContent, /Work NF/);
  const waiting = element(h.root, "BUTTON", "Reset available server overrides").fire("click");
  await renderInbox({ ...cb, server: null });
  dialog.resolve(true);
  await waiting;
  assert.deepEqual(h.calls, [["policy.get", sid(a)], ["policy.get", sid(b)]]);
});

test("a confirmed global write after navigation applies preferences but never changes the old details or announces", async () => {
  const late = pending();let current = true;
  const h = fixture([model(null, 5, deviceRows()), late.promise], { server: null, current: () => current });
  await renderSettings(h.ctx);const write = option(h, "Theme", "dark");await Promise.resolve();assert.equal(h.calls.at(-1)[0],'policy.set');
  const oldText=h.root.textContent;current = false;
  late.resolve(model(null, 6, {...deviceRows(),theme:choice('dark',themes,{override:'dark',source:'global'})}));await write;
  assert.equal(h.appearance.length,1);assert.equal(h.appearance[0].theme,'dark');assert.equal(h.root.textContent,oldText);assert.equal(h.ctx.settingsView?.focusKey,undefined);
  assert.deepEqual(h.notifications, []);
});

test("mismatched and malformed snapshots cannot be edited; unknown fields survive available resets", async () => {
  for (const invalid of [model(b, 2, { messages: row(true) }), model(a, 1.5, { messages: row(true) }), model(a, 2, { messages: row("secret-marker") })]) {
    const h = fixture([invalid]);
    await renderSettings(h.ctx);
    assert.match(h.root.textContent, /Invalid native response/);
    assert.doesNotMatch(h.root.textContent, /secret-marker/);
    assert.equal(btns(h.root).some(n => n.textContent === "Edit"), false);
  }
  const rows = { mystery: "sensitive-ignored", messages: row(false, { override: false, source: "server" }) };
  const h = fixture([model(a, 2, rows), model(a, 3, { ...rows, messages: row(false) })]);
  await renderSettings(h.ctx);
  assert.doesNotMatch(h.root.textContent, /sensitive-ignored/);
  assert.equal(element(h.root, "BUTTON", "Reset available server overrides").disabled, false);
  await element(h.root, "BUTTON", "Reset available server overrides").fire("click");
  assert.deepEqual(h.calls[1], ["policy.set", { ...sid(a), expectedRevision: 2, patch: { messages: null } }]);
  assert.doesNotMatch(h.confirmations[0][1], /mystery|sensitive-ignored/);
  assert.match(h.confirmations[0][1], /Unlisted, retired and read-only settings are unchanged/);
});

const aid = "1".repeat(32), other = "2".repeat(32);
const entry = { kind: "waiting", actionId: aid, read: false, resolved: false };
const list = (...items) => ({ items, locked: false, truncated: false });
const verified = { actionId: aid, serverId: a.id, authEpoch: a.authEpoch, kind: "waiting", status: "revalidate" };

test("preference off is not a hardware restriction; no native type or range means no editing", async () => {
  const ok = fixture([model(null, 3, { reduceMotion: deviceRow(false, { active: false }), theme: choice("system", ["system", "light"]) })], { server: null });
  await renderSettings(ok.ctx);
  assert.doesNotMatch(ok.root.textContent, /Restricted/);
  const select = await edit(ok, "Theme");
  assert.deepEqual(select.children.map(o => o.value), ["", "system", "light"]);
  for (const invalid of [row(true, { type: undefined }), integer(1, 0, undefined), integer(2, 4, 1)]) {
    const h = fixture([model(null, 9, { maxPanes: invalid })], { server: null });
    await renderSettings(h.ctx);
    assert.match(h.root.textContent, /Invalid native response/);
    assert.ok(element(h.root,"BUTTON","Reload settings"));
    assert.ok(btns(h.root).every(n=>!n.getAttribute('aria-label')?.startsWith('Edit ')));
  }
});

test("an unlocked list cannot display private entries if local server identity is absent", async () => {
  for (const missing of [{ userId: null }, { authEpoch: 0 }, { selected: false }]) {
    const h = fixture([list(entry)], { server: { ...a, ...missing } });
    await renderInbox(h.ctx);
    assert.match(h.root.textContent, /identity could not be matched/);
    assert.doesNotMatch(h.root.textContent, /Waiting alert|Unread/);
    assert.equal(h.calls.length, 1);
  }
});

test("a locked or malformed inbox never renders rows or an empty-success message", async () => {
  for (const result of [{ items: [entry] }, { locked: true, items: [entry] }, list({ ...entry, actionId: "https://bad.invalid/private" }), list(entry, entry),
    list({...entry,detail:{bad:true}}),list({...entry,writeState:7})]) {
    const h = fixture([result]);
    await renderInbox(h.ctx);
    assert.doesNotMatch(h.root.textContent, /Waiting alert|No confirmed alerts|bad.invalid/);
    assert.match(h.root.textContent, /Inbox locked|Invalid native response/);
    assert.deepEqual(h.calls, [["inbox.list", { serverId: a.id }]]);
  }
  const empty = fixture([list()]);
  await renderInbox(empty.ctx);
  assert.match(empty.root.textContent, /No confirmed alerts/);
});

test('the inbox distinguishes local waiting categories without exposing arbitrary payloads or sending decisions',async()=>{
  for(const [detail,label] of [['permission','Permission request'],['question','Question waiting for input'],['plan','Plan awaiting approval'],['outline','Outline awaiting review'],['__proto__','Waiting alert']]) {
    const h=fixture([list({...entry,detail,canDecide:true,requestLabel:'private-server-text'})]);
    await renderInbox(h.ctx);
    assert.ok(element(h.root,'BUTTON','View '+label));
    assert.doesNotMatch(h.root.textContent,/private-server-text|__proto__/);
    assert.deepEqual(h.calls,[['inbox.list',{serverId:a.id}]]);
  }
});
test("view requests only a local action ID; it cannot mark read, approve, claim delivery or open a target", async () => {
  const summary = { ...list({ ...entry, detail:'outline', presentationClaimed: true, writeState: "uncertain", secret: "private-body" },
    { ...entry, kind: "chat", detail:'plan', actionId: other, read: false, resolved: true, writeState:'success' },
    { ...entry, kind:'review',actionId:'3'.repeat(32),detail:'future-private-marker',writeState:'future-state' }), truncated: true };
  const h = fixture([summary, { ...verified, challengeId: "challenge-do-not-display", token: "credential-do-not-send", targetUrl: "https://wrong.invalid/" }]);
  await renderInbox(h.ctx);
  assert.match(h.root.textContent, /Not marked resolved/);
  assert.match(h.root.textContent, /Resolved history/);
  assert.match(h.root.textContent, /receipt is unconfirmed/);
  assert.match(h.root.textContent, /receipt is confirmed/);
  assert.match(h.root.textContent, /older entries are not listed/);
  assert.match(h.root.textContent, /Unread/);
  assert.match(h.root.textContent, /Outline|Plan|Other type/);
  assert.match(h.root.textContent, /version-checked decisions/);
  assert.doesNotMatch(h.root.textContent, /private-body|delivered|future-private-marker|1{32}/i);
  await element(h.root, "BUTTON", "View Outline awaiting review").fire("click");
  assert.deepEqual(h.opens, []);
  assert.match(h.root.textContent, /still needs an online check/);
  assert.doesNotMatch(h.root.textContent, /challenge-do-not-display|credential-do-not-send|wrong.invalid|Approve|Mark read|Denied/);
  await element(h.root, "BUTTON", "Open original site").fire("click");
  assert.deepEqual(h.opens, [[]]);
  assert.deepEqual(h.calls, [["inbox.list", { serverId: a.id }], ["inbox.view", { actionId: aid }]]);
  assert.deepEqual(h.confirmations, []);
});

test("disabled, unexpected, mismatched and stale actions all fail closed without retry", async () => {
  for (const response of [{ status: "disabled", refresh: true }, { ...verified, status: "open" }, { ...verified, actionId: undefined }, { ...verified, kind: undefined }, { ...verified, authEpoch: a.authEpoch + 1 }, { ...verified, serverId: b.id }, { ...verified, kind: "chat" }, { ...verified, actionId: other }]) {
    const h = fixture([list(entry), response]);
    await renderInbox(h.ctx);
await element(h.root, "BUTTON", "View Waiting alert").fire("click");
    assert.doesNotMatch(h.root.textContent, /Open original site|Waiting alert/);
    assert.deepEqual(h.opens, []);
    assert.equal(h.calls.length, 2);
  }
});

test("a late view or detached click cannot disclose an old identity or invoke the host", async () => {
  const late = pending();
  const h = fixture([list(entry), late.promise]);
  await renderInbox(h.ctx);
  const check = element(h.root, "BUTTON", "View Waiting alert");
  const wait = check.fire("click");
  await renderInbox({ ...h.ctx, native: false, server: b });
  late.resolve(verified);
  await wait;
  await check.fire("click");
  assert.doesNotMatch(h.root.textContent, /Open original site|Waiting alert/);
  assert.equal(h.calls.length, 2);
});

test("only the mapper is used for host errors; old rows do not survive a failed refresh", async () => {
  const err = Object.assign(new Error("raw-private-host-message"), { code: "offline" });
  const h = fixture([list(entry), err]);
  await renderInbox(h.ctx);
  await element(h.root, "BUTTON", "Refresh inbox").fire("click");
  assert.match(h.root.textContent, /Host unavailable/);
  assert.doesNotMatch(h.root.textContent, /raw-private-host-message|Waiting alert|Unread/);
  assert.equal(h.calls.length, 2);
});

require('../shortcuts.js');
async function numericSaveEditor(h,label,value) {
  const mode=await edit(h,label);mode.value='custom';await mode.fire('change');
  const input=all(h.root).find(n=>n.tagName==='INPUT'&&n.type==='number');assert.ok(input);
  input.value=String(value);await input.fire('input');return h.saveCommand();
}
function currentSaveFixture(responses, props = {}) {
  let command = null;
  const h = fixture(responses, {...props,registerSave:value => {command=value;}});
  return {...h,saveCommand:() => command};
}
test('current editor save hook uses the same scoped revision write once and retires immediately', async () => {
  const original=integer(6,1,50,{scope:'both',source:'global'}),changed={...original,value:2,override:2,source:'server'};
  const h=currentSaveFixture([model(a,6,{hotLimit:original}),model(a,7,{hotLimit:changed})]);
  await renderSettings(h.ctx);assert.equal(h.saveCommand(),null);
  const command=await numericSaveEditor(h,'Message session limit',2);assert.ok(command&&h.root.contains(command.owner));
  const saving=command.save();assert.equal(h.saveCommand(),null);assert.equal(command.save(),false);await saving;
  assert.deepEqual(h.calls,[['policy.get',sid(a)],['policy.set',{...sid(a),expectedRevision:6,patch:{hotLimit:2}}]]);
  assert.equal(h.saveCommand(),null);assert.equal(h.notifications.length,1);
});
test('save hook preserves numeric validation and never writes unchanged or invalid drafts', async () => {
  const original = integer(6,1,6), changed = {...original,value:2,override:2,source:'global'};
  const h = currentSaveFixture([model(null,0,{maxPanes:original}),model(null,1,{maxPanes:changed})], {server:null});
  await renderSettings(h.ctx); const select = await edit(h, 'Live pane limit');
  assert.equal(h.saveCommand().save(), false); assert.equal(h.calls.length, 1);
  select.value='custom'; await select.fire('change');
  const input = all(h.root).find(element => element.tagName==='INPUT' && element.type==='number');
  assert.ok(input); input.value='0'; await input.fire('input');
  assert.equal(h.saveCommand().save(), false); assert.equal(h.calls.length, 1);
  input.value='2'; await input.fire('input'); await h.saveCommand().save();
  assert.deepEqual(h.calls, [['policy.get',globalScope],['policy.set',{...globalScope,expectedRevision:0,patch:{maxPanes:2}}]]);
});
test('old save hooks cannot reach a replaced server scope or a cancelled editor', async () => {
  const row=integer(6,1,50,{scope:'both',source:'global'}),h=currentSaveFixture([model(a,1,{hotLimit:row}),model(b,3,{hotLimit:row})]);
  await renderSettings(h.ctx);const old=await numericSaveEditor(h,'Message session limit',2);await renderSettings({...h.ctx,server:b});
  assert.equal(old.save(),false);assert.equal(h.saveCommand(),null);
  const cancelled=await numericSaveEditor(h,'Message session limit',2);await element(h.root,'BUTTON','Cancel').fire('click');
  assert.equal(cancelled.save(),false);assert.equal(h.saveCommand(),null);assert.deepEqual(h.calls,[['policy.get',sid(a)],['policy.get',sid(b)]]);
});
test('revision conflict clears keyboard save and never retries the retired callback', async () => {
  const conflict=Object.assign(new Error('untrusted wording'),{code:'revisionConflict'}),original=integer(6,1,50,{scope:'both',source:'global'});
  const h=currentSaveFixture([model(a,2,{hotLimit:original}),conflict,model(a,3,{hotLimit:original})]);
  await renderSettings(h.ctx);const command=await numericSaveEditor(h,'Message session limit',2);await command.save();
  assert.equal(h.saveCommand(),null);assert.equal(command.save(),false);
  assert.deepEqual(h.calls.map(([op])=>op),['policy.get','policy.set','policy.get']);assert.match(h.root.textContent,/Settings changed elsewhere/);assert.equal(h.notifications.length,0);
});
test('shortcut recorder has no general save hook even with a writable shortcut row', async () => {
  const shortcut = row('Ctrl+S',{type:'shortcut'});
  const h = currentSaveFixture([model(a,1,{keySave:shortcut})]);
  await renderSettings(h.ctx);
  await element(h.root,'BUTTON','Edit Save settings').fire('click');
  assert.equal(h.saveCommand(),null); assert.ok(element(h.root,'BUTTON','Save'));
  assert.equal(h.calls.length,1);
});
test('preview settings never register a writable keyboard save or request a policy', async () => {
  const h = currentSaveFixture([], {native:false,server:null});
  await renderSettings(h.ctx); assert.equal(h.saveCommand(),null); assert.deepEqual(h.calls,[]);
});

test('late global acknowledgements must still match scope, revision and exact requested overrides',async()=>{
  for(const reply of [model(a,6,deviceRows()),model(null,5,deviceRows()),model(null,6,deviceRows())]) {
    const wait=pending();let current=true;const h=fixture([model(null,5,deviceRows()),wait.promise],{server:null,current:()=>current});await renderSettings(h.ctx);
    const write=option(h,'Theme','dark');await Promise.resolve();current=false;wait.resolve(reply);await write;
    assert.equal(h.appearance.length,0);assert.equal(h.notifications.length,0);assert.deepEqual(h.calls.map(([op])=>op),['policy.get','policy.set']);
  }
});
test('the independent global commit callback receives the verified native snapshot without old-view focus or notification',async()=>{
  const wait=pending(),received=[];let current=true;const h=fixture([model(null,5,deviceRows()),wait.promise],{server:null,current:()=>current,onConfirmedPolicy:v=>received.push(v),settingsView:{}});await renderSettings(h.ctx);
  const write=option(h,'Theme','dark');await Promise.resolve();current=false;const saved=model(null,6,{...deviceRows(),theme:choice('dark',themes,{override:'dark',source:'global'})});wait.resolve(saved);await write;
  assert.deepEqual(received,[saved]);assert.equal(h.appearance.length,0);assert.equal(h.notifications.length,0);assert.equal(h.ctx.settingsView.focusKey,undefined);
});
test('the actual desktop global application gate refuses stale and wrong-scope snapshots before applying preferences or bindings',()=>{
  const nativeModel=require('../model.js'),source=require('node:fs').readFileSync(require.resolve('../workbench.js'),'utf8');
  const start=source.indexOf('  function acceptGlobalPolicy(reply) {'),end=source.indexOf('\n  function section(',start);assert.ok(start>=0&&end>start);
  const accepted=[],bindings=[],draws=[];const accept=new Function('M','accepted','bindings','draws',`const native=true,document={hidden:false};let language='en',appliedPolicyRevision=-1;function applyPrefs(v){accepted.push(v);language=v.language;}function applyBindings(v){bindings.push(v);}function queueDraw(){draws.push(true);}${source.slice(start,end)}return acceptGlobalPolicy;`)(nativeModel,accepted,bindings,draws);
  for(const reply of [model(a,10,deviceRows()),{...model(null,10,deviceRows()),serverId:undefined},model(null,-1,deviceRows()),model(null,1.5,deviceRows())])accept(reply);
  assert.equal(accepted.length,0);const saved=model(null,12,{...deviceRows(),theme:choice('dark',themes,{override:'dark',source:'global'}),language:choice('zh-CN',['system','zh-CN','en'],{override:'zh-CN',source:'global'})});accept(saved);
  assert.equal(accepted.length,1);assert.equal(accepted[0].theme,'dark');assert.equal(accepted[0].language,'zh-CN');assert.deepEqual(bindings,[saved.settings]);assert.equal(draws.length,1);
  accept(model(null,11,deviceRows()));assert.equal(accepted.length,1);assert.equal(bindings.length,1);assert.equal(draws.length,1);
});

test('integer confirmation preserves unrelated row controls and recalculates their editable state for the next change',async()=>{
  const before=model(null,10,deviceRows()),after=model(null,11,{...deviceRows(),maxPanes:integer(4,1,6,{override:4,source:'global'})});
  const next=model(null,12,{...after.settings,shortcutMode:choice('disabled',['standard','disabled'],{override:'disabled',source:'global'})});
  const h=fixture([before,after,next],{server:null,settingsView:{group:'workspace'}});await renderSettings(h.ctx);
  const mode=await edit(h,'Live pane limit');mode.value='custom';await mode.fire('change');const input=all(h.root).find(n=>n.tagName==='INPUT'&&n.type==='number');assert.ok(input);input.value='4';await input.fire('input');
  const other=instant(h,'Keyboard shortcuts'),wrap=all(h.root).find(n=>n.getAttribute('data-setting-key')==='shortcutMode');assert.ok(other&&wrap);assert.equal(other.disabled,true);
  await save(h);assert.equal(instant(h,'Keyboard shortcuts'),other);assert.equal(all(h.root).find(n=>n.getAttribute('data-setting-key')==='shortcutMode'),wrap);assert.equal(other.disabled,false);
  other.value='disabled';await other.fire('change');assert.deepEqual(h.calls.at(-1),['policy.set',{scope:'global',expectedRevision:11,patch:{shortcutMode:'disabled'}}]);
});

test('a scoped reset conflict keeps exactly its named null drafts, reads once and never replays or includes hidden fields',async()=>{
  const before=model(a,21,{cacheMessages:row(false,{override:false,source:'server'}),retentionDays:integer(1,0,30,{scope:'both',override:1,source:'server'}),status:row(true,{override:true,source:'server',readOnly:true}),git:row(true,{override:true,source:'server'}),futureHidden:{opaque:true}});
  const conflict=Object.assign(new Error(),{code:'revisionConflict'}),h=fixture([before,conflict,{...before,revision:22}],{settingsView:{group:'storage',query:'cache',advancedOpen:false}});await renderSettings(h.ctx);
  await element(h.root,'BUTTON','Reset available server overrides').fire('click');assert.deepEqual(h.calls,[['policy.get',sid(a)],['policy.set',{...sid(a),expectedRevision:21,patch:{cacheMessages:null,retentionDays:null}}],['policy.get',sid(a)]]);
  assert.match(h.confirmations[0][1],/Cache message bodies/);assert.match(h.confirmations[0][1],/Message retention/);assert.doesNotMatch(h.confirmations[0][1],/Status and alerts|Git summaries/);
  assert.deepEqual(Object.keys(h.ctx.settingsView.drafts).sort(),['cacheMessages','retentionDays']);assert.deepEqual(Object.values(h.ctx.settingsView.drafts).map(p=>p.value),[null,null]);assert.equal(h.notifications.length,0);
});
test('device reset with only retired, readonly or inherited rows is disabled and cannot request any mutation',async()=>{
  const h=fixture([model(null,9,{theme:choice('system',themes),language:choice('en',['system','zh-CN','en'],{override:'en',source:'global',readOnly:true}),git:row(true,{override:true,source:'global'}),futureHidden:{raw:true}})],{server:null});await renderSettings(h.ctx);
  const reset=element(h.root,'BUTTON','Reset available device overrides');assert.equal(reset.disabled,true);await reset.fire('click');assert.deepEqual(h.calls,[['policy.get',globalScope]]);assert.equal(h.confirmations.length,0);
});

test('scope-wide search results locate a specific advanced row without editing or writing, and back preserves the query',async()=>{
  const rows={autoFollowActive:row(true),cacheMessages:row(true),messageBudgetMiB:integer(64,0,128,{scope:'both'})};
  const h=fixture([model(a,1,rows)],{settingsView:{group:'sync'}});await renderSettings(h.ctx);
  const search=all(h.root).find(n=>n.type==='search');search.value='messageBudgetMiB';await search.fire('input');
  const results=btns(h.root).filter(n=>n.getAttribute('data-setting-result'));assert.equal(results.length,1);assert.equal(results[0].getAttribute('data-setting-result'),'messageBudgetMiB');
  await results[0].fire('click');assert.equal(h.ctx.settingsView.group,'storage');assert.equal(h.ctx.settingsView.mobileDetail,true);assert.equal(h.ctx.settingsView.returnKey,'messageBudgetMiB');
  assert.ok(settingNode(h,'messageBudgetMiB'));assert.equal(element(h.root,'SUMMARY','Advanced settings').parentNode.open,true);assert.equal(all(h.root).some(n=>n.type==='number'),false);
  await element(h.root,'BUTTON','Back to categories').fire('click');assert.equal(h.ctx.settingsView.mobileDetail,false);assert.equal(h.ctx.settingsView.query,'messageBudgetMiB');assert.equal(search.value,'messageBudgetMiB');assert.deepEqual(h.calls,[['policy.get',sid(a)]]);
});
test('search Enter focuses the first readonly result without granting an editor or submitting a patch',async()=>{
  const h=fixture([model(a,1,{cacheMessages:row(true,{readOnly:true})})],{settingsView:{group:'storage'}});await renderSettings(h.ctx);
  const search=all(h.root).find(n=>n.type==='search');search.value='cacheMessages';await search.fire('input');let prevented=0;await search.fire('keydown',{key:'Enter',preventDefault:()=>prevented++});
  assert.equal(prevented,1);assert.equal(h.root.ownerDocument.activeElement,settingNode(h,'cacheMessages'));assert.equal(h.ctx.settingsView.returnKey,'cacheMessages');assert.equal(instant(h,'Cache message bodies').disabled,true);assert.deepEqual(h.calls,[['policy.get',sid(a)]]);
});
test('search excludes inherited rows in modified-only mode and reports empty matches without hidden keys or IPC',async()=>{
  const h=fixture([model(a,1,{cacheMessages:row(true),git:row(true,{override:true,source:'server'}),futureHidden:{secret:'not displayed'}})],{settingsView:{group:'storage',onlyOverrides:true}});await renderSettings(h.ctx);
  const search=all(h.root).find(n=>n.type==='search');search.value='cacheMessages';await search.fire('input');assert.equal(btns(h.root).some(n=>n.getAttribute('data-setting-result')),false);assert.match(h.root.textContent,/Only modified settings are shown/);
  search.value='futureHidden';await search.fire('input');assert.match(h.root.textContent,/No modified settings match/);assert.doesNotMatch(h.root.textContent,/not displayed/);assert.deepEqual(h.calls,[['policy.get',sid(a)]]);
});
test('a different identity or scope cannot reuse a previous search, group, focus or draft',async()=>{
  for(const next of [b,{...a,profile:'new-profile'},{...a,authEpoch:a.authEpoch+1},{...a,userId:'another'},{...a,selected:true}]) {
    const view={group:'storage',query:'cacheMessages',advancedOpen:true,onlyOverrides:true,returnKey:'cacheMessages',scrollTop:99};
    const rows={cacheMessages:row(true),autoFollowActive:row(true)},h=fixture([model(a,1,rows),model(next,1,rows)],{settingsView:view});await renderSettings(h.ctx);view.drafts={cacheMessages:{value:false,patch:{cacheMessages:false}}};
    await renderSettings({...h.ctx,server:next});assert.equal(view.query,undefined);assert.equal(view.returnKey,undefined);assert.equal(view.scrollTop,undefined);assert.equal(view.onlyOverrides,undefined);assert.deepEqual(view.drafts??{},{});assert.doesNotMatch(h.root.textContent,/Unsaved:/);
  }
});
test('the actual workbench presentation binding retains only the same scope identity and clears hidden-page state',()=>{
  const source=require('node:fs').readFileSync(require.resolve('../workbench.js'),'utf8'),start=source.indexOf('  function settingsScope(server) {'),end=source.indexOf('\n  function context(',start);assert.ok(start>=0&&end>start);
  const state={settingsView:{}},document={hidden:false,activeElement:{id:'settings-search'},addEventListener:()=>{}},workspace={scrollTop:42},focused=[];
  const root={contains:()=>true,querySelector:selector=>({disabled:false,focus:options=>focused.push([selector,options])})},window={matchMedia:()=>({matches:true}),addEventListener:()=>{}};
  const helpers=new Function('state','document','$','window',`${source.slice(start,end)}return {settingsScope,settingsViewFor,rememberSettingsPresentation,restoreSettingsPresentation};`)(state,document,()=>workspace,window);
  const view=helpers.settingsViewFor(a);view.query='cacheMessages';view.mobileDetail=false;assert.equal(helpers.settingsViewFor({...a,name:'renamed'}),view);
  helpers.rememberSettingsPresentation(root,view);assert.equal(view.scrollTop,42);assert.equal(view.focusId,'settings-search');workspace.scrollTop=0;helpers.restoreSettingsPresentation(root,view);assert.equal(workspace.scrollTop,42);assert.equal(focused[0][0],'#settings-search');assert.equal(focused[0][1].preventScroll,true);
  assert.notEqual(helpers.settingsViewFor({...a,authEpoch:5}),view);assert.equal(state.settingsView.query,undefined);assert.notEqual(helpers.settingsViewFor(null),view);
  state.settingsView.query='old';document.hidden=true;helpers.rememberSettingsPresentation(root,state.settingsView);assert.deepEqual(state.settingsView,{});assert.equal(state.settingsOwner,null);
});

test('typing during the initial pending policy read is retained and used by results when the snapshot arrives',async()=>{
  const wait=pending(),h=fixture([wait.promise],{settingsView:{group:'sync'}});const load=renderSettings(h.ctx);
  const search=all(h.root).find(n=>n.type==='search');assert.ok(search);search.value='messageBudgetMiB';await search.fire('input');assert.equal(h.ctx.settingsView.query,'messageBudgetMiB');
  wait.resolve(model(a,1,{autoFollowActive:row(true),messageBudgetMiB:integer(64,0,128,{scope:'both'})}));await load;
  const results=btns(h.root).filter(n=>n.getAttribute('data-setting-result'));assert.deepEqual(results.map(n=>n.getAttribute('data-setting-result')),['messageBudgetMiB']);assert.equal(search.value,'messageBudgetMiB');assert.deepEqual(h.calls,[['policy.get',sid(a)]]);
});
test('the actual workbench clears cached settings outside the settings page and restores readonly rows rather than disabled controls',()=>{
  const source=require('node:fs').readFileSync(require.resolve('../workbench.js'),'utf8'),start=source.indexOf('  function settingsScope(server) {'),end=source.indexOf('\n  function context(',start);
  const state={screen:'home',settingsView:{query:'old',drafts:{cacheMessages:{value:false}}},settingsOwner:'old'},events={},document={hidden:false,activeElement:{},addEventListener:(name,fn)=>events['doc:'+name]=fn},window={addEventListener:(name,fn)=>events['win:'+name]=fn,matchMedia:()=>({matches:false})};
  const main={scrollTop:0},focused=[],readonly={disabled:true,focus:()=>assert.fail('disabled control cannot receive restored focus')},row={disabled:false,querySelector:()=>readonly,focus:options=>focused.push(options)},root={querySelector:()=>row};
  const h=new Function('state','document','window','$',`${source.slice(start,end)}return {restoreSettingsPresentation};`)(state,document,window,()=>main);
  document.hidden=true;events['doc:visibilitychange']();assert.deepEqual(state.settingsView,{});assert.equal(state.settingsOwner,null);
  document.hidden=false;state.settingsView={query:'again'};state.settingsOwner='same';events['win:pagehide']();assert.deepEqual(state.settingsView,{});assert.equal(state.settingsOwner,null);
  h.restoreSettingsPresentation(root,{returnKey:'cacheMessages',scrollTop:12,mobileDetail:true});assert.equal(main.scrollTop,12);assert.deepEqual(focused,[{preventScroll:true}]);
});

test('settings motion is triggered by explicit navigation and advanced expansion, never initial read or search refresh',async()=>{
  const h=fixture([model(a,1,{autoFollowActive:row(true),cacheMessages:row(true),messageBudgetMiB:integer(64,0,128,{scope:'both'})})],{settingsView:{group:'sync'}});await renderSettings(h.ctx);
  const detail=all(h.root).find(n=>n.className==='settings-detail');assert.equal(detail.getAttribute('data-setting-motion'),undefined);
  await categoryButton(h,'storage').fire('click');assert.equal(detail.getAttribute('data-setting-motion'),'navigation');await detail.fire('animationend');assert.equal(detail.getAttribute('data-setting-motion'),'');
  const summary=element(h.root,'SUMMARY','Advanced settings'),more=summary.parentNode;more.open=true;await more.fire('toggle');assert.equal(more.getAttribute('data-setting-motion'),undefined);
  more.open=false;await more.fire('toggle');await summary.fire('click');more.open=true;await more.fire('toggle');assert.equal(more.getAttribute('data-setting-motion'),'expand');await more.fire('animationcancel');assert.equal(more.getAttribute('data-setting-motion'),'');
  const search=all(h.root).find(n=>n.type==='search');search.value='cacheMessages';await search.fire('input');assert.equal(detail.getAttribute('data-setting-motion'),'');assert.deepEqual(h.calls,[['policy.get',sid(a)]]);
});
test('confirmed status animates only once, while failures and rereads do not animate confirmation',async()=>{
  const before=model(a,1,{cacheMessages:row(true)}),after=model(a,2,{cacheMessages:row(false,{override:false,source:'server'})});
  const h=fixture([before,after],{settingsView:{group:'storage'}});await renderSettings(h.ctx);await option(h,'Cache message bodies','false');
  const note=all(h.root).find(n=>n.getAttribute('data-setting-feedback')==='true');assert.equal(note.getAttribute('data-setting-motion'),'confirmed');await note.fire('animationend');
  await categoryButton(h,'storage').fire('click');const redrawn=all(h.root).find(n=>n.getAttribute('data-setting-feedback')==='true');assert.equal(redrawn.getAttribute('data-setting-motion'),undefined);
  const failed=fixture([before,new Error(),before],{settingsView:{group:'storage'}});await renderSettings(failed.ctx);await option(failed,'Cache message bodies','false');assert.ok(!all(failed.root).some(n=>n.getAttribute('data-setting-motion')==='confirmed'));
});
test('device preference, system reduced motion and hidden documents complete settings feedback without animation markers',async()=>{
  for(const kind of ['device','system','hidden','policy']) {
    const rows={autoFollowActive:row(true),cacheMessages:row(true),...(kind==='policy'?{reduceMotion:deviceRow(true)}:{})};
    const h=fixture([model(null,1,rows)],{server:null,settingsView:{group:'sync'}}),doc=h.root.ownerDocument;
    doc.documentElement=new Element(doc,'html');if(kind==='device')doc.documentElement.setAttribute('data-reduce','true');if(kind==='system')doc.defaultView={matchMedia:()=>({matches:true})};if(kind==='hidden')doc.hidden=true;
    await renderSettings(h.ctx);await categoryButton(h,'storage').fire('click');assert.ok(!all(h.root).some(n=>n.getAttribute('data-setting-motion')));assert.equal(h.ctx.settingsView.group,'storage');
  }
  const css=require('node:fs').readFileSync(require.resolve('../settings.css'),'utf8');assert.match(css,/prefers-reduced-motion:no-preference/);assert.match(css,/:root\[data-reduce=true\] \[data-setting-motion\] \{animation:none!important\}/);assert.match(css,/navigation\] \{animation:nf-settings-enter \.15s/);
});

test('rapid repeated settings navigation does not cancel and restart its current animation or leak paired listeners',async()=>{
  const h=fixture([model(a,1,{autoFollowActive:row(true),cacheMessages:row(true)})],{settingsView:{group:'sync'}});await renderSettings(h.ctx);const detail=all(h.root).find(n=>n.className==='settings-detail');
  await categoryButton(h,'storage').fire('click');const firstEnd=detail.listeners.get('animationend')[0];assert.equal(detail.getAttribute('data-setting-motion'),'navigation');
  await categoryButton(h,'sync').fire('click');assert.equal(detail.listeners.get('animationend')[0],firstEnd);assert.equal(detail.listeners.get('animationend').length,1);assert.equal(detail.listeners.get('animationcancel').length,1);
  await detail.fire('animationcancel',{target:all(h.root).find(n=>n.tagName==='H2')});assert.equal(detail.getAttribute('data-setting-motion'),'navigation');
  await detail.fire('animationend');assert.equal(detail.getAttribute('data-setting-motion'),'');assert.equal(detail.listeners.get('animationend').length,0);assert.equal(detail.listeners.get('animationcancel').length,0);
  await categoryButton(h,'storage').fire('click');firstEnd({target:detail});assert.equal(detail.getAttribute('data-setting-motion'),'navigation');await detail.fire('animationcancel');assert.equal(detail.getAttribute('data-setting-motion'),'');
});

test('changing the device or system motion preference clears current markers immediately and disposes preference observers',async()=>{
  const disposers=[],media={matches:false,addEventListener:(_name,fn)=>{media.changed=fn;},removeEventListener:()=>{media.removed=true;}},observer={};
  class Observer {constructor(fn){observer.changed=fn;}observe(){observer.observed=true;}disconnect(){observer.disconnected=true;}}
  const h=fixture([model(a,1,{autoFollowActive:row(true),cacheMessages:row(true)})],{settingsView:{group:'sync'},onDispose:fn=>disposers.push(fn)}),doc=h.root.ownerDocument;
  doc.documentElement=new Element(doc,'html');doc.defaultView={matchMedia:()=>media,MutationObserver:Observer};await renderSettings(h.ctx);const detail=all(h.root).find(n=>n.className==='settings-detail');
  await categoryButton(h,'storage').fire('click');assert.equal(detail.getAttribute('data-setting-motion'),'navigation');doc.documentElement.setAttribute('data-reduce','true');observer.changed();assert.equal(detail.getAttribute('data-setting-motion'),'');
  doc.documentElement.setAttribute('data-reduce','false');observer.changed();assert.equal(detail.getAttribute('data-setting-motion'),'');await categoryButton(h,'sync').fire('click');assert.equal(detail.getAttribute('data-setting-motion'),'navigation');
  media.matches=true;media.changed();assert.equal(detail.getAttribute('data-setting-motion'),'');for(const dispose of disposers)dispose();assert.equal(media.removed,true);assert.equal(observer.disconnected,true);
});

test('instant preferences never register keyboard save before or after their immediate scoped confirmation',async()=>{
  const h=currentSaveFixture([model(a,1,{background:row(false)}),model(a,2,{background:row(true,{override:true,source:'server'})})]);
  await renderSettings(h.ctx);assert.equal(h.saveCommand(),null);await option(h,'Allow background sync','true');assert.equal(h.saveCommand(),null);
  assert.deepEqual(h.calls,[['policy.get',sid(a)],['policy.set',{...sid(a),expectedRevision:1,patch:{background:true}}]]);
});

test('master and supported event volumes are always inline sliders with native bounds and visible percentages',async()=>{
  const rows={soundMasterVolume:integer(80,0,100),soundMasterMuted:deviceRow(false),soundVolumeWaiting:integer(100,0,100,{scope:'both'}),sound:row(true)};
  const h=fixture([model(null,1,rows)],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);
  const master=instant(h,'Master volume'),waiting=instant(h,'Waiting volume');assert.ok(master&&waiting);assert.equal(master.type,'range');assert.equal(waiting.type,'range');
  assert.equal(master.min,'0');assert.equal(master.max,'100');assert.equal(master.step,'1');assert.equal(master.value,'80');assert.equal(master.getAttribute('aria-valuetext'),'80%');
  assert.equal(isAdvanced(settingNode(h,'soundMasterVolume')),false);assert.equal(isAdvanced(settingNode(h,'soundVolumeWaiting')),true);
  assert.match(settingNode(h,'soundMasterVolume').textContent,/Effective value: 80%/);assert.match(settingNode(h,'soundVolumeWaiting').textContent,/100%/);
  assert.ok(!btns(h.root).some(n=>['Edit Master volume','Edit Waiting volume','Save'].includes(n.getAttribute('aria-label'))));
  master.value='65';await master.fire('input');assert.equal(master.getAttribute('aria-valuetext'),'65%');assert.match(settingNode(h,'soundMasterVolume').textContent,/Effective value: 80%/);assert.equal(all(settingNode(h,'soundMasterVolume')).find(n=>n.tagName==='OUTPUT').textContent,'65%');
  assert.deepEqual(h.calls,[['policy.get',globalScope]]);
});
test('inline volume keeps explicit zero, inherited source and readonly controls distinct',async()=>{
  const local=integer(0,0,100,{scope:'both',parentValue:70,override:0,source:'server'}),readonly=integer(20,0,100,{scope:'both',parentValue:70,override:20,source:'server',readOnly:true});
  const h=fixture([model(a,1,{soundVolumeWaiting:local,soundVolumeChat:readonly})],{settingsView:{group:'notifications'}});await renderSettings(h.ctx);
  const zero=instant(h,'Waiting volume'),locked=instant(h,'Chat volume');assert.equal(zero.value,'0');assert.equal(zero.disabled,false);assert.match(settingNode(h,'soundVolumeWaiting').textContent,/Effective value: 0%/);assert.match(settingNode(h,'soundVolumeWaiting').textContent,/Device default: 70%/);
  assert.ok(btns(settingNode(h,'soundVolumeWaiting')).some(n=>n.getAttribute('aria-label')==='Restore inheritance: Waiting volume'));
  assert.equal(locked.disabled,true);locked.value='50';await locked.fire('input');await locked.fire('change');assert.deepEqual(h.calls,[['policy.get',sid(a)]]);
});
test('inline master volume restores only its default through the existing scoped null confirmation path',async()=>{
  const before={soundMasterVolume:integer(30,0,100,{parentValue:80,override:30,source:'global'}),soundMasterMuted:deviceRow(true)},after={...before,soundMasterVolume:integer(80,0,100,{parentValue:80})};
  const h=fixture([model(null,4,before),model(null,5,after)],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);
  await element(h.root,'BUTTON','Restore built-in default: Master volume').fire('click');assert.deepEqual(h.calls[1],['policy.set',{scope:'global',expectedRevision:4,patch:{soundMasterVolume:null}}]);
  assert.equal(instant(h,'Master volume').value,'80');assert.match(settingNode(h,'soundMasterVolume').textContent,/Effective value: 80%/);assert.deepEqual(h.calls.map(([op])=>op),['policy.get','policy.set']);
  assert.equal(instant(h,'Mute all alerts').checked,true);
});

test('volume pointer input is preview only and pointer release submits one scoped patch, preserving mute',async()=>{
  const before={soundMasterVolume:integer(80,0,100),soundMasterMuted:deviceRow(true),sound:row(false)},after={...before,soundMasterVolume:integer(55,0,100,{override:55,source:'global'})};
  const h=fixture([model(null,1,before),model(null,2,after)],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);const slider=instant(h,'Master volume');await slider.fire('pointerdown');
  for(const value of ['70','60','55']){slider.value=value;await slider.fire('input');}assert.deepEqual(h.calls,[['policy.get',globalScope]]);assert.match(settingNode(h,'soundMasterVolume').textContent,/Effective value: 80%/);
  await slider.fire('pointerup');await slider.fire('change');await slider.fire('pointerup');assert.deepEqual(h.calls,[['policy.get',globalScope],['policy.set',{scope:'global',expectedRevision:1,patch:{soundMasterVolume:55}}]]);
  assert.equal(instant(h,'Master volume').value,'55');assert.equal(instant(h,'Mute all alerts').checked,true);assert.equal(instant(h,'Notification sound').checked,false);
});
test('continuous keyboard volume changes wait for adjustment key release and do not save on unrelated keyup',async()=>{
  const before={soundVolumeWaiting:integer(50,0,100,{scope:'both',override:50,source:'server',parentValue:70})},after={soundVolumeWaiting:integer(53,0,100,{scope:'both',override:53,source:'server',parentValue:70})};
  const h=fixture([model(a,4,before),model(a,5,after)],{settingsView:{group:'notifications'}});await renderSettings(h.ctx);const slider=instant(h,'Waiting volume');await slider.fire('keydown',{key:'ArrowRight'});
  for(const value of ['51','52','53']){slider.value=value;await slider.fire('input');await slider.fire('change');await slider.fire('keydown',{key:'ArrowRight',repeat:true});}
  await slider.fire('keyup',{key:'Shift'});assert.deepEqual(h.calls,[['policy.get',sid(a)]]);await slider.fire('keyup',{key:'ArrowRight'});await slider.fire('keyup',{key:'ArrowRight'});await slider.fire('change');
  assert.deepEqual(h.calls[1],['policy.set',{...sid(a),expectedRevision:4,patch:{soundVolumeWaiting:53}}]);assert.equal(h.calls.length,2);
});
test('native volume change is a release fallback when pointerup is outside the slider',async()=>{
  const before={soundMasterVolume:integer(80,0,100)},after={soundMasterVolume:integer(40,0,100,{override:40,source:'global'})};
  const h=fixture([model(null,1,before),model(null,2,after)],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);const slider=instant(h,'Master volume');await slider.fire('pointerdown');slider.value='40';await slider.fire('input');await slider.fire('change');await slider.fire('pointerup');
  assert.deepEqual(h.calls,[['policy.get',globalScope],['policy.set',{scope:'global',expectedRevision:1,patch:{soundMasterVolume:40}}]]);
});
test('canceling a volume pointer gesture restores its original preview without writing',async()=>{
  const h=fixture([model(null,1,{soundMasterVolume:integer(80,0,100)})],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);const slider=instant(h,'Master volume');await slider.fire('pointerdown');slider.value='30';await slider.fire('input');await slider.fire('pointercancel');await slider.fire('pointerup');
  assert.equal(slider.value,'80');assert.equal(slider.getAttribute('aria-valuetext'),'80%');assert.deepEqual(h.calls,[['policy.get',globalScope]]);
});
test('keyboard volume adjustment can finish on blur, while unchanged and invalid values do not write',async()=>{
  const h=fixture([model(null,1,{soundMasterVolume:integer(80,0,100)}),model(null,2,{soundMasterVolume:integer(0,0,100,{override:0,source:'global'})})],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);const slider=instant(h,'Master volume');
  await slider.fire('change');for(const value of ['','-1','1000','50.5','1e2']){slider.value=value;await slider.fire('input');await slider.fire('change');}assert.equal(h.calls.length,1);
  slider.value='80';await slider.fire('keydown',{key:'Home'});slider.value='0';await slider.fire('input');await slider.fire('change');assert.equal(h.calls.length,1);await slider.fire('blur');
  assert.deepEqual(h.calls[1],['policy.set',{scope:'global',expectedRevision:1,patch:{soundMasterVolume:0}}]);assert.equal(instant(h,'Master volume').value,'0');
});
test('volume revision conflicts read back once and keep an editable draft for a deliberate corrected change',async()=>{
  const initial={soundMasterVolume:integer(80,0,100)},peer={soundMasterVolume:integer(60,0,100,{override:60,source:'global',parentValue:80})},saved={soundMasterVolume:integer(40,0,100,{override:40,source:'global',parentValue:80})},error=Object.assign(new Error(),{code:'revisionConflict'});
  const h=fixture([model(null,4,initial),error,model(null,5,peer),model(null,6,saved)],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);let slider=instant(h,'Master volume');slider.value='50';await slider.fire('input');await slider.fire('change');
  assert.deepEqual(h.calls.map(([op])=>op),['policy.get','policy.set','policy.get']);assert.match(settingNode(h,'soundMasterVolume').textContent,/Effective value: 60%/);assert.match(settingNode(h,'soundMasterVolume').textContent,/Unsaved: 50%/);assert.equal(h.ctx.settingsView.drafts.soundMasterVolume.value,50);
  slider=instant(h,'Master volume');assert.equal(slider.value,'50');assert.equal(slider.disabled,false);slider.value='40';await slider.fire('input');await slider.fire('change');assert.deepEqual(h.calls.at(-1),['policy.set',{scope:'global',expectedRevision:5,patch:{soundMasterVolume:40}}]);assert.equal(h.calls.length,4);assert.deepEqual(h.ctx.settingsView.drafts,{});
});
test('single-server inline volume inheritance restores null without changing another event',async()=>{
  const before={soundVolumeWaiting:integer(25,0,100,{scope:'both',override:25,source:'server',parentValue:70}),soundVolumeChat:integer(40,0,100,{scope:'both',override:40,source:'server'})},after={...before,soundVolumeWaiting:integer(70,0,100,{scope:'both',source:'global',parentValue:70})};
  const h=fixture([model(a,3,before),model(a,4,after)],{settingsView:{group:'notifications'}});await renderSettings(h.ctx);await element(h.root,'BUTTON','Restore inheritance: Waiting volume').fire('click');assert.deepEqual(h.calls[1],['policy.set',{...sid(a),expectedRevision:3,patch:{soundVolumeWaiting:null}}]);assert.equal(instant(h,'Waiting volume').value,'70');assert.equal(instant(h,'Chat volume').value,'40');
});
test('readonly or replaced-scope volume gestures cannot write or reapply stale input',async()=>{
  const before={soundVolumeWaiting:integer(50,0,100,{scope:'both',readOnly:true})},h=fixture([model(a,1,before),model(b,1,{soundVolumeWaiting:integer(50,0,100,{scope:'both'})})],{settingsView:{group:'notifications'}});await renderSettings(h.ctx);const old=instant(h,'Waiting volume');
  await old.fire('keydown',{key:'ArrowRight'});old.value='60';await old.fire('input');await old.fire('change');await old.fire('keyup',{key:'ArrowRight'});assert.equal(h.calls.length,1);
  await renderSettings({...h.ctx,server:b});await old.fire('pointerup');await old.fire('change');assert.deepEqual(h.calls.map(([op])=>op),['policy.get','policy.get']);assert.equal(instant(h,'Waiting volume').value,'50');
});

test('a volume failure draft is not replayed by no-op pointer or keyboard gestures, cancellation or fallback change',async()=>{
  const initial={soundMasterVolume:integer(80,0,100)},peer={soundMasterVolume:integer(60,0,100,{parentValue:80,override:60,source:'global'})},error=Object.assign(new Error(),{code:'revisionConflict'});
  const h=fixture([model(null,4,initial),error,model(null,5,peer)],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);let slider=instant(h,'Master volume');slider.value='50';await slider.fire('input');await slider.fire('change');
  slider=instant(h,'Master volume');assert.equal(slider.value,'50');const operations=h.calls.length;
  await slider.fire('pointerdown');await slider.fire('pointerup');await slider.fire('change');
  await slider.fire('keydown',{key:'ArrowRight'});await slider.fire('keyup',{key:'ArrowRight'});
  await slider.fire('pointerdown');slider.value='30';await slider.fire('input');await slider.fire('pointercancel');await slider.fire('change');await slider.fire('blur');await slider.fire('pointerup');
  await slider.fire('pointerdown');slider.value='45';await slider.fire('input');slider.value='50';await slider.fire('input');await slider.fire('pointerup');await slider.fire('change');
  assert.equal(h.calls.length,operations);assert.equal(slider.value,'50');assert.equal(h.ctx.settingsView.drafts.soundMasterVolume.value,50);assert.match(settingNode(h,'soundMasterVolume').textContent,/Effective value: 60%/);
});

test('retired quiet settings have no row, editor, search result or reset entry while old overrides remain intact',async()=>{
  const quiet={quietEnabled:deviceRow(true,{override:true,source:'global'}),quietStart:integer(1320,0,1439,{override:1320,source:'global'}),quietEnd:integer(420,0,1439,{override:420,source:'global'})},before={...quiet,cacheMessages:row(false,{override:false,source:'global'})},after={...quiet,cacheMessages:row(true)};
  const h=fixture([model(null,1,before),model(null,2,after)],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);
  for(const key of Object.keys(quiet))assert.equal(settingNode(h,key),undefined);assert.ok(!all(h.root).some(n=>n.type==='time'));
  const search=all(h.root).find(n=>n.type==='search');for(const query of ['quietEnabled','quietStart','quietEnd','quiet hours','免打扰','勿扰']){search.value=query;await search.fire('input');assert.ok(!btns(h.root).some(n=>n.getAttribute('data-setting-result')));assert.ok(!btns(h.root).some(n=>n.getAttribute('data-setting-category')==='notifications'));}
  search.value='';await search.fire('input');await categoryButton(h,'storage').fire('click');await element(h.root,'BUTTON','Reset available device overrides').fire('click');
  assert.deepEqual(h.calls[1],['policy.set',{scope:'global',expectedRevision:1,patch:{cacheMessages:null}}]);assert.doesNotMatch(h.confirmations[0][1],/Quiet|quiet/);for(const [key,value]of Object.entries(quiet))assert.deepEqual(after[key],value);
});
test('malformed retired quiet rows cannot prevent reading or resetting other available settings',async()=>{
  const rows={quietEnabled:{legacy:'keep'},quietStart:'legacy',quietEnd:42,cacheMessages:row(false,{override:false,source:'global'})},h=fixture([model(null,1,rows),model(null,2,{...rows,cacheMessages:row(true)})],{server:null,settingsView:{group:'storage'}});await renderSettings(h.ctx);
  assert.equal(element(h.root,'BUTTON','Reset available device overrides').disabled,false);await element(h.root,'BUTTON','Reset available device overrides').fire('click');assert.deepEqual(h.calls[1],['policy.set',{scope:'global',expectedRevision:1,patch:{cacheMessages:null}}]);
});

test('volume respects a narrower native integer range rather than inventing its own bounds',async()=>{
  const before={soundMasterVolume:integer(40,10,50)},after={soundMasterVolume:integer(45,10,50,{parentValue:40,override:45,source:'global'})};
  const h=fixture([model(null,1,before),model(null,2,after)],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);const slider=instant(h,'Master volume');assert.equal(slider.min,'10');assert.equal(slider.max,'50');
  for(const value of ['0','9','51','50.5','NaN']){slider.value=value;await slider.fire('input');await slider.fire('change');assert.equal(slider.getAttribute('aria-invalid'),'true');}assert.equal(h.calls.length,1);
  slider.value='45';await slider.fire('input');await slider.fire('change');assert.deepEqual(h.calls[1],['policy.set',{scope:'global',expectedRevision:1,patch:{soundMasterVolume:45}}]);
});
test('a writable volume acknowledgement after changing server scope cannot replace the new value, draft or focus',async()=>{
  const wait=pending(),initial={soundVolumeWaiting:integer(50,0,100,{scope:'both',source:'global'})},saved={soundVolumeWaiting:integer(60,0,100,{scope:'both',override:60,source:'server',parentValue:50})},other={soundVolumeWaiting:integer(70,0,100,{scope:'both',source:'global'})},view={group:'notifications'};
  const h=fixture([model(a,4,initial),wait.promise,model(b,6,other)],{settingsView:view});await renderSettings(h.ctx);const old=instant(h,'Waiting volume');await old.fire('pointerdown');old.value='60';await old.fire('input');const saving=old.fire('pointerup');await Promise.resolve();
  await renderSettings({...h.ctx,server:b});view.returnKey='waiting-other';const text=h.root.textContent,focus=h.root.ownerDocument.activeElement;wait.resolve(model(a,5,saved));await saving;await old.fire('change');
  assert.equal(h.root.textContent,text);assert.equal(instant(h,'Waiting volume').value,'70');assert.equal(view.returnKey,'waiting-other');assert.equal(h.root.ownerDocument.activeElement,focus);assert.equal(h.notifications.length,0);assert.deepEqual(view.drafts??{},{});
  assert.deepEqual(h.calls,[['policy.get',sid(a)],['policy.set',{...sid(a),expectedRevision:4,patch:{soundVolumeWaiting:60}}],['policy.get',sid(b)]]);
});
test('pending volume confirmation keeps the previous effective value and cannot duplicate an IPC write',async()=>{
  const wait=pending(),before={soundMasterVolume:integer(80,0,100)},after={soundMasterVolume:integer(40,0,100,{override:40,source:'global'})},h=fixture([model(null,1,before),wait.promise],{server:null,settingsView:{group:'notifications'}});await renderSettings(h.ctx);const slider=instant(h,'Master volume');slider.value='40';await slider.fire('input');const saving=slider.fire('change');await Promise.resolve();
  assert.equal(slider.disabled,true);assert.match(settingNode(h,'soundMasterVolume').textContent,/Effective value: 80%/);await slider.fire('change');await slider.fire('pointerup');await slider.fire('keydown',{key:'ArrowRight'});await slider.fire('keyup',{key:'ArrowRight'});assert.equal(h.calls.length,2);
  wait.resolve(model(null,2,after));await saving;assert.equal(instant(h,'Master volume').value,'40');assert.equal(h.calls.length,2);
});

test('Standalone keeps account-bound plan consent in its one settings surface without a global approval default',async()=>{
  const server={...a,loginMode:'native',loginState:'verified',verifiedAt:1700000000000,selected:true,cleanup:null};
  const scoped={quickOutline:row(false),quickPlan:row(false)};
  const saved={...scoped,quickPlan:row(true,{parentValue:false,override:true,source:'server'})};
  const h=fixture([model(null,1,{systemNotifications:deviceRow(true)}),model(server,1,scoped),model(server,2,saved)],
    {server:null,standalone:true,approvalServer:server,currentApprovalServer:()=>server,settingsView:{group:'notifications'}});
  await renderSettings(h.ctx);await new Promise(setImmediate);
  assert.match(h.root.textContent,/Notification approvals for this account/);
  await element(h.root,'BUTTON','Allow plan notification approval · Off').fire('click');
  assert.deepEqual(h.calls,[['policy.get',{scope:'global'}],['policy.get',sid(server)],['policy.set',{...sid(server),expectedRevision:1,patch:{quickPlan:true}}]]);
  assert.match(h.confirmations[0][1],/Approve submits directly/);
  assert.match(h.root.textContent,/Account approval consent saved/);
});

test('Standalone approval enablement cannot cross an account change during consent',async()=>{
  const server={...a,loginMode:'native',loginState:'verified',verifiedAt:1700000000000,selected:true,cleanup:null};let current=server;
  const h=fixture([model(null,1,{systemNotifications:deviceRow(true)}),model(server,1,{quickOutline:row(false)})],
    {server:null,standalone:true,approvalServer:server,currentApprovalServer:()=>current,settingsView:{group:'notifications'}});
  h.ctx.confirm=async()=>{current={...server,authEpoch:5,userId:'other'};return true;};
  await renderSettings(h.ctx);await new Promise(setImmediate);
  await element(h.root,'BUTTON','Allow outline notification approval · Off').fire('click');
  assert.equal(h.calls.filter(([op])=>op==='policy.set').length,0);
});
