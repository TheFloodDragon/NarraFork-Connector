#ifndef NF_CONNECTOR_H
#define NF_CONNECTOR_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
/* Local trusted host only. A process handle is not a server ID, nor an authorization token.
 * dir: NUL-terminated UTF-8 absolute private directory, <=4096 bytes. Zero means open failed.
 * json: NUL-terminated UTF-8, <=32768 bytes. Free each response exactly once with nf_free.
 * nf_close is idempotent. Serialize platform UI destruction before acknowledging cleaned.
 * Do not attach these functions to remote HTML, plugins, deep links or a scripting bridge. */
uint64_t nf_open(const char *dir);
/* key is null/0 (unavailable), or exactly 32 bytes borrowed from the native vault. */
uint64_t nf_open_with_proxy_key(const char *dir, const uint8_t *key, size_t key_len);
/* Active-at-start credentials for a native browser adapter. Erase the caller buffer after use.
 * Returns -1 on error, 0 when unset, or bytes written: username length (u8), username UTF-8,
 * then password UTF-8. Buffer capacity of 511 bytes is sufficient. */
int32_t nf_proxy_credentials(uint64_t handle, uint8_t *out, size_t capacity);
char *nf_call(uint64_t handle, const char *json);
char *nf_call_native(uint64_t handle, const char *trusted_fact_json);
void nf_free(char *result);
void nf_close(uint64_t handle);
/* Privileged host calls, never management JSON. Buffers are valid, non-overlapping and
 * borrowed only for the duration of the call. Erase secrets after return. consent==1
 * means a trusted interactive action/authorized OS restoration, not password storage.
 * 0 verified; 1 interactive MFA; 2 use original site; negative = refused/unavailable.
 * session_copy writes only to an exclusive 16384-byte buffer and returns bytes used. */
int32_t nf_authenticate(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                       const uint8_t *user, size_t user_len, const uint8_t *password, size_t password_len, uint8_t consent);
int32_t nf_mfa(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch, uint8_t method,
              const uint8_t *code, size_t code_len, uint8_t consent);
int32_t nf_restore(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch, const uint8_t *session, size_t len, uint8_t consent);
int32_t nf_cache_key(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch, const uint8_t *key, size_t len, uint8_t consent);
int32_t nf_session_copy(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch, uint8_t *out, size_t cap, uint8_t consent);
/* Native-only file handoff. The caller owns an empty regular unlinked private staging FD.
 * Zero rejects a start before IO. The core duplicates the FD and returns a process-local job.
 * Status is redacted JSON (nf_free); ready means staged, not saved. Publish through the OS
 * picker, then commit. Cancel/release are allowed during teardown. URLs never enter JSON. */
uint64_t nf_download_start(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                          const uint8_t *profile, size_t profile_len,
                          const uint8_t *target, size_t target_len, int32_t fd, uint64_t limit, uint8_t consent);
char *nf_download_status(uint64_t, uint64_t job);
int32_t nf_download_cancel(uint64_t, uint64_t job);
int32_t nf_download_release(uint64_t, uint64_t job);
int32_t nf_download_commit(uint64_t, uint64_t job);
/* Native reader/export entry points never return capability URLs. Selection bits:
 * requests=1, sessions=2, providers=4. Providers need method 1=TOTP or 2=backup code,
 * account password, second factor and archive sealing passphrase. Otherwise all are empty. */
char *nf_export_methods(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                        const uint8_t *profile, size_t profile_len, uint8_t consent);
uint64_t nf_export_download(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                           const uint8_t *profile, size_t profile_len, uint8_t selection, uint8_t method,
                           const uint8_t *password, size_t password_len, const uint8_t *code, size_t code_len,
                           const uint8_t *passphrase, size_t passphrase_len, int32_t fd, uint64_t limit, uint8_t consent);
uint64_t nf_reader_share_download(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                                 const uint8_t *profile, size_t profile_len,
                                 const uint8_t *narrator, size_t narrator_len, uint64_t share_handle,
                                 int32_t fd, uint64_t limit, uint8_t consent);
/* Candidate sessions are always verified independently. Only full first-party sessions are
 * eligible. Account status/configuration contain no secrets. rc==3 from startup_restore is
 * the only permission for one startup_authenticate call with that same startup attempt. */
int32_t nf_webview_session(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                          const uint8_t *profile, size_t profile_len, const uint8_t *mount, size_t mount_len,
                          const uint8_t *session, size_t session_len, uint8_t consent);
int32_t nf_startup_restore(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                          uint64_t attempt, const uint8_t *session, size_t session_len);
int32_t nf_startup_authenticate(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                               uint64_t attempt, const uint8_t *user, size_t user_len,
                               const uint8_t *password, size_t password_len);
int32_t nf_credentials_saved(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                            uint8_t has_username, uint8_t has_password, uint8_t consent);
/* Capture this local generation BEFORE enqueueing an asynchronous secret operation.
 * The guarded calls reject a captured generation retired by cancel/lock before entry. */
uint64_t nf_auth_fence(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch);
int32_t nf_authenticate_guarded(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                              uint64_t expected_fence, const uint8_t *user, size_t user_len,
                              const uint8_t *password, size_t password_len, uint8_t consent);
int32_t nf_restore_guarded(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                         uint64_t expected_fence, const uint8_t *session, size_t session_len, uint8_t consent);
int32_t nf_webview_session_guarded(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                                 uint64_t expected_fence, const uint8_t *profile, size_t profile_len,
                                 const uint8_t *mount, size_t mount_len,
                                 const uint8_t *session, size_t session_len, uint8_t consent);
/* Pure revocation; never signs in or removes saved credentials. */
int32_t nf_cancel_auth(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch);
/* Compare and retire only this exact restored/web session. The SHA-256 digest is 32 bytes.
 * 1 retired, 0 no match, negative invalid/closed/unavailable. No other proof is cancelled. */
int32_t nf_retire_web_session(uint64_t, const uint8_t *id, size_t id_len, uint64_t epoch,
                            const uint8_t *digest, size_t digest_len);
#ifdef __cplusplus
}
#endif
#endif
