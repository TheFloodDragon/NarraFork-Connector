'use strict';
const test=require('node:test'),assert=require('node:assert/strict'),vm=require('node:vm'),fs=require('node:fs'),path=require('node:path');
const source=fs.readFileSync(path.resolve(__dirname,'../mobile-host.js'),'utf8'),model=require('../model.js');
function launch(href,subframe=false){
  const events=[],sent=[],w={location:{href},addEventListener:(name,fn,options)=>events.push({name,fn,options}),
    NFMobileTransport:{postMessage:value=>sent.push(JSON.parse(value))}};
  w.self=w;w.top=subframe?{}:w;
  vm.runInNewContext(source,{window:w,Map,Set,Object,JSON,Promise,Error,String,setTimeout,clearTimeout});
  return {w,events,sent};
}
test('manager bridge installs only in the exact top-level packaged document',async()=>{
  for(const url of [
    'https://appassets.androidplatform.net/assets/ui/index.html',
    'resource://rawfile/ui/index.html'
  ]) assert.equal(typeof launch(url).w.NFMobileHost?.invoke,'function',url);
  for(const url of [
    'https://appassets.androidplatform.net/assets/ui/index.html?token=1',
    'https://appassets.androidplatform.net/assets/ui/other.html',
    'https://manager.narrafork.local/ui/index.html#x',
    'https://remote.invalid/ui/index.html',
    'file:///ui/index.html'
  ]) assert.equal(launch(url).w.NFMobileHost,undefined,url);
  assert.equal(launch('https://appassets.androidplatform.net/assets/ui/index.html',true).w.NFMobileHost,undefined);
  for(const url of ['https://appassets.androidplatform.net/assets/ui/index.html','resource://rawfile/ui/index.html']) {
    const h=launch(url);assert.equal(typeof model.trustedInvoke(h.w),'function');
  }
  for(const url of ['https://appassets.androidplatform.net/assets/ui/index.html?ticket=x','resource://rawfile/ui/other.html'])
    assert.equal(model.trustedInvoke(launch(url).w),null);
});
test('a cached bridge cannot send or deliver data outside its top-level document',async()=>{
  const h=launch('resource://rawfile/ui/index.html'),api=h.w.NFMobileHost;
  const result=api.invoke('connector',{request:{op:'list'}});
  h.w.location.href+='#other';
  await assert.rejects(api.invoke('connector',{request:{op:'list'}}),{code:'invalidRequest'});
  assert.equal(h.sent.length,1);
  h.w.__nfMobileReply(JSON.stringify({id:h.sent[0].id,reply:{ok:true,data:[]}}));
  h.events.find(e=>e.name==='pagehide').fn();
  await assert.rejects(result,{code:'hostUnavailable'});
});
test('bridge emits one nested connector request and resolves only its matching reply',async()=>{
  const h=launch('https://appassets.androidplatform.net/assets/ui/index.html');
  const pending=h.w.NFMobileHost.invoke('connector',{request:{op:'list'}});
  assert.equal(h.sent.length,1);const message=h.sent[0];
  assert.equal(message.command,'connector');assert.deepEqual(message.request,{op:'list'});
  assert.equal(typeof message.id,'string');
  h.w.__nfMobileReply(JSON.stringify({id:'stale',reply:{ok:true,data:'wrong'}}));
  h.w.__nfMobileReply(JSON.stringify({id:message.id,reply:{ok:true,data:[]}}));
  assert.deepEqual(await pending,{ok:true,data:[]});
});
test('bridge rejects invalid host shape and expires every pending call at pagehide',async()=>{
  const h=launch('resource://rawfile/ui/index.html'),api=h.w.NFMobileHost;
  for(const [command,payload] of [['hosted.start',{}],['connector',{request:{op:'open',url:'https://outside.invalid/'},extra:true}],['connector',null]])
    await assert.rejects(api.invoke(command,payload),{code:'invalidRequest'});
  const pending=api.invoke('connector',{request:{op:'list'}});
  h.events.find(e=>e.name==='pagehide').fn();
  await assert.rejects(pending,{code:'hostUnavailable'});
  await assert.rejects(api.invoke('connector',{request:{op:'list'}}),{code:'invalidRequest'});
  h.events.find(e=>e.name==='pageshow').fn({persisted:true});
  const resumed=api.invoke('connector',{request:{op:'list'}}),message=h.sent.at(-1);
  h.w.__nfMobileReply(JSON.stringify({id:message.id,reply:{ok:true,data:[]}}));
  assert.deepEqual(await resumed,{ok:true,data:[]});
});
