import { beforeEach, expect, test } from 'bun:test';
import { dirname, resolve } from 'node:path';
import { Connector } from '../entry/src/main/ets/host/Connector';
import type { Bridge, InboxItem, NoticeRoute, Policy, Server, Setting } from '../entry/src/main/ets/host/Connector';

// These ports run in memory. They do not certify system delivery, device locking or ArkTS/HAP compilation.
const S = '1'.repeat(32), P = '2'.repeat(32), A = 'a'.repeat(32), B = 'b'.repeat(32), C = 'c'.repeat(32);
const owner: Server = { id:S, profile:P, selected:true, cleanup:null, authEpoch:2, userId:'local-subject', name:'Local server', url:'https://example.invalid/',
  loginMode:'native',loginState:'verified',verifiedAt:1730000000000 };
const setting=(value:boolean,scope='both'):Setting=>({value,override:value,source:'global',type:'boolean',scope});
const switches=(id=''):Policy=>({scope:id?'server':'global',serverId:id||null,revision:1,blockedReasons:[],settings:{
  ...(id?{}:{systemNotifications:setting(true,'globalOnly')}),notifyServer:setting(true),notifyOutline:setting(true),notifyPlan:setting(true),
  notifyWaiting:setting(true),notifyChat:setting(true),sound:setting(true)}});
const ctx = { abilityInfo:{ bundleName:'org.narrafork.connector' } };
type Want = { bundleName:string; moduleName:string; abilityName:string; action:string; parameters:Record<string,string>; uri?: string };
type Agent = { wants:Want[]; requestCode:number; actionFlags:number[] };
type Post = { id:number; label:string; wantAgent:Agent; isDistributed:boolean; content:{normal:{title:string;text:string}} };
function gate() {
  let hit!: () => void, pass!: () => void;
  const entered = new Promise<void>(yes => { hit = yes; }), stalled = new Promise<void>(yes => { pass = yes; });
  return { entered, pass, wait:async () => { hit(); await stalled; } };
}

class Feed implements Bridge {
  rows:Server[] = [owner];
  events: { op:string; serverId?:string; actionId?:string }[] = [];
  batches = new Map<string,{actionIds:string[]; withdrawnActionIds:string[]; notifications?:{actionId:string;kind:string;detail?:string;quick?:unknown}[]}>();
  policies = new Map<string,Policy>([['',switches()], [S,switches(S)]]);
  extraTarget:Record<string,unknown> = {};
  items: InboxItem[] = [A,B,C].map(actionId => ({ actionId, kind:'waiting', read:false, resolved:false }));
  blockedInbox?: () => Promise<void>;
  blockedClick?: () => Promise<void>;
  refuseActions = false;
  target = 'reader_11';
  kind = 'narrator';
  async open() { return 'fixture'; }
  async close() {}
  async call(_h:string, text:string) {
    const q = JSON.parse(text); this.events.push(q);
    let data;
    if (q.op === 'list') data = this.rows;
    else if (q.op === 'policy.get') data = this.policies.get(q.serverId||'') ?? switches(q.serverId||'');
    else if (q.op === 'inbox.list') { await this.blockedInbox?.(); data = { locked:false, items:this.items }; }
    else if (q.op === 'inbox.view') data = { status:'revalidate', serverId:S, actionId:q.actionId, authEpoch:owner.authEpoch };
    else throw Error('Unexpected UI operation');
    return JSON.stringify({ok:true, data});
  }
  async callNative(_h:string, text:string) {
    const q = JSON.parse(text); this.events.push(q);
    let data;
    if (q.op === 'service.actions') {
      if (this.refuseActions) return JSON.stringify({ok:false,error:'notVerified'});
      data = this.batches.get(q.serverId) ?? {actionIds:[],withdrawnActionIds:[]}; this.batches.delete(q.serverId);
    } else if (q.op === 'service.notice') {
      await this.blockedClick?.(); data = {status:'open',targetKind:this.kind,targetId:this.target,...this.extraTarget};
    } else throw Error('Unexpected native operation');
    return JSON.stringify({ok:true, data});
  }
  emit(ids:string[], withdrawn:string[] = [], detail='permission') {
    this.batches.set(S,{actionIds:ids,withdrawnActionIds:withdrawn,notifications:ids.map(actionId=>({actionId,kind:'waiting',detail}))});
  }
  setSwitch(id:string,key:string,value:boolean) {
    const policy=this.policies.get(id)??switches(id);
    const next={...policy,revision:policy.revision+1,settings:{...policy.settings,[key]:setting(value,key==='systemNotifications'?'globalOnly':'both')}};
    this.policies.set(id,next); return next;
  }
  called(op:string) { return this.events.filter(e => e.op === op); }
}

