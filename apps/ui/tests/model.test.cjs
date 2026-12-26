'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const m = require('../model.js');
const A='1'.repeat(32), B='2'.repeat(32), X='3'.repeat(32), Y='4'.repeat(32), Z='5'.repeat(32);
const server=(id=A)=>({id,name:'Example',url:'https://fixture.invalid/'+(id===A?'a':'b')+'/',profile:'6'.repeat(32),userId:'fixture-user',authEpoch:2,cleanup:null,selected:true,loginMode:'native',loginState:'verified',verifiedAt:1700000000000});
const pane=(id=X, sid=A, slot='left', detached=false)=>({paneId:id,serverId:sid,authEpoch:2,slot,ready:true,detached});
function host(href,top=true){const w={location:{href},__TAURI__:{core:{invoke(){return this;}}}};w.self=w;w.top=top?w:{};return w;}

test('only the exact bundled top-level document may acquire the native client',()=>{
  for(const suffix of ['/','/index.html']) {const w=host('https://tauri.localhost'+suffix);assert.equal(m.trustedInvoke(w)(),w.__TAURI__.core);}
  for(const url of ['http://tauri.localhost/','https://tauri.localhost/app','https://tauri.localhost/?ticket','https://tauri.localhost/#state','file:///index.html','https://nf.invalid/index.html','https://tauri.localhost:81/'])assert.equal(m.trustedInvoke(host(url)),null);
  assert.equal(m.trustedInvoke(host('https://tauri.localhost/',false)),null);
});
test('mobile edition capabilities, home routing and native navigation stay explicit and scoped',async()=>{
  const requests=[],client=m.client(async(_,args)=>{requests.push(args.request);return {ok:true,data:args.request.op==='edition'?{standalone:false,mobile:{platform:'android',web:true,tabs:true,downloads:true,nativeNavigation:true}}:null};});
  assert.deepEqual(await client('edition'),{standalone:false,mobile:{platform:'android',web:true,tabs:true,downloads:true,nativeNavigation:true}});
  await client('mobile.navigate',{page:'home'});await client('mobile.navigate',{page:'settings'});await client('mobile.navigate',{page:'auth',serverId:A});
  assert.deepEqual(requests.slice(1),[{op:'mobile.navigate',page:'home'},{op:'mobile.navigate',page:'settings'},{op:'mobile.navigate',page:'auth',serverId:A}]);
  for(const args of [{},{page:7},{page:'reader'},{page:'home',serverId:A},{page:'settings',serverId:'bad'},{page:'management',serverId:A,hostPath:'/tmp'}])
    await assert.rejects(client('mobile.navigate',args));
  await assert.rejects(client('mobile.navigate',{page:'other'}),{code:'operationNotAllowed'});
  assert.deepEqual(m.edition({standalone:false,mobile:{platform:'harmony',web:false,tabs:false,downloads:false,nativeNavigation:true}}),
    {standalone:false,mobile:{platform:'harmony',web:false,tabs:false,downloads:false,nativeNavigation:true}});
  assert.throws(()=>m.edition({standalone:false,mobile:{platform:'android',web:true,tabs:false,downloads:false,nativeNavigation:'true'}}),{code:'invalidCoreReply'});
});
test('native DTO stays nested, no arbitrary bridge, secrets or native lifecycle/cleanup',async()=>{
  const calls=[];const f=m.client(async(cmd,args)=>{calls.push({cmd,args});return {ok:true,data:[]};});
  assert.deepEqual(await f('panes'),[]);assert.deepEqual(calls,[{cmd:'connector',args:{request:{op:'panes'}}}]);
  for(const [op,args] of [['cleaned',{serverId:A}],['assets.rebuild',{serverId:A}],['device.scope',{serverId:A}],['open',{serverId:A,profile:X}],['open',{serverId:A,url:'https://else.invalid/'}],['nativeLogin',{serverId:A,password:'fixture'}],['policy.set',{scope:'global',op:'remove'}],['toString',{}],['back',{paneId:'wrong'}],['movePane',{paneId:X,slot:'other'}],['tile',{ratio:99}],['restoreLayout',{revision:-1}]])await assert.rejects(f(op,args));
  assert.equal(calls.length,1);await assert.rejects(m.client(null)('list'),{code:'preview'});
});
test('standalone commands project service facts only and never pass a profile path to or from the Manager',async()=>{
  const calls=[],status={phase:'missing',host:'127.0.0.1',port:7778,source:'github',installed:false,prerelease:false,
    received:0,total:null,pid:null,url:null,version:null,error:null,lanUrls:[],logs:[]};
  const client=m.client(async(cmd,{request})=>{calls.push([cmd,request]);return {ok:true,data:{...(request.op==='edition'?{standalone:true}:status),root:'excluded',args:['excluded']}};});
  assert.deepEqual(await client('edition'),{standalone:true});
  assert.deepEqual(await client('hosted.status'),status);
  await client('hosted.configure',{host:'LOCALHOST',port:1024});await client('hosted.configure',{host:'::',port:65535});
  await client('hosted.install',{source:'official'});
  for(const [op,args] of [['hosted.status',{path:'excluded'}],['hosted.install',{source:'mirror'}],['hosted.install',{source:'github',root:'excluded'}],
    ['hosted.start',{args:[]}],['hosted.configure',{host:'0.0.0.0',port:1023}],['hosted.configure',{host:'::1',port:65536}],
    ['hosted.configure',{host:'172.16.0.1',port:7778}],['hosted.configure',{host:'fixture.invalid',port:7778}]])await assert.rejects(client(op,args));
  assert.deepEqual(calls,[{op:'edition'},{op:'hosted.status'},{op:'hosted.configure',host:'127.0.0.1',port:1024},
    {op:'hosted.configure',host:'::',port:65535},{op:'hosted.install',source:'official'}].map(request=>['connector',request]));
  for(const bad of [{phase:'unknown'},{host:'invalid'},{port:443},{pid:0},{lanUrls:['file:///local']},{logs:[null]},{total:-1}])
    assert.throws(()=>m.hostedStatus({...status,...bad}),{code:'invalidCoreReply'});
  assert.throws(()=>m.edition({standalone:'false'}),{code:'invalidCoreReply'});
});

