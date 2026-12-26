"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const script = require("node:fs").readFileSync(require.resolve("../reader.js"), "utf8");
const A = {id:"a".repeat(32), name:"A", userId:"account-A", authEpoch:1, selected:true, cleanup:null, loginMode:'native', loginState:'verified', verifiedAt:1700000000000};
const B = {...A, id:"b".repeat(32), userId:"account-B"};
const SECOND = 1700000000;
const row = (id, text, stream="abc") => ({id:String(id), seq:Number(id), stream, role:"user", time:SECOND*1000, blocks:[{kind:"text", text}]});
const page = (rows, props={}) => ({rows, status:"syncing", confirmedAt:SECOND, expiresAt:SECOND+30, beforeSeq:null, anchorLost:false, ...props});
const hidden = status => ({status, rows:[], confirmedAt:null, expiresAt:null, beforeSeq:null, anchorLost:false});
const entry = (narratorId, trackingUntil=SECOND-35) => ({narratorId,lastViewedAt:SECOND-100,trackingUntil});
const scopeArgs = (paneHandle, narratorId="abc", serverId=A.id) => ({serverId,narratorId,paneHandle});
const asset = (extra={}) => ({serverId:A.id, enabled:true, current:"f".repeat(64), coverage:"first-screen", nativeReplacement:false, items:12, bytes:2048, globalBlobBytes:7168, pins:2, ...extra});
const deferred = () => { let resolve; const promise = new Promise(r => { resolve=r; }); return {promise,resolve}; };

class Element {
  constructor(doc, tag) {
    this.ownerDocument=doc; this.tagName=tag; this.parentNode=null; this.children=[]; this.events={}; this.attributes={};
    this.text=this.value=this.className=""; this.scrollTop=0; this.hidden=this.disabled=false;
  }
  get textContent() { return this.text + this.children.map(el=>el.textContent).join(""); }
  get lastChild() { return this.children.at(-1); }
  set textContent(s) { this.replaceChildren(); this.text=String(s); }
  set innerHTML(_) { assert.fail("no markup injection"); }
  set style(_) { assert.fail("no inline styling"); }
  set src(s) { assert.match(s, /^icons\/[a-z0-9-]+\.svg$/); }
  remove() { const p=this.parentNode; if (p) p.children.splice(p.children.indexOf(this),1); this.parentNode=null; }
  append(...kids) { for (const el of kids) { el.remove(); el.parentNode=this; this.children.push(el); } }
  replaceChildren(...kids) { for(const el of this.children) el.parentNode=null; this.children=[]; this.text=""; this.append(...kids); }
  setAttribute(k,v) { this.attributes[k]=String(v); }
  addEventListener(k,fn) { (this.events[k]??=[]).push(fn); }
  async fire(k, isTrusted=true) {
    const event={target:this, isTrusted, defaultPrevented:false, preventDefault(){this.defaultPrevented=true;}};
    if (!(k==="click" && this.disabled)) for (const fn of this.events[k]??[]) await fn(event);
    return event;
  }
  getBoundingClientRect() {
    if (this.tagName==="li") { const p=this.parentNode, top=p.children.indexOf(this)*20-p.scrollTop; return {top,bottom:top+20}; }
    return {top:0,bottom:60};
  }
}
function fixture() {
  let now=SECOND*1000, timerId=0, nextHandle=0;
  const timers=new Map(), doc={hidden:false,createElement(tag){return new Element(this,tag);}};
  const root=doc.createElement("main"), header=doc.createElement("h1"); header.textContent="Manager"; root.append(header);
  const sandbox = {Date:class extends Date { static now(){return now;} },
    setTimeout(fn,ms){timers.set(++timerId,{fn,at:now+ms}); return timerId;},clearTimeout(id){timers.delete(id);}};
  for (const k of ["fetch","WebSocket","XMLHttpRequest","localStorage","sessionStorage","indexedDB"]) {
    Object.defineProperty(sandbox,k,{get(){assert.fail("unexpected page capability: "+k);}});
  }
  vm.runInNewContext(script,sandbox);
  function context(server=A,extra={}) {
    const responses=[], opens=[], recent=[], calls=[], notifications=[], confirmations=[], opened=[], cleanups=[];
    const status={authEpoch:server?.authEpoch,loginMode:'native',loginState:'verified',verifiedAt:SECOND*1000,verified:true,legacySocketConsent:false};
    const ctx={root,server:server && {...server},native:true,current:()=>true,t:(_,en)=>en,error:e=>"error:"+e.code,
      call:async(op,args)=>{calls.push([op,structuredClone(args)]);
        if(op==="reader.open") return opens.length ? opens.shift() : {paneHandle:++nextHandle,preview:hidden("firstSync")};
        if(op==="reader.recent") return {items:structuredClone(recent)};
        if(op==="reader.forget") {
          for(let i=recent.length-1;i>=0;i--) if(!args.narratorId || recent[i].narratorId===args.narratorId) recent.splice(i,1);
          return {forgotten:true};
        }
        if(op==="reader.release") return {released:true};
        if(op==="service.status") return {...status};
        if(op==="reader.streaming") { status.legacySocketConsent=args.allow; return {allowed:args.allow}; }
        assert.ok(responses.length,"unexpected "+op); const value=responses.shift(); if(value instanceof Error) throw value; return value;},
      openOriginal:async(...args)=>{opened.push(args);}, notify:(...args)=>notifications.push(args),
      confirm:async(...args)=>{confirmations.push(args);return true;},onDispose:fn=>cleanups.push(fn), ...extra};
    return {ctx,responses,opens,recent,status,calls,notifications,confirmations,opened,dispose:()=>cleanups.splice(0).forEach(fn=>fn())};
  }
  function tick(ms) { now+=ms; for (const [id,v] of timers) if (v.at<=now) {timers.delete(id);v.fn();} }
  return {root,doc,api:sandbox.NFReader,context,tick,timers};
}
const all = el => [el,...el.children.flatMap(all)];
const match = (f,tag,text) => all(f.root).find(el=>el.tagName===tag && (!text || el.textContent===text));
const click = (f,label,trust=true) => match(f,"button",label).fire("click",trust);
async function typeId(f,id) { const input=match(f,"input");input.value=id; await input.fire("input"); }
const latest = f => click(f,"Read latest page");
const older = f => click(f,"Read earlier page");
const text = f => f.root.textContent;
const bodyCalls = h => h.calls.filter(([op]) => !["reader.recent","service.status"].includes(op));

