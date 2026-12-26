import { common } from '@kit.AbilityKit';
import { util } from '@kit.ArkTS';
import { BusinessError } from '@kit.BasicServicesKit';
import { fileIo as fs } from '@kit.CoreFileKit';
import { cryptoFramework } from '@kit.CryptoArchitectureKit';
import nfHost from 'libnf_host.so';
import { accountKey, restoreAccountKey, forgetAccountKey } from './SessionVault';
import { partitionKey } from './PlatformBoundary';
import { AccountScope, AccountPair, ACCOUNT_MAGIC, ACCOUNT_FILE_BYTES, ACCOUNT_RECORDS, ACCOUNT_ENTRIES,
  snapshotAccountScope, accountMetadata, packAccountPair, unpackAccountPair, accountBytesEqual,
  accountQueue, accountGuard, requireCurrent } from './AccountVaultModel';
export type { AccountScope, AccountPair } from './AccountVaultModel';

type IsCurrent = () => Promise<boolean>;
const ROOT_NAME: string = 'nf-account-v1';
const MISSING: number = 13900002;
const IV_BYTES: number = 12;
const TAG_BYTES: number = 16;
const RECORD_NAME: RegExp = /^[0-9a-f]{32}-[0-9a-f]{32}-[1-9][0-9]{0,15}\.bin$/;
const STAGE_NAME: RegExp = /^\.pending-[0-9a-f]{32}-[0-9a-f]{32}-[1-9][0-9]{0,15}-[A-Za-z0-9]{6}$/;

class Root {
  constructor(readonly path: string, readonly stat: fs.Stat) {}
}
class CipherRecord {
  constructor(readonly bytes: Uint8Array, readonly stat: fs.Stat) {}
}
class Stage {
  closed: boolean = false;
  constructor(readonly root: Root, readonly dir: string, readonly dirStat: fs.Stat,
    readonly file: fs.File, readonly stat: fs.Stat) {}
  path(): string { return this.dir + '/sealed'; }
}

