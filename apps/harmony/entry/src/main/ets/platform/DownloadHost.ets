import { common } from '@kit.AbilityKit';
import { util } from '@kit.ArkTS';
import { fileIo as fs, picker } from '@kit.CoreFileKit';
import { cryptoFramework } from '@kit.CryptoArchitectureKit';
import nfHost from 'libnf_host.so';
import { Server } from '../host/Connector';
import { DOWNLOAD_BLOCK_BYTES, DownloadCore, DownloadDestination, DownloadGate, DownloadIO, DownloadItem,
  DownloadService, DownloadStage, PreparedDownloadStart, sanitizeDownloadName } from '../host/DownloadService';

class StageFile implements DownloadStage {
  private closed: boolean = false;
  constructor(readonly fd: number) {}
  async size(): Promise<number> {
    if (this.closed) throw new Error('downloadIoError');
    const stat = await fs.stat(this.fd);
    if (!stat.isFile() || (stat.mode & 0o7777) !== 0o600 || !Number.isSafeInteger(stat.size) || stat.size < 0) {
      throw new Error('downloadIoError');
    }
    return stat.size;
  }
  read(buffer: ArrayBuffer, offset: number, length: number): Promise<number> {
    if (this.closed || buffer.byteLength > DOWNLOAD_BLOCK_BYTES || length <= 0 || length > buffer.byteLength) {
      return Promise.reject(new Error('downloadIoError'));
    }
    return fs.read(this.fd, buffer, { offset, length });
  }
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    // Already unlinked. No path or separately reopenable staging file survives the last native/host fd.
    await fs.close(this.fd);
  }
}

class PickedFile implements DownloadDestination {
  private writer: fs.File | null = null;
  private rollback: fs.File | null = null;
  private accepted: boolean = false;
  private mutationAttempted: boolean = false;
  constructor(private uri: string) {}
  async begin(): Promise<void> {
    if (!this.uri || this.writer !== null || this.rollback !== null || this.accepted) throw new Error('downloadIoError');
    const file = await fs.open(this.uri, fs.OpenMode.WRITE_ONLY | fs.OpenMode.NOFOLLOW);
    this.writer = file;
    const stat = await fs.stat(file.fd);
    if (!stat.isFile()) throw new Error('downloadIoError');
    // Keep an fd for rollback, not a path. Never reopen a mutable URI to erase an unrelated replacement.
    this.rollback = fs.dup(file.fd);
    this.uri = '';
    // A failed stat/dup has not changed the user's file. Only an attempted mutation needs content rollback.
    this.mutationAttempted = true;
    await fs.truncate(file.fd, 0);
  }
  write(buffer: ArrayBuffer, offset: number, length: number): Promise<number> {
    if (this.writer === null || length <= 0 || length !== buffer.byteLength || length > DOWNLOAD_BLOCK_BYTES) {
      return Promise.reject(new Error('downloadIoError'));
    }
    return fs.write(this.writer.fd, buffer, { offset, length });
  }
  async sync(expected: number): Promise<void> {
    if (this.writer === null || !Number.isSafeInteger(expected) || expected < 0) throw new Error('downloadIoError');
    try {
      const before = await fs.stat(this.writer.fd);
      if (!before.isFile() || before.size !== expected) throw new Error('downloadIoError');
      await fs.fsync(this.writer.fd);
      const after = await fs.stat(this.writer.fd);
      if (!after.isFile() || after.size !== expected) throw new Error('downloadIoError');
    } catch { throw new Error('downloadIoError'); }
  }
  async close(): Promise<void> {
    const file = this.writer;
    if (file === null) throw new Error('downloadIoError');
    this.writer = null;
    await fs.close(file);
  }
  async abort(): Promise<void> {
    if (this.accepted) return;
    this.uri = '';
    const writer = this.writer, rollback = this.rollback;
    this.writer = null; this.rollback = null;
    let failed = false;
    try {
      // Before begin() there were no host writes. Once opened, erase through the exact retained descriptor.
      const fd = rollback !== null ? rollback.fd : writer !== null ? writer.fd : -1;
      if (fd >= 0 && this.mutationAttempted) {
        if (!(await fs.stat(fd)).isFile()) throw new Error('downloadCleanupFailed');
        await fs.truncate(fd, 0);
        await fs.fsync(fd);
        if ((await fs.stat(fd)).size !== 0) throw new Error('downloadCleanupFailed');
      }
    } catch { failed = true; }
    finally {
      if (writer !== null) { try { await fs.close(writer); } catch { failed = true; } }
      if (rollback !== null) { try { await fs.close(rollback); } catch { failed = true; } }
    }
    if (failed) throw new Error('downloadCleanupFailed');
  }
  accept(): void {
    const rollback = this.rollback;
    this.rollback = null; this.uri = ''; this.accepted = true;
    // The writing descriptor was fsynced and successfully closed before the core commit.
    // This duplicate owns no unflushed writes; dropping it must not reopen or modify the saved file.
    if (rollback !== null) { try { fs.closeSync(rollback); } catch {} }
  }
}

