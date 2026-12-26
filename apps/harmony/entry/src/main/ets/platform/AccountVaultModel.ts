// Pure framing/concurrency helpers; no OS credentials, preferences, Web bridge or fallback store.
export interface AccountScope {
  readonly serverId: string;
  readonly profile: string;
  readonly authEpoch: number;
  // Exact canonical native-core values, never taken from a Web message or normalized here.
  readonly mount: string;
  readonly subject: string;
}
export interface AccountPair { username: Uint8Array; password: Uint8Array; }

export const ACCOUNT_USERNAME_BYTES: number = 128;
export const ACCOUNT_PASSWORD_BYTES: number = 4096;
export const ACCOUNT_FILE_BYTES: number = 8192;
export const ACCOUNT_RECORDS: number = 128;
export const ACCOUNT_ENTRIES: number = 256;
export const ACCOUNT_MAGIC: Uint8Array = Uint8Array.of(78, 70, 65, 67, 67, 84, 48, 49); // NFACCT01

function validText(value: string): boolean {
  for (let i = 0; i < value.length; i++) {
    const ch = value.charCodeAt(i);
    if (ch <= 31 || (ch >= 127 && ch <= 159)) return false;
    if (ch >= 0xd800 && ch <= 0xdbff) {
      if (++i >= value.length) return false;
      const next = value.charCodeAt(i);
      if (next < 0xdc00 || next > 0xdfff) return false;
    } else if (ch >= 0xdc00 && ch <= 0xdfff) return false;
  }
  return true;
}

function canonicalMount(value: string): boolean {
  if (value.length === 0 || value.length > 2048) return false;
  const parts = /^(https?):\/\/(\[[0-9a-f:.]+\]|[a-z0-9.-]+)(?::([1-9][0-9]{0,4}))?(\/[A-Za-z0-9._~\/-]*)$/.exec(value);
  if (parts === null || !value.endsWith('/') || parts[4].includes('//')) return false;
  if (parts[3] && (Number(parts[3]) > 65535 || (parts[1] === 'http' && parts[3] === '80') ||
      (parts[1] === 'https' && parts[3] === '443'))) return false;
  return !parts[4].split('/').some(segment => segment === '.' || segment === '..');
}

export function snapshotAccountScope(scope: AccountScope): AccountScope {
  if (!scope || typeof scope.serverId !== 'string' || !/^[0-9a-f]{32}$/.test(scope.serverId) ||
      typeof scope.profile !== 'string' || !/^[0-9a-f]{32}$/.test(scope.profile) ||
      !Number.isSafeInteger(scope.authEpoch) || scope.authEpoch <= 0 ||
      typeof scope.mount !== 'string' || !canonicalMount(scope.mount) || typeof scope.subject !== 'string' ||
      scope.subject.length === 0 || scope.subject.length > 1024 || !validText(scope.subject)) throw new Error('ACCOUNT_INVALID_SCOPE');
  return { serverId: scope.serverId, profile: scope.profile, authEpoch: scope.authEpoch, mount: scope.mount, subject: scope.subject };
}

export function accountMetadata(scope: AccountScope, encode: (text: string) => Uint8Array): Uint8Array {
  const subject = encode(scope.subject);
  try { if (subject.byteLength > 1024) throw new Error('ACCOUNT_INVALID_SCOPE'); }
  finally { subject.fill(0); }
  // A fixed-order, versioned array is unambiguous even for non-ASCII subjects. Contains no password or username.
  const result = encode(JSON.stringify(['nf.account.aes256gcm.v1', scope.serverId, scope.profile,
    scope.authEpoch.toString(), scope.mount, scope.subject]));
  if (result.byteLength > 3584) { result.fill(0); throw new Error('ACCOUNT_INVALID_SCOPE'); }
  return result;
}

