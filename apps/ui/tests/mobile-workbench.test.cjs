'use strict';
const test=require('node:test'),assert=require('node:assert/strict'),vm=require('node:vm'),fs=require('node:fs');
const M=require('../model.js'),source=fs.readFileSync(require.resolve('../workbench.js'),'utf8');
const A='a'.repeat(32),B='b'.repeat(32),X='1'.repeat(32),Y='2'.repeat(32);
const server=(id=A,props={})=>({id,name:id===A?'First NF':'Second NF',url:`https://fixture.invalid/${id}/`,authEpoch:2,
  userId:null,cleanup:null,selected:true,loginMode:'native',loginState:'unverified',verifiedAt:null,...props});
const pane=(id=X,props={})=>({paneId:id,serverId:A,authEpoch:2,slot:'left',ready:true,mainTab:true,active:false,...props});
const history=(screen,selected=null,tab='details')=>({screen,tab,selected});
const deferred=()=>{let resolve,reject;const promise=new Promise((yes,no)=>{resolve=yes;reject=no;});return {promise,resolve,reject};};
const settle=async()=>{for(let i=0;i<32;++i)await Promise.resolve();};
function section(from,to){const start=source.indexOf(from),end=source.indexOf(to,start);assert.ok(start>=0&&end>start,from);return source.slice(start,end);}
// Execute the actual source helpers with synthetic DOM/IPC adapters, not a browser or device acceptance run.
const mobileVariables=source.split('\n').find(line=>line.startsWith('  let mobileRefreshRead='));
assert.ok(mobileVariables);
const helpers=[mobileVariables,
  section('  function settingsScope(server) {','  function settingsViewFor(server) {'),
  section('  function navigateNative(','  async function ensureEdition('),
  section('  function serverSnapshot(','  async function refreshTabs('),
  section('  async function refresh(','  let takingNotice='),
  section('  function modal(','  function drawAppearance(')].join('\n');
