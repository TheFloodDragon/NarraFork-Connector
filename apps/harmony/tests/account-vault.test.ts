import { beforeEach, expect, mock, test } from 'bun:test';
import { createCipheriv, createDecipheriv } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { accountMetadata, ACCOUNT_RECORDS, packAccountPair, unpackAccountPair, type AccountScope } from '../entry/src/main/ets/platform/AccountVaultModel';

// Synthetic, process-local fixtures only. Node AES-GCM exercises authentication, not Harmony crypto/Asset,
// native secureFile, the licensed SDK, HAP compilation, device locking or a phone's filesystem guarantees.
const BYTES = 0x03 << 28, NUMBER = 0x02 << 28, BOOL = 0x01 << 28;
const Tag = { SECRET: BYTES | 1, ALIAS: BYTES | 2, ACCESSIBILITY: NUMBER | 3, REQUIRE_PASSWORD_SET: BOOL | 4,
  SYNC_TYPE: NUMBER | 0x10, DATA_LABEL_CRITICAL_1: BYTES | 0x20, DATA_LABEL_NORMAL_1: BYTES | 0x30,
  RETURN_TYPE: NUMBER | 0x40, CONFLICT_RESOLUTION: NUMBER | 0x44 };
const Accessibility = { DEVICE_UNLOCKED: 2 }, SyncType = { NEVER: 0 };
const ReturnType = { ALL: 0, ATTRIBUTES: 1 }, ConflictResolution = { THROW_ERROR: 1 };
const OpenMode = { READ_ONLY: 0, READ_WRITE: 2, CREATE: 0o100, DIR: 0o200000, NOFOLLOW: 0o400000, NONBLOCK: 0o4000 };
const encoder = new TextEncoder(), text = (bytes: Uint8Array) => new TextDecoder().decode(bytes);
const S = 'a'.repeat(32), P = 'b'.repeat(32), OTHER = 'c'.repeat(32), E = 3;
const ctx = { filesDir: '/private/files' };
const root = ctx.filesDir + '/nf-account-v1';
const scope: AccountScope = { serverId: S, profile: P, authEpoch: E, mount: 'https://example.test/mount-a/', subject: 'subject-v1' };
const valid = async () => true;
const user = () => encoder.encode('native-user'), password = () => encoder.encode('private-password-do-not-persist');
const pathFor = (s: AccountScope = scope) => `${root}/${s.serverId}-${s.profile}-${s.authEpoch}.bin`;
const same = (a: Uint8Array, b: Uint8Array) => a.length === b.length && a.every((v, i) => v === b[i]);
const zero = (bytes: Uint8Array) => bytes.every(v => v === 0);
type Row = Map<number, Uint8Array | number | boolean>;
type Hook = () => Promise<void>;
const binary = (q: Row, t: number) => q.get(t) as Uint8Array;
const clone = (q: Row): Row => new Map(Array.from(q, ([k, v]) => [k, v instanceof Uint8Array ? v.slice() : v]));
function barrier() {
  let hit!: () => void, release!: () => void;
  const entered = new Promise<void>(resolve => { hit = resolve; }), pending = new Promise<void>(resolve => { release = resolve; });
  return { entered, release, wait: async () => { hit(); await pending; } };
}

class AssetDouble {
  rows = new Map<string, Row>();
  queries: Row[] = []; removes: Row[] = []; inputs: Uint8Array[] = []; outputs: Uint8Array[] = [];
  readError = 0; removeError = 0;
  afterAdd?: Hook; afterQuery?: Hook;
  queryRows?: (rows: Row[]) => Row[];
  async add(attrs: Row) {
    const secret = binary(attrs, Tag.SECRET), alias = text(binary(attrs, Tag.ALIAS));
    this.inputs.push(secret);
    if (!secret.length || secret.length > 1024) throw { code: 401 };
    if (this.rows.has(alias)) throw { code: 24000003 };
    const row = clone(attrs); row.delete(Tag.CONFLICT_RESOLUTION); this.rows.set(alias, row);
    const after = this.afterAdd; this.afterAdd = undefined; await after?.();
  }
  matching(q: Row, revision = false): Row {
    const row = this.rows.get(text(binary(q, Tag.ALIAS)));
    if (!row || !same(binary(q, Tag.DATA_LABEL_CRITICAL_1), binary(row, Tag.DATA_LABEL_CRITICAL_1))) throw { code: 24000002 };
    for (const tag of [Tag.ACCESSIBILITY, Tag.REQUIRE_PASSWORD_SET, Tag.SYNC_TYPE]) {
      if (q.has(tag) && q.get(tag) !== row.get(tag)) throw { code: 24000002 };
    }
    if (revision && (!q.has(Tag.DATA_LABEL_NORMAL_1) || !same(binary(q, Tag.DATA_LABEL_NORMAL_1), binary(row, Tag.DATA_LABEL_NORMAL_1)))) {
      throw { code: 24000002 };
    }
    return row;
  }
  async query(q: Row) {
    this.queries.push(q);
    if (this.readError) throw { code: this.readError };
    const copy = clone(this.matching(q));
    if (q.get(Tag.RETURN_TYPE) === ReturnType.ATTRIBUTES) copy.delete(Tag.SECRET);
    const rows = this.queryRows ? this.queryRows([copy]) : [copy];
    for (const row of rows) if (row.has(Tag.SECRET)) this.outputs.push(binary(row, Tag.SECRET));
    const after = this.afterQuery; this.afterQuery = undefined; await after?.();
    return rows;
  }
  async update(q: Row, attrs: Row) {
    this.inputs.push(binary(attrs, Tag.SECRET));
    const row = this.matching(q, true);
    for (const [tag, value] of clone(attrs)) row.set(tag, value);
  }
  async remove(q: Row) {
    this.removes.push(q);
    if (this.removeError) throw { code: this.removeError };
    const row = this.matching(q, true); this.rows.delete(text(binary(row, Tag.ALIAS)));
  }
}

