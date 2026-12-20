// Native host code only. Neither a Web bridge nor a serializer for OS/credential handles.
import type { NoticeCategory, NoticeRoute } from '../host/Connector';

export function partitionKey(serverId: string, profileId: string): string {
  if (!isHex(serverId, 32) || !isHex(profileId, 32)) throw new Error('INVALID_PARTITION');
  return 'nf.v1.' + serverId + '.' + profileId;
}

function isHex(value: string, length: number): boolean {
  return typeof value === 'string' && value.length === length && !/[^0-9a-f]/.test(value);
}

// The same partition is serialized even after a failed operation. Other servers never wait for it.
class PartitionQueue {
  private tails: Map<string, Promise<void>> = new Map();
  run<T>(key: string, work: () => Promise<T>): Promise<T> {
    const last = this.tails.get(key) ?? Promise.resolve();
    const result = last.then(work);
    const next = result.then(() => {}, () => {});
    this.tails.set(key, next);
    next.then(() => { if (this.tails.get(key) === next) this.tails.delete(key); });
    return result;
  }
}

export interface NativeRememberConsent {
  readonly serverId: string;
  readonly profileId: string;
  // Must consume an explicit native choice for this verified identity on trusted TLS.
  takeForVerifiedTlsIdentity(): boolean;
  // Must independently reject logout, a changed binding/epoch, revocation and lock.
  isCurrent(): boolean;
}

export interface AssetPort {
  storePassword(scope: string, password: Uint8Array): Promise<void>;
  erase(scope: string): Promise<void>;
}

export class ScopedAssets {
  private queue: PartitionQueue = new PartitionQueue();
  constructor(private os: AssetPort) {}

  // Caller transfers this byte buffer; it is wiped even on rejection. No getter, token extraction or login.
  async remember(serverId: string, profileId: string, password: Uint8Array, consent: NativeRememberConsent): Promise<void> {
    try {
      const key = partitionKey(serverId, profileId);
      if (!consent || consent.serverId !== serverId || consent.profileId !== profileId ||
          !(password instanceof Uint8Array) || password.byteLength < 1 || password.byteLength > 1024 ||
          consent.isCurrent() !== true || consent.takeForVerifiedTlsIdentity() !== true) throw new Error('REMEMBER_DENIED');
      await this.queue.run(key, async () => {
        if (consent.isCurrent() !== true) throw new Error('REMEMBER_DENIED');
        await this.os.storePassword(key, password);
        if (consent.isCurrent() !== true) {
          await this.os.erase(key);
          throw new Error('REMEMBER_REVOKED');
        }
      });
    } finally { if (password instanceof Uint8Array) password.fill(0); }
  }

  async clear(serverId: string, profileId: string): Promise<void> {
    const key = partitionKey(serverId, profileId);
    await this.queue.run(key, () => this.os.erase(key));
  }
}

// Closure supplied only by a native, authenticated inbox source, never assembled from a Want or page data.
export interface NativeInboxNotice {
  readonly serverId: string;
  readonly profileId: string;
  // Local action used only to withdraw the partition summary; never serialized into the Want.
  readonly actionId?: string;
  readonly authEpoch?: number;
  readonly category?: NoticeCategory;
  // Includes selected server, profile, captured auth epoch and current policy/revocation.
  isCurrent(): boolean;
  // Requires a real, authorized and not-yet-announced event. Local core hints alone are not authority.
  authorizePublication(): Promise<boolean>;
  // Repeatable local CAS at the final OS boundary, not another service.actions claim or an online probe.
  confirmLocalPublication?(): Promise<boolean>;
  // Must independently recheck the online identity, object/ACL and current read permission.
  revalidateViewOnline(): Promise<boolean>;
  // Synchronous trusted-native read-only presentation; no external parameters or business action.
  presentNativeInbox(): void;
}

export interface AlertPort<C> {
  now(): number;
  permitted(): Promise<boolean>;
  unlocked(): Promise<boolean>;
  newReceipt(): Promise<string>;
  post(context: C, scope: string, receipt: string, stillCurrent: () => boolean, confirmLocal: () => Promise<boolean>): Promise<boolean>;
  cancel(scope: string): Promise<void>;
}

export const NOTICE_TTL_MS: number = 10 * 60 * 1000; // Local receipt lifetime, not a server-side business deadline.
const ROUTE_HANDOFF_MS: number = 10000;
const MAX_PARTITIONS: number = 128;
const ACTION_PREFIX: string = 'org.narrafork.connector.inbox.';

export function receiptAction(receipt: string): string {
  if (!isHex(receipt, 64)) throw new Error('INVALID_RECEIPT');
  return ACTION_PREFIX + receipt;
}

// The action field disambiguates immutable OS intents; it never selects an operation or a route.
export function incomingReceipt(action: string, receipt: string, uri: string): string {
  if (uri !== '' || !isHex(receipt, 64) || action !== receiptAction(receipt)) return '';
  return receipt;
}

