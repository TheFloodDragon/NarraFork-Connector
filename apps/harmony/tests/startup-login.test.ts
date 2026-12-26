import { describe, expect, test } from 'bun:test';
import { Connector } from '../entry/src/main/ets/host/Connector';
import type { AccountStatus, Bridge, Isolation, SecretBridge, Server } from '../entry/src/main/ets/host/Connector';
import { StartupLogin } from '../entry/src/main/ets/host/StartupLogin';
import type { StartupPair, StartupVault } from '../entry/src/main/ets/host/StartupLogin';
import { PendingAccountPair, PENDING_PAIR_TTL_MS } from '../entry/src/main/ets/host/PendingAccountPair';

// Actual coordinators/client with stateful in-memory native/OS ports. No live account, platform vault,
// N-API cancellation worker, licensed Harmony compiler/HAP or on-device background-login evidence.
const A = 'a'.repeat(32), B = 'b'.repeat(32), P = '1'.repeat(32), Q = '2'.repeat(32);
const encode = (text: string) => new TextEncoder().encode(text);
const zero = (value: Uint8Array) => value.every(byte => byte === 0);
const row = (id = A, profile = P): Server => ({ id, profile, name: 'synthetic', url: `https://local.invalid/${id[0]}/`,
  selected: false, authEpoch: 7, userId: 'subject-not-the-username', cleanup: null, loginMode: null, loginState: 'disconnected' });
const account = (server: Server): AccountStatus => ({ serverId: server.id, profile: server.profile, authEpoch: server.authEpoch,
  credentialSource: null, savedCredentialsSource: 'nativePassword', credentialsSaved: true, startupAutoLogin: true,
  startupEligible: true, startupAttempted: false, webEnabled: false, nativeEnabled: true });
type Hook = () => Promise<void>;
function barrier() {
  let entered!: () => void, release!: () => void;
  const hit = new Promise<void>(resolve => { entered = resolve; }), pending = new Promise<void>(resolve => { release = resolve; });
  return { hit, release, wait: async () => { entered(); await pending; } };
}
const isolation: Isolation = { canOpen: () => false, clear: async () => false, clearAlerts: async () => {}, clearSecrets: async () => {},
  noteNew: async () => {}, neverMounted: async () => false, forgetProof: async () => {} };
interface CredentialCall { id: string; epoch: number; attempt: number; inputs: Uint8Array[]; copies: Uint8Array[]; }