type Kind = 'file' | 'directory' | 'link';
interface Inode { kind: Kind; ino: bigint; mode: number; uid: number; nlink: number; data: Uint8Array; target?: string; }
class FilesDouble {
  nodes = new Map<string, Inode>(); handles = new Map<number, Inode>(); next = 1; nextFd = 10;
  writes: Uint8Array[] = []; reads: Uint8Array[] = []; opens: { path: string; mode: number }[] = [];
  removed: string[] = []; listingLimits: number[] = []; secured: number[] = [];
  readError = 0; unlinkError = 0; writeError = 0; renameErrorAfterCommit = false;
  shortWrite = false; shortRead = false; secureResult = 0; insecureResult = false;
  beforeSecure?: Hook; afterCommit?: () => void;
  constructor() { this.put('/private', 'directory', 0o700); this.put(ctx.filesDir, 'directory', 0o700); }
  put(path: string, kind: Kind = 'file', mode = 0o600, data = new Uint8Array(0)): Inode {
    const node: Inode = { kind, ino: BigInt(this.next++), mode, uid: 1000, nlink: 1, data: data.slice() };
    this.nodes.set(path, node); return node;
  }
  get(path: string): Inode { const node = this.nodes.get(path); if (!node) throw { code: 13900002 }; return node; }
  stat(node: Inode) {
    return { ino: node.ino, mode: node.mode, uid: node.uid, size: node.data.length,
      isFile: () => node.kind === 'file', isDirectory: () => node.kind === 'directory', isSymbolicLink: () => node.kind === 'link' };
  }
  lstatSync(path: string) { return this.stat(this.get(path)); }
  statSync(value: string | number) {
    const node = typeof value === 'number' ? this.handles.get(value) : this.nodes.get(value);
    if (!node) throw { code: 13900002 }; return this.stat(node);
  }
  mkdtempSync(prefix: string) {
    const name = prefix.replace(/XXXXXX$/, (this.next++).toString(36).padStart(6, '0'));
    if (this.get(name.slice(0, name.lastIndexOf('/'))).kind !== 'directory' || this.nodes.has(name)) throw Error('invalid mkdir');
    this.put(name, 'directory', 0o700); return name;
  }
  listFileSync(path: string, options: { recursion: boolean; listNum: number }) {
    if (this.get(path).kind !== 'directory' || options.recursion !== false || options.listNum <= 0) throw Error('unbounded list');
    this.listingLimits.push(options.listNum);
    return [...this.nodes.keys()].filter(name => name.startsWith(path + '/') && !name.slice(path.length + 1).includes('/'))
      .map(name => name.slice(path.length + 1)).slice(0, options.listNum);
  }
  openSync(path: string, mode: number) {
    this.opens.push({ path, mode });
    if (!(mode & OpenMode.NOFOLLOW)) throw Error('missing NOFOLLOW');
    let node = this.nodes.get(path);
    if (node?.kind === 'link') throw { code: 13900033 };
    if (!node) {
      if (!(mode & OpenMode.CREATE)) throw { code: 13900002 };
      this.get(path.slice(0, path.lastIndexOf('/')));
      node = this.put(path, 'file', 0o660); // FileKit upstream creation default; helper must tighten it before writing.
    }
    if ((mode & OpenMode.DIR) && node.kind !== 'directory') throw Error('not a directory');
    const fd = this.nextFd++; this.handles.set(fd, node); return { fd };
  }
  closeSync(file: { fd: number } | number) { this.handles.delete(typeof file === 'number' ? file : file.fd); }
  fsyncSync(fd: number) { if (!this.handles.has(fd)) throw Error('bad fd'); }
  readSync(fd: number, buffer: ArrayBuffer, options: { offset: number; length: number }) {
    if (this.readError) throw { code: this.readError };
    const target = new Uint8Array(buffer), node = this.handles.get(fd)!;
    this.reads.push(target);
    const count = options.length - (this.shortRead ? 1 : 0);
    target.set(node.data.subarray(options.offset, options.offset + count)); return count;
  }
  writeSync(fd: number, buffer: ArrayBuffer, options: { offset: number; length: number }) {
    const bytes = new Uint8Array(buffer), node = this.handles.get(fd)!; this.writes.push(bytes);
    if (node.mode !== 0o600 || node.kind !== 'file') throw Error('unsafe write');
    if (this.writeError) throw { code: this.writeError };
    const count = options.length - (this.shortWrite ? 1 : 0); node.data = bytes.slice(0, count); return count;
  }
  renameSync(from: string, to: string) {
    const node = this.get(from);
    const previous = this.nodes.get(to); if (previous) previous.nlink--;
    this.nodes.delete(from); this.nodes.set(to, node);
    if (node.kind === 'directory') {
      for (const [name, child] of [...this.nodes]) if (name.startsWith(from + '/')) { this.nodes.delete(name); this.nodes.set(to + name.slice(from.length), child); }
    }
    if (to.endsWith('.bin')) {
      const after = this.afterCommit; this.afterCommit = undefined; after?.();
      if (this.renameErrorAfterCommit) throw { code: 13900005 };
    }
  }
  unlinkSync(path: string) {
    if (this.unlinkError) throw { code: this.unlinkError };
    const node = this.get(path); if (node.kind === 'directory') throw Error('unlink directory');
    node.nlink--; this.nodes.delete(path); this.removed.push(path);
  }
  rmdirSync(path: string) {
    const node = this.get(path);
    if (node.kind !== 'directory' || [...this.nodes.keys()].some(name => name.startsWith(path + '/'))) throw Error('recursive delete forbidden');
    this.nodes.delete(path);
  }
  async secureFile(fd: number) {
    this.secured.push(fd); const before = this.beforeSecure; this.beforeSecure = undefined; await before?.();
    const node = this.handles.get(fd)!;
    if (!node || node.kind !== 'file' || node.nlink !== 1 || node.uid !== 1000 || node.data.length !== 0 || this.secureResult !== 0) return -1;
    if (!this.insecureResult) node.mode = 0o600; return 0;
  }
  records() { return [...this.nodes.keys()].filter(name => name.endsWith('.bin')); }
  stages() { return [...this.nodes.keys()].filter(name => name.includes('/.pending-')); }
}

