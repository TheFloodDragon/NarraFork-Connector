// Trusted ArkUI model; never register any of these operations as a Web method.
import { DownloadSnapshot } from './DownloadService';

export type CredentialSource = 'nativePassword' | 'savedPassword' | 'savedSession' | 'webViewSession' | null;
export interface AccountStatus {
  serverId: string; authEpoch: number; profile: string; credentialSource: CredentialSource;
  savedCredentialsSource: 'nativePassword' | null; credentialsSaved: boolean;
  startupAutoLogin: boolean; startupEligible: boolean; startupAttempted: boolean;
  webEnabled: boolean; nativeEnabled: boolean;
}
export interface StartupAttempt { attempt: number; action: 'restoreSession'; }
export interface ExportMethods { totp: boolean; backupCode: boolean; passkey: boolean; }
export interface OnlineShare { handle: number; messageId: string; blockId?: string; }
function checkedAccount(value: AccountStatus, id: string): AccountStatus {
  if (!value || value.serverId !== id || !validId(value.profile) || !Number.isSafeInteger(value.authEpoch) || value.authEpoch < 1 ||
      ![null,'nativePassword','savedPassword','savedSession','webViewSession'].includes(value.credentialSource) ||
      ![null,'nativePassword'].includes(value.savedCredentialsSource) || typeof value.credentialsSaved !== 'boolean' ||
      typeof value.startupAutoLogin !== 'boolean' || typeof value.startupEligible !== 'boolean' || typeof value.startupAttempted !== 'boolean' ||
      typeof value.webEnabled !== 'boolean' || typeof value.nativeEnabled !== 'boolean') throw new Error('BAD_ACCOUNT_STATUS');
  return { serverId: value.serverId, authEpoch: value.authEpoch, profile: value.profile, credentialSource: value.credentialSource,
    savedCredentialsSource: value.savedCredentialsSource, credentialsSaved: value.credentialsSaved, startupAutoLogin: value.startupAutoLogin,
    startupEligible: value.startupEligible, startupAttempted: value.startupAttempted, webEnabled: value.webEnabled, nativeEnabled: value.nativeEnabled };
}
export type LoginMode = 'web' | 'native' | null;
export type LoginState = 'locked' | 'cleanup' | 'disconnected' | 'offline' | 'checking' | 'verified' | 'unverified' |
  'webUnknown' | 'signedOut' | 'mfa' | 'expired' | 'unavailable' | 'mismatch';
export interface LoginSnapshot { loginMode: LoginMode; loginState: LoginState; verifiedAt: number | null; }
export interface Server {
  id: string; name: string; url: string; warnHttp?: boolean; profile: string; selected: boolean;
  authEpoch: number; userId: string | null; cleanup: 'logout' | 'remove' | null;
  // list supplies the read-only snapshot; allocation replies from older cores may omit it.
  loginMode?: LoginMode; loginState?: LoginState; verifiedAt?: number | null;
}
const LOGIN_STATES: LoginState[] = ['locked','cleanup','disconnected','offline','checking','verified','unverified',
  'webUnknown','signedOut','mfa','expired','unavailable','mismatch'];
function loginTime(value: number | null | undefined): boolean {
  return value === null || value === undefined || (Number.isSafeInteger(value) && (value as number) >= 0 && (value as number) <= 8640000000000000);
}
export function loginSnapshot(row: Server): LoginSnapshot {
  const mode = row.loginMode === 'web' || row.loginMode === 'native' ? row.loginMode : null;
  const supplied = LOGIN_STATES.includes(row.loginState as LoginState) ? row.loginState : undefined;
  // A retained userId identifies a binding, not a successful online sign-in.
  let state: LoginState = supplied === 'locked' ? 'locked' : row.cleanup ? 'cleanup' : !row.selected ? 'disconnected' :
    supplied ?? (mode === 'web' ? 'webUnknown' : row.userId ? 'unverified' : 'signedOut');
  if (state === 'verified' && (!row.userId || mode === null)) state = 'unverified';
  const stamp = row.verifiedAt;
  return { loginMode:mode, loginState:state, verifiedAt:loginTime(stamp) && typeof stamp === 'number' ? stamp : null };
}
export type Scalar = boolean | string | number;
export interface Setting { value: Scalar; source: string; override: Scalar | null; parentValue?: Scalar; active?: boolean; blockedReasons?: string[];
  type?: string; scope?: string; editable?: boolean; readOnly?: boolean;
  supported?: boolean; category?: string; advanced?: boolean; }
export interface Policy { revision: number; scope: string; serverId?: string | null; settings: Record<string, Setting>; blockedReasons: string[];
  editable?: boolean; readOnly?: boolean; }
