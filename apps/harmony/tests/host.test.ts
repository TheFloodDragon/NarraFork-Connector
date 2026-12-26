import { describe, expect, test } from 'bun:test';
import { Connector, NOTIFICATION_KEYS, displayLeaseMs, displayPage, showHttpWarning, lockedPage, loginSnapshot, notificationCategoryAllowed,
  notificationPolicyReply, notificationSettingAvailable, notificationSwitch, proxyCredentialInput, proxyInput, validId } from '../entry/src/main/ets/host/Connector';
import type { Bridge, Isolation, NetworkSettings, Policy, ProxyConfig, ProxyStatus, ReaderPage, Scalar, Server, Setting } from '../entry/src/main/ets/host/Connector';
import { PendingAccountPair, PENDING_PAIR_TTL_MS } from '../entry/src/main/ets/host/PendingAccountPair';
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
  test('HTTP inspection is local, keeps raw spelling, and only hides on a boolean false',async()=>{
    const {c,e}=await create();e.requests=[];
    const local='http://[fd00::1]:8080/team/', ambiguous='HTTP://127.1:80/';
    e.replies.set('network.inspect',{warnHttp:false});
    expect(await c.inspectHttp(' '+local+' ')).toBe(false);
    expect(showHttpWarning(local,false)).toBe(false);
    expect(showHttpWarning(local)).toBe(true);
    expect(await c.inspectHttp('http://localhost@public.example/')).toBe(true);
    expect(await c.inspectHttp('https://example.org/')).toBe(false);
    e.replies.set('network.inspect',{warnHttp:true});
    expect(await c.inspectHttp(ambiguous)).toBe(true);
    expect(e.requests).toEqual([{op:'network.inspect',url:local},{op:'network.inspect',url:ambiguous}]);
    for (const value of [null,{}, {warnHttp:'false'}]) {
      e.replies.set('network.inspect',value);expect(await c.inspectHttp(local)).toBe(true);
    }
    await c.stop();expect(await c.inspectHttp(local)).toBe(true);
  });
  test('HTTP presentation handles case and whitespace without enabling an unqualified ArkWeb partition',async()=>{
    expect(showHttpWarning(' HTTP://same.invalid/a/ ')).toBe(true);expect(showHttpWarning('https://same.invalid/')).toBe(false);
    expect(showHttpWarning('https://same.invalid/http://other/')).toBe(false);expect(showHttpWarning('')).toBe(false);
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

const preferenceSource=()=>Bun.file(new URL('../entry/src/main/ets/pages/PreferencePanel.ets',import.meta.url)).text();
// Execute the actual snapshot/reset helpers without importing ArkUI or claiming SDK build evidence.
function preferenceHarness(ui:string,core:Connector, exerciseWrites=false) {
  const methods=['groups','activeGroup','scopeMatches','policyEditable','editable','options','resettable','clearResetDraft','prepareReset','resetVisible','canReset','resetDescription','update',
    'legacyCharging','canRecoverCharging','clearCharging','prepareCharging','recoverCharging','advanced','visibleOptions','visibleGroups','foregroundReasons','trackingHint','changeCategory','inheritedLabel','selectValue','label','timeKey',
    'policyReply','policyMatches','allowPolicyPatch','rememberPolicy','clearPolicy','writePolicy','applyPolicyDraft','discardPolicyDraft','policyStatusText','conceal','clearProxyCredentialsDraft','syncNoticeSettings',
    'target','layoutTarget','currentTarget','specialTargets','availableTarget','directoryTargets','searchTargets','rowId','directoryId','searchId','scrollOffset','cancelLocation','invalidateLayout','clearNavigation',
    'search','toggleAdvanced','locate','applyLocation','queueLocation','recordContent','recordLayout','recordPosition','restoreLocation','reload','aboutToDisappear'];
  const declarations=methods.map(name=>{
    const start=ui.indexOf(name==='aboutToDisappear'?`  ${name}(`:`  private ${name}(`);expect(start).toBeGreaterThanOrEqual(0);
    const open=ui.indexOf('{',start);let end=open+1,depth=1;
    while(depth>0&&end<ui.length){if(ui[end]==='{')depth++;else if(ui[end]==='}')depth--;end++;}
    expect(depth).toBe(0);return ui.slice(start,end);
  });
  const catalogue=ui.slice(ui.indexOf('class Option {'),ui.indexOf('@Component'));
  const js=new Bun.Transpiler({loader:'ts'}).transformSync(`${catalogue}\nclass PreferenceModel {\n${declarations.join('\n')}\n}`);
  const noticeUpdates:Policy[]=[];
  const liveHost={core:core as Connector|undefined,notificationSettingsChanged:async(policy:Policy)=>{noticeUpdates.push(policy);},recheck:async()=>{}};
  const appearances:Policy[]=[],frames:(()=>void)[]=[],focus:string[]=[],scroll:{xOffset:number,yOffset:number,animation:boolean}[]=[];
  const panel=new Function('host','applyAppearance','setTimeout','NOTIFICATION_KEYS','notificationSettingAvailable',`${js}\nreturn new PreferenceModel();`)(liveHost,
    (policy:Policy,_context:unknown,owner:Connector)=>{if(owner.acceptGlobalAppearance(policy))appearances.push(policy);},
    (job:()=>void)=>{frames.push(job);return frames.length;},NOTIFICATION_KEYS,notificationSettingAvailable);
  const pending:Promise<void>[]=[];
  Object.assign(panel,{serverId:A,profile:'',authEpoch:0,selected:false,generation:1,values:null,busy:false,confirm:'',message:'',resetKeys:[],resetNames:[],query:'',advancedOpen:false,category:'',wide:false,
    targetKey:'',layoutVersion:0,readyLayout:-1,advancedCategories:[],directoryTarget:null,directoryOffset:0,entryTarget:null,pendingTarget:null,pendingFocus:'',pendingOffset:-1,navigationSerial:0,navigationVisible:true,rowPositions:{},contentTop:undefined,legacy:null,
    chargingConfirm:false,chargingRevision:-1,chargingGeneration:-1,chargingCore:undefined,
    resetRevision:-1,resetServerId:'',resetGeneration:-1,resetCore:undefined,t:(zh:string,_en:string)=>zh,run:(job:()=>Promise<void>)=>{pending.push(job());}});
  let scrollY=0;
  panel.scroller={currentOffset:()=>({xOffset:0,yOffset:scrollY}),scrollTo:(options:{xOffset:number,yOffset:number,animation:boolean})=>{scroll.push(options);scrollY=options.yOffset;}};
  panel.getUIContext=()=>({getFocusController:()=>({requestFocus:(id:string)=>{focus.push(id);}})});
  panel.policyDrafts={};panel.policyStatus='';panel.ctx=()=>({});panel.reveal=true;
  const reads:number[]=[];panel.load=async(gen:number)=>{reads.push(gen);};
  panel.loadAccount=async()=>{}; // This extracted fixture isolates preference navigation, not account authorization.
  const actualReload=panel.reload.bind(panel);
  panel.reloadCalls=0;panel.reload=()=>{panel.reloadCalls++;panel.generation++;};
  if(exerciseWrites){const write=panel.writePolicy.bind(panel);panel.writePolicy=(patch:Record<string,Scalar|null>)=>{const job=write(patch);pending.push(job);return job;};}
  else panel.writePolicy=(patch:Record<string,Scalar|null>)=>{const job=core.patchSettings(panel.serverId,panel.values.revision,patch);pending.push(job);return job;};
  return {panel,pending,liveHost,appearances,noticeUpdates,frames,focus,scroll,reads,actualReload,setScroll:(value:number)=>{scrollY=value;},flushFrames:()=>{while(frames.length)frames.shift()!();}};
}
const policySetting=(value:Scalar,override:Scalar|null=value,metadata:Partial<Setting>={}):Setting=>
  ({value,override,source:override===null?'global':'server',...metadata});
const serverPolicy=(settings:Record<string,Setting>,revision=21):Policy=>({revision,scope:'server',serverId:A,settings,blockedReasons:[]});

test('warm unread entries never imply a manual view or authorize a malformed route', async()=>{
  const {c,e}=await create();e.requests=[];
  e.replies.set('reader.recent',{items:[],preparedUnread:['warm','warm','second']});
  expect(await c.readerDirectory(A)).toEqual({items:[],preparedUnread:['warm','second']});
  for(const preparedUnread of [['warm','bad/link'],Array(51).fill('warm'),['https://invalid/'],{}]) {
    e.replies.set('reader.recent',{items:[],preparedUnread});
    expect((await c.readerDirectory(A)).preparedUnread).toEqual([]);
  }
  expect(e.requests.every(item=>item.op==='reader.recent')).toBe(true);
});
describe('Huawei executable preferences and preservation of hidden historical overrides',()=>{
  test('retired shared settings and rebuild have no UI entry; unsupported host settings never become editing entries',async()=>{
    const ui=await preferenceSource(),keys=[...ui.matchAll(/new Option\('([^']+)'/g)].map(row=>row[1]);
    for(const key of ['git','tasks','prefetch','gitLimit','gitIntervalSeconds','taskIntervalSeconds','publicBudgetMiB','accelerate','notifyDone','notifyReview','allowApprove']) {
      expect(keys).not.toContain(key);expect(ui).not.toContain(`'${key}'`);
    }
    for(const key of ['background','status','messages','chat','review','quietEnabled','quietStart','quietEnd','reduceMotion','chargingOnly','respectPowerSaving','quickOutline','quickPlan'])expect(keys).not.toContain(key);
    for(const key of ['autoFollowActive','autoFollowUnread','pauseAll','unmeteredOnly','cacheMessages','offlineLeaseMinutes','hotLimit','activityLimit',...NOTIFICATION_KEYS])expect(keys).toContain(key);
    expect(ui).toContain('notificationPermission()');expect(ui).toContain('requestNotificationPermission(this.ctx())');
    expect(ui).toContain('Only this explicit click requests permission');expect(ui).toContain('no unverified approval buttons');
    expect(ui).not.toMatch(/Request rebuild|请求重建索引|\.rebuild\s*\(|\.reset\s*\(|policy\.reset/);
    expect(ui).toContain('this.prepareReset()');expect(ui).toContain('this.resetNames.join');
    expect(ui).toContain('this.writePolicy(patch)');expect(ui).toContain('core.saveSettings(id,revision,patch)');
    expect(ui).toContain('core.setLegacyConsent');expect(ui).toContain('core.usage(this.serverId)');
    expect(ui).toContain('THIRD-PARTY-NOTICES.txt');
    const controls=ui.slice(ui.indexOf('  clearControls()'),ui.indexOf('  categoryDetail('));
    expect(controls).toContain('core.clearPublic(id)');expect(controls).toContain('core.clearReader(id)');
    expect(controls).toContain('登录');expect(controls).toContain('Sign-in');
    expect(controls).toContain('不执行清理');expect(controls).toContain('缓存仍按恢复后的配额和期限管理');
    expect(controls).toContain('Unlisted, hidden or read-only overrides');
    expect(controls).not.toContain('账号与缓存保持不变');expect(controls).not.toContain('account and cache stay intact');
    expect(controls).not.toMatch(/cleanup\(|logout|clearSecrets|clearAlerts|clearAllCookies|deleteAllData/);
  });
  test('batch patches use a single existing policy.set with the supplied revision, never a site eraser',async()=>{
    const {c,e,s}=await create();e.requests=[];
    await c.patchSettings(A,21,{background:null,chat:null});await c.patchSettings('',22,{background:false,activityLimit:0});
    expect(e.requests).toEqual([
      {op:'policy.set',scope:'server',serverId:A,expectedRevision:21,patch:{background:null,chat:null}},
      {op:'policy.set',scope:'global',expectedRevision:22,patch:{background:false,activityLimit:0}}
    ]);expect(s.log).toEqual([]);
  });
  test('reset names only available editable local overrides, preserving unsupported, unknown and readonly rows',async()=>{
    const {c,e,s}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);
    const snapshot:Policy&{resetKeys:string[]}=Object.assign(serverPolicy({
      autoFollowActive:policySetting(true,true,{type:'boolean',scope:'both',editable:true,readOnly:false}),
      activityLimit:policySetting(0,0,{type:'integer'}),retentionDays:policySetting(0,0,{type:'integer'}),
      cacheMessages:policySetting(true,true,{readOnly:true}),messageBudgetMiB:policySetting(32,32,{editable:false}),
      hotLimit:policySetting(6,6,{type:'futureInteger'}),offlineLeaseMinutes:{value:15,source:'server'} as Setting,
      pauseAll:policySetting(true,true,{scope:'globalOnly'}),chargingOnly:policySetting(true,true,{scope:'globalOnly'}),
      background:policySetting(true),chat:policySetting(true),sound:policySetting(true),
      keySave:policySetting('Ctrl+S','Ctrl+S',{type:'shortcut'}),git:policySetting(true),futureHidden:policySetting(true)
    }),{resetKeys:['futureHidden','git','sound','messages','keySave']});
    panel.values=snapshot;panel.prepareReset();
    expect(panel.confirm).toBe('reset');expect(panel.resetRevision).toBe(21);expect(panel.resetServerId).toBe(A);
    expect(panel.resetKeys).toEqual(['autoFollowActive','activityLimit','retentionDays']);
    expect(panel.resetNames).toEqual(['自动跟踪活跃叙述者','总跟踪预算','正文保留天数']);expect(e.requests).toEqual([]);
    panel.resetVisible();await Promise.all(pending);
    expect(e.requests).toEqual([{op:'policy.set',scope:'server',serverId:A,expectedRevision:21,patch:{autoFollowActive:null,activityLimit:null,retentionDays:null}}]);
    for(const key of ['futureHidden','git','sound','background','chat','cacheMessages','messageBudgetMiB','chargingOnly','keySave'])expect(snapshot.settings[key].override).not.toBeNull();
    expect(s.log).toEqual([]);
    panel.update('futureHidden',null);panel.update('git',null);panel.update('cacheMessages',null);panel.update('pauseAll',null);panel.update('chargingOnly',null);
    expect(e.requests).toHaveLength(1);
  });
  test('setting and whole-policy permission hints are boolean and fail closed when malformed, while absence stays compatible',async()=>{
    const ui=await preferenceSource(),{c,e}=await create();e.requests=[];
    for(const location of ['setting','policy'])for(const field of ['editable','readOnly']) {
      for(const value of [undefined,true,false,null,0,1,'true','false',{},[]]) {
        const {panel,pending}=preferenceHarness(ui,c);
        const setting=(location==='setting'?{...policySetting(true),[field]:value}:policySetting(true)) as unknown as Setting;
        const snapshot=serverPolicy({autoFollowActive:setting});
        panel.values=location==='policy'?{...snapshot,[field]:value}:snapshot;panel.prepareReset();
        const allowed=value===undefined||(field==='editable'?value===true:value===false);
        expect(panel.resetKeys).toEqual(allowed?['autoFollowActive']:[]);
        expect(panel.options(panel.groups().find((group:any)=>group.id==='sync')).map((opt:any)=>opt.key)).toContain('autoFollowActive');
        panel.update('autoFollowActive',false);await Promise.all(pending);
        expect(e.requests.length).toBe(allowed?1:0);e.requests=[];
      }
    }
  });
  test('snapshot scope requires an exact server ID or explicit global null, never a missing legacy field',async()=>{
    const ui=await preferenceSource(),{c,e}=await create();e.requests=[];
    for(const id of [undefined,null,'',B]) {
      const {panel,pending}=preferenceHarness(ui,c);panel.values={...serverPolicy({autoFollowActive:policySetting(true)}),serverId:id};
      panel.prepareReset();panel.resetVisible();panel.update('autoFollowActive',false);
      expect(panel.resetKeys).toEqual([]);expect(pending).toEqual([]);
    }
    const {panel}=preferenceHarness(ui,c);panel.serverId='';
    const global:Policy={revision:21,scope:'global',serverId:null,settings:{autoFollowActive:policySetting(true)},blockedReasons:[]};
    expect(panel.scopeMatches(global)).toBe(true);expect(panel.resettable(global).map((opt:any)=>opt.key)).toEqual(['autoFollowActive']);
    for(const id of [undefined,'',A])expect(panel.scopeMatches({...global,serverId:id})).toBe(false);
    expect(e.requests).toEqual([]);
  });
  test('a changed scope, revision, generation or confirmation cannot send the frozen reset draft',async()=>{
    const ui=await preferenceSource(),{c,e}=await create();e.requests=[];
    for(const change of [
      (panel:any)=>{panel.serverId=B;},(panel:any)=>{panel.generation++;},
      (panel:any)=>{panel.values={...panel.values,revision:22};},(panel:any)=>{panel.confirm='';},
      (panel:any)=>{panel.values={...panel.values,serverId:B};},(panel:any)=>{delete panel.values.serverId;},(panel:any)=>{panel.busy=true;},
      (panel:any)=>{panel.values.readOnly=true;},(panel:any)=>{panel.values.editable=false;},
      (panel:any)=>{panel.values.readOnly='false';},(panel:any)=>{panel.values.editable=null;}
    ]) {
      const {panel,pending}=preferenceHarness(ui,c);panel.values=serverPolicy({autoFollowActive:policySetting(true)});
      panel.prepareReset();change(panel);panel.resetVisible();expect(pending).toEqual([]);
    }
    const {panel,pending}=preferenceHarness(ui,c);panel.values=serverPolicy({status:policySetting(true,null),futureHidden:policySetting(true)});
    panel.prepareReset();panel.resetVisible();expect(panel.confirm).toBe('');expect(panel.resetKeys).toEqual([]);expect(pending).toEqual([]);
    expect(e.requests).toEqual([]);
  });
  test('every confirmed key must remain visible, editable and overridden even when the revision is unchanged',async()=>{
    const ui=await preferenceSource(),{c,e}=await create();e.requests=[];
    for(const change of [
      (panel:any)=>{panel.values.settings.autoFollowActive.readOnly=true;},(panel:any)=>{panel.values.settings.autoFollowActive.editable=false;},
      (panel:any)=>{panel.values.settings.autoFollowActive.readOnly='false';},(panel:any)=>{panel.values.settings.autoFollowActive.override=null;},
      (panel:any)=>{delete panel.values.settings.autoFollowActive.override;},(panel:any)=>{panel.values.settings.autoFollowActive.scope='globalOnly';},
      (panel:any)=>{delete panel.values.settings.autoFollowActive;},(panel:any)=>{panel.values.settings.autoFollowActive.type='unknown';}
    ]) {
      const {panel,pending}=preferenceHarness(ui,c);panel.values=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(false)});
      panel.prepareReset();expect(panel.resetKeys).toEqual(['autoFollowActive','cacheMessages']);change(panel);
      expect(panel.values.revision).toBe(21);panel.resetVisible();expect(pending).toEqual([]);
    }
    expect(e.requests).toEqual([]);
  });
  test('later resettable keys never expand the list already named in the reset confirmation',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);
    panel.values=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(true,null)});panel.prepareReset();
    expect(panel.resetKeys).toEqual(['autoFollowActive']);expect(panel.resetNames).toEqual(['自动跟踪活跃叙述者']);
    panel.values.settings.cacheMessages.override=true;panel.values.settings.cacheMessages.source='server';panel.values.settings.activityLimit=policySetting(0);
    expect(panel.values.revision).toBe(21);panel.resetVisible();await Promise.all(pending);
    expect(e.requests).toEqual([{op:'policy.set',scope:'server',serverId:A,expectedRevision:21,patch:{autoFollowActive:null}}]);
    expect(panel.resetKeys).toEqual(['autoFollowActive']);expect(panel.resetNames).toEqual(['自动跟踪活跃叙述者']);
  });
  test('revision conflicts remain rejected without rebasing or retrying the null patch',async()=>{
    class ConflictStub extends EngineStub {
      exec(native:boolean,handle:string,raw:string) {
        const result=super.exec(native,handle,raw);
        return JSON.parse(raw).op==='policy.set'?JSON.stringify({ok:false,error:'revisionConflict'}):result;
      }
    }
    const {c,e,s}=await create(new ConflictStub());e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);
    panel.values=serverPolicy({autoFollowActive:policySetting(true)});panel.prepareReset();panel.resetVisible();
    await expect(pending[0]).rejects.toThrow('revisionConflict');
    expect(e.requests).toEqual([{op:'policy.set',scope:'server',serverId:A,expectedRevision:21,patch:{autoFollowActive:null}}]);expect(s.log).toEqual([]);
  });
  test('clearing public or private reader caches leaves login, credentials and site storage intact',async()=>{
    const {c,e,s}=await create();e.requests=[];await c.clearPublic(A);await c.clearReader(A);
    expect(e.requests).toEqual([{op:'assets.clear',serverId:A},{op:'assets.gc',serverId:A},{op:'reader.clear',serverId:A}]);expect(s.log).toEqual([]);
  });
});

