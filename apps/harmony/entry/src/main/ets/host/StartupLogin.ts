import { AccountStatus, Connector, Server } from './Connector';

export interface StartupPair { username: Uint8Array; password: Uint8Array; }
export interface StartupVault {
  session(row: Server, current: () => Promise<boolean>): Promise<Uint8Array | null>;
  pair(row: Server, current: () => Promise<boolean>): Promise<StartupPair | null>;
  saveSession(row: Server, token: Uint8Array, current: () => Promise<boolean>): Promise<void>;
}
// The core owns authorization and the once-per-process grant; this coordinator only reads the
// device vault after that grant. It never retries credentials or upgrades an error to "not found".
export class StartupLogin {
  private consumed: Set<string> = new Set();
  private generation: number = 0;
  private pending: Uint8Array[] = [];
  private working: boolean = false;
  private owner: Server | null = null;
  constructor(private core: Connector, private vault: StartupVault, private changed: () => void = () => {}) {}
  revoke(): void {
    this.generation++;
    this.pending.forEach(value => value.fill(0)); this.pending = [];
    const owner = this.owner; this.owner = null;
    if (owner) this.core.cancelAuth(owner).catch(() => {});
  }
  private eligible(value: AccountStatus, row: Server): boolean {
    return value.serverId === row.id && value.profile === row.profile && value.authEpoch === row.authEpoch &&
      value.startupAutoLogin && value.credentialsSaved && value.startupEligible && !value.startupAttempted && value.nativeEnabled;
  }
  async run(live: () => boolean): Promise<void> {
    if (this.working || !live()) return;
    this.working = true;
    const generation = this.generation;
    const active = (): boolean => generation === this.generation && live();
    try {
      for (const row of await this.core.list()) {
        if (!active()) return;
        const key = row.id + ':' + row.profile + ':' + row.authEpoch;
        if (row.cleanup || row.loginMode === 'web' || this.consumed.has(key)) continue;
        let account: AccountStatus;
        try { account = await this.core.account(row.id); } catch { continue; }
        if (!active() || !this.eligible(account,row)) continue;
        this.consumed.add(key); // No local polling/retry, including on vault failure or rejected grant.
        this.owner = row;
        try {
          const attempt = await this.core.beginStartup(row,active);
          if (!active()) return;
          const selected = (await this.core.list()).find(candidate => candidate.id === row.id && candidate.selected && !candidate.cleanup &&
            candidate.profile === row.profile && candidate.authEpoch === row.authEpoch && candidate.url === row.url && candidate.userId === row.userId);
          if (!selected || !active()) continue;
          const current = async (): Promise<boolean> => active() && !!await this.core.allocation(selected) && active();
          const saved = await this.vault.session(selected,current);
          const token = saved === null ? new Uint8Array(0) : saved;
          this.pending.push(token);
          let result: number;
          try {
            if (!await current()) continue;
            result = await this.core.startupRestore(selected,attempt.attempt,token,active);
          } finally { token.fill(0); }
          if (!active()) return;
          if (result === 3) {
            const pair = await this.vault.pair(selected,current);
            if (pair === null) continue;
            this.pending.push(pair.username,pair.password);
            try {
              if (!pair.username.byteLength || pair.username.byteLength > 128 || !pair.password.byteLength || pair.password.byteLength > 4096 || !await current()) continue;
              result = await this.core.startupAuth(selected,attempt.attempt,pair.username,pair.password,active);
            } finally { pair.username.fill(0); pair.password.fill(0); }
          }
          // MFA remains an explicit native UI action. No password loop, Web fallback or hidden MFA.
          if (result === 0 && active()) {
            const bound = await this.core.allocation(selected);
            if (bound && bound.userId && active() && await this.core.verified(bound) && active()) {
              const token = await this.core.copyVerifiedSession(bound,active);
              this.pending.push(token);
              try { await this.vault.saveSession(bound,token,async () => active() && await this.core.verified(bound) && active()); }
              finally { token.fill(0); }
            }
          }
        } catch { /* Lock/IPC/network/size errors end this attempt, never trigger password fallback. */ }
        finally { this.pending.forEach(value => value.fill(0)); this.pending = []; this.owner = null; if (active()) this.changed(); }
      }
    } finally { this.working = false; }
  }
}
