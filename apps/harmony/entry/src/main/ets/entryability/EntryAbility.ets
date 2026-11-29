import { AbilityConstant, UIAbility, Want } from '@kit.AbilityKit';
import { window } from '@kit.ArkUI';
import { activateNotification, notificationReceipt } from '../platform/NativePlatform';
import { clearPendingNoticeRoute, openLocalNoticeInbox } from '../host/NoticeDelivery';
import { host } from '../host/SessionHost';

export default class EntryAbility extends UIAbility {
  private stageRevision: number = 0;
  private pending: string = '';
  private cold: boolean = false;
  private front: boolean = false;
  private ready: boolean = false;
  private activation: number = 0;
  private receive(want: Want, cold: boolean): void {
    this.activation++; clearPendingNoticeRoute();
    this.pending = notificationReceipt(want); this.cold = cold;
    if (this.pending) this.activate();
  }
  onCreate(want: Want, _param: AbilityConstant.LaunchParam): void { this.receive(want,true); }
  onNewWant(want: Want, _param: AbilityConstant.LaunchParam): void {
    this.receive(want,false);
  }
  private activate(): void {
    if (!this.front || !this.ready || !this.pending) return;
    const receipt = this.pending, cold = this.cold, activation = ++this.activation;
    this.pending = ''; this.cold = false;
    host.open(this.context).then(async core => {
      await host.recheck();
      const current = (): boolean => activation === this.activation && this.front && this.ready && host.core === core &&
        AppStorage.get<boolean>('nfPrivateVisible') === true;
      if (!current()) return;
      const opened = await activateNotification(receipt,current);
      // A restarted process has no receipt map. The only fallback is the local inbox picker; do not probe any action.
      if (!opened && cold && current()) openLocalNoticeInbox();
    }).catch(() => {});
  }
  onWindowStageCreate(stage: window.WindowStage): void {
    const revision = ++this.stageRevision;
    this.createStage(stage, revision).catch(() => { if (revision === this.stageRevision) host.setShield(false); });
  }
  private async createStage(stage: window.WindowStage, revision: number): Promise<void> {
    let shield = false;
    try { const main = await stage.getMainWindow(); await main.setWindowPrivacyMode(true); shield = true; } catch {}
    if (revision !== this.stageRevision) return;
    host.setShield(shield);
    await stage.loadContent('pages/Index');
    if (revision === this.stageRevision) { this.ready = true; this.activate(); }
  }
  onForeground(): void { this.front = true; host.setForeground(true); this.activate(); }
  onBackground(): void { this.activation++; this.pending = ''; this.front = false; clearPendingNoticeRoute(); host.setForeground(false); }
  onWindowStageDestroy(): void { this.activation++; this.pending = ''; this.stageRevision++; this.ready = false; clearPendingNoticeRoute(); host.setShield(false); }
  onDestroy(): void { this.activation++; this.stageRevision++; this.pending = ''; this.ready = false; this.front = false; clearPendingNoticeRoute(); host.close(); }
}