const globalPolicy=(settings:Record<string,Setting>,revision=21):Policy=>({revision,scope:'global',serverId:null,settings,blockedReasons:[]});
const chargingSetting=(metadata:Partial<Setting>={}):Setting=>({value:true,override:true,parentValue:false,source:'global',scope:'globalOnly',type:'boolean',...metadata});

describe('Huawei host capabilities, explicit legacy charging recovery and advanced presentation',()=>{
  test('only an actual saved global charging override qualifies; inactive or malformed rows never do',async()=>{
    const {c,e}=await create();e.requests=[];const ui=await preferenceSource();
    for(const metadata of [{},{value:false},{value:'true'},{override:null},{override:false},{source:'builtin'},{source:'server'},
      {type:'choice'},{scope:'both'},{parentValue:true},{parentValue:undefined}]) {
      const {panel,pending}=preferenceHarness(ui,c);panel.serverId='';panel.values=globalPolicy({chargingOnly:chargingSetting(metadata as Partial<Setting>)});
      expect(panel.legacyCharging()!==null).toBe(Object.keys(metadata).length===0);expect(pending).toEqual([]);
    }
    const {panel}=preferenceHarness(ui,c);panel.serverId='';
    for(const values of [globalPolicy({}),{...globalPolicy({chargingOnly:chargingSetting()}),serverId:A},
      {...globalPolicy({chargingOnly:chargingSetting()}),revision:-1},{...globalPolicy({chargingOnly:chargingSetting()}),revision:1.5},
      {...globalPolicy({chargingOnly:chargingSetting()}),settings:null}]) {panel.values=values;expect(panel.legacyCharging()).toBeNull();}
    panel.values=globalPolicy({chargingOnly:chargingSetting()});panel.serverId=A;expect(panel.legacyCharging()).toBeNull();expect(e.requests).toEqual([]);
  });
  test('inspection and preparation never write; explicit confirmation clears only charging with the captured revision',async()=>{
    const {c,e,s}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);panel.serverId='';
    const before=globalPolicy({chargingOnly:chargingSetting(),autoFollowActive:policySetting(true,true,{source:'global'}),reduceMotion:policySetting(true)});
    panel.values=before;expect(panel.legacyCharging()).not.toBeNull();expect(panel.canRecoverCharging()).toBe(true);
    panel.query='chargingOnly';expect(panel.visibleGroups().map((group:any)=>group.id)).toEqual(['sync']);
    expect(panel.visibleOptions(panel.groups().find((group:any)=>group.id==='sync'))).toEqual([]);expect(e.requests).toEqual([]);
    panel.prepareCharging();expect(panel.chargingConfirm).toBe(true);expect(panel.chargingRevision).toBe(21);expect(pending).toEqual([]);expect(e.requests).toEqual([]);
    panel.recoverCharging();await Promise.all(pending);panel.recoverCharging();
    expect(e.requests).toEqual([{op:'policy.set',scope:'global',expectedRevision:21,patch:{chargingOnly:null}}]);
    expect(panel.chargingConfirm).toBe(false);expect(before.settings.autoFollowActive.value).toBe(true);expect(before.settings.reduceMotion.value).toBe(true);expect(s.log).toEqual([]);
  });
  test('cancelling or changing scope, generation, revision, permission, saved row or core suppresses recovery',async()=>{
    const {c,e}=await create();e.requests=[];const ui=await preferenceSource();
    const changes=[(p:any)=>p.clearCharging(),(p:any)=>{p.serverId=A;},(p:any)=>{p.generation++;},(p:any)=>{p.values.revision++;},
      (p:any)=>{p.values.serverId=A;},(p:any)=>{p.values.scope='server';},(p:any)=>{p.values.readOnly=true;},(p:any)=>{p.values.editable=false;},
      (p:any)=>{p.values.settings.chargingOnly.readOnly=true;},(p:any)=>{p.values.settings.chargingOnly.editable='true';},
      (p:any)=>{p.values.settings.chargingOnly.value=false;},(p:any)=>{p.values.settings.chargingOnly.override=null;},
      (p:any)=>{p.values.settings.chargingOnly.source='builtin';},(p:any)=>{p.values.settings.chargingOnly.parentValue=true;},
      (p:any)=>{delete p.values.settings.chargingOnly;},(p:any)=>{p.busy=true;},(_p:any,h:any)=>{h.core=undefined;}];
    for(const change of changes){const {panel,pending,liveHost}=preferenceHarness(ui,c);panel.serverId='';panel.values=globalPolicy({chargingOnly:chargingSetting()});
      panel.prepareCharging();change(panel,liveHost);panel.recoverCharging();expect(pending).toEqual([]);}
    expect(e.requests).toEqual([]);
  });
  test('readonly and malformed permission flags still show the saved restriction but cannot clear it',async()=>{
    const {c,e}=await create();e.requests=[];const ui=await preferenceSource();
    for(const location of ['row','policy'])for(const [key,blocked] of [['editable',false],['readOnly',true],['editable','true'],['readOnly','false'],['editable',null],['readOnly',null]]) {
      const {panel,pending}=preferenceHarness(ui,c);panel.serverId='';panel.values=globalPolicy({chargingOnly:chargingSetting()});
      if(location==='row')panel.values.settings.chargingOnly[key]=blocked;else panel.values[key]=blocked;
      expect(panel.legacyCharging()).not.toBeNull();expect(panel.canRecoverCharging()).toBe(false);panel.prepareCharging();panel.recoverCharging();expect(pending).toEqual([]);
    }
    expect(e.requests).toEqual([]);
  });
  test('hidden charging and unsupported settings never enter generic editors or bulk resets',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);panel.serverId='';
    panel.values=globalPolicy({chargingOnly:chargingSetting(),autoFollowActive:policySetting(true,true,{source:'global'}),sound:policySetting(true),reduceMotion:policySetting(true)});
    panel.query='chargingOnly';expect(panel.resettable(panel.values).map((opt:any)=>opt.key)).toEqual(['autoFollowActive']);
    panel.update('chargingOnly',false);panel.update('sound',false);panel.update('reduceMotion',false);expect(pending).toEqual([]);expect(e.requests).toEqual([]);
  });
  test('legacy charging CAS conflicts cannot replay or silently remove another setting',async()=>{
    class ConflictStub extends EngineStub {exec(native:boolean,handle:string,raw:string){const result=super.exec(native,handle,raw);
      return JSON.parse(raw).op==='policy.set'?JSON.stringify({ok:false,error:'revisionConflict'}):result;}}
    const {c,e,s}=await create(new ConflictStub());e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);panel.serverId='';
    panel.values=globalPolicy({chargingOnly:chargingSetting()});panel.prepareCharging();panel.recoverCharging();await expect(pending[0]).rejects.toThrow('revisionConflict');
    panel.recoverCharging();expect(e.requests).toEqual([{op:'policy.set',scope:'global',expectedRevision:21,patch:{chargingOnly:null}}]);expect(s.log).toEqual([]);
  });
  test('changing category invalidates charging confirmation without persisting the search input',async()=>{
    const {c,e}=await create();e.requests=[];const ui=await preferenceSource();const {panel,pending}=preferenceHarness(ui,c);panel.serverId='';
    panel.values=globalPolicy({chargingOnly:chargingSetting()});panel.query='chargingOnly';panel.prepareCharging();panel.changeCategory();panel.recoverCharging();
    expect(panel.chargingConfirm).toBe(false);expect(pending).toEqual([]);expect(e.requests).toEqual([]);
    expect(ui).toContain("this.clearProxyCredentialsDraft(); this.clearCharging(); this.query='';");
    expect(ui).toContain("this.query=''; this.advancedOpen=false; this.clearCharging();");
    expect(ui).toContain('The old value is never cleared automatically.');
  });
  test('only available category subsets are shown and historical category aliases stay nonmutating',async()=>{
    const {c,e}=await create();e.requests=[];const {panel}=preferenceHarness(await preferenceSource(),c);panel.serverId='';panel.wide=true;
    panel.values=globalPolicy({theme:policySetting('system'),language:policySetting('system'),autoFollowActive:policySetting(true),cacheMessages:policySetting(true)});
    expect(panel.groups().map((group:any)=>group.id)).toEqual(['appearance','connection','sync','notifications','storage','about']);
    expect(panel.groups().map((group:any)=>group.zh)).toEqual(['外观','连接与代理','同步与跟踪','通知','隐私与存储','关于与维护']);
    panel.category='account';expect(panel.activeGroup().id).toBe('storage');panel.category='notifications';expect(panel.activeGroup().id).toBe('notifications');
    panel.serverId=A;panel.values=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(true)});
    expect(panel.groups().map((group:any)=>group.id)).toEqual(['sync','storage']);expect(e.requests).toEqual([]);
  });
  test('search finds advanced preferences but cannot shrink the available-reset inventory',async()=>{
    const {c,e}=await create();e.requests=[];const {panel}=preferenceHarness(await preferenceSource(),c);
    panel.values=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(true),messageBudgetMiB:policySetting(32),retentionDays:policySetting(30),offlineLeaseMinutes:policySetting(15)});
    panel.query='messageBudgetMiB';expect(panel.visibleGroups().map((group:any)=>group.id)).toEqual(['storage']);
    const storage=panel.groups().find((group:any)=>group.id==='storage');expect(panel.visibleOptions(storage).map((opt:any)=>opt.key)).toEqual(['messageBudgetMiB']);
    expect(panel.advanced('messageBudgetMiB')).toBe(true);expect(panel.advanced('offlineLeaseMinutes')).toBe(false);
    expect(panel.resettable(panel.values).map((opt:any)=>opt.key)).toEqual(['autoFollowActive','cacheMessages','messageBudgetMiB','retentionDays','offlineLeaseMinutes']);expect(e.requests).toEqual([]);
  });
  test('the advanced classifier preserves main privacy and discovery controls and excludes dead host settings',async()=>{
    const {c}=await create();const ui=await preferenceSource(),{panel}=preferenceHarness(ui,c);
    for(const key of ['pauseAll','unmeteredOnly','hotLimit','activityLimit','privateBudgetMiB','messageBudgetMiB','retentionDays'])expect(panel.advanced(key)).toBe(true);
    for(const key of ['autoFollowActive','cacheMessages','offlineLeaseMinutes','theme','language','restoreSelected','chargingOnly'])expect(panel.advanced(key)).toBe(false);
    expect(ui).toContain('this.advancedOpen||!!this.query.trim()||this.advanced(this.editKey)');
    expect(ui).toContain('Search settings, including advanced items');expect(ui).toContain('Quotas are ceilings, not preallocated space.');
  });
  test('foreground explanations discard unavailable background conditions but retain actual network and old charge constraints',async()=>{
    const {c}=await create();const {panel}=preferenceHarness(await preferenceSource(),c);panel.serverId='';
    panel.values={...globalPolicy({autoFollowActive:policySetting(true)}),blockedReasons:['backgroundOff','ineligible','powerSaving','notificationPermissionDenied','quietHours','pausedAll','metered','notCharging','offline']};
    expect(panel.foregroundReasons()).toEqual(['pausedAll','metered','notCharging','offline']);
  });
  test('tracking explanations calculate real mobile caps and the union with message demand',async()=>{
    const {c}=await create();const ui=await preferenceSource();
    for(const [hot,total,messages,tracking] of [[50,0,6,16],[3,0,3,3],[2,99,2,16],[1,1,1,1]]) {
      const {panel}=preferenceHarness(ui,c);panel.t=(_zh:string,en:string)=>en;
      panel.values=serverPolicy({hotLimit:policySetting(hot),activityLimit:policySetting(total)});
      expect(panel.trackingHint()).toContain('6 message sessions and 16 total tracked sessions');
      expect(panel.trackingHint()).toContain(`Current runtime budget: ${messages} message sessions and ${tracking} total tracked sessions.`);
    }
  });
  test('missing, noninteger or malformed tracking rows never invent a current budget',async()=>{
    const {c}=await create();const ui=await preferenceSource();
    for(const settings of [{hotLimit:policySetting(50)},{activityLimit:policySetting(0)},
      {hotLimit:policySetting(6.5),activityLimit:policySetting(16)}, {hotLimit:policySetting(-1),activityLimit:policySetting(16)},
      {hotLimit:policySetting(6),activityLimit:policySetting('16')},{hotLimit:policySetting(6,6,{type:'boolean'}),activityLimit:policySetting(16)}]) {
      const {panel}=preferenceHarness(ui,c);panel.t=(_zh:string,en:string)=>en;panel.values=serverPolicy(settings);
      expect(panel.trackingHint()).toContain('Mobile runtime caps');expect(panel.trackingHint()).not.toContain('Current runtime budget');
    }
  });
});

