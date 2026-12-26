import { Connector, LoginSnapshot, Server, loginSnapshot, validId } from './Connector';

export const MANAGEMENT_ORIGIN: string = 'resource://rawfile/ui/index.html';
export const MANAGEMENT_BACK_SCRIPT: string = "(function(){try{return String(typeof window.NFMobileBack==='function'&&window.NFMobileBack()===true)}catch(_){return 'false'}})()";
export const MANAGEMENT_PERMISSION: string = JSON.stringify({
  javascriptProxyPermission: {
    urlPermissionList: [{ scheme: 'resource', host: 'rawfile', port: '', path: '/ui/index.html' }]
  }
});

export interface ManagementController {
  getLastJavascriptProxyCallingFrameUrl(): string;
  getUrl(): string;
  runJavaScript(script: string): Promise<string>;
}
export interface ManagementNavigation {
  navigate(page: string, serverId: string): void;
}
export interface ManagementSuccess { ok: true; data: unknown; }
export interface ManagementFailure { ok: false; error: string; }
export type ManagementReply = ManagementSuccess | ManagementFailure;
type Dict = { [key: string]: unknown };
interface PublicServer {
  id: string; name: string; url: string; warnHttp: boolean; selected: boolean; cleanup: 'logout' | 'remove' | null;
  authEpoch: number; userId: string | null; loginMode: LoginSnapshot['loginMode'];
  loginState: LoginSnapshot['loginState']; verifiedAt: number | null;
}

