import { describe, expect, test } from 'bun:test';
import { Connector, displayLeaseMs, displayPage, isPlainHttp, lockedPage, proxyCredentialInput, proxyInput, validId } from '../entry/src/main/ets/host/Connector';
import type { Bridge, Isolation, NetworkSettings, ProxyConfig, ProxyStatus, ReaderPage, Server } from '../entry/src/main/ets/host/Connector';
const A='a'.repeat(32), B='b'.repeat(32), P='1'.repeat(32), Q='2'.repeat(32), NEXT='3'.repeat(32);
const record=(id=A,p=P,url='https://same.invalid/a/'):Server=>({id,profile:p,name:'NF',url,selected:false,authEpoch:1,userId:null,cleanup:null});
class EngineStub implements Bridge {
  rows = new Map<string,Server>(); log: string[]=[]; requests: any[]=[]; lastReceipt: any;
  failReceipt=false; mixed=false; replies=new Map<string,unknown>();
  async open(_dir:string){ return 'opaque'; } async close(h:string){expect(h).toBe('opaque');this.log.push('close');}
  async call(h:string,p:string){return this.exec(false,h,p);} async callNative(h:string,p:string){return this.exec(true,h,p);}
  exec(n:boolean,h:string,raw:string){expect(h).toBe('opaque'); const r=JSON.parse(raw);this.requests.push(r);this.log.push((n?'native:':'ui:')+r.op);
    let row=this.rows.get(r.serverId), data:unknown=null; const fail=(error:string)=>JSON.stringify({ok:false,error});
    if (n !== (r.op.startsWith('device.') || r.op==='cleaned' || r.op==='service.streaming')) return fail('wrongEntry');
    switch(r.op){case 'list': data=[...this.rows.values()];break;
      case 'add': row=[...this.rows.values()].find(x=>x.url===r.url);if(!row){const second=this.rows.size>0;row=record(second?B:A,second?Q:P,r.url);this.rows.set(row.id,row);}data=row;break;
      case 'rename':row!.name=r.name;data=row;break;
      case 'connect': case 'disconnect': row!.selected=r.op==='connect'; data=row;break;
      case 'open': data=this.mixed?{...row,profile:Q}:row;break;
      case 'logout':case 'remove': if(!row!.cleanup)row!.authEpoch++;row!.selected=false;row!.cleanup=r.op;data=row;break;
      case 'cleaned': if(this.failReceipt||!row?.cleanup||r.authEpoch!==row.authEpoch||r.profile!==row.profile)return fail('staleCleanup');
        this.lastReceipt=r;if(row.cleanup==='remove')this.rows.delete(row.id);else {row.cleanup=null;row.profile=NEXT;}break;
      default:data=this.replies.get(r.op)??null;}
    return JSON.stringify({ok:true,data}); }
}
class Site implements Isolation {
  can=false; scoped=false; errSecret=false; errAlert=false; errProof=false; births=new Set<string>(); log:string[]=[];
  canOpen(){return this.can;} async clear(id:string,p:string){this.log.push('clear:'+id+p);return this.scoped;}
  async noteNew(id:string,p:string){this.births.add(id+p);} async neverMounted(id:string,p:string){return this.births.has(id+p);}
  async forgetProof(id:string,p:string){if(this.errProof)throw Error();this.log.push('forget:'+id+p);this.births.delete(id+p);}
  async clearSecrets(id:string,p:string){this.log.push('secret:'+id+p);if(this.errSecret)throw Error();}
  async clearAlerts(id:string,p:string){this.log.push('alert:'+id+p);if(this.errAlert)throw Error();}
}
const create=async(e=new EngineStub(),s=new Site())=>{const c=new Connector(e,s); await c.start('private-dir');return {e,s,c};};

