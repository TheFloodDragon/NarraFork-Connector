"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const script = require("node:fs").readFileSync(require.resolve("../reader.js"), "utf8");
const A = {id:"a".repeat(32), name:"A", userId:"account-A", authEpoch:1, selected:true, cleanup:null};
const B = {...A, id:"b".repeat(32), userId:"account-B"};
const SECOND = 1700000000;
const row = (id, text, stream="abc") => ({id:String(id), seq:Number(id), stream, role:"user", time:SECOND*1000, blocks:[{kind:"text", text}]});
const page = (rows, props={}) => ({rows, status:"syncing", confirmedAt:SECOND, expiresAt:SECOND+30, beforeSeq:null, anchorLost:false, ...props});
const asset = (extra={}) => ({serverId:A.id, enabled:true, current:"f".repeat(64), coverage:"first-screen", nativeReplacement:false, items:12, bytes:2048, globalBlobBytes:7168, pins:2, ...extra});
const deferred = () => { let resolve; const promise = new Promise(r => { resolve=r; }); return {promise,resolve}; };

class Element {
  constructor(doc, tag) {
    this.ownerDocument=doc; this.tagName=tag; this.parentNode=null; this.children=[]; this.events={}; this.attributes={};
    this.text=this.value=this.className=""; this.scrollTop=0; this.hidden=this.disabled=false;
  }
  get textContent() { return this.text + this.children.map(el=>el.textContent).join(""); }
  set textContent(s) { this.replaceChildren(); this.text=String(s); }
  set innerHTML(_) { assert.fail("no markup injection"); }
  set style(_) { assert.fail("no inline styling"); }
  set src(s) { assert.match(s, /^icons\/[a-z0-9-]+\.svg$/); }
  remove() { const p=this.parentNode; if (p) p.children.splice(p.children.indexOf(this),1); this.parentNode=null; }
  append(...kids) { for (const el of kids) { el.remove(); el.parentNode=this; this.children.push(el); } }
  replaceChildren(...kids) { for(const el of this.children) el.parentNode=null; this.children=[]; this.text=""; this.append(...kids); }
  setAttribute(k,v) { this.attributes[k]=String(v); }
  addEventListener(k,fn) { (this.events[k]??=[]).push(fn); }
  async fire(k) {
    const event={target:this, defaultPrevented:false, preventDefault(){this.defaultPrevented=true;}};
    if (!(k==="click" && this.disabled)) for (const fn of this.events[k]??[]) await fn(event);
    return event;
  }
  getBoundingClientRect() {
    if (this.tagName==="li") { const p=this.parentNode, top=p.children.indexOf(this)*20-p.scrollTop; return {top,bottom:top+20}; }
    return {top:0,bottom:60};
  }
}
function fixture() {
  let now=SECOND*1000, timerId=0;
  const timers=new Map(), doc={hidden:false,createElement(tag){return new Element(this,tag);}};
  const root=doc.createElement("main"), header=doc.createElement("h1"); header.textContent="Manager"; root.append(header);
  const sandbox = {Date:class extends Date { static now(){return now;} },
    setTimeout(fn,ms){timers.set(++timerId,{fn,at:now+ms}); return timerId;},clearTimeout(id){timers.delete(id);}};
  for (const k of ["fetch","WebSocket","XMLHttpRequest","localStorage","sessionStorage","indexedDB"]) {
    Object.defineProperty(sandbox,k,{get(){assert.fail("unexpected page capability: "+k);}});
  }
  vm.runInNewContext(script,sandbox);
  function context(server=A,extra={}) {
    const responses=[], calls=[], notifications=[], confirmations=[], opened=[], cleanups=[];
    const ctx={root,server:{...server},native:true,current:()=>true,t:(_,en)=>en,error:e=>"error:"+e.code,
      call:async(op,args)=>{calls.push([op,structuredClone(args)]);
        if(op==="reader.release") return null;
        assert.ok(responses.length,"unexpected "+op); const value=responses.shift(); if(value instanceof Error) throw value; return value;},
      openOriginal:async(...args)=>{opened.push(args);}, notify:(...args)=>notifications.push(args),
      confirm:async(...args)=>{confirmations.push(args);return true;},onDispose:fn=>cleanups.push(fn), ...extra};
    return {ctx,responses,calls,notifications,confirmations,opened,dispose:()=>cleanups.splice(0).forEach(fn=>fn())};
  }
  function tick(ms) { now+=ms; for (const [id,v] of timers) if (v.at<=now) {timers.delete(id);v.fn();} }
  return {root,doc,api:sandbox.NFReader,context,tick,timers};
}
const all = el => [el,...el.children.flatMap(all)];
const match = (f,tag,text) => all(f.root).find(el=>el.tagName===tag && (!text || el.textContent===text));
const click = (f,label) => match(f,"button",label).fire("click");
async function typeId(f,id) { const input=match(f,"input");input.value=id; await input.fire("input"); }
const latest = f => match(f,"form").fire("submit");
const older = f => click(f,"Read earlier page");
const text = f => f.root.textContent;

