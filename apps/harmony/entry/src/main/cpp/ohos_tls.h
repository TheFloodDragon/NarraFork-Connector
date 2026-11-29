#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct NfDerSlice {
    const uint8_t *data;
    size_t len;
} NfDerSlice;

// Borrowed for this call only: TLS leaf first and a NUL-terminated ASCII DNS/IP name.
// Success copies the system-verified chain's terminal DER into the separate output
// buffer. Failure leaves the buffer untouched and sets *verified_root_len to zero.
uint32_t nf_ohos_verify_chain(const NfDerSlice *leaf_first, size_t count, const char *hostname,
    uint8_t *verified_root_der, size_t root_cap, size_t *verified_root_len);

#ifdef __cplusplus
}
#endif