function encode(text: string): Uint8Array { return new util.TextEncoder().encodeInto(text); }
function failure(err: Error): Error {
  // Never propagate an SDK path, IPC text, credentials or crypto diagnostic to a UI or log.
  const message = err instanceof Error ? err.message : '';
  return new Error(/^(ACCOUNT|VAULT)_[A-Z0-9_]+$/.test(message) ? message : 'ACCOUNT_IO_FAILED');
}
function basePath(ctx: common.UIAbilityContext): string {
  const path = ctx.filesDir;
  if (typeof path !== 'string' || !path.startsWith('/') || path.endsWith('/') || path.length > 4096 ||
      /[\x00-\x1f\\]/.test(path) || path.split('/').some(part => part === '.' || part === '..') || path.includes('//')) {
    throw new Error('ACCOUNT_FILE_POLICY');
  }
  return path;
}
function statOrNull(path: string): fs.Stat | null {
  try { return fs.lstatSync(path); }
  catch (err) { if ((err as BusinessError).code === MISSING) return null; throw new Error('ACCOUNT_IO_FAILED'); }
}
function directory(stat: fs.Stat, privateMode: boolean): void {
  if (!stat.isDirectory() || stat.isSymbolicLink() || (privateMode && (stat.mode & 0o7777) !== 0o700)) {
    throw new Error('ACCOUNT_FILE_POLICY');
  }
}
function regular(stat: fs.Stat, uid: number, privateMode: boolean): void {
  if (!stat.isFile() || stat.isSymbolicLink() || stat.uid !== uid || !Number.isSafeInteger(stat.size) || stat.size < 0 ||
      (privateMode && (stat.mode & 0o7777) !== 0o600)) throw new Error('ACCOUNT_FILE_POLICY');
}
function checkRoot(root: Root): void {
  const stat = statOrNull(root.path);
  if (stat === null || stat.ino !== root.stat.ino || stat.uid !== root.stat.uid) throw new Error('ACCOUNT_FILE_POLICY');
  directory(stat, true);
}
function emptyDirectory(path: string, expected: fs.Stat): void {
  const stat = statOrNull(path);
  if (stat === null) return;
  directory(stat, true);
  if (stat.ino !== expected.ino || fs.listFileSync(path, { recursion: false, listNum: 1 }).length !== 0) {
    throw new Error('ACCOUNT_ERASE_PENDING');
  }
  // FileKit rmdir can be recursive: invoke it only after verifying this owned directory is empty.
  fs.rmdirSync(path);
}
function openRoot(base: string, create: boolean): Root | null {
  const baseStat = statOrNull(base);
  if (baseStat === null) throw new Error('ACCOUNT_FILE_POLICY');
  directory(baseStat, false);
  const path = base + '/' + ROOT_NAME;
  let stat = statOrNull(path);
  if (stat === null) {
    if (!create) return null;
    // mkdtemp creates an exclusive random directory. No undocumented EXCL/chmod flags or permission argument.
    const prefix = base + '/.nf-account-init-';
    const temporary = fs.mkdtempSync(prefix + 'XXXXXX');
    if (!temporary.startsWith(prefix) || !/^[A-Za-z0-9]{6}$/.test(temporary.slice(prefix.length))) throw new Error('ACCOUNT_FILE_POLICY');
    const temporaryStat = fs.lstatSync(temporary);
    try {
      directory(temporaryStat, true);
      if (temporaryStat.uid !== baseStat.uid) throw new Error('ACCOUNT_FILE_POLICY');
      fs.renameSync(temporary, path);
    } finally { emptyDirectory(temporary, temporaryStat); }
    stat = fs.lstatSync(path);
  }
  directory(stat, true);
  if (stat.uid !== baseStat.uid) throw new Error('ACCOUNT_FILE_POLICY');
  return new Root(path, stat);
}
function entries(root: Root): string[] {
  checkRoot(root);
  const names = fs.listFileSync(root.path, { recursion: false, listNum: ACCOUNT_ENTRIES + 1 });
  if (names.length > ACCOUNT_ENTRIES || names.some(name => !RECORD_NAME.test(name) && !STAGE_NAME.test(name))) {
    throw new Error('ACCOUNT_FILE_LIMIT');
  }
  return names;
}
function fileName(scope: AccountScope): string { return scope.serverId + '-' + scope.profile + '-' + scope.authEpoch.toString() + '.bin'; }
function syncRoot(root: Root): void {
  checkRoot(root);
  const file = fs.openSync(root.path, fs.OpenMode.READ_ONLY | fs.OpenMode.DIR | fs.OpenMode.NOFOLLOW);
  try {
    const stat = fs.statSync(file.fd);
    if (stat.ino !== root.stat.ino) throw new Error('ACCOUNT_FILE_POLICY');
    directory(stat, true); fs.fsyncSync(file.fd);
  } finally { fs.closeSync(file); }
}
function readRecord(root: Root, path: string): CipherRecord | null {
  checkRoot(root);
  const before = statOrNull(path);
  if (before === null) return null;
  regular(before, root.stat.uid, true);
  if (before.size < 10 + IV_BYTES + TAG_BYTES + 6 || before.size > ACCOUNT_FILE_BYTES) throw new Error('ACCOUNT_FILE_SIZE');
  const file = fs.openSync(path, fs.OpenMode.READ_ONLY | fs.OpenMode.NOFOLLOW | fs.OpenMode.NONBLOCK);
  let bytes: Uint8Array | null = null, closed = false;
  try {
    const stat = fs.statSync(file.fd);
    regular(stat, root.stat.uid, true);
    if (stat.ino !== before.ino || stat.size !== before.size) throw new Error('ACCOUNT_FILE_POLICY');
    bytes = new Uint8Array(stat.size);
    if (fs.readSync(file.fd, bytes.buffer, { offset: 0, length: bytes.byteLength }) !== bytes.byteLength) {
      throw new Error('ACCOUNT_FILE_SIZE');
    }
    const after = fs.statSync(file.fd), linked = statOrNull(path);
    regular(after, root.stat.uid, true);
    if (after.size !== stat.size || linked === null || linked.ino !== stat.ino || linked.isSymbolicLink()) {
      throw new Error('ACCOUNT_FILE_POLICY');
    }
    checkRoot(root);
    fs.closeSync(file); closed = true;
    const result = new CipherRecord(bytes, stat); bytes = null; return result;
  } finally { if (bytes !== null) bytes.fill(0); if (!closed) fs.closeSync(file); }
}
function metadataEnd(bytes: Uint8Array, aad: Uint8Array): number {
  if (bytes.byteLength < 10 || !accountBytesEqual(bytes.subarray(0, 8), ACCOUNT_MAGIC)) throw new Error('ACCOUNT_BINDING_MISMATCH');
  const size = bytes[8] * 256 + bytes[9], end = 10 + size;
  if (size !== aad.byteLength || bytes.byteLength < end + IV_BYTES + TAG_BYTES + 6 ||
      !accountBytesEqual(bytes.subarray(10, end), aad)) throw new Error('ACCOUNT_BINDING_MISMATCH');
  return end;
}
function unlinkOwn(root: Root, path: string, expected: fs.Stat): void {
  checkRoot(root);
  const current = statOrNull(path);
  if (current === null || current.ino !== expected.ino) return; // Never erase an intervening replacement.
  regular(current, root.stat.uid, false);
  try { fs.unlinkSync(path); }
  catch (err) { if ((err as BusinessError).code !== MISSING) throw new Error('ACCOUNT_ERASE_PENDING'); }
}
function removeStage(root: Root, path: string, expected: fs.Stat): void {
  checkRoot(root);
  const stat = statOrNull(path);
  if (stat === null) return;
  directory(stat, true);
  if (stat.ino !== expected.ino || stat.uid !== root.stat.uid) throw new Error('ACCOUNT_ERASE_PENDING');
  const names = fs.listFileSync(path, { recursion: false, listNum: 2 });
  if (names.length > 1 || (names.length === 1 && names[0] !== 'sealed')) throw new Error('ACCOUNT_ERASE_PENDING');
  if (names.length === 1) {
    const sealed = fs.lstatSync(path + '/sealed');
    regular(sealed, root.stat.uid, false); unlinkOwn(root, path + '/sealed', sealed);
  }
  emptyDirectory(path, expected);
}
async function prepareStage(root: Root, name: string, isCurrent: IsCurrent): Promise<Stage> {
  const names = entries(root);
  if (names.length - (names.includes(name) ? 1 : 0) >= ACCOUNT_RECORDS) throw new Error('ACCOUNT_FILE_LIMIT');
  const prefix = root.path + '/.pending-' + name.slice(0, -4) + '-';
  const dir = fs.mkdtempSync(prefix + 'XXXXXX');
  if (!dir.startsWith(prefix) || !/^[A-Za-z0-9]{6}$/.test(dir.slice(prefix.length))) throw new Error('ACCOUNT_FILE_POLICY');
  const dirStat = fs.lstatSync(dir);
  let file: fs.File | null = null, kept = false;
  try {
    directory(dirStat, true);
    if (dirStat.uid !== root.stat.uid) throw new Error('ACCOUNT_FILE_POLICY');
    checkRoot(root);
    // The random, app-private directory is new and the fixed child is absent. NOFOLLOW rejects links.
    if (statOrNull(dir + '/sealed') !== null) throw new Error('ACCOUNT_FILE_POLICY');
    file = fs.openSync(dir + '/sealed', fs.OpenMode.READ_WRITE | fs.OpenMode.CREATE | fs.OpenMode.NOFOLLOW | fs.OpenMode.NONBLOCK);
    const before = fs.statSync(file.fd);
    regular(before, root.stat.uid, false);
    if (before.size !== 0 || await nfHost.secureFile(file.fd) !== 0) throw new Error('ACCOUNT_FILE_POLICY');
    // secureFile owns a duplicated fd, checks owner/regular/nlink=1/empty and fchmods 0600 before any write.
    await requireCurrent(isCurrent); checkRoot(root);
    const stat = fs.statSync(file.fd), linked = fs.lstatSync(dir + '/sealed'), directoryNow = fs.lstatSync(dir);
    regular(stat, root.stat.uid, true);
    directory(directoryNow, true);
    if (stat.size !== 0 || stat.ino !== before.ino || linked.ino !== stat.ino || linked.isSymbolicLink() ||
        directoryNow.ino !== dirStat.ino) throw new Error('ACCOUNT_FILE_POLICY');
    const stage = new Stage(root, dir, dirStat, file, stat); kept = true; return stage;
  } finally {
    if (!kept) {
      try { if (file !== null) fs.closeSync(file); }
      finally { removeStage(root, dir, dirStat); }
    }
  }
}

