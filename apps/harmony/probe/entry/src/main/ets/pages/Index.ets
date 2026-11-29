import { webview } from '@kit.ArkWeb';
import { util } from '@kit.ArkTS';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { deviceInfo } from '@kit.BasicServicesKit';
import { ACCOUNT_GATE, STORES, StoreResult, measurePair, assess } from '../probe/Protocol';
import { ArkPort } from '../probe/ArkPort';

const LABELS: Map<string, string> = new Map<string, string>([
  ['CONTROL_SHARED', '正对照：已双向串读'], ['EPHEMERAL_SEPARATE_ONLY', '仅本轮隐私窗分开'],
  ['FAIL_CROSS_READ', '失败：读到另一侧标记'], ['BLOCKED_STORAGE', '阻断：写入、自读或清理失败'],
  ['BLOCKED_BASELINE', '阻断：初始值非空或存储不可用'], ['BLOCKED_CONTROL', '阻断：同源正对照未成立'],
  ['BLOCKED_UNEXPECTED', '阻断：读数不符合预期'], ['BLOCKED_MODE', '阻断：窗口模式不匹配']
]);

@Entry
@Component
struct Index {
  private a: webview.WebviewController = new webview.WebviewController();
  private b: webview.WebviewController = new webview.WebviewController();
  private privateB: webview.WebviewController = new webview.WebviewController();
  @State private attached: number = 0;
  @State private busy: boolean = false;
  @State private phase: string = '等待本地检测';
  @State private rows: string[] = [];
  private active: string = '';

  aboutToDisappear(): void { this.active = ''; }

  private add(run: string, text: string): void {
    if (this.active !== run) return;
    this.rows = this.rows.concat([text]);
    hilog.info(0x0000, 'NFM0', '%{public}s', `${run} ${text}`);
  }

  private async probe(): Promise<void> {
    if (this.busy || (this.attached & 3) !== 3) return;
    this.busy = true;
    this.rows = [];
    const run = Date.now().toString(36) + Math.floor(Math.random() * 0x100000000).toString(36);
    this.active = run;
    const current = (): boolean => this.active === run;
    let stage: string = 'control';
    let leak: boolean = false;
    try {
      this.phase = '读取本地夹具';
      this.add(run, `批次 ${run}；设备 API ${deviceInfo.sdkApiVersion}；ArkWeb 内核枚举 ${webview.WebviewController.getActiveWebEngineVersion()}`);
      this.add(run, `持久账号分区：${ACCOUNT_GATE}`);
      const ctx = this.getUIContext().getHostContext();
      if (!ctx) throw new Error('BLOCKED_CONTEXT');
      const bytes = await ctx.resourceManager.getRawFileContent('probe.html');
      const html = util.TextDecoder.create('utf-8').decodeToString(bytes).replace('__NF_ATTEMPT__', run);
      const a = new ArkPort(this.a, run, current);
      const b = new ArkPort(this.b, run, current);
      const aId = this.a.getWebId();
      const bId = this.b.getWebId();
      if (aId < 0 || bId < 0 || aId === bId || this.a.isIncognitoMode() || this.b.isIncognitoMode()) {
        throw new Error('BLOCKED_CONTROL_BINDING');
      }
      this.phase = '普通 A 与普通 B：同源正对照';
      await a.load(html);
      await b.load(html);
      const shared = await measurePair(a, b, `nf_m0_${run}_control`);
      const calibrated: boolean[] = [];
      for (let i = 0; i < STORES.length; i++) {
        const item: StoreResult = assess(shared, i, true, false);
        calibrated.push(item.verdict === 'CONTROL_SHARED');
        this.add(run, `普通 / 普通　${STORES[i]}　${LABELS.get(item.verdict)}\n${item.verdict} | ${item.observation}`);
      }
      stage = 'private';
      this.phase = '普通 A 与隐私 B：临时分区';
      if ((this.attached & 4) === 0) throw new Error('BLOCKED_PRIVATE_UNAVAILABLE');
      const pId = this.privateB.getWebId();
      if (pId < 0 || pId === aId || pId === bId) throw new Error('BLOCKED_PRIVATE_BINDING');
      const isPrivate = this.privateB.isIncognitoMode();
      const candidate = new ArkPort(this.privateB, run, current);
      await candidate.load(html);
      const diagnostic = await measurePair(a, candidate, `nf_m0_${run}_private`);
      let incomplete = false;
      for (let i = 0; i < STORES.length; i++) {
        const item: StoreResult = assess(diagnostic, i, false, calibrated[i]);
        const verdict = !isPrivate && item.verdict !== 'FAIL_CROSS_READ' ? 'BLOCKED_MODE' : item.verdict;
        if (verdict === 'FAIL_CROSS_READ') leak = true;
        if (verdict !== 'EPHEMERAL_SEPARATE_ONLY') incomplete = true;
        this.add(run, `普通 / 隐私　${STORES[i]}　${LABELS.get(verdict)}\n${verdict} | ${item.observation}`);
      }
      this.phase = leak ? '失败：普通窗与隐私窗之间有串读' :
        (incomplete ? '本轮未测清；持久账号仍阻断' : '仅证实本轮临时隔离；持久账号仍阻断');
    } catch (error) {
      const message = (error as Error).message;
      const code: string = /^BLOCKED_[A-Z_]+$/.test(message) ? message : 'BLOCKED_RUNTIME';
      if (current()) {
        this.phase = `检测中断：${code}`;
        this.add(run, `${stage}: ${code}；未完成的测量没有结论`);
      }
    } finally {
      if (current()) {
        this.add(run, leak ? 'RESULT=FAIL_CROSS_READ; ACCOUNT=BLOCKED' : 'ACCOUNT=BLOCKED');
        this.busy = false;
      }
    }
  }

  @Builder
  plane(controller: webview.WebviewController, mask: number, privateMode: boolean) {
    Web({ src: 'about:blank', controller: controller, incognitoMode: privateMode })
      .height(1).width('100%').focusable(false).blockNetwork(true).fileAccess(false)
      .javaScriptAccess(true).domStorageAccess(true)
      .onControllerAttached(() => { this.attached = this.attached | mask; })
  }

  build() {
    Column() {
      this.plane(this.a, 1, false)
      this.plane(this.b, 2, false)
      this.plane(this.privateB, 4, true)
      Scroll() {
        Column({ space: 14 }) {
          Button('返回沙箱持久性对照').onClick(() => { this.active = ''; this.getUIContext().getRouter().replaceUrl({ url: 'pages/PersistentProbe' }); })
          Text('ArkWeb 存储探针').fontSize(26).fontWeight(FontWeight.Bold).fontColor('#223B3C')
          Text('持久账号分区：阻断').fontSize(18).fontWeight(FontWeight.Medium).fontColor('#774711')
          Text(this.phase).fontSize(15).fontColor('#344C4B')
          Button(this.busy ? '检测中' : '运行同源检测', { type: ButtonType.Normal })
            .borderRadius(5).backgroundColor('#29595A').fontColor('#FFFFFF').height(48)
            .enabled(!this.busy && (this.attached & 3) === 3).onClick(() => { this.probe(); })
          Text('A、B 为合成标记；− 为空，! 为不可用，? 为非本轮值。').fontSize(13).fontColor('#425B58')
          ForEach(this.rows, (line: string) => {
            Text(line).fontSize(14).fontColor('#223B3C').width('100%')
          }, (line: string): string => line)
        }.width('100%').alignItems(HorizontalAlign.Start).padding(20)
      }.layoutWeight(1).width('100%')
    }.width('100%').height('100%').backgroundColor('#F5F8F7')
  }
}
