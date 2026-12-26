import { common } from '@kit.AbilityKit';
import { preferences } from '@kit.ArkData';
import { BusinessError } from '@kit.BasicServicesKit';
import { commonEventManager } from '@kit.BasicServicesKit';
import { deviceUnlocked } from '../platform/UnlockGate';
import { proxySettingsKey, restoreSession, saveSession } from '../platform/SessionVault';
import { AccountScope, clearAccountFiles, restoreAccount } from '../platform/AccountVault';
import { downloads } from '../platform/DownloadHost';
import { StartupLogin, StartupPair, StartupVault } from './StartupLogin';
import { connection } from '@kit.NetworkKit';
import nfHost from 'libnf_host.so';
import { Bridge, Connector, DeviceFacts, Isolation, Policy, Server, validId } from './Connector';
import { canOpenPersistentPartition, clearPersistentPartition } from '../web/PersistentPartition';
import { clearServerAssets, clearServerNotifications, notificationPermission, setNotificationForeground } from '../platform/NativePlatform';
import { clearPendingNoticeRoute, reconcileDeviceNoticeSettings, syncDeviceNotices } from './NoticeDelivery';

interface SystemPickerLease { current(): boolean; finish(): Promise<void>; }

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
  constructor(store: preferences.Preferences, private ctx: common.UIAbilityContext) { this.store = store; }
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
  async clearSecrets(id: string, profile: string): Promise<void> {
    await downloads.revoke(id);
    let erased = true;
    try { await clearAccountFiles(this.ctx,id,profile); } catch { erased = false; }
    try { await clearServerAssets(id,profile); } catch { erased = false; }
    if (!erased) throw new Error('ACCOUNT_ERASE_PENDING');
  }
  clearAlerts(id: string, profile: string): Promise<void> { return clearServerNotifications(id, profile); }
}
class OsStartupVault implements StartupVault {
  constructor(private ctx: common.UIAbilityContext) {}
  session(row: Server, current: () => Promise<boolean>): Promise<Uint8Array | null> {
    return restoreSession(row.id,row.profile,row.authEpoch,current);
  }
  pair(row: Server, current: () => Promise<boolean>): Promise<StartupPair | null> {
    if (!row.userId) return Promise.resolve(null);
    const scope: AccountScope = { serverId:row.id, profile:row.profile, authEpoch:row.authEpoch, mount:row.url, subject:row.userId };
    return restoreAccount(this.ctx,scope,current);
  }
  saveSession(row: Server, token: Uint8Array, current: () => Promise<boolean>): Promise<void> {
    return saveSession(row.id,row.profile,row.authEpoch,token,current);
  }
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
  private startup: StartupLogin | null = null;
  private pickerActive: boolean = false;
  private pickerToken: number = 0;
  private pickerTimer: number = -1;
  private pickerResume: (() => void) | null = null;
  private privateLive(): boolean {
    return this.foreground && this.shield && this.listening && !this.pickerActive && this.core !== null && AppStorage.get<boolean>('nfPrivateVisible') === true;
  }
  private clearPicker(): void {
    this.pickerActive = false; this.pickerToken++;
    if (this.pickerTimer !== -1) clearTimeout(this.pickerTimer);
    this.pickerTimer = -1;
    const resume = this.pickerResume; this.pickerResume = null; resume?.();
  }
  beginPicker(): SystemPickerLease {
    if (!this.privateLive()) throw new Error('PICKER_UNAVAILABLE');
    const token = ++this.pickerToken, core = this.core;
    this.pickerActive = true;
    this.obscure(false);
    const current = (): boolean => this.pickerActive && this.pickerToken === token && this.core === core && this.shield && this.listening;
    this.pickerTimer = setTimeout(() => { if (current()) { this.obscure(); this.pushClosed(); } },120000);
    return { current:current, finish:async (): Promise<void> => {
      if (!current()) return;
      if (!this.foreground) {
        await new Promise<void>((resolve) => {
          const timeout = setTimeout(resolve,3000);
          this.pickerResume = (): void => { clearTimeout(timeout); resolve(); };
        });
      }
      if (!current()) return;
      await this.recheck(true); // Keep the lease live through the lock/facts recheck; real revocation still clears it immediately.
      if (current()) this.clearPicker();
    } };
  }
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
  private obscure(revoke: boolean = true): void {
    if (this.noticeTimer !== -1) clearTimeout(this.noticeTimer);
    this.noticeTimer = -1; clearPendingNoticeRoute();
    this.cycle++; AppStorage.setOrCreate<boolean>('nfPrivateVisible', false);
    setNotificationForeground(false);
    if (revoke) {
      this.clearPicker(); this.startup?.revoke();
      this.core?.cancelInteractiveAuth().catch(() => {}); // The native revocation lane must not wait behind device.update or a network request.
      downloads.revoke().catch(() => {});
    }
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
    const core = new Connector(new NativeBridge(), new SiteIsolation(store,ctx), nfHost);
    try {
      if (generation !== this.generation) throw new Error('HOST_CLOSED');
      await core.start(ctx.filesDir + '/connector-v1');
      if (generation !== this.generation) throw new Error('HOST_CLOSED');
      this.core = core;
      this.context = ctx;
      this.startup = new StartupLogin(core,new OsStartupVault(ctx),() => {
        AppStorage.setOrCreate<number>('nfAccountTick',(AppStorage.get<number>('nfAccountTick') || 0) + 1);
      });
      downloads.configure(ctx,core,{ live:(): boolean => this.privateLive() && this.core === core, beginPicker:(): SystemPickerLease => this.beginPicker() });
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
        if (err || !data || data.event === 'usual.event.SCREEN_OFF' || data.event === 'usual.event.SCREEN_LOCKED') {
          this.obscure(); this.pushClosed();
        } else if (this.pickerActive) {
          // A trusted picker is a bounded loss of focus, never a lock exemption.
          deviceUnlocked().then((unlocked: boolean) => { if (!unlocked) { this.obscure(); this.pushClosed(); } }).catch(() => { this.obscure(); this.pushClosed(); });
        } else { this.obscure(); this.recheck().catch(() => {}); }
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
  async recheck(finishingPicker: boolean = false): Promise<void> {
    const core = this.core; if (!core || (this.pickerActive && !finishingPicker)) return;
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
    if (locked || !online) { this.startup?.revoke(); core.cancelInteractiveAuth().catch(() => {}); }
    await core.facts({ foreground: true, locked: locked, eligible: false, online: online, metered: metered,
      notificationPermission: allowed, minuteOfDay: time.getHours() * 60 + time.getMinutes() });
    if (serial !== this.cycle || this.core !== core || !this.foreground) return;
    if (locked) { this.obscure(); return; }
    AppStorage.setOrCreate<boolean>('nfPrivateVisible', true);
    setNotificationForeground(true);
    this.refreshNotices(this.authorizedSource);
    if (online) this.startup?.run(() => this.core === core && this.privateLive()).catch(() => {});
  }
  setForeground(visible: boolean): void {
    if (this.pickerActive) {
      this.foreground = visible; this.obscure(false);
      if (visible) { const resume = this.pickerResume; this.pickerResume = null; resume?.(); }
      return;
    }
    if (this.foreground === visible) { if (visible) this.recheck().catch(() => this.obscure()); return; }
    this.obscure(); this.foreground = visible;
    if (visible) this.recheck().catch(() => { this.obscure(); }); else this.pushClosed();
  }
  setShield(enabled: boolean): void {
    if (this.shield === enabled) return;
    this.obscure(); this.shield = enabled; this.recheck().catch(() => { this.obscure(); });
  }
  close(): void {
    this.obscure(); this.foreground = false; this.shield = false; this.generation++;
    if (this.events) { try { commonEventManager.unsubscribe(this.events); } catch {} }
    this.events = null; this.listening = false; this.context = null; this.authorizedSource = false;
    this.startup = null;
    const core = this.core, pending = this.starting;
    this.core = null; this.starting = null;
    this.beginning = Promise.all([core ? core.stop().catch(() => {}) : Promise.resolve(),
      pending ? pending.then(() => {}, () => {}) : Promise.resolve()]).then(() => {});
  }
}
export const host: SessionHost = new SessionHost();