class Events {
  constructor(){this.listeners=new Map();}
  addEventListener(kind,fn){const list=this.listeners.get(kind)||[];list.push(fn);this.listeners.set(kind,list);}
  fire(kind,event={}){return Promise.all((this.listeners.get(kind)||[]).map(fn=>fn({target:this,preventDefault(){},...event})));}
}
class Element extends Events {
  constructor(doc,tag,cls=''){super();Object.assign(this,{ownerDocument:doc,tag,children:[],attrs:{},parentNode:null,className:cls,
    dataset:{},style:{},open:false,disabled:false,value:'',scrollTop:0,text:''});this.classList={add(){},remove(){}};}
  get firstElementChild(){return this.children[0]||null;}
  get isConnected(){return this.ownerDocument.body.contains(this);}
  get textContent(){return this.text+this.children.map(n=>n.textContent||'').join('');}
  set textContent(value){this.text=String(value);this.replaceChildren();}
  append(...nodes){for(const node of nodes){if(typeof node==='string'){this.text+=node;continue;}node.remove();node.parentNode=this;this.children.push(node);}}
  contains(node){return node===this||this.children.some(child=>child.contains(node));}
  remove(){if(!this.parentNode)return;const at=this.parentNode.children.indexOf(this);this.parentNode.children.splice(at,1);this.parentNode=null;}
  replaceChildren(...nodes){const active=this.ownerDocument.activeElement;if(this.children.some(n=>n.contains(active)))this.ownerDocument.activeElement=this.ownerDocument.body;
    for(const node of this.children)node.parentNode=null;this.children=[];this.append(...nodes);}
  replaceWith(node){const parent=this.parentNode;if(!parent)return;if(this.contains(this.ownerDocument.activeElement))this.ownerDocument.activeElement=this.ownerDocument.body;
    const at=parent.children.indexOf(this);node.remove();parent.children[at]=node;node.parentNode=parent;this.parentNode=null;}
  matches(selector){return selector.split(',').some(raw=>{const s=raw.trim();if(s.startsWith('.'))return this.className.split(/\s+/).includes(s.slice(1));
    if(s.startsWith('#'))return this.id===s.slice(1);if(s==='[contenteditable="true"]')return this.attrs.contenteditable==='true';
    if(s==='a[href]')return this.tag==='a'&&Object.hasOwn(this.attrs,'href');return this.tag===s;});}
  closest(selector){for(let n=this;n;n=n.parentNode)if(n.matches(selector))return n;return null;}
  querySelectorAll(selector){return this.children.flatMap(n=>[...(n.matches(selector)?[n]:[]),...n.querySelectorAll(selector)]);}
  querySelector(selector){return this.querySelectorAll(selector)[0]||null;}
  setAttribute(key,value){this.attrs[key]=String(value);}
  getAttribute(key){return this.attrs[key]??null;}
  focus(){const old=this.ownerDocument.activeElement;this.ownerDocument.activeElement=this;if(old!==this)this.ownerDocument.fire('focusout',{target:old});}
  showModal(){this.open=true;}
  close(){this.open=false;this.fire('close');}
}
function fixture(options={}){
  const doc=new Events(),win=new Events();doc.hidden=false;doc.body=new Element(doc,'body');doc.activeElement=doc.body;
  doc.createElement=tag=>new Element(doc,tag);doc.getElementById=id=>doc.body.querySelector('#'+id);
  win.innerHeight=800;win.visualViewport=new Events();win.visualViewport.height=800;
  const el=(tag,cls,text)=>{const node=new Element(doc,tag,cls);if(text!=null)node.textContent=text;return node;};
  const nodes={};for(const id of ['workspace','page-body','page-title','dialog','dialog-body','desktop-tabs']){nodes[id]=el('div');nodes[id].id=id;doc.body.append(nodes[id]);}
  nodes.dialog.append(nodes['dialog-body']);
  const state={screen:'home',tab:'details',selected:null,servers:[server(),server(B)],panes:[M.panes([pane()])[0]],query:'',known:true,panesKnown:true,
    view:0,load:0,refreshing:0,ratio:50,focus:null,mobileHistory:[],settingsView:{},standalone:false,editionKnown:true,
    mobile:options.desktop?null:{platform:'android',web:true,tabs:true,downloads:true,nativeNavigation:true},...options.state};
  const h={doc,win,nodes,state,calls:[],responses:new Map(),registry:[...state.servers],paneRegistry:[pane()],draws:0,disposes:0,chromes:0,tabRenders:0,errors:[],timers:[],notices:0};
  const button=(label,image,fn,cls='btn')=>{const b=el('button',cls,label);b.type='button';if(fn)b.addEventListener('click',fn);return b;};
  const addTabs=()=>{const region=el('section','mobile-tab-manager');region.append(button('Close tab'));nodes['page-body'].append(region);};
  const draw=()=>{h.draws++;state.view++;nodes['page-body'].replaceChildren();
    if(['home','servers'].includes(state.screen)){const input=el('input');input.id='filter';input.value=state.query;nodes['page-body'].append(input);}
    if(state.mobile?.tabs&&['home','layout'].includes(state.screen))addTabs();h.api?.queueMobileRefresh();};
  const input=el('input');input.id='filter';nodes['page-body'].append(input);addTabs();
  Object.defineProperties(h,{filter:{get:()=>nodes['page-body'].querySelector('#filter')},tabRegion:{get:()=>nodes['page-body'].querySelector('.mobile-tab-manager')}});
  const call=(op,args={})=>{h.calls.push([op,args]);const responses=h.responses.get(op);if(responses?.length){const next=responses.shift();return next instanceof Error?Promise.reject(next):Promise.resolve(typeof next==='function'?next(args):next);}
    if(op==='list')return Promise.resolve(h.registry);
    if(op==='panes')return Promise.resolve(h.paneRegistry);
    if(op==='paneGeometry')return Promise.resolve({ratio:50,focusedPane:null});
    if(op==='rename'){h.registry=h.registry.map(row=>row.id===args.serverId?{...row,name:args.name}:row);return Promise.resolve(h.registry.find(row=>row.id===args.serverId));}
    return Promise.resolve(null);};
  h.api=vm.runInNewContext(`(()=>{let actionBusy=false,redrawQueued=false,dialogResolve=null,dialogOrigin=null,modalEpoch=0,hostedSerial=0,hostedTimer;
    ${helpers}
    return {refresh,refreshMobileServers,refreshMobileTabs,queueMobileRefresh,navigate,mobileBack,validMobileHistory,pruneMobileHistory,serverDialog,navigateNative,
      setBusy:value=>{actionBusy=value;},status:()=>({servers:mobileServersPending,tabs:mobileTabsPending,reading:Boolean(mobileRefreshRead),composing:mobileComposing,busy:actionBusy})};})()`,
    {state,M,native:options.native!==false,document:doc,window:win,$:id=>doc.getElementById(id),el,button,call,draw,
      chrome:()=>{h.chromes++;},dispose:()=>{h.disposes++;state.view++;},drawMobileTabs:holder=>{h.tabRenders++;holder.append(el('section','mobile-tab-manager'));},
      selected:()=>state.servers.find(row=>row.id===state.selected)||null,ensureEdition:async()=>true,readHosted:async()=>{},scheduleHosted:()=>{},
      acceptGlobalPolicy:()=>{},consumeNotice:()=>{h.notices++;},notify:()=>{},warn:e=>{h.errors.push(e);},error:e=>e.code||'failed',authAction:()=>{},
      t:(_,en)=>en,tabs:{details:[],reader:[],inbox:[],assets:[],settings:[]},pages:{home:[],servers:[],layout:[],inbox:[],downloads:[],settings:[]},
      setTimeout:fn=>{h.timers.push(fn);return h.timers.length;},clearTimeout:()=>{},queueMicrotask});
  h.count=op=>h.calls.filter(([kind])=>kind===op).length;
  h.waitFor=op=>{const wait=deferred();h.responses.set(op,[wait.promise]);return wait;};
  return h;
}

