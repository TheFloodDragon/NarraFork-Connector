export const PROBE_BUNDLE: string = 'org.narrafork.connector.m0probe';
export const PROBE_ORIGIN: string = 'https://nf-persistent.invalid';
export const EMPTY: string = '-----';

export function validTag(value: string): boolean { return /^[a-f0-9]{32}$/.test(value); }

export function sideFor(index: number): string {
  if (index === 1) return 'A';
  if (index === 0) return 'B';
  throw new Error('BLOCKED_APP_INDEX');
}

export function pathFor(index: number): string {
  return `/mount-${sideFor(index).toLowerCase()}/index.html`;
}

// These receipts contain only local diagnostics. They are not credentials or a capability.
export interface ProbeReceipt {
  v: number; kind: string; bundle: string; run: string; sandbox: string; boot: string; doc: string;
  index: number; pid: number; web: number; os: string; api: number; engine: number;
  origin: string; mount: string; phase: string; before: string; after: string;
  started: number; ended: number; detached: boolean;
}

export interface Journal {
  run: string; inFlight: boolean; rows: ProbeReceipt[];
}

export function observation(phase: string, index: number, before: string, after: string): string {
  if (!/^[-AB?!]{5}$/.test(before) || !/^[-AB?!]{5}$/.test(after)) return 'BLOCKED_BAD_OBSERVATION';
  const side = sideFor(index);
  const other = side === 'A' ? 'B' : 'A';
  if (before.includes(other) || after.includes(other)) return 'FAIL_CROSS_READ';
  if (before.includes('!') || after.includes('!')) return 'BLOCKED_STORE_UNAVAILABLE';
  const own = side.repeat(5);
  if (phase === 'empty') return before === EMPTY && after === EMPTY ? '' : 'FAIL_A_RETAINED';
  if (phase === 'seed') return before === EMPTY && after === own ? '' : 'BLOCKED_SEED';
  if (!['warm', 'cold', 'preserve'].includes(phase)) return 'BLOCKED_PHASE';
  return before === own && after === own ? '' : (phase === 'preserve' ? 'FAIL_B_CHANGED' : 'FAIL_NOT_PERSISTENT');
}

export function nextPhase(index: number, rows: ProbeReceipt[], afterRemoval: boolean): string {
  sideFor(index);
  if (rows.length === 0) return afterRemoval && index === 1 ? 'empty' : 'seed';
  if (rows[0].phase === 'empty') return '';
  if (rows.length === 1) return 'warm';
  if (rows.length === 2) return 'cold';
  if (rows.length === 3 && index === 0) return 'preserve';
  return '';
}
