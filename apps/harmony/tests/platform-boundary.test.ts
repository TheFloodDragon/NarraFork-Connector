import { describe, expect, test } from 'bun:test';
import { incomingReceipt, partitionKey, receiptAction, ScopedAssets, ScopedNotices } from '../entry/src/main/ets/platform/PlatformBoundary';
import type { AlertPort, NativeInboxNotice } from '../entry/src/main/ets/platform/PlatformBoundary';
const id='1'.repeat(32), profile='2'.repeat(32), other='3'.repeat(32), receipt='a'.repeat(64);
function setup() {
  let now=100,allowed=true,unlocked=true,acl=true,current=true,opened=0,posted=0;
  const cancelled:string[]=[];
  const port:AlertPort<number>={now:()=>now,permitted:async()=>allowed,unlocked:async()=>unlocked,newReceipt:async()=>receipt,
    post:async(_ctx,_key,_receipt,valid)=>{if(!valid())return false;posted++;return true;},cancel:async(key)=>{cancelled.push(key);}};
  const api=new ScopedNotices(port);
  const notice:NativeInboxNotice={serverId:id,profileId:profile,isCurrent:()=>current,authorizePublication:async()=>acl,
    revalidateViewOnline:async()=>acl,presentNativeInbox:()=>{opened++;}};
  return {api,notice,cancelled,open:()=>opened,posted:()=>posted,deny:()=>{acl=false;},expire:()=>{now+=600000;},lock:()=>{unlocked=false;},disable:()=>{allowed=false;},revoke:()=>{current=false;}};
}
describe('OS adapters, synthetic ports only',()=>{
  test('password bytes require independent one-shot consent and are wiped on rejection',async()=>{
    let writes=0;const a=new ScopedAssets({storePassword:async()=>{writes++;},erase:async()=>{}});const b=new Uint8Array([1,2]);
    await expect(a.remember(id,profile,b,{serverId:id,profileId:profile,isCurrent:()=>true,takeForVerifiedTlsIdentity:()=>false})).rejects.toThrow();
    expect(writes).toBe(0);expect([...b]).toEqual([0,0]);});
  test('revocation during an OS write immediately erases that scope, never another',async()=>{
    let current=true;const erased:string[]=[];const b=new Uint8Array([1,2]);const a=new ScopedAssets({storePassword:async()=>{current=false;},erase:async(s)=>{erased.push(s);}});
    await expect(a.remember(id,profile,b,{serverId:id,profileId:profile,isCurrent:()=>current,takeForVerifiedTlsIdentity:()=>true})).rejects.toThrow();
    await a.clear(other,profile);expect(erased).toEqual([partitionKey(id,profile),partitionKey(other,profile)]);expect([...b]).toEqual([0,0]);
  });
  test('no OS post with denied authorization, disabled OS, locked device or stale identity',async()=>{
    const bg=setup();expect(await bg.api.publish(0,bg.notice)).toBe(false);
    for(const kind of ['deny','lock','disable','revoke'] as const){const x=setup();x.api.setForeground(true);x[kind]();expect(await x.api.publish(0,x.notice)).toBe(false);expect(x.posted()).toBe(0);}
  });
  test('only a fresh foreground live action may open the native read-only inbox, once',async()=>{
    const x=setup();x.api.setForeground(true);expect(await x.api.publish(0,x.notice)).toBe(true);
    expect(await x.api.activate('f'.repeat(64))).toBe(false);expect(await x.api.activate(receipt)).toBe(true);
    expect(await x.api.activate(receipt)).toBe(false);expect(x.open()).toBe(1);
  });
  test('ACL recheck/expiry/clear/restart failures cannot activate a historical notice',async()=>{
    for(const choice of ['deny','expire','clear','cold']){const x=setup();x.api.setForeground(true);expect(await x.api.publish(0,x.notice)).toBe(true);
      if(choice==='deny')x.deny();if(choice==='expire')x.expire();if(choice==='clear'){await x.api.clear(id,profile);expect(x.cancelled).toEqual([partitionKey(id,profile)]);}
      const gate=choice==='cold'?setup().api:x.api;gate.setForeground(true);expect(await gate.activate(receipt)).toBe(false);expect(x.open()).toBe(0);}
  });
  test('release during awaited online check cannot race into an action',async()=>{
    const x=setup();x.api.setForeground(true);let release!:()=>void;let started!:()=>void;
    const waiting=new Promise<void>(r=>{started=r;});const pause=new Promise<void>(r=>{release=r;});
    const event={...x.notice,revalidateViewOnline:async()=>{started();await pause;return true;}};expect(await x.api.publish(0,event)).toBe(true);
    const activation=x.api.activate(receipt);await waiting;await x.api.clear(id,profile);release();expect(await activation).toBe(false);expect(x.open()).toBe(0);
  });
  test('external URL or substituted action never resolves an OS receipt',()=>{
    expect(incomingReceipt(receiptAction(receipt),receipt,'')).toBe(receipt);
    expect(incomingReceipt(receiptAction(receipt),receipt,'https://example.invalid')).toBe('');
    expect(incomingReceipt('approve',receipt,'')).toBe('');expect(()=>partitionKey('../other',profile)).toThrow();});
});