test("classic exports; a preview or invalid selection makes no reader call",async()=>{
  for(const [server,extra] of [[A,{native:false}],[A,{server:null}],[{...A,selected:false},{}],[{...A,userId:null},{}],[{...A,cleanup:"logout"},{}]]) {
    const f=fixture(),h=f.context(server,extra); assert.deepEqual(Object.keys(f.api).sort(),["renderAssets","renderReader"]);
    await f.api.renderReader(h.ctx); assert.equal(match(f,"input"),undefined); assert.deepEqual(h.calls,[]);
    assert.equal(match(f,"h1").textContent,"Manager");
  }
  const f=fixture(),h=f.context();await f.api.renderReader(h.ctx);
  assert.equal(match(f,"button","Read latest page").disabled,true);
  for(const id of ["", "https://nf.invalid/?ticket=secret", "a/b"]) { await typeId(f,id); await latest(f); }
  await typeId(f,"abc");await click(f,"Read latest page",false);await match(f,"form").fire("submit");
  assert.deepEqual(h.calls,[["reader.recent",{serverId:A.id}],["service.status",{serverId:A.id}]]);
  assert.doesNotMatch(text(f),/ticket=|session=/);
});

test("a core-verified web session can read leased history and explicitly manage legacy consent",async()=>{
  const f=fixture(),h=f.context({...A,loginMode:'web'});h.status.loginMode='web';
  await f.api.renderReader(h.ctx);assert.ok(match(f,'input'));
  assert.equal(match(f,'button','Allow legacy streaming').disabled,false);
  await typeId(f,'abc');h.responses.push(page([row(1,'verified web history')]));await latest(f);
  assert.match(text(f),/verified web history/);
  await click(f,'Allow legacy streaming');assert.equal(h.status.legacySocketConsent,true);
  h.status.verified=false;await click(f,'Refresh streaming status');
  assert.equal(match(f,'button','Revoke legacy streaming consent').disabled,true);
});
test("a contradictory verified flag cannot keep a web reader labelled as live",async()=>{
  const f=fixture(),h=f.context({...A,loginMode:'web'});h.status.loginMode='web';h.status.legacySocketConsent=true;
  await f.api.renderReader(h.ctx);await typeId(f,'abc');
  h.responses.push(page([row(1,'leased body')],{source:'online',tracking:'messages',gap:false}));await latest(f);
  assert.match(text(f),/Verified · live message tracking/);
  h.status.loginState='unverified';await click(f,'Refresh streaming status');
  assert.doesNotMatch(text(f),/Verified · live message tracking/);assert.equal(match(f,'button','Revoke legacy streaming consent').disabled,true);
});
test("offline web history still expires with its native authorization window",async()=>{
  const f=fixture(),h=f.context({...A,loginMode:'web',loginState:'offline'});h.status.loginMode='web';h.status.verified=false;h.status.loginState='offline';
  await f.api.renderReader(h.ctx);await typeId(f,'abc');h.responses.push(page([row(1,'leased web history')],{status:'offline'}));await latest(f);
  assert.match(text(f),/leased web history/);assert.equal(match(f,'button','Allow legacy streaming').disabled,true);
  f.tick(30001);assert.doesNotMatch(text(f),/leased web history/);
});
test("history rejects stale account authority and unverified original-page sessions",async()=>{
  for(const loginState of ['locked','mismatch','checking','mfa','expired','unavailable','unverified','signedOut','webUnknown']){
    const f=fixture(),h=f.context({...A,loginState,loginMode:loginState==='webUnknown'?'web':'native'});
    await f.api.renderReader(h.ctx);assert.equal(match(f,'input'),undefined);assert.deepEqual(h.calls,[]);
    assert.doesNotMatch(text(f),/account-A/);
    if(loginState==='webUnknown')assert.match(text(f),/Web sign-in is unverified/);
  }
});
test("offline history still requires each native read-only authorization window",async()=>{
  const f=fixture(),h=f.context({...A,loginState:'offline'});h.status.verified=false;h.status.loginState='offline';
  await f.api.renderReader(h.ctx);await typeId(f,'abc');h.responses.push(page([row(1,'leased offline body')],{status:'offline'}));await latest(f);
  assert.match(text(f),/leased offline body/);assert.match(text(f),/Cached · offline/);
  assert.equal(match(f,'button','Allow legacy streaming').disabled,true);
  f.tick(30001);assert.doesNotMatch(text(f),/leased offline body/);
});
test("a login-state change fences late private reader replies in the same epoch",async()=>{
  const f=fixture(),h=f.context(),slow=deferred();await f.api.renderReader(h.ctx);await typeId(f,'abc');
  h.responses.push(slow.promise);const pending=latest(f);h.ctx.server.loginState='mismatch';
  slow.resolve(page([row(1,'late body')]));await pending;assert.doesNotMatch(text(f),/late body/);
});
test("only approved literal text, roles and timestamp reach DOM; ready and HTTP hints do not remove cache labels",async()=>{
  const f=fixture(),h=f.context();await f.api.renderReader(h.ctx);await typeId(f,"abc");
  const r={...row(1,"<b>plain</b>"), role:"__proto__"};
  r.blocks.push({kind:"tool",text:"private tool output"},{kind:"unknown",html:"private raw HTML"},{kind:"new",text:"private new block"});
  h.responses.push(page([r],{status:"offline",code:200,ready:true,stream:[{text:"private stream"}]}));
  await latest(f);assert.deepEqual(bodyCalls(h),[["reader.open",{serverId:A.id,narratorId:"abc",manual:true}],["reader.view",scopeArgs(1)]]);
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
  assert.deepEqual(bodyCalls(h)[2],["reader.page",{...scopeArgs(1),beforeSeq:5}]);
  assert.equal(held.getBoundingClientRect().top,start);assert.equal(list.scrollTop,63);assert.equal(list.children.length,7);
  assert.deepEqual(list.children.slice(0,3).map(n=>n.children[1].textContent),["earliest","earlier sibling","edited overlap"]);
  assert.doesNotMatch(text(f),/tail five/);assert.match(text(f),/Child stream: child/);
  h.responses.push(page([row(2,"boundary")],{beforeSeq:3,anchorLost:true}));await older(f);
  assert.equal(bodyCalls(h)[3][1].beforeSeq,3);assert.equal(match(f,"button","Read earlier page").disabled,true);
  assert.match(text(f),/previous reading position/);assert.match(text(f),/cursor did not advance/);
});

