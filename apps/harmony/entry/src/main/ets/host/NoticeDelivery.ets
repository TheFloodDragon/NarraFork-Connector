import { common } from '@kit.AbilityKit';
import { Connector, NoticeBinding, NoticeCategory, NoticeRoute, Policy, Server, loginSnapshot, notificationCategoryAllowed,
  notificationPolicyReply, notificationSwitch, validId } from './Connector';
import { NativeInboxNotice } from '../platform/PlatformBoundary';
import { clearServerNotifications, noticeHandoff, notificationPermission, publishVerifiedInboxNotification, reconcileNotificationPreferences,
  reconcileNotificationScopes, suppressUnknownServerNotifications, suppressUnverifiedNotifications, withdrawServerNotifications } from '../platform/NativePlatform';

const SERVERS_PER_SWEEP: number = 8;
const CATEGORIES: NoticeCategory[] = ['outline','plan','waiting','chat','other'];
function visible(): boolean { return AppStorage.get<boolean>('nfPrivateVisible') === true; }
function eligible(row: Server): boolean { return row.selected && row.cleanup === null && !!row.userId && loginSnapshot(row).loginState === 'verified'; }

function offer(route: NoticeRoute, actionId: string, category: NoticeCategory = 'other'): void {
  if (!visible()) return;
  const now = Date.now();
  noticeHandoff.put(route,actionId,now,category);
  if (!noticeHandoff.current(route,now,true)) return;
  const tick = AppStorage.get<number>('nfNoticeTick') ?? 0;
  AppStorage.setOrCreate<number>('nfNoticeTick',Number.isSafeInteger(tick) && tick < Number.MAX_SAFE_INTEGER ? tick + 1 : 1);
}

export function takeNoticeRoute(): NoticeRoute | null { return noticeHandoff.take(Date.now(),visible()); }
export function noticeRouteCurrent(route: NoticeRoute): boolean { return noticeHandoff.current(route,Date.now(),visible()); }
export function clearPendingNoticeRoute(): void { noticeHandoff.clear(); }

// On restart there is no trusted capability table. No lookup, selection, site or network request on this path.
export function openLocalNoticeInbox(): void { offer({ serverId:'', profile:'', authEpoch:0, narratorId:'' },''); }

// A confirmed settings response revokes in-flight local receipts before the first await.
// A persisted card with no receipt map is cancelled conservatively, never guessed or acted on.
export async function reconcileDeviceNoticeSettings(core: Connector, policy: Policy): Promise<void> {
  if (!core.acceptNotificationPolicy(policy)) return;
  const effects: Promise<boolean>[] = [reconcileNotificationPreferences(policy).then(() => true, () => false)];
  const globalOff = policy.scope === 'global' && !notificationSwitch(policy,'systemNotifications');
  const restricted = policy.scope === 'server' && CATEGORIES.some(category => !notificationCategoryAllowed(policy,category));
  try {
    if (globalOff || restricted) {
      const rows = await core.list();
      for (const row of rows) {
        if (globalOff) effects.push(clearServerNotifications(row.id,row.profile).then(() => true, () => false));
        else if (row.id === policy.serverId) effects.push(suppressUnknownServerNotifications(row.id,row.profile).then(() => true, () => false));
      }
    }
  } finally {
    if ((await Promise.all(effects)).some(ok => !ok)) throw new Error('NOTIFICATION_ERASE_PENDING');
  }
}

class ServiceNotice implements NativeInboxNotice {
  readonly serverId: string;
  readonly profileId: string;
  readonly authEpoch: number;
  readonly actionId: string;
  readonly category: NoticeCategory;
  private row: Server;
  private core: Connector;
  private collectVisible: (() => boolean) | null;
  private checked: NoticeRoute | null = null;

  constructor(core: Connector, row: Server, actionId: string, category: NoticeCategory, collectVisible: () => boolean) {
    this.core = core; this.actionId = actionId; this.category = category; this.collectVisible = collectVisible;
    this.row = { id:row.id, profile:row.profile, authEpoch:row.authEpoch, userId:row.userId, selected:true, cleanup:null, name:'', url:'',
      loginMode:row.loginMode, loginState:row.loginState, verifiedAt:row.verifiedAt };
    this.serverId = row.id; this.profileId = row.profile; this.authEpoch = row.authEpoch;
  }

  isCurrent(): boolean { return visible() && (!this.collectVisible || this.collectVisible()); }
  detachCollector(): void { this.collectVisible = null; }

