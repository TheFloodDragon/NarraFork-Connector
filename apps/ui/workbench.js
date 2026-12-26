(() => {
  'use strict';
  const M = globalThis.NFModel, invoke = M.trustedInvoke(window), call = M.client(invoke), native = Boolean(invoke);
  const $ = id => document.getElementById(id), el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className=cls; if (text != null) e.textContent=text; return e; };
  const icon = name => { const i = el('img','icon'); i.src=`icons/${name}.svg`; i.alt=''; i.draggable=false; return i; };
  const previewKey='nf.connector.preview.appearance.v1';
  let prefs=M.appearance({}), language='en';
  if (!native) { try { prefs=M.appearance(JSON.parse(localStorage.getItem(previewKey) || '{}')); } catch { /* File previews may reject storage. */ } }
  const state={screen:'home', tab:'details', selected:null, servers:[], panes:[], query:'', known:false, panesKnown:false, loadError:null, paneError:null, ratio:50, focus:null, view:0, load:0, refreshing:0, disposers:[], settingsView:{},mobileHistory:[],
    editionKnown:!native,standalone:false,mobile:null,editionError:null,hosted:null,hostedError:null,hostedActionError:null,hostedBusy:null,accountRevision:0};
  let announcement, redrawQueued=false, actionBusy=false, dialogResolve=null, dialogOrigin=null, modalEpoch=0;
  const hostedWatchers=new Set();
  let editionRead=null,hostedTimer,hostedReading=null,hostedSerial=0,hostedSync=null,hostedSyncAgain=false,hostedSyncAt=0,hostedRegistryKey=null,hostedRail=null;
  let mobileRefreshRead=null,mobileRefreshQueued=false,mobileServersPending=false,mobileTabsPending=false,mobileComposing=false;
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
  const pages={home:['工作台','Workbench'],servers:['服务器','Servers'],layout:['窗口布局','Window layout'],inbox:['收件箱','Inbox'],downloads:['下载中心','Download center'],settings:['设置','Settings']};
  const navigation=[['home','layout-dashboard'],['servers','server'],['layout','columns-2',['工作区','Workspace']],['inbox','inbox'],['downloads','archive-restore'],['settings','settings-2']];
  let keyBindings = {...globalThis.NFShortcuts?.defaults};
  let saveShortcut = null;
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
    notVerified:['当前账号尚未核验；请验证会话后重试。','The current account is unverified. Verify the session and retry.'],
    foregroundConsentRequired:['请在前台管理器中确认旧版实时连接。','Confirm legacy streaming in the foreground manager.'],
    unknownServer:['该服务器已移除，请刷新列表。','That server has been removed. Refresh the list.'],
    unverified_layout_context:['需要重新验证每台服务器的当前账号才能保存布局。','Verify the current account on each server before saving its layout.'],
    layout_withheld:['部分账号尚未验证，不能覆盖已有布局。','Some accounts are unverified; the saved layout cannot be replaced.'],
    layout_revision_conflict:['布局已变化。请刷新后重新查看。','The layout has changed. Refresh to review it again.'],
    operationNotAllowed:['此版本的原生宿主尚未提供该操作。','This operation is not available in this native host.'],
    nativeGestureRequired:['需要从原生窗口发起此操作。','Start this action from the native window.'],
    identityModeConflict:['当前会话身份不一致。请核对账号，必要时注销旧账号后重试。','The current session identities do not match. Check the account and sign out of the old account if needed before retrying.'],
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
    hostedStorageUnavailable:['无法读写服务数据。请检查初始化时选定的目录是否可用，并确认当前账号有读写权限。','Cannot read or write service data. Check that the folder selected during setup is available and that your account can read and write it.'],
    hostedSettingsInvalid:['本机服务配置无效。请检查数据目录中的配置文件，修复后重启连接器。','The local service configuration is invalid. Check the configuration files in the data folder and restart Connector after correcting them.'],
    hostedServerSettingsInvalid:['无法读取 NarraFork 服务设置。请检查服务设置文件的格式，修复后重新启动服务。','Cannot read NarraFork service settings. Check the settings file format and start the service again after correcting it.'],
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
  const loginLabels={locked:['设备已锁定','Device locked'],cleanup:['正在清理账号','Clearing account'],disconnected:['已断开 · 待核验','Disconnected · unverified'],offline:['离线 · 待核验','Offline · unverified'],checking:['正在核验','Checking identity'],verified:['已登录 · 已核验','Signed in · verified'],unverified:['身份待核验','Identity unverified'],webUnknown:['已选择网页登录 · 状态待核验','Web sign-in selected · state unknown'],signedOut:['未登录','Not signed in'],mfa:['需完成额外验证','Complete additional verification'],expired:['核验已失效 · 请重新验证','Verification expired · verify again'],unavailable:['暂时无法核验','Verification unavailable'],mismatch:['身份冲突 · 请先清理旧账号','Identity mismatch · clear the old account']};
  const loginStatus = s=>nameOf(loginLabels[s.loginState] || loginLabels.unverified);
  const loginMode = s=>s.loginMode==='web'?t('原站网页登录 · 原生 /me 核验','Original-site web sign-in · native /me'):s.loginMode==='native'?t('原生登录 · 同站 /me 核验','Native sign-in · same-site /me'):t('未选择登录方式','No sign-in method selected');
  const account = s=>M.verifiedIdentity(s)?`${s.userId} · ${loginStatus(s)}`:loginStatus(s);
  const boundAccount = s=>s.userId&&!['locked','cleanup','mismatch'].includes(s.loginState)?s.userId:t('无可展示的身份','No identity available');
  function verifiedTime(s){return Number.isSafeInteger(s.verifiedAt)&&s.verifiedAt>0?new Intl.DateTimeFormat(language,{dateStyle:'medium',timeStyle:'short'}).format(s.verifiedAt):t('尚无成功核验','No successful verification');}
  function dispose() {saveShortcut=null;for (const f of state.disposers.splice(0)) { try { f(); } catch { /* disposed */ } } ++state.view;}
  function settingsScope(server) {
    return JSON.stringify(server?[server.id,server.profile??null,server.authEpoch??null,server.userId??null,server.selected??null,server.url??null]:[null]);
  }
  function settingsViewFor(server) {
    const owner=settingsScope(server);
    if(state.settingsOwner!==owner){state.settingsOwner=owner;state.settingsView={};}
    return state.settingsView;
  }
  function forgetSettingsPresentation(){state.settingsView={};state.settingsOwner=null;}
  document.addEventListener('visibilitychange',()=>{if(document.hidden)forgetSettingsPresentation();});
  window.addEventListener('pagehide',forgetSettingsPresentation);
  function rememberSettingsPresentation(root,view) {
    if(document.hidden){forgetSettingsPresentation();return;}
    view.scrollTop=$('workspace').scrollTop;
    const active=document.activeElement;if(!root.contains(active))return;
    if(active.id==='settings-search')view.focusId=active.id;else delete view.focusId;
    const row=active.closest?.('[data-setting-key]');if(row)view.returnKey=row.getAttribute('data-setting-key');
    const result=active.getAttribute?.('data-setting-result');if(result)view.returnKey=result;
    const category=active.getAttribute?.('data-setting-category');if(category)view.focusCategory=category;
  }
  function restoreSettingsPresentation(root,view) {
    const main=$('workspace');if(Number.isFinite(view.scrollTop)&&view.scrollTop>=0)main.scrollTop=view.scrollTop;
    let target=view.focusId==='settings-search'?root.querySelector('#settings-search'):null;
    const narrow=window.matchMedia('(max-width:47rem)').matches;
    if(!target&&view.returnKey){
      if(narrow&&!view.mobileDetail)target=root.querySelector(`[data-setting-result="${view.returnKey}"]`);
      else {
        const row=root.querySelector(`[data-setting-key="${view.returnKey}"]`),control=row?.querySelector('[data-setting-instant]')||row?.querySelector('button');
        target=control&&!control.disabled?control:row;
      }
    }
    if(!target&&view.focusCategory)target=root.querySelector(`[data-setting-category="${view.focusCategory}"]`);
    if(target&&!target.disabled)target.focus({preventScroll:true});
  }
  function context(root, server) {
    const ticket=state.view,settingsView=state.screen==='settings'?settingsViewFor(server):state.settingsView;
    const current=()=>ticket===state.view && !document.hidden && (!server || state.servers.some(s=>s.id===server.id &&
      s.authEpoch===server.authEpoch && s.userId===server.userId && s.selected===server.selected && s.profile===server.profile && s.url===server.url && s.loginMode===server.loginMode && s.loginState===server.loginState && !s.cleanup));
    if(state.screen==='settings') {
      const rememberFocus=()=>{if(current())rememberSettingsPresentation(root,settingsView);};
      root.addEventListener('focusin',rememberFocus);
      state.disposers.push(()=>{root.removeEventListener('focusin',rememberFocus);rememberSettingsPresentation(root,settingsView);});
    }
    return {root,server,native,standalone:state.standalone,
      windowsNotifications:native && state.editionKnown && !state.mobile && !window.NFMobileHost && typeof window.__TAURI__?.core?.invoke==='function',
      approvalServer:state.standalone&&state.servers.length===1?state.servers[0]:null,
      currentApprovalServer:()=>state.standalone&&state.servers.length===1?state.servers[0]:null,registryKnown:state.known,servers:state.servers,panes:state.panes,ratio:state.ratio,maxPanes:prefs.maxPanes,restoreEnabled:prefs.restoreLayout,
      hostedState:()=>({status:state.hosted,error:state.hostedError,actionError:state.hostedActionError,busy:state.hostedBusy}),
      watchHosted,localVisible,readHosted:()=>readHosted(true),hostedAction,managedReady,openManaged:()=>openOriginal(managedServer()),
      mobile:state.mobile,
      focusedPane:state.focus,focusPaneId:id=>{state.focus=id;},setRatio:r=>{state.ratio=r;},goLayout:()=>navigate('layout'),
      t,notify,error,confirm:ask,model:M,refresh:()=>refresh(),openOriginal:()=>openOriginal(server),
      call:(op,args)=>call(op,args),onDispose:f=>{if(typeof f==='function'&&state.view===ticket)state.disposers.push(f);},current,
      registerSave:command=>{
        if(!current())return;
        if(!command||typeof command.save!=='function'||command.owner?.ownerDocument!==document){saveShortcut=null;return;}
        const owner=command.owner;
        const live=()=>current()&&state.screen==='settings'&&!document.hidden&&root.contains(owner)&&owner.isConnected&&
          (!native||state.panesKnown&&!state.panes.some(p=>p.mainTab&&p.active))&&
          !owner.closest('[hidden],[inert],[aria-hidden="true"]')&&
          (typeof owner.checkVisibility==='function'?owner.checkVisibility({visibilityProperty:true,opacityProperty:true}):
            owner.getClientRects().length>0&&getComputedStyle(owner).visibility==='visible');
        saveShortcut={owner,current:live,save:()=>live()?command.save():false};
      },
      settingsView,openSettingsScope:id=>{if(current()&&state.screen==='settings')navigate('settings',id);},
      openDiagnostics:()=>{if(current())return diagnosticsDialog();},
      openAssets:()=>{if(current()&&server)navigate('server',server.id,'assets');},
      renderPreviewAppearance:container=>{if(!native&&current())drawAppearance(container);},
      renderPreviewWorkspace:container=>{if(!native&&current())drawPreviewWorkspace(container);},
      onConfirmedPolicy:v=>{if(!server)acceptGlobalPolicy(v);},
      onAppearance:v=>{const previous=language;applyPrefs(v);if(language!==previous)queueDraw();},onSettings:s=>{if(!server)applyBindings(s);}
    };
  }
  function queueDraw(){if(redrawQueued)return;redrawQueued=true;const scope=state.selected,screen=state.screen,top=$('workspace').scrollTop;queueMicrotask(()=>{redrawQueued=false;const preserve=screen==='settings'&&state.screen===screen&&state.selected===scope;draw();if(preserve)$('workspace').scrollTop=top;});}
  let appliedPolicyRevision=-1;
  function acceptGlobalPolicy(reply) {
    if(!native||reply?.scope!=='global'||reply.serverId!==null||!Number.isSafeInteger(reply.revision)||reply.revision<0||reply.revision<appliedPolicyRevision)return;
    const next=M.policyAppearance(reply),previous=language;
    appliedPolicyRevision=reply.revision;applyPrefs(next);applyBindings(reply.settings);
    if(language!==previous&&!document.hidden)queueDraw();
  }
  function section(title) {const s=el('section','section'),h=el('div','section-head');h.append(el('h2','section-title',title));s.append(h);return s;}
  function note(text,other='') {return el('p','status-note '+other,text);}
  function offlineStrip() {const strip=el('div','preview-strip');strip.append(icon('info'),el('p',null,t('浏览器预览：未连接本机宿主，无法读取服务器或打开原页。','Browser preview: no native host is attached. Server records and original pages are unavailable.')));return strip;}
  function navigateNative(page,serverId=null) {
    if(!state.mobile?.nativeNavigation || document.hidden || actionBusy)return;
    if(serverId && !state.servers.some(s=>s.id===serverId))return;
    actionBusy=true;
    call('mobile.navigate',serverId?{page,serverId}:{page})
      .catch(e=>{if(!document.hidden)warn(e);}).finally(()=>{actionBusy=false;queueMobileRefresh();});
  }
  function validMobileHistory(entry){
    if(!state.mobile||!entry||typeof entry!=='object'||Array.isArray(entry)||entry.tab!=='details')return false;
    if(entry.screen==='server')return M.id(entry.selected)&&state.known&&state.servers.some(s=>s.id===entry.selected);
    if(!Object.hasOwn(pages,entry.screen)||entry.selected!==null||entry.screen==='settings')return false;
    return !(entry.screen==='layout'&&!state.mobile.tabs||entry.screen==='downloads'&&!state.mobile.downloads||
      entry.screen==='inbox'&&!state.mobile.nativeNavigation);
  }
  function pruneMobileHistory(){
    if(state.mobile)state.mobileHistory=state.mobileHistory.filter(validMobileHistory);
  }
  function navigate(screen, id=null, tab='details', noticeNarrator=null) {
    if(native&&!state.editionKnown)return;
    if(state.mobile) {
      if(screen==='layout'&&!state.mobile.tabs || screen==='downloads'&&!state.mobile.downloads)return;
      if(screen==='settings')return navigateNative('settings',id);
      if(screen==='server' && tab!=='details') {
        const row=state.servers.find(s=>s.id===id);
        if(!row || row.cleanup || !row.selected && tab!=='settings')return;
        if(['inbox','reader','settings'].includes(tab))navigateNative(tab,id);
        return;
      }
    }
    if (state.standalone && (screen==='settings' || screen==='server' && tab==='settings')) {screen='settings';id=null;tab='details';}
    if (!Object.hasOwn(pages,screen) && screen!=='server') return;
    if (screen==='server' && tab==='settings') {screen='settings';tab='details';}
    if ((screen==='server' || screen==='settings' && id!==null) && !state.servers.some(s=>s.id===id)) return;
    if ($('dialog').open) closeDialog(false);
    const from=state.screen;
    if(state.mobile&&!noticeNarrator){
      pruneMobileHistory();
      const previous={screen:from,tab:state.tab,selected:state.selected};
      if(screen==='home')state.mobileHistory=[];
      else if((from!==screen||state.selected!==id||state.tab!==tab)&&validMobileHistory(previous))state.mobileHistory.push(previous);
    }
    if (screen !== 'server' || tab !== 'reader' || id !== state.selected || noticeNarrator) state.resumeTarget = null;
    state.screen=screen;state.tab=Object.hasOwn(tabs,tab)?tab:'details';state.selected=screen==='server'||screen==='settings'?id:null;
    draw(noticeNarrator);const main=$('workspace');main.scrollTop=0;
    if(from==='server'||screen==='server'){main.classList.remove('changing');void main.offsetWidth;main.classList.add('changing');}
    $('page-title').focus({preventScroll:true});
  }
  async function ensureEdition() {
    if(state.editionKnown)return true;
    if(editionRead)return editionRead;
    editionRead=(async()=>{
      try {
        const data=await call('edition');
        if(window.NFMobileHost && !data.mobile)throw M.fail('invalidCoreReply');
        state.standalone=data.standalone;state.mobile=data.mobile??null;state.editionKnown=true;state.editionError=null;
      } catch(e) {
        if(!window.NFMobileHost&&e.code==='operationNotAllowed'){state.standalone=false;state.editionKnown=true;state.editionError=null;}
        else state.editionError=e;
      }
      return state.editionKnown;
    })();
    try{return await editionRead;}finally{editionRead=null;}
  }
  function serverSnapshot(raw) {
    const records=M.servers(raw);
    if(state.standalone && records.length>1)throw M.fail('invalidCoreReply');
    return records;
  }
  async function refreshTabs(){
    if(!state.standalone)return refresh({appearance:!state.editionKnown});
    const wasRemote=!localVisible();
    await syncHostedRegistry(true);
    if(wasRemote&&localVisible())await readHosted();
  }
  function renderDesktopTabs() {
    const strip=$('desktop-tabs');
    if(!state.editionKnown||state.mobile){strip.replaceChildren();strip.hidden=true;return;}
    globalThis.NFDesktopTabs?.render({root:strip,t,panes:state.panes,servers:state.servers,native,call,refresh:refreshTabs,onError:warn});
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
  async function readHosted(force=false) {
    if(!localVisible()||state.hostedBusy)return;
    // An older read invalidated by an action must not block polling for the new task.
    if(hostedReading===hostedSerial&&!force)return;
    clearTimeout(hostedTimer);
    const ticket=++hostedSerial;hostedReading=ticket;
    try {
      const data=await call('hosted.status');if(ticket!==hostedSerial||!localVisible())return;
      state.hosted=data;state.hostedError=null;if(force)state.hostedActionError=null;publishHosted();
      // Ready can precede registration of the new port. A manual refresh always checks both snapshots.
      if(force||hostedRegistryKey!==serviceKey() || data.phase==='running'&&!managedReady()&&Date.now()-hostedSyncAt>=2400)await syncHostedRegistry(force);
    }catch(e){if(ticket===hostedSerial&&localVisible()){state.hostedError=e;publishHosted();}}
    finally{if(hostedReading===ticket)hostedReading=null;if(ticket===hostedSerial)scheduleHosted();}
  }
  async function syncHostedRegistry(force=false) {
    if(!native||!state.standalone||document.hidden||!force&&!localVisible())return;
    // A tab event can supersede the very first refresh. A partial sync cannot mount the Manager.
    if(!state.hosted&&!state.hostedError)return refresh({appearance:true});
    if(hostedSync){if(force)hostedSyncAgain=true;return hostedSync;}
    hostedSync=(async()=>{
      const ticket=++state.load,previous=selected();
      const [ss,pp,geometry]=await Promise.allSettled([call('list').then(serverSnapshot),call('panes').then(M.panes),call('paneGeometry')]);
      if(ticket!==state.load||document.hidden)return;
      const records=ss.status==='fulfilled'?ss.value:[],next=records.find(s=>s.id===state.selected) || records[0] || null;
      const identity=s=>s?JSON.stringify([s.id,s.profile??null,s.authEpoch,s.userId,s.selected,s.cleanup,s.url,s.loginMode,s.loginState]):null;
      const privateChanged=(state.screen==='inbox'||state.screen==='server'&&['reader','inbox','assets'].includes(state.tab))&&identity(previous)!==identity(next);
      // A changed identity retires private views; global editors and the service form are not rebuilt by polling.
      if(privateChanged)dispose();
      state.loadError=ss.status==='rejected'?ss.reason:null;state.known=ss.status==='fulfilled';state.servers=records;
      state.paneError=pp.status==='rejected'?pp.reason:null;state.panesKnown=pp.status==='fulfilled';if(state.panesKnown)state.panes=pp.value;
      state.ratio=geometry.status==='fulfilled'&&Number.isInteger(geometry.value?.ratio)&&geometry.value.ratio>=20&&geometry.value.ratio<=80?geometry.value.ratio:null;
      state.focus=geometry.status==='fulfilled'&&state.panes.some(p=>p.paneId===geometry.value?.focusedPane)?geometry.value.focusedPane:null;
      hostedSyncAt=Date.now();hostedRegistryKey=serviceKey();
      if(privateChanged){if(state.screen==='server'&&!records.some(s=>s.id===state.selected)){state.screen='servers';state.selected=null;state.tab='details';}draw();}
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
  async function refresh({appearance=false,mobileAutomatic=false}={}) {
    const mobileView=state.view;
    if (!native || document.hidden) { if(!native)draw(); return; }
    if(!await ensureEdition()){draw();return;}
    if(mobileAutomatic&&(!mobileAutoReady()||!mobileServersScreen()))return false;
    // The page-level refresh must preserve the same drafts as the service-card refresh.
    if(state.standalone&&$('hosted-phase')&&(state.hosted||state.hostedError)){
      const [,pref]=await Promise.allSettled([readHosted(true),appearance?call('policy.get',{scope:'global'}):null]);
      if(!document.hidden&&pref.status==='fulfilled'&&pref.value)acceptGlobalPolicy(pref.value);
      if(appearance)consumeNotice();
      return;
    }
    const ticket=++state.load,hostedTicket=state.standalone?++hostedSerial:0;clearTimeout(hostedTimer);
    const readPanes=!state.mobile||state.mobile.tabs;let snapshots;
    state.refreshing++;
    try{
      snapshots=await Promise.allSettled([
        call('list').then(serverSnapshot),readPanes?call('panes').then(M.panes):[],
        appearance?call('policy.get',{scope:'global'}):null,readPanes?call('paneGeometry'):null,
        state.standalone?call('hosted.status'):null
      ]);
    }finally{state.refreshing=Math.max(0,state.refreshing-1);queueMobileRefresh();}
    const [ss,pp,pref,geometry,hosted]=snapshots;
    if (ticket!==state.load || document.hidden || mobileAutomatic&&(mobileView!==state.view||!mobileAutoReady()||!mobileServersScreen())) return false;
    // Release interests under their original identity, before replacing the authoritative records.
    dispose();
    if(pref.status==='fulfilled' && pref.value)acceptGlobalPolicy(pref.value);
    state.loadError=ss.status==='rejected'?ss.reason:null;state.known=ss.status==='fulfilled';state.servers=state.known?ss.value:[];
    if(state.mobile&&state.known)pruneMobileHistory();
    // Native panes and registry are separate snapshots. Never drop a live pane to make them agree.
    state.paneError=pp.status==='rejected'?pp.reason:null;state.panesKnown=pp.status==='fulfilled';
    state.panes=state.panesKnown?pp.value:state.standalone?state.panes:[];
    state.ratio=geometry.status==='fulfilled' && Number.isInteger(geometry.value?.ratio) && geometry.value.ratio>=20 && geometry.value.ratio<=80 ? geometry.value.ratio : null;
    state.focus=geometry.status==='fulfilled' && state.panes.some(p=>p.paneId===geometry.value?.focusedPane) ? geometry.value.focusedPane : null;
    const readerOwner=selected();
    if (!readerOwner?.selected || readerOwner.cleanup || state.resumeTarget?.scope !== settingsScope(readerOwner)) state.resumeTarget=null;
    if(state.standalone&&hostedTicket===hostedSerial){state.hosted=hosted.status==='fulfilled'?hosted.value:state.hosted;state.hostedError=hosted.status==='rejected'?hosted.reason:null;hostedRegistryKey=serviceKey();hostedSyncAt=Date.now();}
    if(state.selected && !state.servers.some(s=>s.id===state.selected)){
      state.selected=null;state.tab='details';
      if(state.screen==='settings'){
        state.settingsView={};
        notify('已无法读取所选服务器，已返回本机设置。','The selected server is unavailable. Returned to device settings.');
      }else state.screen='servers';
    }
    draw();scheduleHosted();
    if(appearance)consumeNotice();
    return true;
  }
  function mobileInputBusy(){
    const active=document.activeElement,body=$('page-body'),tabs=body.querySelector('.mobile-tab-manager');
    return Boolean(mobileComposing||$('dialog').open||active?.isContentEditable||
      active?.matches?.('input,textarea,select,[contenteditable="true"]')||active?.closest?.('form')||tabs?.contains(active)||
      active?.matches?.('button,a[href],summary')||
      window.visualViewport&&window.visualViewport.height<window.innerHeight*.72);
  }
  const mobileServersScreen=()=>['home','servers','server'].includes(state.screen)&&(state.screen!=='server'||state.tab==='details');
  const mobileTabsScreen=()=>state.mobile?.tabs&&['home','layout'].includes(state.screen);
  const mobileAutoReady=()=>native&&state.editionKnown&&state.mobile&&!document.hidden&&!actionBusy&&!state.refreshing&&!redrawQueued&&!mobileInputBusy();
  function queueMobileRefresh(){
    if(!native||!state.mobile||document.hidden||mobileRefreshQueued||mobileRefreshRead||!mobileServersPending&&!mobileTabsPending)return;
    mobileRefreshQueued=true;
    queueMicrotask(()=>{mobileRefreshQueued=false;drainMobileRefresh().catch(e=>{if(!document.hidden)warn(e);});});
  }
  async function drainMobileRefresh(){
    if(mobileRefreshRead)return mobileRefreshRead;
    if(!mobileAutoReady())return;
    const servers=mobileServersPending&&mobileServersScreen(),tabs=mobileTabsPending&&mobileTabsScreen();
    if(!servers&&!tabs)return;
    const coversTabs=servers&&state.mobile.tabs&&mobileTabsPending;
    if(servers){mobileServersPending=false;if(state.mobile.tabs)mobileTabsPending=false;}else mobileTabsPending=false;
    mobileRefreshRead=(async()=>{
      const committed=await (servers?refresh({mobileAutomatic:true}):readMobileTabs());
      // A late input, focus change or navigation defers the event, not just this stale reply.
      if(!committed){if(servers)mobileServersPending=true;if(tabs||coversTabs)mobileTabsPending=true;}
    })();
    try{await mobileRefreshRead;}finally{mobileRefreshRead=null;queueMobileRefresh();}
  }
  function refreshMobileServers(){
    if(!native||!state.mobile)return;
    mobileServersPending=true;return drainMobileRefresh();
  }
  function refreshMobileTabs(){
    if(!native||!state.mobile?.tabs)return;
    mobileTabsPending=true;return drainMobileRefresh();
  }
  async function readMobileTabs(){
    const view=state.view,load=state.load;
    const [panes,geometry]=await Promise.allSettled([call('panes').then(M.panes),call('paneGeometry')]);
    if(view!==state.view||load!==state.load||!mobileAutoReady()||!mobileTabsScreen())return false;
    state.paneError=panes.status==='rejected'?panes.reason:null;state.panesKnown=panes.status==='fulfilled';
    state.panes=panes.status==='fulfilled'?panes.value:[];
    state.ratio=geometry.status==='fulfilled'&&Number.isInteger(geometry.value?.ratio)&&geometry.value.ratio>=20&&geometry.value.ratio<=80?geometry.value.ratio:50;
    state.focus=geometry.status==='fulfilled'&&state.panes.some(p=>p.paneId===geometry.value?.focusedPane)?geometry.value.focusedPane:null;
    chrome();
    const existing=$('page-body').querySelector('.mobile-tab-manager');
    if(existing){const holder=el('div');drawMobileTabs(holder,state.screen==='layout');existing.replaceWith(holder.firstElementChild);}
    return true;
  }
  if(native){
    document.addEventListener('compositionstart',()=>{if(state.mobile)mobileComposing=true;},true);
    document.addEventListener('compositionend',()=>{mobileComposing=false;queueMobileRefresh();},true);
    document.addEventListener('focusout',()=>{mobileComposing=false;queueMobileRefresh();},true);
    for(const event of ['input','change'])document.addEventListener(event,queueMobileRefresh,true);
    $('dialog').addEventListener('close',queueMobileRefresh);
    window.addEventListener('focus',queueMobileRefresh);
    window.visualViewport?.addEventListener?.('resize',queueMobileRefresh);
    document.addEventListener('visibilitychange',()=>{if(document.hidden)mobileComposing=false;else queueMobileRefresh();});
    window.addEventListener('pagehide',()=>{mobileComposing=false;});
  }
  let takingNotice=false, rerunNotice=false;
  async function consumeNotice(){
    if(!native || state.mobile || !state.known || document.hidden)return;
    if($('dialog').open){rerunNotice=true;return;}
    if(takingNotice){rerunNotice=true;return;}takingNotice=true;rerunNotice=false;
    const ticket=state.view, load=state.load;
    try{
      const notice=await call('takeNotice');
      if(ticket!==state.view || load!==state.load || document.hidden || $('dialog').open)return;
      if(notice?.status==='decision') {
        const status=M.noticeDecision(notice,state.servers), labels={
          success:['决定已提交成功。','Decision submitted successfully.'],
          changed:['内容已变化，请重新查看；未自动重试。','Content changed. Review it again; no automatic retry.'],
          denied:['当前不允许此决定；未自动重试。','This decision is not allowed; no automatic retry.'],
          gone:['请求已失效或已处理。','The request is no longer available or was handled elsewhere.'],
          unknown:['提交结果待核实，请查看原站；未自动重试。','Submission result is uncertain. Check the original site; no automatic retry.'],
          unavailable:['当前无法处理，请查看详情。','This action is unavailable. Check the details.']
        };
        if(status)notify(...labels[status]);
        return;
      }
      const reader=M.noticeReader(notice,state.servers);
      if(reader){navigate('server',reader.serverId,'reader',reader.narratorId);return;}
      const id=M.noticeInbox(notice,state.servers);if(id)navigate('server',id,'inbox');
    }catch{ /* Older hosts have no notification activation queue. */ }
    finally{takingNotice=false;if(rerunNotice){rerunNotice=false;queueMicrotask(consumeNotice);}}
  }
function stateTag(s){return tag(status(s),s.cleanup?'pending':s.selected?'selected':'');}
function railList(){
  const list=$('server-list');list.replaceChildren();hostedRail=null;
  if(state.standalone){
    const b=el('button','rail-server'),words=el('span','identity'),name=el('strong'),url=el('small'),meta=el('small');b.type='button';
    if(state.screen==='server')b.setAttribute('aria-current','true');words.append(name,url,meta);b.append(icon('server'),words);
    b.onclick=()=>{const s=managedServer();if(s)navigate('server',s.id);else navigate('servers');};list.append(b);
    hostedRail={button:b,name,url,meta};updateHostedChrome();return;
  }
  if(!state.servers.length){
    list.append(el('p','rail-empty',!native?t('预览不读取本机清单。','Local records are unavailable in preview.'):state.loadError?t('无法读取服务器清单。','Server directory unavailable.'):!state.known?t('读取中…','Reading…'):t('添加服务器后会显示在这里。','Saved servers appear here.')));
    return;
  }
  const visible=state.servers.slice(0,6), active=selected();
  if(active && !visible.includes(active))visible[visible.length-1]=active;
  for(const s of visible){
    const b=el('button','rail-server');b.type='button';b.title=`${s.name} · ${status(s)} · ${account(s)}`;
    b.setAttribute('aria-label',b.title);if(s.id===state.selected)b.setAttribute('aria-current','true');
    const words=el('span','identity');words.append(el('strong',null,s.name));
    const dot=el('span',`connection-dot${s.cleanup?' pending':s.selected?' selected':''}`);dot.setAttribute('aria-hidden','true');
    b.append(dot,words);b.onclick=()=>navigate('server',s.id);list.append(b);
  }
  if(state.servers.length>visible.length)list.append(button(t('查看所有服务器','View all servers'),'chevron-right',()=>navigate('servers'),'rail-link'));
}
function drawNavigation(nav,compact){
  nav.replaceChildren();nav.setAttribute('aria-label',t('本机工作台','Local workspace'));
  const active=state.screen==='server'?(state.tab==='inbox'?'inbox':'servers'):state.standalone&&state.screen==='home'?'servers':state.screen;
  for(const [key,image,label] of navigation){
    if(native&&!state.editionKnown)continue;
    if(state.standalone&&key==='home')continue;
    if(state.mobile && (key==='layout'&&!state.mobile.tabs || key==='downloads'&&!state.mobile.downloads ||
        (key==='settings'||key==='inbox')&&!state.mobile.nativeNavigation))continue;
    if(compact&&!state.mobile&&(key==='layout'||key==='downloads'))continue;
    const mobileLabels={home:['首页','Home'],layout:['标签','Tabs'],downloads:['下载','Files']};
    const accessible=nameOf(label||pages[key]);
    const caption=compact&&state.mobile&&mobileLabels[key]?nameOf(mobileLabels[key]):accessible;
    const b=button(state.standalone&&key==='servers'?t('服务状态','Service status'):caption,image,()=>navigate(key),'rail-link');b.id=`${compact?'mobile':'nav'}-${key}`;
    if(compact&&state.mobile&&mobileLabels[key]){b.title=accessible;b.setAttribute('aria-label',accessible);}
    if(active===key)b.setAttribute('aria-current','page');nav.append(b);
  }
  if(compact&&state.mobile)nav.style.gridTemplateColumns=`repeat(${nav.childElementCount},minmax(0,1fr))`;
}
function chrome(){
  renderDesktopTabs();
    document.documentElement.dataset.screen=state.screen;document.documentElement.dataset.edition=state.standalone?'standalone':state.editionKnown?'standard':'unknown';
    document.documentElement.dataset.mobile=state.mobile?.platform||'none';
    $('skip').textContent=t('跳至工作区','Skip to workspace');$('skip').onclick=()=>$('workspace').focus();
    $('brand-home').onclick=()=>navigate(state.standalone?'servers':'home');
    $('brand-home').setAttribute('aria-label',t('NarraFork Connector 工作台','NarraFork Connector workbench'));
    $('host-label').replaceChildren(icon(native?'monitor':'globe'),document.createTextNode(native?state.standalone?t('独立服务版','Standalone'):t('本机管理','Local manager'):preview()));
    fillButton($('downloads-top'),nameOf(pages.downloads),'archive-restore',openDownloads,true);
    $('downloads-top').hidden=!state.editionKnown||Boolean(state.mobile&&!state.mobile.downloads);
$('rail-heading').textContent=t('本机工作台','Local workspace');
$('rail-title').textContent=state.standalone?t('受管服务','Managed service'):t('已保存的服务器','Saved servers');$('rail').setAttribute('aria-label',t('本机工作台','Local workspace'));
$('server-list').setAttribute('aria-label',state.standalone?t('唯一受管服务','Single managed service'):t('已保存的服务器','Saved servers'));$('crumbs').setAttribute('aria-label',t('位置','Location'));
$('rail-footer').replaceChildren(icon('shield-check'),el('span',null,state.standalone?t('唯一受管服务 · 一份本机设置','One managed service · one settings profile'):t('网站账号按服务器隔离','Site accounts are isolated per server')));
railList();drawNavigation($('rail-nav'),false);drawNavigation($('mobile-nav'),true);
$('status-local').replaceChildren(icon('monitor'),document.createTextNode(!native?preview():t('本机工作台','Local workspace')));
    $('status-count').textContent=!native?t('未接入宿主','No native host'):!state.panesKnown?t('状态未读取','Status unavailable'):state.known?t(`${state.servers.length} 台服务器 · ${state.panes.length} 个活窗格`,`${state.servers.length} servers · ${state.panes.length} live panes`):t(`清单不可用 · ${state.panes.length} 个活窗格`,`Directory unavailable · ${state.panes.length} live panes`);
    if(state.mobile){
      const tabs=state.mobile.tabs&&state.panesKnown?state.panes.filter(p=>p.mainTab&&!p.detached).length:null;
      $('status-count').textContent=!state.known?'':state.mobile.tabs?
        tabs===null?t(`${state.servers.length} 台服务器 · 标签状态未知`,`${state.servers.length} servers · tabs unavailable`):
          t(`${state.servers.length} 台服务器 · ${tabs} 个网页标签`,`${state.servers.length} servers · ${tabs} site tabs`):
        t(`${state.servers.length} 台服务器`,`${state.servers.length} servers`);
    }
    if(state.standalone)updateHostedChrome();
  }
  function setPageNote(text){const subtitle=$('page-note');subtitle.textContent=text;subtitle.hidden=!text;}
  function draw(noticeNarrator=null){
    dispose();chrome();queueMobileRefresh();const root=$('page-body'),s=selected(),screen=state.screen;
    for(const id of ['page-body','page-tools','head-actions','tabs'])$(id).replaceChildren();
    $('tabs').hidden=true;setPageNote('');
    if(state.mobile?.nativeNavigation){
      const manager=button(t('原生管理','Manager'),'arrow-left',()=>navigateNative('home'),'btn');
      manager.id='mobile-native-home';manager.title=t('返回原生管理','Return to native manager');
      manager.setAttribute('aria-label',t('原生管理','Native manager'));$('head-actions').append(manager);
    }
    const crumbs=$('crumbs');crumbs.replaceChildren();
    const label=screen==='server'?s?.name||pageName('servers'):pageName(screen);
    if(screen!=='home'){
      const parent=screen==='server'?'servers':'home';
      crumbs.append(button(pageName(parent),null,()=>navigate(parent),'crumb-link'),icon('chevron-right'));
    }
    const here=el('span','crumb-current',label);here.setAttribute('aria-current','page');crumbs.append(here);
    if(native)$('page-tools').append(button(t('刷新状态','Refresh status'),'refresh-cw',()=>refresh({appearance:true}),'icon-btn',true));
    $('page-title').textContent=label;
    if(native&&!state.editionKnown){root.append(note(state.editionError?error(state.editionError):t('正在识别本机连接器版本…','Identifying this local Connector edition…'),state.editionError?'error':''));return;}
    if(screen==='home'||screen==='servers'){
      drawDirectory(root,screen==='home');
    }else if(screen==='layout'){
      if(state.mobile){
        setPageNote(t('查看、切换或关闭已打开的 NF 标签。','Review, switch or close open NF tabs.'));
        drawMobileTabs(root,true);
      }else{
        setPageNote(t('管理标签、分栏与独立窗口。','Manage tabs, split panes and separate windows.'));
        if(!native)root.append(offlineStrip());
        drawPanes(root,true);
      }
    }else if(screen==='downloads')delegate(globalThis.NFDownloads?.mount,root,null);
    else if(screen==='inbox')drawInboxDirectory(root);
    else if(screen==='settings'){
      const scopeServer=state.standalone?null:s;
      setPageNote(state.standalone?t('本机和唯一受管服务共用这一份设置。原工作页的业务设置保持不变。','One settings profile for this computer and its managed service. Original work page settings stay unchanged.'):t('先确认作用范围，再调整具体项目。','Choose what the changes apply to, then adjust settings.'));
      if(scopeServer?.cleanup){
        root.append(note(t(`${s.name} 的旧分区待清理，当前无法修改该实例的设置。`,`${s.name} is pending cleanup. Its settings are unavailable.`),'warning'),
          button(t('返回本机设置','Back to device settings'),'arrow-left',()=>navigate('settings')));
        return;
      }
      if(scopeServer)$('head-actions').append(button(t('返回服务器','Back to server'),'arrow-left',()=>navigate('server',scopeServer.id)));
      delegate(globalThis.NFPolicy?.renderSettings,root,scopeServer);
    }else if(screen==='server'&&s){
      setPageNote(`${s.url} · ${account(s)}`);const controls=$('tabs');controls.hidden=false;controls.setAttribute('aria-label',t('服务器工作区','Server workspace'));
      for(const [k,pair] of Object.entries(tabs)){
        if(state.standalone&&k==='settings')continue;
        if(state.mobile&&(k==='assets'||k!=='details'&&(!state.mobile.nativeNavigation||s.cleanup)))continue;
        const b=button(nameOf(pair),null,()=>{const target=state.standalone?managedServer():s;if(target)navigate('server',target.id,k);},'tab');
        if(state.mobile&&!s.selected&&['reader','inbox'].includes(k))b.disabled=true;
        if(k===state.tab)b.setAttribute('aria-current','page');controls.append(b);
      }
      if(s.cleanup){
        if(state.standalone&&state.tab==='details')drawManaged(root);
        else root.append(note(t('本站分区待清理。完成前不会挂载旧页面或显示私有数据。','This site is pending cleanup. Its old partition and private data are unavailable.'),'warning'));
        if(state.mobile?.nativeNavigation)root.append(button(t('继续清理','Continue cleanup'),'trash-2',()=>navigateNative('management',s.id)));
        return;
      }
      if(state.tab==='details'){if(state.standalone)drawManaged(root);else drawServer(root,s);}
      if(state.tab==='inbox')delegate(globalThis.NFPolicy?.renderInbox,root,s);
      if(state.tab==='reader') {
        // Only retain the selected ID for this exact live binding, never prior body text or a handle.
        const scope=settingsScope(s), ticket=state.view;
        delegate(globalThis.NFReader?.renderReader,root,s,{
          noticeNarrator, resumeNarrator:state.resumeTarget?.scope===scope ? state.resumeTarget.id : null,
          onReaderTarget:id=>{if(ticket===state.view && !document.hidden && scope===settingsScope(selected()))state.resumeTarget=id ? {scope,id} : null;}
        });
      }
      if(state.tab==='assets')delegate(globalThis.NFReader?.renderAssets,root,s);
    }
  }
  function delegate(fn,root,s,extra) {
    const ctx={...context(root,s),...extra};const failed=e=>{if(ctx.current())root.replaceChildren(note(error(e),'error'));};
    if(!fn){failed(M.fail('operationNotAllowed'));return;}
    try{Promise.resolve(fn(ctx)).then(()=>{if(ctx.current()&&fn===globalThis.NFPolicy?.renderSettings)restoreSettingsPresentation(root,ctx.settingsView);}).catch(failed);}catch(e){failed(e);}
  }
  function emptyDirectory({title,hint,image='server',action}){
    const empty=el('div','empty-directory'),mark=el('span','empty-symbol');mark.append(icon(image));
    empty.append(mark,el('strong',null,title));if(hint)empty.append(el('p',null,hint));if(action)empty.append(action);
    return empty;
  }
  function directoryStatus(){
    if(!native)return emptyDirectory({title:t('本机清单不可用','Local directory unavailable'),hint:t('预览不读取服务器或账号。','This preview does not read server or account records.'),image:'hard-drive'});
    if(state.loadError)return emptyDirectory({title:t('未能读取清单','Directory unavailable'),hint:error(state.loadError),image:'circle-alert',action:button(t('重新读取','Retry'),'refresh-cw',()=>refresh())});
    if(!state.known){
      const empty=emptyDirectory({title:t('正在读取服务器','Reading servers')});empty.setAttribute('role','status');return empty;
    }
    return emptyDirectory({title:t('暂无已保存的服务器','No saved servers'),hint:t('先添加一个挂载地址，再选择连接。在原站完成登录。','Add a mount address, select it for connection, then sign in on the original site.')});
  }
  function directoryTable(){
    const dir=section(t('已保存的服务器','Saved servers'));dir.classList.add('surface-card');
    const wrap=el('div','table-wrap'),table=el('table','server-table'),thead=table.createTHead().insertRow(),body=table.createTBody();
    table.setAttribute('aria-label',t('服务器清单','Server directory'));
    for(const [label,cls] of [[t('实例','Instance'),''],[t('挂载地址','Mount address'),'mount-col'],[t('连接选择','Connection selection'),''],[t('登录状态','Sign-in state'),'account-col'],[t('操作','Actions'),'']]){
      const th=el('th',cls,label);th.scope='col';thead.append(th);
    }
    function rows(){
      body.replaceChildren();const all=M.filterServers(state.servers,state.query);
      for(const s of all){
        const r=body.insertRow(),ref=el('div','server-reference'),mark=el('span','server-symbol');mark.append(icon('server'));
        const words=el('div','server-reference-text'),name=button(s.name,null,()=>navigate('server',s.id),'table-name');
        name.setAttribute('aria-label',t(`查看服务器：${s.name}`,`View server: ${s.name}`));
        words.append(name,el('span','compact-mount',s.url),el('span','compact-mount',account(s)));ref.append(mark,words);r.insertCell().append(ref);
        const mount=r.insertCell();mount.className='mount-col';mount.textContent=s.url;
        r.insertCell().append(stateTag(s));const identity=r.insertCell();identity.className='account-col';identity.append(el('div',null,account(s)),el('small','subtle',loginMode(s)));if(s.verifiedAt)identity.append(el('small','subtle',t('上次核验：','Last verified: ')+verifiedTime(s)));
        const action=r.insertCell();
        if(!s.cleanup&&(!state.mobile||state.mobile.nativeNavigation)){
          const settings=button(t('实例设置','Instance settings'),'chevron-right',()=>navigate('settings',s.id),'table-action');
          settings.setAttribute('aria-label',t(`${s.name} 的设置`, `Settings for ${s.name}`));action.append(settings);
        }
      }
      if(all.length)return;
      const td=body.insertRow().insertCell();td.colSpan=5;td.className='table-empty-cell';
      td.append(state.servers.length?emptyDirectory({title:t('没有匹配的服务器','No matching servers'),hint:t('试试服务器名称或挂载地址。','Try a server name or mount address.'),image:'search'}):directoryStatus());
    }
    if(state.servers.length){
      const controls=el('label','search-box directory-search'),field=el('input');field.id='filter';field.type='search';field.maxLength=128;field.autocomplete='off';field.spellcheck=false;field.value=state.query;
      field.placeholder=t('搜索名称或挂载地址','Search name or mount address');field.setAttribute('aria-label',t('筛选服务器','Filter servers'));
      field.addEventListener('input',()=>{state.query=field.value;rows();});
      field.addEventListener('keydown',e=>{if(e.key==='Escape'&&field.value){e.preventDefault();e.stopPropagation();state.query=field.value='';rows();}});
      controls.append(icon('search'),field);dir.firstChild.append(controls);
    }
    rows();wrap.append(table);dir.append(wrap);return dir;
  }
  function drawMobileDirectory(){
    const dir=section(t('已保存的 NF','Saved NF'));dir.classList.add('mobile-directory');
    const all=M.filterServers(state.servers,state.query),field=el('input');
    field.id='filter';field.type='search';field.maxLength=128;field.autocomplete='off';field.spellcheck=false;field.value=state.query;
    field.placeholder=t('搜索名称或挂载地址','Search name or mount address');field.setAttribute('aria-label',t('筛选服务器','Filter servers'));
    field.addEventListener('input',()=>{
      state.query=field.value;
      const cards=dir.querySelector('.mobile-server-cards'),empty=dir.querySelector('.mobile-directory-empty');
      const filtered=M.filterServers(state.servers,state.query),noMatch=()=>emptyDirectory({title:t('没有匹配的 NF','No matching NF servers'),hint:t('试试服务器名称或挂载地址。','Try a server name or mount address.'),image:'search'});
      if(cards)cards.replaceChildren(...(filtered.length?filtered.map(serverCard):[noMatch()]));
      else if(filtered.length){empty?.remove();dir.append(renderMobileCards(filtered));}
      else if(empty)empty.replaceChildren(noMatch());
    });
    field.addEventListener('keydown',e=>{if(e.key==='Escape'&&field.value){e.preventDefault();e.stopPropagation();field.value='';field.dispatchEvent(new Event('input',{bubbles:true}));}});
    const controls=el('label','search-box directory-search mobile-directory-search');controls.append(icon('search'),field);dir.firstChild.append(controls);
    if(!state.servers.length){const empty=directoryStatus();empty.classList.add('mobile-directory-empty');dir.append(empty);return dir;}
    if(!all.length){const empty=emptyDirectory({title:t('没有匹配的 NF','No matching NF servers'),hint:t('试试服务器名称或挂载地址。','Try a server name or mount address.'),image:'search'});empty.classList.add('mobile-directory-empty');dir.append(empty);return dir;}
    dir.append(renderMobileCards(all));return dir;
  }
  function serverCard(s){
    const card=el('article','mobile-server-card surface-card');card.dataset.serverId=s.id;
    const head=el('div','mobile-server-head'),identity=el('div','mobile-server-identity');
    const openDetails=button(s.name,'server',()=>navigate('server',s.id),'mobile-server-title');
    openDetails.setAttribute('aria-label',t(`查看服务器：${s.name}`,`View server: ${s.name}`));
    identity.append(openDetails,el('small','mobile-server-url',s.url));head.append(identity,stateTag(s));card.append(head);
    const accountLine=el('div','mobile-server-account');
    accountLine.append(icon(s.loginState==='verified'?'shield-check':'key-round'),el('span',null,account(s)));
    card.append(accountLine,el('small','mobile-server-login-mode',loginMode(s)));
    const actions=el('div','actions mobile-server-actions'),canWeb=Boolean(state.mobile?.web&&state.mobile?.tabs),canManage=Boolean(state.mobile?.nativeNavigation);
    const primaryLabel=!s.selected?t(canWeb?'连接并打开 NF':'连接并管理 NF',canWeb?'Connect & open NF':'Connect & manage NF'):
      canWeb?t('打开 NF 标签','Open NF tab'):t('管理 NF','Manage NF');
    const primary=button(primaryLabel,s.selected?'arrow-up-right':'plug',()=>openOriginal(s),'btn primary');
    primary.disabled=Boolean(s.cleanup||!canManage&&!canWeb);actions.append(primary);
    if(state.mobile?.nativeNavigation){
      const settings=button(t('实例设置','Instance settings'),'settings-2',()=>navigateNative('settings',s.id),'btn');
      const rename=button(t('重命名','Rename'),'pencil',()=>serverDialog(s),'btn');
      settings.disabled=rename.disabled=Boolean(s.cleanup);
      actions.append(settings,rename,button(t('原生管理','Native management'),'ellipsis',()=>navigateNative('management',s.id),'btn'));
    }
    card.append(actions);return card;
  }
  function renderMobileCards(rows){const cards=el('div','mobile-server-cards');for(const s of rows)cards.append(serverCard(s));return cards;}
  async function mobilePaneAction(op,paneId){
    if(!state.mobile?.tabs||actionBusy||document.hidden||!state.panes.some(p=>p.paneId===paneId&&p.mainTab&&!p.detached))return;
    actionBusy=true;
    try{await call(op,{paneId});}
    catch(e){if(!document.hidden)warn(e);}
    finally{actionBusy=false;if(!document.hidden)await refresh();}
  }
  function drawMobileTabs(root,layout=false){
    const region=section(t('已打开的 NF 标签','Open NF tabs'));region.classList.add('mobile-tab-manager','surface-card');root.append(region);
    if(!state.panesKnown){region.append(note(state.paneError?error(state.paneError):t('正在读取标签…','Reading tabs…'),state.paneError?'error':''));return;}
    const panes=state.panes.filter(p=>p.mainTab&&!p.detached);
    if(!panes.length){region.append(emptyDirectory({title:t('暂无打开的 NF 标签','No open NF tabs'),hint:t('打开 NF 后可在这里切换或关闭标签。','Open an NF site to switch or close its tab here.'),image:'panels-top-left'}));return;}
    if(!panes.some(p=>p.active))region.append(note(t('管理页当前位于前台。','The manager is currently in front.')));
    const counts=new Map(),positions=new Map();
    for(const pane of panes)counts.set(pane.serverId,(counts.get(pane.serverId)||0)+1);
    const list=el('div','mobile-tab-list');list.setAttribute('role','list');list.setAttribute('aria-label',t('可管理的 NF 标签','Manageable NF tabs'));
    for(const pane of panes){
      const index=(positions.get(pane.serverId)||0)+1;positions.set(pane.serverId,index);
      const server=state.servers.find(s=>s.id===pane.serverId),owned=M.paneMatchesServer(pane,server);
      const base=owned?server.name:t('NF 标签','NF tab'),count=counts.get(pane.serverId)||1;
      const item=el('article','mobile-tab-row');item.dataset.paneId=pane.paneId;item.setAttribute('role','listitem');
      const summary=el('div','mobile-tab-summary'),title=el('strong','mobile-tab-name',count>1?`${base} · ${index}/${count}`:base);
      const statusText=pane.active?t('当前标签','Current tab'):pane.failed?t('页面未载入','Page unavailable'):pane.ready?t('已打开','Open'):t('正在载入','Loading');
      summary.append(title,tag(statusText,pane.active?'selected':pane.failed?'pending':''));
      if(owned)summary.append(el('small','mobile-tab-url',server.url));
      if(pane.paneId===state.focus)summary.append(tag(t('上次聚焦','Last focused'),'selected'));
      const actions=el('div','actions mobile-tab-actions');
      actions.append(button(t('切换到此标签','Switch to this tab'),'monitor',()=>mobilePaneAction('focusPane',pane.paneId),'btn'));
      actions.append(button(t('关闭标签','Close tab'),'x',()=>mobilePaneAction('closePane',pane.paneId),'btn'));
      item.append(summary,actions);list.append(item);
    }
    region.append(list);
    if(layout)region.append(el('p','subtle mobile-tab-hint',t('手机工作区仅管理主窗口 NF 标签；不会创建分栏、独立窗口或布局预设。','The mobile workspace manages main-window NF tabs only; it does not create splits, separate windows or layout presets.')));
  }
  function drawPanes(root,layout){
    const region=el('div','section');root.append(region);
    let key;
    function update(){
      if(document.hidden||region.parentNode!==root)return;
      // Only replace the pane view when its native snapshot changes. Keep service drafts and layout controls intact on polls.
      if(state.standalone){
        const next=JSON.stringify([state.known,state.servers,state.panesKnown,state.paneError?.code,state.panes,state.focus,state.ratio,prefs.maxPanes]);
        if(next===key)return;key=next;
      }
      region.replaceChildren();
      if(native&&!state.panesKnown)region.append(note(state.paneError?error(state.paneError):t('正在读取原生窗格。','Reading native panes.')));
      else if(layout)delegate(globalThis.NFPanes?.renderLayout,region,null);
      else delegate(globalThis.NFPanes?.renderMap,region,null,{refresh:refreshTabs});
    }
    if(state.standalone)state.disposers.push(watchHosted(update));
    update();
  }
  function drawDirectory(root, home){
    if(state.standalone){
      setPageNote(t('管理唯一受管服务，继续原工作页工作。','Manage the single hosted service and continue on the original work page.'));
      drawManaged(root);drawPanes(root,false);return;
    }
    setPageNote(home?t('管理本机连接，继续原站工作。','Manage local connections and continue on the original site.'):t('每台服务器拥有独立的账号和网站数据。','Each server has its own account and site data.'));
    const add=button(t('添加服务器','Add server'),'plus',()=>serverDialog(null),'btn primary');add.id='add-server';$('head-actions').append(add);
    if(!native)root.append(offlineStrip());
    if(home){
      const stats=el('dl','overview-stats');stats.setAttribute('aria-label',t('本机工作台概况','Local workspace overview'));
      const metrics=[[t('已保存服务器','Saved servers'),state.known?state.servers.length:null],
        [t('已选连接','Selected for connection'),state.known?state.servers.filter(s=>s.selected&&!s.cleanup).length:null]];
      if(!state.mobile||state.mobile.tabs)metrics.push([state.mobile?t('网页标签','Site tabs'):t('打开的窗格','Open panes'),state.panesKnown?state.panes.length:null]);
      for(const [label,value] of metrics){
        const item=el('div','overview-stat');item.append(el('dt',null,label),el('dd',null,value===null?'—':String(value)));stats.append(item);
      }
      root.append(stats);
    }
    root.append(state.mobile?drawMobileDirectory():directoryTable());if(!home)return;
    if(state.mobile){
      if(state.mobile.tabs)drawMobileTabs(root);
      if(!state.mobile.web)root.append(note(t('此设备暂不支持隔离的服务器网页，仍可使用原生登录和阅读功能。','Isolated site storage is unavailable. Native sign-in and reading are still available.')));
      return;
    }
    const grid=el('div','workbench-grid'),region=el('div','pane-overview surface-card');grid.append(region);root.append(grid);
    if(native&&!state.panesKnown){const heading=el('div','section-head');heading.append(el('h2','section-title',nameOf(pages.layout)),button(t('管理布局','Manage layout'),'columns-2',()=>navigate('layout')));
      region.append(heading,note(state.paneError?error(state.paneError):t('正在读取窗格。','Reading panes.')));
    }else delegate(globalThis.NFPanes?.renderMap,region,null);
    const defaults=section(t('本机设置','Device settings'));defaults.classList.add('surface-card','shortcut-card');
    defaults.append(el('p','subtle',t('管理连接方式、外观、通知和默认策略。只想改变一台服务器时，可切换到该实例。','Manage appearance, connections, notifications and defaults. Select an instance to change just that server.')),
      button(t('打开设置','Open settings'),'settings-2',()=>navigate('settings')));
    grid.append(defaults);
  }
  function drawInboxDirectory(root){
    if(state.standalone){
      const s=managedServer();
      setPageNote(t('唯一受管服务的提醒。','Notifications for the managed service.'));
      if(s&&!s.cleanup)delegate(globalThis.NFPolicy?.renderInbox,root,s);
      else root.append(note(state.loadError?error(state.loadError):t('受管服务尚未连接，收件箱暂不可用。','The managed service is not connected; its inbox is unavailable.')));
      return;
    }
    setPageNote(t('请选择服务器。每台服务器的提醒分别读取。','Choose a server. Notifications are loaded separately for each server.'));
    const dir=section(t('选择服务器','Choose a server'));dir.classList.add('surface-card');root.append(dir);
    if(!state.servers.length){dir.append(directoryStatus());return;}
    const group=el('div','inbox-targets');dir.append(group);
    for(const s of state.servers){
      const row=el('div','inbox-target'),text=el('div','identity');text.append(el('strong',null,s.name),el('small',null,s.url));
      const open=button(t('打开收件箱','Open inbox'),'inbox',()=>navigate('server',s.id,'inbox'));
      open.setAttribute('aria-label',t(`打开 ${s.name} 的收件箱`,`Open inbox for ${s.name}`));open.disabled=Boolean(s.cleanup||state.mobile&&!s.selected);
      row.append(text,stateTag(s),open);group.append(row);
    }
  }
  function drawManaged(root) {
    delegate(globalThis.NFHosted?.mount,root,null);
    const ticket=state.view,record=el('div','hosted-record');root.append(record);let key,releaseRecord;
    const update=()=>{
      if(ticket!==state.view||record.parentNode!==root)return;
      const s=managedServer(),next=JSON.stringify([s,state.accountRevision]);if(next===key)return;key=next;releaseRecord?.();record.replaceChildren();
      if(!s){record.append(note(state.loadError?error(state.loadError):t('服务就绪后，本机宿主会自动注册并连接工作页，无需添加服务器。','The local host registers and connects the work page when ready; no server needs to be added.'),state.loadError?'error':''));return;}
      if(s.cleanup){record.append(note(t('本站分区待清理，工作页和私有数据暂不可用。','This site is pending cleanup. Its work page and private data are unavailable.'),'warning'));return;}
      releaseRecord=drawServer(record,s);
    };
    const unwatch=watchHosted(update);state.disposers.push(()=>{unwatch();releaseRecord?.();});update();
  }
  function facts(pairs){const f=el('dl','facts');for(const [k,v] of pairs)f.append(el('dt',null,k),el('dd',null,v));return f;}
  function drawServer(root,s){
    const controls=[],cleanups=[],track=b=>{controls.push(b);return b;};
    if(!state.standalone){
      const head=$('head-actions');
      if(state.mobile){
        const label=!s.selected?t('连接并打开 NF','Connect & open NF'):
          state.mobile.web&&state.mobile.tabs?t('打开 NF 标签','Open NF tab'):t('管理 NF','Manage NF');
        const enabled=Boolean(state.mobile.nativeNavigation||state.mobile.web&&state.mobile.tabs);
        const action=button(label,s.selected?'arrow-up-right':'plug',()=>openOriginal(s),'btn primary');
        action.disabled=Boolean(s.cleanup||!enabled);head.append(action);
      }else if(!s.selected)head.append(button(t('选择连接','Select for connection'),'plug',()=>serverAction('connect',s),'btn primary'));
      else head.append(button(t('打开原页','Open site'),'globe',()=>openOriginal(s),'btn primary'));
    }
    const grid=el('div','server-overview-grid');root.append(grid);
    const details=section(t('连接信息','Connection details'));details.classList.add('surface-card');
    if(!state.standalone)details.firstChild.append(button(t('重命名','Rename'),'pencil',()=>serverDialog(s),'icon-btn',true));
    details.append(facts([[t('挂载地址','Mount address'),s.url],[t('连接选择','Connection selection'),status(s)],
      [t('登录状态','Sign-in state'),account(s)],[t('登录入口','Sign-in entry'),loginMode(s)],
      [t('历史绑定（不是登录凭据）','Historical binding (not a sign-in grant)'),boundAccount(s)],
      [t('最近成功核验','Last successful verification'),verifiedTime(s)]]),
      el('p','subtle',t('已选连接、站点可达和历史绑定都不代表当前账号已验证。','Selection, site availability and a historical binding do not verify the current account.')));
    if(s.warnHttp)details.append(note(t('HTTP 服务：未加密，仅用于可信网络。','HTTP service: unencrypted; use only on trusted networks.'),'warning'));
    grid.append(details);
    const web=section(t('原站工作区','Original site'));web.classList.add('surface-card');
    if(!state.mobile || state.mobile.web)web.append(el('p','subtle',t('关闭原页不会退出账号或清除网站数据。','Closing the original page keeps its account and site data.')));
    if(state.standalone)web.append(track(button(t('打开原页','Open site'),'globe',()=>openOriginal(s),'btn primary')));
    if(!state.mobile){
      const modes=el('details','open-modes');
      modes.append(el('summary',null,t('选择其他打开方式','Other ways to open')));
      const actions=el('div','actions');
      for(const [mode,label,image] of [['tab',t('直接打开（主窗口）','Open in main window'),'panels-top-left'],['window',t('在独立窗口打开','Open in separate window'),'external-link'],['left',t('在左窗格打开','Open in left pane'),'columns-2'],['right',t('在右窗格打开','Open in right pane'),'columns-2']]){
        actions.append(track(button(label,image,()=>openOriginal(s,mode))));
      }
      modes.append(actions);web.append(modes);
    }else if(!state.mobile.web)web.append(note(t('此设备尚未验证服务器网页的独立数据隔离。','Per-server website data isolation is not verified on this device.')));
    if(!s.selected&&(!state.mobile||state.mobile.web))web.append(note(state.standalone?t('服务就绪后，宿主会自动连接工作页。','The host connects the work page automatically when the service is ready.'):t('先选择连接，才可以打开原页。','Select this server for connection before opening its site.')));
    grid.append(web);
    const auth=section(t('账号与验证','Account and verification'));auth.classList.add('surface-card');
    auth.append(el('p','status-note',account(s)),el('p','subtle',t('密码和验证码仅在原生窗口或原站输入。','Enter passwords and verification codes only in the native dialog or on the original site.')));
    if(s.loginMode==='web'&&(!state.mobile||state.mobile.web))auth.append(note(t('已验证的网页登录会话可在同服原生功能中复用；每个会话仍由核心独立核验。','A verified website session can be reused by native features on this server; each session is still independently checked by the core.')));
    if(s.loginState==='expired')auth.append(note(t('本机核验或验证码挑战已失效，不代表服务端凭据自然到期。请由本人重新验证。','The local verification or MFA challenge has expired; this does not prove natural server-token expiry. Verify again explicitly.')));
    const accountActions=el('div','actions');
    if(state.mobile?.nativeNavigation) {
      accountActions.append(track(button(t('登录与验证','Sign in and verify'),'key-round',()=>navigateNative('auth',s.id))));
    } else if(!state.mobile) {
      for(const [op,img,label] of [['nativeLogin','key-round',t('登录','Sign in')],['nativeRestore','shield-check',t('验证已存会话','Verify saved session')],['nativeSyncWeb','refresh-cw',t('同步网页登录','Sync website sign-in')]]) {
        const b=track(button(label,img,()=>authAction(op,s)));b.disabled=!s.selected;accountActions.append(b);
      }
    }
    const accountSettings=el('div','section');auth.append(accountActions,accountSettings);grid.append(auth);
    delegate(globalThis.NFAccount?.renderAccount,accountSettings,s,{onDispose:f=>{if(typeof f==='function')cleanups.push(f);}});
    const signOut=button(t('注销并清理此账号','Sign out and clear this account'),'log-out',()=>serverAction('logout',s),'btn danger');
    if(state.standalone)accountActions.append(signOut);
    else {
      const manage=section(t('管理此服务器','Manage this server'));manage.classList.add('surface-card');
      manage.append(el('p','subtle',t('断开只结束本次连接，不退出账号。退出账号或移除前，请核对受影响的服务器。','Disconnecting does not sign you out. Check which server is affected before signing out or removing it.')));
      const managementActions=el('div','actions');
      if(s.selected)managementActions.append(button(t('断开连接','Disconnect'),'unplug',()=>serverAction('disconnect',s)));
      if(state.mobile?.nativeNavigation)managementActions.append(button(t('管理账号与服务器','Manage account and server'),'ellipsis',()=>navigateNative('management',s.id)));
      else if(!state.mobile)managementActions.append(signOut,button(t('移除服务器','Remove server'),'trash-2',()=>serverAction('remove',s),'btn danger'));
      manage.append(managementActions);grid.append(manage);
    }
    const update=()=>{for(const b of controls)b.disabled=!s.selected||state.standalone&&(!managedReady(s)||Boolean(state.hostedBusy));};
    const unwatch=state.standalone?watchHosted(update):()=>{};update();
    const disposeAccount=()=>{unwatch();for(const f of cleanups.splice(0))f();const at=state.disposers.indexOf(disposeAccount);if(at>=0)state.disposers.splice(at,1);};state.disposers.push(disposeAccount);return disposeAccount;
  }
  async function serverAction(op,s,extra={}) {
    const now=selected();if(!native || !state.editionKnown || !s || !now || now.id!==s.id || now.authEpoch!==s.authEpoch || now.cleanup || state.standalone&&['connect','disconnect','remove','rename','add'].includes(op))return;
    if(actionBusy){warn(M.fail('busy'));return;}actionBusy=true;
    try {await call(op,{serverId:s.id,...extra});}catch(e){if(!document.hidden)warn(e);}finally{actionBusy=false;if(state.standalone)await syncHostedRegistry(true);else await refresh();}
  }
  async function openMobileServer(s){
    if(!native||!state.mobile||!s||s.cleanup||actionBusy)return;
    let current=state.servers.find(row=>row.id===s.id);
    if(!current||current.cleanup)return;
    if(!current.selected){
      actionBusy=true;
      try{await call('connect',{serverId:current.id});}
      catch(e){if(!document.hidden)warn(e);return;}
      finally{actionBusy=false;queueMobileRefresh();}
      await refresh();current=state.servers.find(row=>row.id===s.id);
      if(!current?.selected||current.cleanup)return;
    }
    if(state.mobile.web&&state.mobile.tabs){
      actionBusy=true;
      try{await call('open',{serverId:current.id,mode:'tab'});}
      catch(e){if(!document.hidden)warn(e);}
      finally{actionBusy=false;if(!document.hidden)await refresh();}
    }else if(state.mobile.nativeNavigation)navigateNative('management',current.id);
  }
  async function openOriginal(s,mode){
    if(state.mobile)return openMobileServer(s);
    if(!s?.selected||s.cleanup)return;
    if(state.standalone&&!managedReady(s)){warn(M.fail('hostedNotReady'));return;}
    return serverAction('open',s,mode==='left'||mode==='right'?{slot:mode}:mode?{mode}:{});
  }
  async function openDownloads(){
    if(native&&!state.editionKnown&&!await ensureEdition())return;
    if(state.mobile&&!state.mobile.downloads){notify('此版本尚未提供下载中心。','Downloads are not available in this edition.');return;}
    if(native&&!state.mobile){try{await call('focusManager');}catch(e){warn(e);return;}if(document.hidden)return;}
    navigate('downloads');
  }
  function applyBindings(settings){
    const defaults=globalThis.NFShortcuts?.defaults || {};
    keyBindings=Object.fromEntries(Object.entries(defaults).map(([key,value])=>[key,settings?.[key]?.value ?? value]));
  }
  async function authAction(op,s,method) {
    if(actionBusy||!s.selected||s.cleanup||selected()?.id!==s.id||selected()?.authEpoch!==s.authEpoch||state.standalone&&!managedReady(s))return;actionBusy=true;
    let outcome;try{const data=await call(op,{serverId:s.id,...(method?{method}:{})});outcome=data?.status;}catch(e){warn(e);}finally{actionBusy=false;if(state.standalone)await syncHostedRegistry(true);else await refresh();}
    if(document.hidden||selected()?.id!==s.id||selected()?.authEpoch!==s.authEpoch)return;
    if(outcome==='mfa')mfaDialog(s);
    else if(outcome==='originalSite') {
      if(op==='nativeSyncWeb')notify('请先打开本站原页并完成登录，再重试同步。','Open this server’s original page and sign in before retrying sync.');
      else notify('请在原页完成登录。','Complete sign-in on the original site.');
    }else if(outcome==='syncing')notify('已安排原页会话核验，尚未确认登录。请等待原生核验结果。','Original-page session verification was scheduled; sign-in is not yet confirmed. Wait for the native result.');
    else if(outcome==='verified')notify('宿主已验证身份。','The native host verified the identity.');
    else if(outcome==='cancelled')notify('登录已取消。','Sign-in cancelled.');
  }
  async function diagnosticsDialog(){
if(state.screen!=='settings'||state.selected!==null)return;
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
  function mobileBack(){
    if(!state.mobile)return false;
    if($('dialog').open){closeDialog(false);return true;}
    pruneMobileHistory();
    if(state.screen==='home'&&!state.mobileHistory.length)return false;
    const previous=state.mobileHistory.pop()||{screen:'home',tab:'details',selected:null};
    state.screen=previous.screen;state.tab=previous.tab;state.selected=previous.selected;state.resumeTarget=null;
    draw();$('workspace').scrollTop=0;$('page-title').focus({preventScroll:true});return true;
  }
  window.NFMobileBack=mobileBack;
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
      let pending;
      url.addEventListener('input',()=>{
        clearTimeout(pending);http.hidden=true;
        const draft=url.value.trim();
        if(!/^http:/i.test(draft))return;
        if(!native){http.hidden=false;return;}
        pending=setTimeout(async()=>{
          if(instance!==modalEpoch)return;
          const result=await call('network.inspect',{url:draft}).catch(()=>null);
          if(instance===modalEpoch&&url.value.trim()===draft)http.hidden=result?.warnHttp===false;
        },150);
      });
      form.append(urlLabel,http,el('p','subtle',t('保存地址不会连接服务器。','Saving the address does not connect to the server.')));
    }else{name.value=s.name;form.append(el('p','subtle',s.url));}
    form.append(nameLabel);const err=el('p','error');err.hidden=true;err.setAttribute('role','alert');form.append(err);
    if(!native)form.append(note(t('预览可检查地址格式，不会保存服务器。','Preview can check the address format; it will not save a server.')));
    const row=el('div','dialog-actions'),cancel=button(t('取消','Cancel'),null,()=>closeDialog(false));cancel.id='dialog-cancel';
    const submit=button(!native?t('检查地址格式','Check address format'):s?t('保存名称','Save name'):t('保存服务器','Save server'),!native?'check':'save',null,'btn primary');submit.type='submit';row.append(cancel,submit);form.append(row);inner.append(form);(s?name:url).focus();
    form.addEventListener('submit',async e=>{e.preventDefault();if(submit.disabled)return;err.hidden=true;
      try{let canonical;const label=name.value.trim();if(label && !M.cleanText(label,96) || s&&!label)throw M.fail('invalidName');if(!s)canonical=M.mount(url.value.trim());
        if(!native){err.className='status-note';err.textContent=t('地址格式有效。预览未保存或连接此服务器。','Valid address format. This preview did not save or connect to the server.');err.hidden=false;return;}
        submit.disabled=true;
        if(s){const current=state.servers.find(row=>row.id===s.id);if(!current||current.authEpoch!==s.authEpoch||current.cleanup)throw M.fail('unknownServer');}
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
  }
  function drawPreviewWorkspace(root){
    root.append(note(t('这些快捷键设置仅用于此浏览器预览。','Shortcut preferences here apply only to this browser preview.')));
    const group=section(t('连接器快捷键','Connector shortcuts'));group.classList.add('group-form');root.append(group);
    const row=el('div','field-row'),label=el('label',null,t('壳快捷键','Shell shortcuts')),select=el('select');
    select.id='pref-shortcutMode';label.htmlFor=select.id;
    for(const [value,caption] of [['standard',t('启用','Enabled')],['disabled',t('关闭','Disabled')]]){const option=el('option',null,caption);option.value=value;select.append(option);}
    select.value=prefs.shortcutMode;select.onchange=()=>saveAppearance('shortcutMode',select.value,select);row.append(label,select);group.append(row);
  }
  function saveAppearance(key,value){
    if(native)return;
    applyPrefs({...prefs,[key]:value});
    try{localStorage.setItem(previewKey,JSON.stringify({language:prefs.language,theme:prefs.theme,reduceMotion:prefs.reduceMotion,shortcutMode:prefs.shortcutMode}));}catch{/* Storage may be disabled in file previews. */}
    draw();$('pref-'+key)?.focus();
  }
  $('dialog').addEventListener('cancel',e=>{e.preventDefault();closeDialog(false);});
  document.addEventListener('keydown',e=>{
if($('dialog').open)return;
if(prefs.shortcutMode!=='disabled'&&e.isTrusted&&!e.isComposing&&e.keyCode!==229&&!e.defaultPrevented&&!e.getModifierState?.('AltGraph')&&!e.target?.closest?.('textarea,[contenteditable],select,[data-shortcut-editor]')&&(e.ctrlKey||e.metaKey)&&!e.altKey&&!e.shiftKey&&e.code==='KeyK'){
  const search=$(state.screen==='settings'?'settings-search':'filter');if(search){e.preventDefault();search.focus();return;}
}
    const save=saveShortcut?.current()?saveShortcut:null;
    const cmd=globalThis.NFShortcuts?.match(e,keyBindings,prefs.shortcutMode,save?.owner);
    if(cmd==='keySave'){
      e.preventDefault();
      if(save){try{Promise.resolve(save.save()).catch(err=>{if(save.current())warn(err);});}catch(err){if(save.current())warn(err);}}
      return;
    }
    if(cmd==='keyDownloads'){e.preventDefault();openDownloads();return;}
    if(native && (cmd==='keyNextTab'||cmd==='keyPrevTab') && state.panes.some(p=>p.mainTab)){
      e.preventDefault();const tabs=[null,...state.panes.filter(p=>p.mainTab)], index=Math.max(0,tabs.findIndex(p=>p?.active));
      const next=tabs[(index+(cmd==='keyNextTab'?1:tabs.length-1))%tabs.length];
      (next?call('focusPane',{paneId:next.paneId}):call('focusManager')).then(refreshTabs).catch(warn);return;
    }
    if(native && cmd==='keyCloseTab'){const p=state.panes.find(p=>p.mainTab&&p.active);if(p){e.preventDefault();call('closePane',{paneId:p.paneId}).then(refreshTabs).catch(warn);}return;}
    const action=M.shellShortcut(e,prefs.shortcutMode);if(!action||action==='add'&&(state.standalone||native&&!state.editionKnown))return;e.preventDefault();if(action==='add')serverDialog(null);else navigate(action);
  });
  window.addEventListener('connector:open-downloads',openDownloads);
  window.addEventListener('connector:tabs-changed',refreshMobileTabs);
  window.addEventListener('connector:servers-changed',refreshMobileServers);
  window.addEventListener('connector:download-failed',async()=>{if(!native)return;await openDownloads();if(!document.hidden)notify('下载未保存。请在下载中心查看原因并从来源页重试。','The download was not saved. Check the reason in Download center and retry from the source page.');});
  window.addEventListener('connector:download-started',()=>{if(document.hidden)return;const b=$('downloads-top');b.classList.remove('download-arrival');void b.offsetWidth;b.classList.add('download-arrival');});
  window.addEventListener('connector:shortcut-unavailable',()=>notify('此页面未提供该操作。','This page does not expose that action.'));
  // Focus can move to a native child view without the manager window leaving the screen.
  // A return to visibility re-reads host state; ordinary focus changes do not rebuild the page.
  if(native){
    let readerHidden=false,settingsHidden=false;
    // Focus can precede the native /me and item checks. The event carries no target.
    window.addEventListener('connector:notice-ready',consumeNotice);
    window.addEventListener('connector:account-changed',()=>{++state.accountRevision;refresh();});
    $('dialog').addEventListener('close',()=>{if(rerunNotice)consumeNotice();});
    const refreshVisible=()=>{
      if(document.hidden){clearTimeout(hostedTimer);return;}
      if(state.standalone&&state.editionKnown&&!readerHidden&&!settingsHidden){
        Promise.allSettled([syncHostedRegistry(true),call('policy.get',{scope:'global'}).then(reply=>{if(!document.hidden)acceptGlobalPolicy(reply);})])
          .then(()=>{consumeNotice();if(localVisible())readHosted();});
      }
      else {readerHidden=false;settingsHidden=false;refresh({appearance:true});}
    };
    window.addEventListener('focus',()=>{
      if(readerHidden || settingsHidden || !state.known || !state.panesKnown)refreshVisible();
      else {consumeNotice();if(localVisible())readHosted();}
    });
    function hideReader(){if(document.hidden)clearTimeout(hostedTimer);if(state.screen==='server'&&state.tab==='reader'){readerHidden=true;dispose();}else if(state.screen==='settings'){settingsHidden=true;dispose();}}
    document.addEventListener('visibilitychange',()=>{if(document.hidden)hideReader();else refreshVisible();});
    window.addEventListener('pagehide',hideReader);
    window.addEventListener('connector:reader-inactive',hideReader);
    window.addEventListener('pageshow',e=>{if(e.persisted)refreshVisible();});
  }
  window.addEventListener('languagechange',()=>{applyPrefs(prefs);draw();});
  draw();if(native)refresh({appearance:true});
})();