async function randomDirectory(ctx: common.UIAbilityContext): Promise<string> {
  const bytes = (await cryptoFramework.createRandom().generateRandom(24)).data;
  try {
    if (!(bytes instanceof Uint8Array) || bytes.byteLength !== 24) throw new Error('downloadUnavailable');
    let name = '';
    for (let i = 0; i < bytes.length; i++) name += bytes[i].toString(16).padStart(2, '0');
    const directory = ctx.cacheDir + '/nf-download-' + name;
    // No recursive/exists-ok creation: a collision is an error, never reuse another task's directory.
    await fs.mkdir(directory);
    return directory;
  } finally { if (bytes instanceof Uint8Array) bytes.fill(0); }
}

class FileKitDownloads implements DownloadIO {
  constructor(private context: common.UIAbilityContext) {}
  async createStage(): Promise<DownloadStage> {
    let directory = '', stage: StageFile | null = null;
    try {
      directory = await randomDirectory(this.context);
      // FileKit has no EXCL flag (numeric O_EXCL is filtered). The narrow native helper performs
      // openat(O_EXCL|O_NOFOLLOW|O_CLOEXEC,0600), fchmod/fstat and unlinkat before handing back this fd.
      const fd = await nfHost.createDownloadStage(directory);
      if (!Number.isSafeInteger(fd) || fd < 0) throw new Error('downloadIoError');
      stage = new StageFile(fd);
      if (await stage.size() !== 0) throw new Error('downloadIoError');
      await fs.rmdir(directory); directory = '';
      return stage;
    } catch {
      if (stage !== null) { try { await stage.close(); } catch {} }
      throw new Error('downloadIoError');
    } finally {
      // The native helper removes its fixed entry on every failure. Never recursively remove unowned files.
      if (directory) { try { await fs.rmdir(directory); } catch {} }
    }
  }
  async chooseDestination(filename: string): Promise<DownloadDestination | null> {
    const options = new picker.DocumentSaveOptions();
    options.newFileNames = [sanitizeDownloadName(filename)];
    const chosen = await new picker.DocumentViewPicker(this.context).save(options);
    if (chosen.length === 0) return null;
    if (chosen.length !== 1 || typeof chosen[0] !== 'string' || !chosen[0] || chosen[0].length > 8192 ||
        !/^file:\/\//.test(chosen[0]) || /[\u0000-\u001f\u007f]/.test(chosen[0])) throw new Error('downloadSaveUnavailable');
    // OS-created capability only. It is held by this adapter, never the core, model, log, or AppStorage.
    return new PickedFile(chosen[0]);
  }
}

class DownloadHost {
  private service: DownloadService | null = null;
  private timer: number = -1;
  private polling: boolean = false;
  configure(context: common.UIAbilityContext, core: DownloadCore, gate: DownloadGate): void {
    const previous = this.service;
    this.stopTimer();
    this.service = new DownloadService(core, new FileKitDownloads(context), gate, () => this.changed());
    AppStorage.setOrCreate<number>('nfDownloadsTick', 0);
    if (previous !== null) previous.revoke().catch(() => {});
    this.changed();
  }
  private changed(): void {
    AppStorage.setOrCreate<number>('nfDownloadsTick', (AppStorage.get<number>('nfDownloadsTick') || 0) + 1);
    this.schedule();
  }
  private stopTimer(): void { if (this.timer !== -1) clearTimeout(this.timer); this.timer = -1; }
  private schedule(): void {
    if (this.timer !== -1 || this.polling || this.service === null || !this.service.hasWork()) return;
    this.timer = setTimeout(() => { this.timer = -1; this.refresh().catch(() => {}); }, 500);
  }
  async start(row: Server, target: string, suggestedName: string = 'download.bin'): Promise<string> {
    let encoded: Uint8Array | null = null;
    try {
      const service = this.service;
      if (service === null || !target || target.length > 8192) throw new Error('downloadUnavailable');
      encoded = new util.TextEncoder().encodeInto(target); target = '';
      return await service.start(row, encoded, suggestedName);
    } finally { target = ''; if (encoded !== null) encoded.fill(0); this.schedule(); }
  }
  async startPrepared(row: Server, start: PreparedDownloadStart, suggestedName: string = 'download.bin'): Promise<string> {
    const service = this.service;
    if (service === null) throw new Error('downloadUnavailable');
    try { return await service.startPrepared(row, start, suggestedName); } finally { this.schedule(); }
  }
  async save(key: string): Promise<void> {
    if (this.service === null) throw new Error('downloadUnavailable');
    try { await this.service.save(key); } finally { this.schedule(); }
  }
  async cancel(key: string): Promise<void> { if (this.service !== null) await this.service.cancel(key); }
  async revoke(serverId: string = ''): Promise<void> {
    this.stopTimer();
    if (this.service !== null) await this.service.revoke(serverId);
    this.schedule();
  }
  list(serverId: string = ''): DownloadItem[] { return this.service === null ? [] : this.service.list(serverId); }
  async refresh(): Promise<void> {
    const service = this.service;
    if (service === null || this.polling) return;
    this.polling = true;
    try { await service.refresh(); } finally { this.polling = false; this.schedule(); }
  }
}
export const downloads: DownloadHost = new DownloadHost();
