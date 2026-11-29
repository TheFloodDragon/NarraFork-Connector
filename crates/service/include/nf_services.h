#ifndef NARRAFORK_NF_SERVICES_H
#define NARRAFORK_NF_SERVICES_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum nf_service_status {
    NF_SERVICE_OK = 0,
    NF_SERVICE_MFA = 1,
    NF_SERVICE_OPEN_SITE = 2,
    NF_SERVICE_INVALID = -1,
    NF_SERVICE_STALE = -2,
    NF_SERVICE_UNAVAILABLE = -3,
    NF_SERVICE_DENIED = -4,
    NF_SERVICE_RETRY = -5,
    NF_SERVICE_BUSY = -6,
    NF_SERVICE_MISMATCH = -7,
    NF_SERVICE_UNSUPPORTED = -8
};

enum nf_service_method { NF_MFA_TOTP = 1, NF_MFA_BACKUP_CODE = 2 };
enum nf_service_size {
    NF_SERVER_ID_BYTES = 32,
    NF_USERNAME_MAX_BYTES = 128,
    NF_PASSWORD_MAX_BYTES = 4096,
    NF_CODE_MAX_BYTES = 128,
    NF_SESSION_BUFFER_BYTES = 16384,
    NF_CACHE_KEY_BYTES = 32
};

/* Trusted native host only. These synchronous functions use the same process-local
 * handle as nf_call. Never expose them to a page, JSON RPC, URL or log. Call network
 * operations off the UI thread. id is exactly 32 lowercase ASCII hex bytes; epoch
 * is the selected server auth epoch (1..9007199254740991), not a profile or pane ID.
 * consent must be 1 for a current trusted user action or permitted OS vault action;
 * it is not proof of the caller or permission to remember a password. Do not retry
 * rejected credentials, bypass an MFA challenge, or replay a password on reconnect.
 *
 * All inputs are borrowed, nonempty, pointer + byte count (no NUL terminator).
 * Except for the binary key, inputs must contain valid UTF-8. Every input range
 * must be readable within one live allocation, fully initialized, and immutable
 * for the full call. No caller-owned pointer is retained. The caller must wipe secret buffers
 * on every path and never store a verification code. Remember a password only on
 * explicit separate opt-in after verified success, scoped to this server + epoch.
 * The shared service retains no reusable password or OTP. A pending MFA challenge
 * expires after 120 seconds. A verified native session is held for at most 30 min
 * and invalidated on lock, revocation, disconnect, or a failed identity check.
 * These in-memory limits neither extend a server session nor extend offline access.
 *
 * JNI callers use mutable byte[] on a native worker and clear it on completion;
 * N-API callers use Uint8Array and clear it in the asynchronous completion path.
 * Rust hosts use Engine::{authenticate,mfa,restore,cache_key,session_copy} with
 * borrowed byte slices on the same Engine as the UI. None of these is a JS API
 * for the remote site. Use the validated native handle, not a second login slot.
 */
int32_t nf_authenticate(uint64_t handle, const uint8_t *id, size_t id_len,
                        uint64_t epoch, const uint8_t *user, size_t user_len,
                        const uint8_t *pass, size_t pass_len, uint8_t consent);
int32_t nf_mfa(uint64_t handle, const uint8_t *id, size_t id_len, uint64_t epoch,
               uint8_t method, const uint8_t *code, size_t code_len, uint8_t consent);
int32_t nf_restore(uint64_t handle, const uint8_t *id, size_t id_len, uint64_t epoch,
                   const uint8_t *token, size_t token_len, uint8_t consent);
int32_t nf_cache_key(uint64_t handle, const uint8_t *id, size_t id_len, uint64_t epoch,
                     const uint8_t *key, size_t key_len, uint8_t consent);

/* Verified session -> trusted OS vault. out must be exclusively writable, in one
 * allocation, separate from id, with cap exactly NF_SESSION_BUFFER_BYTES. No size
 * query, partial copy or trailing NUL. Success is a POSITIVE byte count (including
 * 1 and 2); all other outcomes are negative. For a valid output range, on success
 * the unused tail is zero, and on error the entire range is zero. A malformed or
 * overlapping output range is rejected untouched. Recheck server + epoch at vault
 * commit; wipe the entire buffer after use even if persistence or the call fails.
 */
int32_t nf_session_copy(uint64_t handle, const uint8_t *id, size_t id_len,
                        uint64_t epoch, uint8_t *out, size_t cap, uint8_t consent);

#ifdef __cplusplus
}
#endif
#endif
