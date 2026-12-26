import { util } from '@kit.ArkTS';
import { asset } from '@kit.AssetStoreKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { cryptoFramework } from '@kit.CryptoArchitectureKit';
import { partitionKey } from './PlatformBoundary';

// Asset Store limits SECRET to 1..1024 bytes, below the core's 16 KiB session envelope.
const MAX_SECRET: number = 1024;
const KEY_BYTES: number = 32;
const STAMP_BYTES: number = 16;
// Public CAS revision, not a credential. This label can be replaced atomically alongside SECRET.
const REVISION: asset.Tag = asset.Tag.DATA_LABEL_NORMAL_1;
const NOT_FOUND: number = 24000002;
const DUPLICATED: number = 24000003;
type IsCurrent = () => Promise<boolean>;
enum Kind { Session, CacheKey, ProxyKey, AccountKey }

class Slot {
  readonly alias: Uint8Array;
  readonly partition: Uint8Array;
  readonly kind: Kind;

  constructor(kind: Kind, alias: string, partition: string) {
    const encoder = new util.TextEncoder();
    this.kind = kind;
    this.alias = encoder.encodeInto(alias);
    this.partition = encoder.encodeInto(partition);
  }

  match(): asset.AssetMap {
    const q: asset.AssetMap = new Map<asset.Tag, asset.Value>();
    q.set(asset.Tag.ALIAS, this.alias);
    q.set(asset.Tag.DATA_LABEL_CRITICAL_1, this.partition);
    return q;
  }
}

function serverSlot(serverId: string, profile: string, epoch: number, kind: Kind): Slot {
  const scope = partitionKey(serverId, profile); // Logout matches exactly this label.
  if (!Number.isSafeInteger(epoch) || epoch <= 0) throw new Error('VAULT_INVALID_EPOCH');
  const purpose = kind === Kind.Session ? 'session:' : kind === Kind.AccountKey ? 'account-kek:' : 'cache-kek:';
  return new Slot(kind, purpose + scope + ':' + epoch.toString(), scope);
}

async function live(isCurrent: IsCurrent): Promise<boolean> {
  try { return (await isCurrent()) === true; } catch { return false; }
}

async function randomBytes(length: number): Promise<Uint8Array> {
  try {
    const bytes = (await cryptoFramework.createRandom().generateRandom(length)).data;
    if (bytes instanceof Uint8Array && bytes.byteLength === length) return bytes;
    if (bytes instanceof Uint8Array) bytes.fill(0);
  } catch {}
  throw new Error('VAULT_RANDOM_UNAVAILABLE');
}

function sameBytes(value: asset.Value | undefined, expected: Uint8Array): boolean {
  if (!(value instanceof Uint8Array) || value.byteLength !== expected.byteLength) return false;
  for (let i = 0; i < expected.byteLength; i++) if (value[i] !== expected[i]) return false;
  return true;
}

function deviceOnly(attrs: asset.AssetMap, slot: Slot): void {
  attrs.set(asset.Tag.ACCESSIBILITY, asset.Accessibility.DEVICE_UNLOCKED);
  attrs.set(asset.Tag.REQUIRE_PASSWORD_SET, slot.kind !== Kind.ProxyKey);
  attrs.set(asset.Tag.SYNC_TYPE, asset.SyncType.NEVER);
}

async function eraseWrite(slot: Slot, stamp: Uint8Array): Promise<void> {
  const q = slot.match();
  q.set(REVISION, stamp);
  try { await asset.remove(q); }
  catch (err) { if ((err as BusinessError).code !== NOT_FOUND) throw new Error('VAULT_ERASE_PENDING'); }
}