describe('Huawei scoped read-only search navigation; extracted helpers, not ArkUI SDK evidence',()=>{
  const area=(y:number)=>({globalPosition:{y}});
  const group=(panel:any,id:string)=>panel.groups().find((entry:any)=>entry.id===id);
  const result=(panel:any,id:string,key:string)=>panel.searchTargets(group(panel,id)).find((entry:any)=>entry.key===key);
  const enter=(panel:any,target:any)=>{const previous=panel.category;panel.locate(target);if(panel.category!==previous)panel.changeCategory();};
  const layout=(h:ReturnType<typeof preferenceHarness>,target:any,position=540,directory=false)=>{
    const offset=h.panel.scrollOffset()??0,scope=h.panel.target('','','',''),row=h.panel.layoutTarget(target);
    h.panel.recordContent(scope,area(70-offset));h.panel.recordLayout(scope,area(140-offset));
    h.panel.recordPosition(row,directory?h.panel.directoryId(row):h.panel.rowId(row),area(70+position-offset));return row;
  };
  test('search includes current categories, keys, translated names and advanced readonly rows, but not unavailable or hidden settings',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);panel.serverId='';
    panel.values=globalPolicy({theme:policySetting('system',null,{readOnly:true}),language:policySetting('en'),restoreSelected:policySetting(true),autoFollowActive:policySetting(true),
      pauseAll:policySetting(false),cacheMessages:policySetting(true),messageBudgetMiB:policySetting(32,32,{readOnly:true}),futureHidden:policySetting(true),sound:policySetting(true)});
    for(const term of [' Appearance ','外观','Theme and language']) {
      panel.search(term);expect(panel.directoryTargets().map((entry:any)=>entry.category)).toEqual(['appearance']);
      expect(panel.searchTargets(group(panel,'appearance')).map((entry:any)=>entry.key)).toEqual(['theme','language']);
    }
    panel.search('界面语言');expect(result(panel,'appearance','language')).toBeDefined();panel.search('messagebudgetmib');
    const readonly=result(panel,'storage','messageBudgetMiB');expect(readonly).toBeDefined();expect(panel.availableTarget(readonly)).toBe(true);
    panel.search('advanced');expect(panel.visibleGroups().map((entry:any)=>entry.id)).toEqual(['sync','storage']);
    panel.search('futureHidden');expect(panel.directoryTargets()).toEqual([]);panel.search('sound');expect(panel.directoryTargets()).toEqual([]);
    panel.serverId=A;panel.values=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(true),messageBudgetMiB:policySetting(32),activityLimit:policySetting(16,16,{scope:'globalOnly'}),theme:policySetting('dark')});
    panel.search('advanced');expect(panel.visibleGroups().map((entry:any)=>entry.id)).toEqual(['storage']);
    for(const term of ['theme','activityLimit','proxy','notices']){panel.search(term);expect(panel.directoryTargets()).toEqual([]);}
    panel.search('messageBudgetMiB');panel.values=null;expect(panel.directoryTargets()).toEqual([]);
    panel.values={...serverPolicy({messageBudgetMiB:policySetting(32)}),serverId:B};expect(panel.directoryTargets()).toEqual([]);
    expect(pending).toEqual([]);expect(e.requests).toEqual([]);
  });
  test('a concrete advanced readonly result focuses its display row after layout without editing, saving or clearing',async()=>{
    const {c,e,s}=await create();e.requests=[];const h=preferenceHarness(await preferenceSource(),c,true),{panel,pending}=h;
    panel.values=serverPolicy({cacheMessages:policySetting(true),messageBudgetMiB:policySetting(32,32,{readOnly:true})});panel.search('messageBudgetMiB');
    panel.policyDrafts={cacheMessages:false};h.setScroll(144);const target=result(panel,'storage','messageBudgetMiB');enter(panel,target);
    expect(panel.category).toBe('storage');expect(panel.query).toBe('messageBudgetMiB');expect(panel.advancedOpen).toBe(true);expect(panel.targetKey).toBe('messageBudgetMiB');
    expect(panel.editKey).toBe('');expect(panel.confirm).toBe('');expect(panel.policyDrafts).toEqual({cacheMessages:false});
    h.flushFrames();expect(h.focus).toEqual([]);expect(h.scroll).toEqual([]); // A timer alone is not proof that a row exists.
    const destination=layout(h,target);h.flushFrames();expect(h.focus).toEqual([panel.rowId(destination)]);expect(h.scroll).toEqual([{xOffset:0,yOffset:532,animation:false}]);
    expect(panel.pendingTarget).toBeNull();expect(pending).toEqual([]);expect(e.requests).toEqual([]);expect(s.log).toEqual([]);
  });
  test('by-value layout callbacks may retain the initial query in the same scope, but their old focus intent remains rejected',async()=>{
    const {c,e}=await create();e.requests=[];const h=preferenceHarness(await preferenceSource(),c),{panel}=h;
    panel.values=serverPolicy({messageBudgetMiB:policySetting(32)});panel.category='storage';
    const originalScope=panel.target('','','',''),originalRow=result(panel,'storage','messageBudgetMiB');
    panel.search('messageBudgetMiB');const current=result(panel,'storage','messageBudgetMiB');panel.locate(current);
    expect(panel.currentTarget(originalRow)).toBe(false);expect(panel.currentTarget(originalRow,false)).toBe(true);
    panel.recordContent(originalScope,area(70));panel.recordPosition(originalRow,panel.rowId(originalRow),area(610));h.flushFrames();
    expect(h.focus).toEqual([]);expect(h.scroll).toEqual([]);expect(panel.rowPositions).toEqual({});
    const destination=layout(h,current);h.flushFrames();expect(h.focus).toEqual([panel.rowId(destination)]);expect(h.scroll.map(entry=>entry.yOffset)).toEqual([532]);expect(e.requests).toEqual([]);
  });
  test('narrow category round trips retain query, per-category expansion, result focus and the directory scroll offset',async()=>{
    const {c,e}=await create();e.requests=[];const h=preferenceHarness(await preferenceSource(),c),{panel}=h;
    panel.values=serverPolicy({cacheMessages:policySetting(true),messageBudgetMiB:policySetting(32)});panel.search('messageBudgetMiB');h.setScroll(144);
    const target=result(panel,'storage','messageBudgetMiB');layout(h,target,280,true);enter(panel,target);const detail=layout(h,target);h.flushFrames();
    panel.category='';panel.changeCategory();const directory=layout(h,target,280,true);h.flushFrames();
    expect(panel.query).toBe('messageBudgetMiB');expect(panel.advancedCategories).toEqual(['storage']);expect(panel.advancedOpen).toBe(false);
    expect(h.focus).toEqual([panel.rowId(detail),panel.directoryId(directory)]);expect(h.scroll.map(entry=>entry.yOffset)).toEqual([532,144]);
    const category=panel.directoryTargets()[0];enter(panel,category);expect(panel.category).toBe('storage');expect(panel.advancedOpen).toBe(true);
    const heading=layout(h,category,140);h.flushFrames();expect(h.focus.at(-1)).toBe(panel.rowId(heading));expect(e.requests).toEqual([]);
  });
  test('explicit expansion is remembered separately for each available category, and changing categories still cancels confirmations',async()=>{
    const {c,e}=await create();e.requests=[];const {panel}=preferenceHarness(await preferenceSource(),c);panel.serverId='';
    panel.values=globalPolicy({autoFollowActive:policySetting(true),hotLimit:policySetting(6),cacheMessages:policySetting(true),messageBudgetMiB:policySetting(32)});panel.query='budget';
    panel.category='sync';panel.changeCategory();panel.toggleAdvanced();expect(panel.advancedOpen).toBe(true);
    panel.category='storage';panel.changeCategory();expect(panel.advancedOpen).toBe(false);panel.toggleAdvanced();
    panel.confirm='reset';panel.chargingConfirm=true;panel.category='sync';panel.changeCategory();expect(panel.advancedOpen).toBe(true);expect(panel.confirm).toBe('');expect(panel.chargingConfirm).toBe(false);
    panel.toggleAdvanced();panel.category='storage';panel.changeCategory();expect(panel.advancedOpen).toBe(true);expect(panel.advancedCategories).toEqual(['storage']);expect(panel.query).toBe('budget');expect(e.requests).toEqual([]);
  });
  test('scope, profile, auth epoch, selection, generation, core, visibility and query changes reject old clicks and queued focus or area callbacks',async()=>{
    const {c,e}=await create(),{c:other,e:otherEngine}=await create();e.requests=[];otherEngine.requests=[];const ui=await preferenceSource();
    const changes=[(p:any)=>{p.serverId=B;},(p:any)=>{p.profile='rotated-profile';},(p:any)=>{p.authEpoch++;},(p:any)=>{p.selected=!p.selected;},
      (p:any)=>{p.generation++;},(p:any)=>{p.reveal=false;},(p:any)=>{p.navigationVisible=false;},(_p:any,h:any)=>{h.core=other;},(p:any)=>{p.query='cacheMessages';}];
    for(const [index,change] of changes.entries())for(const queued of [false,true]) {
      const h=preferenceHarness(ui,c),{panel}=h;panel.values=serverPolicy({cacheMessages:policySetting(true),messageBudgetMiB:policySetting(32)});panel.search('messageBudgetMiB');
      const target=result(panel,'storage','messageBudgetMiB');if(queued){enter(panel,target);layout(h,target);}
      change(panel,h.liveHost);panel.locate(target);const positions={...panel.rowPositions},top=panel.contentTop;
      panel.recordPosition(target,panel.rowId(target),area(999));panel.recordContent(target,area(999));h.flushFrames();
      if(index<changes.length-1){expect(panel.rowPositions).toEqual(positions);expect(panel.contentTop).toBe(top);} // Query-independent geometry may update within the same scope, never its old focus intent.
      expect(h.focus).toEqual([]);expect(h.scroll).toEqual([]);if(!queued)expect(panel.category).toBe('');expect(h.pending).toEqual([]);
    }
    expect(e.requests).toEqual([]);expect(otherEngine.requests).toEqual([]);
  });
  test('actual reload, conceal and disappearance clear the display-only navigation cache and proxy credentials, invalidating old work',async()=>{
    const {c,e}=await create();e.requests=[];const ui=await preferenceSource();
    for(const event of ['scope','profile','authEpoch','selected','lock','disappear']) {
      const h=preferenceHarness(ui,c),{panel}=h;panel.values=serverPolicy({messageBudgetMiB:policySetting(32)});panel.search('messageBudgetMiB');h.setScroll(144);
      const target=result(panel,'storage','messageBudgetMiB');layout(h,target,280,true);enter(panel,target);layout(h,target);panel.proxyUsername='draft-user';panel.proxyPassword='draft-secret';
      const generation=panel.generation;
      if(event==='lock'){panel.reveal=false;panel.conceal();}else if(event==='disappear')panel.aboutToDisappear();else {
        if(event==='scope')panel.serverId=B;else if(event==='profile')panel.profile='rotated-profile';else if(event==='authEpoch')panel.authEpoch++;else panel.selected=!panel.selected;
        h.actualReload();expect(h.reads).toEqual([generation+1]);
      }
      h.flushFrames();expect(panel.generation).toBe(generation+1);expect(panel.query).toBe('');expect(panel.category).toBe('');expect(panel.advancedOpen).toBe(false);expect(panel.advancedCategories).toEqual([]);
      expect(panel.targetKey).toBe('');expect(panel.rowPositions).toEqual({});expect(panel.directoryTarget).toBeNull();expect(panel.pendingTarget).toBeNull();expect(panel.directoryOffset).toBe(0);
      expect(panel.proxyUsername).toBe('');expect(panel.proxyPassword).toBe('');expect(h.focus).toEqual([]);expect(h.scroll.every(entry=>entry.yOffset===0)).toBe(true);expect(h.pending).toEqual([]);
      if(event==='lock')expect(panel.directoryTargets()).toEqual([]);if(event==='disappear')expect(panel.navigationVisible).toBe(false);
    }
    expect(e.requests).toEqual([]);
  });
  test('unbound or invalid Scrollers and missing focus nodes safely wait for a fresh layout rather than scroll or retry in a loop',async()=>{
    const {c,e}=await create();e.requests=[];const ui=await preferenceSource();
    for(const offset of [undefined,NaN,Infinity]) {
      const h=preferenceHarness(ui,c),{panel}=h;panel.values=serverPolicy({messageBudgetMiB:policySetting(32)});panel.category='storage';panel.search('messageBudgetMiB');
      const target=result(panel,'storage','messageBudgetMiB');panel.scroller.currentOffset=()=>offset===undefined?undefined:{xOffset:0,yOffset:offset};panel.locate(target);layout(h,target);h.flushFrames();
      expect(h.focus).toEqual([]);expect(h.scroll).toEqual([]);expect(h.frames).toEqual([]);expect(panel.rowPositions).toEqual({});
    }
    const h=preferenceHarness(ui,c),{panel}=h;panel.values=serverPolicy({messageBudgetMiB:policySetting(32)});panel.category='storage';panel.search('messageBudgetMiB');
    const target=result(panel,'storage','messageBudgetMiB');panel.getUIContext=()=>({getFocusController:()=>({requestFocus:()=>{throw new Error('150003: not on tree');}})});
    panel.locate(target);const destination=layout(h,target);h.flushFrames();expect(h.scroll).toEqual([]);expect(panel.pendingTarget).toEqual(destination);expect(h.frames).toEqual([]);
    panel.getUIContext=()=>({getFocusController:()=>({requestFocus:(id:string)=>h.focus.push(id)})});layout(h,target);h.flushFrames();expect(h.focus).toEqual([panel.rowId(destination)]);expect(h.scroll[0].animation).toBe(false);expect(e.requests).toEqual([]);
  });
  test('a later intent cancels earlier focus, and changing search in a detail returns to the current search field rather than an obsolete result',async()=>{
    const {c,e}=await create();e.requests=[];const h=preferenceHarness(await preferenceSource(),c),{panel}=h;
    panel.values=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(true),messageBudgetMiB:policySetting(32)});
    panel.category='storage';const old=result(panel,'storage','messageBudgetMiB');panel.locate(old);layout(h,old);
    const next=result(panel,'sync','autoFollowActive');enter(panel,next);const nextRow=layout(h,next,220);h.flushFrames();expect(h.focus).toEqual([panel.rowId(nextRow)]);expect(h.scroll.map(entry=>entry.yOffset)).toEqual([212]);
    panel.category='';panel.changeCategory();panel.search('messageBudgetMiB');h.setScroll(144);const origin=result(panel,'storage','messageBudgetMiB');enter(panel,origin);
    panel.search('cacheMessages');panel.category='';panel.changeCategory();const search=panel.target('','','','');panel.recordContent(search,area(70-144));panel.recordLayout(search,area(70+80-144));h.flushFrames();
    expect(panel.query).toBe('cacheMessages');expect(h.focus.at(-1)).toBe(panel.searchId(search));expect(h.scroll.at(-1)?.yOffset).toBe(0);expect(panel.advancedCategories).toEqual(['storage']);expect(e.requests).toEqual([]);
  });
  test('available proxy, notices, legacy charging and server cleanup section results remain read-only navigation destinations',async()=>{
    const {c,e,s}=await create();e.requests=[];const ui=await preferenceSource();
    for(const [term,category,key] of [['proxy','connection','proxy'],['notices','about','notices'],['chargingOnly','sync','charging']]) {
      const h=preferenceHarness(ui,c),{panel}=h;panel.serverId='';panel.values=globalPolicy({chargingOnly:chargingSetting(),autoFollowActive:policySetting(true)});panel.proxyUsername='draft-user';panel.proxyPassword='draft-secret';panel.search(term);
      const target=result(panel,category,key);expect(target).toBeDefined();enter(panel,target);const destination=layout(h,target);h.flushFrames();
      expect(h.focus).toEqual([panel.rowId(destination)]);expect(panel.chargingConfirm).toBe(false);expect(panel.confirm).toBe('');expect(panel.license).toBeUndefined();
      expect(panel.proxyUsername).toBe('draft-user');expect(panel.proxyPassword).toBe('draft-secret');expect(Object.keys(target)).not.toContain('proxyUsername');expect(Object.keys(target)).not.toContain('values');expect(h.pending).toEqual([]);
    }
    const h=preferenceHarness(ui,c),{panel}=h;panel.values=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(true)});panel.legacy=false;panel.search('legacy');
    const legacy=result(panel,'sync','legacy');enter(panel,legacy);layout(h,legacy);h.flushFrames();expect(panel.confirmLegacy).toBe(false);
    panel.search('公共资源');const assets=result(panel,'storage','assets');enter(panel,assets);const assetsRow=layout(h,assets);h.flushFrames();expect(h.focus.at(-1)).toBe(panel.rowId(assetsRow));expect(panel.confirm).toBe('');expect(h.pending).toEqual([]);expect(e.requests).toEqual([]);expect(s.log).toEqual([]);
  });
  for(const change of ['query','category','advanced'])test(`cached geometry is not consumed after ${change} changes until the new subtree and target report fresh areas`,async()=>{
    const {c,e,s}=await create();e.requests=[];const h=preferenceHarness(await preferenceSource(),c),{panel}=h;
    panel.values=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(true),messageBudgetMiB:policySetting(32),retentionDays:policySetting(30)});
    panel.wide=true;panel.category='storage';panel.changeCategory();panel.toggleAdvanced();
    const old=result(panel,'storage','messageBudgetMiB'),oldScope=panel.target('','','','');layout(h,old,840);layout(h,result(panel,'storage','cacheMessages'),180);
    const oldId=panel.rowId(old);expect(panel.rowPositions[oldId]).toBe(910);expect(panel.readyLayout).toBe(old.layout);
    if(change==='query')panel.search('messageBudgetMiB');else if(change==='category') {
      panel.category='sync';panel.changeCategory();panel.category='storage';panel.changeCategory();
    }else panel.toggleAdvanced();
    expect(panel.rowPositions).toEqual({});expect(panel.readyLayout).toBe(-1);panel.locate(old);expect(panel.pendingTarget).toBeNull();
    const current=result(panel,'storage','messageBudgetMiB');panel.locate(current);const destination=panel.pendingTarget;
    expect(destination).not.toBeNull();expect(panel.rowId(destination)).not.toBe(oldId);h.flushFrames();
    expect(h.focus).toEqual([]);expect(h.scroll).toEqual([]);expect(panel.pendingTarget).toBe(destination);
    panel.recordLayout(oldScope,area(140));panel.recordPosition(old,oldId,area(910));h.flushFrames();
    expect(panel.readyLayout).toBe(-1);expect(panel.rowPositions).toEqual({});expect(h.focus).toEqual([]);expect(h.scroll).toEqual([]);
    // A current subtree area alone cannot substitute for a fresh target-row area.
    panel.recordLayout(panel.target('','','',''),area(140));h.flushFrames();expect(h.focus).toEqual([]);expect(h.scroll).toEqual([]);expect(panel.pendingTarget).toBe(destination);
    panel.recordPosition(destination,panel.rowId(destination),area(230));h.flushFrames();
    expect(h.focus).toEqual([panel.rowId(destination)]);expect(h.scroll).toEqual([{xOffset:0,yOffset:152,animation:false}]);expect(panel.pendingTarget).toBeNull();
    expect(h.pending).toEqual([]);expect(e.requests).toEqual([]);expect(s.log).toEqual([]);
  });
  test('source binds focus to noninteractive display text and a dedicated Scroll, preserving parent back and all scope watches without animations',async()=>{
    const ui=await preferenceSource(),index=await Bun.file(new URL('../entry/src/main/ets/pages/Index.ets',import.meta.url)).text();
    const title=ui.slice(ui.indexOf('  locationTitle('),ui.indexOf('  networkOptions('));expect(title).toContain('.focusable(true)');expect(title).not.toMatch(/\.onClick\(|\.onChange\(/);
    const navigation=ui.slice(ui.indexOf('  private locate('),ui.indexOf('  private groups('));expect(navigation).not.toMatch(/writePolicy\(|\.update\(|\.saveSettings\(|\.clearPublic\(|\.clearReader\(|\.setLegacyConsent\(/);
    expect(navigation).toContain('getFocusController().requestFocus(id)');expect(navigation).toContain('scrollTo({xOffset:0,yOffset:offset,animation:false})');expect(navigation).toContain('serial!==this.navigationSerial');
    for(const prop of ['serverId','profile','authEpoch','selected'])expect(ui).toMatch(new RegExp(`@Prop @Watch\\('reload'\\) ${prop}:`));
    const guard=ui.slice(ui.indexOf('  private currentTarget('),ui.indexOf('  private specialTargets('));for(const field of ['generation','serverId','profile','authEpoch','selected','query'])expect(guard).toContain(`target.${field}===this.${field}`);
    expect(guard).toContain('this.reveal');expect(guard).toContain('target.core===host.core');expect(ui).toContain('Scroll(this.scroller)');expect(ui).toContain('ForEach([this.generation]');
    expect(ui).toContain('ForEach([this.layoutVersion]');expect(ui).toContain('this.recordLayout(scope,area)');expect(navigation).toContain('this.readyLayout!==target.layout');
    expect(navigation).toContain('target.layout!==this.layoutVersion');expect(ui).toContain('${target.generation}-${target.layout}-row-');
    for(const name of ['search','changeCategory','toggleAdvanced']){
      const method=ui.slice(ui.indexOf(`  private ${name}(`));expect(method.slice(0,method.indexOf('\n  private ',1))).toContain('this.invalidateLayout()');
    }
    expect(ui).toContain('Unlock to view settings for the current scope.');expect(ui).not.toMatch(/animateTo\(|\.transition\(|\.animation\(/);
    expect(index).toContain("this.widthVp < 720 && ['global','policy'].includes(this.screen) && this.settingsCategory");
    expect(index).toMatch(/if \(this.screen === 'global' \|\| this.screen === 'policy'\) \{[\s\S]*?Column\(\) \{ this.content\(\) \}/);
  });
});

describe('Huawei common controls preserve immediate, explicit and inherited edits',()=>{
  test('global boolean defaults are restored with a separate null action, while repeated values do not write',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);panel.serverId='';
    panel.values=globalPolicy({cacheMessages:policySetting(false,false,{parentValue:true,source:'global',scope:'both',type:'boolean'})});
    panel.update('cacheMessages',false);expect(pending).toEqual([]);
    panel.update('cacheMessages',null);await Promise.all(pending);
    expect(e.requests).toEqual([{op:'policy.set',scope:'global',expectedRevision:21,patch:{cacheMessages:null}}]);
    const ui=await preferenceSource();expect(ui).toContain("this.t('恢复内置默认','Restore built-in default')");
    expect(ui).toContain("this.values?.settings[opt.key]===setting");
  });
  test('enum choices include an inherited default, and an explicit equal choice remains a real override',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);panel.serverId='';panel.t=(_zh:string,en:string)=>en;
    const inherited=policySetting('system',null,{parentValue:'system',source:'builtin',scope:'globalOnly',type:'choice'});
    panel.values=globalPolicy({theme:inherited});const opt=panel.options(panel.groups().find((g:any)=>g.id==='appearance')).find((o:any)=>o.key==='theme');
    expect(panel.inheritedLabel('theme',inherited)).toBe('Use built-in value: Follow system');
    panel.selectValue(opt,inherited,0);expect(pending).toEqual([]);panel.selectValue(opt,inherited,1);await Promise.all(pending);
    expect(e.requests).toEqual([{op:'policy.set',scope:'global',expectedRevision:21,patch:{theme:'system'}}]);
    const explicit=policySetting('system','system',{parentValue:'system',source:'global',scope:'globalOnly',type:'choice'});
    panel.values=globalPolicy({theme:explicit},22);panel.selectValue(opt,explicit,1);expect(e.requests).toHaveLength(1);
    panel.selectValue(opt,explicit,0);await Promise.all(pending);expect(e.requests[1]).toEqual({op:'policy.set',scope:'global',expectedRevision:22,patch:{theme:null}});
  });
  test('server boolean selection ignores current and invalid indices but keeps explicit false distinct from inheritance',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);
    const inherited=policySetting(false,null,{parentValue:false,source:'global',scope:'both',type:'boolean'});
    panel.values=serverPolicy({autoFollowActive:inherited});const opt=panel.options(panel.groups().find((g:any)=>g.id==='sync')).find((o:any)=>o.key==='autoFollowActive');
    for(const index of [0,-1,99,1.5])panel.selectValue(opt,inherited,index);expect(pending).toEqual([]);
    panel.selectValue(opt,inherited,2);await Promise.all(pending);expect(e.requests[0]).toEqual({op:'policy.set',scope:'server',serverId:A,expectedRevision:21,patch:{autoFollowActive:false}});
    const explicit=policySetting(false,false,{parentValue:false,source:'server',scope:'both',type:'boolean'});panel.values=serverPolicy({autoFollowActive:explicit},22);
    panel.selectValue(opt,explicit,2);expect(e.requests).toHaveLength(1);panel.selectValue(opt,explicit,0);await Promise.all(pending);
    expect(e.requests[1]).toEqual({op:'policy.set',scope:'server',serverId:A,expectedRevision:22,patch:{autoFollowActive:null}});
  });
  test('superseded controls, readonly state, busy edits and wrong types cannot write another scope or change dependencies',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);
    const old=policySetting(true,true,{type:'boolean'});panel.values=serverPolicy({autoFollowActive:old});
    const opt=panel.options(panel.groups().find((g:any)=>g.id==='sync')).find((o:any)=>o.key==='autoFollowActive');
    const current=policySetting(true,true,{type:'boolean'});panel.serverId=B;panel.values={...serverPolicy({autoFollowActive:current}),serverId:B};
    panel.selectValue(opt,old,2);expect(pending).toEqual([]);current.readOnly=true;panel.selectValue(opt,current,2);expect(pending).toEqual([]);
    panel.serverId=A;panel.values=serverPolicy({autoFollowActive:old,pauseAll:policySetting(true,true,{scope:'globalOnly'}),cacheMessages:policySetting(false)});
    panel.update('autoFollowActive','false');panel.busy=true;panel.selectValue(opt,old,2);expect(pending).toEqual([]);panel.busy=false;
    panel.selectValue(opt,old,2);await Promise.all(pending);
    expect(e.requests).toEqual([{op:'policy.set',scope:'server',serverId:A,expectedRevision:21,patch:{autoFollowActive:false}}]);
    expect(panel.values.settings.pauseAll.value).toBe(true);expect(panel.values.settings.cacheMessages.value).toBe(false);
  });
});

describe('Huawei confirmed write snapshots, readback and scoped drafts',()=>{
  test('a returned write snapshot is applied without another read or loss of unrelated editor state',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);
    const before=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(true)}),after=serverPolicy({autoFollowActive:policySetting(false),cacheMessages:policySetting(true)},22);
    e.replies.set('policy.set',after);panel.values=before;panel.query='budget';panel.advancedOpen=true;panel.editKey='activityLimit';panel.input='3';
    panel.update('autoFollowActive',false);expect(panel.busy).toBe(true);expect(panel.policyDrafts).toEqual({autoFollowActive:false});await Promise.all(pending);
    expect(panel.values).toEqual(after);expect(panel.busy).toBe(false);expect(panel.policyStatus).toBe('saved');expect(panel.policyDrafts).toEqual({});
    expect(panel.query).toBe('budget');expect(panel.advancedOpen).toBe(true);expect(panel.editKey).toBe('activityLimit');expect(panel.input).toBe('3');
    expect(e.requests).toEqual([{op:'policy.set',scope:'server',serverId:A,expectedRevision:21,patch:{autoFollowActive:false}}]);
  });
  test('ordinary failures read current values and preserve the attempted preference and editor for explicit retry',async()=>{
    class Failed extends EngineStub {exec(native:boolean,handle:string,raw:string){const value=super.exec(native,handle,raw);return JSON.parse(raw).op==='policy.set'?JSON.stringify({ok:false,error:'invalidSettingValue'}):value;}}
    const {c,e}=await create(new Failed());e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);
    const before=serverPolicy({autoFollowActive:policySetting(true)});e.replies.set('policy.get',before);panel.values=before;panel.editKey='hotLimit';panel.input='50';
    panel.update('autoFollowActive',false);await Promise.all(pending);
    expect(panel.values).toEqual(before);expect(panel.policyDrafts).toEqual({autoFollowActive:false});expect(panel.policyStatus).toBe('failed');expect(panel.input).toBe('50');expect(panel.editKey).toBe('hotLimit');
    expect(e.requests.map(r=>r.op)).toEqual(['policy.set','policy.get']);expect(panel.busy).toBe(false);
  });
  test('postcommit errors find persisted overrides without replay or claiming runtime application',async()=>{
    class AppliedError extends EngineStub {exec(native:boolean,handle:string,raw:string){const value=super.exec(native,handle,raw);return JSON.parse(raw).op==='policy.set'?JSON.stringify({ok:false,error:'serviceUnavailable'}):value;}}
    const {c,e}=await create(new AppliedError());e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);
    panel.values=serverPolicy({autoFollowActive:policySetting(true)});const read=serverPolicy({autoFollowActive:policySetting(false)},22);e.replies.set('policy.get',read);
    panel.update('autoFollowActive',false);await Promise.all(pending);expect(panel.values).toEqual(read);expect(panel.policyStatus).toBe('uncertain');expect(panel.policyDrafts).toEqual({});
    expect(e.requests.map(r=>r.op)).toEqual(['policy.set','policy.get']);
  });
  test('revision conflict remains a reviewed draft even when the new current value matches it',async()=>{
    class Conflict extends EngineStub {exec(native:boolean,handle:string,raw:string){const value=super.exec(native,handle,raw);return JSON.parse(raw).op==='policy.set'?JSON.stringify({ok:false,error:'revisionConflict'}):value;}}
    const {c,e}=await create(new Conflict());e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);
    panel.values=serverPolicy({autoFollowActive:policySetting(true)});const read=serverPolicy({autoFollowActive:policySetting(false)},22);e.replies.set('policy.get',read);
    panel.update('autoFollowActive',false);await Promise.all(pending);expect(panel.policyStatus).toBe('conflict');expect(panel.policyDrafts).toEqual({autoFollowActive:false});
    panel.applyPolicyDraft('autoFollowActive');expect(panel.policyDrafts).toEqual({});expect(panel.policyStatus).toBe('already');expect(e.requests.map(r=>r.op)).toEqual(['policy.set','policy.get']);
  });
  test('missing, wrong-scope or stale readback never overwrites the last confirmed snapshot',async()=>{
    class Failure extends EngineStub {exec(native:boolean,handle:string,raw:string){const value=super.exec(native,handle,raw);return JSON.parse(raw).op==='policy.set'?JSON.stringify({ok:false,error:'CORE_ERROR'}):value;}}
    for(const read of [null,{...serverPolicy({autoFollowActive:policySetting(false)},22),serverId:B},serverPolicy({autoFollowActive:policySetting(false)},20)]){
      const {c,e}=await create(new Failure());e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);const before=serverPolicy({autoFollowActive:policySetting(true)});
      panel.values=before;e.replies.set('policy.get',read);panel.update('autoFollowActive',false);await Promise.all(pending);
      expect(panel.values).toBe(before);expect(panel.policyStatus).toBe('unavailable');expect(panel.policyDrafts).toEqual({autoFollowActive:false});expect(e.requests.map(r=>r.op)).toEqual(['policy.set','policy.get']);
    }
  });
  test('a late global confirmation applies the device policy but cannot replace another scope or its draft state',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending,appearances}=preferenceHarness(await preferenceSource(),c,true);panel.serverId='';
    panel.values=globalPolicy({theme:policySetting('system',null,{parentValue:'system',scope:'globalOnly',type:'choice'})});
    const saved=globalPolicy({theme:policySetting('dark','dark',{parentValue:'system',source:'global',scope:'globalOnly',type:'choice'})},22);e.replies.set('policy.set',saved);
    let finish=()=>{};const pause=new Promise<void>(r=>{finish=r;}),old=e.call.bind(e);e.call=async(h,raw)=>{const value=await old(h,raw);if(JSON.parse(raw).op==='policy.set')await pause;return value;};
    panel.update('theme','dark');const other={...serverPolicy({autoFollowActive:policySetting(true)}),serverId:B};panel.generation++;panel.serverId=B;panel.values=other;panel.busy=false;panel.policyDrafts={};
    finish();await Promise.all(pending);expect(panel.values).toBe(other);expect(panel.policyDrafts).toEqual({});expect(appearances).toEqual([saved]);expect(e.requests).toHaveLength(1);
  });
  test('all failed keys remain independent and discarding one draft never writes or erases another',async()=>{
    class Failure extends EngineStub {exec(native:boolean,handle:string,raw:string){const value=super.exec(native,handle,raw);return JSON.parse(raw).op==='policy.set'?JSON.stringify({ok:false,error:'CORE_ERROR'}):value;}}
    const {c,e}=await create(new Failure());e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);
    const before=serverPolicy({autoFollowActive:policySetting(true),cacheMessages:policySetting(true)});e.replies.set('policy.get',before);panel.values=before;
    panel.update('autoFollowActive',false);await Promise.all(pending);panel.update('cacheMessages',false);await Promise.all(pending);
    expect(panel.policyDrafts).toEqual({autoFollowActive:false,cacheMessages:false});panel.discardPolicyDraft('cacheMessages');expect(panel.policyDrafts).toEqual({autoFollowActive:false});expect(e.requests.filter(r=>r.op==='policy.set')).toHaveLength(2);
  });
});

