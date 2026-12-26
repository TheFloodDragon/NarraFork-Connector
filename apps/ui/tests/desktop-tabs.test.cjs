'use strict';
const test=require('node:test'), assert=require('node:assert/strict');
require('../desktop-tabs.js');
class Element {
  constructor(d,tag){Object.assign(this,{ownerDocument:d,tag,children:[],attrs:{},listeners:{},text:''});}
  set textContent(v){this.text=String(v);this.children=[];}get textContent(){return this.text+this.children.map(c=>c.textContent).join('');}
  set innerHTML(_){throw new Error('Markup is never trusted');}
  append(...elements){this.children.push(...elements);}
  replaceChildren(...elements){this.children=elements;}
  contains(x){return x===this || this.children.some(c=>c.contains(x));}
  setAttribute(k,v){this.attrs[k]=String(v);}getAttribute(k){return this.attrs[k];}removeAttribute(k){delete this.attrs[k];}
  addEventListener(k,f){this.listeners[k]=f;}fire(k,e={}){return this.listeners[k]?.({preventDefault(){},...e});}
  focus(){this.ownerDocument.activeElement=this;}
  querySelectorAll(s){return this.children.flatMap(c=>[...(s==='[data-tab-key]' && c.attrs['data-tab-key'] || s==='[aria-selected="true"]' && c.attrs['aria-selected']==='true' ? [c]:[]),...c.querySelectorAll(s)]);}
  querySelector(s){return this.querySelectorAll(s)[0] || null;}
}
const k=n=>String(n).repeat(32), server={id:k(1),name:'Demo',selected:true,authEpoch:9};
const pane=(n,props={})=>({paneId:k(n),serverId:server.id,authEpoch:9,ready:true,mainTab:true,active:false,...props});
function fixture(panes){
  const win={listeners:{},addEventListener(k,f){this.listeners[k]=f;}}, d={defaultView:win,hidden:false,focused:true,hasFocus(){return this.focused;},createElement(tag){return new Element(this,tag);}}, root=d.createElement('nav');
  const calls=[],ctx={native:true,t:(_,en)=>en,panes,servers:[server],root,call:async(op,args)=>{calls.push([op,args]);},refresh:async()=>{},onError:e=>{throw e;}};
  const draw=()=>globalThis.NFDesktopTabs.render(ctx),pick=key=>root.querySelectorAll('[data-tab-key]').find(x=>x.attrs['data-tab-key']===key);
  draw();return {ctx,calls,draw,pick,root,win,doc:d};
}
test('trusted tab row projects only main native panes and preserves manager, focus and close commands',async()=>{
  const h=fixture([pane(2,{active:true}),pane(3),pane(4,{detached:true,mainTab:false}),pane(5,{mainTab:false})]);
  assert.equal(h.pick(k(2)).attrs['aria-selected'],'true');assert.equal(h.pick(k(2)).textContent,'Demo (1/2)');assert.equal(h.pick(k(3)).textContent,'Demo (2/2)');assert.equal(h.pick(k(4)),undefined);
  await h.pick(k(3)).fire('click');await h.pick('detach').fire('click');await h.pick('close').fire('click');await h.pick('manager').fire('click');
  assert.deepEqual(h.calls,[['focusPane',{paneId:k(3)}],['detachPane',{paneId:k(2)}],['closePane',{paneId:k(2)}],['focusManager',{}]]);
  assert.equal(h.root.getAttribute('data-remote'),'true');h.pick('manager').fire('keydown',{key:'End'});assert.equal(h.doc.activeElement,h.pick(k(3)));
  assert.equal(h.pick(k(3)).tabIndex,0);assert.equal(h.pick(k(2)).tabIndex,-1);
  assert.equal(h.pick(k(2)).attrs['aria-selected'],'true');
  h.pick(k(3)).fire('keydown',{key:'Home'});assert.equal(h.doc.activeElement,h.pick('manager'));
});
test('late or failed identities never reveal a name; a stale button cannot operate on another tab',async()=>{
  const panes=[pane(2,{active:true,authEpoch:4,failed:true})],h=fixture(panes);assert.doesNotMatch(h.root.textContent,/Demo/);assert.equal(h.pick('detach').disabled,true);
  const closing=h.pick('close');h.ctx.panes=[];h.draw();assert.equal(h.root.getAttribute('data-remote'),'false');assert.equal(h.root.textContent,'Manager');
  h.ctx.panes=panes;h.draw();await closing.fire('click');assert.deepEqual(h.calls,[]);
  h.ctx.native=false;h.draw();assert.equal(h.root.hidden,true);
});
test('native invalidation refreshes visible tabs without discarding them while hidden',async()=>{
  const h=fixture([pane(2)]);let reads=0;h.ctx.refresh=async()=>{reads++;};await h.win.listeners['connector:tabs-changed']();assert.equal(reads,1);
  h.doc.hidden=true;await h.win.listeners['connector:tabs-changed']();assert.equal(reads,1);assert.equal(h.pick(k(2)).textContent,'Demo');
});
test('closing the last active tab restores focus to the manager',()=>{
  const h=fixture([pane(2,{active:true})]);h.pick('close').focus();h.ctx.panes=[];h.draw();
  assert.equal(h.doc.activeElement,h.pick('manager'));assert.equal(h.pick('manager').getAttribute('aria-selected'),'true');
});
test('host selection does not pull focus back from the native page',()=>{
  const h=fixture([pane(2)]), manager=h.pick('manager');manager.focus();
  h.doc.focused=false;h.ctx.panes=[pane(2,{active:true})];h.draw();
  assert.equal(h.doc.activeElement,manager);assert.equal(h.pick(k(2)).tabIndex,0);
});