async function writeExact(slot: Slot, bytes: Uint8Array, previous: Uint8Array | null, isCurrent: IsCurrent): Promise<void> {
  if (slot.kind !== Kind.Session && previous !== null) throw new Error('VAULT_KEY_IMMUTABLE');
  if (!await live(isCurrent)) throw new Error('VAULT_STALE_SCOPE');
  // Independent, non-secret write identifier: rollback must not remove a newer write to the same alias.
  const stamp = await randomBytes(STAMP_BYTES);
  const match = slot.match();
  deviceOnly(match, slot);
  const attrs: asset.AssetMap = previous === null ? match : new Map<asset.Tag, asset.Value>();
  if (previous === null) attrs.set(asset.Tag.CONFLICT_RESOLUTION, asset.ConflictResolution.THROW_ERROR);
  else match.set(REVISION, previous);
  // No GROUP_ID or user override: application-owned. IS_PERSISTENT defaults to false.
  attrs.set(REVISION, stamp);
  if (!await live(isCurrent)) throw new Error('VAULT_STALE_SCOPE');
  attrs.set(asset.Tag.SECRET, bytes);
  let conflict = false;
  let failed = false;
  try {
    if (previous === null) await asset.add(attrs);
    else await asset.update(match, attrs); // Replace only the session revision we observed, never an intervening save.
  }
  catch (err) {
    conflict = (err as BusinessError).code === (previous === null ? DUPLICATED : NOT_FOUND);
    failed = !conflict;
  } finally { attrs.delete(asset.Tag.SECRET); }
  const authorized = await live(isCurrent);
  if (!authorized || failed) {
    // IPC failure can be reported after commit. Remove only our exact write, even if logout already erased it.
    if (!conflict) await eraseWrite(slot, stamp);
    throw new Error(authorized ? 'VAULT_WRITE_FAILED' : 'VAULT_STALE_SCOPE');
  }
  if (conflict && slot.kind === Kind.Session) throw new Error('VAULT_WRITE_CONFLICT');
  // A duplicate key is not success on its own: read back the actual stored winner.
}

// Every query needs an exact alias. Only NOT_FOUND means absence, never a lock or IPC error.
async function lookup(slot: Slot, type: asset.ReturnType, isCurrent: IsCurrent): Promise<Array<asset.AssetMap> | null> {
  const q = slot.match();
  q.set(asset.Tag.RETURN_TYPE, type);
  if (type === asset.ReturnType.ALL) deviceOnly(q, slot); // Check the access policy before decryption.
  if (!await live(isCurrent)) throw new Error('VAULT_STALE_SCOPE');
  try { return await asset.query(q); }
  catch (err) {
    if ((err as BusinessError).code !== NOT_FOUND) throw new Error('VAULT_READ_FAILED');
    if (!await live(isCurrent)) throw new Error('VAULT_STALE_SCOPE');
    return null;
  }
}

// Compare-and-update/delete needs only public metadata; it must not decrypt the previous session.
async function revision(slot: Slot, isCurrent: IsCurrent): Promise<Uint8Array | null> {
  const rows = await lookup(slot, asset.ReturnType.ATTRIBUTES, isCurrent);
  if (rows === null) return null;
  if (rows.length !== 1) throw new Error('VAULT_INVALID_RECORD');
  const stamp = rows[0].get(REVISION);
  if (!(stamp instanceof Uint8Array) || stamp.byteLength !== STAMP_BYTES || !sameBytes(rows[0].get(asset.Tag.ALIAS), slot.alias) ||
      !sameBytes(rows[0].get(asset.Tag.DATA_LABEL_CRITICAL_1), slot.partition)) throw new Error('VAULT_INVALID_RECORD');
  return stamp;
}

async function readExact(slot: Slot, isCurrent: IsCurrent): Promise<Uint8Array | null> {
  const rows = await lookup(slot, asset.ReturnType.ALL, isCurrent);
  if (rows === null) return null;
  try {
    if (rows.length !== 1) throw new Error('VAULT_INVALID_RECORD');
    const row = rows[0];
    const value = row.get(asset.Tag.SECRET);
    if (!sameBytes(row.get(asset.Tag.ALIAS), slot.alias) || !sameBytes(row.get(asset.Tag.DATA_LABEL_CRITICAL_1), slot.partition) ||
        row.get(asset.Tag.ACCESSIBILITY) !== asset.Accessibility.DEVICE_UNLOCKED ||
        row.get(asset.Tag.REQUIRE_PASSWORD_SET) !== (slot.kind !== Kind.ProxyKey) ||
        row.get(asset.Tag.SYNC_TYPE) !== asset.SyncType.NEVER || !(value instanceof Uint8Array) || value.byteLength === 0 ||
        value.byteLength > MAX_SECRET || (slot.kind !== Kind.Session && value.byteLength !== KEY_BYTES)) throw new Error('VAULT_INVALID_RECORD');
    if (!await live(isCurrent)) throw new Error('VAULT_STALE_SCOPE');
    return new Uint8Array(value);
  } finally {
    for (const row of rows) {
      const value = row.get(asset.Tag.SECRET);
      if (value instanceof Uint8Array) value.fill(0);
    }
  }
}

