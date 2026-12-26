import { common } from '@kit.AbilityKit';
import { util } from '@kit.ArkTS';
import { AccountStatus, Server, showHttpWarning, loginSnapshot } from '../host/Connector';
import { PendingAccountPair, PENDING_PAIR_TTL_MS } from '../host/PendingAccountPair';
import { AccountScope, saveAccount, forgetAccount } from '../platform/AccountVault';
import { host } from '../host/SessionHost';
import { text } from '../host/Appearance';
import { saveSession, restoreSession, forgetSession, cacheKey } from '../platform/SessionVault';

@Component
export struct AuthPanel {
  @Prop @Watch('rebind') serverId: string = '';
  @Prop @Watch('rebind') profile: string = '';
  @Prop serverName: string = '';
  @Prop @Watch('rebind') mount: string = '';
  @Prop warnHttp: boolean = true;
  @Prop @Watch('rebind') authEpoch: number = 0;
  @StorageLink('nfPrivateVisible') @Watch('conceal') visible: boolean = false;
  @StorageLink('nfLocale') locale: string = 'system';
  @StorageLink('nfAccountTick') @Watch('knownBinding') accountTick: number = 0;
  changed: () => void = () => {};
  reader: () => void = () => {};
  @State private username: string = '';
  @State private password: string = '';
  @State private code: string = '';
  @State private needsMfa: boolean = false;
  @State private backup: boolean = false;
  @State private remember: boolean = false;
  @State private savePair: boolean = false;
  @State private account: AccountStatus | null = null;
  @State private privateCache: boolean = false;
  @State private busy: boolean = false;
  @State private status: string = '';
  @State private verified: boolean = false;
  private generation: number = 0;
  private pendingInput: Uint8Array[] = [];
  private pendingPair: PendingAccountPair = new PendingAccountPair();
  private pendingTimer: number = -1;
  private authOwner: Server | null = null;
  private t(zh:string,en:string): string { return text(this.locale,zh,en); }
  private clearPending(cancel: boolean = false): void {
    this.pendingPair.clear();
    if (this.pendingTimer !== -1) clearTimeout(this.pendingTimer);
    this.pendingTimer = -1;
    const owner = this.authOwner; this.authOwner = null;
    if (cancel && owner) host.core?.cancelAuth(owner).catch(() => {});
  }
  private armPending(row: Server): void {
    if (this.pendingTimer !== -1) clearTimeout(this.pendingTimer);
    this.authOwner = row;
    this.pendingTimer = setTimeout(() => {
      if (this.authOwner !== row) return;
      this.reset(); this.status = this.t('验证已超时，待保存的凭证已清除，请重新手动登录。','Verification expired. Pending credentials were erased; sign in manually again.');
    },PENDING_PAIR_TTL_MS);
  }
  private reset(): void {
    this.clearPending(true);
    this.pendingInput.forEach((bytes:Uint8Array)=>bytes.fill(0)); this.pendingInput = [];
    this.generation++; this.username = ''; this.password = ''; this.code = ''; this.needsMfa = false; this.backup = false;
    this.remember = false; this.savePair = false; this.account = null; this.privateCache = false; this.busy = false; this.verified = false; this.status = '';
  }
  aboutToAppear(): void { this.reset(); this.knownBinding(); }
  aboutToDisappear(): void { this.reset(); }
  private conceal(): void { if (!this.visible) this.reset(); else this.knownBinding(); }
  private rebind(): void { this.reset(); if (this.visible) this.knownBinding(); }
  private async knownBinding(): Promise<void> {
    const core = host.core, gen = this.generation, id=this.serverId, profile=this.profile, epoch=this.authEpoch;
    if (!core || !this.visible) return;
    const live=():boolean=>host.core===core && gen===this.generation && this.visible && this.serverId===id && this.profile===profile && this.authEpoch===epoch;
    try {
      const row = (await core.list()).find((r:Server)=>r.id===id && r.profile===profile && r.authEpoch===epoch);
      if (!row || !live()) return;
      const account = await core.account(id);
      if (!live() || account.profile !== profile || account.authEpoch !== epoch) return;
      this.account = account;
      const snapshot=loginSnapshot(row);
      if (snapshot.loginState === 'mfa' && !this.needsMfa && !this.busy) { this.needsMfa = true; this.armPending(row); }
      if (snapshot.loginMode==='web') {
        this.verified=false; this.status=this.t('已选择网页登录，状态待核验；请先退出本服账号再改用原生登录。此设备未开放合格的原页分区。','Web sign-in is selected and unverified. Sign out before switching to native sign-in; this device has no qualified site partition.'); return;
      }
      if (snapshot.loginState==='verified' && await core.verified(row) && live()) {
        this.verified=true; this.status=this.t('当前账号已在线验证。','Account verified online.');
      } else if (live()) { this.verified=false; }
    } catch { if (live()) this.verified=false; }
  }
  private async submit(action:string): Promise<void> {
    const core = host.core;
    if (!core || !this.visible || this.busy) return;
    this.busy = true; this.status = '';
    const gen = ++this.generation, id = this.serverId, epoch = this.authEpoch, profile = this.profile;
    const live = (): boolean => this.generation === gen && this.visible && host.core === core && this.serverId === id && this.authEpoch === epoch && this.profile === profile;
    const encoder = new util.TextEncoder();
    const user = encoder.encodeInto(action === 'sign' ? this.username.trim() : '');
    const pass = encoder.encodeInto(action === 'sign' ? this.password : '');
    const code = encoder.encodeInto(action === 'mfa' ? this.code : '');
    this.pendingInput = [user,pass,code];
    this.password = ''; this.code = ''; this.username = '';
    try {
      const row = (await core.list()).find((s:Server) => s.id === id);
      if (!row || !row.selected || row.cleanup || row.authEpoch !== epoch || row.profile !== profile || !live()) return;
      const current = async (): Promise<boolean> => live() && !!await core.allocation(row) && live();
      if (action === 'forget') {
        await forgetSession(id,profile,epoch,current);
        if (live()) { this.remember = false; this.status = this.t('已移除保存的会话，本次登录不受影响。','Saved session removed. Your current session is unchanged.'); }
        return;
      }
      if (action === 'forgetPair') {
        this.clearPending(true);
        if (await core.recordCredentials(row,false,live) !== 0) throw new Error('ACCOUNT_REVOKE_FAILED');
        if (row.userId) {
          const scope: AccountScope = { serverId:id, profile:profile, authEpoch:epoch, mount:row.url, subject:row.userId };
          await forgetAccount(this.getUIContext().getHostContext() as common.UIAbilityContext,scope,current);
        }
        if (live()) { this.savePair = false; this.account = await core.account(id); this.status = this.t('已移除保存的用户名和密码；当前登录不受影响。','Saved username and password removed; the current sign-in is unchanged.'); }
        return;
      }
      if (row.loginMode==='web') {
        if (live()) this.status=this.t('本服已选择网页登录，请先显式退出再改用原生登录。','Web sign-in is selected for this server. Sign out explicitly before switching to native sign-in.'); return;
      }
      let rc = -2;
      if (action === 'restore') {
        this.clearPending(true); this.armPending(row);
        const token = await restoreSession(id,profile,epoch,current);
        if (!token) { if (live()) this.status = this.t('此服没有已保存的会话。','No session saved for this server.'); return; }
        try { rc = await core.resumeSession(row,token,live); } finally { token.fill(0); }
      } else if (action === 'save' || action === 'cache') { rc = await core.verified(row) ? 0 : -2; }
      else if (action === 'mfa' && this.needsMfa) { rc = await core.challenge(row,this.backup ? 2 : 1,code,live); }
      else if (action === 'sign') {
        this.clearPending(true);
        if (this.savePair) this.pendingPair.capture(row,user,pass);
        this.armPending(row);
        rc = await core.signIn(row,user,pass,live);
      }
      if (!live()) return;
      this.needsMfa = rc === 1;
      if (rc !== 0) {
        if (rc !== 1) this.clearPending(true);
        else if (!this.authOwner) this.armPending(row);
        this.verified=false; this.status = this.explain(rc); this.changed(); return;
      }
      const bound = await core.allocation(row);
      if (!live() || !bound || !bound.userId || !await core.bound(bound) || !live()) return;
      if (!await core.verified(bound) || !live()) {
        if (live()) { this.verified=false; this.status=this.t('当前账号尚未核验。','The current account is not yet verified.'); this.changed(); } return;
      }
      this.verified = true; this.status = this.t('当前账号已在线验证。','Account verified online.');
      const proven = async (): Promise<boolean> => live() && await core.verified(bound) && live();
      const pair = this.pendingPair.take(bound);
      this.clearPending(false);
      if (pair !== null) {
        this.pendingInput.push(pair.username,pair.password);
        try {
          const scope: AccountScope = { serverId:id, profile:profile, authEpoch:epoch, mount:bound.url, subject:bound.userId };
          await saveAccount(this.getUIContext().getHostContext() as common.UIAbilityContext,scope,pair.username,pair.password,proven);
          if (await core.recordCredentials(bound,true,live) !== 0) throw new Error('ACCOUNT_RECEIPT_REJECTED');
          if (live()) {
            this.account = await core.account(id);
            this.status += this.account.startupAutoLogin ? this.t(' 已加密保存完整凭证，下次启动在前台解锁后尝试登录。',' Credentials saved securely; the next launch may sign in while foreground and unlocked.') :
              this.t(' 已加密保存完整凭证；启动自动登录仍保持关闭。',' Credentials saved securely; startup sign-in remains off.');
          }
        } catch { if (live()) this.status += this.t(' 完整凭证未获保存确认；不会把会话令牌当作密码。',' Credential saving was not confirmed; a session token is never treated as a password.'); }
        finally { pair.username.fill(0); pair.password.fill(0); }
      } else if (this.savePair && (action === 'sign' || action === 'mfa')) {
        this.status += this.t(' 待保存的凭证已过期，请重新完整手输。',' Pending credentials expired; enter the complete pair again.');
      }
      if ((action !== 'cache' && (this.remember || this.account?.credentialsSaved === true)) || action === 'restore' || action === 'save') {
        try {
          const token = await core.copyVerifiedSession(bound,live);
          try { await saveSession(id,profile,epoch,token,proven); } finally { token.fill(0); }
        } catch { if (live()) this.status += this.t(' 保险库未保存此会话。',' The session could not be saved.'); }
      }
      if ((action === 'cache' || (action !== 'save' && this.privateCache)) && live()) {
        try {
          const policy = await core.policy(id);
          if (policy.settings['cacheMessages']?.value !== true || !await proven()) throw new Error('CACHE_OFF');
          const key = await cacheKey(id,profile,epoch,proven);
          try { if (await core.mountKey(bound,key,live) !== 0) throw new Error('CACHE_OFF'); } finally { key.fill(0); }
        } catch { if (live()) this.status += this.t(' 私有缓存未解锁。',' Private cache remains locked.'); }
      }
      if (live()) this.changed();
    } catch {
      if (live()) { this.clearPending(true); this.status = this.t('本机保险库或此服暂不可用。','The local vault or server is unavailable.'); }
    } finally {
      user.fill(0); pass.fill(0); code.fill(0);
      if (live()) {
        this.pendingInput.forEach((value: Uint8Array) => value.fill(0));
        if (!this.needsMfa) this.clearPending(true);
        this.pendingInput = []; this.busy = false;
      }
    }
  }
  @Builder
  action(label:string, click:()=>void, enabled:boolean = true) {
    Button(label,{type:ButtonType.Normal}).height(44).borderRadius(4).backgroundColor($r('app.color.tint')).fontColor($r('app.color.signal')).enabled(enabled && !this.busy && this.visible).onClick(click)
  }
  build() {
    Column({space:12}) {
      Text(this.t('本服原生登录','Native sign-in')).fontSize(23).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
      Text(this.visible ? this.serverName : this.t('服务器','Server')).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
      if (this.visible) { Text(this.mount).fontSize(15).fontColor($r('app.color.muted')).copyOption(CopyOptions.InApp) }
      if (this.visible && showHttpWarning(this.mount,this.warnHttp)) { Text(this.t('HTTP 明文连接：密码、验证码和会话凭据不会加密传输。','Plaintext HTTP connection: passwords, verification codes and session credentials are sent without encryption.')).fontSize(14).fontColor($r('app.color.caution')) }
      if (this.visible) {
        Text(this.t('网页登录凭证同步不可用：此端没有合格的隔离网页分区。请完整手输用户名和密码；网页会话不能作为密码保存。','Web credential synchronization is unavailable: this host has no qualified isolated web partition. Enter your full username and password; a web session is not a password.')).fontSize(14).fontColor($r('app.color.muted'))
        if (this.account?.credentialsSaved === true) { Text(this.t('本服已保存完整账号凭证。启动自动登录可在本服设置中关闭。','Complete credentials are saved for this server. Disable startup sign-in in server settings.')).fontSize(14).fontColor($r('app.color.muted')) }
      }
      if (!this.visible) { Text(this.t('设备锁定或隐私窗口不可用。','The device is locked or the privacy window is unavailable.')).fontColor($r('app.color.muted')) }
      else if (!this.verified) {
        if (this.needsMfa) {
          TextInput({text:this.code,placeholder:this.backup ? this.t('恢复码','Backup code') : this.t('验证码','Authenticator code')})
            .type(InputType.Password).maxLength(128).copyOption(CopyOptions.None).enableAutoFill(false).enabled(!this.busy).onChange((v:string)=>{this.code=v;})
          Row({space:8}) {
            Checkbox().select(this.backup).enabled(!this.busy).onChange((v:boolean)=>{this.backup=v;})
            Text(this.t('使用恢复码','Use a backup code')).fontColor($r('app.color.ink'))
          }
        } else {
          TextInput({text:this.username,placeholder:this.t('用户名','Username')}).maxLength(128).enableAutoFill(false).enabled(!this.busy).onChange((v:string)=>{this.username=v;})
          TextInput({text:this.password,placeholder:this.t('密码','Password')}).type(InputType.Password).maxLength(4096).copyOption(CopyOptions.None).enableAutoFill(false).enabled(!this.busy).onChange((v:string)=>{this.password=v;})
        }
        Row({space:8}) {
          Checkbox().select(this.remember).enabled(!this.busy).onChange((v:boolean)=>{this.remember=v;})
          Text(this.t('在本机记住会话，不保存密码','Remember this session, not the password')).fontColor($r('app.color.ink')).layoutWeight(1)
        }
        Row({space:8}) {
          Checkbox().select(this.savePair).enabled(!this.busy && !this.needsMfa).onChange((v:boolean)=>{this.savePair=v;})
          Text(this.t('验证成功后在本机加密保存完整用户名和密码（默认下次启动自动登录，可在设置中关闭）','Save the complete username and password securely after verification (startup sign-in defaults on and can be disabled in settings)')).fontColor($r('app.color.ink')).layoutWeight(1)
        }
        Row({space:8}) {
          Checkbox().select(this.privateCache).enabled(!this.busy).onChange((v:boolean)=>{this.privateCache=v;})
          Text(this.t('解锁本服的加密缓存','Unlock encrypted storage for this server')).fontColor($r('app.color.ink')).layoutWeight(1)
        }
        this.action(this.needsMfa ? this.t('验证','Verify') : this.t('登录','Sign in'),()=>this.submit(this.needsMfa?'mfa':'sign'),this.needsMfa ? !!this.code.trim() : !!this.username.trim() && !!this.password)
        if (!this.needsMfa) { this.action(this.t('验证已保存的会话','Verify a saved session'),()=>this.submit('restore')) }
        else { this.action(this.t('取消验证并清除待保存凭证','Cancel verification and erase pending credentials'),()=>{ this.reset(); }) }
      }
      if (this.status) { Text(this.status).fontColor($r('app.color.muted')).fontSize(15) }
      if (this.verified) {
        this.action(this.t('打开只读阅读','Open reader'),()=>this.reader())
        this.action(this.t('将当前会话保存到保险库','Save this session to the vault'),()=>this.submit('save'))
        this.action(this.t('解锁本服缓存','Unlock server cache'),()=>this.submit('cache'))
      }
      if (this.visible) {
        this.action(this.t('忘记保存的会话','Forget saved session'),()=>this.submit('forget'))
        this.action(this.t('忘记保存的用户名和密码','Forget saved username and password'),()=>this.submit('forgetPair'))
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  private explain(rc:number): string {
    switch(rc) {
      case 1: return this.t('需要双重验证。','Two-step verification is required.');
      case 2: return this.t('此登录需要原页，当前没有合格的网页分区。','Sign-in requires the original site, which has no qualified storage partition.');
      case -1: return this.t('输入格式或长度无效。','Invalid input or length.');
      case -2: return this.t('连接已锁定、断开或过期。','Connection locked, disconnected or expired.');
      case -4: return this.t('身份验证未通过。','Credentials were not accepted.');
      case -5: return this.t('服务端限流，请稍后重试。','The server is rate-limiting sign-in. Try again later.');
      case -6: return this.t('已有会话或验证正在进行。','A session or verification is already active.');
      case -7: return this.t('本服已绑定另一身份或登录方式，须先显式退出。','Different identity or sign-in mode. Sign out first.');
      default: return this.t('不能安全完成验证，请检查网络和证书。','Verification unavailable. Check network and certificate.');
    }
  }
}