test('the complete workbench source remains syntactically valid',()=>{assert.doesNotThrow(()=>new vm.Script(source));});
test('card rename saves the target binding without requiring the current detail selection',async()=>{
  for(const selected of [null,B]){const h=fixture({state:{selected}});h.api.serverDialog(h.state.servers[0]);h.doc.getElementById('server-name').value='Renamed NF';
    await h.nodes['dialog-body'].querySelector('form').fire('submit');assert.equal(h.count('rename'),1);assert.equal(h.calls.find(([op])=>op==='rename')[1].serverId,A);
    assert.equal(h.registry.find(row=>row.id===A).name,'Renamed NF');assert.equal(h.registry.find(row=>row.id===B).name,'Second NF');assert.equal(h.nodes.dialog.open,false);}
});
test('card rename rejects removed, replaced and cleanup bindings before IPC',async()=>{
  for(const change of [h=>{h.state.servers=[];},h=>{h.state.servers[0]={...server(),authEpoch:3};},h=>{h.state.servers[0]={...server(),cleanup:'logout'};}]){
    const h=fixture();h.api.serverDialog(h.state.servers[0]);h.doc.getElementById('server-name').value='Renamed NF';change(h);
    await h.nodes['dialog-body'].querySelector('form').fire('submit');assert.equal(h.count('rename'),0);assert.equal(h.nodes.dialog.open,true);assert.match(h.nodes['dialog-body'].textContent,/unknownServer/);}
});
test('server events recheck late input and IME before commit, then refresh after focus leaves',async()=>{
  const h=fixture(),wait=h.waitFor('list'),input=h.filter,reading=h.api.refreshMobileServers();await settle();
  input.focus();input.value='draft';input.selectionStart=2;h.state.query='draft';await h.doc.fire('compositionstart',{target:input});h.registry=[server(A,{name:'Updated NF'}),server(B)];wait.resolve(h.registry);await reading;
  assert.equal(h.draws,0);assert.equal(h.disposes,0);assert.equal(h.filter,input);assert.equal(input.selectionStart,2);assert.equal(h.state.servers[0].name,'First NF');assert.equal(h.api.status().servers,true);
  await h.doc.fire('compositionend',{target:input});await settle();assert.equal(h.count('list'),1);
  h.doc.body.focus();await settle();assert.equal(h.count('list'),2);assert.equal(h.draws,1);assert.equal(h.state.servers[0].name,'Updated NF');assert.equal(h.filter.value,'draft');assert.equal(h.api.status().servers,false);assert.deepEqual(h.errors,[]);
});
test('server events blocked before a read are retained and coalesced with tab events',async()=>{
  const h=fixture();h.filter.focus();h.state.query='First';h.registry=[server(A,{name:'New name'})];
  await h.api.refreshMobileServers();await h.api.refreshMobileServers();await h.api.refreshMobileTabs();await h.api.refreshMobileTabs();await h.doc.fire('input');await settle();
  assert.equal(h.calls.length,0);assert.equal(h.api.status().servers,true);assert.equal(h.api.status().tabs,true);
  h.doc.body.focus();await settle();assert.equal(h.count('list'),1);assert.equal(h.count('panes'),1);assert.equal(h.draws,1);assert.equal(h.state.query,'First');assert.equal(h.api.status().tabs,false);assert.equal(h.api.status().servers,false);
});
test('tab events recheck a newly focused tab action and preserve its node until focus leaves',async()=>{
  const h=fixture({state:{screen:'layout'}}),old=h.tabRegion,action=old.firstElementChild,wait=h.waitFor('panes'),reading=h.api.refreshMobileTabs();
  action.focus();h.paneRegistry=[pane(Y)];wait.resolve(h.paneRegistry);await reading;
  assert.equal(h.chromes,0);assert.equal(h.tabRenders,0);assert.equal(h.tabRegion,old);assert.equal(h.doc.activeElement,action);assert.equal(h.state.panes[0].paneId,X);assert.equal(h.api.status().tabs,true);
  h.doc.body.focus();await settle();assert.equal(h.count('panes'),2);assert.equal(h.tabRenders,1);assert.notEqual(h.tabRegion,old);assert.equal(h.state.panes[0].paneId,Y);assert.equal(h.doc.activeElement,h.doc.body);
});
test('tab snapshots also defer before chrome rebuilds a newly focused navigation control',async()=>{
  const h=fixture({state:{screen:'layout'}}),wait=h.waitFor('panes'),reading=h.api.refreshMobileTabs(),navigation=new Element(h.doc,'button');h.doc.body.append(navigation);
  navigation.focus();h.paneRegistry=[pane(Y)];wait.resolve(h.paneRegistry);await reading;assert.equal(h.chromes,0);assert.equal(h.doc.activeElement,navigation);assert.equal(h.api.status().tabs,true);
  h.doc.body.focus();await settle();assert.equal(h.chromes,1);assert.equal(h.tabRenders,1);assert.equal(h.state.panes[0].paneId,Y);
});
test('composition-end retries a deferred tab snapshot only after IME has ended',async()=>{
  const h=fixture({state:{screen:'layout'}}),wait=h.waitFor('panes'),reading=h.api.refreshMobileTabs();await h.doc.fire('compositionstart');h.paneRegistry=[pane(Y)];wait.resolve(h.paneRegistry);await reading;
  assert.equal(h.tabRenders,0);assert.equal(h.api.status().composing,true);assert.equal(h.api.status().tabs,true);
  await h.doc.fire('compositionend');await settle();assert.equal(h.tabRenders,1);assert.equal(h.state.panes[0].paneId,Y);assert.equal(h.api.status().composing,false);
});
test('a late keyboard viewport postpones a tab commit and resize resumes the pending event',async()=>{
  const h=fixture({state:{screen:'layout'}}),wait=h.waitFor('panes'),reading=h.api.refreshMobileTabs();h.win.visualViewport.height=400;wait.resolve([pane(Y)]);h.paneRegistry=[pane(Y)];await reading;
  assert.equal(h.tabRenders,0);h.win.visualViewport.height=800;await h.win.visualViewport.fire('resize');await settle();assert.equal(h.tabRenders,1);assert.equal(h.state.panes[0].paneId,Y);
});
test('hidden filter text does not block updates in tabs or server details',async()=>{
  const h=fixture();h.state.query='remembered search';h.api.navigate('layout');h.paneRegistry=[pane(Y)];await h.api.refreshMobileTabs();assert.equal(h.state.panes[0].paneId,Y);assert.equal(h.count('panes'),1);
  h.api.navigate('server',A);h.registry=[server(A,{name:'New name'}),server(B)];await h.api.refreshMobileServers();assert.equal(h.state.servers[0].name,'New name');assert.equal(h.state.query,'remembered search');assert.equal(h.count('list'),1);
});
test('a server reply from a previous view is deferred and consumed on a relevant page',async()=>{
  const h=fixture(),wait=h.waitFor('list'),reading=h.api.refreshMobileServers();await settle();h.api.navigate('downloads');h.registry=[server(A,{name:'New name'}),server(B)];wait.resolve(h.registry);await reading;
  assert.equal(h.state.screen,'downloads');assert.equal(h.state.servers[0].name,'First NF');assert.equal(h.api.status().servers,true);
  h.api.navigate('servers');await settle();assert.equal(h.state.screen,'servers');assert.equal(h.state.servers[0].name,'New name');assert.equal(h.count('list'),2);assert.equal(h.api.status().servers,false);
});
test('an invalidation during an in-flight read causes one coalesced fresh read',async()=>{
  const h=fixture(),wait=h.waitFor('list'),reading=h.api.refreshMobileServers();await settle();h.registry=[server(A,{name:'Latest NF'}),server(B)];
  const again=h.api.refreshMobileServers();const tabs=h.api.refreshMobileTabs();wait.resolve([server(),server(B)]);await Promise.all([reading,again,tabs]);await settle();
  assert.equal(h.count('list'),2);assert.equal(h.count('panes'),2);assert.equal(h.state.servers[0].name,'Latest NF');assert.equal(h.api.status().reading,false);assert.equal(h.api.status().servers,false);assert.equal(h.api.status().tabs,false);
});
test('a manual refresh supersedes a pending automatic reply without allowing the stale snapshot to render',async()=>{
  const h=fixture(),wait=h.waitFor('list'),reading=h.api.refreshMobileServers();await settle();h.registry=[server(A,{name:'Manual NF'}),server(B)];await h.api.refresh();
  wait.resolve([server(A,{name:'Stale NF'}),server(B)]);await reading;await settle();assert.equal(h.state.servers[0].name,'Manual NF');assert.equal(h.api.status().reading,false);assert.equal(h.api.status().servers,false);
});
test('explicit manual refresh retains its existing redraw semantics during mobile input',async()=>{
  const h=fixture(),input=h.filter;input.focus();await h.doc.fire('compositionstart');h.registry=[server(A,{name:'Manual NF'})];
  assert.equal(await h.api.refresh(),true);assert.equal(h.count('list'),1);assert.equal(h.draws,1);assert.equal(input.isConnected,false);assert.equal(h.state.servers[0].name,'Manual NF');
});
test('desktop auto events remain inert and explicit desktop refresh still redraws',async()=>{
  const h=fixture({desktop:true});h.filter.focus();h.state.mobileHistory=[history('server',A)];await h.api.refreshMobileServers();await h.api.refreshMobileTabs();await h.doc.fire('compositionstart');h.api.queueMobileRefresh();await settle();
  assert.equal(h.calls.length,0);assert.equal(h.api.status().composing,false);assert.equal(h.state.mobileHistory.length,1);
  await h.api.refresh();assert.equal(h.count('list'),1);assert.equal(h.count('panes'),1);assert.equal(h.draws,1);assert.equal(h.state.mobileHistory.length,1);
});
test('native action completion wakes server invalidations retained while actionBusy',async()=>{
  const h=fixture(),wait=h.waitFor('mobile.navigate');h.api.navigateNative('settings');await h.api.refreshMobileServers();assert.equal(h.count('list'),0);assert.equal(h.api.status().servers,true);
  wait.resolve(null);await settle();assert.equal(h.count('list'),1);assert.equal(h.api.status().busy,false);assert.equal(h.api.status().servers,false);
});
test('hidden-page replies cannot commit and the event survives until visibility returns',async()=>{
  const h=fixture(),wait=h.waitFor('list'),reading=h.api.refreshMobileServers();await settle();h.doc.hidden=true;h.registry=[server(A,{name:'Visible NF'})];wait.resolve(h.registry);await reading;assert.equal(h.draws,0);
  h.doc.hidden=false;await h.doc.fire('visibilitychange');await settle();assert.equal(h.state.servers[0].name,'Visible NF');assert.equal(h.api.status().servers,false);
});
test('a host read error is displayed once, not retried in a microtask loop',async()=>{
  const h=fixture();h.responses.set('list',[Object.assign(new Error('unavailable'),{code:'hostUnavailable'})]);await h.api.refreshMobileServers();await settle();
  assert.equal(h.count('list'),1);assert.equal(h.state.known,false);assert.equal(h.state.loadError.code,'hostUnavailable');assert.equal(h.api.status().servers,false);assert.equal(h.api.status().reading,false);
});
test('successful registry refresh prunes removed servers, unsupported pages and invalid local details history',async()=>{
  const h=fixture();h.registry=[server(B)];h.state.mobile={...h.state.mobile,tabs:false,downloads:false,nativeNavigation:false};
  h.state.mobileHistory=[history('home'),history('server',A),history('server',B),history('layout'),history('downloads'),history('inbox'),history('settings'),
    history('server',B,'reader'),history('server'),history('server','bad'),history('home',B),history('servers'),history('unknown'),null];
  await h.api.refresh();assert.deepEqual(Array.from(h.state.mobileHistory,e=>[e.screen,e.selected]),[['home',null],['server',B],['servers',null]]);
});
test('back skips invalid history and never restores an empty or native-only detail page',()=>{
  const h=fixture({state:{screen:'server',selected:B}});h.state.servers=[server(B)];h.state.mobile.tabs=false;
  h.state.mobileHistory=[history('home'),history('server',A),history('server',B,'reader'),history('layout')];assert.equal(h.api.mobileBack(),true);assert.equal(h.state.screen,'home');assert.equal(h.state.selected,null);
  h.state.screen='downloads';h.state.mobileHistory=[history('server','bad')];assert.equal(h.api.mobileBack(),true);assert.equal(h.state.screen,'home');assert.equal(h.state.selected,null);
  h.state.mobileHistory=[history('settings'),history('server',A)];assert.equal(h.api.mobileBack(),false);assert.equal(h.state.mobileHistory.length,0);
});
test('native-only history is rejected even when native navigation is available, but cleanup details remain accessible',()=>{
  const h=fixture();for(const entry of [history('settings'),history('settings',A),history('server',A,'inbox'),history('server',A,'settings'),history('server',A,'assets')])assert.equal(h.api.validMobileHistory(entry),false);
  h.state.servers[0]={...server(),cleanup:'logout',selected:false,loginState:'cleanup'};assert.equal(h.api.validMobileHistory(history('server',A)),true);assert.equal(h.api.validMobileHistory(history('inbox')),true);
});
test('navigation does not record a stale server or invalid local detail tab as a return destination',()=>{
  const h=fixture({state:{screen:'server',selected:A,tab:'reader'}});h.api.navigate('servers');assert.equal(h.state.mobileHistory.length,0);
  h.state.screen='server';h.state.tab='details';h.state.selected=A;h.state.servers=[server(B)];h.api.navigate('downloads');assert.equal(h.state.mobileHistory.length,0);
});