class StartupEngine implements Bridge {
  rows = new Map<string, Server>(); accounts = new Map<string, AccountStatus>();
  json: { native: boolean; request: Record<string, unknown> }[] = []; events: string[] = [];
  restores: CredentialCall[] = []; passwords: CredentialCall[] = []; cancels: { id: string; epoch: number }[] = [];
  sessionOutputs: Uint8Array[] = []; grants = new Map<string, number>(); consumed = new Set<string>(); cancelled = new Set<string>();
  nextAttempt = 70; restoreResult = 0; passwordResult = 0; proof = true; allowGrant = true;
  beforeGrantReply?: Hook; beforeRestoreReply?: Hook; beforePasswordReply?: Hook; beforeSessionReply?: Hook; beforeAccountReply?: Hook;
  rawAccount?: unknown;
  constructor(servers: Server[]) { for (const value of servers) { this.rows.set(value.id, { ...value }); this.accounts.set(value.id, account(value)); } }
  async open(dir: string) { expect(dir).toBe('synthetic-private-dir'); return 'startup-host'; }
  async close(handle: string) { expect(handle).toBe('startup-host'); this.events.push('close'); }
  call(handle: string, request: string) { return this.exec(handle, request, false); }
  callNative(handle: string, request: string) { return this.exec(handle, request, true); }
  private async exec(handle: string, raw: string, native: boolean) {
    expect(handle).toBe('startup-host');
    const request = JSON.parse(raw); this.json.push({ native, request }); this.events.push(request.op);
    const server = this.rows.get(request.serverId), value = this.accounts.get(request.serverId);
    let data: unknown;
    switch (request.op) {
      case 'list': expect(native).toBe(false); data = [...this.rows.values()].map(item => ({ ...item })); break;
      case 'account.get': {
        expect(native).toBe(false); expect(Object.keys(request).sort()).toEqual(['op', 'serverId']);
        const hook = this.beforeAccountReply; this.beforeAccountReply = undefined; await hook?.();
        data = this.rawAccount === undefined ? { ...value } : this.rawAccount; break;
      }
      case 'account.startup': {
        expect(native).toBe(true); expect(Object.keys(request).sort()).toEqual(['authEpoch', 'op', 'serverId']);
        if (!server || !value || !this.allowGrant || server.cleanup || server.authEpoch !== request.authEpoch || !value.startupAutoLogin ||
            !value.credentialsSaved || !value.startupEligible || value.startupAttempted || !value.nativeEnabled || server.loginMode === 'web') {
          return JSON.stringify({ ok: false, error: 'STARTUP_DENIED' });
        }
        value.startupAttempted = true;
        const attempt = ++this.nextAttempt; this.grants.set(server.id, attempt);
        server.selected = true; server.loginState = 'checking';
        const hook = this.beforeGrantReply; this.beforeGrantReply = undefined; await hook?.();
        data = { attempt, action: 'restoreSession' }; break;
      }
      case 'service.status': expect(native).toBe(false); data = { verified: this.proof && server?.loginState === 'verified', authEpoch: server?.authEpoch }; break;
      default: throw new Error('Unexpected JSON route: ' + request.op); // In particular, no restoreSelected/policy/connect or credential JSON.
    }
    return JSON.stringify({ ok: true, data });
  }
  private capture(id: string, epoch: number, attempt: number, inputs: Uint8Array[]): CredentialCall {
    expect(this.grants.get(id)).toBe(attempt); expect(this.rows.get(id)?.authEpoch).toBe(epoch); expect(this.rows.get(id)?.selected).toBe(true);
    return { id, epoch, attempt, inputs, copies: inputs.map(bytes => bytes.slice()) };
  }
  private finish(id: string, result: number): number {
    const server = this.rows.get(id)!;
    if (!this.cancelled.has(id)) {
      server.loginMode = result === 2 ? 'web' : 'native';
      server.loginState = result === 0 ? 'verified' : result === 1 ? 'mfa' : result === 2 ? 'webUnknown' : 'unverified';
      if (result === 0 && !server.userId) server.userId = 'verified-new-subject';
    }
    return result; // A late native success can still arrive; the host must independently reject its old generation.
  }
  secret(): SecretBridge {
    return {
      auth: async () => { throw Error('No manual password route during startup'); },
      mfa: async () => { throw Error('MFA must remain explicit'); },
      restore: async () => { throw Error('No manual session restore route during startup'); },
      cacheKey: async () => { throw Error('Startup cannot unlock the reader cache'); },
      startupRestore: (handle, id, epoch, attempt, token) => {
        expect(handle).toBe('startup-host'); this.events.push('typed:startupRestore');
        const call = this.capture(id, epoch, attempt, [token]); this.restores.push(call);
        return (async () => {
          const hook = this.beforeRestoreReply; this.beforeRestoreReply = undefined; await hook?.();
          return this.finish(id, call.copies[0].length === 0 ? 3 : this.restoreResult);
        })();
      },
      startupAuth: (handle, id, epoch, attempt, username, password) => {
        expect(handle).toBe('startup-host'); this.events.push('typed:startupAuth');
        this.passwords.push(this.capture(id, epoch, attempt, [username, password]));
        expect(this.consumed.has(id)).toBe(false); this.consumed.add(id);
        return (async () => {
          const hook = this.beforePasswordReply; this.beforePasswordReply = undefined; await hook?.();
          return this.finish(id, this.passwordResult);
        })();
      },
      session: async (handle, id, epoch, consent) => {
        expect([handle, epoch, consent]).toEqual(['startup-host', this.rows.get(id)?.authEpoch, true]); this.events.push('typed:session');
        const result = encode('new-session-for-' + id[0]); this.sessionOutputs.push(result);
        const hook = this.beforeSessionReply; this.beforeSessionReply = undefined; await hook?.(); return result;
      },
      cancelAuth: async (handle, id, epoch) => {
        expect(handle).toBe('startup-host'); this.events.push('typed:cancelAuth'); this.cancelled.add(id); this.cancels.push({ id, epoch }); return 0;
      },
      credentialsSaved: async () => { throw Error('Startup may not claim a new explicit remember choice'); }
    };
  }
}

