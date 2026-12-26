import { describe, expect, test } from 'bun:test';

// Execute the real SessionHost methods with synthetic OS ports, not an ArkUI/SDK simulation claim.
async function fixture() {
  const source = await Bun.file(new URL('../entry/src/main/ets/host/SessionHost.ets',import.meta.url)).text();
  const start = source.indexOf('class SessionHost {'), end = source.indexOf('export const host:',start);
  const js = new Bun.Transpiler({loader:'ts'}).transformSync(source.slice(start,end));
  const values = new Map<string,unknown>([['nfPrivateVisible',true]]);
  const facts: any[] = [], timers = new Map<number,{fn:()=>void,ms:number}>();
  let next = 0, revoked = 0, startups = 0, startupRevoked = 0, stopped = 0, cancelled = 0;
  let unlock: () => Promise<boolean> = async () => true;
  let subscriber: ((error:unknown,data:{event:string})=>void) | null = null;
  const core = {facts:async (value:unknown) => { facts.push(value); },stop:async () => {stopped++;},cancelInteractiveAuth:async()=>{cancelled++;}};
  const factory = new Function('AppStorage','clearPendingNoticeRoute','setNotificationForeground','downloads','deviceUnlocked','connection',
    'notificationPermission','syncDeviceNotices','commonEventManager','setTimeout','clearTimeout',`${js}\nreturn new SessionHost();`);
  const model = factory({get:(key:string)=>values.get(key),setOrCreate:(key:string,value:unknown)=>values.set(key,value)},()=>{},()=>{},
    {revoke:async()=>{revoked++;}},()=>unlock(),
    {NetCap:{NET_CAPABILITY_INTERNET:1,NET_CAPABILITY_NOT_METERED:2},getDefaultNet:async()=>({netId:1}),getNetCapabilities:async()=>({networkCap:[1,2]})},
    async()=> 'enabled',async()=>{},
    {createSubscriber:async()=>({}),subscribe:(_sub:unknown,callback:typeof subscriber)=>{subscriber=callback;},unsubscribe:()=>{}},
    (fn:()=>void,ms:number)=>{ const id=++next;timers.set(id,{fn,ms});return id; },(id:number)=>timers.delete(id));
  Object.assign(model,{core,context:{},foreground:true,shield:true,listening:true,
    startup:{run:async(live:()=>boolean)=>{if(live())startups++;},revoke:()=>{startupRevoked++;}}});
  return {model,core,values,facts,timers,revoked:()=>revoked,startups:()=>startups,stopped:()=>stopped,startupRevoked:()=>startupRevoked,cancelled:()=>cancelled,
    setUnlock:(next:()=>Promise<boolean>)=>{unlock=next;},
    fire:(event:string)=>{if(!subscriber)throw Error('not subscribed');subscriber(null,{event});}};
}
function barrier<T>() {
  let resolve!:(value:T)=>void;
  const promise = new Promise<T>(done=>{resolve=done;});
  return {promise,resolve};
}

 describe('Harmony SessionHost picker and true revocation, real methods with fake Kit ports',()=>{
  test('normal foreground unlocked recheck grants private visibility and only then triggers startup',async()=>{
    const x=await fixture();x.values.set('nfPrivateVisible',false);
    await x.model.recheck();
    expect(x.values.get('nfPrivateVisible')).toBe(true);
    expect(x.startups()).toBe(1);
    expect(x.facts).toEqual([{foreground:true,locked:false,eligible:false,online:true,metered:false,notificationPermission:true,
      minuteOfDay:x.facts[0].minuteOfDay}]);
    expect(x.revoked()).toBe(0);
  });
  test('picker focus hides views but retains its lease and grants no closed lifecycle facts; return waits for actual foreground',async()=>{
    const x=await fixture();const lease=x.model.beginPicker();
    expect(lease.current()).toBe(true);expect(x.values.get('nfPrivateVisible')).toBe(false);
    x.model.setForeground(false);
    expect(lease.current()).toBe(true);expect(x.revoked()).toBe(0);expect(x.startupRevoked()).toBe(0);expect(x.facts).toHaveLength(0);
    const finishing=lease.finish();await Promise.resolve();
    expect(lease.current()).toBe(true);
    x.model.setForeground(true);await finishing;
    expect(lease.current()).toBe(false);expect(x.model.privateLive()).toBe(true);expect(x.revoked()).toBe(0);
    expect(x.facts.every(value=>value.foreground===true&&value.locked===false)).toBe(true);
  });
  test('normal picker finish keeps the lease valid throughout a delayed unlock recheck, then restores the live gate',async()=>{
    const x=await fixture(), unlocked=barrier<boolean>();x.setUnlock(()=>unlocked.promise);
    const lease=x.model.beginPicker();const pending=lease.finish();await Promise.resolve();
    expect(lease.current()).toBe(true);expect(x.revoked()).toBe(0);expect(x.values.get('nfPrivateVisible')).toBe(false);
    unlocked.resolve(true);await pending;
    expect(x.model.privateLive()).toBe(true);expect(x.revoked()).toBe(0);expect(lease.current()).toBe(false);
  });
  test('screen lock/off is never excused by a picker; late picker results cannot revive the scope',async()=>{
    for(const event of ['usual.event.SCREEN_LOCKED','usual.event.SCREEN_OFF']){
      const x=await fixture();await x.model.subscribe(0);const lease=x.model.beginPicker();
      x.model.setForeground(false);x.fire(event);await Promise.resolve();
      expect(lease.current()).toBe(false);expect(x.revoked()).toBe(1);expect(x.startupRevoked()).toBe(1);
      expect(x.facts.at(-1).locked).toBe(true);expect(x.values.get('nfPrivateVisible')).toBe(false);
      await lease.finish();expect(x.values.get('nfPrivateVisible')).toBe(false);
    }
  });
  test('a lock occurring during the final OS recheck invalidates the lease and prevents a late unlocked reply',async()=>{
    const x=await fixture();await x.model.subscribe(0);
    const unlocked=barrier<boolean>();x.setUnlock(()=>unlocked.promise);
    const lease=x.model.beginPicker(), pending=lease.finish();await Promise.resolve();x.fire('usual.event.SCREEN_LOCKED');
    unlocked.resolve(true);await pending;
    expect(lease.current()).toBe(false);expect(x.values.get('nfPrivateVisible')).toBe(false);expect(x.revoked()).toBe(1);
    expect(x.facts.filter(value=>value.locked===false)).toHaveLength(0);
  });
  test('unknown OS unlock result, privacy shield loss and expired picker all close instead of publishing',async()=>{
    const x=await fixture(),lease=x.model.beginPicker();x.setUnlock(async()=>{throw Error('IPC');});await lease.finish();
    expect(x.revoked()).toBe(1);expect(x.model.privateLive()).toBe(false);expect(lease.current()).toBe(false);
    const y=await fixture(),other=y.model.beginPicker();y.model.setShield(false);await Promise.resolve();
    expect(other.current()).toBe(false);expect(y.revoked()).toBeGreaterThan(0);
    const z=await fixture(),expired=z.model.beginPicker();
    const timer=[...z.timers.values()].find(entry=>entry.ms===120000);expect(timer).toBeDefined();timer!.fn();await Promise.resolve();
    expect(expired.current()).toBe(false);expect(z.revoked()).toBe(1);expect(z.model.privateLive()).toBe(false);
  });
  test('ordinary background and shutdown revoke startup and downloads; neither creates background eligibility',async()=>{
    const x=await fixture();x.model.setForeground(false);expect(x.cancelled()).toBe(1);await Promise.resolve();
    expect(x.revoked()).toBe(1);expect(x.startupRevoked()).toBe(1);expect(x.values.get('nfPrivateVisible')).toBe(false);
    expect(x.facts.at(-1)).toMatchObject({foreground:false,locked:true,eligible:false});
    x.model.close();await x.model.beginning;expect(x.stopped()).toBe(1);expect(x.model.core).toBeNull();expect(x.revoked()).toBe(2);
  });
 });
