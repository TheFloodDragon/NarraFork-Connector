'use strict';
const test=require('node:test'),assert=require('node:assert/strict'),vm=require('node:vm'),fs=require('node:fs');
const model=require('../model.js');
const script=fs.readFileSync(require.resolve('../account.js'),'utf8');
const workbench=fs.readFileSync(require.resolve('../workbench.js'),'utf8');
const A='a'.repeat(32),B='b'.repeat(32),PROFILE='f'.repeat(32);
const server={id:A,name:'Fixture',url:'https://fixture.invalid/nf/',authEpoch:4,userId:'account-id-not-a-username',selected:true,cleanup:null,loginMode:'web',loginState:'verified',verifiedAt:1700000000000};
const metadata=(patch={})=>({serverId:A,authEpoch:4,profile:PROFILE,credentialSource:'webViewSession',savedCredentialsSource:null,credentialsSaved:false,startupAutoLogin:true,startupEligible:false,startupAttempted:false,webEnabled:true,nativeEnabled:true,...patch});
const saved=(patch={})=>metadata({savedCredentialsSource:'nativePassword',credentialsSaved:true,...patch});
const deferred=()=>{let resolve;const promise=new Promise(r=>{resolve=r;});return {resolve,promise};};
class Element {
  constructor(doc,tag){Object.assign(this,{ownerDocument:doc,tagName:tag.toUpperCase(),parentNode:null,children:[],listeners:new Map(),attributes:new Map(),text:'',value:'',checked:false,disabled:false,hidden:false});}
  set innerHTML(_){assert.fail('account rendering must never parse markup');}
  set textContent(v){this.replaceChildren();this.text=String(v);}
  get textContent(){return this.text+this.children.map(c=>c.textContent).join('');}
  append(...nodes){for(const n of nodes){n.remove();n.parentNode=this;this.children.push(n);}}
  replaceChildren(...nodes){for(const n of this.children)n.parentNode=null;this.children=[];this.text='';this.append(...nodes);}
  remove(){if(this.parentNode)this.parentNode.children=this.parentNode.children.filter(n=>n!==this);this.parentNode=null;}
  contains(node){return this===node||this.children.some(n=>n.contains(node));}
  setAttribute(k,v){this.attributes.set(k,String(v));}
  getAttribute(k){return this.attributes.get(k);}
  addEventListener(k,f){this.listeners.set(k,[...(this.listeners.get(k)||[]),f]);}
  querySelector(selector){return all(this).find(n=>'#'+n.id===selector)||null;}
  focus(){this.ownerDocument.activeElement=this;}
  async fire(type){if(this.disabled)return;await Promise.all((this.listeners.get(type)||[]).map(f=>f({target:this,preventDefault(){}})));}
}
const all=root=>[root,...root.children.flatMap(all)];
const byId=(h,id)=>h.root.querySelector('#'+id);
const toggle=h=>{const n=byId(h,'account-startup-auto-login');assert.ok(n,'missing startup switch');return n;};
async function change(h,value){const n=toggle(h);n.checked=value;await n.fire('change');}
function fixture(responses=[],props={}) {
  const listeners=new Map(),doc={hidden:false,createElement(tag){return new Element(this,tag);},
    addEventListener(k,f){listeners.set(k,[...(listeners.get(k)||[]),f]);},
    removeEventListener(k,f){listeners.set(k,(listeners.get(k)||[]).filter(fn=>fn!==f));},
    async fire(k){await Promise.all((listeners.get(k)||[]).map(f=>f()));}};
  const root=doc.createElement('main'),header=doc.createElement('h1');header.textContent='Manager header';root.append(header);
  const calls=[],notices=[],cleanups=[],sandbox={};let alive=true;
  for(const k of ['fetch','XMLHttpRequest','WebSocket','localStorage','sessionStorage','indexedDB'])Object.defineProperty(sandbox,k,{get(){assert.fail('Manager cannot read credentials via '+k);}});
  vm.runInNewContext(script,sandbox);
  const ctx={root,model,native:true,server:{...server},current:()=>alive,t:(_,en)=>en,notify:(...message)=>notices.push(message),onDispose:f=>cleanups.push(f),
    error:e=>e?.code==='invalidCoreReply'?'Invalid native response':'Host unavailable',
    call:async(op,args)=>{calls.push([op,args]);assert.ok(responses.length,'unexpected '+op);const response=responses.shift();if(response instanceof Error)throw response;return response;},...props};
  return {root,doc,ctx,calls,notices,responses,render:()=>sandbox.NFAccount.renderAccount(ctx),dispose(){alive=false;cleanups.splice(0).forEach(f=>f());}};
}

