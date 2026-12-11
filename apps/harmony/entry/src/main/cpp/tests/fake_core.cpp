// Linked only by the host Node-API test, never by the HAP target.
#include "nf_connector.h"
#include <atomic>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
namespace {
std::atomic<uint64_t> next{1ULL << 60};
std::atomic<int> live{0}, retained{0};
std::atomic<unsigned> privilegedCalls{0};
thread_local uint64_t fixtureHandle = 0;
constexpr char fixtureId[] = "0123456789abcdef0123456789abcdef";
constexpr uint64_t maxEpoch = (uint64_t{1} << 53) - 1;

bool scope(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch, uint8_t consent) {
    ++privilegedCalls;
    // Also verifies the worker that opened the handle, not just an integer with the right bits.
    return h && h == fixtureHandle && id && idLen == sizeof(fixtureId) - 1 &&
           !std::memcmp(id, fixtureId, idLen) && epoch >= 1 && epoch <= maxEpoch && consent == 1;
}
bool bytes(const uint8_t *p, size_t n, size_t min, size_t max, uint8_t seed) {
    if (!p || n < min || n > max) return false;
    for (size_t i = 0; i < n; ++i) if (p[i] != static_cast<uint8_t>(seed + i)) return false;
    return true;
}
char *reply(const std::string &s) {
    auto *p = static_cast<char *>(std::malloc(s.size() + 1));
    if (p) { std::memcpy(p, s.c_str(), s.size() + 1); ++retained; }
    return p;
}
}
extern "C" uint64_t nf_open(const char *dir) {
    if (!std::strcmp(dir, "/invalid") || !std::strcmp(dir, "/key-fixture")) return 0;
    ++live;
    const uint64_t h = next++;
    if (!std::strcmp(dir, "/auth-fixture")) fixtureHandle = h;
    return h;
}
extern "C" uint64_t nf_open_with_proxy_key(const char *dir, const uint8_t *key, size_t keyLen) {
    if (std::strcmp(dir, "/key-fixture") || !bytes(key, keyLen, 32, 32, 0xa0)) return 0;
    return nf_open("/files");
}
extern "C" char *nf_call(uint64_t h, const char *s) {
    if (h < (1ULL << 60)) std::abort();
    if (!std::strcmp(s, "slow")) std::this_thread::sleep_for(std::chrono::milliseconds(100));
    if (!std::strcmp(s, "null")) return nullptr;
    if (!std::strcmp(s, "large")) return reply(std::string(8 * 1024 * 1024 + 1, 'x'));
    if (!std::strcmp(s, "stats")) return reply(std::to_string(live.load()) + ":" + std::to_string(retained.load()));
    if (!std::strcmp(s, "privileged-calls")) return reply(std::to_string(privilegedCalls.load()));
    return reply(std::string("call:") + s);
}
extern "C" char *nf_call_native(uint64_t h, const char *s) { if (!h) std::abort(); return reply(std::string("native:") + s); }
extern "C" void nf_free(char *s) { if (--retained < 0) std::abort(); std::free(s); }
extern "C" void nf_close(uint64_t h) { if (h < (1ULL << 60) || --live < 0) std::abort(); }

extern "C" int32_t nf_authenticate(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    const uint8_t *user, size_t userLen, const uint8_t *pass, size_t passLen, uint8_t consent) {
    if (!scope(h, id, idLen, epoch, consent)) return -2;
    if (!bytes(user, userLen, 1, 128, 0xfe) || !bytes(pass, passLen, 1, 4096, 0xf1)) return -1;
    const auto u = reinterpret_cast<uintptr_t>(user), p = reinterpret_cast<uintptr_t>(pass);
    if (u < p + passLen && p < u + userLen) return -1;
    if (epoch == 14) std::this_thread::sleep_for(std::chrono::milliseconds(100));
    return epoch == maxEpoch || epoch == 14 ? 1 : -2;
}
extern "C" int32_t nf_mfa(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    uint8_t method, const uint8_t *code, size_t n, uint8_t consent) {
    if (!scope(h, id, idLen, epoch, consent) || epoch != maxEpoch) return -2;
    if (!bytes(code, n, 1, 128, 0xf2)) return -1;
    return method == 1 ? 0 : method == 2 ? 2 : -8;
}
extern "C" int32_t nf_restore(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    const uint8_t *token, size_t n, uint8_t consent) {
    if (!scope(h, id, idLen, epoch, consent)) return -2;
    if (!bytes(token, n, 1, 16384, 0xf3)) return -1;
    if (epoch == maxEpoch) return 0;
    if (epoch <= 11) return static_cast<int32_t>(epoch) - 9; // Exercise the full native status domain.
    return epoch == 12 ? 3 : -9; // Malformed ABI results must not look like statuses.
}
extern "C" int32_t nf_cache_key(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    const uint8_t *key, size_t n, uint8_t consent) {
    if (!scope(h, id, idLen, epoch, consent) || epoch != maxEpoch) return -2;
    return bytes(key, n, 32, 32, 0xf4) ? 0 : -1;
}
extern "C" int32_t nf_session_copy(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    uint8_t *out, size_t cap, uint8_t consent) {
    if (!scope(h, id, idLen, epoch, consent)) return -2;
    if (!out || cap != 16384) return -1;
    std::memset(out, 0xac, cap); // Even dirty error/unused bytes must never be delivered.
    if (epoch == 1) return 0;
    if (epoch == 2) return -8;
    if (epoch == 3) return static_cast<int32_t>(cap) + 1;
    if (epoch != 4 && epoch != maxEpoch) return -2;
    const size_t n = epoch == 4 ? cap : 5;
    for (size_t i = 0; i < n; ++i) out[i] = static_cast<uint8_t>(0xfe + i);
    return static_cast<int32_t>(n);
}