async function seal(key: Uint8Array, plain: Uint8Array, aad: Uint8Array): Promise<Uint8Array> {
  let sym: cryptoFramework.SymKey | null = null, iv: Uint8Array | null = null;
  let encrypted: Uint8Array | null = null, tag: Uint8Array | null = null;
  const emptyTag = new Uint8Array(TAG_BYTES);
  try {
    iv = (await cryptoFramework.createRandom().generateRandom(IV_BYTES)).data;
    if (!(iv instanceof Uint8Array) || iv.byteLength !== IV_BYTES) throw new Error('ACCOUNT_CRYPTO_FAILED');
    sym = await cryptoFramework.createSymKeyGenerator('AES256').convertKey({ data: key });
    const cipher = cryptoFramework.createCipher('AES256|GCM|NoPadding');
    const params: cryptoFramework.GcmParamsSpec = { algName: 'GcmParamsSpec', iv: { data: iv }, aad: { data: aad }, authTag: { data: emptyTag } };
    await cipher.init(cryptoFramework.CryptoMode.ENCRYPT_MODE, sym, params);
    encrypted = (await cipher.update({ data: plain })).data;
    // GCM update emits ciphertext; doFinal(null) emits the 16-byte tag, not plaintext or a session token.
    const final = await cipher.doFinal(null); tag = final === null ? null : final.data;
    if (!(encrypted instanceof Uint8Array) || encrypted.byteLength !== plain.byteLength ||
        !(tag instanceof Uint8Array) || tag.byteLength !== TAG_BYTES) throw new Error('ACCOUNT_CRYPTO_FAILED');
    sym.clearMem(); sym = null;
    const bytes = new Uint8Array(10 + aad.byteLength + IV_BYTES + TAG_BYTES + encrypted.byteLength);
    if (bytes.byteLength > ACCOUNT_FILE_BYTES) throw new Error('ACCOUNT_FILE_SIZE');
    bytes.set(ACCOUNT_MAGIC); bytes[8] = aad.byteLength >>> 8; bytes[9] = aad.byteLength & 255; bytes.set(aad, 10);
    let offset = 10 + aad.byteLength; bytes.set(iv, offset); offset += IV_BYTES; bytes.set(tag, offset); offset += TAG_BYTES;
    bytes.set(encrypted, offset); return bytes;
  } catch { throw new Error('ACCOUNT_CRYPTO_FAILED'); }
  finally {
    if (iv instanceof Uint8Array) iv.fill(0); if (encrypted instanceof Uint8Array) encrypted.fill(0);
    if (tag instanceof Uint8Array) tag.fill(0); emptyTag.fill(0);
    if (sym !== null) { try { sym.clearMem(); } catch {} }
  }
}
async function unseal(key: Uint8Array, bytes: Uint8Array, aad: Uint8Array): Promise<Uint8Array> {
  const end = metadataEnd(bytes, aad);
  const iv = bytes.slice(end, end + IV_BYTES), tag = bytes.slice(end + IV_BYTES, end + IV_BYTES + TAG_BYTES);
  const encrypted = bytes.slice(end + IV_BYTES + TAG_BYTES);
  let sym: cryptoFramework.SymKey | null = null, plain: Uint8Array | null = null, tail: Uint8Array | null = null;
  try {
    sym = await cryptoFramework.createSymKeyGenerator('AES256').convertKey({ data: key });
    const cipher = cryptoFramework.createCipher('AES256|GCM|NoPadding');
    const params: cryptoFramework.GcmParamsSpec = { algName: 'GcmParamsSpec', iv: { data: iv }, aad: { data: aad }, authTag: { data: tag } };
    await cipher.init(cryptoFramework.CryptoMode.DECRYPT_MODE, sym, params);
    plain = (await cipher.update({ data: encrypted })).data;
    // update can contain unauthenticated plaintext. Never parse/release it until doFinal verifies the tag.
    const final = await cipher.doFinal(null); tail = final === null ? null : final.data;
    if (!(plain instanceof Uint8Array) || plain.byteLength !== encrypted.byteLength ||
        (tail !== null && (!(tail instanceof Uint8Array) || tail.byteLength !== 0))) throw new Error('ACCOUNT_AUTH_FAILED');
    sym.clearMem(); sym = null;
    return new Uint8Array(plain);
  } catch { throw new Error('ACCOUNT_AUTH_FAILED'); }
  finally {
    iv.fill(0); tag.fill(0); encrypted.fill(0);
    if (plain instanceof Uint8Array) plain.fill(0); if (tail instanceof Uint8Array) tail.fill(0);
    if (sym !== null) { try { sym.clearMem(); } catch {} }
  }
}

