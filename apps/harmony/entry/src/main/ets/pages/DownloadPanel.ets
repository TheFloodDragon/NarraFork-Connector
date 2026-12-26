import { text } from '../host/Appearance';
import { DOWNLOAD_LIMIT_BYTES, DownloadItem, DownloadItemState } from '../host/DownloadService';
import { downloads } from '../platform/DownloadHost';

@Component
export struct DownloadPanel {
  @Prop @Watch('reload') serverId: string = '';
  @StorageLink('nfDownloadsTick') @Watch('reload') tick: number = 0;
  @StorageLink('nfPrivateVisible') @Watch('reload') reveal: boolean = false;
  @StorageLink('nfLocale') locale: string = 'system';
  @State private items: DownloadItem[] = [];
  @State private message: string = '';
  private t(zh: string, en: string): string { return text(this.locale, zh, en); }
  aboutToAppear(): void { this.reload(); downloads.refresh().catch(() => {}); }
  // Jobs belong to SessionHost/account scopes, not to this component or an ArkWeb partition.
  aboutToDisappear(): void { this.items = []; this.message = ''; }
  private reload(): void {
    const visible = this.reveal && AppStorage.get<boolean>('nfPrivateVisible') === true;
    this.items = visible ? downloads.list(this.serverId) : [];
    if (!visible) this.message = '';
  }
  private async save(item: DownloadItem): Promise<void> {
    if (!this.reveal || AppStorage.get<boolean>('nfPrivateVisible') !== true) return;
    this.message = '';
    try { await downloads.save(item.key); }
    catch {
      if (AppStorage.get<boolean>('nfPrivateVisible') === true) {
        this.message = this.t('文件尚未保存，请查看任务状态。', 'File not saved. Check the download status.');
      }
    } finally { this.reload(); }
  }
  private async cancel(item: DownloadItem): Promise<void> {
    try { await downloads.cancel(item.key); } catch {}
    this.reload();
  }
  private finished(state: DownloadItemState): boolean { return state === 'completed' || state === 'failed' || state === 'cancelled'; }
  private bytes(value: number): string {
    if (value >= 1024 * 1024 * 1024) return (value / (1024 * 1024 * 1024)).toFixed(1) + ' GiB';
    if (value >= 1024 * 1024) return (value / (1024 * 1024)).toFixed(1) + ' MiB';
    if (value >= 1024) return (value / 1024).toFixed(1) + ' KiB';
    return value.toString() + ' B';
  }
  private progress(item: DownloadItem): number {
    const total = item.state === 'saving' ? item.received : item.total;
    const value = item.state === 'saving' ? item.saved : item.received;
    if (total === null || total <= 0) return item.state === 'ready' || item.state === 'completed' ? 100 : 0;
    return Math.max(0, Math.min(100, value * 100 / total));
  }
  private amount(item: DownloadItem): string {
    if (item.state === 'saving') return this.bytes(item.saved) + ' / ' + this.bytes(item.received);
    return this.bytes(item.received) + (item.total === null ? '' : ' / ' + this.bytes(item.total));
  }
  private status(state: DownloadItemState): string {
    switch (state) {
      case 'starting': return this.t('正在准备私有暂存', 'Preparing private staging');
      case 'queued': return this.t('等待下载', 'Queued');
      case 'receiving': return this.t('下载中', 'Downloading');
      case 'ready': return this.t('下载就绪，尚未保存', 'Ready, not yet saved');
      case 'choosing': return this.t('请选择保存位置', 'Choose a save location');
      case 'saving': return this.t('正在保存', 'Saving');
      case 'completed': return this.t('已保存', 'Saved');
      case 'cancelled': return this.t('已取消', 'Cancelled');
      default: return this.t('未完成', 'Not completed');
    }
  }
  private problem(code: string | null): string {
    switch (code) {
      case null: return '';
      case 'downloadSaveCancelled': return this.t('已取消选择位置；文件尚未保存。', 'Location selection cancelled; the file was not saved.');
      case 'downloadCleanupFailed': return this.t('无法确认目标文件已清理，请检查所选位置。', 'Destination cleanup could not be confirmed. Check the selected location.');
      case 'downloadLimit': return this.t('文件超过下载上限。', 'File exceeds the download limit.');
      case 'downloadScopeExpired': return this.t('账号或设备授权已失效。', 'Account or device authorization expired.');
      case 'downloadTicketUsed': return this.t('此下载凭证已使用，请重新发起。', 'This download grant was already used. Request a new one.');
      case 'downloadCancelled': return '';
      case 'downloadIoError': return this.t('读写或磁盘同步失败，未标记为已保存。', 'File I/O or disk sync failed; not marked as saved.');
      default: return this.t('下载或保存不可用，请重新发起。', 'Download or save is unavailable. Try a new request.');
    }
  }
  build() {
    Column({ space: 12 }) {
      Text(this.t('下载与导出', 'Downloads and exports')).fontSize(20).fontWeight(FontWeight.Medium)
      if (!this.reveal) {
        Text(this.t('解锁并回到应用后查看下载。', 'Unlock and return to the app to view downloads.'))
      } else {
        Text(this.t('单文件上限：', 'Per-file limit: ') + this.bytes(DOWNLOAD_LIMIT_BYTES)).fontSize(12)
        Text(this.t('仅经原生按钮批准下载；就绪后由你选择系统保存位置。',
          'Downloads require a native action. Choose a system save location when ready.')).fontSize(12)
        if (this.message) { Text(this.message).fontSize(14) }
        if (this.items.length === 0) { Text(this.t('暂无下载任务。', 'No downloads.')) }
        ForEach(this.items, (item: DownloadItem) => {
          Column({ space: 8 }) {
            Text(item.filename).fontSize(16).maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
            Text(this.status(item.state) + ' · ' + this.amount(item)).fontSize(12)
            if (!this.finished(item.state)) {
              Progress({ value: this.progress(item), total: 100, type: ProgressType.Linear }).width('100%')
            }
            if (item.errorCode !== null && this.problem(item.errorCode)) { Text(this.problem(item.errorCode)).fontSize(12) }
            Row({ space: 10 }) {
              if (item.state === 'ready') {
                Button(this.t('选择位置并保存', 'Choose location and save')).onClick(() => { this.save(item); })
              }
              Button(this.finished(item.state) ? this.t('移除记录', 'Dismiss') : this.t('取消', 'Cancel'))
                .onClick(() => { this.cancel(item); })
            }
          }.width('100%').padding(12).border({ width: 1, color: '#808080', radius: 8 })
        }, (item: DownloadItem) => item.key)
      }
    }.width('100%').padding(16)
  }
}
