import { beforeEach, expect, mock, test } from 'bun:test';
import { partitionKey } from '../entry/src/main/ets/platform/PlatformBoundary';

// Synthesized data only; no calls to the device or operating-system credentials.
const BYTES = 0x03 << 28, NUMBER = 0x02 << 28, BOOL = 0x01 << 28;
const Tag = { SECRET: BYTES | 0x01, ALIAS: BYTES | 0x02, ACCESSIBILITY: NUMBER | 0x03, REQUIRE_PASSWORD_SET: BOOL | 0x04,
  SYNC_TYPE: NUMBER | 0x10, DATA_LABEL_CRITICAL_1: BYTES | 0x20, DATA_LABEL_NORMAL_1: BYTES | 0x30,
  RETURN_TYPE: NUMBER | 0x40, CONFLICT_RESOLUTION: NUMBER | 0x44 };
const Accessibility = { DEVICE_UNLOCKED: 2 }, SyncType = { NEVER: 0 };
const ConflictResolution = { THROW_ERROR: 1, OVERWRITE: 0 }, ReturnType = { ALL: 0, ATTRIBUTES: 1 };
type Row = Map<number, Uint8Array | number | boolean>;
type Hook = () => Promise<void>;
const binary = (q: Row, t: number): Uint8Array => q.get(t) as Uint8Array;
const decode = (q: Row, t: number): string => new TextDecoder().decode(binary(q, t));
const clone = (q: Row): Row => new Map(Array.from(q, ([k, v]) => [k, v instanceof Uint8Array ? v.slice() : v]));
const same = (a: Uint8Array, b: Uint8Array): boolean => a.length === b.length && a.every((v, i) => v === b[i]);

class AssetDouble {
  rows = new Map<string, Row>();
  queries: Row[] = [];
  removes: Row[] = [];
  addInputs: Uint8Array[] = [];
  queryOutputs: Uint8Array[] = [];
  randomOutputs: Uint8Array[] = [];
  modes: number[] = [];
  duplicateCount = 0;
  readError = 0;
  removeError = 0;
  beforeAdd?: Hook;
  afterAdd?: Hook;
  beforeUpdate?: Hook;
  afterQuery?: Hook;
  queryRows?: (row: Row) => Row[];

