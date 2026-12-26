"use strict";
const test = require("node:test"), assert = require("node:assert/strict");
const model = require("../model.js");
require("../panes.js");
const { renderMap, renderLayout } = globalThis.NFPanes;

class Element {
  constructor(d, tag) { Object.assign(this, { ownerDocument:d, tag, children:[], listeners:{}, attrs:{}, text:"", parentNode:null }); }
  set textContent(v) { this.text = String(v); this.children.splice(0).forEach(c => { c.parentNode = null; }); }
  get textContent() { return this.text + this.children.map(c => c.textContent).join(""); }
  set innerHTML(_) { assert.fail("Do not parse page markup"); }
  set style(_) { assert.fail("No inline styles"); }
  append(...cs) { for (const c of cs) { c.remove(); c.parentNode = this; this.children.push(c); } }
  remove() { if (this.parentNode) this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1); this.parentNode = null; }
  contains(o) { return o === this || this.children.some(c => c.contains(o)); }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  removeAttribute(k) { delete this.attrs[k]; }
  addEventListener(k, f) { (this.listeners[k] ||= []).push(f); }
  async fire(k, more = {}) {
    const e = { target:this, preventDefault() { this.defaultPrevented = true; }, ...more };
    if (k !== "click" || !this.disabled) for (const f of this.listeners[k] || []) await f(e);
    return e;
  }
}
const group = (r, test) => [r, ...r.children.flatMap(c => group(c, () => true))].filter(test);
const a = { id:"a".repeat(32), name:"Office", userId:"owner", selected:true, authEpoch:1, cleanup:null, loginMode:'native', loginState:'verified', verifiedAt:1700000000000, url:"https://nf.invalid/work/" };
const b = { ...a, id:"b".repeat(32), name:"Personal", userId:"reader", url:"https://nf.invalid/home/" };
const left = { paneId:"1".repeat(32), serverId:a.id, authEpoch:a.authEpoch, slot:"left", detached:false, ready:true, failed:false };
const right = { ...left, paneId:"2".repeat(32), serverId:b.id, slot:"right" };
const empty = { version:1, windows:[], focusedPane:null };
const snapshot = (layout = empty, revision = 3) => ({ revision, withheld:false, layout });
const stored = () => snapshot(model.layoutFromPanes([left], [a], 50));
const wait = () => { let resolve; const promise = new Promise(r => { resolve = r; }); return { promise, resolve }; };
function fixture(props = {}) {
  const doc = { createElement(tag) { return new Element(this, tag); } }, root = doc.createElement("main");
  const h = { root, calls:[], messages:[], confirms:0, prompts:[], presets:new Map(), refreshes:0, focus:[], ratios:[], alive:true, snapshot:snapshot(), response:null };
  const ctx = { root, native:true, model, servers:[a,b], panes:[left,right], maxPanes:6, ratio:50, restoreEnabled:true, focusedPane:null,
    current:() => h.alive, error:e => e.code || "hostUnavailable", t:(_,en) => en, notify:(...n) => h.messages.push(n),
    goLayout:() => {}, setRatio:r => h.ratios.push(r), focusPaneId:id => h.focus.push(id), refresh:async () => { h.refreshes++; },
    confirm:async (...question) => { h.confirms++; h.prompts.push(question); return true; }, call:async (op, args = {}) => {
      h.calls.push([op,args]); if (h.response) return h.response(op,args);
      if (op === "layout.get") return h.snapshot;
      if (op === "restoreLayout") return { revision:args.revision, restored:model.countSaved(h.snapshot.layout) };
      if (op === "layout.save" || op === "layout.reset") return h.snapshot = snapshot(args.layout || empty, args.revision + 1);
      if (op === "layout.savePreset") h.presets.set(args.slot,h.snapshot.layout);
      else if (op === "layout.restorePreset" && !h.presets.has(args.slot)) throw model.fail("layout_target_not_found");
      else if (op === "layout.removePreset" && !h.presets.delete(args.slot)) return h.snapshot;
      if (op.endsWith("Preset")) return h.snapshot = snapshot(op === "layout.restorePreset" ? h.presets.get(args.slot) : h.snapshot.layout, args.revision + 1);
      return null;
    }, ...props };
  return Object.assign(h, { ctx, by:fn => group(root, fn), button:label => {
    const found = group(root, n => n.tag === "button" && n.attrs["aria-label"] === label); assert.equal(found.length, 1, label); return found[0];
  }});
}
const click = (h, label) => h.button(label).fire("click");
test('main native tabs are not represented as split slot A and may be explicitly reattached', async()=>{
  const h=fixture({panes:[{...left,mainTab:true},{...right,detached:true}]});renderMap(h.ctx);
  assert.match(h.by(n=>n.className==='slot main')[0].textContent,/Office/);
  assert.doesNotMatch(h.by(n=>n.className==='slot left')[0].textContent,/Office/);
  await click(h,'Attach as main tab: Personal');assert.deepEqual(h.calls,[['attachTab',{paneId:right.paneId}]]);
});
const ops = h => h.calls.map(c => c[0]);
const [capture, load, clear] = ["Store saved layout in preset", "Replace saved layout from preset", "Clear preset"];
async function choose(h, value) { const select = h.by(e => e.tag === "select")[0]; select.value = String(value); await select.fire("change"); return select; }