function validUtf8(bytes: Uint8Array): boolean {
  for (let i = 0; i < bytes.length;) {
    const first = bytes[i++];
    if (first <= 0x7f) continue;
    let count = 0, low = 0x80, high = 0xbf;
    if (first >= 0xc2 && first <= 0xdf) count = 1;
    else if (first >= 0xe0 && first <= 0xef) {
      count = 2; if (first === 0xe0) low = 0xa0; if (first === 0xed) high = 0x9f;
    } else if (first >= 0xf0 && first <= 0xf4) {
      count = 3; if (first === 0xf0) low = 0x90; if (first === 0xf4) high = 0x8f;
    } else return false;
    if (i + count > bytes.length || bytes[i] < low || bytes[i] > high) return false;
    i++;
    for (let j = 1; j < count; j++, i++) if (bytes[i] < 0x80 || bytes[i] > 0xbf) return false;
  }
  return true;
}

function pairBounds(username: Uint8Array, password: Uint8Array): void {
  if (!(username instanceof Uint8Array) || !(password instanceof Uint8Array) || username.byteLength < 1 ||
      username.byteLength > ACCOUNT_USERNAME_BYTES || password.byteLength < 1 || password.byteLength > ACCOUNT_PASSWORD_BYTES) {
    throw new Error('ACCOUNT_PAIR_SIZE');
  }
  if (!validUtf8(username)) throw new Error('ACCOUNT_USERNAME_UTF8');
}

// Snapshot borrowed buffers synchronously, before any await. No conversion of credentials to immutable strings.
export function packAccountPair(username: Uint8Array, password: Uint8Array): Uint8Array {
  pairBounds(username, password);
  const result = new Uint8Array(4 + username.byteLength + password.byteLength);
  result[0] = username.byteLength >>> 8; result[1] = username.byteLength & 255;
  result[2] = password.byteLength >>> 8; result[3] = password.byteLength & 255;
  result.set(username, 4); result.set(password, 4 + username.byteLength);
  return result;
}

export function unpackAccountPair(plain: Uint8Array): AccountPair {
  if (plain.byteLength < 6) throw new Error('ACCOUNT_PAIR_ENCODING');
  const userSize = plain[0] * 256 + plain[1], passwordSize = plain[2] * 256 + plain[3];
  if (4 + userSize + passwordSize !== plain.byteLength) throw new Error('ACCOUNT_PAIR_ENCODING');
  const username = plain.slice(4, 4 + userSize), password = plain.slice(4 + userSize);
  try { pairBounds(username, password); return { username, password }; }
  catch (err) { username.fill(0); password.fill(0); throw err; }
}

export function accountBytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  let diff = 0;
  for (let i = 0; i < a.byteLength; i++) diff |= a[i] ^ b[i];
  return diff === 0;
}

class Lane {
  tail: Promise<void> = Promise.resolve();
  generation: number = 0;
  pending: number = 0;
}
const lanes: Map<string, Lane> = new Map();

// All native account callers share one process/module. A mutation invalidates older leases immediately,
// even while queued. Its file operations/rollback complete before a newer mutation may touch this partition.
export function accountQueue<T>(id: string, changes: boolean, work: (latest: () => boolean) => Promise<T>): Promise<T> {
  let lane = lanes.get(id);
  if (!lane) {
    if (lanes.size >= ACCOUNT_RECORDS) throw new Error('ACCOUNT_BUSY');
    lane = new Lane(); lanes.set(id, lane);
  }
  const owner = lane;
  if (changes) owner.generation++;
  if (owner.pending >= 16) throw new Error('ACCOUNT_BUSY');
  const generation = owner.generation;
  owner.pending++;
  const result = owner.tail.then(() => work(() => owner.generation === generation));
  const tail = result.then(() => {}, () => {});
  owner.tail = tail;
  tail.then(() => {
    owner.pending--;
    if (owner.pending === 0 && lanes.get(id) === owner) lanes.delete(id);
  });
  return result;
}

export function accountGuard(latest: () => boolean, isCurrent: () => Promise<boolean>): () => Promise<boolean> {
  return async (): Promise<boolean> => {
    if (!latest()) return false;
    try { return (await isCurrent()) === true && latest(); } catch { return false; }
  };
}

export async function requireCurrent(isCurrent: () => Promise<boolean>): Promise<void> {
  try { if (await isCurrent()) return; } catch {}
  throw new Error('ACCOUNT_STALE_SCOPE');
}