test('account IPC exposes only scoped metadata and one boolean preference; startup and all secrets stay native',async()=>{
  const calls=[],client=model.client(async(_,body)=>{calls.push(body.request);return {ok:true,data:body.request.op==='nativeSyncWeb'?{status:'syncing'}:metadata(body.request.op==='account.configure'?{startupAutoLogin:body.request.startupAutoLogin}:{})};});
  const safe=await client('account.get',{serverId:A});assert.equal('profile' in safe,false);
  await client('account.configure',{serverId:A,authEpoch:4,startupAutoLogin:false});await client('nativeSyncWeb',{serverId:A});
  for(const [op,args] of [
    ['account.get',{}],['account.get',{serverId:A,authEpoch:4}],['account.configure',{serverId:A,authEpoch:4}],
    ['account.configure',{serverId:A,startupAutoLogin:true}],['account.configure',{serverId:A,authEpoch:0,startupAutoLogin:true}],
    ['account.configure',{serverId:A,authEpoch:'4',startupAutoLogin:true}],['account.configure',{serverId:A,authEpoch:4,startupAutoLogin:'true'}],
    ['account.configure',{serverId:A,authEpoch:4,startupAutoLogin:true,password:'secret'}],['account.configure',{serverId:A,authEpoch:4,startupAutoLogin:true,credentialsSaved:true}],
    ['account.startup',{serverId:A,authEpoch:4}],['account.saved',{serverId:A}],['nativeSyncWeb',{}],['nativeSyncWeb',{serverId:A,token:'secret'}],
    ['nativeSyncWeb',{serverId:A,url:'https://other.invalid/'}],['nativeSyncWeb',{serverId:A,profile:PROFILE}],['nativeSyncWeb',{serverId:A,authEpoch:4}]
  ])await assert.rejects(client(op,args));
  assert.deepEqual(calls,[{op:'account.get',serverId:A},{op:'account.configure',serverId:A,authEpoch:4,startupAutoLogin:false},{op:'nativeSyncWeb',serverId:A}]);
  await assert.rejects(model.client(null)('account.get',{serverId:A}),{code:'preview'});
});
test('account projection never touches profile, usernames, passwords, tokens or host extensions',()=>{
  const raw=saved(),expected={...raw};delete expected.profile;
  for(const key of ['profile','username','password','token','privatePath','credentials'])Object.defineProperty(raw,key,{get(){assert.fail('Do not read '+key);}});
  assert.deepEqual(model.accountMetadata(raw),expected);
  for(const source of [null,'nativePassword','savedPassword','savedSession','webViewSession'])assert.equal(model.accountMetadata(metadata({credentialSource:source})).credentialSource,source);
});
test('account projections reject incomplete, contradictory and cross-binding replies instead of inventing a default',async()=>{
  for(const patch of [{serverId:'remote'},{authEpoch:0},{authEpoch:2**53},{credentialSource:'webUnknown'},
    {credentialsSaved:true},{savedCredentialsSource:'nativePassword'},{savedCredentialsSource:'webViewSession'},{startupAutoLogin:undefined},
    {startupAutoLogin:'true'},{startupEligible:1},{startupAttempted:null},{webEnabled:'true'},{nativeEnabled:undefined}])assert.throws(()=>model.accountMetadata(metadata(patch)),{code:'invalidCoreReply'});
  for(const [op,args,patch] of [['account.get',{serverId:A},{serverId:B}],['account.configure',{serverId:A,authEpoch:4,startupAutoLogin:true},{authEpoch:5}]]) {
    await assert.rejects(model.client(async()=>({ok:true,data:metadata(patch)}))(op,args),{code:'invalidCoreReply'});
  }
});
test('account UI shows the pair status and native provenance without a secret field or automatic login call',async()=>{
  const h=fixture([metadata({username:'private-user',password:'private-password',token:'private-token',path:'private-path'})]);await h.render();
  assert.deepEqual(JSON.parse(JSON.stringify(h.calls)),[['account.get',{serverId:A}]]);
  assert.match(h.root.textContent,/Trusted original-page session · native \/me/);
  assert.match(h.root.textContent,/No complete pair saved/);assert.match(h.root.textContent,/so automatic sign-in will not run/);
  assert.match(h.root.textContent,/first confirmation.*native dialog/);assert.match(h.root.textContent,/narrafork_token candidate.*independently verifies/);
  assert.match(h.root.textContent,/not sign-in grants/);assert.match(h.root.textContent,/system credentials, cookies and web storage/);
  assert.doesNotMatch(h.root.textContent,/private-user|private-password|private-token|private-path|account-id-not-a-username|ffffffff/);
  assert.equal(all(h.root).filter(n=>n.tagName==='INPUT').length,1);assert.equal(toggle(h).type,'checkbox');assert.equal(toggle(h).checked,true);
  assert.equal(toggle(h).getAttribute('role'),'switch');assert.equal(toggle(h).getAttribute('aria-checked'),'true');
  assert.ok(all(h.root).some(n=>n.tagName==='LABEL'&&n.htmlFor===toggle(h).id));assert.equal(h.notices.length,0);
});
test('preview, locked, mismatched and clearing accounts never read credential metadata',async()=>{
  for(const props of [{native:false},{server:null},{server:{...server,loginState:'locked'}},{server:{...server,loginState:'mismatch'}},{server:{...server,cleanup:'logout'}}]){
    const h=fixture([],props);await h.render();assert.deepEqual(h.calls,[]);assert.equal(byId(h,'account-startup-auto-login'),null);assert.doesNotMatch(h.root.textContent,/Trusted original-page session/);
  }
});
test('failed or wrong-account metadata reads never fabricate saved credentials or an enabled preference',async()=>{
  for(const response of [new Error('do not display'),metadata({serverId:B}),metadata({authEpoch:5}),metadata({startupAutoLogin:undefined})]){
    const h=fixture([response]);await h.render();assert.equal(byId(h,'account-startup-auto-login'),null);assert.doesNotMatch(h.root.textContent,/do not display|Complete pair saved|Enabled, but/);
    assert.match(h.root.textContent,/Host unavailable|Invalid native response/);
  }
});
test('a startup preference change writes only the current epoch and does not save credentials or attempt sign-in',async()=>{
  const h=fixture([saved({startupAutoLogin:true,startupEligible:true}),saved({startupAutoLogin:false,startupEligible:false})]);await h.render();
  await change(h,false);
  assert.deepEqual(JSON.parse(JSON.stringify(h.calls)),[['account.get',{serverId:A}],['account.configure',{serverId:A,authEpoch:4,startupAutoLogin:false}]]);
  assert.equal(toggle(h).checked,false);assert.equal(toggle(h).getAttribute('aria-checked'),'false');assert.equal(h.doc.activeElement,toggle(h));
  assert.match(h.root.textContent,/Startup sign-in is disabled/);assert.match(h.root.textContent,/Complete pair saved/);assert.equal(h.notices.length,1);
  await change(h,false);assert.equal(h.calls.length,2);
});
test('an explicit false remains false when a later metadata read reports newly saved credentials',async()=>{
  const h=fixture([metadata({startupAutoLogin:false}),saved({startupAutoLogin:false})]);await h.render();
  assert.equal(toggle(h).checked,false);await byId(h,'account-reload').fire('click');
  assert.equal(toggle(h).checked,false);assert.match(h.root.textContent,/Complete pair saved/);
  assert.deepEqual(h.calls.map(([op])=>op),['account.get','account.get']);assert.equal(h.notices.length,0);
});
test('startup eligibility and an already consumed attempt are facts, not a claim of successful sign-in',async()=>{
  const h=fixture([saved({startupEligible:false,startupAttempted:true})],{server:{...server,loginState:'mfa'}});await h.render();
  assert.match(h.root.textContent,/Attempt consumed; no automatic retry/);assert.match(h.root.textContent,/Check the current sign-in state/);
  assert.doesNotMatch(h.root.textContent,/Signed in · verified|sign-in succeeded/);assert.equal(h.calls.length,1);
});
test('a failed or contradictory startup write rolls back the switch with no success or automatic retry',async()=>{
  for(const response of [new Error('private-error'),saved({startupAutoLogin:true}),saved({startupAutoLogin:false,authEpoch:5})]){
    const h=fixture([saved(),response]);await h.render();await change(h,false);
    assert.equal(toggle(h).checked,true);assert.equal(toggle(h).disabled,false);assert.equal(toggle(h).getAttribute('aria-checked'),'true');
    assert.match(h.root.textContent,/Host unavailable|Invalid native response/);assert.doesNotMatch(h.root.textContent,/private-error/);assert.equal(h.notices.length,0);assert.equal(h.calls.length,2);
  }
});
test('in-flight startup writes cannot duplicate IPC or change a new server binding',async()=>{
  const slow=deferred(),h=fixture([saved(),slow.promise]);await h.render();const old=toggle(h),saving=change(h,false);
  await change(h,false);await byId(h,'account-reload').fire('click');assert.equal(h.calls.length,2);
  h.ctx.server={...server,authEpoch:5};slow.resolve(saved({startupAutoLogin:false}));await saving;
  assert.equal(h.root.textContent,'Manager header');assert.equal(h.notices.length,0);
  old.disabled=false;await old.fire('change');assert.equal(h.calls.length,2);
});
test('late credential reads cannot survive navigation, replacement, cleanup, lock or a hidden document',async()=>{
  for(const retire of [h=>h.dispose(),h=>{h.ctx.server={...server,id:B};},h=>{h.ctx.server={...server,cleanup:'logout'};},h=>{h.ctx.server={...server,loginState:'locked'};},h=>{h.doc.hidden=true;}]){
    const slow=deferred(),h=fixture([slow.promise]),loading=h.render();retire(h);slow.resolve(saved());await loading;
    assert.equal(byId(h,'account-startup-auto-login'),null);assert.doesNotMatch(h.root.textContent,/Complete pair saved/);assert.equal(h.notices.length,0);
  }
});
test('a remount retires the old metadata read and stale controls before the newer reply appears',async()=>{
  const slow=deferred(),h=fixture([slow.promise,metadata({startupAutoLogin:false})]);const loading=h.render();await h.render();
  slow.resolve(saved());await loading;assert.equal(toggle(h).checked,false);assert.equal(all(h.root).filter(n=>n.id==='account-reload').length,1);
  assert.doesNotMatch(h.root.textContent,/Complete pair saved/);
});
test('visibility clears account facts, fences a pending write, and rereads once without replaying the mutation',async()=>{
  const slow=deferred(),h=fixture([saved(),slow.promise,saved({startupAutoLogin:false})]);await h.render();const saving=change(h,false);
  h.doc.hidden=true;await h.doc.fire('visibilitychange');assert.equal(byId(h,'account-startup-auto-login'),null);
  slow.resolve(saved({startupAutoLogin:false}));await saving;assert.equal(h.notices.length,0);
  h.doc.hidden=false;await h.doc.fire('visibilitychange');assert.equal(toggle(h).checked,false);
  assert.deepEqual(h.calls.map(([op])=>op),['account.get','account.configure','account.get']);
  h.dispose();await h.doc.fire('visibilitychange');assert.equal(h.calls.length,3);
});
test('actual workbench web sync distinguishes scheduling and missing-page hints from verified sign-in',async()=>{
  const begin=workbench.indexOf('  async function authAction('),end=workbench.indexOf('  async function diagnosticsDialog(',begin);assert.ok(begin>=0&&end>begin);
  for(const status of ['syncing','originalSite','verified']){
    const calls=[],notices=[],state={standalone:false},sandbox={state,actionBusy:false,document:{hidden:false},selected:()=>server,managedReady:()=>true,
      call:async(op,args)=>{calls.push([op,args]);return {status};},refresh:async()=>{},syncHostedRegistry:async()=>{},warn:()=>assert.fail('unexpected warning'),mfaDialog:()=>assert.fail('unexpected MFA'),notify:(...text)=>notices.push(text)};
    const action=vm.runInNewContext('(()=>{'+workbench.slice(begin,end)+'return authAction;})()',sandbox);await action('nativeSyncWeb',server);
    assert.deepEqual(JSON.parse(JSON.stringify(calls)),[['nativeSyncWeb',{serverId:A}]]);assert.equal(notices.length,1);
    if(status==='syncing'){assert.match(notices[0][1],/scheduled; sign-in is not yet confirmed/);assert.doesNotMatch(notices[0][1],/host verified/);}
    if(status==='originalSite')assert.match(notices[0][1],/Open this server’s original page and sign in before retrying/);
    if(status==='verified')assert.match(notices[0][1],/host verified/);
    sandbox.selected=()=>({...server,authEpoch:5});await action('nativeSyncWeb',server);assert.equal(calls.length,1);
  }
});
test('native account-change notifications carry no authority or data and reload the current native snapshots',()=>{
  const binding=workbench.split('\n').find(line=>line.includes("window.addEventListener('connector:account-changed'"));assert.ok(binding);
  const handlers=new Map(),state={accountRevision:0};let reads=0;
  vm.runInNewContext(binding,{state,window:{addEventListener:(type,handler)=>handlers.set(type,handler)},refresh:()=>{reads++;}});
  handlers.get('connector:account-changed')({get detail(){assert.fail('Do not trust event data');}});
  assert.equal(state.accountRevision,1);assert.equal(reads,1);
  const index=fs.readFileSync(require.resolve('../index.html'),'utf8');assert.ok(index.indexOf('src="account.js"')>0&&index.indexOf('src="account.js"')<index.indexOf('src="workbench.js"'));
});