describe('trusted management and erasure; mock core/OS, not ArkWeb evidence',()=>{
  test('unselected URLs and even selected nonisolated profiles never reach open',async()=>{const {c,e,s}=await create();await c.add(record().url,'A');
    await expect(c.openPane(A)).rejects.toThrow();await c.select(A,true);await expect(c.openPane(A)).rejects.toThrow('PARTITION_UNVERIFIED');
    expect(e.log).not.toContain('ui:open');expect(s.births.has(A+P)).toBe(true);});
  test('same-origin mounts use distinct id/profile; duplicate add never mints a fresh erasure receipt',async()=>{const {c,e,s}=await create();
    const [a,b]=await Promise.all([c.add(record().url,'A'),c.add('https://same.invalid/b/','B')]); expect(a.id).not.toBe(b.id);
    await s.forgetProof(a.id,a.profile);await c.add(record().url,'new name');await c.rename(a.id,'changed');expect(s.births).toEqual(new Set([B+Q]));expect(e.rows.get(A)?.profile).toBe(P);});
  test('mark mounted before open, even if Rust returns a stale peer scope',async()=>{const {c,e,s}=await create();await c.add(record().url,'A');await c.select(A,true);s.can=true;e.mixed=true;
    await expect(c.openPane(A)).rejects.toThrow('STALE_SCOPE');expect(s.births.has(A+P)).toBe(false);expect(e.requests.some(r=>r.visiblePanes===1)).toBe(false);});
  test('failed erasure of the positive birth proof prevents every browser mount',async()=>{const {c,e,s}=await create();await c.add(record().url,'A');await c.select(A,true);s.can=true;s.errProof=true;
    await expect(c.openPane(A)).rejects.toThrow();expect(e.log).not.toContain('ui:open');});
  test('closing the last pane, disconnect and process shutdown do not erase anything',async()=>{const {c,e,s}=await create();await c.add(record().url,'A');s.can=true;
    await c.select(A,true);await c.openPane(A);await c.scope(A,true,0);await c.select(A,false);await c.stop();
    expect(e.log).not.toContain('ui:logout');expect(e.log).not.toContain('native:cleaned');expect(s.log).toEqual(['forget:'+A+P]);expect(e.log.at(-1)).toBe('close');});
  test('a never-used site clears only A after durable logout, retains B, rotates A through native CAS',async()=>{const {c,e,s}=await create();await c.add(record().url,'A');await c.add('https://same.invalid/b/','B');
    await c.cleanup(A,'logout',()=>expect(e.rows.get(A)?.cleanup).toBe('logout'));
    expect(s.log).toEqual(['alert:'+A+P,'secret:'+A+P,'forget:'+A+P]); expect(s.births).toEqual(new Set([A+NEXT,B+Q]));
    expect(e.lastReceipt).toEqual({op:'cleaned',serverId:A,profile:P,authEpoch:2});expect(e.rows.get(B)).toEqual(record(B,Q,'https://same.invalid/b/'));});
  test('unknown profile never infers empty from a missing file or globally wipes; restart retries after actual eraser success',async()=>{const {c,e,s}=await create();e.rows.set(A,record());
    await expect(c.cleanup(A,'remove',()=>{})).rejects.toThrow('CLEANUP_PENDING');expect(e.log).not.toContain('native:cleaned');
    expect(e.rows.get(A)?.cleanup).toBe('remove');await c.stop();s.scoped=true;await create(e,s);expect(e.rows.size).toBe(0);expect(e.lastReceipt.profile).toBe(P);});
  test('independent asset/notification failures block native ack and do not skip the other cleanup',async()=>{const {c,e,s}=await create();await c.add(record().url,'A');s.errAlert=true;
    await expect(c.cleanup(A,'remove',()=>{})).rejects.toThrow('CLEANUP_PENDING');expect(s.log).toContain('secret:'+A+P);
    s.errAlert=false;s.errSecret=true;await expect(c.cleanup(A,'retry',()=>{})).rejects.toThrow();expect(e.lastReceipt).toBeUndefined();
    s.errSecret=false;await c.cleanup(A,'retry',()=>{});expect(e.rows.size).toBe(0);});
  test('crash/stale CAS cannot destroy the next allocation or fabricate a birth receipt',async()=>{const {c,e,s}=await create();e.rows.set(A,record());s.scoped=true;e.failReceipt=true;
    await expect(c.cleanup(A,'logout',()=>{})).rejects.toThrow('staleCleanup');expect(e.rows.get(A)?.profile).toBe(P);expect(s.births.size).toBe(0);});
  test('core calls are local typed requests; scoped preferences and clearing assets never call a website eraser',async()=>{const {c,e,s}=await create();
    await c.setting(A,21,'background',null);await c.setting('',22,'background',false);await c.clearPublic(A);await c.viewAlert(A);
    expect(e.requests).toContainEqual({op:'policy.set',scope:'server',serverId:A,expectedRevision:21,patch:{background:null}});
    expect(e.requests).toContainEqual({op:'policy.set',scope:'global',expectedRevision:22,patch:{background:false}});
    expect(e.log).toContain('ui:assets.gc');expect(e.log).toContain('ui:inbox.view');expect(s.log.length).toBe(0);await expect(c.viewAlert('https://x')).rejects.toThrow('INVALID_ACTION');});
});

