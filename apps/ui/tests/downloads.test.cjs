'use strict';
const test=require('node:test'),assert=require('node:assert/strict');
const {snapshot,size,mount}=require('../downloads.js');
const A='a'.repeat(32),X='1'.repeat(32);
const item={id:X,serverId:A,name:'sample.txt',received:512,total:null,status:'receiving'};
test('unknown length and bytes received are independent of successful commit',()=>{
  assert.equal(snapshot({items:[item]})[0].total,null);
  assert.equal(snapshot({items:[{...item,status:'checking',total:512,canReveal:true}]})[0].canReveal,false);
  assert.equal(snapshot({items:[{...item,status:'completed',total:512,canReveal:true}]})[0].canReveal,true);
  assert.equal(size(1536),'1.5 KiB');
});
test('no paths, ticket URLs, error text or duplicated ids enter the queue view',()=>{
  const [safe]=snapshot({items:[{...item,name:'C:/private/x',reason:'https://host.invalid/?secret=1',path:'forbidden'}]});
  assert.equal(safe.name,'');assert.equal(safe.reason,null);assert.equal('path' in safe,false);
  for(const bad of [[item,item],[{...item,received:-1}],[{...item,status:'savedMaybe'}],[{...item,serverId:null}]])assert.throws(()=>snapshot({items:bad}));
});
test('closing a download view never cancels a transfer or renders a late reply',async()=>{
  let callback,finish,live=true;const ops=[];
  class Element{constructor(tag){this.tag=tag;this.children=[];this.ownerDocument=doc;}setAttribute(){} addEventListener(){} append(...nodes){this.children.push(...nodes);} remove(){this.removed=true;}}
  const doc={hidden:false,createElement:tag=>new Element(tag)},root=new Element('main');
  const pending=mount({root,native:true,servers:[],t:(_,en)=>en,current:()=>live,onDispose:f=>{callback=f;},call:op=>{ops.push(op);return new Promise(r=>{finish=r;});}});
  live=false;callback();finish({items:[item]});await pending;assert.deepEqual(ops,['downloads.list']);assert.ok(root.children[0].removed);
});
test('adapter and provenance failures are fixed reasons, never misreported as user cancellation',async()=>{
  const source=require('node:fs').readFileSync(require.resolve('../downloads.js'),'utf8'),sandbox={setTimeout:()=>1,clearTimeout:()=>{}};
  require('node:vm').runInNewContext(source,sandbox);
  for(const [reason,expected] of [['DOWNLOAD_ADAPTER_UNAVAILABLE',/adapter could not initialize.*Reopen the source page/],['DOWNLOAD_UNVERIFIED_SOURCE',/top-level source page could not be verified.*Saving was refused/]]){
    class Element {
      constructor(doc,tag){Object.assign(this,{ownerDocument:doc,tag,children:[],parentNode:null,text:'',attributes:{},dataset:{}});}
      set innerHTML(_){assert.fail('downloads never parse markup');}
      set textContent(v){this.children.forEach(n=>{n.parentNode=null;});this.children=[];this.text=String(v);}
      get textContent(){return this.text+this.children.map(n=>n.textContent).join('');}
      get firstChild(){return this.children[0];}
      setAttribute(k,v){this.attributes[k]=String(v);}
      removeAttribute(k){delete this.attributes[k];}
      addEventListener(){}
      remove(){if(this.parentNode)this.parentNode.children=this.parentNode.children.filter(n=>n!==this);this.parentNode=null;}
      append(...nodes){for(const n of nodes){n.remove();n.parentNode=this;this.children.push(n);}}
      insertBefore(n,before){n.remove();n.parentNode=this;const at=this.children.indexOf(before);if(at<0)this.children.push(n);else this.children.splice(at,0,n);}
    }
    const doc={hidden:false,createElement(tag){return new Element(this,tag);}},root=doc.createElement('main'),calls=[];
    await sandbox.NFDownloads.mount({root,native:true,servers:[],current:()=>true,t:(_,en)=>en,error:()=>assert.fail('unexpected error'),call:async op=>{
      calls.push(op);return {items:[{...item,status:'failed',reason,url:'https://private.invalid/?token=secret',path:'C:/private/file'}]};}});
    assert.match(root.textContent,expected);assert.doesNotMatch(root.textContent,/Canceled|canceled|cancelled|private.invalid|C:\/private|token=secret/);
    assert.deepEqual(calls,['downloads.list']);assert.equal(snapshot({items:[{...item,status:'failed',reason}]})[0].reason,reason);
  }
});
test('actual download-failed event opens the ledger with a fixed notice and ignores event payloads',async()=>{
  const source=require('node:fs').readFileSync(require.resolve('../workbench.js'),'utf8');
  const binding=source.split('\n').find(line=>line.includes("window.addEventListener('connector:download-failed'"));assert.ok(binding);
  for(const native of [true,false]){
    const handlers=new Map(),notices=[];let opened=0;
    require('node:vm').runInNewContext(binding,{native,document:{hidden:false},window:{addEventListener:(name,fn)=>handlers.set(name,fn)},openDownloads:async()=>{opened++;},notify:(...text)=>notices.push(text)});
    await handlers.get('connector:download-failed')({get detail(){assert.fail('Do not display native event payloads');}});
    assert.equal(opened,native?1:0);assert.equal(notices.length,native?1:0);
    if(native){assert.match(notices[0][1],/not saved.*Download center.*retry/);assert.doesNotMatch(notices[0][1],/cancel/i);}
  }
});
// VM-only adapter tests: handoffs below are synthetic links, not WebView2 events.
const vm=require('node:vm'),fs=require('node:fs'),path=require('node:path');
const intent=fs.readFileSync(path.resolve(__dirname,'../../windows/shell/src/native/download_intent.js'),'utf8');
const TOKEN='synthetic_file_12345678';
function intentFixture(options={}){
  const mount=new URL(options.mount||'https://fixture.invalid/nf/');
  const location=new URL(options.href||new URL(options.route||'narrators/example',mount));
  const listeners=new Map(),h={time:0,activation:true,opens:[],handoffs:[],created:[],events:[],pickerCalls:[],timers:[],handle:{saved:true}};
  const doc={hidden:false,baseURI:mount.href,body:{children:[],append(node){this.children.push(node);node.isConnected=true;}},createElement:()=>new Anchor()};
  function fire(kind,event={}){for(const entry of [...(listeners.get(kind)||[])]){entry.callback(event);if(entry.once)listeners.get(kind).splice(listeners.get(kind).indexOf(entry),1);}}
  class Anchor{
    constructor(){this.localName='a';this.ownerDocument=doc;this.attributes=new Map();this.isConnected=false;h.created.push(this);}
    set href(value){this._href=new URL(value,doc.baseURI).href;}get href(){return this._href;}
    set target(value){this.setAttribute('target',value);}get target(){return this.getAttribute('target')||'';}
    set rel(value){this.setAttribute('rel',value);}get rel(){return this.getAttribute('rel')||'';}
    set download(value){this.setAttribute('download',value);}get download(){return this.getAttribute('download')||'';}
    hasAttribute(name){return this.attributes.has(name);}
    getAttribute(name){return this.attributes.has(name)?this.attributes.get(name):null;}
    setAttribute(name,value){this.attributes.set(name,String(value));}
    removeAttribute(name){this.attributes.delete(name);}
    click(){
      if(h.throwClick)throw new Error('synthetic click failed');
      const event={defaultPrevented:this.siteCanceled===true,composedPath:()=>[this,doc,win],preventDefault(){this.defaultPrevented=true;}};
      h.events.push(event);fire('click',event);
      if(!event.defaultPrevented)h.handoffs.push({href:this.href,target:this.target,rel:this.rel,download:this.hasAttribute('download')});
    }
    remove(){this.isConnected=false;const at=doc.body.children.indexOf(this);if(at>=0)doc.body.children.splice(at,1);}
  }
  const win={
    addEventListener(kind,callback,config={}){listeners.set(kind,[...(listeners.get(kind)||[]),{callback,once:config.once===true}]);},
    open(...args){h.opens.push({args,receiver:this});return h.fallback;},
    showSaveFilePicker(...args){h.pickerCalls.push({args,receiver:this});return h.pickerError?Promise.reject(h.pickerError):Promise.resolve(h.handle);}
  };
  win.top=options.subframe?{}:win;h.fallback={original:true};
  if(options.noPicker)delete win.showSaveFilePicker;
  if(options.readonlyPicker)Object.defineProperty(win,'showSaveFilePicker',{writable:false});
  const context={window:win,document:doc,location,URL,DOMException,setTimeout:callback=>h.timers.push(callback),performance:{now:()=>h.time},navigator:{userActivation:{get isActive(){return h.activation;}}}};
  const install=vm.runInNewContext(intent,context);
  const installed=install(mount.href);
  return Object.assign(h,{win,doc,location,mount,installed,fire,flushTimers(){while(h.timers.length)h.timers.shift()();},link(href,download){const a=new Anchor();a.href=href;if(download!==undefined)a.download=download;return a;}});
}
function managedLink(h,route='api/fs/download'){
  assert.equal(h.handoffs.length,1);
  assert.deepEqual(h.handoffs[0],{href:new URL(route+'?ticket='+TOKEN,h.mount).href,target:'_blank',rel:'noopener',download:false});
  assert.equal(h.doc.body.children.length,0);
}
function exportPicker(){return {suggestedName:'narrafork-export-2026-12-12.zip',types:[{description:'ZIP',accept:{'application/zip':['.zip']}}]};}

