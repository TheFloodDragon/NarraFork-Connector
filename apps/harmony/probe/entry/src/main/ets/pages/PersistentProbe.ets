import { common } from '@kit.AbilityKit';
import { process, util } from '@kit.ArkTS';
import { preferences } from '@kit.ArkData';
import { deviceInfo } from '@kit.BasicServicesKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { Journal, nextPhase, observation, pathFor, PROBE_BUNDLE, PROBE_ORIGIN, ProbeReceipt, validTag } from '../probe/PersistentProtocol';
import { PersistentWindow, WindowReading } from '../probe/PersistentWindow';

function tag(): string { return util.generateRandomUUID(false).replace(/-/g, '').toLowerCase(); }
const BOOT: string = tag();
const TITLES: Map<string, string> = new Map<string, string>([
  ['seed', '写入五项标记并关窗'], ['warm', '重开最后一个窗口'], ['cold', '冷启动后读回'],
  ['empty', '确认新分身五项均为空'], ['preserve', '确认原应用五项仍在']
]);

function codeOf(error: Error): string {
  return /^(BLOCKED|FAIL)_[A-Z_]{1,64}$/.test(error.message) ? error.message : 'BLOCKED_RUNTIME';
}

@Entry
@Component
struct PersistentProbe {
  @State private index: number = -1;
  @State private run: string = '';
  @State private busy: boolean = true;
  @State private mounted: boolean = false;
  @State private status: string = '正在读取本地批次';
  @State private phase: string = '';
  @State private rows: ProbeReceipt[] = [];
  @State private afterRemoval: boolean = false;
  private oldRun: string = '';
  private sandbox: string = '';
  private locked: boolean = false;
  private freshSandbox: boolean = false;
  private active: boolean = false;
  private setup: number = 0;
  private prefs?: preferences.Preferences;
  private frame?: PersistentWindow;

  aboutToAppear(): void { this.active = true; this.initialize(++this.setup); }
  aboutToDisappear(): void { this.active = false; this.setup++; this.releaseOnLeave(); }
  onPageHide(): void { if (this.busy && this.frame) this.releaseOnLeave(); }

  private releaseOnLeave(): void {
    if (this.frame) this.frame.stop();
    this.mounted = false;
  }

  private async initialize(generation: number): Promise<void> {
    try {
      const ctx = this.getUIContext().getHostContext() as common.UIAbilityContext;
      if (!ctx || ctx.abilityInfo.bundleName !== PROBE_BUNDLE) throw new Error('BLOCKED_PACKAGE');
      if (deviceInfo.sdkApiVersion !== 26) throw new Error('BLOCKED_SDK_TARGET');
      const index = ctx.applicationInfo.appIndex;
      if (index !== 0 && index !== 1) throw new Error('BLOCKED_APP_INDEX');
      const prefs = await preferences.getPreferences(ctx, 'nf_clone_diagnostic_v1');
      const sandbox = await prefs.get('sandbox', '');
      const saved = await prefs.get('journal', '');
      if (typeof sandbox !== 'string' || typeof saved !== 'string' || saved.length > 12000 ||
        (sandbox !== '' && !validTag(sandbox)) || (sandbox === '' && saved !== '')) throw new Error('BLOCKED_JOURNAL');
      const fresh = sandbox === '';
      const marker = fresh ? tag() : sandbox;
      if (fresh) { await prefs.put('sandbox', marker); await prefs.flush(); }
      if (!this.active || generation !== this.setup) return;
      this.freshSandbox = fresh;
      this.sandbox = marker;
      this.prefs = prefs;
      this.index = index;
      if (saved !== '') {
        const j = JSON.parse(saved) as Journal;
        if (!j || !validTag(j.run) || !Array.isArray(j.rows) || j.rows.length > 4 || typeof j.inFlight !== 'boolean' ||
          !j.rows.every((r: ProbeReceipt) => r.run === j.run && r.sandbox === marker && r.index === index && r.detached === true)) {
          throw new Error('BLOCKED_JOURNAL');
        }
        this.run = j.run;
        this.oldRun = j.run;
        this.rows = j.rows;
        if (j.inFlight) throw new Error('BLOCKED_INTERRUPTED_BATCH');
      }
      this.phase = nextPhase(index, this.rows, this.afterRemoval);
      this.status = this.phase === '' ? '本沙箱的步骤已记录' : '未打开网页';
    } catch (e) { this.locked = true; this.status = codeOf(e as Error); }
    finally { if (this.active && generation === this.setup) this.busy = false; }
  }