class VaultDouble implements StartupVault {
  sessionValue: Uint8Array | null = encode('saved-session');
  pairValue: StartupPair | null = { username: encode('actual-typed-username'), password: encode('complete-saved-password') };
  sessionReads: string[] = []; pairReads: string[] = []; sessionViews: Uint8Array[] = []; pairViews: StartupPair[] = [];
  savedInputs: Uint8Array[] = []; persisted: Uint8Array[] = []; events: string[] = [];
  sessionError = ''; pairError = ''; saveError = '';
  beforeSessionReturn?: Hook; beforePairReturn?: Hook; beforeSaveCommit?: Hook;
  async session(server: Server, current: () => Promise<boolean>): Promise<Uint8Array | null> {
    this.events.push('vault:session'); this.sessionReads.push(server.id);
    if (!await current()) throw Error('VAULT_STALE_SCOPE');
    if (this.sessionError) throw Error(this.sessionError);
    const result = this.sessionValue?.slice() ?? null; if (result) this.sessionViews.push(result);
    const hook = this.beforeSessionReturn; this.beforeSessionReturn = undefined; await hook?.();
    return result; // Deliberately allow a late reply; coordinator must dispose it even when revocation won the race.
  }
  async pair(server: Server, current: () => Promise<boolean>): Promise<StartupPair | null> {
    this.events.push('vault:pair'); this.pairReads.push(server.id);
    if (!await current()) throw Error('VAULT_STALE_SCOPE');
    if (this.pairError) throw Error(this.pairError);
    const result = this.pairValue ? { username: this.pairValue.username.slice(), password: this.pairValue.password.slice() } : null;
    if (result) this.pairViews.push(result);
    const hook = this.beforePairReturn; this.beforePairReturn = undefined; await hook?.(); return result;
  }
  async saveSession(server: Server, token: Uint8Array, current: () => Promise<boolean>): Promise<void> {
    this.events.push('vault:save:' + server.id); this.savedInputs.push(token);
    if (!await current() || this.saveError) throw Error(this.saveError || 'VAULT_STALE_SCOPE');
    const owned = token.slice();
    try {
      const hook = this.beforeSaveCommit; this.beforeSaveCommit = undefined; await hook?.();
      if (!await current()) throw Error('VAULT_STALE_SCOPE');
      this.persisted.push(owned.slice());
    } finally { owned.fill(0); }
  }
  assertWiped() {
    expect(this.sessionViews.every(zero)).toBe(true);
    expect(this.pairViews.every(value => zero(value.username) && zero(value.password))).toBe(true);
    expect(this.savedInputs.every(zero)).toBe(true);
  }
}
async function setup(servers: Server[] = [row()]) {
  const engine = new StartupEngine(servers), vault = new VaultDouble();
  const core = new Connector(engine, isolation, engine.secret()); await core.start('synthetic-private-dir');
  let changes = 0, visible = true;
  const login = new StartupLogin(core, vault, () => { changes++; }), live = () => visible;
  return { core, engine, vault, login, live, changes: () => changes, hide: () => { visible = false; login.revoke(); }, show: () => { visible = true; } };
}
function assertNoCredentialJson(engine: StartupEngine) {
  const encoded = JSON.stringify(engine.json);
  for (const secret of ['saved-session', 'actual-typed-username', 'complete-saved-password', 'new-session-for-']) expect(encoded).not.toContain(secret);
  expect(engine.json.filter(item => item.native).every(item => item.request.op === 'account.startup')).toBe(true);
}