const values = new Map<string,number|boolean>();
let posts:Post[] = [], cancelled:string[] = [], serial = 0, allowed = true, unlocked = true;
let onTick:(() => void) | undefined;
let beforeIssue:(() => Promise<void>) | undefined;
let fixedRandom:number | undefined;
let permissionRequests=0;
let permissionRequest:() => Promise<void> = async()=>{};
const storage = { get:(key:string) => values.get(key), setOrCreate:(key:string, value:number|boolean) => { values.set(key,value); if (key === 'nfNoticeTick') onTick?.(); } };
const host = { core:null as Connector|null, open: async () => host.core, recheck: async () => {}, setShield: (_value:boolean) => {}, setForeground: (_value:boolean) => {}, close: () => {} };
const kits = {
  UIAbility:class { context = ctx; },
  wantAgent:{ OperationType:{ START_ABILITY:2 }, WantAgentFlags:{ CONSTANT_FLAG:1 }, getWantAgent:async (a:Agent) => { await beforeIssue?.(); return a; }, cancel:async () => {} },
  util:{ TextEncoder:class { encodeInto(text:string) { return new TextEncoder().encode(text); } } },
  asset:{}, screenLock:{ isScreenLocked:async () => !unlocked },
  cryptoFramework:{ createRandom:() => ({generateRandom:async (size:number) => ({data:new Uint8Array(size).fill(fixedRandom ?? ++serial)})}),
    createMd:() => { const hash = new Bun.CryptoHasher('sha256'); return {update:async (d:{data:Uint8Array}) => {hash.update(d.data);}, digest:async () => ({data:hash.digest()})}; } },
  notificationManager:{ isNotificationEnabled:async () => allowed, requestEnableNotification:async () => {permissionRequests++;await permissionRequest();},
    NotificationFlagStatus:{TYPE_CLOSE:0}, SlotType:{OTHER_TYPES:0},
    ContentType:{NOTIFICATION_CONTENT_BASIC_TEXT:0}, publish:async (p:Post) => {posts.push(p);}, cancel:async (_id:number,label:string) => {cancelled.push(label);} },
  i18n:{ System:{ getSystemLanguage:() => 'en' } }
};
Object.assign(globalThis,{__nfNoticeFixture:{kits,host,storage}});

// Scope the .ets loader and kit doubles to this in-memory bundle; other tests keep their own modules.
const root = resolve(import.meta.dir,'../entry/src/main/ets');
const result = await Bun.build({ entrypoints:[resolve(root,'entryability/EntryAbility.ets')], target:'bun',
  define:{ AppStorage:'globalThis.__nfNoticeFixture.storage' }, plugins:[{name:'notice-fixture',setup(build) {
    build.onResolve({filter:/^@kit\./}, args => ({path:args.path,namespace:'notice-kit'}));
    build.onLoad({filter:/.*/,namespace:'notice-kit'}, () => ({loader:'js',contents:
      Object.keys(kits).map(k => `export const ${k} = globalThis.__nfNoticeFixture.kits.${k};`).join('\n')}));
    build.onResolve({filter:/\/SessionHost$/}, () => ({path:'host',namespace:'notice-host'}));
    build.onLoad({filter:/.*/,namespace:'notice-host'}, () => ({loader:'js',contents:'export const host = globalThis.__nfNoticeFixture.host;'}));
    build.onResolve({filter:/\/(NativePlatform|NoticeDelivery|UnlockGate)$/}, args => ({path:resolve(dirname(args.importer),args.path + '.ets')}));
    build.onLoad({filter:/\.ets$/}, async args => ({loader:'ts',contents:(await Bun.file(args.path).text()) + (args.path.endsWith('EntryAbility.ets') ?
      "\nexport * from '../host/NoticeDelivery'; export * from '../platform/NativePlatform'; export * from '../platform/UnlockGate';" : '')}));
  }}] });