test("a failed download keeps its pane usable and the message is scoped to the current owner", async () => {
  const h=fixture({panes:[{...left,downloadFailed:true}]});renderMap(h.ctx);
  assert.match(h.root.textContent,/download was not saved/);assert.doesNotMatch(h.root.textContent,/Pane failed/);
  assert.equal(h.button('Focus pane: Office').disabled,false);
  const stale=fixture({servers:[{...a,authEpoch:2}],panes:[{...left,downloadFailed:true}]});renderMap(stale.ctx);
  assert.doesNotMatch(stale.root.textContent,/download was not saved/);
});
test("preview shows only placement; a local mount preserves its neighbours", async () => {
  assert.deepEqual(Object.keys(globalThis.NFPanes).sort(), ["renderLayout", "renderMap"]);
  const h = fixture({ native:false }), sibling = h.root.ownerDocument.createElement("aside"); h.root.append(sibling);
  assert.equal(renderMap(h.ctx), undefined); await renderLayout(h.ctx);
  assert.equal(h.root.children.length, 2); assert.equal(h.root.children[0], sibling);
  assert.match(h.root.textContent, /Structure preview/); assert.match(h.root.textContent, /Detached windows/);
  assert.doesNotMatch(h.root.textContent, /Office|Personal|owner|0 panes|0 \/ 6|Empty tab group/); assert.deepEqual(h.calls, []);
});

test("authority is the native list: distinct mounts, honest failure and close without forcing or signing out", async () => {
  const h = fixture({ panes:[left, { ...right, failed:true, detached:true }, { ...right, paneId:"3".repeat(32), serverId:"c".repeat(32), ready:false }] });
  renderMap(h.ctx);
  const text = h.root.textContent; for (const v of [a.url,b.url,a.userId,b.userId,"Unknown server","Pane failed","Pane not ready"]) assert.ok(text.includes(v));
  assert.doesNotMatch(text, /online|signed in/i); assert.equal(h.by(n => n.tag === "iframe").length, 0);
  assert.ok(h.button("Go back: Personal").disabled); assert.ok(h.button("Detach to window: Unknown server").disabled);
  await click(h, "Focus pane: Office"); await click(h, "Go back: Office"); await click(h, "Move to right group: Office");
  await click(h, "Detach to window: Office"); await click(h, "Request to close pane: Personal");
  assert.deepEqual(h.calls, [["focusPane",{paneId:left.paneId}],["back",{paneId:left.paneId}],["movePane",{paneId:left.paneId,slot:"right"}],
    ["detachPane",{paneId:left.paneId}],["closePane",{paneId:right.paneId}]]);
  assert.deepEqual(h.focus, [left.paneId]); assert.equal(h.confirms, 0); assert.deepEqual(h.messages, []); assert.equal(h.refreshes, 5);
  assert.match(h.root.textContent, /Pane failed/); // A close request alone cannot remove the row.
});