test('reserved file tab hands an asynchronous ticket off once without a popup or a download attribute',async()=>{
  const h=intentFixture(),tab=h.win.open('about:blank','_blank');
  assert.equal(h.installed,1);assert.equal(h.opens.length,0);assert.equal(tab.opener,null);assert.equal(tab.closed,false);
  h.activation=false;await Promise.resolve();tab.location.replace('api/fs/download?ticket='+TOKEN);
  managedLink(h);assert.equal(tab.closed,true);
  tab.location.replace('api/fs/download?ticket='+TOKEN);assert.equal(h.handoffs.length,1);
});
test('direct export anchors use the same frame-attributable handoff without needing a referrer or an active gesture',()=>{
  const h=intentFixture({route:'settings/storage'});h.activation=false;h.doc.referrer='';
  const a=h.link('api/storage/export/download?ticket='+TOKEN,'export.zip');a.rel='noopener noreferrer';a.click();
  managedLink(h,'api/storage/export/download');assert.equal(h.events[0].defaultPrevented,false);assert.equal(h.opens.length,0);
});
test('direct file ticket links are rerouted even without a download attribute',()=>{
  const h=intentFixture();h.link('api/fs/download?ticket='+TOKEN).click();managedLink(h);
});
test('mount prefixes and reviewed workspace routes retain the reserved download tab flow',()=>{
  for(const route of ['','narrators/workspace/example','chapters/example','projects/example','windows/panel','windows/workspaces/example']){
    const h=intentFixture({mount:'https://fixture.invalid/proxy/7778/',route:route||undefined,href:route===''?'https://fixture.invalid/proxy/7778/':undefined});
    const tab=h.win.open('about:blank','_blank');assert.equal(h.opens.length,0,route);
    tab.location.replace('/proxy/7778/api/fs/download?ticket='+TOKEN);managedLink(h);
  }
});
test('closed, expired, hidden, page-hidden and navigated reservations never emit a download handoff',()=>{
  for(const change of [h=>h.tab.close(),h=>{h.time=60000;},h=>{h.doc.hidden=true;},h=>h.fire('pagehide'),h=>{h.location.hash='#other';},h=>{h.location.search='?other=1';},h=>{h.location.pathname='/nf/projects/other';}]){
    const h=intentFixture();h.tab=h.win.open('about:blank','_blank');change(h);h.tab.location.replace('api/fs/download?ticket='+TOKEN);
    assert.equal(h.handoffs.length,0);assert.equal(h.created.length,0);
  }
});
test('an unsupported reserved target is consumed and cannot become a browser request',()=>{
  for(const raw of [
    'https://other.invalid/nf/api/fs/download?ticket='+TOKEN,
    'https://user:pass@fixture.invalid/nf/api/fs/download?ticket='+TOKEN,
    '/outside/api/fs/download?ticket='+TOKEN,
    'api/fs/download?ticket='+TOKEN+'&path=private','api/fs/download?ticket='+TOKEN+'#fragment',
    'api/fs/download?ticket=short','api/fs/download?ticket='+'a'.repeat(513),
    'api/fs/download?ticket='+TOKEN+'%2F','api/fs/other?ticket='+TOKEN,'blob:https://fixture.invalid/example'
  ]){
    const h=intentFixture(),tab=h.win.open('about:blank','_blank');
    assert.throws(()=>tab.location.replace(raw),{name:'NotAllowedError'});assert.equal(tab.closed,true);
    tab.location.replace('api/fs/download?ticket='+TOKEN);assert.equal(h.handoffs.length,0);
  }
});
test('non-string replacements do not consume the reservation or invent a request',()=>{
  const h=intentFixture(),tab=h.win.open('about:blank','_blank');tab.location.replace({});assert.equal(tab.closed,false);
  tab.location.replace('api/fs/download?ticket='+TOKEN);managedLink(h);
});
test('ordinary links and Blob downloads keep their original behavior',()=>{
  for(const href of ['https://example.com/guide','api/fs/other?ticket='+TOKEN,'blob:https://fixture.invalid/example']){
    const h=intentFixture(),a=h.link(href,'original.txt');a.click();
    assert.equal(h.created.length,1);assert.equal(h.events[0].defaultPrevented,false);assert.equal(h.handoffs[0].download,true);assert.equal(h.handoffs[0].target,'');
  }
});
test('site-canceled, hidden or stale direct ticket clicks are not revived',()=>{
  for(const change of [(h,a)=>{a.siteCanceled=true;},h=>{h.doc.hidden=true;},h=>h.fire('pagehide')]){
    const h=intentFixture(),a=h.link('api/fs/download?ticket='+TOKEN,'file.txt');change(h,a);a.click();
    assert.equal(h.created.length,1);assert.equal(h.events.length,1);
  }
});
test('subframes, other origins and out-of-mount documents never install the adapter',()=>{
  for(const options of [{subframe:true},{href:'https://other.invalid/nf/narrators/example'},{href:'https://fixture.invalid/nf-other/narrators/example'}]){
    const h=intentFixture(options);assert.equal(h.installed,0);assert.equal(h.win.open('about:blank','_blank'),h.fallback);assert.equal(h.opens.length,1);
  }
});
test('unactivated, hidden, unrelated and ordinary new-window calls delegate unchanged',()=>{
  for(const options of [{route:'settings/storage'},{route:'login'},{route:'oauth/authorize'}]){
    const h=intentFixture(options);assert.equal(h.win.open('about:blank','_blank'),h.fallback);assert.equal(h.opens.length,1);
  }
  for(const hidden of [false,true]){
    const h=intentFixture();h.activation=false;h.doc.hidden=hidden;
    assert.equal(h.win.open('about:blank','_blank'),h.fallback);
  }
  const h=intentFixture();h.win.open('/nf/narrators/other','_blank','noopener');
  assert.deepEqual(h.opens[0].args,['/nf/narrators/other','_blank','noopener']);assert.equal(h.opens[0].receiver,h.win);
});
test('standard storage exports fall back to tickets instead of using the browser picker',async()=>{
  for(const route of ['settings/storage','admin/storage','settings/data','settings/data/?tab=export#transfer']){
    const h=intentFixture({route});await assert.rejects(h.win.showSaveFilePicker(exportPicker()),{name:'SecurityError'});
    assert.equal(h.pickerCalls.length,0);h.activation=false;h.link('api/storage/export/download?ticket='+TOKEN,'export.zip').click();
    managedLink(h,'api/storage/export/download');
  }
});
test('unrelated file pickers and real user cancellation remain with the original API',async()=>{
  for(const change of [o=>{o.suggestedName='notes.zip';},o=>{o.types[0].description='Other';},o=>{o.types[0].accept={'text/plain':['.txt']};},o=>{o.types.push(o.types[0]);},o=>{o.types[0].accept['application/zip'].push('.other');}]){
    const h=intentFixture({route:'settings/storage'}),options=exportPicker();change(options);
    assert.equal(await h.win.showSaveFilePicker(options),h.handle);assert.equal(h.pickerCalls.length,1);assert.equal(h.handoffs.length,0);
  }
  const h=intentFixture();h.pickerError=new DOMException('user canceled','AbortError');
  await assert.rejects(h.win.showSaveFilePicker(exportPicker()),error=>error===h.pickerError);
  assert.equal(h.pickerCalls.length,1);assert.equal(h.handoffs.length,0);
});
test('missing or read-only picker APIs do not prevent ticket downloads',()=>{
  for(const options of [{noPicker:true},{readonlyPicker:true}]){
    const h=intentFixture(options),tab=h.win.open('about:blank','_blank');assert.equal(h.installed,1);
    tab.location.replace('api/fs/download?ticket='+TOKEN);managedLink(h);
  }
});
test('failed link dispatch cleans up its anchor and leaves the next reservation usable',()=>{
  const h=intentFixture(),tab=h.win.open('about:blank','_blank');h.throwClick=true;
  assert.throws(()=>tab.location.replace('api/fs/download?ticket='+TOKEN),/synthetic click failed/);assert.equal(h.doc.body.children.length,0);
  h.throwClick=false;h.win.open('about:blank','_blank').location.replace('api/fs/download?ticket='+TOKEN);managedLink(h);
});