if (!result.success) throw Error(result.logs.join('\n'));
const api = await import('data:text/javascript;base64,' + Buffer.from(await result.outputs[0].text()).toString('base64'));

test('missing public lock API requires exact passcode-protected unlocked-only asset, checked on every read',async()=>{
  const original=kits.screenLock.isScreenLocked;
  const tags={ALIAS:1,SECRET:2,ACCESSIBILITY:3,REQUIRE_PASSWORD_SET:4,SYNC_TYPE:5,CONFLICT_RESOLUTION:6,RETURN_TYPE:7};
  let row=new Map<number,unknown>(), reads=0, open=true;
  Object.assign(kits.asset,{Tag:tags,Accessibility:{DEVICE_UNLOCKED:2},SyncType:{NEVER:0},ConflictResolution:{THROW_ERROR:1},ReturnType:{ALL:0},
    add:async(a:Map<number,unknown>)=>{row=new Map(a);},query:async(q:Map<number,unknown>)=>{reads++;expect([...q.keys()]).toEqual([tags.ALIAS,tags.RETURN_TYPE]);
      expect(new TextDecoder().decode(q.get(tags.ALIAS) as Uint8Array)).toBe('nf:screen-lock:marker:v1');if(!open)throw Error('locked');return [row];}});
  try {
    kits.screenLock.isScreenLocked=async()=>{throw Error('unavailable');};
    expect(await api.deviceUnlocked()).toBe(true);open=false;expect(await api.deviceUnlocked()).toBe(false);
    open=true;row.set(tags.REQUIRE_PASSWORD_SET,false);expect(await api.deviceUnlocked()).toBe(false);
    row.set(tags.REQUIRE_PASSWORD_SET,true);row.set(tags.SECRET,new Uint8Array([88]));expect(await api.deviceUnlocked()).toBe(false);
    const previous=reads;kits.screenLock.isScreenLocked=async()=>true;expect(await api.deviceUnlocked()).toBe(false);expect(reads).toBe(previous);
  } finally {kits.screenLock.isScreenLocked=original;}
});

let feed:Feed, core:Connector;
const live = () => true;
const sync = () => api.syncDeviceNotices(ctx,core,live) as Promise<void>;
const lastWant = ():Want => posts[posts.length-1].wantAgent.wants[0];
beforeEach(async () => {
  feed = new Feed(); core = new Connector(feed,{ canOpen:() => false, clear:async () => false, noteNew:async () => {},
    neverMounted:async () => false, forgetProof:async () => {}, clearSecrets:async () => {}, clearAlerts:async () => {} });
  await core.start('memory-only'); host.core = core;
  api.setNotificationForeground(false); await api.reconcileNotificationScopes(()=>false); await api.clearServerNotifications(S,P);
  posts = []; cancelled = []; allowed = true; unlocked = true; onTick = undefined; beforeIssue = undefined; fixedRandom = undefined;
  permissionRequests=0; permissionRequest=async()=>{};
  values.clear(); values.set('nfPrivateVisible',true); api.setNotificationForeground(true);
});

test('only a native claim publishes a generic partition summary; only the tap revalidates a target',async () => {
  await sync(); expect(posts).toHaveLength(0);
  feed.emit([A,B,C],[C]); await sync(); expect(posts).toHaveLength(1);
  const post = posts[0], want = lastWant(), receipt = api.notificationReceipt(want);
  expect(receipt).toMatch(/^[a-f0-9]{64}$/); expect(want.parameters).toEqual({nfReceipt:receipt});
  expect(post.isDistributed).toBe(false); expect(post.content.normal).toEqual({title:'NarraFork',text:'View inbox'});
  for (const secret of [S,P,A,B,C,owner.url,owner.userId!,feed.target]) expect(JSON.stringify(post)).not.toContain(secret);
  expect(feed.called('inbox.view')).toHaveLength(0); expect(feed.called('service.notice')).toHaveLength(0);
  expect(await api.activateNotification(receipt,live)).toBe(true);
  expect(feed.called('service.notice').map(c => c.actionId)).toEqual([B]);
  const route = api.takeNoticeRoute(); expect(route).toEqual({serverId:S,profile:P,authEpoch:2,narratorId:'reader_11'});
  expect(api.takeNoticeRoute()).toBeNull(); expect(api.noticeRouteCurrent(route)).toBe(true);
  expect(await api.activateNotification(receipt,live)).toBe(false);
  feed.emit([],[B]); await sync(); expect(api.noticeRouteCurrent(route)).toBe(false);
});

