/** Native ArkTS only. Do not expose the host or its handle to Web content. */
interface NativeConnector {
  /** An optional 32-byte proxy key is copied before returning. Erase the caller's bytes. */
  open(dir: string, proxyKey?: Uint8Array): Promise<string>;
  call(handle: string, requestJson: string): Promise<string>;
  /** Trusted lifecycle and cleanup receipt ABI. */
  callNative(handle: string, requestJson: string): Promise<string>;
  /** Private, non-shared inputs are copied before return; the caller still owns and must erase its bytes. */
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
