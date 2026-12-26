import { describe, expect, test } from 'bun:test';
import { DOWNLOAD_BLOCK_BYTES, DOWNLOAD_LIMIT_BYTES, DownloadService, sanitizeDownloadName } from '../entry/src/main/ets/host/DownloadService';
import type { DownloadCore, DownloadDestination, DownloadGate, DownloadIO, DownloadSnapshot, DownloadStage } from '../entry/src/main/ets/host/DownloadService';
import type { Server } from '../entry/src/main/ets/host/Connector';

function deferred<T>() {
  let resolve!: (value: T) => void, reject!: (error: Error) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const id = '1'.repeat(32), profile = '2'.repeat(32);
const source = 'https://synthetic.invalid/nf/api/fs/download?ticket=synthetic-secret-ticket';
function target(): Uint8Array { return new TextEncoder().encode(source); }

function fixture(length = 17, limit = DOWNLOAD_LIMIT_BYTES) {
  const row: Server = { id, name: 'synthetic', url: 'https://synthetic.invalid/nf/', profile, selected: true,
    authEpoch: 1, userId: 'synthetic-user', cleanup: null };
  const payload = new Uint8Array(length);
  for (let i = 0; i < payload.length; i++) payload[i] = (i * 17 + 3) & 255;
  const state = { visible: true, leaseCurrent: true, online: true, epoch: 1, selected: true, cleanup: null as Server['cleanup'],
    userId: row.userId, profile: row.profile, url: row.url, creates: 0, starts: 0, statuses: 0, picks: 0, finishes: 0,
    mutations: 0, lastLimit: 0, observedTarget: '', hideForPicker: false, failFinish: false, received: length,
    wireState: 'ready' as DownloadSnapshot['state'], total: length as number | null,
    cancel: [] as string[], release: [] as string[], commit: [] as string[], names: [] as string[], events: [] as string[],
    createHook: null as (() => Promise<void>) | null,
    startHook: null as (() => Promise<void>) | null,
    statusHook: null as (() => Promise<void>) | null,
    commitHook: null as (() => Promise<void>) | null,
    sizeHook: null as (() => Promise<void>) | null,
    readHook: null as ((offset: number, length: number) => Promise<number | null>) | null,
    writeHook: null as ((offset: number, length: number) => Promise<number | null>) | null,
    pickHook: null as (() => Promise<DownloadDestination | null>) | null,
    snapshotHook: null as ((snapshot: DownloadSnapshot) => DownloadSnapshot) | null,
    fail: '' };
  class Stage implements DownloadStage {
    fd = 70 + state.creates;
    closes = 0;
    reads: number[] = [];
    borrowed: ArrayBuffer[] = [];
    bytes = new Uint8Array(0);
    async size(): Promise<number> {
      if (this.closes) throw new Error('closed stage');
      if (state.sizeHook) await state.sizeHook();
      if (this.closes) throw new Error('reused fd while stat was pending');
      return this.bytes.length;
    }
    async read(buffer: ArrayBuffer, offset: number, length: number): Promise<number> {
      if (this.closes) throw new Error('closed stage');
      this.reads.push(length); this.borrowed.push(buffer);
      if (state.readHook) { const result = await state.readHook(offset, length); if (result !== null) return result; }
      if (this.closes) throw new Error('reused fd while read was pending');
      const size = Math.min(length, Math.max(0, this.bytes.length - offset));
      new Uint8Array(buffer).set(this.bytes.subarray(offset, offset + size));
      return size;
    }
    async close(): Promise<void> { this.closes++; state.events.push('stage.close'); }
  }
  class Destination implements DownloadDestination {
    data = new Uint8Array(length + 1);
    count = 0; writes: number[] = []; borrowed: ArrayBuffer[] = [];
    began = 0; synced = 0; closed = 0; aborted = 0; accepted = 0;
    async begin(): Promise<void> { this.began++; state.events.push('destination.begin'); if (state.fail === 'begin') throw new Error('private destination path'); }
    async write(buffer: ArrayBuffer, offset: number, length: number): Promise<number> {
      this.writes.push(length); this.borrowed.push(buffer); state.events.push('destination.write');
      if (state.fail === 'write') throw new Error('private destination path');
      let amount = length;
      if (state.writeHook) { const result = await state.writeHook(offset, length); if (result !== null) amount = result; }
      if (Number.isInteger(amount) && amount > 0 && amount <= length) {
        this.data.set(new Uint8Array(buffer, 0, amount), offset); this.count = Math.max(this.count, offset + amount);
      }
      return amount;
    }
    async sync(expected: number): Promise<void> {
      this.synced++; state.events.push('destination.sync');
      if (state.fail === 'sync' || this.count !== expected) throw new Error('disk full');
    }
    async close(): Promise<void> { this.closed++; state.events.push('destination.close'); if (state.fail === 'close') throw new Error('disk error'); }
    async abort(): Promise<void> {
      this.aborted++; this.data.fill(0); this.count = 0; state.events.push('destination.abort');
      if (state.fail === 'abort') throw new Error('private cleanup path');
    }
    accept(): void { this.accepted++; state.events.push('destination.accept'); }
  }
  const stages: Stage[] = [], destination = new Destination();
  const jobs = new Map<string, Stage>();
  const core: DownloadCore = {
    list: async () => [{ ...row, authEpoch: state.epoch, selected: state.selected, cleanup: state.cleanup,
      userId: state.userId, profile: state.profile, url: state.url }],
    startDownload: async (_row, bytes, fd, cap, current) => {
      state.lastLimit = cap; state.starts++; state.observedTarget = new TextDecoder().decode(bytes);
      expect(current()).toBe(true);
      const stage = stages.find(s => s.fd === fd)!;
      expect(stage.bytes.length).toBe(0);
      stage.bytes = new Uint8Array(payload);
      const token = 'dj-' + (16 + state.starts).toString(); jobs.set(token, stage);
      if (state.startHook) await state.startHook();
      return token;
    },
    downloadStatus: async token => {
      state.statuses++;
      if (state.statusHook) await state.statusHook();
      const reply: DownloadSnapshot = { id: Number(token.slice(3)), serverId: row.id, authEpoch: 1, profile: row.profile,
        state: state.wireState, filename: 'synthetic.bin', received: state.received, total: state.total, errorCode: null };
      return state.snapshotHook ? state.snapshotHook(reply) : reply;
    },
    cancelDownload: async token => { state.cancel.push(token); state.events.push('core.cancel'); return 0; },
    releaseDownload: async token => { state.release.push(token); state.events.push('core.release'); return 0; },
    commitDownload: async token => {
      state.commit.push(token); state.events.push('core.commit');
      if (state.commitHook) await state.commitHook();
      return state.fail === 'commit' ? -1 : 0;
    }
  };
  const io: DownloadIO = {
    createStage: async () => {
      state.creates++; const stage = new Stage(); stages.push(stage);
      if (state.createHook) await state.createHook();
      return stage;
    },
    chooseDestination: async name => {
      state.picks++; state.names.push(name);
      return state.pickHook ? state.pickHook() : destination;
    }
  };
  const gate: DownloadGate = {
    live: () => state.visible && state.online,
    beginPicker: () => {
      if (state.hideForPicker) state.visible = false;
      return { current: () => state.leaseCurrent && state.online,
        finish: async () => {
          state.finishes++;
          if (state.failFinish) { state.visible = false; throw new Error('cannot restore foreground'); }
          if (state.hideForPicker && state.leaseCurrent) state.visible = true;
        } };
    }
  };
  const api = new DownloadService(core, io, gate, () => { state.mutations++; }, limit);
  return { api, core, io, gate, state, row, stages, destination, payload,
    start: () => api.start(row, target()),
    prepared: () => api.startPrepared(row, (fd, cap, live) => core.startDownload(row, new Uint8Array([1]), fd, cap, live), 'export.zip') };
}

describe('Harmony native downloads, synthetic ports only', () => {
  test('gate rejects admission before IO and wipes both rejected and admitted target views', async () => {
    const x = fixture(), bytes = target(); x.state.visible = false;
    await expect(x.api.start(x.row, bytes)).rejects.toThrow('downloadScopeExpired');
    expect(bytes.every(n => n === 0)).toBe(true); expect(x.state.creates).toBe(0); expect(x.state.starts).toBe(0);
    x.state.visible = true; const admitted = target(); const key = await x.api.start(x.row, admitted);
    expect(admitted.every(n => n === 0)).toBe(true); expect(key).toMatch(/^download-[1-9][0-9]*-1$/);
    expect(x.state.lastLimit).toBe(1024 * 1024 * 1024); expect(x.state.observedTarget).toBe(source);
    expect(x.state.picks).toBe(0); expect(x.state.commit).toEqual([]);
  });
  test('list is redacted, detached, scope-filtered, and hidden rather than destructively reset on concealment', async () => {
    const x = fixture(); await x.start();
    const item = x.api.list()[0]; item.filename = 'mutated';
    const encoded = JSON.stringify(x.api.list());
    for (const privateValue of [source, 'synthetic-secret-ticket', 'dj-17', 'fd', 'url', 'profile', 'authEpoch']) expect(encoded).not.toContain(privateValue);
    expect(x.api.list()[0].filename).toBe('synthetic.bin'); expect(x.api.list('3'.repeat(32))).toEqual([]);
    x.state.visible = false; expect(x.api.list()).toEqual([]); expect(x.stages[0].closes).toBe(0);
  });
  test('ready requires a separate native save action, then bounded copy/fsync/close precede commit', async () => {
    const x = fixture(DOWNLOAD_BLOCK_BYTES * 2 + 13); const key = await x.start();
    expect(x.api.list()[0].state).toBe('ready'); expect(x.state.picks).toBe(0);
    x.state.writeHook = async (_offset, length) => Math.min(length, 8191);
    await x.api.save(key);
    expect(x.destination.data.subarray(0, x.payload.length)).toEqual(x.payload);
    expect(Math.max(...x.stages[0].reads)).toBeLessThanOrEqual(DOWNLOAD_BLOCK_BYTES);
    expect(Math.max(...x.destination.writes)).toBeLessThanOrEqual(DOWNLOAD_BLOCK_BYTES);
    expect(x.destination.writes.length).toBeGreaterThan(3);
    expect(x.state.events.indexOf('destination.sync')).toBeLessThan(x.state.events.indexOf('destination.close'));
    expect(x.state.events.indexOf('destination.close')).toBeLessThan(x.state.events.indexOf('core.commit'));
    expect(x.state.events.indexOf('core.commit')).toBeLessThan(x.state.events.indexOf('destination.accept'));
    expect(x.api.list()[0].state).toBe('completed'); expect(x.destination.aborted).toBe(0);
    expect(x.stages[0].closes).toBe(1); expect(x.state.release).toEqual(['dj-17']);
    expect(x.state.cancel).toEqual([]);
    for (const buffer of [...x.stages[0].borrowed, ...x.destination.borrowed]) expect(new Uint8Array(buffer).every(n => n === 0)).toBe(true);
  });
  test('empty files still require picker, empty destination, durable sync, and a commit', async () => {
    const x = fixture(0), key = await x.start(); await x.api.save(key);
    expect(x.destination.began).toBe(1); expect(x.destination.writes).toEqual([]);
    expect(x.destination.synced).toBe(1); expect(x.destination.closed).toBe(1);
    expect(x.state.commit).toEqual(['dj-17']); expect(x.api.list()[0].state).toBe('completed');
  });
  test('prepared export/share closures are called once with the same private-fd lifecycle', async () => {
    const x = fixture(), key = await x.prepared(); await x.api.save(key);
    expect(x.state.starts).toBe(1); expect(x.state.lastLimit).toBe(DOWNLOAD_LIMIT_BYTES);
    expect(x.state.commit).toEqual(['dj-17']); expect(x.stages[0].closes).toBe(1);
  });
  test('duplicate pending admission is rejected without retaining, hashing or merging target URLs', async () => {
    const x = fixture(), entered = deferred<void>(), release = deferred<void>();
    x.state.startHook = async () => { entered.resolve(); await release.promise; };
    const first = x.start(); await entered.promise;
    const bytes = target(); await expect(x.api.start(x.row, bytes)).rejects.toThrow('downloadBusy');
    expect(bytes.every(n => n === 0)).toBe(true); expect(x.state.starts).toBe(1); expect(x.api.list().length).toBe(1);
    release.resolve(); await first;
  });
  test('revocation during staging rejects a late file before any native admission', async () => {
    const x = fixture(), entered = deferred<void>(), release = deferred<void>();
    x.state.createHook = async () => { entered.resolve(); await release.promise; };
    const result = x.start().catch(error => error as Error); await entered.promise;
    await x.api.revoke(); release.resolve();
    expect(await result).toBeInstanceOf(Error); expect(x.state.starts).toBe(0); expect(x.stages[0].closes).toBe(1);
    expect(x.api.list()).toEqual([]);
  });
  test('late native start result is cancelled/released without reusing its still-borrowed fd', async () => {
    const x = fixture(), entered = deferred<void>(), release = deferred<void>();
    x.state.startHook = async () => { entered.resolve(); await release.promise; };
    const result = x.start().catch(error => error as Error); await entered.promise;
    await x.api.revoke(); expect(x.stages[0].closes).toBe(0);
    release.resolve(); expect(await result).toBeInstanceOf(Error);
    expect(x.state.cancel).toEqual(['dj-17']); expect(x.state.release).toEqual(['dj-17']);
    expect(x.stages[0].closes).toBe(1); expect(x.api.list()).toEqual([]);
  });
  test('all account-binding changes revoke queued work and do not retain another account history', async () => {
    for (const kind of ['epoch', 'selected', 'cleanup', 'user', 'profile', 'url'] as const) {
      const x = fixture(); await x.start();
      if (kind === 'epoch') x.state.epoch++;
      if (kind === 'selected') x.state.selected = false;
      if (kind === 'cleanup') x.state.cleanup = 'logout';
      if (kind === 'user') x.state.userId = 'different-user';
      if (kind === 'profile') x.state.profile = '3'.repeat(32);
      if (kind === 'url') x.state.url = 'https://other.invalid/';
      await x.api.refresh();
      expect(x.api.list()).toEqual([]); expect(x.state.cancel).toEqual(['dj-17']); expect(x.state.release).toEqual(['dj-17']);
      expect(x.stages[0].closes).toBe(1); expect(x.state.commit).toEqual([]);
    }
  });
  test('late status after epoch change cannot revive a scope or substitute fields', async () => {
    const x = fixture(), entered = deferred<void>(), release = deferred<void>();
    x.state.statusHook = async () => { entered.resolve(); await release.promise; };
    const result = x.start().catch(error => error as Error); await entered.promise;
    x.state.epoch++; release.resolve(); expect(await result).toBeInstanceOf(Error);
    expect(x.api.list()).toEqual([]); expect(x.state.cancel).toEqual(['dj-17']); expect(x.stages[0].closes).toBe(1);
  });
  test('malformed, oversized and foreign snapshots fail closed', async () => {
    const changes: Partial<DownloadSnapshot>[] = [ { id: 18 }, { serverId: '3'.repeat(32) }, { profile: '3'.repeat(32) },
      { authEpoch: 2 }, { received: DOWNLOAD_LIMIT_BYTES + 1 }, { received: -1 }, { total: 1 },
      { total: DOWNLOAD_LIMIT_BYTES + 1 }, { state: 'completed' }, { errorCode: source } ];
    for (const patch of changes) {
      const x = fixture(); x.state.snapshotHook = reply => ({ ...reply, ...patch });
      await expect(x.start()).rejects.toThrow('downloadInvalidResponse');
      expect(x.state.commit).toEqual([]); expect(x.state.cancel).toEqual(['dj-17']); expect(x.stages[0].closes).toBe(1);
    }
  });
  test('picker cancellation leaves ready staging and never marks completed; an explicit retry can save', async () => {
    const x = fixture(), key = await x.start(); x.state.pickHook = async () => null;
    await x.api.save(key);
    expect(x.api.list()[0].state).toBe('ready'); expect(x.api.list()[0].errorCode).toBe('downloadSaveCancelled');
    expect(x.state.commit).toEqual([]); expect(x.stages[0].closes).toBe(0); expect(x.state.finishes).toBe(1);
    x.state.pickHook = null; await x.api.save(key);
    expect(x.api.list()[0].state).toBe('completed'); expect(x.state.picks).toBe(2);
  });
  test('ordinary picker failure is retryable, not a completed or restarted transfer', async () => {
    const x = fixture(), key = await x.start(); x.state.pickHook = async () => { throw new Error('provider private URI'); };
    await expect(x.api.save(key)).rejects.toThrow('downloadUnavailable');
    expect(x.api.list()[0].state).toBe('ready'); expect(x.state.starts).toBe(1); expect(x.state.commit).toEqual([]);
    expect(x.stages[0].closes).toBe(0); expect(x.state.finishes).toBe(1);
  });
  test('picker false focus hides UI, freezes polling, and preserves the stage until foreground recovery', async () => {
    const x = fixture(), entered = deferred<void>(), chosen = deferred<DownloadDestination | null>();
    const key = await x.start(), statuses = x.state.statuses; x.state.hideForPicker = true;
    x.state.pickHook = async () => { entered.resolve(); return chosen.promise; };
    const saving = x.api.save(key); await entered.promise;
    expect(x.api.list()).toEqual([]); await x.api.refresh();
    expect(x.state.statuses).toBe(statuses + 1); expect(x.stages[0].closes).toBe(0); expect(x.state.cancel).toEqual([]);
    chosen.resolve(x.destination); await saving;
    expect(x.state.visible).toBe(true); expect(x.state.finishes).toBe(1); expect(x.api.list()[0].state).toBe('completed');
  });
  test('true lock/revoke during picker disposes stage and rejects a late destination without writing', async () => {
    const x = fixture(), entered = deferred<void>(), chosen = deferred<DownloadDestination | null>();
    const key = await x.start(); x.state.hideForPicker = true;
    x.state.pickHook = async () => { entered.resolve(); return chosen.promise; };
    const saving = x.api.save(key).catch(error => error as Error); await entered.promise;
    x.state.leaseCurrent = false; await x.api.revoke(); expect(x.stages[0].closes).toBe(1);
    chosen.resolve(x.destination); expect(await saving).toBeInstanceOf(Error);
    expect(x.destination.began).toBe(0); expect(x.destination.writes).toEqual([]); expect(x.destination.aborted).toBe(1);
    expect(x.state.commit).toEqual([]); expect(x.state.finishes).toBe(1);
  });
  test('failed foreground restoration cannot copy or commit a chosen file', async () => {
    const x = fixture(), key = await x.start(); x.state.failFinish = true;
    await expect(x.api.save(key)).rejects.toThrow();
    expect(x.destination.began).toBe(0); expect(x.destination.aborted).toBe(1); expect(x.state.commit).toEqual([]);
    expect(x.stages[0].closes).toBe(1); expect(x.state.finishes).toBe(1);
  });
  test('cancel during partial write waits for borrowed IO, erases the exact destination and never commits', async () => {
    const x = fixture(1000), entered = deferred<void>(), release = deferred<void>();
    const key = await x.start();
    x.state.writeHook = async (_offset, length) => { entered.resolve(); await release.promise; return Math.min(10, length); };
    const saving = x.api.save(key).catch(error => error as Error); await entered.promise;
    await x.api.cancel(key); expect(x.stages[0].closes).toBe(0);
    release.resolve(); expect(await saving).toBeInstanceOf(Error);
    expect(x.destination.aborted).toBe(1); expect(x.destination.count).toBe(0); expect(x.destination.data.every(n => n === 0)).toBe(true);
    expect(x.state.commit).toEqual([]); expect(x.stages[0].closes).toBe(1);
    expect(x.state.cancel).toEqual(['dj-17']); expect(x.state.release).toEqual(['dj-17']);
  });
  test('epoch change during read prevents the first publication write and clears the opened target', async () => {
    const x = fixture(), key = await x.start(); x.state.readHook = async () => { x.state.epoch++; return null; };
    await expect(x.api.save(key)).rejects.toThrow('downloadScopeExpired');
    expect(x.destination.writes).toEqual([]); expect(x.destination.aborted).toBe(1); expect(x.state.commit).toEqual([]);
    expect(x.stages[0].closes).toBe(1); expect(x.api.list()).toEqual([]);
  });
  test('cancel during pending stat must not close/reuse the staging fd until stat settles', async () => {
    const x = fixture(), entered = deferred<void>(), release = deferred<void>(); const key = await x.start();
    x.state.sizeHook = async () => { entered.resolve(); await release.promise; };
    const saving = x.api.save(key).catch(error => error as Error); await entered.promise;
    await x.api.cancel(key); expect(x.stages[0].closes).toBe(0);
    release.resolve(); expect(await saving).toBeInstanceOf(Error);
    expect(x.stages[0].closes).toBe(1); expect(x.state.picks).toBe(0); expect(x.state.commit).toEqual([]);
  });
  test('disk errors during open, write, fsync and close abort publication and destroy the stage', async () => {
    for (const failure of ['begin', 'write', 'sync', 'close']) {
      const x = fixture(), key = await x.start(); x.state.fail = failure;
      await expect(x.api.save(key)).rejects.toThrow();
      expect(x.destination.aborted).toBe(1); expect(x.destination.count).toBe(0); expect(x.destination.accepted).toBe(0);
      expect(x.state.commit).toEqual([]); expect(x.stages[0].closes).toBe(1); expect(x.api.list()[0].state).toBe('failed');
    }
  });
  test('zero, negative, nonintegral, or excess read/write counts cannot spin or commit', async () => {
    for (const result of [0, -1, 0.5, 999]) {
      for (const op of ['read', 'write']) {
        const x = fixture(), key = await x.start();
        if (op === 'read') x.state.readHook = async () => result;
        else x.state.writeHook = async () => result;
        await expect(x.api.save(key)).rejects.toThrow('downloadIoError');
        expect(x.destination.aborted).toBe(1); expect(x.state.commit).toEqual([]); expect(x.stages[0].closes).toBe(1);
      }
    }
  });
  test('truncated or extra staging bytes reject the claimed ready length before choosing a path', async () => {
    for (const delta of [-1, 1]) {
      const x = fixture(), key = await x.start(); x.stages[0].bytes = new Uint8Array(x.payload.length + delta);
      await expect(x.api.save(key)).rejects.toThrow('downloadIoError');
      expect(x.state.picks).toBe(0); expect(x.state.commit).toEqual([]); expect(x.stages[0].closes).toBe(1);
    }
  });
  test('late extra bytes and declined core commit roll back even after the writing descriptor closed', async () => {
    for (const kind of ['extra', 'commit']) {
      const x = fixture(), key = await x.start();
      if (kind === 'extra') x.state.readHook = async offset => offset === x.payload.length ? 1 : null;
      else x.state.fail = 'commit';
      await expect(x.api.save(key)).rejects.toThrow();
      expect(x.destination.aborted).toBe(1); expect(x.destination.count).toBe(0); expect(x.destination.accepted).toBe(0);
      expect(x.stages[0].closes).toBe(1); expect(x.api.list()[0].state).toBe('failed');
      if (kind === 'extra') expect(x.state.commit).toEqual([]);
      else expect(x.destination.closed).toBe(1);
    }
  });
  test('late commit acknowledgement after revoke does not resurrect completion', async () => {
    const x = fixture(), key = await x.start(), entered = deferred<void>(), release = deferred<void>();
    x.state.commitHook = async () => { entered.resolve(); await release.promise; };
    const saving = x.api.save(key).catch(error => error as Error); await entered.promise;
    await x.api.revoke(); release.resolve(); expect(await saving).toBeInstanceOf(Error);
    expect(x.api.list()).toEqual([]); expect(x.destination.accepted).toBe(0); expect(x.destination.aborted).toBe(1);
    expect(x.stages[0].closes).toBe(1); expect(x.state.release).toEqual(['dj-17']);
  });
  test('repeated cancellation and scoped revocation release a handle exactly once', async () => {
    const x = fixture(), key = await x.start(); await x.api.revoke('3'.repeat(32));
    expect(x.stages[0].closes).toBe(0); await x.api.cancel(key); await x.api.cancel(key); await x.api.revoke();
    expect(x.stages[0].closes).toBe(1); expect(x.state.cancel).toEqual(['dj-17']); expect(x.state.release).toEqual(['dj-17']);
  });
  test('progress changes never emit completed for an uncommitted failure; exception text stays redacted', async () => {
    const x = fixture(), key = await x.start(); x.state.fail = 'write';
    const error = await x.api.save(key).catch(error => error as Error);
    expect(String(error)).not.toContain('private'); expect(x.api.list()[0].state).toBe('failed');
    expect(x.api.list()[0].errorCode).toBe('downloadUnavailable'); expect(x.state.commit).toEqual([]);
  });
  test('filename sanitation rejects URL/path names, controls, bidi spoofing and unsafe basenames', () => {
    for (const value of [source, '../secret', '/tmp/private', 'C:\\private', 'report?ticket=secret']) expect(sanitizeDownloadName(value)).toBe('download.bin');
    expect(sanitizeDownloadName('report\r\n\u202etxt.pdf')).toBe('report___txt.pdf');
    expect(sanitizeDownloadName('...')).toBe('download.bin'); expect(sanitizeDownloadName('CON.txt')).toBe('_CON.txt');
    expect(new TextEncoder().encode(sanitizeDownloadName('文'.repeat(500))).byteLength).toBeLessThanOrEqual(180);
  });
  test('native adapter uses exclusive unlinked staging and bounded IO, not whole-file or Web transfer', async () => {
    const host = await Bun.file(new URL('../entry/src/main/ets/platform/DownloadHost.ets', import.meta.url)).text();
    const panel = await Bun.file(new URL('../entry/src/main/ets/pages/DownloadPanel.ets', import.meta.url)).text();
    expect(host).toContain('nfHost.createDownloadStage(directory)'); expect(host).toContain('generateRandom(24)');
    expect(host).toContain('fs.dup(file.fd)'); expect(host).toContain('fs.fsync'); expect(host).toContain('fs.truncate');
    expect(host).toContain('new picker.DocumentViewPicker(this.context).save(options)');
    for (const forbidden of ['fs.copyFile(', 'fs.readText(', 'Base64', 'JSON.stringify', 'canOpenPersistentPartition']) expect(host).not.toContain(forbidden);
    expect(panel).toContain("@StorageLink('nfPrivateVisible')"); expect(panel).toContain("@StorageLink('nfDownloadsTick')");
    expect(panel).not.toContain('canOpenPersistentPartition'); expect(panel).not.toContain('javaScriptProxy');
  });
});

// Execute the real adapter classes against private per-test ports, not global @kit mocks.
// This checks host algorithms only; it is not SDK compilation or OS/device evidence.
interface AdapterClasses {
  FileKitDownloads: new (context: { cacheDir: string }) => DownloadIO;
  PickedFile: new (uri: string) => DownloadDestination;
}
interface FileNode { bytes: Uint8Array; mode: number; regular: boolean; }
async function adapterFixture() {
  const text = await Bun.file(new URL('../entry/src/main/ets/platform/DownloadHost.ets', import.meta.url)).text();
  const classes = text.slice(0, text.indexOf('class DownloadHost {')).replace(/^import[\s\S]*?;\n/gm, '');
  const code = new Bun.Transpiler({ loader: 'ts' }).transformSync(classes);
  const nodes = new Map<number, FileNode>(), paths = new Map<string, FileNode>(), directories = new Set<string>();
  const state = { next: 100, open: 0, dup: 0, stat: 0, truncates: 0, syncs: 0, closes: 0,
    failStat: false, failDup: false, failCreate: false, failTruncateAfterMutation: false,
    failSync: false, stageSize: 0, stageMode: 0o600, shortWrite: 65536, selected: ['file://docs/synthetic.bin'],
    names: [] as string[], contexts: [] as { cacheDir: string }[], helperDirs: [] as string[], random: [] as Uint8Array[] };
  const get = (fd: number): FileNode => { const node = nodes.get(fd); if (!node) throw new Error('closed descriptor'); return node; };
  const close = (file: number | { fd: number }): void => {
    const fd = typeof file === 'number' ? file : file.fd;
    if (!nodes.delete(fd)) throw new Error('double close'); state.closes++;
  };
  const fs = {
    OpenMode: { WRITE_ONLY: 1, NOFOLLOW: 0o400000 },
    mkdir: async (path: string) => { if (directories.has(path)) throw new Error('exists'); directories.add(path); },
    rmdir: async (path: string) => { if (!directories.delete(path)) throw new Error('missing directory'); },
    stat: async (fd: number) => {
      state.stat++; if (state.failStat) { state.failStat = false; throw new Error('private stat path'); }
      const node = get(fd); return { size: node.bytes.length, mode: node.mode, isFile: () => node.regular };
    },
    open: async (path: string, flags: number) => {
      state.open++; expect(flags).toBe(1 | 0o400000);
      const node = paths.get(path); if (!node) throw new Error('ungranted URI');
      const fd = state.next++; nodes.set(fd, node); return { fd };
    },
    dup: (fd: number) => {
      state.dup++; if (state.failDup) throw new Error('EMFILE');
      const next = state.next++; nodes.set(next, get(fd)); return { fd: next };
    },
    truncate: async (fd: number, length: number) => {
      state.truncates++; const node = get(fd), previous = node.bytes;
      node.bytes = new Uint8Array(length); node.bytes.set(previous.subarray(0, length));
      if (state.failTruncateAfterMutation) { state.failTruncateAfterMutation = false; throw new Error('late truncate error'); }
    },
    read: async (fd: number, buffer: ArrayBuffer, options: { offset: number; length: number }) => {
      const node = get(fd), length = Math.min(options.length, Math.max(0, node.bytes.length - options.offset));
      new Uint8Array(buffer).set(node.bytes.subarray(options.offset, options.offset + length)); return length;
    },
    write: async (fd: number, buffer: ArrayBuffer, options: { offset: number; length: number }) => {
      const node = get(fd), length = Math.min(options.length, state.shortWrite), end = options.offset + length;
      if (end > node.bytes.length) { const next = new Uint8Array(end); next.set(node.bytes); node.bytes = next; }
      node.bytes.set(new Uint8Array(buffer, 0, length), options.offset); return length;
    },
    fsync: async (fd: number) => { get(fd); state.syncs++; if (state.failSync) throw new Error('disk sync failure'); },
    close: async (file: number | { fd: number }) => close(file), closeSync: close,
  };
  const picker = {
    DocumentSaveOptions: class { newFileNames: string[] = []; },
    DocumentViewPicker: class {
      constructor(context: { cacheDir: string }) { state.contexts.push(context); }
      async save(options: { newFileNames: string[] }) { state.names = options.newFileNames; return state.selected; }
    }
  };
  const crypto = { createRandom: () => ({ generateRandom: async (size: number) => {
    const data = new Uint8Array(size).fill(41); state.random.push(data); return { data };
  } }) };
  const native = { createDownloadStage: async (directory: string) => {
    state.helperDirs.push(directory); expect(directories.has(directory)).toBe(true);
    if (state.failCreate) throw new Error('native unavailable');
    const fd = state.next++; nodes.set(fd, { bytes: new Uint8Array(state.stageSize), mode: state.stageMode, regular: true }); return fd;
  } };
  const definitions = new Function('fs', 'picker', 'cryptoFramework', 'nfHost', 'DOWNLOAD_BLOCK_BYTES', 'sanitizeDownloadName',
    code + '\nreturn { FileKitDownloads, PickedFile };')(fs, picker, crypto, native, DOWNLOAD_BLOCK_BYTES, sanitizeDownloadName) as AdapterClasses;
  const context = { cacheDir: '/synthetic-private/cache' }, io = new definitions.FileKitDownloads(context);
  return { definitions, context, io, state, nodes, paths, directories, fs };
}

describe('Harmony FileKit adapter algorithms, simulated Kit ports only', () => {
  test('native exclusive stage gets a CSPRNG directory, fd verification, and no surviving directory entry', async () => {
    const x = await adapterFixture(), stage = await x.io.createStage();
    expect(x.state.helperDirs[0]).toMatch(/^\/synthetic-private\/cache\/nf-download-[0-9a-f]{48}$/);
    expect(x.directories.size).toBe(0); expect(x.state.random[0].every(n => n === 0)).toBe(true);
    expect(await stage.size()).toBe(0); expect(x.nodes.size).toBe(1);
    expect(await stage.read(new ArrayBuffer(1), 0, 1)).toBe(0);
    await stage.close(); await stage.close(); expect(x.nodes.size).toBe(0); expect(x.state.closes).toBe(1);
  });
  test('native creation failure, nonempty files, and unsafe modes close fds and remove only their new directory', async () => {
    for (const choice of ['create', 'size', 'mode']) {
      const x = await adapterFixture();
      if (choice === 'create') x.state.failCreate = true;
      if (choice === 'size') x.state.stageSize = 1;
      if (choice === 'mode') x.state.stageMode = 0o644;
      await expect(x.io.createStage()).rejects.toThrow('downloadIoError');
      expect(x.nodes.size).toBe(0); expect(x.directories.size).toBe(0);
    }
  });
  test('system picker receives ability context and a sanitized name; cancellation never opens any file', async () => {
    const x = await adapterFixture(); x.state.selected = [];
    expect(await x.io.chooseDestination(source)).toBeNull();
    expect(x.state.contexts).toEqual([x.context]); expect(x.state.names).toEqual(['download.bin']); expect(x.state.open).toBe(0);
    x.state.selected = ['https://synthetic.invalid/private']; await expect(x.io.chooseDestination('ok.bin')).rejects.toThrow('downloadSaveUnavailable');
    expect(x.state.open).toBe(0);
  });
  test('late unused picker result abort does not open or truncate the selected file', async () => {
    const x = await adapterFixture(), original: FileNode = { bytes: Uint8Array.of(9, 8, 7), mode: 0o600, regular: true };
    x.paths.set(x.state.selected[0], original);
    const destination = await x.io.chooseDestination('ok.bin'); await destination!.abort();
    expect([...original.bytes]).toEqual([9, 8, 7]); expect(x.state.open).toBe(0); expect(x.state.truncates).toBe(0);
  });
  test('stat failure or dup EMFILE before mutation closes only the fd and preserves existing user content', async () => {
    for (const choice of ['stat', 'dup']) {
      const x = await adapterFixture(), original: FileNode = { bytes: Uint8Array.of(9, 8, 7), mode: 0o600, regular: true };
      x.paths.set(x.state.selected[0], original);
      if (choice === 'stat') x.state.failStat = true; else x.state.failDup = true;
      const destination = await x.io.chooseDestination('ok.bin');
      await expect(destination!.begin()).rejects.toThrow(); await destination!.abort();
      expect([...original.bytes]).toEqual([9, 8, 7]); expect(x.state.truncates).toBe(0); expect(x.nodes.size).toBe(0);
      expect(x.state.open).toBe(1); expect(x.state.closes).toBe(1);
    }
  });
  test('a truncate that reports failure after mutation still rolls back via its retained fd', async () => {
    const x = await adapterFixture(), original: FileNode = { bytes: Uint8Array.of(9, 8, 7), mode: 0o600, regular: true };
    x.paths.set(x.state.selected[0], original); x.state.failTruncateAfterMutation = true;
    const destination = await x.io.chooseDestination('ok.bin');
    await expect(destination!.begin()).rejects.toThrow(); await destination!.abort();
    expect(original.bytes.length).toBe(0); expect(x.state.truncates).toBe(2); expect(x.nodes.size).toBe(0);
  });
  test('partial writes are offset-correct and rollback after writer close cannot erase a path replacement', async () => {
    const x = await adapterFixture(), original: FileNode = { bytes: new Uint8Array(0), mode: 0o600, regular: true };
    x.paths.set(x.state.selected[0], original); x.state.shortWrite = 2;
    const destination = await x.io.chooseDestination('ok.bin'); await destination!.begin();
    const bytes = Uint8Array.of(1, 2, 3, 4, 5); let offset = 0;
    while (offset < bytes.length) {
      const buffer = bytes.slice(offset).buffer; offset += await destination!.write(buffer, offset, buffer.byteLength);
    }
    expect(original.bytes).toEqual(bytes); await destination!.sync(bytes.length); await destination!.close();
    expect(x.nodes.size).toBe(1);
    const replacement: FileNode = { bytes: Uint8Array.of(42), mode: 0o600, regular: true };
    x.paths.set(x.state.selected[0], replacement); await destination!.abort();
    expect(original.bytes.length).toBe(0); expect([...replacement.bytes]).toEqual([42]);
    expect(x.state.open).toBe(1); expect(x.nodes.size).toBe(0);
  });
  test('actual destination size mismatch or fsync failure cannot accept a file, and abort removes partial content', async () => {
    for (const choice of ['length', 'sync']) {
      const x = await adapterFixture(), original: FileNode = { bytes: new Uint8Array(0), mode: 0o600, regular: true };
      x.paths.set(x.state.selected[0], original);
      const destination = await x.io.chooseDestination('ok.bin'); await destination!.begin();
      await destination!.write(Uint8Array.of(1, 2).buffer, 0, 2);
      if (choice === 'sync') x.state.failSync = true;
      await expect(destination!.sync(choice === 'length' ? 3 : 2)).rejects.toThrow('downloadIoError');
      x.state.failSync = false; await destination!.abort();
      expect(original.bytes.length).toBe(0); expect(x.nodes.size).toBe(0);
    }
  });
  test('confirmed publication drops only its rollback fd and never reopens or erases the accepted file', async () => {
    const x = await adapterFixture(), original: FileNode = { bytes: new Uint8Array(0), mode: 0o600, regular: true };
    x.paths.set(x.state.selected[0], original);
    const destination = await x.io.chooseDestination('ok.bin'); await destination!.begin();
    await destination!.write(Uint8Array.of(1, 2).buffer, 0, 2); await destination!.sync(2); await destination!.close();
    destination!.accept(); await destination!.abort();
    expect([...original.bytes]).toEqual([1, 2]); expect(x.nodes.size).toBe(0); expect(x.state.open).toBe(1);
  });
  test('a stale UI key cannot select a different job in a reconfigured host', async () => {
    const first = fixture(), second = fixture(), old = await first.start(), next = await second.start();
    expect(old).not.toBe(next); await expect(second.api.save(old)).rejects.toThrow('downloadNotReady');
    await second.api.cancel(old); expect(second.api.list()[0].state).toBe('ready'); expect(second.state.commit).toEqual([]);
  });
  test('picker failure followed by failed focus restoration destroys ready staging immediately', async () => {
    const x = fixture(), key = await x.start(); x.state.failFinish = true;
    x.state.pickHook = async () => { throw new Error('private picker error'); };
    await expect(x.api.save(key)).rejects.toThrow();
    expect(x.stages[0].closes).toBe(1); expect(x.state.cancel).toEqual(['dj-17']); expect(x.state.commit).toEqual([]);
  });
});