test("classic exports; a preview or invalid selection makes no reader call",async()=>{
  for(const [server,extra] of [[A,{native:false}],[A,{server:null}],[{...A,selected:false},{}],[{...A,userId:null},{}],[{...A,cleanup:"logout"},{}]]) {
    const f=fixture(),h=f.context(server,extra); assert.deepEqual(Object.keys(f.api).sort(),["renderAssets","renderReader"]);
    await f.api.renderReader(h.ctx); assert.equal(match(f,"input"),undefined); assert.deepEqual(h.calls,[]);
    assert.equal(match(f,"h1").textContent,"Manager");
  }
  const f=fixture(),h=f.context();await f.api.renderReader(h.ctx);
  assert.equal(match(f,"button","Read latest page").disabled,true);
  for(const id of ["", "https://nf.invalid/?ticket=secret", "a/b"]) { await typeId(f,id); await latest(f); }
  assert.deepEqual(h.calls,[]); assert.doesNotMatch(text(f),/ticket=|session=/);
});

test("only approved literal text, roles and timestamp reach DOM; ready and HTTP hints do not remove cache labels",async()=>{
  const f=fixture(),h=f.context();await f.api.renderReader(h.ctx);await typeId(f,"abc");
  const r={...row(1,"<b>plain</b>"), role:"__proto__"};
  r.blocks.push({kind:"tool",text:"private tool output"},{kind:"unknown",html:"private raw HTML"},{kind:"new",text:"private new block"});
  h.responses.push(page([r],{status:"offline",code:200,ready:true,stream:[{text:"private stream"}]}));
  await latest(f);assert.deepEqual(h.calls,[["reader.view",{serverId:A.id,narratorId:"abc"}]]);
  const tag=all(f.root).find(n=>n.className==="tag");assert.match(tag.textContent,/Cached · offline; last verified:/);
  const note=all(f.root).find(n=>n.className==="status-note");assert.match(note.textContent,/account-A/);assert.match(note.textContent,/Cached · offline; last verified:/);
  assert.match(text(f),/<b>plain<\/b>/);assert.match(text(f),/Other role/);assert.match(text(f),/Tool activity/);
  assert.equal(all(f.root).filter(n=>n.textContent==="Unsupported block").length,2);
  assert.doesNotMatch(text(f),/private tool|private raw|private new|private stream|__proto__/);
  assert.equal(match(f,"b"),undefined);assert.equal(match(f,"time").dateTime,new Date(SECOND*1000).toISOString());
  assert.equal((await match(f,"ol").fire("copy")).defaultPrevented,false);
  await click(f,"Open original site");assert.deepEqual(h.opened,[[]]);assert.match(tag.textContent,/Cached · offline/);
});

test("no rows or invented history for first sync, hidden, malformed or expired grants",async()=>{
  const cases=[...["locked","lostAccess","unavailable","firstSync","future-state"].map(status=>({status})),
    {expiresAt:undefined},{expiresAt:null},{expiresAt:0},{expiresAt:SECOND-1},{expiresAt:SECOND},
    {confirmedAt:null},{confirmedAt:SECOND+2},{rows:[{id:"x",blocks:[]}]}];
  for(const fail of cases){const f=fixture(),h=f.context();await f.api.renderReader(h.ctx);await typeId(f,"abc");
    h.responses.push(page([row(1,"hidden-body")],{...fail,beforeSeq:10}));await latest(f);
    assert.equal(match(f,"li"),undefined);assert.doesNotMatch(text(f),/hidden-body|returned no displayable text/);
    assert.equal(match(f,"button","Read earlier page").disabled,true);
    if(fail.status==="firstSync")assert.match(text(f),/First sync: no cache yet/);
    if(Object.hasOwn(fail,"expiresAt"))assert.match(text(f),/Locked/);
  }
});

