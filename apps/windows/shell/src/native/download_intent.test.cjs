'use strict';
// Synthetic DOM only. WebView2 frame provenance and DownloadStarting are tested in save/tests.rs.
const test=require('node:test'), assert=require('node:assert/strict');
const fs=require('node:fs'), vm=require('node:vm'), path=require('node:path');
const source=fs.readFileSync(path.join(__dirname,'download_intent.js'),'utf8');
const KEY='__nfDownload_'+'a'.repeat(32), TOKEN='synthetic_export_12345678';
function fixture(options={}){
  const h={time:0,serial:0,listeners:new Map(),timers:new Map(),handoffs:[],downloads:[],revoked:[],opens:[],picker:[]};
  const location=new URL(options.href||'https://fixture.invalid/nf/settings/security');
  const mount=new URL('https://fixture.invalid/nf/');
  const doc={hidden:false,baseURI:location.href};
  class Anchor{
    constructor(tag='a'){this.localName=tag;this.ownerDocument=doc;this.attrs=new Map();this.isConnected=false;this.parentNode=null;}
    set href(v){this.setAttribute('href',v);}get href(){const v=this.getAttribute('href');return v===null?'':new URL(v,doc.baseURI).href;}
    set target(v){this.setAttribute('target',v);}get target(){return this.getAttribute('target')||'';}
    set rel(v){this.setAttribute('rel',v);}get rel(){return this.getAttribute('rel')||'';}
    set download(v){this.setAttribute('download',v);}get download(){return this.getAttribute('download')||'';}
    getAttribute(k){return this.attrs.get(k)??null;}hasAttribute(k){return this.attrs.has(k);}
    setAttribute(k,v){this.attrs.set(k,String(v));}removeAttribute(k){this.attrs.delete(k);}
    remove(){const p=this.parentNode;if(p){const n=p.children.indexOf(this);if(n>=0)p.children.splice(n,1);}this.parentNode=null;this.isConnected=false;}
    addEventListener(kind,fn){if(kind==='click')(this.clickListeners??=[]).push(fn);}
    click(){
      const event={defaultPrevented:this.canceled===true,composedPath:()=>[this,doc,win],preventDefault(){this.defaultPrevented=true;}};
      for(const fn of this.clickListeners||[])fn(event);
      if(this.isConnected)h.fire('click',event);
      if(!event.defaultPrevented){
        const record={href:this.href,target:this.target,name:this.download};
        if(this.hasAttribute('download'))h.downloads.push(record);else h.handoffs.push(record);
      }
    }
  }
  doc.createElement=tag=>new Anchor(tag);
  doc.body={children:[],append(a){a.remove();this.children.push(a);a.parentNode=this;a.isConnected=true;},insertBefore(a,next){a.remove();const i=this.children.indexOf(next);this.children.splice(i<0?this.children.length:i,0,a);a.parentNode=this;a.isConnected=true;}};
  const win={HTMLAnchorElement:Anchor,addEventListener(k,f,o={}){const v=h.listeners.get(k)||[];v.push({f,once:o.once});h.listeners.set(k,v);},open(...args){h.opens.push(args);return null;},showSaveFilePicker(...args){h.picker.push(args);return Promise.resolve('browser');}};
  win.top=options.subframe?{}:win;
  class PageURL extends URL{}
  PageURL.revokeObjectURL=raw=>h.revoked.push(raw);
  PageURL.createObjectURL=()=>`blob:${mount.origin}/00000000-0000-4000-8000-${String(++h.serial).padStart(12,'0')}`;
  h.fire=(k,event={})=>{for(const x of [...h.listeners.get(k)||[]]){x.f(event);if(x.once)h.listeners.set(k,(h.listeners.get(k)||[]).filter(e=>e!==x));}};
  const setTimeout=(f,n)=>{const id=++h.serial;h.timers.set(id,{at:h.time+n,f});return id;};
  h.advance=n=>{h.time+=n;for(;;){const ready=[...h.timers].find(([,t])=>t.at<=h.time);if(!ready)break;h.timers.delete(ready[0]);ready[1].f();}};
  if(options.readonlyPicker)Object.defineProperty(win,'showSaveFilePicker',{writable:false});
  if(options.readonlyClick)Object.defineProperty(Anchor.prototype,'click',{writable:false});
  const context={window:win,document:doc,location,URL:PageURL,DOMException,Reflect,Object,Map,performance:{now:()=>h.time},navigator:{userActivation:{isActive:true}},setTimeout,clearTimeout:id=>h.timers.delete(id)};
  h.receipt=vm.runInNewContext(source,context)(mount.href,KEY);
  h.link=(href,name,attached=false)=>{const a=new Anchor();a.href=href;if(name!==undefined)a.download=name;if(attached)doc.body.append(a);return a;};
  h.blob=()=>PageURL.createObjectURL();
  h.resume=raw=>win[KEY]?.resume(raw);h.hold=raw=>win[KEY]?.hold(raw);h.release=raw=>win[KEY]?.release(raw);
  return Object.assign(h,{win,doc,location,mount,PageURL});
}