  private async save(inFlight: boolean, rows: ProbeReceipt[]): Promise<void> {
    const prefs = this.prefs;
    if (!prefs) throw new Error('BLOCKED_JOURNAL');
    const journal: Journal = { run: this.run, inFlight: inFlight, rows: rows };
    await prefs.put('journal', JSON.stringify(journal));
    await prefs.flush();
  }

  private async step(): Promise<void> {
    if (this.busy || !this.active || this.locked || !this.prefs || !validTag(this.run)) return;
    const phase = nextPhase(this.index, this.rows, this.afterRemoval);
    if (phase === '' || (this.oldRun !== '' && this.oldRun !== this.run)) return;
    const prev = this.rows.length > 0 ? this.rows[this.rows.length - 1] : undefined;
    if (phase === 'warm' && (!prev || prev.boot !== BOOT || prev.pid !== process.pid)) {
      this.status = 'BLOCKED_WARM_PROCESS_CHANGED'; return;
    }
    if (phase === 'cold' && (!prev || prev.boot === BOOT || prev.pid === process.pid)) {
      this.status = '请先完全停止此探针进程，再重新打开。相同进程不计冷启。'; return;
    }
    if (phase === 'empty' && (!this.freshSandbox || this.oldRun !== '')) { this.status = 'BLOCKED_NOT_A_NEW_SANDBOX'; return; }
    this.busy = true;
    const generation = this.setup;
    const doc = tag();
    const started = Date.now();
    let window: PersistentWindow | undefined = undefined;
    let value: WindowReading | undefined = undefined;
    let errorCode = '';
    try {
      this.oldRun = this.run;
      await this.save(true, this.rows);
      const ctx = this.getUIContext().getHostContext() as common.UIAbilityContext;
      if (!ctx || ctx.abilityInfo.bundleName !== PROBE_BUNDLE || ctx.applicationInfo.appIndex !== this.index) throw new Error('BLOCKED_PACKAGE');
      const bytes = await ctx.resourceManager.getRawFileContent('persistent_probe.html');
      if (!this.active || generation !== this.setup) throw new Error('BLOCKED_INTERRUPTED');
      window = new PersistentWindow(doc, this.run, this.index, phase === 'seed' ? 'seed' : 'read', util.TextDecoder.create('utf-8').decodeToString(bytes));
      this.frame = window;
      this.mounted = true;
      this.status = '正在读取本地网页';
      value = await window.read();
    } catch (e) { errorCode = codeOf(e as Error); }
    finally {
      if (window) {
        window.stop();
        this.mounted = false;
        try { await window.detached(); } catch (e) { errorCode = codeOf(e as Error); }
        this.frame = undefined;
      }
    }
    if (!this.active || generation !== this.setup) return;
    try {
      if (errorCode !== '' || !value) throw new Error(errorCode || 'BLOCKED_MEASUREMENT');
      const result = observation(phase, this.index, value.before, value.after);
      const receipt: ProbeReceipt = {
        v: 1, kind: 'app-clone-fixture', bundle: PROBE_BUNDLE, run: this.run, sandbox: this.sandbox, boot: BOOT, doc: doc,
        index: this.index, pid: process.pid, web: value.web, os: deviceInfo.osFullName, api: deviceInfo.sdkApiVersion,
        engine: value.engine, origin: PROBE_ORIGIN, mount: pathFor(this.index), phase: phase, before: value.before,
        after: value.after, started: started, ended: Date.now(), detached: true
      };
      const complete = this.rows.concat([receipt]);
      await this.save(result !== '', complete);
      hilog.info(0x0000, 'NFP1', 'NF_P1 %{public}s', JSON.stringify(receipt));
      this.rows = complete;
      if (result !== '') throw new Error(result);
      this.phase = nextPhase(this.index, complete, false);
      this.status = '窗口已解绑；本步读数已记录。';
    } catch (e) { this.locked = true; this.status = codeOf(e as Error); }
    finally { this.busy = false; }
  }