// Only explicit native remember consent may call this after core verification. Borrowed inputs remain caller-owned.
export async function saveAccount(ctx: common.UIAbilityContext, input: AccountScope, username: Uint8Array,
  password: Uint8Array, isCurrent: IsCurrent): Promise<void> {
  const scope = snapshotAccountScope(input), base = basePath(ctx), aad = accountMetadata(scope, encode);
  let plain: Uint8Array | null = null;
  try {
    plain = packAccountPair(username, password);
    const owned = plain;
    await accountQueue(base + ':' + partitionKey(scope.serverId, scope.profile), true, async latest => {
      const current = accountGuard(latest, isCurrent);
      await requireCurrent(current);
      const root = openRoot(base, true);
      if (root === null) throw new Error('ACCOUNT_FILE_POLICY');
      const name = fileName(scope), path = root.path + '/' + name;
      const previous = readRecord(root, path);
      try { if (previous !== null) metadataEnd(previous.bytes, aad); }
      finally { if (previous !== null) previous.bytes.fill(0); }
      let stage: Stage | null = null, key: Uint8Array | null = null, encrypted: Uint8Array | null = null;
      let renameAttempted = false, completed = false;
      try {
        stage = await prepareStage(root, name, current);
        key = await accountKey(scope.serverId, scope.profile, scope.authEpoch, current);
        await requireCurrent(current);
        encrypted = await seal(key, owned, aad); key.fill(0);
        await requireCurrent(current); checkRoot(root);
        if (fs.writeSync(stage.file.fd, encrypted.buffer, { offset: 0, length: encrypted.byteLength }) !== encrypted.byteLength) {
          throw new Error('ACCOUNT_WRITE_FAILED');
        }
        fs.fsyncSync(stage.file.fd);
        const written = fs.statSync(stage.file.fd);
        regular(written, root.stat.uid, true);
        if (written.ino !== stage.stat.ino || written.size !== encrypted.byteLength) throw new Error('ACCOUNT_WRITE_FAILED');
        await requireCurrent(current); checkRoot(root);
        const linked = statOrNull(path), staged = fs.lstatSync(stage.path()), dir = fs.lstatSync(stage.dir);
        if ((previous === null ? linked !== null : linked === null || linked.ino !== previous.stat.ino)) {
          throw new Error('ACCOUNT_WRITE_CONFLICT');
        }
        if (staged.isSymbolicLink() || staged.ino !== stage.stat.ino || dir.ino !== stage.dirStat.ino || dir.isSymbolicLink()) {
          throw new Error('ACCOUNT_FILE_POLICY');
        }
        renameAttempted = true; fs.renameSync(stage.path(), path); syncRoot(root);
        await requireCurrent(current); // Includes cancellation while the atomic rename was in flight.
        fs.closeSync(stage.file); stage.closed = true;
        removeStage(root, stage.dir, stage.dirStat);
        completed = true;
      } finally {
        if (key !== null) key.fill(0); if (encrypted !== null) encrypted.fill(0);
        if (stage !== null) {
          let cleanupFailed = false;
          // Retain the owned fd through conditional rollback so its inode cannot be recycled meanwhile.
          try { if (renameAttempted && !completed) { unlinkOwn(root, path, stage.stat); syncRoot(root); } } catch { cleanupFailed = true; }
          try { removeStage(root, stage.dir, stage.dirStat); } catch { cleanupFailed = true; }
          try { if (!stage.closed) fs.closeSync(stage.file); } catch { cleanupFailed = true; }
          if (cleanupFailed) throw new Error('ACCOUNT_ERASE_PENDING');
        }
      }
    });
  } catch (err) { throw failure(err as Error); }
  finally { if (plain !== null) plain.fill(0); aad.fill(0); }
}