  random(size: number) {
    const data = new Uint8Array(size).fill(this.randomOutputs.length + 1);
    this.randomOutputs.push(data); return { data };
  }
  async add(attrs: Row) {
    const alias = decode(attrs, Tag.ALIAS), mode = attrs.get(Tag.CONFLICT_RESOLUTION) as number;
    this.modes.push(mode); this.addInputs.push(binary(attrs, Tag.SECRET));
    const before = this.beforeAdd; this.beforeAdd = undefined; await before?.();
    if (this.rows.has(alias) && mode === ConflictResolution.THROW_ERROR) { this.duplicateCount++; throw { code: 24000003 }; }
    const stored = clone(attrs); stored.delete(Tag.CONFLICT_RESOLUTION); this.rows.set(alias, stored);
    const after = this.afterAdd; this.afterAdd = undefined; await after?.();
  }
  async query(q: Row) {
    this.queries.push(q);
    if (this.readError) throw { code: this.readError };
    if (!q.has(Tag.ALIAS) || !q.has(Tag.DATA_LABEL_CRITICAL_1) || !q.has(Tag.RETURN_TYPE)) throw Error('UNSCOPED_QUERY');
    const row = this.rows.get(decode(q, Tag.ALIAS));
    if (!row || !same(binary(q, Tag.DATA_LABEL_CRITICAL_1), binary(row, Tag.DATA_LABEL_CRITICAL_1))) throw { code: 24000002 };
    for (const key of [Tag.ACCESSIBILITY, Tag.REQUIRE_PASSWORD_SET, Tag.SYNC_TYPE]) if (q.has(key) && q.get(key) !== row.get(key)) throw { code: 24000002 };
    const data = clone(row);
    if (q.get(Tag.RETURN_TYPE) !== ReturnType.ALL) data.delete(Tag.SECRET);
    const rows = this.queryRows ? this.queryRows(data) : [data];
    for (const result of rows) if (result.has(Tag.SECRET)) this.queryOutputs.push(binary(result, Tag.SECRET));
    const after = this.afterQuery; this.afterQuery = undefined; await after?.();
    return rows;
  }
  private matchingRevision(q: Row): Row {
    if (!q.has(Tag.ALIAS) || !q.has(Tag.DATA_LABEL_CRITICAL_1) || !q.has(Tag.DATA_LABEL_NORMAL_1)) throw Error('UNSCOPED_CHANGE');
    const alias = decode(q, Tag.ALIAS), row = this.rows.get(alias);
    if (!row || !same(binary(q, Tag.DATA_LABEL_CRITICAL_1), binary(row, Tag.DATA_LABEL_CRITICAL_1)) ||
        !same(binary(q, Tag.DATA_LABEL_NORMAL_1), binary(row, Tag.DATA_LABEL_NORMAL_1))) throw { code: 24000002 };
    for (const key of [Tag.ACCESSIBILITY, Tag.REQUIRE_PASSWORD_SET, Tag.SYNC_TYPE]) if (q.has(key) && q.get(key) !== row.get(key)) throw { code: 24000002 };
    return row;
  }
  async update(q: Row, attrs: Row) {
    const before = this.beforeUpdate; this.beforeUpdate = undefined; await before?.();
    this.addInputs.push(binary(attrs, Tag.SECRET));
    const row = this.matchingRevision(q);
    for (const [key, value] of clone(attrs)) row.set(key, value);
  }
  async remove(q: Row) {
    this.removes.push(q);
    if (this.removeError) throw { code: this.removeError };
    const row = this.matchingRevision(q); this.rows.delete(decode(row, Tag.ALIAS));
  }
  erasePartition(scope: string) {
    for (const [alias, row] of this.rows) if (decode(row, Tag.DATA_LABEL_CRITICAL_1) === scope) this.rows.delete(alias);
  }
}

let os: AssetDouble;
beforeEach(() => { os = new AssetDouble(); });
const encoder = new TextEncoder();
mock.module('@kit.ArkTS', () => ({ util: { TextEncoder: class { encodeInto(text: string) { return encoder.encode(text); } } } }));
mock.module('@kit.BasicServicesKit', () => ({ BusinessError: Error }));
mock.module('@kit.CryptoArchitectureKit', () => ({ cryptoFramework: { createRandom: () => ({ generateRandom: async (n: number) => os.random(n) }) } }));
mock.module('@kit.AssetStoreKit', () => ({ asset: { Tag, Accessibility, SyncType, ReturnType, ConflictResolution,
  query: (q: Row) => os.query(q), add: (a: Row) => os.add(a), update: (q: Row, a: Row) => os.update(q, a),
  remove: (q: Row) => os.remove(q) } }));
await Bun.plugin({ name: 'session-vault-ets', setup(build) {
  build.onLoad({ filter: /SessionVault\.ets$/ }, async args => ({ contents: await Bun.file(args.path).text(), loader: 'ts' }));
} });
const { saveSession, restoreSession, forgetSession, cacheKey, proxySettingsKey } = await import('../entry/src/main/ets/platform/SessionVault.ets');
const S = 'a'.repeat(32), P = 'b'.repeat(32), OTHER = 'c'.repeat(32), E = 3;
const valid = async () => true;
function barrier() {
  let hit!: () => void, release!: () => void;
  const entered = new Promise<void>(resolve => { hit = resolve; });
  const pending = new Promise<void>(resolve => { release = resolve; });
  return { entered, release, wait: async () => { hit(); await pending; } };
}