interface Params { iv: { data: Uint8Array }; aad: { data: Uint8Array }; authTag: { data: Uint8Array }; algName: string; }
class SymKeyDouble {
  data: Uint8Array;
  constructor(input: Uint8Array) { this.data = input.slice(); }
  clearMem() { this.data.fill(0); }
}
class CryptoDouble {
  randomOutputs: Uint8Array[] = []; keyInputs: Uint8Array[] = []; keys: SymKeyDouble[] = [];
  inputs: Uint8Array[] = []; outputs: Uint8Array[] = []; algorithms: string[] = [];
  beforeEncryptFinal?: Hook; afterDecryptUpdate?: Hook;
  fail = ''; badRandomSize = 0;
  random(n: number) {
    const data = new Uint8Array(this.badRandomSize === n ? n - 1 : n).fill(this.randomOutputs.length + 11);
    this.randomOutputs.push(data); return { data };
  }
  async convert(data: Uint8Array) {
    this.keyInputs.push(data);
    if (this.fail === 'convert') throw Error('system-key-error-with-private-path');
    const key = new SymKeyDouble(data); this.keys.push(key); return key;
  }
  cipher(algorithm: string) {
    this.algorithms.push(algorithm); expect(algorithm).toBe('AES256|GCM|NoPadding');
    const owner = this;
    let mode = 0;
    let operation: ReturnType<typeof createCipheriv> | ReturnType<typeof createDecipheriv>;
    return {
      async init(value: number, key: SymKeyDouble, params: Params) {
        if (owner.fail === 'init') throw Error('private-init-error');
        mode = value;
        expect(params.algName).toBe('GcmParamsSpec'); expect(key.data.length).toBe(32);
        operation = mode === 0 ? createCipheriv('aes-256-gcm', key.data, params.iv.data) : createDecipheriv('aes-256-gcm', key.data, params.iv.data);
        (operation as any).setAAD(params.aad.data);
        if (mode !== 0) (operation as any).setAuthTag(params.authTag.data);
      },
      async update(blob: { data: Uint8Array }) {
        owner.inputs.push(blob.data);
        if (owner.fail === 'update') throw Error('private-update-error');
        const data = new Uint8Array(operation.update(blob.data)); owner.outputs.push(data);
        if (mode !== 0) { const after = owner.afterDecryptUpdate; owner.afterDecryptUpdate = undefined; await after?.(); }
        return { data };
      },
      async doFinal(input: null) {
        expect(input).toBeNull();
        if (mode === 0) { const before = owner.beforeEncryptFinal; owner.beforeEncryptFinal = undefined; await before?.(); }
        if (owner.fail === 'final') throw Error('private-final-error');
        const final = operation.final();
        expect(final.length).toBe(0);
        if (mode !== 0) return null;
        const data = new Uint8Array((operation as any).getAuthTag()); owner.outputs.push(data); return { data };
      }
    };
  }
}
let asset: AssetDouble, fs: FilesDouble, crypto: CryptoDouble;
beforeEach(() => { asset = new AssetDouble(); fs = new FilesDouble(); crypto = new CryptoDouble(); });