  private goToControl(): void {
    if (this.busy || !PersistentWindow.leaveForOtherExperiment()) return;
    this.getUIContext().getRouter().replaceUrl({ url: 'pages/Index' }).catch(() => { this.status = 'BLOCKED_ROUTER'; });
  }

  @Builder
  private renderWindow(frame: PersistentWindow) {
    Web({ src: 'about:blank', controller: frame.controller, incognitoMode: false })
      .height(1).width(1).focusable(false).fileAccess(false).geolocationAccess(false).multiWindowAccess(false)
      .javaScriptAccess(true).domStorageAccess(true)
      .onOverrideUrlLoading((request: WebResourceRequest): boolean => {
        const url = request.getRequestUrl();
        return url !== 'about:blank' && url !== frame.page;
      })
      .onControllerAttached(() => { frame.attached(); })
  }

  build() {
    Column() {
      if (this.mounted && this.frame) { this.renderWindow(this.frame) }
      Scroll() {
        Column({ space: 12 }) {
          Text('持久网站数据检查').fontSize(24).fontWeight(FontWeight.Bold)
          Text(this.index === 1 ? 'A · 系统分身 1' : (this.index === 0 ? 'B · 原应用 0' : '尚未识别沙箱'))
            .fontSize(18).fontWeight(FontWeight.Medium)
          Text('只测本地分身，不解锁生产连接。').fontSize(14)
          TextInput({ text: this.run, placeholder: '两侧共用的 32 位小写十六进制批次' }).maxLength(32)
            .enabled(!this.busy && !this.locked && this.oldRun === '').onChange((s: string) => { this.run = s.trim(); })
          if (!this.busy && !this.locked && this.oldRun === '' && this.index === 0) {
            Button('生成共用批次', { type: ButtonType.Normal }).onClick(() => { this.run = tag(); })
          }
          if (this.index === 1 && this.oldRun === '' && this.freshSandbox) {
            Row({ space: 8 }) {
              Toggle({ type: ToggleType.Switch, isOn: this.afterRemoval }).enabled(!this.busy)
                .onChange((value: boolean) => { this.afterRemoval = value; this.phase = nextPhase(this.index, this.rows, value); })
              Text('这是删后重建的测试分身').fontSize(14)
            }
          }
          if (this.phase !== '') {
            Button(TITLES.get(this.phase) || '运行', { type: ButtonType.Normal }).borderRadius(5).backgroundColor('#285658')
              .enabled(!this.busy && !this.locked && validTag(this.run)).onClick(() => { this.step(); })
          }
          Text(this.status).fontSize(15).fontColor(this.locked ? '#8B301F' : '#263A40')
          if (this.phase === 'preserve' || (this.index === 1 && this.phase === '')) {
            Text('两侧冷启读回完成后，只在系统设置删除并重建测试分身 1。输入原批次，在新 A 查空，再到原 B 复核。不要卸载原应用。').fontSize(14)
          }
          Text('读数顺序：Cookie、localStorage、IndexedDB、Cache、Service Worker。').fontSize(13)
          ForEach(this.rows, (r: ProbeReceipt) => {
            Text(`${TITLES.get(r.phase)}：${r.before} / ${r.after}`).fontSize(14)
          }, (r: ProbeReceipt): string => r.doc)
          Button('普通窗与隐私窗对照', { type: ButtonType.Normal }).enabled(!this.busy)
            .onClick(() => { this.goToControl(); })
        }.width('100%').padding(20).alignItems(HorizontalAlign.Start)
      }.width('100%').layoutWeight(1)
    }.width('100%').height('100%').backgroundColor('#F5F8F7')
  }
}
