// JVM contract fixture only; never referenced by the Android build.
#include "nf_connector.h"
#include "nf_services.h"
#include <assert.h>
#include <stdlib.h>
#include <string.h>

_Static_assert(NF_SESSION_BUFFER_BYTES == 16384, "session ABI requires exactly 16 KiB");

static uint64_t live;
static char *outstanding;
static char *copy(const char *p) {
    size_t n = strlen(p) + 1;
    assert(!outstanding); outstanding = malloc(n); assert(outstanding);
    return memcpy(outstanding, p, n);
}
uint64_t nf_open_with_proxy_key(const char *p, const uint8_t *key, size_t size) {
    assert(!live && *p);
    if (key) assert(size == 32 && key[31] == 255);
    else assert(size == 0);
    return live = 41;
}
char *nf_call(uint64_t h, const char *p) {
    assert(live && h == live); if (!strcmp(p, "NULL")) return NULL; return copy(p);
}
char *nf_call_native(uint64_t h, const char *p) { assert(h == live && *p); return copy("trusted"); }
void nf_free(char *p) { assert(p && outstanding == p); free(p); outstanding = NULL; }
void nf_close(uint64_t h) { assert(live == h && !outstanding); live = 0; }
int32_t nf_proxy_credentials(uint64_t h, uint8_t *out, size_t cap) {
    assert(out && cap == 511);
    if (h != live) return -1;
    out[0] = 1;
    out[1] = 'u';
    out[2] = 'p';
    return 3;
}
static int valid(uint64_t h, const uint8_t *id, size_t n, uint64_t epoch, uint8_t consent) {
    return h == live && n == NF_SERVER_ID_BYTES && id[0] == 97 && epoch == 7 && consent == 1;
}
int32_t nf_authenticate(uint64_t h, const uint8_t *id, size_t n, uint64_t e, const uint8_t *u,
                        size_t ul, const uint8_t *p, size_t pl, uint8_t c) {
    return valid(h,id,n,e,c) && ul==1 && *u==97 && pl==3 && p[1]==0 ? NF_SERVICE_MFA : NF_SERVICE_DENIED;
}
int32_t nf_mfa(uint64_t h, const uint8_t *id, size_t n, uint64_t e, uint8_t m,
               const uint8_t *code, size_t len, uint8_t c) {
    return valid(h,id,n,e,c) && m==2 && len==1 && code[0]==42 ? NF_SERVICE_OK : NF_SERVICE_DENIED;
}
int32_t nf_restore(uint64_t h, const uint8_t *id, size_t n, uint64_t e,const uint8_t *v,size_t len,uint8_t c) {
    return valid(h,id,n,e,c) && len==1 && v[0]==42 ? NF_SERVICE_OK : NF_SERVICE_DENIED;
}
int32_t nf_cache_key(uint64_t h, const uint8_t *id, size_t n, uint64_t e,const uint8_t *v,size_t len,uint8_t c) {
    return valid(h,id,n,e,c) && len==NF_CACHE_KEY_BYTES && v[len-1]==255 ? NF_SERVICE_OK : NF_SERVICE_DENIED;
}
int32_t nf_session_copy(uint64_t h, const uint8_t *id, size_t n, uint64_t e,uint8_t *out,size_t cap,uint8_t c) {
    assert(out && cap == 16384); memset(out, 0, cap);
    if (!valid(h,id,n,e,c)) return NF_SERVICE_DENIED;
    out[0]=0; out[1]=255; return 2; // 2 bytes here is NOT NF_SERVICE_OPEN_SITE.
}
