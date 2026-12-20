"""Offline Edge/Chromium integration walk. No NF, listener, native login or live credentials.

    python apps/ui/tests/browser_walk.py [--screenshots TEMP_DIR] [--channel msedge]

The screenshots are optional and contain only the local preview or synthetic fixture.
The in-memory transport below tests the document, not the real IPC or remote renderer.
"""
import argparse
import os
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright

UI = Path(__file__).resolve().parents[1]
FIXTURE_ORIGIN = 'https://tauri.localhost/'
FIXTURE = """(() => {
  const A='a'.repeat(32), B='b'.repeat(32), X='c'.repeat(32), Y='d'.repeat(32);
  const records=[{id:A,name:'Studio A',selected:true,authEpoch:2,userId:'fixture-a',cleanup:null,url:'http://fixture.invalid/a/'},
    {id:B,name:'Studio B',selected:true,authEpoch:4,userId:'fixture-b',cleanup:null,url:'https://fixture.invalid/b/'}];
  for(const s of records)Object.assign(s,{loginMode:'native',loginState:'verified',verifiedAt:1700000000000});
  const panes=[{paneId:X,serverId:A,authEpoch:2,slot:'left',ready:true,detached:false},{paneId:Y,serverId:B,authEpoch:4,slot:'right',ready:true,detached:false}];
  let revision=0, saved={version:1,windows:[],focusedPane:null}, ratio=50, proxy={mode:'direct'};
  const activeProxy={mode:'direct'};
  const prefs={language:'en',theme:'light',reduceMotion:false,shortcutMode:'standard',maxPanes:6,restoreLayout:true};
  let policyRevision=1;
  const overrides={[A]:{},[B]:{}}, defaults={...prefs,restoreSelected:false,background:false,status:true,messages:false,autoFollowActive:true,autoFollowUnread:true,notifyDone:true,cacheMessages:true,allowApprove:false};
  const inherited=new Set(['background','status','messages','autoFollowActive','autoFollowUnread','notifyDone','cacheMessages','allowApprove']);
  const choices={theme:['system','light','dark'],language:['system','zh-CN','en'],shortcutMode:['standard','disabled']};
  function policySnapshot(q){
    if(q.scope!=='global'&&(q.scope!=='server'||!Object.hasOwn(overrides,q.serverId)))throw Error('unexpected policy scope');
    const local=q.scope==='server';
    return {revision:policyRevision,scope:q.scope,serverId:q.serverId??null,blockedReasons:[],settings:Object.fromEntries(
      Object.entries(defaults).filter(([k])=>!local||inherited.has(k)).map(([k,parentValue])=>{
        const override=local?overrides[q.serverId][k]??null:null;
        return [k,{type:choices[k]?'choice':k==='maxPanes'?'integer':'boolean',...(choices[k]?{choices:choices[k]}:k==='maxPanes'?{min:1,max:6}:{}),
          scope:inherited.has(k)?'both':'globalOnly',value:override??parentValue,parentValue,override,source:override===null?'builtin':'server',active:override??(parentValue!==false),blockedReasons:[]}];
      }))};
  }
  let tabs=null, nextHandle=0;
  const readerPanes=new Map(), recent={[A]:new Map(),[B]:new Map()}, streaming={[A]:false,[B]:false};
  const changedTabs=()=>window.dispatchEvent(new Event('connector:tabs-changed'));
  window.showMainTabs=longName=>{records[1].name=longName;tabs=Array.from({length:6},(_,i)=>({...panes[i===5?1:0],paneId:String(i+1).repeat(32),mainTab:true,active:false}));changedTabs();};
  window.fixtureCalls=[];
  window.__TAURI__={core:{invoke:async(command,{request:q})=>{
    if(command!=='connector') throw Error('unexpected command');
    window.fixtureCalls.push(q.op);
    const ok=data=>({ok:true,data});
    switch(q.op){
      case 'edition':return ok({standalone:false});
      case 'list':return window.directoryUnavailable ? {ok:false,error:'registryUnavailable'} : ok(window.fixtureMismatch ? records.map(s=>s.id===B ? {...s,authEpoch:8} : s) : records);
      case 'panes':return ok(tabs??panes);
      case 'focusManager':if(tabs){tabs.forEach(p=>p.active=false);changedTabs();}return ok(null);
      case 'focusPane':if(!tabs?.some(p=>p.paneId===q.paneId))return {ok:false,error:'paneClosed'};window.dispatchEvent(new Event('blur'));tabs.forEach(p=>p.active=p.paneId===q.paneId);changedTabs();return ok(null);
      case 'closePane':{const i=tabs?.findIndex(p=>p.paneId===q.paneId)??-1;if(i<0)return {ok:false,error:'paneClosed'};const [removed]=tabs.splice(i,1);if(removed.active&&tabs.length)tabs[Math.min(i,tabs.length-1)].active=true;changedTabs();return ok(null);}
      case 'managerForeground':return ok(true);
      case 'downloads.list':return ok({items:window.fakeDownload?[window.fakeDownload]:[]});
      case 'downloads.cancel':if(q.id!==window.fakeDownload?.id)throw Error('wrong task');window.fakeDownload.status='canceled';return ok(null);
      case 'downloads.clear':if(window.fakeDownload?.status==='canceled')window.fakeDownload=null;return ok(null);
      case 'paneGeometry':return ok({ratio,focusedPane:null});
      case 'takeNotice':{const pending=window.fixtureNotice??null;window.fixtureNotice=null;return ok(pending);}
      case 'diagnostics.export':{
        if(window.holdDiagnostics)await new Promise(r=>window.finishDiagnostics=r);
        return ok({schema:1,version:'0.1.0',platform:'windows',architecture:'x86_64',capturedAt:1700000100,counts:{servers:2,selected:2,pendingCleanup:0,token:'exclude-me'},signedReleaseVerified:window.badDiagnostics ? true : null,path:'exclude-me',url:'https://private.invalid/'});
      }
      case 'network.inspect':
        if(q.url==='http://[fd00::1]/')await new Promise(r=>window.finishInspection=r);
        window.lastInspected=q.url;
        return ok({warnHttp:!['http://[fd00::1]/','http://192.168.1.2:8080/team/'].includes(q.url)});
      case 'network.get':return ok({proxy,activeProxy,restartRequired:JSON.stringify(proxy)!==JSON.stringify(activeProxy)});
      case 'network.set':proxy=q.proxy;window.lastProxyRequest=q;return ok({proxy,activeProxy,restartRequired:JSON.stringify(proxy)!==JSON.stringify(activeProxy)});
      case 'policy.get':return ok(policySnapshot(q));
      case 'policy.set':{
        if(q.scope!=='server'||q.serverId!==A||q.expectedRevision!==policyRevision||Object.keys(q.patch).length!==1||![null,true].includes(q.patch.background)) throw Error('unexpected policy write');
        window.lastPolicyRequest=q;
        if(q.patch.background===null)delete overrides[A].background;else overrides[A].background=true;
        ++policyRevision;return ok(policySnapshot(q));
      }
      case 'tile':ratio=q.ratio;return ok(null);
      case 'layout.get':return ok({revision,layout:saved,withheld:false});
      case 'layout.save':if(q.revision!==revision)return {ok:false,error:'layout_revision_conflict'}; saved=q.layout;return ok({revision:++revision,layout:saved,withheld:false});
      case 'service.status':return ok({authEpoch:records.find(s=>s.id===q.serverId).authEpoch,loginMode:'native',loginState:'verified',verifiedAt:1700000000000,verified:true,legacySocketConsent:streaming[q.serverId]});
      case 'reader.streaming':streaming[q.serverId]=q.allow;return ok({allowed:q.allow});
      case 'reader.recent':return ok({preparedUnread:['ready-now'],items:[...recent[q.serverId].values()]});
      case 'reader.forget':if(q.narratorId)recent[q.serverId].delete(q.narratorId);else recent[q.serverId].clear();return ok({forgotten:true});
      case 'reader.open':{const paneHandle=++nextHandle;readerPanes.set(paneHandle,{...q});window.lastReaderOpen=q;
        return ok({paneHandle,preview:{status:'firstSync'}});}
      case 'reader.view':case 'reader.preview':{
        const pane=readerPanes.get(q.paneHandle);if(pane?.narratorId!==q.narratorId||pane.serverId!==q.serverId)throw Error('wrong pane');
        const at=Math.floor(Date.now()/1000), local=q.op==='reader.preview';
        if(pane.manual&&!local){pane.manual=false;recent[q.serverId].set(q.narratorId,{narratorId:q.narratorId,lastViewedAt:at,trackingUntil:at+900});}
        return ok({status:local?'offline':'syncing',source:local?'cache':'online',gap:true,tracking:'untracked',confirmedAt:at,expiresAt:at+45,beforeSeq:null,anchorLost:false,
          rows:[{id:'r1',stream:q.narratorId,role:'user',seq:1,time:Date.now(),blocks:[{kind:'text',text:'Fixture note for Studio A'}]}]});
      }
      case 'reader.release':{
        const pane=readerPanes.get(q.paneHandle);if(pane?.narratorId!==q.narratorId||pane.serverId!==q.serverId)throw Error('wrong release');
        readerPanes.delete(q.paneHandle);return ok({released:true});
      }
      case 'inbox.list':return ok({locked:true,truncated:false,items:[]});
      default:return {ok:false,error:'operationNotAllowed'};
    }
  }}};
})();"""