function record(value: unknown): value is Dict {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}
function exactKeys(value: Dict, required: string[], optional: string[] = []): boolean {
  const keys = Object.keys(value);
  return required.every((key: string) => Object.prototype.hasOwnProperty.call(value, key)) &&
    keys.every((key: string) => required.includes(key) || optional.includes(key));
}
function requestObject(value: unknown): value is Dict { return record(value) && typeof value.op === 'string'; }
export function validManagementName(value: unknown, allowEmpty: boolean): value is string {
  return typeof value === 'string' && (allowEmpty || value.length > 0) && value.length <= 192 && [...value].length <= 96 &&
    !/[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/.test(value);
}
export function checkedManagementMount(value: unknown): string {
  if (typeof value !== 'string' || value.length === 0 || value.length > 2048 || [...value].length > 2048 ||
      /[\s\\%@?#\u0000-\u001f\u007f-\u009f]/.test(value)) throw new Error('invalidMount');
  const parts = /^(https?):\/\/([^/]+)(\/[^?#]*)?$/i.exec(value);
  if (!parts || parts[2].endsWith(':') || parts[2].includes('@')) throw new Error('invalidMount');
  const path = parts[3] || '/';
  if (path.includes('//') || path.split('/').some((part: string) => part === '.' || part === '..' || !/^[\w.~-]*$/.test(part))) {
    throw new Error('invalidMount');
  }
  // Match the shared form's canonical slash, lower-case scheme/host and default-port removal.
  // Keep parsing ASCII-only here; Connector (Rust) remains the final parser in the native runtime.
  const authority = /^(\[[0-9a-f:.]+\]|[a-z0-9.-]+)(?::([0-9]{1,5}))?$/i.exec(parts[2]);
  const scheme = parts[1].toLowerCase();
  if (!authority) throw new Error('invalidMount');
  const host = authority[1].toLowerCase();
  const port = authority[2] === undefined ? 0 : Number(authority[2]);
  if (authority[2] !== undefined && (port < 1 || port > 65535)) throw new Error('invalidMount');
  if (!host.startsWith('[')) {
    const labels = (host.endsWith('.') ? host.slice(0, -1) : host).split('.');
    if (host.length > 254 || labels.some((label: string) => !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i.test(label))) {
      throw new Error('invalidMount');
    }
  }
  const suffix = port === 0 || port === (scheme === 'http' ? 80 : 443) ? '' : ':' + port;
  return scheme + '://' + host + suffix + (path.endsWith('/') ? path : path + '/');
}
function serverView(row: Server): PublicServer {
  const state = loginSnapshot(row), hidden = ['locked', 'cleanup', 'mismatch'].includes(state.loginState);
  return { id: row.id, name: row.name, url: row.url, warnHttp: row.url.toLowerCase().startsWith('http:') && row.warnHttp !== false,
    selected: row.selected, cleanup: row.cleanup, authEpoch: row.authEpoch, userId: hidden ? null : row.userId,
    loginMode: state.loginMode, loginState: state.loginState, verifiedAt: hidden ? null : state.verifiedAt };
}
function requireArgs(request: Dict, required: string[], optional: string[] = []): void {
  if (!exactKeys(request, ['op', ...required], optional)) throw new Error('invalidRequest');
}
function serverId(request: Dict): string {
  if (typeof request.serverId !== 'string' || !validId(request.serverId)) throw new Error('invalidId');
  return request.serverId;
}

export async function dispatchManagement(core: Connector, raw: unknown, navigation: ManagementNavigation): Promise<unknown> {
  if (!core || !requestObject(raw)) throw new Error('invalidRequest');
  const request = raw;
  switch (request.op) {
    case 'edition':
      requireArgs(request, []);
      return { standalone: false, mobile: { platform: 'harmony', web: false, tabs: false, downloads: false, nativeNavigation: true } };
    case 'mobile.navigate': {
      if (typeof request.page !== 'string') throw new Error('invalidRequest');
      if (!['home', 'settings', 'auth', 'inbox', 'reader', 'management'].includes(request.page)) throw new Error('operationNotAllowed');
      let id = '';
      if (request.page === 'home') {
        requireArgs(request, ['page']);
      } else if (request.page === 'settings') {
        requireArgs(request, ['page'], ['serverId']);
        if (Object.prototype.hasOwnProperty.call(request, 'serverId')) id = serverId(request);
      } else {
        requireArgs(request, ['page', 'serverId']);
        id = serverId(request);
      }
      if (id) {
        const row = (await core.list()).find((item: Server) => item.id === id);
        if (!row) throw new Error('unknownServer');
        if (row.cleanup && request.page !== 'management') throw new Error('operationNotAllowed');
        if (['auth', 'inbox', 'reader'].includes(request.page) && !row.selected) throw new Error('notSelected');
      }
      navigation.navigate(request.page, id);
      return null;
    }
    case 'list': {
      requireArgs(request, []);
      const rows = await core.list();
      return rows.map((row: Server) => serverView(row));
    }
    case 'panes':
      requireArgs(request, []);
      return [];
    case 'paneGeometry':
      requireArgs(request, []);
      return { ratio: 50, focusedPane: null };
    case 'network.inspect': {
      requireArgs(request, ['url']);
      if (typeof request.url !== 'string' || request.url.length > 2048 || /[\u0000-\u001f\u007f-\u009f]/.test(request.url)) {
        throw new Error('invalidRequest');
      }
      return { warnHttp: await core.inspectHttp(request.url) };
    }
    case 'policy.get': {
      if (request.scope === 'global') {
        requireArgs(request, ['scope']);
        return await core.policy();
      }
      if (request.scope === 'server') {
        requireArgs(request, ['scope', 'serverId']);
        return await core.policy(serverId(request));
      }
      throw new Error('invalidRequest');
    }
    case 'add': {
      requireArgs(request, ['url'], ['name']);
      const url = checkedManagementMount(request.url);
      if (Object.prototype.hasOwnProperty.call(request, 'name') && !validManagementName(request.name, true)) throw new Error('invalidName');
      const row = await core.add(url, typeof request.name === 'string' ? request.name : '');
      return serverView(row);
    }
    case 'rename': {
      requireArgs(request, ['serverId', 'name']);
      const id = serverId(request);
      if (!validManagementName(request.name, false)) throw new Error('invalidName');
      await core.rename(id, request.name);
      const row = (await core.list()).find((item: Server) => item.id === id);
      if (!row) throw new Error('SERVER_MISSING');
      return serverView(row);
    }
    case 'connect':
    case 'disconnect': {
      requireArgs(request, ['serverId']);
      const id = serverId(request);
      await core.select(id, request.op === 'connect');
      const row = (await core.list()).find((item: Server) => item.id === id);
      if (!row) throw new Error('SERVER_MISSING');
      return serverView(row);
    }
    default:
      throw new Error('operationNotAllowed');
  }
}

function envelopeId(value: unknown): string | null {
  return record(value) && typeof value.id === 'string' && /^[1-9][0-9]{0,15}$/.test(value.id) ? value.id : null;
}
function errorCode(error: unknown): string {
  const message = error instanceof Error ? error.message : '';
  return /^[a-zA-Z][a-zA-Z0-9_]{0,63}$/.test(message) ? message : 'hostUnavailable';
}

export class ManagementBridge {
  private active: boolean = true;
  private readonly pending = new Set<string>();
  private initialized: boolean = false;
  private navigationPending: string | null = null;
  private handlingBack: boolean = false;
  private backGeneration: number = 0;
  private backTimer: number = -1;
  get ready(): boolean { return this.active && this.initialized; }
  constructor(private controller: ManagementController, private getCore: () => Connector | null,
    private isVisible: () => boolean, private navigation: ManagementNavigation) {}

  private current(originalCore: Connector | null): boolean {
    if (!this.active || !originalCore || !this.isVisible() || this.getCore() !== originalCore) return false;
    try { return this.controller.getUrl() === MANAGEMENT_ORIGIN; } catch { return false; }
  }

  // Capture the calling frame synchronously, before another proxy invocation can run.
  postMessage(raw: string): void {
    if (!this.active || !this.isVisible() || typeof raw !== 'string' || raw.length > 16384) return;
    let decoded: unknown;
    try {
      if (this.controller.getLastJavascriptProxyCallingFrameUrl() !== MANAGEMENT_ORIGIN ||
          this.controller.getUrl() !== MANAGEMENT_ORIGIN) return;
      decoded = JSON.parse(raw);
    } catch { return; }
    const id = envelopeId(decoded), originalCore = this.getCore();
    if (!id || !originalCore || this.pending.has(id)) return;
    if (!record(decoded) || !exactKeys(decoded, ['id', 'command', 'request']) || decoded.command !== 'connector' ||
        !requestObject(decoded.request)) return;
    if (this.pending.size >= 64 || this.navigationPending !== null) {
      this.reply(id, { ok: false, error: 'hostBusy' }, originalCore); return;
    }
    const request = decoded.request;
    this.pending.add(id);
    if (request.op === 'mobile.navigate') this.navigationPending = id;
    const live = (): boolean => this.current(originalCore);
    // A native transition is committed only after the originating JS promise has
    // received its result. A timer or a successful core lookup is not a delivery barrier.
    Promise.resolve().then(async () => {
      if (!live()) return;
      const destinations: { page: string; serverId: string }[] = [];
      const data = await dispatchManagement(originalCore, request, {
        navigate: (page, serverId) => { destinations.push({ page, serverId }); }
      });
      if (!live()) return;
      const delivered = await this.reply(id, { ok: true, data }, originalCore);
      if (!delivered || !live()) return;
      if (request.op === 'list') this.initialized = true;
      const destination = destinations[0];
      if (destination && this.navigationPending === id) this.navigation.navigate(destination.page, destination.serverId);
    }).catch(async error => {
      if (live()) await this.reply(id, { ok: false, error: errorCode(error) }, originalCore);
    }).finally(() => {
      this.pending.delete(id);
      if (this.navigationPending === id) this.navigationPending = null;
    });
  }

  requestBack(onHome: () => void): void {
    const originalCore = this.getCore();
    if (!this.current(originalCore) || this.handlingBack || this.navigationPending !== null) return;
    this.handlingBack = true;
    const generation = ++this.backGeneration;
    const finish = (handled: boolean): void => {
      if (generation !== this.backGeneration || !this.handlingBack) return;
      this.handlingBack = false;
      if (this.backTimer !== -1) clearTimeout(this.backTimer);
      this.backTimer = -1;
      if (!handled && this.navigationPending === null && this.current(originalCore)) onHome();
    };
    // A stalled local document must not trap the user in a permanently consumed Back event.
    this.backTimer = setTimeout(() => finish(false), 3000);
    try {
      this.controller.runJavaScript(MANAGEMENT_BACK_SCRIPT).then((handled: string) => {
        finish(handled === 'true' || handled === '"true"');
      }).catch(() => finish(false));
    } catch { finish(false); }
  }

  private async reply(id: string, reply: ManagementReply, originalCore: Connector): Promise<boolean> {
    if (!this.current(originalCore)) return false;
    let serialized = JSON.stringify({ id, reply });
    if (serialized.length > 131072) serialized = JSON.stringify({ id, reply: { ok: false, error: 'responseTooLarge' } });
    const quoted = JSON.stringify(serialized).replace(/\u2028/g, '\\u2028').replace(/\u2029/g, '\\u2029');
    const script = "(function(){if(typeof window.__nfMobileReply!=='function')return false;window.__nfMobileReply(" + quoted + ');return true})()';
    try {
      const delivered = await this.controller.runJavaScript(script);
      return delivered === 'true' && this.current(originalCore);
    } catch { return false; }
  }

  close(): void {
    this.active = false; this.initialized = false;
    this.pending.clear(); this.navigationPending = null;
    this.handlingBack = false; this.backGeneration++;
    if (this.backTimer !== -1) clearTimeout(this.backTimer);
    this.backTimer = -1;
  }
}