// Native auth UI calls only for an explicit remember-session choice. The input is borrowed; its owner wipes it.
export async function saveSession(serverId: string, profile: string, epoch: number, token: Uint8Array, isCurrent: IsCurrent): Promise<void> {
  const slot = serverSlot(serverId, profile, epoch, Kind.Session);
  if (!(token instanceof Uint8Array) || token.byteLength === 0 || token.byteLength > MAX_SECRET) throw new Error('VAULT_SESSION_SIZE');
  const owned = new Uint8Array(token); // Snapshot before the first await; never retain or modify the borrowed view.
  try {
    const previous = await revision(slot, isCurrent);
    await writeExact(slot, owned, previous, isCurrent);
  } finally { owned.fill(0); }
}

// Returned bytes are owned by the caller and must be wiped after handing them to the native core.
export async function restoreSession(serverId: string, profile: string, epoch: number, isCurrent: IsCurrent): Promise<Uint8Array | null> {
  return readExact(serverSlot(serverId, profile, epoch, Kind.Session), isCurrent);
}

// Revoke the caller's previous remember choice before calling. No decryption; no removal of KEKs or newer writes.
export async function forgetSession(serverId: string, profile: string, epoch: number, isCurrent: IsCurrent): Promise<void> {
  const slot = serverSlot(serverId, profile, epoch, Kind.Session);
  const stamp = await revision(slot, isCurrent);
  if (stamp === null) return;
  if (!await live(isCurrent)) throw new Error('VAULT_STALE_SCOPE');
  await eraseWrite(slot, stamp);
  if (!await live(isCurrent)) throw new Error('VAULT_STALE_SCOPE');
}

export async function cacheKey(serverId: string, profile: string, epoch: number, isCurrent: IsCurrent): Promise<Uint8Array> {
  return readOrCreateKey(serverSlot(serverId, profile, epoch, Kind.CacheKey), isCurrent);
}

// AccountVault encrypts the full pair outside Asset Store. This separate purpose holds only a 32-byte key.
export async function accountKey(serverId: string, profile: string, epoch: number, isCurrent: IsCurrent): Promise<Uint8Array> {
  return readOrCreateKey(serverSlot(serverId, profile, epoch, Kind.AccountKey), isCurrent);
}

// Restore must never interpret locked/failed IPC as absence or generate a replacement key for an existing file.
export async function restoreAccountKey(serverId: string, profile: string, epoch: number, isCurrent: IsCurrent): Promise<Uint8Array | null> {
  return readExact(serverSlot(serverId, profile, epoch, Kind.AccountKey), isCurrent);
}

export async function forgetAccountKey(serverId: string, profile: string, epoch: number, isCurrent: IsCurrent): Promise<void> {
  const slot = serverSlot(serverId, profile, epoch, Kind.AccountKey);
  const stamp = await revision(slot, isCurrent);
  if (stamp === null) return;
  if (!await live(isCurrent)) throw new Error('VAULT_STALE_SCOPE');
  await eraseWrite(slot, stamp);
  if (!await live(isCurrent)) throw new Error('VAULT_STALE_SCOPE');
}

/** Proxy settings belong to the app and survive per-server logout. The caller wipes the copy. */
export async function proxySettingsKey(): Promise<Uint8Array> {
  return readOrCreateKey(new Slot(Kind.ProxyKey, 'proxy-key:v1', 'device:proxy:v1'), async () => true);
}

async function readOrCreateKey(slot: Slot, isCurrent: IsCurrent): Promise<Uint8Array> {
  const existing = await readExact(slot, isCurrent);
  if (existing !== null) return existing;
  const candidate = await randomBytes(KEY_BYTES);
  try { await writeExact(slot, candidate, null, isCurrent); } finally { candidate.fill(0); }
  // Never hand out a generated candidate. Re-read even after successful insertion to respect OS access control.
  const winner = await readExact(slot, isCurrent);
  if (winner === null) throw new Error('VAULT_KEY_GONE');
  return winner;
}
