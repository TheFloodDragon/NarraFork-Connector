'use strict';
// Offline Chromium walk, not an Android or ArkWeb device test. The intercepted appassets
// URL exercises both mobile capability sets; the rawfile scheme is tested separately.
// Run with Playwright installed: node apps/ui/tests/mobile_walk.cjs [chromium-executable]
const {chromium}=require('playwright-core');
const assert=require('node:assert/strict');
const path=require('node:path');
const ui=path.resolve(__dirname,'..');
const manager='https://appassets.androidplatform.net/assets/ui/';
const desktop='https://tauri.localhost/';

function install({platform,web,language,deferEdition,emitAfterList}) {
  const server=key=>({id:key.repeat(32),url:`https://fixture.invalid/${key}/`,name:'Studio '+key,
    authEpoch:1,selected:true,userId:null,cleanup:null,loginMode:'web',loginState:'webUnknown',verifiedAt:null});
  const rows=[server('a'),server('b')];window.fixtureServers=rows;
  const panes=platform==='android'?[{paneId:'d'.repeat(32),serverId:rows[0].id,authEpoch:1,slot:'left',ready:true,mainTab:true,active:false},
    {paneId:'e'.repeat(32),serverId:rows[0].id,authEpoch:1,slot:'left',ready:true,mainTab:true,active:false}]:[];
  window.fixtureTabs=panes;window.paneCounts=[];
  let downloadRows=platform==='android'?[{id:'1'.repeat(32),serverId:rows[0].id,name:'saved.txt',status:'completed',received:5,total:5,canReveal:true},
    {id:'2'.repeat(32),serverId:rows[1].id,name:'incoming.bin',status:'receiving',received:3,total:9,canReveal:false}]:[];
  let nextPane=10,downloadsEventSent=false;
  window.calls=[];
  const respond=request=>{
    calls.push(request);
    switch(request.op){
      case 'edition':return platform==='standalone'?{standalone:true}:
        platform==='desktop'?{standalone:false}:{standalone:false,mobile:{platform,web,tabs:platform==='android',downloads:platform==='android',nativeNavigation:true}};
      case 'list':return platform==='standalone'?[rows[0]]:rows;
      case 'policy.get':return {scope:'global',serverId:null,revision:1,settings:{language:{value:language==='zh-CN'?'zh-CN':'en'}}};
      case 'rename':return Object.assign(rows.find(s=>s.id===request.serverId),{name:request.name});
      case 'add':{const s={...server('c'),selected:false,loginMode:null,loginState:'disconnected',name:request.name,url:request.url};rows.push(s);return s;}
      case 'connect':return Object.assign(rows.find(s=>s.id===request.serverId),{selected:true});
      case 'open':{
        if(platform==='android'){
          if(request.mode!=='tab'||Object.keys(request).sort().join(',')!=='mode,op,serverId')throw Error('Android open must be an explicit tab');
          panes.push({paneId:String(nextPane++).padStart(32,'0'),serverId:request.serverId,authEpoch:1,slot:'left',ready:true,mainTab:true,active:true});
        }
        return null;
      }
      case 'focusPane':for(const pane of panes)pane.active=pane.paneId===request.paneId;return null;
      case 'closePane':{const at=panes.findIndex(p=>p.paneId===request.paneId);if(at>=0)panes.splice(at,1);return null;}
      case 'mobile.navigate':return null;
      case 'panes':paneCounts.push(panes.length);return panes;
      case 'paneGeometry':return {ratio:50,focusedPane:panes.at(-1)?.paneId??null};
      case 'downloads.list':return {items:downloadRows};
      case 'downloads.cancel':downloadRows=downloadRows.filter(row=>row.id!==request.id);return null;
      case 'downloads.clear':downloadRows=downloadRows.filter(row=>!['completed','failed','canceled'].includes(row.status));return null;
      case 'downloads.reveal':throw Error('Mobile must not request reveal');
      case 'takeNotice':return null;
      case 'hosted.status':return {phase:'running',host:'127.0.0.1',port:7778,source:'github',installed:true,prerelease:false,pid:7,url:rows[0].url,version:'1.0.0',received:0,total:null,lanUrls:[],logs:[],error:null};
      default:throw new Error(request.op);
    }
  };
  if(['standalone','desktop'].includes(platform)) {
    window.__TAURI__={core:{invoke:async (_,msg)=>({ok:true,data:respond(msg.request)})}};
  } else {
    window.NFMobileTransport={postMessage:raw=>{
      const {id,command,request}=JSON.parse(raw);
      if(command!=='connector')throw Error(command);
      const data=respond(request),reply=()=>window.__nfMobileReply(JSON.stringify({id,reply:{ok:true,data}}));
      if(deferEdition&&request.op==='edition')setTimeout(reply,220);else queueMicrotask(reply);
      if(emitAfterList&&request.op==='list'&&!downloadsEventSent){downloadsEventSent=true;setTimeout(()=>window.dispatchEvent(new Event('connector:open-downloads')),0);}
    }};
  }
}
async function walk(browser,platform,width,web,language='en-US',deferEdition=false,emitAfterList=false){
  const page=await browser.newPage({locale:language,viewport:{width,height:840}});
  const errors=[],mobile=['android','harmony'].includes(platform),zh=language==='zh-CN';
  const base=mobile?manager:desktop,nav=width>752?'#nav-':'#mobile-';
  const label=(cn,en)=>zh?cn:en;
  page.setDefaultTimeout(5000);
  page.on('pageerror',e=>errors.push(e.message));
  await page.route('**/*',route=>{
    const url=route.request().url();
    const name=url.slice(base.length);
    if(!url.startsWith(base)||! /^(?:[a-z-]+\.(?:html|js|css)|icons\/[a-z0-9-]+\.svg)$/.test(name)){
      errors.push(url);return route.abort();
    }
    return route.fulfill({path:path.join(ui,name)});
  });
  await page.addInitScript(install,{platform,web,language:zh?'zh-CN':'en',deferEdition,emitAfterList});
  await page.goto(base+'index.html');
  const button=name=>page.getByRole('button',{name,exact:true});
  const navButton=key=>page.locator(nav+key);
  if(emitAfterList){
    await page.locator('.download-ledger').waitFor();
    assert.equal(await page.evaluate(()=>calls.some(q=>q.op==='focusManager')),false,'post-list downloads event must not call the desktop focus command');
    await navButton('home').click();
  }
  const last=()=>page.evaluate(()=>calls.at(-1));
  const op=kind=>page.evaluate(kind=>calls.find(q=>q.op===kind),kind);
  const lastOp=kind=>page.evaluate(kind=>calls.filter(q=>q.op===kind).at(-1),kind);
  const fits=async()=>assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth&&document.getElementById('workspace').scrollWidth<=document.getElementById('workspace').clientWidth+1),`${platform}: horizontal overflow at ${width}px (${language})`);
  if(!mobile){
    if(platform==='standalone')await page.locator('.hosted-record .open-modes').waitFor();
    else await button('View server: Studio a').click();
    await page.locator('.open-modes').waitFor();
    assert.ok(await button('Open site').first().isVisible());
    assert.ok(await page.locator('#downloads-top').isVisible());
  }else{
    await button(label('查看服务器：Studio b','View server: Studio b')).waitFor();
    await page.locator('.mobile-server-card').first().waitFor();await fits();
    if(process.env.NF_MOBILE_WALK_SCREENSHOT_DIR&&platform==='android'&&[320,390,768,1024].includes(width)){
      const fs=require('node:fs');fs.mkdirSync(process.env.NF_MOBILE_WALK_SCREENSHOT_DIR,{recursive:true});
      await page.screenshot({path:path.join(process.env.NF_MOBILE_WALK_SCREENSHOT_DIR,`${platform}-${width}-${zh?'zh':'en'}.png`),fullPage:true});
    }
    assert.equal(await page.locator('.server-table').count(),0,'mobile directory uses cards, not the compressed table');
    assert.equal(await page.locator('.open-modes,.slot-map,.desktop-tab-list').count(),0,'mobile never renders desktop split/window controls');
    assert.equal(await page.locator('#desktop-tabs:visible').count(),0);
    const initialOps=(platform==='android'?['edition','list','paneGeometry','panes','policy.get',...(emitAfterList?['downloads.list']:[])]:['edition','list','policy.get']).sort();
    assert.deepEqual(await page.evaluate(()=>[...new Set(calls.map(q=>q.op))].sort()),initialOps);
    if(platform==='android'){
      if(width<=390){
        const homeNav=navButton('home'),filesNav=navButton('downloads');
        assert.equal((await homeNav.innerText()).trim(),label('首页','Home'));
        assert.equal(await homeNav.getAttribute('aria-label'),label('工作台','Workbench'));
        assert.equal(await homeNav.getAttribute('title'),label('工作台','Workbench'));
        assert.equal((await filesNav.innerText()).trim(),label('下载','Files'));
        assert.equal(await filesNav.getAttribute('aria-label'),label('下载中心','Download center'));
        assert.equal(await filesNav.getAttribute('title'),label('下载中心','Download center'));
      }
      assert.equal(await page.locator('#downloads-top:visible').count(),1);
      assert.equal(await navButton('layout').count(),1);assert.equal(await navButton('downloads').count(),1);
      assert.equal(await page.locator('.mobile-tab-row').count(),2,JSON.stringify(await page.evaluate(()=>({mobile:document.documentElement.dataset.mobile,screen:document.documentElement.dataset.screen,calls,body:document.getElementById('page-body').innerText.slice(0,1200)}))));
      assert.match(await page.locator('.mobile-tab-list').innerText(),/1\/2[\s\S]*2\/2/);
      assert.ok((await page.locator('.mobile-tab-manager').innerText()).includes(label('管理页当前位于前台。','The manager is currently in front.')));
      assert.equal(await page.evaluate(()=>typeof window.NFMobileBack),'function');
      assert.equal(await page.evaluate(()=>window.NFMobileBack()),false,'home leaves back handling to the native host');
      if(deferEdition){
        await page.evaluate(()=>window.dispatchEvent(new Event('connector:open-downloads')));
        await page.locator('.download-ledger').waitFor();
        assert.equal((await op('edition')).op,'edition');
        assert.equal(await page.evaluate(()=>calls.some(q=>q.op==='focusManager')),false,'early downloads event must not call the desktop focus command');
        await navButton('home').click();
      }
      await navButton('layout').click();await page.locator('.mobile-tab-manager').waitFor();await fits();
      assert.equal(await page.locator('.slot-map,.ratio-box,.hosted-service').count(),0);
      const first=page.locator('.mobile-tab-row').first(),paneId=await first.getAttribute('data-pane-id');
      await first.getByRole('button',{name:label('切换到此标签','Switch to this tab')}).click();
      await page.waitForFunction(()=>calls.some(q=>q.op==='focusPane'));
      assert.deepEqual(await op('focusPane'),{op:'focusPane',paneId});
      await first.getByRole('button',{name:label('关闭标签','Close tab')}).click();
      await page.waitForFunction(()=>document.querySelectorAll('.mobile-tab-row').length===1);
      assert.deepEqual(await op('closePane'),{op:'closePane',paneId});
      assert.equal(await page.evaluate(()=>window.NFMobileBack()),true);assert.equal(await page.locator('.mobile-tab-manager').count(),1);assert.equal(await page.locator('#add-server').count(),1);
      assert.equal(await page.evaluate(()=>window.NFMobileBack()),false);
      const paneReads=()=>page.evaluate(()=>calls.filter(q=>q.op==='panes').length),listReads=()=>page.evaluate(()=>calls.filter(q=>q.op==='list').length);
      const beforeSearch=await paneReads(),beforeList=await listReads();
      const input=page.locator('#filter');
      await input.evaluate(field=>{window.searchNode=field;field.focus();field.value='Studio';field.setSelectionRange(2,2);field.dispatchEvent(new CompositionEvent('compositionstart',{bubbles:true,data:''}));field.value='Studio b';field.setSelectionRange(8,8);field.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertCompositionText',data:' b',isComposing:true}));});
      assert.deepEqual(await input.evaluate(field=>({same:field===window.searchNode,focused:document.activeElement===field,value:field.value,start:field.selectionStart,end:field.selectionEnd})),{same:true,focused:true,value:'Studio b',start:8,end:8},'search must preserve composition target and caret');
      await page.evaluate(()=>{fixtureTabs.push({paneId:'f'.repeat(32),serverId:'b'.repeat(32),authEpoch:1,slot:'left',ready:true,mainTab:true,active:false});window.dispatchEvent(new Event('connector:tabs-changed'));window.dispatchEvent(new Event('connector:servers-changed'));});
      await page.waitForTimeout(40);assert.equal(await paneReads(),beforeSearch,'tab invalidation must not interrupt an active search');assert.equal(await listReads(),beforeList,'server invalidation must not replace an active search');
      await input.fill('');await input.evaluate(field=>field.blur());
      await page.evaluate(()=>window.dispatchEvent(new Event('connector:servers-changed')));
      await page.waitForFunction(expected=>calls.filter(q=>q.op==='list').length===expected,beforeList+1);
      await page.waitForTimeout(40);
      await page.evaluate(()=>{document.activeElement.blur();window.dispatchEvent(new Event('connector:tabs-changed'));});
      await page.waitForTimeout(60);
      const tabDebug=await page.evaluate(()=>({focus:document.activeElement?.tagName,rows:document.querySelectorAll('.mobile-tab-row').length,panes:calls.filter(q=>q.op==='panes').length,paneCounts}));
      assert.equal(tabDebug.panes,beforeSearch+2,JSON.stringify(tabDebug));
      assert.equal(tabDebug.rows,2,JSON.stringify(tabDebug));
      assert.deepEqual(await page.locator('.mobile-tab-row').evaluateAll(rows=>rows.map(row=>row.dataset.paneId)),['e'.repeat(32),'f'.repeat(32)]);
      assert.equal(await paneReads(),beforeSearch+2,'idle server refresh and the subsequent tabs event update separate snapshots');
      assert.equal(await paneReads(),beforeSearch+2,'idle server refresh and the subsequent tabs event update separate snapshots');
      await navButton('downloads').click();await page.locator('.download-ledger').waitFor();await fits();
      const beforeDownloadsEvent=await paneReads();await page.evaluate(()=>window.dispatchEvent(new Event('connector:tabs-changed')));
      await page.waitForTimeout(40);assert.equal(await paneReads(),beforeDownloadsEvent,'download activity must not be disturbed by tab invalidation');
      assert.equal(await page.locator('.download-row[data-state="completed"] button:visible').count(),0,'mobile must not expose reveal');
      await page.locator('.download-row[data-state="receiving"] button').click();
      await page.waitForFunction(()=>calls.some(q=>q.op==='downloads.cancel'));
      assert.deepEqual(await op('downloads.cancel'),{op:'downloads.cancel',id:'2'.repeat(32)});
      await button(label('清除已结束记录','Clear finished records')).click();
      await page.waitForFunction(()=>calls.some(q=>q.op==='downloads.clear'));
      assert.deepEqual(await op('downloads.clear'),{op:'downloads.clear'});
      assert.equal(await page.evaluate(()=>calls.some(q=>q.op==='downloads.reveal')),false);
      await navButton('inbox').click();
      await button(label('打开 Studio b 的收件箱','Open inbox for Studio b')).click();
      assert.deepEqual(await lastOp('mobile.navigate'),{op:'mobile.navigate',page:'inbox',serverId:'b'.repeat(32)});
      await navButton('settings').click();
      assert.deepEqual(await lastOp('mobile.navigate'),{op:'mobile.navigate',page:'settings'});
      await navButton('servers').click();await button(label('查看服务器：Studio b','View server: Studio b')).click();await fits();
      assert.equal(await page.locator('#server-url').count(),0);
      assert.equal(await button(label('原生管理','Native manager')).count(),1);
      const detailOpen=label(web?'打开 NF 标签':'管理 NF',web?'Open NF tab':'Manage NF');
      assert.equal(await button(detailOpen).count(),1);
      await button(label('登录与验证','Sign in and verify')).click();
      assert.deepEqual(await lastOp('mobile.navigate'),{op:'mobile.navigate',page:'auth',serverId:'b'.repeat(32)});
      await button(label('重命名','Rename')).click();assert.equal(await page.locator('#server-url').count(),0);
      assert.equal(await page.evaluate(()=>window.NFMobileBack()),true);assert.equal(await page.locator('#dialog').evaluate(d=>d.open),false);
      await button(label('重命名','Rename')).click();await page.locator('#server-name').fill('Renamed');await button(label('保存名称','Save name')).click();
      await page.locator('#page-title').getByText('Renamed').waitFor();
      if(web){
        await button(label('打开 NF 标签','Open NF tab')).click();
        await page.waitForFunction(()=>calls.some(q=>q.op==='open'&&q.serverId==='b'.repeat(32)));
        assert.deepEqual(await op('open'),{op:'open',serverId:'b'.repeat(32),mode:'tab'});
      }
      await navButton('home').click();await button(label('添加服务器','Add server')).click();
      await page.locator('#server-url').fill('https://fixture.invalid/new');await page.locator('#server-name').fill('New');
      await button(label('保存服务器','Save server')).click();
      await button(label('连接并打开 NF','Connect & open NF')).click();
      await page.waitForFunction(()=>calls.some(q=>q.op==='connect'&&q.serverId==='c'.repeat(32)));
      if(web){await page.waitForFunction(()=>calls.some(q=>q.op==='open'&&q.serverId==='c'.repeat(32)));assert.deepEqual(await lastOp('open'),{op:'open',serverId:'c'.repeat(32),mode:'tab'});}
      else assert.deepEqual(await lastOp('mobile.navigate'),{op:'mobile.navigate',page:'management',serverId:'c'.repeat(32)});
      assert.deepEqual(await page.evaluate(()=>calls.filter(q=>q.serverId==='c'.repeat(32))),web?
        [{op:'connect',serverId:'c'.repeat(32)},{op:'open',serverId:'c'.repeat(32),mode:'tab'}]:
        [{op:'connect',serverId:'c'.repeat(32)},{op:'mobile.navigate',page:'management',serverId:'c'.repeat(32)}]);
      assert.deepEqual(await page.evaluate(()=>calls.find(q=>q.op==='add')),{op:'add',url:'https://fixture.invalid/new/',name:'New'});
      await button(label('原生管理','Native manager')).click();
      assert.deepEqual(await lastOp('mobile.navigate'),{op:'mobile.navigate',page:'home'});
      const allowed=['edition','list','policy.get','paneGeometry','panes','mobile.navigate','rename','add','connect','focusPane','closePane','downloads.list','downloads.cancel','downloads.clear',...(web?['open']:[])];
      assert.deepEqual(await page.evaluate(ops=>calls.filter(q=>!ops.includes(q.op)),allowed),[]);
    }else{
      assert.equal(await page.locator('#downloads-top:visible,#nav-layout,#mobile-layout,#nav-downloads,#mobile-downloads').count(),0);
      assert.equal(await page.locator('.mobile-tab-manager').count(),0);
      await navButton('inbox').click();
      await button(label('打开 Studio b 的收件箱','Open inbox for Studio b')).click();
      assert.deepEqual(await lastOp('mobile.navigate'),{op:'mobile.navigate',page:'inbox',serverId:'b'.repeat(32)});
      await navButton('settings').click();assert.deepEqual(await lastOp('mobile.navigate'),{op:'mobile.navigate',page:'settings'});
      await navButton('home').click();await button(label('管理 NF','Manage NF')).first().click();
      assert.deepEqual(await lastOp('mobile.navigate'),{op:'mobile.navigate',page:'management',serverId:'a'.repeat(32)});
      const listReads=()=>page.evaluate(()=>calls.filter(q=>q.op==='list').length),before=await listReads();
      await page.evaluate(()=>{const row=fixtureServers.find(s=>s.id==='b'.repeat(32));row.selected=false;row.loginMode=null;row.loginState='disconnected';window.dispatchEvent(new Event('connector:servers-changed'));});
      await page.waitForFunction(expected=>calls.filter(q=>q.op==='list').length===expected,before+1);
      await button(label('连接并管理 NF','Connect & manage NF')).click();
      await page.waitForFunction(()=>calls.some(q=>q.op==='connect'&&q.serverId==='b'.repeat(32)));
      assert.deepEqual(await page.evaluate(()=>calls.filter(q=>q.serverId==='b'.repeat(32)).slice(-2)),[
        {op:'connect',serverId:'b'.repeat(32)},{op:'mobile.navigate',page:'management',serverId:'b'.repeat(32)}]);
      const beforeCleanup=await listReads();
      await page.evaluate(()=>{const row=fixtureServers.find(s=>s.id==='a'.repeat(32));row.cleanup='remove';row.loginState='cleanup';window.dispatchEvent(new Event('connector:servers-changed'));});
      await page.waitForFunction(expected=>calls.filter(q=>q.op==='list').length===expected,beforeCleanup+1);
      const cleanup=page.locator('.mobile-server-card[data-server-id="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]');
      assert.equal(await cleanup.getByRole('button',{name:label('实例设置','Instance settings')}).isDisabled(),true);
      assert.equal(await cleanup.getByRole('button',{name:label('重命名','Rename')}).isDisabled(),true);
      assert.equal(await cleanup.getByRole('button',{name:label('原生管理','Native management')}).isEnabled(),true);
      assert.equal(await page.locator('.slot-map,.desktop-tab-list,.open-modes').count(),0);
    }
    await fits();
  }
  assert.deepEqual(errors,[]);await page.close();
  console.log(`${platform} ${width}px ${language} web=${web}: passed`);
}
(async()=>{
  const browser=await chromium.launch({headless:true,executablePath:process.argv[2]});
  try {
    const cases=[
      ['android',320,true,'zh-CN',false,true],['android',320,true,'en-US',true],
      ['android',390,true,'zh-CN'],['android',390,true,'en-US'],
      ['android',768,true,'zh-CN'],['android',768,true,'en-US'],['android',1024,false,'en-US'],
      ['harmony',390,false,'en-US'],['harmony',768,false,'zh-CN'],
      ['desktop',1180,true,'en-US'],['standalone',1180,true,'en-US']
    ];
    for(const [platform,width,web,language,deferEdition,emitAfterList] of cases)
      await walk(browser,platform,width,web,language||'en-US',deferEdition===true,emitAfterList===true);
  } finally {await browser.close();}
})().catch(e=>{console.error(e);process.exitCode=1;});
