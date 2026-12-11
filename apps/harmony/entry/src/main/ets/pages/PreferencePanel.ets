import { common } from '@kit.AbilityKit';
import { util } from '@kit.ArkTS';
import { Assets, NetworkSettings, Policy, ProxyConfig, ProxyCredentials, ProxyStatus, Scalar, Server, Setting,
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
  new Option('quietEnabled','设备勿扰时段','Use quiet hours'),new Option('quietStart','勿扰开始时间','Quiet hours start'),new Option('quietEnd','勿扰结束时间','Quiet hours end'),
  new Option('publicBudgetMiB','公共仓总限额（MiB）','Public store cap (MiB)'),new Option('privateBudgetMiB','私有仓总限额（MiB）','Private store cap (MiB)'),
  new Option('language','壳语言','App language',['system','zh-CN','en']),new Option('theme','壳外观','App appearance',['system','light','dark']),new Option('reduceMotion','减少动态效果','Reduce motion')];
const SERVICE: Option[] = [new Option('background','允许后台同步','Background sync'),new Option('autoFollowActive','自动跟踪活跃叙述者','Auto-follow active narrators'),
  new Option('status','状态与收件箱','Status and inbox'),new Option('messages','叙述者正文','Narrator messages'),
  new Option('chat','聊天','Chat'),new Option('git','Git 摘要','Git summary'),new Option('tasks','计划任务','Scheduled tasks'),new Option('review','知识审核','Knowledge review'),new Option('prefetch','资源预取','Resource prefetch'),
  new Option('notifyDone','完成提醒','Completion alerts'),new Option('notifyWaiting','等待提醒','Waiting alerts'),new Option('notifyChat','聊天提醒','Chat alerts'),new Option('notifyReview','审核提醒','Review alerts'),new Option('sound','提醒声音','Alert sound'),
  new Option('cacheMessages','允许缓存正文','Cache message text'),new Option('accelerate','前端资源加速偏好','Prefer frontend acceleration'),new Option('messageBudgetMiB','正文限额（MiB）','Messages cap (MiB)'),new Option('retentionDays','正文保留天数','Retention (days)'),
  new Option('offlineLeaseMinutes','离线可读分钟数','Offline lease (minutes)'),new Option('hotLimit','热会话上限','Active session limit'),new Option('activityLimit','状态会话上限','Activity limit'),new Option('gitLimit','固定工作区上限','Pinned workspace limit'),
  new Option('gitIntervalSeconds','Git 采样间隔（秒）','Git interval (seconds)'),new Option('taskIntervalSeconds','任务采样间隔（秒）','Task interval (seconds)')];

