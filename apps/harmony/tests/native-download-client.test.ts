import { describe, expect, test } from 'bun:test';
import { Connector, displayPage } from '../entry/src/main/ets/host/Connector';
import type { Bridge, ReaderPage, SecretBridge, Server } from '../entry/src/main/ets/host/Connector';
import type { DownloadSnapshot } from '../entry/src/main/ets/host/DownloadService';

const ROW:Server={id:'a'.repeat(32),profile:'b'.repeat(32),authEpoch:3,userId:'subject',selected:true,cleanup:null,name:'Fixture',url:'https://fixture.invalid/n/'};
function barrier<T>(){let done!:(value:T)=>void;const promise=new Promise<T>(resolve=>{done=resolve;});return{promise,done};}
async function fixture(){
  let row={...ROW},verified=true;const requests:unknown[]=[],calls:any[]=[],bytes:Uint8Array[]=[],jobs=new Set<string>();
  const snapshot:DownloadSnapshot={id:31,serverId:row.id,profile:row.profile,authEpoch:3,state:'receiving',filename:'fixture.html',received:7,total:10,errorCode:null};
  const bridge:Bridge={open:async()=> 'handle-private',close:async()=>{},call:async(h,body)=>{
    expect(h).toBe('handle-private');const request=JSON.parse(body);requests.push(request);
    if(request.op==='list')return JSON.stringify({ok:true,data:[row]});
    if(request.op==='service.status')return JSON.stringify({ok:true,data:{verified,authEpoch:row.authEpoch}});
    throw Error('unexpected management request');
  },callNative:async()=>{throw Error('download secrets must never use management JSON');}};
  const binary:SecretBridge={auth:async()=>-1,mfa:async()=>-1,restore:async()=>-1,cacheKey:async()=>-1,session:async()=>new Uint8Array(0),
    downloadStart:async(h,id,epoch,profile,target,fd,limit,consent)=>{calls.push(['start',h,id,epoch,profile,fd,limit,consent]);bytes.push(target.slice());jobs.add('dj-31');return'dj-31';},
    downloadStatus:async(h,job)=>{calls.push(['status',h,job]);return JSON.stringify({ok:true,data:snapshot});},
    downloadCancel:async(h,job)=>{calls.push(['cancel',h,job]);return jobs.has(job)?0:-1;},
    downloadRelease:async(h,job)=>{calls.push(['release',h,job]);return jobs.delete(job)?0:-1;},
    downloadCommit:async(h,job)=>{calls.push(['commit',h,job]);return jobs.has(job)?0:-1;},
    exportMethods:async(h,id,epoch,profile,consent)=>{calls.push(['methods',h,id,epoch,profile,consent]);return JSON.stringify({ok:true,data:{totp:true,backupCode:false,passkey:true}});},
    exportDownload:async(h,id,epoch,profile,selection,method,password,code,passphrase,fd,limit,consent)=>{
      calls.push(['export',h,id,epoch,profile,selection,method,fd,limit,consent]);bytes.push(password.slice(),code.slice(),passphrase.slice());jobs.add('dj-31');return'dj-31';},
    readerShareDownload:async(h,id,epoch,profile,narrator,share,fd,limit,consent)=>{calls.push(['share',h,id,epoch,profile,narrator,share,fd,limit,consent]);jobs.add('dj-31');return'dj-31';}};
  const core=new Connector(bridge,{canOpen:()=>false,clear:async()=>false,clearSecrets:async()=>{},clearAlerts:async()=>{},noteNew:async()=>{},neverMounted:async()=>false,forgetProof:async()=>{}},binary);
  await core.start('/app-private');requests.length=0;
  return{core,binary,requests,calls,bytes,jobs,snapshot,change:(patch:Partial<Server>)=>{row={...row,...patch};},proof:(value:boolean)=>{verified=value;}};
}
const encode=(value:string)=>new TextEncoder().encode(value),live=()=>true,LIMIT=1024*1024*1024;

