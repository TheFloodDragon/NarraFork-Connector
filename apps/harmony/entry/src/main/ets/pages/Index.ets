import { common } from '@kit.AbilityKit';
import { Connector, NoticeRoute, Server, showHttpWarning } from '../host/Connector';
import { takeNoticeRoute, noticeRouteCurrent } from '../host/NoticeDelivery';
import { AuthPanel } from './AuthPanel';
import { applyAppearance, text } from '../host/Appearance';
import { host } from '../host/SessionHost';
import { ServerWebPane } from '../web/ServerWebPane';
import { ReadPanel } from './ReadPanel';
import { PreferencePanel } from './PreferencePanel';

@Entry
@Component
struct Index {
  @State private servers: Server[] = [];
  @State private serverId: string = '';
  @State private screen: string = 'home';
  @State private widthVp: number = 0;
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
  @State private online: Server | null = null;
  @StorageLink('nfPrivateVisible') @Watch('changeVisibility') reveal: boolean = false;
  @StorageLink('nfLocale') locale: string = 'system';
  private gen: number = 0;
  private viewEpoch: number = 0;
  private presentedServer: string = '';
  private t(zh: string,en: string): string { return text(this.locale,zh,en); }
  private current(): Server | undefined { return this.servers.find((s: Server) => s.id === this.serverId); }
  private ctx(): common.UIAbilityContext { return this.getUIContext().getHostContext() as common.UIAbilityContext; }
  aboutToAppear(): void { this.initialize(); }
  aboutToDisappear(): void { this.gen++; this.pendingReaderIntent = null; this.hideWeb(); this.setPresented(''); }
  onBackPress(): boolean { if (this.screen === 'home') return false; this.back(); return true; }
  private back(): void {
    if (this.widthVp < 720 && ['global','policy'].includes(this.screen) && this.settingsCategory) { this.settingsCategory=''; return; }
    if (['auth','read','policy','inbox','web'].includes(this.screen) && this.current()) this.go('details',this.serverId);
    else this.go('home');
  }
  private async initialize(): Promise<void> {
    this.phase = 'loading'; const gen = ++this.gen;
    try {
      const core = await host.open(this.ctx()); const list = await core.list();
      if (gen !== this.gen) return;
      this.servers = list; this.phase = 'ready'; this.noticeArrived(); this.refreshDelivery();
      try { const p = await core.policy(); if (gen === this.gen) applyAppearance(p,this.ctx(),core); } catch {}
    } catch { if (gen === this.gen) this.phase = 'failed'; }
  }
  private changeVisibility(): void { if (!this.reveal) { this.hideWeb(); this.narrator = ''; this.pendingReaderIntent = null; this.setPresented(''); } else { this.syncPresented(); this.noticeArrived(); } }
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
  private refreshDelivery(): void { host.refreshNotices(this.servers.some((s:Server)=>s.selected && !s.cleanup && !!s.userId)); }
  private async refreshBinding(): Promise<void> {
    const core = host.core, gen = this.gen; if (!core) return;
    try { const rows = await core.list(); if (gen === this.gen) { this.servers = rows; this.syncPresented(); this.refreshDelivery(); } } catch {}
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
    this.hideWeb(); this.confirmation = ''; this.narrator = ''; this.pendingReaderIntent = null; this.message = ''; this.settingsCategory = ''; this.screen = screen;
    if (id) this.serverId = id;
    if (screen === 'add') { this.editAddress(''); this.name = ''; }
    if (screen === 'details' && this.current()) this.name = this.current()!.name;
    this.syncPresented();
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
    this.busy = true; this.message = '';
    op(core).catch((err: Error) => { if (gen === this.gen) this.message = this.error(err.message); }).finally(async () => {
      try { const list = await core.list(); if (gen === this.gen) { this.servers = list; this.syncPresented(); this.refreshDelivery(); } } catch { if (gen === this.gen) this.phase = 'failed'; }
      if (gen === this.gen) this.busy = false;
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
    this.run(async (core: Connector) => { await core.select(row.id,!row.selected); });
  }
  private wipe(kind: 'logout' | 'remove' | 'retry'): void {
    const id = this.serverId;
    this.run(async (core: Connector) => {
      await core.cleanup(id,kind,() => { if (this.serverId === id) this.go('details',id); });
      if (this.serverId === id) { this.go('home'); this.serverId = ''; }
    });
  }
  private state(row: Server): string {
    return row.cleanup ? this.t('待清理','Cleanup pending') : (row.selected ? this.t('已选择','Selected') : this.t('未连接','Disconnected'));
  }
  @Builder
  action(label: string, click: () => void, strong: boolean = false, enabled: boolean = true) {
    Button(label,{ type: ButtonType.Normal }).borderRadius(7).fontSize(15).height(44).padding({ left: 13,right: 13 })
      .backgroundColor(strong ? $r('app.color.signal') : $r('app.color.tint')).fontColor(strong ? $r('app.color.on_signal') : $r('app.color.signal')).enabled(enabled && !this.busy).onClick(click)
  }
  @Builder
  serverList() {
    Column({ space: 12 }) {
      Row({ space: 8 }) {
        Text(this.t('服务器','Servers')).fontSize(24).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink')).layoutWeight(1)
        this.action(this.t('添加','Add'), () => this.go('add'),true)
      }.width('100%')
      if (!this.servers.length) {
        Text(this.t('尚未添加服务器','No servers yet')).fontSize(17).fontColor($r('app.color.ink'))
        Text(this.t('添加你的 NF 服务地址。','Add your NF service address.')).fontSize(14).fontColor($r('app.color.muted'))
      }
      ForEach(this.servers,(row: Server) => {
        Column({ space: 4 }) {
          Row({ space: 10 }) {
            Text(row.name).fontSize(18).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink')).layoutWeight(1)
            Text(this.state(row)).fontSize(13).fontColor(row.cleanup ? $r('app.color.caution') : $r('app.color.signal'))
          }.width('100%')
          Text(row.url).fontSize(14).fontColor($r('app.color.muted')).maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
        }.width('100%').alignItems(HorizontalAlign.Start).padding(14)
        .border({ width: 1, color: this.widthVp >= 720 && this.serverId === row.id ? $r('app.color.signal') : $r('app.color.rule'), radius: 8 })
        .backgroundColor(this.widthVp >= 720 && this.serverId === row.id ? $r('app.color.tint') : $r('app.color.surface'))
        .accessibilityGroup(true).accessibilityText(row.name + ', ' + this.state(row)).focusable(true).onClick(() => { if (!this.busy) this.go('details',row.id); })
      },(row: Server): string => row.id)
    }.alignItems(HorizontalAlign.Start).width('100%')
  }
  @Builder
  details(row: Server) {
    Column({ space: 15 }) {
      Text(row.name).fontSize(25).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
      Text(row.url).fontSize(15).fontColor($r('app.color.muted')).copyOption(CopyOptions.InApp)
      if (showHttpWarning(row.url,row.warnHttp)) { Text(this.t('HTTP 明文连接：登录信息和内容不会加密传输。','Plaintext HTTP connection: sign-in information and content are sent without encryption.')).fontSize(14).fontColor($r('app.color.caution')) }
      Text(this.state(row)).fontColor(row.cleanup ? $r('app.color.caution') : $r('app.color.signal'))
      if (row.cleanup) {
        Text(this.t('旧分区已停用。本机须确认该服清理成功后才能重新使用。','This profile is disabled until its cleanup is confirmed.')).fontColor($r('app.color.caution'))
        this.action(this.t('重试清理','Retry cleanup'),() => this.wipe('retry'),true)
      } else {
        Text(this.reveal && row.userId ? this.t('当前绑定：','Current binding: ') + row.userId : this.t('尚无已验证的在线身份','No verified online identity')).fontSize(14).fontColor($r('app.color.muted'))
        Flex({ wrap: FlexWrap.Wrap }) {
          this.action(row.selected ? this.t('断开此服','Disconnect') : this.t('选择连接','Select server'), () => this.toggle(row),!row.selected)
          this.action(this.t('打开在线原页','Open original site'), () => this.openSite(),row.selected,row.selected && this.reveal && (host.core?.supports(row) === true))
        }
        if (host.core?.supports(row) !== true) { Text(this.t('此设备未验证按服持久分区。在线原页和原页登录已停用。','Per-server persistent storage is unverified. Site access and sign-in are disabled.')).fontSize(14).fontColor($r('app.color.caution')) }
        Divider().color($r('app.color.rule'))
        Flex({ wrap: FlexWrap.Wrap }) {
          this.action(this.t('此服设置','Server settings'),() => this.go('policy',row.id))
          this.action(this.t('本服原生登录','Native sign-in'),() => this.go('auth',row.id),false,row.selected && this.reveal)
          this.action(this.t('只读阅读','Reader'),() => this.go('read',row.id))
          this.action(this.t('收件箱','Inbox'),() => this.go('inbox',row.id))
        }
        TextInput({ text: this.name, placeholder: this.t('显示名','Display name') }).maxLength(128).accessibilityText(this.t('显示名','Display name')).onChange((v: string) => { this.name = v; })
        this.action(this.t('保存显示名','Save name'),() => this.run(async (core: Connector) => { await core.rename(row.id,this.name); }),false,!!this.name.trim() && this.name.trim() !== row.name)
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
        TextInput({ text:this.url, placeholder:'https://nf.example/team/' }).accessibilityText(this.t('服务地址','Service address')).maxLength(2048).onChange((v:string) => { this.editAddress(v); })
        Text(this.t('支持 HTTP / HTTPS 服务地址。','HTTP / HTTPS service addresses are supported.')).fontSize(14).fontColor($r('app.color.muted'))
        if (this.draftWarning) { Text(this.t('HTTP 明文连接：登录信息和内容不会加密传输。','Plaintext HTTP connection: sign-in information and content are sent without encryption.')).fontSize(14).fontColor($r('app.color.caution')) }
        TextInput({ text:this.name, placeholder:this.t('显示名（可选）','Display name (optional)') }).maxLength(128).onChange((v:string) => { this.name = v; })
        this.action(this.t('保存地址','Save address'), () => this.run(async (core:Connector) => { const s = await core.add(this.url,this.name); this.go('details',s.id); this.name = s.name; }),true,!!this.url.trim())
      }.alignItems(HorizontalAlign.Start).width('100%')
    } else if (this.screen === 'inboxes') {
      Column({space:12}) {
        Text(this.t('收件箱','Inboxes')).fontSize(23).fontColor($r('app.color.ink'))
        ForEach(this.servers.filter((s:Server) => s.selected && !s.cleanup),(s:Server) => {
          this.action(s.name,()=>this.go('inbox',s.id))
        },(s:Server):string => s.id)
        if (!this.servers.some((s:Server) => s.selected && !s.cleanup)) { Text(this.t('没有已选择的服务器。','No selected servers.')).fontColor($r('app.color.muted')) }
      }.alignItems(HorizontalAlign.Start).width('100%')
    } else if (this.screen === 'auth' && this.current()) { AuthPanel({serverId:this.serverId,serverName:this.current()!.name,mount:this.current()!.url,warnHttp:this.current()!.warnHttp !== false,profile:this.current()!.profile,authEpoch:this.current()!.authEpoch,changed:()=>this.refreshBinding(),reader:()=>this.go('read',this.serverId)}) }
    else if (this.screen === 'global') { PreferencePanel({ serverId:'', wide:this.widthVp >= 720, category:this.$settingsCategory }) }
    else if (this.screen === 'policy' && this.current()) {
      PreferencePanel({ serverId:this.serverId, serverName:this.current()!.name, profile:this.current()!.profile,
        authEpoch:this.current()!.authEpoch, selected:this.current()!.selected, wide:this.widthVp >= 720, category:this.$settingsCategory })
    }
    else if ((this.screen === 'inbox' || this.screen === 'read') && this.current()) {
      ReadPanel({ serverId:this.serverId, mode:this.screen, selected:this.current()!.selected, profile:this.current()!.profile,
        authEpoch:this.current()!.authEpoch, initialNarrator:this.narrator, initialIntent:this.readerIntent,
        claimInitial:(id:string,narrator:string,seq:number) => this.claimReaderIntent(id,narrator,seq),
        openChecked:(r:NoticeRoute)=>this.openChecked(r), openSite:() => this.openSite() })
    }
    else if (this.current() && this.screen === 'details') { this.details(this.current()!) }
    else if (this.widthVp < 720) { this.serverList() }
    else { Text(this.t('选择一个服务器','Choose a server')).fontColor($r('app.color.muted')).fontSize(19) }
  }
  build() {
    Column() {
      Row({ space: 12 }) {
        Text('NarraFork').fontSize(22).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink')).layoutWeight(1)
        if (this.screen !== 'home') {
          this.action(this.screen === 'web' ? this.t('关闭原页','Close site') : this.t('返回','Back'),() => this.back())
        }
        if (this.screen !== 'global') this.action(this.t('设置','Settings'), () => this.go('global'),false,this.phase === 'ready')
      }.backgroundColor($r('app.color.surface')).width('100%').padding(14)
      Divider().color($r('app.color.rule'))
      if (this.message) { Text(this.message).fontSize(14).fontColor($r('app.color.caution')).padding(10) }
      if (this.phase !== 'ready') {
        Column({space:16}) {
          Text(this.phase === 'loading' ? this.t('正在读取本机配置…','Opening local settings…') : this.t('本机数据未打开，未连接任何服务器。','Local data could not be opened. No server was connected.')).fontColor($r('app.color.muted'))
          if (this.phase === 'failed') { this.action(this.t('重试','Retry'),() => this.initialize()) }
        }.padding(24)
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
