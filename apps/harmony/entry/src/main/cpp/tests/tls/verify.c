// From cpp/: cc -std=c11 -Wall -Wextra -Werror -Itests/tls/include ohos_tls.c tests/tls/verify.c -o tls-test
// MinGW: append -lws2_32 for its native inet_pton.
// The fake tests API wiring, identity and ownership; it is not a trust store or a device TLS test.
#include "../../ohos_tls.h"
#include <network/netstack/net_ssl/net_ssl_c.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #x); exit(1); } } while (0)
typedef struct NetStack_CertBlob Blob;
// Structurally framed stand-ins, not cryptographically valid certificates.
#define FRAME(id) {0x30,0x0e, 0x30,0x03,0x02,0x01,id, 0x30,0x03,0x06,0x01,0x2a, 0x03,0x02,0x00,id}
static uint8_t leaf[] = FRAME(1), issuer[] = FRAME(2), system_root[] = FRAME(3);
static const NfDerSlice peer[] = {{leaf, sizeof(leaf)}, {issuer, sizeof(issuer)}};
static uint8_t large[128 * 1024], large_root[128 * 1024], output[128 * 1024 + 1];
static const char host[] = "api.example.test";
static const NfDerSlice *expected;
static size_t expected_count, reply_count;
static const char *allowed_name;
static Blob reply[16], *live;
static size_t capacity;
static bool give_output, alter_leaf;
static uint32_t sdk_error;
static unsigned calls, releases, cases;

static void setup(const NfDerSlice *chain, size_t count, const char *name)
{
    CHECK(!live && count && count <= 16);
    expected = chain;
    expected_count = reply_count = count;
    allowed_name = name;
    capacity = sizeof(output) - 1;
    give_output = true;
    alter_leaf = false;
    sdk_error = 0;
    memset(reply, 0, sizeof(reply));
    for (size_t i = 0; i < count; ++i) {
        reply[i] = (Blob){NETSTACK_CERT_TYPE_DER, (uint32_t)chain[i].len, (uint8_t *)chain[i].data};
    }
    if (count == 1) {
        reply[1] = (Blob){NETSTACK_CERT_TYPE_DER, sizeof(system_root), system_root};
        reply_count = 2;
    }
}

uint32_t OH_NetStack_CreateAndVerifySortedCertChain(const Blob *cert, size_t count, const Blob *ca, const char *name,
    Blob **sorted, size_t *sorted_count)
{
    CHECK(cert && count == expected_count && !ca && name && name[0]);
    CHECK(sorted && !*sorted && sorted_count && !*sorted_count && !live);
    ++calls;
    for (size_t i = 0; i < count; ++i) {
        CHECK(cert[i].type == NETSTACK_CERT_TYPE_DER && cert[i].size == expected[i].len);
        CHECK(cert[i].data != expected[i].data && !memcmp(cert[i].data, expected[i].data, cert[i].size));
    }
    if (alter_leaf) {
        cert[0].data[0] ^= 0xff; // Only the shim's mutable copy may change.
        reply[0] = cert[0];
    }
    if (give_output) {
        const size_t n = reply_count && reply_count <= 16 ? reply_count : 1;
        live = malloc(n * sizeof(*live));
        CHECK(live);
        memcpy(live, reply, n * sizeof(*live));
        *sorted = live; // The fake owns the descriptor array; its buffers are fixtures.
    }
    *sorted_count = reply_count;
    return strcmp(name, allowed_name) == 0 ? sdk_error : 2305062;
}

void OH_NetStack_FreeCertChain(Blob *cert, size_t count)
{
    CHECK(cert && cert == live && count == reply_count);
    free(live);
    live = NULL;
    ++releases;
}

static uint32_t expect(bool success, const char *name)
{
    unsigned before_calls = calls, before_releases = releases;
    size_t root_len = SIZE_MAX;
    memset(output, 0xa5, sizeof(output));
    uint32_t rc = nf_ohos_verify_chain(expected, expected_count, name, output, capacity, &root_len);
    CHECK((rc == 0) == success && calls == before_calls + 1 && !live);
    CHECK(releases == before_releases + (give_output ? 1u : 0u));
    if (success) {
        const Blob *root = &reply[reply_count - 1];
        CHECK(root_len == root->size && root_len <= capacity && !memcmp(output, root->data, root_len));
    } else {
        CHECK(root_len == 0);
    }
    for (size_t i = root_len; i < sizeof(output); ++i) CHECK(output[i] == 0xa5);
    ++cases;
    return rc;
}