describe('Huawei visibility generations invalidate settings callbacks without suppressing confirmed global application',()=>{
  test('locking during a global save clears drafts and stale UI, but still applies a verified confirmation independently',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending,appearances}=preferenceHarness(await preferenceSource(),c,true);panel.serverId='';
    panel.values=globalPolicy({theme:policySetting('system',null,{parentValue:'system',scope:'globalOnly',type:'choice'})});panel.proxyUsername='sample';panel.proxyPassword='temporary';
    const saved=globalPolicy({theme:policySetting('dark','dark',{parentValue:'system',source:'global',scope:'globalOnly',type:'choice'})},22);e.replies.set('policy.set',saved);
    let finish=()=>{};const pause=new Promise<void>(r=>{finish=r;}),old=e.call.bind(e);e.call=async(h,raw)=>{const value=await old(h,raw);if(JSON.parse(raw).op==='policy.set')await pause;return value;};
    panel.update('theme','dark');const generation=panel.generation;panel.reveal=false;panel.conceal();
    expect(panel.generation).toBe(generation+1);expect(panel.values).toBeNull();expect(panel.busy).toBe(false);expect(panel.policyDrafts).toEqual({});expect(panel.proxyUsername).toBe('');expect(panel.proxyPassword).toBe('');
    finish();await Promise.all(pending);expect(panel.values).toBeNull();expect(panel.policyStatus).toBe('');expect(appearances).toEqual([saved]);expect(e.requests).toHaveLength(1);
    panel.reveal=true;panel.conceal();expect(panel.reloadCalls).toBe(1);expect(panel.generation).toBe(generation+2);
  });
  test('a pre-lock readback cannot replace newly loaded values after unlock',async()=>{
    class Failure extends EngineStub {exec(native:boolean,handle:string,raw:string){const value=super.exec(native,handle,raw);return JSON.parse(raw).op==='policy.set'?JSON.stringify({ok:false,error:'CORE_ERROR'}):value;}}
    const {c,e}=await create(new Failure());e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);panel.values=serverPolicy({autoFollowActive:policySetting(true)});
    e.replies.set('policy.get',serverPolicy({autoFollowActive:policySetting(false)},22));let finish=()=>{},started=()=>{};
    const pause=new Promise<void>(r=>{finish=r;}),reading=new Promise<void>(r=>{started=r;}),old=e.call.bind(e);e.call=async(h,raw)=>{const value=await old(h,raw);if(JSON.parse(raw).op==='policy.get'){started();await pause;}return value;};
    panel.update('autoFollowActive',false);await reading;panel.reveal=false;panel.conceal();panel.reveal=true;panel.conceal();
    const fresh=serverPolicy({autoFollowActive:policySetting(true)},35);panel.values=fresh;finish();await Promise.all(pending);
    expect(panel.values).toBe(fresh);expect(panel.policyStatus).toBe('');expect(panel.policyDrafts).toEqual({});expect(panel.reloadCalls).toBe(1);expect(e.requests.map(r=>r.op)).toEqual(['policy.set','policy.get']);
  });
  test('a hidden panel cannot write even with an otherwise valid old snapshot',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);panel.values=serverPolicy({autoFollowActive:policySetting(true)});panel.reveal=false;
    panel.update('autoFollowActive',false);await Promise.all(pending);expect(e.requests).toEqual([]);expect(panel.policyDrafts).toEqual({});expect(panel.busy).toBe(false);
  });
});

