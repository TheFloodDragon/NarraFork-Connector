import { util } from '@kit.ArkTS';
import { ExportMethods, Server, showHttpWarning } from '../host/Connector';
import { host } from '../host/SessionHost';
import { text } from '../host/Appearance';
import { downloads } from '../platform/DownloadHost';
import { DownloadPanel } from './DownloadPanel';

@Component
export struct ExportPanel {
  @Prop @Watch('reset') serverId: string = '';
  @Prop @Watch('reset') profile: string = '';
  @Prop @Watch('reset') mount: string = '';
  @Prop warnHttp: boolean = true;
  @Prop @Watch('reset') authEpoch: number = 0;
  @Prop @Watch('reset') selected: boolean = false;
  @StorageLink('nfPrivateVisible') @Watch('reset') reveal: boolean = false;
  @StorageLink('nfLocale') locale: string = 'system';
  @State private requests: boolean = true;
  @State private sessions: boolean = true;
  @State private providers: boolean = false;
  @State private backup: boolean = false;
  @State private password: string = '';
  @State private code: string = '';
  @State private passphrase: string = '';
  @State private confirmation: string = '';
  @State private methods: ExportMethods | null = null;
  @State private busy: boolean = false;
  @State private message: string = '';
  private generation: number = 0;
  private attached: boolean = false;
  private inputs: Uint8Array[] = [];
  private t(zh: string, en: string): string { return text(this.locale,zh,en); }
  aboutToAppear(): void { this.attached = true; this.reset(); }
  aboutToDisappear(): void { this.attached = false; this.reset(); }
  private wipe(): void {
    this.inputs.forEach((value: Uint8Array) => value.fill(0)); this.inputs = [];
    this.password = ''; this.code = ''; this.passphrase = ''; this.confirmation = '';
  }
  private reset(): void {
    this.generation++; this.wipe(); this.methods = null; this.busy = false; this.message = '';
    this.requests = true; this.sessions = true; this.providers = false; this.backup = false;
  }
  private active(generation: number): boolean {
    return this.attached && this.reveal && this.selected && generation === this.generation && AppStorage.get<boolean>('nfPrivateVisible') === true;
  }
  private matches(row: Server): boolean {
    return row.id === this.serverId && row.profile === this.profile && row.authEpoch === this.authEpoch && row.url === this.mount && row.selected && !row.cleanup && !!row.userId;
  }
  private async loadMethods(): Promise<void> {
    const core = host.core, generation = this.generation;
    if (!core || !this.providers || this.busy || !this.active(generation)) return;
    this.busy = true; this.message = ''; this.methods = null;
    const live = (): boolean => this.active(generation) && this.providers && host.core === core;
    try {
      const row = (await core.list()).find((value: Server) => this.matches(value));
      if (!row || !live()) return;
      const methods = await core.exportMethods(row,live);
      if (!live()) return;
      this.methods = methods; this.backup = !methods.totp && methods.backupCode;
      if (!methods.totp && !methods.backupCode) this.message = this.t('此账号没有可用的原生二次验证方式。仅 passkey 或未完成二次验证设置时，不能导出供应商配置；不会降级为只验证密码。','No supported native second factor is available. Passkey-only or unenrolled accounts cannot export provider configuration here; password-only fallback is not allowed.');
    } catch { if (live()) this.message = this.t('无法读取导出验证方式。请检查账号权限或稍后重试。','Export verification methods are unavailable. Check account permissions or retry later.'); }
    finally { if (generation === this.generation) this.busy = false; }
  }
  private canExport(): boolean {
    if (!this.active(this.generation) || this.busy || (!this.requests && !this.sessions && !this.providers)) return false;
    if (!this.providers) return true;
    const method = this.backup ? this.methods?.backupCode === true : this.methods?.totp === true;
    const code = this.backup ? /^[A-Za-z0-9-]{1,20}$/.test(this.code) : /^[0-9]{6}$/.test(this.code);
    return method && this.password.length > 0 && this.password.length <= 200 && code && this.passphrase.length >= 10 &&
      this.passphrase.length <= 1024 && this.passphrase === this.confirmation;
  }
  private async start(): Promise<void> {
    const core = host.core, generation = this.generation;
    if (!core || !this.canExport()) return;
    const selection = (this.requests ? 1 : 0) | (this.sessions ? 2 : 0) | (this.providers ? 4 : 0);
    const method = this.providers ? (this.backup ? 2 : 1) : 0;
    const encoder = new util.TextEncoder();
    const password = encoder.encodeInto(this.providers ? this.password : '');
    const code = encoder.encodeInto(this.providers ? this.code : '');
    const passphrase = encoder.encodeInto(this.providers ? this.passphrase : '');
    this.wipe(); this.inputs = [password,code,passphrase]; this.busy = true; this.message = '';
    const live = (): boolean => this.active(generation) && host.core === core;
    try {
      const row = (await core.list()).find((value: Server) => this.matches(value));
      if (!row || !live()) throw new Error('EXPORT_UNAVAILABLE');
      await downloads.startPrepared(row,(fd: number, limit: number, admitted: () => boolean): Promise<string> =>
        core.exportDownload(row,selection,method,password,code,passphrase,fd,limit,() => live() && admitted()),'narrafork-export.zip');
      if (live()) this.message = this.t('导出已加入原生下载列表。接收完成后点“保存”，由系统选择位置。','Export added to native downloads. Choose Save after receiving completes to select a system destination.');
    } catch {
      if (live()) this.message = this.t('导出未能开始。可能是权限、二次验证、口令、网络或服务端能力不满足；没有生成已保存文件。','Export could not start. Permissions, second-factor verification, passphrase, network or server support may be unavailable; no saved file was produced.');
    } finally {
      password.fill(0); code.fill(0); passphrase.fill(0);
      if (generation === this.generation) { this.inputs = []; this.busy = false; }
    }
  }
  build() {
    Column({space:10}) {
      Text(this.t('原生数据导出','Native data export')).fontSize(19).fontColor($r('app.color.ink'))
      Text(this.t('导出可包含私有内容，最多 1 GiB；文件只交给系统保存选择器，不在网页中执行。供应商配置还需要服务端管理员授权、密码和第二因素。','Exports may contain private content, up to 1 GiB. Files go only to the system save picker, never web execution. Provider configuration additionally requires server administrator authorization, a password and a second factor.')).fontSize(13).fontColor($r('app.color.muted'))
      if (this.reveal && showHttpWarning(this.mount,this.warnHttp)) {
        Text(this.t('HTTP 明文连接：账号密码、验证码、导出加密口令和文件内容均不会加密传输。仅在你信任的网络和服务器上继续。','Plaintext HTTP: your account password, verification code, export sealing passphrase and file contents are sent without transport encryption. Continue only on a network and server you trust.')).fontSize(14).fontColor($r('app.color.caution'))
      }
      if (!this.selected || !this.reveal) { Text(this.t('请连接此服并解锁设备后操作。','Connect this server and unlock the device first.')).fontColor($r('app.color.muted')) }
      else {
        Row({space:8}) { Checkbox().select(this.requests).enabled(!this.busy).onChange((value: boolean) => { this.requests = value; }); Text(this.t('请求与工作数据','Requests and work data')).fontColor($r('app.color.ink')) }
        Row({space:8}) { Checkbox().select(this.sessions).enabled(!this.busy).onChange((value: boolean) => { this.sessions = value; }); Text(this.t('会话数据','Session data')).fontColor($r('app.color.ink')) }
        Row({space:8}) {
          Checkbox().select(this.providers).enabled(!this.busy).onChange((value: boolean) => { this.wipe(); this.providers = value; this.methods = null; if (value) this.loadMethods(); })
          Text(this.t('供应商配置（敏感）','Provider configuration (sensitive)')).fontColor($r('app.color.ink'))
        }
        if (this.providers) {
          Button(this.t('重新读取验证方式','Reload verification methods'),{type:ButtonType.Normal}).enabled(!this.busy).onClick(() => this.loadMethods())
          if (this.methods?.totp || this.methods?.backupCode) {
            if (this.methods?.totp && this.methods?.backupCode) {
              Row({space:8}) { Checkbox().select(this.backup).enabled(!this.busy).onChange((value: boolean) => { this.backup = value; this.code = ''; }); Text(this.t('使用恢复码','Use a backup code')).fontColor($r('app.color.ink')) }
            }
            TextInput({text:this.password,placeholder:this.t('当前账号密码','Current account password')}).type(InputType.Password).maxLength(200).copyOption(CopyOptions.None).enableAutoFill(false).enabled(!this.busy).onChange((value: string) => { this.password = value; })
            TextInput({text:this.code,placeholder:this.backup ? this.t('恢复码','Backup code') : this.t('六位验证码','Six-digit authenticator code')}).type(InputType.Password).maxLength(20).copyOption(CopyOptions.None).enableAutoFill(false).enabled(!this.busy).onChange((value: string) => { this.code = value; })
            TextInput({text:this.passphrase,placeholder:this.t('导出加密口令（10–1024 字符）','Export sealing passphrase (10–1024 characters)')}).type(InputType.Password).maxLength(1024).copyOption(CopyOptions.None).enableAutoFill(false).enabled(!this.busy).onChange((value: string) => { this.passphrase = value; })
            TextInput({text:this.confirmation,placeholder:this.t('再次输入加密口令','Confirm sealing passphrase')}).type(InputType.Password).maxLength(1024).copyOption(CopyOptions.None).enableAutoFill(false).enabled(!this.busy).onChange((value: string) => { this.confirmation = value; })
          }
        }
        Button(this.busy ? this.t('正在准备导出…','Preparing export…') : this.t('确认导出并下载','Confirm export and download'),{type:ButtonType.Normal}).enabled(this.canExport()).onClick(() => this.start())
      }
      if (this.message) { Text(this.message).fontSize(14).fontColor($r('app.color.muted')) }
      DownloadPanel({serverId:this.serverId})
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
}