class PreferenceCategory {
  id: string;
  zh: string;
  en: string;
  hintZh: string;
  hintEn: string;
  keys: string[];
  device: boolean;
  constructor(id: string, zh: string, en: string, hintZh: string, hintEn: string, keys: string[], device: boolean = false) {
    this.id=id; this.zh=zh; this.en=en; this.hintZh=hintZh; this.hintEn=hintEn; this.keys=keys; this.device=device;
  }
}
const CATEGORIES: PreferenceCategory[] = [
  new PreferenceCategory('appearance','通用与外观','General and appearance','主题、语言、减少动效','Theme, language and reduced motion',['theme','language','reduceMotion'],true),
  new PreferenceCategory('connection','连接与代理','Connections and proxy','代理与启动时恢复','Proxy and startup',['restoreSelected'],true),
  new PreferenceCategory('sync','后台同步','Background sync','同步内容、设备限制与频率','Content, device conditions and frequency',['background','autoFollowActive','status','messages','chat','git','tasks','review','prefetch','pauseAll','unmeteredOnly','chargingOnly','respectPowerSaving','hotLimit','activityLimit','gitLimit','gitIntervalSeconds','taskIntervalSeconds']),
  new PreferenceCategory('notifications','通知与声音','Notifications and sound','事件提醒、声音与勿扰','Alerts, sound and quiet hours',['notifyDone','notifyWaiting','notifyChat','notifyReview','sound','quietEnabled','quietStart','quietEnd']),
  new PreferenceCategory('storage','存储与缓存','Storage and cache','公共资源、私有记录与保留期','Public assets, private records and retention',['accelerate','cacheMessages','publicBudgetMiB','privateBudgetMiB','messageBudgetMiB','retentionDays','offlineLeaseMinutes']),
  new PreferenceCategory('about','诊断与关于','Diagnostics and about','开源组件和第三方许可','Open-source components and third-party notices',[],true)
];
@Component
export struct PreferencePanel {
  @Prop @Watch('reload') serverId: string = '';
  @Prop serverName: string = '';
  @Prop @Watch('reload') profile: string = '';
  @Prop @Watch('reload') authEpoch: number = 0;
  @Prop @Watch('reload') selected: boolean = false;
  @Prop wide: boolean = false;
  @Link @Watch('changeCategory') category: string;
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
  @State private legacy: boolean | null = null;
  @State private confirmLegacy: boolean = false;
  private legacyOwner: Server | null = null;
  private generation: number = 0;
  private t(zh: string, en: string): string { return text(this.locale, zh, en); }
  aboutToAppear(): void { this.reload(); }
  aboutToDisappear(): void { this.generation++; this.clearProxyCredentialsDraft(); }
  private conceal(): void {
    this.confirmLegacy = false; this.legacy = null; this.legacyOwner = null;
    if (!this.reveal) this.clearProxyCredentialsDraft();
    else this.loadLegacy(this.generation);
  }
  private clearProxyCredentialsDraft(): void {
    this.proxyUsername = ''; this.proxyPassword = ''; this.removeProxyCredentials = false;
  }
  private reload(): void {
    const generation = ++this.generation;
    this.values = null; this.assets = null; this.editKey = ''; this.confirm = ''; this.license = ''; this.message = ''; this.busy = false;
    this.confirmLegacy = false; this.legacy = null; this.legacyOwner = null;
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
      await this.loadLegacy(gen);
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
  private legacyCurrent(gen: number, row?: Server): boolean {
    return gen === this.generation && !!this.serverId && this.selected && this.reveal && AppStorage.get<boolean>('nfPrivateVisible') === true &&
      (!row || (row.id === this.serverId && row.profile === this.profile && row.authEpoch === this.authEpoch && row.selected && !!row.userId && !row.cleanup));
  }
  private async loadLegacy(gen: number): Promise<void> {
    const core = host.core;
    if (!core || !this.legacyCurrent(gen)) return;
    this.legacy = null; this.legacyOwner = null;
    try {
      const current = (await core.list()).find(row => this.legacyCurrent(gen,row));
      if (!current || !this.legacyCurrent(gen,current) || host.core !== core) return;
      const status = await core.legacyConsent(current);
      if (status !== null && this.legacyCurrent(gen,current) && host.core === core) { this.legacy = status; this.legacyOwner = current; }
    } catch { /* No verified legacy permission to expose. */ }
  }
  private updateLegacy(allow: boolean): void {
    const core = host.core, row = this.legacyOwner, gen = this.generation;
    if (!core || !row || !this.legacyCurrent(gen,row) || this.legacy === null || this.legacy === allow || (allow && !this.confirmLegacy)) return;
    this.confirmLegacy = false;
    this.run(() => core.setLegacyConsent(row,allow,() => this.legacyCurrent(gen,row) && host.core === core));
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
  private timeKey(key: string): boolean { return key === 'quietStart' || key === 'quietEnd'; }
  private label(value: Scalar, key: string = ''): string {
    if (value === true) return this.t('开启','On');
    if (value === false) return this.t('关闭','Off');
    if (this.timeKey(key) && typeof value === 'number') {
      return String(Math.floor(value / 60)).padStart(2,'0') + ':' + String(value % 60).padStart(2,'0');
    }
    if (value === 'system') return this.t('跟随系统','Follow system');
    if (value === 'light') return this.t('浅色','Light');
    if (value === 'dark') return this.t('深色','Dark');
    if (value === 'zh-CN') return '简体中文';
    if (value === 'en') return 'English';
    return String(value);
  }
  private source(setting: Setting): string {
    if (this.serverId) return setting.override === null ? this.t('继承本机','Inherited from this device') : this.t('本服自定义','Server override');
    return setting.source === 'global' ? this.t('本机自定义','Device override') : this.t('内置默认','Built-in');
  }
  private changeCategory(): void { this.editKey=''; this.input=''; this.confirm=''; this.confirmLegacy = false; }
  private groups(): PreferenceCategory[] { return CATEGORIES.filter((group: PreferenceCategory) => !this.serverId || !group.device); }
  private activeGroup(): PreferenceCategory | undefined {
    const groups = this.groups();
    return groups.find((group: PreferenceCategory) => group.id === this.category) || (this.wide ? groups[0] : undefined);
  }
  private options(group: PreferenceCategory): Option[] {
    const known = this.serverId ? SERVICE : GENERAL.concat(SERVICE);
    const result: Option[] = [];
    for (const key of group.keys) {
      const option = known.find((entry: Option) => entry.key === key);
      if (option) result.push(option);
    }
    return result;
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
    const input = this.input.trim();
    if (this.timeKey(key)) {
      if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(input)) { this.message=this.t('请输入 24 小时制时间，例如 22:30。','Enter a 24-hour time, for example 22:30.'); return; }
      this.update(key,Number(input.slice(0,2))*60+Number(input.slice(3))); return;
    }
    const n = Number(input);
    if (!/^\d+$/.test(input) || !Number.isSafeInteger(n)) { this.message = this.t('请输入有效的非负整数。','Enter a nonnegative whole number.'); return; }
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
          Text(this.source(setting) + '  /  ' + this.label(setting.value,opt.key) + (setting.active === false && setting.value === true ? this.t('（当前暂停）',' (paused)') : '')).fontSize(13).fontColor($r('app.color.muted'))
          if (this.serverId && setting.parentValue !== undefined) {
            Text(this.t('本机默认：','Device default: ') + this.label(setting.parentValue,opt.key)).fontSize(12).fontColor($r('app.color.muted'))
          }
          if (opt.key === 'background') {
            Text(this.t('允许不等于已经在同步。','Permission does not mean syncing has started.')).fontSize(12).fontColor($r('app.color.muted'))
          }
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
          Select(opt.choices.map((v: string): SelectOption => ({ value: this.label(v,opt.key) }))).value(this.label(setting.value,opt.key)).enabled(!this.busy)
            .onSelect((i: number) => this.update(opt.key,opt.choices[i]))
        } else {
          this.small(this.t('修改','Edit'), () => { this.editKey = opt.key; this.input = this.label(setting.value,opt.key); })
        }
      }.width('100%')
      if (this.editKey === opt.key) {
        TextInput({ text: this.input, placeholder: this.timeKey(opt.key) ? '22:30' : '' }).type(this.timeKey(opt.key) ? InputType.Normal : InputType.Number)
          .maxLength(this.timeKey(opt.key) ? 5 : 12).accessibilityText(this.t(opt.zh,opt.en)).onChange((v: string) => { this.input = v; })
        Row({ space: 8 }) {
          this.small(this.t('保存','Save'),() => this.numbers(opt.key))
          if (this.serverId) { this.small(this.t('恢复继承','Inherit'),() => this.update(opt.key,null)) }
          this.small(this.t('取消','Cancel'), () => { this.editKey = ''; })
        }
      }
      Divider().color($r('app.color.rule'))
    }.width('100%').alignItems(HorizontalAlign.Start).padding({ top: 6, bottom: 6 })
  }
  @Builder
  directory(compact: boolean) {
    Column({space:8}) {
      Text(this.t('设置分类','Settings categories')).fontSize(14).fontWeight(FontWeight.Medium).fontColor($r('app.color.muted'))
      ForEach(this.groups(),(group: PreferenceCategory) => {
        Button({ type: ButtonType.Normal }) {
          Row({space:8}) {
            Column({space:3}) {
              Text(this.t(group.zh,group.en)).fontSize(15).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink')).width('100%')
              if (!compact) { Text(this.t(group.hintZh,group.hintEn)).fontSize(12).fontColor($r('app.color.muted')).width('100%') }
            }.layoutWeight(1).alignItems(HorizontalAlign.Start)
            Text('›').fontSize(18).fontColor($r('app.color.signal'))
          }.width('100%').padding({left:12,right:11,top:8,bottom:8})
        }.width('100%').constraintSize({minHeight:48}).borderRadius(8).enabled(!this.busy)
          .backgroundColor(this.activeGroup()?.id === group.id ? $r('app.color.tint') : $r('app.color.surface'))
          .onClick(() => { this.category=group.id; })
      },(group: PreferenceCategory): string => group.id)
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  @Builder
  clearControls() {
    if (this.confirm) {
      Text(this.confirm === 'assets' ? this.t('只清本服公共资源；不动登录、凭据和网站数据。','Clear this server’s public resources only. Site data and sign-in stay intact.') : (this.confirm === 'reader' ? this.t('只清本服私有阅读数据，不清登录或网站存储。','Clear this server’s private reader data only. Sign-in and site storage stay intact.') : this.t('移除本服所有策略覆盖；不影响账号与缓存。','Remove this server’s policy overrides; account and cache are kept.'))).fontColor($r('app.color.caution'))
      Row({ space: 8 }) {
        this.small(this.t('确认','Confirm'), () => { const core = host.core, p = this.values, id = this.serverId; if (core && p && id) this.run(() => this.confirm === 'assets' ? core.clearPublic(id) : (this.confirm === 'reader' ? core.clearReader(id) : core.reset(id,p.revision))); })
        this.small(this.t('取消','Cancel'), () => { this.confirm = ''; })
      }
    }
  }
  @Builder
  categoryDetail(group: PreferenceCategory) {
    Column({space:11}) {
      Text(this.t(group.zh,group.en)).fontSize(21).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink')).width('100%')
      Text(this.t(group.hintZh,group.hintEn)).fontSize(13).fontColor($r('app.color.muted')).width('100%')
      if (group.id === 'connection' && !this.serverId) { this.networkOptions() }
      if (group.id === 'sync') {
        Text(this.t('后台资格未获验证，后台任务暂停。','Background eligibility is unverified. Background work is paused.')).fontSize(14).fontColor($r('app.color.caution'))
        if (this.values && this.values.blockedReasons.length > 0) {
          Text(this.values.blockedReasons.map((v: string) => this.reason(v)).join(' / ')).fontSize(13).fontColor($r('app.color.muted'))
        }
        if (this.values?.settings['autoFollowActive']) {
          Text(this.t('自动跟踪只控制自动发现，不影响打开的阅读窗格或最近人工查看。','Auto-follow controls automatic discovery, not open readers or recent manual views.')).fontSize(14).fontColor($r('app.color.muted'))
        }
      }
      if (this.values) {
        ForEach(this.options(group),(opt: Option) => {
          if (this.values && this.values.settings[opt.key]) { this.option(opt,this.values.settings[opt.key]) }
        },(opt: Option):string => opt.key)
      } else if (!this.message && group.id !== 'about') {
        Text(this.t('正在读取设置…','Loading settings…')).fontSize(13).fontColor($r('app.color.muted'))
      }
      if (group.id === 'sync' && this.reveal && this.legacy !== null) {
        Text(this.t('旧版原生实时连接','Legacy native live connection')).fontSize(19).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
        if (this.legacy) {
          this.small(this.t('撤销许可','Revoke consent'),() => this.updateLegacy(false))
        } else if (this.confirmLegacy) {
          Text(this.t('旧版连接会在 WebSocket URL 中携带会话凭据；服务器或代理可能将其写入日志。仅为此已验证的服务器授权，与网页后台任务无关。',
            'This legacy connection puts a session credential in the WebSocket URL. Servers or proxies may write it to logs. Consent applies only to this verified server and does not enable web background tasks.')).fontColor($r('app.color.caution'))
          Row({ space:8 }) {
            this.small(this.t('我了解，允许','Allow'),() => this.updateLegacy(true))
            this.small(this.t('取消','Cancel'),() => { this.confirmLegacy = false; })
          }
        } else {
          this.small(this.t('允许旧版实时连接…','Allow legacy live connection…'),() => { this.confirmLegacy = true; })
        }
      }
      if (group.id === 'storage' && this.serverId && this.values) {
        Text(this.t('公共资源仓','Public resources')).fontSize(19).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
        Text(this.assets ? `${this.assets.items} / ${this.assets.bytes} B` : this.t('用量未知','Usage unknown')).fontColor($r('app.color.muted'))
        Text(this.t('未验证资源加速能力；网络响应仍由原站提供。','Resource acceleration is not verified. Responses still come from the original site.')).fontSize(14).fontColor($r('app.color.muted'))
        Flex({wrap:FlexWrap.Wrap}) {
          this.small(this.t('清公共资源','Clear public assets'),() => { this.confirm='assets'; })
          this.small(this.t('清私有消息','Clear private messages'),() => { this.confirm='reader'; })
          this.small(this.t('请求重建索引','Request rebuild'),() => { const c=host.core; if(c) this.run(() => c.rebuild(this.serverId)); })
        }
      }
      if (group.id === 'notifications' && !this.serverId) {
        Text(this.t('系统通知','System notifications')).fontSize(19).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
        Text(this.permission === 'enabled' ? this.t('已允许','Allowed') : (this.permission === 'disabled' ? this.t('未允许','Not allowed') : this.t('权限状态未知','Permission unknown'))).fontColor($r('app.color.muted'))
        this.small(this.t('请求系统许可','Request permission'),() => { this.run(async () => { await requestNotificationPermission(this.ctx()); await host.recheck(); }); })
      }
      if (group.id === 'about' && !this.serverId) {
        Text('NarraFork Connector').fontSize(17).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
        this.small(this.t('第三方许可','Third-party notices'),() => this.licenseText())
        if (this.license) { Text(this.license).fontSize(13).fontColor($r('app.color.ink')).copyOption(CopyOptions.InApp) }
      }
      if (this.serverId && this.values) {
        this.small(this.t('重置本服覆盖','Reset overrides'),() => { this.confirm='reset'; })
        this.clearControls()
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
  build() {
    Column({space:12}) {
      Text(this.t('设置','Settings')).fontSize(23).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
      Text(this.serverId ? this.t(`仅此服务器：${this.serverName}`,`This server only: ${this.serverName}`) : this.t('本机默认值 · 不修改原站设置','Device defaults · Does not change original site settings'))
        .fontSize(14).padding(10).borderRadius(8).width('100%').backgroundColor($r('app.color.tint')).fontColor($r('app.color.ink'))
      if (this.message) { Text(this.message).fontColor($r('app.color.caution')) }
      if (this.wide) {
        Row({space:18}) {
          Column() { this.directory(true) }.width(214)
          Column() {
            if (this.activeGroup()) { this.categoryDetail(this.activeGroup()!) }
          }.layoutWeight(1)
        }.alignItems(VerticalAlign.Top).width('100%')
      } else if (this.activeGroup()) {
        this.small(this.t('返回分类','Back to categories'),() => { this.category=''; })
        this.categoryDetail(this.activeGroup()!)
      } else { this.directory(false) }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
}