# Reuse the regular policy and tab fixture. Only this variant exposes a native service controller.
STANDALONE = FIXTURE + """(() => {
  const invoke=window.__TAURI__.core.invoke;
  const service=window.service={phase:'missing',host:'127.0.0.1',port:7778,source:'github',installed:false,
    prerelease:false,pid:null,url:null,version:null,received:0,total:null,lanUrls:[],logs:[],error:null};
  const server={id:'a'.repeat(32),name:'NarraFork',authEpoch:1,selected:true,userId:null,cleanup:null};
  let pane=null;
  window.serviceRequests=[];
  Object.defineProperty(navigator,'clipboard',{value:{writeText:async text=>{window.copied=text;}}});
  window.__TAURI__.core.invoke=async (cmd,body)=>{
    const q=body.request;
    if(cmd!=='connector')throw Error('unexpected command');
    serviceRequests.push(q);
    const ok=data=>({ok:true,data:structuredClone(data)});
    const status=()=>ok({...service,root:'excluded-fixture-path'});
    switch(q.op){
      case 'edition':return ok({standalone:true});
      case 'list':return ok(window.registered?[{...server,url:window.registered}]:[]);
      case 'panes':return ok(pane?[pane]:[]);
      case 'hosted.status':{
        const result=window.statusFailed?{ok:false,error:'hostedControllerUnavailable'}:status();
        if(window.holdStatus)await new Promise(resolve=>window.releaseStatus=resolve);
        return result;
      }
      case 'hosted.install':Object.assign(service,{phase:'downloading',error:null,source:q.source,total:4096,received:1024});return status();
      case 'hosted.cancel':service.phase='missing';return status();
      case 'hosted.configure':Object.assign(service,{host:q.host,port:q.port,error:null});return status();
      case 'hosted.stop':case 'hosted.restart':pane=null;service.phase='stopping';return status();
      case 'hosted.start':service.phase='verifying';return status();
      case 'open':pane={paneId:'c'.repeat(32),serverId:q.serverId,authEpoch:1,slot:'left',ready:true,mainTab:true,active:true};return ok(null);
      case 'focusManager':if(pane)pane.active=false;return ok(null);
      default:return invoke(cmd,body);
    }
  };
})();"""