// Private module names keep these injected kits from replacing the existing session fixture's mocks in a full-suite run.
mock.module('nf-account-kit:arkts', () => ({ util: { TextEncoder: class { encodeInto(value: string) { return encoder.encode(value); } } } }));
mock.module('nf-account-kit:ability', () => ({ common: {} }));
mock.module('nf-account-kit:basic', () => ({ BusinessError: Error }));
mock.module('nf-account-kit:asset', () => ({ asset: { Tag, Accessibility, SyncType, ReturnType, ConflictResolution,
  add: (a: Row) => asset.add(a), query: (q: Row) => asset.query(q), update: (q: Row, a: Row) => asset.update(q, a), remove: (q: Row) => asset.remove(q) } }));
mock.module('nf-account-kit:crypto', () => ({ cryptoFramework: { CryptoMode: { ENCRYPT_MODE: 0, DECRYPT_MODE: 1 },
  createRandom: () => ({ generateRandom: async (n: number) => crypto.random(n) }),
  createSymKeyGenerator: (algorithm: string) => { expect(algorithm).toBe('AES256'); return { convertKey: ({ data }: { data: Uint8Array }) => crypto.convert(data) }; },
  createCipher: (algorithm: string) => crypto.cipher(algorithm) } }));
mock.module('nf-account-kit:fs', () => ({ fileIo: { OpenMode,
  lstatSync: (p: string) => fs.lstatSync(p), statSync: (p: string | number) => fs.statSync(p), mkdtempSync: (p: string) => fs.mkdtempSync(p),
  listFileSync: (p: string, o: any) => fs.listFileSync(p, o), openSync: (p: string, m: number) => fs.openSync(p, m),
  closeSync: (f: any) => fs.closeSync(f), fsyncSync: (fd: number) => fs.fsyncSync(fd),
  readSync: (fd: number, b: ArrayBuffer, o: any) => fs.readSync(fd, b, o), writeSync: (fd: number, b: ArrayBuffer, o: any) => fs.writeSync(fd, b, o),
  renameSync: (a: string, b: string) => fs.renameSync(a, b), unlinkSync: (p: string) => fs.unlinkSync(p), rmdirSync: (p: string) => fs.rmdirSync(p) } }));
mock.module('nf-account-kit:native', () => ({ default: { secureFile: (fd: number) => fs.secureFile(fd) } }));
const platform = fileURLToPath(new URL('../entry/src/main/ets/platform/', import.meta.url));
await Bun.plugin({ name: 'account-vault-isolated-fixture', setup(build) {
  build.onResolve({ filter: /\.ets\?nf-account$/ }, args => ({ path: args.path.slice(0, -11), namespace: 'nf-account-source' }));
  build.onLoad({ filter: /\.ets$/, namespace: 'nf-account-source' }, async args => {
    let contents = await Bun.file(args.path).text();
    for (const [real, fake] of [['@kit.ArkTS', 'arkts'], ['@kit.AbilityKit', 'ability'], ['@kit.BasicServicesKit', 'basic'],
      ['@kit.AssetStoreKit', 'asset'], ['@kit.CryptoArchitectureKit', 'crypto'], ['@kit.CoreFileKit', 'fs'], ['libnf_host.so', 'native']]) {
      contents = contents.replaceAll(`'${real}'`, `'nf-account-kit:${fake}'`);
    }
    contents = contents.replaceAll("'./SessionVault'", `'${platform}SessionVault.ets?nf-account'`)
      .replaceAll("'./AccountVaultModel'", `'${platform}AccountVaultModel.ts'`).replaceAll("'./PlatformBoundary'", `'${platform}PlatformBoundary.ts'`);
    return { contents, loader: 'ts' };
  });
} });
const { saveAccount, restoreAccount, forgetAccount, clearAccountFiles } = await import(platform + 'AccountVault.ets?nf-account');
const { saveSession, restoreSession, cacheKey, proxySettingsKey, accountKey, restoreAccountKey } = await import(platform + 'SessionVault.ets?nf-account');

async function save(s: AccountScope = scope, pass: Uint8Array = password(), current = valid) {
  await saveAccount(ctx, s, user(), pass, current);
}
async function restored(s: AccountScope = scope) {
  const pair = await restoreAccount(ctx, s, valid);
  if (!pair) return null;
  const result = { username: pair.username.slice(), password: pair.password.slice() };
  pair.username.fill(0); pair.password.fill(0); return result;
}
function assertScrubbed() {
  expect(asset.inputs.every(zero)).toBe(true); expect(asset.outputs.every(zero)).toBe(true);
  expect(crypto.keyInputs.every(zero)).toBe(true); expect(crypto.keys.every(key => zero(key.data))).toBe(true);
  expect(crypto.inputs.every(zero)).toBe(true); expect(crypto.outputs.every(zero)).toBe(true);
  expect(fs.reads.every(zero)).toBe(true); expect(fs.writes.every(zero)).toBe(true);
  expect(fs.handles.size).toBe(0);
}