// The bridge changes real selection/attempt state. A constant-success Connector stub would not catch these regressions.
describe('foreground startup coordinator with the real typed Connector', () => {
  test('an unselected eligible server gets a core grant before vault access and selection, independent of restoreSelected', async () => {
    const x = await setup(); expect(x.engine.rows.get(A)?.selected).toBe(false);
    await x.login.run(x.live);
    expect(x.engine.rows.get(A)?.selected).toBe(true); expect(x.engine.grants.get(A)).toBe(71);
    expect(x.vault.sessionReads).toEqual([A]); expect(x.engine.restores.map(call => call.attempt)).toEqual([71]);
    expect(x.engine.passwords).toEqual([]); expect(x.vault.persisted.map(bytes => new TextDecoder().decode(bytes))).toEqual(['new-session-for-a']);
    expect(x.engine.events.indexOf('account.startup')).toBeLessThan(x.engine.events.indexOf('typed:startupRestore'));
    expect(x.engine.json.some(item => ['connect', 'policy.get', 'restoreSelected'].includes(item.request.op as string))).toBe(false);
    expect(x.changes()).toBe(1); x.vault.assertWiped(); expect(x.engine.sessionOutputs.every(zero)).toBe(true); assertNoCredentialJson(x.engine);
  });

  test('every account eligibility flag and exact server/profile/epoch is required before grant or vault IO', async () => {
    for (const patch of [{ startupAutoLogin: false }, { credentialsSaved: false }, { startupEligible: false },
      { startupAttempted: true }, { nativeEnabled: false }, { serverId: B }, { profile: Q }, { authEpoch: 8 }]) {
      const x = await setup(); x.engine.accounts.set(A, { ...account(row()), ...patch });
      await x.login.run(x.live);
      expect(x.engine.json.some(item => item.request.op === 'account.startup')).toBe(false);
      expect(x.vault.sessionReads).toEqual([]); expect(x.vault.pairReads).toEqual([]); expect(x.engine.rows.get(A)?.selected).toBe(false);
    }
  });

  test('cleanup, selected web mode, lock and malformed/legacy account metadata never earn an automatic attempt', async () => {
    for (const change of ['cleanup', 'web', 'hidden', 'missing-password-fact', 'bad-boolean']) {
      const x = await setup();
      if (change === 'cleanup') x.engine.rows.get(A)!.cleanup = 'logout';
      if (change === 'web') x.engine.rows.get(A)!.loginMode = 'web';
      if (change === 'hidden') x.hide();
      if (change === 'missing-password-fact') x.engine.rawAccount = { ...account(row()), credentialsSaved: undefined, passwordSaved: true };
      if (change === 'bad-boolean') x.engine.rawAccount = { ...account(row()), credentialsSaved: 'true' };
      await x.login.run(x.live); expect(x.engine.grants.size).toBe(0); expect(x.vault.sessionReads).toEqual([]);
    }
  });

  test('a denied core grant is consumed locally and cannot be re-polled into a successful password attempt', async () => {
    const x = await setup(); x.engine.allowGrant = false; await x.login.run(x.live); x.engine.allowGrant = true;
    await x.login.run(x.live); await x.login.run(x.live);
    expect(x.engine.json.filter(item => item.request.op === 'account.startup').length).toBe(1);
    expect(x.vault.sessionReads).toEqual([]); expect(x.engine.passwords).toEqual([]);
  });

  test('session restoration is always first; only rc3 permits one complete-pair fallback using the same core ticket', async () => {
    const x = await setup(); x.engine.restoreResult = 3;
    x.vault.pairValue = { username: encode('密'.repeat(42) + 'ab'), password: new Uint8Array(4096).fill(31) };
    await x.login.run(x.live);
    expect(x.vault.events).toEqual(['vault:session', 'vault:pair', 'vault:save:' + A]);
    expect(x.engine.restores[0].copies[0]).toEqual(encode('saved-session'));
    expect(x.engine.passwords[0].attempt).toBe(x.engine.restores[0].attempt);
    expect(x.engine.passwords[0].copies.map(value => value.length)).toEqual([128, 4096]);
    await x.login.run(x.live); expect(x.engine.passwords.length).toBe(1); expect(x.engine.restores.length).toBe(1);
    x.vault.assertWiped(); assertNoCredentialJson(x.engine);
  });

  test('true session absence is sent as an empty token, while lock/read/IPC failures cannot become password fallback', async () => {
    const absent = await setup(); absent.vault.sessionValue = null; await absent.login.run(absent.live);
    expect(absent.engine.restores[0].copies[0].byteLength).toBe(0); expect(absent.engine.passwords.length).toBe(1);
    for (const error of ['VAULT_READ_FAILED', 'DEVICE_LOCKED', 'IPC_UNAVAILABLE', 'VAULT_INVALID_RECORD']) {
      const x = await setup(); x.vault.sessionError = error;
      await x.login.run(x.live); x.vault.sessionError = ''; await x.login.run(x.live);
      expect(x.vault.sessionReads).toEqual([A]); expect(x.vault.pairReads).toEqual([]); expect(x.engine.restores.length).toBe(0);
      expect(x.engine.passwords.length).toBe(0); x.vault.assertWiped();
    }
  });

  test('success, MFA, Web-only and negative restore results are terminal and never trigger a password retry', async () => {
    for (const rc of [0, 1, 2, -1, -2, -4, -5, -6, -7, -8]) {
      const x = await setup(); x.engine.restoreResult = rc;
      await x.login.run(x.live); await x.login.run(x.live);
      expect(x.engine.restores.length).toBe(1); expect(x.engine.passwords.length).toBe(0); expect(x.vault.pairReads.length).toBe(0);
      expect(x.engine.sessionOutputs.length).toBe(rc === 0 ? 1 : 0); expect(x.vault.persisted.length).toBe(rc === 0 ? 1 : 0);
      x.vault.assertWiped();
    }
  });

  test('password MFA, Web-only, failure and even another rc3 end the single fallback without a loop', async () => {
    for (const rc of [0, 1, 2, 3, -1, -2, -4, -5, -8]) {
      const x = await setup(); x.engine.restoreResult = 3; x.engine.passwordResult = rc;
      await x.login.run(x.live); await x.login.run(x.live);
      expect(x.vault.pairReads).toEqual([A]); expect(x.engine.passwords.length).toBe(1);
      expect(x.vault.persisted.length).toBe(rc === 0 ? 1 : 0); x.vault.assertWiped();
    }
  });

  test('missing, partial, oversized and unreadable pairs terminate without native password dispatch or session saving', async () => {
    const bad: (StartupPair | null)[] = [null, { username: new Uint8Array(0), password: encode('p') },
      { username: encode('u'), password: new Uint8Array(0) }, { username: new Uint8Array(129), password: encode('p') },
      { username: encode('u'), password: new Uint8Array(4097) }];
    for (const pair of bad) {
      const x = await setup(); x.engine.restoreResult = 3; x.vault.pairValue = pair;
      await x.login.run(x.live); await x.login.run(x.live);
      expect(x.engine.passwords).toEqual([]); expect(x.vault.persisted).toEqual([]); expect(x.vault.pairReads.length).toBe(1); x.vault.assertWiped();
    }
    const locked = await setup(); locked.engine.restoreResult = 3; locked.vault.pairError = 'ACCOUNT_KEY_LOCKED';
    await locked.login.run(locked.live); expect(locked.engine.passwords).toEqual([]); expect(locked.vault.persisted).toEqual([]);
  });

  test('unverified proof after rc0 cannot copy a session or report persisted credentials', async () => {
    const x = await setup(); x.engine.proof = false;
    await x.login.run(x.live); expect(x.engine.restores.length).toBe(1); expect(x.engine.sessionOutputs).toEqual([]); expect(x.vault.persisted).toEqual([]);
    x.vault.assertWiped();
  });

  test('save errors do not replay auth and do not prevent an independent server from getting its own single grant', async () => {
    const x = await setup([row(), row(B, Q)]); x.vault.saveError = 'VAULT_LOCKED';
    await x.login.run(x.live); await x.login.run(x.live);
    expect(x.engine.restores.map(call => call.id)).toEqual([A, B]); expect(x.vault.persisted).toEqual([]);
    expect(x.engine.grants.size).toBe(2); expect(x.engine.passwords).toEqual([]); x.vault.assertWiped();
  });

  test('duplicate overlapping run calls share no second grant or native operation', async () => {
    const x = await setup(), pause = barrier(); x.engine.beforeRestoreReply = pause.wait;
    const first = x.login.run(x.live); await pause.hit; await x.login.run(x.live);
    expect(x.engine.restores.length).toBe(1); expect(x.engine.restores[0].inputs.every(zero)).toBe(true);
    pause.release(); await first; await x.login.run(x.live); expect(x.engine.restores.length).toBe(1); x.vault.assertWiped();
  });

  test('revocation during a pending grant cancels native authority before any vault read, and a late grant does not retry', async () => {
    const x = await setup(), pause = barrier(); x.engine.beforeGrantReply = pause.wait;
    const pending = x.login.run(x.live); await pause.hit; x.hide();
    expect(x.engine.cancels).toEqual([{ id: A, epoch: 7 }]); pause.release(); await pending; x.show(); await x.login.run(x.live);
    expect(x.vault.sessionReads).toEqual([]); expect(x.engine.restores).toEqual([]); expect(x.engine.grants.size).toBe(1);
  });

  test('late session and pair reads after disappearance are wiped and cannot dispatch restored credentials', async () => {
    for (const point of ['session', 'pair']) {
      const x = await setup(), pause = barrier();
      if (point === 'session') x.vault.beforeSessionReturn = pause.wait;
      else { x.engine.restoreResult = 3; x.vault.beforePairReturn = pause.wait; }
      const pending = x.login.run(x.live); await pause.hit; x.hide();
      expect(x.engine.cancels).toEqual([{ id: A, epoch: 7 }]); pause.release(); await pending;
      expect(x.engine.restores.length).toBe(point === 'session' ? 0 : 1); expect(x.engine.passwords).toEqual([]);
      expect(x.engine.sessionOutputs).toEqual([]); expect(x.vault.persisted).toEqual([]); x.vault.assertWiped();
      x.show(); await x.login.run(x.live); expect(x.vault.sessionReads.length).toBe(1);
    }
  });

  test('lock during native session/password authentication erases all returned input views immediately and ignores a late rc0', async () => {
    for (const point of ['restore', 'password']) {
      const x = await setup(), pause = barrier();
      if (point === 'restore') x.engine.beforeRestoreReply = pause.wait;
      else { x.engine.restoreResult = 3; x.engine.beforePasswordReply = pause.wait; }
      const pending = x.login.run(x.live); await pause.hit; x.hide();
      x.vault.assertWiped(); expect(x.engine.cancels).toEqual([{ id: A, epoch: 7 }]);
      pause.release(); await pending; expect(x.engine.sessionOutputs).toEqual([]); expect(x.vault.persisted).toEqual([]);
      expect(x.changes()).toBe(0); x.show(); await x.login.run(x.live); expect(x.engine.restores.length).toBe(1);
    }
  });

  test('late copied sessions are scrubbed by the real Connector after revoke, with no vault save', async () => {
    const x = await setup(), pause = barrier(); x.engine.beforeSessionReply = pause.wait;
    const pending = x.login.run(x.live); await pause.hit; x.hide(); pause.release(); await pending;
    expect(x.engine.sessionOutputs.length).toBe(1); expect(x.engine.sessionOutputs.every(zero)).toBe(true);
    expect(x.vault.savedInputs).toEqual([]); expect(x.vault.persisted).toEqual([]); expect(x.engine.cancels.length).toBe(1); x.vault.assertWiped();
  });

  test('revocation during session persistence wipes the held token immediately, rejects commit and never retries auth', async () => {
    const x = await setup(), pause = barrier(); x.vault.beforeSaveCommit = pause.wait;
    const pending = x.login.run(x.live); await pause.hit; expect(x.vault.savedInputs.some(value => !zero(value))).toBe(true);
    x.hide(); expect(x.vault.savedInputs.every(zero)).toBe(true); expect(x.engine.cancels.length).toBe(1);
    pause.release(); await pending; expect(x.vault.persisted).toEqual([]); x.show(); await x.login.run(x.live);
    expect(x.engine.restores.length).toBe(1); x.vault.assertWiped();
  });

  test('a changed profile/epoch/subject while reading the vault cannot be authenticated or refreshed into another account', async () => {
    for (const patch of [{ profile: Q }, { authEpoch: 8 }, { userId: 'new-subject' }, { selected: false }, { cleanup: 'logout' as const }]) {
      const x = await setup(), pause = barrier(); x.vault.beforeSessionReturn = pause.wait;
      const pending = x.login.run(x.live); await pause.hit; Object.assign(x.engine.rows.get(A)!, patch); pause.release(); await pending;
      expect(x.engine.restores).toEqual([]); expect(x.engine.passwords).toEqual([]); expect(x.vault.persisted).toEqual([]); x.vault.assertWiped();
    }
  });
});