test("strictly earlier native cursor, stream-aware deduplication and late-scroll anchoring",async()=>{
  const f=fixture(),h=f.context();await f.api.renderReader(h.ctx);await typeId(f,"abc");
  h.responses.push(page([row(5,"tail five"),row(6,"tail six"),row(7,"tail seven"),row(8,"tail eight"),row(9,"tail nine")],{beforeSeq:5}));await latest(f);
  const list=match(f,"ol"),wait=deferred();list.scrollTop=4;h.responses.push(wait.promise);const pending=older(f);
  list.scrollTop=23;const held=list.children[1],start=held.getBoundingClientRect().top;
  wait.resolve(page([row(3,"earliest"),row(3,"earlier sibling","child"),row(5,"edited overlap")],{beforeSeq:3}));await pending;
  assert.deepEqual(h.calls[1],["reader.page",{serverId:A.id,narratorId:"abc",beforeSeq:5}]);
  assert.equal(held.getBoundingClientRect().top,start);assert.equal(list.scrollTop,63);assert.equal(list.children.length,7);
  assert.deepEqual(list.children.slice(0,3).map(n=>n.children[1].textContent),["earliest","earlier sibling","edited overlap"]);
  assert.doesNotMatch(text(f),/tail five/);assert.match(text(f),/Child stream: child/);
  h.responses.push(page([row(2,"boundary")],{beforeSeq:3,anchorLost:true}));await older(f);
  assert.equal(h.calls[2][1].beforeSeq,3);assert.equal(match(f,"button","Read earlier page").disabled,true);
  assert.match(text(f),/previous reading position/);assert.match(text(f),/cursor did not advance/);
});

test("changing narrator retires once; matching a previous ID waits for its own release receipt",async()=>{
  const f=fixture(), h=f.context(), first=deferred(), release=deferred(), bridge=h.ctx.call;
  h.ctx.call=async(op,args)=>{if(op==="reader.release"){h.calls.push([op,structuredClone(args)]);return release.promise;}return bridge(op,args);};
  await f.api.renderReader(h.ctx);await typeId(f,"abc");h.responses.push(first.promise);const old=latest(f);
  await typeId(f,"other");await typeId(f,"abc");h.responses.push(page([row(9,"new reply")]));const fresh=latest(f);
  first.resolve(page([row(2,"old reply")]));await old;assert.doesNotMatch(text(f),/old reply/);
  assert.deepEqual(h.calls.map(c=>c[0]),["reader.view","reader.release"]);
  release.resolve();await fresh;assert.deepEqual(h.calls.map(c=>c[0]),["reader.view","reader.release","reader.view"]);
  assert.match(text(f),/new reply/);assert.doesNotMatch(text(f),/old reply/);
});

test("epoch, instance and window changes conceal previous rows before in-flight work returns",async()=>{
  for(const next of [B,{...A,authEpoch:2,userId:"next account"},A]){
    const f=fixture(), h=f.context(), x=f.context(next), wait=deferred();
    await f.api.renderReader(h.ctx);await typeId(f,"abc");h.responses.push(page([row(9,"old visible")],{beforeSeq:9}));await latest(f);
    h.responses.push(wait.promise);const old=older(f);
    await f.api.renderReader(x.ctx);assert.doesNotMatch(text(f),/old visible/);
    await typeId(f,"abc");x.responses.push(page([row(8,"current body")]));await latest(f);
    wait.resolve(page([row(1,"wrong scope")]));await old;h.dispose();
    assert.match(text(f),/current body/);assert.doesNotMatch(text(f),/old visible|wrong scope/);
    assert.equal(h.calls.filter(c=>c[0]==="reader.release").length,1);
    const stale=deferred();x.responses.push(stale.promise);const pending=latest(f);x.ctx.server.authEpoch++;
    stale.resolve(page([row(7,"late generation")]));await pending;assert.doesNotMatch(text(f),/current body|late generation/);
  }
});

test("shell lock synchronously conceals and releases even if the token is already masked; stale callbacks do nothing",async()=>{
  const f=fixture(),h=f.context(),wait=deferred();await f.api.renderReader(h.ctx);await typeId(f,"abc");
  h.responses.push(page([row(2,"pre-lock")],{beforeSeq:2}));await latest(f);
  h.responses.push(wait.promise);const old=older(f);
  f.doc.hidden=true;h.ctx.current=()=>false;h.dispose();assert.equal(text(f),"Manager");assert.equal(f.timers.size,0);
  assert.deepEqual(h.calls.at(-1),["reader.release",{serverId:A.id,narratorId:"abc"}]);
  wait.resolve(page([row(1,"after-lock")],{status:"online"}));await old;assert.equal(text(f),"Manager");
  assert.deepEqual(h.notifications,[]);
});

test("earliest retained lease controls all rows, expires in flight and refuses stale copy",async()=>{
  const f=fixture(),h=f.context();await f.api.renderReader(h.ctx);await typeId(f,"abc");
  h.responses.push(page([row(3,"short grant")],{beforeSeq:3,expiresAt:SECOND+2}));await latest(f);
  h.responses.push(page([row(2,"long grant")],{beforeSeq:2,expiresAt:SECOND+25}));await older(f);
  const wait=deferred();h.responses.push(wait.promise);const pending=older(f);
  f.tick(2001);assert.match(text(f),/Locked/);assert.doesNotMatch(text(f),/short grant|long grant/);
  assert.equal((await match(f,"ol").fire("copy")).defaultPrevented,true);
  wait.resolve(page([row(1,"late grant")]));await pending;assert.doesNotMatch(text(f),/late grant/);
  assert.deepEqual(h.calls.map(c=>c[0]),["reader.view","reader.page","reader.page","reader.release"]);
});