describe('Huawei global appearance ordering is owned by the live connector, not a settings view',()=>{
  test('the shared application gate rejects old, malformed, server and closed-host policies and resets with a new core',async()=>{
    const {c}=await create();const saved=globalPolicy({theme:policySetting('light')},23);
    for(const wrong of [serverPolicy({theme:policySetting('dark')},24),{...saved,serverId:undefined},{...saved,revision:-1},{...saved,revision:1.5}])expect(c.acceptGlobalAppearance(wrong)).toBe(false);
    expect(c.acceptGlobalAppearance(saved)).toBe(true);expect(c.acceptGlobalAppearance({...saved,revision:22})).toBe(false);expect(c.acceptGlobalAppearance(saved)).toBe(true);
    await c.stop();expect(c.acceptGlobalAppearance({...saved,revision:24})).toBe(false);const {c:fresh}=await create();expect(fresh.acceptGlobalAppearance({...saved,revision:22})).toBe(true);
    const appearance=await Bun.file(new URL('../entry/src/main/ets/host/Appearance.ets',import.meta.url)).text();expect(appearance).toContain('if (!core.acceptGlobalAppearance(policy)) return;');
  });
  test('a late old global acknowledgement cannot undo a newer successful write after lock and unlock',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending,appearances}=preferenceHarness(await preferenceSource(),c,true);panel.serverId='';
    panel.values=globalPolicy({theme:policySetting('system',null,{parentValue:'system',scope:'globalOnly',type:'choice'})});
    const dark=globalPolicy({theme:policySetting('dark','dark',{parentValue:'system',source:'global',scope:'globalOnly',type:'choice'})},22),light=globalPolicy({theme:policySetting('light','light',{parentValue:'system',source:'global',scope:'globalOnly',type:'choice'})},23);
    e.replies.set('policy.set',dark);let finish=()=>{};const pause=new Promise<void>(r=>{finish=r;}),old=e.call.bind(e);e.call=async(h,raw)=>{const value=await old(h,raw);if(JSON.parse(raw).patch?.theme==='dark')await pause;return value;};
    panel.update('theme','dark');panel.reveal=false;panel.conceal();panel.reveal=true;panel.conceal();e.replies.set('policy.get',dark);panel.values=await c.policy();
    e.replies.set('policy.set',light);panel.update('theme','light');await Promise.all(pending.slice(1));expect(appearances).toEqual([light]);expect(panel.values).toEqual(light);
    finish();await Promise.all(pending);expect(appearances).toEqual([light]);expect(panel.values).toEqual(light);expect(panel.policyStatus).toBe('saved');expect(panel.policyDrafts).toEqual({});
    expect(e.requests.map(r=>r.op)).toEqual(['policy.set','policy.get','policy.set']);expect(e.requests.filter(r=>r.op==='policy.set').map(r=>r.expectedRevision)).toEqual([21,22]);
  });
});

