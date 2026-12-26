import { Server, validId } from './Connector';

// These are the Rust DownloadSnapshot fields, not a management or Web download API.
export type DownloadState = 'queued' | 'receiving' | 'ready' | 'completed' | 'failed' | 'cancelled';
export interface DownloadSnapshot {
  id: number; serverId: string; authEpoch: number; profile: string; state: DownloadState;
  filename: string; received: number; total: number | null; errorCode: string | null;
}
export const DOWNLOAD_LIMIT_BYTES: number = 1024 * 1024 * 1024;
export const DOWNLOAD_BLOCK_BYTES: number = 64 * 1024;
export type PreparedDownloadStart = (fd: number, limit: number, live: () => boolean) => Promise<string>;
export interface DownloadCore {
  list(): Promise<Server[]>;
  startDownload(row: Server, target: Uint8Array, fd: number, limit: number, live: () => boolean): Promise<string>;
  downloadStatus(job: string): Promise<DownloadSnapshot>;
  cancelDownload(job: string): Promise<number>;
  releaseDownload(job: string): Promise<number>;
  commitDownload(job: string): Promise<number>;
}
export interface DownloadPickerLease { current(): boolean; finish(): Promise<void>; }
export interface DownloadGate { live(): boolean; beginPicker(): DownloadPickerLease; }
export interface DownloadStage {
  readonly fd: number;
  size(): Promise<number>;
  // offset is a FILE offset. Each borrowed buffer is at most DOWNLOAD_BLOCK_BYTES.
  read(buffer: ArrayBuffer, offset: number, length: number): Promise<number>;
  close(): Promise<void>;
}
export interface DownloadDestination {
  // Do not open/truncate the picker URI until begin(), after the foreground/scope recheck.
  begin(): Promise<void>;
  write(buffer: ArrayBuffer, offset: number, length: number): Promise<number>;
  // Verify the destination's actual length as well as syncing the bytes.
  sync(expected: number): Promise<void>;
  close(): Promise<void>;
  // Must also clean a partial destination after close(), unless accept() has been called.
  abort(): Promise<void>;
  accept(): void;
}
export interface DownloadIO {
  createStage(): Promise<DownloadStage>;
  chooseDestination(filename: string): Promise<DownloadDestination | null>;
}
export type DownloadItemState = DownloadState | 'starting' | 'choosing' | 'saving';
export interface DownloadItem {
  key: string; serverId: string; filename: string; state: DownloadItemState;
  received: number; total: number | null; saved: number; errorCode: string | null;
}
const STATES: DownloadState[] = ['queued', 'receiving', 'ready', 'completed', 'failed', 'cancelled'];
const ERRORS: string[] = ['downloadUnavailable', 'downloadScopeExpired', 'downloadBusy', 'downloadLimit',
  'downloadCancelled', 'downloadTicketUsed', 'downloadNotReady', 'downloadInvalidResponse', 'downloadIoError',
  'downloadSaveCancelled', 'downloadSaveUnavailable', 'downloadCleanupFailed', 'downloadRedirectRefused',
  'downloadTlsError', 'downloadProxyError', 'downloadTimeout', 'downloadOffline', 'downloadHttpError'];
function failure(code: string): Error { return new Error(code); }
function errorCode(error: Error): string { return error instanceof Error && ERRORS.includes(error.message) ? error.message : 'downloadUnavailable'; }
function terminal(state: DownloadItemState): boolean { return state === 'completed' || state === 'failed' || state === 'cancelled'; }
function natural(value: number): boolean { return Number.isSafeInteger(value) && value >= 0; }
function jobToken(value: string): boolean { return typeof value === 'string' && /^dj-[1-9][0-9]{0,19}$/.test(value); }
function owner(row: Server): Server {
  if (!row || !validId(row.id) || !validId(row.profile) || !Number.isSafeInteger(row.authEpoch) || row.authEpoch <= 0 ||
      row.selected !== true || row.cleanup !== null || typeof row.url !== 'string' ||
      (row.userId !== null && typeof row.userId !== 'string')) throw failure('downloadScopeExpired');
  return { id: row.id, name: '', url: row.url, profile: row.profile, selected: true,
    authEpoch: row.authEpoch, userId: row.userId, cleanup: null };
}
function sameOwner(row: Server, expected: Server): boolean {
  return row.id === expected.id && row.profile === expected.profile && row.authEpoch === expected.authEpoch &&
    row.userId === expected.userId && row.url === expected.url && row.selected && row.cleanup === null;
}