test('session is borrowed, scoped, unlock-only and unsynced; temporary plaintext is wiped', async () => {
  const token = new Uint8Array(1024).fill(37), expected = token.slice();
  const saving = saveSession(S, P, E, token, valid);
  token.fill(8); // Its owner can wipe the borrowed bytes before the promise settles.
  await saving;
  const row = Array.from(os.rows.values())[0];
  expect(decode(row, Tag.DATA_LABEL_CRITICAL_1)).toBe(partitionKey(S, P));
  expect(row.get(Tag.ACCESSIBILITY)).toBe(Accessibility.DEVICE_UNLOCKED);
  expect(row.get(Tag.SYNC_TYPE)).toBe(SyncType.NEVER);
  expect(row.get(Tag.REQUIRE_PASSWORD_SET)).toBe(true);
  expect(os.addInputs[0].every(v => v === 0)).toBe(true);
  const returned = await restoreSession(S, P, E, valid);
  expect(returned).toEqual(expected);
  expect(os.queryOutputs[0].every(v => v === 0)).toBe(true);
  returned!.fill(0);
  expect(await restoreSession(S, OTHER, E, valid)).toBeNull();
  expect(await restoreSession(OTHER, P, E, valid)).toBeNull();
  expect(await restoreSession(S, P, E + 1, valid)).toBeNull();
  expect(token[0]).toBe(8);
});

test('weaker protection is excluded in the native selector before plaintext is returned', async () => {
  await saveSession(S, P, E, Uint8Array.of(8), valid);
  const row = Array.from(os.rows.values())[0]; row.set(Tag.REQUIRE_PASSWORD_SET, false);
  expect(await restoreSession(S, P, E, valid)).toBeNull();
  expect(os.queryOutputs.length).toBe(0);
  await forgetSession(S, P, E, valid);
  expect(os.rows.size).toBe(0);
});

test('invalid identities, epochs and sizes fail before touching the OS; no truncation', async () => {
  for (const epoch of [0, -1, 1.1, Number.MAX_SAFE_INTEGER + 1, NaN]) await expect(cacheKey(S, P, epoch, valid)).rejects.toThrow('EPOCH');
  await expect(restoreSession(S.toUpperCase(), P, E, valid)).rejects.toThrow('PARTITION');
  for (const n of [0, 1025, 16384, 16385]) await expect(saveSession(S, P, E, new Uint8Array(n), valid)).rejects.toThrow('SIZE');
  await expect(saveSession(S, P, E, Uint8Array.of(1), async () => false)).rejects.toThrow('STALE_SCOPE');
  expect([os.queries.length, os.randomOutputs.length, os.addInputs.length]).toEqual([0, 0, 0]);
});

test('read failure cannot trigger replacement of a missing or locked key', async () => {
  expect(await restoreSession(S, P, E, valid)).toBeNull();
  for (const err of [201, 24000005, 24000007, 24000010]) {
    os.readError = err;
    await expect(restoreSession(S, P, E, valid)).rejects.toThrow('READ_FAILED');
    await expect(cacheKey(S, P, E, valid)).rejects.toThrow('READ_FAILED');
  }
  expect(os.addInputs.length).toBe(0);
});

test('racing key creates use the native winner and wipe both candidates', async () => {
  const pause = barrier(); os.beforeAdd = pause.wait;
  const delayed = cacheKey(S, P, E, valid); await pause.entered;
  const winner = await cacheKey(S, P, E, valid); pause.release();
  expect(await delayed).toEqual(winner);
  expect(await cacheKey(S, P, E, valid)).toEqual(winner);
  expect(winner.length).toBe(32);
  expect(os.duplicateCount).toBe(1);
  expect(os.modes).toEqual([ConflictResolution.THROW_ERROR, ConflictResolution.THROW_ERROR]);
  const candidates = os.randomOutputs.filter(b => b.length === 32);
  expect(candidates.length).toBe(2);
  expect(candidates.every(b => b.every(v => v === 0))).toBe(true);
});