describe('Huawei available override resets cover both scopes with a frozen core-bound confirmation',()=>{
  test('device reset names its editable available overrides and writes one exact null patch, preserving hidden and readonly settings',async()=>{
    const {c,e,s}=await create();e.requests=[];const {panel,pending,appearances}=preferenceHarness(await preferenceSource(),c,true);panel.serverId='';panel.serverName='';
    const before=globalPolicy({theme:policySetting('dark','dark',{type:'choice',scope:'globalOnly',parentValue:'system'}),language:policySetting('en','en',{type:'choice',scope:'globalOnly',readOnly:true}),
      pauseAll:policySetting(true),cacheMessages:policySetting(false),privateBudgetMiB:policySetting(32,32,{type:'integer',scope:'globalOnly'}),
      chargingOnly:policySetting(true),keySave:policySetting('Ctrl+S'),background:policySetting(true),futureHidden:policySetting(true)});
    panel.values=before;expect(panel.canReset()).toBe(true);panel.prepareReset();expect(panel.resetCore).toBe(c);expect(panel.resetServerId).toBe('');expect(panel.resetRevision).toBe(21);
    expect(panel.resetKeys).toEqual(['theme','pauseAll','cacheMessages','privateBudgetMiB']);expect(panel.resetNames).toEqual(['界面主题','暂停所有服务器的自动跟踪','允许缓存正文','本机私有缓存总上限（MiB）']);expect(panel.resetDescription()).toContain('内置默认值');expect(panel.resetDescription()).toContain('继承这些值的服务器');
    const after=globalPolicy({...before.settings,theme:policySetting('system',null,{type:'choice',scope:'globalOnly',parentValue:'system'}),pauseAll:policySetting(false,null),cacheMessages:policySetting(true,null),privateBudgetMiB:policySetting(64,null,{type:'integer',scope:'globalOnly'})},22);
    e.replies.set('policy.set',after);panel.resetVisible();await Promise.all(pending);
    expect(e.requests).toEqual([{op:'policy.set',scope:'global',expectedRevision:21,patch:{theme:null,pauseAll:null,cacheMessages:null,privateBudgetMiB:null}}]);expect(s.log).toEqual([]);expect(panel.values).toEqual(after);expect(panel.policyDrafts).toEqual({});expect(appearances).toEqual([after]);
    for(const key of ['language','chargingOnly','keySave','background','futureHidden'])expect(before.settings[key].override).not.toBeNull();
  });
  test('confirmations in either scope cannot be reused with another core or after scope, revision, visibility or permission changes',async()=>{
    const {c,e}=await create(),{c:other,e:otherEngine}=await create();e.requests=[];otherEngine.requests=[];const ui=await preferenceSource();
    for(const global of [false,true])for(const change of [
      (panel:any,host:any)=>{host.core=other;},(panel:any)=>{panel.serverId=global?A:'';},(panel:any)=>{panel.generation++;},
      (panel:any)=>{panel.values={...panel.values,revision:22};},(panel:any)=>{panel.confirm='';},(panel:any)=>{panel.reveal=false;},
      (panel:any)=>{panel.values={...panel.values,readOnly:true};},(panel:any)=>{panel.busy=true;}
    ]) {
      const {panel,pending,liveHost}=preferenceHarness(ui,c,true);panel.serverId=global?'':A;panel.serverName='A';panel.values=global?globalPolicy({cacheMessages:policySetting(false)}):serverPolicy({cacheMessages:policySetting(false)});
      panel.prepareReset();expect(panel.resetKeys).toEqual(['cacheMessages']);change(panel,liveHost);panel.resetVisible();await Promise.all(pending);expect(panel.policyDrafts).toEqual({});
    }
    expect(e.requests).toEqual([]);expect(otherEngine.requests).toEqual([]);
  });
  test('a device with only unavailable, unknown, inherited or readonly overrides has no reset and no write',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);panel.serverId='';
    panel.values=globalPolicy({theme:policySetting('system',null,{type:'choice',scope:'globalOnly'}),language:policySetting('en','en',{type:'choice',readOnly:true}),chargingOnly:policySetting(true),sound:policySetting(true),futureHidden:policySetting(true)});
    expect(panel.canReset()).toBe(false);panel.prepareReset();expect(panel.resetKeys).toEqual([]);expect(panel.confirm).toBe('');expect(panel.resetCore).toBeUndefined();expect(panel.message).toContain('本机');panel.resetVisible();await Promise.all(pending);expect(e.requests).toEqual([]);
  });
  test('search or collapsed advanced presentation never grows the frozen list and omitted keys remain overridden',async()=>{
    const {c,e,s}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);panel.serverId='';panel.query='not-a-match';panel.advancedOpen=false;
    panel.values=globalPolicy({autoFollowActive:policySetting(true),activityLimit:policySetting(0),cacheMessages:policySetting(true,null),futureHidden:policySetting(true)});panel.prepareReset();
    expect(panel.resetKeys).toEqual(['autoFollowActive','activityLimit']);expect(panel.resetNames).toEqual(['自动跟踪活跃叙述者','总跟踪预算']);panel.values.settings.cacheMessages=policySetting(false);panel.values.settings.retentionDays=policySetting(1);
    const after=globalPolicy({...panel.values.settings,autoFollowActive:policySetting(true,null),activityLimit:policySetting(3,null)},22);e.replies.set('policy.set',after);panel.resetVisible();await Promise.all(pending);
    expect(e.requests).toEqual([{op:'policy.set',scope:'global',expectedRevision:21,patch:{autoFollowActive:null,activityLimit:null}}]);expect(panel.values.settings.cacheMessages.override).toBe(false);expect(panel.values.settings.retentionDays.override).toBe(1);expect(s.log).toEqual([]);
  });
  test('device reset conflicts read current state once, keep only confirmed drafts and never replay or invoke cleanup',async()=>{
    class Conflict extends EngineStub {exec(native:boolean,handle:string,raw:string){const value=super.exec(native,handle,raw);return JSON.parse(raw).op==='policy.set'?JSON.stringify({ok:false,error:'revisionConflict'}):value;}}
    const {c,e,s}=await create(new Conflict());e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);panel.serverId='';const before=globalPolicy({cacheMessages:policySetting(false),retentionDays:policySetting(1),futureHidden:policySetting(true)});panel.values=before;
    e.replies.set('policy.get',{...before,revision:22});panel.prepareReset();panel.resetVisible();await Promise.all(pending);
    expect(e.requests).toEqual([{op:'policy.set',scope:'global',expectedRevision:21,patch:{cacheMessages:null,retentionDays:null}},{op:'policy.get',scope:'global'}]);expect(panel.policyStatus).toBe('conflict');expect(panel.policyDrafts).toEqual({cacheMessages:null,retentionDays:null});expect(s.log).toEqual([]);expect(panel.confirm).toBe('');
  });
});

