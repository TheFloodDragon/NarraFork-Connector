#include "ohos_tls.h"

#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <network/netstack/net_ssl/net_ssl_c.h>
#ifdef _WIN32 // Windows host contract tests; the HAP uses the native socket API.
#include <winsock2.h>
#include <ws2tcpip.h>
#else
#include <arpa/inet.h>
#endif

enum { MAX_CERTS = 16, MAX_DER = 128 * 1024, MAX_CHAIN = 512 * 1024, MAX_HOST = 254 };

static bool valid_host(const char *host)
{
    if (!host) return false;
    size_t n = 0;
    while (n <= MAX_HOST && host[n]) ++n;
    if (!n || n > MAX_HOST) return false;
    if (memchr(host, ':', n)) {
        struct in6_addr addr;
        return inet_pton(AF_INET6, host, &addr) == 1;
    }
    if (host[n - 1] == '.') --n;
    if (!n || n > 253) return false;
    size_t label = 0;
    for (size_t i = 0; i < n; ++i) {
        const unsigned char c = (unsigned char)host[i];
        if (c == '.') {
            if (!label || host[i - 1] == '-') return false;
            label = 0;
        } else {
            if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') ||
                  (c == '-' && label)) || ++label > 63) return false;
        }
    }
    return label && host[n - 1] != '-';
}

// Only check unambiguous DER framing here. NetStack authenticates the chain;
// Rust parses the anchor and verifies the TLS server certificate's usages and path.
static bool take_element(NfDerSlice *rest, uint8_t tag, NfDerSlice *body)
{
    const uint8_t *p = rest->data;
    if (rest->len < 2 || p[0] != tag) return false;
    size_t header = 2, n = p[1];
    if (n >= 128) {
        size_t bytes = n & 127;
        if (!bytes || bytes > 3 || bytes > rest->len - header || !p[2]) return false;
        n = 0;
        while (bytes--) n = (n << 8) | p[header++];
        if (n < 128) return false;
    }
    if (n > rest->len - header) return false;
    *body = (NfDerSlice){p + header, n};
    rest->data += header + n;
    rest->len -= header + n;
    return true;
}

static bool complete_certificate(NfDerSlice der)
{
    NfDerSlice cert, tbs, algorithm, signature;
    return take_element(&der, 0x30, &cert) && !der.len &&
        take_element(&cert, 0x30, &tbs) && tbs.len &&
        take_element(&cert, 0x30, &algorithm) && algorithm.len &&
        take_element(&cert, 0x03, &signature) && signature.len > 1 && !signature.data[0] && !cert.len;
}

static bool valid_result(const struct NetStack_CertBlob *chain, size_t count, const NfDerSlice *leaf)
{
    if (!chain || count < 2 || count > MAX_CERTS) return false;
    size_t remaining = MAX_CHAIN;
    for (size_t i = 0; i < count; ++i) {
        const struct NetStack_CertBlob *cert = &chain[i];
        const size_t limit = remaining < MAX_DER ? remaining : MAX_DER;
        const size_t n = cert->size;
        if (cert->type != NETSTACK_CERT_TYPE_DER || !cert->data || !n || n > limit ||
            !complete_certificate((NfDerSlice){cert->data, n})) return false;
        if (i == 0 && (n != leaf->len || memcmp(cert->data, leaf->data, n) != 0)) return false;
        if (i == count - 1 && n == leaf->len && memcmp(cert->data, leaf->data, n) == 0) return false;
        remaining -= n;
    }
    return true;
}

uint32_t nf_ohos_verify_chain(const NfDerSlice *leaf_first, size_t count, const char *hostname,
    uint8_t *verified_root_der, size_t root_cap, size_t *verified_root_len)
{
    if (!verified_root_len) return UINT32_MAX;
    *verified_root_len = 0;
    if (!verified_root_der || !root_cap || !leaf_first || !count || count > MAX_CERTS ||
        !valid_host(hostname)) return UINT32_MAX;
    size_t total = 0;
    for (size_t i = 0; i < count; ++i) {
        size_t n = leaf_first[i].len;
        if (!leaf_first[i].data || !n || n > MAX_DER || n > MAX_CHAIN - total) return UINT32_MAX;
        total += n;
    }

    // The SDK exposes mutable data pointers: never cast away Rust's shared borrow.
    uint8_t *storage = malloc(total);
    if (!storage) return UINT32_MAX;
    struct NetStack_CertBlob input[MAX_CERTS];
    size_t offset = 0;
    for (size_t i = 0; i < count; ++i) {
        input[i].type = NETSTACK_CERT_TYPE_DER;
        input[i].size = (uint32_t)leaf_first[i].len;
        input[i].data = memcpy(storage + offset, leaf_first[i].data, leaf_first[i].len);
        offset += leaf_first[i].len;
    }

    struct NetStack_CertBlob *sorted = NULL;
    size_t sorted_count = 0;
    uint32_t status = OH_NetStack_CreateAndVerifySortedCertChain(input, count, NULL, hostname, &sorted, &sorted_count);
    if (status == 0) {
        if (!valid_result(sorted, sorted_count, &leaf_first[0]) || sorted[sorted_count - 1].size > root_cap) {
            status = UINT32_MAX;
        } else {
            const struct NetStack_CertBlob *root = &sorted[sorted_count - 1];
            memcpy(verified_root_der, root->data, root->size);
            *verified_root_len = root->size;
        }
    }
    // Also release partial output on failure, using the SDK's original pointer and count.
    if (sorted) OH_NetStack_FreeCertChain(sorted, sorted_count);
    free(storage);
    return status;
}