test("unmatched native panes retain their slots, conceal metadata and block partial layout saves", async () => {
  for (const props of [{servers:[a]}, {servers:[a,{...b,selected:false}]}, {servers:[a,{...b,cleanup:'logout'}]}, {servers:[a,{...b,authEpoch:2}]}, {panes:[left,{...right,authEpoch:null}]}]) {
    const h=fixture(props); await renderLayout(h.ctx);
    assert.match(h.root.textContent,/2 \/ 6 panes open/);
    const row=h.by(e=>e.className==='slot right')[0];assert.match(row.textContent,/Unknown server/);assert.doesNotMatch(row.textContent,/Personal|reader|nf\.invalid/);
    assert.equal(h.button('Focus pane: Unknown server').disabled,true);assert.equal(h.button('Request to close pane: Unknown server').disabled,true);
    assert.equal(h.button('Save current layout').disabled,true);await click(h,'Save current layout');assert.deepEqual(ops(h),['layout.get']);
  }
});

test("external payloads and drags from a different map or after dragend cannot move panes", async () => {
  const h = fixture(), other = fixture(), values = new Map(); renderMap(h.ctx); renderMap(other.ctx);
  const dataTransfer = { get types() { return [...values.keys()]; }, setData:(k,v) => values.set(k,v), getData:k => values.get(k) };
  const row = h.by(n => n.className === "pane-row")[0], dest = (view, group) => view.by(n => n.className === "slot " + group)[0];
  const drop = (view, group) => dest(view,group).fire("drop", { dataTransfer });
  dataTransfer.setData("application/x-nf-local-pane",left.paneId); await drop(h,"right"); assert.deepEqual(h.calls, []);
  await row.fire("dragstart", { dataTransfer }); await drop(other, "right"); assert.deepEqual(other.calls, []);
  assert.ok((await dest(h,"right").fire("dragover", { dataTransfer })).defaultPrevented);
  const firstToken = values.get("application/x-nf-local-pane"); assert.notEqual(firstToken, left.paneId);
  await drop(h, "right"); await drop(h, "detached"); assert.deepEqual(h.calls, [["movePane", { paneId:left.paneId, slot:"right" }]]);
  await row.fire("dragstart", { dataTransfer }); await row.fire("dragend"); await drop(h,"detached"); assert.equal(h.calls.length, 1);
  await row.fire("dragstart", { dataTransfer }); await drop(h,"detached"); assert.deepEqual(h.calls.at(-1), ["detachPane", { paneId:left.paneId }]);
  await row.fire("dragstart", { dataTransfer }); values.set("application/x-nf-local-pane", firstToken); await drop(h,"right"); assert.equal(h.calls.length, 2);
});

test("tile on explicit range change or preset only; failed tile preserves the last confirmed ratio", async () => {
  const h = fixture(); await renderLayout(h.ctx);
  const input = h.by(n => n.tag === "input")[0], output = h.by(n => n.tag === "output")[0];
  assert.deepEqual([input.min,input.max], ["20","80"]); assert.deepEqual(ops(h), ["layout.get"]);
  input.value = "41"; await input.fire("input"); assert.equal(output.textContent, "41% : 59%"); assert.deepEqual(h.ratios, []);
  await input.fire("change"); await click(h, "Apply split ratio 1:2"); await click(h, "Apply split ratio 2:1"); await click(h, "Apply split ratio 1:1");
  assert.deepEqual(h.calls.slice(1).map(c => c[1].ratio), [41,33,67,50]); assert.deepEqual(h.ratios, [41,33,67,50]);
  h.response = async () => { throw model.fail("tileFailed"); }; input.value = "25"; await input.fire("change");
  assert.equal(input.value, "50"); assert.match(h.root.textContent, /tileFailed/); assert.equal(h.ratios.length, 4);
});

