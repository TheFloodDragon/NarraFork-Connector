import { describe, expect, test } from 'bun:test';
import { Connector, displayLeaseMs, displayPage, lockedPage, validId } from '../entry/src/main/ets/host/Connector';
import type { Bridge, Isolation, ReaderPage, Server } from '../entry/src/main/ets/host/Connector';
const A='a'.repeat(32), B='b'.repeat(32), P='1'.repeat(32), Q='2'.repeat(32), NEXT='3'.repeat(32);
const record=(id=A,p=P,url='https://same.invalid/a/'):Server=>({id,profile:p,name:'NF',url,selected:false,authEpoch:1,userId:null,cleanup:null});
class EngineStub implements Bridge {
  rows = new Map<string,Server>(); log: string[]=[]; requests: any[]=[]; lastReceipt: any;
  failReceipt=false; mixed=false; replies=new Map<string,unknown>();
  async open(_dir:string){ return 'opaque'; } async close(h:string){expect(h).toBe('opaque');this.log.push('close');}
  async call(h:string,p:string){return this.exec(false,h,p);} async callNative(h:string,p:string){return this.exec(true,h,p);}
  exec(n:boolean,h:string,raw:string){expect(h).toBe('opaque'); const r=JSON.parse(raw);this.requests.push(r);this.log.push((n?'native:':'ui:')+r.op);
    let row=this.rows.get(r.serverId), data:unknown=null; const fail=(error:string)=>JSON.stringify({ok:false,error});
    if (n !== (r.op.startsWith('device.') || r.op==='cleaned')) return fail('wrongEntry');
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

describe('native-only text projection',()=>{
  const example:ReaderPage={status:'offline',confirmedAt:1730000000,expiresAt:1730003600,rows:[{id:'object',stream:'main',role:'assistant',seq:4,time:null,blocks:[{kind:'text',text:'<b>plain text</b>'},{kind:'tool',text:'secret output'},{kind:'new',text:'not projected'}]}],beforeSeq:3,anchorLost:false};
  test('a visible projection cannot outlive its last confirmed read or grow its lease across app restarts',()=>{
    const now=example.confirmedAt!*1000;
    expect(displayLeaseMs(example,2,now+1000)).toBe(119000);expect(displayLeaseMs(example,1,now+60001)).toBe(0);
    expect(displayLeaseMs(example,9000,now)).toBe(15*60000);expect(displayLeaseMs(example,undefined,now)).toBe(0);
    expect(displayLeaseMs(example,2,now-1000)).toBe(0);expect(displayLeaseMs({...example,status:'online'},undefined,now)).toBe(60000);
    expect(displayLeaseMs({...example,expiresAt:example.confirmedAt!+5},15,now)).toBe(5000);
    expect(displayLeaseMs({...example,expiresAt:undefined},15,now)).toBe(0);
  });
  test('unknown, denied, missing freshness and oversize results cannot disclose rows',()=>{for(const status of ['locked','lostAccess','unavailable','firstSync','future'])expect(displayPage({...example,status}).rows).toEqual([]);
    expect(displayPage({...example,confirmedAt:null}).rows).toEqual([]);expect(displayPage({...example,rows:Array(101).fill(example.rows[0])})).toEqual(lockedPage());});
  test('only plain text survives; unknown/tool have no raw body, historical paging is scoped and releases interest',async()=>{const {c,e}=await create();e.replies.set('reader.page',example); const p=await c.read(A,'n',4); expect(p.rows[0].blocks).toEqual([{kind:'text',text:'<b>plain text</b>'},{kind:'tool'},{kind:'unknown'}]);
    await c.releaseRead(A,'n');expect(e.requests).toContainEqual({op:'reader.page',serverId:A,narratorId:'n',beforeSeq:4});expect(e.requests).toContainEqual({op:'reader.release',serverId:A,narratorId:'n'});});
  test('locked inbox ignores stray rows; action lookup is not a command/URL',async()=>{const {c,e}=await create();e.replies.set('inbox.list',{locked:true,items:[{actionId:A}]});expect(await c.inbox(A)).toEqual({locked:true,items:[]});expect(validId('A'.repeat(32))).toBe(false);});
});
