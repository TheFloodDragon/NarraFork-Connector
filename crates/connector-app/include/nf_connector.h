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
char *nf_call(uint64_t handle, const char *json);
char *nf_call_native(uint64_t handle, const char *trusted_fact_json);
void nf_free(char *result);
void nf_close(uint64_t handle);
#ifdef __cplusplus
}
#endif
#endif
