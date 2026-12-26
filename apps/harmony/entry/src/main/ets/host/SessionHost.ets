import { common } from '@kit.AbilityKit';
import { preferences } from '@kit.ArkData';
import { BusinessError } from '@kit.BasicServicesKit';
import { commonEventManager } from '@kit.BasicServicesKit';
import { deviceUnlocked } from '../platform/UnlockGate';
import { proxySettingsKey } from '../platform/SessionVault';
import { connection } from '@kit.NetworkKit';
import nfHost from 'libnf_host.so';
import { Bridge, Connector, DeviceFacts, Isolation, Policy, validId } from './Connector';
import { canOpenPersistentPartition, clearPersistentPartition } from '../web/PersistentPartition';
import { clearServerAssets, clearServerNotifications, notificationPermission, setNotificationForeground } from '../platform/NativePlatform';
import { clearPendingNoticeRoute, reconcileDeviceNoticeSettings, syncDeviceNotices } from './NoticeDelivery';

class NativeBridge implements Bridge {
  async open(dir: string): Promise<string> {
    let key: Uint8Array;
    try { key = await proxySettingsKey(); }
    catch { return nfHost.open(dir); }
    try { return nfHost.open(dir, key); }
    finally { key.fill(0); }
  }
  call(handle: string, body: string): Promise<string> { return nfHost.call(handle, body); }
  callNative(handle: string, body: string): Promise<string> { return nfHost.callNative(handle, body); }
  close(handle: string): Promise<void> { return nfHost.close(handle); }
}
class SiteIsolation implements Isolation {
  private store: preferences.Preferences;
  constructor(store: preferences.Preferences) { this.store = store; }
  private key(id: string, profile: string): string {
    if (!validId(id) || !validId(profile)) throw new Error('INVALID_PARTITION');
    return 'new:' + id + ':' + profile;
  }
  canOpen(id: string, profile: string): boolean { return canOpenPersistentPartition(id, profile); }
  clear(id: string, profile: string): Promise<boolean> { return clearPersistentPartition(id, profile); }
  async noteNew(id: string, profile: string): Promise<void> {
    await this.store.put(this.key(id, profile), true); await this.store.flush();
  }
  async neverMounted(id: string, profile: string): Promise<boolean> {
    return (await this.store.get(this.key(id, profile), false)) === true;
  }
  async forgetProof(id: string, profile: string): Promise<void> {
    await this.store.delete(this.key(id, profile)); await this.store.flush();
  }
  clearSecrets(id: string, profile: string): Promise<void> { return clearServerAssets(id, profile); }
  clearAlerts(id: string, profile: string): Promise<void> { return clearServerNotifications(id, profile); }
}