describe('native connection settings; no browser transport or live reconnect',()=>{
  const direct:ProxyConfig={mode:'direct'};
  const http:ProxyConfig={mode:'http',host:'proxy.example',port:8080};
  const socks:ProxyConfig={mode:'socks5',host:'::1',port:1080};
  const state=(proxy:ProxyStatus,activeProxy:ProxyStatus,restartRequired:boolean):NetworkSettings=>({proxy,activeProxy,restartRequired});
  test('get and set use only the approved fields, retaining the active proxy until restart',async()=>{
    const {c,e,s}=await create();e.requests=[];e.log=[];
    e.replies.set('network.get',state(direct,direct,false));expect(await c.network()).toEqual(state(direct,direct,false));
    for(const proxy of [http,socks,direct]){
      const next=state(proxy,direct,proxy.mode!=='direct');e.replies.set('network.set',next);
      expect(await c.setNetwork(proxy)).toEqual(next);
    }
    expect(e.requests).toEqual([{op:'network.get'},{op:'network.set',proxy:http},{op:'network.set',proxy:socks},{op:'network.set',proxy:direct}]);
    expect(e.log).toEqual(['ui:network.get','ui:network.set','ui:network.set','ui:network.set']);expect(s.log).toEqual([]);
  });
  test('draft parsing trims fields, unwraps IPv6 and discards dormant fields when choosing direct',()=>{
    expect(proxyInput('http',' proxy.example ',' 8080 ')).toEqual(http);
    expect(proxyInput('socks5',' [::1] ','1080')).toEqual(socks);
    expect(proxyInput('socks5','::1','1080')).toEqual(socks);
    expect(proxyInput('direct','user:password@proxy.example','invalid')).toEqual(direct);
    for(const port of ['','0','65536','80.5','1e3','+80','-1','NaN','Infinity','0x50'])expect(()=>proxyInput('http','localhost',port)).toThrow('INVALID_PROXY');
    for(const hostname of ['','user:password@proxy.example','http://proxy.example','proxy.example/path','proxy.example?x','proxy.example#x','proxy%2eexample','proxy example','proxy\\example','[proxy.example]','[::1'] )expect(()=>proxyInput('http',hostname,'80')).toThrow('INVALID_PROXY');
    expect(()=>proxyInput('system','localhost','80')).toThrow('INVALID_PROXY');
    expect(proxyInput('http','127.0.0.1','1').port).toBe(1);expect(proxyInput('socks5','localhost','65535').port).toBe(65535);
  });
  test('credentials can be replaced or explicitly cleared without seeing the saved values', async () => {
    const { c,e } = await create(); e.requests = [];
    const redacted: ProxyStatus = { ...http, hasCredentials: true };
    const credentials = proxyCredentialInput('http','sample','密码');
    const restarted = state(redacted,redacted,false);
    e.replies.set('network.get',restarted);
    expect(await c.network()).toEqual(restarted);
    const replacement = state(redacted,redacted,true);
    e.replies.set('network.set',replacement);
    expect(await c.setNetwork(http,credentials)).toEqual(replacement);
    const removed = state(http,redacted,true);
    e.replies.set('network.set',removed);
    expect(await c.setNetwork(http,null)).toEqual(removed);
    expect(e.requests).toEqual([{op:'network.get'},{op:'network.set',proxy:http,credentials},
      {op:'network.set',proxy:http,credentials:null}]);
  });
  test('invalid credential pairs never cross the host boundary', async () => {
    const { c,e } = await create(); e.requests = [];
    for (const credentials of [
      { username: '', password: 'pass' }, { username: 'name', password: '' }, { username: 'name:', password: 'pass' },
      { username: 'name', password: 'bad\u0085' }, { username: 'name', password: '密码'.repeat(43) },
      { username: 'name', password: '\ud800' }, { username: 'name', password: 'pass', spare: 1 }
    ]) await expect(c.setNetwork(http,credentials)).rejects.toThrow('INVALID_PROXY_CREDENTIALS');
    await expect(c.setNetwork(direct,{username:'name',password:'pass'})).rejects.toThrow('INVALID_PROXY_CREDENTIALS');
    expect(e.requests).toEqual([]);
    expect(proxyCredentialInput('socks5','name:scope','😂'.repeat(63)+'abc').password).toBe('😂'.repeat(63)+'abc');
  });
  test('routing payload rejects embedded credentials, PAC, wrong shapes and invalid ports',async()=>{
    const {c,e}=await create();e.requests=[];
    for(const proxy of [null,[],{},'direct',{mode:'system'},{mode:'direct',host:'discard-me'},
      {...http,username:'name'},{...http,password:'secret'},{...http,pac:'https://proxy.invalid/pac'},
      {...http,host:'user:secret@proxy.example'},{...http,host:' proxy.example'},{...http,host:'proxy.example\n'},
      {...http,port:'8080'},{...http,port:0},{...http,port:-1},{...http,port:65536},{...http,port:80.5},{...http,port:NaN},
      {mode:'http',host:'proxy.example'},{mode:'socks5',port:1080}]){
      await expect(c.setNetwork(proxy as ProxyConfig)).rejects.toThrow('INVALID_PROXY');
    }
    expect(e.requests).toEqual([]);
  });
  test('both methods reject incomplete, extended or internally inconsistent network replies',async()=>{
    const {c,e}=await create();
    for(const reply of [null,[],{},'direct',{proxy:direct,activeProxy:direct},
      {...state(direct,direct,false),restartRequired:'false'},state(direct,direct,true),state(http,direct,false),
      {...state(direct,direct,false),password:'secret'},state({mode:'direct',host:'unexpected'},direct,false),
      {proxy:{...http,password:'secret'},activeProxy:direct,restartRequired:true},
      state({...direct,hasCredentials:true},direct,true),state({...http,hasCredentials:false},direct,true),
      state({...http,hasCredentials:true},http,false),
      {proxy:direct,activeProxy:{...http,pac:'https://proxy.invalid/pac'},restartRequired:true},
      {proxy:direct,activeProxy:[],restartRequired:true},
      {proxy:{...http,port:65536},activeProxy:direct,restartRequired:true},
      {proxy:{...http,port:'8080'},activeProxy:direct,restartRequired:true},
      {proxy:{...http,host:'https://proxy.invalid'},activeProxy:direct,restartRequired:true}]){
      e.replies.set('network.get',reply);e.replies.set('network.set',reply);
      await expect(c.network()).rejects.toThrow('BAD_NETWORK_SETTINGS');
      await expect(c.setNetwork(direct)).rejects.toThrow('BAD_NETWORK_SETTINGS');
    }
  });
  test('a new process may report the saved proxy as active; resetting to direct requires another restart',async()=>{
    const {c,e}=await create();e.replies.set('network.get',state(socks,socks,false));expect((await c.network()).restartRequired).toBe(false);
    e.replies.set('network.set',state(direct,socks,true));expect(await c.setNetwork(direct)).toEqual(state(direct,socks,true));
  });
  test('HTTP presentation handles case and whitespace without enabling an unqualified ArkWeb partition',async()=>{
    expect(isPlainHttp(' HTTP://same.invalid/a/ ')).toBe(true);expect(isPlainHttp('https://same.invalid/')).toBe(false);
    expect(isPlainHttp('https://same.invalid/http://other/')).toBe(false);expect(isPlainHttp('')).toBe(false);
    const {c,e}=await create();const row=await c.add(' http://same.invalid/a/ ','HTTP');await c.select(row.id,true);
    expect(e.requests).toContainEqual({op:'add',url:'http://same.invalid/a/',name:'HTTP'});
    expect(c.supports(row)).toBe(false);await expect(c.openPane(row.id)).rejects.toThrow('PARTITION_UNVERIFIED');expect(e.log).not.toContain('ui:open');
  });
});