test('complete 128-byte UTF-8 username and 4096-byte password round-trip; only a 32-byte purpose key enters Asset', async () => {
  const username = encoder.encode('界'.repeat(42) + 'é'), pass = Uint8Array.from({ length: 4096 }, (_, i) => (i * 13) & 255);
  const expectedUser = username.slice(), expectedPass = pass.slice();
  const pending = saveAccount(ctx, scope, username, pass, valid); username.fill(0); pass.fill(0); await pending;
  const pair = await restoreAccount(ctx, scope, valid);
  expect(pair.username).toEqual(expectedUser); expect(pair.password).toEqual(expectedPass);
  pair.username.fill(0); pair.password.fill(0);
  const [alias, row] = [...asset.rows][0];
  expect(alias.startsWith('account-kek:')).toBe(true); expect(binary(row, Tag.SECRET).length).toBe(32);
  expect(row.get(Tag.ACCESSIBILITY)).toBe(Accessibility.DEVICE_UNLOCKED);
  expect(row.get(Tag.REQUIRE_PASSWORD_SET)).toBe(true); expect(row.get(Tag.SYNC_TYPE)).toBe(SyncType.NEVER);
  expect(fs.get(pathFor()).mode).toBe(0o600); expect(fs.get(root).mode).toBe(0o700); expect(fs.secured.length).toBe(1);
  expect(fs.stages()).toEqual([]); expect(fs.records()).toEqual([pathFor()]);
  expect(Buffer.from(fs.get(pathFor()).data).includes(Buffer.from(expectedUser))).toBe(false);
  expect(Buffer.from(fs.get(pathFor()).data).includes(Buffer.from(expectedPass))).toBe(false);
  expect(fs.listingLimits.every(n => n > 0 && n <= 257)).toBe(true);
  assertScrubbed();
});

test('scope and context are snapshotted before the first await, not rebound by later caller mutations', async () => {
  const mutable = { ...scope }, context = { ...ctx };
  const saving = saveAccount(context, mutable, user(), password(), valid);
  mutable.serverId = OTHER; mutable.profile = OTHER; mutable.authEpoch = E + 10;
  mutable.mount = 'https://unrelated.test/'; mutable.subject = 'different-subject'; context.filesDir = '/unrelated';
  await saving;
  expect(fs.records()).toEqual([pathFor()]); expect((await restored())!.password).toEqual(password());
  expect(crypto.randomOutputs.filter(bytes => bytes.length === 32).every(zero)).toBe(true);
  assertScrubbed();
});

test('size, UTF-8, identity and exact canonical-mount validation reject before any OS work, with no truncation', async () => {
  for (const bytes of [new Uint8Array(0), new Uint8Array(129), encoder.encode('界'.repeat(43))]) {
    await expect(saveAccount(ctx, scope, bytes, password(), valid)).rejects.toThrow('PAIR_SIZE');
  }
  for (const bytes of [Uint8Array.of(0xc0, 0xaf), Uint8Array.of(0xed, 0xa0, 0x80), Uint8Array.of(0xf4, 0x90, 0x80, 0x80), Uint8Array.of(0xe2)]) {
    await expect(saveAccount(ctx, scope, bytes, password(), valid)).rejects.toThrow('USERNAME_UTF8');
  }
  for (const n of [0, 4097, 16384]) await expect(save(scope, new Uint8Array(n))).rejects.toThrow('PAIR_SIZE');
  for (const patch of [{ serverId: S.toUpperCase() }, { profile: '../x' }, { authEpoch: 0 }, { authEpoch: NaN },
    { authEpoch: Number.MAX_SAFE_INTEGER + 1 }, { subject: '' }, { subject: '\ud800' }, { subject: '界'.repeat(342) },
    { mount: 'HTTPS://example.test/' }, { mount: 'https://example.test' }, { mount: 'https://example.test:443/' },
    { mount: 'https://example.test/a/../b/' }, { mount: 'https://example.test/a/%2f/' }, { mount: 'https://u@example.test/' },
    { mount: 'https://example.test/?q=x' }]) await expect(save({ ...scope, ...patch })).rejects.toThrow('INVALID_SCOPE');
  expect(asset.queries.length).toBe(0); expect(asset.inputs.length).toBe(0); expect(fs.secured.length).toBe(0); expect(crypto.randomOutputs.length).toBe(0);
});

test('explicitly authorized canonical HTTP is bound without an implicit HTTPS rewrite', async () => {
  const http = { ...scope, mount: 'http://127.0.0.1:8080/site/' };
  await save(http); expect((await restored(http))!.password).toEqual(password());
  await expect(restoreAccount(ctx, { ...http, mount: 'https://127.0.0.1:8080/site/' }, valid)).rejects.toThrow('BINDING_MISMATCH');
  assertScrubbed();
});