  private async allowed(): Promise<boolean> {
    if (!this.isCurrent()) return false;
    const rows = await this.core.list();
    if (!this.isCurrent() || !rows.some(row => eligible(row) && row.id === this.serverId && row.profile === this.profileId &&
        row.authEpoch === this.authEpoch && row.userId === this.row.userId)) return false;
    const global = await this.core.policy();
    if (!this.isCurrent() || !notificationPolicyReply(global) || !notificationSwitch(global,'systemNotifications')) return false;
    const policy = await this.core.policy(this.serverId);
    return this.isCurrent() && notificationPolicyReply(policy,this.serverId) && notificationCategoryAllowed(policy,this.category);
  }

  async authorizePublication(): Promise<boolean> { return this.confirmLocalPublication(); }

  async confirmLocalPublication(): Promise<boolean> {
    if (!await this.allowed()) return false;
    // The action was claimed once by the authorized native topic, not inferred from the inbox list.
    const inbox = await this.core.inbox(this.serverId);
    return !inbox.locked && inbox.items.some(item => item.actionId === this.actionId && item.read === false && item.resolved === false) &&
      this.isCurrent() && await this.core.bound(this.row) && this.isCurrent();
  }

  async revalidateViewOnline(): Promise<boolean> {
    this.checked = null;
    if (!await this.allowed() || !await this.core.bound(this.row) || !visible()) return false;
    const proof: NoticeBinding = { serverId:this.serverId, profile:this.profileId, authEpoch:this.authEpoch, actionId:this.actionId };
    const route = await this.core.viewAlert(this.actionId,this.serverId,proof);
    if (!route || route.serverId !== this.serverId || route.profile !== this.profileId || route.authEpoch !== this.authEpoch || !visible()) return false;
    if (route.narratorId) {
      const inbox = await this.core.inbox(this.serverId);
      if (inbox.locked || !inbox.items.some(item => item.actionId === this.actionId && item.resolved === false)) return false;
    }
    if (!await this.allowed() || !await this.core.bound(this.row) || !visible()) return false;
    this.checked = route; return true;
  }

  presentNativeInbox(): void {
    const route = this.checked; this.checked = null;
    if (route) offer(route,this.actionId,this.category);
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
  const all = await core.list();
  if (!live()) return;
  const rows = all.filter(eligible);
  const global = await core.policy();
  if (!live()) return;
  const permitted = await notificationPermission() === 'enabled';
  if (!live()) return;
  const enabled = notificationPolicyReply(global) && notificationSwitch(global,'systemNotifications') && permitted;
  const allowed = (id: string, profile: string, epoch: number): boolean => enabled && rows.some(row => row.id === id && row.profile === profile && row.authEpoch === epoch);
  sweep.effects.push(reconcileNotificationScopes(allowed).catch(() => {}));
  if (!enabled) {
    // Even cold cards are withdrawn. The inbox is left intact, and no notification claims are consumed.
    all.forEach(row => sweep.effects.push(clearServerNotifications(row.id,row.profile).catch(() => {})));
    nextScope = 0; return;
  }
  all.filter(row => !eligible(row)).forEach(row => sweep.effects.push(suppressUnknownServerNotifications(row.id,row.profile).catch(() => {})));
  if (!rows.length) { nextScope = 0; return; }
  const start = nextScope % rows.length, count = Math.min(rows.length,SERVERS_PER_SWEEP);
  nextScope = (start + count) % rows.length;
  for (let n = 0; n < count; n++) {
    if (!live()) return;
    const row = rows[(start+n) % rows.length];
    try {
      const policy = await core.policy(row.id);
      if (!live()) return;
      if (!notificationPolicyReply(policy,row.id) || !CATEGORIES.some(category => notificationCategoryAllowed(policy,category))) {
        sweep.effects.push(clearServerNotifications(row.id,row.profile).catch(() => {})); continue;
      }
      sweep.effects.push(reconcileNotificationPreferences(policy).catch(() => {}));
      if (CATEGORIES.some(category => !notificationCategoryAllowed(policy,category))) {
        sweep.effects.push(suppressUnknownServerNotifications(row.id,row.profile).catch(() => {}));
      }
      if (!await core.bound(row)) { sweep.effects.push(suppressUnverifiedNotifications(row.id,row.profile).catch(() => {})); continue; }
      if (!live()) return;
      const batch = await core.notices(row); // Local, destructive read of service.actions. Never creates a connection or a pane.
      // Apply withdrawals even if the screen hid during the local read; never publish in that case.
      sweep.effects.push(withdrawServerNotifications(row.id,row.profile,batch.withdrawnActionIds).catch(() => {}));
      if (!live()) return;
      for (let i = batch.notifications.length - 1; i >= 0; i--) {
        const item = batch.notifications[i], id = item.actionId;
        if (!validId(id) || batch.withdrawnActionIds.includes(id) || !notificationCategoryAllowed(policy,item.category)) continue;
        // One quiet OS summary per partition. No unverified commercial action buttons, even if quick metadata is returned.
        const event = new ServiceNotice(core,row,id,item.category,live);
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