test('collection stays local, bounded and fair; locked, unselected or unbound records provide no claims',async () => {
  const rows = Array.from({length:12},(_,i) => ({...owner,id:(i+100).toString(16).padStart(32,'0')}));
  feed.rows = [...rows,{...owner,selected:false},{...owner,id:A,userId:null},{...owner,id:B,cleanup:'logout'}];
  values.set('nfPrivateVisible',false); await sync(); expect(feed.called('service.actions')).toHaveLength(0);
  values.set('nfPrivateVisible',true); await api.syncDeviceNotices(ctx,core,() => false); expect(feed.called('service.actions')).toHaveLength(0);
  await sync(); expect(feed.called('service.actions')).toHaveLength(8);
  await sync(); const ids = feed.called('service.actions').map(q => q.serverId);
  expect(new Set(ids)).toEqual(new Set(rows.map(r => r.id))); expect(ids).toHaveLength(16);
  expect(feed.events.every(q => q.op === 'list' || q.op === 'policy.get' || q.op === 'service.actions')).toBe(true); expect(posts).toHaveLength(0);
});

test('a withdrawal scan invalidates an in-flight publication without waiting for its local proof',async () => {
  const block = gate(); feed.blockedInbox = block.wait; feed.emit([A]);
  const first = sync(); await block.entered;
  feed.emit([],[A]); await sync(); block.pass(); await first;
  expect(posts).toHaveLength(0); expect(cancelled).toHaveLength(1); expect(feed.called('service.notice')).toHaveLength(0);
});

test('a feed withdrawal or identity rotation during click verification cannot deliver a private route',async () => {
  for (const cause of ['withdraw','rotate']) {
    feed.emit([A]); await sync(); const block = gate(); feed.blockedClick = block.wait;
    const pending = api.activateNotification(api.notificationReceipt(lastWant()),live); await block.entered;
    if (cause === 'withdraw') { feed.emit([],[A]); await sync(); }
    else feed.rows = [{...owner,authEpoch:3,userId:'other-subject'}];
    block.pass(); expect(await pending).toBe(false); expect(api.takeNoticeRoute()).toBeNull();
  }
});

test('a cold Want with no in-process receipt opens only the local picker, and malformed Wants remain inert',async () => {
  const receipt = 'f'.repeat(64), ability = new api.default();
  const want:Want = {bundleName:'org.narrafork.connector',moduleName:'entry',abilityName:'EntryAbility',
    action:'org.narrafork.connector.inbox.' + receipt,parameters:{nfReceipt:receipt}};
  const tapped = new Promise<void>(resolve => {onTick = resolve;});
  ability.onCreate(want,{}); ability.onWindowStageCreate({getMainWindow:async () => ({setWindowPrivacyMode:async () => {}}),loadContent:async () => {}});
  ability.onForeground(); await tapped;
  const local:NoticeRoute = api.takeNoticeRoute(); expect(local).toEqual({serverId:'',profile:'',authEpoch:0,narratorId:''});
  for (const bad of [ {...want,uri:'fixture://elsewhere'}, {...want,parameters:{...want.parameters,target:'reader_11'}},
    {...want,action:'inbox'}, {...want,abilityName:'Other'}, {...want,deviceId:'remote'}, {...want,parameters:{nfReceipt:receipt+'0'}} ]) {
    expect(api.notificationReceipt(bad)).toBe(''); ability.onNewWant(bad,{});
  }
  expect(api.takeNoticeRoute()).toBeNull(); expect(values.get('nfNoticeTick')).toBe(1);
  expect(feed.called('inbox.view')).toHaveLength(0); expect(feed.called('service.notice')).toHaveLength(0);
  ability.onDestroy();
});

test('local withdrawal while the OS creates a WantAgent suppresses publication without a target probe',async () => {
  const issuance = gate(); beforeIssue = issuance.wait; feed.emit([A]);
  const pending = sync(); await issuance.entered; feed.items = []; issuance.pass(); await pending;
  expect(posts).toHaveLength(0); expect(cancelled).toHaveLength(1); expect(feed.called('service.notice')).toHaveLength(0);
});