class Receipt {
  used: boolean = false;
  replaced: boolean = false;
  constructor(readonly id: string, readonly since: number, readonly notice: NativeInboxNotice) {}
}
class AlertSlot {
  pending: NativeInboxNotice | null = null;
  ticket: Receipt | null = null;
}

// Private destinations live for at most one foreground delivery and are never written to AppStorage or disk.
export class PendingNoticeRoutes {
  private route: NoticeRoute | null = null;
  private action: string = '';
  private deadline: number = 0;
  private taken: boolean = false;
  private category: NoticeCategory = 'other';

  put(route: NoticeRoute, actionId: string, now: number, category: NoticeCategory = 'other'): void {
    this.clear();
    const localInbox = route.serverId === '' && route.profile === '' && route.authEpoch === 0 && route.narratorId === '' && actionId === '';
    if (!localInbox && (!isHex(route.serverId,32) || !isHex(route.profile,32) || !isHex(actionId,32) ||
        !Number.isSafeInteger(route.authEpoch) || route.authEpoch <= 0 || typeof route.narratorId !== 'string' ||
        route.narratorId.length > 128 || /[^A-Za-z0-9_-]/.test(route.narratorId))) return;
    if (!Number.isSafeInteger(now) || now < 0) return;
    this.route = route; this.action = actionId; this.deadline = now + ROUTE_HANDOFF_MS; this.category = category;
  }

  clear(): void { this.route = null; this.action = ''; this.deadline = 0; this.taken = false; this.category = 'other'; }

  reconcilePreferences(serverId: string, allowed: (category: NoticeCategory) => boolean): void {
    if (this.route?.serverId === serverId && !allowed(this.category)) this.clear();
  }

  revoke(serverId: string, profile: string, actionIds?: string[]): void {
    if (this.route?.serverId === serverId && this.route.profile === profile &&
        (!actionIds || actionIds.includes(this.action))) this.clear();
  }

  reconcile(allowed: (serverId: string, profile: string, epoch: number) => boolean): void {
    if (this.route && this.route.serverId && !allowed(this.route.serverId,this.route.profile,this.route.authEpoch)) this.clear();
  }

  current(route: NoticeRoute, now: number, visible: boolean): boolean {
    return visible && route === this.route && Number.isSafeInteger(now) && now >= this.deadline - ROUTE_HANDOFF_MS && now < this.deadline;
  }

  take(now: number, visible: boolean): NoticeRoute | null {
    if (!this.route || !this.current(this.route,now,visible)) { this.clear(); return null; }
    if (this.taken) return null;
    this.taken = true; return this.route;
  }
}

export class ScopedNotices<C> {
  private slots: Map<string, AlertSlot> = new Map();
  private issued: Map<string, number> = new Map();
  private clearing: Map<string, Promise<void>> = new Map();
  private blocked: Set<string> = new Set();
  private queue: PartitionQueue = new PartitionQueue();
  private foreground: boolean = false;
  private visibilityEpoch: number = 0;
  constructor(private os: AlertPort<C>) {}

  setForeground(visible: boolean): void {
    if (!visible || !this.foreground) this.visibilityEpoch++;
    this.foreground = visible === true;
  }

  private fresh(since: number): boolean {
    const now = this.os.now();
    return Number.isSafeInteger(since) && since >= 0 && Number.isSafeInteger(now) && now >= since && now - since < NOTICE_TTL_MS;
  }

  private trim(): void {
    this.slots.forEach((slot, key) => {
      if (!slot.pending && (!slot.ticket || !this.fresh(slot.ticket.since))) this.slots.delete(key);
    });
  }

  private reserve(id: string, since: number): boolean {
    const now = this.os.now();
    this.issued.forEach((time,key) => { if (now - time >= NOTICE_TTL_MS) this.issued.delete(key); });
    if (!isHex(id,64) || this.issued.has(id) || this.issued.size >= MAX_PARTITIONS * 4 || !this.fresh(since)) return false;
    // Reserve synchronously across partitions and retain through consumption to prevent reuse during the receipt lifetime.
    this.issued.set(id,since); return true;
  }