test('complete adapter installation acknowledges ticket, Blob and export fallback capabilities',()=>{
  assert.equal(fixture().receipt,7);
  assert.equal(fixture({readonlyPicker:true}).receipt,3);
  assert.equal(fixture({readonlyClick:true}).receipt,5);
  assert.equal(fixture({subframe:true}).receipt,0);
});
test('exact shares become one native handoff with and without download attributes',()=>{
  for(const name of [undefined,'file.txt'])for(const attached of [false,true]){
    const h=fixture(),a=h.link('/nf/api/shares/example_1-2',name,attached);a.click();
    assert.deepEqual(h.handoffs,[{href:'https://fixture.invalid/nf/api/shares/example_1-2',target:'_blank',name:''}]);
    assert.deepEqual(h.downloads,[]);assert.equal(a.isConnected,attached);
    h.advance(0);assert.equal(a.download,name||'');assert.equal(a.target,'');
  }
});
test('preview routes, other mounts, queries, ambiguous paths and share suffixes never gain a native handoff',()=>{
  for(const raw of ['/nf/api/shares/id/preview','/nf/api/shares/id/preview-info','/nf/api/shares/id?x=1','/nf/api/shares/id#x','/nf/api/shares/id/','/other/api/shares/id','https://other.invalid/nf/api/shares/id','/nf/api/shares/id%2fmore']){
    const h=fixture(),a=h.link(raw,'file.txt',true);a.click();
    assert.equal(h.handoffs.length,0,raw);assert.equal(h.downloads.length,1,raw);
  }
});
test('detached backup codes and manifest Blobs preserve bytes through immediate revoke',()=>{
  for(const name of ['narrafork-backup-codes.txt','manifest.json','usage.csv'])for(const attached of [false,true]){
    const h=fixture(),raw=h.blob(),a=h.link(raw,name,attached);a.click();h.PageURL.revokeObjectURL(raw);
    assert.equal(h.handoffs.length,1);assert.equal(h.handoffs[0].href,'about:blank#nf-download='+raw);
    assert.deepEqual(h.downloads,[]);assert.deepEqual(h.revoked,[]);assert.equal(a.isConnected,attached);
    assert.equal(h.resume(raw),1);assert.deepEqual(h.downloads,[{href:raw,target:'',name}]);
    assert.equal(h.hold(raw),1); // Synthetic receipt of the native DownloadOperation.
    assert.equal(h.resume(raw),0);assert.equal(h.downloads.length,1);
    h.advance(11000);assert.deepEqual(h.revoked,[],'a modal picker must not outlive its Blob pin');
    assert.equal(h.release(raw),1);assert.deepEqual(h.revoked,[raw]);
  }
});
test('canceling the resumed Blob click releases pins and does not consume the queue capacity',()=>{
  const h=fixture();
  h.win.addEventListener('click',event=>{const a=event.composedPath()[0];if(a.hasAttribute('download')&&a.href.startsWith('blob:'))event.preventDefault();});
  for(let n=0;n<6;n++){
    const raw=h.blob();h.link(raw,'codes.txt').click();h.PageURL.revokeObjectURL(raw);
    assert.equal(h.resume(raw),2);assert.equal(h.hold(raw),0);
  }
  assert.equal(h.handoffs.length,6);assert.equal(h.revoked.length,6);assert.deepEqual(h.downloads,[]);
});
test('a resumed URL without a native operation receipt only has a short startup hold',()=>{
  const h=fixture(),raw=h.blob();h.link(raw,'manifest.json').click();h.PageURL.revokeObjectURL(raw);
  assert.equal(h.resume(raw),1);h.advance(10000);
  assert.deepEqual(h.revoked,[raw]);assert.equal(h.hold(raw),0);assert.equal(h.resume(raw),0);
});
test('hidden, expired, navigated and page-hidden acknowledgements cannot replay a Blob',()=>{
  for(const change of [h=>{h.doc.hidden=true;},h=>h.advance(60000),h=>{h.location.hash='#other';},h=>h.fire('pagehide')]){
    const h=fixture(),raw=h.blob();h.link(raw,'codes.txt').click();h.PageURL.revokeObjectURL(raw);change(h);
    assert.equal(h.resume(raw),0);assert.deepEqual(h.downloads,[]);assert.deepEqual(h.revoked,[raw]);
  }
});
test('ordinary revocation is immediate and forged acknowledgements have no operation to resume',()=>{
  const h=fixture(),raw=h.blob();h.PageURL.revokeObjectURL(raw);
  assert.deepEqual(h.revoked,[raw]);assert.equal(h.resume(raw),0);assert.deepEqual(h.downloads,[]);
});
test('site cancellation is honored before HTTP and Blob handoffs',()=>{
  const h=fixture();for(const raw of ['/nf/api/shares/id',h.blob()]){const a=h.link(raw,'file.txt');a.canceled=true;a.click();}
  assert.deepEqual(h.handoffs,[]);assert.deepEqual(h.downloads,[]);
});
test('a later site listener can cancel the original Blob click before its native handoff',()=>{
  const h=fixture(),raw=h.blob(),a=h.link(raw,'backup-codes.txt');
  h.win.addEventListener('click',event=>{if(event.composedPath()[0]===a)event.preventDefault();});
  a.click();h.PageURL.revokeObjectURL(raw);h.advance(0);
  assert.deepEqual(h.handoffs,[]);assert.deepEqual(h.downloads,[]);assert.deepEqual(h.revoked,[raw]);
  assert.equal(h.resume(raw),0);assert.equal(a.href,raw);assert.equal(a.download,'backup-codes.txt');
});
test('same-document unrelated iframe presence does not decide Blob ownership in the adapter',()=>{
  const h=fixture();h.win.frames=[{location:{href:h.location.href}}];const raw=h.blob();h.link(raw,'usage.csv').click();
  assert.equal(h.handoffs.length,1);assert.equal(h.resume(raw),1);
  // This simulation does not grant native authority: intent.rs must consume a runtime main-frame permit.
});
test('ZIP picker denial chooses the ticket fallback, never cancellation',async()=>{
  const h=fixture({href:'https://fixture.invalid/nf/settings/storage'});
  await assert.rejects(h.win.showSaveFilePicker({suggestedName:'narrafork-export-2026-12-26.zip',types:[{description:'ZIP',accept:{'application/zip':['.zip']}}]}),{name:'SecurityError'});
  assert.deepEqual(h.picker,[]);
  h.link('/nf/api/storage/export/download?ticket='+TOKEN,'export.zip').click();
  assert.equal(h.handoffs.length,1);assert.deepEqual(h.downloads,[]);
});
test('prototype replay, resume and all native requests remain free of a web-message bridge',()=>{
  for(const forbidden of ['chrome.webview.postMessage','__TAURI__','localStorage','document.cookie','fetch(','XMLHttpRequest','sendBeacon'])assert.equal(source.includes(forbidden),false,forbidden);
});