function heldPair(value: PendingAccountPair): { username: Uint8Array | null; password: Uint8Array | null } {
  // Observing fixture-owned internal buffers verifies erasure rather than merely an inaccessible getter.
  return value as unknown as { username: Uint8Array | null; password: Uint8Array | null };
}
describe('native-only PendingAccountPair ownership and MFA expiry', () => {
  test('the exact entered UTF-8 username survives MFA; a verified subject is never substituted for it', () => {
    let now = 1000; const pending = new PendingAccountPair(() => now), selected = { ...row(), selected: true, userId: null };
    const username = encode('原生用户名'), password = encode('输入的完整密码'); pending.capture(selected, username, password);
    const internal = { ...heldPair(pending) }; username.fill(0); password.fill(0);
    const pair = pending.take({ ...selected, userId: 'subject-is-not-a-username' })!;
    expect(pair.username).toEqual(encode('原生用户名')); expect(pair.password).toEqual(encode('输入的完整密码'));
    expect(pair.username).toBe(internal.username); expect(pair.password).toBe(internal.password);
    pending.clear(); expect(zero(pair.username)).toBe(false); // Ownership transferred to the caller.
    pair.username.fill(0); pair.password.fill(0); expect(pending.take({ ...selected, userId: 'subject-is-not-a-username' })).toBeNull();
  });

  test('TTL is exactly 120000ms: the previous millisecond works, the deadline wipes and cannot be rearmed by take', () => {
    expect(PENDING_PAIR_TTL_MS).toBe(120000);
    let now = 5000; const pending = new PendingAccountPair(() => now), selected = { ...row(), selected: true };
    pending.capture(selected, encode('u'), encode('p')); now += 119999;
    const valid = pending.take(selected)!; expect(valid.password).toEqual(encode('p')); valid.username.fill(0); valid.password.fill(0);
    pending.capture(selected, encode('u'), encode('p')); const held = { ...heldPair(pending) }; now += 120000;
    expect(pending.take(selected)).toBeNull(); expect(zero(held.username!)).toBe(true); expect(zero(held.password!)).toBe(true);
    now -= 120000; expect(pending.take(selected)).toBeNull();
  });

  test('UTF-8 byte limits, not code-point or UTF-16 counts, govern the full pair without truncation', () => {
    const selected = { ...row(), selected: true }, pending = new PendingAccountPair(() => 0);
    pending.capture(selected, encode('😀'.repeat(32)), new Uint8Array(4096).fill(27));
    const pair = pending.take(selected)!; expect(pair.username.length).toBe(128); expect(pair.password.length).toBe(4096);
    pair.username.fill(0); pair.password.fill(0);
    for (const [username, password] of [[encode('😀'.repeat(33)), encode('p')], [encode('u'), new Uint8Array(4097)],
      [new Uint8Array(0), encode('p')], [encode('u'), new Uint8Array(0)]]) {
      expect(() => pending.capture(selected, username, password)).toThrow('INVALID_CREDENTIAL_PAIR');
      expect(pending.take(selected)).toBeNull();
    }
  });

  test('every owner binding and cleanup/selection change erases the old buffers instead of moving them to another scope', () => {
    const selected = { ...row(), selected: true };
    for (const patch of [{ id: B }, { profile: Q }, { authEpoch: 8 }, { url: 'https://local.invalid/other/' },
      { userId: 'other-subject' }, { userId: null }, { selected: false }, { cleanup: 'logout' as const }]) {
      const pending = new PendingAccountPair(() => 0); pending.capture(selected, encode('u'), encode('p')); const held = { ...heldPair(pending) };
      expect(pending.take({ ...selected, ...patch })).toBeNull(); expect(zero(held.username!)).toBe(true); expect(zero(held.password!)).toBe(true);
      expect(pending.take(selected)).toBeNull();
    }
  });

  test('capture snapshots the native owner and clearing/replacement wipes only its owned copies, not borrowed input', () => {
    const pending = new PendingAccountPair(() => 0), selected = { ...row(), selected: true }, username = encode('u'), password = encode('p');
    pending.capture(selected, username, password); const old = { ...heldPair(pending) };
    selected.profile = Q; expect(pending.take(selected)).toBeNull(); expect(zero(old.username!)).toBe(true);
    expect(username).toEqual(encode('u')); expect(password).toEqual(encode('p'));
    pending.capture(selected, username, password); const second = { ...heldPair(pending) };
    expect(() => pending.capture({ ...selected, selected: false }, username, password)).toThrow('INVALID_CREDENTIAL_PAIR');
    expect(zero(second.username!)).toBe(true); expect(zero(second.password!)).toBe(true); pending.clear(); pending.clear();
  });
});