test('retired quiet settings stay absent from Harmony entries, search and selective resets without erasing stored overrides',async()=>{
  const {c,e,s}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c,true);panel.serverId='';
  const quiet={quietEnabled:policySetting(true),quietStart:policySetting(1320),quietEnd:policySetting(420)},before=globalPolicy({...quiet,theme:policySetting('dark','dark',{type:'choice',scope:'globalOnly',parentValue:'system'})});panel.values=before;
  for(const query of ['quietEnabled','quietStart','quietEnd','quiet hours','免打扰','勿扰']){panel.search(query);expect(panel.visibleGroups()).toEqual([]);expect(panel.groups().flatMap((group:any)=>panel.searchTargets(group))).toEqual([]);}
  panel.search('');panel.prepareReset();expect(panel.resetKeys).toEqual(['theme']);expect(panel.resetNames).toEqual(['界面主题']);const after=globalPolicy({...quiet,theme:policySetting('system',null,{type:'choice',scope:'globalOnly',parentValue:'system'})},22);e.replies.set('policy.set',after);panel.resetVisible();await Promise.all(pending);
  expect(e.requests).toEqual([{op:'policy.set',scope:'global',expectedRevision:21,patch:{theme:null}}]);for(const key of Object.keys(quiet))expect(panel.values.settings[key].override).toEqual(before.settings[key].override);expect(s.log).toEqual([]);
});

describe('Harmony read-only sign-in snapshots',()=>{
  test('list accepts all shared states without any implicit auth or service request',async()=>{
    const {c,e}=await create();e.requests=[];
    for(const loginState of ['locked','cleanup','disconnected','offline','checking','verified','unverified','webUnknown','signedOut','mfa','expired','unavailable','mismatch'] as const){
      const row:Server={...record(),selected:true,userId:'subject',loginMode:'native',loginState,verifiedAt:1730000000000};
      e.rows.set(A,row);const [received]=await c.list();expect(loginSnapshot(received)).toEqual({loginMode:'native',loginState,verifiedAt:1730000000000});
    }
    expect(e.requests.every(q=>q.op==='list'&&Object.keys(q).length===1)).toBe(true);
  });
  test('retained bindings and older allocation replies are never inferred as verified',async()=>{
    const {c,e}=await create();const legacy={...record(),selected:true,userId:'retained'};e.rows.set(A,legacy);
    expect(loginSnapshot((await c.list())[0])).toEqual({loginMode:null,loginState:'unverified',verifiedAt:null});
    expect(loginSnapshot({...legacy,loginMode:'web'}).loginState).toBe('webUnknown');
    expect(loginSnapshot({...legacy,loginMode:null,loginState:'verified'}).loginState).toBe('unverified');
    expect(loginSnapshot({...legacy,loginMode:'native',loginState:'verified',selected:false}).loginState).toBe('disconnected');
    expect(loginSnapshot({...legacy,loginMode:'native',loginState:'verified',cleanup:'logout'}).loginState).toBe('cleanup');
    expect(loginSnapshot({...legacy,userId:null,loginMode:'native',loginState:'verified'}).loginState).toBe('unverified');
    const added=await c.add('https://new.invalid/','new');expect(added.loginState).toBeUndefined();
  });
  test('malformed login enum or timestamp is rejected, not displayed as a success',async()=>{
    const {c,e}=await create();
    for(const patch of [{loginMode:'cookie'},{loginMode:7},{loginState:'futureSuccess'},{verifiedAt:-1},{verifiedAt:1.5},{verifiedAt:'1730000000000'},{verifiedAt:Number.MAX_SAFE_INTEGER}]){
      e.rows.set(A,{...record(),...patch} as Server);await expect(c.list()).rejects.toThrow('BAD_SERVER_RECORD');
    }
    e.rows.set(A,{...record(),verifiedAt:0});expect(loginSnapshot((await c.list())[0]).verifiedAt).toBe(0);
  });
});

// Execute production display/permission helpers without compiling ArkUI or claiming device evidence.
function sourceMethods(source:string,names:string[]):string {
  return names.map(name=>{
    let start=source.indexOf(`  private ${name}(`);if(start<0)start=source.indexOf(`  private async ${name}(`);if(start<0)start=source.indexOf(`  ${name}(`);
    expect(start).toBeGreaterThanOrEqual(0);const open=source.indexOf('{',start);let end=open+1,depth=1;
    while(depth&&end<source.length){if(source[end]==='{')depth++;else if(source[end]==='}')depth--;end++;}
    expect(depth).toBe(0);return source.slice(start,end);
  }).join('\n');
}
async function indexModel(core:Connector, permission:()=>Promise<string>=async()=> 'enabled') {
  const ui=await Bun.file(new URL('../entry/src/main/ets/pages/Index.ets',import.meta.url)).text();
  const methods=sourceMethods(ui,['state','loginLabel','identity','loginSource','noticeLabel','verifiedTime','loadNoticeStatus','refreshBinding','cancelStatus','scheduleStatus','changeVisibility']);
  const js=new Bun.Transpiler({loader:'ts'}).transformSync(`class IndexModel {${methods}}`),liveHost={core};
  const panel=new Function('host','loginSnapshot','notificationCategoryAllowed','notificationPolicyReply','notificationSettingAvailable','notificationSwitch','notificationPermission','setTimeout','clearTimeout',
    `${js}\nreturn new IndexModel();`)(liveHost,loginSnapshot,notificationCategoryAllowed,notificationPolicyReply,notificationSettingAvailable,notificationSwitch,permission,()=>0,()=>{});
  Object.assign(panel,{attached:true,reveal:true,phase:'ready',gen:1,statusSerial:0,statusTimer:-1,servers:[],noticeMaster:null,noticeSettings:{},noticePermission:'unavailable',
    t:(zh:string)=>zh,syncPresented:()=>{},refreshDelivery:()=>{},hideWeb:()=>{},setPresented:()=>{},noticeArrived:()=>{}});
  return {panel,ui,liveHost};
}

describe('Harmony identity display and late-result isolation',()=>{
  test('only a verified native/web snapshot displays an account, and lock hides names, addresses and accessibility identities',async()=>{
    const {c}=await create(),{panel,ui}=await indexModel(c);
    const row:Server={...record(),selected:true,userId:'private-account',loginMode:'native',loginState:'unverified',verifiedAt:1730000000000};
    expect(panel.identity(row)).not.toContain(row.userId);expect(panel.identity({...row,loginState:'verified'})).toContain(row.userId);
    expect(panel.loginLabel({...row,loginMode:'web',loginState:'webUnknown'})).toContain('状态待核验');
    expect(panel.verifiedTime(row)).not.toContain('Invalid');expect(panel.verifiedTime({...row,verifiedAt:null})).toContain('尚无');
    panel.reveal=false;expect(panel.identity({...row,loginState:'verified'})).not.toContain(row.userId);expect(panel.state(row)).toBe('已锁定');
    expect(ui).toContain("this.reveal ? row.name : this.t('服务器','Server')");expect(ui).toContain('if (this.reveal) { Text(row.url)');
    expect(ui).not.toContain("this.reveal && row.userId ? this.t('当前绑定：'");expect(ui).toContain('foreground reception only');
  });
  test('an old list reply cannot replace a newly displayed account/profile/epoch',async()=>{
    const {c,e}=await create();e.rows.set(A,{...record(),selected:true,userId:'old-account',loginMode:'native',loginState:'verified'});
    const {panel}=await indexModel(c);let release=()=>{},entered=()=>{},first=true;
    const pause=new Promise<void>(r=>{release=r;}),started=new Promise<void>(r=>{entered=r;}),call=e.call.bind(e);
    e.call=async(h,body)=>{const answer=await call(h,body);if(JSON.parse(body).op==='list'&&first){first=false;entered();await pause;}return answer;};
    const old=panel.refreshBinding();await started;
    e.rows.set(A,{...record(),profile:Q,authEpoch:2,selected:true,userId:'new-account',loginMode:'native',loginState:'verified'});
    await panel.refreshBinding();release();await old;
    expect(panel.servers[0].userId).toBe('new-account');expect(panel.servers[0].profile).toBe(Q);expect(panel.servers[0].authEpoch).toBe(2);
  });
  test('a permission reply captured before lock cannot restore notification state after concealment',async()=>{
    const {c,e}=await create();e.rows.set(A,{...record(),selected:true,userId:'private-account',loginMode:'native',loginState:'verified'});
    e.replies.set('policy.get',globalPolicy({systemNotifications:policySetting(true,true,{type:'boolean',scope:'globalOnly'})}));
    let finish=()=>{},entered=()=>{};const wait=new Promise<void>(r=>{finish=r;}),started=new Promise<void>(r=>{entered=r;});
    const {panel}=await indexModel(c,async()=>{entered();await wait;return 'enabled';});
    const pending=panel.refreshBinding();await started;panel.reveal=false;panel.changeVisibility();finish();await pending;
    expect(panel.noticeMaster).toBeNull();expect(panel.noticeSettings).toEqual({});expect(panel.noticePermission).toBe('unavailable');
    expect(panel.identity(panel.servers[0])).not.toContain('private-account');
  });
});

describe('Harmony scoped notification settings',()=>{
  test('supported typed switches are available by scope, while unknown quick actions and historical untyped sound stay hidden',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending}=preferenceHarness(await preferenceSource(),c);
    const typed=(key:string)=>policySetting(true,true,{type:'boolean',scope:key==='systemNotifications'?'globalOnly':'both'});
    panel.values=serverPolicy(Object.fromEntries(NOTIFICATION_KEYS.map(key=>[key,typed(key)])));
    const group=panel.groups().find((g:any)=>g.id==='notifications');
    expect(panel.options(group).map((o:any)=>o.key)).toEqual(['notifyServer','notifyOutline','notifyPlan','notifyWaiting','notifyChat','sound']);
    panel.update('systemNotifications',false);panel.update('quickOutline',true);panel.update('quickPlan',true);expect(pending).toEqual([]);
    panel.values.settings.sound=policySetting(true);expect(panel.options(group).some((o:any)=>o.key==='sound')).toBe(false);
    panel.serverId='';panel.values=globalPolicy(Object.fromEntries(NOTIFICATION_KEYS.map(key=>[key,typed(key)])));
    expect(panel.options(group).map((o:any)=>o.key)).toEqual(NOTIFICATION_KEYS);expect(e.requests).toEqual([]);
  });
  test('per-server inherit/on/off remains a CAS choice; confirmed notification writes reach the host without enabling OS permission',async()=>{
    const {c,e,s}=await create();e.requests=[];const {panel,pending,noticeUpdates}=preferenceHarness(await preferenceSource(),c,true);
    const initial=policySetting(true,null,{type:'boolean',scope:'both',parentValue:true});panel.values=serverPolicy({notifyOutline:initial});
    const saved=serverPolicy({notifyOutline:policySetting(false,false,{type:'boolean',scope:'both',parentValue:true})},22);e.replies.set('policy.set',saved);
    const option=panel.options(panel.groups().find((g:any)=>g.id==='notifications'))[0];
    panel.selectValue(option,initial,2);await Promise.all(pending);
    expect(e.requests).toEqual([{op:'policy.set',scope:'server',serverId:A,expectedRevision:21,patch:{notifyOutline:false}}]);
    expect(noticeUpdates).toEqual([saved]);expect(panel.policyStatus).toBe('saved');expect(s.log).toEqual([]);
  });
  test('a late global notification confirmation revokes through the live host but cannot overwrite a new scope',async()=>{
    const {c,e}=await create();e.requests=[];const {panel,pending,noticeUpdates}=preferenceHarness(await preferenceSource(),c,true);panel.serverId='';
    panel.values=globalPolicy({systemNotifications:policySetting(true,true,{type:'boolean',scope:'globalOnly'})});
    const saved=globalPolicy({systemNotifications:policySetting(false,false,{type:'boolean',scope:'globalOnly'})},22);e.replies.set('policy.set',saved);
    let finish=()=>{};const hold=new Promise<void>(r=>{finish=r;}),call=e.call.bind(e);
    e.call=async(h,body)=>{const result=await call(h,body);if(JSON.parse(body).op==='policy.set')await hold;return result;};
    panel.update('systemNotifications',false);panel.generation++;panel.serverId=B;const newer={...serverPolicy({cacheMessages:policySetting(true)}),serverId:B};panel.values=newer;panel.busy=false;
    finish();await Promise.all(pending);expect(panel.values).toBe(newer);expect(noticeUpdates).toEqual([saved]);expect(e.requests).toHaveLength(1);
  });
});