test("a paging denial or malformed projection wipes prior authorized rows",async()=>{
  for(const next of [page([row(1,"forged content")],{status:"lostAccess"}),page([row(1,"forged content")],{status:"locked"}),
    page([row(1,"forged content")],{beforeSeq:0}), Object.assign(new Error("private raw error"),{code:"readerNotVerified"})]) {
    const f=fixture(),h=f.context();await f.api.renderReader(h.ctx);await typeId(f,"abc");
    h.responses.push(page([row(2,"previous grant")],{beforeSeq:2}),next);await latest(f);await older(f);
    assert.doesNotMatch(text(f),/forged content|previous grant|private raw error/);assert.equal(match(f,"li"),undefined);
    assert.equal(match(f,"button","Read earlier page").disabled,true);
  }
});

test("asset index scopes usage and attributes only verified coverage; rebuild is a request",async()=>{
  const f=fixture(),h=f.context();h.responses.push(asset());await f.api.renderAssets(h.ctx);
  assert.deepEqual(h.calls,[["assets.usage",{serverId:A.id}]]);
  for(const label of ["12 items, 2 KiB","7 KiB","First screen only","other routes not verified","Not enabled","private messages"])assert.ok(text(f).includes(label));
  h.responses.push(asset({rebuildPending:true,current:"https://host.invalid/?ticket=private"}));await click(f,"Request index rebuild");
  assert.deepEqual(h.calls.at(-1),["assets.rebuild",{serverId:A.id}]);assert.doesNotMatch(text(f),/private\b.*ticket|ticket=/);
  assert.match(text(f),/Rebuild requested\. Prefetch completion is not confirmed\./);
  h.responses.push(asset({serverId:B.id,bytes:85000}));await click(f,"Refresh usage");
  assert.match(text(f),/invalidCoreReply/);assert.doesNotMatch(text(f),/2 KiB|85|12 items/);
  assert.equal(match(f,"button","Clear this server index").disabled,true);
});

test("clear and shared GC require explicit confirmation, never work on the site profile",async()=>{
  const f=fixture(),h=f.context();h.responses.push(asset());await f.api.renderAssets(h.ctx);
  const confirm=h.ctx.confirm;h.ctx.confirm=async()=>false;await click(f,"Clear this server index");await click(f,"Reclaim unused assets");
  assert.deepEqual(h.calls.map(c=>c[0]),["assets.usage"]);
  h.ctx.confirm=confirm;h.responses.push(asset({current:null,items:0,bytes:0,coverage:"none"}));await click(f,"Clear this server index");
  assert.match(h.confirmations[0][1],/held by panes, logins and private messages stay intact/);assert.match(text(f),/No coverage/);
  h.responses.push({deletedEntries:2,deletedBlobs:1,reclaimedBytes:1024,more:true},asset({current:null,items:0,bytes:0,globalBlobBytes:6144,coverage:"none"}));
  await click(f,"Reclaim unused assets");assert.match(h.confirmations[1][1],/unused by any server or pane/);assert.match(text(f),/6 KiB/);
  assert.deepEqual(h.calls.map(c=>c[0]),["assets.usage","assets.clear","assets.gc","assets.usage"]);
  assert.ok(h.calls.every(([,args])=>args.serverId===A.id && Object.keys(args).length===1));
  h.responses.push({more:false});await click(f,"Reclaim unused assets");assert.match(text(f),/invalidCoreReply/);
  assert.doesNotMatch(text(f),/collection pass finished/);
});

test("stale asset read and destructive confirmation cannot cross an instance, lock or replacement view",async()=>{
  for (const whileConfirming of [true,false]) {
    const f=fixture(),h=f.context(),wait=deferred(),x=f.context(B);
    h.responses.push(whileConfirming?asset():wait.promise);const start=f.api.renderAssets(h.ctx);let pending=start;
    if(whileConfirming){await start;h.ctx.confirm=async()=>wait.promise;pending=click(f,"Clear this server index");}
    x.responses.push(asset({serverId:B.id,items:73,bytes:73}));await f.api.renderAssets(x.ctx);
    wait.resolve(whileConfirming?true:asset());await pending;
    assert.deepEqual(h.calls.map(c=>c[0]),["assets.usage"]);assert.match(text(f),/73 items/);assert.doesNotMatch(text(f),/12 items/);
  }
  const f=fixture(),h=f.context(A,{native:false});await f.api.renderAssets(h.ctx);
  assert.deepEqual(h.calls,[]);assert.doesNotMatch(text(f),/0 B|0 items|Index enabled/);
});
