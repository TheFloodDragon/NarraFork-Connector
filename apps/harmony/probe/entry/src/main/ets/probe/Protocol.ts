export const PAGE: string = 'https://arkweb-m0.invalid/probe';
export const STORES: string[] = ['Cookie', 'localStorage', 'IndexedDB', 'Cache Storage'];
export const ACCOUNT_GATE: string = 'BLOCKED_NO_VERIFIED_PERSISTENT_PROFILE';

export interface ProbePort {
  measure(operation: string, key: string, side: string): Promise<string[]>;
}

// Sequence is shared by the real ArkWeb controllers and the host regression tests.
export class Trace {
  constructor(readonly beforeA: string[], readonly beforeB: string[], readonly writeA: string[],
    readonly ownA: string[], readonly atB: string[], readonly writeB: string[], readonly ownB: string[],
    readonly atA: string[], readonly eraseA: string[], readonly eraseB: string[],
    readonly endA: string[], readonly endB: string[]) {}
}

export async function measurePair(a: ProbePort, b: ProbePort, key: string): Promise<Trace> {
  const beforeA = await a.measure('read', key, 'A');
  const beforeB = await b.measure('read', key, 'B');
  const writeA = await a.measure('write', key, 'A');
  const ownA = await a.measure('read', key, 'A');
  const atB = await b.measure('read', key, 'B');
  const writeB = await b.measure('write', key, 'B');
  const ownB = await b.measure('read', key, 'B');
  const atA = await a.measure('read', key, 'A');
  const eraseA = await a.measure('erase', key, 'A');
  const eraseB = await b.measure('erase', key, 'B');
  const endA = await a.measure('read', key, 'A');
  const endB = await b.measure('read', key, 'B');
  return new Trace(beforeA, beforeB, writeA, ownA, atB, writeB, ownB, atA, eraseA, eraseB, endA, endB);
}

export class StoreResult {
  constructor(readonly verdict: string, readonly observation: string) {}
}

export function assess(t: Trace, i: number, isControl: boolean, controlOK: boolean): StoreResult {
  const observation = `初始 ${t.beforeA[i]}:${t.beforeB[i]}；A 写/自读/对侧 ${t.writeA[i]}:${t.ownA[i]}:${t.atB[i]}；` +
    `B 写/自读/对侧 ${t.writeB[i]}:${t.ownB[i]}:${t.atA[i]}；删除 ${t.eraseA[i]}:${t.eraseB[i]}；末态 ${t.endA[i]}:${t.endB[i]}`;
  if (t.beforeA[i] !== '-' || t.beforeB[i] !== '-') return new StoreResult('BLOCKED_BASELINE', observation);
  const aWrote = t.writeA[i] === 'A' && t.ownA[i] === 'A';
  const bWrote = t.writeB[i] === 'B' && t.ownB[i] === 'B';
  const aLeaked = aWrote && t.atB[i] === 'A';
  const bLeaked = bWrote && t.atA[i] === 'B';
  const cleaned = t.eraseA[i] === '-' && t.eraseB[i] === '-' && t.endA[i] === '-' && t.endB[i] === '-';
  // One confirmed direction is enough to block, even if the other direction or cleanup failed.
  if (!isControl && (aLeaked || bLeaked)) return new StoreResult('FAIL_CROSS_READ', observation);
  if (!cleaned || !aWrote || !bWrote) return new StoreResult('BLOCKED_STORAGE', observation);
  if (isControl) return new StoreResult(aLeaked && bLeaked ? 'CONTROL_SHARED' : 'BLOCKED_CONTROL', observation);
  if (!controlOK) return new StoreResult('BLOCKED_CONTROL', observation);
  if (t.atB[i] !== '-' || t.atA[i] !== 'A') return new StoreResult('BLOCKED_UNEXPECTED', observation);
  return new StoreResult('EPHEMERAL_SEPARATE_ONLY', observation);
}
