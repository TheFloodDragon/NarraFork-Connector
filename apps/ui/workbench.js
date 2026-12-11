(() => {
  'use strict';
  const M = globalThis.NFModel, invoke = M.trustedInvoke(window), call = M.client(invoke), native = Boolean(invoke);
  const $ = id => document.getElementById(id), el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className=cls; if (text != null) e.textContent=text; return e; };
  const icon = name => { const i = el('img','icon'); i.src=`icons/${name}.svg`; i.alt=''; i.draggable=false; return i; };
  const previewKey='nf.connector.preview.appearance.v1';
  let prefs=M.appearance({}), language='en';
  if (!native) { try { prefs=M.appearance(JSON.parse(localStorage.getItem(previewKey) || '{}')); } catch { /* File previews may reject storage. */ } }
  const state={screen:'servers', tab:'details', selected:null, servers:[], panes:[], query:'', masked:false, known:false, panesKnown:false, loadError:null, paneError:null, ratio:50, focus:null, view:0, load:0, disposers:[]};
  let announcement, redrawQueued=false, actionBusy=false, dialogResolve=null, dialogOrigin=null, modalEpoch=0;
  const t=(zh,en)=>language === 'zh-CN' ? zh : en;
  function applyPrefs(v) {
    prefs=M.appearance(v); language=M.lang(prefs.language,navigator.language);
    const h=document.documentElement; h.lang=language; h.dataset.theme=prefs.theme; h.dataset.reduce=String(prefs.reduceMotion);
  }
  applyPrefs(prefs);
  const selected=()=>state.servers.find(s=>s.id===state.selected) || null;
  const tabs={details:['概览','Overview'],reader:['只读记录','Reader'],inbox:['收件箱','Inbox'],assets:['公共资源','Assets'],settings:['此 NF 的设置','NF settings']};
  const pages={servers:['连接管理','Connection manager'],layout:['窗口布局','Window layout'],downloads:['下载中心','Download center'],settings:['全局设置','Device settings'],appearance:['外观与键盘','Appearance and keyboard']};
  let keyBindings = {...globalThis.NFShortcuts?.defaults};
  const nameOf=x=>t(...x), preview=()=>t('浏览器预览','Browser preview');
  const messages={
    preview:['请在桌面连接器中完成此操作。','Open the desktop connector to do this.'],
    invalidMount:['请输入完整的 HTTP 或 HTTPS 挂载地址，不含凭据、查询、片段或路径跳转。','Enter a full HTTP or HTTPS mount without credentials, a query, fragment or path traversal.'],
    invalidEndpoint:['核心未接受此挂载地址。请检查 HTTP/HTTPS、主机和挂载路径。','The connector rejected this mount. Check the HTTP/HTTPS scheme, host and path.'],
    invalidProxy:['代理配置无效。请检查方式、主机、端口和凭据。','Invalid proxy configuration. Check the mode, host, port and credentials.'],
    proxyCredentialsUnavailable:['无法使用系统存储中的代理凭据。请检查系统凭据存储后重试。','The system credential store could not provide the proxy credentials. Check the credential store and try again.'],
    browserProxyCredentialsUnsupported:['原站窗格的代理认证需要使用 HTTP 代理。','Proxy sign-in for original-site panes requires an HTTP proxy.'],
    proxyOriginConflict:['站点与认证代理使用同一来源。请在网络设置中填写独立的代理地址。','The site and authenticated proxy share an origin. Use a separate proxy address in network settings.'],
    invalidName:['显示名称须为 1 到 96 个字符，且不能包含控制字符。','Use a name of 1 to 96 characters without control characters.'],
    shortcutConflict:['此组合键已被另一项操作使用。请先解除冲突的绑定。','This shortcut is already used. Change the conflicting binding first.'],
    paneLimit:['已达本机活窗上限。请先关闭不需要的窗格。','The live-pane limit has been reached. Close an unused pane first.'],
    paneClosed:['这个窗格已关闭。请刷新窗格列表。','That pane has closed. Refresh the pane list.'],
    slotOccupied:['此栏已有窗格。请先将原窗格分离后再移入。','The group is occupied. Detach its pane before moving another here.'],
    workspaceNotEmpty:['恢复前请先处理已打开的窗格及其未保存输入。','Review open panes and their unsaved inputs before restoring.'],
    unsupportedLayoutShape:['此宿主不能还原这类分割布局，原布局已保留。','This host cannot restore that split layout. The saved layout was kept.'],
    unsupportedLayoutRoute:['此宿主不能还原该路由，原布局已保留。','This host cannot restore that route. The saved layout was kept.'],
    paneNotReady:['等待所有窗格就绪，或关闭加载失败的窗格后再保存。','Wait for all panes to be ready or close failed panes before saving.'],
    deviceLocked:['设备已锁定，私有内容已隐藏。','This device is locked. Private content is hidden.'],
    notSelected:['请先选择连接此服务器。','Select this server for connection first.'],
    unknownServer:['该服务器已移除，请刷新列表。','That server has been removed. Refresh the list.'],
    unverified_layout_context:['需要重新验证每台服务器的当前账号才能保存布局。','Verify the current account on each server before saving its layout.'],
    layout_withheld:['部分账号尚未验证，不能覆盖已有布局。','Some accounts are unverified; the saved layout cannot be replaced.'],
    layout_revision_conflict:['布局已变化。请刷新后重新查看。','The layout has changed. Refresh to review it again.'],
    operationNotAllowed:['此版本的原生宿主尚未提供该操作。','This operation is not available in this native host.'],
    nativeGestureRequired:['需要从原生窗口发起此操作。','Start this action from the native window.'],
    identityModeConflict:['本站正使用另一种登录方式。继续使用当前方式，或先明确退出账号再切换。','This site is using a different sign-in method. Keep that method, or explicitly sign out before switching.'],
    invalidCoreReply:['宿主返回了无法识别的数据，未显示结果。','The host returned unrecognized data. No result is shown.'],
    hostUnavailable:['本机宿主没有响应。请重试或重启连接器。','The native host did not respond. Retry or restart the connector.'],
    busy:['另一项操作正在处理中。','Another operation is in progress.'],
    cancelled:['操作已取消。','The action was cancelled.'], revisionConflict:['设置已被修改。请重新读取后再保存。','Settings changed. Reload them before saving again.']
  };
  function error(e) {const code=e?.code; return nameOf(Object.hasOwn(messages,code)?messages[code]:['操作未完成。请刷新当前状态后重试。','The action did not complete. Refresh the current state before retrying.']);}
  function notify(zh,en) {clearTimeout(announcement); $('announcer').textContent=t(zh,en); announcement=setTimeout(()=>$('announcer').replaceChildren(),5200);}
  function warn(e) {const msg=error(e);notify(msg,msg);}
  function button(label, image, fn, cls='btn', only=false) {
    const b=el('button',cls); b.type='button'; if (image) b.append(icon(image)); if (!only) b.append(document.createTextNode(label));
    b.title=label; b.setAttribute('aria-label',label); if (fn) b.addEventListener('click',fn); return b;
  }
  function fillButton(b,label,img,fn,only=false) {b.replaceChildren(icon(img)); if (!only) b.append(document.createTextNode(label)); b.title=label;b.setAttribute('aria-label',label);b.onclick=fn;}
  function tag(text, cls='') {return el('span','tag '+cls,text);}
  function status(s) {return s.cleanup ? t('待清理','Cleanup pending') : s.selected ? t('已选连接','Selected') : t('未选连接','Not selected');}
  const account = s=>s.userId || t('未登录','Not signed in');
  function dispose() {for (const f of state.disposers.splice(0)) { try { f(); } catch { /* disposed */ } } ++state.view;}
  function context(root, server) {
    const ticket=state.view, side=server?.id, epoch=server?.authEpoch;
    return {root,server,native, registryKnown:state.known,servers:state.servers,panes:state.panes,ratio:state.ratio,maxPanes:prefs.maxPanes,restoreEnabled:prefs.restoreLayout,
      focusedPane:state.focus,focusPaneId:id=>{state.focus=id;},setRatio:r=>{state.ratio=r;},goLayout:()=>navigate('layout'),
      t,notify,error,confirm:ask,model:M,refresh:()=>refresh(),openOriginal:()=>openOriginal(server),
      call:(op,args)=>call(op,args),onDispose:f=>{if(typeof f==='function' && state.view===ticket)state.disposers.push(f);},
      current:()=>ticket===state.view && !state.masked && (!side || state.servers.some(s=>s.id===side && s.authEpoch===epoch && !s.cleanup)),
      onAppearance:v=>{applyPrefs(v);queueDraw();}, onSettings:s=>{if(!server)applyBindings(s);}
    };
  }
  function queueDraw(){if(redrawQueued)return;redrawQueued=true;queueMicrotask(()=>{redrawQueued=false;draw();});}
  function section(title) {const s=el('section','section'),h=el('div','section-head');h.append(el('h2','section-title',title));s.append(h);return s;}
  function note(text,other='') {return el('p','status-note '+other,text);}
  function offlineStrip() {const strip=el('div','preview-strip');strip.append(icon('info'),el('p',null,t('浏览器预览：未连接本机宿主，无法读取服务器或打开原页。','Browser preview: no native host is attached. Server records and original pages are unavailable.')));return strip;}
  function navigate(screen, id=null, tab='details') {
    if (!Object.hasOwn(pages,screen) && screen!=='server') return;
    if (screen==='server' && !state.servers.some(s=>s.id===id)) return;
    if ($('dialog').open) closeDialog(false);
    const from=state.screen; state.screen=screen;state.tab=Object.hasOwn(tabs,tab)?tab:'details';state.selected=screen==='server'?id:null;
    draw(); const main=$('workspace'); main.scrollTop=0;
    if (from==='server' || screen==='server') {main.classList.remove('changing');void main.offsetWidth;main.classList.add('changing');}
    if (screen==='servers' && matchMedia('(max-width:47rem)').matches) $('add-server').focus(); else $('page-title').focus({preventScroll:true});
  }
  async function refresh({appearance=false}={}) {
    if (!native || document.hidden) { if(!native)draw(); return; }
    const ticket=++state.load;
    const [ss,pp,pref,geometry]=await Promise.allSettled([call('list').then(M.servers),call('panes').then(M.panes),appearance?call('policy.get',{scope:'global'}):Promise.resolve(null),call('paneGeometry')]);
    if (ticket!==state.load || document.hidden || state.masked) return;
    // Release interests under their original identity, before replacing the authoritative records.
    dispose();
    if(pref.status==='fulfilled' && pref.value){applyPrefs(M.policyAppearance(pref.value));applyBindings(pref.value.settings);}
    state.loadError=ss.status==='rejected'?ss.reason:null;state.known=ss.status==='fulfilled';state.servers=state.known?ss.value:[];
    // Native panes and registry are separate snapshots. Never drop a live pane to make them agree.
    state.paneError=pp.status==='rejected'?pp.reason:null;state.panesKnown=pp.status==='fulfilled';
    state.panes=state.panesKnown?pp.value:[];
    state.ratio=geometry.status==='fulfilled' && Number.isInteger(geometry.value?.ratio) && geometry.value.ratio>=20 && geometry.value.ratio<=80 ? geometry.value.ratio : null;
    state.focus=geometry.status==='fulfilled' && state.panes.some(p=>p.paneId===geometry.value?.focusedPane) ? geometry.value.focusedPane : null;
    if(state.selected && !selected()){state.selected=null; state.screen='servers'; state.tab='details';}
    draw();
    if(appearance)consumeNotice();
  }
  let takingNotice=false, rerunNotice=false;
  async function consumeNotice(){
    if(!native || !state.known || state.masked || document.hidden || $('dialog').open)return;
    if(takingNotice){rerunNotice=true;return;}takingNotice=true;
    const ticket=state.view, load=state.load;
    try{
      const notice=await call('takeNotice');
      if(ticket!==state.view || load!==state.load || state.masked || document.hidden || $('dialog').open)return;
      const id=M.noticeInbox(notice,state.servers);if(id)navigate('server',id,'inbox');
    }catch{ /* Older hosts have no notification activation queue. */ }
    finally{takingNotice=false;if(rerunNotice){rerunNotice=false;queueMicrotask(consumeNotice);}}
  }
  function maskPrivate(){if(!native || state.masked)return;dispose();state.masked=true;++state.load;state.servers=[];state.panes=[];state.known=false;state.panesKnown=false;state.loadError=null;state.paneError=null;state.query='';$('filter').value='';$('announcer').replaceChildren();if($('dialog').open)closeDialog(false);draw();}
  function regain(){if(!native || document.hidden || !document.hasFocus())return;state.masked=false;refresh({appearance:true});}
  function railList() {
    const list=$('server-list');list.replaceChildren(); const all=M.filterServers(state.servers,state.query);
    if (!all.length) {const e=el('div','rail-empty');e.append(el('span',null,state.masked?t('内容已隐藏','Content hidden'):!native?t('预览不读取本机清单。','Local records are unavailable in preview.'):state.loadError?error(state.loadError):!state.known?t('读取中…','Reading…'):state.query?t('没有匹配的服务器','No matching servers'):t('还没有保存的服务器。','No servers have been saved.')));list.append(e);return;}
    for (const s of all) {
      const b=el('button','rail-server');b.type='button';b.title=`${s.name}\n${s.url}\n${account(s)} · ${status(s)}`;b.setAttribute('aria-label',`${s.name}, ${s.url}, ${account(s)}, ${status(s)}`);if(state.screen==='server' && s.id===state.selected)b.setAttribute('aria-current','true');
      const words=el('span','identity');words.append(el('strong',null,s.name),el('small',null,s.url),el('small',null,`${account(s)} · ${status(s)}`)); b.append(icon('server'),words);b.onclick=()=>navigate('server',s.id);list.append(b);
    }
  }
  function chrome(){
    globalThis.NFDesktopTabs?.render({root:$('desktop-tabs'),t,panes:state.panes,servers:state.servers,masked:state.masked,call,refresh,onError:warn});
    document.documentElement.dataset.screen=state.screen;
    $('skip').textContent=t('跳至工作区','Skip to workspace');$('skip').onclick=()=>{if(state.screen==='servers' && matchMedia('(max-width:47rem)').matches)navigate('layout');else $('workspace').focus();};
    $('host-label').replaceChildren(icon(native?'monitor':'globe'),document.createTextNode(native?t('本机管理','Local manager'):preview()));
    fillButton($('appearance-top'),t('外观与键盘','Appearance and keyboard'),'contrast',()=>navigate('appearance'),true);
    fillButton($('downloads-top'),nameOf(pages.downloads),'archive-restore',openDownloads,true);
    $('rail-title').textContent=t('服务器','Servers');$('rail').setAttribute('aria-label',t('服务器','Servers'));$('server-list').setAttribute('aria-label',t('已保存的服务器','Saved servers'));
    $('rail-nav').setAttribute('aria-label',t('本机工作台','Local workspace'));$('crumbs').setAttribute('aria-label',t('位置','Location'));
    fillButton($('add-server'),t('添加服务器','Add server'),'plus',()=>serverDialog(null));
    fillButton($('rail-search'),t('筛选服务器','Filter servers'),'search',()=>{const box=$('filter-box');box.hidden=!box.hidden;$('rail-search').setAttribute('aria-expanded',String(!box.hidden));if(!box.hidden)$('filter').focus();else{state.query='';$('filter').value='';railList();}},true);
    $('rail-search').setAttribute('aria-controls','filter-box');$('rail-search').setAttribute('aria-expanded',String(!$('filter-box').hidden));$('filter').placeholder=t('名称或挂载地址','Name or mount address');$('filter').setAttribute('aria-label',t('筛选服务器','Filter servers'));
    railList(); const nav=$('rail-nav');nav.replaceChildren();
    for(const [key,image] of [['servers','server'],['layout','columns-2'],['downloads','archive-restore'],['settings','settings-2'],['appearance','palette']]) {
      const label=key==='servers'?t('服务器列表','Server list'):nameOf(pages[key]);const b=button(label,image,()=>navigate(key),'rail-link'); b.id='nav-'+key;if(state.screen===key)b.setAttribute('aria-current','page');nav.append(b);
    }
    $('status-local').replaceChildren(icon('monitor'),document.createTextNode(!native?preview():state.masked?t('私有内容已隐藏','Private content hidden'):t('本机工作台','Local workspace')));
    $('status-count').textContent=!native?t('未接入宿主','No native host'):!state.panesKnown?t('状态未读取','Status unavailable'):state.known?t(`${state.servers.length} 台服务器 · ${state.panes.length} 个活窗格`,`${state.servers.length} servers · ${state.panes.length} live panes`):t(`清单不可用 · ${state.panes.length} 个活窗格`,`Directory unavailable · ${state.panes.length} live panes`);
  }
  function draw(){
    dispose();chrome();const root=$('page-body'),s=selected(),screen=state.screen;
    root.replaceChildren();$('page-tools').replaceChildren();$('head-actions').replaceChildren();$('tabs').replaceChildren();$('tabs').hidden=true;
    const crumbs=$('crumbs');crumbs.replaceChildren();const home=button(t('服务器','Servers'),'panel-left',()=>navigate('servers'),'crumb-link');crumbs.append(home,icon('chevron-right'),el('span',null,screen==='server'?nameOf(tabs[state.tab]):nameOf(pages[screen])));
    if(native) $('page-tools').append(button(t('刷新状态','Refresh status'),'refresh-cw',()=>refresh({appearance:true}),'icon-btn',true));
    $('page-title').textContent=screen==='server'?(s?.name || t('服务器','Server')):nameOf(pages[screen]);const subtitle=$('page-note');subtitle.hidden=true;subtitle.replaceChildren();
    if(state.masked){root.append(note(t('私有内容已隐藏。返回后重新读取宿主状态。','Private content is hidden. Returning will reload the host state.')));return;}
    if(screen==='servers') drawDirectory(root);
    else if(screen==='layout'){
      if(!native)root.append(offlineStrip());
      const region=el('div','section');root.append(region); if(native&&!state.panesKnown){region.append(note(state.paneError?error(state.paneError):t('正在读取原生窗格。','Reading native panes.')));return;}
      delegate(globalThis.NFPanes?.renderLayout,region,null);
    }else if(screen==='downloads') delegate(globalThis.NFDownloads?.mount,root,null);
    else if(screen==='appearance') drawAppearance(root);
    else if(screen==='settings') {
      subtitle.textContent=t('作用范围：本机默认值','Scope: defaults for this device');subtitle.hidden=false;
      const exportButton=button(t('导出诊断摘要','Export diagnostic summary'),'hard-drive',diagnosticsDialog);exportButton.id='diagnostics-export';$('head-actions').append(exportButton);
      const network=el('div'),policy=el('div','section');root.append(network,policy);
      delegate(globalThis.NFNetwork?.renderNetwork,network,null);
      delegate(globalThis.NFPolicy?.renderPolicy,policy,null);
    }
    else if(screen==='server' && s){
      subtitle.textContent=`${s.url}  ·  ${account(s)}`;subtitle.hidden=false;const controls=$('tabs');controls.hidden=false;controls.setAttribute('aria-label',t('服务器工作区','Server workspace'));
      for(const [k,pair] of Object.entries(tabs)){const b=button(nameOf(pair),null,()=>navigate('server',s.id,k),'tab');if(k===state.tab)b.setAttribute('aria-current','page');controls.append(b);}
      if(s.cleanup){root.append(note(t('本站分区待清理。完成前不会挂载旧页面或显示私有数据。','This site is pending cleanup. Its old partition and private data are unavailable.'),'warning'));return;}
      if(state.tab==='details')drawServer(root,s);
      if(state.tab==='settings')delegate(globalThis.NFPolicy?.renderPolicy,root,s);
      if(state.tab==='inbox')delegate(globalThis.NFPolicy?.renderInbox,root,s);
      if(state.tab==='reader')delegate(globalThis.NFReader?.renderReader,root,s);
      if(state.tab==='assets')delegate(globalThis.NFReader?.renderAssets,root,s);
    }
  }
  function delegate(fn,root,s) {
    const ctx=context(root,s);const failed=e=>{if(ctx.current())root.replaceChildren(note(error(e),'error'));};
    if(!fn){failed(M.fail('operationNotAllowed'));return;}try{Promise.resolve(fn(ctx)).catch(failed);}catch(e){failed(e);}
  }
  function drawDirectory(root){
    if(!native)root.append(offlineStrip());else if(state.loadError)root.append(note(error(state.loadError),'error'));
    const dir=section(t('已保存的服务器','Saved servers'));const wrap=el('div','table-wrap'),table=el('table','server-table');
    table.setAttribute('aria-label',t('服务器清单','Server directory'));const row=table.createTHead().insertRow();
    for(const l of [t('实例','Instance'),t('挂载地址','Mount address'),t('绑定身份','Bound account'),t('连接选择','Selection')]){const th=el('th',null,l);th.scope='col';row.append(th);}
    const body=table.createTBody();for(const s of state.servers){const r=body.insertRow(),name=button(s.name,null,()=>navigate('server',s.id),'table-name');r.insertCell().append(name);r.insertCell().textContent=s.url;r.insertCell().textContent=account(s);r.insertCell().append(tag(status(s),s.cleanup?'pending':s.selected?'selected':''));}
    if(!state.servers.length){const td=body.insertRow().insertCell();td.colSpan=4;td.className='table-empty-cell';const empty=el('div','empty-directory'),mark=el('span','empty-symbol');mark.append(icon(native?'server':'hard-drive'));
      empty.append(mark,el('strong',null,!native?t('本机清单不可用','Local directory unavailable'):state.loadError?t('未能读取清单','Directory unavailable'):!state.known?t('正在读取服务器','Reading servers'):t('暂无已保存的服务器','No saved servers')));
      if(native && state.known)empty.append(el('p',null,t('添加服务器以保存其挂载地址。','Add a server to save its mount address.')));if(!native)empty.append(el('p',null,t('此预览不包含示例实例或身份。','This preview contains no sample servers or accounts.')));td.append(empty);}
    wrap.append(table);dir.append(wrap);root.append(dir);
    const region=el('div','section');root.append(region);if(native&&!state.panesKnown)region.append(note(state.paneError?error(state.paneError):t('正在读取窗格。','Reading panes.')));else delegate(globalThis.NFPanes?.renderMap,region,null);
  }
  function facts(pairs){const f=el('dl','facts');for(const [k,v] of pairs)f.append(el('dt',null,k),el('dd',null,v));return f;}
  function drawServer(root,s){
    const head=$('head-actions');head.append(button(s.selected?t('断开连接','Disconnect'):t('选择连接','Select for connection'),s.selected?'unplug':'plug',()=>serverAction(s.selected?'disconnect':'connect',s),s.selected?'btn':'btn primary'));
    const details=section(t('连接信息','Connection details'));details.firstChild.append(button(t('重命名','Rename'),'pencil',()=>serverDialog(s),'icon-btn',true));details.append(facts([[t('挂载地址','Mount address'),s.url],[t('绑定身份','Bound account'),account(s)],[t('当前选择','Selection'),status(s)]]));root.append(details);
    if(s.url.startsWith('http://'))details.append(note(t('HTTP 服务：未加密，仅用于可信网络。','HTTP service: unencrypted; use only on trusted networks.'),'warning'));
    const web=section(t('原站工作区','Original site'));web.append(el('p','subtle',t('关闭原页不会退出账号或清除网站数据。','Closing the original page keeps its account and site data.')));const actions=el('div','actions');
    const openBtn=button(t('打开原页','Open site'),'globe',()=>openOriginal(s),'btn primary');openBtn.disabled=!s.selected;actions.append(openBtn);
    for(const [mode,label] of [['tab',t('直接打开（主窗口）','Open in main window')],['window',t('在独立窗口打开','Open in separate window')]]){const b=button(label,mode==='tab'?'panels-top-left':'external-link',()=>openOriginal(s,mode));b.disabled=!s.selected;actions.append(b);}web.append(actions);
    const split=el('details','split-options');split.append(el('summary',null,t('分栏打开','Split workspace')));const choices=el('div','actions');
    for(const [slot,label] of [['left',t('在左窗格打开','Open in left pane')],['right',t('在右窗格打开','Open in right pane')]]){const b=button(label,'columns-2',()=>openOriginal(s,slot));b.disabled=!s.selected;choices.append(b);}split.append(choices);web.append(split);root.append(web);
    const auth=section(t('账号','Account'));auth.append(el('p','subtle',t('密码和验证码仅在原生窗口或原站输入。','Enter passwords and verification codes only in the native dialog or on the original site.')));const a=el('div','actions');
    for(const [op,img,label] of [['nativeLogin','key-round',t('登录','Sign in')],['nativeRestore','shield-check',t('验证已存会话','Verify saved session')]]){const b=button(label,img,()=>authAction(op,s));b.disabled=!s.selected;a.append(b);}
    a.append(button(t('退出此账号','Sign out of this account'),'log-out',()=>serverAction('logout',s),'btn danger'));auth.append(a);root.append(auth);
    const manage=section(t('服务器记录','Server record'));manage.append(button(t('移除服务器','Remove server'),'trash-2',()=>serverAction('remove',s),'btn danger'));root.append(manage);
  }
  async function serverAction(op,s,extra={}) {
    const now=selected();if(!native || !s || !now || now.id!==s.id || now.authEpoch!==s.authEpoch || now.cleanup)return;
    if(actionBusy){warn(M.fail('busy'));return;}actionBusy=true;
    try {await call(op,{serverId:s.id,...extra});}catch(e){if(!document.hidden)warn(e);}finally{actionBusy=false;if(!state.masked)await refresh();}
  }
  async function openOriginal(s,mode){if(!s?.selected||s.cleanup)return;return serverAction('open',s,mode==='left'||mode==='right'?{slot:mode}:mode?{mode}:{});}
  async function openDownloads(){
    if(native){try{await call('focusManager');}catch(e){warn(e);return;}if(document.hidden)return;state.masked=false;}
    navigate('downloads');
  }
  function applyBindings(settings){
    const defaults=globalThis.NFShortcuts?.defaults || {};
    keyBindings=Object.fromEntries(Object.entries(defaults).map(([key,value])=>[key,settings?.[key]?.value ?? value]));
  }
  async function authAction(op,s,method) {
    if(actionBusy||!s.selected||s.cleanup||selected()?.id!==s.id)return;actionBusy=true;
    let outcome;try{const data=await call(op,{serverId:s.id,...(method?{method}:{})});outcome=data?.status;}catch(e){warn(e);}finally{actionBusy=false;if(!state.masked)await refresh();}
    if(state.masked||selected()?.id!==s.id||selected()?.authEpoch!==s.authEpoch)return;
    if(outcome==='mfa')mfaDialog(s);else if(outcome==='originalSite')notify('请在原页完成登录。','Complete sign-in on the original site.');else if(outcome==='verified')notify('宿主已验证身份。','The native host verified the identity.');else if(outcome==='cancelled')notify('登录已取消。','Sign-in cancelled.');
  }
  async function diagnosticsDialog(){
    if(state.screen!=='settings' || state.masked)return;
    const inner=modal(t('诊断摘要','Diagnostic summary')),instance=modalEpoch;
    const live=()=>instance===modalEpoch && $('dialog').open && !document.hidden && !state.masked;
    const panel=el('div','diagnostic-summary'),message=el('p','diagnostic-message');message.setAttribute('role','status');
    const actions=el('div','dialog-actions'),dismiss=button(t('关闭','Close'),null,()=>closeDialog(false));dismiss.id='diagnostics-close';
    actions.append(dismiss);inner.append(panel,message,actions);
    if(!native){panel.append(note(t('浏览器预览无法读取本机诊断摘要。','Diagnostic summaries are unavailable in browser preview.')));return;}
    const loading=el('p','subtle',t('正在读取本机摘要…','Reading the local summary…'));loading.setAttribute('role','status');panel.append(loading);
    try{
      const safe=await call('diagnostics.export');if(!live())return;
      const json=JSON.stringify(safe,null,2),counts=safe.counts;
      panel.replaceChildren(facts([[t('连接器版本','Connector version'),safe.version],[t('操作系统','Platform'),safe.platform],[t('处理器架构','Architecture'),safe.architecture],
        [t('采集时间（UTC）','Captured at (UTC)'),new Date(safe.capturedAt*1000).toISOString()],
        [t('已保存的服务器','Saved servers'),String(counts.servers)],[t('已选连接','Selected servers'),String(counts.selected)],[t('待清理','Pending cleanup'),String(counts.pendingCleanup)],
        [t('发行签名','Release signature'),t('未核验','Not verified')],[t('摘要格式版本','Summary schema'),String(safe.schema)]]));
      const details=el('details'),summary=el('summary',null,t('查看 JSON','View JSON')),text=el('textarea','diagnostic-output');
      text.id='diagnostics-json';text.readOnly=true;text.spellcheck=false;text.rows=8;text.setAttribute('aria-label',t('诊断摘要 JSON','Diagnostic summary JSON'));text.value=json;
      details.append(summary,text);panel.append(details);
      const copy=button(t('复制摘要','Copy summary'),'layers',async()=>{
        if(!live()||copy.disabled)return;copy.disabled=true;message.textContent='';
        try{if(typeof navigator.clipboard?.writeText!=='function')throw new Error();await navigator.clipboard.writeText(json);if(live())message.textContent=t('摘要已复制。','Summary copied.');}
        catch{if(live()){details.open=true;text.focus();text.select();message.textContent=t('剪贴板不可用。文本已选中，可手动复制。','Clipboard unavailable. The summary is selected for manual copying.');}}
        finally{if(live())copy.disabled=false;}
      },'btn primary');copy.id='diagnostics-copy';actions.append(copy);
    }catch(e){if(live()){panel.replaceChildren(note(error(e),'error'));}}
  }
  function modal(title){closeDialog(false);++modalEpoch;dialogOrigin=document.activeElement;const inner=el('div','dialog-inner'),h=el('div','dialog-head'),name=el('h2',null,title);name.id='dialog-title';h.append(name,button(t('关闭','Close'),'x',()=>closeDialog(false),'icon-btn',true));inner.append(h);$('dialog-body').replaceChildren(inner);$('dialog').showModal();return inner;}
  function closeDialog(value){const d=$('dialog');if(d.open)d.close();++modalEpoch;const resolve=dialogResolve;dialogResolve=null;if(resolve)resolve(value);if(dialogOrigin?.isConnected)dialogOrigin.focus({preventScroll:true});dialogOrigin=null;$('dialog-body').replaceChildren();}
  function ask(zh,en){const inner=modal(t('确认操作','Confirm action'));inner.append(el('p',null,t(zh,en)));const row=el('div','dialog-actions'),cancel=button(t('取消','Cancel'),null,()=>closeDialog(false));cancel.id='dialog-cancel';row.append(cancel,button(t('确认','Confirm'),'check',()=>closeDialog(true),'btn primary'));inner.append(row);cancel.focus();return new Promise(r=>{dialogResolve=r;});}
  function mfaDialog(s){const inner=modal(t('额外身份验证','Additional verification'));inner.append(el('p',null,t('选择原生输入窗口的验证方式。','Choose a verification method for the native input dialog.')));const row=el('div','dialog-actions');for(const [method,l] of [['totp',t('验证码','Authenticator code')],['backup',t('恢复码','Recovery code')]])row.append(button(l,'key-round',()=>{closeDialog(false);authAction('nativeMfa',s,method);}));inner.append(row);}
  function field(label,id,type,placeholder,max){const l=el('label','field'),i=el('input');l.htmlFor=id;i.type=type;i.id=id;i.maxLength=max;i.placeholder=placeholder;i.autocomplete='off';i.spellcheck=false;l.append(el('span',null,label),i);return [l,i];}
  function serverDialog(s){
    const inner=modal(s?t('重命名服务器','Rename server'):t('添加服务器','Add server')),instance=modalEpoch,form=el('form');form.noValidate=true;
    const [urlLabel,url]=field(t('挂载地址','Mount address'),'server-url','url','https://nf.example.org/team/',2048);
    const [nameLabel,name]=field(s?t('显示名称','Display name'):t('显示名称（可选）','Display name (optional)'),'server-name','text','',192);
    if(!s){
      const http=note(t('HTTP 服务：未加密，仅用于可信网络。','HTTP service: unencrypted; use only on trusted networks.'),'warning');http.id='server-http-warning';http.setAttribute('role','status');http.hidden=true;url.setAttribute('aria-describedby',http.id);
      url.addEventListener('input',()=>{http.hidden=!/^http:\/\//i.test(url.value.trim());});
      form.append(urlLabel,http,el('p','subtle',t('保存地址不会连接服务器。','Saving the address does not connect to the server.')));
    }else{name.value=s.name;form.append(el('p','subtle',s.url));}
    form.append(nameLabel);const err=el('p','error');err.hidden=true;err.setAttribute('role','alert');form.append(err);
    if(!native)form.append(note(t('预览可检查地址格式，不会保存服务器。','Preview can check the address format; it will not save a server.')));
    const row=el('div','dialog-actions'),cancel=button(t('取消','Cancel'),null,()=>closeDialog(false));cancel.id='dialog-cancel';
    const submit=button(!native?t('检查地址格式','Check address format'):s?t('保存名称','Save name'):t('保存服务器','Save server'),!native?'check':'save',null,'btn primary');submit.type='submit';row.append(cancel,submit);form.append(row);inner.append(form);(s?name:url).focus();
    form.addEventListener('submit',async e=>{e.preventDefault();if(submit.disabled)return;err.hidden=true;
      try{let canonical;const label=name.value.trim();if(label && !M.cleanText(label,96) || s&&!label)throw M.fail('invalidName');if(!s)canonical=M.mount(url.value.trim());
        if(!native){err.className='status-note';err.textContent=t('地址格式有效。预览未保存或连接此服务器。','Valid address format. This preview did not save or connect to the server.');err.hidden=false;return;}
        submit.disabled=true;if(s && (!selected()||selected().id!==s.id||selected().authEpoch!==s.authEpoch))throw M.fail('unknownServer');
        const raw=s?await call('rename',{serverId:s.id,name:label}):await call('add',{url:canonical,...(label?{name:label}:{})});const saved=M.serverView(raw);if(instance!==modalEpoch || state.masked)return;
        closeDialog(true);await refresh();if(state.servers.some(a=>a.id===saved.id))navigate('server',saved.id);
      }catch(e){if(instance===modalEpoch){err.className='error';err.textContent=error(e);err.hidden=false;}}finally{submit.disabled=false;}});
  }
  function drawAppearance(root){
    if(!native){root.append(note(t('这些外观设置仅用于此浏览器预览。','Appearance preferences here apply only to this browser preview.')));}
    const group=section(t('连接器外观','Connector appearance'));group.classList.add('group-form');root.append(group);
    const addChoice=(label,key,options)=>{const row=el('div','field-row'),l=el('label',null,label),select=el('select');select.id='pref-'+key;l.htmlFor=select.id;
      for(const [v,text] of options){const o=el('option',null,text);o.value=v;select.append(o);}select.value=prefs[key];select.onchange=()=>saveAppearance(key,select.value,select);row.append(l,select);group.append(row);};
    addChoice(t('语言','Language'),'language',[['system',t('跟随系统','System')],['zh-CN','简体中文'],['en','English']]);
    const themes=el('div','field-row'),caption=el('span',null,t('主题','Theme')),options=el('div','theme-options');caption.id='theme-label';options.setAttribute('role','radiogroup');options.setAttribute('aria-labelledby',caption.id);
    for(const [value,label] of [['system',t('系统','System')],['light',t('浅色','Light')],['dark',t('深色','Dark')]]){
      const choice=el('label','theme-choice'),radio=el('input'),face=el('span','theme-face');radio.type='radio';radio.name='theme';radio.value=value;radio.checked=prefs.theme===value;radio.id=radio.checked?'pref-theme':'pref-theme-'+value;
      radio.onchange=()=>{if(radio.checked)saveAppearance('theme',value,radio);};const swatch=el('i','swatch-'+value);swatch.setAttribute('aria-hidden','true');face.append(swatch,document.createTextNode(label));choice.append(radio,face);options.append(choice);
    }themes.append(caption,options);group.append(themes);
    const row=el('div','field-row switch-row'),lab=el('label'),check=el('input');check.id='pref-reduceMotion';check.type='checkbox';check.checked=prefs.reduceMotion;check.onchange=()=>saveAppearance('reduceMotion',check.checked,check);lab.append(check,document.createTextNode(t('总是减弱动效','Always reduce motion')));row.append(lab);group.append(row);
    addChoice(t('壳快捷键','Shell shortcuts'),'shortcutMode',[['standard',t('启用','Enabled')],['disabled',t('关闭','Disabled')]]);
  }
  async function saveAppearance(key,v,control){
    if(!native){applyPrefs({...prefs,[key]:v});try{localStorage.setItem(previewKey,JSON.stringify({language:prefs.language,theme:prefs.theme,reduceMotion:prefs.reduceMotion,shortcutMode:prefs.shortcutMode}));}catch{}draw();$('pref-'+key)?.focus();return;}
    const token=state.view;control.disabled=true;try{const data=await call('policy.get',{scope:'global'});if(state.view!==token)return;
      if(!M.number(data?.revision))throw M.fail('invalidCoreReply');const changed=await call('policy.set',{scope:'global',expectedRevision:data.revision,patch:{[key]:v}});if(state.view!==token)return;
      applyPrefs(M.policyAppearance(changed));draw();$('pref-'+key)?.focus();}catch(e){if(state.view===token){warn(e);await refresh({appearance:true});}}finally{control.disabled=false;}
  }
  $('dialog').addEventListener('cancel',e=>{e.preventDefault();closeDialog(false);});
  $('filter').addEventListener('input',e=>{state.query=e.target.value;railList();});
  $('filter').addEventListener('keydown',e=>{if(e.key==='Escape')$('rail-search').click();});
  document.addEventListener('keydown',e=>{
    if($('dialog').open || state.masked)return;
    const cmd=globalThis.NFShortcuts?.match(e,keyBindings,prefs.shortcutMode);
    if(cmd==='keyDownloads'){e.preventDefault();openDownloads();return;}
    if(native && (cmd==='keyNextTab'||cmd==='keyPrevTab') && state.panes.some(p=>p.mainTab)){
      e.preventDefault();const tabs=[null,...state.panes.filter(p=>p.mainTab)], index=Math.max(0,tabs.findIndex(p=>p?.active));
      const next=tabs[(index+(cmd==='keyNextTab'?1:tabs.length-1))%tabs.length];
      (next?call('focusPane',{paneId:next.paneId}):call('focusManager')).then(()=>refresh()).catch(warn);return;
    }
    if(native && cmd==='keyCloseTab'){const p=state.panes.find(p=>p.mainTab&&p.active);if(p){e.preventDefault();call('closePane',{paneId:p.paneId}).then(()=>refresh()).catch(warn);}return;}
    const action=M.shellShortcut(e,prefs.shortcutMode);if(!action)return;e.preventDefault();if(action==='add')serverDialog(null);else navigate(action);
  });
  window.addEventListener('connector:open-downloads',openDownloads);
  window.addEventListener('connector:download-started',()=>{if(state.masked||document.hidden)return;const b=$('downloads-top');b.classList.remove('download-arrival');void b.offsetWidth;b.classList.add('download-arrival');});
  window.addEventListener('connector:shortcut-unavailable',()=>notify('此页面未提供该操作。','This page does not expose that action.'));
  let focusCheck=0, focusTimer;
  function stopFocusCheck(){++focusCheck;clearTimeout(focusTimer);delete document.documentElement.dataset.checkFocus;}
  async function checkFocus(){
    if(!native)return;
    clearTimeout(focusTimer);const ticket=++focusCheck;
    if(document.hidden || !state.panes.some(p=>p.mainTab && p.active)){maskPrivate();return;}
    if(document.hasFocus()){stopFocusCheck();return;}
    document.documentElement.dataset.checkFocus='true';
    let own=false;try{own=(await call('managerForeground'))===true;}catch{}
    if(ticket!==focusCheck)return;
    delete document.documentElement.dataset.checkFocus;
    if(!own || document.hidden){maskPrivate();return;}
    // A native child controller owns keyboard focus. Keep the tab strip available, but
    // do not infer the next top-level focus change from this Web document's blur alone.
    focusTimer=setTimeout(checkFocus,500);
  }
  window.addEventListener('blur',checkFocus);window.addEventListener('focus',()=>{stopFocusCheck();regain();});
  document.addEventListener('visibilitychange',()=>document.hidden?maskPrivate():regain());
  window.addEventListener('pagehide',maskPrivate);window.addEventListener('pageshow',e=>{if(e.persisted)regain();});
  window.addEventListener('languagechange',()=>{applyPrefs(prefs);draw();});
  draw();if(native)refresh({appearance:true});
})();