test('legacy socket consent needs an explicit live action and the current verified NF epoch',async()=>{
  const {c,e}=await create();
  const row={...record(),selected:true,userId:'subject'};
  e.rows.set(A,row); e.requests=[]; e.log=[];
  e.replies.set('service.status',{verified:false,authEpoch:1,legacySocketConsent:false});
  expect(await c.legacyConsent(row)).toBeNull();
  await expect(c.setLegacyConsent(row,true,()=>true)).rejects.toThrow('STALE_SCOPE');
  e.replies.set('service.status',{verified:true,authEpoch:2,legacySocketConsent:false});
  await expect(c.setLegacyConsent(row,true,()=>true)).rejects.toThrow('STALE_SCOPE');
  e.replies.set('service.status',{verified:true,authEpoch:1,legacySocketConsent:false});
  expect(await c.legacyConsent(row)).toBe(false);
  let checks=0;
  await expect(c.setLegacyConsent(row,true,()=>++checks===1)).rejects.toThrow('STALE_SCOPE');
  expect(e.log).not.toContain('native:service.streaming');
  for(const allow of [true,false]){
    e.replies.set('service.streaming',{allowed:allow});
    await c.setLegacyConsent(row,allow,()=>true);
  }
  expect(e.requests.filter(r=>r.op==='service.streaming')).toEqual([
    {op:'service.streaming',serverId:A,authEpoch:1,allow:true},{op:'service.streaming',serverId:A,authEpoch:1,allow:false}
  ]);
  expect(e.log.filter(op=>op==='native:service.streaming')).toHaveLength(2);
});

