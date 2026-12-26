import { common } from '@kit.AbilityKit';
import { util } from '@kit.ArkTS';
import { AccountStatus, Assets, Connector, NetworkSettings, NOTIFICATION_KEYS, Policy, ProxyConfig, ProxyCredentials, ProxyStatus, Scalar, Server, Setting,
  notificationPolicyReply, notificationSettingAvailable, notificationSwitch, proxyCredentialInput, proxyInput } from '../host/Connector';
import { host } from '../host/SessionHost';
import { applyAppearance, text } from '../host/Appearance';
import { NotificationPermissionState, notificationPermission, requestNotificationPermission } from '../platform/NativePlatform';
import { ExportPanel } from './ExportPanel';

class Option {
  key: string; zh: string; en: string; choices: string[];
  constructor(key: string, zh: string, en: string, choices: string[] = []) { this.key = key; this.zh = zh; this.en = en; this.choices = choices; }
}
const GENERAL: Option[] = [new Option('restoreSelected','启动时恢复所选服务器','Restore selected servers'),
  new Option('pauseAll','暂停所有服务器的自动跟踪','Pause automatic tracking for all servers'),
  new Option('unmeteredOnly','仅在非计量网络自动跟踪','Automatically track only on unmetered networks'),
  new Option('systemNotifications','本机系统通知总开关','Device system notifications'),
  new Option('privateBudgetMiB','本机私有缓存总上限（MiB）','Device private cache limit (MiB)'),
  new Option('language','界面语言','Interface language',['system','zh-CN','en']),new Option('theme','界面主题','Theme',['system','light','dark'])];
const SERVICE: Option[] = [new Option('notifyServer','允许服务器系统通知','Allow server system notifications'),
  new Option('notifyOutline','大纲变更','Outline changes'),new Option('notifyPlan','计划审批','Plan approvals'),
  new Option('notifyWaiting','其他待处理','Other pending requests'),new Option('notifyChat','聊天提醒','Chat notifications'),
  new Option('sound','通知声音偏好','Notification sound preference'),new Option('autoFollowActive','自动跟踪活跃叙述者','Auto-follow active narrators'),
  new Option('autoFollowUnread','同步已完成但未读的叙述者','Sync completed unread narrators'),
  new Option('cacheMessages','允许缓存正文','Cache message text'),new Option('messageBudgetMiB','正文限额（MiB）','Messages cap (MiB)'),
  new Option('retentionDays','正文保留天数','Retention (days)'),new Option('offlineLeaseMinutes','离线阅读时限（分钟）','Offline reading limit (minutes)'),
  new Option('hotLimit','正文跟踪预算','Message tracking budget'),new Option('activityLimit','总跟踪预算','Total tracking budget')];