test('metadata binds all five scope fields, and a mismatched scope cannot overwrite or revoke the pair', async () => {
  await save(); const original = fs.get(pathFor()).data.slice();
  for (const patch of [{ serverId: OTHER }, { profile: OTHER }, { authEpoch: E + 1 },
    { mount: 'https://example.test/mount-b/' }, { subject: 'subject-v2' }]) {
    const other = { ...scope, ...patch };
    if (pathFor(other) !== pathFor()) fs.put(pathFor(other), 'file', 0o600, original);
    await expect(restoreAccount(ctx, other, valid)).rejects.toThrow('BINDING_MISMATCH');
  }
  const other = { ...scope, subject: 'subject-v2' };
  await expect(save(other)).rejects.toThrow('BINDING_MISMATCH');
  await expect(forgetAccount(ctx, other, valid)).rejects.toThrow('BINDING_MISMATCH');
  expect(fs.get(pathFor()).data).toEqual(original); expect((await restored())!.password).toEqual(password());
  assertScrubbed();
});

test('GCM rejects IV, tag and ciphertext tampering and scrubs unauthenticated update output', async () => {
  await save(); const original = fs.get(pathFor()).data.slice(), end = 10 + original[8] * 256 + original[9];
  for (const index of [end, end + 12, original.length - 1]) {
    fs.get(pathFor()).data = original.slice(); fs.get(pathFor()).data[index] ^= 1;
    await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('AUTH_FAILED');
    assertScrubbed();
  }
  fs.get(pathFor()).data = original; expect((await restored())!.password).toEqual(password());
});

test('rewriting public metadata to another expected mount still fails AEAD authentication', async () => {
  await save();
  const changed = { ...scope, mount: 'https://example.test/mount-b/' }, aad = accountMetadata(changed, text => encoder.encode(text));
  fs.get(pathFor()).data.set(aad, 10); aad.fill(0);
  await expect(restoreAccount(ctx, changed, valid)).rejects.toThrow('AUTH_FAILED');
  expect(crypto.outputs.some(bytes => bytes.length > 16)).toBe(true); assertScrubbed();
});

test('account, cache, proxy and 1024-byte session purposes are isolated; forgetting uses no Asset plaintext read', async () => {
  const cache = await cacheKey(S, P, E, valid), proxy = await proxySettingsKey();
  await saveSession(S, P, E, new Uint8Array(1024).fill(17), valid);
  await expect(saveSession(S, P, E, new Uint8Array(1025), valid)).rejects.toThrow('SESSION_SIZE');
  await save();
  expect(asset.rows.size).toBe(4); expect(new Set([...asset.rows.values()].map(row => text(binary(row, Tag.ALIAS)))).size).toBe(4);
  const account = await restoreAccountKey(S, P, E, valid);
  expect(account).not.toEqual(cache); expect(account).not.toEqual(proxy); account.fill(0);
  const reads = asset.outputs.length; await forgetAccount(ctx, scope, valid);
  expect(asset.outputs.length).toBe(reads); expect(asset.queries.at(-1)!.get(Tag.RETURN_TYPE)).toBe(ReturnType.ATTRIBUTES);
  expect(await restoreAccount(ctx, scope, valid)).toBeNull(); expect(asset.rows.size).toBe(3);
  expect((await restoreSession(S, P, E, valid))!.length).toBe(1024);
  expect(await cacheKey(S, P, E, valid)).toEqual(cache); expect(await proxySettingsKey()).toEqual(proxy);
  cache.fill(0); proxy.fill(0); assertScrubbed();
});

test('only a truly absent file returns null; locked/IPC-failed/missing keys cannot initialize or replace credentials', async () => {
  expect(await restoreAccount(ctx, scope, valid)).toBeNull(); await save();
  const bytes = fs.get(pathFor()).data.slice(), count = asset.inputs.length;
  for (const code of [201, 24000005, 24000007, 24000010]) {
    asset.readError = code;
    await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('READ_FAILED');
    await expect(save()).rejects.toThrow('READ_FAILED');
    expect(asset.inputs.length).toBe(count); expect(fs.get(pathFor()).data).toEqual(bytes); expect(fs.stages()).toEqual([]);
  }
  asset.readError = 0; asset.rows.clear();
  await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('KEY_GONE');
  expect(asset.inputs.length).toBe(count); assertScrubbed();
});

test('malformed Asset responses wipe all returned key views and fail instead of generating a new key', async () => {
  await save(); const count = asset.inputs.length;
  for (const n of [0, 31, 33, 1024, 1025]) {
    asset.queryRows = rows => { rows[0].set(Tag.SECRET, new Uint8Array(n).fill(42)); return rows; };
    await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('INVALID_RECORD');
  }
  asset.queryRows = rows => [rows[0], clone(rows[0])];
  await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('INVALID_RECORD');
  expect(asset.inputs.length).toBe(count); assertScrubbed();
});

test('stale and throwing current checks cannot touch the filesystem or Asset store', async () => {
  for (const current of [async () => false, async () => { throw Error('private'); }]) {
    await expect(save(scope, password(), current)).rejects.toThrow('STALE_SCOPE');
    await expect(restoreAccount(ctx, scope, current)).rejects.toThrow('STALE_SCOPE');
    await expect(forgetAccount(ctx, scope, current)).rejects.toThrow('STALE_SCOPE');
  }
  expect(fs.nodes.size).toBe(2); expect(asset.queries.length).toBe(0); assertScrubbed();
});

