import { common } from '@kit.AbilityKit';
import { Connector, NoticeCategory, NoticeRoute, Server, showHttpWarning, loginSnapshot, notificationCategoryAllowed,
  notificationPolicyReply, notificationSettingAvailable, notificationSwitch } from '../host/Connector';
import { NotificationPermissionState, notificationPermission } from '../platform/NativePlatform';
import { takeNoticeRoute, noticeRouteCurrent } from '../host/NoticeDelivery';
import { AuthPanel } from './AuthPanel';
import { applyAppearance, text } from '../host/Appearance';
import { host } from '../host/SessionHost';
import { ServerWebPane } from '../web/ServerWebPane';
import { ReadPanel } from './ReadPanel';
import { PreferencePanel } from './PreferencePanel';
import { ManagementPage } from './ManagementPage';
import { checkedManagementMount, validManagementName } from '../host/ManagementBridge';
import { DownloadPanel } from './DownloadPanel';
import { downloads } from '../platform/DownloadHost';

@Entry
@Component
struct Index {
  @State private servers: Server[] = [];
  @State private serverId: string = '';
  @State private screen: string = 'management';
  @State private managerAvailable: boolean = true;
  @State private widthVp: number = 0;
  private managementBack: (() => void) | null = null;
  private returnToManagement: boolean = false;
  @State private settingsCategory: string = '';
  @State private phase: string = 'loading';
  @State private busy: boolean = false;
  @State private message: string = '';
  @State private url: string = '';
  @State private draftWarning: boolean = false;
  private inspectTimer: number = -1;
  @State private name: string = '';
  @State private confirmation: string = '';
  @State private narrator: string = '';
  @State private readerIntent: number = 0;
  private pendingReaderIntent: NoticeRoute | null = null;
  @StorageLink('nfNoticeTick') @Watch('noticeArrived') noticeTick: number = 0;
  @StorageLink('nfAccountTick') @Watch('accountChanged') accountTick: number = 0;
  @State private online: Server | null = null;
  @State private noticeMaster: boolean | null = null;
  @State private noticePermission: NotificationPermissionState = 'unavailable';
  @State private noticeSettings: Record<string, boolean> = {};
  private statusSerial: number = 0;
  private statusTimer: number = -1;
  private attached: boolean = false;
  @StorageLink('nfPrivateVisible') @Watch('changeVisibility') reveal: boolean = false;
  @StorageLink('nfLocale') locale: string = 'system';
  private gen: number = 0;
  private viewEpoch: number = 0;
  private presentedServer: string = '';
  private t(zh: string,en: string): string { return text(this.locale,zh,en); }
  private current(): Server | undefined { return this.servers.find((s: Server) => s.id === this.serverId); }
  private ctx(): common.UIAbilityContext { return this.getUIContext().getHostContext() as common.UIAbilityContext; }
  aboutToAppear(): void { this.attached = true; this.initialize(); }
  aboutToDisappear(): void {
    this.attached = false; this.gen++; this.statusSerial++; this.cancelStatus(); this.pendingReaderIntent = null; this.hideWeb(); this.setPresented('');
  }
  private cancelStatus(): void { if (this.statusTimer !== -1) clearTimeout(this.statusTimer); this.statusTimer = -1; }
  private scheduleStatus(): void {
    this.cancelStatus();
    if (!this.attached || !this.reveal || this.phase !== 'ready') return;
    this.statusTimer = setTimeout(() => { this.statusTimer = -1; this.refreshBinding(); },15000);
  }
  onBackPress(): boolean {
    if (this.screen === 'home') return false;
    if (this.screen === 'management') {
      if (this.managementBack) this.managementBack(); else this.go('home');
      return true;
    }
    this.back(); return true;
  }
  private back(): void {
    if (this.widthVp < 720 && ['global','policy'].includes(this.screen) && this.settingsCategory) { this.settingsCategory=''; return; }
    if (this.returnToManagement) { this.returnToManagement = false; this.go('management'); return; }
    if (['auth','read','policy','inbox','web','downloads'].includes(this.screen) && this.current()) this.go('details',this.serverId);
    else this.go('home');
  }
  private async initialize(): Promise<void> {
    this.phase = 'loading'; const gen = ++this.gen;
    try {
      const core = await host.open(this.ctx()); const list = await core.list();
      if (gen !== this.gen) return;
      this.servers = list; this.phase = 'ready'; this.noticeArrived(); this.refreshDelivery();
      try { const p = await core.policy(); if (gen === this.gen) applyAppearance(p,this.ctx(),core); } catch {}
      if (gen === this.gen && this.reveal) await this.refreshBinding();
      this.scheduleStatus();
    } catch { if (gen === this.gen) this.phase = 'failed'; }
  }
  private changeVisibility(): void {
    this.statusSerial++; this.cancelStatus();
    if (!this.reveal) {
      this.hideWeb(); this.narrator = ''; this.pendingReaderIntent = null; this.setPresented('');
      this.noticeMaster = null; this.noticePermission = 'unavailable'; this.noticeSettings = {};
    } else { this.syncPresented(); this.noticeArrived(); if (this.phase === 'ready') this.refreshBinding(); }
  }
  private setPresented(id:string): void {
    if (id === this.presentedServer) return;
    const core = host.core, old = this.presentedServer; this.presentedServer = id;
    if (!core) return;
    if (old) { const previous = this.servers.find((s:Server) => s.id === old); if (previous) core.scope(old,previous.selected,0).catch(()=>{}); }
    if (id) core.scope(id,true,1).catch(()=>{});
  }
  private syncPresented(): void {
    const row = this.current();
    this.setPresented(this.reveal && row?.selected && !row.cleanup && ['details','auth','read','inbox','web'].includes(this.screen) ? row.id : '');
  }
  private refreshDelivery(): void { host.refreshNotices(this.servers.some((s:Server)=>s.selected && !s.cleanup && loginSnapshot(s).loginState === 'verified')); }
  private async loadNoticeStatus(core: Connector, rows: Server[], gen: number, serial: number): Promise<void> {
    const live=():boolean=>this.attached && this.reveal && gen===this.gen && serial===this.statusSerial && host.core===core;
    if (!live()) return;
    const global=await core.policy(), permission=await notificationPermission();
    if (!live()) return;
    const master=notificationPolicyReply(global) && notificationSettingAvailable('systemNotifications',global.settings['systemNotifications'],false) ?
      notificationSwitch(global,'systemNotifications') : null;
    const settings:Record<string,boolean> = {}, categories:NoticeCategory[] = ['outline','plan','waiting','chat','other'];
    for (const row of rows) {
      if (!live()) return;
      try {
        const policy=await core.policy(row.id);
        if (!live()) return;
        if (notificationPolicyReply(policy,row.id) && notificationSettingAvailable('notifyServer',policy.settings['notifyServer'],true)) {
          settings[row.id]=categories.some(category=>notificationCategoryAllowed(policy,category));
        }
      } catch { /* An unavailable server setting is not treated as enabled. */ }
    }
    if (live()) { this.noticeMaster=master; this.noticePermission=permission; this.noticeSettings=settings; }
  }
  private accountChanged(): void { if (this.phase === 'ready' && this.reveal) this.refreshBinding(); }
  private async refreshBinding(): Promise<void> {
    const core = host.core, gen = this.gen, serial=++this.statusSerial;
    if (!core || !this.attached || !this.reveal) return;
    try {
      const rows = await core.list();
      if (gen !== this.gen || serial !== this.statusSerial || !this.reveal || host.core !== core) return;
      this.servers = rows; this.syncPresented(); this.refreshDelivery();
      await this.loadNoticeStatus(core,rows,gen,serial);
    } catch { if (serial === this.statusSerial && this.reveal) { this.noticeMaster=null; this.noticeSettings={}; } }
    finally { if (serial === this.statusSerial) this.scheduleStatus(); }
  }
  private noticeArrived(): void { if (this.phase !== 'ready' || !this.reveal) return; const route = takeNoticeRoute(); if (route) this.openChecked(route,() => noticeRouteCurrent(route)); }
  private async openChecked(route:NoticeRoute, guard:()=>boolean = ()=>true): Promise<void> {
    if (!this.reveal || this.busy) return;
    const core = host.core, view = this.viewEpoch; if (!core || !guard()) return;
    if (!route.serverId) { this.go('inboxes'); return; }
    let list:Server[]; try { list = await core.list(); } catch { return; }
    if (!this.reveal || view !== this.viewEpoch || this.busy || !guard()) return;
    const row = list.find((s:Server) => s.id === route.serverId);
    if (!row || !row.selected || row.cleanup || !row.userId || row.profile !== route.profile || row.authEpoch !== route.authEpoch) return;
    this.servers = list;
    this.go(route.narratorId ? 'read' : 'inbox',row.id);
    if (route.narratorId) {
      this.pendingReaderIntent = route;
      this.narrator = route.narratorId;
      this.readerIntent++;
    }
  }
  private claimReaderIntent(id: string, narrator: string, seq: number): boolean {
    const intent = this.pendingReaderIntent, row = this.current();
    if (!this.reveal || this.screen !== 'read' || seq !== this.readerIntent || !intent || !row?.selected || row.cleanup ||
        row.id !== id || intent.serverId !== id || intent.narratorId !== narrator || intent.profile !== row.profile || intent.authEpoch !== row.authEpoch) return false;
    this.pendingReaderIntent = null; // Never consume the same click again after a redraw or a reattachment.
    return true;
  }
  private editAddress(draft: string): void {
    this.url = draft; this.draftWarning = false;
    clearTimeout(this.inspectTimer);
    if (!showHttpWarning(draft)) return;
    const view = this.viewEpoch;
    this.inspectTimer = setTimeout(async () => {
      if (view !== this.viewEpoch || this.screen !== 'add') return;
      const warn = await host.core?.inspectHttp(draft);
      if (view === this.viewEpoch && draft === this.url) this.draftWarning = warn !== false;
    }, 150);
  }
  private hideWeb(): void {
    this.viewEpoch++;
    this.online = null;
    if (this.screen === 'web') this.screen = 'details';
  }
  private go(screen: string,id: string = ''): void {
    this.hideWeb(); this.confirmation = ''; this.narrator = ''; this.pendingReaderIntent = null; this.message = ''; this.settingsCategory = '';
    if (screen === 'home' || screen === 'management') this.returnToManagement = false;
    this.screen = screen;
    if (id) this.serverId = id;
    if (screen === 'add') { this.editAddress(''); this.name = ''; }
    if (screen === 'details' && this.current()) this.name = this.current()!.name;
    this.syncPresented();
  }
  private async mobileNavigate(page: string, id: string): Promise<void> {
    const core = host.core, visit = this.viewEpoch, generation = this.gen;
    const live = (): boolean => this.attached && this.reveal && this.screen === 'management' &&
      this.viewEpoch === visit && this.gen === generation && host.core === core;
    if (!core || !live()) return;
    if (page === 'home') { this.returnToManagement = false; this.go('home'); return; }
    // The shared page may have just added, renamed or selected a server. Do not open
    // an ArkUI panel with the previous periodic snapshot or a missing profile.
    if (id) {
      let rows: Server[];
      try { rows = await core.list(); } catch { if (live()) this.fallbackManagement(); return; }
      if (!live()) return;
      const row = rows.find((s: Server) => s.id === id);
      if (!row || (row.cleanup && page !== 'management') || (!row.selected && ['auth','inbox','reader'].includes(page))) return;
      this.statusSerial++;
      this.servers = rows;
      this.scheduleStatus();
    } else if (page !== 'settings') return;
    this.returnToManagement = true;
    if (page === 'settings') this.go(id ? 'policy' : 'global',id);
    else if (page === 'auth') this.go('auth',id);
    else if (page === 'inbox') this.go('inbox',id);
    else if (page === 'reader') this.go('read',id);
    else if (page === 'management') this.go('details',id);
  }
  private fallbackManagement(): void {
    if (this.screen !== 'management') return;
    this.managerAvailable = false;
    this.go('home');
    this.refreshBinding();
    this.message = this.t('工作台暂不可用，已切换到原生管理页。','Workbench unavailable. Switched to the native manager.');
  }
  private error(code: string): string {
    const normalized = code.toUpperCase();
    if (normalized === 'IDENTITYMODECONFLICT') return this.t('此服保留了另一种登录方式。先显式退出，再选择新的方式。','This server retains another sign-in mode. Sign out explicitly before changing it.');
    if (normalized.includes('CLEANUP')) return this.t('清理未完成。旧身份已停用，可在本服重试。','Cleanup is pending. The old account is disabled; retry on this server.');
    if (normalized.includes('PARTITION')) return this.t('此设备尚未验证独立持久分区，未打开原页。','Independent persistent storage is unverified. The site was not opened.');
    if (normalized.includes('URL') || normalized.includes('ADDRESS') || normalized.includes('MOUNT') || normalized.includes('ENDPOINT')) return this.t('地址不受支持。请填写不带账号、查询或片段的服务地址。','Unsupported address. Enter a service URL without credentials, query or fragment.');
    return this.t('操作未完成，请检查当前状态后重试。','Operation did not finish. Check the current state and retry.');
  }
  private run(op: (core: Connector) => Promise<void>): void {
    const core = host.core, gen = this.gen;
    if (!core || this.busy) return;
    this.busy = true; this.message = ''; this.statusSerial++; this.cancelStatus();
    op(core).catch((err: Error) => { if (gen === this.gen) this.message = this.error(err.message); }).finally(async () => {
      try { const list = await core.list(); if (gen === this.gen) { this.servers = list; this.syncPresented(); this.refreshDelivery(); } } catch { if (gen === this.gen) this.phase = 'failed'; }
      if (gen === this.gen) { this.busy = false; if (this.reveal) this.refreshBinding(); }
    });
  }
  private openSite(): void {
    const id = this.serverId, version = ++this.viewEpoch;
    this.run(async (core: Connector) => {
      if (!this.reveal) throw new Error('PRIVATE_LOCKED');
      const row = await core.openPane(id);
      if (!this.reveal || this.serverId !== id || version !== this.viewEpoch) { await core.scope(id,row.selected,0); return; }
      this.online = row; this.screen = 'web';
    });
  }
  private toggle(row: Server): void {
    if (row.selected && this.online?.id === row.id) this.hideWeb();
    this.run(async (core: Connector) => {
      if (row.selected) { await core.cancelAuth(row); await downloads.revoke(row.id); }
      await core.select(row.id,!row.selected);
    });
  }
  private saveServer(): void {
    if (!this.attached || !this.reveal || this.screen !== 'add' || this.busy) return;
    const name = this.name.trim();
    let mount: string;
    try { mount = checkedManagementMount(this.url.trim()); }
    catch { this.message = this.t('地址格式无效。请输入不含账号、查询或片段的 HTTP / HTTPS 挂载地址。','Invalid address. Enter an HTTP / HTTPS mount without credentials, query or fragment.'); return; }
    if (!validManagementName(name,true)) { this.message = this.t('显示名称无效。','Invalid display name.'); return; }
    this.editAddress(mount);
    const view = this.viewEpoch, generation = this.gen;
    this.run(async (core: Connector) => {
      const row = await core.add(mount,name);
      // Saving is durable even after Back. Only the initiating view may move to the new record.
      if (!this.attached || !this.reveal || this.screen !== 'add' || this.viewEpoch !== view ||
          this.gen !== generation || host.core !== core) return;
      this.go('details',row.id); this.name = row.name;
    });
  }
  private wipe(kind: 'logout' | 'remove' | 'retry'): void {
    const id = this.serverId, generation = this.gen;
    let view = this.viewEpoch, screen = this.screen;
    const current = (core: Connector): boolean => this.attached && this.reveal && host.core === core &&
      this.gen === generation && this.viewEpoch === view && this.screen === screen && this.serverId === id;
    this.run(async (core: Connector) => {
      const row = this.current();
      if (row && row.id === id) await core.cancelAuth(row);
      await downloads.revoke(id);
      await core.cleanup(id,kind,() => {
        // Durable intent has already disabled the identity. A departed view must not be reopened.
        if (this.gen !== generation || host.core !== core) return;
        this.servers=this.servers.map((row:Server):Server=>row.id===id?{id:row.id,name:row.name,url:row.url,profile:row.profile,
          authEpoch:row.authEpoch,selected:false,userId:null,loginMode:row.loginMode,loginState:'cleanup',verifiedAt:null,
          cleanup:kind==='retry'?(row.cleanup ?? 'logout'):kind}:row);
        if (current(core)) { this.go('details',id); view = this.viewEpoch; screen = this.screen; }
      });
      if (current(core)) { this.go('home'); this.serverId = ''; }
    });
  }
  private state(row: Server): string {
    if (!this.reveal) return this.t('已锁定','Locked');
    return row.cleanup ? this.t('待清理','Cleanup pending') : (row.selected ? this.t('已选择连接','Selected for connection') : this.t('未连接','Disconnected'));
  }
  private loginLabel(row: Server): string {
    if (!this.reveal) return this.t('登录状态已隐藏','Sign-in state hidden');
    switch (loginSnapshot(row).loginState) {
      case 'locked': return this.t('设备已锁定','Device locked');
      case 'cleanup': return this.t('正在清理账号','Account cleanup pending');
      case 'disconnected': return this.t('已断开，登录未核验','Disconnected; sign-in not checked');
      case 'offline': return this.t('离线，当前登录未核验','Offline; current sign-in not checked');
      case 'checking': return this.t('正在核验登录','Checking sign-in');
      case 'verified': return this.t('当前账号已核验','Current account verified');
      case 'webUnknown': return this.t('已选择网页登录 · 状态待核验','Web sign-in selected · state unverified');
      case 'signedOut': return this.t('尚未登录','Signed out');
      case 'mfa': return this.t('等待双重验证','Waiting for two-step verification');
      case 'expired': return this.t('登录已过期','Sign-in expired');
      case 'unavailable': return this.t('登录核验暂不可用','Sign-in verification unavailable');
      case 'mismatch': return this.t('账号或登录方式不匹配','Account or sign-in mode mismatch');
      default: return this.t('登录尚未核验','Sign-in not yet verified');
    }
  }
  private identity(row: Server): string {
    return this.reveal && loginSnapshot(row).loginState === 'verified' && row.userId ? row.userId + this.t(' 已登录',' signed in') : this.loginLabel(row);
  }
  private loginSource(row: Server): string {
    const mode=loginSnapshot(row).loginMode;
    return mode==='native'?this.t('原生登录','Native sign-in'):mode==='web'?this.t('网页登录','Web sign-in'):this.t('尚未选择登录方式','No sign-in mode selected');
  }
  private noticeLabel(row: Server): string {
    if (!this.reveal) return this.t('提醒状态已隐藏','Notification state hidden');
    if (this.noticeMaster===false) return this.t('本机通知总开关关闭','Device notifications off');
    if (this.noticeSettings[row.id]===false) return this.t('本服通知关闭','Server notifications off');
    if (this.noticeMaster===null || this.noticeSettings[row.id]===undefined) return this.t('通知设置尚未确认','Notification settings unconfirmed');
    if (this.noticePermission==='disabled') return this.t('系统未授权通知','System notifications not authorized');
    if (this.noticePermission!=='enabled') return this.t('系统授权不可读取','System permission unavailable');
    return this.t('通知已开启 · 仅前台接收','Notifications on · foreground only');
  }
  private verifiedTime(row: Server): string {
    const stamp=loginSnapshot(row).verifiedAt;
    return stamp===null?this.t('尚无核验记录','No verification recorded'):new Date(stamp).toLocaleString();
  }
  @Builder
  action(label: string, click: () => void, strong: boolean = false, enabled: boolean = true) {
    Button(label,{ type: ButtonType.Normal }).borderRadius(7).fontSize(15).height(44).padding({ left: 13,right: 13 })
      .backgroundColor(strong ? $r('app.color.signal') : $r('app.color.tint')).fontColor(strong ? $r('app.color.on_signal') : $r('app.color.signal')).enabled(enabled && !this.busy).onClick(click)
  }
  @Builder
  serverList() {
    Column({ space: 12 }) {
      Text(this.t('服务器','Servers')).fontSize(24).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink')).width('100%')
      Flex({ wrap: FlexWrap.Wrap }) {
        this.action(this.t('刷新状态','Refresh status'), () => this.refreshBinding(),false,this.reveal)
        this.action(this.t('添加服务器','Add server'), () => this.go('add'),true)
      }.width('100%')
      if (!this.servers.length) {
        Text(this.t('尚未添加服务器','No servers yet')).fontSize(17).fontColor($r('app.color.ink'))
        Text(this.t('添加你的 NF 服务地址。','Add your NF service address.')).fontSize(14).fontColor($r('app.color.muted'))
      }
      ForEach(this.servers,(row: Server) => {
        Column({ space: 4 }) {
          Row({ space: 10 }) {
            Text(this.reveal ? row.name : this.t('服务器','Server')).fontSize(18).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink')).layoutWeight(1)
            Text(this.state(row)).fontSize(13).fontColor(row.cleanup ? $r('app.color.caution') : $r('app.color.signal'))
          }.width('100%')
Text(this.identity(row)).fontSize(14).fontColor($r('app.color.muted'))
Text(this.noticeLabel(row)).fontSize(13).fontColor($r('app.color.muted'))
if (this.reveal) { Text(row.url).fontSize(14).fontColor($r('app.color.muted')).maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis }) }
}.width('100%').alignItems(HorizontalAlign.Start).padding(14)
.border({ width: 1, color: this.widthVp >= 720 && this.serverId === row.id ? $r('app.color.signal') : $r('app.color.rule'), radius: 8 })
.backgroundColor(this.widthVp >= 720 && this.serverId === row.id ? $r('app.color.tint') : $r('app.color.surface'))
.accessibilityGroup(true).accessibilityText((this.reveal ? row.name : this.t('服务器','Server')) + ', ' + this.state(row) + ', ' + this.identity(row) + ', ' + this.noticeLabel(row)).focusable(true).onClick(() => { if (!this.busy) this.go('details',row.id); })
      },(row: Server): string => row.id)
    }.alignItems(HorizontalAlign.Start).width('100%')
  }
  @Builder
  details(row: Server) {
    Column({ space: 15 }) {
      Text(this.reveal ? row.name : this.t('服务器','Server')).fontSize(25).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
      if (this.reveal) {
        Text(this.t('挂载地址','Mount address')).fontSize(14).fontColor($r('app.color.muted'))
        Text(row.url).fontSize(15).fontColor($r('app.color.muted')).maxLines(3).textOverflow({ overflow: TextOverflow.Ellipsis }).copyOption(CopyOptions.InApp).width('100%')
        if (showHttpWarning(row.url,row.warnHttp)) { Text(this.t('HTTP 明文连接：登录信息和内容不会加密传输。','Plaintext HTTP connection: sign-in information and content are sent without encryption.')).fontSize(14).fontColor($r('app.color.caution')) }
      }
      Text(this.state(row)).fontColor(row.cleanup ? $r('app.color.caution') : $r('app.color.signal'))
      if (!this.reveal) {
        Text(this.t('解锁后核对账号、通知和服务器详情。','Unlock to check the account, notifications and server details.')).fontColor($r('app.color.muted'))
      } else if (row.cleanup) {
        Text(this.t('旧分区已停用。本机须确认该服清理成功后才能重新使用。','This profile is disabled until its cleanup is confirmed.')).fontColor($r('app.color.caution'))
        this.action(this.t('重试清理','Retry cleanup'),() => this.wipe('retry'),true)
      } else {
        Text(this.identity(row)).fontSize(16).fontColor($r('app.color.ink'))
        Text(this.t('身份来源：','Identity source: ') + this.loginSource(row)).fontSize(14).fontColor($r('app.color.muted'))
        Text(this.t('最近核验：','Last verification: ') + this.verifiedTime(row)).fontSize(14).fontColor($r('app.color.muted'))
        Text(this.noticeLabel(row)).fontSize(14).fontColor($r('app.color.muted'))
        Text(this.t('后台可用性：仅前台接收，设备须解锁且账号已核验；休眠、受限后台和退出后不承诺送达。','Background availability: foreground reception only, with an unlocked device and verified account. Delivery is not promised during sleep, restricted background or process exit.')).fontSize(14).fontColor($r('app.color.muted'))
        Flex({wrap:FlexWrap.Wrap}) {
          this.action(this.t('刷新状态','Refresh status'),()=>this.refreshBinding())
          this.action(this.t('本机提醒设置与授权','Device notifications and authorization'),()=>{this.go('policy',row.id);this.settingsCategory='notifications';})
        }
        Flex({ wrap: FlexWrap.Wrap }) {
          this.action(row.selected ? this.t('断开此服','Disconnect') : this.t('选择连接','Select server'), () => this.toggle(row),!row.selected)
          if (this.reveal && host.core?.supports(row) === true) {
            this.action(this.t('打开在线原页','Open original site'), () => this.openSite(),row.selected,row.selected)
          }
        }
        if (host.core?.supports(row) !== true) { Text(this.t('此设备未验证按服持久分区。在线原页和原页登录已停用。','Per-server persistent storage is unverified. Site access and sign-in are disabled.')).fontSize(14).fontColor($r('app.color.caution')) }
        Divider().color($r('app.color.rule'))
        Flex({ wrap: FlexWrap.Wrap }) {
          this.action(this.t('此服设置','Server settings'),() => this.go('policy',row.id))
          this.action(this.t('账号、导出与存储','Account, export and storage'),() => { this.go('policy',row.id); this.settingsCategory = 'storage'; })
          this.action(this.t('原生下载','Native downloads'),() => this.go('downloads',row.id))
          this.action(this.t('本服原生登录','Native sign-in'),() => this.go('auth',row.id),false,row.selected && this.reveal)
          this.action(this.t('只读阅读','Reader'),() => this.go('read',row.id))
          this.action(this.t('收件箱','Inbox'),() => this.go('inbox',row.id))
        }
        Text(this.t('显示名称','Display name')).fontSize(14).fontColor($r('app.color.muted'))
        TextInput({ text: this.name, placeholder: this.t('显示名称','Display name') }).maxLength(192).width('100%')
          .accessibilityText(this.t('显示名称','Display name')).onChange((v: string) => { this.name = v; })
        this.action(this.t('保存显示名称','Save name'),() => {
          const name = this.name.trim();
          if (!validManagementName(name,false)) { this.message = this.t('显示名称无效。','Invalid display name.'); return; }
          this.run(async (core: Connector) => { await core.rename(row.id,name); });
        },false,validManagementName(this.name.trim(),false) && this.name.trim() !== row.name)
        Divider().color($r('app.color.rule'))
        Flex({ wrap: FlexWrap.Wrap }) {
          this.action(this.t('退出本服登录','Sign out'),() => { this.confirmation = 'logout'; })
          this.action(this.t('移除服务器','Remove server'),() => { this.confirmation = 'remove'; })
        }
        if (this.confirmation) {
          Text(this.confirmation === 'remove' ? this.t('移除此地址，并清除它的网站数据和本机凭据？','Remove this address, its site data and saved credentials?') : this.t('清除此服的网站数据和本机凭据？地址会保留。','Erase this server’s site data and saved credentials? Its address will be kept.')).fontColor($r('app.color.caution'))
          Row({ space: 10 }) {
            this.action(this.t('确认','Confirm'), () => this.wipe(this.confirmation === 'remove' ? 'remove' : 'logout'),true)
            this.action(this.t('取消','Cancel'), () => { this.confirmation = ''; })
          }
        }
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  @Builder
  content() {
    if (this.screen === 'add') {
      Column({ space: 12 }) {
        Text(this.t('添加服务器','Add server')).fontSize(24).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
        Text(this.t('挂载地址','Mount address')).fontSize(14).fontColor($r('app.color.muted'))
        TextInput({ text:this.url, placeholder:'https://nf.example/team/' }).accessibilityText(this.t('挂载地址','Mount address'))
          .maxLength(2048).width('100%').onChange((v:string) => { this.editAddress(v); })
        Text(this.t('支持 HTTP / HTTPS 服务地址。','HTTP / HTTPS service addresses are supported.')).fontSize(14).fontColor($r('app.color.muted'))
        if (this.draftWarning) { Text(this.t('HTTP 明文连接：登录信息和内容不会加密传输。','Plaintext HTTP connection: sign-in information and content are sent without encryption.')).fontSize(14).fontColor($r('app.color.caution')) }
        Text(this.t('显示名称（可选）','Display name (optional)')).fontSize(14).fontColor($r('app.color.muted'))
        TextInput({ text:this.name, placeholder:this.t('显示名称（可选）','Display name (optional)') }).maxLength(192).width('100%')
          .accessibilityText(this.t('显示名称（可选）','Display name (optional)')).onChange((v:string) => { this.name = v; })
        this.action(this.t('保存地址','Save address'), () => this.saveServer(),true,!!this.url.trim())
      }.alignItems(HorizontalAlign.Start).width('100%')
    } else if (this.screen === 'inboxes') {
      Column({space:12}) {
        Text(this.t('收件箱','Inboxes')).fontSize(23).fontColor($r('app.color.ink'))
        ForEach(this.servers.filter((s:Server) => s.selected && !s.cleanup),(s:Server) => {
          this.action(this.reveal ? s.name : this.t('服务器','Server'),()=>this.go('inbox',s.id),false,this.reveal)
        },(s:Server):string => s.id)
        if (!this.servers.some((s:Server) => s.selected && !s.cleanup)) { Text(this.t('没有已选择的服务器。','No selected servers.')).fontColor($r('app.color.muted')) }
      }.alignItems(HorizontalAlign.Start).width('100%')
    } else if (this.screen === 'auth' && this.current()) { AuthPanel({serverId:this.serverId,serverName:this.current()!.name,mount:this.current()!.url,warnHttp:this.current()!.warnHttp !== false,profile:this.current()!.profile,authEpoch:this.current()!.authEpoch,changed:()=>this.refreshBinding(),reader:()=>this.go('read',this.serverId)}) }
    else if (this.screen === 'downloads') { DownloadPanel() }
    else if (this.screen === 'global') { PreferencePanel({ serverId:'', wide:this.widthVp >= 720, category:this.$settingsCategory }) }
    else if (this.screen === 'policy' && this.current()) {
      PreferencePanel({ serverId:this.serverId, serverName:this.current()!.name, profile:this.current()!.profile,
        mount:this.current()!.url, warnHttp:this.current()!.warnHttp !== false,
        authEpoch:this.current()!.authEpoch, selected:this.current()!.selected, wide:this.widthVp >= 720, category:this.$settingsCategory })
    }
    else if ((this.screen === 'inbox' || this.screen === 'read') && this.current()) {
      ReadPanel({ serverId:this.serverId, mode:this.screen, selected:this.current()!.selected, profile:this.current()!.profile,
        authEpoch:this.current()!.authEpoch, initialNarrator:this.narrator, initialIntent:this.readerIntent,
        claimInitial:(id:string,narrator:string,seq:number) => this.claimReaderIntent(id,narrator,seq),
        openChecked:(r:NoticeRoute)=>this.openChecked(r), openSite:() => this.openSite(), openDownloads:() => this.go('downloads',this.serverId) })
    }
    else if (this.current() && this.screen === 'details') { this.details(this.current()!) }
    else if (this.widthVp < 720) { this.serverList() }
    else { Text(this.t('选择一个服务器','Choose a server')).fontColor($r('app.color.muted')).fontSize(19) }
  }
  build() {
    Column() {
      if (this.screen !== 'management' || this.phase !== 'ready') {
        Row({ space: 12 }) {
          Text('NarraFork').fontSize(22).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink')).layoutWeight(1)
          if (this.screen !== 'home') {
            this.action(this.screen === 'web' ? this.t('关闭原页','Close site') : this.t('返回','Back'),() => this.back())
          }
          if (this.screen === 'home' && this.managerAvailable) this.action(this.t('工作台','Workbench'), () => this.go('management'),true,this.phase === 'ready')
          if (this.screen !== 'downloads') this.action(this.t('下载','Downloads'), () => this.go('downloads',this.serverId),false,this.phase === 'ready' && this.reveal)
          if (this.screen !== 'global') this.action(this.t('设置','Settings'), () => this.go('global'),false,this.phase === 'ready')
        }.backgroundColor($r('app.color.surface')).width('100%').padding(14)
        Divider().color($r('app.color.rule'))
      }
      if (this.message) { Text(this.message).fontSize(14).fontColor($r('app.color.caution')).padding(10) }
      if (this.phase !== 'ready') {
        Column({space:16}) {
          Text(this.phase === 'loading' ? this.t('正在读取本机配置…','Opening local settings…') : this.t('本机数据未打开，未连接任何服务器。','Local data could not be opened. No server was connected.')).fontColor($r('app.color.muted'))
          if (this.phase === 'failed') { this.action(this.t('重试','Retry'),() => this.initialize()) }
        }.padding(24)
      } else if (this.screen === 'management' && this.managerAvailable) {
        ManagementPage({ onNavigate: (page: string, id: string): void => { this.mobileNavigate(page,id); },
          onFallback: (): void => this.fallbackManagement(), onBackHome: (): void => this.go('home'),
          onRegisterBack: (handler: (() => void) | null): void => { this.managementBack = handler; } })
      } else if (this.screen === 'web' && this.online && this.reveal) {
        ServerWebPane({ serverId:this.online.id,profile:this.online.profile,mountUrl:this.online.url,connected:this.online.selected })
      } else {
        Row() {
          if (this.widthVp >= 720 && this.screen !== 'global' && this.screen !== 'policy') {
            Scroll() { Column() { this.serverList() }.padding(18).width('100%') }.width('36%').height('100%').align(Alignment.Top)
            Divider().vertical(true).color($r('app.color.rule')).height('100%')
          }
          if (this.screen === 'global' || this.screen === 'policy') {
            // PreferencePanel owns its Scroll so category round trips can restore a verified row and offset.
            Column() { this.content() }.layoutWeight(1).height('100%').alignItems(HorizontalAlign.Start)
          } else {
            Scroll() { Column() { this.content() }.padding(20).width('100%').alignItems(HorizontalAlign.Start) }.layoutWeight(1).height('100%').align(Alignment.Top)
          }
        }.layoutWeight(1).width('100%')
      }
    }.width('100%').height('100%').backgroundColor($r('app.color.startup')).onAreaChange((_old:Area,next:Area) => { this.widthVp = Number(next.width); })
  }
}
