import { common } from '@kit.AbilityKit';
import { Connector, Inbox, InboxItem, NoticeBinding, NoticeRoute, OnlineShare, ReaderBlock, ReaderPage, ReaderPane, ReaderRow, RecentNarrator, Server, displayLeaseMs, lockedPage, noticeCategory } from '../host/Connector';
import { downloads } from '../platform/DownloadHost';
import { syncDeviceNotices } from '../host/NoticeDelivery';
import { host } from '../host/SessionHost';
import { text } from '../host/Appearance';

@Component
export struct ReadPanel {
  @Prop @Watch('reset') serverId: string = '';
  @Prop @Watch('reset') mode: string = 'read';
  @Prop @Watch('reset') selected: boolean = false;
  @Prop @Watch('reset') profile: string = '';
  @Prop @Watch('reset') authEpoch: number = 0;
  @Prop @Watch('reset') initialNarrator: string = '';
  @Prop @Watch('reset') initialIntent: number = 0;
  claimInitial: (id: string, narrator: string, seq: number) => boolean = (_id: string, _narrator: string, _seq: number) => false;
  openChecked: (route: NoticeRoute) => void = (_route: NoticeRoute) => {};
  openSite: () => void = () => {};
  openDownloads: () => void = () => {};
  @StorageLink('nfPrivateVisible') @Watch('reset') reveal: boolean = false;
  @StorageLink('nfLocale') locale: string = 'system';
  @State private name: string = '';
  @State private source: string = '';
  @State private page: ReaderPage = lockedPage();
  @State private inbox: Inbox = { locked: true, items: [] };
  @State private busy: boolean = false;
  @State private message: string = '';
  @State private recent: RecentNarrator[] = [];
  @State private preparedUnread: string[] = [];
  private inboxOwner: Server | null = null;
  private readerOwner: Server | null = null;
  private readerCore: Connector | null = null;
  private pane: ReaderPane | null = null;
  private cursor: number | null = null;
  private latestLocked: boolean = false;
  private attached: boolean = false;
  private generation: number = 0;
  private concealTimer: number = -1;
  private previewTimer: number = -1;
  private cancelTimer(): void { if (this.concealTimer !== -1) clearTimeout(this.concealTimer); this.concealTimer = -1; }
  private cancelPreview(): void { if (this.previewTimer !== -1) clearTimeout(this.previewTimer); this.previewTimer = -1; }
  private t(zh: string,en: string): string { return text(this.locale,zh,en); }
  aboutToAppear(): void { this.attached = true; this.reset(); }
  aboutToDisappear(): void { this.attached = false; this.invalidate(); }
  private leaveReader(): void {
    this.generation++; this.cancelTimer(); this.cancelPreview();
    const core = this.readerCore, pane = this.pane;
    this.readerOwner = null; this.readerCore = null; this.pane = null; this.cursor = null; this.latestLocked = false;
    this.source = ''; this.page = lockedPage(); this.message = ''; this.busy = false;
    if (core && pane) core.releaseRead(pane).catch(() => {});
  }
  private invalidate(): void {
    this.leaveReader();
    this.inboxOwner = null; this.name = ''; this.recent = []; this.preparedUnread = []; this.inbox = { locked: true, items: [] };
  }
  private active(gen: number, id: string): boolean {
    return this.attached && gen === this.generation && this.reveal && AppStorage.get<boolean>('nfPrivateVisible') === true && this.selected && this.serverId === id;
  }
  private validNarrator(name: string): boolean { return name.length > 0 && name.length <= 128 && !/[^A-Za-z0-9_-]/.test(name); }
  private ownerMatches(row: Server): boolean { return row.id === this.serverId && row.selected && !row.cleanup && !!row.userId && row.profile === this.profile && row.authEpoch === this.authEpoch; }
  private reset(): void {
    this.invalidate();
    const gen = this.generation, id = this.serverId;
    // Property watches can fire separately. Consume the parent's one-shot click only after they settle.
    Promise.resolve().then(() => {
      if (!this.active(gen,id)) return;
      if (this.mode === 'inbox') { this.refreshInbox(); return; }
      const name = this.initialNarrator;
      if (this.mode === 'read' && this.validNarrator(name)) this.openLatest(name,this.claimInitial(id,name,this.initialIntent));
      else this.loadRecent();
    });
  }
  private async refreshInbox(): Promise<void> {
    const core = host.core, gen = ++this.generation, id = this.serverId;
    if (!core || !this.active(gen,id) || this.mode !== 'inbox') return;
    this.cancelTimer(); this.inboxOwner = null; this.inbox = { locked: true, items: [] }; this.message = ''; this.busy = true;
    try {
      await core.scope(id,true,1);
      if (!this.active(gen,id)) return;
      const owner = (await core.list()).find(row => this.ownerMatches(row));
      if (!owner || !this.active(gen,id)) return;
      const response = await core.inbox(id);
      if (response.locked || !this.active(gen,id) || !await core.bound(owner) || !this.active(gen,id)) return;
      this.inbox = response; this.inboxOwner = owner;
      this.concealTimer = setTimeout(() => { if (this.active(gen,id)) this.invalidate(); },60000);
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
  private async loadRecent(): Promise<void> {
    const core = host.core, gen = this.generation, id = this.serverId;
    if (!core || this.mode !== 'read' || !this.active(gen,id)) return;
    try {
      const owner = (await core.list()).find(row => this.ownerMatches(row));
      if (!owner || !this.active(gen,id) || host.core !== core) return;
      const directory = await core.readerDirectory(id);
      if (this.active(gen,id) && await core.bound(owner) && this.active(gen,id) && host.core === core) {
        this.recent = directory.items;
        this.preparedUnread = directory.preparedUnread;
      }
    } catch { if (this.active(gen,id)) { this.recent = []; this.preparedUnread = []; } }
  }
  private async forgetRecent(narrator?: string): Promise<void> {
    const core = host.core, gen = this.generation, id = this.serverId;
    if (!core || this.busy || !this.active(gen,id)) return;
    this.busy = true;
    try {
      const owner = (await core.list()).find(row => this.ownerMatches(row));
      if (!owner || !this.active(gen,id) || host.core !== core) return;
      await core.forgetRead(id,narrator);
      if (this.active(gen,id)) await this.loadRecent();
    } catch { if (this.active(gen,id)) this.message = this.t('无法清除查看记录。','Could not forget recent views.'); }
    finally { if (this.active(gen,id)) this.busy = false; }
  }
  private async openLatest(name: string, manual: boolean): Promise<void> {
    const core = host.core, id = this.serverId;
    if (!core || this.mode !== 'read' || !this.validNarrator(name) || !this.active(this.generation,id)) return;
    this.leaveReader();
    const gen = this.generation;
    const live = (): boolean => this.active(gen,id) && host.core === core;
    this.name = name; this.source = name; this.busy = true;
    let unclaimed: ReaderPane | null = null;
    try {
      await core.scope(id,true,1);
      if (!live()) return;
      const owner = (await core.list()).find(row => this.ownerMatches(row));
      if (!owner || !live()) return;
      const opened = await core.openRead(id,name,manual,live);
      unclaimed = opened.pane;
      if (!live() || !await core.bound(owner) || !live()) return;
      this.readerCore = core; this.readerOwner = owner; this.pane = unclaimed; unclaimed = null;
      this.showProjection(gen,id,opened.preview);
      if (manual && this.pane) await this.loadProjection(core,owner,this.pane,gen,false);
    } catch { if (live()) this.message = this.t('未取得授权阅读窗口。','No authorized reading window.'); }
    finally {
      if (unclaimed) core.releaseRead(unclaimed).catch(() => {});
      if (live()) { this.busy = false; this.schedulePreview(gen,id); this.loadRecent(); }
    }
  }
  private async loadProjection(core: Connector, owner: Server, pane: ReaderPane, gen: number, local: boolean): Promise<void> {
    const id = owner.id;
    const live = (): boolean => this.active(gen,id) && this.pane === pane && host.core === core;
    if (!live()) return;
    const page = local ? await core.previewRead(pane,this.cursor) : await core.read(pane,this.cursor);
    if (!live()) return;
    if (!await core.bound(owner)) { if (live()) this.invalidate(); return; }
    if (live()) this.showProjection(gen,id,page);
  }
  private schedulePreview(gen: number, id: string): void {
    this.cancelPreview();
    if (!this.active(gen,id) || !this.pane) return;
    this.previewTimer = setTimeout(() => {
      if (this.active(gen,id)) this.read(false,true);
    },15000);
  }
  private showProjection(gen: number, id: string, page: ReaderPage): void {
    this.cancelTimer();
    if (this.cursor === null) this.latestLocked = page.status === 'locked';
    const remaining = displayLeaseMs(page,Date.now());
    this.page = remaining > 0 || (page.confirmedAt === null && !page.rows.length) ? page : lockedPage();
    if (remaining > 0) this.concealTimer = setTimeout(() => {
      if (this.active(gen,id)) this.page = lockedPage();
    },remaining);
  }
  private async read(older: boolean, local: boolean = false): Promise<void> {
    const id = this.serverId, gen = this.generation, name = this.name.trim();
    if (!this.active(gen,id) || this.mode !== 'read' || !this.validNarrator(name)) return;
    if (this.busy) { if (local) this.schedulePreview(gen,id); return; }
    const core = this.readerCore, owner = this.readerOwner, pane = this.pane;
    if (!core || !owner || !pane || this.source !== name || (!older && !local && this.latestLocked)) {
      if (!older && !local) await this.openLatest(name,true);
      return;
    }
    if (!local) {
      const next = older ? this.page.beforeSeq : null;
      if (older && (next === null || (this.cursor !== null && next >= this.cursor))) return;
      if (this.cursor !== next) { this.cancelTimer(); this.page = lockedPage(); }
      this.cursor = next;
    }
    this.busy = true; this.message = '';
    try { await this.loadProjection(core,owner,pane,gen,local); }
    catch {
      if (this.active(gen,id)) {
        this.cancelTimer(); this.page = lockedPage();
        if (!local) this.message = this.t('未取得授权阅读窗口。','No authorized reading window.');
      }
    }
    finally { if (this.active(gen,id)) { this.busy = false; this.schedulePreview(gen,id); } }
  }
  private status(): string {
    switch (this.page.status) {
      case 'firstSync': return this.t('首次同步：尚无缓存','First sync: no cache');
      case 'syncing': return this.page.source === 'online' ? this.t('已确认的在线快照','Authorized online snapshot') : this.t('缓存 · 同步中','Cached · syncing');
      case 'offline': return this.t('缓存 · 离线','Cached · offline');
      case 'online': return this.t('已确认的只读窗口','Verified read-only window');
      case 'lostAccess': return this.t('失去访问权限','Access revoked');
      case 'unavailable': return this.t('服务端未提供此能力','Unavailable on this server');
      default: return this.t('已锁定：没有可展示的授权内容','Locked: no authorized content');
    }
  }
  private kind(k: string, detail?: string): string {
    if (k === 'waiting') {
      if (detail === 'question') return this.t('待回答的问题', 'Question waiting for input');
      if (detail === 'permission') return this.t('权限请求', 'Permission request');
      if (detail === 'plan') return this.t('待审批计划', 'Plan awaiting approval');
      if (detail === 'outline') return this.t('待处理大纲', 'Outline awaiting review');
    }
    switch (k) { case 'done': return this.t('已完成','Completed'); case 'waiting': return this.t('等待处理','Waiting');
      case 'chat': return this.t('聊天','Chat'); case 'review': return this.t('待审核','Review'); default: return this.t('待查看','To review'); }
  }
  private itemKind(item: InboxItem): string {
    const category=noticeCategory(item.kind,item.detail);
    return category==='outline'?this.t('大纲变更','Outline change'):category==='plan'?this.t('计划审批','Plan approval'):this.kind(item.kind);
  }
  private stamp(): string { return this.page.confirmedAt !== null ? new Date(this.page.confirmedAt * 1000).toLocaleString() : ''; }
  private recentTime(item: RecentNarrator): string {
    const date = new Date(item.lastViewedAt * 1000).toLocaleString(), until = item.trackingUntil;
    return until !== null && until * 1000 > Date.now() ? date + this.t(' · 跟踪至 ',' · Tracking until ') + new Date(until * 1000).toLocaleString() : date;
  }
  private block(block: ReaderBlock): string { return block.kind === 'text' ? (block.text || '') : (block.kind === 'tool' ? this.t('工具活动','Tool activity') : this.t('未支持的消息块','Unsupported block')); }
  private sharesFor(row: ReaderRow): OnlineShare[] {
    if (!this.reveal || this.page.source !== 'online' || !['online','syncing'].includes(this.page.status) || displayLeaseMs(this.page,Date.now()) <= 0) return [];
    return (this.page.onlineShares || []).filter(share => share.messageId === row.id);
  }
  private async downloadShare(share: OnlineShare): Promise<void> {
    const core = this.readerCore, owner = this.readerOwner, pane = this.pane, gen = this.generation, id = this.serverId;
    if (!core || !owner || !pane || this.busy || !this.active(gen,id) || host.core !== core || this.page.source !== 'online' ||
        displayLeaseMs(this.page,Date.now()) <= 0 || !(this.page.onlineShares || []).some(item => item.handle === share.handle)) return;
    this.busy = true; this.message = '';
    this.page.onlineShares = (this.page.onlineShares || []).filter(item => item.handle !== share.handle); // A one-use click; retry by reading a fresh page.
    const live = (): boolean => this.active(gen,id) && this.pane === pane && host.core === core;
    try {
      await downloads.startPrepared(owner,(fd: number, limit: number, admitted: () => boolean): Promise<string> =>
        core.readerShareDownload(owner,pane.narratorId,share.handle,fd,limit,() => live() && admitted()),'download.bin');
      if (live()) this.message = this.t('分享文件已加入原生下载列表；完成后选择保存位置。','Share file added to native downloads; choose a save location when it is ready.');
    } catch { if (live()) this.message = this.t('分享文件未能开始下载。引用可能过期或权限已变化，请重新读取在线页。','The share download could not start. Its reference may have expired or access changed; read a fresh online page.'); }
    finally { if (live()) this.busy = false; }
  }
  @Builder
  action(label: string, click: () => void, enabled: boolean = true) {
    Button(label,{ type: ButtonType.Normal }).fontSize(14).borderRadius(7).backgroundColor($r('app.color.tint')).fontColor($r('app.color.signal')).enabled(enabled && this.selected && !this.busy).onClick(click)
  }
  build() {
    Column({ space: 12 }) {
      if (!this.selected) { Text(this.t('此服务器未连接。','This server is disconnected.')).fontColor($r('app.color.caution')) }
      if (this.mode === 'inbox') {
        Text(this.t('本服收件箱','Server inbox')).fontSize(23).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
        Text(this.t('关闭或划掉系统提醒不处理请求，也不标记已读。大纲与计划暂无本端原生详情时，请在原站或已支持的客户端处理。','Disabling or dismissing system alerts neither decides requests nor marks them read. If native outline or plan details are unavailable here, use the original site or a supported client.')).fontSize(13).fontColor($r('app.color.muted'))
        if (!this.reveal || this.inbox.locked) { Text(this.t('已锁定，未验证当前账号。','Locked. The current account has not been verified.')).fontColor($r('app.color.muted')) }
        else if (!this.inbox.items.length) { Text(this.t('没有已确认的提醒。','No confirmed alerts.')).fontColor($r('app.color.muted')) }
        if (this.reveal && !this.inbox.locked) {
          ForEach(this.inbox.items, (item: InboxItem) => {
            Row({ space: 10 }) {
Text(this.kind(item.kind, item.detail)).fontColor($r('app.color.ink')).layoutWeight(1)
              Text(item.resolved ? this.t('已处理','Resolved') : (item.read ? this.t('已读','Read') : this.t('未读','Unread'))).fontSize(13).fontColor($r('app.color.muted'))
              this.action(this.t('查看','View'), () => this.viewItem(item), !item.resolved)
            }.width('100%')
            Divider().color($r('app.color.rule'))
          },(item: InboxItem): string => item.actionId)
        }
        this.action(this.t('刷新收件箱','Refresh inbox'),() => this.refreshInbox(),this.reveal)
      } else {
        Text(this.t('只读阅读','Read-only history')).fontSize(23).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
        TextInput({ text: this.name, placeholder: this.t('叙述者 ID','Narrator ID') }).maxLength(128).enabled(this.reveal).onChange((value: string) => {
          if (this.source && this.source !== value.trim()) this.leaveReader();
          this.name = value;
        })
        Flex({ wrap: FlexWrap.Wrap }) {
          this.action(this.t('读取最新页','Read latest page'), () => this.read(false), this.reveal && this.validNarrator(this.name.trim()))
          this.action(this.t('读取更早一页','Read earlier page'), () => this.read(true), this.reveal && this.page.beforeSeq !== null)
          this.action(this.t('打开在线原页','Open original site'), () => this.openSite(), this.reveal)
          this.action(this.t('查看原生下载','Native downloads'), () => this.openDownloads(), this.reveal)
        }
        if (this.reveal && this.preparedUnread.length > 0) {
          Text(this.t('已完成未读','Completed unread')).fontSize(17).fontColor($r('app.color.ink'))
          ForEach(this.preparedUnread, (id: string) => {
            this.action(id, () => this.openLatest(id,true))
          }, (id: string): string => id)
        }
        if (this.reveal && this.recent.length > 0) {
          Text(this.t('最近人工查看','Recently viewed')).fontSize(17).fontColor($r('app.color.ink'))
          ForEach(this.recent, (item: RecentNarrator) => {
            Row({ space: 6 }) {
              Column() {
                Text(item.narratorId).fontColor($r('app.color.ink'))
                Text(this.recentTime(item)).fontSize(12).fontColor($r('app.color.muted'))
              }.alignItems(HorizontalAlign.Start).layoutWeight(1)
              this.action(this.t('打开','Open'), () => this.openLatest(item.narratorId,true))
              this.action(this.t('忘记','Forget'), () => this.forgetRecent(item.narratorId))
            }.width('100%')
          }, (item: RecentNarrator): string => item.narratorId)
          this.action(this.t('忘记全部','Forget all'), () => this.forgetRecent())
        }
        Text(this.status()).fontColor($r('app.color.signal')).fontWeight(FontWeight.Medium).accessibilityText(this.status())
        if (this.reveal && this.page.confirmedAt !== null) { Text(this.t('上次确认：','Last verified: ') + this.stamp()).fontSize(13).fontColor($r('app.color.muted')) }
        if (this.page.anchorLost) { Text(this.t('原阅读位置已失效。','Previous reading position has expired.')).fontColor($r('app.color.caution')) }
        if (this.reveal) {
          ForEach(this.page.rows, (row: ReaderRow) => {
            Column({ space: 5 }) {
              Text(row.role + (row.time === null ? '' : '  /  ' + row.time)).fontWeight(FontWeight.Medium).fontSize(13).fontColor($r('app.color.muted'))
              ForEach(row.blocks, (b: ReaderBlock) => { Text(this.block(b)).width('100%').fontSize(16).fontColor($r('app.color.ink')).copyOption(CopyOptions.InApp) }, (_b: ReaderBlock, i: number): string => i.toString())
              ForEach(this.sharesFor(row),(share: OnlineShare) => {
                this.action(this.t('下载分享文件','Download shared file'),() => this.downloadShare(share),this.reveal)
              },(share: OnlineShare): string => share.handle.toString())
            }.alignItems(HorizontalAlign.Start).padding(12).width('100%').borderRadius(10)
            .backgroundColor(row.role === 'user' ? $r('app.color.tint') : $r('app.color.surface'))
          }, (row: ReaderRow): string => JSON.stringify([row.stream,row.id]))
        }
      }
      if (this.message) { Text(this.message).fontColor($r('app.color.caution')) }
    }.alignItems(HorizontalAlign.Start).width('100%')
  }
}
