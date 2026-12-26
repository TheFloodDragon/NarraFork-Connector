/** Native ArkTS only. Do not expose the host or its handle to Web content. */
interface NativeConnector {
  /** An optional 32-byte proxy key is copied before returning. Erase the caller's bytes. */
  open(dir: string, proxyKey?: Uint8Array): Promise<string>;
  call(handle: string, requestJson: string): Promise<string>;
  /** Trusted lifecycle and cleanup receipt ABI. */
  callNative(handle: string, requestJson: string): Promise<string>;
  /** Native app-private empty regular file only: retain an owned FD, then set/verify mode 0600. 0/-1. */
  secureFile(fd: number): Promise<number>;
  /** dir is a fresh random app-private cache directory, never page input. Creates O_EXCL/0600/unlinked staging.
   * The returned CLOEXEC descriptor belongs to the caller and must be closed, including on failure/cancel. */
  createDownloadStage(dir: string): Promise<number>;
  /** Safe method metadata only; no grant, capability or credential in this JSON. */
  exportMethods(handle: string, id: string, epoch: number, profile: string, consent: boolean): Promise<string>;
  /** Selection bits: requests=1, sessions=2, providers=4. Providers require method 1/2 and all three secrets.
   * Otherwise method is zero and all secrets are standalone empty arrays. Returns a normal dj-<u64> job. */
  exportDownload(handle: string, id: string, epoch: number, profile: string, selection: number, method: number,
    password: Uint8Array, code: Uint8Array, passphrase: Uint8Array, fd: number, limit: number, consent: boolean): Promise<string>;
  /** shareHandle is a current online reader safe-integer handle, never a URL/share ID or a cached reference. */
  readerShareDownload(handle: string, id: string, epoch: number, profile: string, narrator: string,
    shareHandle: number, fd: number, limit: number, consent: boolean): Promise<string>;
  /** target is secret, private, non-shared bytes. fd must be empty/regular/private/unlinked.
   * Both are copied/duplicated during admission; erase target after this function returns.
   * The core owns its own FD; result is a precision-preserving dj-<u64> token, never a JS number. */
  downloadStart(handle: string, id: string, epoch: number, profile: string, target: Uint8Array,
    fd: number, limit: number, consent: boolean): Promise<string>;
  /** Redacted JSON only. A ready snapshot means staged, not saved. job is scoped to handle. */
  downloadStatus(handle: string, job: string): Promise<string>;
  downloadCancel(handle: string, job: string): Promise<number>;
  downloadRelease(handle: string, job: string): Promise<number>;
  /** Report 0/-1 only after a native save operation has completed successfully. */
  downloadCommit(handle: string, job: string): Promise<number>;
  /** No additional consent: attempt must be the core's current one-shot startup grant (safe integer).
   * Only a genuinely absent vault session may use a standalone empty Uint8Array. rc==3 permits one fallback. */
  startupRestore(handle: string, id: string, epoch: number, attempt: number, token: Uint8Array): Promise<number>;
  startupAuth(handle: string, id: string, epoch: number, attempt: number, user: Uint8Array, pass: Uint8Array): Promise<number>;
  /** Receipt after native vault completion; both presence flags must agree. Never contains credentials. */
  credentialsSaved(handle: string, id: string, epoch: number,
    hasUsername: boolean, hasPassword: boolean, consent: boolean): Promise<number>;
  /** Pure revocation on a separate lane: never waits behind a network login. No secret or consent flag. */
  cancelAuth(handle: string, id: string, epoch: number): Promise<number>;
  /** Private, non-shared inputs are copied before return; the caller still owns and must erase its bytes.
   * auth/restore also capture a core generation before queuing; an obsolete capture fails closed, never retries. */
  auth(handle: string, id: string, epoch: number, user: Uint8Array, pass: Uint8Array, consent: boolean): Promise<number>;
  mfa(handle: string, id: string, epoch: number, method: number, code: Uint8Array, consent: boolean): Promise<number>;
  restore(handle: string, id: string, epoch: number, token: Uint8Array, consent: boolean): Promise<number>;
  cacheKey(handle: string, id: string, epoch: number, key: Uint8Array, consent: boolean): Promise<number>;
  /** Rejects on failure; erase the returned private copy after use. */
  session(handle: string, id: string, epoch: number, consent: boolean): Promise<Uint8Array>;
  close(handle: string): Promise<void>;
}
declare const nfHost: NativeConnector;
export default nfHost;
