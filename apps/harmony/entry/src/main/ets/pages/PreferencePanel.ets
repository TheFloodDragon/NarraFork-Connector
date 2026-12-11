import { common } from '@kit.AbilityKit';
import { util } from '@kit.ArkTS';
import { Assets, NetworkSettings, Policy, ProxyConfig, ProxyCredentials, ProxyStatus, Scalar, Setting,
  proxyCredentialInput, proxyInput } from '../host/Connector';
import { host } from '../host/SessionHost';
import { applyAppearance, text } from '../host/Appearance';
import { notificationPermission, requestNotificationPermission } from '../platform/NativePlatform';

class Option {
  key: string; zh: string; en: string; choices: string[];
  constructor(key: string, zh: string, en: string, choices: string[] = []) { this.key = key; this.zh = zh; this.en = en; this.choices = choices; }
}
const GENERAL: Option[] = [new Option('restoreSelected','启动时恢复所选服务器','Restore selected servers'),new Option('pauseAll','暂停全部后台任务','Pause all background work'),
  new Option('unmeteredOnly','仅非计量网络','Unmetered networks only'),new Option('chargingOnly','仅充电时','Only while charging'),new Option('respectPowerSaving','遵从省电模式','Respect power saving'),
  new Option('quietEnabled','设备勿扰时段','Use quiet hours'),new Option('quietStart','勿扰开始（自午夜起的分钟）','Quiet start (minutes from midnight)'),new Option('quietEnd','勿扰结束（自午夜起的分钟）','Quiet end (minutes from midnight)'),
  new Option('publicBudgetMiB','公共仓总限额（MiB）','Public store cap (MiB)'),new Option('privateBudgetMiB','私有仓总限额（MiB）','Private store cap (MiB)'),
  new Option('language','壳语言','App language',['system','zh-CN','en']),new Option('theme','壳外观','App appearance',['system','light','dark']),new Option('reduceMotion','减少动态效果','Reduce motion')];
const SERVICE: Option[] = [new Option('background','允许后台同步','Background sync'),new Option('status','状态与收件箱','Status and inbox'),new Option('messages','叙述者正文','Narrator messages'),
  new Option('chat','聊天','Chat'),new Option('git','Git 摘要','Git summary'),new Option('tasks','计划任务','Scheduled tasks'),new Option('review','知识审核','Knowledge review'),new Option('prefetch','资源预取','Resource prefetch'),
  new Option('notifyDone','完成提醒','Completion alerts'),new Option('notifyWaiting','等待提醒','Waiting alerts'),new Option('notifyChat','聊天提醒','Chat alerts'),new Option('notifyReview','审核提醒','Review alerts'),new Option('sound','提醒声音','Alert sound'),
  new Option('cacheMessages','允许缓存正文','Cache message text'),new Option('accelerate','前端资源加速偏好','Prefer frontend acceleration'),new Option('messageBudgetMiB','正文限额（MiB）','Messages cap (MiB)'),new Option('retentionDays','正文保留天数','Retention (days)'),
  new Option('offlineLeaseMinutes','离线可读分钟数','Offline lease (minutes)'),new Option('hotLimit','热会话上限','Active session limit'),new Option('activityLimit','状态会话上限','Activity limit'),new Option('gitLimit','固定工作区上限','Pinned workspace limit'),
  new Option('gitIntervalSeconds','Git 采样间隔（秒）','Git interval (seconds)'),new Option('taskIntervalSeconds','任务采样间隔（秒）','Task interval (seconds)')];