describe('Harmony typed native downloads with the real Connector, synthetic ABI peer',()=>{
  test('a download passes typed target and fd, wipes input immediately and never puts a URL in management JSON',async()=>{
    const x=await fixture(),target=encode('https://fixture.invalid/n/api/shares/fixture-capability');
    expect(await x.core.startDownload(ROW,target,11,LIMIT,live)).toBe('dj-31');
    expect(target.every(value=>value===0)).toBe(true);expect(new TextDecoder().decode(x.bytes[0])).toContain('fixture-capability');
    expect(x.calls[0]).toEqual(['start','handle-private',ROW.id,3,ROW.profile,11,LIMIT,true]);
    expect(JSON.stringify(x.requests)).not.toContain('fixture-capability');expect(x.requests.every((q:any)=>q.op==='list')).toBe(true);
  });
  test('stale visibility, invalid fds and oversize targets reject before native dispatch and still wipe',async()=>{
    for(const [fd,size,allowed] of [[-1,4,true],[1,8193,true],[1,4,false]] as const){
      const x=await fixture(),target=new Uint8Array(size).fill(23);
      await expect(x.core.startDownload(ROW,target,fd,LIMIT,()=>allowed)).rejects.toThrow('DOWNLOAD_UNAVAILABLE');
      expect(x.calls).toHaveLength(0);expect(target.every(value=>value===0)).toBe(true);
    }
  });
  test('an old export result after epoch rotation is cancelled and released, with secret bytes cleared before it settles',async()=>{
    const x=await fixture(),entered=barrier<void>(),finish=barrier<string>();
    const owned:Uint8Array[]=[];
    x.binary.exportDownload=async(_h,_id,_ep,_profile,_selection,_method,p,c,s)=>{owned.push(p.slice(),c.slice(),s.slice());x.jobs.add('dj-31');entered.done();return finish.promise;};
    const password=encode('native-password'),code=encode('123456'),phrase=encode('export-phrase');
    const pending=x.core.exportDownload(ROW,7,1,password,code,phrase,8,LIMIT,live);await entered.promise;
    expect([password,code,phrase].every(value=>value.every(byte=>byte===0))).toBe(true);
    x.change({authEpoch:4});finish.done('dj-31');await expect(pending).rejects.toThrow('DOWNLOAD_UNAVAILABLE');
    expect(x.calls).toEqual([['cancel','handle-private','dj-31'],['release','handle-private','dj-31']]);
    expect(new TextDecoder().decode(owned[0])).toBe('native-password');expect(JSON.stringify(x.requests)).not.toContain('native-password');
  });
  test('provider export keeps methods/password/code/passphrase typed and does not fall back to password-only',async()=>{
    const x=await fixture();expect(await x.core.exportMethods(ROW,live)).toEqual({totp:true,backupCode:false,passkey:true});
    const password=encode('native-password'),code=encode('123456'),phrase=encode('export-phrase');
    expect(await x.core.exportDownload(ROW,4,1,password,code,phrase,9,LIMIT,live)).toBe('dj-31');
    expect(x.calls.at(-1)).toEqual(['export','handle-private',ROW.id,3,ROW.profile,4,1,9,LIMIT,true]);
    expect(JSON.stringify(x.requests)).not.toContain('native-password');expect(JSON.stringify(x.requests)).not.toContain('export-phrase');
    for(const method of [0,3,1.5]){
      const p=encode('native-password'),c=encode('123456'),s=encode('export-phrase');
      await expect(x.core.exportDownload(ROW,4,method,p,c,s,9,LIMIT,live)).rejects.toThrow('EXPORT_UNAVAILABLE');
      expect([p,c,s].every(value=>value.every(byte=>byte===0))).toBe(true);
    }
  });
  test('ordinary export supplies no borrowed secrets and unverified accounts cannot query methods or export',async()=>{
    const x=await fixture();expect(await x.core.exportDownload(ROW,3,0,new Uint8Array(),new Uint8Array(),new Uint8Array(),8,LIMIT,live)).toBe('dj-31');
    const bad=encode('must-not-use');await expect(x.core.exportDownload(ROW,3,0,bad,new Uint8Array(),new Uint8Array(),8,LIMIT,live)).rejects.toThrow('EXPORT_UNAVAILABLE');expect(bad.every(v=>v===0)).toBe(true);
    x.proof(false);await expect(x.core.exportMethods(ROW,live)).rejects.toThrow('EXPORT_UNAVAILABLE');
    await expect(x.core.exportDownload(ROW,3,0,new Uint8Array(),new Uint8Array(),new Uint8Array(),8,LIMIT,live)).rejects.toThrow('EXPORT_UNAVAILABLE');
    expect(x.calls.filter(value=>value[0]==='export')).toHaveLength(1);
  });
  test('share downloads use only the narrator and safe opaque handle, never a share URL or cached capability',async()=>{
    const x=await fixture();expect(await x.core.readerShareDownload(ROW,'narrator-1',73,8,LIMIT,live)).toBe('dj-31');
    expect(x.calls[0]).toEqual(['share','handle-private',ROW.id,3,ROW.profile,'narrator-1',73,8,LIMIT,true]);
    for(const value of [0,-1,1.1,Number.MAX_SAFE_INTEGER+1])await expect(x.core.readerShareDownload(ROW,'narrator-1',value,8,LIMIT,live)).rejects.toThrow('SHARE_UNAVAILABLE');
    await expect(x.core.readerShareDownload(ROW,'https://foreign.invalid/',73,8,LIMIT,live)).rejects.toThrow('SHARE_UNAVAILABLE');
    expect(JSON.stringify(x.requests)).not.toContain('share');
  });
  test('malformed safe-method metadata and invalid status never become usable success',async()=>{
    const x=await fixture();x.binary.exportMethods=async()=>JSON.stringify({ok:true,data:{totp:'yes',backupCode:false,passkey:true}});
    await expect(x.core.exportMethods(ROW,live)).rejects.toThrow('EXPORT_METHODS_UNAVAILABLE');
    for(const patch of [{received:-1},{total:4},{profile:'foreign'},{authEpoch:0},{state:'saved'},{errorCode:'https://secret.invalid/'}]){
      x.binary.downloadStatus=async()=>JSON.stringify({ok:true,data:{...x.snapshot,...patch}});
      await expect(x.core.downloadStatus('dj-31')).rejects.toThrow('BAD_DOWNLOAD_STATUS');
    }
  });
});