test('the proxy key is device protected and isolated from per-server erasure', async () => {
  const settingsKey = await proxySettingsKey();
  expect(settingsKey.length).toBe(32);
  const row = Array.from(os.rows.values())[0];
  expect(row.get(Tag.ACCESSIBILITY)).toBe(Accessibility.DEVICE_UNLOCKED);
  expect(row.get(Tag.SYNC_TYPE)).toBe(SyncType.NEVER);
  expect(row.get(Tag.REQUIRE_PASSWORD_SET)).toBe(false);
  expect(await cacheKey(S, P, E, valid)).not.toEqual(settingsKey);
  os.erasePartition(partitionKey(S, P));
  expect(os.rows.size).toBe(1);
  expect(await proxySettingsKey()).toEqual(settingsKey);
  expect(os.queryOutputs.every(bytes => bytes.every(v => v === 0))).toBe(true);
  settingsKey.fill(0);

  os.readError = 24000007;
  await expect(proxySettingsKey()).rejects.toThrow('READ_FAILED');
  expect(os.rows.size).toBe(1);
});

test('logout during add removes just the late old write after whole-partition erasure', async () => {
  const pause = barrier(); let active = true; os.beforeAdd = pause.wait;
  const late = saveSession(S, P, E, Uint8Array.of(1), async () => active); await pause.entered;
  active = false; os.erasePartition(partitionKey(S, P));
  await saveSession(S, OTHER, E, Uint8Array.of(2), valid);
  await saveSession(S, P, E + 1, Uint8Array.of(3), valid);
  const key = await cacheKey(S, P, E + 1, valid);
  pause.release(); await expect(late).rejects.toThrow('STALE_SCOPE');
  expect(await restoreSession(S, P, E, valid)).toBeNull();
  expect(await restoreSession(S, OTHER, E, valid)).toEqual(Uint8Array.of(2));
  expect(await restoreSession(S, P, E + 1, valid)).toEqual(Uint8Array.of(3));
  expect(await cacheKey(S, P, E + 1, valid)).toEqual(key);
  os.erasePartition(partitionKey(S, P));
  expect(os.rows.size).toBe(1);
  expect(await restoreSession(S, OTHER, E, valid)).toEqual(Uint8Array.of(2));
});

test('conditional rollback preserves a newer write even to the same alias', async () => {
  const pause = barrier(); let active = true; os.afterAdd = pause.wait;
  const old = saveSession(S, P, E, Uint8Array.of(4), async () => { if (!active) throw Error(); return true; });
  await pause.entered; active = false;
  await saveSession(S, P, E, Uint8Array.of(5), valid);
  pause.release(); await expect(old).rejects.toThrow('STALE_SCOPE');
  expect(os.removes.length).toBe(1);
  expect(await restoreSession(S, P, E, valid)).toEqual(Uint8Array.of(5));
});

test('late inserts and late rotations cannot overwrite a concurrent in-scope session', async () => {
  let pause = barrier(); os.beforeAdd = pause.wait;
  const first = saveSession(S, P, E, Uint8Array.of(1), valid); await pause.entered;
  await saveSession(S, P, E, Uint8Array.of(2), valid); pause.release();
  await expect(first).rejects.toThrow('WRITE_CONFLICT');
  expect(await restoreSession(S, P, E, valid)).toEqual(Uint8Array.of(2));
  pause = barrier(); os.beforeUpdate = pause.wait;
  const rotation = saveSession(S, P, E, Uint8Array.of(3), valid); await pause.entered;
  await saveSession(S, P, E, Uint8Array.of(4), valid); pause.release();
  await expect(rotation).rejects.toThrow('WRITE_CONFLICT');
  expect(await restoreSession(S, P, E, valid)).toEqual(Uint8Array.of(4));
  expect(os.removes.length).toBe(0);
});