test("a quick reopen never waits for, or shares, a retiring handle",async()=>{
  const f=fixture(), h=f.context(), first=deferred(), entered=deferred(), release=deferred(), bridge=h.ctx.call;
  h.ctx.call=async(op,args)=>{
    if(op==="reader.release" && args.paneHandle===1){h.calls.push([op,structuredClone(args)]);return release.promise;}
    if(op==="reader.view" && args.paneHandle===1)entered.resolve();
    return bridge(op,args);
  };
  await f.api.renderReader(h.ctx);await typeId(f,"abc");h.responses.push(first.promise);const old=latest(f);await entered.promise;
  await typeId(f,"other");await typeId(f,"abc");h.responses.push(page([row(9,"new reply")]));await latest(f);
  assert.deepEqual(bodyCalls(h).slice(1),[["reader.view",scopeArgs(1)],["reader.release",scopeArgs(1)],
    ["reader.open",{serverId:A.id,narratorId:"abc",manual:true}],["reader.view",scopeArgs(2)]]);
  first.resolve(page([row(2,"old reply")]));release.resolve();await old;
  assert.match(text(f),/new reply/);assert.doesNotMatch(text(f),/old reply/);
  h.dispose();assert.deepEqual(bodyCalls(h).at(-1),["reader.release",scopeArgs(2)]);
});

