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
#ifdef __cplusplus
}
#endif
#endif
