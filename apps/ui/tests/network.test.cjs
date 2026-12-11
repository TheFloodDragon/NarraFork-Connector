'use strict';
const test=require('node:test'),assert=require('node:assert/strict');
const model=require('../model.js');
require('../network.js');
const {renderNetwork}=globalThis.NFNetwork;
class Element {
  constructor(doc,tag){this.ownerDocument=doc;this.tagName=tag.toUpperCase();this.children=[];this.parentNode=null;this.listeners=new Map();this.attributes=new Map();this.text=this.value='';this.disabled=this.hidden=false;}
  set innerHTML(_){assert.fail('network settings must not inject markup');}
  set textContent(value){this.replaceChildren();this.text=String(value);}
  get textContent(){return this.text+this.children.map(c=>c.textContent).join('');}
  append(...nodes){for(const n of nodes){if(n.parentNode)n.parentNode.children=n.parentNode.children.filter(c=>c!==n);n.parentNode=this;this.children.push(n);}}
  replaceChildren(...nodes){for(const n of this.children)n.parentNode=null;this.children=[];this.text='';this.append(...nodes);}
  setAttribute(k,v){this.attributes.set(k,String(v));}
  getAttribute(k){return this.attributes.get(k);}
  addEventListener(type,fn){this.listeners.set(type,[...(this.listeners.get(type)||[]),fn]);}
  focus(){this.ownerDocument.activeElement=this;}
  querySelector(selector){return all(this).find(n=>`#${n.id}`===selector)||null;}
  async fire(type){if(this.disabled)return;await Promise.all((this.listeners.get(type)||[]).map(fn=>fn({target:this,preventDefault(){}})));}
}
const all=root=>[root,...root.children.flatMap(all)];
const byId=(h,id)=>{const node=all(h.root).find(n=>n.id===id);assert.ok(node,`missing ${id}`);return node;};
const direct={mode:'direct'},http={mode:'http',host:'proxy.example.org',port:8080};
const status=(proxy=direct,activeProxy=proxy)=>({proxy,activeProxy,restartRequired:JSON.stringify(proxy)!==JSON.stringify(activeProxy)});
const pending=()=>{let resolve;const promise=new Promise(r=>{resolve=r;});return {resolve,promise};};
function fixture(responses=[],props={}){
  const doc={createElement(tag){return new Element(this,tag);}},root=doc.createElement('main');
  let alive=true;const calls=[],notices=[],disposers=[];
  const ctx={root,model,native:true,t:(_,en)=>en,current:()=>alive,onDispose:f=>disposers.push(f),notify:(...text)=>notices.push(text),error:e=>e?.code==='invalidCoreReply'?'Invalid native response':'Host unavailable',
    call:async(op,args)=>{calls.push([op,args]);assert.ok(responses.length,`unexpected ${op}`);const response=responses.shift();if(response instanceof Error)throw response;return response;},...props};
  return {ctx,root,calls,notices,responses,dispose(){alive=false;disposers.forEach(f=>f());root.replaceChildren();}};
}
const submit=h=>all(h.root).find(n=>n.tagName==='FORM').fire('submit');

