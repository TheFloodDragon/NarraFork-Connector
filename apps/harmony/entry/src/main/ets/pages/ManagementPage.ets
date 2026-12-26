import { webview } from '@kit.ArkWeb';
import { ManagementBridge, ManagementController, ManagementNavigation, MANAGEMENT_ORIGIN, MANAGEMENT_PERMISSION } from '../host/ManagementBridge';
import { host } from '../host/SessionHost';

// A local, packaged management document only. A site controller must never be passed here.
@Component
export struct ManagementPage {
  onNavigate: (page: string, serverId: string) => void = () => {};
  onFallback: () => void = () => {};
  onBackHome: () => void = () => {};
  onRegisterBack: (handler: (() => void) | null) => void = () => {};
  @State private mounted: boolean = false;
  @StorageLink('nfPrivateVisible') @Watch('visibilityChanged') reveal: boolean = false;
  private controller: webview.WebviewController | null = null;
  private bridge: ManagementBridge | null = null;
  private timeout: number = -1;
  private generation: number = 0;

  aboutToAppear(): void {
    this.onRegisterBack(() => this.requestBack());
    this.mountManager();
  }
  aboutToDisappear(): void {
    this.onRegisterBack(null);
    this.unmountManager();
  }

  private requestBack(): void {
    const bridge = this.bridge;
    if (!this.reveal || !bridge) { this.onBackHome(); return; }
    bridge.requestBack(() => { if (this.bridge === bridge && this.reveal) this.onBackHome(); });
  }

  private mountManager(): void {
    if (!this.reveal || this.mounted) return;
    try {
      this.controller = new webview.WebviewController();
      this.mounted = true;
      const generation = ++this.generation;
      // A successful Web load alone is not a successful JS/host handshake.
      this.timeout = setTimeout(() => {
        if (generation === this.generation && !this.bridge?.ready) this.fallback();
      }, 10000);
    } catch { this.fallback(); }
  }

  private attachController(): void {
    const controller = this.controller, core = host.core;
    if (!controller || !core || !this.reveal || !this.mounted || this.bridge) return;
    const live = (): boolean => this.controller === controller && this.mounted && this.reveal &&
      AppStorage.get<boolean>('nfPrivateVisible') === true && host.core === core;
    const port: ManagementController = {
      getUrl: (): string => controller.getUrl(),
      getLastJavascriptProxyCallingFrameUrl: (): string => controller.getLastJavascriptProxyCallingFrameUrl(),
      runJavaScript: (script: string): Promise<string> => controller.runJavaScript(script).catch((error: Error) => {
        if (live()) this.fallback();
        throw error;
      })
    };
    const navigation: ManagementNavigation = {
      // ManagementBridge waits for the JS reply before committing this transition.
      navigate: (page: string, id: string): void => { if (live()) this.onNavigate(page, id); }
    };
    this.bridge = new ManagementBridge(port, () => live() ? core : null, live, navigation);
    try {
      // onControllerAttached precedes the first page load. Do not reload into a second document.
      controller.registerJavaScriptProxy(this.bridge, 'NFMobileTransport', ['postMessage'], [], MANAGEMENT_PERMISSION);
    } catch { this.fallback(); }
  }

  private pageEnded(): void {
    if (!this.mounted || !this.controller) return;
    try { if (this.controller.getUrl() === MANAGEMENT_ORIGIN) return; } catch {}
    this.fallback();
  }

  private fallback(): void {
    this.unmountManager();
    const generation = this.generation;
    setTimeout(() => { if (this.reveal && generation === this.generation) this.onFallback(); }, 0);
  }

  private visibilityChanged(): void {
    if (!this.reveal) this.unmountManager();
    else this.mountManager();
  }

  private unmountManager(): void {
    this.generation++;
    if (this.timeout !== -1) clearTimeout(this.timeout);
    this.timeout = -1;
    this.bridge?.close();
    if (this.bridge && this.controller) {
      try { this.controller.deleteJavaScriptRegister('NFMobileTransport'); } catch {}
    }
    this.bridge = null;
    this.controller = null;
    this.mounted = false;
  }

  build() {
    Column() {
      if (this.mounted && this.reveal && this.controller) {
        Web({ src: $rawfile('ui/index.html'), controller: this.controller })
          .width('100%').height('100%').javaScriptAccess(true).domStorageAccess(false)
          .blockNetwork(true).fileAccess(false).geolocationAccess(false).multiWindowAccess(false)
          .onControllerAttached(() => this.attachController())
          .onOverrideUrlLoading((request) => !request.isMainFrame() || request.getRequestUrl() !== MANAGEMENT_ORIGIN)
          .onPageEnd(() => this.pageEnded())
      } else {
        LoadingProgress().width(32).height(32)
      }
    }.width('100%').layoutWeight(1)
  }
}