static void reject_input(const NfDerSlice *chain, size_t count, const char *name)
{
    unsigned before = calls;
    size_t root_len = SIZE_MAX;
    uint8_t guard = 0xa5;
    CHECK(nf_ohos_verify_chain(chain, count, name, &guard, 1, &root_len) != 0 && calls == before && !live);
    CHECK(guard == 0xa5 && !root_len);
    ++cases;
}

static void trust_and_output(void)
{
    setup(peer, 2, host);
    expect(true, host);
    reply[2] = (Blob){NETSTACK_CERT_TYPE_DER, sizeof(system_root), system_root}; // Not present in the peer input.
    reply_count = 3;
    expect(true, host);
    CHECK(expect(false, "other.example.test") == 2305062);
    const uint32_t errors[] = {2305007, 2305010, 2305018, 2305023, 2305027, 2305062, UINT32_MAX};
    for (size_t i = 0; i < sizeof(errors) / sizeof(errors[0]); ++i) {
        sdk_error = errors[i];
        CHECK(expect(false, host) == errors[i]); // Even a complete output never overrides an error.
    }
    reply[0] = (Blob){NETSTACK_CERT_TYPE_INVALID, 0, NULL};
    reply_count = 1;
    sdk_error = 2305027;
    CHECK(expect(false, host) == 2305027); // A partial SDK allocation is freed, never inspected for trust.
    give_output = false;
    CHECK(expect(false, host) == 2305027);
    sdk_error = 0;
    expect(false, host); // NULL plus a positive reported length.
    reply_count = 0;
    expect(false, host);
    give_output = true;
    expect(false, host); // Non-NULL allocation with zero length still needs freeing.
    reply_count = 17;
    expect(false, host);
    reply_count = SIZE_MAX;
    expect(false, host);

    setup(peer, 2, host);
    reply[0] = reply[1]; // Same number of bytes, different leaf.
    expect(false, host);
    --reply[0].size;
    expect(false, host);
    setup(peer, 2, host);
    alter_leaf = true;
    expect(false, host);
    CHECK(leaf[0] == 0x30);
    setup(peer, 2, host);
    reply[1].type = NETSTACK_CERT_TYPE_INVALID;
    expect(false, host);
    reply[1].type = NETSTACK_CERT_TYPE_DER;
    reply[1].size = UINT32_MAX;
    expect(false, host);
    reply[1].type = NETSTACK_CERT_TYPE_PEM;
    expect(false, host);
    reply[1].size = 0;
    expect(false, host);
    reply[1].size = 1;
    reply[1].data = NULL;
    expect(false, host);
}

static void root_contract(void)
{
    setup(peer, 1, host);
    capacity = sizeof(system_root) - 1;
    expect(false, host);
    ++capacity;
    expect(true, host); // Exact capacity, input has just a leaf, root comes only from the SDK.
    reply_count = 1;
    expect(false, host);
    reply_count = 2;
    uint8_t other_copy[sizeof(leaf)];
    memcpy(other_copy, leaf, sizeof(leaf));
    reply[1] = (Blob){NETSTACK_CERT_TYPE_DER, sizeof(other_copy), other_copy};
    expect(false, host); // Equal leaf cannot become a trust anchor, even at another address.
    static uint8_t pem[] = "-----BEGIN CERTIFICATE-----\nMCE=\n-----END CERTIFICATE-----\n";
    reply[1] = (Blob){NETSTACK_CERT_TYPE_PEM, sizeof(pem)-1, pem};
    expect(false, host);
    reply[1].type = NETSTACK_CERT_TYPE_DER;
    expect(false, host); // The label cannot turn PEM into DER.
    setup(peer, 2, host);
    reply[0].type = NETSTACK_CERT_TYPE_PEM;
    expect(false, host);
    setup(peer, 2, host);
    reply[2] = (Blob){NETSTACK_CERT_TYPE_DER, sizeof(system_root), system_root};
    reply_count = 3;
    reply[1].type = NETSTACK_CERT_TYPE_PEM;
    expect(false, host);

    setup(peer, 1, host);
    uint8_t malformed[sizeof(system_root) + 2];
    memcpy(malformed, system_root, sizeof(system_root));
    for (size_t n = 0; n < sizeof(system_root); ++n) {
        reply[1] = (Blob){NETSTACK_CERT_TYPE_DER, (uint32_t)n, malformed};
        expect(false, host); // Every truncation, not just a missing byte at the end.
    }
    malformed[sizeof(system_root)] = 0;
    reply[1].size = sizeof(system_root) + 1;
    expect(false, host); // Trailing octet.
    memmove(malformed + 3, malformed + 2, sizeof(system_root) - 2);
    malformed[1] = 0x81;
    malformed[2] = sizeof(system_root) - 2;
    expect(false, host); // Non-minimal DER long length.
    static const struct { size_t i; uint8_t value; } changes[] = {
        {0,0x31}, {1,0x80}, {1,0x90}, {1,1}, {2,0x31}, {3,0x80}, {7,0x31}, {8,0}, {12,4}, {13,1}, {14,1}};
    reply[1].size = sizeof(system_root);
    for (size_t i = 0; i < sizeof(changes) / sizeof(changes[0]); ++i) {
        memcpy(malformed, system_root, sizeof(system_root));
        malformed[changes[i].i] = changes[i].value;
        expect(false, host);
    }

    size_t n = SIZE_MAX;
    unsigned before = calls;
    uint8_t guard = 0xa5;
    CHECK(nf_ohos_verify_chain(peer, 2, host, NULL, sizeof(output), &n) != 0 && !n);
    n = SIZE_MAX;
    CHECK(nf_ohos_verify_chain(peer, 2, host, &guard, 0, &n) != 0 && !n);
    CHECK(nf_ohos_verify_chain(peer, 2, host, &guard, 1, NULL) != 0);
    CHECK(calls == before && guard == 0xa5);
    cases += 3;
}