test('a newer queued save invalidates an in-flight old save; old rollback cannot erase its replacement', async () => {
  const pause = barrier(); crypto.beforeEncryptFinal = pause.wait;
  const old = save(scope, encoder.encode('older')); const rejected = old.then(() => '', (err: Error) => err.message);
  await pause.entered; const next = save(scope, encoder.encode('newer')); pause.release();
  expect(await rejected).toContain('STALE_SCOPE'); await next;
  expect((await restored())!.password).toEqual(encoder.encode('newer')); expect(fs.stages()).toEqual([]); assertScrubbed();
});

test('revocation while Asset add is pending rolls back that exact key and cleans the staged file', async () => {
  const pause = barrier(); let live = true; asset.afterAdd = pause.wait;
  const old = save(scope, password(), async () => live), rejected = old.then(() => '', (err: Error) => err.message);
  await pause.entered; live = false; const forgotten = forgetAccount(ctx, scope, valid); pause.release();
  expect(await rejected).toContain('STALE_SCOPE'); await forgotten;
  expect(fs.records()).toEqual([]); expect(fs.stages()).toEqual([]); expect(asset.rows.size).toBe(0); assertScrubbed();
});

test('logout cleanup serializes with late work, preserves other partitions, and cannot delete a newer queued save', async () => {
  const other = { ...scope, profile: OTHER }, elsewhere = { ...scope, serverId: OTHER };
  await save(); await save(other); await save(elsewhere);
  const pause = barrier(); fs.beforeSecure = pause.wait;
  const old = save({ ...scope, authEpoch: E + 1 }), rejected = old.then(() => '', (err: Error) => err.message);
  await pause.entered;
  const clearing = clearAccountFiles(ctx, S, P), newer = { ...scope, authEpoch: E + 2 };
  const saving = save(newer, encoder.encode('new-epoch')); pause.release();
  expect(await rejected).toContain('STALE_SCOPE'); await clearing; await saving;
  expect(await restored()).toBeNull(); expect((await restored(other))!.password).toEqual(password());
  expect((await restored(elsewhere))!.password).toEqual(password()); expect((await restored(newer))!.password).toEqual(encoder.encode('new-epoch'));
  expect(fs.records().length).toBe(3); expect(fs.stages()).toEqual([]); assertScrubbed();
});

test('a superseded forget cannot delete the key or file used by the later remember choice', async () => {
  await save(); const pause = barrier(); asset.afterQuery = pause.wait;
  const forgetting = forgetAccount(ctx, scope, valid), rejected = forgetting.then(() => '', (err: Error) => err.message);
  await pause.entered; const saving = save(scope, encoder.encode('fresh-choice')); pause.release();
  expect(await rejected).toContain('STALE_SCOPE'); await saving;
  expect((await restored())!.password).toEqual(encoder.encode('fresh-choice')); expect(asset.rows.size).toBe(1); assertScrubbed();
});

test('revocation after a decrypt update cannot release an unauthenticated or stale pair', async () => {
  await save(); let live = true;
  crypto.afterDecryptUpdate = async () => { live = false; };
  await expect(restoreAccount(ctx, scope, async () => live)).rejects.toThrow('STALE_SCOPE'); assertScrubbed();
  const pause = barrier(); crypto.afterDecryptUpdate = pause.wait;
  const reading = restoreAccount(ctx, scope, valid), rejected = reading.then(() => '', (err: Error) => err.message);
  await pause.entered; const clearing = clearAccountFiles(ctx, S, P); pause.release();
  expect(await rejected).toContain('STALE_SCOPE'); await clearing; expect(fs.records()).toEqual([]); assertScrubbed();
});

test('post-commit rollback is inode-conditional and preserves an intervening replacement', async () => {
  await save(scope, encoder.encode('new-authorized-record')); const fresh = fs.get(pathFor()).data.slice();
  let live = true;
  fs.afterCommit = () => { fs.put(pathFor(), 'file', 0o600, fresh); live = false; };
  await expect(save(scope, encoder.encode('late-old-write'), async () => live)).rejects.toThrow('STALE_SCOPE');
  expect((await restored())!.password).toEqual(encoder.encode('new-authorized-record')); assertScrubbed();
});

test('unknown rename completion removes only its own write; failed cleanup reports pending and can be retried', async () => {
  fs.renameErrorAfterCommit = true;
  await expect(save()).rejects.toThrow('IO_FAILED'); expect(fs.records()).toEqual([]); expect(fs.stages()).toEqual([]); assertScrubbed();
  fs.unlinkError = 13900012;
  await expect(save()).rejects.toThrow('ERASE_PENDING'); expect(fs.records().length).toBe(1);
  fs.unlinkError = 0; fs.renameErrorAfterCommit = false; asset.readError = 24000005;
  await clearAccountFiles(ctx, S, P); await clearAccountFiles(ctx, S, P);
  expect(fs.records()).toEqual([]); expect(fs.stages()).toEqual([]); assertScrubbed();
});

