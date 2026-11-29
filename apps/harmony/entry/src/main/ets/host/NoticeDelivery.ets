import { common } from '@kit.AbilityKit';
import { Connector, NoticeBinding, NoticeRoute, Server, validId } from './Connector';
import { NativeInboxNotice } from '../platform/PlatformBoundary';
import { noticeHandoff, publishVerifiedInboxNotification, reconcileNotificationScopes, suppressUnverifiedNotifications, withdrawServerNotifications } from '../platform/NativePlatform';

const SERVERS_PER_SWEEP: number = 8;
function visible(): boolean { return AppStorage.get<boolean>('nfPrivateVisible') === true; }

function offer(route: NoticeRoute, actionId: string): void {
  if (!visible()) return;
  const now = Date.now();
  noticeHandoff.put(route,actionId,now);
  if (!noticeHandoff.current(route,now,true)) return;
  const tick = AppStorage.get<number>('nfNoticeTick') ?? 0;
  AppStorage.setOrCreate<number>('nfNoticeTick',Number.isSafeInteger(tick) && tick < Number.MAX_SAFE_INTEGER ? tick + 1 : 1);
}

export function takeNoticeRoute(): NoticeRoute | null { return noticeHandoff.take(Date.now(),visible()); }
export function noticeRouteCurrent(route: NoticeRoute): boolean { return noticeHandoff.current(route,Date.now(),visible()); }
export function clearPendingNoticeRoute(): void { noticeHandoff.clear(); }

// On restart there is no trusted capability table. No lookup, selection, site or network request on this path.
export function openLocalNoticeInbox(): void { offer({ serverId:'', profile:'', authEpoch:0, narratorId:'' },''); }

class ServiceNotice implements NativeInboxNotice {
  readonly serverId: string;
  readonly profileId: string;
  readonly authEpoch: number;
  readonly actionId: string;
  private row: Server;
  private core: Connector;
  private collectVisible: (() => boolean) | null;
  private checked: NoticeRoute | null = null;

  constructor(core: Connector, row: Server, actionId: string, collectVisible: () => boolean) {
    this.core = core; this.actionId = actionId; this.collectVisible = collectVisible;
    this.row = { id:row.id, profile:row.profile, authEpoch:row.authEpoch, userId:row.userId, selected:true, cleanup:null, name:'', url:'' };
    this.serverId = row.id; this.profileId = row.profile; this.authEpoch = row.authEpoch;
  }

  isCurrent(): boolean { return visible() && (!this.collectVisible || this.collectVisible()); }
  detachCollector(): void { this.collectVisible = null; }

  async authorizePublication(): Promise<boolean> {
    return this.confirmLocalPublication();
  }

  async confirmLocalPublication(): Promise<boolean> {
    if (!this.isCurrent()) return false;
    // The action was claimed once by the authorized native topic, not inferred from the inbox list.
    const inbox = await this.core.inbox(this.serverId);
    return !inbox.locked && inbox.items.some(item => item.actionId === this.actionId && item.read === false && item.resolved === false) &&
      this.isCurrent() && await this.core.bound(this.row) && this.isCurrent();
  }

  async revalidateViewOnline(): Promise<boolean> {
    this.checked = null;
    if (!visible() || !await this.core.bound(this.row) || !visible()) return false;
    const proof: NoticeBinding = { serverId:this.serverId, profile:this.profileId, authEpoch:this.authEpoch, actionId:this.actionId };
    const route = await this.core.viewAlert(this.actionId,this.serverId,proof);
    if (!route || route.serverId !== this.serverId || route.profile !== this.profileId || route.authEpoch !== this.authEpoch || !visible()) return false;
    if (route.narratorId) {
      const inbox = await this.core.inbox(this.serverId);
      if (inbox.locked || !inbox.items.some(item => item.actionId === this.actionId && item.resolved === false)) return false;
    }
    if (!visible() || !await this.core.bound(this.row) || !visible()) return false;
    this.checked = route; return true;
  }

  presentNativeInbox(): void {
    const route = this.checked; this.checked = null;
    if (route) offer(route,this.actionId);
  }
}

interface CollectionRequest { ctx: common.UIAbilityContext; core: Connector; isVisible: () => boolean; }
class Sweep {
  effects: Promise<void>[] = [];
  done: Promise<void> = Promise.resolve();
  request: CollectionRequest;
  constructor(request: CollectionRequest) { this.request = request; }
}
let nextScope: number = 0;
let scanning: Promise<void> = Promise.resolve();
let queued: Sweep | null = null;

async function collect(sweep: Sweep): Promise<void> {
  const req = sweep.request, core = req.core;
  const live = (): boolean => visible() && req.isVisible();
  if (!live()) return;
  const rows = (await core.list()).filter(row => row.selected && row.cleanup === null && !!row.userId);
  if (!live()) return;
  const allowed = (id: string, profile: string, epoch: number): boolean => rows.some(row => row.id === id && row.profile === profile && row.authEpoch === epoch);
  sweep.effects.push(reconcileNotificationScopes(allowed).catch(() => {}));
  if (!rows.length) { nextScope = 0; return; }
  const start = nextScope % rows.length, count = Math.min(rows.length,SERVERS_PER_SWEEP);
  nextScope = (start + count) % rows.length;
  for (let n = 0; n < count; n++) {
    if (!live()) return;
    const row = rows[(start+n) % rows.length];
    try {
      if (!await core.bound(row)) { sweep.effects.push(suppressUnverifiedNotifications(row.id,row.profile).catch(() => {})); continue; }
      if (!live()) return;
      const batch = await core.notices(row); // Local, destructive read of service.actions. Never creates a connection or a pane.
      // Apply withdrawals even if the screen hid during the local read; never publish in that case.
      sweep.effects.push(withdrawServerNotifications(row.id,row.profile,batch.withdrawnActionIds).catch(() => {}));
      if (!live()) return;
      for (let i = batch.actionIds.length - 1; i >= 0; i--) {
        const id = batch.actionIds[i];
        if (!validId(id) || batch.withdrawnActionIds.includes(id)) continue;
        // One quiet OS summary per partition. Other items remain independently available in the native inbox.
        const event = new ServiceNotice(core,row,id,live);
        sweep.effects.push(publishVerifiedInboxNotification(req.ctx,event).then(() => event.detachCollector(), () => event.detachCollector()));
        break;
      }
    } catch { sweep.effects.push(suppressUnverifiedNotifications(row.id,row.profile).catch(() => {})); }
  }
}

// A foreground/refresh signal can request one successor, not an unbounded work queue. OS writes do not block withdrawal scans.
export function syncDeviceNotices(ctx: common.UIAbilityContext, core: Connector, isVisible: () => boolean): Promise<void> {
  if (!visible() || !isVisible()) return Promise.resolve();
  const req: CollectionRequest = { ctx:ctx, core:core, isVisible:isVisible };
  if (queued) { queued.request = req; return queued.done; }
  const sweep = new Sweep(req); queued = sweep;
  scanning = scanning.then(async () => { queued = null; await collect(sweep); }).catch(() => {});
  sweep.done = scanning.then(async () => { await Promise.all(sweep.effects); });
  return sweep.done;
}