export interface ProxyConfig { mode: 'direct' | 'http' | 'socks5'; host?: string; port?: number; }
export interface ProxyStatus extends ProxyConfig { hasCredentials?: boolean; }
export interface ProxyCredentials { username: string; password: string; }
export interface NetworkSettings { proxy: ProxyStatus; activeProxy: ProxyStatus; restartRequired: boolean; }
export interface Assets { serverId: string; items: number; bytes: number; pins: number; coverage: string; }
export type NoticeCategory = 'outline' | 'plan' | 'waiting' | 'chat' | 'other';
export const NOTIFICATION_KEYS: string[] = ['systemNotifications','notifyServer','notifyOutline','notifyPlan','notifyWaiting','notifyChat','sound'];
export function notificationSettingAvailable(key: string, setting: Setting | undefined, server: boolean): boolean {
  return NOTIFICATION_KEYS.includes(key) && !!setting && typeof setting.value === 'boolean' && setting.type === 'boolean' &&
    setting.scope === (key === 'systemNotifications' ? 'globalOnly' : 'both') && (!server || key !== 'systemNotifications');
}
export function noticeCategory(kind: string | undefined, detail: string | undefined): NoticeCategory {
  if (detail === 'outline' || detail === 'plan') return detail;
  return kind === 'chat' ? 'chat' : kind === 'waiting' ? 'waiting' : 'other';
}
export function notificationPolicyReply(policy: Policy, serverId: string = ''): boolean {
  return !!policy && policy.scope === (serverId ? 'server' : 'global') && policy.serverId === (serverId || null) &&
    Number.isSafeInteger(policy.revision) && policy.revision >= 0 && !!policy.settings && typeof policy.settings === 'object' && !Array.isArray(policy.settings);
}
export function notificationSwitch(policy: Policy, key: string): boolean {
  const setting = policy?.settings?.[key];
  return notificationSettingAvailable(key,setting,policy?.scope === 'server') && setting?.value === true;
}
export function notificationCategoryAllowed(policy: Policy, category: NoticeCategory): boolean {
  const key = category === 'outline' ? 'notifyOutline' : category === 'plan' ? 'notifyPlan' : category === 'chat' ? 'notifyChat' : 'notifyWaiting';
  return notificationSwitch(policy,'notifyServer') && notificationSwitch(policy,key);
}
export interface InboxItem { actionId: string; kind: string; detail?: string; read: boolean; resolved: boolean; }
export interface Inbox { locked: boolean; items: InboxItem[]; }
export interface NoticeBinding { serverId: string; profile: string; authEpoch: number; actionId: string; }
export interface NoticeRoute { serverId: string; profile: string; authEpoch: number; narratorId: string; }
interface NoticeHint { status: string; serverId?: string; actionId?: string; authEpoch?: number; }
interface CheckedNotice { status: string; targetKind?: string; targetId?: string; spaceId?: string; pendingId?: string; }
export interface NoticeNotification { actionId: string; category: NoticeCategory; }
export interface NoticeBatch { actionIds: string[]; withdrawnActionIds: string[]; notifications: NoticeNotification[]; }
interface RawNoticeNotification { actionId: string; kind?: string; detail?: string; }
interface RawNoticeBatch { actionIds: string[]; withdrawnActionIds: string[]; notifications?: RawNoticeNotification[]; }
interface ServiceStatus { verified: boolean; authEpoch: number; legacySocketConsent?: boolean; }
interface StreamingStatus { allowed: boolean; }
export interface ReaderBlock { kind: string; text?: string; }
export interface ReaderRow { id: string; stream: string; role: string; seq: number; time: string | number | null; blocks: ReaderBlock[]; }
export interface ReaderPage { status: string; source?: 'online' | 'cache'; confirmedAt: number | null; expiresAt?: number | null; rows: ReaderRow[]; beforeSeq: number | null; anchorLost: boolean; onlineShares?: OnlineShare[]; }
export interface ReaderPane { serverId: string; narratorId: string; paneHandle: number; }
interface ReaderOpenReply { paneHandle: number | null; preview: ReaderPage; }
export interface ReaderOpen { pane: ReaderPane | null; preview: ReaderPage; }
export interface RecentNarrator { narratorId: string; lastViewedAt: number; trackingUntil: number | null; }
interface ReaderRecentReply { items: RecentNarrator[]; preparedUnread?: string[]; }
export interface ReaderDirectory { items: RecentNarrator[]; preparedUnread: string[]; }
export interface DeviceFacts { foreground: boolean; locked: boolean; eligible: boolean; online: boolean; metered: boolean; notificationPermission: boolean; minuteOfDay: number; }
export interface Bridge {
  open(dir: string): Promise<string>; call(handle: string, request: string): Promise<string>;
  callNative(handle: string, request: string): Promise<string>; close(handle: string): Promise<void>;
}
export interface SecretBridge {
  auth(h:string,id:string,epoch:number,user:Uint8Array,pass:Uint8Array,consent:boolean):Promise<number>;
  mfa(h:string,id:string,epoch:number,method:number,code:Uint8Array,consent:boolean):Promise<number>;
  restore(h:string,id:string,epoch:number,token:Uint8Array,consent:boolean):Promise<number>;
  cacheKey(h:string,id:string,epoch:number,key:Uint8Array,consent:boolean):Promise<number>;
  session(h:string,id:string,epoch:number,consent:boolean):Promise<Uint8Array>;
  startupRestore?(h:string,id:string,epoch:number,attempt:number,token:Uint8Array):Promise<number>;
  startupAuth?(h:string,id:string,epoch:number,attempt:number,user:Uint8Array,pass:Uint8Array):Promise<number>;
  credentialsSaved?(h:string,id:string,epoch:number,hasUsername:boolean,hasPassword:boolean,consent:boolean):Promise<number>;
  downloadStart?(h:string,id:string,epoch:number,profile:string,target:Uint8Array,fd:number,limit:number,consent:boolean):Promise<string>;
  downloadStatus?(h:string,job:string):Promise<string>;
  downloadCancel?(h:string,job:string):Promise<number>;
  downloadRelease?(h:string,job:string):Promise<number>;
  downloadCommit?(h:string,job:string):Promise<number>;
  cancelAuth?(h:string,id:string,epoch:number):Promise<number>;
  exportMethods?(h:string,id:string,epoch:number,profile:string,consent:boolean):Promise<string>;
  exportDownload?(h:string,id:string,epoch:number,profile:string,selection:number,method:number,password:Uint8Array,code:Uint8Array,passphrase:Uint8Array,fd:number,limit:number,consent:boolean):Promise<string>;
  readerShareDownload?(h:string,id:string,epoch:number,profile:string,narrator:string,shareHandle:number,fd:number,limit:number,consent:boolean):Promise<string>;
}
export interface Isolation {
  canOpen(id: string, profile: string): boolean; clear(id: string, profile: string): Promise<boolean>;
  noteNew(id: string, profile: string): Promise<void>; neverMounted(id: string, profile: string): Promise<boolean>;
  forgetProof(id: string, profile: string): Promise<void>;
  clearSecrets(id: string, profile: string): Promise<void>; clearAlerts(id: string, profile: string): Promise<void>;
}
interface Command { op: string; startupAutoLogin?: boolean; proxy?: ProxyConfig; credentials?: ProxyCredentials | null; serverId?: string; name?: string; url?: string; profile?: string; authEpoch?: number; scope?: string; expectedRevision?: number; patch?: Record<string, Scalar | null>; actionId?: string; narratorId?: string; paneHandle?: number; beforeSeq?: number; manual?: boolean; allow?: boolean; selected?: boolean; visiblePanes?: number; verified?: boolean; foreground?: boolean; locked?: boolean; eligible?: boolean; online?: boolean; metered?: boolean; notificationPermission?: boolean; minuteOfDay?: number; }
interface Reply<T> { ok: boolean; data?: T; error?: string; }
export function validId(id: string): boolean { return typeof id === 'string' && id.length === 32 && /^[a-f0-9]{32}$/.test(id); }
// Presentation only: the core remains responsible for validating and canonicalizing service URLs.
interface HttpInspection { warnHttp: boolean; }
export function showHttpWarning(url: string, warnHttp?: boolean): boolean { return /^http:/i.test(url.trim()) && warnHttp !== false; }
function validProxy(proxy: ProxyStatus, status: boolean = false): boolean {
  if (!proxy || typeof proxy !== 'object' || Array.isArray(proxy)) return false;
  const keys = Object.keys(proxy);
  if (proxy.mode === 'direct') return keys.length === 1 && keys[0] === 'mode';
  const authenticated = status && proxy.hasCredentials === true;
  return (proxy.mode === 'http' || proxy.mode === 'socks5') && keys.length === (authenticated ? 4 : 3) &&
    keys.every((key: string): boolean => ['mode','host','port'].includes(key) || (authenticated && key === 'hasCredentials')) &&
    typeof proxy.host === 'string' && proxy.host.length > 0 && proxy.host.length <= 1024 &&
    !/[\s\u0000-\u001f\u007f-\u009f/\\@?#%\[\]]/.test(proxy.host) &&
    typeof proxy.port === 'number' && Number.isSafeInteger(proxy.port) && proxy.port >= 1 && proxy.port <= 65535;
}
function copyProxy(proxy: ProxyConfig): ProxyConfig {
  return proxy.mode === 'direct' ? { mode: 'direct' } : { mode: proxy.mode, host: proxy.host, port: proxy.port };
}
function copyProxyStatus(proxy: ProxyStatus): ProxyStatus {
  const copy: ProxyStatus = copyProxy(proxy);
  if (proxy.hasCredentials === true) copy.hasCredentials = true;
  return copy;
}
function validCredentialText(value: string): boolean {
  if (typeof value !== 'string' || !value.length || value.length > 255 || /[\u0000-\u001f\u007f-\u009f]/.test(value)) return false;
  let bytes = 0;
  for (const character of value) {
    const unit = character.charCodeAt(0);
    if (character.length === 2) bytes += 4;
    else if (unit >= 0xd800 && unit <= 0xdfff) return false;
    else bytes += unit < 0x80 ? 1 : (unit < 0x800 ? 2 : 3);
  }
  return bytes <= 255;
}
export function proxyCredentialInput(mode: string, username: string, password: string): ProxyCredentials {
  if ((mode !== 'http' && mode !== 'socks5') || !validCredentialText(username) || !validCredentialText(password) ||
      (mode === 'http' && username.includes(':'))) throw new Error('INVALID_PROXY_CREDENTIALS');
  return { username, password };
}
export function proxyInput(mode: string, address: string, port: string): ProxyConfig {
  if (mode === 'direct') return { mode: 'direct' };
  if (mode !== 'http' && mode !== 'socks5') throw new Error('INVALID_PROXY');
  let hostname = address.trim();
  if (hostname.startsWith('[') && hostname.endsWith(']') && hostname.includes(':')) hostname = hostname.slice(1,-1);
  const proxy: ProxyConfig = { mode, host: hostname, port: Number(port.trim()) };
  if (!/^\d{1,5}$/.test(port.trim()) || !validProxy(proxy)) throw new Error('INVALID_PROXY');
  return proxy; // DNS/IP validity and normalization are checked by Rust before persistence.
}
function checkedNetwork(value: NetworkSettings): NetworkSettings {
  if (!value || typeof value !== 'object' || Array.isArray(value) || Object.keys(value).length !== 3 ||
      !validProxy(value.proxy, true) || !validProxy(value.activeProxy, true) || typeof value.restartRequired !== 'boolean') throw new Error('BAD_NETWORK_SETTINGS');
  const same = value.proxy.mode === value.activeProxy.mode && (value.proxy.mode === 'direct' ||
    (value.proxy.host === value.activeProxy.host && value.proxy.port === value.activeProxy.port &&
      value.proxy.hasCredentials === value.activeProxy.hasCredentials));
  // A replacement may keep the same public fields and take effect only after restart.
  if ((!same && !value.restartRequired) || (same && value.proxy.hasCredentials !== true && value.restartRequired)) throw new Error('BAD_NETWORK_SETTINGS');
  return { proxy: copyProxyStatus(value.proxy), activeProxy: copyProxyStatus(value.activeProxy), restartRequired: value.restartRequired };
}
function validServer(s: Server): boolean {
  return !!s && validId(s.id) && validId(s.profile) && typeof s.name === 'string' && typeof s.url === 'string' &&
    typeof s.selected === 'boolean' && Number.isSafeInteger(s.authEpoch) && s.authEpoch >= 0 &&
    (s.userId === null || typeof s.userId === 'string') && (s.cleanup === null || s.cleanup === 'remove' || s.cleanup === 'logout') &&
    (s.loginMode === undefined || s.loginMode === null || s.loginMode === 'web' || s.loginMode === 'native') &&
    (s.loginState === undefined || LOGIN_STATES.includes(s.loginState)) && loginTime(s.verifiedAt);
}
const MAX_READER_SECONDS = 32503680000;
function validNarrator(narrator: string): boolean { return typeof narrator === 'string' && narrator.length > 0 && narrator.length <= 128 && !/[^A-Za-z0-9_-]/.test(narrator); }
function wireInteger(value: number): boolean { return Number.isSafeInteger(value) && value > 0; }
export function lockedPage(): ReaderPage { return { status: 'locked', confirmedAt: null, rows: [], beforeSeq: null, anchorLost: false }; }
// The core's display lease is independent of both manual tracking and the offline preference.
export function displayLeaseMs(page: ReaderPage, now: number): number {
  if (!['online','offline','syncing'].includes(page.status) || page.confirmedAt === null || !wireInteger(page.confirmedAt) ||
      page.confirmedAt > MAX_READER_SECONDS || page.confirmedAt * 1000 > now) return 0;
  const expires = page.expiresAt;
  if (expires === undefined || expires === null) {
    return page.status === 'online' && page.source === undefined ? Math.max(0, page.confirmedAt * 1000 + 60000 - now) : 0;
  }
  return wireInteger(expires) && expires <= MAX_READER_SECONDS ? Math.max(0, expires * 1000 - now) : 0;
}
export function displayPage(page: ReaderPage, allowOnlineShares: boolean = false): ReaderPage {
  if (!page || !['firstSync','syncing','offline','locked','lostAccess','unavailable','online'].includes(page.status)) return lockedPage();
  if (!['online','offline','syncing'].includes(page.status) || !Number.isSafeInteger(page.confirmedAt) || !Array.isArray(page.rows)) {
    return { status: page.status, confirmedAt: null, rows: [], beforeSeq: null, anchorLost: !!page.anchorLost };
  }
  // Only the verified core may project rows. Never render raw objects, markup, tool parameters, or arbitrary new block types.
  if (page.rows.length > 100 || page.rows.some(row => !row || typeof row.id !== 'string' || typeof row.stream !== 'string' ||
      typeof row.role !== 'string' || !Array.isArray(row.blocks) || row.blocks.length > 1024)) return lockedPage();
  const source = page.source === 'cache' || page.source === 'online' ? page.source : undefined;
  const rendered: ReaderPage = { status: page.status, source, confirmedAt: page.confirmedAt, expiresAt: page.expiresAt,
    beforeSeq: page.beforeSeq !== null && wireInteger(page.beforeSeq) ? page.beforeSeq : null,
    anchorLost: !!page.anchorLost, rows: page.rows.map(row => ({ id: row.id, stream: row.stream, role: row.role,
      seq: row.seq, time: row.time, blocks: row.blocks.map(block => block && block.kind === 'text' && typeof block.text === 'string' ?
        { kind: 'text', text: block.text } : { kind: block && block.kind === 'tool' ? 'tool' : 'unknown' }) })) };
  if (allowOnlineShares && source === 'online' && ['online','syncing'].includes(page.status) && Array.isArray(page.onlineShares) && page.onlineShares.length <= 100) {
    const seen = new Set<number>();
    rendered.onlineShares = page.onlineShares.filter(share => {
      if (!share || !wireInteger(share.handle) || seen.has(share.handle) || typeof share.messageId !== 'string' || !share.messageId.length || share.messageId.length > 256 ||
          /[\u0000-\u001f\u007f]/.test(share.messageId) || !page.rows.some(row => row.id === share.messageId) ||
          (share.blockId !== undefined && (typeof share.blockId !== 'string' || !share.blockId.length || share.blockId.length > 256 || /[\u0000-\u001f\u007f]/.test(share.blockId)))) return false;
      seen.add(share.handle); return true;
    }).map(share => ({ handle:share.handle, messageId:share.messageId, blockId:share.blockId }));
  }
  return rendered;
}
export class Connector {
  private handle = '';
  private stopped = false;
  private appearanceRevision = -1;
  private noticeRevisions: Map<string, number> = new Map();
  private authOwners: Map<string, Server> = new Map();
  private tail: Promise<void> = Promise.resolve();
  private trackAuth(row: Server): Server {
    const owned: Server = { id:row.id, profile:row.profile, authEpoch:row.authEpoch, userId:row.userId, url:row.url, name:'', selected:row.selected, cleanup:row.cleanup };
    this.authOwners.set(row.id,owned); return owned;
  }
  private finishAuth(owner: Server, result: number): void {
    // Retain pending MFA until completion or a real lifecycle revocation.
    if (result !== 1 && this.authOwners.get(owner.id) === owner) this.authOwners.delete(owner.id);
  }
  private async authRun(row: Server, invoke: () => Promise<number>): Promise<number> {
    const owner = this.trackAuth(row); let result = -2;
    try {
      result = await invoke();
      return this.authOwners.get(owner.id) === owner ? result : -2;
    } finally { this.finishAuth(owner,result); }
  }
  async cancelInteractiveAuth(): Promise<void> {
    const owners = Array.from(this.authOwners.values()); this.authOwners.clear();
    await Promise.all(owners.map(row => this.cancelAuth(row).then(() => {}, () => {})));
  }
  constructor(private bridge: Bridge, private isolation: Isolation, private binary?: SecretBridge) {}
  private exclusive<T>(run: () => Promise<T>): Promise<T> {
    const result = this.tail.then(run);
    this.tail = result.then(() => {}, () => {});
    return result;
  }
  private async ask<T>(request: Command, native: boolean = false): Promise<T> {
    if (!this.handle || this.stopped) throw new Error('HOST_CLOSED');
    const body = JSON.stringify(request);
    const text = native ? await this.bridge.callNative(this.handle, body) : await this.bridge.call(this.handle, body);
    const reply: Reply<T> = JSON.parse(text);
    if (reply.ok !== true) throw new Error(typeof reply.error === 'string' && /^[a-zA-Z0-9_]{1,64}$/.test(reply.error) ? reply.error : 'CORE_ERROR');
    return reply.data as T;
  }
  async start(dir: string): Promise<void> {
    return this.exclusive(async () => {
      if (this.stopped) throw new Error('HOST_CLOSED');
      if (!this.handle) this.handle = await this.bridge.open(dir);
      for (const row of await this.list()) {
        if (row.cleanup) { try { await this.finish(row); } catch { /* The persisted tombstone stays inaccessible. */ } }
      }
    });
  }
  stop(): Promise<void> {
    this.stopped = true; this.authOwners.clear();
    return this.exclusive(async () => { const handle = this.handle; this.handle = ''; if (handle) await this.bridge.close(handle); });
  }
  acceptGlobalAppearance(policy: Policy): boolean {
    if (!this.handle || this.stopped || !policy || policy.scope !== 'global' || policy.serverId !== null ||
        !Number.isSafeInteger(policy.revision) || policy.revision < 0 || policy.revision < this.appearanceRevision ||
        !policy.settings || typeof policy.settings !== 'object' || Array.isArray(policy.settings)) return false;
    this.appearanceRevision = policy.revision;
    return true;
  }
  acceptNotificationPolicy(policy: Policy): boolean {
    const id = policy?.scope === 'server' ? policy.serverId : '';
    if (!this.handle || this.stopped || typeof id !== 'string' || (id !== '' && !validId(id)) ||
        !notificationPolicyReply(policy,id) || policy.revision < (this.noticeRevisions.get(id) ?? -1)) return false;
    this.noticeRevisions.set(id,policy.revision); return true;
  }
  async list(): Promise<Server[]> {
    const items = await this.ask<Server[]>({ op: 'list' });
    if (!Array.isArray(items) || !items.every(validServer)) throw new Error('BAD_SERVER_RECORD');
    return items;
  }
  private async row(id: string): Promise<Server> {
    const row = (await this.list()).find(item => item.id === id);
    if (!row) throw new Error('SERVER_MISSING');
    return row;
  }
  async allocation(base: Server): Promise<Server | null> {
    if (!validServer(base) || !base.selected || base.cleanup || this.stopped) return null;
    const now = await this.row(base.id);
    return now.selected && !now.cleanup && now.profile === base.profile && now.authEpoch === base.authEpoch &&
      (!base.userId || base.userId === now.userId) ? now : null;
  }
  async signIn(row: Server, user: Uint8Array, pass: Uint8Array, live: () => boolean): Promise<number> {
    try { if (!this.binary || !live() || !await this.allocation(row) || !live()) return -2;
      const result = this.authRun(row,() => this.binary!.auth(this.handle,row.id,row.authEpoch,user,pass,true)); user.fill(0); pass.fill(0); return await result; }
    finally { user.fill(0); pass.fill(0); }
  }
  async challenge(row: Server, method: number, code: Uint8Array, live: () => boolean): Promise<number> {
    try { if (!this.binary || !live() || !await this.allocation(row) || !live()) return -2;
      const result = this.authRun(row,() => this.binary!.mfa(this.handle,row.id,row.authEpoch,method,code,true)); code.fill(0); return await result; }
    finally { code.fill(0); }
  }
  async resumeSession(row: Server, token: Uint8Array, live: () => boolean): Promise<number> {
    try { if (!this.binary || !live() || !await this.allocation(row) || !live()) return -2;
      const result = this.authRun(row,() => this.binary!.restore(this.handle,row.id,row.authEpoch,token,true)); token.fill(0); return await result; }
    finally { token.fill(0); }
  }
  async mountKey(row: Server, key: Uint8Array, live: () => boolean): Promise<number> {
    try { if (!this.binary || !live() || !await this.bound(row) || !live()) return -2;
      const result = this.binary.cacheKey(this.handle,row.id,row.authEpoch,key,true); key.fill(0); return await result; }
    finally { key.fill(0); }
  }
  async copyVerifiedSession(row: Server, live: () => boolean): Promise<Uint8Array> {
    if (!this.binary || !live() || !await this.bound(row) || !live()) throw new Error('STALE_SCOPE');
    const bytes = await this.binary.session(this.handle,row.id,row.authEpoch,true);
    try { if (!live() || !await this.bound(row) || !live()) throw new Error('STALE_SCOPE'); return bytes; }
    catch { bytes.fill(0); throw new Error('STALE_SCOPE'); }
  }
  async cancelAuth(row: Server): Promise<number> {
    const owner = this.authOwners.get(row.id);
    if (owner && owner.profile === row.profile && owner.authEpoch === row.authEpoch) this.authOwners.delete(row.id);
    if (!this.binary?.cancelAuth || !this.handle || this.stopped || !validId(row.id) || !wireInteger(row.authEpoch)) return -1;
    return this.binary.cancelAuth(this.handle,row.id,row.authEpoch);
  }
  async exportMethods(row: Server, live: () => boolean): Promise<ExportMethods> {
    if (!this.binary?.exportMethods || !live() || !await this.verified(row) || !live()) throw new Error('EXPORT_UNAVAILABLE');
    const reply: Reply<ExportMethods> = JSON.parse(await this.binary.exportMethods(this.handle,row.id,row.authEpoch,row.profile,true));
    const methods = reply.data;
    if (reply.ok !== true || !methods || typeof methods.totp !== 'boolean' || typeof methods.backupCode !== 'boolean' || typeof methods.passkey !== 'boolean' ||
        !live() || !await this.bound(row) || !live()) throw new Error('EXPORT_METHODS_UNAVAILABLE');
    return { totp:methods.totp, backupCode:methods.backupCode, passkey:methods.passkey };
  }
  private async acceptPreparedDownload(pending: Promise<string>, row: Server, handle: string, live: () => boolean): Promise<string> {
    let job = '';
    try {
      job = await pending;
      if (!/^dj-[1-9][0-9]{0,19}$/.test(job) || !live() || this.stopped || this.handle !== handle || !await this.bound(row) || !live()) throw new Error('DOWNLOAD_UNAVAILABLE');
      return job;
    } catch {
      if (job && this.binary) {
        try { await this.binary.downloadCancel?.(handle,job); } catch {}
        try { await this.binary.downloadRelease?.(handle,job); } catch {}
      }
      throw new Error('DOWNLOAD_UNAVAILABLE');
    }
  }
  async exportDownload(row: Server, selection: number, method: number, password: Uint8Array, code: Uint8Array, passphrase: Uint8Array,
    fd: number, limit: number, live: () => boolean): Promise<string> {
    try {
      const providers = (selection & 4) !== 0;
      if (!this.binary?.exportDownload || !Number.isSafeInteger(selection) || selection < 1 || selection > 7 || !Number.isSafeInteger(fd) || fd < 0 || !wireInteger(limit) ||
          (providers ? ![1,2].includes(method) || !password.byteLength || password.byteLength > 4096 || !code.byteLength || code.byteLength > 128 ||
            !passphrase.byteLength || passphrase.byteLength > 4096 : method !== 0 || password.byteLength !== 0 || code.byteLength !== 0 || passphrase.byteLength !== 0) ||
          !live() || !await this.verified(row) || !live()) throw new Error('EXPORT_UNAVAILABLE');
      const handle = this.handle;
      const pending = this.binary.exportDownload(handle,row.id,row.authEpoch,row.profile,selection,method,password,code,passphrase,fd,limit,true);
      password.fill(0); code.fill(0); passphrase.fill(0);
      return await this.acceptPreparedDownload(pending,row,handle,live);
    } finally { password.fill(0); code.fill(0); passphrase.fill(0); }
  }
  async readerShareDownload(row: Server, narrator: string, shareHandle: number, fd: number, limit: number, live: () => boolean): Promise<string> {
    if (!this.binary?.readerShareDownload || !validNarrator(narrator) || !wireInteger(shareHandle) || !Number.isSafeInteger(fd) || fd < 0 || !wireInteger(limit) ||
        !live() || !await this.verified(row) || !live()) throw new Error('SHARE_UNAVAILABLE');
    const handle = this.handle;
    return this.acceptPreparedDownload(this.binary.readerShareDownload(handle,row.id,row.authEpoch,row.profile,narrator,shareHandle,fd,limit,true),row,handle,live);
  }
  async account(id: string): Promise<AccountStatus> {
    if (!validId(id)) throw new Error('INVALID_SERVER');
    return checkedAccount(await this.ask<AccountStatus>({ op:'account.get', serverId:id }),id);
  }
  async configureAccount(row: Server, enabled: boolean): Promise<AccountStatus> {
    const now = await this.row(row.id);
    if (typeof enabled !== 'boolean' || now.cleanup || now.profile !== row.profile || now.authEpoch !== row.authEpoch) throw new Error('STALE_SCOPE');
    return checkedAccount(await this.ask<AccountStatus>({ op:'account.configure', serverId:row.id, authEpoch:row.authEpoch,
      startupAutoLogin:enabled }),row.id);
  }
  async beginStartup(row: Server, live: () => boolean): Promise<StartupAttempt> {
    if (!this.binary?.startupRestore || !this.binary?.startupAuth || !live()) throw new Error('STARTUP_UNAVAILABLE');
    const now = await this.row(row.id);
    // Selection is deliberately not required: account.startup selects only the granted startup scope.
    if (!live() || now.cleanup || now.profile !== row.profile || now.authEpoch !== row.authEpoch || now.userId !== row.userId) throw new Error('STALE_SCOPE');
    const reply = await this.ask<StartupAttempt>({ op:'account.startup', serverId:row.id, authEpoch:row.authEpoch },true);
    if (!reply || reply.action !== 'restoreSession' || !wireInteger(reply.attempt) || !live()) throw new Error('STARTUP_UNAVAILABLE');
    return { attempt:reply.attempt, action:'restoreSession' };
  }
  async startupRestore(row: Server, attempt: number, token: Uint8Array, live: () => boolean): Promise<number> {
    try {
      if (!this.binary?.startupRestore || !wireInteger(attempt) || !live() || !await this.allocation(row) || !live()) return -2;
      const pending = this.authRun(row,() => this.binary!.startupRestore!(this.handle,row.id,row.authEpoch,attempt,token)); token.fill(0);
      return await pending;
    } finally { token.fill(0); }
  }
  async startupAuth(row: Server, attempt: number, username: Uint8Array, password: Uint8Array, live: () => boolean): Promise<number> {
    try {
      if (!this.binary?.startupAuth || !wireInteger(attempt) || !live() || !await this.allocation(row) || !live()) return -2;
      const pending = this.authRun(row,() => this.binary!.startupAuth!(this.handle,row.id,row.authEpoch,attempt,username,password)); username.fill(0); password.fill(0);
      return await pending;
    } finally { username.fill(0); password.fill(0); }
  }
  async recordCredentials(row: Server, saved: boolean, live: () => boolean): Promise<number> {
    if (!this.binary?.credentialsSaved || !live()) return -2;
    const now = await this.row(row.id);
    if (!live() || now.cleanup || now.profile !== row.profile || now.authEpoch !== row.authEpoch || now.userId !== row.userId ||
        (saved && !await this.verified(row)) || !live()) return -2;
    return this.binary.credentialsSaved(this.handle,row.id,row.authEpoch,saved,saved,true);
  }
  async startDownload(row: Server, target: Uint8Array, fd: number, limit: number, live: () => boolean): Promise<string> {
    let job = '';
    const handle = this.handle;
    try {
      if (!this.binary?.downloadStart || !Number.isSafeInteger(fd) || fd < 0 || !wireInteger(limit) ||
          target.byteLength < 1 || target.byteLength > 8192 || !live() || !await this.allocation(row) || !live()) throw new Error('DOWNLOAD_UNAVAILABLE');
      const pending = this.binary.downloadStart(handle,row.id,row.authEpoch,row.profile,target,fd,limit,true); target.fill(0);
      job = await pending;
      if (!/^dj-[1-9][0-9]{0,19}$/.test(job)) throw new Error('BAD_DOWNLOAD_JOB');
      if (!live() || this.handle !== handle || this.stopped || !await this.allocation(row) || !live()) throw new Error('STALE_SCOPE');
      return job;
    } catch {
      if (job && this.binary) {
        try { await this.binary.downloadCancel?.(handle,job); } catch {}
        try { await this.binary.downloadRelease?.(handle,job); } catch {}
      }
      throw new Error('DOWNLOAD_UNAVAILABLE');
    } finally { target.fill(0); }
  }
  async downloadStatus(job: string): Promise<DownloadSnapshot> {
    if (!this.binary?.downloadStatus || !this.handle || this.stopped || !/^dj-[1-9][0-9]{0,19}$/.test(job)) throw new Error('DOWNLOAD_UNAVAILABLE');
    const reply: Reply<DownloadSnapshot> = JSON.parse(await this.binary.downloadStatus(this.handle,job));
    const value = reply.data;
    if (reply.ok !== true || !value || !wireInteger(value.id) || !validId(value.serverId) || !validId(value.profile) || !wireInteger(value.authEpoch) ||
        !['queued','receiving','ready','completed','failed','cancelled'].includes(value.state) || typeof value.filename !== 'string' || value.filename.length > 512 ||
        !Number.isSafeInteger(value.received) || value.received < 0 || (value.total !== null && (!Number.isSafeInteger(value.total) || value.total < value.received)) ||
        (value.errorCode !== null && (typeof value.errorCode !== 'string' || !/^[A-Za-z0-9_]{1,64}$/.test(value.errorCode)))) throw new Error('BAD_DOWNLOAD_STATUS');
    return { id:value.id, serverId:value.serverId, authEpoch:value.authEpoch, profile:value.profile, state:value.state,
      filename:value.filename, received:value.received, total:value.total, errorCode:value.errorCode };
  }
  async cancelDownload(job: string): Promise<number> {
    if (!this.binary?.downloadCancel || !this.handle || this.stopped || !/^dj-[1-9][0-9]{0,19}$/.test(job)) return -1;
    return this.binary.downloadCancel(this.handle,job);
  }
  async releaseDownload(job: string): Promise<number> {
    if (!this.binary?.downloadRelease || !this.handle || this.stopped || !/^dj-[1-9][0-9]{0,19}$/.test(job)) return -1;
    return this.binary.downloadRelease(this.handle,job);
  }
  async commitDownload(job: string): Promise<number> {
    if (!this.binary?.downloadCommit || !this.handle || this.stopped || !/^dj-[1-9][0-9]{0,19}$/.test(job)) return -1;
    return this.binary.downloadCommit(this.handle,job);
  }
  async inspectHttp(raw: string): Promise<boolean> {
    const url = raw.trim();
    if (!showHttpWarning(url)) return false;
    if (url.length > 2048 || /[@?#]/.test(url)) return true;
    try {
      const result = await this.ask<HttpInspection>({ op: 'network.inspect', url });
      return result?.warnHttp !== false;
    } catch { return true; }
  }
  add(url: string, name: string): Promise<Server> {
    return this.exclusive(async () => {
      const before = await this.list();
      const row = await this.ask<Server>({ op: 'add', url: url.trim(), name: name.trim() });
      if (!validServer(row)) throw new Error('BAD_SERVER_RECORD');
      // A positive birth receipt, never an inference from a missing profile/file. The singleton manager owns every allocation.
      if (!before.some(item => item.id === row.id) && !row.cleanup) await this.isolation.noteNew(row.id, row.profile);
      return row;
    });
  }
  rename(id: string, name: string): Promise<void> { return this.exclusive(async () => { await this.ask({ op: 'rename', serverId: id, name: name.trim() }); }); }
  select(id: string, choice: boolean): Promise<void> {
    return this.exclusive(async () => {
      await this.ask({ op: choice ? 'connect' : 'disconnect', serverId: id });
      await this.scope(id, choice, 0);
    });
  }
  supports(row: Server): boolean { return validServer(row) && !row.cleanup && this.isolation.canOpen(row.id, row.profile); }
  openPane(id: string): Promise<Server> {
    return this.exclusive(async () => {
      const old = await this.row(id);
      if (!old.selected || !this.supports(old)) throw new Error('PARTITION_UNVERIFIED');
      // Revocation is flushed before any controller can be constructed; a crash here only loses the cheap cleanup path.
      await this.isolation.forgetProof(id, old.profile);
      const opened = await this.ask<Server>({ op: 'open', serverId: id });
      if (!validServer(opened) || !opened.selected || opened.id !== id || opened.profile !== old.profile || opened.authEpoch !== old.authEpoch || !this.supports(opened)) throw new Error('STALE_SCOPE');
      await this.scope(id, true, 1);
      return opened;
    });
  }
  async scope(id: string, selected: boolean, panes: number): Promise<void> {
    // No trusted page handshake: a visible WebView is never evidence of a verified account.
    await this.ask({ op: 'device.scope', serverId: id, selected, visiblePanes: panes, verified: false }, true);
  }
  async facts(f: DeviceFacts): Promise<void> {
    await this.ask({ op: 'device.update', foreground: f.foreground, locked: f.locked, eligible: f.eligible,
      online: f.online, metered: f.metered, notificationPermission: f.notificationPermission, minuteOfDay: f.minuteOfDay }, true);
  }
  cleanup(id: string, kind: 'logout' | 'remove' | 'retry', hide: () => void): Promise<void> {
    return this.exclusive(async () => {
      if (kind !== 'retry') await this.ask({ op: kind, serverId: id });
      hide(); // Durable intent first, and no mounted view when native erasure starts.
      const row = await this.row(id);
      if (!row.cleanup) throw new Error('NO_CLEANUP_INTENT');
      await this.finish(row);
    });
  }
  private async finish(row: Server): Promise<void> {
    if (!validServer(row) || !row.cleanup) throw new Error('NO_CLEANUP_INTENT');
    await this.ask({ op: 'device.revoke', serverId: row.id, authEpoch: row.authEpoch }, true);
    let alerts = false, secrets = false, site = false;
    try { await this.isolation.clearAlerts(row.id, row.profile); alerts = true; } catch { /* retry */ }
    try { await this.isolation.clearSecrets(row.id, row.profile); secrets = true; } catch { /* retry */ }
    try { site = await this.isolation.neverMounted(row.id, row.profile) || await this.isolation.clear(row.id, row.profile); } catch { /* retry */ }
    if (!alerts || !secrets || !site) throw new Error('CLEANUP_PENDING');
    await this.ask({ op: 'cleaned', serverId: row.id, profile: row.profile, authEpoch: row.authEpoch }, true);
    await this.isolation.forgetProof(row.id, row.profile);
    if (row.cleanup === 'logout') {
      const next = await this.row(row.id);
      if (next.profile !== row.profile && next.cleanup === null) await this.isolation.noteNew(next.id, next.profile);
    }
  }
  async network(): Promise<NetworkSettings> { return checkedNetwork(await this.ask<NetworkSettings>({ op: 'network.get' })); }
  async setNetwork(proxy: ProxyConfig, credentials?: ProxyCredentials | null): Promise<NetworkSettings> {
    if (!validProxy(proxy)) throw new Error('INVALID_PROXY');
    const update: Command = { op: 'network.set', proxy: copyProxy(proxy) };
    if (credentials === null) update.credentials = null;
    else if (credentials !== undefined) {
      if (typeof credentials !== 'object' || Array.isArray(credentials) ||
        Object.keys(credentials).length !== 2) throw new Error('INVALID_PROXY_CREDENTIALS');
      update.credentials = proxyCredentialInput(proxy.mode, credentials.username, credentials.password);
    }
    return checkedNetwork(await this.ask<NetworkSettings>(update));
  }
  policy(id: string = ''): Promise<Policy> { return this.ask({ op: 'policy.get', scope: id ? 'server' : 'global', serverId: id || undefined }); }
  async setting(id: string, rev: number, key: string, value: Scalar | null): Promise<void> {
    const patch: Record<string, Scalar | null> = {}; patch[key] = value;
    await this.ask({ op: 'policy.set', scope: id ? 'server' : 'global', serverId: id || undefined, expectedRevision: rev, patch });
  }
  async patchSettings(id: string, rev: number, patch: Record<string, Scalar | null>): Promise<void> {
    await this.ask({ op: 'policy.set', scope: id ? 'server' : 'global', serverId: id || undefined, expectedRevision: rev, patch });
  }
  saveSettings(id: string, rev: number, patch: Record<string, Scalar | null>): Promise<Policy> {
    const handle=this.handle;
    return this.ask<Policy>({ op: 'policy.set', scope: id ? 'server' : 'global', serverId: id || undefined, expectedRevision: rev, patch }).then(reply=>{
      if(this.stopped||this.handle!==handle)throw new Error('HOST_CLOSED');return reply;
    });
  }
  async reset(id: string, rev: number): Promise<void> { await this.ask({ op: 'policy.reset', scope: id ? 'server' : 'global', serverId: id || undefined, expectedRevision: rev }); }
  usage(id: string): Promise<Assets> { return this.ask({ op: 'assets.usage', serverId: id }); }
  async clearPublic(id: string): Promise<void> { await this.ask({ op: 'assets.clear', serverId: id }); await this.ask({ op: 'assets.gc', serverId: id }); }
  async clearReader(id: string): Promise<void> { await this.ask({ op: 'reader.clear', serverId: id }); }
  private async verifiedStatus(row: Server): Promise<ServiceStatus | null> {
    if (!row.selected || row.cleanup || !row.userId || !await this.bound(row)) return null;
    const status = await this.ask<ServiceStatus>({op:'service.status',serverId:row.id});
    return status?.verified === true && status.authEpoch === row.authEpoch && await this.bound(row) ? status : null;
  }
  async verified(row: Server): Promise<boolean> { return await this.verifiedStatus(row) !== null; }
  async legacyConsent(row: Server): Promise<boolean | null> {
    const status = await this.verifiedStatus(row);
    return typeof status?.legacySocketConsent === 'boolean' ? status.legacySocketConsent : null;
  }
  async setLegacyConsent(row: Server, allow: boolean, live: () => boolean): Promise<void> {
    if (typeof allow !== 'boolean' || !live() || await this.legacyConsent(row) === null || !live()) throw new Error('STALE_SCOPE');
    const status = await this.ask<StreamingStatus>({ op:'service.streaming', serverId:row.id, authEpoch:row.authEpoch, allow },true);
    if (status?.allowed !== allow) throw new Error('INVALID_CONSENT_REPLY');
  }
  async rebuild(id: string): Promise<void> { await this.ask({ op: 'assets.rebuild', serverId: id }); }
  async inbox(id: string): Promise<Inbox> {
    const inbox = await this.ask<Inbox>({ op: 'inbox.list', serverId: id });
    return !inbox || inbox.locked !== false || !Array.isArray(inbox.items) ? { locked: true, items: [] } :
      { locked: false, items: inbox.items.filter(item => item && validId(item.actionId)) };
  }
  async viewAlert(actionId: string, expectedServer: string = '', proof?: NoticeBinding): Promise<NoticeRoute | null> {
    if (!validId(actionId)) throw new Error('INVALID_ACTION');
    const hint = await this.ask<NoticeHint>({ op: 'inbox.view', actionId });
    if (!hint || hint.status !== 'revalidate' || hint.actionId !== actionId || !hint.serverId || !validId(hint.serverId) ||
        !Number.isSafeInteger(hint.authEpoch) || (expectedServer && hint.serverId !== expectedServer)) return null;
    const row = await this.row(hint.serverId);
    if (!row.selected || row.cleanup || !row.userId || row.authEpoch !== hint.authEpoch ||
        (proof && (proof.actionId !== actionId || proof.serverId !== row.id || proof.profile !== row.profile || proof.authEpoch !== row.authEpoch))) return null;
    const fallback: NoticeRoute = { serverId:row.id, profile:row.profile, authEpoch:row.authEpoch, narratorId:'' };
    const checked = await this.ask<CheckedNotice>({ op:'service.notice', serverId:row.id, authEpoch:row.authEpoch, actionId },true);
    const current = await this.row(row.id);
    if (!current.selected || current.cleanup || current.profile !== row.profile || current.userId !== row.userId || current.authEpoch !== row.authEpoch) return null;
    // Rooms and outline blockId/spaceId/pendingId have no qualified native detail page here.
    // Keep them in this server's inbox; never guess a narrator/URL or attach an unqualified WebView.
    if (checked?.status === 'open' && checked.targetKind === 'narrator' && typeof checked.targetId === 'string' &&
        checked.targetId.length > 0 && checked.targetId.length <= 128 && !/[^A-Za-z0-9_-]/.test(checked.targetId)) fallback.narratorId = checked.targetId;
    return fallback;
  }
  async notices(row: Server): Promise<NoticeBatch> {
    if (!validServer(row) || !row.selected || row.cleanup || !row.userId) return { actionIds:[], withdrawnActionIds:[], notifications:[] };
    const result = await this.ask<RawNoticeBatch>({ op:'service.actions', serverId:row.id, authEpoch:row.authEpoch },true);
    if (!result || !Array.isArray(result.actionIds) || !Array.isArray(result.withdrawnActionIds) ||
        result.actionIds.length > 256 || result.withdrawnActionIds.length > 512 ||
        (result.notifications !== undefined && (!Array.isArray(result.notifications) || result.notifications.length > 256))) throw new Error('BAD_NOTICE_BATCH');
    const actionIds = result.actionIds.filter(validId), notifications: NoticeNotification[] = [];
    for (const id of actionIds) {
      const meta = result.notifications?.find(item => item && item.actionId === id);
      // Only local enum-like classification is retained. quick handles, targets and private text are never OS payloads.
      notifications.push({ actionId:id, category:noticeCategory(meta?.kind,meta?.detail) });
    }
    return { actionIds:actionIds, withdrawnActionIds:result.withdrawnActionIds.filter(validId), notifications:notifications };
  }
  async bound(row: Server): Promise<boolean> {
    const current = await this.row(row.id);
    return current.selected && !current.cleanup && !!current.userId && current.userId === row.userId && current.profile === row.profile && current.authEpoch === row.authEpoch;
  }
  async openRead(id: string, narrator: string, manual: boolean, live: () => boolean = () => true): Promise<ReaderOpen> {
    if (!validId(id) || !validNarrator(narrator) || typeof manual !== 'boolean' || !live()) return { pane:null, preview:lockedPage() };
    const result = await this.ask<ReaderOpenReply>({ op:'reader.open', serverId:id, narratorId:narrator, manual });
    if (!result || result.paneHandle === null || !wireInteger(result.paneHandle)) return { pane:null, preview:lockedPage() };
    const pane: ReaderPane = { serverId:id, narratorId:narrator, paneHandle:result.paneHandle };
    if (!live()) {
      await this.releaseRead(pane).catch(() => {});
      return { pane:null, preview:lockedPage() };
    }
    return { pane, preview:displayPage(result.preview) };
  }
  private readerCommand(op: string, pane: ReaderPane, before: number | null): Command {
    if (!pane || !validId(pane.serverId) || !validNarrator(pane.narratorId) || !wireInteger(pane.paneHandle) ||
        (before !== null && !wireInteger(before))) throw new Error('INVALID_READER_SCOPE');
    return { op, serverId:pane.serverId, narratorId:pane.narratorId, paneHandle:pane.paneHandle, beforeSeq:before === null ? undefined : before };
  }
  async releaseRead(pane: ReaderPane): Promise<void> { await this.ask(this.readerCommand('reader.release',pane,null)); }
  async previewRead(pane: ReaderPane, before: number | null = null): Promise<ReaderPage> {
    return displayPage(await this.ask(this.readerCommand('reader.preview',pane,before)));
  }
  async read(pane: ReaderPane, before: number | null = null): Promise<ReaderPage> {
    return displayPage(await this.ask(this.readerCommand(before === null ? 'reader.view' : 'reader.page',pane,before)),true);
  }
  async recentRead(id: string): Promise<RecentNarrator[]> {
    return (await this.readerDirectory(id)).items;
  }
  async readerDirectory(id: string): Promise<ReaderDirectory> {
    const empty: ReaderDirectory = { items: [], preparedUnread: [] };
    if (!validId(id)) return empty;
    const reply = await this.ask<ReaderRecentReply>({ op:'reader.recent', serverId:id });
    if (!reply || !Array.isArray(reply.items)) return empty;
    const unread = reply.preparedUnread;
    const prepared = Array.isArray(unread) && unread.length <= 50 && unread.every((id: string) => validNarrator(id))
      ? Array.from(new Set<string>(unread)) : [];
    const seen = new Set<string>();
    const items: RecentNarrator[] = [];
    for (const item of reply.items.slice(0,100)) {
      if (!item || !validNarrator(item.narratorId) || seen.has(item.narratorId) ||
          !wireInteger(item.lastViewedAt) || item.lastViewedAt > MAX_READER_SECONDS ||
          (item.trackingUntil !== null && (!wireInteger(item.trackingUntil) || item.trackingUntil > MAX_READER_SECONDS))) continue;
      seen.add(item.narratorId);
      items.push({ narratorId:item.narratorId, lastViewedAt:item.lastViewedAt, trackingUntil:item.trackingUntil });
    }
    return { items: items, preparedUnread: prepared };
  }
  async forgetRead(id: string, narrator?: string): Promise<void> {
    if (!validId(id) || (narrator !== undefined && !validNarrator(narrator))) throw new Error('INVALID_READER_SCOPE');
    await this.ask({ op:'reader.forget', serverId:id, narratorId:narrator });
  }
}
