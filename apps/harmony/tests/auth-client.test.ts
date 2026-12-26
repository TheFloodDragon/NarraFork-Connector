import { expect, test } from 'bun:test';
import { Connector } from '../entry/src/main/ets/host/Connector';
import type { Bridge, SecretBridge, Server } from '../entry/src/main/ets/host/Connector';

const binding:Server={id:'a'.repeat(32),profile:'b'.repeat(32),authEpoch:3,userId:'bound',selected:true,cleanup:null,name:'test',url:'https://local.invalid/n/'};
const yes=()=>true;
async function setup(){
  let row={...binding}; const ops:string[]=[], tokens:Uint8Array[]=[], handles:string[]=[], revocations:{id:string,epoch:number}[]=[]; let notify!:()=>void, finish!:()=>void;
  const invoked=new Promise<void>(r=>{notify=r;}), hold=new Promise<void>(r=>{finish=r;});
  const bridge:Bridge={open:async()=> 'host-a', close:async()=>{}, call:async(_,json)=>{
    const q=JSON.parse(json); ops.push(q.op); expect(Object.keys(q)).toEqual(q.op==='list'?['op']:['op','serverId']);
    return JSON.stringify({ok:true,data:q.op==='list'?[row]:{verified:true,authEpoch:row.authEpoch}});
  },callNative:async()=>{throw Error('no JSON privileged auth');}};
  const secret:SecretBridge={auth:async(h,id,ep,u,p,ok)=>{handles.push(h);expect([id,ep,ok]).toEqual([row.id,row.authEpoch,true]);
    expect([u[0],p[0]]).toEqual([17,23]);notify();await hold;return 1;}, mfa:async(h,_id,_ep,m,k,ok)=>{handles.push(h);expect([m,k[0],ok]).toEqual([2,31,true]);return 0;},
    restore:async(h,_id,_ep,buf)=>{handles.push(h);expect(buf[0]).toBe(42);return 0;},cacheKey:async(h,_id,_ep,k)=>{handles.push(h);expect(k.length).toBe(32);return 0;},
    session:async(h)=>{handles.push(h);const b=new Uint8Array([77,2]);tokens.push(b);return b;},
    cancelAuth:async(h,id,epoch)=>{expect(h).toBe('host-a');revocations.push({id,epoch});return 0;}};
  const c=new Connector(bridge,{canOpen:()=>false,clear:async()=>false,clearAlerts:async()=>{},clearSecrets:async()=>{},noteNew:async()=>{},neverMounted:async()=>false,forgetProof:async()=>{}},secret);
  await c.start('local-private');return {c,invoked,finish,handles,tokens,ops,revocations,change:()=>{row={...row,authEpoch:4};}};
}
test('sign-in passes binary data to the same handle and wipes caller buffers before asynchronous return',async()=>{
  const {c,invoked,finish,handles,ops}=await setup();const user=new Uint8Array([17]),password=new Uint8Array([23]);const pending=c.signIn(binding,user,password,yes);
  await invoked;expect([user[0],password[0]]).toEqual([0,0]);finish();expect(await pending).toBe(1);expect(handles).toEqual(['host-a']);expect(ops.every(op=>op==='list')).toBe(true);
});
test('MFA, restore and cache only touch the typed worker, with returned session still caller-owned',async()=>{
  const {c,handles}=await setup();const otp=new Uint8Array([31]),token=new Uint8Array([42]),key=new Uint8Array(32).fill(9);
  expect(await c.challenge(binding,2,otp,yes)).toBe(0);expect(await c.resumeSession(binding,token,yes)).toBe(0);expect(await c.mountKey(binding,key,yes)).toBe(0);
  const saved=await c.copyVerifiedSession(binding,yes);expect([...saved]).toEqual([77,2]);saved.fill(0);expect([otp[0],token[0],key[0]]).toEqual([0,0,0]);expect(handles).toEqual(Array(4).fill('host-a'));
});
test('auth change or loss of visibility refuses binary dispatch and scrubs outstanding inputs',async()=>{
  const {c,handles,change}=await setup();const t=new Uint8Array([42]);expect(await c.resumeSession(binding,t,()=>false)).toBe(-2);expect(t[0]).toBe(0);
  change();const u=new Uint8Array([17]),p=new Uint8Array([23]);expect(await c.signIn(binding,u,p,yes)).toBe(-2);expect([u[0],p[0]]).toEqual([0,0]);expect(handles).toEqual([]);
});

test('lifecycle cancellation reaches the typed revocation lane while auth is still waiting, and ignores late MFA',async()=>{
  const {c,invoked,finish,revocations}=await setup();
  const pending=c.signIn(binding,new Uint8Array([17]),new Uint8Array([23]),yes);await invoked;
  await c.cancelInteractiveAuth();expect(revocations).toEqual([{id:binding.id,epoch:binding.authEpoch}]);
  finish();expect(await pending).toBe(-2);await c.cancelInteractiveAuth();expect(revocations).toHaveLength(1);
});
test('an MFA response remains registered for immediate lifecycle cancellation without a mounted auth panel',async()=>{
  const {c,invoked,finish,revocations}=await setup();
  const pending=c.signIn(binding,new Uint8Array([17]),new Uint8Array([23]),yes);await invoked;finish();expect(await pending).toBe(1);
  await c.cancelInteractiveAuth();expect(revocations).toEqual([{id:binding.id,epoch:binding.authEpoch}]);
});