test("save builds fresh home-only geometry with current focus and confirmed ratio", async () => {
  const h = fixture({ panes:[{ ...left, route:"/private?token=ignored", draft:"unsaved" }, right], focusedPane:right.paneId });
  await renderLayout(h.ctx); await click(h, "Apply split ratio 1:2"); await click(h, "Save current layout");
  assert.deepEqual(ops(h), ["layout.get","tile","layout.get","layout.save"]);
  const { revision,layout } = h.calls.at(-1)[1], split = layout.windows[0].root;
  assert.equal(revision, 3); assert.equal(layout.focusedPane, 2); assert.equal(split.ratioBp, 3300);
  assert.deepEqual(split.first.tabs, [{ id:1,serverId:a.id,route:"/" }]); assert.deepEqual(split.second.tabs, [{ id:2,serverId:b.id,route:"/" }]);
  assert.doesNotMatch(JSON.stringify(layout), /private|token|unsaved|owner|nf\.invalid/);
  assert.equal(h.refreshes, 1); assert.equal(h.messages.length, 1);
});

test("core-verified web identities can identify panes and save their layout",async()=>{
  const web={...a,loginMode:'web'},h=fixture({servers:[web],panes:[left]});renderMap(h.ctx);
  assert.match(h.root.textContent,/Identity: owner/);await renderLayout(h.ctx);
  assert.equal(h.button('Save current layout').disabled,false);await click(h,'Save current layout');
  assert.equal(ops(h).filter(op=>op==='layout.save').length,1);
});
test("fixed adapter and provenance failures remain visible without disabling a usable source pane",()=>{
  for(const [downloadReason,pattern] of [['DOWNLOAD_ADAPTER_UNAVAILABLE',/adapter could not initialize.*Reopen the source page/],['DOWNLOAD_UNVERIFIED_SOURCE',/top-level source page could not be verified.*Saving was refused/]]){
    const h=fixture({panes:[{...left,downloadFailed:true,downloadReason}]});renderMap(h.ctx);
    assert.match(h.root.textContent,pattern);assert.doesNotMatch(h.root.textContent,/Canceled|cancelled|canceled/);assert.equal(h.button('Focus pane: Office').disabled,false);
    const stale=fixture({servers:[{...a,authEpoch:2}],panes:[{...left,downloadFailed:true,downloadReason}]});renderMap(stale.ctx);assert.doesNotMatch(stale.root.textContent,pattern);
  }
});
test("historical bindings cannot identify or save panes without current native verification", async () => {
  for(const loginState of ['unverified','checking','offline','expired','mfa','mismatch','locked','webUnknown']){
    const server={...a,loginState,loginMode:loginState==='webUnknown'?'web':'native'};
    const h=fixture({servers:[server],panes:[left]});renderMap(h.ctx);
    assert.doesNotMatch(h.root.textContent,/owner/);assert.match(h.root.textContent,/Not verified/);
    await renderLayout(h.ctx);
    assert.equal(h.button('Save current layout').disabled,true);await click(h,'Save current layout');assert.deepEqual(ops(h),['layout.get']);
  }
});
test("withheld, missing identities and malformed snapshots expose no layout data or mutating actions", async () => {
  for (const [data, servers, expected] of [
    [{ revision:1, withheld:true, get layout() { assert.fail("Do not read a withheld layout"); } }, [a], /withheld/],
    [stored(), [{...a, selected:false}], /withheld/], [stored(), [{...a, userId:null}], /withheld/],
    [{...stored(), withheld:undefined}, [a], /unknown/], [{revision:2,withheld:false,layout:{version:9}}, [a], /unknown/]
  ]) {
    const h = fixture({ servers, panes:[] }); h.snapshot = data; await renderLayout(h.ctx);
    assert.match(h.root.textContent, expected); assert.doesNotMatch(h.root.textContent, /\d saved panes?\./);
    await choose(h,1); for (const label of ["Save current layout","Restore layout","Clear saved layout",capture,load,clear]) { assert.ok(h.button(label).disabled); await click(h, label); }
    assert.deepEqual(ops(h), ["layout.get"]); assert.deepEqual(h.messages, []);
  }
});