test('a later site listener can cancel the original ticket click before any native handoff',()=>{
  const h=intentFixture(),a=h.link('api/fs/download?ticket='+TOKEN,'file.txt');a.target='preview';a.rel='noreferrer';
  h.win.addEventListener('click',event=>{if(event.composedPath()[0]===a)event.preventDefault();});a.click();
  assert.equal(h.handoffs.length,0);assert.equal(h.events.length,1);assert.equal(h.created.length,1);
  h.flushTimers();assert.equal(a.download,'file.txt');assert.equal(a.target,'preview');assert.equal(a.rel,'noreferrer');
});
test('temporary link attributes are restored without overwriting later site edits',()=>{
  const h=intentFixture(),a=h.link('api/fs/download?ticket='+TOKEN,'file.txt');a.click();managedLink(h);
  h.flushTimers();assert.equal(a.getAttribute('target'),null);assert.equal(a.getAttribute('rel'),null);assert.equal(a.download,'file.txt');
  const changed=intentFixture(),b=changed.link('api/fs/download?ticket='+TOKEN,'file.txt');
  changed.win.addEventListener('click',()=>{b.target='site-target';b.rel='nofollow';b.download='site-name.txt';});b.click();changed.flushTimers();
  assert.equal(b.target,'site-target');assert.equal(b.rel,'nofollow');assert.equal(b.download,'site-name.txt');
});