test('a verified room stays in its server inbox; it never supplies a narrator, site or command',async () => {
  feed.kind = 'room'; feed.emit([A]); await sync();
  expect(await api.activateNotification(api.notificationReceipt(lastWant()),live)).toBe(true);
  expect(api.takeNoticeRoute()).toEqual({serverId:S,profile:P,authEpoch:2,narratorId:''});
});

test('a repeated random receipt cannot cross partitions or rearm a consumed notification',async () => {
  const other = {...owner,id:'3'.repeat(32),profile:'4'.repeat(32)};
  feed.rows = [owner,other]; fixedRandom = 199; feed.emit([A]); feed.batches.set(other.id,{actionIds:[B],withdrawnActionIds:[]});
  await sync(); expect(posts).toHaveLength(1);
  const receipt = api.notificationReceipt(lastWant()); await api.activateNotification(receipt,live);
  feed.emit([C]); await sync(); expect(posts).toHaveLength(1); expect(await api.activateNotification(receipt,live)).toBe(false);
});

test('native verification loss revokes an existing receipt even if the registry still lists the same subject',async () => {
  feed.emit([A]); await sync(); const receipt = api.notificationReceipt(lastWant());
  feed.refuseActions = true; await sync();
  expect(cancelled).toHaveLength(1); expect(await api.activateNotification(receipt,live)).toBe(false);
  expect(feed.called('service.notice')).toHaveLength(0); expect(api.takeNoticeRoute()).toBeNull();
});

test('the actual default-off device switch stops claims without requesting OS permission or clearing the inbox',async()=>{
  feed.setSwitch('','systemNotifications',false); feed.emit([A]);
  await sync();
  expect(posts).toHaveLength(0); expect(feed.called('service.actions')).toHaveLength(0); expect(permissionRequests).toBe(0);
  expect((await core.inbox(S)).items).toEqual(feed.items);
  expect(cancelled.length).toBeGreaterThan(0); // Includes a previous process's card with no receipt map.
});

test('turning off the device master withdraws the posted card and invalidates its receipt, not the pending request',async()=>{
  feed.emit([A]); await sync(); const receipt=api.notificationReceipt(lastWant()), claims=feed.called('service.actions').length;
  const policy=feed.setSwitch('','systemNotifications',false);
  await api.reconcileDeviceNoticeSettings(core,policy);
  expect(cancelled).toContain(posts[0].label); expect(await api.activateNotification(receipt,live)).toBe(false);
  feed.emit([B]); await sync();
  expect(posts).toHaveLength(1); expect(feed.called('service.actions')).toHaveLength(claims);
  expect(feed.called('service.notice')).toHaveLength(0); expect((await core.inbox(S)).items.every(i=>!i.read&&!i.resolved)).toBe(true);
});

test('server-off withdraws only that server, and never changes another partition or global preference',async()=>{
  const other={...owner,id:'3'.repeat(32),profile:'4'.repeat(32)};
  feed.rows=[owner,other];feed.emit([A]);feed.batches.set(other.id,{actionIds:[B],withdrawnActionIds:[]});
  await sync(); expect(posts).toHaveLength(2);
  const ownLabel=new Bun.CryptoHasher('sha256').update('notices.v1:nf.v1.'+S+'.'+P).digest('hex');
  const otherPost=posts.find(p=>p.label!==ownLabel)!;
  await api.reconcileDeviceNoticeSettings(core,feed.setSwitch(S,'notifyServer',false));
  expect(cancelled).toContain(ownLabel);expect(cancelled).not.toContain(otherPost.label);
  expect(feed.policies.get('')!.settings.systemNotifications.value).toBe(true);
  expect(feed.policies.get(other.id)).toBeUndefined();expect(feed.called('service.notice')).toHaveLength(0);
});