def check_width(page):
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    for item in page.locator('button:visible, input:visible, select:visible').all():
        box = item.bounding_box()
        assert box is None or box['x'] + box['width'] <= page.viewport_size['width'] + 1


def open_settings(page, category):
    page.locator('#mobile-settings' if page.viewport_size['width'] <= 752 else '#nav-settings').click()
    # Narrow screens may reopen the previously selected detail rather than the category list.
    if page.locator('#settings-back').is_visible():
        page.locator('#settings-back').click()
    page.locator(f'[data-setting-category="{category}"]').click()


def capture(page, output, name):
    if output is not None:
        page.screenshot(path=output / (name + '.png'), animations='disabled')


def preview(browser, output):
    context = browser.new_context(locale='zh-CN', viewport={'width': 1180, 'height': 780}, reduced_motion='reduce')
    page = context.new_page()
    bad = []
    page.on('pageerror', lambda e: bad.append(str(e)))
    page.on('request', lambda r: bad.append('unexpected transport') if urlsplit(r.url).scheme not in ('file', 'data') else None)
    page.goto((UI/'index.html').as_uri())
    expect(page.locator('#host-label')).to_have_text('浏览器预览')
    expect(page.get_by_role('button', name='管理布局', exact=True)).to_have_count(1)
    expect(page.locator('.rail-server')).to_have_count(0)
    check_width(page)
    capture(page, output, 'preview-desktop')
    open_settings(page, 'about')
    page.locator('#diagnostics-export').click()
    expect(page.locator('dialog')).to_contain_text('浏览器预览无法读取本机诊断摘要')
    expect(page.locator('#diagnostics-json')).to_have_count(0)
    expect(page.locator('#diagnostics-copy')).to_have_count(0)
    page.locator('#diagnostics-close').click()
    page.locator('#nav-servers').click()
    page.locator('#add-server').click()
    expect(page.locator('#server-url')).to_be_focused()
    page.locator('#server-url').fill('https://fixture.invalid/a/?test=query')
    page.locator('dialog button[type=submit]').click()
    expect(page.locator('dialog [role=alert]')).to_contain_text('不含凭据')
    page.locator('#server-url').fill('https://fixture.invalid/a/')
    page.locator('dialog button[type=submit]').click()
    expect(page.locator('dialog [role=alert]')).to_contain_text('未保存或连接')
    page.locator('#server-url').fill('http://fixture.invalid/a/')
    expect(page.locator('#server-http-warning')).to_contain_text('未加密，仅用于可信网络')
    page.locator('dialog button[type=submit]').click()
    expect(page.locator('dialog [role=alert]')).to_contain_text('未保存或连接')
    page.keyboard.press('Escape')
    expect(page.locator('#add-server')).to_be_focused()
    page.set_viewport_size({'width': 390, 'height': 844})
    expect(page.locator('#rail')).not_to_be_visible()
    expect(page.locator('#mobile-nav')).to_be_visible()
    expect(page.locator('main')).to_be_visible()
    check_width(page)
    capture(page, output, 'preview-phone')
    open_settings(page, 'appearance')
    page.select_option('#pref-language', 'en')
    page.get_by_label('Dark', exact=True).check()
    page.locator('#pref-reduceMotion').check()
    expect(page.locator('html')).to_have_attribute('lang', 'en')
    expect(page.locator('html')).to_have_attribute('data-theme', 'dark')
    check_width(page)
    capture(page, output, 'preview-phone-appearance')
    page.reload()
    expect(page.locator('html')).to_have_attribute('data-theme', 'dark')
    expect(page.locator('.rail-server')).to_have_count(0)
    assert not bad, bad
    context.close()


