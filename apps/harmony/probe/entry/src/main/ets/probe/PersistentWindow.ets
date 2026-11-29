import { webview } from '@kit.ArkWeb';
import { util } from '@kit.ArkTS';
import { pathFor, PROBE_ORIGIN, sideFor, validTag } from './PersistentProtocol';

function wait(ms: number): Promise<void> {
  return new Promise<void>((resolve: () => void) => { setTimeout(resolve, ms); });
}

export class WindowReading {
  readonly before: string;
  readonly after: string;
  readonly web: number;
  readonly engine: number;
  constructor(before: string, after: string, web: number, engine: number) {
    this.before = before; this.after = after; this.web = web; this.engine = engine;
  }
}

// This package has no INTERNET permission. Intercept every HTTPS request, never fall through,
// and only ever return the bundled document and two inert, precisely named worker scripts.
export class PersistentWindow {
  private static owner: string = '';
  private static otherExperiment: boolean = false;
  readonly controller: webview.WebviewController = new webview.WebviewController();
  private handler: webview.WebSchemeHandler = new webview.WebSchemeHandler();
  readonly page: string;
  private worker: string;
  private html: string;
  private web: number = -1;
  private served: boolean = false;
  private stopped: boolean = false;
  private closed: boolean = false;
  private localHook: boolean = false;
  private workerHook: boolean = false;
  private error: string = '';
  private doc: string;

  static leaveForOtherExperiment(): boolean {
    if (PersistentWindow.owner !== '') return false;
    PersistentWindow.otherExperiment = true;
    return true;
  }

  constructor(doc: string, run: string, index: number, operation: string, template: string) {
    if (!validTag(doc) || !validTag(run) || !['read', 'seed'].includes(operation)) throw new Error('BLOCKED_FIXTURE');
    if (PersistentWindow.otherExperiment || PersistentWindow.owner !== '') throw new Error('BLOCKED_FRESH_PROCESS_REQUIRED');
    this.doc = doc;
    this.page = PROBE_ORIGIN + pathFor(index);
    this.worker = PROBE_ORIGIN + '/__nfcheck__/' + run + '/';
    this.html = template.replace(/__RUN__/g, run).replace(/__DOC__/g, doc)
      .replace(/__SIDE__/g, sideFor(index)).replace(/__OP__/g, operation);
    PersistentWindow.owner = doc;
  }

  private respond(handler: webview.WebResourceHandler, url: string, status: number, mime: string, body: string): void {
    const response = new webview.WebSchemeHandlerResponse();
    response.setUrl(url);
    response.setStatus(status);
    response.setStatusText(status === 200 ? 'OK' : 'Forbidden');
    response.setMimeType(mime);
    response.setEncoding('utf-8');
    response.setHeaderByName('Cache-Control', 'no-store', true);
    response.setHeaderByName('X-Content-Type-Options', 'nosniff', true);
    handler.didReceiveResponse(response);
    if (body.length > 0) {
      const bytes = new util.TextEncoder().encodeInto(body);
      const data = new ArrayBuffer(bytes.length);
      new Uint8Array(data).set(bytes);
      handler.didReceiveResponseBody(data);
    }
    handler.didFinish();
  }

  attached(): void {
    if (this.stopped || this.web !== -1 || PersistentWindow.owner !== this.doc) return;
    try {
      const id = this.controller.getWebId();
      if (id < 0 || this.controller.isIncognitoMode() ||
        this.controller.getAttachState() !== webview.ControllerAttachState.ATTACHED) throw new Error();
      this.handler.onRequestStart((request: webview.WebSchemeHandlerRequest, resource: webview.WebResourceHandler): boolean => {
        try {
          const url = request.getRequestUrl();
          const live = !this.stopped && PersistentWindow.owner === this.doc && request.getRequestMethod() === 'GET';
          if (live && url === this.page && request.isMainFrame() && !this.served) {
            this.served = true;
            this.respond(resource, url, 200, 'text/html', this.html);
          } else if (live && !request.isMainFrame() && (url === this.worker + 'A.js' || url === this.worker + 'B.js')) {
            this.respond(resource, url, 200, 'application/javascript', "self.addEventListener('install', e => e.waitUntil(self.skipWaiting()));");
          } else {
            this.respond(resource, url, 403, 'text/plain', '');
          }
        } catch { this.error = 'BLOCKED_LOCAL_RESPONSE'; }
        return true;
      });
      this.localHook = true;
      this.controller.setWebSchemeHandler('https', this.handler);
      this.workerHook = true;
      webview.WebviewController.setServiceWorkerWebSchemeHandler('https', this.handler);
      this.web = id;
      this.controller.loadUrl(this.page);
    } catch { this.error = 'BLOCKED_WINDOW_BINDING'; }
  }

  async read(): Promise<WindowReading> {
    const limit = Date.now() + 15000;
    while (Date.now() < limit) {
      if (this.stopped || PersistentWindow.owner !== this.doc) throw new Error('BLOCKED_INTERRUPTED');
      if (this.error !== '') throw new Error(this.error);
      if (this.served && this.web >= 0 && this.controller.getUrl() === this.page) {
        const title = this.controller.getTitle();
        const prefix = 'nf1:' + this.doc + ':';
        if (title.startsWith(prefix)) {
          const pair = title.substring(prefix.length);
          if (!/^[-AB?!]{5}\|[-AB?!]{5}$/.test(pair)) throw new Error('BLOCKED_BAD_OBSERVATION');
          return new WindowReading(pair.substring(0, 5), pair.substring(6), this.web, webview.WebviewController.getActiveWebEngineVersion());
        }
      }
      await wait(60);
    }
    throw new Error('BLOCKED_LOCAL_PAGE_TIMEOUT');
  }

  stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    if (this.web >= 0) {
      try { this.controller.stop(); } catch { this.error = 'BLOCKED_STOP'; }
    }
    if (this.localHook) {
      try { this.controller.clearWebSchemeHandler(); } catch { this.error = 'BLOCKED_RELEASE'; }
    }
    if (this.workerHook) {
      try { webview.WebviewController.clearServiceWorkerWebSchemeHandler(); } catch { this.error = 'BLOCKED_RELEASE'; }
    }
  }

  // Called only AFTER the ArkUI owner has removed the Web from the component tree.
  // A timer, new controller, disappearance callback, or exception is not teardown evidence.
  async detached(): Promise<void> {
    if (this.closed) return;
    const limit = Date.now() + 3000;
    while (Date.now() < limit) {
      if (this.controller.getAttachState() === webview.ControllerAttachState.UNATTACHED) {
        if (this.error === 'BLOCKED_RELEASE' || this.error === 'BLOCKED_STOP') throw new Error(this.error);
        this.closed = true;
        if (PersistentWindow.owner === this.doc) PersistentWindow.owner = '';
        return;
      }
      await wait(40);
    }
    throw new Error('BLOCKED_NOT_DETACHED');
  }
}