test("read exceptions are unknown, not empty; reload is explicit; revision conflicts never retry writes", async () => {
  const h = fixture(); h.response = async () => { throw model.fail("hostUnavailable"); }; await renderLayout(h.ctx);
  assert.match(h.root.textContent, /hostUnavailable/); assert.match(h.root.textContent, /status is unknown/); assert.doesNotMatch(h.root.textContent, /No saved layout/);
  h.response = null; await click(h, "Reload saved layout"); assert.ok(!h.button("Save current layout").disabled);
  h.snapshot = snapshot(empty, 5); await click(h, "Save current layout"); assert.match(h.root.textContent, /layout_revision_conflict/);
  assert.deepEqual(ops(h), ["layout.get","layout.get","layout.get"]); assert.deepEqual(h.messages, []);
  h.snapshot = {...stored(),withheld:true}; await click(h, "Save current layout"); assert.ok(h.button("Clear saved layout").disabled);
  assert.deepEqual(ops(h), ["layout.get","layout.get","layout.get","layout.get"]);
});

test("manual restore needs a verified empty workspace and pane limits, not the legacy restore toggle", async () => {
  const h = fixture({ panes:[], restoreEnabled:false }); h.snapshot = stored(); await renderLayout(h.ctx);
  assert.deepEqual(ops(h), ["layout.get"]); await click(h, "Restore layout");
  assert.deepEqual(h.calls, [["layout.get",{}],["layout.get",{}],["restoreLayout", { revision:3 }]]);
  assert.equal(h.refreshes, 1); assert.deepEqual(h.messages, []);
  for (const options of [{ maxPanes:1 }, { panes:[left] }]) {
    const g = fixture({ panes:[], ...options }); g.snapshot = snapshot(model.layoutFromPanes([left,right], [a,b], 50)); await renderLayout(g.ctx);
    assert.ok(g.button("Restore layout").disabled); await click(g, "Restore layout"); assert.deepEqual(ops(g), ["layout.get"]);
  }
});

test("inconsistent write and restore replies do not announce success or apply unconfirmed width", async () => {
  for (const [action, label, panes] of [["layout.save","Save current layout",[left,right]],["restoreLayout","Restore layout",[]],["layout.reset","Clear saved layout",[]]]) {
    const h = fixture({ panes }); h.snapshot = stored(); await renderLayout(h.ctx);
    h.response = op => op === "layout.get" ? stored() : action === "restoreLayout" ? { restored:0, revision:3 } : stored();
    await click(h,label); assert.equal(ops(h).at(-1), action); assert.match(h.root.textContent,/invalidCoreReply/);
    assert.match(h.root.textContent,/status is unknown/); assert.deepEqual(h.messages,[]); assert.deepEqual(h.ratios,[]);
  }
  const h = fixture({ panes:[] }); h.snapshot = snapshot(model.layoutFromPanes([left,right],[a,b],67)); await renderLayout(h.ctx);
  await click(h,"Restore layout"); assert.deepEqual(h.ratios,[67]); assert.deepEqual(ops(h),["layout.get","layout.get","restoreLayout"]);
});

test("reset confirms, then rechecks visibility; an unchanged revision can still be withheld", async () => {
  const h = fixture(); h.snapshot = stored(); await renderLayout(h.ctx);
  h.ctx.confirm = async () => false; await click(h,"Clear saved layout"); assert.deepEqual(ops(h),["layout.get"]);
  h.ctx.confirm = async () => { h.snapshot = {...h.snapshot, withheld:true}; return true; }; await click(h,"Clear saved layout");
  assert.deepEqual(ops(h), ["layout.get","layout.get"]); assert.match(h.root.textContent, /withheld/); assert.deepEqual(h.messages, []);
  h.snapshot = stored(); await click(h,"Reload saved layout"); h.ctx.confirm = async () => true; await click(h,"Clear saved layout");
  assert.deepEqual(h.calls.at(-1), ["layout.reset",{revision:3}]); assert.match(h.root.textContent, /No saved layout/);
  assert.equal(h.messages.length, 1); assert.equal(h.refreshes, 1);
});