def diagnostics_fixture(page, output):
    open_settings(page, 'about')
    assert not page.evaluate("fixtureCalls.includes('diagnostics.export')")
    # The clipboard double records only to this isolated test document; never touch the OS clipboard.
    page.evaluate("Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async value=>{if(window.denyCopy)throw Error();window.copied=value;}}})")
    page.locator('#diagnostics-export').click()
    expect(page.locator('dialog')).to_contain_text('Not verified')
    assert page.evaluate("fixtureCalls.filter(op=>op==='diagnostics.export').length===1 && window.copied===undefined")
    capture(page, output, 'synthetic-diagnostics')
    page.locator('#diagnostics-copy').click()
    expect(page.locator('.diagnostic-message')).to_have_text('Summary copied.')
    assert page.evaluate('JSON.parse(window.copied)') == {
        'schema': 1, 'version': '0.1.0', 'platform': 'windows', 'architecture': 'x86_64', 'capturedAt': 1700000100,
        'counts': {'servers': 2, 'selected': 2, 'pendingCleanup': 0}, 'signedReleaseVerified': None}
    page.evaluate('window.denyCopy=true')
    page.locator('#diagnostics-copy').click()
    expect(page.locator('.diagnostic-message')).to_contain_text('selected for manual copying')
    expect(page.locator('#diagnostics-json')).to_be_focused()
    assert page.locator('#diagnostics-json').evaluate('e=>e.selectionStart===0 && e.selectionEnd===e.value.length && e.value===window.copied')
    page.keyboard.press('Escape')
    expect(page.locator('#diagnostics-export')).to_be_focused()
    page.evaluate('window.badDiagnostics=true')
    page.locator('#diagnostics-export').click()
    expect(page.locator('dialog')).to_contain_text('unrecognized data')
    expect(page.locator('#diagnostics-copy')).to_have_count(0)
    page.locator('#diagnostics-close').click()
    page.evaluate('window.badDiagnostics=false;window.holdDiagnostics=true')
    page.locator('#diagnostics-export').click()
    page.wait_for_function("typeof window.finishDiagnostics==='function'")
    page.locator('#diagnostics-close').click()
    page.locator('#nav-home').click()
    page.locator('#add-server').click()
    page.evaluate('window.finishDiagnostics();window.holdDiagnostics=false')
    expect(page.locator('#dialog-title')).to_have_text('Add server')
    expect(page.locator('#diagnostics-json')).to_have_count(0)
    page.locator('#dialog-cancel').click()


def network_fixture(page, output):
    open_settings(page, 'network')
    expect(page.locator('#network-mode')).to_have_value('direct')
    expect(page.locator('#network-host')).to_be_disabled()
    page.get_by_label('Connection mode', exact=True).select_option('http')
    page.get_by_label('Proxy host', exact=True).fill('proxy.example.org')
    page.get_by_label('Port', exact=True).fill('8080')
    page.get_by_label('Port', exact=True).press('Enter')
    expect(page.locator('#network-status')).to_contain_text('Restart the app')
    expect(page.locator('#network-save')).to_be_focused()
    assert page.evaluate('window.lastProxyRequest') == {'op': 'network.set', 'proxy': {'mode': 'http', 'host': 'proxy.example.org', 'port': 8080}}
    expect(page.locator('.group-form .facts dd')).to_have_text(['Direct', 'HTTP · proxy.example.org:8080'])
    check_width(page)
    capture(page, output, 'synthetic-network')
    page.set_viewport_size({'width': 360, 'height': 740})
    check_width(page)
    capture(page, output, 'synthetic-network-phone')
    page.set_viewport_size({'width': 1180, 'height': 780})
    page.get_by_label('Connection mode', exact=True).select_option('direct')
    page.locator('#network-save').click()
    expect(page.locator('#network-status')).to_contain_text('saved configuration is active')
    assert page.evaluate('window.lastProxyRequest') == {'op': 'network.set', 'proxy': {'mode': 'direct'}}


def settings_fixture(page, output):
    page.locator('#nav-home').click()
    expect(page.locator('#page-title')).to_have_text('Workbench')
    page.locator('#filter').fill('fixture.invalid/b/')
    expect(page.locator('.server-table tbody tr')).to_have_count(1)
    expect(page.locator('.server-table tbody tr')).to_contain_text('Studio B')
    page.locator('#filter').press('Escape')
    expect(page.locator('.server-table tbody tr')).to_have_count(2)
    page.get_by_role('button', name='Settings for Studio A').click()
    page.locator('[data-setting-category="sync"]').click()
    expect(page.get_by_role('combobox', name='Allow background sync', exact=True)).to_be_visible()
    expect(page.get_by_role('button', name='Edit Allow background sync')).to_have_count(0)
    expect(page.get_by_role('button', name='Save', exact=True)).to_have_count(0)
    expect(page.locator('#network-mode')).to_have_count(0)
    capture(page, output, 'synthetic-instance-settings')
    page.get_by_role('combobox', name='Allow background sync', exact=True).select_option('true')
    page.wait_for_function("window.lastPolicyRequest?.patch?.background === true")
    assert page.evaluate('lastPolicyRequest') == {'op': 'policy.set', 'scope': 'server', 'serverId': 'a'*32, 'expectedRevision': 1, 'patch': {'background': True}}
    expect(page.get_by_text('Effective value: On', exact=True).first).to_be_visible()
    page.locator('#nav-servers').click()
    page.get_by_role('button', name='Settings for Studio B').click()
    page.locator('[data-setting-category="sync"]').click()
    expect(page.get_by_text('Effective value: Off', exact=True).first).to_be_visible()
    page.locator('#nav-servers').click()
    page.get_by_role('button', name='Settings for Studio A').click()
    page.locator('[data-setting-category="sync"]').click()
    page.get_by_role('combobox', name='Allow background sync', exact=True).select_option('')
    page.wait_for_function("window.lastPolicyRequest?.patch?.background === null")
    assert page.evaluate('lastPolicyRequest.expectedRevision') == 2
    check_width(page)