test('outline-off preserves a live plan receipt while filtering outline candidates, with both local choices independent',async()=>{
  feed.emit([A],[],'plan'); await sync(); const receipt=api.notificationReceipt(lastWant());
  await api.reconcileDeviceNoticeSettings(core,feed.setSwitch(S,'notifyOutline',false));
  expect(cancelled).toHaveLength(0);expect(await api.activateNotification(receipt,live)).toBe(true);api.takeNoticeRoute();
  feed.emit([B],[],'outline');await sync();expect(posts).toHaveLength(1);
  expect((await core.inbox(S)).items.every(i=>!i.read&&!i.resolved)).toBe(true);
  await api.reconcileDeviceNoticeSettings(core,feed.setSwitch(S,'notifyPlan',false));
  expect(cancelled).toContain(posts[0].label);expect(permissionRequests).toBe(0);
});

test('chat and other pending controls are separate, and the device ceiling wins over every enabled category',async()=>{
  feed.setSwitch(S,'notifyWaiting',false);
  feed.batches.set(S,{actionIds:[A,B],withdrawnActionIds:[],notifications:[{actionId:A,kind:'waiting',detail:'permission'},{actionId:B,kind:'chat',detail:'room'}]});
  await sync();expect(posts).toHaveLength(1);
  await api.reconcileDeviceNoticeSettings(core,feed.setSwitch(S,'notifyChat',false));expect(cancelled).toContain(posts[0].label);
  feed.setSwitch(S,'notifyOutline',true);feed.setSwitch(S,'notifyPlan',true);feed.setSwitch('','systemNotifications',false);
  feed.emit([C],[],'outline');await sync();expect(posts).toHaveLength(1);
});

test('commercial outline targets and quick metadata remain view-only inbox summaries, with no private OS data or action buttons',async()=>{
  const privateText='PRIVATE_OUTLINE_TEXT_NEVER_IN_OS';
  feed.kind='outline';feed.target='block_42';feed.extraTarget={spaceId:'team_space',pendingId:'pending_42'};
  feed.batches.set(S,{actionIds:[A],withdrawnActionIds:[],notifications:[{actionId:A,kind:'waiting',detail:'outline',quick:{handle:'private_handle',title:privateText,seenSeq:7}}]});
  await sync();expect(posts).toHaveLength(1);
  const serialized=JSON.stringify(posts[0]);
  for(const secret of [privateText,'private_handle','team_space','pending_42','block_42',S,P,A,owner.userId!])expect(serialized).not.toContain(secret);
  expect(serialized).not.toContain('actionButtons');expect(serialized).not.toContain('approve');
  expect(await api.activateNotification(api.notificationReceipt(lastWant()),live)).toBe(true);
  expect(api.takeNoticeRoute()).toEqual({serverId:S,profile:P,authEpoch:2,narratorId:''});
  expect(feed.events.some(q=>['reader.open','inbox.action','service.quick'].includes(q.op))).toBe(false);
});

test('a retained user binding with an unverified, offline, MFA, expired or web-unknown snapshot supplies no notification claims',async()=>{
  for(const loginState of ['unverified','offline','mfa','expired','mismatch','unavailable','checking','locked','webUnknown'] as const){
    feed.rows=[{...owner,loginState}];feed.emit([A]);await sync();
  }
  const legacy={...owner};delete legacy.loginMode;delete legacy.loginState;delete legacy.verifiedAt;
  feed.rows=[legacy];await sync();
  expect(posts).toHaveLength(0);expect(feed.called('service.actions')).toHaveLength(0);expect(permissionRequests).toBe(0);
});

test('missing, malformed or incorrectly scoped master-switch metadata never becomes a grant',async()=>{
  for(const metadata of [undefined,{...setting(true,'globalOnly'),value:'true'},setting(true,'both'),{...setting(true,'globalOnly'),type:'futureBoolean'}]){
    const policy=switches();if(metadata===undefined)delete policy.settings.systemNotifications;else policy.settings.systemNotifications=metadata as Setting;
    feed.policies.set('',policy);feed.emit([A]);await sync();
  }
  expect(posts).toHaveLength(0);expect(feed.called('service.actions')).toHaveLength(0);expect(permissionRequests).toBe(0);
});

test('revoked actual OS permission withdraws and invalidates an existing card without consuming new service claims',async()=>{
  feed.emit([A]);await sync();const receipt=api.notificationReceipt(lastWant()),claims=feed.called('service.actions').length;
  allowed=false;feed.emit([B]);await sync();
  expect(posts).toHaveLength(1);expect(cancelled).toContain(posts[0].label);expect(permissionRequests).toBe(0);
  expect(feed.called('service.actions')).toHaveLength(claims);expect(await api.activateNotification(receipt,live)).toBe(false);
});