describe('native-only text projection',()=>{
  const example:ReaderPage={status:'offline',confirmedAt:1730000000,expiresAt:1730003600,rows:[{id:'object',stream:'main',role:'assistant',seq:4,time:null,blocks:[{kind:'text',text:'<b>plain text</b>'},{kind:'tool',text:'secret output'},{kind:'new',text:'not projected'}]}],beforeSeq:3,anchorLost:false};
  test('a projection obeys its own returned display deadline, without conflating an online snapshot with cache',()=>{
    const now=example.confirmedAt!*1000, expiresAt=example.confirmedAt!+5;
    expect(displayLeaseMs({...example,expiresAt},now)).toBe(5000);
    expect(displayLeaseMs({...example,expiresAt},now+5000)).toBe(0);
    expect(displayLeaseMs({...example,expiresAt},now-1000)).toBe(0);
    expect(displayLeaseMs({...example,expiresAt:undefined},now)).toBe(0);
    expect(displayLeaseMs({...example,status:'online',expiresAt:undefined},now)).toBe(60000);
    const snapshot:ReaderPage={...example,expiresAt,status:'syncing',source:'online'};
    expect(displayPage(snapshot).source).toBe('online');
    expect(displayLeaseMs(snapshot,now)).toBe(5000);
  });
  test('unknown, denied, missing freshness and oversize results cannot disclose rows',()=>{for(const status of ['locked','lostAccess','unavailable','firstSync','future'])expect(displayPage({...example,status}).rows).toEqual([]);
    expect(displayPage({...example,confirmedAt:null}).rows).toEqual([]);expect(displayPage({...example,rows:Array(101).fill(example.rows[0])})).toEqual(lockedPage());});
  test('only a deliberate open carries manual intent; preview, page and release are handle-scoped',async()=>{
    const {c,e}=await create(); e.requests=[];
    e.replies.set('reader.open',{paneHandle:17,preview:example});
    e.replies.set('reader.preview',example);e.replies.set('reader.page',example);e.replies.set('reader.view',example);
    const opened=await c.openRead(A,'n',false); const pane=opened.pane!;
    expect(opened.preview.rows[0].blocks).toEqual([{kind:'text',text:'<b>plain text</b>'},{kind:'tool'},{kind:'unknown'}]);
    await c.previewRead(pane);await c.previewRead(pane,4);await c.read(pane,4);await c.read(pane);await c.releaseRead(pane);
    e.replies.set('reader.open',{paneHandle:18,preview:example});
    await c.openRead(A,'n',true);
    const bound={serverId:A,narratorId:'n',paneHandle:17};
    expect(e.requests).toEqual([
      {op:'reader.open',serverId:A,narratorId:'n',manual:false},
      {op:'reader.preview',...bound},{op:'reader.preview',...bound,beforeSeq:4},
      {op:'reader.page',...bound,beforeSeq:4},{op:'reader.view',...bound},
      {op:'reader.release',...bound},{op:'reader.open',serverId:A,narratorId:'n',manual:true}
    ]);
  });
  test('a late open releases only its captured handle even when a new pane has the same narrator',async()=>{
    const {c,e}=await create(); e.requests=[];
    let live=true, finish=()=>{};
    const delay=new Promise<void>(resolve=>{finish=resolve;});
    const original=e.call.bind(e);
    e.call=async (h,body)=>{const reply=await original(h,body); if(JSON.parse(body).manual===true) await delay; return reply;};
    e.replies.set('reader.open',{paneHandle:9,preview:example});
    const old=c.openRead(A,'n',true,()=>live);
    live=false;
    e.replies.set('reader.open',{paneHandle:10,preview:example});
    const current=(await c.openRead(A,'n',false)).pane!;
    finish(); expect(await old).toEqual({pane:null,preview:lockedPage()});
    expect(e.requests.filter(r=>r.op==='reader.release')).toEqual([{op:'reader.release',serverId:A,narratorId:'n',paneHandle:9}]);
    await c.releaseRead(current);
    expect(e.requests.at(-1)).toEqual({op:'reader.release',serverId:A,narratorId:'n',paneHandle:10});
  });
  test('invalid pane handles, cursors and narrator IDs never cross the bridge',async()=>{
    const {c,e}=await create(); e.requests=[];
    for(const paneHandle of [null,0,-1,17.5,Number.MAX_SAFE_INTEGER+1,'17'])
      await expect(c.previewRead({serverId:A,narratorId:'n',paneHandle} as never)).rejects.toThrow('INVALID_READER_SCOPE');
    const pane={serverId:A,narratorId:'n',paneHandle:17};
    for(const edge of [0,-1,4.5,NaN]) await expect(c.read(pane,edge)).rejects.toThrow('INVALID_READER_SCOPE');
    expect(await c.openRead(A,'https://example.invalid',true)).toEqual({pane:null,preview:lockedPage()});
    expect(await c.openRead(A,'n',true,()=>false)).toEqual({pane:null,preview:lockedPage()});
    expect(e.requests).toEqual([]);
  });
  test('recent metadata and forgetting do not open a pane or create new manual tracking',async()=>{
    const {c,e}=await create(); e.requests=[];
    const recent={narratorId:'story',lastViewedAt:1730000000,trackingUntil:1730000900};
    e.replies.set('reader.recent',{items:[recent,{...recent,lastViewedAt:1},{...recent,narratorId:'https://x.invalid'},{...recent,narratorId:'future',trackingUntil:'bad'}]});
    expect(await c.recentRead(A)).toEqual([recent]);
    await c.forgetRead(A,'story');await c.forgetRead(A);
    expect(e.requests).toEqual([{op:'reader.recent',serverId:A},{op:'reader.forget',serverId:A,narratorId:'story'},{op:'reader.forget',serverId:A}]);
  });
  test('locked inbox ignores stray rows; action lookup is not a command/URL',async()=>{const {c,e}=await create();e.replies.set('inbox.list',{locked:true,items:[{actionId:A}]});expect(await c.inbox(A)).toEqual({locked:true,items:[]});expect(validId('A'.repeat(32))).toBe(false);});
});

test('Huawei settings catalogue assigns every existing option exactly once and hides device-only categories for an instance', async () => {
  const ui=await Bun.file(new URL('../entry/src/main/ets/pages/PreferencePanel.ets',import.meta.url)).text();
  const keys=[...ui.matchAll(/new Option\('([^']+)'/g)].map(row=>row[1]);
  const categories=[...ui.matchAll(/new PreferenceCategory\('([^']+)'.*?\[(.*?)\](,true)?\)/g)];
  expect(categories.map(row=>row[1])).toEqual(['appearance','connection','sync','notifications','storage','about']);
  expect(categories.filter(row=>!row[3]).map(row=>row[1])).toEqual(['sync','notifications','storage']);
  const placed=categories.flatMap(row=>[...row[2].matchAll(/'([^']+)'/g)].map(key=>key[1]));
  expect(placed.sort()).toEqual(keys.sort());
  expect(new Set(placed).size).toBe(keys.length);
  expect(ui).toContain("if (group.id === 'connection' && !this.serverId)");
});