class PreferenceCategory {
  id: string;
  zh: string;
  en: string;
  hintZh: string;
  hintEn: string;
  keys: string[];
  device: boolean;
  constructor(id: string, zh: string, en: string, hintZh: string, hintEn: string, keys: string[], device: boolean = false) {
    this.id=id; this.zh=zh; this.en=en; this.hintZh=hintZh; this.hintEn=hintEn; this.keys=keys; this.device=device;
  }
}
// Navigation snapshots contain only display metadata and the live scope, never setting values or credentials.
class PreferenceTarget {
  category: string; key: string; zh: string; en: string; query: string;
  group: PreferenceCategory | undefined = undefined;
  generation: number; layout: number; serverId: string; profile: string; authEpoch: number; selected: boolean; core: Connector | undefined;
  constructor(category: string, key: string, zh: string, en: string, query: string, generation: number,
    serverId: string, profile: string, authEpoch: number, selected: boolean, core: Connector | undefined, layout: number) {
    this.category=category; this.key=key; this.zh=zh; this.en=en; this.query=query; this.generation=generation; this.layout=layout;
    this.serverId=serverId; this.profile=profile; this.authEpoch=authEpoch; this.selected=selected; this.core=core;
  }
}
const CATEGORIES: PreferenceCategory[] = [
  new PreferenceCategory('appearance','外观','Appearance','主题与语言','Theme and language',['theme','language'],true),
  new PreferenceCategory('connection','连接与代理','Connections and proxy','代理与启动时恢复','Proxy and startup',['restoreSelected'],true),
  new PreferenceCategory('sync','同步与跟踪','Sync and tracking','前台自动发现、条件与跟踪预算','Foreground automatic discovery, conditions and tracking budgets',['autoFollowActive','autoFollowUnread','pauseAll','unmeteredOnly','hotLimit','activityLimit']),
  new PreferenceCategory('notifications','通知','Notifications','本机授权、总开关、按服分类与前台限制','Device authorization, master switch, server categories and foreground limits',['systemNotifications','notifyServer','notifyOutline','notifyPlan','notifyWaiting','notifyChat','sound']),
  new PreferenceCategory('storage','隐私与存储','Privacy and storage','缓存正文、离线时限、配额与清理','Cached messages, offline time limits, quotas and cleanup',['cacheMessages','privateBudgetMiB','messageBudgetMiB','retentionDays','offlineLeaseMinutes']),
  new PreferenceCategory('about','关于与维护','About and maintenance','开源组件和第三方许可','Open-source components and third-party notices',[],true)
];
@Component
export struct PreferencePanel {
  @Prop @Watch('reload') serverId: string = '';
  @Prop @Watch('invalidateLayout') serverName: string = '';
  @Prop @Watch('reload') profile: string = '';
  @Prop @Watch('reload') mount: string = '';
  @Prop warnHttp: boolean = true;
  @Prop @Watch('reload') authEpoch: number = 0;
  @Prop @Watch('reload') selected: boolean = false;
  @Prop @Watch('invalidateLayout') wide: boolean = false;
  @Link @Watch('changeCategory') category: string;
  @StorageLink('nfLocale') @Watch('invalidateLayout') locale: string = 'system';
  @StorageLink('nfPrivateVisible') @Watch('conceal') private reveal: boolean = false;
  @State private values: Policy | null = null;
  @State private assets: Assets | null = null;
  @State private message: string = '';
  @State private busy: boolean = false;
  @State private editKey: string = '';
  @State private input: string = '';
  @State private confirm: string = '';
  @State private policyDrafts: Record<string, Scalar | null> = {};
  @State private policyStatus: string = '';
  @State private resetKeys: string[] = [];
  @State private resetNames: string[] = [];
  private resetRevision: number = -1;
  private resetServerId: string = '';
  private resetGeneration: number = -1;
  private resetCore: Connector | undefined = undefined;
  @State private query: string = '';
  @State private advancedOpen: boolean = false;
  @State private targetKey: string = '';
  @State private layoutVersion: number = 0;
  private readyLayout: number = -1;
  private advancedCategories: string[] = [];
  private scroller: Scroller = new Scroller();
  private directoryTarget: PreferenceTarget | null = null;
  private directoryOffset: number = 0;
  private entryTarget: PreferenceTarget | null = null;
  private pendingTarget: PreferenceTarget | null = null;
  private pendingFocus: string = '';
  private pendingOffset: number = -1;
  private navigationSerial: number = 0;
  private navigationVisible: boolean = false;
  private rowPositions: Record<string, number> = {};
  private contentTop: number | undefined = undefined;
  @State private chargingConfirm: boolean = false;
  private chargingRevision: number = -1;
  private chargingGeneration: number = -1;
  private chargingCore: Connector | undefined = undefined;
  @State private license: string = '';
  @State private network: NetworkSettings | null = null;
  @State private proxyMode: string = 'direct';
  @State private proxyHost: string = '';
  @State private proxyPort: string = '';
  @State private proxyUsername: string = '';
  @State private proxyPassword: string = '';
  @State private removeProxyCredentials: boolean = false;
  @State private networkMessage: string = '';
  @State private noticePermission: NotificationPermissionState = 'unavailable';
  @State private permissionBusy: boolean = false;
  @State private permissionMessage: string = '';
  private permissionSerial: number = 0;
  @State private legacy: boolean | null = null;
  @State private confirmLegacy: boolean = false;
  private legacyOwner: Server | null = null;
  @State private account: AccountStatus | null = null;
  @State private accountMessage: string = '';
  private accountOwner: Server | null = null;
  private generation: number = 0;
  private t(zh: string, en: string): string { return text(this.locale, zh, en); }
  aboutToAppear(): void { this.navigationVisible=true; this.reload(); }
  aboutToDisappear(): void {
    this.navigationVisible=false; this.generation++; this.clearProxyCredentialsDraft(); this.clearCharging(); this.query=''; this.policyDrafts={}; this.policyStatus='';
    this.permissionSerial++; this.permissionBusy=false; this.permissionMessage=''; this.noticePermission='unavailable';
    this.clearNavigation();
  }
  private conceal(): void {
    this.confirmLegacy = false; this.legacy = null; this.legacyOwner = null; this.clearCharging();
    if (!this.reveal) {
      this.account = null; this.accountOwner = null; this.accountMessage = '';
      this.generation++; this.busy=false; this.values=null; this.assets=null; this.editKey=''; this.input=''; this.confirm=''; this.clearResetDraft();
      this.permissionSerial++; this.permissionBusy=false; this.permissionMessage=''; this.noticePermission='unavailable';
      this.clearProxyCredentialsDraft(); this.query=''; this.advancedOpen=false; this.policyDrafts={}; this.policyStatus=''; this.clearNavigation();
    } else this.reload();
  }
  private clearProxyCredentialsDraft(): void {
    this.proxyUsername = ''; this.proxyPassword = ''; this.removeProxyCredentials = false;
  }
  private reload(): void {
    const generation = ++this.generation;
    this.values = null; this.assets = null; this.editKey = ''; this.confirm = ''; this.license = ''; this.message = ''; this.busy = false;
    this.permissionSerial++; this.permissionBusy=false; this.permissionMessage=''; this.noticePermission='unavailable';
    this.query=''; this.advancedOpen=false; this.clearCharging(); this.clearResetDraft(); this.policyDrafts={}; this.policyStatus=''; this.clearNavigation();
    this.confirmLegacy = false; this.legacy = null; this.legacyOwner = null;
    this.network = null; this.proxyMode = 'direct'; this.proxyHost = ''; this.proxyPort = ''; this.networkMessage = '';
    this.clearProxyCredentialsDraft();
    this.account = null; this.accountOwner = null; this.accountMessage = '';
    this.loadAccount(generation).catch(() => { if (generation === this.generation) this.accountMessage = this.t('账号设置暂不可用。','Account settings are unavailable.'); });
    this.load(generation).catch(() => { if (generation === this.generation) this.message = this.t('设置暂不可用。','Settings are unavailable.'); });
  }
  private async loadAccount(gen: number): Promise<void> {
    const core = host.core, id = this.serverId, profile = this.profile, epoch = this.authEpoch;
    if (!core || !id || !this.reveal) return;
    const live = (): boolean => this.reveal && gen === this.generation && host.core === core && this.serverId === id && this.profile === profile && this.authEpoch === epoch;
    const row = (await core.list()).find((value: Server) => value.id === id && value.profile === profile && value.authEpoch === epoch && !value.cleanup);
    if (!row || !live()) return;
    const account = await core.account(id);
    if (live() && account.profile === profile && account.authEpoch === epoch) { this.account = account; this.accountOwner = row; }
  }
  private async setStartup(enabled: boolean): Promise<void> {
    const core = host.core, row = this.accountOwner, gen = this.generation;
    if (!core || !row || !this.reveal || this.busy || this.serverId !== row.id || this.profile !== row.profile || this.authEpoch !== row.authEpoch) return;
    this.busy = true; this.accountMessage = '';
    const live = (): boolean => this.reveal && gen === this.generation && host.core === core && this.accountOwner === row;
    try {
      const account = await core.configureAccount(row,enabled);
      if (live()) { this.account = account; this.accountMessage = enabled ? this.t('已开启。仅下次启动且完整凭证已保存时尝试，不影响当前登录。','Enabled for the next launch when complete credentials are saved; the current sign-in is unchanged.') :
        this.t('已关闭启动自动登录。已保存凭证不会被删除，也不会在后续保存时自动重新开启。','Startup sign-in disabled. Saved credentials remain stored, and later saves will not turn this on again.'); }
    } catch { if (live()) this.accountMessage = this.t('启动登录偏好未保存，请重新读取后重试。','Startup preference was not saved. Reload and retry.'); }
    finally { if (live()) this.busy = false; }
  }
  private async load(gen: number): Promise<void> {
    const core = host.core; if (!core) return;
    const policy = await core.policy(this.serverId);
    if (gen !== this.generation || host.core !== core || !this.policyReply(policy,this.serverId)) return;
    this.values = policy;
    await this.loadNoticePermission(gen);
    if (gen !== this.generation || host.core !== core) return;
    if (!this.serverId) applyAppearance(policy,this.ctx(),core);
    if (this.serverId) {
      try { const usage = await core.usage(this.serverId); if (gen === this.generation) this.assets = usage; } catch {}
      await this.loadLegacy(gen);
    } else {
      // Policy refreshes must not replace an unsaved proxy draft.
      if (!this.network) {
        try { await this.loadNetwork(gen); }
        catch { if (gen === this.generation) this.networkMessage = this.t('连接设置暂不可用，请重试读取。','Connection settings are unavailable. Retry loading them.'); }
      }
      if (gen !== this.generation) return;
    }
  }
  private async loadNoticePermission(gen: number): Promise<void> {
    const core=host.core;
    if (!core || !this.reveal || this.permissionBusy) return;
    const serial=++this.permissionSerial, state=await notificationPermission();
    if (this.reveal && gen===this.generation && serial===this.permissionSerial && host.core===core) this.noticePermission=state;
  }
  private async refreshNoticePermission(): Promise<void> {
    const core=host.core, gen=this.generation;
    if (!core || !this.reveal || this.permissionBusy) return;
    await this.loadNoticePermission(gen);
    if (this.reveal && gen===this.generation && host.core===core) await host.recheck();
  }
  private async requestNoticePermission(): Promise<void> {
    const core=host.core, gen=this.generation, id=this.serverId;
    if (!core || !this.reveal || this.permissionBusy || this.busy) return;
    const serial=++this.permissionSerial; this.permissionBusy=true; this.permissionMessage='';
    const live=():boolean=>this.reveal && gen===this.generation && id===this.serverId && serial===this.permissionSerial && host.core===core;
    try {
      const global=await core.policy();
      if (!live()) return;
      if (!notificationPolicyReply(global) || !notificationSwitch(global,'systemNotifications')) {
        this.permissionMessage=this.t('请先开启本机系统通知总开关；各服开关不能绕过它。','Enable the device system-notification switch first; server switches cannot bypass it.'); return;
      }
      // Only this explicit click requests permission. Neither loading settings nor changing a policy does so.
      const state=await requestNotificationPermission(this.ctx());
      if (!live()) return;
      this.noticePermission=state;
      this.permissionMessage=state==='enabled'?this.t('系统已允许本机提醒；单服设置与账号核验仍独立生效。','System notifications are allowed. Server settings and account verification still apply.'):
        state==='disabled'?this.t('系统尚未允许提醒。请在系统通知设置中检查本应用后刷新授权状态。','System notifications are not allowed. Check this app in system notification settings, then refresh permission.'):
        this.t('无法读取系统授权，未视为已授权。','System permission could not be read; no grant is assumed.');
      await host.recheck();
    } catch { if (live()) this.permissionMessage=this.t('系统授权暂不可用，未视为已授权。','System authorization is unavailable; no grant is assumed.'); }
    finally { if (live()) this.permissionBusy=false; }
  }
  private syncNoticeSettings(core: Connector, policy: Policy, patch: Record<string,Scalar|null>): void {
    if (host.core!==core || !Object.keys(patch).some((key:string)=>NOTIFICATION_KEYS.includes(key))) return;
    const gen=this.generation, id=this.serverId;
    host.notificationSettingsChanged(policy).catch(()=>{
      if (this.reveal && gen===this.generation && id===this.serverId && host.core===core) {
        this.permissionMessage=this.t('设置已保存，但尚未确认撤回系统卡片；请刷新授权状态后重试。','Settings were saved, but system-card withdrawal is unconfirmed. Refresh permission and retry.');
      }
    });
  }
  private legacyCurrent(gen: number, row?: Server): boolean {
    return gen === this.generation && !!this.serverId && this.selected && this.reveal && AppStorage.get<boolean>('nfPrivateVisible') === true &&
      (!row || (row.id === this.serverId && row.profile === this.profile && row.authEpoch === this.authEpoch && row.selected && !!row.userId && !row.cleanup));
  }
  private async loadLegacy(gen: number): Promise<void> {
    const core = host.core;
    if (!core || !this.legacyCurrent(gen)) return;
    this.legacy = null; this.legacyOwner = null;
    try {
      const current = (await core.list()).find(row => this.legacyCurrent(gen,row));
      if (!current || !this.legacyCurrent(gen,current) || host.core !== core) return;
      const status = await core.legacyConsent(current);
      if (status !== null && this.legacyCurrent(gen,current) && host.core === core) { this.legacy = status; this.legacyOwner = current; }
    } catch { /* No verified legacy permission to expose. */ }
  }
  private updateLegacy(allow: boolean): void {
    const core = host.core, row = this.legacyOwner, gen = this.generation;
    if (!core || !row || !this.legacyCurrent(gen,row) || this.legacy === null || this.legacy === allow || (allow && !this.confirmLegacy)) return;
    this.confirmLegacy = false;
    this.run(() => core.setLegacyConsent(row,allow,() => this.legacyCurrent(gen,row) && host.core === core));
  }
  private setProxyDraft(proxy: ProxyConfig): void {
    this.proxyMode = proxy.mode; this.proxyHost = proxy.host || ''; this.proxyPort = proxy.port === undefined ? '' : String(proxy.port);
    this.clearProxyCredentialsDraft();
  }
  private async loadNetwork(gen: number): Promise<void> {
    const core = host.core; if (!core || this.serverId) return;
    const network = await core.network();
    if (gen !== this.generation || this.network) return;
    this.network = network; this.setProxyDraft(network.proxy); this.networkMessage = '';
  }
  private saveNetwork(): void {
    const core = host.core; if (!core || !this.network || this.serverId || this.busy) return;
    let proxy: ProxyConfig;
    try { proxy = proxyInput(this.proxyMode,this.proxyHost,this.proxyPort); }
    catch { this.networkMessage = this.t('请输入不带协议、账号或路径的代理主机，以及 1–65535 的整数端口。','Enter a proxy host without a scheme, credentials or path, and a whole-number port from 1 to 65535.'); return; }
    let credentials: ProxyCredentials | null | undefined;
    if (proxy.mode !== 'direct') {
      if (this.removeProxyCredentials) credentials = null;
      else if (this.proxyUsername || this.proxyPassword) {
        try { credentials = proxyCredentialInput(proxy.mode, this.proxyUsername, this.proxyPassword); }
        catch {
          this.networkMessage = this.t('请同时填写有效的用户名和密码，每项 1–255 个 UTF-8 字节。HTTP 代理用户名不能包含冒号。',
            'Enter both a valid username and password, each 1–255 UTF-8 bytes. An HTTP proxy username cannot contain a colon.');
          return;
        }
      }
    }
    const gen = this.generation; this.busy = true; this.networkMessage = '';
    this.clearProxyCredentialsDraft();
    core.setNetwork(proxy, credentials).then((network: NetworkSettings) => {
      if (gen !== this.generation) return;
      this.network = network; this.setProxyDraft(network.proxy);
    }).catch((err: Error) => {
      if (gen !== this.generation) return;
      this.networkMessage = err.message === 'proxyCredentialsUnavailable' ?
        this.t('无法访问设备的凭证存储。请解锁设备并重新启动应用后再试。','The device credential store is unavailable. Unlock the device and restart the app before trying again.') :
        this.t('无法保存代理设置。请检查主机、端口和凭证后重试。','Could not save proxy settings. Check the host, port and credentials, then try again.');
    }).finally(() => { if (gen === this.generation) this.busy = false; });
  }
  private proxyLabel(proxy: ProxyStatus): string {
    if (proxy.mode === 'direct') return this.t('直连','Direct');
    const hostname = proxy.host || '';
    return (proxy.mode === 'http' ? 'HTTP' : 'SOCKS5') + ' ' + (hostname.includes(':') ? '[' + hostname + ']' : hostname) +
      ':' + String(proxy.port) + (proxy.hasCredentials ? this.t('（已配置认证）',' (authentication configured)') : '');
  }
  private ctx(): common.UIAbilityContext { return this.getUIContext().getHostContext() as common.UIAbilityContext; }
  private run(job: () => Promise<void>): void {
    if (this.busy) return;
    this.busy = true; const gen = this.generation;
    job().then(async () => {
      if (gen !== this.generation) return;
      this.editKey = ''; this.confirm = ''; this.clearResetDraft(); this.message = ''; await this.load(gen);
      if (!this.serverId && this.values && gen === this.generation && host.core) applyAppearance(this.values, this.ctx(),host.core);
    }).catch(async () => {
      if (gen !== this.generation) return;
      if (this.confirm === 'reset') { this.confirm = ''; this.clearResetDraft(); }
      try { await this.load(gen); } catch {}
      if (gen === this.generation) this.message = this.t('未保存。请检查范围、数值和当前版本。','Not saved. Check the scope, range and current value.');
    }).finally(() => { if (gen === this.generation) this.busy = false; });
  }
  private update(key: string, value: Scalar | null): void {
    const core = host.core, values = this.values;
    if (this.busy || !core || !values || !this.scopeMatches(values)) return;
    const known = this.serverId ? SERVICE : GENERAL.concat(SERVICE);
    const opt = known.find((entry: Option) => entry.key === key), setting = values.settings[key];
    if (!opt||!setting||!this.editable(opt,setting)||setting.override===undefined||value===setting.override) return;
    if(value!==null) {
      if(typeof setting.value==='boolean'&&typeof value!=='boolean')return;
      if(opt.choices.length&&(typeof value!=='string'||!opt.choices.includes(value)))return;
      if(!opt.choices.length&&typeof setting.value==='number'&&(typeof value!=='number'||!Number.isSafeInteger(value)||value<0))return;
    }
    const patch: Record<string,Scalar|null>={};patch[key]=value;this.writePolicy(patch);
  }
  private policyReply(values: Policy, id: string): boolean {
    return !!values&&values.scope===(id?'server':'global')&&values.serverId===(id||null)&&Number.isSafeInteger(values.revision)&&values.revision>=0&&
      !!values.settings&&typeof values.settings==='object'&&!Array.isArray(values.settings);
  }
  private policyMatches(values: Policy, patch: Record<string,Scalar|null>): boolean {
    return Object.keys(patch).length>0&&Object.keys(patch).every((key: string)=>values.settings[key]?.override===patch[key]);
  }
  private allowPolicyPatch(values: Policy, patch: Record<string,Scalar|null>): boolean {
    if(!this.scopeMatches(values)||!Object.keys(patch).length)return false;
    const known=this.serverId?SERVICE:GENERAL.concat(SERVICE);
    return Object.keys(patch).every((key: string)=>{
      const option=known.find((opt: Option)=>opt.key===key),setting=values.settings[key],value=patch[key];
      if(!option||!setting||!this.editable(option,setting))return false;
      if(value===null)return true;
      if(typeof setting.value==='boolean')return typeof value==='boolean';
      if(option.choices.length)return typeof value==='string'&&option.choices.includes(value);
      return typeof value==='number'&&Number.isSafeInteger(value)&&value>=0;
    });
  }
  private rememberPolicy(patch: Record<string,Scalar|null>): void {
    const drafts: Record<string,Scalar|null>={};
    for(const key of Object.keys(this.policyDrafts))drafts[key]=this.policyDrafts[key];
    for(const key of Object.keys(patch))drafts[key]=patch[key];
    this.policyDrafts=drafts;
  }
  private clearPolicy(patch: Record<string,Scalar|null>): void {
    const drafts: Record<string,Scalar|null>={};
    for(const key of Object.keys(this.policyDrafts))if(!Object.prototype.hasOwnProperty.call(patch,key)||patch[key]!==this.policyDrafts[key])drafts[key]=this.policyDrafts[key];
    this.policyDrafts=drafts;
  }
  private writePolicy(patch: Record<string,Scalar|null>): Promise<void> {
    const core=host.core,values=this.values,id=this.serverId,gen=this.generation;
    if(!this.reveal||this.busy||!core||!values||!this.allowPolicyPatch(values,patch))return Promise.resolve();
    const revision=values.revision, context=id?null:this.ctx();this.busy=true;this.rememberPolicy(patch);this.policyStatus='saving';
    const live=()=>this.reveal&&gen===this.generation&&id===this.serverId&&host.core===core;
    return (async()=>{
      try {
        const reply=await core.saveSettings(id,revision,patch);
        if(!this.policyReply(reply,id)||reply.revision<=revision||!this.policyMatches(reply,patch))throw new Error('UNCONFIRMED_POLICY_WRITE');
        if(!id&&context&&host.core===core)applyAppearance(reply,context,core);
        this.syncNoticeSettings(core,reply,patch);
        if(!live())return;
        this.values=reply;this.clearPolicy(patch);this.policyStatus='saved';this.message='';
        if(this.editKey&&Object.prototype.hasOwnProperty.call(patch,this.editKey)){this.editKey='';this.input='';}
        this.confirm='';this.clearResetDraft();
      } catch(error) {
        if(!live())return;
        try {
          const reply=await core.policy(id);if(!live())return;
          if(!this.policyReply(reply,id)||reply.revision<revision)throw new Error('UNCONFIRMED_POLICY_READ');
          this.values=reply;
          if(!id&&context&&host.core===core)applyAppearance(reply,context,core);
          this.syncNoticeSettings(core,reply,patch);
          if((error as Error).message==='revisionConflict')this.policyStatus='conflict';
          else if(reply.revision>revision&&this.policyMatches(reply,patch)){this.clearPolicy(patch);this.policyStatus='uncertain';}
          else this.policyStatus='failed';
        } catch {if(live())this.policyStatus='unavailable';}
        if(live()){this.confirm='';this.clearResetDraft();}
      } finally {if(live())this.busy=false;}
    })();
  }
  private applyPolicyDraft(key: string): void {
    const values=this.values;if(this.busy||!values||!Object.prototype.hasOwnProperty.call(this.policyDrafts,key))return;
    const patch: Record<string,Scalar|null>={};patch[key]=this.policyDrafts[key];
    if(!this.allowPolicyPatch(values,patch))return;
    if(this.policyMatches(values,patch)){this.clearPolicy(patch);this.policyStatus='already';}
    else this.writePolicy(patch);
  }
  private discardPolicyDraft(key: string): void {
    if(this.busy)return;const patch:Record<string,Scalar|null>={};patch[key]=this.policyDrafts[key];this.clearPolicy(patch);this.policyStatus='';
  }
  private policyStatusText(): string {
    switch(this.policyStatus){
      case 'saving':return this.t('正在保存设置…','Saving settings…');
      case 'saved':return this.t('设置已确认保存。','Settings saved and confirmed.');
      case 'conflict':return this.t('设置已在别处更改，已重新读取；请核对后再应用草稿。','Settings changed elsewhere. Values were reloaded; review them before applying the draft.');
      case 'failed':return this.t('修改未保存，已核对当前值；草稿保留。','The change was not saved. Current values were checked; the draft is kept.');
      case 'uncertain':return this.t('当前值包含所选修改，但应用结果未确认；没有重试。','Current values contain the chosen change, but application was not confirmed. No retry was made.');
      case 'unavailable':return this.t('无法确认当前状态，显示上次读取值；草稿保留。','Current state could not be confirmed. Last-read values and the draft are kept.');
      case 'already':return this.t('草稿已与当前值一致，没有重复写入。','The draft already matches the current value; no duplicate write was made.');
      default:return '';
    }
  }
  private inheritedLabel(key: string, setting: Setting): string {
    const parent=setting.parentValue===undefined?this.t('上级值不可用','Parent value unavailable'):this.label(setting.parentValue,key);
    return this.serverId?this.t('继承本机：','Inherit device value: ')+parent:this.t('使用内置默认：','Use built-in value: ')+parent;
  }
  private selectValue(opt: Option, setting: Setting, index: number): void {
    const values: Scalar[]=typeof setting.value==='boolean'?[true,false]:opt.choices;
    if(this.values?.settings[opt.key]!==setting||!Number.isInteger(index)||index<0||index>values.length)return;
    this.update(opt.key,index===0?null:values[index-1]);
  }
  private timeKey(key: string): boolean { return key === 'quietStart' || key === 'quietEnd'; }
  private label(value: Scalar, key: string = ''): string {
    if (value === true) return this.t('开启','On');
    if (value === false) return this.t('关闭','Off');
    if (this.timeKey(key) && typeof value === 'number') {
      return String(Math.floor(value / 60)).padStart(2,'0') + ':' + String(value % 60).padStart(2,'0');
    }
    if (value === 'system') return this.t('跟随系统','Follow system');
    if (value === 'light') return this.t('浅色','Light');
    if (value === 'dark') return this.t('深色','Dark');
    if (value === 'zh-CN') return '简体中文';
    if (value === 'en') return 'English';
    return String(value);
  }
  private source(setting: Setting): string {
    if (this.serverId) return setting.override === null ? this.t('继承本机','Inherited from this device') : this.t('本服自定义','Server override');
    return setting.source === 'global' ? this.t('本机自定义','Device override') : this.t('内置默认','Built-in');
  }
  private changeCategory(): void {
    this.editKey=''; this.input=''; this.confirm='';
    this.clearResetDraft(); this.clearCharging(); this.confirmLegacy = false; this.invalidateLayout(); this.targetKey='';
    this.advancedOpen=this.advancedCategories.includes(this.activeGroup()?.id||'');
    const target=this.entryTarget; this.entryTarget=null;
    if (target && target.category===this.category && this.currentTarget(target) && this.availableTarget(target)) this.applyLocation(target);
    else if (!this.wide && !this.category && this.directoryTarget) {
      const origin=this.directoryTarget, available=this.currentTarget(origin) && this.availableTarget(origin) &&
        this.visibleGroups().some((group: PreferenceCategory)=>group.id===origin.category);
      const destination=available?this.layoutTarget(origin):this.target('','','','');
      this.queueLocation(destination,available?this.directoryId(destination):this.searchId(destination),available?this.directoryOffset:0);
    }
  }
  private target(category: string, key: string, zh: string, en: string, layout: number = this.layoutVersion): PreferenceTarget {
    const destination=new PreferenceTarget(category,key,zh,en,this.query,this.generation,this.serverId,this.profile,this.authEpoch,this.selected,host.core,layout);
    destination.group=CATEGORIES.find((group: PreferenceCategory)=>group.id===category); return destination;
  }
  private layoutTarget(target: PreferenceTarget): PreferenceTarget {
    const destination=new PreferenceTarget(target.category,target.key,target.zh,target.en,target.query,target.generation,
      target.serverId,target.profile,target.authEpoch,target.selected,target.core,this.layoutVersion);
    destination.group=target.group; return destination;
  }
  private currentTarget(target: PreferenceTarget, matchQuery: boolean = true): boolean {
    return this.navigationVisible && this.reveal && target.generation===this.generation && target.serverId===this.serverId &&
      target.profile===this.profile && target.authEpoch===this.authEpoch && target.selected===this.selected &&
      (!matchQuery || target.query===this.query) && !!target.core && target.core===host.core;
  }
  private specialTargets(group: PreferenceCategory): PreferenceTarget[] {
    const result: PreferenceTarget[]=[];
    if (!this.serverId && group.id==='connection') result.push(this.target(group.id,'proxy','连接代理','Connection proxy'));
    if (!this.serverId && group.id==='about') result.push(this.target(group.id,'notices','第三方许可','Third-party notices'));
    if (group.id==='notifications') result.push(this.target(group.id,'permission','本机系统通知授权','Device system-notification permission'));
    if (group.id==='sync' && this.legacyCharging()!==null) result.push(this.target(group.id,'charging','历史充电限制 chargingOnly','Historical charging restriction chargingOnly'));
    if (group.id==='sync' && this.serverId && this.reveal && this.legacy!==null) result.push(this.target(group.id,'legacy','旧版原生实时连接','Legacy native live connection'));
    if (group.id==='storage' && this.serverId && this.values && this.scopeMatches(this.values)) result.push(this.target(group.id,'assets','公共资源仓与私有消息清理','Public resources and private message cleanup'));
    return result;
  }
  private availableTarget(target: PreferenceTarget): boolean {
    if (!target.category) return !target.key;
    const group=this.groups().find((entry: PreferenceCategory)=>entry.id===target.category);
    if (!group) return false;
    if (!target.key) return true;
    return (!!this.values && this.scopeMatches(this.values) && this.options(group).some((opt: Option)=>opt.key===target.key)) ||
      this.specialTargets(group).some((entry: PreferenceTarget)=>entry.key===target.key);
  }
  private directoryTargets(): PreferenceTarget[] {
    if (!this.reveal) return [];
    return this.visibleGroups().map((group: PreferenceCategory)=>this.target(group.id,'',group.zh,group.en));
  }
  private searchTargets(group: PreferenceCategory): PreferenceTarget[] {
    if (!this.reveal) return [];
    const term=this.query.trim().toLowerCase(), category=[group.id,group.zh,group.en,group.hintZh,group.hintEn].join(' ').toLowerCase();
    const result=this.visibleOptions(group).map((opt: Option)=>this.target(group.id,opt.key,opt.zh,opt.en));
    return result.concat(this.specialTargets(group).filter((entry: PreferenceTarget)=>!term || category.includes(term) ||
      [entry.key,entry.zh,entry.en].join(' ').toLowerCase().includes(term)));
  }
  private rowId(target: PreferenceTarget): string { return `nf-settings-${target.generation}-${target.layout}-row-${target.category}-${target.key||'heading'}`; }
  private directoryId(target: PreferenceTarget): string { return `nf-settings-${target.generation}-${target.layout}-result-${target.category}-${target.key||'category'}`; }
  private searchId(target: PreferenceTarget): string { return `nf-settings-${target.generation}-search`; }
  private scrollOffset(): number | undefined {
    try {
      const offset=this.scroller.currentOffset();
      return offset && Number.isFinite(offset.yOffset)?Math.max(0,offset.yOffset):undefined;
    } catch { return undefined; }
  }
  private cancelLocation(): void {
    this.navigationSerial++; this.pendingTarget=null; this.pendingFocus=''; this.pendingOffset=-1;
  }
  private invalidateLayout(): void {
    this.layoutVersion++; this.readyLayout=-1; this.rowPositions={}; this.cancelLocation();
  }
  private clearNavigation(): void {
    this.invalidateLayout(); this.entryTarget=null; this.directoryTarget=null; this.directoryOffset=0;
    this.advancedCategories=[]; this.advancedOpen=false; this.targetKey=''; this.contentTop=undefined; this.category='';
    if (this.scrollOffset()!==undefined) {
      try { this.scroller.scrollTo({xOffset:0,yOffset:0,animation:false}); } catch { /* The Scroll may not be mounted yet. */ }
    }
  }
  private search(value: string): void {
    if (value===this.query) return;
    this.query=value; this.targetKey=''; this.entryTarget=null; this.invalidateLayout();
  }
  private toggleAdvanced(): void {
    const group=this.activeGroup(); if (!group) return;
    this.advancedOpen=!this.advancedOpen;
    this.advancedCategories=this.advancedCategories.filter((id: string)=>id!==group.id);
    if (this.advancedOpen) this.advancedCategories=this.advancedCategories.concat([group.id]);
    this.invalidateLayout();
  }
  private locate(target: PreferenceTarget): void {
    if (this.busy || target.layout!==this.layoutVersion || !this.currentTarget(target) || !this.availableTarget(target) ||
      !this.visibleGroups().some((group: PreferenceCategory)=>group.id===target.category)) return;
    if (!this.wide && !this.category) { this.directoryTarget=target; this.directoryOffset=this.scrollOffset()??-1; }
    this.entryTarget=target;
    if (this.category===target.category) { this.entryTarget=null; this.applyLocation(target); }
    else this.category=target.category;
  }
  private applyLocation(target: PreferenceTarget): void {
    this.targetKey=target.key;
    if (this.advanced(target.key)) {
      if (!this.advancedOpen) { this.advancedOpen=true; this.invalidateLayout(); }
      if (!this.advancedCategories.includes(target.category)) this.advancedCategories=this.advancedCategories.concat([target.category]);
    }
    const destination=this.layoutTarget(target);
    this.queueLocation(destination,this.rowId(destination),-1);
  }
  private queueLocation(target: PreferenceTarget, id: string, offset: number): void {
    this.cancelLocation(); this.pendingTarget=target; this.pendingFocus=id; this.pendingOffset=offset; this.restoreLocation();
  }
  private recordContent(scope: PreferenceTarget, area: Area): void {
    if (!this.currentTarget(scope,false)) return;
    const offset=this.scrollOffset(); if (offset===undefined) return;
    const top=offset+Number(area.globalPosition.y);
    if (Number.isFinite(top)) { this.contentTop=top; this.restoreLocation(); }
  }
  private recordLayout(scope: PreferenceTarget, area: Area): void {
    if (scope.layout!==this.layoutVersion || !this.currentTarget(scope,false) || this.scrollOffset()===undefined ||
      !Number.isFinite(Number(area.globalPosition.y))) return;
    this.readyLayout=scope.layout; this.restoreLocation();
  }
  private recordPosition(target: PreferenceTarget, id: string, area: Area): void {
    if (target.layout!==this.layoutVersion || !this.currentTarget(target,false)) return;
    const offset=this.scrollOffset(); if (offset===undefined) return;
    const position=offset+Number(area.globalPosition.y);
    if (!Number.isFinite(position)) return;
    this.rowPositions[id]=position;
    if (id===this.pendingFocus) this.restoreLocation();
  }
  private restoreLocation(): void {
    const target=this.pendingTarget, serial=this.navigationSerial, id=this.pendingFocus;
    if (!target) return;
    // Layout callbacks have no parent/child ordering guarantee. Defer once, then recheck the complete scope and intent.
    setTimeout(()=>{
      if (serial!==this.navigationSerial || target!==this.pendingTarget || target.layout!==this.layoutVersion ||
        this.readyLayout!==target.layout || !this.currentTarget(target) || !this.availableTarget(target)) return;
      const position=this.rowPositions[id], searchField=id===this.searchId(target) && !target.category && !target.key && this.pendingOffset===0;
      if ((!searchField && !Number.isFinite(position)) || this.contentTop===undefined || this.scrollOffset()===undefined) return;
      const offset=this.pendingOffset>=0?this.pendingOffset:Math.max(0,position-this.contentTop-8);
      try {
        this.getUIContext().getFocusController().requestFocus(id);
        this.scroller.scrollTo({xOffset:0,yOffset:offset,animation:false}); this.pendingTarget=null;
      } catch { /* A not-yet-mounted row will retry only on a subsequent layout callback. */ }
    },0);
  }
  private groups(): PreferenceCategory[] {
    return CATEGORIES.filter((group: PreferenceCategory) => {
      if (this.serverId && group.device) return false;
      if (!this.values) return true;
      if (!this.scopeMatches(this.values)) return !this.serverId && (group.id==='connection'||group.id==='about');
      return group.id==='connection'||group.id==='about'||(!!this.serverId&&group.id==='storage')||(!this.serverId&&group.id==='notifications')||this.options(group).length>0||(!this.serverId&&group.id==='sync'&&this.legacyCharging()!==null);
    });
  }
  private activeGroup(): PreferenceCategory | undefined {
    const groups = this.groups();
    const requested=this.category==='account'?'storage':this.category==='webLoading'?'about':this.category;
    return groups.find((group: PreferenceCategory) => group.id === requested) || (this.wide ? groups[0] : undefined);
  }
  private scopeMatches(values: Policy): boolean {
    return !!values && values.scope === (this.serverId ? 'server' : 'global') && values.serverId === (this.serverId || null) &&
      Number.isSafeInteger(values.revision) && values.revision>=0 && !!values.settings && typeof values.settings==='object' && !Array.isArray(values.settings);
  }
  private policyEditable(values: Policy): boolean {
    return (values.editable === undefined || values.editable === true) && (values.readOnly === undefined || values.readOnly === false);
  }
  private editable(opt: Option, setting: Setting, values: Policy | null = this.values): boolean {
    if (!values || !this.scopeMatches(values) || !this.policyEditable(values)) return false;
    if (NOTIFICATION_KEYS.includes(opt.key) && !notificationSettingAvailable(opt.key,setting,!!this.serverId)) return false;
    if (setting.supported !== undefined && setting.supported !== true) return false;
    if ((setting.editable !== undefined && setting.editable !== true) ||
      (setting.readOnly !== undefined && setting.readOnly !== false) || (this.serverId && setting.scope === 'globalOnly')) return false;
    if (setting.scope !== undefined && setting.scope !== 'both' && setting.scope !== 'globalOnly') return false;
    if (typeof setting.value === 'boolean') return setting.type === undefined || setting.type === 'boolean';
    if (opt.choices.length > 0) return typeof setting.value === 'string' && (setting.type === undefined || setting.type === 'choice');
    return typeof setting.value === 'number' && Number.isSafeInteger(setting.value) && (setting.type === undefined || setting.type === 'integer');
  }
  private options(group: PreferenceCategory, values: Policy | null = this.values): Option[] {
    const known = this.serverId ? SERVICE : GENERAL.concat(SERVICE);
    const result: Option[] = [];
    if (values && !this.scopeMatches(values)) return result;
    for (const key of group.keys) {
      const option = known.find((entry: Option) => entry.key === key), setting = values?.settings[key];
      if (option && NOTIFICATION_KEYS.includes(key) && !notificationSettingAvailable(key,setting,!!this.serverId)) continue;
      if (setting && ((setting.supported !== undefined && setting.supported !== true) ||
          (setting.category !== undefined && setting.category !== (group.id === 'connection' ? 'network' : group.id)))) continue;
      if (option && (!values || (setting && (!this.serverId || setting.scope !== 'globalOnly')))) result.push(option);
    }
    return result;
  }
  private resettable(values: Policy): Option[] {
    const result: Option[] = [];
    if (!this.scopeMatches(values)) return result;
    for (const group of this.groups()) {
      for (const opt of this.options(group,values)) {
        const setting = values.settings[opt.key];
        if (setting && this.editable(opt,setting,values) && setting.override !== null && setting.override !== undefined) result.push(opt);
      }
    }
    return result;
  }
  private clearResetDraft(): void {
    this.resetKeys = []; this.resetNames = []; this.resetRevision = -1; this.resetServerId = ''; this.resetGeneration = -1; this.resetCore=undefined;
  }
  private prepareReset(): void {
    const values = this.values, core=host.core;
    if (!core || !this.reveal || !values || this.busy || !this.scopeMatches(values)) return;
    const options = this.resettable(values);
    this.resetKeys = options.map((opt: Option) => opt.key);
    this.resetNames = options.map((opt: Option) => this.t(opt.zh,opt.en));
    if (this.resetKeys.length === 0) {
      this.confirm = ''; this.clearResetDraft();
      this.message = this.serverId ? this.t('本服没有可重置的可用设置覆盖。','This server has no available overrides to reset.') :
        this.t('本机没有可重置的可用设置覆盖。','This device has no available overrides to reset.'); return;
    }
    this.resetRevision = values.revision; this.resetServerId = this.serverId; this.resetGeneration = this.generation; this.resetCore=core;
    this.message = ''; this.confirm = 'reset';
  }
  private canReset(): boolean {
    const values=this.values;
    return !!host.core && this.reveal && !this.busy && !!values && this.resettable(values).length>0;
  }
  private resetDescription(): string {
    return this.serverId ? this.t(`仅清除“${this.serverName || this.serverId}”的以下可用覆盖，恢复继承本机默认：`,
      `Remove only these available overrides for ${this.serverName || this.serverId} and inherit device defaults: `) :
      this.t('仅清除以下本机可用覆盖，恢复内置默认值；继承这些值的服务器也将随之更改：',
        'Restore only these available device settings to built-in defaults. Servers inheriting them will also change: ');
  }
  private resetVisible(): void {
    const core = host.core, values = this.values, id = this.resetServerId, revision = this.resetRevision;
    if (!core || core !== this.resetCore || !this.reveal || !values || this.busy || this.confirm !== 'reset' || id !== this.serverId ||
      this.resetGeneration !== this.generation || !this.scopeMatches(values) || !this.policyEditable(values) ||
      values.revision !== revision || this.resetKeys.length === 0) return;
    const currentKeys = this.resettable(values).map((opt: Option) => opt.key);
    if (!this.resetKeys.every((key: string) => currentKeys.includes(key))) return;
    const patch: Record<string, Scalar | null> = {};
    for (const key of this.resetKeys) patch[key] = null;
    this.writePolicy(patch);
  }
  private legacyCharging(values: Policy | null = this.values): Setting | null {
    if (this.serverId || !values || !this.scopeMatches(values)) return null;
    const setting=values.settings['chargingOnly'];
    return setting && setting.type==='boolean' && setting.scope==='globalOnly' && setting.value===true &&
      setting.override===true && setting.source==='global' && setting.parentValue===false ? setting : null;
  }
  private canRecoverCharging(values: Policy | null = this.values): boolean {
    if (!values || !this.policyEditable(values)) return false;
    const setting=this.legacyCharging(values);
    return !!setting && (setting.editable===undefined||setting.editable===true) && (setting.readOnly===undefined||setting.readOnly===false);
  }
  private clearCharging(): void {
    this.chargingConfirm=false; this.chargingRevision=-1; this.chargingGeneration=-1; this.chargingCore=undefined;
  }
  private prepareCharging(): void {
    const core=host.core, values=this.values;
    if (!core||this.busy||!values||!this.canRecoverCharging(values)) return;
    this.chargingCore=core; this.chargingRevision=values.revision; this.chargingGeneration=this.generation; this.chargingConfirm=true;
  }
  private recoverCharging(): void {
    const core=host.core, values=this.values, revision=this.chargingRevision;
    if (!this.chargingConfirm||this.busy||!core||core!==this.chargingCore||!values||
      this.chargingGeneration!==this.generation||values.revision!==revision||!this.canRecoverCharging(values)) return;
    this.clearCharging(); this.run(()=>core.patchSettings('',revision,{chargingOnly:null}));
  }
  private advanced(key: string): boolean {
    const advanced = this.values?.settings[key]?.advanced;
    if (typeof advanced === 'boolean') return advanced;
    return ['pauseAll','unmeteredOnly','hotLimit','activityLimit','privateBudgetMiB','messageBudgetMiB','retentionDays'].includes(key);
  }
  private visibleOptions(group: PreferenceCategory): Option[] {
    if (!this.reveal || !this.values || !this.scopeMatches(this.values)) return [];
    const term=(this.query||'').trim().toLowerCase(), all=this.options(group);
    const category=[group.id,group.zh,group.en,group.hintZh,group.hintEn].join(' ').toLowerCase();
    if (!term||category.includes(term)) return all;
    return all.filter((opt: Option)=>[opt.key,opt.zh,opt.en,this.advanced(opt.key)?'高级 advanced':''].join(' ').toLowerCase().includes(term));
  }
  private visibleGroups(): PreferenceCategory[] {
    if (!this.reveal) return [];
    const term=(this.query||'').trim().toLowerCase();
    if (!term) return this.groups();
    return this.groups().filter((group: PreferenceCategory)=>this.searchTargets(group).length>0 ||
      ((!!this.values && this.scopeMatches(this.values)) || this.specialTargets(group).length>0) &&
      [group.id,group.zh,group.en,group.hintZh,group.hintEn].join(' ').toLowerCase().includes(term));
  }
  private foregroundReasons(): string[] {
    if (!this.values||!this.scopeMatches(this.values)||!Array.isArray(this.values.blockedReasons)) return [];
    return this.values.blockedReasons.filter((code: string)=>typeof code==='string'&&
      !['backgroundOff','ineligible','powerSaving','gitLimitZero','accelerationOff','publicBudgetZero','notificationPermissionDenied','quietHours'].includes(code));
  }
  private trackingHint(): string {
    const cap=this.t('移动端运行上限：正文 6 个会话，总跟踪 16 个。状态总量至少包含正文预算。','Mobile runtime caps: 6 message sessions and 16 total tracked sessions. The total includes the message budget.');
    const values=this.values;
    if (!values||!this.scopeMatches(values)) return cap;
    const hot=values.settings['hotLimit'], total=values.settings['activityLimit'];
    if (!hot||!total||typeof hot.value!=='number'||typeof total.value!=='number'||!Number.isSafeInteger(hot.value)||!Number.isSafeInteger(total.value)||
      hot.value<0||total.value<0||(hot.type!==undefined&&hot.type!=='integer')||(total.type!==undefined&&total.type!=='integer')) return cap;
    const messages=Math.min(hot.value,6), tracking=Math.min(Math.max(total.value,hot.value),16);
    return cap+' '+this.t(`当前运行预算：正文 ${messages} 个，总跟踪 ${tracking} 个。`,`Current runtime budget: ${messages} message sessions and ${tracking} total tracked sessions.`);
  }
  private reason(code: string): string {
    switch (code) {
      case 'notSelected': return this.t('未选择此服','Not selected'); case 'backgroundOff': return this.t('后台总开关关闭','Background off');
      case 'pausedAll': return this.t('已暂停全部','All work paused'); case 'locked': return this.t('设备已锁定','Device locked');
      case 'offline': return this.t('离线','Offline'); case 'ineligible': return this.t('无后台资格','Background ineligible');
      case 'metered': return this.t('计量网络','Metered network'); case 'notCharging': return this.t('未充电','Not charging');
      case 'powerSaving': return this.t('省电模式','Power saving'); case 'identityUnverified': return this.t('身份未验证','Identity unverified');
      case 'globalCeiling': return this.t('受全局上限限制','Limited by the global cap'); default: return this.t('受设备约束','Device restriction');
    }
  }
  private numbers(key: string): void {
    const input = this.input.trim();
    if (this.timeKey(key)) {
      if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(input)) { this.message=this.t('请输入 24 小时制时间，例如 22:30。','Enter a 24-hour time, for example 22:30.'); return; }
      this.update(key,Number(input.slice(0,2))*60+Number(input.slice(3))); return;
    }
    const n = Number(input);
    if (!/^\d+$/.test(input) || !Number.isSafeInteger(n)) { this.message = this.t('请输入有效的非负整数。','Enter a nonnegative whole number.'); return; }
    this.update(key,n);
  }
  private licenseText(): void {
    const gen = this.generation;
    this.ctx().resourceManager.getRawFileContent('THIRD-PARTY-NOTICES.txt').then(data => {
      if (gen !== this.generation) return;
      if (data.length > 8 * 1024 * 1024) { this.message = this.t('许可文件过大，无法在此显示。','The notices are too large to display.'); return; }
      this.license = util.TextDecoder.create('utf-8').decodeToString(data);
    }).catch(() => { if (gen === this.generation) this.message = this.t('此构建未包含许可清单，不可发布。','Notices missing from this build; it cannot ship.'); });
  }
  @Builder
  small(label: string, click: () => void) {
    Button(label,{ type: ButtonType.Normal }).height(44).borderRadius(7).fontSize(14).backgroundColor($r('app.color.tint')).fontColor($r('app.color.signal')).enabled(!this.busy).onClick(click)
  }
  @Builder
  locationTitle(target: PreferenceTarget, size: number, strong: boolean = false) {
    Text(this.t(target.zh,target.en)).fontSize(size).fontWeight(strong?FontWeight.Medium:FontWeight.Normal)
      .fontColor(target.key && this.targetKey===target.key?$r('app.color.signal'):$r('app.color.ink'))
      .id(this.rowId(target)).focusable(true)
      .onAreaChange((_old: Area, area: Area)=>this.recordPosition(target,this.rowId(target),area))
  }
  @Builder
  networkOptions() {
    Column({ space: 8 }) {
      this.locationTitle(this.target('connection','proxy','连接代理','Connection proxy'),19,true)
      Text(this.t('用于本应用的原生连接。HTTP 和 SOCKS5 可选账号密码认证。','Used by native connections. HTTP and SOCKS5 support optional username and password authentication.')).fontSize(14).fontColor($r('app.color.muted'))
      if (this.network) {
        Text(this.t('当前生效：','Active now: ') + this.proxyLabel(this.network.activeProxy)).fontSize(14).fontColor($r('app.color.ink'))
        Text(this.t('已保存：','Saved: ') + this.proxyLabel(this.network.proxy)).fontSize(14).fontColor($r('app.color.muted'))
        Text(this.network.restartRequired ? this.t('已保存的配置将在完全退出并重新启动应用后生效。','The saved configuration takes effect after fully quitting and restarting the app.') : this.t('已保存的配置正在使用。后续修改在下次启动应用时生效。','The saved configuration is active. Further changes take effect on the next app launch.'))
          .fontSize(14).fontColor(this.network.restartRequired ? $r('app.color.caution') : $r('app.color.muted'))
        Text(this.t('代理模式','Proxy mode')).fontSize(14).fontColor($r('app.color.ink'))
        Select([{ value: this.t('直连','Direct') },{ value: 'HTTP' },{ value: 'SOCKS5' }])
          .selected(this.proxyMode === 'direct' ? 0 : (this.proxyMode === 'http' ? 1 : 2)).enabled(!this.busy).accessibilityText(this.t('代理模式','Proxy mode'))
          .onSelect((i: number) => {
            this.proxyMode = i === 0 ? 'direct' : (i === 1 ? 'http' : 'socks5');
            if (this.proxyMode === 'direct') this.clearProxyCredentialsDraft();
            this.networkMessage = '';
          })
        if (this.proxyMode !== 'direct') {
          Text(this.t('代理主机','Proxy host')).fontSize(14).fontColor($r('app.color.ink'))
          TextInput({ text: this.proxyHost, placeholder: 'proxy.example / 127.0.0.1 / ::1' }).maxLength(1024).enabled(!this.busy)
            .accessibilityText(this.t('代理主机','Proxy host')).onChange((v: string) => { this.proxyHost = v; this.networkMessage = ''; })
          Text(this.t('端口（1–65535）','Port (1–65535)')).fontSize(14).fontColor($r('app.color.ink'))
          TextInput({ text: this.proxyPort, placeholder: '8080' }).type(InputType.Number).maxLength(5).enabled(!this.busy)
            .accessibilityText(this.t('代理端口','Proxy port')).onChange((v: string) => { this.proxyPort = v; this.networkMessage = ''; })
          Text(this.t('代理用户名（可选）','Proxy username (optional)')).fontSize(14).fontColor($r('app.color.ink'))
          TextInput({ text: this.proxyUsername }).maxLength(255).copyOption(CopyOptions.None).enableAutoFill(false)
            .enabled(!this.busy && !this.removeProxyCredentials).accessibilityText(this.t('代理用户名','Proxy username'))
            .onChange((v: string) => { this.proxyUsername = v; this.networkMessage = ''; })
          Text(this.t('代理密码（可选）','Proxy password (optional)')).fontSize(14).fontColor($r('app.color.ink'))
          TextInput({ text: this.proxyPassword }).type(InputType.Password).maxLength(255).copyOption(CopyOptions.None).enableAutoFill(false)
            .enabled(!this.busy && !this.removeProxyCredentials).accessibilityText(this.t('代理密码','Proxy password'))
            .onChange((v: string) => { this.proxyPassword = v; this.networkMessage = ''; })
          if (this.network.proxy.hasCredentials) {
            Text(this.t('保留相同代理时，两项留空即可继续使用已保存的凭证。','Leave both fields blank to keep the saved credentials for this proxy.'))
              .fontSize(14).fontColor($r('app.color.muted'))
            Row({ space: 10 }) {
              Text(this.t('移除已保存的凭证','Remove saved credentials')).fontSize(14).fontColor($r('app.color.ink')).layoutWeight(1)
              Toggle({ type: ToggleType.Switch, isOn: this.removeProxyCredentials }).enabled(!this.busy)
                .accessibilityText(this.t('移除已保存的凭证','Remove saved credentials'))
                .onChange((on: boolean) => {
                  if (on) { this.proxyUsername = ''; this.proxyPassword = ''; }
                  this.removeProxyCredentials = on; this.networkMessage = '';
                })
            }.width('100%')
          }
        }
        this.small(this.t('保存代理设置','Save proxy settings'),() => this.saveNetwork())
      } else if (!this.networkMessage) {
        Text(this.t('正在读取连接设置…','Loading connection settings…')).fontSize(14).fontColor($r('app.color.muted'))
      }
      if (this.networkMessage) {
        Text(this.networkMessage).fontSize(14).fontColor($r('app.color.caution'))
        if (!this.network) { this.small(this.t('重试读取','Retry loading'),() => this.run(() => this.loadNetwork(this.generation))) }
      }
      Divider().color($r('app.color.rule')).margin({ top: 4 })
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  @Builder
  option(opt: Option, setting: Setting, category: string) {
    Column({ space: 5 }) {
      Row({ space: 10 }) {
        Column({ space: 3 }) {
          this.locationTitle(this.target(category,opt.key,opt.zh,opt.en),16)
          Text(this.source(setting) + '  /  ' + this.label(setting.value,opt.key) + (setting.active === false && setting.value === true ? this.t('（当前暂停）',' (paused)') : '')).fontSize(13).fontColor($r('app.color.muted'))
          if (this.serverId && setting.parentValue !== undefined) {
            Text(this.t('本机默认：','Device default: ') + this.label(setting.parentValue,opt.key)).fontSize(12).fontColor($r('app.color.muted'))
          }
          if (opt.key==='hotLimit'||opt.key==='activityLimit') {
            Text(this.trackingHint()).fontSize(12).fontColor($r('app.color.muted'))
          }
          if (opt.key==='privateBudgetMiB'||opt.key==='messageBudgetMiB') {
            Text(this.t('配额是上限，不会预分配空间；单服缓存也受本机私有缓存总上限约束。','Quotas are ceilings, not preallocated space. Per-server caches also obey the device private-cache limit.')).fontSize(12).fontColor($r('app.color.muted'))
          }
          if (opt.key === 'systemNotifications') {
            Text(this.t('关闭会撤回本机已有卡片，各服不能绕过；不会清空收件箱或修改另一台设备。','Turning this off withdraws this device’s cards. Server settings cannot bypass it; the inbox and other devices are unchanged.')).fontSize(12).fontColor($r('app.color.muted'))
          }
          if (opt.key === 'sound') {
            Text(this.t('保存声音偏好；此商业鸿蒙版本只投递静默摘要，不提供单项声音或快捷同意。','The sound preference is saved. This commercial HarmonyOS edition delivers quiet summaries only, without individual sounds or quick approval.')).fontSize(12).fontColor($r('app.color.muted'))
          }
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        if (!this.editable(opt,setting)) {
          Text(this.t('只读','Read-only')).fontSize(13).fontColor($r('app.color.muted'))
        } else if (typeof setting.value === 'boolean') {
          if (this.serverId) {
            Select([{ value: this.inheritedLabel(opt.key,setting) },{ value: this.t('开启','On') },{ value: this.t('关闭','Off') }])
              .selected(setting.override === null ? 0 : (setting.override === true ? 1 : 2)).enabled(!this.busy)
              .onSelect((i: number) => this.selectValue(opt,setting,i))
          } else {
            Toggle({ type: ToggleType.Switch, isOn: setting.value === true }).enabled(!this.busy)
              .accessibilityText(this.t(opt.zh,opt.en)).onChange((on: boolean) => { if (this.values?.settings[opt.key]===setting&&on!==setting.value) this.update(opt.key,on); })
          }
        } else if (opt.choices.length) {
          Select([{value:this.inheritedLabel(opt.key,setting)}].concat(opt.choices.map((v: string): SelectOption=>({value:this.label(v,opt.key)}))))
            .selected(setting.override===null?0:opt.choices.indexOf(setting.override as string)+1)
            .value(setting.override===null?this.inheritedLabel(opt.key,setting):this.label(setting.override,opt.key)).enabled(!this.busy)
            .onSelect((i: number)=>this.selectValue(opt,setting,i))
        } else {
          this.small(this.t('修改','Edit'), () => { this.editKey = opt.key; this.input = this.label(setting.value,opt.key); })
        }
      }.width('100%')
      if (!this.serverId&&typeof setting.value==='boolean'&&setting.override!==null&&setting.override!==undefined&&this.editable(opt,setting)) {
        this.small(this.t('恢复内置默认','Restore built-in default'),()=>{if(this.values?.settings[opt.key]===setting)this.update(opt.key,null);})
      }
      if(Object.prototype.hasOwnProperty.call(this.policyDrafts,opt.key)) {
        Text(this.t('未保存：','Unsaved: ')+(this.policyDrafts[opt.key]===null?this.t('恢复继承/默认','Restore inheritance/default'):this.label(this.policyDrafts[opt.key] as Scalar,opt.key))).fontSize(13).fontColor($r('app.color.caution'))
        Row({space:8}) {
          this.small(this.t('应用草稿','Apply draft'),()=>this.applyPolicyDraft(opt.key))
          this.small(this.t('丢弃草稿','Discard draft'),()=>this.discardPolicyDraft(opt.key))
        }
      }
      if (this.editKey === opt.key && this.editable(opt,setting)) {
        TextInput({ text: this.input, placeholder: this.timeKey(opt.key) ? '22:30' : '' }).enabled(!this.busy).type(this.timeKey(opt.key) ? InputType.Normal : InputType.Number)
          .maxLength(this.timeKey(opt.key) ? 5 : 12).accessibilityText(this.t(opt.zh,opt.en)).onChange((v: string) => { this.input = v; })
        Row({ space: 8 }) {
          this.small(this.t('保存','Save'),() => this.numbers(opt.key))
          if (this.serverId) { this.small(this.t('恢复继承','Inherit'),() => this.update(opt.key,null)) }
          this.small(this.t('取消','Cancel'), () => { this.editKey = ''; })
        }
      }
      Divider().color($r('app.color.rule'))
    }.width('100%').alignItems(HorizontalAlign.Start).padding({ top: 6, bottom: 6 })
  }
  @Builder
  directory(compact: boolean) {
    Column({space:8}) {
      Text(this.t('设置分类','Settings categories')).fontSize(14).fontWeight(FontWeight.Medium).fontColor($r('app.color.muted'))
      ForEach(this.directoryTargets(),(target: PreferenceTarget) => {
        Button({ type: ButtonType.Normal }) {
          Row({space:8}) {
            Column({space:3}) {
              Text(this.t(target.zh,target.en)).fontSize(15).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink')).width('100%')
              if (!compact && target.group) { Text(this.t(target.group.hintZh,target.group.hintEn)).fontSize(12).fontColor($r('app.color.muted')).width('100%') }
            }.layoutWeight(1).alignItems(HorizontalAlign.Start)
            Text('›').fontSize(18).fontColor($r('app.color.signal'))
          }.width('100%').padding({left:12,right:11,top:8,bottom:8})
        }.width('100%').constraintSize({minHeight:48}).borderRadius(8).enabled(!this.busy)
          .backgroundColor(this.activeGroup()?.id === target.category ? $r('app.color.tint') : $r('app.color.surface'))
          .id(this.directoryId(target)).onClick(() => this.locate(target))
          .onAreaChange((_old: Area, area: Area)=>this.recordPosition(target,this.directoryId(target),area))
        if (!!this.query.trim() && target.group) {
          ForEach(this.searchTargets(target.group),(result: PreferenceTarget)=>{
            Button({type:ButtonType.Normal}) {
              Column({space:3}) {
                Text(this.t(result.zh,result.en)+(this.advanced(result.key)?this.t(' · 高级',' · Advanced'):'')).fontSize(14).fontColor($r('app.color.ink')).width('100%')
                Text(this.t('定位查看，不修改设置','Locate and view; no settings change')).fontSize(12).fontColor($r('app.color.muted')).width('100%')
              }.alignItems(HorizontalAlign.Start).padding(10).width('100%')
            }.width('100%').constraintSize({minHeight:48}).borderRadius(8).backgroundColor($r('app.color.surface')).enabled(!this.busy)
              .id(this.directoryId(result)).onClick(()=>this.locate(result))
              .onAreaChange((_old: Area, area: Area)=>this.recordPosition(result,this.directoryId(result),area))
          },(result: PreferenceTarget):string=>this.directoryId(result)+':'+result.query)
        }
      },(target: PreferenceTarget): string => this.directoryId(target)+':'+target.query)
      if (!!this.query.trim() && !this.directoryTargets().length) { Text(this.t('没有匹配的可用设置','No matching available settings')).fontSize(14).fontColor($r('app.color.muted')) }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  @Builder
  clearControls() {
    if (this.confirm) {
      Text(this.confirm === 'assets' ? this.t('只清本服公共资源；不动登录、凭据和网站数据。','Clear this server’s public resources only. Site data and sign-in stay intact.') : (this.confirm === 'reader' ? this.t('只清本服私有阅读数据，不清登录或网站存储。','Clear this server’s private reader data only. Sign-in and site storage stay intact.') : this.resetDescription() + this.resetNames.join(this.t('、',', ')) + this.t('。不执行清理，保留登录与网站存储；未列出、隐藏或只读的覆盖不动。缓存仍按恢复后的配额和期限管理。','. No cleanup is requested; sign-in and site storage are kept. Unlisted, hidden or read-only overrides are untouched. Cached data remains subject to the restored quotas and retention periods.'))).fontColor($r('app.color.caution'))
      Row({ space: 8 }) {
        this.small(this.t('确认','Confirm'), () => {
          if (this.confirm === 'reset') { this.resetVisible(); return; }
          const core = host.core, id = this.serverId, action = this.confirm;
          if (core && id && (action === 'assets' || action === 'reader')) this.run(() => action === 'assets' ? core.clearPublic(id) : core.clearReader(id));
        })
        this.small(this.t('取消','Cancel'), () => { this.confirm = ''; this.clearResetDraft(); })
      }
    }
  }
  @Builder
  chargingControls() {
    Column({space:8}) {
      this.locationTitle(this.target('sync','charging','历史充电限制','Historical charging restriction'),16)
      Text(this.t('旧设置已开启“仅充电时自动跟踪”，但此端不能读取充电状态，可能使自动跟踪暂停；手动阅读不受这个条件影响。不会自动清除旧值。','An older setting requires charging for automatic tracking, but this host cannot observe charging. Automatic tracking may pause; manual reading is unaffected. The old value is never cleared automatically.')).fontSize(13).fontColor($r('app.color.muted'))
      if (this.chargingConfirm) {
        Text(this.t('只清除本机旧充电限制覆盖，恢复内置默认关闭；不改变其他设置、系统权限或旧版实时连接许可。','Clear only the device charging restriction override and restore its built-in off value. Other settings, system permissions and legacy live connection consent are unchanged.')).fontSize(13).fontColor($r('app.color.caution'))
        Row({space:8}) {
          this.small(this.t('确认恢复','Confirm restore'),()=>this.recoverCharging())
          this.small(this.t('取消','Cancel'),()=>this.clearCharging())
        }
      } else {
        Button(this.t('恢复内置充电限制','Restore built-in charging restriction'),{type:ButtonType.Normal}).height(40).fontSize(14)
          .enabled(!this.busy&&this.canRecoverCharging()).onClick(()=>this.prepareCharging())
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  @Builder
  notificationControls() {
    Column({space:8}) {
      this.locationTitle(this.target('notifications','permission','系统通知授权','System notification permission'),17,true)
      Text(this.noticePermission==='enabled'?this.t('系统授权：已允许','System permission: allowed'):
        this.noticePermission==='disabled'?this.t('系统授权：未允许','System permission: not allowed'):
        this.t('系统授权：不可读取，未视为已允许','System permission: unavailable; no grant assumed')).fontSize(14).fontColor($r('app.color.muted'))
      Text(this.t('只在本机应用前台、设备解锁且账号已核验时接收。后台受限、休眠或进程退出后不承诺送达；不会开启虚假后台资格。','Receive only while this device’s app is foreground, unlocked and the account is verified. Delivery is not promised during restricted background, sleep or process exit; no background entitlement is assumed.')).fontSize(14).fontColor($r('app.color.muted'))
      Text(this.t('本机总开关优先于各服；继承、开启和关闭只影响此设备。关闭提醒不清空收件箱、不标记已读、不处理请求。','The device master switch overrides server choices. Inherit, on and off affect this device only. Disabling notifications does not empty the inbox, mark read or decide requests.')).fontSize(13).fontColor($r('app.color.muted'))
      Flex({wrap:FlexWrap.Wrap}) {
        Button(this.permissionBusy?this.t('正在读取授权…','Checking permission…'):this.t('授权本机提醒','Authorize device notifications'),{type:ButtonType.Normal}).height(40).fontSize(14)
          .enabled(this.reveal&&!this.busy&&!this.permissionBusy&&this.noticePermission!=='enabled').onClick(()=>this.requestNoticePermission())
        Button(this.t('刷新授权状态','Refresh permission'),{type:ButtonType.Normal}).height(40).fontSize(14)
          .enabled(this.reveal&&!this.busy&&!this.permissionBusy).onClick(()=>this.refreshNoticePermission())
      }
      if (this.permissionMessage) { Text(this.permissionMessage).fontSize(13).fontColor($r('app.color.caution')) }
      Text(this.t('此端仅有静默摘要和查看收件箱，点击正文只核对查看；不提供未经真机验证的同意按钮。大纲与计划暂无原生精确详情时，请在已支持的客户端或原站处理。','This host offers quiet summaries and inbox viewing only. A tap revalidates viewing; no unverified approval buttons are offered. When native exact outline or plan details are unavailable, use a supported client or the original site.')).fontSize(13).fontColor($r('app.color.muted'))
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  @Builder
  accountControls() {
    Column({space:10}) {
      Text(this.t('本服账号与启动登录','Server account and startup sign-in')).fontSize(19).fontColor($r('app.color.ink'))
      Text(this.t('启动自动登录默认开启，但只有你明确保存完整用户名和密码后才生效；前台、解锁、在线时每次启动只尝试一次，与“恢复所选服务器”独立。不会自动绕过二次验证。','Startup sign-in defaults on, but only explicit saving of a complete username and password makes it eligible. It runs once per launch while foreground, unlocked and online, independently of restoring selected servers. It never bypasses a second factor.')).fontSize(13).fontColor($r('app.color.muted'))
      if (this.account && this.reveal) {
        Row({space:8}) {
          Toggle({type:ToggleType.Switch,isOn:this.account.startupAutoLogin}).enabled(!this.busy).onChange((value: boolean) => this.setStartup(value))
          Text(this.t('启动时自动登录此服','Sign in to this server at startup')).fontColor($r('app.color.ink')).layoutWeight(1)
        }
        Text(this.account.credentialsSaved ? this.t('本机已保存完整凭证。','Complete credentials are saved on this device.') : this.t('尚未保存完整凭证，请在本服原生登录时显式选择保存。','Complete credentials are not saved. Choose this explicitly during native sign-in.')).fontSize(13).fontColor($r('app.color.muted'))
      } else {
        this.small(this.t('读取账号偏好','Load account preferences'),() => this.loadAccount(this.generation).catch(() => {}))
      }
      if (this.accountMessage) { Text(this.accountMessage).fontSize(13).fontColor($r('app.color.muted')) }
      Text(this.t('网页登录凭证同步 unavailable：此端没有合格网页隔离分区。保留完整手输登录，不采集网页候选。','Web credential synchronization is unavailable: this host has no qualified web partition. Full manual native sign-in remains available; web candidates are not collected.')).fontSize(13).fontColor($r('app.color.muted'))
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  @Builder
  categoryDetail(group: PreferenceCategory) {
    Column({space:11}) {
      this.locationTitle(this.target(group.id,'',group.zh,group.en),21,true)
      Text(this.t(group.hintZh,group.hintEn)).fontSize(13).fontColor($r('app.color.muted')).width('100%')
      if (group.id === 'connection' && !this.serverId) { this.networkOptions() }
      if (group.id === 'notifications') { this.notificationControls() }
      if (group.id === 'storage' && this.serverId) {
        this.accountControls()
        ExportPanel({serverId:this.serverId,profile:this.profile,authEpoch:this.authEpoch,selected:this.selected,mount:this.mount,warnHttp:this.warnHttp})
      }
      if (group.id === 'sync') {
        Text(this.t('此版本只在前台自动发现与跟踪，不运行原生消息后台同步；已授权的系统提醒也只在前台接收。运行条件不阻断手动阅读，网页和旧版连接许可保持独立。','This edition discovers and tracks in the foreground only, without native background message sync. Authorized system alerts are also received only in the foreground. Run conditions do not block manual reading. Web and legacy connection consent remain separate.')).fontSize(14).fontColor($r('app.color.muted'))
        if (this.foregroundReasons().length>0) {
          Text(this.foregroundReasons().map((v: string)=>this.reason(v)).join(' / ')).fontSize(13).fontColor($r('app.color.muted'))
        }
        if (!this.serverId&&this.legacyCharging()!==null) { this.chargingControls() }
      }
      if (this.values) {
        ForEach(this.visibleOptions(group).filter((opt: Option)=>!this.advanced(opt.key)),(opt: Option)=>{
          if (this.values&&this.values.settings[opt.key]) { this.option(opt,this.values.settings[opt.key],group.id) }
        },(opt: Option):string=>opt.key)
        if (this.visibleOptions(group).some((opt: Option)=>this.advanced(opt.key))) {
          if (!!this.query.trim()) {
            Text(this.t('高级设置（搜索匹配）','Advanced settings matching search')).fontSize(14).fontColor($r('app.color.muted'))
          } else if (this.advanced(this.editKey)) {
            Text(this.t('正在编辑高级设置','Editing an advanced setting')).fontSize(14).fontColor($r('app.color.muted'))
          } else {
            this.small(this.advancedOpen?this.t('收起高级设置','Collapse advanced settings'):this.t('高级设置','Advanced settings'),()=>this.toggleAdvanced())
          }
          if (this.advancedOpen||!!this.query.trim()||this.advanced(this.editKey)) {
            ForEach(this.visibleOptions(group).filter((opt: Option)=>this.advanced(opt.key)),(opt: Option)=>{
              if (this.values&&this.values.settings[opt.key]) { this.option(opt,this.values.settings[opt.key],group.id) }
            },(opt: Option):string=>opt.key)
          }
        }
      } else if (!this.message && group.id !== 'about') {
        Text(this.t('正在读取设置…','Loading settings…')).fontSize(13).fontColor($r('app.color.muted'))
      }
      if (group.id === 'sync' && this.reveal && this.legacy !== null) {
        this.locationTitle(this.target('sync','legacy','旧版原生实时连接','Legacy native live connection'),19,true)
        if (this.legacy) {
          this.small(this.t('撤销许可','Revoke consent'),() => this.updateLegacy(false))
        } else if (this.confirmLegacy) {
          Text(this.t('旧版连接会在 WebSocket URL 中携带会话凭据；服务器或代理可能将其写入日志。仅为此已验证的服务器授权，与网页后台任务无关。',
            'This legacy connection puts a session credential in the WebSocket URL. Servers or proxies may write it to logs. Consent applies only to this verified server and does not enable web background tasks.')).fontColor($r('app.color.caution'))
          Row({ space:8 }) {
            this.small(this.t('我了解，允许','Allow'),() => this.updateLegacy(true))
            this.small(this.t('取消','Cancel'),() => { this.confirmLegacy = false; })
          }
        } else {
          this.small(this.t('允许旧版实时连接…','Allow legacy live connection…'),() => { this.confirmLegacy = true; })
        }
      }
      if (group.id === 'storage' && this.serverId && this.values && this.scopeMatches(this.values)) {
        this.locationTitle(this.target('storage','assets','公共资源仓','Public resources'),19,true)
        Text(this.assets ? `${this.assets.items} / ${this.assets.bytes} B` : this.t('用量未知','Usage unknown')).fontColor($r('app.color.muted'))
        Text(this.t('未验证资源加速能力；网络响应仍由原站提供。','Resource acceleration is not verified. Responses still come from the original site.')).fontSize(14).fontColor($r('app.color.muted'))
        Flex({wrap:FlexWrap.Wrap}) {
          this.small(this.t('清公共资源','Clear public assets'),() => { this.confirm='assets'; })
          this.small(this.t('清私有消息','Clear private messages'),() => { this.confirm='reader'; })
        }
      }
      if (group.id === 'about' && !this.serverId) {
        this.locationTitle(this.target('about','notices','NarraFork Connector','NarraFork Connector'),17,true)
        this.small(this.t('第三方许可','Third-party notices'),() => this.licenseText())
        if (this.license) { Text(this.license).fontSize(13).fontColor($r('app.color.ink')).copyOption(CopyOptions.InApp) }
      }
      if (this.values && group.id !== 'about') {
        Button(this.serverId ? this.t('重置本服可用覆盖','Reset available server overrides') :
          this.t('恢复本机可用默认值','Restore available device defaults'),{type:ButtonType.Normal}).height(40).fontSize(14)
          .enabled(this.canReset()).onClick(() => this.prepareReset())
        this.clearControls()
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  @Builder
  body(scope: PreferenceTarget) {
    Column({space:12}) {
      if (this.wide) {
        Row({space:18}) {
          Column() { this.directory(true) }.width(214)
          Column() {
            if (this.activeGroup()) { this.categoryDetail(this.activeGroup()!) }
          }.layoutWeight(1)
        }.alignItems(VerticalAlign.Top).width('100%')
      } else if (this.activeGroup()) {
        this.small(this.t('返回分类','Back to categories'),() => { this.category=''; })
        this.categoryDetail(this.activeGroup()!)
      } else { this.directory(false) }
    }.width('100%').alignItems(HorizontalAlign.Start)
      .onAreaChange((_old: Area, area: Area)=>this.recordLayout(scope,area))
  }
  @Builder
  preferences(scope: PreferenceTarget) {
    Column({space:12}) {
      Text(this.t('设置','Settings')).fontSize(23).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
      Text(this.serverId ? this.t(`仅此服务器：${this.serverName}`,`This server only: ${this.serverName}`) : this.t('本机默认值 · 不修改原站设置','Device defaults · Does not change original site settings'))
        .fontSize(14).padding(10).borderRadius(8).width('100%').backgroundColor($r('app.color.tint')).fontColor($r('app.color.ink'))
      if (this.message) { Text(this.message).fontColor($r('app.color.caution')) }
      if(this.policyStatus) { Text(this.policyStatusText()).fontSize(13).fontColor($r('app.color.caution')) }
      TextInput({text:this.query,placeholder:this.t('搜索设置，包括高级项','Search settings, including advanced items')}).maxLength(128).enableAutoFill(false)
        .accessibilityText(this.t('搜索设置','Search settings')).id(this.searchId(scope)).onChange((value: string)=>this.search(value))
      if (!!this.query.trim()) { this.small(this.t('清除搜索','Clear search'),()=>this.search('')) }
      // Keep the search field mounted; a new layout key recreates only results/details and their area callbacks.
      ForEach([this.layoutVersion],(layout: number)=>{ this.body(this.target('','','','',layout)) },(layout: number):string=>String(layout))
    }.width('100%').alignItems(HorizontalAlign.Start).padding(20)
      .onAreaChange((_old: Area, area: Area)=>this.recordContent(scope,area))
  }
  build() {
    Scroll(this.scroller) {
      if (!this.reveal) {
        Column({space:12}) {
          Text(this.t('设置','Settings')).fontSize(23).fontColor($r('app.color.ink'))
          Text(this.t('解锁后查看当前范围的设置。','Unlock to view settings for the current scope.')).fontSize(14).fontColor($r('app.color.muted'))
        }.width('100%').alignItems(HorizontalAlign.Start).padding(20)
      } else {
        // Recreate the display-only subtree on a scope generation, so layout callbacks cannot belong to an old scope.
        ForEach([this.generation],(_gen: number)=>{ this.preferences(this.target('','','','')) },(gen: number):string=>String(gen))
      }
    }.width('100%').height('100%').align(Alignment.Top)
  }
}