class SessionHost {
  core: Connector | null = null;
  private starting: Promise<Connector> | null = null;
  private events: commonEventManager.CommonEventSubscriber | null = null;
  private listening: boolean = false;
  private foreground: boolean = false;
  private shield: boolean = false;
  private cycle: number = 0;
  private generation: number = 0;
  private beginning: Promise<void> = Promise.resolve();
  private context: common.UIAbilityContext | null = null;
  private noticeTimer: number = -1;
  private authorizedSource: boolean = false;
  async notificationSettingsChanged(policy: Policy): Promise<void> {
    const core = this.core; if (!core) return;
    // Revocation is independent of whether the settings view is still mounted or foreground.
    await reconcileDeviceNoticeSettings(core,policy);
    if (this.core !== core) return;
    await this.recheck(); this.refreshNotices(this.authorizedSource);
  }
  refreshNotices(hasBoundSelection: boolean): void {
    this.authorizedSource = hasBoundSelection;
    if (this.noticeTimer !== -1) clearTimeout(this.noticeTimer);
    this.noticeTimer = -1;
    const core = this.core, ctx = this.context, cycle = this.cycle;
    const live = (): boolean => this.foreground && this.shield && this.listening && this.core === core && this.cycle === cycle && AppStorage.get<boolean>('nfPrivateVisible') === true;
    if (!core || !ctx || !live()) return;
    // Scan once even with no verified selection, so disconnect/logout/off switches withdraw old cards.
    syncDeviceNotices(ctx,core,live).catch(()=>{}).finally(()=>{
      if (live() && this.authorizedSource && this.noticeTimer === -1) this.noticeTimer = setTimeout(()=>this.refreshNotices(true),10000);
    });
  }
  private obscure(): void {
    if (this.noticeTimer !== -1) clearTimeout(this.noticeTimer);
    this.noticeTimer = -1; clearPendingNoticeRoute();
    this.cycle++; AppStorage.setOrCreate<boolean>('nfPrivateVisible', false);
    setNotificationForeground(false);
  }
  async open(ctx: common.UIAbilityContext): Promise<Connector> {
    if (this.core) return this.core;
    if (this.starting) return this.starting;
    const generation = this.generation;
    this.starting = this.create(ctx, generation);
    try { return await this.starting; } finally { if (generation === this.generation) this.starting = null; }
  }
  private async create(ctx: common.UIAbilityContext, generation: number): Promise<Connector> {
    await this.beginning;
    const store = await preferences.getPreferences(ctx, { name: 'nf_partition_birth_v1' });
    const core = new Connector(new NativeBridge(), new SiteIsolation(store), nfHost);
    try {
      if (generation !== this.generation) throw new Error('HOST_CLOSED');
      await core.start(ctx.filesDir + '/connector-v1');
      if (generation !== this.generation) throw new Error('HOST_CLOSED');
      this.core = core;
      this.context = ctx;
      await this.subscribe(generation);
      if (generation !== this.generation || this.core !== core) throw new Error('HOST_CLOSED');
      try { await this.recheck(); } catch {
        if (generation === this.generation && this.core === core) this.obscure();
      }
      if (generation !== this.generation || this.core !== core) throw new Error('HOST_CLOSED');
      return core;
    } catch (err) { if (this.core === core) this.core = null; await core.stop(); throw new Error('HOST_UNAVAILABLE'); }
  }
  private async subscribe(generation: number): Promise<void> {
    if (this.events) return;
    try {
      const sub = await commonEventManager.createSubscriber({ events: ['usual.event.SCREEN_OFF', 'usual.event.SCREEN_LOCKED',
        'usual.event.SCREEN_UNLOCKED', 'usual.event.CONNECTIVITY_CHANGE'] });
      if (generation !== this.generation) return;
      this.events = sub;
      commonEventManager.subscribe(sub, (err: BusinessError, data: commonEventManager.CommonEventData) => {
        if (generation !== this.generation) return;
        this.obscure();
        if (err || !data || data.event === 'usual.event.SCREEN_OFF' || data.event === 'usual.event.SCREEN_LOCKED') {
          this.pushClosed();
        } else { this.recheck().catch(() => {}); }
      });
      this.listening = true;
    } catch { this.listening = false; }
  }
  private async pushClosed(): Promise<void> {
    const core = this.core; if (!core) return;
    const facts: DeviceFacts = { foreground: this.foreground, locked: true, eligible: false,
      online: false, metered: true, notificationPermission: false, minuteOfDay: 0 };
    try { await core.facts(facts); } catch { this.obscure(); }
  }
  async recheck(): Promise<void> {
    const core = this.core; if (!core) return;
    const serial = ++this.cycle;
    if (!this.foreground || !this.shield || !this.listening) { this.obscure(); await this.pushClosed(); return; }
    let locked: boolean = true, online: boolean = false, metered: boolean = true, allowed: boolean = false;
    try { locked = await deviceUnlocked() !== true; } catch { locked = true; }
    try {
      const net = await connection.getDefaultNet();
      if (net.netId > 0) {
        const cap = await connection.getNetCapabilities(net);
        online = cap.networkCap?.includes(connection.NetCap.NET_CAPABILITY_INTERNET) === true;
        metered = cap.networkCap?.includes(connection.NetCap.NET_CAPABILITY_NOT_METERED) !== true;
      }
    } catch { online = false; }
    try { allowed = await notificationPermission() === 'enabled'; } catch { allowed = false; }
    if (serial !== this.cycle || this.core !== core || !this.foreground) return;
    const time = new Date();
    await core.facts({ foreground: true, locked: locked, eligible: false, online: online, metered: metered,
      notificationPermission: allowed, minuteOfDay: time.getHours() * 60 + time.getMinutes() });
    if (serial !== this.cycle || this.core !== core || !this.foreground) return;
    AppStorage.setOrCreate<boolean>('nfPrivateVisible', !locked);
    setNotificationForeground(!locked);
    this.refreshNotices(this.authorizedSource);
  }
  setForeground(visible: boolean): void {
    this.obscure(); this.foreground = visible;
    if (visible) this.recheck().catch(() => { this.obscure(); }); else this.pushClosed();
  }
  setShield(enabled: boolean): void {
    this.obscure(); this.shield = enabled; this.recheck().catch(() => { this.obscure(); });
  }
  close(): void {
    this.obscure(); this.foreground = false; this.shield = false; this.generation++;
    if (this.events) { try { commonEventManager.unsubscribe(this.events); } catch {} }
    this.events = null; this.listening = false; this.context = null; this.authorizedSource = false;
    const core = this.core, pending = this.starting;
    this.core = null; this.starting = null;
    this.beginning = Promise.all([core ? core.stop().catch(() => {}) : Promise.resolve(),
      pending ? pending.then(() => {}, () => {}) : Promise.resolve()]).then(() => {});
  }
}
export const host: SessionHost = new SessionHost();