def settings_search_fixture(page, output):
    """Read-only results, narrow back-focus and reduced-motion gate on the same native fixture."""
    page.set_viewport_size({'width': 1180, 'height': 780})
    page.locator('#nav-servers').click()
    page.get_by_role('button', name='Settings for Studio A').click()
    search = page.locator('#settings-search')
    writes = page.evaluate("fixtureCalls.filter(op=>op==='policy.set').length")
    search.fill('cacheMessages')
    result = page.locator('[data-setting-result="cacheMessages"]')
    expect(result).to_be_visible()
    result.click()
    expect(page.locator('[data-setting-category="storage"]')).to_have_attribute('aria-current', 'page')
    expect(page.get_by_role('combobox', name='Cache message bodies', exact=True)).to_be_focused()
    assert page.evaluate("fixtureCalls.filter(op=>op==='policy.set').length") == writes
    page.set_viewport_size({'width': 360, 'height': 740})
    page.locator('#settings-back').click()
    expect(search).to_have_value('cacheMessages')
    expect(result).to_be_focused()
    expect(page.locator('.settings-detail')).not_to_be_visible()
    page.emulate_media(reduced_motion='reduce')
    result.click()
    expect(page.locator('.settings-detail')).to_be_visible()
    assert page.locator('.settings-detail').evaluate('e=>getComputedStyle(e).animationName') == 'none'
    check_width(page)
    capture(page, output, 'synthetic-settings-readonly-search')
    page.locator('#settings-back').click()
    search.fill('not-an-available-setting')
    expect(page.locator('.settings-directory')).to_contain_text('No available settings match in this scope.')
    expect(page.locator('[data-setting-result]')).to_have_count(0)
    assert page.evaluate("fixtureCalls.filter(op=>op==='policy.set').length") == writes
    search.fill('')
    page.emulate_media(reduced_motion='no-preference')
    page.set_viewport_size({'width': 1180, 'height': 780})


def desktop_tabs_fixture(page, output):
    long_name = 'Studio B: ' + 'Server environment ' * 3 + 'final'
    page.set_viewport_size({'width': 480, 'height': 620})
    page.evaluate('name=>window.showMainTabs(name)', long_name)
    strip = page.locator('#desktop-tabs')
    tabs = strip.get_by_role('tab')
    manager = strip.get_by_role('tab', name='Manager', exact=True)
    server = strip.get_by_role('tab', name=long_name, exact=True)
    scroller = strip.locator('.desktop-tab-scroll')
    expect(tabs).to_have_count(7)
    expect(manager).to_have_attribute('aria-selected', 'true')
    assert strip.bounding_box()['height'] == 44
    assert scroller.evaluate('e=>e.scrollWidth>e.clientWidth')
    left = manager.bounding_box()['x']
    manager.press('End')
    expect(server).to_be_focused()
    expect(manager).to_have_attribute('aria-selected', 'true')
    assert scroller.evaluate('e=>e.scrollLeft>0')
    assert manager.bounding_box()['x'] == left
    assert server.locator('.desktop-tab-name').evaluate('e=>e.scrollWidth>e.clientWidth')
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    capture(page, output, 'synthetic-tabs-narrow')
    server.press('Enter')
    expect(server).to_have_attribute('aria-selected', 'true')
    expect(page.locator('.shell')).not_to_be_visible()
    expect(manager).to_be_visible()
    # Simulate minimizing/restoring the document without changing the native selection.
    page.evaluate("""() => {
      Object.defineProperty(document,'hidden',{configurable:true,value:true});
      document.dispatchEvent(new Event('visibilitychange'));
      window.dispatchEvent(new PageTransitionEvent('pagehide',{persisted:true}));
    }""")
    expect(tabs).to_have_count(7)
    expect(server).to_have_attribute('aria-selected', 'true')
    reads = page.evaluate("fixtureCalls.filter(op=>op==='panes').length")
    page.evaluate("delete document.hidden;document.dispatchEvent(new Event('visibilitychange'))")
    page.wait_for_function("before=>fixtureCalls.filter(op=>op==='panes').length>before", arg=reads)
    expect(server).to_have_attribute('aria-selected', 'true')
    manager.click()
    expect(manager).to_have_attribute('aria-selected', 'true')
    expect(page.locator('#page-title')).to_have_text('Studio A')
    first = strip.get_by_role('tab', name='Studio A', exact=True)
    first.click()
    expect(first).to_have_attribute('aria-selected', 'true')
    strip.get_by_role('button', name='Close current tab').click()
    expect(tabs).to_have_count(6)
    expect(strip.locator('[data-tab-key="' + '2' * 32 + '"]')).to_have_attribute('aria-selected', 'true')


def fixture_page(browser, script):
    context = browser.new_context(locale='en-US', viewport={'width': 1180, 'height': 780})
    context.add_init_script(script)
    bad = []
    def serve(route):
        url = urlsplit(route.request.url)
        if url.netloc == 'tauri.localhost' and not url.query:
            path = (UI / url.path.lstrip('/')).resolve()
            if path.is_relative_to(UI) and path.is_file() and path.suffix in {'.js', '.html', '.css', '.svg'}:
                route.fulfill(path=str(path)); return
        bad.append('unexpected request'); route.abort()
    context.route('**/*', serve)
    page = context.new_page()
    page.on('pageerror', lambda e: bad.append(str(e)))
    page.goto(FIXTURE_ORIGIN + 'index.html')
    return context, page, bad


