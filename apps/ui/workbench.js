(() => {
  'use strict';
  const M = globalThis.NFModel, invoke = M.trustedInvoke(window), call = M.client(invoke), native = Boolean(invoke);
  const $ = id => document.getElementById(id), el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className=cls; if (text != null) e.textContent=text; return e; };
  const icon = name => { const i = el('img','icon'); i.src=`icons/${name}.svg`; i.alt=''; i.draggable=false; return i; };
  const previewKey='nf.connector.preview.appearance.v1';
  let prefs=M.appearance({}), language='en';
  if (!native) { try { prefs=M.appearance(JSON.parse(localStorage.getItem(previewKey) || '{}')); } catch { /* File previews may reject storage. */ } }
  const state={screen:'servers', tab:'details', selected:null, servers:[], panes:[], query:'', known:false, panesKnown:false, loadError:null, paneError:null, ratio:50, focus:null, view:0, load:0, disposers:[],
    editionKnown:!native,standalone:false,editionError:null,hosted:null,hostedError:null,hostedActionError:null,hostedBusy:null};
  let announcement, redrawQueued=false, actionBusy=false, dialogResolve=null, dialogOrigin=null, modalEpoch=0;
  const hostedWatchers=new Set();
  let editionRead=null,hostedTimer,hostedReading=false,hostedSerial=0,hostedSync=null,hostedSyncAgain=false,hostedSyncAt=0,hostedRegistryKey=null,hostedRail=null;
  const t=(zh,en)=>language === 'zh-CN' ? zh : en;
  function applyPrefs(v) {
    prefs=M.appearance(v); language=M.lang(prefs.language,navigator.language);
    const h=document.documentElement; h.lang=language; h.dataset.theme=prefs.theme; h.dataset.reduce=String(prefs.reduceMotion);
  }
  applyPrefs(prefs);
  const managedServer=()=>state.known && state.servers.length===1 ? state.servers[0] : null;
  const selected=()=>state.servers.find(s=>s.id===state.selected) || (state.standalone?managedServer():null);
  const localVisible=()=>native && state.editionKnown && state.standalone && !document.hidden && $('desktop-tabs').getAttribute('data-remote')!=='true';
  const managedReady=(s=managedServer())=>Boolean(s?.selected && !s.cleanup && state.hosted?.phase==='running' && state.hosted.url===s.url && !state.hostedError);
  const watchHosted=fn=>{hostedWatchers.add(fn);return()=>hostedWatchers.delete(fn);};
  const pageName=key=>state.standalone && key==='servers'?t('NarraFork 服务','NarraFork service'):state.standalone && key==='settings'?t('设置','Settings'):nameOf(pages[key]);
  const tabs={details:['概览','Overview'],reader:['只读记录','Reader'],inbox:['收件箱','Inbox'],assets:['公共资源','Assets'],settings:['此 NF 的设置','NF settings']};
  const pages={servers:['连接管理','Connection manager'],layout:['窗口布局','Window layout'],downloads:['下载中心','Download center'],settings:['全局设置','Device settings'],appearance:['外观与键盘','Appearance and keyboard']};
  let keyBindings = {...globalThis.NFShortcuts?.defaults};
  const nameOf=x=>t(...x), preview=()=>t('浏览器预览','Browser preview');
  const messages={
    preview:['请在桌面连接器中完成此操作。','Open the desktop connector to do this.'],
    invalidMount:['请输入完整的 HTTP 或 HTTPS 挂载地址，不含凭据、查询、片段或路径跳转。','Enter a full HTTP or HTTPS mount without credentials, a query, fragment or path traversal.'],
    invalidHostedConfiguration:['仅支持 localhost、127.0.0.1、::1、0.0.0.0 或 ::；端口为 1024–65535。不支持单一网卡地址或域名。','Use localhost, 127.0.0.1, ::1, 0.0.0.0 or :: and a port from 1024 to 65535. Specific interface addresses and DNS names are not supported.'],
    hostedBusy:['服务任务正在处理或交接，请等待状态稳定后重试。','The service is busy or handing over. Wait for its state to settle, then retry.'],
    bootstrapSourceUnavailable:['所选源没有可用的完整服务安装包。请主动选择其他下载源后重试，不会自动跨源回退。','The selected source has no usable full service package. Select another source explicitly and retry; sources are not switched automatically.'],
    hostedNotReady:['服务尚未就绪或工作页尚未自动连接，请稍候再刷新。','The service or its work page is not ready. Wait, then refresh.'],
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
    deviceLocked:['设备已锁定。解锁后重试。','This device is locked. Unlock it and try again.'],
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
  Object.assign(messages, {
    managedServerOnly:['此版本仅连接由本机宿主管理的 NarraFork 服务。','This edition connects only to its locally managed NarraFork service.'],
    managedProxyFixed:['受管服务始终本机直连。模型和外部网络代理请在 NarraFork 原工作页中设置。','The managed service always uses a direct local connection. Configure model and outbound proxies in the original NarraFork work page.'],
    hostedUpdateInterrupted:['检测到未完成的服务更新，不能自动退回旧程序。请继续已校验的目标版本，或检查更新文件后重新获取服务。','An interrupted service update was detected. Automatic rollback to the old program is refused. Continue with the verified target or check the update files and obtain the service again.'],
    hostedControllerUnavailable:['服务控制器暂不可用。请重启连接器；服务不会被当作已成功启动。','The service controller is unavailable. Restart Connector; the service is not assumed to have started.'],
    hostedClosing:['连接器正在关闭服务，可从托盘选择继续等待或明确强制退出。','Connector is stopping the service. Use the tray to keep waiting or explicitly force exit.'],
    hostedStopWaiting:['服务尚未完成优雅关闭。仍有连接或状态不明；请继续等待，或从托盘明确选择强制退出。','The service has not stopped gracefully. Clients remain or activity is unknown; keep waiting or explicitly force exit from the tray.'],
    hostedNotInstalled:['尚未安装可校验的服务程序，请先下载。','No verified service is installed. Download it first.'],
    hostedInstanceConflict:['同一服务数据目录已有 NarraFork 运行。请先关闭它，不会自动接管其它进程。','Another NarraFork is using this service data directory. Stop it first; foreign processes are never taken over.'],
    hostedArtifactChanged:['已安装服务的校验值发生变化，已拒绝启动。请检查本机文件并重新获取服务程序。','The installed service digest changed. Startup was refused. Check local files and obtain the service again.'],
    hostedServiceExited:['服务退出异常或被强制终止。确认状态后可重新启动，服务数据已保留。','The service exited abnormally or was forced to stop. Review its state before restarting; service data was kept.'],
    hostedTlsUnsupported:['尝试版服务监督当前只支持 HTTP。未忽略证书，也未静默关闭已配置的 TLS。','This preview supervisor supports HTTP only. Certificates are not bypassed and configured TLS is not silently disabled.'],
    bootstrapCancelled:['服务下载或校验已取消。','Service download or verification was cancelled.'],
    bootstrapNetworkFailed:['下载连接失败，请检查网络或主动选择其它下载源。','The download connection failed. Check the network or explicitly choose another source.'],
    bootstrapTimeout:['下载超时，未启动未完成的服务程序。','Download timed out. The incomplete service was not started.'],
    bootstrapChecksumMismatch:['服务安装包校验失败，已拒绝执行。请重新下载。','Service package integrity verification failed. Execution was refused. Download again.'],
    bootstrapSizeMismatch:['服务安装包大小与发布信息不符，已拒绝执行。','The service package size differs from release metadata. Execution was refused.'],
    bootstrapArchitectureMismatch:['下载的服务程序不匹配此 Windows 架构。','The downloaded service does not match this Windows architecture.'],
    bootstrapInvalidMetadata:['发布元数据无效或不兼容，未执行下载的程序。','Release metadata is invalid or incompatible. The downloaded program was not executed.'],
    bootstrapNoCompatibleRelease:['所选源尚无兼容的服务发行版，请主动选择其它源或稍后重试。','The selected source has no compatible service release. Choose another source explicitly or retry later.'],
    bootstrapRateLimited:['下载源暂时限流，请稍后重试。','The download source is temporarily rate-limiting requests. Retry later.'],
    bootstrapInstalledConflict:['本机版本目录的文件或记录已变化，未覆盖已有程序。','The local version directory or its record changed. Existing programs were not overwritten.'],
    hostedUpdateIdentityInvalid:['更新后的服务与已准备更新记录不符。已暂停自动连接，请核对更新状态。','The updated service differs from its prepared update record. Automatic connection was paused; review the update state.'],
    managedInstanceOwnershipUnconfirmed:['无法确认健康端口属于此受管实例，未连接或发送凭据。','The healthy port could not be attributed to this managed instance. No connection or credentials were sent.']
  });
  function error(e) {const code=e?.code; return nameOf(Object.hasOwn(messages,code)?messages[code]:['操作未完成。请刷新当前状态后重试。','The action did not complete. Refresh the current state before retrying.']);}
  function notify(zh,en) {clearTimeout(announcement); $('announcer').textContent=t(zh,en); announcement=setTimeout(()=>$('announcer').replaceChildren(),5200);}
  function warn(e) {const msg=error(e);notify(msg,msg);}
  function button(label, image, fn, cls='btn', only=false) {
    const b=el('button',cls); b.type='button'; if (image) b.append(icon(image)); if (!only) b.append(document.createTextNode(label));
    b.title=label; b.setAttribute('aria-label',label); if (fn) b.addEventListener('click',fn); return b;
  }
  function fillButton(b,label,img,fn,only=false) {b.replaceChildren(icon(img)); if (!only) b.append(document.createTextNode(label)); b.title=label;b.setAttribute('aria-label',label);b.onclick=fn;}
  function tag(text, cls='') {return el('span','tag '+cls,text);}
  function status(s) {return s.cleanup ? t('待清理','Cleanup pending') : state.standalone ? s.selected?t('已连接','Connected'):t('等待自动连接','Awaiting automatic connection') : s.selected ? t('已选连接','Selected') : t('未选连接','Not selected');}
  const account = s=>s.userId || t('未登录','Not signed in');
  function dispose() {for (const f of state.disposers.splice(0)) { try { f(); } catch { /* disposed */ } } ++state.view;}
  function context(root, server) {
    const ticket=state.view, side=server?.id, epoch=server?.authEpoch;
    return {root,server,native,standalone:state.standalone, registryKnown:state.known,servers:state.servers,panes:state.panes,ratio:state.ratio,maxPanes:prefs.maxPanes,restoreEnabled:prefs.restoreLayout,
      hostedState:()=>({status:state.hosted,error:state.hostedError,actionError:state.hostedActionError,busy:state.hostedBusy}),
      watchHosted,localVisible,readHosted,hostedAction,managedReady,openManaged:()=>openOriginal(managedServer()),
      focusedPane:state.focus,focusPaneId:id=>{state.focus=id;},setRatio:r=>{state.ratio=r;},goLayout:()=>navigate('layout'),
      t,notify,error,confirm:ask,model:M,refresh:()=>refresh(),openOriginal:()=>openOriginal(server),
      call:(op,args)=>call(op,args),onDispose:f=>{if(typeof f==='function' && state.view===ticket)state.disposers.push(f);},
      current:()=>ticket===state.view && (!side || state.servers.some(s=>s.id===side && s.authEpoch===epoch && !s.cleanup)),
      onAppearance:v=>{applyPrefs(v);queueDraw();}, onSettings:s=>{if(!server||state.standalone)applyBindings(s);}
    };
  }
  function queueDraw(){if(redrawQueued)return;redrawQueued=true;queueMicrotask(()=>{redrawQueued=false;draw();});}
  function section(title) {const s=el('section','section'),h=el('div','section-head');h.append(el('h2','section-title',title));s.append(h);return s;}
  function note(text,other='') {return el('p','status-note '+other,text);}
  function offlineStrip() {const strip=el('div','preview-strip');strip.append(icon('info'),el('p',null,t('浏览器预览：未连接本机宿主，无法读取服务器或打开原页。','Browser preview: no native host is attached. Server records and original pages are unavailable.')));return strip;}
  function navigate(screen, id=null, tab='details') {
    if (state.standalone && screen==='server' && tab==='settings') {screen='settings';id=null;tab='details';}
    if (!Object.hasOwn(pages,screen) && screen!=='server') return;
    if (screen==='server' && !state.servers.some(s=>s.id===id)) return;
    if ($('dialog').open) closeDialog(false);
    const from=state.screen; state.screen=screen;state.tab=Object.hasOwn(tabs,tab)?tab:'details';state.selected=screen==='server'?id:null;
    draw(); const main=$('workspace'); main.scrollTop=0;
    if (from==='server' || screen==='server') {main.classList.remove('changing');void main.offsetWidth;main.classList.add('changing');}
    if (screen==='servers' && !state.standalone && matchMedia('(max-width:47rem)').matches) $('add-server').focus(); else $('page-title').focus({preventScroll:true});
  }
  async function ensureEdition() {
    if(state.editionKnown)return true;
    if(editionRead)return editionRead;
    editionRead=(async()=>{
      try {const data=await call('edition');state.standalone=data.standalone;state.editionKnown=true;state.editionError=null;}
      catch(e){if(e.code==='operationNotAllowed'){state.standalone=false;state.editionKnown=true;state.editionError=null;}else state.editionError=e;}
      return state.editionKnown;
    })();
    try{return await editionRead;}finally{editionRead=null;}
  }
  function serverSnapshot(raw) {
    const records=M.servers(raw);
    if(state.standalone && records.length>1)throw M.fail('invalidCoreReply');
    return records;
  }
  function renderDesktopTabs() {
    globalThis.NFDesktopTabs?.render({root:$('desktop-tabs'),t,panes:state.panes,servers:state.servers,native,call,
      refresh:state.standalone?()=>syncHostedRegistry(true):refresh,onError:warn});
  }
  function updateHostedChrome() {
    if(!state.standalone)return;
    const s=managedServer(),phase=state.hostedError?t('状态不可用','Status unavailable'):globalThis.NFHosted?.phaseLabel(state.hosted?.phase,t) || t('读取中…','Reading…');
    if(hostedRail?.button.isConnected){
      hostedRail.name.textContent=s?.name || t('NarraFork 服务','NarraFork service');
      hostedRail.url.textContent=state.hosted?.url || s?.url || t('由本机宿主自动连接','Connected automatically by the local host');
      hostedRail.meta.textContent=s?`${account(s)} · ${phase}`:phase;
      hostedRail.button.title=[hostedRail.name.textContent,hostedRail.url.textContent,hostedRail.meta.textContent].join('\n');
      hostedRail.button.setAttribute('aria-label',hostedRail.button.title);
    }
    $('status-count').textContent=t(`${phase} · ${state.panes.length} 个活窗格`,`${phase} · ${state.panes.length} live panes`);
    if(state.screen==='server'&&s){$('page-title').textContent=s.name;$('page-note').textContent=`${s.url}  ·  ${account(s)}`;}
  }
  function publishHosted() {
    updateHostedChrome();for(const fn of [...hostedWatchers]){try{fn();}catch{/* A retired panel must not interrupt supervision. */}}
  }
  const serviceKey=()=>JSON.stringify([state.hosted?.phase,state.hosted?.url,state.hosted?.pid,state.hosted?.installed]);
  function scheduleHosted() {
    clearTimeout(hostedTimer);
    if(localVisible()&&!state.hostedBusy)hostedTimer=setTimeout(readHosted,['downloading','verifying','starting','reconnecting','stopping'].includes(state.hosted?.phase)?800:2400);
  }
  async function readHosted() {
    if(!localVisible()||state.hostedBusy)return;
    clearTimeout(hostedTimer);if(hostedReading)return;
    const ticket=++hostedSerial;hostedReading=true;
    try {
      const data=await call('hosted.status');if(ticket!==hostedSerial||!localVisible())return;
      state.hosted=data;state.hostedError=null;publishHosted();
      if(hostedRegistryKey!==serviceKey() || data.phase==='running'&&!managedReady()&&Date.now()-hostedSyncAt>2400)await syncHostedRegistry();
    }catch(e){if(ticket===hostedSerial&&localVisible()){state.hostedError=e;publishHosted();}}
    finally{hostedReading=false;scheduleHosted();}
  }
  async function syncHostedRegistry(force=false) {
    if(!native||!state.standalone||document.hidden||!force&&!localVisible())return;
    if(hostedSync){if(force)hostedSyncAgain=true;return hostedSync;}
    hostedSync=(async()=>{
      const ticket=++state.load,previous=selected();
      const [ss,pp,geometry]=await Promise.allSettled([call('list').then(serverSnapshot),call('panes').then(M.panes),call('paneGeometry')]);
      if(ticket!==state.load||document.hidden)return;
      const records=ss.status==='fulfilled'?ss.value:[],next=records.find(s=>s.id===state.selected) || records[0] || null;
      const identity=s=>s?JSON.stringify([s.id,s.authEpoch,s.userId,s.selected,s.cleanup]):null;
      const privateChanged=state.screen==='server'&&['reader','inbox','assets'].includes(state.tab)&&identity(previous)!==identity(next);
      // A changed identity retires private views; global editors and the service form are not rebuilt by polling.
      if(privateChanged)dispose();
      state.loadError=ss.status==='rejected'?ss.reason:null;state.known=ss.status==='fulfilled';state.servers=records;
      state.paneError=pp.status==='rejected'?pp.reason:null;state.panesKnown=pp.status==='fulfilled';if(state.panesKnown)state.panes=pp.value;
      state.ratio=geometry.status==='fulfilled'&&Number.isInteger(geometry.value?.ratio)&&geometry.value.ratio>=20&&geometry.value.ratio<=80?geometry.value.ratio:null;
      state.focus=geometry.status==='fulfilled'&&state.panes.some(p=>p.paneId===geometry.value?.focusedPane)?geometry.value.focusedPane:null;
      hostedSyncAt=Date.now();hostedRegistryKey=serviceKey();
      if(privateChanged){if(!records.some(s=>s.id===state.selected)){state.screen='servers';state.selected=null;state.tab='details';}draw();}
      else renderDesktopTabs();
      publishHosted();scheduleHosted();
    })();
    try{await hostedSync;}finally{hostedSync=null;if(hostedSyncAgain){hostedSyncAgain=false;if(!document.hidden)await syncHostedRegistry(true);}}
  }
  async function hostedAction(op,args={}) {
    if(!localVisible()||!state.hosted||state.hostedError||!globalThis.NFHosted?.allowed(op,state.hosted))return false;
    if(actionBusy||state.hostedBusy){warn(M.fail('busy'));return false;}
    actionBusy=true;state.hostedBusy=op;state.hostedActionError=null;++hostedSerial;clearTimeout(hostedTimer);publishHosted();
    try {
      if((op==='hosted.stop'||op==='hosted.restart')&&state.hosted.pid!==null&&state.panes.length){
        const confirmed=await ask('这会中断已打开工作页的服务连接。请先保存输入。继续操作？','This interrupts service connections for open work pages. Save your input first. Continue?');
        if(!confirmed||!localVisible())return false;
      }
      const data=await call(op,args);state.hosted=data;state.hostedError=null;state.hostedActionError=null;publishHosted();
      if(localVisible())await syncHostedRegistry();return true;
    }catch(e){state.hostedActionError=e;publishHosted();if(!document.hidden)warn(e);return false;}
    finally{actionBusy=false;state.hostedBusy=null;publishHosted();scheduleHosted();}
  }
  async function refresh({appearance=false}={}) {
    if (!native || document.hidden) { if(!native)draw(); return; }
    if(!await ensureEdition()){draw();return;}
    const ticket=++state.load,hostedTicket=state.standalone?++hostedSerial:0;clearTimeout(hostedTimer);
    const [ss,pp,pref,geometry,hosted]=await Promise.allSettled([call('list').then(serverSnapshot),call('panes').then(M.panes),appearance?call('policy.get',{scope:'global'}):Promise.resolve(null),call('paneGeometry'),state.standalone?call('hosted.status'):Promise.resolve(null)]);
    if (ticket!==state.load || document.hidden) return;
    // Release interests under their original identity, before replacing the authoritative records.
    dispose();
    if(pref.status==='fulfilled' && pref.value){applyPrefs(M.policyAppearance(pref.value));applyBindings(pref.value.settings);}
    state.loadError=ss.status==='rejected'?ss.reason:null;state.known=ss.status==='fulfilled';state.servers=state.known?ss.value:[];
    // Native panes and registry are separate snapshots. Never drop a live pane to make them agree.
    state.paneError=pp.status==='rejected'?pp.reason:null;state.panesKnown=pp.status==='fulfilled';
    state.panes=state.panesKnown?pp.value:state.standalone?state.panes:[];
    state.ratio=geometry.status==='fulfilled' && Number.isInteger(geometry.value?.ratio) && geometry.value.ratio>=20 && geometry.value.ratio<=80 ? geometry.value.ratio : null;
    state.focus=geometry.status==='fulfilled' && state.panes.some(p=>p.paneId===geometry.value?.focusedPane) ? geometry.value.focusedPane : null;
    if(state.standalone&&hostedTicket===hostedSerial){state.hosted=hosted.status==='fulfilled'?hosted.value:state.hosted;state.hostedError=hosted.status==='rejected'?hosted.reason:null;hostedRegistryKey=serviceKey();hostedSyncAt=Date.now();}
    if(state.selected && !state.servers.some(s=>s.id===state.selected)){state.selected=null; state.screen='servers'; state.tab='details';}
    draw();scheduleHosted();
    if(appearance)consumeNotice();
  }
  let takingNotice=false, rerunNotice=false;
  async function consumeNotice(){
    if(!native || !state.known || document.hidden || $('dialog').open)return;
    if(takingNotice){rerunNotice=true;return;}takingNotice=true;
    const ticket=state.view, load=state.load;
    try{
      const notice=await call('takeNotice');
      if(ticket!==state.view || load!==state.load || document.hidden || $('dialog').open)return;
      const id=M.noticeInbox(notice,state.servers);if(id)navigate('server',id,'inbox');
    }catch{ /* Older hosts have no notification activation queue. */ }
    finally{takingNotice=false;if(rerunNotice){rerunNotice=false;queueMicrotask(consumeNotice);}}
  }
  function railList() {
    const list=$('server-list');list.replaceChildren();hostedRail=null;
    if(state.standalone){
      const b=el('button','rail-server'),words=el('span','identity'),name=el('strong'),url=el('small'),meta=el('small');b.type='button';
      if(state.screen==='server')b.setAttribute('aria-current','true');words.append(name,url,meta);b.append(icon('server'),words);
      b.onclick=()=>{const s=managedServer();if(s)navigate('server',s.id);else navigate('servers');};list.append(b);
      hostedRail={button:b,name,url,meta};updateHostedChrome();return;
    }
    const all=M.filterServers(state.servers,state.query);
    if (!all.length) {const e=el('div','rail-empty');e.append(el('span',null,!native?t('预览不读取本机清单。','Local records are unavailable in preview.'):state.loadError?error(state.loadError):!state.known?t('读取中…','Reading…'):state.query?t('没有匹配的服务器','No matching servers'):t('还没有保存的服务器。','No servers have been saved.')));list.append(e);return;}
    for (const s of all) {
      const b=el('button','rail-server');b.type='button';b.title=`${s.name}\n${s.url}\n${account(s)} · ${status(s)}`;b.setAttribute('aria-label',`${s.name}, ${s.url}, ${account(s)}, ${status(s)}`);if(state.screen==='server' && s.id===state.selected)b.setAttribute('aria-current','true');
      const words=el('span','identity');words.append(el('strong',null,s.name),el('small',null,s.url),el('small',null,`${account(s)} · ${status(s)}`)); b.append(icon('server'),words);b.onclick=()=>navigate('server',s.id);list.append(b);
    }
  }
  function chrome(){
    renderDesktopTabs();
    document.documentElement.dataset.screen=state.screen;document.documentElement.dataset.edition=state.standalone?'standalone':state.editionKnown?'standard':'unknown';
    $('skip').textContent=t('跳至工作区','Skip to workspace');$('skip').onclick=()=>{if(state.screen==='servers' && !state.standalone && matchMedia('(max-width:47rem)').matches)navigate('layout');else $('workspace').focus();};
    $('host-label').replaceChildren(icon(native?'monitor':'globe'),document.createTextNode(native?state.standalone?t('独立服务版','Standalone'):t('本机管理','Local manager'):preview()));
    fillButton($('appearance-top'),t('外观与键盘','Appearance and keyboard'),'contrast',()=>navigate('appearance'),true);
    fillButton($('downloads-top'),nameOf(pages.downloads),'archive-restore',openDownloads,true);
    $('rail-title').textContent=state.standalone?t('受管服务','Managed service'):t('服务器','Servers');$('rail').setAttribute('aria-label',$('rail-title').textContent);$('server-list').setAttribute('aria-label',state.standalone?t('唯一受管服务','Single managed service'):t('已保存的服务器','Saved servers'));
    $('add-server').hidden=$('rail-search').hidden=!state.editionKnown||state.standalone;if(state.standalone||!state.editionKnown)$('filter-box').hidden=true;
    $('rail-nav').setAttribute('aria-label',t('本机工作台','Local workspace'));$('crumbs').setAttribute('aria-label',t('位置','Location'));
    fillButton($('add-server'),t('添加服务器','Add server'),'plus',()=>serverDialog(null));
    fillButton($('rail-search'),t('筛选服务器','Filter servers'),'search',()=>{const box=$('filter-box');box.hidden=!box.hidden;$('rail-search').setAttribute('aria-expanded',String(!box.hidden));if(!box.hidden)$('filter').focus();else{state.query='';$('filter').value='';railList();}},true);
    $('rail-search').setAttribute('aria-controls','filter-box');$('rail-search').setAttribute('aria-expanded',String(!$('filter-box').hidden));$('filter').placeholder=t('名称或挂载地址','Name or mount address');$('filter').setAttribute('aria-label',t('筛选服务器','Filter servers'));
    railList(); const nav=$('rail-nav');nav.replaceChildren();
    for(const [key,image] of [['servers','server'],['layout','columns-2'],['downloads','archive-restore'],['settings','settings-2'],['appearance','palette']]) {
      const label=key==='servers'?state.standalone?t('服务状态','Service status'):t('服务器列表','Server list'):pageName(key);const b=button(label,image,()=>navigate(key),'rail-link'); b.id='nav-'+key;if(state.screen===key)b.setAttribute('aria-current','page');nav.append(b);
    }
    $('status-local').replaceChildren(icon('monitor'),document.createTextNode(!native?preview():t('本机工作台','Local workspace')));
    $('status-count').textContent=!native?t('未接入宿主','No native host'):!state.panesKnown?t('状态未读取','Status unavailable'):state.known?t(`${state.servers.length} 台服务器 · ${state.panes.length} 个活窗格`,`${state.servers.length} servers · ${state.panes.length} live panes`):t(`清单不可用 · ${state.panes.length} 个活窗格`,`Directory unavailable · ${state.panes.length} live panes`);
    if(state.standalone)updateHostedChrome();
  }
  function draw(){
    dispose();chrome();const root=$('page-body'),s=selected(),screen=state.screen;
    root.replaceChildren();$('page-tools').replaceChildren();$('head-actions').replaceChildren();$('tabs').replaceChildren();$('tabs').hidden=true;
    const crumbs=$('crumbs');crumbs.replaceChildren();const home=button(state.standalone?t('服务','Service'):t('服务器','Servers'),'panel-left',()=>navigate('servers'),'crumb-link');crumbs.append(home,icon('chevron-right'),el('span',null,screen==='server'?nameOf(tabs[state.tab]):pageName(screen)));
    if(native) $('page-tools').append(button(t('刷新状态','Refresh status'),'refresh-cw',()=>refresh({appearance:true}),'icon-btn',true));
    $('page-title').textContent=screen==='server'?(s?.name || t('服务器','Server')):pageName(screen);const subtitle=$('page-note');subtitle.hidden=true;subtitle.replaceChildren();
    if(native&&!state.editionKnown){root.append(note(state.editionError?error(state.editionError):t('正在识别本机连接器版本…','Identifying this local Connector edition…'),state.editionError?'error':''));return;}
    if(screen==='servers') drawDirectory(root);
    else if(screen==='layout'){
      if(!native)root.append(offlineStrip());
      const region=el('div','section');root.append(region); if(native&&!state.panesKnown){region.append(note(state.paneError?error(state.paneError):t('正在读取原生窗格。','Reading native panes.')));return;}
      delegate(globalThis.NFPanes?.renderLayout,region,null);
    }else if(screen==='downloads') delegate(globalThis.NFDownloads?.mount,root,null);
    else if(screen==='appearance') drawAppearance(root);
    else if(screen==='settings') {
      subtitle.textContent=state.standalone?t('本机和唯一受管服务共用这一份设置。原工作页的业务设置保持不变。','One settings profile for this computer and its managed service. Original work page settings stay unchanged.'):t('作用范围：本机默认值','Scope: defaults for this device');subtitle.hidden=false;
      const exportButton=button(t('导出诊断摘要','Export diagnostic summary'),'hard-drive',diagnosticsDialog);exportButton.id='diagnostics-export';$('head-actions').append(exportButton);
      const network=el('div'),policy=el('div','section');root.append(network,policy);
      delegate(globalThis.NFNetwork?.renderNetwork,network,null);
      delegate(globalThis.NFPolicy?.renderPolicy,policy,null);
    }
    else if(screen==='server' && s){
      subtitle.textContent=`${s.url}  ·  ${account(s)}`;subtitle.hidden=false;const controls=$('tabs');controls.hidden=false;controls.setAttribute('aria-label',t('服务器工作区','Server workspace'));
      for(const [k,pair] of Object.entries(tabs)){if(state.standalone&&k==='settings')continue;const b=button(nameOf(pair),null,()=>{const target=state.standalone?managedServer():s;if(target)navigate('server',target.id,k);},'tab');if(k===state.tab)b.setAttribute('aria-current','page');controls.append(b);}
      if(s.cleanup){if(state.standalone&&state.tab==='details')drawManaged(root);else root.append(note(t('本站分区待清理。完成前不会挂载旧页面或显示私有数据。','This site is pending cleanup. Its old partition and private data are unavailable.'),'warning'));return;}
      if(state.tab==='details'){if(state.standalone)drawManaged(root);else drawServer(root,s);}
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
    if(state.standalone){
      drawManaged(root);const region=el('div','section');root.append(region);
      if(!state.panesKnown)region.append(note(state.paneError?error(state.paneError):t('正在读取窗格。','Reading panes.')));else delegate(globalThis.NFPanes?.renderMap,region,null);return;
    }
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
  function drawManaged(root) {
    delegate(globalThis.NFHosted?.mount,root,null);
    const ticket=state.view,record=el('div','hosted-record');root.append(record);let key,releaseRecord;
    const update=()=>{
      if(ticket!==state.view||record.parentNode!==root)return;
      const s=managedServer(),next=JSON.stringify(s);if(next===key)return;key=next;releaseRecord?.();record.replaceChildren();
      if(!s){record.append(note(state.loadError?error(state.loadError):t('服务就绪后，本机宿主会自动注册并连接工作页，无需添加服务器。','The local host registers and connects the work page when ready; no server needs to be added.'),state.loadError?'error':''));return;}
      if(s.cleanup){record.append(note(t('本站分区待清理，工作页和私有数据暂不可用。','This site is pending cleanup. Its work page and private data are unavailable.'),'warning'));return;}
      releaseRecord=drawServer(record,s);
    };
    const unwatch=watchHosted(update);state.disposers.push(()=>{unwatch();releaseRecord?.();});update();
  }
  function facts(pairs){const f=el('dl','facts');for(const [k,v] of pairs)f.append(el('dt',null,k),el('dd',null,v));return f;}
  function drawServer(root,s){
    const controls=[],track=b=>{controls.push(b);return b;};
    if(!state.standalone){const head=$('head-actions');head.append(button(s.selected?t('断开连接','Disconnect'):t('选择连接','Select for connection'),s.selected?'unplug':'plug',()=>serverAction(s.selected?'disconnect':'connect',s),s.selected?'btn':'btn primary'));}
    const details=section(t('连接信息','Connection details'));
    if(!state.standalone)details.firstChild.append(button(t('重命名','Rename'),'pencil',()=>serverDialog(s),'icon-btn',true));
    details.append(facts([[t('挂载地址','Mount address'),s.url],[t('绑定身份','Bound account'),account(s)],[state.standalone?t('连接状态','Connection state'):t('当前选择','Selection'),status(s)]]));root.append(details);
    if(s.url.startsWith('http://'))details.append(note(t('HTTP 服务：未加密，仅用于可信网络。','HTTP service: unencrypted; use only on trusted networks.'),'warning'));
    const web=section(t('原站工作区','Original site'));web.append(el('p','subtle',t('关闭原页不会退出账号或清除网站数据。','Closing the original page keeps its account and site data.')));const actions=el('div','actions');
    const openBtn=track(button(t('打开原页','Open site'),'globe',()=>openOriginal(s),'btn primary'));actions.append(openBtn);
    for(const [mode,label] of [['tab',t('直接打开（主窗口）','Open in main window')],['window',t('在独立窗口打开','Open in separate window')]])actions.append(track(button(label,mode==='tab'?'panels-top-left':'external-link',()=>openOriginal(s,mode))));web.append(actions);
    const split=el('details','split-options');split.append(el('summary',null,t('分栏打开','Split workspace')));const choices=el('div','actions');
    for(const [slot,label] of [['left',t('在左窗格打开','Open in left pane')],['right',t('在右窗格打开','Open in right pane')]])choices.append(track(button(label,'columns-2',()=>openOriginal(s,slot))));split.append(choices);web.append(split);root.append(web);
    const auth=section(t('账号','Account'));auth.append(el('p','subtle',t('密码和验证码仅在原生窗口或原站输入。','Enter passwords and verification codes only in the native dialog or on the original site.')));const a=el('div','actions');
    for(const [op,img,label] of [['nativeLogin','key-round',t('登录','Sign in')],['nativeRestore','shield-check',t('验证已存会话','Verify saved session')]])a.append(track(button(label,img,()=>authAction(op,s))));
    a.append(button(t('退出此账号','Sign out of this account'),'log-out',()=>serverAction('logout',s),'btn danger'));auth.append(a);root.append(auth);
    if(!state.standalone){const manage=section(t('服务器记录','Server record'));manage.append(button(t('移除服务器','Remove server'),'trash-2',()=>serverAction('remove',s),'btn danger'));root.append(manage);}
    const update=()=>{for(const b of controls)b.disabled=!s.selected||state.standalone&&(!managedReady(s)||Boolean(state.hostedBusy));};
    const unwatch=state.standalone?watchHosted(update):()=>{};state.disposers.push(unwatch);update();return unwatch;
  }
  async function serverAction(op,s,extra={}) {
    const now=selected();if(!native || !state.editionKnown || !s || !now || now.id!==s.id || now.authEpoch!==s.authEpoch || now.cleanup || state.standalone&&['connect','disconnect','remove','rename','add'].includes(op))return;
    if(actionBusy){warn(M.fail('busy'));return;}actionBusy=true;
    try {await call(op,{serverId:s.id,...extra});}catch(e){if(!document.hidden)warn(e);}finally{actionBusy=false;if(state.standalone)await syncHostedRegistry(true);else await refresh();}
  }
  async function openOriginal(s,mode){if(!s?.selected||s.cleanup)return;if(state.standalone&&!managedReady(s)){warn(M.fail('hostedNotReady'));return;}return serverAction('open',s,mode==='left'||mode==='right'?{slot:mode}:mode?{mode}:{});}
  async function openDownloads(){
    if(native){try{await call('focusManager');}catch(e){warn(e);return;}if(document.hidden)return;}
    navigate('downloads');
  }
  function applyBindings(settings){
    const defaults=globalThis.NFShortcuts?.defaults || {};
    keyBindings=Object.fromEntries(Object.entries(defaults).map(([key,value])=>[key,settings?.[key]?.value ?? value]));
  }
  async function authAction(op,s,method) {
    if(actionBusy||!s.selected||s.cleanup||selected()?.id!==s.id||state.standalone&&!managedReady(s))return;actionBusy=true;
    let outcome;try{const data=await call(op,{serverId:s.id,...(method?{method}:{})});outcome=data?.status;}catch(e){warn(e);}finally{actionBusy=false;if(state.standalone)await syncHostedRegistry(true);else await refresh();}
    if(document.hidden||selected()?.id!==s.id||selected()?.authEpoch!==s.authEpoch)return;
    if(outcome==='mfa')mfaDialog(s);else if(outcome==='originalSite')notify('请在原页完成登录。','Complete sign-in on the original site.');else if(outcome==='verified')notify('宿主已验证身份。','The native host verified the identity.');else if(outcome==='cancelled')notify('登录已取消。','Sign-in cancelled.');
  }
  async function diagnosticsDialog(){
    if(state.screen!=='settings')return;
    const inner=modal(t('诊断摘要','Diagnostic summary')),instance=modalEpoch;
    const live=()=>instance===modalEpoch && $('dialog').open;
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
    if(state.standalone||native&&!state.editionKnown)return;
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
        const raw=s?await call('rename',{serverId:s.id,name:label}):await call('add',{url:canonical,...(label?{name:label}:{})});const saved=M.serverView(raw);if(instance!==modalEpoch)return;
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
    if($('dialog').open)return;
    const cmd=globalThis.NFShortcuts?.match(e,keyBindings,prefs.shortcutMode);
    if(cmd==='keyDownloads'){e.preventDefault();openDownloads();return;}
    if(native && (cmd==='keyNextTab'||cmd==='keyPrevTab') && state.panes.some(p=>p.mainTab)){
      e.preventDefault();const tabs=[null,...state.panes.filter(p=>p.mainTab)], index=Math.max(0,tabs.findIndex(p=>p?.active));
      const next=tabs[(index+(cmd==='keyNextTab'?1:tabs.length-1))%tabs.length];
      (next?call('focusPane',{paneId:next.paneId}):call('focusManager')).then(()=>refresh()).catch(warn);return;
    }
    if(native && cmd==='keyCloseTab'){const p=state.panes.find(p=>p.mainTab&&p.active);if(p){e.preventDefault();call('closePane',{paneId:p.paneId}).then(()=>refresh()).catch(warn);}return;}
    const action=M.shellShortcut(e,prefs.shortcutMode);if(!action||action==='add'&&(state.standalone||native&&!state.editionKnown))return;e.preventDefault();if(action==='add')serverDialog(null);else navigate(action);
  });
  window.addEventListener('connector:open-downloads',openDownloads);
  window.addEventListener('connector:download-started',()=>{if(document.hidden)return;const b=$('downloads-top');b.classList.remove('download-arrival');void b.offsetWidth;b.classList.add('download-arrival');});
  window.addEventListener('connector:shortcut-unavailable',()=>notify('此页面未提供该操作。','This page does not expose that action.'));
  // Focus can move to a native child view without the manager window leaving the screen.
  // A return to visibility re-reads host state; ordinary focus changes do not rebuild the page.
  if(native){
    const refreshVisible=()=>{
      if(document.hidden){clearTimeout(hostedTimer);return;}
      if(state.standalone&&state.editionKnown){syncHostedRegistry(true).then(()=>{if(localVisible())readHosted();});}
      else refresh({appearance:true});
    };
    window.addEventListener('focus',()=>{
      if(!state.known || !state.panesKnown)refreshVisible();
      else {consumeNotice();if(localVisible())readHosted();}
    });
    document.addEventListener('visibilitychange',refreshVisible);
    window.addEventListener('pageshow',e=>{if(e.persisted)refreshVisible();});
  }
  window.addEventListener('languagechange',()=>{applyPrefs(prefs);draw();});
  draw();if(native)refresh({appearance:true});
})();