describe('native reader download references never leak into cache/preview projection',()=>{
  const page:ReaderPage={status:'online',source:'online',confirmedAt:1700000000,expiresAt:1700000060,beforeSeq:null,anchorLost:false,
    rows:[{id:'message-1',stream:'narrator-1',role:'assistant',seq:1,time:null,blocks:[{kind:'text',text:'safe'}]}],
    onlineShares:[{handle:73,messageId:'message-1',blockId:'block-1'}]};
  test('only explicit online/syncing fetch projection may retain bounded references belonging to visible messages',()=>{
    expect(displayPage(page).onlineShares).toBeUndefined();
    expect(displayPage(page,true).onlineShares).toEqual(page.onlineShares);
    expect(displayPage({...page,status:'syncing'},true).onlineShares).toEqual(page.onlineShares);
    for(const status of ['offline','locked','unavailable','lostAccess'])expect(displayPage({...page,status},true).onlineShares).toBeUndefined();
    expect(displayPage({...page,source:'cache'},true).onlineShares).toBeUndefined();
    const projected=displayPage({...page,onlineShares:[page.onlineShares![0],page.onlineShares![0],{handle:74,messageId:'not-shown'},
      {handle:0,messageId:'message-1'},{handle:Number.MAX_SAFE_INTEGER+1,messageId:'message-1'}, {handle:75,messageId:'message-1',blockId:'\nprivate'}]},true);
    expect(projected.onlineShares).toEqual(page.onlineShares);
  });
});