def management_fixture(browser, output):
    context, page, bad = fixture_page(browser, FIXTURE)
    expect(page.locator('html')).to_have_attribute('data-edition', 'standard')
    expect(page.locator('.hosted-service')).to_have_count(0)
    expect(page.locator('.rail-server')).to_have_count(2)
    expect(page.locator('.slot.left')).to_contain_text('fixture-a')
    expect(page.locator('.slot.right')).to_contain_text('https://fixture.invalid/b/')
    assert set(page.evaluate('fixtureCalls')) == {'edition', 'list', 'panes', 'paneGeometry', 'policy.get', 'takeNotice'}
    capture(page, output, 'synthetic-pair')
    page.locator('#add-server').click()
    draft, warning = page.locator('#server-url'), page.locator('#server-http-warning')
    draft.fill('http://192.168.1.2:8080/team/')
    page.wait_for_function("window.lastInspected==='http://192.168.1.2:8080/team/'")
    expect(warning).to_be_hidden()
    draft.fill('http://[fd00::1]/')
    page.wait_for_function("typeof window.finishInspection==='function'")
    draft.fill('http://localhost.example/')
    expect(warning).to_be_visible()
    page.evaluate('window.finishInspection()')
    page.wait_for_function("window.lastInspected==='http://[fd00::1]/'")
    expect(warning).to_be_visible()
    draft.fill('https://fixture.invalid/')
    expect(warning).to_be_hidden()
    page.locator('#dialog-cancel').click()
    page.evaluate("window.fakeDownload={id:'e'.repeat(32),serverId:'a'.repeat(32),name:'notes.pdf',kind:'blob',status:'receiving',received:3072,total:null}")
    page.locator('#downloads-top').click()
    expect(page.locator('#page-title')).to_have_text('Download center')
    expect(page.locator('.download-meta')).to_contain_text('Studio A')
    expect(page.locator('.download-progress')).to_be_visible()
    assert page.locator('.download-progress').get_attribute('value') is None
    page.get_by_role('button',name='Cancel download：notes.pdf').click()
    expect(page.locator('.download-state')).to_have_text('Canceled')
    page.get_by_role('button',name='Clear finished records').click()
    expect(page.locator('.download-ledger')).to_contain_text('No downloads yet.')
    assert page.evaluate("fixtureCalls.filter(x=>x==='downloads.cancel').length") == 1
    diagnostics_fixture(page, output)
    settings_fixture(page, output)
    settings_search_fixture(page, output)
    network_fixture(page, output)
    page.locator('#nav-layout').click()
    page.get_by_role('button', name='Apply split ratio 2:1').click()
    expect(page.locator('.ratio-box output')).to_contain_text('67%')
    page.evaluate('window.fixtureMismatch=true')
    page.get_by_role('button', name='Refresh status').click()
    expect(page.locator('.slot.right')).to_contain_text('Unknown server')
    expect(page.locator('.slot.right')).not_to_contain_text('fixture-b')
    expect(page.locator('.pane-row')).to_have_count(2)
    expect(page.get_by_role('button', name='Save current layout')).to_be_disabled()
    page.evaluate('window.directoryUnavailable=true')
    page.get_by_role('button', name='Refresh status').click()
    expect(page.locator('#status-count')).to_have_text('Directory unavailable · 2 live panes')
    expect(page.locator('.slot.left')).to_contain_text('Unknown server')
    expect(page.get_by_role('button', name='Save current layout')).to_be_disabled()
    page.evaluate('window.fixtureMismatch=window.directoryUnavailable=false')
    page.get_by_role('button', name='Refresh status').click()
    expect(page.locator('.slot.left')).to_contain_text('fixture-a')
    page.locator('.rail-server').filter(has_text='Studio A').click()
    expect(page.locator('#page-body')).to_contain_text('HTTP service: unencrypted; use only on trusted networks.')
    page.locator('#tabs button').filter(has_text='Reader').click()
    expect(page.get_by_role('button', name='ready-now')).to_be_visible()
    assert 'reader.open' not in page.evaluate('fixtureCalls')
    page.get_by_label('Narrator ID').fill('demo')
    page.get_by_role('button',name='Read latest page').click()
    expect(page.locator('.reader-list')).to_contain_text('Fixture note for Studio A')
    expect(page.locator('.reader-recent')).to_contain_text('demo')
    assert page.evaluate('lastReaderOpen') == {'op': 'reader.open', 'serverId': 'a'*32, 'narratorId': 'demo', 'manual': True}
    page.get_by_role('button', name='Preview local cache').click()
    expect(page.locator('#page-body .tag')).to_contain_text('Cached · offline')
    assert page.evaluate("fixtureCalls.filter(x=>x==='reader.open').length") == 1
    expect(page.get_by_text('Legacy WebSocket puts a sign-in credential in the URL query.', exact=False)).to_be_visible()
    assert 'reader.streaming' not in page.evaluate('fixtureCalls')
    page.get_by_role('button', name='Allow legacy streaming').click()
    expect(page.get_by_role('button', name='Revoke legacy streaming consent')).to_be_enabled()
    # Focus can move into a native child without concealing or rebuilding the manager.
    page.evaluate("window.dispatchEvent(new Event('blur'))")
    expect(page.locator('.rail-server')).to_have_count(2)
    expect(page.locator('.reader-list')).to_contain_text('Fixture note for Studio A')
    assert not page.evaluate("fixtureCalls.includes('reader.release')")
    page.evaluate("window.dispatchEvent(new Event('focus'))")
    expect(page.get_by_label('Narrator ID')).to_have_value('demo')
    page.locator('.rail-server').filter(has_text='Studio B').click()
    expect(page.locator('#page-title')).to_have_text('Studio B')
    expect(page.locator('body')).not_to_contain_text('Fixture note for Studio A')
    assert page.evaluate("fixtureCalls.includes('reader.release')")
    # Stale or non-narrator activation cannot reveal a private reader.
    page.evaluate("window.fixtureNotice={serverId:'a'.repeat(32),authEpoch:9,status:'inbox'}")
    page.get_by_role('button', name='Refresh status').click()
    page.wait_for_function('window.fixtureNotice===null')
    expect(page.locator('#page-title')).to_have_text('Studio B')
    page.evaluate("window.fixtureNotice={serverId:'a'.repeat(32),authEpoch:2,status:'open',targetKind:'room',targetId:'https://unused.invalid/'}")
    page.get_by_role('button', name='Refresh status').click()
    expect(page.locator('#page-title')).to_have_text('Studio A')
    expect(page.locator('#tabs [aria-current=page]')).to_have_text('Inbox')
    expect(page.locator('#page-body')).to_contain_text('Inbox locked')
    page.evaluate("window.fixtureNotice={serverId:'a'.repeat(32),authEpoch:2,status:'open',targetKind:'narrator',targetId:'from_notice'}")
    page.evaluate("window.dispatchEvent(new Event('connector:notice-ready'))")
    expect(page.locator('#tabs [aria-current=page]')).to_have_text('Reader')
    expect(page.get_by_label('Narrator ID')).to_have_value('from_notice')
    expect(page.locator('.reader-list')).to_contain_text('Fixture note for Studio A')
    assert page.evaluate('lastReaderOpen') == {'op':'reader.open','serverId':'a'*32,'narratorId':'from_notice','manual':True}
    page.evaluate("window.dispatchEvent(new Event('connector:reader-inactive'))")
    expect(page.locator('.reader-list')).to_have_count(0)
    page.evaluate("window.dispatchEvent(new Event('focus'))")
    expect(page.locator('.reader-list')).to_contain_text('Fixture note for Studio A')
    assert page.evaluate('lastReaderOpen.manual') is False
    page.set_viewport_size({'width': 360, 'height': 740})
    expect(page.locator('#rail')).not_to_be_visible()
    expect(page.locator('main')).to_be_visible()
    check_width(page)
    assert not set(page.evaluate('fixtureCalls')).intersection({'open', 'logout', 'remove', 'cleaned', 'connect', 'nativeLogin'})
    desktop_tabs_fixture(page, output)
    assert not page.evaluate("fixtureCalls.some(op=>op.startsWith('hosted.'))")
    assert not bad, bad
    context.close()