static void bounds_and_names(void)
{
    NfDerSlice batch[17];
    for (size_t i = 0; i < 17; ++i) batch[i] = peer[0];
    batch[15] = peer[1]; // Terminal cert is distinct even at the maximum count.
    setup(batch, 16, host);
    expect(true, host);
    reject_input(batch, 17, host);
    reject_input(batch, SIZE_MAX, host);
    reject_input(NULL, 1, host);
    reject_input(peer, 0, host);
    batch[1] = (NfDerSlice){NULL, 1};
    reject_input(batch, 2, host);
    batch[1] = (NfDerSlice){large, 0};
    reject_input(batch, 2, host);
    batch[1].len = SIZE_MAX;
    reject_input(batch, 2, host);
    batch[1].len = sizeof(large) + 1;
    reject_input(batch, 2, host);
    // 128 KiB outer SEQUENCE with a long-form TBS length and the two trailing fields.
    const uint8_t prefix[] = {0x30,0x83,0x01,0xff,0xfb, 0x30,0x83,0x01,0xff,0xed};
    const uint8_t suffix[] = {0x30,0x03,0x06,0x01,0x2a, 0x03,0x02,0x00,0x11};
    memcpy(large, prefix, sizeof(prefix));
    memcpy(large + sizeof(large) - sizeof(suffix), suffix, sizeof(suffix));
    memcpy(large_root, large, sizeof(large));
    large_root[sizeof(large_root) - 1] ^= 1;
    for (size_t i = 0; i < 4; ++i) batch[i] = (NfDerSlice){large, sizeof(large)};
    batch[3] = (NfDerSlice){large_root, sizeof(large_root)};
    batch[4] = (NfDerSlice){large, 1};
    setup(batch, 4, host);
    expect(true, host); // Exact byte limits on input and output.
    reject_input(batch, 5, host);
    reply[4] = (Blob){NETSTACK_CERT_TYPE_DER, sizeof(system_root), system_root};
    reply_count = 5;
    expect(false, host);

    const char *names[] = {"127.0.0.1", "2001:db8::1", "xn--bcher-kva.example", "example.test."};
    for (size_t i = 0; i < sizeof(names) / sizeof(names[0]); ++i) {
        setup(peer, 1, names[i]);
        expect(true, names[i]);
    }
    const char *invalid[] = {NULL, "", " ", "api.\xc3\xa4", "a\x7f", "\r\n", "https://api.example", "a/b", "*:443",
        ".", "bad..name", "-bad.example", "bad-.example", "example.test:443", "2001:db8:::1", "[::1]", "fe80::1%1"};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); ++i) reject_input(peer, 1, invalid[i]);
    char too_long[256];
    memset(too_long, 'a', sizeof(too_long));
    too_long[255] = 0;
    reject_input(peer, 1, too_long);
    too_long[64] = 0;
    reject_input(peer, 1, too_long); // Overlong individual DNS label.
    too_long[64] = 'a';
    too_long[63] = too_long[127] = too_long[191] = too_long[253] = '.';
    too_long[254] = 0;
    setup(peer, 1, too_long);
    expect(true, too_long); // 253 DNS characters plus an absolute-name trailing dot.
}

int main(void)
{
    trust_and_output();
    root_contract();
    bounds_and_names();
    printf("TLS shim: %u cases passed; %u SDK calls, %u owned chains freed\n", cases, calls, releases);
    return 0;
}
