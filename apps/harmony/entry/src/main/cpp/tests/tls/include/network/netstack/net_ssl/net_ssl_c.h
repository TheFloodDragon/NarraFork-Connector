#pragma once

// Test-only subset of the HarmonyOS 26 Network Kit API; never on the HAP include path.
#include <stddef.h>
#include <stdint.h>

enum NetStack_CertType { NETSTACK_CERT_TYPE_PEM = 0, NETSTACK_CERT_TYPE_DER = 1, NETSTACK_CERT_TYPE_INVALID };
struct NetStack_CertBlob {
    enum NetStack_CertType type;
    uint32_t size;
    uint8_t *data;
};

uint32_t OH_NetStack_CreateAndVerifySortedCertChain(const struct NetStack_CertBlob *cert, size_t certCount,
    const struct NetStack_CertBlob *caCert, const char *hostname, struct NetStack_CertBlob **outSortedChain,
    size_t *outSortedCount);
void OH_NetStack_FreeCertChain(struct NetStack_CertBlob *certChain, size_t certCount);
