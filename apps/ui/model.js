/* The trusted document speaks one command. It cannot acknowledge cleanup or set host facts. */
(() => {
  'use strict';
  const id = s => typeof s === 'string' && /^[0-9a-f]{32}$/.test(s);
  const record = x => x !== null && typeof x === 'object' && !Array.isArray(x);
  const plain = x => record(x) && (Object.getPrototypeOf(x) === Object.prototype || Object.getPrototypeOf(x) === null);
  const number = x => Number.isSafeInteger(x) && x >= 0;
  const positive = x => number(x) && x > 0;
  const narratorId = s => typeof s === 'string' && /^[A-Za-z0-9_-]{1,128}$/.test(s);
  const cleanText = (s, max) => typeof s === 'string' && s.length > 0 && s.length <= max*2 && [...s].length <= max && !/[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/.test(s);
  const fields = Object.freeze({
    edition: [], 'hosted.status': [], 'hosted.install': ['source'], 'hosted.cancel': [], 'hosted.configure': ['host','port'],
    'hosted.start': [], 'hosted.stop': [], 'hosted.restart': [],
    notificationFacts: [], openNotificationSettings: [],
    list: [], panes: [], paneGeometry: [], takeNotice: [], 'diagnostics.export': [], add: ['url','name'], rename: ['serverId','name'], connect: ['serverId'], disconnect: ['serverId'],
    'mobile.navigate': ['page','serverId'],
    logout: ['serverId'], remove: ['serverId'], open: ['serverId','slot','mode'], closePane: ['paneId'], focusPane: ['paneId'],
    focusManager: [], attachTab:['paneId'], 'downloads.list':[], 'downloads.clear':[], 'downloads.cancel':['id'], 'downloads.reveal':['id'],
    'sound.preview':['kind','serverId'],
    back: ['paneId'], tile: ['ratio'], movePane: ['paneId','slot'], detachPane: ['paneId'], nativeLogin: ['serverId'],
    nativeRestore: ['serverId'], nativeMfa: ['serverId','method'], nativeSyncWeb:['serverId'], 'account.get':['serverId'], 'account.configure':['serverId','authEpoch','startupAutoLogin'],
    'layout.get': [], 'layout.save': ['revision','layout'],
    'layout.reset': ['revision'], 'layout.savePreset':['revision','slot'], 'layout.restorePreset':['revision','slot'], 'layout.removePreset':['revision','slot'],
    restoreLayout: ['revision'], 'network.get': [], 'network.inspect': ['url'], 'network.set': ['proxy','credentials'], 'policy.get': ['scope','serverId'],
    'policy.set': ['scope','serverId','expectedRevision','patch'], 'policy.reset': ['scope','serverId','expectedRevision'],
    'inbox.list': ['serverId'], 'inbox.view': ['actionId'], 'assets.usage': ['serverId'], 'assets.clear': ['serverId'],
    'assets.gc': ['serverId'], 'service.status':['serverId'],
    'reader.open':['serverId','narratorId','manual'], 'reader.view':['serverId','narratorId','paneHandle','beforeSeq'],
    'reader.page':['serverId','narratorId','paneHandle','beforeSeq'], 'reader.preview':['serverId','narratorId','paneHandle','beforeSeq'],
    'reader.release':['serverId','narratorId','paneHandle'], 'reader.recent':['serverId'], 'reader.forget':['serverId','narratorId'],
    'reader.streaming':['serverId','allow']
  });
  const paneReader = new Set(['reader.view', 'reader.page', 'reader.preview', 'reader.release']);
  function fail(code) { return Object.assign(new Error(code), {code}); }
  function trustedInvoke(w) {
    try {
      if (w.self !== w.top || !w.location) return null;
      const mobile = w.NFMobileHost;
      if (typeof mobile?.invoke === 'function' && [
        'https://appassets.androidplatform.net/assets/ui/index.html',
        'resource://rawfile/ui/index.html'
      ].includes(w.location.href)) return mobile.invoke.bind(mobile);
      if (!['https://tauri.localhost/', 'https://tauri.localhost/index.html'].includes(w.location.href)) return null;
      const bridge = w.__TAURI__?.core;
      return typeof bridge?.invoke === 'function' ? bridge.invoke.bind(bridge) : null;
    } catch { return null; }
  }
  function client(invoke) {
    return async (op, args = {}) => {
      if (!Object.hasOwn(fields, op) || !plain(args) || Object.keys(args).some(k => !fields[op].includes(k))) throw fail('invalidRequest');
      for (const k of ['serverId','paneId','actionId','id']) if (Object.hasOwn(args, k) && !id(args[k])) throw fail('invalidId');
      if (op.startsWith('reader.') || op === 'service.status') {
        if (!id(args.serverId)) throw fail('invalidId');
        if ((paneReader.has(op) || op === 'reader.open' || Object.hasOwn(args,'narratorId')) && !narratorId(args.narratorId)) throw fail('invalidNarrator');
        if ((paneReader.has(op) && !positive(args.paneHandle)) ||
            (op === 'reader.open' && typeof args.manual !== 'boolean') ||
            (op === 'reader.streaming' && typeof args.allow !== 'boolean') ||
            ((op === 'reader.page' || Object.hasOwn(args,'beforeSeq')) && !positive(args.beforeSeq))) throw fail('invalidRequest');
      }
      if (op === 'nativeSyncWeb' && !id(args.serverId)) throw fail('invalidId');
      if (op === 'account.get' || op === 'account.configure') {
        if (!id(args.serverId)) throw fail('invalidId');
        if (op === 'account.configure' && (!positive(args.authEpoch) || typeof args.startupAutoLogin !== 'boolean')) throw fail('invalidRequest');
      }
      if ((op === 'downloads.cancel' || op === 'downloads.reveal') && !id(args.id)) throw fail('invalidId');
      if (op === 'sound.preview' && !['done','waiting','chat','review','error','download'].includes(args.kind)) throw fail('invalidRequest');
      if (Object.hasOwn(args,'mode') && (!['tab','window'].includes(args.mode) || Object.hasOwn(args,'slot'))) throw fail('invalidRequest');
      const preset = op === 'layout.savePreset' || op === 'layout.restorePreset' || op === 'layout.removePreset';
      if (preset && (!Number.isInteger(args.slot) || args.slot < 1 || args.slot > 8 || !number(args.revision))) throw fail('invalidRequest');
      if (!preset && Object.hasOwn(args,'slot') && !['left','right'].includes(args.slot)) throw fail('invalidRequest');
      if (Object.hasOwn(args,'ratio') && !(Number.isInteger(args.ratio) && args.ratio >= 20 && args.ratio <= 80)) throw fail('invalidRequest');
      if (Object.hasOwn(args,'method') && !['totp','backup'].includes(args.method)) throw fail('invalidRequest');
      if ((Object.hasOwn(args,'revision') && !number(args.revision)) || (Object.hasOwn(args,'expectedRevision') && !number(args.expectedRevision))) throw fail('invalidRequest');
      if (op === 'mobile.navigate') {
        if (typeof args.page !== 'string') throw fail('invalidRequest');
        if (!['home','settings','auth','inbox','reader','management'].includes(args.page)) throw fail('operationNotAllowed');
        if (args.page === 'home' && Object.hasOwn(args,'serverId') || !['home','settings'].includes(args.page) && !id(args.serverId)) throw fail('invalidRequest');
      }
      if (op === 'network.inspect') mount(args.url); // Validate, but preserve the original host spelling for Rust.
      if (op === 'network.set') {
        const route = proxy(args.proxy);
        args = Object.hasOwn(args,'credentials') ? {proxy:route,credentials:proxyCredentials(route.mode,args.credentials)} : {proxy:route};
      }
      if (op === 'hosted.install' && !['github','official'].includes(args.source)) throw fail('invalidRequest');
      if (op === 'hosted.configure') args = hostedConfiguration(args);
      if (!invoke) throw fail('preview');
      let out;
      try { out = await invoke('connector', {request:{op, ...args}}); } catch { throw fail('hostUnavailable'); }
      if (!plain(out) || typeof out.ok !== 'boolean') throw fail('invalidCoreReply');
      if (!out.ok) {
        const code = typeof out.error === 'string' ? out.error : out.error?.code;
        throw fail(typeof code === 'string' && /^[a-zA-Z][a-zA-Z0-9_]{0,63}$/.test(code) ? code : 'hostUnavailable');
      }
      if (!Object.hasOwn(out, 'data')) throw fail('invalidCoreReply');
      if (op === 'edition') return edition(out.data);
      if (op === 'notificationFacts') return notificationFacts(out.data);
      if (op === 'openNotificationSettings' && out.data !== null) throw fail('invalidCoreReply');
      if (op.startsWith('hosted.')) return hostedStatus(out.data);
      if (op === 'account.get' || op === 'account.configure') {
        const metadata = accountMetadata(out.data);
        if (metadata.serverId !== args.serverId || (op === 'account.configure' && metadata.authEpoch !== args.authEpoch)) throw fail('invalidCoreReply');
        return metadata;
      }
      return op === 'diagnostics.export' ? diagnosticSummary(out.data) : out.data;
    };
  }
  function edition(data) {
    if (!plain(data) || typeof data.standalone !== 'boolean') throw fail('invalidCoreReply');
    if (!Object.hasOwn(data,'mobile')) return {standalone:data.standalone};
    const mobile=data.mobile, required=['platform','web','tabs','downloads'], optional=['nativeNavigation'];
    if (data.standalone || !plain(mobile) || required.some(key=>!Object.hasOwn(mobile,key)) ||
        Object.keys(mobile).some(key=>!required.includes(key)&&!optional.includes(key)) ||
        !['android','harmony'].includes(mobile.platform) || !required.slice(1).every(key=>typeof mobile[key]==='boolean') ||
        Object.hasOwn(mobile,'nativeNavigation')&&typeof mobile.nativeNavigation!=='boolean') throw fail('invalidCoreReply');
    return {standalone:data.standalone,mobile:{platform:mobile.platform,web:mobile.web,tabs:mobile.tabs,downloads:mobile.downloads,nativeNavigation:mobile.nativeNavigation===true}};
  }
  const notificationPermissionStates = new Set([
    'enabled', 'disabledForApplication', 'disabledForUser', 'disabledByGroupPolicy', 'disabledByManifest'
  ]);
  function notificationFacts(data) {
    const required = ['elevated','identityValid','systemInterruptible','appPermission','permissionState',
      'nativeDeliveryEnabled','coldActivationRegistered'];
    const nullableBoolean = value => value === null || typeof value === 'boolean';
    if (!plain(data) || Object.keys(data).length !== required.length || required.some(key => !Object.hasOwn(data,key)) ||
        !nullableBoolean(data.elevated) || !nullableBoolean(data.identityValid) ||
        !nullableBoolean(data.systemInterruptible) || !nullableBoolean(data.appPermission) ||
        (data.permissionState !== null && !notificationPermissionStates.has(data.permissionState)) ||
        typeof data.nativeDeliveryEnabled !== 'boolean' || typeof data.coldActivationRegistered !== 'boolean')
      throw fail('invalidCoreReply');
    const allowed = data.permissionState === null ? null : data.permissionState === 'enabled';
    if (data.appPermission !== allowed || (data.elevated !== false && data.identityValid !== null) ||
        (data.coldActivationRegistered && data.identityValid !== true) ||
        (data.permissionState !== null && !data.coldActivationRegistered) ||
        data.nativeDeliveryEnabled !== (data.coldActivationRegistered && allowed === true))
      throw fail('invalidCoreReply');
    return data;
  }
  function hostedConfiguration(data) {
    try {
      if (!plain(data) || !Number.isInteger(data.port) || data.port < 1024 || data.port > 65535 || typeof data.host !== 'string') throw fail('invalidHostedConfiguration');
      const host = data.host.toLowerCase() === 'localhost' ? '127.0.0.1' : data.host;
      const route = proxy({mode:'http',host,port:data.port});
      if (!['127.0.0.1','::1','0.0.0.0','::'].includes(route.host)) throw fail('invalidHostedConfiguration');
      // Loopback/wildcard bindings keep the embedded Web and local control reachable; LAN addresses are display-only.
      return {host:route.host,port:route.port};
    } catch { throw fail('invalidHostedConfiguration'); }
  }
  const hostedPhases = ['missing','downloading','verifying','starting','running','reconnecting','stopping','stopped','error'];
  function hostedStatus(data) {
    // Display only service facts from the trusted local host, never its paths, tokens or launch arguments.
    try {
      if (!plain(data) || !hostedPhases.includes(data.phase) || !['github','official'].includes(data.source) ||
          !number(data.received) || !(data.total === null || number(data.total)) ||
          !(data.pid === null || number(data.pid) && data.pid > 0) ||
          !(data.version === null || cleanText(data.version,128)) || typeof data.installed !== 'boolean' ||
          (Object.hasOwn(data,'prerelease') && typeof data.prerelease !== 'boolean') ||
          !Array.isArray(data.lanUrls) || data.lanUrls.length > 64 || !Array.isArray(data.logs) || data.logs.length > 256) throw fail('invalidCoreReply');
      const configuration = hostedConfiguration(data);
      const log = value => {
        if (typeof value !== 'string' || value.length > 32768) throw fail('invalidCoreReply');
        return value.replace(/\u001b(?:\[[0-?]*[ -/]*[@-~]|\][^\u0007\u001b]*(?:\u0007|\u001b\\))/g,'')
          .replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/g,'').slice(0,8192);
      };
      const url = data.url === null ? null : mount(data.url);
      const lanUrls = [...new Set(data.lanUrls.map(mount))];
      const error = data.error === null ? null : log(data.error);
      return {phase:data.phase,source:data.source,...configuration,received:data.received,total:data.total,pid:data.pid,
        version:data.version,url,lanUrls,error,logs:data.logs.map(log),installed:data.installed,...(Object.hasOwn(data,'prerelease')?{prerelease:data.prerelease}:{})};
    } catch { throw fail('invalidCoreReply'); }
  }
  function diagnosticSummary(data) {
    // Serialize this projection only: host extensions must never reach the clipboard or the DOM.
    if (!plain(data) || data.schema !== 1 || data.signedReleaseVerified !== null || !plain(data.counts)) throw fail('invalidCoreReply');
    const {version, platform, architecture, capturedAt} = data;
    const {servers, selected, pendingCleanup} = data.counts;
    const release = /^(?:0|[1-9]\d{0,8})(?:\.(?:0|[1-9]\d{0,8})){2}(?:-(?:alpha|beta|rc|preview|dev)(?:\.\d{1,8})?)?(?:\+build\.\d{1,10})?$/;
    if (!cleanText(version, 64) || !release.test(version) || !['windows','android','harmony','linux','macos','ios'].includes(platform) ||
        !['x86','x86_64','arm','aarch64','riscv32','riscv64'].includes(architecture) || !number(capturedAt) || capturedAt > 253402300799 ||
        ![servers,selected,pendingCleanup].every(number) || selected > servers || pendingCleanup > servers) throw fail('invalidCoreReply');
    return {schema:1, version, platform, architecture, capturedAt, counts:{servers, selected, pendingCleanup}, signedReleaseVerified:null};
  }
  function mount(raw) {
    if (!cleanText(raw, 2048) || /[\s\\%@?#]/.test(raw)) throw fail('invalidMount');
    const parts = /^(https?):\/\/([^/]+)(\/[^?#]*)?$/i.exec(raw);
    if (!parts || parts[2].endsWith(':') || parts[2].includes('@')) throw fail('invalidMount');
    const path = parts[3] || '/';
    if (path.includes('//') || path.split('/').some(s => s === '.' || s === '..' || !/^[\w.~-]*$/.test(s))) throw fail('invalidMount');
    let u; try { u = new URL(raw); } catch { throw fail('invalidMount'); }
    if (!u.hostname || u.username || u.password || u.port === '0' || !['http:', 'https:'].includes(u.protocol)) throw fail('invalidMount');
    return u.href.endsWith('/') ? u.href : u.href + '/';
  }
  function proxy(raw) {
    const bad = () => { throw fail('invalidProxy'); };
    if (!plain(raw)) return bad();
    if (raw.mode === 'direct') {
      if (Object.keys(raw).length !== 1) return bad();
      return {mode:'direct'};
    }
    if (!['http','socks5'].includes(raw.mode) || Object.keys(raw).length !== 3 ||
        !Object.hasOwn(raw,'host') || !Object.hasOwn(raw,'port') || typeof raw.host !== 'string' ||
        !Number.isInteger(raw.port) || raw.port < 1 || raw.port > 65535) return bad();
    let host = raw.host;
    if (!host || host.length > 254 || /[^A-Za-z0-9.:\[\]-]/.test(host)) return bad();
    if (host.includes(':')) {
      const bracketed = host.startsWith('[') && host.endsWith(']') ? host : `[${host}]`;
      try { const parsed=new URL(`http://${bracketed}/`).hostname;if(!parsed.startsWith('['))return bad();host=parsed.slice(1,-1); } catch { return bad(); }
    } else {
      const unrooted=host.endsWith('.')?host.slice(0,-1):host;
      if(unrooted.length>253 || unrooted.split('.').some(s => !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i.test(s)))return bad();
      try { const parsed=new URL(`http://${host}/`).hostname;if(/^[0-9.]+$/.test(parsed)&&parsed!==host)return bad();host=parsed; }catch{return bad();}
    }
    return {mode:raw.mode,host,port:raw.port};
  }
  function proxyCredentials(mode, raw) {
    if (raw === null) return null;
    const valid = value => typeof value === 'string' && value.length > 0 && value.length <= 255 &&
      !/[\u0000-\u001f\u007f-\u009f\uD800-\uDFFF]/u.test(value) && new TextEncoder().encode(value).length <= 255;
    if (!['http','socks5'].includes(mode) || !plain(raw) || Object.keys(raw).length !== 2 ||
        !Object.hasOwn(raw,'username') || !Object.hasOwn(raw,'password') || !valid(raw.username) || !valid(raw.password) ||
        (mode === 'http' && raw.username.includes(':'))) throw fail('invalidProxy');
    return {username:raw.username,password:raw.password};
  }
  function proxyStatus(raw) {
    if (!plain(raw) || !Object.hasOwn(raw,'hasCredentials')) return proxy(raw);
    const {hasCredentials,...route} = raw;
    if (route.mode === 'direct' || hasCredentials !== true) throw fail('invalidCoreReply');
    return {...proxy(route),hasCredentials};
  }
  function network(data) {
    try {
      if (!plain(data) || Object.keys(data).length !== 3 || typeof data.restartRequired !== 'boolean') throw fail('invalidCoreReply');
      const saved = proxyStatus(data.proxy), active = proxyStatus(data.activeProxy);
      const different = JSON.stringify(saved) !== JSON.stringify(active);
      if ((different && !data.restartRequired) || (!different && data.restartRequired && !saved.hasCredentials)) throw fail('invalidCoreReply');
      return {proxy:saved,activeProxy:active,restartRequired:data.restartRequired};
    } catch { throw fail('invalidCoreReply'); }
  }
  function accountMetadata(data) {
    const flags = ['credentialsSaved','startupAutoLogin','startupEligible','startupAttempted','webEnabled','nativeEnabled'];
    if (!plain(data) || !id(data.serverId) || !positive(data.authEpoch) ||
        ![null,'nativePassword','savedPassword','savedSession','webViewSession'].includes(data.credentialSource) ||
        ![null,'nativePassword'].includes(data.savedCredentialsSource) || flags.some(k => typeof data[k] !== 'boolean') ||
        data.credentialsSaved !== (data.savedCredentialsSource === 'nativePassword')) throw fail('invalidCoreReply');
    // Display provenance and complete-pair storage facts only, never the native profile or secrets.
    return {serverId:data.serverId,authEpoch:data.authEpoch,credentialSource:data.credentialSource,
      savedCredentialsSource:data.savedCredentialsSource,...Object.fromEntries(flags.map(k => [k,data[k]]))};
  }
  const loginStates = Object.freeze(['locked','cleanup','disconnected','offline','checking','verified','unverified','webUnknown','signedOut','mfa','expired','unavailable','mismatch']);
  const privateLogin = s => ['locked','cleanup','mismatch'].includes(s.loginState);
  function verifiedIdentity(s) {
    return !!s && s.selected === true && s.cleanup === null && positive(s.authEpoch) && s.loginState === 'verified' &&
      cleanText(s.userId, 512);
  }
  function serverView(x, requireLogin = false) {
    if (!record(x) || !id(x.id) || !number(x.authEpoch) || !x.authEpoch || !cleanText(x.name, 96) || typeof x.selected !== 'boolean' || ![null,'logout','remove'].includes(x.cleanup) || !(x.userId === null || cleanText(x.userId, 512))) throw fail('invalidCoreReply');
    // Single mutation replies can omit the snapshot; only list supplies current login authority.
    const snapshot = ['loginMode','loginState','verifiedAt'].every(k => Object.hasOwn(x,k));
    if ((requireLogin && !snapshot) || (Object.hasOwn(x,'loginState') && !snapshot)) throw fail('invalidCoreReply');
    const loginMode = x.loginMode === undefined && !snapshot ? null : x.loginMode;
    const loginState = snapshot ? x.loginState : x.cleanup ? 'cleanup' : x.selected ? 'unverified' : 'disconnected';
    const verifiedAt = x.verifiedAt === undefined && !snapshot ? null : x.verifiedAt;
    if (![null,'web','native'].includes(loginMode) || !loginStates.includes(loginState) || !(verifiedAt === null || positive(verifiedAt) && verifiedAt <= 253402300799999) ||
        (loginState === 'verified' && (!x.userId || !x.selected || x.cleanup)) ||
        (loginState === 'webUnknown' && loginMode !== 'web')) throw fail('invalidCoreReply');
    // Do not copy the profile, private filesystem paths, tokens or extra host fields into the view.
const hidden = privateLogin({loginState}), url = mount(x.url);
return {id:x.id,name:x.name,url,warnHttp:url.startsWith('http:')&&x.warnHttp!==false,userId:hidden?null:x.userId,selected:x.selected,cleanup:x.cleanup,authEpoch:x.authEpoch,loginMode,loginState,verifiedAt:hidden?null:verifiedAt};
  }
  function paneView(x) {
    if (!record(x) || !id(x.serverId) || !id(x.paneId) || !['left','right'].includes(x.slot) || typeof x.ready !== 'boolean' || (x.detached !== undefined && typeof x.detached !== 'boolean')) throw fail('invalidCoreReply');
    return {paneId:x.paneId, serverId:x.serverId, authEpoch:number(x.authEpoch) && x.authEpoch > 0 ? x.authEpoch : null, slot:x.slot, ready:x.ready, detached:x.detached === true, mainTab:x.mainTab === true, active:x.active === true, failed:Boolean(x.error), downloadFailed:typeof x.downloadError === 'string' && x.downloadError.startsWith('DOWNLOAD_'),
      downloadReason:['DOWNLOAD_ADAPTER_UNAVAILABLE','DOWNLOAD_UNVERIFIED_SOURCE'].includes(x.downloadError)?x.downloadError:null};
  }
  function paneMatchesServer(p,s) { return !!s && s.id === p.serverId && s.selected === true && s.cleanup === null && number(p.authEpoch) && p.authEpoch > 0 && p.authEpoch === s.authEpoch; }
  function viewList(xs, fn, key, max) {
    if (!Array.isArray(xs) || xs.length > max) throw fail('invalidCoreReply');
    const rows = xs.map(fn);
    if (new Set(rows.map(x => x[key])).size !== rows.length) throw fail('invalidCoreReply');
    return rows;
  }
  const servers = data => viewList(data, x => serverView(x, true), 'id', 4096);
  const panes = data => viewList(data, paneView, 'paneId', 64);
  const defaults = Object.freeze({language:'system', theme:'system', reduceMotion:false, shortcutMode:'standard', restoreLayout:true, maxPanes:6});
  function appearance(values) {
    const v = plain(values) ? values : {};
    return {language:['system','zh-CN','en'].includes(v.language) ? v.language : defaults.language,
      theme:['system','light','dark'].includes(v.theme) ? v.theme : defaults.theme,
      reduceMotion:v.reduceMotion === true, shortcutMode:v.shortcutMode === 'disabled' ? 'disabled' : 'standard',
      restoreLayout:typeof v.restoreLayout === 'boolean' ? v.restoreLayout : defaults.restoreLayout,
      maxPanes:Number.isInteger(v.maxPanes) && v.maxPanes >= 1 && v.maxPanes <= 6 ? v.maxPanes : defaults.maxPanes};
  }
  function lang(preference, system) { return preference === 'system' ? (/^zh(?:-|$)/i.test(system) ? 'zh-CN' : 'en') : preference; }
  function policyAppearance(data) {
    if (!plain(data?.settings)) throw fail('invalidCoreReply');
    return appearance(Object.fromEntries(Object.keys(defaults).map(k => [k, data.settings[k]?.value])));
  }
  function filterServers(all, query) {
    const term = query.trim().toLocaleLowerCase();
    return all.filter(s => !term || [s.name, s.url].some(t => t.toLocaleLowerCase().includes(term)));
  }
  function noticeInbox(notice, records) {
    if (!plain(notice) || !['open','inbox'].includes(notice.status) || !id(notice.serverId) || !number(notice.authEpoch) || !notice.authEpoch) return null;
    const s = records.find(r => paneMatchesServer(notice,r));
    return verifiedIdentity(s) ? s.id : null; // No URL, target or action leaves this projection.
  }
  function noticeDecision(notice, records) {
    if (!plain(notice) || notice.status !== 'decision' || !id(notice.serverId) || !positive(notice.authEpoch) ||
        !['success','changed','denied','gone','unknown','unavailable'].includes(notice.decisionStatus)) return null;
    const s = records.find(r => paneMatchesServer(notice,r));
    return verifiedIdentity(s) ? notice.decisionStatus : null;
  }
  function noticeReader(notice, records) {
    const serverId = noticeInbox(notice, records);
    return serverId && notice.status === 'open' && notice.targetKind === 'narrator' && narratorId(notice.targetId)
      ? {serverId, narratorId: notice.targetId} : null;
  }
  function layoutFromPanes(rows, all, ratio = 50, focused = null) {
    if (!Number.isInteger(ratio) || ratio < 20 || ratio > 80) throw fail('invalidRequest');
    const known = new Map(all.map(s => [s.id, s]));
    const slots = {left:[], right:[]}; const detached = [], main = []; let focus = null, activeTab = null;
    rows.forEach((p, i) => {
      const s = known.get(p.serverId);
      if (!paneMatchesServer(p,s) || !verifiedIdentity(s)) throw fail('unverified_layout_context');
      if (p.failed || !p.ready) throw fail('paneNotReady');
      const tab = {id:i + 1, serverId:s.id, route:'/'};
      if (p.paneId === focused) focus = tab.id;
      if (p.mainTab) { main.push(tab); if (p.active) activeTab = tab.id; }
      else if (p.detached) detached.push({tab,slot:p.slot}); else slots[p.slot].push(tab);
    });
    function group(tabs, id) { return tabs.length ? {type:'group', id, active:tabs.find(t => t.id === focus)?.id || tabs[0].id, tabs} : null; }
    const left = group(slots.left,1), right = group(slots.right,2);
    const root = left && right ? {type:'split', id:3, axis:'horizontal', ratioBp:ratio * 100, first:left, second:right} : left || right;
    // Window 1 is the common workspace even when absent. Odd/even leaf IDs preserve left/right for lone or detached panes.
    const windows = root ? [{id:1,root}] : [];
    detached.forEach(({tab,slot},i) => windows.push({id:i+2,root:group([tab],(i+2)*2+(slot === 'left' ? 1 : 2))}));
    if (main.length) {
      const root = group(main, 1000000);
      root.active = main.some(t => t.id === focus) ? focus : (activeTab ?? root.active);
      windows.push({id:1000000,root});
    }
    // Only reconstruct the mount home. Never read a remote URL, draft, query, credential or page title.
    return { version:1, windows, focusedPane:focus };
  }
  function countSaved(layout) {
    if (!record(layout) || layout.version !== 1 || !Array.isArray(layout.windows) || layout.windows.length > 16) throw fail('invalidCoreReply');
    let count = 0;
    const walk = (n, depth) => {
      if (!record(n) || depth > 8) throw fail('invalidCoreReply');
      if (n.type === 'group' && Array.isArray(n.tabs) && n.tabs.length) { count += n.tabs.length; if (count > 64) throw fail('invalidCoreReply'); }
      else if (n.type === 'split') { walk(n.first, depth+1); walk(n.second, depth+1); } else throw fail('invalidCoreReply');
    };
    layout.windows.forEach(w => walk(w.root, 0)); return count;
  }
  function shellShortcut(e, mode) {
    if (mode === 'disabled' || e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.repeat || e.ctrlKey || e.metaKey || !e.altKey || !e.shiftKey || e.getModifierState?.('AltGraph')) return null;
    if (e.target?.closest?.('input,textarea,select,[contenteditable=true],dialog')) return null;
    return {KeyN:'add', KeyL:'layout', KeyS:'servers'}[e.code] || null;
  }
const api={id, number, cleanText, fail, trustedInvoke, client, edition, notificationFacts, hostedConfiguration, hostedStatus, mount, proxy, proxyCredentials, network, accountMetadata, serverView, servers, verifiedIdentity, panes, paneMatchesServer, noticeInbox, noticeReader, noticeDecision, defaults, appearance, policyAppearance, lang, filterServers, layoutFromPanes, countSaved, shellShortcut};
  if (typeof module === 'object' && module.exports) module.exports = Object.freeze(api);
  else globalThis.NFModel = Object.freeze(api);
})();