test('secureFile refusal or an incorrect mode never permits ciphertext writes or a saved-credential success', async () => {
  for (const mode of ['refuse', 'insecure']) {
    fs.secureResult = mode === 'refuse' ? -1 : 0; fs.insecureResult = mode === 'insecure';
    await expect(save()).rejects.toThrow('FILE_POLICY');
    expect(fs.writes.length).toBe(0); expect(asset.inputs.length).toBe(0); expect(fs.stages()).toEqual([]); assertScrubbed();
  }
});

test('read policies reject broad permissions, symlinks, unsafe root changes and oversize files', async () => {
  await save(); const original = fs.get(pathFor()).data.slice();
  fs.get(pathFor()).mode = 0o640; await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('FILE_POLICY');
  fs.get(pathFor()).mode = 0o600; fs.get(pathFor()).kind = 'link';
  await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('FILE_POLICY');
  await expect(clearAccountFiles(ctx, S, P)).rejects.toThrow('ERASE_PENDING');
  fs.get(pathFor()).kind = 'file'; fs.get(root).mode = 0o770;
  await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('FILE_POLICY');
  fs.get(root).mode = 0o700; fs.get(root).kind = 'link';
  await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('FILE_POLICY'); fs.get(root).kind = 'directory';
  fs.get(pathFor()).data = new Uint8Array(8193);
  await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('FILE_SIZE');
  fs.get(pathFor()).data = original; expect((await restored())!.password).toEqual(password()); assertScrubbed();
});

test('short I/O and non-absence filesystem errors fail closed without a plaintext fallback', async () => {
  fs.shortWrite = true; await expect(save()).rejects.toThrow('WRITE_FAILED');
  expect(fs.records()).toEqual([]); expect(fs.stages()).toEqual([]); assertScrubbed();
  fs.shortWrite = false; await save(); const original = fs.get(pathFor()).data.slice();
  fs.shortRead = true; await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('FILE_SIZE');
  fs.shortRead = false; fs.readError = 13900012;
  await expect(restoreAccount(ctx, scope, valid)).rejects.toThrow('IO_FAILED');
  expect(fs.get(pathFor()).data).toEqual(original); assertScrubbed();
});

test('every crypto failure clears exported keys, native-key doubles and plaintext inputs/outputs', async () => {
  for (const stage of ['convert', 'init', 'update', 'final']) {
    crypto.fail = stage; await expect(save()).rejects.toThrow('CRYPTO_FAILED');
    expect(fs.records()).toEqual([]); expect(fs.stages()).toEqual([]); assertScrubbed();
  }
  crypto.fail = ''; crypto.badRandomSize = 12;
  await expect(save()).rejects.toThrow('CRYPTO_FAILED');
  expect(crypto.randomOutputs.filter(bytes => bytes.length === 11).every(zero)).toBe(true); assertScrubbed();
});

test('bounded account storage refuses new records rather than overwriting unrelated ciphertext', async () => {
  fs.put(root, 'directory', 0o700);
  for (let i = 0; i < ACCOUNT_RECORDS; i++) fs.put(`${root}/${i.toString(16).padStart(32, '0')}-${P}-1.bin`, 'file', 0o600, Uint8Array.of(1));
  await expect(save()).rejects.toThrow('FILE_LIMIT');
  expect(fs.records().length).toBe(ACCOUNT_RECORDS); expect(fs.secured.length).toBe(0); expect(asset.inputs.length).toBe(0);
  expect(fs.listingLimits.every(n => n <= 257)).toBe(true);
});

test('cleanup refuses unknown children instead of recursively following or deleting them', async () => {
  await save(); const dir = `${root}/.pending-${S}-${P}-${E}-ABC123`;
  fs.put(dir, 'directory', 0o700); fs.put(dir + '/unowned', 'directory', 0o700); fs.put(dir + '/unowned/value', 'file', 0o600, Uint8Array.of(9));
  await expect(clearAccountFiles(ctx, S, P)).rejects.toThrow('ERASE_PENDING');
  expect(fs.get(dir + '/unowned/value').data).toEqual(Uint8Array.of(9));
  expect(fs.records()).toEqual([]); assertScrubbed();
});

test('framing enforces a complete pair and rejects trailing bytes; the caller controls returned byte ownership', () => {
  const u = user(), p = new Uint8Array(4096).fill(19), plain = packAccountPair(u, p);
  u.fill(0); p.fill(0); const pair = unpackAccountPair(plain);
  expect(pair.username).toEqual(user()); expect(pair.password.length).toBe(4096);
  const extra = new Uint8Array(plain.length + 1); extra.set(plain);
  expect(() => unpackAccountPair(extra)).toThrow('PAIR_ENCODING');
  const invalid = plain.slice(); invalid[0] = 0; invalid[1] = 0; invalid[2] = (invalid.length - 4) >>> 8; invalid[3] = (invalid.length - 4) & 255;
  expect(() => unpackAccountPair(invalid)).toThrow('PAIR_SIZE');
  pair.username.fill(0); pair.password.fill(0); plain.fill(0); extra.fill(0); invalid.fill(0);
});
