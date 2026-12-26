import { Server } from './Connector';

export interface PendingPair { username: Uint8Array; password: Uint8Array; }
export const PENDING_PAIR_TTL_MS: number = 120000;
// A short-lived native-only snapshot preserves the user's actual username through MFA.
// It is never used as a WebView candidate and never infers a username from a subject id.
export class PendingAccountPair {
  private username: Uint8Array | null = null;
  private password: Uint8Array | null = null;
  private owner: Server | null = null;
  private expires: number = 0;
  constructor(private now: () => number = () => Date.now()) {}
  clear(): void {
    this.username?.fill(0); this.password?.fill(0);
    this.username = null; this.password = null; this.owner = null; this.expires = 0;
  }
  capture(row: Server, username: Uint8Array, password: Uint8Array): void {
    this.clear();
    if (!username.byteLength || username.byteLength > 128 || !password.byteLength || password.byteLength > 4096 || !row.selected || row.cleanup) throw new Error('INVALID_CREDENTIAL_PAIR');
    this.username = new Uint8Array(username); this.password = new Uint8Array(password);
    this.owner = { id:row.id, profile:row.profile, authEpoch:row.authEpoch, url:row.url, userId:row.userId,
      name:'', selected:true, cleanup:null };
    this.expires = this.now() + PENDING_PAIR_TTL_MS;
  }
  take(bound: Server): PendingPair | null {
    const row = this.owner;
    if (!row || !this.username || !this.password || this.now() >= this.expires || !bound.userId || !bound.selected || bound.cleanup ||
        bound.id !== row.id || bound.profile !== row.profile || bound.authEpoch !== row.authEpoch || bound.url !== row.url ||
        (row.userId !== null && row.userId !== bound.userId)) { this.clear(); return null; }
    const result: PendingPair = { username:this.username, password:this.password };
    this.username = null; this.password = null; this.owner = null; this.expires = 0;
    return result;
  }
}