test("stale mounts cannot overwrite a replacement or dispatch after awaiting confirmation", async () => {
  const h = fixture(), late = wait(); h.response = () => late.promise;
  const old = renderLayout(h.ctx), staleButton = h.button("Focus pane: Office"); renderMap({...h.ctx,native:false});
  late.resolve(stored()); await old; await staleButton.fire("click");
  assert.deepEqual(ops(h),["layout.get"]); assert.doesNotMatch(h.root.textContent,/Office|saved pane/);
  const g = fixture(), confirm = wait(); g.snapshot = stored(); g.ctx.confirm = () => confirm.promise; await renderLayout(g.ctx);
  const reset = click(g,"Clear saved layout"); g.alive = false; confirm.resolve(true); await reset;
  assert.deepEqual(ops(g),["layout.get"]); assert.equal(g.refreshes, 0);
});

test("late native focus or save cannot notify or refresh a hidden or replaced view", async () => {
  const h = fixture(), gate = wait(); h.response = () => gate.promise; renderMap(h.ctx);
  const focus = click(h,"Focus pane: Office"); await click(h,"Request to close pane: Office"); h.alive = false; gate.resolve(null); await focus;
  assert.deepEqual(ops(h),["focusPane"]); assert.deepEqual(h.focus,[]); assert.equal(h.refreshes,0);
  const g = fixture(), started = wait(), saving = wait(); await renderLayout(g.ctx);
  g.response = (op) => { if(op === "layout.get") return g.snapshot; started.resolve(); return saving.promise; };
  const save = click(g,"Save current layout"); await started.promise; renderMap({...g.ctx,native:false}); saving.resolve(stored()); await save;
  assert.deepEqual(g.messages,[]); assert.equal(g.refreshes,0); assert.doesNotMatch(g.root.textContent,/Office|saved pane/);
});

test("preset list is only eight numbers, never an inventory; changing slots does not call the host", async () => {
  const h = fixture(); h.snapshot = stored(); await renderLayout(h.ctx);
  const select = h.by(e => e.tag === "select")[0]; assert.equal(select.attrs["aria-label"], "Preset number");
  assert.deepEqual(select.children.map(o => o.value), ["","1","2","3","4","5","6","7","8"]);
  assert.deepEqual(select.children.slice(1).map(o => o.textContent), ["1","2","3","4","5","6","7","8"]);
  for (const value of ["",0,9,-1,"1.0","01","1e0"]) {
    await choose(h,value); for (const btn of [capture,load,clear]) { assert.ok(h.button(btn).disabled); await click(h,btn); }
  }
  for (const value of [1,8]) { await choose(h,value); for (const btn of [capture,load,clear]) assert.ok(!h.button(btn).disabled); }
  assert.equal(h.confirms,0); assert.deepEqual(ops(h),["layout.get"]);
  const preview = fixture({ native:false }); await renderLayout(preview.ctx); assert.deepEqual(preview.by(e => e.tag === "select"),[]);
});

test("capture, load and remove operate on the saved snapshot with the chosen number, never on real panes", async () => {
  const h = fixture({ panes:[{...left,failed:true}], restoreEnabled:false }); h.snapshot = stored();
  const original = h.snapshot.layout, replacement = model.layoutFromPanes([left,right], [a,b], 33);
  h.presets.set(7,replacement); await renderLayout(h.ctx); assert.ok(h.button("Save current layout").disabled);
  await choose(h,8); await click(h,capture); assert.equal(h.presets.get(8),original);
  await choose(h,7); await click(h,load); assert.equal(h.snapshot.layout,replacement); assert.match(h.root.textContent,/2 saved panes/);
  await click(h,clear); assert.equal(h.presets.has(7),false); assert.equal(h.snapshot.layout,replacement);
  assert.deepEqual(h.calls, [["layout.get",{}],["layout.get",{}],["layout.savePreset",{revision:3,slot:8}],["layout.get",{}],
    ["layout.restorePreset",{revision:4,slot:7}],["layout.get",{}],["layout.removePreset",{revision:5,slot:7}]]);
  assert.match(h.prompts[0][1],/8.*replaces any layout/i); assert.match(h.prompts[1][1],/7.*Open panes will not change/);
  assert.match(h.prompts[2][1],/7.*saved layout and open panes will not change/); assert.equal(h.messages.length,3); assert.equal(h.refreshes,3);
  assert.deepEqual(h.ratios,[]); assert.deepEqual(h.focus,[]); assert.equal(h.ctx.panes[0].failed,true);
});