def standalone_fixture(browser, output):
    context, page, bad = fixture_page(browser, STANDALONE + 'window.holdStatus=true;')
    # Native tabs can change before the first status reply. The first complete draw must still happen.
    page.wait_for_function('!!window.releaseStatus')
    page.evaluate("window.holdStatus=false;window.dispatchEvent(new Event('connector:tabs-changed'));releaseStatus();delete window.releaseStatus")
    phase = page.locator('#hosted-phase')
    reload = page.get_by_role('button', name='Refresh service status', exact=True)
    host, port = page.locator('#hosted-host'), page.locator('#hosted-port')
    save, launch = page.locator('#hosted-configure'), page.locator('#hosted-open')
    source, install = page.locator('#hosted-source'), page.locator('#hosted-install')
    expect(page.locator('html')).to_have_attribute('data-edition', 'standalone')
    expect(phase).to_have_text('Not installed')
    expect(page.locator('.hosted-install')).to_contain_text('folder selected during setup')
    expect(host).to_have_value('127.0.0.1')
    expect(port).to_have_value('7778')
    expect(source).to_have_value('github')
    expect(launch).to_be_disabled()
    expect(page.locator('#add-server, #nav-home, .server-table')).to_have_count(0)
    page.keyboard.press('Alt+Shift+n')
    expect(page.locator('dialog')).not_to_be_visible()
    capture(page, output, 'standalone-first-use')
    port.fill('1023')
    save.click()
    expect(page.locator('.hosted-configure [role=alert]')).to_be_visible()
    assert not page.evaluate("serviceRequests.some(q=>q.op==='hosted.configure')")
    host.fill('0.0.0.0')
    port.fill('7779')
    source.select_option('official')
    page.evaluate("Object.assign(service,{phase:'error',error:'hostedStorageUnavailable'})")
    page.get_by_role('button', name='Refresh status', exact=True).click()
    expect(page.locator('#hosted-error')).to_contain_text('Cannot read or write service data')
    expect(source).to_have_value('official')
    expect(host).to_have_value('0.0.0.0')
    expect(port).to_have_value('7779')
    page.evaluate('window.holdStatus=true')
    reload.click()
    page.wait_for_function('!!window.releaseStatus')
    save.click()
    page.evaluate('window.holdStatus=false')
    expect(page.locator('.hosted-service .facts')).to_contain_text('0.0.0.0:7779')
    expect(source).to_have_value('official')
    install.click()
    expect(phase).to_have_text('Downloading')
    progress = page.locator('#hosted-progress')
    expect(progress).to_have_attribute('value', '1024')
    expect(install).to_be_disabled()
    # The obsolete read must neither block new progress polls nor overwrite their result.
    page.evaluate('service.received=2048')
    expect(progress).to_have_attribute('value', '2048')
    page.evaluate('releaseStatus()')
    expect(phase).to_have_text('Downloading')
    page.locator('#hosted-cancel').click()
    expect(phase).to_have_text('Not installed')
    install.click()
    page.evaluate("Object.assign(service,{phase:'error',error:'bootstrapSourceUnavailable'})")
    reload.click()
    expect(page.locator('#hosted-error')).to_contain_text('Select another source explicitly')
    expect(source).to_have_value('official')
    source.select_option('github')
    install.click()
    page.evaluate("Object.assign(service,{phase:'verifying',received:4096})")
    expect(phase).to_have_text('Verifying')  # automatic polling
    page.evaluate("Object.assign(service,{phase:'starting',installed:true,version:'1.0.0-beta.1',prerelease:true,pid:50})")
    reload.click()
    expect(page.locator('.hosted-install')).not_to_be_visible()
    expect(launch).to_be_disabled()
    page.evaluate("""() => {
      window.registered='http://127.0.0.1:7779/';
      Object.assign(service,{phase:'running',port:7780,url:'http://127.0.0.1:7780/',lanUrls:['http://192.168.1.7:7780/']});
    }""")
    reload.click()
    expect(port).to_have_value('7780')
    expect(page.locator('.hosted-service .facts')).to_contain_text('beta/prerelease')
    expect(launch).to_be_disabled()
    # A manual refresh must reconcile the registry even if the process state hasn't changed.
    page.evaluate('registered=service.url')
    reads = page.evaluate("serviceRequests.filter(q=>q.op==='list').length")
    reload.click()
    assert page.evaluate("serviceRequests.filter(q=>q.op==='list').length") > reads
    expect(launch).to_be_enabled()
    page.get_by_role('button', name='Copy Local network URL').click()
    assert page.evaluate('window.copied') == 'http://192.168.1.7:7780/'
    expect(page.locator('body')).not_to_contain_text('excluded-fixture-path')
    page.set_viewport_size({'width': 390, 'height': 800})
    check_width(page)
    page.set_viewport_size({'width': 1180, 'height': 780})
    capture(page, output, 'standalone-running')
    page.evaluate('window.statusFailed=true')
    reload.click()
    expect(phase).to_have_text('Status unavailable')
    expect(launch).to_be_disabled()
    page.evaluate('window.statusFailed=false')
    reload.click()
    expect(launch).to_be_enabled()
    launch.click()
    manager = page.get_by_role('tab', name='Manager', exact=True)
    expect(manager).to_have_attribute('aria-selected', 'false')
    page.evaluate("service.logs=['resumed service']")
    manager.click()
    expect(manager).to_have_attribute('aria-selected', 'true')
    expect(page.locator('#hosted-logs')).to_have_text('resumed service', timeout=1500)
    expect(page.locator('.slot.main .pane-row')).to_have_count(1)
    expect(page.locator('.slot.main')).to_contain_text('127.0.0.1:7780')
    port.fill('7800')
    expect(save).to_be_disabled()
    page.locator('#hosted-restart').click()
    page.locator('#dialog-cancel').click()
    assert not page.evaluate("serviceRequests.some(q=>q.op==='hosted.restart')")
    page.locator('#hosted-restart').click()
    page.get_by_role('button', name='Confirm', exact=True).click()
    expect(phase).to_have_text('Stopping')
    expect(page.locator('.slot.main .pane-row')).to_have_count(0)
    page.evaluate("Object.assign(service,{phase:'reconnecting',pid:51})")
    reload.click()
    expect(launch).to_be_disabled()
    expect(port).to_have_value('7800')
    page.evaluate("Object.assign(service,{phase:'running',port:7781,url:'http://127.0.0.1:7781/',lanUrls:[]});registered=service.url")
    reload.click()
    expect(launch).to_be_enabled()
    expect(page.locator('.hosted-url-row input')).to_have_value('http://127.0.0.1:7781/')
    page.locator('#hosted-stop').click()
    page.evaluate("Object.assign(service,{phase:'stopped',pid:null,url:null})")
    reload.click()
    expect(save).to_be_enabled()
    save.click()
    page.locator('#hosted-start').click()
    expect(phase).to_have_text('Verifying')
    assert page.evaluate("serviceRequests.filter(q=>q.op==='hosted.install').map(q=>q.source)") == ['official','official','github']
    assert page.evaluate("serviceRequests.filter(q=>q.op==='hosted.configure').map(q=>[q.host,q.port])") == [['0.0.0.0',7779],['0.0.0.0',7800]]
    assert page.evaluate("serviceRequests.filter(q=>q.op==='open')") == [{'op':'open','serverId':'a'*32}]
    open_settings(page, 'network')
    expect(page.locator('.settings-detail')).to_contain_text('direct local connection')
    expect(page.locator('#settings-device-scope, #settings-instance-scope, #network-mode, [data-setting-key="restoreSelected"]')).to_have_count(0)
    assert page.evaluate("serviceRequests.filter(q=>q.op.startsWith('policy.')).every(q=>q.scope==='global' && !q.serverId)")
    assert not set(page.evaluate('serviceRequests.map(q=>q.op)')).intersection({'network.get','network.set','add','connect','disconnect','remove','rename'})
    assert not bad, bad
    context.close()


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument('--channel', default='msedge' if os.name == 'nt' else 'chromium')
    args.add_argument('--screenshots', type=Path, help='Existing temporary directory; contains only synthetic data')
    opts = args.parse_args()
    if opts.screenshots is not None and not opts.screenshots.is_dir():
        args.error('screenshot directory must already exist')
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel=opts.channel, headless=True)
        try:
            preview(browser, opts.screenshots)
            management_fixture(browser, opts.screenshots)
            standalone_fixture(browser, opts.screenshots)
            print(f'{opts.channel} {browser.version}: offline preview, standard and standalone management checks passed; no external requests')
        finally:
            browser.close()


if __name__ == '__main__':
    main()
