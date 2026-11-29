import { common } from '@kit.AbilityKit';
import { Inbox, InboxItem, NoticeBinding, NoticeRoute, ReaderBlock, ReaderPage, ReaderRow, Server, displayLeaseMs, lockedPage } from '../host/Connector';
import { syncDeviceNotices } from '../host/NoticeDelivery';
import { host } from '../host/SessionHost';
import { text } from '../host/Appearance';

@Component
export struct ReadPanel {
  @Prop @Watch('reset') serverId: string = '';
  @Prop @Watch('reset') mode: string = 'read';
  @Prop @Watch('reset') selected: boolean = false;
  @Prop @Watch('reset') initialNarrator: string = '';
  openChecked: (route: NoticeRoute) => void = (_route: NoticeRoute) => {};
  openSite: () => void = () => {};
  @StorageLink('nfPrivateVisible') @Watch('reset') reveal: boolean = false;
  @StorageLink('nfLocale') locale: string = 'system';
  @State private name: string = '';
  @State private source: string = '';
  @State private page: ReaderPage = lockedPage();
  @State private inbox: Inbox = { locked: true, items: [] };
  @State private busy: boolean = false;
  @State private message: string = '';
  private activeServer: string = '';
  private inboxOwner: Server | null = null;
  private attached: boolean = false;
  private usedInitial: string = '';
  private generation: number = 0;
  private concealTimer: number = -1;
  private cancelTimer(): void { if (this.concealTimer !== -1) clearTimeout(this.concealTimer); this.concealTimer = -1; }
  private concealAfter(gen: number, ms: number): void {
    this.cancelTimer();
    this.concealTimer = setTimeout(() => { if (gen === this.generation) this.invalidate(); }, ms);
  }
  private t(zh: string,en: string): string { return text(this.locale,zh,en); }
  aboutToAppear(): void { this.attached = true; this.reset(); }
  aboutToDisappear(): void { this.attached = false; this.usedInitial = ''; this.invalidate(); }
  private invalidate(): void {
    this.generation++; this.cancelTimer();
    const core = host.core;
    if (core && this.activeServer && this.source) core.releaseRead(this.activeServer,this.source).catch(() => {});
    this.inboxOwner = null; this.source = ''; this.activeServer = ''; this.name = ''; this.page = lockedPage(); this.inbox = { locked: true, items: [] }; this.message = ''; this.busy = false;
  }
  private active(gen: number, id: string): boolean {
    return this.attached && gen === this.generation && this.reveal && AppStorage.get<boolean>('nfPrivateVisible') === true && this.selected && this.serverId === id;
  }
  private reset(): void {
    this.invalidate();
    if (this.mode !== 'read' || !this.initialNarrator) this.usedInitial = '';
    const gen = this.generation, id = this.serverId;
    // Parent may change mode, server and initial target in a single render. Observe the finished selection only once.
    Promise.resolve().then(() => {
      if (!this.active(gen,id)) return;
      if (this.mode === 'inbox') { this.refreshInbox(); return; }
      const name = this.initialNarrator, key = id + ':' + name;
      if (this.mode === 'read' && name.length > 0 && name.length <= 128 && !/[^A-Za-z0-9_-]/.test(name) && this.usedInitial !== key) {
        this.usedInitial = key; this.name = name; this.read(false);
      }
    });
  }
  private async refreshInbox(): Promise<void> {
    const core = host.core, gen = ++this.generation, id = this.serverId;
    if (!core || !this.active(gen,id) || this.mode !== 'inbox') return;
    this.activeServer = id; this.cancelTimer(); this.inboxOwner = null; this.inbox = { locked: true, items: [] }; this.message = ''; this.busy = true;
    try {
      await core.scope(id,true,1);
      if (!this.active(gen,id)) return;
      const owner = (await core.list()).find(row => row.id === id && row.selected && !row.cleanup && !!row.userId);
      if (!owner || !this.active(gen,id)) return;
      const response = await core.inbox(id);
      if (response.locked || !this.active(gen,id) || !await core.bound(owner) || !this.active(gen,id)) return;
      this.inbox = response; this.inboxOwner = owner; this.concealAfter(gen,60000);
      const ctx = this.getUIContext().getHostContext() as common.UIAbilityContext;
      syncDeviceNotices(ctx,core,() => this.active(gen,id) && host.core === core).catch(() => {});
    }
    catch { if (gen === this.generation) this.message = this.t('收件箱暂不可用。','Inbox unavailable.'); }
    finally { if (gen === this.generation) this.busy = false; }
  }
  private async viewItem(item: InboxItem): Promise<void> {
    const core = host.core, row = this.inboxOwner, gen = this.generation, id = this.serverId;
    if (!core || !row || this.busy || this.mode !== 'inbox' || this.inbox.locked || item.resolved || !this.active(gen,id)) return;
    this.busy = true; this.message = '';
    const proof: NoticeBinding = { serverId:id, profile:row.profile, authEpoch:row.authEpoch, actionId:item.actionId };
    try {
      if (!await core.bound(row)) { if (this.active(gen,id)) this.invalidate(); return; }
      if (!this.active(gen,id)) return;
      const route = await core.viewAlert(item.actionId,id,proof);
      if (!this.active(gen,id)) return;
      if (route && route.serverId === id && route.profile === row.profile && route.authEpoch === row.authEpoch && route.narratorId) {
        const latest = await core.inbox(id);
        if (!this.active(gen,id)) return;
        if (!await core.bound(row)) { if (this.active(gen,id)) this.invalidate(); return; }
        if (!this.active(gen,id)) return;
        this.inbox = latest;
        if (!latest.locked && latest.items.some(i => i.actionId === item.actionId && !i.resolved)) { this.openChecked(route); return; }
      }
      this.message = this.t('没有可打开的阅读目标，已留在本服收件箱。','No reading target is available. You’re still in this server’s inbox.');
    } catch { if (this.active(gen,id)) this.message = this.t('提醒已不可用。','Alert unavailable.'); }
    finally { if (gen === this.generation) this.busy = false; }
  }
  private async read(older: boolean): Promise<void> {
    const core = host.core, id = this.serverId, name = this.name.trim();
    if (!this.active(this.generation,id) || !core || this.mode !== 'read' || !name || (older && (this.source !== name || this.page.beforeSeq === null))) return;
    const gen = ++this.generation;
    const cursor = older ? this.page.beforeSeq : null;
    if (this.source && this.source !== name) core.releaseRead(id,this.source).catch(() => {});
    // Discard the previous projection before the new authorization result; keep one bounded page, never an unbounded local archive.
    this.cancelTimer(); this.page = lockedPage(); this.message = ''; this.busy = true; this.activeServer = id; this.source = name;
    try {
      await core.scope(id,true,1);
      if (!this.active(gen,id)) return;
      const owner = (await core.list()).find(row => row.id === id && row.selected && !row.cleanup && !!row.userId);
      if (!owner || !this.active(gen,id)) return;
      const p = await core.read(id,name,cursor);
      if (!this.active(gen,id) || !await core.bound(owner) || !this.active(gen,id)) return;
      if (!p.rows.length) { this.page = p; return; }
      const policy = await core.policy(id);
      if (!this.active(gen,id) || !await core.bound(owner) || !this.active(gen,id)) return;
      const remaining = displayLeaseMs(p,policy.settings['offlineLeaseMinutes']?.value,Date.now());
      if (remaining > 0) { this.page = p; this.concealAfter(gen,remaining); }
    }
    catch { if (gen === this.generation) this.message = this.t('未取得授权阅读窗口。','No authorized reading window.'); }
    finally { if (gen === this.generation) this.busy = false; }
  }
  private status(): string {
    switch (this.page.status) {
      case 'firstSync': return this.t('首次同步：尚无缓存','First sync: no cache');
      case 'syncing': return this.t('缓存 · 同步中','Cached · syncing');
      case 'offline': return this.t('缓存 · 离线','Cached · offline');
      case 'online': return this.t('已确认的只读窗口','Verified read-only window');
      case 'lostAccess': return this.t('失去访问权限','Access revoked');
      case 'unavailable': return this.t('服务端未提供此能力','Unavailable on this server');
      default: return this.t('已锁定：没有可展示的授权内容','Locked: no authorized content');
    }
  }
  private kind(k: string): string {
    switch (k) { case 'done': return this.t('已完成','Completed'); case 'waiting': return this.t('等待处理','Waiting');
      case 'chat': return this.t('聊天','Chat'); case 'review': return this.t('待审核','Review'); default: return this.t('待查看','To review'); }
  }
  private stamp(): string { return this.page.confirmedAt !== null ? new Date(this.page.confirmedAt * 1000).toLocaleString() : ''; }
  private block(block: ReaderBlock): string { return block.kind === 'text' ? (block.text || '') : (block.kind === 'tool' ? this.t('工具活动','Tool activity') : this.t('未支持的消息块','Unsupported block')); }
  @Builder
  action(label: string, click: () => void, enabled: boolean = true) {
    Button(label,{ type: ButtonType.Normal }).fontSize(14).borderRadius(4).backgroundColor($r('app.color.tint')).fontColor($r('app.color.signal')).enabled(enabled && this.selected && !this.busy).onClick(click)
  }
  build() {
    Column({ space: 12 }) {
      if (!this.selected) { Text(this.t('此服务器未连接。','This server is disconnected.')).fontColor($r('app.color.caution')) }
      if (this.mode === 'inbox') {
        Text(this.t('本服收件箱','Server inbox')).fontSize(23).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
        if (!this.reveal || this.inbox.locked) { Text(this.t('已锁定，未验证当前账号。','Locked. The current account has not been verified.')).fontColor($r('app.color.muted')) }
        else if (!this.inbox.items.length) { Text(this.t('没有已确认的提醒。','No confirmed alerts.')).fontColor($r('app.color.muted')) }
        if (this.reveal && !this.inbox.locked) {
          ForEach(this.inbox.items, (item: InboxItem) => {
            Row({ space: 10 }) {
              Text(this.kind(item.kind)).fontColor($r('app.color.ink')).layoutWeight(1)
              Text(item.resolved ? this.t('已处理','Resolved') : (item.read ? this.t('已读','Read') : this.t('未读','Unread'))).fontSize(13).fontColor($r('app.color.muted'))
              this.action(this.t('查看','View'), () => this.viewItem(item), !item.resolved)
            }.width('100%')
            Divider().color($r('app.color.rule'))
          },(item: InboxItem): string => item.actionId)
        }
        this.action(this.t('刷新收件箱','Refresh inbox'),() => this.refreshInbox(),this.reveal)
      } else {
        Text(this.t('只读阅读','Read-only history')).fontSize(23).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
        TextInput({ text: this.name, placeholder: this.t('叙述者 ID','Narrator ID') }).maxLength(256).enabled(this.reveal).onChange((value: string) => {
          if (this.source && this.source !== value.trim()) { this.invalidate(); } this.name = value;
        })
        Flex({ wrap: FlexWrap.Wrap }) {
          this.action(this.t('读取最新页','Read latest page'), () => this.read(false), this.reveal && !!this.name.trim())
          this.action(this.t('读取更早一页','Read earlier page'), () => this.read(true), this.reveal && this.page.beforeSeq !== null)
          this.action(this.t('打开在线原页','Open original site'), () => this.openSite(), this.reveal)
        }
        Text(this.status()).fontColor($r('app.color.signal')).fontWeight(FontWeight.Medium).accessibilityText(this.status())
        if (this.reveal && this.page.confirmedAt !== null) { Text(this.t('上次确认：','Last verified: ') + this.stamp()).fontSize(13).fontColor($r('app.color.muted')) }
        if (this.page.anchorLost) { Text(this.t('原阅读位置已失效。','Previous reading position has expired.')).fontColor($r('app.color.caution')) }
        if (this.reveal) {
          ForEach(this.page.rows, (row: ReaderRow) => {
            Divider().color($r('app.color.rule'))
            Text(row.role + (row.time === null ? '' : '  /  ' + row.time)).fontWeight(FontWeight.Medium).fontSize(13).fontColor($r('app.color.muted'))
            ForEach(row.blocks, (b: ReaderBlock) => { Text(this.block(b)).width('100%').fontSize(16).fontColor($r('app.color.ink')).copyOption(CopyOptions.InApp) }, (_b: ReaderBlock, i: number): string => i.toString())
          }, (row: ReaderRow): string => JSON.stringify([row.stream,row.id]))
        }
      }
      if (this.message) { Text(this.message).fontColor($r('app.color.caution')) }
    }.alignItems(HorizontalAlign.Start).width('100%')
  }
}