async function permissionModel(core:Connector, request:()=>Promise<string>, query:()=>Promise<string>=async()=> 'disabled') {
  const ui=await preferenceSource(),methods=sourceMethods(ui,['loadNoticePermission','refreshNoticePermission','requestNoticePermission','conceal']);
  const js=new Bun.Transpiler({loader:'ts'}).transformSync(`class PermissionModel {${methods}}`);let rechecks=0;
  const panel=new Function('host','notificationPermission','requestNotificationPermission','notificationPolicyReply','notificationSwitch',`${js}\nreturn new PermissionModel();`)(
    {core,recheck:async()=>{rechecks++;}},query,request,notificationPolicyReply,notificationSwitch);
  Object.assign(panel,{reveal:true,serverId:'',generation:1,permissionSerial:0,permissionBusy:false,busy:false,noticePermission:'unavailable',permissionMessage:'',
    t:(zh:string)=>zh,ctx:()=>({}),clearCharging:()=>{},clearResetDraft:()=>{},clearProxyCredentialsDraft:()=>{},clearNavigation:()=>{},reload:()=>{}});
  return {panel,rechecks:()=>rechecks};
}

describe('Harmony explicit system-notification authorization',()=>{
  test('loading only queries permission; the actual disabled device master prevents a request',async()=>{
    const {c,e}=await create();let requests=0;const {panel}=await permissionModel(c,async()=>{requests++;return 'enabled';});
    e.replies.set('policy.get',globalPolicy({systemNotifications:policySetting(false,false,{type:'boolean',scope:'globalOnly'})}));
    await panel.loadNoticePermission(1);expect(panel.noticePermission).toBe('disabled');expect(requests).toBe(0);
    await panel.requestNoticePermission();expect(requests).toBe(0);expect(panel.permissionBusy).toBe(false);expect(panel.permissionMessage).toContain('先开启');
  });
  test('an explicit click may request, but a duplicate click/query cannot cancel its ownership or leave the panel busy',async()=>{
    const {c,e}=await create();e.replies.set('policy.get',globalPolicy({systemNotifications:policySetting(true,true,{type:'boolean',scope:'globalOnly'})}));
    let requests=0,finish=()=>{},entered=()=>{};const hold=new Promise<void>(r=>{finish=r;}),started=new Promise<void>(r=>{entered=r;});
    const {panel,rechecks}=await permissionModel(c,async()=>{requests++;entered();await hold;return 'disabled';});
    const first=panel.requestNoticePermission();await started;await panel.requestNoticePermission();await panel.loadNoticePermission(1);
    finish();await first;expect(requests).toBe(1);expect(panel.permissionBusy).toBe(false);expect(panel.noticePermission).toBe('disabled');expect(rechecks()).toBe(1);
  });
  test('a late authorization result after locking cannot restore private panel state or automatically request again',async()=>{
    const {c,e}=await create();e.replies.set('policy.get',globalPolicy({systemNotifications:policySetting(true,true,{type:'boolean',scope:'globalOnly'})}));
    let finish=()=>{},entered=()=>{};const hold=new Promise<void>(r=>{finish=r;}),started=new Promise<void>(r=>{entered=r;});
    const {panel,rechecks}=await permissionModel(c,async()=>{entered();await hold;return 'enabled';});
    const first=panel.requestNoticePermission();await started;panel.reveal=false;panel.conceal();finish();await first;
    expect(panel.permissionBusy).toBe(false);expect(panel.noticePermission).toBe('unavailable');expect(panel.permissionMessage).toBe('');expect(rechecks()).toBe(0);
  });
});

async function authPanelModel(row:Server,result:number,proof:boolean) {
  const ui=await Bun.file(new URL('../entry/src/main/ets/pages/AuthPanel.ets',import.meta.url)).text();
  const methods=sourceMethods(ui,['clearPending','armPending','reset','knownBinding','rebind','submit','explain']);
  const js=new Bun.Transpiler({loader:'ts'}).transformSync(`class AuthModel {${methods}}`);
  let auth=0,checks=0,changes=0,saves=0,pairSaves=0,cancelled=0,nextTimer=0;
  const timers=new Map<number,()=>void>(),log:string[]=[],savedPairs:{username:Uint8Array,password:Uint8Array}[]=[];
  const core={list:async()=>[row],allocation:async()=>row,bound:async()=>true,verified:async()=>{checks++;return proof;},
    account:async()=>({serverId:row.id,profile:row.profile,authEpoch:row.authEpoch,credentialSource:null,savedCredentialsSource:null,
      credentialsSaved:pairSaves>0,startupAutoLogin:true,startupEligible:false,startupAttempted:false,webEnabled:true,nativeEnabled:true}),
    signIn:async()=>{auth++;return result;},challenge:async()=>result,cancelAuth:async()=>{cancelled++;return 0;},
    recordCredentials:async()=>{log.push('receipt');return 0;},copyVerifiedSession:async()=>new Uint8Array([17])};
  const panel=new Function('host','util','loginSnapshot','saveSession','restoreSession','forgetSession','cacheKey','saveAccount','forgetAccount',
    'setTimeout','clearTimeout','PENDING_PAIR_TTL_MS',`${js}\nreturn new AuthModel();`)(
    {core},{TextEncoder:class {encodeInto(text:string){return new TextEncoder().encode(text);}}},loginSnapshot,async()=>{saves++;},async()=>null,async()=>{},async()=>new Uint8Array(32),
    async(_ctx:unknown,_scope:unknown,username:Uint8Array,password:Uint8Array,current:()=>Promise<boolean>)=>{
      expect(await current()).toBe(true);log.push('pair');pairSaves++;savedPairs.push({username:username.slice(),password:password.slice()});
    },async()=>{},(callback:()=>void,ms:number)=>{expect(ms).toBe(PENDING_PAIR_TTL_MS);timers.set(++nextTimer,callback);return nextTimer;},
    (id:number)=>timers.delete(id),PENDING_PAIR_TTL_MS);
  Object.assign(panel,{serverId:row.id,profile:row.profile,mount:row.url,authEpoch:row.authEpoch,visible:true,busy:false,generation:1,username:'example',password:'private-password',code:'',
    pendingInput:[],pendingPair:new PendingAccountPair(),pendingTimer:-1,authOwner:null,account:null,savePair:false,status:'',verified:false,needsMfa:false,backup:false,remember:true,
    privateCache:false,t:(zh:string)=>zh,changed:()=>{changes++;},getUIContext:()=>({getHostContext:()=>({})})});
  return {panel,core,timers,log,savedPairs,auth:()=>auth,checks:()=>checks,changes:()=>changes,saves:()=>saves,pairSaves:()=>pairSaves,cancelled:()=>cancelled};
}

describe('Harmony native authentication UI remains mode- and proof-bound',()=>{
  test('a selected web identity cannot be reported as native verified or dispatched through the native password worker',async()=>{
    const row:Server={...record(),selected:true,userId:'subject',loginMode:'web',loginState:'verified'};
    const x=await authPanelModel(row,0,true);await x.panel.knownBinding();expect(x.panel.verified).toBe(false);expect(x.checks()).toBe(0);
    await x.panel.submit('sign');expect(x.auth()).toBe(0);expect(x.saves()).toBe(0);expect(x.panel.password).toBe('');expect(x.panel.status).toContain('显式退出');
  });
  test('an MFA response refreshes the shared snapshot immediately without claiming sign-in or saving a session',async()=>{
    const row:Server={...record(),selected:true,userId:null,loginMode:'native',loginState:'mfa'};
    const x=await authPanelModel(row,1,false);await x.panel.submit('sign');
    expect(x.auth()).toBe(1);expect(x.changes()).toBe(1);expect(x.panel.needsMfa).toBe(true);expect(x.panel.verified).toBe(false);expect(x.saves()).toBe(0);expect(x.panel.password).toBe('');
  });
  test('success from a typed worker still needs a current verified core binding before the UI or vault reports success',async()=>{
    const row:Server={...record(),selected:true,userId:'subject',loginMode:'native',loginState:'unverified'};
    const x=await authPanelModel(row,0,false);await x.panel.submit('sign');
    expect(x.auth()).toBe(1);expect(x.checks()).toBe(1);expect(x.changes()).toBe(1);expect(x.panel.verified).toBe(false);expect(x.saves()).toBe(0);expect(x.panel.status).toContain('尚未核验');
  });
});

describe('Harmony explicit full-pair saving and pending MFA cleanup',()=>{
  test('only explicit pair consent saves the entered username, after proof and before the native metadata receipt',async()=>{
    const row:Server={...record(),selected:true,userId:'subject-not-username',loginMode:'native'};
    const x=await authPanelModel(row,0,true);x.panel.savePair=true;
    await x.panel.submit('sign');
    expect(x.log).toEqual(['pair','receipt']);expect(x.pairSaves()).toBe(1);
    expect(new TextDecoder().decode(x.savedPairs[0].username)).toBe('example');
    expect(new TextDecoder().decode(x.savedPairs[0].password)).toBe('private-password');
    expect(x.panel.password).toBe('');expect(x.panel.pendingPair.take(row)).toBeNull();expect(x.timers.size).toBe(0);
    const y=await authPanelModel(row,0,true);await y.panel.submit('sign');expect(y.log).toEqual([]);expect(y.pairSaves()).toBe(0);
  });
  test('MFA timeout erases the retained pair and shrinks native auth without replaying a password',async()=>{
    const row:Server={...record(),selected:true,userId:null,loginMode:'native',loginState:'mfa'};
    const x=await authPanelModel(row,1,false);x.panel.savePair=true;await x.panel.submit('sign');
    const retainedUser=x.panel.pendingPair.username as Uint8Array,retainedPassword=x.panel.pendingPair.password as Uint8Array;
    expect(retainedUser.byteLength).toBeGreaterThan(0);expect(x.pairSaves()).toBe(0);expect(x.timers.size).toBe(1);
    [...x.timers.values()][0]();await Promise.resolve();
    expect(retainedUser.every(value=>value===0)).toBe(true);expect(retainedPassword.every(value=>value===0)).toBe(true);
    expect(x.panel.needsMfa).toBe(false);expect(x.panel.pendingPair.owner).toBeNull();expect(x.cancelled()).toBe(1);expect(x.auth()).toBe(1);
  });
  test('an old success after concealment cannot save credentials or clear a newer UI draft',async()=>{
    const row:Server={...record(),selected:true,userId:'subject',loginMode:'native'};
    const x=await authPanelModel(row,0,true);let entered=()=>{},release=()=>{};
    const invoked=new Promise<void>(r=>{entered=r;}),hold=new Promise<void>(r=>{release=r;});
    x.core.signIn=async()=>{entered();await hold;return 0;};x.panel.savePair=true;
    const pending=x.panel.submit('sign');await invoked;
    const retained=x.panel.pendingPair.password as Uint8Array;
    x.panel.visible=false;x.panel.reset();x.panel.username='newer-scope-draft';
    expect(retained.every(value=>value===0)).toBe(true);expect(x.cancelled()).toBe(1);
    release();await pending;
    expect(x.log).toEqual([]);expect(x.pairSaves()).toBe(0);expect(x.saves()).toBe(0);expect(x.checks()).toBe(0);
    expect(x.panel.username).toBe('newer-scope-draft');expect(x.panel.verified).toBe(false);
  });
});

test('the commercial session host scans once to withdraw the last disconnected scope, but never manufactures background entitlement',async()=>{
  const source=await Bun.file(new URL('../entry/src/main/ets/host/SessionHost.ets',import.meta.url)).text();
  const js=new Bun.Transpiler({loader:'ts'}).transformSync(`class NoticeHost {${sourceMethods(source,['refreshNotices'])}}`);
  let scans=0;const timers:(()=>void)[]=[];
  const model=new Function('syncDeviceNotices','AppStorage','setTimeout','clearTimeout',`${js}\nreturn new NoticeHost();`)(
    async(_ctx:unknown,_core:unknown,live:()=>boolean)=>{expect(live()).toBe(true);scans++;},{get:()=>true},(job:()=>void)=>{timers.push(job);return timers.length;},()=>{});
  Object.assign(model,{foreground:true,shield:true,listening:true,core:{},context:{},cycle:1,noticeTimer:-1,authorizedSource:true});
  model.refreshNotices(false);await Promise.resolve();await Promise.resolve();await Promise.resolve();
  expect(scans).toBe(1);expect(timers).toHaveLength(0);
  model.refreshNotices(true);await Promise.resolve();await Promise.resolve();await Promise.resolve();expect(scans).toBe(2);expect(timers).toHaveLength(1);
  model.foreground=false;model.refreshNotices(true);expect(scans).toBe(2);
  expect(source).toContain('eligible: false');expect(source).toContain('notificationPermission()');
  const manifest=JSON.parse(await Bun.file(new URL('../entry/src/main/module.json5',import.meta.url)).text());
  expect(manifest.module.extensionAbilities).toBeUndefined();expect(JSON.stringify(manifest)).not.toContain('KEEP_BACKGROUND_RUNNING');
});
