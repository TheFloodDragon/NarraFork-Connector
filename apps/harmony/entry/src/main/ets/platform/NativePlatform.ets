import { common, Want, wantAgent } from '@kit.AbilityKit';
import { util } from '@kit.ArkTS';
import { asset } from '@kit.AssetStoreKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { deviceUnlocked } from './UnlockGate';
import { cryptoFramework } from '@kit.CryptoArchitectureKit';
import { notificationManager } from '@kit.NotificationKit';
import { i18n } from '@kit.LocalizationKit';
import { AlertPort, AssetPort, incomingReceipt, NativeInboxNotice, NativeRememberConsent, NOTICE_TTL_MS, PendingNoticeRoutes, receiptAction, ScopedAssets, ScopedNotices } from './PlatformBoundary';
import { NoticeCategory, Policy, notificationCategoryAllowed, notificationPolicyReply, notificationSwitch } from '../host/Connector';

const BUNDLE: string = 'org.narrafork.connector';
const NOTIFICATION_ID: number = 1; // OS identity is (id,label); label is derived from a random local partition, not a user or URL.
export type NotificationPermissionState = 'enabled' | 'disabled' | 'unavailable';
function bytes(s: string): Uint8Array { return new util.TextEncoder().encodeInto(s); }
function hex(data: Uint8Array): string {
  let result = ''; for (let i = 0; i < data.length; i++) result += data[i].toString(16).padStart(2,'0'); return result;
}
async function alertLabel(scope: string): Promise<string> {
  const md = cryptoFramework.createMd('SHA256'); await md.update({ data: bytes('notices.v1:' + scope) });
  return hex((await md.digest()).data);
}
class OsAssets implements AssetPort {
  async storePassword(scope: string, password: Uint8Array): Promise<void> {
    const attributes: asset.AssetMap = new Map<asset.Tag,asset.Value>();
    attributes.set(asset.Tag.ALIAS,bytes('password:' + scope));
    attributes.set(asset.Tag.DATA_LABEL_CRITICAL_1,bytes(scope));
    attributes.set(asset.Tag.SECRET,password);
    attributes.set(asset.Tag.ACCESSIBILITY,asset.Accessibility.DEVICE_UNLOCKED);
    attributes.set(asset.Tag.REQUIRE_PASSWORD_SET,true);
    attributes.set(asset.Tag.SYNC_TYPE,asset.SyncType.NEVER);
    attributes.set(asset.Tag.CONFLICT_RESOLUTION,asset.ConflictResolution.OVERWRITE);
    await asset.add(attributes);
  }
  async erase(scope: string): Promise<void> {
    const query: asset.AssetMap = new Map<asset.Tag,asset.Value>();
    query.set(asset.Tag.DATA_LABEL_CRITICAL_1,bytes(scope));
    try { await asset.remove(query); }
    catch (err) { if ((err as BusinessError).code !== 24000002) throw new Error('ASSET_ERASE_PENDING'); }
  }
}
const secrets: ScopedAssets = new ScopedAssets(new OsAssets());
export function clearServerAssets(serverId: string, profile: string): Promise<void> { return secrets.clear(serverId,profile); }
// Only a native verified consent flow can supply consent. There is deliberately no reader, Web binding or login replay.
export function rememberAfterConsent(serverId: string, profile: string, password: Uint8Array, consent: NativeRememberConsent): Promise<void> {
  return secrets.remember(serverId,profile,password,consent);
}
export async function notificationPermission(): Promise<NotificationPermissionState> {
  try { return await notificationManager.isNotificationEnabled() === true ? 'enabled' : 'disabled'; } catch { return 'unavailable'; }
}
export async function requestNotificationPermission(ctx: common.UIAbilityContext): Promise<NotificationPermissionState> {
  try { await notificationManager.requestEnableNotification(ctx); }
  catch { /* Request completion or an error is not the actual OS grant. */ }
  return notificationPermission();
}
class OsAlerts implements AlertPort<common.UIAbilityContext> {
  now(): number { return Date.now(); }
  async permitted(): Promise<boolean> { return await notificationPermission() === 'enabled'; }
  async unlocked(): Promise<boolean> { return deviceUnlocked(); }
  async newReceipt(): Promise<string> { return hex((await cryptoFramework.createRandom().generateRandom(32)).data); }
  async cancel(scope: string): Promise<void> {
    const label = await alertLabel(scope);
    try { await notificationManager.cancel(NOTIFICATION_ID,label); }
    catch (err) { if ((err as BusinessError).code !== 1600007) throw new Error('NOTIFICATION_ERASE_PENDING'); }
  }
  async post(context: common.UIAbilityContext, scope: string, receipt: string, current: () => boolean, confirmLocal: () => Promise<boolean>): Promise<boolean> {
    if (!current() || context.abilityInfo.bundleName !== BUNDLE) return false;
    const label = await alertLabel(scope);
    const agent = await wantAgent.getWantAgent({ wants: [{ bundleName: BUNDLE, moduleName: 'entry', abilityName: 'EntryAbility',
      action: receiptAction(receipt), parameters: { nfReceipt: receipt } }], actionType: wantAgent.OperationType.START_ABILITY,
      requestCode: parseInt(receipt.slice(0,7),16), actionFlags: [wantAgent.WantAgentFlags.CONSTANT_FLAG] });
    try {
      if (!current() || !await this.unlocked() || !await this.permitted() || !await confirmLocal() || !current()) { await wantAgent.cancel(agent); return false; }
      const off = notificationManager.NotificationFlagStatus.TYPE_CLOSE;
      const zh = i18n.System.getSystemLanguage().toLowerCase().startsWith('zh');
      const request: notificationManager.NotificationRequest = { id: NOTIFICATION_ID, label: label, wantAgent: agent,
        notificationSlotType: notificationManager.SlotType.OTHER_TYPES, isDistributed: false, tapDismissed: true, isAlertOnce: true,
        autoDeletedTime: Date.now() + NOTICE_TTL_MS, notificationFlags: { lockScreenEnabled: off, soundEnabled: off, vibrationEnabled: off },
        content: { notificationContentType: notificationManager.ContentType.NOTIFICATION_CONTENT_BASIC_TEXT,
          normal: { title: 'NarraFork', text: zh ? '查看收件箱' : 'View inbox' } } };
      await notificationManager.publish(request); return true;
    } catch { try { await wantAgent.cancel(agent); } catch {} return false; }
  }
}
const notices: ScopedNotices<common.UIAbilityContext> = new ScopedNotices(new OsAlerts());
export const noticeHandoff: PendingNoticeRoutes = new PendingNoticeRoutes();
export function clearServerNotifications(serverId: string, profile: string): Promise<void> {
  noticeHandoff.revoke(serverId,profile);
  return notices.clear(serverId,profile);
}
export function withdrawServerNotifications(serverId: string, profile: string, actionIds: string[]): Promise<void> {
  noticeHandoff.revoke(serverId,profile,actionIds);
  return notices.withdraw(serverId,profile,actionIds);
}
export function suppressUnverifiedNotifications(serverId: string, profile: string): Promise<void> {
  noticeHandoff.revoke(serverId,profile);
  return notices.clearIfTracked(serverId,profile);
}
export function reconcileNotificationScopes(allowed: (id: string, profile: string, epoch: number) => boolean): Promise<void> {
  noticeHandoff.reconcile(allowed);
  return notices.reconcile(event => allowed(event.serverId,event.profileId,event.authEpoch ?? -1));
}
export function reconcileNotificationPreferences(policy: Policy): Promise<void> {
  const id = policy?.scope === 'server' ? policy.serverId : '';
  if (typeof id !== 'string' || !notificationPolicyReply(policy,id)) return Promise.resolve();
  if (!id) {
    if (notificationSwitch(policy,'systemNotifications')) return Promise.resolve();
    noticeHandoff.clear();
    return notices.reconcile(() => false);
  }
  const allowed = (category: NoticeCategory): boolean => notificationCategoryAllowed(policy,category);
  noticeHandoff.reconcilePreferences(id,allowed);
  return notices.reconcile(event => event.serverId !== id || allowed(event.category ?? 'other'));
}
export function suppressUnknownServerNotifications(serverId: string, profile: string): Promise<void> {
  return notices.clearIfUntracked(serverId,profile);
}
export function publishVerifiedInboxNotification(ctx: common.UIAbilityContext, event: NativeInboxNotice): Promise<boolean> { return notices.publish(ctx,event); }
export function setNotificationForeground(value: boolean): void {
  if (!value) noticeHandoff.clear();
  notices.setForeground(value);
}
// Parse at arrival, before retaining any external Want. No application-supplied extra is an instruction.
export function notificationReceipt(want: Want): string {
  if (want.bundleName !== BUNDLE || want.abilityName !== 'EntryAbility' || (want.moduleName && want.moduleName !== 'entry') ||
      want.deviceId || want.type || (want.entities && want.entities.length > 0)) return '';
  if (!want.parameters) return '';
  const names = Object.keys(want.parameters);
  // Only this receipt is application data. Allow bounded OS caller metadata, but never trust it for authorization.
  if (names.length > 16 || names.some((name: string) => name !== 'nfReceipt' &&
      !/^ohos\.aafwk\.param\.caller(Pid|Uid|Token|AppId|BundleName|AbilityName|NativeName|TokenId)$/.test(name))) return '';
  const receipt = want.parameters?.['nfReceipt'];
  return typeof receipt === 'string' ? incomingReceipt(want.action || '',receipt,want.uri || '') : '';
}
export function activateNotification(receipt: string, current: () => boolean): Promise<boolean> {
  return notices.activate(receipt,current);
}