// A null result means a genuinely absent file. Missing keys, locks, IPC failures, tampering and stale scopes reject.
// The returned complete pair is caller-owned and MUST be wiped after the native core copies it.
export async function restoreAccount(ctx: common.UIAbilityContext, input: AccountScope, isCurrent: IsCurrent): Promise<AccountPair | null> {
  const scope = snapshotAccountScope(input), base = basePath(ctx), aad = accountMetadata(scope, encode);
  try {
    return await accountQueue(base + ':' + partitionKey(scope.serverId, scope.profile), false, async latest => {
      const current = accountGuard(latest, isCurrent);
      await requireCurrent(current);
      const root = openRoot(base, false), record = root === null ? null : readRecord(root, root.path + '/' + fileName(scope));
      if (record === null) { await requireCurrent(current); return null; }
      let key: Uint8Array | null = null, plain: Uint8Array | null = null, pair: AccountPair | null = null, delivered = false;
      try {
        metadataEnd(record.bytes, aad);
        key = await restoreAccountKey(scope.serverId, scope.profile, scope.authEpoch, current);
        if (key === null) throw new Error('ACCOUNT_KEY_GONE');
        await requireCurrent(current);
        plain = await unseal(key, record.bytes, aad); key.fill(0);
        await requireCurrent(current);
        pair = unpackAccountPair(plain);
        await requireCurrent(current);
        delivered = true; return pair;
      } finally {
        record.bytes.fill(0); if (key !== null) key.fill(0); if (plain !== null) plain.fill(0);
        if (!delivered && pair !== null) { pair.username.fill(0); pair.password.fill(0); }
      }
    });
  } catch (err) { throw failure(err as Error); }
  finally { aad.fill(0); }
}