test("empty active layout cannot be captured but allows an explicit load; idempotent clear does not claim an item was removed", async () => {
  const h = fixture({ panes:[] }); await renderLayout(h.ctx); await choose(h,5);
  assert.ok(h.button(capture).disabled); assert.ok(!h.button(load).disabled); assert.ok(!h.button(clear).disabled);
  await click(h,load); assert.match(h.root.textContent,/No preset was found in slot 5/); assert.match(h.root.textContent,/No saved layout/);
  assert.equal(h.messages.length,0); await click(h,clear); assert.match(h.messages[0][1],/clear completed for preset 5/i);
  assert.equal(h.snapshot.revision,3); assert.doesNotMatch(h.root.textContent,/No preset was found/);
  h.presets.set(6,stored().layout); await choose(h,6); await click(h,load);
  assert.equal(h.snapshot.revision,4); assert.match(h.root.textContent,/1 saved pane/); assert.equal(h.ctx.panes.length,0);
});

test("all preset actions confirm, then reject a stale revision, a hidden layout or a changed target", async () => {
  for (const cmd of [capture,load,clear]) {
    const h = fixture(); h.snapshot = stored(); await renderLayout(h.ctx); await choose(h,4);
    h.ctx.confirm = async () => false; await click(h,cmd); assert.deepEqual(ops(h),["layout.get"]);
    h.ctx.confirm = async () => { await choose(h,8); return true; }; await click(h,cmd); assert.deepEqual(ops(h),["layout.get"]);
    h.ctx.confirm = async () => { h.snapshot = {...h.snapshot,revision:12}; return true; }; await click(h,cmd); assert.match(h.root.textContent,/layout_revision_conflict/);
    h.ctx.confirm = async () => { h.snapshot = {revision:12,withheld:true,get layout(){ assert.fail("Do not inspect a hidden preset"); }}; return true; };
    await click(h,cmd); assert.match(h.root.textContent,/withheld/); assert.equal(h.button(cmd).disabled,true);
    assert.deepEqual(ops(h),["layout.get","layout.get","layout.get"]); assert.deepEqual(h.messages,[]); assert.equal(h.refreshes,0);
  }
});

test("a hidden preset target or invalid snapshot never produces a success or a window mutation", async () => {
  for (const [cmd,response] of [[capture,()=>{throw model.fail("layout_withheld");}],[clear,()=>snapshot()],
    [load,()=>snapshot()],[load,()=>({...stored(),withheld:true})],[load,()=>({...stored(),revision:1})]]) {
    const h = fixture(); h.snapshot = stored(); await renderLayout(h.ctx); await choose(h,1);
    h.response = op => op === "layout.get" ? h.snapshot : response(); await click(h,cmd);
    assert.deepEqual(h.messages,[]); assert.ok(h.button(cmd).disabled); assert.match(h.root.textContent,/unknown|withheld/);
    assert.equal(h.calls.length,3); assert.ok(h.calls.at(-1)[0].endsWith("Preset"));
  }
});

test("navigation during confirmation or a late preset reply cannot affect the next view", async () => {
  for (const during of ["confirm","reply"]) {
    const h = fixture(), gate = wait(), started = wait(); h.snapshot = stored(); await renderLayout(h.ctx); await choose(h,3);
    if (during === "confirm") h.ctx.confirm = () => { started.resolve(); return gate.promise; };
    else h.response = op => { if (op === "layout.get") return h.snapshot; started.resolve(); return gate.promise; };
    const pending = click(h,capture); await started.promise; renderMap({...h.ctx,native:false}); gate.resolve(during === "confirm" ? true : stored()); await pending;
    assert.equal(h.messages.length,0); assert.equal(h.refreshes,0); assert.equal(h.calls.length,during === "confirm" ? 1 : 3); assert.match(h.root.textContent,/Structure preview/);
  }
});