test('permission requests always reread the OS, regardless of request success or failure',async()=>{
  allowed=false;expect(await api.requestNotificationPermission(ctx)).toBe('disabled');
  permissionRequest=async()=>{allowed=true;throw Error('callback failed after grant');};
  expect(await api.requestNotificationPermission(ctx)).toBe('enabled');
  const query=kits.notificationManager.isNotificationEnabled;
  try {
    kits.notificationManager.isNotificationEnabled=async()=>{throw Error('query unavailable');};
    expect(await api.requestNotificationPermission(ctx)).toBe('unavailable');
  } finally {kits.notificationManager.isNotificationEnabled=query;}
  expect(permissionRequests).toBe(3);
});

test('a switch-off while WantAgent creation is pending invalidates publication before waiting for OS cancellation',async()=>{
  const issuance=gate();beforeIssue=issuance.wait;feed.emit([A]);const pending=sync();await issuance.entered;
  const revoked=api.reconcileDeviceNoticeSettings(core,feed.setSwitch('','systemNotifications',false));
  issuance.pass();await Promise.all([pending,revoked]);
  expect(posts).toHaveLength(0);expect(cancelled.length).toBeGreaterThan(0);expect(feed.called('service.notice')).toHaveLength(0);
});

test('a category-off immediately revokes an already handed-off route, while delayed old policy replies cannot rearm it',async()=>{
  feed.emit([A],[],'outline');await sync();await api.activateNotification(api.notificationReceipt(lastWant()),live);
  const route=api.takeNoticeRoute();expect(api.noticeRouteCurrent(route)).toBe(true);
  const old=feed.policies.get(S)!,current=feed.setSwitch(S,'notifyOutline',false);
  await api.reconcileDeviceNoticeSettings(core,current);expect(api.noticeRouteCurrent(route)).toBe(false);
  await api.reconcileDeviceNoticeSettings(core,old);expect(api.noticeRouteCurrent(route)).toBe(false);
  expect(core.acceptNotificationPolicy(old)).toBe(false);
});

test('an OS cancellation error is reported as unconfirmed withdrawal, but still invalidates the old local receipt',async()=>{
  feed.emit([A]);await sync();const receipt=api.notificationReceipt(lastWant()),cancel=kits.notificationManager.cancel;
  try {
    kits.notificationManager.cancel=async()=>{throw {code:1600009};};
    await expect(api.reconcileDeviceNoticeSettings(core,feed.setSwitch('','systemNotifications',false))).rejects.toThrow('NOTIFICATION_ERASE_PENDING');
    expect(await api.activateNotification(receipt,live)).toBe(false);expect(feed.called('service.notice')).toHaveLength(0);
  } finally {kits.notificationManager.cancel=cancel;}
});

test('failure of the scope read after a confirmed switch-off cannot undo the synchronous receipt revocation',async()=>{
  feed.emit([A]);await sync();const receipt=api.notificationReceipt(lastWant());
  const policy=feed.setSwitch('','systemNotifications',false),rows=feed.rows;
  feed.rows=[{...owner,profile:'invalid'}];
  try {
    await expect(api.reconcileDeviceNoticeSettings(core,policy)).rejects.toThrow('BAD_SERVER_RECORD');
    expect(await api.activateNotification(receipt,live)).toBe(false);expect(feed.called('service.notice')).toHaveLength(0);
  } finally {feed.rows=rows;}
});

test('an allowed pending plan replacement cannot keep a disabled posted outline summary alive',async()=>{
  feed.emit([A],[],'outline');await sync();const receipt=api.notificationReceipt(lastWant());
  const proof=gate();feed.blockedInbox=proof.wait;feed.emit([B],[],'plan');const replacement=sync();await proof.entered;
  const revoked=api.reconcileDeviceNoticeSettings(core,feed.setSwitch(S,'notifyOutline',false));
  proof.pass();await Promise.all([replacement,revoked]);
  expect(posts).toHaveLength(1);expect(cancelled).toContain(posts[0].label);
  expect(await api.activateNotification(receipt,live)).toBe(false);expect(feed.called('service.notice')).toHaveLength(0);
  expect(feed.items.every(item=>!item.read&&!item.resolved)).toBe(true);
});
