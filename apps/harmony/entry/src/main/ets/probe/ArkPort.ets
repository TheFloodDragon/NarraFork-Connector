import { webview } from '@kit.ArkWeb';
import { PAGE, ProbePort, STORES } from './Protocol';

function delay(ms: number): Promise<void> {
  return new Promise<void>((resolve: () => void) => { setTimeout(resolve, ms); });
}

export class ArkPort implements ProbePort {
  private controller: webview.WebviewController;
  private attempt: string;
  private current: () => boolean;
  private sequence: number = 0;

  constructor(controller: webview.WebviewController, attempt: string, current: () => boolean) {
    this.controller = controller;
    this.attempt = attempt;
    this.current = current;
  }

  private text(script: string): Promise<string> {
    if (!this.current()) return Promise.reject(new Error('BLOCKED_INTERRUPTED'));
    return new Promise<string>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('BLOCKED_JS_TIMEOUT')), 3500);
      this.controller.runJavaScriptExt(script).then((message: webview.JsMessageExt) => {
        const raw = message.getString();
        // Some engines return JSON-encoded strings. Neither form is trusted as a result yet.
        const value: string = raw.startsWith('"') ? JSON.parse(raw) as string : raw;
        clearTimeout(timer);
        if (!this.current()) reject(new Error('BLOCKED_INTERRUPTED'));
        else resolve(value);
      }).catch(() => {
        clearTimeout(timer);
        reject(new Error('BLOCKED_JS'));
      });
    });
  }

  async load(html: string): Promise<void> {
    if (!this.current()) throw new Error('BLOCKED_INTERRUPTED');
    this.controller.loadData(html, 'text/html', 'UTF-8', PAGE, PAGE);
    const start = Date.now();
    while (Date.now() - start < 8000 && this.current()) {
      const value = await this.text(`window.nfM0 ? window.nfM0.ready('${this.attempt}') : 'waiting'`);
      if (value === 'ready') return;
      if (value === 'wrong-document') throw new Error('BLOCKED_ORIGIN');
      await delay(80);
    }
    throw new Error('BLOCKED_PAGE_TIMEOUT');
  }

  async measure(operation: string, key: string, side: string): Promise<string[]> {
    const id = ++this.sequence;
    const token = JSON.stringify(this.attempt);
    const result = await this.text(`window.nfM0.start(${token},${id},${JSON.stringify(operation)},` +
      `${JSON.stringify(key)},${JSON.stringify(side)})`);
    if (result !== 'started') throw new Error('BLOCKED_PROTOCOL');
    const start = Date.now();
    while (Date.now() - start < 5000 && this.current()) {
      const value = await this.text(`window.nfM0.take(${token},${id})`);
      if (value !== 'waiting') {
        const cells: string[] = value.split('|');
        if (cells.length !== STORES.length || cells.some((v: string) => !['-', 'A', 'B', '?', '!'].includes(v))) {
          throw new Error('BLOCKED_RESPONSE');
        }
        return cells;
      }
      await delay(40);
    }
    throw new Error('BLOCKED_STORAGE_TIMEOUT');
  }
}