  async publish(context: C, notice: NativeInboxNotice): Promise<boolean> {
    let slot: AlertSlot | undefined;
    let scope = '';
    try {
      scope = partitionKey(notice.serverId, notice.profileId);
      // The commercial host has no approved background entitlement, even with a saved preference.
      if (!this.foreground || this.blocked.has(scope) || notice.isCurrent() !== true) return false;
      this.trim();
      const existing = this.slots.get(scope);
      if (existing?.pending || (!existing && this.slots.size >= MAX_PARTITIONS)) return false;
      const active = existing ?? new AlertSlot();
      this.slots.set(scope, active); active.pending = notice; slot = active;
      const since = this.os.now(), epoch = this.visibilityEpoch;
      const live = (): boolean => this.foreground && epoch === this.visibilityEpoch && this.slots.get(scope) === active && active.pending === notice && this.fresh(since) &&
        partitionKey(notice.serverId, notice.profileId) === scope && notice.isCurrent() === true;
      // The native feed already checked the event. Publication only checks local state; no target probe here.
      const erase = this.clearing.get(scope);
      if (erase) await erase;
      if (!live() || await this.os.permitted() !== true || await this.os.unlocked() !== true || !live() ||
          await notice.authorizePublication() !== true || !live()) return false;
      return await this.queue.run(scope, async () => {
        if (!live()) return false;
        const id = await this.os.newReceipt();
        if (!live() || !this.reserve(id,since)) return false;
        // Keep the old action identifiable for withdrawals while the OS is replacing its aggregate.
        if (active.ticket) active.ticket.replaced = true;
        const confirmed = async (): Promise<boolean> => {
          try { return live() && (!notice.confirmLocalPublication || await notice.confirmLocalPublication()) && live(); } catch { return false; }
        };
        let posted = false;
        try { posted = await this.os.post(context,scope,id,live,confirmed) === true; } catch { /* IPC outcome may be uncertain. */ }
        if (!posted || !await confirmed()) {
          active.ticket = null; await this.os.cancel(scope); return false;
        }
        active.ticket = new Receipt(id, since, notice);
        return true;
      });
    } catch { return false; }
    finally {
      if (slot) {
        if (slot.pending === notice) slot.pending = null;
        if (!slot.ticket && this.slots.get(scope) === slot) this.slots.delete(scope);
      }
    }
  }

  async activate(id: string, intentCurrent: () => boolean = () => true): Promise<boolean> {
    if (!isHex(id, 64) || !this.foreground || !intentCurrent()) return false;
    for (const [scope, slot] of this.slots) {
      const t = slot.ticket;
      if (!t || t.id !== id || t.used || t.replaced) continue;
      t.used = true; // Consume before any await, including a rejected/offline/locked attempt.
      const epoch = this.visibilityEpoch;
      const live = (): boolean => intentCurrent() && this.foreground && epoch === this.visibilityEpoch && this.slots.get(scope) === slot &&
        slot.ticket === t && !t.replaced && this.fresh(t.since) && partitionKey(t.notice.serverId, t.notice.profileId) === scope &&
        t.notice.isCurrent() === true;
      try {
        if (!live() || await this.os.unlocked() !== true || await this.os.permitted() !== true || !live() || await t.notice.revalidateViewOnline() !== true ||
            !live() || await this.os.unlocked() !== true || !live()) return false;
        t.notice.presentNativeInbox();
        return true;
      } catch { return false; }
      finally {
        if (slot.ticket === t) slot.ticket = null;
        if (!slot.pending && !slot.ticket && this.slots.get(scope) === slot) this.slots.delete(scope);
      }
    }
    return false; // No map is restored from disk, including on cold startup.
  }

  async withdraw(serverId: string, profileId: string, actionIds: string[]): Promise<void> {
    const scope = partitionKey(serverId,profileId), slot = this.slots.get(scope);
    if (!actionIds.some(id => isHex(id,32))) return;
    // OS may still hold an aggregate from a previous process. With no in-memory match table, cancel conservatively.
    if (!slot?.ticket) return this.erase(scope);
    const pending = slot.pending?.actionId, posted = slot.ticket?.notice.actionId;
    if ((pending && actionIds.includes(pending)) || (posted && actionIds.includes(posted))) {
      // OS has one summary per partition. A matching withdrawal also invalidates any in-flight publish/tap.
      await this.erase(scope);
    }
  }

  async reconcile(allowed: (event: NativeInboxNotice) => boolean): Promise<void> {
    const work: Promise<void>[] = [];
    this.slots.forEach(slot => {
      const pending = slot.pending, posted = slot.ticket?.notice;
      // An allowed replacement must not keep a revoked posted card/receipt alive while it awaits publication.
      const revoked = pending && !allowed(pending) ? pending : posted && !allowed(posted) ? posted : null;
      if (revoked) work.push(this.clear(revoked.serverId,revoked.profileId));
    });
    await Promise.all(work);
  }

  async clearIfTracked(serverId: string, profileId: string): Promise<void> {
    if (this.slots.has(partitionKey(serverId,profileId))) await this.clear(serverId,profileId);
  }

  async clearIfUntracked(serverId: string, profileId: string): Promise<void> {
    const scope = partitionKey(serverId,profileId);
    // A previous process's quiet summary has no trustworthy category/receipt map.
    if (!this.slots.has(scope)) await this.erase(scope);
  }

  async clear(serverId: string, profileId: string): Promise<void> {
    const scope = partitionKey(serverId, profileId);
    this.blocked.add(scope);
    try { await this.erase(scope); } finally { this.blocked.delete(scope); }
  }

  private async erase(scope: string): Promise<void> {
    this.slots.delete(scope); // Invalidate in-flight online checks before crossing the OS boundary.
    const existing = this.clearing.get(scope);
    if (existing) return existing;
    const work = this.queue.run(scope, () => this.os.cancel(scope));
    this.clearing.set(scope, work);
    try { await work; } finally { this.clearing.delete(scope); }
  }
}