export async function forgetAccount(ctx: common.UIAbilityContext, input: AccountScope, isCurrent: IsCurrent): Promise<void> {
  const scope = snapshotAccountScope(input), base = basePath(ctx), aad = accountMetadata(scope, encode);
  try {
    await accountQueue(base + ':' + partitionKey(scope.serverId, scope.profile), true, async latest => {
      const current = accountGuard(latest, isCurrent);
      await requireCurrent(current);
      const root = openRoot(base, false), path = root === null ? '' : root.path + '/' + fileName(scope);
      const record = root === null ? null : readRecord(root, path);
      if (record !== null && root !== null) {
        try {
          metadataEnd(record.bytes, aad); await requireCurrent(current);
          unlinkOwn(root, path, record.stat); syncRoot(root);
        } finally { record.bytes.fill(0); }
      }
      await requireCurrent(current);
      await forgetAccountKey(scope.serverId, scope.profile, scope.authEpoch, current);
      await requireCurrent(current);
    });
  } catch (err) { throw failure(err as Error); }
  finally { aad.fill(0); }
}

// Logout first revokes native authority, then awaits this and clearServerAssets. No Asset query/decryption here.
// Serial ordering means a queued new save runs after cleanup; cleanup never scans/removes another partition.
export async function clearAccountFiles(ctx: common.UIAbilityContext, serverId: string, profile: string): Promise<void> {
  const partition = partitionKey(serverId, profile), base = basePath(ctx);
  try {
    await accountQueue(base + ':' + partition, true, async () => {
      const root = openRoot(base, false);
      if (root === null) return;
      const prefix = serverId + '-' + profile + '-';
      const names = entries(root);
      let failed = false;
      for (const name of names) {
        if (!name.startsWith(prefix) && !name.startsWith('.pending-' + prefix)) continue;
        const path = root.path + '/' + name;
        try {
          const stat = statOrNull(path);
          if (stat === null) continue;
          if (RECORD_NAME.test(name)) unlinkOwn(root, path, stat);
          else removeStage(root, path, stat);
        } catch { failed = true; }
      }
      try { syncRoot(root); } catch { failed = true; }
      if (failed) throw new Error('ACCOUNT_ERASE_PENDING');
    });
  } catch (err) { throw failure(err as Error); }
}