@Component
export struct PreferencePanel {
  @Prop @Watch('reload') serverId: string = '';
  @StorageLink('nfLocale') locale: string = 'system';
  @StorageLink('nfPrivateVisible') @Watch('conceal') private reveal: boolean = false;
  @State private values: Policy | null = null;
  @State private assets: Assets | null = null;
  @State private permission: string = 'unavailable';
  @State private message: string = '';
  @State private busy: boolean = false;
  @State private editKey: string = '';
  @State private input: string = '';
  @State private confirm: string = '';
  @State private license: string = '';
  @State private network: NetworkSettings | null = null;
  @State private proxyMode: string = 'direct';
  @State private proxyHost: string = '';
  @State private proxyPort: string = '';
  @State private proxyUsername: string = '';
  @State private proxyPassword: string = '';
  @State private removeProxyCredentials: boolean = false;
  @State private networkMessage: string = '';
  private generation: number = 0;
  private t(zh: string, en: string): string { return text(this.locale, zh, en); }
  aboutToAppear(): void { this.reload(); }
  aboutToDisappear(): void { this.generation++; this.clearProxyCredentialsDraft(); }
  private conceal(): void { if (!this.reveal) this.clearProxyCredentialsDraft(); }
  private clearProxyCredentialsDraft(): void {
    this.proxyUsername = ''; this.proxyPassword = ''; this.removeProxyCredentials = false;
  }
  private reload(): void {
    const generation = ++this.generation;
    this.values = null; this.assets = null; this.editKey = ''; this.confirm = ''; this.license = ''; this.message = ''; this.busy = false;
    this.network = null; this.proxyMode = 'direct'; this.proxyHost = ''; this.proxyPort = ''; this.networkMessage = '';
    this.clearProxyCredentialsDraft();
    this.load(generation).catch(() => { if (generation === this.generation) this.message = this.t('设置暂不可用。','Settings are unavailable.'); });
  }
  private async load(gen: number): Promise<void> {
    const core = host.core; if (!core) return;
    const policy = await core.policy(this.serverId);
    if (gen !== this.generation) return;
    this.values = policy;
    if (this.serverId) {
      try { const usage = await core.usage(this.serverId); if (gen === this.generation) this.assets = usage; } catch {}
    } else {
      // Policy/permission refreshes must not replace an unsaved proxy draft.
      if (!this.network) {
        try { await this.loadNetwork(gen); }
        catch { if (gen === this.generation) this.networkMessage = this.t('连接设置暂不可用，请重试读取。','Connection settings are unavailable. Retry loading them.'); }
      }
      if (gen !== this.generation) return;
      const perm = await notificationPermission(); if (gen === this.generation) this.permission = perm;
    }
  }
  private setProxyDraft(proxy: ProxyConfig): void {
    this.proxyMode = proxy.mode; this.proxyHost = proxy.host || ''; this.proxyPort = proxy.port === undefined ? '' : String(proxy.port);
    this.clearProxyCredentialsDraft();
  }
  private async loadNetwork(gen: number): Promise<void> {
    const core = host.core; if (!core || this.serverId) return;
    const network = await core.network();
    if (gen !== this.generation || this.network) return;
    this.network = network; this.setProxyDraft(network.proxy); this.networkMessage = '';
  }
  private saveNetwork(): void {
    const core = host.core; if (!core || !this.network || this.serverId || this.busy) return;
    let proxy: ProxyConfig;
    try { proxy = proxyInput(this.proxyMode,this.proxyHost,this.proxyPort); }
    catch { this.networkMessage = this.t('请输入不带协议、账号或路径的代理主机，以及 1–65535 的整数端口。','Enter a proxy host without a scheme, credentials or path, and a whole-number port from 1 to 65535.'); return; }
    let credentials: ProxyCredentials | null | undefined;
    if (proxy.mode !== 'direct') {
      if (this.removeProxyCredentials) credentials = null;
      else if (this.proxyUsername || this.proxyPassword) {
        try { credentials = proxyCredentialInput(proxy.mode, this.proxyUsername, this.proxyPassword); }
        catch {
          this.networkMessage = this.t('请同时填写有效的用户名和密码，每项 1–255 个 UTF-8 字节。HTTP 代理用户名不能包含冒号。',
            'Enter both a valid username and password, each 1–255 UTF-8 bytes. An HTTP proxy username cannot contain a colon.');
          return;
        }
      }
    }
    const gen = this.generation; this.busy = true; this.networkMessage = '';
    this.clearProxyCredentialsDraft();
    core.setNetwork(proxy, credentials).then((network: NetworkSettings) => {
      if (gen !== this.generation) return;
      this.network = network; this.setProxyDraft(network.proxy);
    }).catch((err: Error) => {
      if (gen !== this.generation) return;
      this.networkMessage = err.message === 'proxyCredentialsUnavailable' ?
        this.t('无法访问设备的凭证存储。请解锁设备并重新启动应用后再试。','The device credential store is unavailable. Unlock the device and restart the app before trying again.') :
        this.t('无法保存代理设置。请检查主机、端口和凭证后重试。','Could not save proxy settings. Check the host, port and credentials, then try again.');
    }).finally(() => { if (gen === this.generation) this.busy = false; });
  }
  private proxyLabel(proxy: ProxyStatus): string {
    if (proxy.mode === 'direct') return this.t('直连','Direct');
    const hostname = proxy.host || '';
    return (proxy.mode === 'http' ? 'HTTP' : 'SOCKS5') + ' ' + (hostname.includes(':') ? '[' + hostname + ']' : hostname) +
      ':' + String(proxy.port) + (proxy.hasCredentials ? this.t('（已配置认证）',' (authentication configured)') : '');
  }
  private ctx(): common.UIAbilityContext { return this.getUIContext().getHostContext() as common.UIAbilityContext; }
  private run(job: () => Promise<void>): void {
    if (this.busy) return;
    this.busy = true; const gen = this.generation;
    job().then(async () => {
      if (gen !== this.generation) return;
      this.editKey = ''; this.confirm = ''; this.message = ''; await this.load(gen);
      if (!this.serverId && this.values && gen === this.generation) applyAppearance(this.values, this.ctx());
    }).catch(async () => {
      if (gen !== this.generation) return;
      try { await this.load(gen); } catch {}
      if (gen === this.generation) this.message = this.t('未保存。请检查范围、数值和当前版本。','Not saved. Check the scope, range and current value.');
    }).finally(() => { if (gen === this.generation) this.busy = false; });
  }
  private update(key: string, value: Scalar | null): void {
    const core = host.core, values = this.values;
    if (core && values) this.run(() => core.setting(this.serverId, values.revision, key, value));
  }
  private label(value: Scalar): string {
    if (value === true) return this.t('开','On'); if (value === false) return this.t('关','Off'); return String(value);
  }
  private source(setting: Setting): string {
    if (setting.source === 'server') return this.t('本服覆盖','Server override');
    return setting.source === 'global' ? this.t('本机全局','Device setting') : this.t('内置默认','Built-in');
  }
  private reason(code: string): string {
    switch (code) {
      case 'notSelected': return this.t('未选择此服','Not selected'); case 'backgroundOff': return this.t('后台总开关关闭','Background off');
      case 'pausedAll': return this.t('已暂停全部','All work paused'); case 'locked': return this.t('设备已锁定','Device locked');
      case 'offline': return this.t('离线','Offline'); case 'ineligible': return this.t('无后台资格','Background ineligible');
      case 'metered': return this.t('计量网络','Metered network'); case 'notCharging': return this.t('未充电','Not charging');
      case 'powerSaving': return this.t('省电模式','Power saving'); case 'identityUnverified': return this.t('身份未验证','Identity unverified');
      case 'globalCeiling': return this.t('受全局上限限制','Limited by the global cap'); default: return this.t('受设备约束','Device restriction');
    }
  }
  private numbers(key: string): void {
    const n = Number(this.input);
    if (!/^\d+$/.test(this.input) || !Number.isSafeInteger(n)) { this.message = this.t('请输入有效的非负整数。','Enter a nonnegative whole number.'); return; }
    this.update(key,n);
  }
  private licenseText(): void {
    const gen = this.generation;
    this.ctx().resourceManager.getRawFileContent('THIRD-PARTY-NOTICES.txt').then(data => {
      if (gen !== this.generation) return;
      if (data.length > 8 * 1024 * 1024) { this.message = this.t('许可文件过大，无法在此显示。','The notices are too large to display.'); return; }
      this.license = util.TextDecoder.create('utf-8').decodeToString(data);
    }).catch(() => { if (gen === this.generation) this.message = this.t('此构建未包含许可清单，不可发布。','Notices missing from this build; it cannot ship.'); });
  }
  @Builder
  small(label: string, click: () => void) {
    Button(label,{ type: ButtonType.Normal }).height(40).borderRadius(4).fontSize(14).backgroundColor($r('app.color.tint')).fontColor($r('app.color.signal')).enabled(!this.busy).onClick(click)
  }
  @Builder
  networkOptions() {
    Column({ space: 8 }) {
      Text(this.t('连接代理','Connection proxy')).fontSize(19).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
      Text(this.t('用于本应用的原生连接。HTTP 和 SOCKS5 可选账号密码认证。','Used by native connections. HTTP and SOCKS5 support optional username and password authentication.')).fontSize(14).fontColor($r('app.color.muted'))
      if (this.network) {
        Text(this.t('当前生效：','Active now: ') + this.proxyLabel(this.network.activeProxy)).fontSize(14).fontColor($r('app.color.ink'))
        Text(this.t('已保存：','Saved: ') + this.proxyLabel(this.network.proxy)).fontSize(14).fontColor($r('app.color.muted'))
        Text(this.network.restartRequired ? this.t('已保存的配置将在完全退出并重新启动应用后生效。','The saved configuration takes effect after fully quitting and restarting the app.') : this.t('已保存的配置正在使用。后续修改在下次启动应用时生效。','The saved configuration is active. Further changes take effect on the next app launch.'))
          .fontSize(14).fontColor(this.network.restartRequired ? $r('app.color.caution') : $r('app.color.muted'))
        Text(this.t('代理模式','Proxy mode')).fontSize(14).fontColor($r('app.color.ink'))
        Select([{ value: this.t('直连','Direct') },{ value: 'HTTP' },{ value: 'SOCKS5' }])
          .selected(this.proxyMode === 'direct' ? 0 : (this.proxyMode === 'http' ? 1 : 2)).enabled(!this.busy).accessibilityText(this.t('代理模式','Proxy mode'))
          .onSelect((i: number) => {
            this.proxyMode = i === 0 ? 'direct' : (i === 1 ? 'http' : 'socks5');
            if (this.proxyMode === 'direct') this.clearProxyCredentialsDraft();
            this.networkMessage = '';
          })
        if (this.proxyMode !== 'direct') {
          Text(this.t('代理主机','Proxy host')).fontSize(14).fontColor($r('app.color.ink'))
          TextInput({ text: this.proxyHost, placeholder: 'proxy.example / 127.0.0.1 / ::1' }).maxLength(1024).enabled(!this.busy)
            .accessibilityText(this.t('代理主机','Proxy host')).onChange((v: string) => { this.proxyHost = v; this.networkMessage = ''; })
          Text(this.t('端口（1–65535）','Port (1–65535)')).fontSize(14).fontColor($r('app.color.ink'))
          TextInput({ text: this.proxyPort, placeholder: '8080' }).type(InputType.Number).maxLength(5).enabled(!this.busy)
            .accessibilityText(this.t('代理端口','Proxy port')).onChange((v: string) => { this.proxyPort = v; this.networkMessage = ''; })
          Text(this.t('代理用户名（可选）','Proxy username (optional)')).fontSize(14).fontColor($r('app.color.ink'))
          TextInput({ text: this.proxyUsername }).maxLength(255).copyOption(CopyOptions.None).enableAutoFill(false)
            .enabled(!this.busy && !this.removeProxyCredentials).accessibilityText(this.t('代理用户名','Proxy username'))
            .onChange((v: string) => { this.proxyUsername = v; this.networkMessage = ''; })
          Text(this.t('代理密码（可选）','Proxy password (optional)')).fontSize(14).fontColor($r('app.color.ink'))
          TextInput({ text: this.proxyPassword }).type(InputType.Password).maxLength(255).copyOption(CopyOptions.None).enableAutoFill(false)
            .enabled(!this.busy && !this.removeProxyCredentials).accessibilityText(this.t('代理密码','Proxy password'))
            .onChange((v: string) => { this.proxyPassword = v; this.networkMessage = ''; })
          if (this.network.proxy.hasCredentials) {
            Text(this.t('保留相同代理时，两项留空即可继续使用已保存的凭证。','Leave both fields blank to keep the saved credentials for this proxy.'))
              .fontSize(14).fontColor($r('app.color.muted'))
            Row({ space: 10 }) {
              Text(this.t('移除已保存的凭证','Remove saved credentials')).fontSize(14).fontColor($r('app.color.ink')).layoutWeight(1)
              Toggle({ type: ToggleType.Switch, isOn: this.removeProxyCredentials }).enabled(!this.busy)
                .accessibilityText(this.t('移除已保存的凭证','Remove saved credentials'))
                .onChange((on: boolean) => {
                  if (on) { this.proxyUsername = ''; this.proxyPassword = ''; }
                  this.removeProxyCredentials = on; this.networkMessage = '';
                })
            }.width('100%')
          }
        }
        this.small(this.t('保存代理设置','Save proxy settings'),() => this.saveNetwork())
      } else if (!this.networkMessage) {
        Text(this.t('正在读取连接设置…','Loading connection settings…')).fontSize(14).fontColor($r('app.color.muted'))
      }
      if (this.networkMessage) {
        Text(this.networkMessage).fontSize(14).fontColor($r('app.color.caution'))
        if (!this.network) { this.small(this.t('重试读取','Retry loading'),() => this.run(() => this.loadNetwork(this.generation))) }
      }
      Divider().color($r('app.color.rule')).margin({ top: 4 })
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  @Builder
  option(opt: Option, setting: Setting) {
    Column({ space: 5 }) {
      Row({ space: 10 }) {
        Column({ space: 3 }) {
          Text(this.t(opt.zh,opt.en)).fontSize(16).fontColor($r('app.color.ink'))
          Text(this.source(setting) + '  /  ' + this.label(setting.value) + (setting.active === false && setting.value === true ? this.t('（当前暂停）',' (paused)') : '')).fontSize(13).fontColor($r('app.color.muted'))
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        if (typeof setting.value === 'boolean') {
          if (this.serverId) {
            Select([{ value: this.t('继承','Inherit') },{ value: this.t('开启','On') },{ value: this.t('关闭','Off') }])
              .selected(setting.override === null ? 0 : (setting.override === true ? 1 : 2)).enabled(!this.busy)
              .onSelect((i: number) => this.update(opt.key, i === 0 ? null : i === 1))
          } else {
            Toggle({ type: ToggleType.Switch, isOn: setting.value === true }).enabled(!this.busy)
              .accessibilityText(this.t(opt.zh,opt.en)).onChange((on: boolean) => { if (on !== setting.value) this.update(opt.key,on); })
          }
        } else if (opt.choices.length) {
          Select(opt.choices.map((v: string): SelectOption => ({ value: v }))).value(String(setting.value)).enabled(!this.busy)
            .onSelect((i: number) => this.update(opt.key,opt.choices[i]))
        } else {
          this.small(this.t('修改','Edit'), () => { this.editKey = opt.key; this.input = String(setting.value); })
        }
      }.width('100%')
      if (this.editKey === opt.key) {
        TextInput({ text: this.input }).type(InputType.Number).maxLength(12).accessibilityText(this.t(opt.zh,opt.en)).onChange((v: string) => { this.input = v; })
        Row({ space: 8 }) {
          this.small(this.t('保存','Save'),() => this.numbers(opt.key))
          if (this.serverId) { this.small(this.t('恢复继承','Inherit'),() => this.update(opt.key,null)) }
          this.small(this.t('取消','Cancel'), () => { this.editKey = ''; })
        }
      }
      Divider().color($r('app.color.rule'))
    }.width('100%').alignItems(HorizontalAlign.Start).padding({ top: 6, bottom: 6 })
  }
  build() {
    Column({ space: 12 }) {
      Text(this.serverId ? this.t('此服务器的设置','Server settings') : this.t('本机全局设置','Device settings')).fontSize(23).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
      Text(this.t('后台资格未获验证，后台任务暂停。','Background eligibility is unverified. Background work is paused.')).fontSize(14).fontColor($r('app.color.caution'))
      if (this.message) { Text(this.message).fontColor($r('app.color.caution')) }
      if (this.values) {
        if (this.values.blockedReasons.length > 0) {
          Text(this.values.blockedReasons.map((v: string): string => this.reason(v)).join(' / ')).fontColor($r('app.color.muted')).fontSize(13)
        }
        if (!this.serverId) { this.networkOptions() }
        ForEach(this.serverId ? SERVICE : GENERAL.concat(SERVICE), (opt: Option) => {
          if (this.values && this.values.settings[opt.key]) { this.option(opt,this.values.settings[opt.key]) }
        }, (opt: Option): string => opt.key)
        if (this.serverId) {
          Text(this.t('公共资源仓','Public resources')).fontWeight(FontWeight.Medium).fontSize(19).fontColor($r('app.color.ink'))
          Text(this.assets ? `${this.assets.items} / ${this.assets.bytes} B` : this.t('用量未知','Usage unknown')).fontColor($r('app.color.muted'))
          Text(this.t('没有服务工作线程归属及加速证据，未替换网络响应。','Responses are not replaced: worker ownership and performance remain unverified.')).fontSize(14).fontColor($r('app.color.muted'))
          Flex({ wrap: FlexWrap.Wrap }) {
            this.small(this.t('清公共资源','Clear public assets'), () => { this.confirm = 'assets'; })
            this.small(this.t('清私有消息','Clear private messages'), () => { this.confirm = 'reader'; })
            this.small(this.t('请求重建索引','Request rebuild'), () => { const c = host.core; if (c) this.run(() => c.rebuild(this.serverId)); })
            this.small(this.t('重置本服覆盖','Reset overrides'), () => { this.confirm = 'reset'; })
          }
        } else {
          Text(this.t('系统通知','System notifications')).fontSize(19).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
          Text(this.permission === 'enabled' ? this.t('已允许','Allowed') : (this.permission === 'disabled' ? this.t('未允许','Not allowed') : this.t('权限状态未知','Permission unknown'))).fontColor($r('app.color.muted'))
          this.small(this.t('请求系统许可','Request permission'), () => { this.run(async () => { await requestNotificationPermission(this.ctx()); await host.recheck(); }); })
          this.small(this.t('第三方许可','Third-party notices'), () => this.licenseText())
          if (this.license) { Text(this.license).fontSize(13).fontColor($r('app.color.ink')).copyOption(CopyOptions.InApp) }
        }
      }
      if (this.confirm) {
        Text(this.confirm === 'assets' ? this.t('只清本服公共资源；不动登录、凭据和网站数据。','Clear this server’s public resources only. Site data and sign-in stay intact.') : (this.confirm === 'reader' ? this.t('只清本服私有阅读数据，不清登录或网站存储。','Clear this server’s private reader data only. Sign-in and site storage stay intact.') : this.t('移除本服所有策略覆盖；不影响账号与缓存。','Remove this server’s policy overrides; account and cache are kept.'))).fontColor($r('app.color.caution'))
        Row({ space: 8 }) {
          this.small(this.t('确认','Confirm'), () => { const core = host.core, p = this.values, id = this.serverId; if (core && p) this.run(() => this.confirm === 'assets' ? core.clearPublic(id) : (this.confirm === 'reader' ? core.clearReader(id) : core.reset(id,p.revision))); })
          this.small(this.t('取消','Cancel'), () => { this.confirm = ''; })
        }
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
}