test('preview cannot read or save a proxy, and failed loads never invent a direct state',async()=>{
  const h=fixture([],{native:false});await renderNetwork(h.ctx);assert.deepEqual(h.calls,[]);assert.match(h.root.textContent,/Browser preview/);assert.equal(all(h.root).filter(n=>n.tagName==='FORM').length,0);
  const failed=fixture([new Error('private detail')]);await renderNetwork(failed.ctx);assert.match(failed.root.textContent,/Host unavailable/);assert.doesNotMatch(failed.root.textContent,/Currently active|private detail/);assert.equal(all(failed.root).filter(n=>n.tagName==='INPUT').length,0);
});
test('labelled form submits a proxy, then shows saved and active routes separately',async()=>{
  const socks={mode:'socks5',host:'::1',port:1080},h=fixture([status(),status(socks,direct)]);await renderNetwork(h.ctx);
  assert.equal(byId(h,'network-host').disabled,true);
  for(const id of ['network-mode','network-host','network-port'])assert.ok(all(h.root).some(n=>n.tagName==='LABEL'&&n.htmlFor===id));
  const mode=byId(h,'network-mode');mode.value='socks5';await mode.fire('change');
  assert.equal(byId(h,'network-host').disabled,false);byId(h,'network-host').value='[::1]';byId(h,'network-port').value='1080';await submit(h);
  assert.deepEqual(h.calls,[['network.get',undefined],['network.set',{proxy:socks}]]);
  const facts=all(h.root).filter(n=>n.tagName==='DD').map(n=>n.textContent);assert.deepEqual(facts,['Direct','SOCKS5 · [::1]:1080']);
  assert.match(byId(h,'network-status').textContent,/Restart the app/);assert.equal(byId(h,'network-status').getAttribute('role'),'status');assert.equal(h.notices.length,1);
  assert.equal(h.root.ownerDocument.activeElement,byId(h,'network-save'));
});
test('direct mode discards stale manual fields and saves only the direct DTO',async()=>{
  const h=fixture([status(http),status(direct,http)]);await renderNetwork(h.ctx);
  const username=byId(h,'network-username'),password=byId(h,'network-password');
  username.value='fixture';password.value='fixture-secret';
  byId(h,'network-host').value='invalid --flag';byId(h,'network-port').value='0';const mode=byId(h,'network-mode');mode.value='direct';await mode.fire('change');await submit(h);
  assert.deepEqual(h.calls[1],['network.set',{proxy:direct}]);assert.equal(byId(h,'network-host').disabled,true);
  assert.equal(username.value,'');assert.equal(password.value,'');
  assert.match(byId(h,'network-status').textContent,/Restart the app/);
});
test('credentials stay blank on load and can be kept, replaced, or removed',async()=>{
  const configured={...http,hasCredentials:true};
  const unchanged=status(configured),staged={...unchanged,restartRequired:true};
  const h=fixture([unchanged,unchanged,staged,status(http,configured)]);
  await renderNetwork(h.ctx);
  for(const id of ['network-username','network-password','network-remove-credentials'])assert.ok(all(h.root).some(n=>n.tagName==='LABEL'&&n.htmlFor===id));
  assert.match(h.root.textContent,/Credentials configured/);
  assert.equal(byId(h,'network-password').type,'password');
  assert.equal(byId(h,'network-username').value,'');assert.equal(byId(h,'network-password').value,'');
  await submit(h);
  assert.deepEqual(h.calls[1],['network.set',{proxy:http}]);
  const credentials={username:'fixture-user',password:'fixture-password'};
  byId(h,'network-username').value=credentials.username;
  byId(h,'network-password').value=credentials.password;
  await submit(h);
  assert.deepEqual(h.calls[2],['network.set',{proxy:http,credentials}]);
  assert.match(byId(h,'network-status').textContent,/Restart the app/);
  assert.doesNotMatch(h.root.textContent,/fixture-user|fixture-password/);
  assert.equal(byId(h,'network-username').value,'');assert.equal(byId(h,'network-password').value,'');
  const remove=byId(h,'network-remove-credentials');
  remove.checked=true;await remove.fire('change');
  assert.equal(byId(h,'network-password').disabled,true);
  await submit(h);
  assert.deepEqual(h.calls[3],['network.set',{proxy:http,credentials:null}]);
  assert.equal(h.root.querySelector('#network-remove-credentials'),null);
});
test('malformed proxy inputs are rejected before host IPC and keep the form editable',async()=>{
  const h=fixture([status()]);await renderNetwork(h.ctx);const mode=byId(h,'network-mode');mode.value='http';await mode.fire('change');
  for(const [host,port] of [['proxy','0'],['proxy','65536'],['proxy','1e3'],['proxy;direct://','80'],['user@proxy','80']]){
    byId(h,'network-host').value=host;byId(h,'network-port').value=port;await submit(h);
    assert.equal(h.calls.length,1);assert.equal(byId(h,'network-save').disabled,false);assert.match(h.root.textContent,/Check the proxy mode/);
  }
  byId(h,'network-host').value='proxy';byId(h,'network-port').value='80';
  for(const [username,password] of [['user',''],['','password'],['user:realm','password'],['user','界'.repeat(86)]]){
    byId(h,'network-username').value=username;byId(h,'network-password').value=password;await submit(h);
    assert.equal(h.calls.length,1);assert.match(h.root.textContent,/Enter a username and password/);
  }
});
test('save failures retain the active state and edited values without a success notice',async()=>{
  const h=fixture([status(),new Error('do not display')]);await renderNetwork(h.ctx);const mode=byId(h,'network-mode');mode.value='http';await mode.fire('change');
  byId(h,'network-host').value=http.host;byId(h,'network-port').value=String(http.port);await submit(h);
  assert.equal(byId(h,'network-host').value,http.host);assert.match(h.root.textContent,/Host unavailable/);assert.doesNotMatch(h.root.textContent,/do not display|Restart the app to apply/);assert.equal(h.notices.length,0);assert.equal(byId(h,'network-save').disabled,false);
});
test('in-flight saves cannot duplicate IPC or render after navigation',async()=>{
  const deferred=pending(),h=fixture([status(),deferred.promise]);await renderNetwork(h.ctx);
  const saving=submit(h);await Promise.resolve();await submit(h);assert.equal(h.calls.length,2);assert.equal(byId(h,'network-mode').disabled,true);
  h.dispose();deferred.resolve(status(http,direct));await saving;assert.equal(h.root.textContent,'');assert.deepEqual(h.notices,[]);
});
test('a malformed response never becomes an active route; reload can recover',async()=>{
  const h=fixture([{...status(http),restartRequired:true},status(http)]);await renderNetwork(h.ctx);assert.match(h.root.textContent,/Invalid native response/);assert.doesNotMatch(h.root.textContent,/Currently active/);
  await all(h.root).find(n=>n.tagName==='BUTTON').fire('click');assert.match(h.root.textContent,/HTTP · proxy.example.org:8080/);assert.match(byId(h,'network-status').textContent,/saved configuration is active/);
});