// Never turn a capability URL or path into a display name. Names are plain text, not markup.
export function sanitizeDownloadName(value: string): string {
  if (typeof value !== 'string' || !value.length || value.length > 1024 || /[\\/?:#]/.test(value)) return 'download.bin';
  const text = value.replace(/[\u0000-\u001f\u007f-\u009f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069<>"|*]/g, '_').trim();
  let result = '', bytes = 0;
  for (const character of text) {
    const unit = character.charCodeAt(0);
    if (character.length === 1 && unit >= 0xd800 && unit <= 0xdfff) continue;
    const size = character.length === 2 ? 4 : unit < 0x80 ? 1 : unit < 0x800 ? 2 : 3;
    if (bytes + size > 180) break;
    bytes += size; result += character;
  }
  result = result.replace(/^[. ]+|[. ]+$/g, '');
  if (!result) return 'download.bin';
  if (/^(con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\.|$)/i.test(result)) result = '_' + result;
  return result;
}

class Transfer {
  readonly item: DownloadItem;
  nativeJob: string = '';
  stage: DownloadStage | null = null;
  stageUsers: number = 0;
  stageClosing: Promise<void> | null = null;
  nativeClosing: Promise<void> | null = null;
  secret: Uint8Array | null;
  stopped: boolean = false;
  busy: boolean = true;
  constructor(readonly binding: Server, key: string, name: string, secret: Uint8Array | null) {
    this.secret = secret;
    this.item = { key, serverId: binding.id, filename: sanitizeDownloadName(name), state: 'starting',
      received: 0, total: null, saved: 0, errorCode: null };
  }
}

let serviceSequence: number = 0;
// Native consent is the call to start/startPrepared/save from an explicit ArkUI action.
// Navigation and component disposal do not own jobs; SessionHost revokes actual account/device scopes.
export class DownloadService {
  private jobs: Map<string, Transfer> = new Map<string, Transfer>();
  private prefix: string = 'download-' + (++serviceSequence).toString() + '-';
  private next: number = 0;
  private picker: DownloadPickerLease | null = null;
  private saving: boolean = false;
  constructor(private core: DownloadCore, private io: DownloadIO, private gate: DownloadGate,
    private changed: () => void = () => {}, readonly limit: number = DOWNLOAD_LIMIT_BYTES) {
    if (!Number.isSafeInteger(limit) || limit <= 0 || limit > DOWNLOAD_LIMIT_BYTES) throw failure('downloadLimit');
  }
  private emit(): void { try { this.changed(); } catch {} }
  private visible(): boolean { try { return this.gate.live() === true; } catch { return false; } }
  private live(job: Transfer): boolean {
    if (job.stopped || this.jobs.get(job.item.key) !== job) return false;
    try { return this.picker !== null ? this.picker.current() === true : this.visible(); } catch { return false; }
  }
  private async current(job: Transfer): Promise<void> {
    if (!this.live(job)) throw failure('downloadScopeExpired');
    const rows = await this.core.list();
    if (!this.live(job) || !rows.some(row => sameOwner(row, job.binding))) throw failure('downloadScopeExpired');
  }
  private async stillCurrent(job: Transfer): Promise<boolean> {
    try { await this.current(job); return true; } catch { return false; }
  }
  list(serverId: string = ''): DownloadItem[] {
    if (!this.visible()) return [];
    const result: DownloadItem[] = [];
    for (const job of this.jobs.values()) {
      if (serverId && job.binding.id !== serverId) continue;
      const item = job.item;
      result.push({ key: item.key, serverId: item.serverId, filename: item.filename, state: item.state,
        received: item.received, total: item.total, saved: item.saved, errorCode: item.errorCode });
    }
    return result;
  }
  hasWork(): boolean { for (const job of this.jobs.values()) if (!job.stopped) return true; return false; }
  start(row: Server, target: Uint8Array, suggestedName: string = 'download.bin'): Promise<string> {
    if (!(target instanceof Uint8Array)) return Promise.reject(failure('downloadUnavailable'));
    if (!target.byteLength || target.byteLength > 8192) { target.fill(0); return Promise.reject(failure('downloadUnavailable')); }
    const owned = new Uint8Array(target); target.fill(0);
    let binding: Server;
    try { binding = owner(row); } catch { owned.fill(0); return Promise.reject(failure('downloadScopeExpired')); }
    return this.begin(binding, (fd, limit, live) => this.core.startDownload(binding, owned, fd, limit, live), suggestedName, owned)
      .finally(() => owned.fill(0));
  }
  startPrepared(row: Server, start: PreparedDownloadStart, suggestedName: string = 'download.bin'): Promise<string> {
    return this.begin(row, start, suggestedName, null);
  }
  private async begin(row: Server, start: PreparedDownloadStart, name: string, secret: Uint8Array | null): Promise<string> {
    const binding = owner(row);
    if (!this.visible() || this.picker !== null) throw failure('downloadScopeExpired');
    let active = 0;
    for (const previous of this.jobs.values()) {
      if (!previous.stopped) active++;
      // Coalesce neither URLs nor hashes: reject a second admission for this scope while it is pending.
      if (previous.binding.id === binding.id && previous.item.state === 'starting') throw failure('downloadBusy');
    }
    if (active >= 8) throw failure('downloadLimit');
    if (this.jobs.size >= 128) {
      for (const previous of this.jobs.values()) {
        if (previous.stopped && !previous.busy) { this.jobs.delete(previous.item.key); break; }
      }
      if (this.jobs.size >= 128) throw failure('downloadLimit');
    }
    const job = new Transfer(binding, this.prefix + (++this.next).toString(), name, secret);
    this.jobs.set(job.item.key, job); this.emit();
    try {
      await this.current(job);
      const stage = await this.io.createStage();
      if (!this.live(job)) { await stage.close(); throw failure('downloadScopeExpired'); }
      if (!Number.isSafeInteger(stage.fd) || stage.fd < 0) { await stage.close(); throw failure('downloadIoError'); }
      job.stage = stage;
      await this.checkSize(job, stage, 0);
      await this.current(job);
      // Keep the original fd alive until the adapter has admitted/duplicated it, including deferred wrappers.
      job.stageUsers++;
      let token = '';
      try { token = await start(stage.fd, this.limit, () => this.live(job)); }
      finally {
        if (job.secret !== null) job.secret.fill(0);
        job.secret = null; job.stageUsers--;
        if (job.stopped) await this.closeStage(job);
      }
      if (!jobToken(token)) throw failure('downloadUnavailable');
      if (!this.live(job)) { await this.disposeNative(token, true); throw failure('downloadScopeExpired'); }
      job.nativeJob = token; job.item.state = 'queued';
      const snapshot = await this.snapshot(job);
      await this.apply(job, snapshot);
      return job.item.key;
    } catch (error) {
      const code = errorCode(error as Error);
      const scoped = code !== 'downloadScopeExpired' && await this.stillCurrent(job);
      await this.stop(job, scoped ? 'failed' : 'cancelled', code, !scoped);
      throw failure(scoped ? code : 'downloadScopeExpired');
    } finally {
      if (job.secret !== null) job.secret.fill(0);
      job.secret = null; job.busy = false; this.emit();
    }
  }
  private async snapshot(job: Transfer): Promise<DownloadSnapshot> {
    if (!this.live(job) || !job.nativeJob) throw failure('downloadScopeExpired');
    const snapshot = await this.core.downloadStatus(job.nativeJob);
    if (!this.live(job)) throw failure('downloadScopeExpired');
    if (!snapshot || !natural(snapshot.id) || snapshot.id === 0 || job.nativeJob !== 'dj-' + snapshot.id.toString() ||
        snapshot.serverId !== job.binding.id || snapshot.profile !== job.binding.profile || snapshot.authEpoch !== job.binding.authEpoch ||
        !STATES.includes(snapshot.state) || snapshot.state === 'completed' || typeof snapshot.filename !== 'string' ||
        !natural(snapshot.received) || snapshot.received > this.limit || snapshot.received < job.item.received ||
        (snapshot.total !== null && (!natural(snapshot.total) || snapshot.total > this.limit || snapshot.received > snapshot.total)) ||
        (snapshot.state === 'ready' && snapshot.total !== null && snapshot.total !== snapshot.received) ||
        (snapshot.errorCode !== null && (typeof snapshot.errorCode !== 'string' || !ERRORS.includes(snapshot.errorCode)))) {
      throw failure('downloadInvalidResponse');
    }
    await this.current(job);
    return { id: snapshot.id, serverId: snapshot.serverId, authEpoch: snapshot.authEpoch, profile: snapshot.profile,
      state: snapshot.state, filename: sanitizeDownloadName(snapshot.filename), received: snapshot.received,
      total: snapshot.total, errorCode: snapshot.errorCode };
  }
  private async apply(job: Transfer, snapshot: DownloadSnapshot): Promise<void> {
    job.item.filename = snapshot.filename; job.item.received = snapshot.received; job.item.total = snapshot.total;
    job.item.state = snapshot.state; job.item.errorCode = snapshot.errorCode;
    if (snapshot.state === 'failed' || snapshot.state === 'cancelled') await this.stop(job, snapshot.state, snapshot.errorCode);
    this.emit();
  }
  async refresh(): Promise<void> {
    // An OS picker may hide the private UI and background UIAbility without revoking account ownership.
    if (this.picker !== null) return;
    if (!this.visible()) { await this.revoke(); return; }
    let rows: Server[];
    try { rows = await this.core.list(); } catch { await this.revoke(); return; }
    if (this.picker !== null) return;
    if (!this.visible()) { await this.revoke(); return; }
    for (const job of Array.from(this.jobs.values())) {
      if (!rows.some(row => sameOwner(row, job.binding))) { await this.stop(job, 'cancelled', 'downloadScopeExpired', true); continue; }
      if (job.stopped || job.busy) continue;
      job.busy = true;
      try { await this.apply(job, await this.snapshot(job)); }
      catch (error) {
        const code = errorCode(error as Error);
        const scoped = code !== 'downloadScopeExpired' && await this.stillCurrent(job);
        await this.stop(job, scoped ? 'failed' : 'cancelled', code, !scoped);
      }
      finally { job.busy = false; }
    }
    this.emit();
  }
  async save(key: string): Promise<void> {
    const job = this.jobs.get(key);
    if (!job || job.busy || job.stopped || job.item.state !== 'ready' || this.saving || !this.visible()) throw failure('downloadNotReady');
    this.saving = true; job.busy = true;
    let destination: DownloadDestination | null = null;
    let lease: DownloadPickerLease | null = null;
    let borrowed = false, accepted = false, choosing = false;
    try {
      let snapshot = await this.snapshot(job);
      if (snapshot.state !== 'ready' || !job.stage) throw failure('downloadNotReady');
      await this.checkSize(job, job.stage, snapshot.received);
      await this.current(job);
      lease = this.gate.beginPicker(); this.picker = lease;
      if (!this.live(job)) throw failure('downloadScopeExpired');
      job.item.state = 'choosing'; job.item.errorCode = null; choosing = true; this.emit();
      destination = await this.io.chooseDestination(sanitizeDownloadName(job.item.filename));
      const current = this.live(job);
      try { await lease.finish(); } finally { if (this.picker === lease) this.picker = null; lease = null; }
      if (!current) throw failure('downloadScopeExpired');
      await this.current(job);
      choosing = false;
      if (destination === null) { job.item.state = 'ready'; job.item.errorCode = 'downloadSaveCancelled'; return; }
      snapshot = await this.snapshot(job);
      const stage = job.stage;
      if (snapshot.state !== 'ready' || stage === null) throw failure('downloadNotReady');
      job.stageUsers++; borrowed = true;
      await this.checkSize(job, stage, snapshot.received);
      await this.current(job);
      await destination.begin();
      await this.current(job);
      job.item.state = 'saving'; job.item.saved = 0; this.emit();
      await this.copy(job, stage, destination, snapshot.received);
      await this.checkSize(job, stage, snapshot.received);
      await destination.sync(snapshot.received);
      await this.current(job);
      await destination.close();
      await this.current(job);
      if (await this.core.commitDownload(job.nativeJob) !== 0) throw failure('downloadUnavailable');
      await this.current(job);
      destination.accept(); accepted = true;
      job.item.state = 'completed'; job.item.errorCode = null; job.stopped = true;
      await this.closeNative(job, false);
    } catch (error) {
      let code = errorCode(error as Error);
      const scoped = code !== 'downloadScopeExpired' && await this.stillCurrent(job);
      if (destination !== null && !accepted) {
        try { await destination.abort(); } catch { code = 'downloadCleanupFailed'; }
      }
      // Picker cancellation/error never means publication. A live picker error is retryable with the same staging file.
      if (choosing && destination === null && scoped) {
        job.item.state = 'ready'; job.item.errorCode = 'downloadSaveUnavailable';
      } else {
        await this.stop(job, scoped ? 'failed' : 'cancelled', code, !scoped);
      }
      throw failure(!scoped && code !== 'downloadCleanupFailed' ? 'downloadScopeExpired' : code);
    } finally {
      if (lease !== null) {
        let restored = true;
        try { await lease.finish(); } catch { restored = false; }
        if (this.picker === lease) this.picker = null;
        if (!restored || !this.visible()) await this.stop(job, 'cancelled', 'downloadScopeExpired', true);
      }
      if (borrowed) job.stageUsers--;
      if (job.stopped) await this.closeStage(job);
      job.busy = false; this.saving = false; this.emit();
    }
  }
  private async checkSize(job: Transfer, stage: DownloadStage, expected: number): Promise<void> {
    if (!this.live(job)) throw failure('downloadScopeExpired');
    // Even a stat call borrows its fd across an await. Cancellation must not close/reuse it meanwhile.
    job.stageUsers++;
    try {
      const size = await stage.size();
      if (!this.live(job)) throw failure('downloadScopeExpired');
      if (!natural(size) || size !== expected || size > this.limit) throw failure('downloadIoError');
    } finally {
      job.stageUsers--;
      if (job.stopped) await this.closeStage(job);
    }
  }
  private async copy(job: Transfer, stage: DownloadStage, destination: DownloadDestination, length: number): Promise<void> {
    const buffer = new ArrayBuffer(DOWNLOAD_BLOCK_BYTES);
    try {
      let position = 0;
      while (position < length) {
        await this.current(job);
        const requested = Math.min(buffer.byteLength, length - position);
        const count = await stage.read(buffer, position, requested);
        if (!Number.isSafeInteger(count) || count <= 0 || count > requested) throw failure('downloadIoError');
        let written = 0;
        while (written < count) {
          await this.current(job);
          const chunk = buffer.slice(written, count);
          let size = 0;
          try { size = await destination.write(chunk, position + written, chunk.byteLength); }
          finally { new Uint8Array(chunk).fill(0); }
          if (!Number.isSafeInteger(size) || size <= 0 || size > count - written) throw failure('downloadIoError');
          if (!this.live(job)) throw failure('downloadScopeExpired');
          written += size;
        }
        position += count; job.item.saved = position; this.emit();
        new Uint8Array(buffer).fill(0);
      }
      await this.current(job);
      // A length claim, an early EOF, or unadvertised trailing bytes must never reach commit.
      if (await stage.read(buffer, length, 1) !== 0) throw failure('downloadIoError');
    } finally { new Uint8Array(buffer).fill(0); }
  }
  async cancel(key: string): Promise<void> {
    const job = this.jobs.get(key); if (!job) return;
    if (terminal(job.item.state)) { this.jobs.delete(key); this.emit(); return; }
    await this.stop(job, 'cancelled', 'downloadCancelled');
  }
  async revoke(serverId: string = ''): Promise<void> {
    const pending: Promise<void>[] = [];
    for (const job of Array.from(this.jobs.values())) {
      if (!serverId || job.binding.id === serverId) pending.push(this.stop(job, 'cancelled', 'downloadScopeExpired', true));
    }
    await Promise.all(pending);
  }
  private async disposeNative(token: string, cancel: boolean): Promise<void> {
    if (cancel) { try { await this.core.cancelDownload(token); } catch {} }
    try { await this.core.releaseDownload(token); } catch {}
  }
  private closeNative(job: Transfer, cancel: boolean): Promise<void> {
    const token = job.nativeJob; job.nativeJob = '';
    if (token) job.nativeClosing = this.disposeNative(token, cancel);
    return job.nativeClosing || Promise.resolve();
  }
  private closeStage(job: Transfer): Promise<void> {
    if (job.stageUsers > 0) return Promise.resolve();
    const stage = job.stage; job.stage = null;
    if (stage !== null) {
      job.stageClosing = stage.close().catch(() => { job.item.errorCode = 'downloadCleanupFailed'; this.emit(); });
    }
    return job.stageClosing || Promise.resolve();
  }
  private async stop(job: Transfer, state: 'failed' | 'cancelled', code: string | null, hide: boolean = false): Promise<void> {
    job.stopped = true;
    if (job.secret !== null) job.secret.fill(0);
    job.secret = null;
    if (job.item.state !== 'completed') { job.item.state = state; job.item.errorCode = code; }
    if (hide && this.jobs.get(job.item.key) === job) this.jobs.delete(job.item.key);
    this.emit();
    await Promise.all([this.closeNative(job, true), this.closeStage(job)]);
  }
}