test("a stale open reply releases only its own handle and never starts a read",async()=>{
  const f=fixture(), h=f.context(), slow=deferred();
  h.opens.push(slow.promise);
  await f.api.renderReader(h.ctx);await typeId(f,"abc");const prior=latest(f);
  await typeId(f,"xyz");h.responses.push(page([row(4,"new scope", "xyz")]));await latest(f);
  slow.resolve({paneHandle:41,preview:page([row(2,"late preview")])});await prior;
  assert.deepEqual(bodyCalls(h).slice(2),[["reader.view",scopeArgs(1,"xyz")],["reader.release",scopeArgs(41)]]);
  assert.match(text(f),/new scope/);assert.doesNotMatch(text(f),/late preview/);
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
  assert.deepEqual(bodyCalls(h).at(-1),["reader.release",scopeArgs(1)]);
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
  assert.deepEqual(bodyCalls(h).map(c=>c[0]),["reader.open","reader.view","reader.page","reader.page","reader.release"]);
  h.responses.push(page([row(9,"new grant")],{confirmedAt:SECOND+2}));await latest(f);
  assert.deepEqual(bodyCalls(h).at(-2),["reader.open",{serverId:A.id,narratorId:"abc",manual:false}]);
  assert.deepEqual(bodyCalls(h).at(-1),["reader.view",scopeArgs(2)]);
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

test("explicit local preview starts no ordinary read and reuses its handle on refresh",async()=>{
  const f=fixture(),h=f.context();
  h.opens.push({paneHandle:7,preview:page([row(5,"local preview")],{status:"offline",beforeSeq:5})});
  await f.api.renderReader(h.ctx);await typeId(f,"abc");await click(f,"Preview local cache");
  assert.deepEqual(bodyCalls(h),[["reader.open",{serverId:A.id,narratorId:"abc",manual:true}]]);
  assert.match(text(f),/local preview/);
  h.responses.push(page([row(6,"local updated")],{status:"offline"}));await click(f,"Preview local cache");
  assert.deepEqual(bodyCalls(h).at(-1),["reader.preview",scopeArgs(7)]);
  assert.match(text(f),/local updated/);assert.doesNotMatch(text(f),/local preview/);
  h.responses.push(page([row(7,"requested online")],{source:"online"}));await latest(f);
  assert.deepEqual(bodyCalls(h).at(-1),["reader.view",scopeArgs(7)]);
  assert.match(text(f),/Read-only snapshot · verified/);
  assert.equal(h.calls.filter(([op])=>op==="reader.recent").length,2);
});

test("only an owned, caught-up online tail is presented as live message tracking",async()=>{
  const f=fixture(),h=f.context();await f.api.renderReader(h.ctx);await typeId(f,"abc");
  const online={source:"online",tracking:"messages",gap:false};
  for(const props of [{...online,gap:true},{...online,gap:undefined},{...online,source:"cache"},
    {...online,status:"offline"},{...online,tracking:"awaitingAck"},online]) {
    h.responses.push(page([row(7,"text")],{beforeSeq:4,...props}));await latest(f);
    assert.equal(text(f).includes("Verified · live message tracking"),props===online);
  }
  h.responses.push(page([row(3,"older")],online));await older(f);
  assert.doesNotMatch(text(f),/Verified · live message tracking/);
  assert.equal(bodyCalls(h).filter(([op])=>op==="reader.open").length,1);
  const g=fixture(),none=g.context();none.opens.push({paneHandle:null,preview:page([row(1,"cached only")],{status:"offline",...online})});
  await g.api.renderReader(none.ctx);await typeId(g,"abc");await latest(g);
  assert.doesNotMatch(text(g),/Verified · live message tracking/);
  assert.deepEqual(bodyCalls(none).map(([op])=>op),["reader.open"]);
});

test("expired recent entries remain selectable; forgetting one or all only touches the scoped list",async()=>{
  const f=fixture(),h=f.context();h.recent.push(entry("abc"),entry("other",SECOND+10));
  await f.api.renderReader(h.ctx);
  assert.match(text(f),/Recent-view tracking until:/);assert.ok(match(f,"button","abc"));
  await click(f,"abc",false);assert.deepEqual(bodyCalls(h),[]);
  h.responses.push(page([row(2,"current reading")]));await click(f,"abc");
  assert.deepEqual(bodyCalls(h)[0],["reader.open",{serverId:A.id,narratorId:"abc",manual:true}]);
  await all(f.root).find(n=>n.attributes["aria-label"]==="Forget view of abc").fire("click");
  assert.deepEqual(bodyCalls(h).at(-1),["reader.forget",{serverId:A.id,narratorId:"abc"}]);
  assert.equal(match(f,"button","abc"),undefined);assert.match(text(f),/current reading/);
  await click(f,"Clear recent views");
  assert.deepEqual(bodyCalls(h).at(-1),["reader.forget",{serverId:A.id}]);
  assert.match(h.confirmations[0][1],/Cached message bodies will not be deleted/);
  assert.match(text(f),/No recent views/);assert.match(text(f),/current reading/);
});

test("only a scoped, authorized native notice starts a manual read at mount",async()=>{
  const f=fixture(),h=f.context(A,{noticeNarrator:"from_notice"});
  h.responses.push(page([row(5,"notice body","from_notice")]));await f.api.renderReader(h.ctx);
  assert.equal(match(f,"input").value,"from_notice");
  assert.deepEqual(bodyCalls(h),[["reader.open",{serverId:A.id,narratorId:"from_notice",manual:true}],
    ["reader.view",scopeArgs(1,"from_notice")]]);
  const g=fixture(),bad=g.context(B,{noticeNarrator:"https://example.invalid/"});await g.api.renderReader(bad.ctx);
  assert.deepEqual(bodyCalls(bad),[]);
});

test("legacy streaming is not automatic; native cancellation and verification gate the per-server action",async()=>{
  const f=fixture(),h=f.context(),bridge=h.ctx.call;let cancel=true;
  h.ctx.call=async(op,args)=>{
    if(op==="reader.streaming"&&cancel){h.calls.push([op,structuredClone(args)]);throw Object.assign(new Error(),{code:"cancelled"});}
    return bridge(op,args);
  };
  await f.api.renderReader(h.ctx);
  assert.match(text(f),/sign-in credential in the URL query/);assert.deepEqual(bodyCalls(h),[]);
  await click(f,"Allow legacy streaming",false);assert.deepEqual(bodyCalls(h),[]);
  await click(f,"Allow legacy streaming");assert.equal(h.status.legacySocketConsent,false);
  assert.equal(match(f,"button","Allow legacy streaming").disabled,false);
  cancel=false;await click(f,"Allow legacy streaming");assert.equal(h.status.legacySocketConsent,true);
  await typeId(f,"abc");h.responses.push(page([row(1,"live body")],{source:"online",tracking:"messages",gap:false}));await latest(f);
  assert.match(text(f),/Verified · live message tracking/);
  await click(f,"Revoke legacy streaming consent");assert.equal(h.status.legacySocketConsent,false);
  assert.doesNotMatch(text(f),/Verified · live message tracking/);assert.match(text(f),/live body/);
  assert.deepEqual(bodyCalls(h).filter(([op])=>op==="reader.streaming"),[["reader.streaming",{serverId:A.id,allow:true}],
    ["reader.streaming",{serverId:A.id,allow:true}],["reader.streaming",{serverId:A.id,allow:false}]]);
  const scoped=f.context(B);scoped.status.verified=false;await f.api.renderReader(scoped.ctx);
  assert.equal(match(f,"button","Allow legacy streaming").disabled,true);
  await click(f,"Allow legacy streaming");assert.deepEqual(bodyCalls(scoped),[]);
  scoped.status.verified=true;scoped.status.authEpoch++;
  await click(f,"Refresh streaming status");assert.equal(match(f,"button","Allow legacy streaming"),undefined);
});

test("asset index scopes usage and never offers an unimplemented rebuild",async()=>{
  const f=fixture(),h=f.context();h.responses.push(asset());await f.api.renderAssets(h.ctx);
  assert.deepEqual(h.calls,[["assets.usage",{serverId:A.id}]]);
  for(const label of ["12 items, 2 KiB","7 KiB","First screen only","other routes not verified","Not enabled","private messages"])assert.ok(text(f).includes(label));
  assert.equal(match(f,"button","Request index rebuild"),undefined);
  h.responses.push(asset({rebuildPending:true,current:"https://host.invalid/?ticket=private"}));await click(f,"Refresh usage");
  assert.deepEqual(h.calls.at(-1),["assets.usage",{serverId:A.id}]);assert.doesNotMatch(text(f),/private\b.*ticket|ticket=/);
  assert.match(text(f),/Not executed; can be cleared/);
  assert.ok(h.calls.every(([op])=>op!=="assets.rebuild"));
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

test('prepared unread shortcuts render authorized rows before refresh and never auto-open', async () => {
  const f=fixture(), h=f.context(), request=h.ctx.call, delayed=deferred();
  h.ctx.call=(op,args)=>op==='reader.recent'?{items:[],preparedUnread:['abc','abc']}:request(op,args);
  h.opens.push({paneHandle:42,preview:page([row(3,'warm body')],{source:'online'})});
  await f.api.renderReader(h.ctx);
  assert.deepEqual(bodyCalls(h),[]);
  assert.equal(all(f.root).filter(n=>n.tagName==='button'&&n.textContent==='abc').length,1);
  await click(f,'abc',false);assert.deepEqual(bodyCalls(h),[]);
  h.responses.push(delayed.promise);
  const pending=click(f,'abc');await new Promise(resolve=>setImmediate(resolve));
  assert.match(text(f),/warm body/);assert.deepEqual(bodyCalls(h).map(([op])=>op),['reader.open','reader.view']);
  delayed.resolve(page([row(4,'actual body')],{source:'online'}));await pending;
  assert.doesNotMatch(text(f),/warm body/);assert.match(text(f),/actual body/);
  assert.deepEqual(h.notifications,[]);h.dispose();
});

test('same-binding reader resume acquires a new nonmanual pane and never promotes a local preview',async()=>{
  const f=fixture(),seen=[],h=f.context(A,{resumeNarrator:'abc',onReaderTarget:id=>seen.push(id)});
  h.responses.push(page([row(7,'resumed')],{source:'online'}));
  await f.api.renderReader(h.ctx);
  assert.deepEqual(bodyCalls(h)[0],['reader.open',{serverId:A.id,narratorId:'abc',manual:false}]);
  assert.match(text(f),/resumed/);assert.equal(seen.at(-1),'abc');
  await typeId(f,'local');assert.equal(seen.at(-1),null);
  h.opens.push({paneHandle:3,preview:page([row(8,'local','local')],{status:'offline'})});
  await click(f,'Preview local cache');assert.equal(seen.at(-1),null);
  assert.equal(bodyCalls(h).at(-1)[0],'reader.open');h.dispose();
});

test('resume only revalidates the matching native account once, never a password or a changed identity',async()=>{
  for(const changed of [false,true]) {
    const f=fixture(),h=f.context(A,{resumeNarrator:'abc'}),call=h.ctx.call;
    h.status.verified=false;
    if(changed) h.status.authEpoch++;
    h.ctx.call=async(op,args)=>{
      if(op==='nativeRestore'){h.calls.push([op,args]);h.status.verified=true;return {status:'verified'};}
      return call(op,args);
    };
    h.responses.push(page([row(1,'fresh body')],{source:'online'}));
    await f.api.renderReader(h.ctx);
    assert.deepEqual(bodyCalls(h).map(([op])=>op),changed?[]:['nativeRestore','reader.open','reader.view']);
    assert.equal(text(f).includes('fresh body'), !changed);
    h.dispose();
  }
});