test('reader management IPC requires scoped positive handles and keeps host consent native', async()=>{
  const requests=[],client=m.client(async(_,body)=>{requests.push(body.request);return {ok:true,data:null};});
  const server={serverId:A}, subject={...server,narratorId:'thread_1'}, pane={...subject,paneHandle:3};
  for(const [op,args] of [['reader.open',{...subject,manual:false}],['reader.view',pane],['reader.page',{...pane,beforeSeq:5}],
    ['reader.preview',{...pane,beforeSeq:5}],['reader.release',pane],['reader.recent',server],['reader.forget',server],
    ['reader.forget',subject],['service.status',server],['reader.streaming',{...server,allow:true}]])await client(op,args);
  assert.equal(requests.length,10);
  for(const [op,args] of [['reader.open',subject],['reader.open',{...subject,manual:1}],['reader.view',subject],
    ['reader.view',{...pane,narratorId:'https://example.invalid'}],['reader.page',pane],['reader.page',{...pane,beforeSeq:0}],
    ['reader.preview',{...pane,paneHandle:2**53}],['reader.release',{...pane,beforeSeq:5}],['reader.release',{...pane,paneHandle:null}],
    ['reader.recent',{}],['reader.forget',{...server,narratorId:null}],['reader.streaming',{...server,allow:true,authEpoch:2}],
    ['reader.streaming',{...server,allow:'yes'}],['service.status',{...server,token:'rejected'}],['service.streaming',{...server,allow:true}],
    ['reader.clear',server]])await assert.rejects(client(op,args));
  assert.equal(requests.length,10);
});
test('preset slots are small integers, not native left/right window positions',async()=>{
  const queued=[];const c=m.client(async(_,args)=>{queued.push(args.request);return {ok:true,data:null};});
  for(const op of ['layout.savePreset','layout.restorePreset','layout.removePreset']){await c(op,{slot:8,revision:2});for(const slot of [0,9,'left','1',1.5])await assert.rejects(c(op,{slot,revision:2}));}
  assert.equal(queued.length,3);await assert.rejects(c('open',{serverId:A,slot:3}));
});
test('tab/window intent cannot smuggle a split or arbitrary URL; downloads take only their local task id',async()=>{
  const requests=[],client=m.client(async(_,v)=>{requests.push(v.request);return {ok:true,data:null};});
  await client('open',{serverId:A,mode:'tab'});await client('open',{serverId:A,mode:'window'});
  await client('downloads.cancel',{id:X});await client('downloads.clear');await client('focusManager');
  for(const args of [{serverId:A,mode:'tab',slot:'right'},{serverId:A,mode:'other'},{serverId:A,mode:'tab',url:'https://example.invalid'}])await assert.rejects(client('open',args));
  for(const args of [{},{id:'x'},{id:X,path:'C:/secret'}])await assert.rejects(client('downloads.cancel',args));
  assert.equal(requests.length,5);
});
test('download and sound controls accept identities and actions, never paths or links',async()=>{
  const client=m.client(async()=>({ok:true,data:null}));
  await client('downloads.reveal',{id:X});await client('sound.preview',{kind:'chat',serverId:A});
  for(const args of [{},{id:'https://arbitrary.invalid'},{id:X,path:'C:/bad'}])await assert.rejects(client('downloads.reveal',args));
  await assert.rejects(client('sound.preview',{kind:'file',path:'C:/bad'}));
});
test('diagnostics uses one explicit, argument-free command and exports only schema 1 aggregate fields',async()=>{
  const data={schema:1,version:'0.1.0',platform:'harmony',architecture:'aarch64',capturedAt:1700000100,counts:{servers:3,selected:1,pendingCleanup:0},signedReleaseVerified:null};
  const extra={...data,hostPath:'not-for-export',url:'not-for-export',accounts:[],counts:{...data.counts,secret:'not-for-export'}};
  const calls=[];const c=m.client(async(cmd,body)=>{calls.push([cmd,body]);return {ok:true,data:extra};});
  assert.deepEqual(await c('diagnostics.export'),data);assert.deepEqual(calls,[['connector',{request:{op:'diagnostics.export'}}]]);
  await assert.rejects(c('diagnostics.export',{serverId:A}),{code:'invalidRequest'});await assert.rejects(m.client(null)('diagnostics.export'),{code:'preview'});assert.equal(calls.length,1);
  for(const diff of [{schema:2},{version:'0.1.0+private-token'},{version:'1.0.0\n'},{platform:'/user/example'},{architecture:'private'},{signedReleaseVerified:true},{signedReleaseVerified:undefined},{capturedAt:'today'},{capturedAt:1700000100000},{counts:{...data.counts,selected:4}},{counts:{servers:-1,selected:0,pendingCleanup:0}},{counts:{...data.counts,pendingCleanup:'token'}}]) {
    await assert.rejects(m.client(async()=>({ok:true,data:{...data,...diff}}))('diagnostics.export'),{code:'invalidCoreReply'});
  }
});
test('malformed or raw host errors never appear in user diagnostics',async()=>{
  for(const data of [null,{},'reply',{ok:true},{ok:'true',data:1}])await assert.rejects(m.client(async()=>data)('list'),{code:'invalidCoreReply'});
  await assert.rejects(m.client(async()=>({ok:false,error:'https://private.invalid/?code=test'}))('list'),{code:'hostUnavailable'});
  await assert.rejects(m.client(async()=>{throw new Error('raw transport detail');})('list'),{code:'hostUnavailable'});
  await assert.rejects(m.client(async()=>({ok:false,error:{code:'deviceLocked'}}))('list'),{code:'deviceLocked'});
});
test('mount inputs preserve subpath and do not normalize away secret or unsafe segments',()=>{
  assert.equal(m.mount('HTTPS://Fixture.INVALID:443/a/b'),'https://fixture.invalid/a/b/');
  assert.equal(m.mount('https://[::1]:444/a/'),'https://[::1]:444/a/');
  assert.equal(m.mount('HTTP://Fixture.INVALID:80/a/b'),'http://fixture.invalid/a/b/');
  assert.equal(m.mount('http://[::1]:8080/a/'),'http://[::1]:8080/a/');
  assert.notEqual(m.mount('http://fixture.invalid:443/a/'),m.mount('https://fixture.invalid/a/'));
  assert.equal(m.serverView({...server(),url:'http://fixture.invalid/a/'}).url,'http://fixture.invalid/a/');
  for(const u of ['http://e.invalid:0/','https://e.invalid:0/','ftp://e.invalid/mount/','https://e.invalid/?t=1','https://e.invalid/#auth','https://a:b@e.invalid/a','https://e.invalid/a/../b','https://e.invalid/%2e/','https://e.invalid/a//b','https://e.invalid/a\\b','https://e.invalid:/','file:///a','https://e.invalid/a\tb'])assert.throws(()=>m.mount(u));
});
test('only an explicit local-core decision hides HTTP warnings, and inspection preserves the raw host',async()=>{
  const local='http://[fd01::2]:8080/team/', external='http://localhost.example/';
  assert.equal(m.serverView({...server(),url:local,warnHttp:false}).warnHttp,false);
  assert.equal(m.serverView({...server(),url:external,warnHttp:true}).warnHttp,true);
  for(const warnHttp of [undefined,null,'false',0])assert.equal(m.serverView({...server(),url:local,warnHttp}).warnHttp,true);
  assert.equal(m.serverView(server()).warnHttp,false);
  const calls=[],client=m.client(async(_,body)=>{calls.push(body.request);return {ok:true,data:{warnHttp:true}};});
  const url='HTTP://127.1:80/nf/';
  assert.deepEqual(await client('network.inspect',{url}),{warnHttp:true});
  for(const args of [{},{url:123},{url:'http://user@localhost/'},{url:'http://localhost/?token=test'},{url,warnHttp:false}])await assert.rejects(client('network.inspect',args));
  assert.deepEqual(calls,[{op:'network.inspect',url}]);
});
test('proxy DTO accepts only explicit direct or HTTP/SOCKS5 routes with separate credentials',async()=>{
  assert.deepEqual(m.proxy({mode:'direct'}),{mode:'direct'});
  assert.deepEqual(m.proxy({mode:'http',host:'Proxy.EXAMPLE.org',port:8080}),{mode:'http',host:'proxy.example.org',port:8080});
  assert.deepEqual(m.proxy({mode:'socks5',host:'[::1]',port:1080}),{mode:'socks5',host:'::1',port:1080});
  const invalid=[null,{mode:'system'},{mode:'direct',host:'ignored'},{mode:'http',host:'proxy',port:0},{mode:'http',host:'proxy',port:65536},{mode:'http',host:'proxy',port:'80'},{mode:'http',host:'proxy',port:80,password:'secret'}];
  for(const host of ['proxy --no-proxy-server','proxy\n--proxy-server=direct://','http://proxy','proxy:80','user@proxy','proxy/path','proxy;direct://','127.1','0x7f000001','127.000.0.1','[::1]suffix','fe80::1%eth0','proxy*'])invalid.push({mode:'http',host,port:80});
  const calls=[],client=m.client(async(cmd,body)=>{calls.push(body.request);return {ok:true,data:{}};});
  for(const proxy of invalid){assert.throws(()=>m.proxy(proxy),{code:'invalidProxy'});await assert.rejects(client('network.set',{proxy}),{code:'invalidProxy'});}
  await assert.rejects(client('network.get',{proxy:{mode:'direct'}}),{code:'invalidRequest'});
  await assert.rejects(client('network.set',{proxy:{mode:'direct'},arguments:'unsafe'}),{code:'invalidRequest'});
  assert.equal(calls.length,0);
  await client('network.get');await client('network.set',{proxy:{mode:'socks5',host:'[::1]',port:1080}});
  assert.deepEqual(calls,[{op:'network.get'},{op:'network.set',proxy:{mode:'socks5',host:'::1',port:1080}}]);
});
test('proxy credential writes validate each field and never mix with the route',async()=>{
  const calls=[],client=m.client(async(_,body)=>{calls.push(body.request);return {ok:true,data:{}};});
  const proxy={mode:'http',host:'proxy',port:8080};
  const credentials={username:'账号',password:'𠀀'.repeat(63)+'abc'};
  await client('network.set',{proxy,credentials});
  await client('network.set',{proxy,credentials:null});
  const socks={...proxy,mode:'socks5'},socksCredentials={username:'user:realm',password:'fixture'};
  await client('network.set',{proxy:socks,credentials:socksCredentials});
  for(const invalid of [undefined,{}, {...credentials,extra:true}, {...credentials,username:'abc:def'}, {...credentials,password:''}, {...credentials,password:credentials.password+'x'}, {...credentials,password:'\u0085'}, {...credentials,username:'\ud800'}]){
    await assert.rejects(client('network.set',{proxy,credentials:invalid}),{code:'invalidProxy'});
  }
  await assert.rejects(client('network.set',{proxy:{mode:'direct'},credentials}),{code:'invalidProxy'});
  await assert.rejects(client('network.set',{proxy:{...proxy,hasCredentials:true},credentials:null}),{code:'invalidProxy'});
  assert.deepEqual(calls,[
    {op:'network.set',proxy,credentials},
    {op:'network.set',proxy,credentials:null},
    {op:'network.set',proxy:socks,credentials:socksCredentials},
  ]);
});
test('network state distinguishes active and saved routing and rejects contradictory replies',()=>{
  const direct={mode:'direct'},manual={mode:'http',host:'proxy',port:8080};
  const staged={proxy:manual,activeProxy:direct,restartRequired:true};assert.deepEqual(m.network(staged),staged);
  assert.deepEqual(m.network({proxy:direct,activeProxy:direct,restartRequired:false}),{proxy:direct,activeProxy:direct,restartRequired:false});
  const credentialed={...manual,hasCredentials:true};
  for(const restartRequired of [false,true]){
    const state={proxy:credentialed,activeProxy:credentialed,restartRequired};
    assert.deepEqual(m.network(state),state);
  }
  for(const proxy of [{...credentialed,username:'fixture'},{...credentialed,password:'fixture'},{...manual,hasCredentials:false},{...direct,hasCredentials:true}]){
    assert.throws(()=>m.network({...staged,proxy}),{code:'invalidCoreReply'});
  }
  for(const reply of [null,{}, {...staged,restartRequired:false}, {...staged,restartRequired:'true'}, {...staged,activeProxy:manual}, {...staged,secret:'hidden'}, {...staged,proxy:{mode:'direct',password:'secret'}}])assert.throws(()=>m.network(reply),{code:'invalidCoreReply'});
});
test('actual workbench sign-in labels distinguish historical bindings from current verification',()=>{
  const source=require('node:fs').readFileSync(require.resolve('../workbench.js'),'utf8');
  const begin=source.indexOf('  const loginLabels='),end=source.indexOf('  function dispose()',begin);
  assert.ok(begin>=0&&end>begin);
  const labels=require('node:vm').runInNewContext('(()=>{'+source.slice(begin,end)+'return {account,loginMode,boundAccount,verifiedTime};})()',
    {M:m,language:'en',t:(_,en)=>en,nameOf:pair=>pair[1]});
  assert.match(labels.account(server()),/fixture-user.*Signed in/);
  for(const loginState of ['unverified','checking','offline','disconnected','expired','mfa','unavailable','locked','cleanup','mismatch','webUnknown']){
    const s={...server(),loginState,loginMode:loginState==='webUnknown'?'web':'native'};
    assert.doesNotMatch(labels.account(s),/fixture-user|Signed in|Not signed in/);
    if(['locked','cleanup','mismatch'].includes(loginState))assert.doesNotMatch(labels.boundAccount(s),/fixture-user/);
  }
  assert.match(labels.account({...server(),loginMode:'web',loginState:'webUnknown'}),/state unknown/);
  assert.match(labels.account({...server(),userId:null,loginState:'signedOut'}),/Not signed in/);
  assert.match(labels.loginMode(server()),/same-site \/me/);
  assert.match(labels.verifiedTime({...server(),verifiedAt:null}),/No successful verification/);
});
test('login snapshots never promote a historical account or timestamp into current authority',()=>{
  const states=['locked','cleanup','disconnected','offline','checking','unverified','webUnknown','signedOut','mfa','expired','unavailable','mismatch'];
  for(const loginState of states){
    const raw={...server(),loginState,loginMode:loginState==='webUnknown'?'web':'native'};
    const projected=m.serverView(raw);
    assert.equal(projected.loginState,loginState);assert.equal(m.verifiedIdentity(projected),false);
    assert.throws(()=>m.layoutFromPanes([pane()],[projected]),{code:'unverified_layout_context'});
    assert.equal(m.noticeReader({status:'open',serverId:A,authEpoch:2,targetKind:'narrator',targetId:'thread'},[projected]),null);
    if(['locked','cleanup','mismatch'].includes(loginState)){assert.equal(projected.userId,null);assert.equal(projected.verifiedAt,null);}
  }
  for(const raw of [{...server(),loginMode:'bad'},{...server(),loginState:'loggedIn'},{...server(),verifiedAt:'1700000000000'},
    {...server(),verifiedAt:0},{...server(),verifiedAt:-1},{...server(),verifiedAt:2**53},{...server(),verifiedAt:253402300800000},
    {...server(),userId:null},{...server(),selected:false},{...server(),cleanup:'logout'}])assert.throws(()=>m.serverView(raw),{code:'invalidCoreReply'});
  const raw=server();delete raw.loginState;assert.throws(()=>m.servers([raw]),{code:'invalidCoreReply'});
  const single=m.serverView(raw);assert.equal(single.loginState,'unverified');assert.equal(m.verifiedIdentity(single),false);
  assert.equal(m.verifiedIdentity(m.serverView({...server(),verifiedAt:null})),true);
});
test('native /me verification is authoritative for both sign-in entry modes, not the mode or credential source',()=>{
  for(const loginMode of ['native','web']){
    const s=m.serverView({...server(),loginMode});assert.equal(m.verifiedIdentity(s),true);
    assert.equal(m.countSaved(m.layoutFromPanes([pane()],[s])),1);
    assert.deepEqual(m.noticeReader({status:'open',serverId:A,authEpoch:2,targetKind:'narrator',targetId:'thread'},[s]),{serverId:A,narratorId:'thread'});
    assert.equal(m.noticeDecision({status:'decision',serverId:A,authEpoch:2,decisionStatus:'success'},[s]),'success');
    for(const loginState of ['unverified','checking','offline','expired','locked','mismatch']){
      assert.equal(m.verifiedIdentity(m.serverView({...server(),loginMode,loginState,credentialSource:'webViewSession',credentialsSaved:true})),false);
    }
  }
});
test('pane failure reasons expose only fixed download codes, never host-provided text or URLs',()=>{
  for(const downloadError of ['DOWNLOAD_ADAPTER_UNAVAILABLE','DOWNLOAD_UNVERIFIED_SOURCE']){
    const [p]=m.panes([{...pane(),downloadError}]);assert.equal(p.downloadReason,downloadError);assert.equal(p.downloadFailed,true);assert.equal(p.failed,false);
  }
  for(const downloadError of ['DOWNLOAD_PRIVATE_ERROR_https://secret.invalid/path','DOWNLOAD_SAVE_FAILED','C:/private/file']){
    const [p]=m.panes([{...pane(),downloadError}]);assert.equal(p.downloadReason,null);assert.equal('downloadError' in p,false);
  }
});
test('projection never carries non-UI fields; mounted instances and bound identities remain distinct',()=>{
  const s=m.servers([{...server(),token:'must-not-copy',userId:'one'},server(B)]);assert.equal(s.length,2);assert.equal(s[0].userId,'one');
  assert.equal('token' in s[0],false);assert.equal('profile' in s[0],false);assert.equal(m.filterServers(s,'/B/')[0].id,B);
  const longName=String.fromCodePoint(0x20000).repeat(96);assert.equal(m.serverView({...server(),name:longName}).name,longName);assert.throws(()=>m.serverView({...server(),authEpoch:0}));
  assert.throws(()=>m.servers([server(),server()])); assert.throws(()=>m.servers([{...server(),userId:'a\u202db'}]));assert.throws(()=>m.panes([pane(),pane()]));
  assert.equal(m.panes([{...pane(),ready:false,error:'nativeFailed',url:'https://unsafe.invalid/?token=a'}])[0].failed,true);
});
test('download failure is separate from a usable pane and never projects a path',()=>{
  const [p]=m.panes([{...pane(),downloadError:'DOWNLOAD_SAVE_FAILED',destination:'C:/private/test.txt'}]);
  assert.equal(p.failed,false); assert.equal(p.ready,true); assert.equal(p.downloadFailed,true);
  assert.equal('downloadError' in p,false); assert.equal('destination' in p,false);
  assert.equal(m.countSaved(m.layoutFromPanes([p],[server()],50)),1);
  assert.equal(m.panes([{...pane(),downloadError:'C:/private/test.txt'}])[0].downloadFailed,false);
});
test('capture keeps topology and focus but never private route, query, draft or auth metadata',()=>{
  const raw=[{...pane(),url:'https://fixture.invalid/share/private',draft:'never'},pane(Y,B,'right'),pane(Z,A,'left',true)];
  const saved=m.layoutFromPanes(m.panes(raw),m.servers([server(),server(B)]),67,Y);
  assert.equal(saved.version,1);assert.equal(saved.windows.length,2);assert.equal(saved.windows[0].root.ratioBp,6700);assert.equal(saved.windows[0].root.second.tabs[0].serverId,B);assert.equal(saved.focusedPane,2);assert.equal(m.countSaved(saved),3);
  const wire=JSON.stringify(saved);for(const t of ['share','private','draft','never','authEpoch','profile','fixture-user','https:'])assert.equal(wire.includes(t),false);
  assert.equal(m.countSaved(m.layoutFromPanes([],[],50)),0);
});
test('right-only and all-detached captures keep stable slot and window identities',()=>{
  const right=m.layoutFromPanes([pane(X,A,'right')],[server()],50);
  assert.equal(right.windows[0].id,1);assert.equal(right.windows[0].root.id,2);
  const detached=m.layoutFromPanes([pane(X,A,'right',true),pane(Y,B,'left',true)],[server(),server(B)],50);
  assert.deepEqual(detached.windows.map(w=>w.id),[2,3]);assert.deepEqual(detached.windows.map(w=>w.root.id),[6,7]);
});
test('unsafe or stale capture fails closed and cannot overwrite unknown panes',()=>{
  for(const s of [{...server(),userId:null},{...server(),selected:false},{...server(),cleanup:'logout'},server(B)])assert.throws(()=>m.layoutFromPanes([pane()],[s]),{code:'unverified_layout_context'});
  for(const authEpoch of [null,undefined,0,1,3,'2'])assert.throws(()=>m.layoutFromPanes([{...pane(),authEpoch}],[server()]),{code:'unverified_layout_context'});
  for(const p of [{...pane(),ready:false},{...pane(),failed:true}])assert.throws(()=>m.layoutFromPanes([p],[server()]),{code:'paneNotReady'});
  assert.throws(()=>m.layoutFromPanes([],[],101));assert.throws(()=>m.countSaved({version:2,windows:[]}));
});
test('main-window tabs keep their own group and active page alongside traditional split panes',()=>{
  const rows=m.panes([pane(Z,A,'right'),{...pane(X,A),mainTab:true,active:false},{...pane(Y,B),mainTab:true,active:true}]);
  const data=m.layoutFromPanes(rows,[server(A),server(B)],55,Y);
  assert.deepEqual(data.windows.map(w=>w.id),[1,1000000]);assert.equal(data.windows[1].root.active,3);
  assert.deepEqual(data.windows[1].root.tabs.map(t=>t.serverId),[A,B]);assert.equal(data.focusedPane,3);
});
test('appearance is local and bounded; system language and preference overrides are independent',()=>{
  assert.equal(m.lang('system','zh-Hans-CN'),'zh-CN');assert.equal(m.lang('system','fr-CA'),'en');assert.equal(m.lang('en','zh-CN'),'en');
  const pref=m.appearance({theme:'dark',language:'en',reduceMotion:true,shortcutMode:'disabled',maxPanes:99,unknown:'omit'});assert.equal(pref.maxPanes,6);assert.equal(pref.unknown,undefined);
  assert.deepEqual(m.policyAppearance({settings:Object.fromEntries(Object.entries(pref).map(([k,value])=>[k,{value}]))}),pref);
});
test('a native notice routes only a verified, opaque narrator to its reader; other notices fall back to the inbox',()=>{
  const n={status:'open',serverId:A,authEpoch:2,targetId:'n_42',targetKind:'narrator',url:'https://unused.invalid/'};
  assert.deepEqual(m.noticeReader(n,[server()]),{serverId:A,narratorId:'n_42'});
  for(const notice of [{...n,targetKind:'room'},{...n,status:'inbox'},{...n,targetId:'https://unused.invalid/'},{...n,targetId:'x'.repeat(129)}]){
    assert.equal(m.noticeInbox(notice,[server()]),A);assert.equal(m.noticeReader(notice,[server()]),null);
  }
  for(const record of [{...server(),selected:false},{...server(),cleanup:'remove'},{...server(),authEpoch:3},{...server(),userId:null},server(B)]){
    assert.equal(m.noticeInbox(n,[record]),null);assert.equal(m.noticeReader(n,[record]),null);
  }
  for(const other of [null,{}, {...n,status:'approve'},{...n,authEpoch:'2'},{...n,serverId:'not-a-local-id'}])assert.equal(m.noticeReader(other,[server()]),null);
});
test('shell shortcuts never intercept composition, editable content, terminal search or disabled mode',()=>{
  const key={code:'KeyN',altKey:true,shiftKey:true,target:{closest(){return null;}}};assert.equal(m.shellShortcut(key,'standard'),'add');
  for(const change of [{ctrlKey:true},{metaKey:true},{defaultPrevented:true},{isComposing:true},{keyCode:229},{repeat:true},{code:'KeyK'},{target:{closest(){return {};}}},{getModifierState(){return true;}}])assert.equal(m.shellShortcut({...key,...change},'standard'),null);
  assert.equal(m.shellShortcut(key,'disabled'),null);
});

test('native decision feedback is fixed, scope-bound, and never a navigation hint',()=>{
  const make=status=>({status:'decision',serverId:A,authEpoch:2,decisionStatus:status,targetKind:'narrator',targetId:'private',text:'untrusted'});
  for(const status of ['success','changed','denied','gone','unknown','unavailable']) {
    assert.equal(m.noticeDecision(make(status),[server()]),status);
    assert.equal(m.noticeInbox(make(status),[server()]),null);
    assert.equal(m.noticeReader(make(status),[server()]),null);
  }
  for(const bad of [null,{},make('approved'),{...make('success'),authEpoch:3},{...make('success'),serverId:B}])
    assert.equal(m.noticeDecision(bad,[server()]),null);
  for(const patch of [{loginState:'offline'},{loginMode:'web',loginState:'webUnknown'},{selected:false},{cleanup:'logout'},{userId:null}])
    assert.equal(m.noticeDecision(make('success'),[{...server(),...patch}]),null);
});