test('logout during first KEK insert cannot hand out or retain the stale key', async () => {
  const pause = barrier(); let active = true; os.beforeAdd = pause.wait;
  const old = cacheKey(S, P, E, async () => active); await pause.entered;
  active = false; os.erasePartition(partitionKey(S, P));
  const fresh = await cacheKey(S, OTHER, E + 1, valid); pause.release();
  await expect(old).rejects.toThrow('STALE_SCOPE');
  expect(os.rows.size).toBe(1);
  expect(await cacheKey(S, OTHER, E + 1, valid)).toEqual(fresh);
  expect(os.randomOutputs.filter(b => b.length === 32).every(b => b.every(v => v === 0))).toBe(true);
});

test('a lock between a successful insert and key readback cannot release the generated bytes', async () => {
  os.afterAdd = async () => { os.readError = 24000005; };
  await expect(cacheKey(S, P, E, valid)).rejects.toThrow('READ_FAILED');
  expect(os.addInputs[0].every(v => v === 0)).toBe(true);
  os.readError = 0;
  expect((await cacheKey(S, P, E, valid)).length).toBe(32);
  expect(os.modes.length).toBe(1);
});

test('unacknowledged writes are removed; only NOT_FOUND makes removal idempotent', async () => {
  os.afterAdd = async () => { throw { code: 24000010 }; };
  await expect(saveSession(S, P, E, Uint8Array.of(6), valid)).rejects.toThrow('WRITE_FAILED');
  expect(os.rows.size).toBe(0);
  os.afterAdd = async () => { throw { code: 24000010 }; }; os.removeError = 24000001;
  await expect(saveSession(S, P, E, Uint8Array.of(7), valid)).rejects.toThrow('ERASE_PENDING');
  expect(os.addInputs.every(b => b.every(v => v === 0))).toBe(true);
});

test('revoked and malformed reads wipe all returned plaintext and cannot initialize another key', async () => {
  await saveSession(S, P, E, Uint8Array.of(7), valid);
  let active = true; os.afterQuery = async () => { active = false; };
  await expect(restoreSession(S, P, E, async () => active)).rejects.toThrow('STALE_SCOPE');
  os.queryRows = r => { r.set(Tag.DATA_LABEL_CRITICAL_1, encoder.encode('unrelated')); return [r]; };
  await expect(restoreSession(S, P, E, valid)).rejects.toThrow('INVALID_RECORD');
  os.queryRows = r => [r, clone(r)];
  await expect(restoreSession(S, P, E, valid)).rejects.toThrow('INVALID_RECORD');
  os.queryRows = () => [];
  await expect(restoreSession(S, P, E, valid)).rejects.toThrow('INVALID_RECORD');
  os.queryRows = undefined; await cacheKey(S, P, E, valid);
  os.queryRows = r => { r.set(Tag.SECRET, Uint8Array.of(1)); return [r]; };
  await expect(cacheKey(S, P, E, valid)).rejects.toThrow('INVALID_RECORD');
  expect(os.queryOutputs.every(b => b.every(v => v === 0))).toBe(true);
  expect(os.modes.length).toBe(2);
});

test('forget reads only metadata; a later choice and the cache key survive conditional deletion', async () => {
  await saveSession(S, P, E, Uint8Array.of(8), valid);
  const key = await cacheKey(S, P, E, valid);
  const priorPlaintextReads = os.queryOutputs.length;
  const pause = barrier(); os.afterQuery = pause.wait;
  const clearing = forgetSession(S, P, E, valid); await pause.entered;
  await saveSession(S, P, E, Uint8Array.of(9), valid); pause.release(); await clearing;
  expect(os.queryOutputs.length).toBe(priorPlaintextReads);
  expect(os.queries.at(-1)?.get(Tag.RETURN_TYPE)).toBe(ReturnType.ATTRIBUTES);
  expect(await restoreSession(S, P, E, valid)).toEqual(Uint8Array.of(9));
  await forgetSession(S, P, E, valid); await forgetSession(S, P, E, valid);
  expect(await restoreSession(S, P, E, valid)).toBeNull();
  expect(await cacheKey(S, P, E, valid)).toEqual(key);
});
