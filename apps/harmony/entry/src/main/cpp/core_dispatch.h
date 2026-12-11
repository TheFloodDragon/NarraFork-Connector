#pragma once

#include "nf_connector.h"
#include <array>
#include <atomic>
#include <charconv>
#include <cstdint>
#include <cstring>
#include <limits>
#include <memory>
#include <string>

namespace nfhost {
constexpr size_t kMaxRequest = 32 * 1024;
constexpr size_t kMaxReply = 8 * 1024 * 1024;
constexpr size_t kMaxDir = 4096;
// Mirrors the privileged ABI in connector-app/src/secrets.rs.
constexpr size_t kIdBytes = 32, kMaxUser = 128, kMaxPassword = 4096, kMaxCode = 128;
constexpr size_t kSessionBytes = 16384, kKeyBytes = 32;
constexpr uint64_t kMaxEpoch = (uint64_t{1} << 53) - 1;
enum class Op { Open, Call, Native, Close, Auth, Mfa, Restore, CacheKey, Session };
constexpr bool IsPrivileged(Op op) noexcept {
    return op == Op::Auth || op == Op::Mfa || op == Op::Restore || op == Op::CacheKey || op == Op::Session;
}

inline void Wipe(void *data, size_t n) noexcept {
    auto *p = static_cast<volatile uint8_t *>(data); // Writes must survive dead-store elimination.
    for (size_t i = 0; i < n; ++i) p[i] = 0;
}

// Exact-size, non-copyable ownership; wipe the entire allocation, including any unused session tail.
class SecretBytes {
    std::unique_ptr<uint8_t[]> bytes_;
    size_t size_ = 0;
public:
    SecretBytes() = default;
    SecretBytes(const SecretBytes &) = delete;
    SecretBytes &operator=(const SecretBytes &) = delete;
    ~SecretBytes() { Clear(); }
    void Clear() noexcept {
        Wipe(bytes_.get(), size_);
        bytes_.reset();
        size_ = 0;
    }
    void Allocate(size_t n) {
        Clear();
        bytes_ = std::make_unique<uint8_t[]>(n);
        size_ = n;
    }
    uint8_t *data() noexcept { return bytes_.get(); }
    size_t size() const noexcept { return size_; }
};

struct Command {
    Op op{};
    uint64_t token = 0, epoch = 0;
    uint8_t method = 0;
    int32_t code = 0;
    std::string input, result; // For privileged calls, input is only the public server ID; result is unused.
    SecretBytes argument, password, session;
    const char *error = nullptr; // Static diagnostics only, never echo input or Rust output.
};

inline uint64_t NextToken() noexcept
{
    static std::atomic<uint64_t> next{1};
    uint64_t n = next.load(std::memory_order_relaxed);
    while (n != std::numeric_limits<uint64_t>::max()) {
        if (next.compare_exchange_weak(n, n + 1, std::memory_order_relaxed)) return n;
    }
    return 0; // Never wrap and resurrect a stale token.
}
inline uint64_t ParseToken(const std::string &s) noexcept
{
    if (s.size() < 4 || s.size() > 23 || s.compare(0, 3, "nf-") != 0 || s[3] == '0') return 0;
    uint64_t token = 0;
    const auto end = s.data() + s.size();
    const auto parsed = std::from_chars(s.data() + 3, end, token);
    return parsed.ec == std::errc{} && parsed.ptr == end ? token : 0;
}

// Only one worker at a time can touch this table. A different napi_env owns a different table.
class Core {
    struct Slot { uint64_t token = 0, rust = 0; };
    std::array<Slot, 16> slots_{};

    static void RunPrivileged(uint64_t rust, Command &c) {
        const auto *id = reinterpret_cast<const uint8_t *>(c.input.data());
        const auto idLen = c.input.size();
        // Submit accepted only a primitive true. No borrowed JS pointers reach this worker.
        constexpr uint8_t consent = 1;
        auto *arg = c.argument.data();
        const auto n = c.argument.size();
        switch (c.op) {
        case Op::Auth:
            c.code = nf_authenticate(rust, id, idLen, c.epoch, arg, n, c.password.data(), c.password.size(), consent);
            break;
        case Op::Mfa: c.code = nf_mfa(rust, id, idLen, c.epoch, c.method, arg, n, consent); break;
        case Op::Restore: c.code = nf_restore(rust, id, idLen, c.epoch, arg, n, consent); break;
        case Op::CacheKey: c.code = nf_cache_key(rust, id, idLen, c.epoch, arg, n, consent); break;
        case Op::Session:
            c.session.Allocate(kSessionBytes);
            c.code = nf_session_copy(rust, id, idLen, c.epoch, c.session.data(), kSessionBytes, consent);
            if (c.code <= 0 || static_cast<size_t>(c.code) > kSessionBytes) c.error = "Session unavailable";
            return;
        default: c.error = "Invalid native operation"; return;
        }
        if (c.code < -8 || c.code > 2) c.error = "Invalid native status";
    }
public:
    Core() = default;
    Core(const Core &) = delete;
    Core &operator=(const Core &) = delete;
    void CloseAll() noexcept { for (auto &s : slots_) if (s.rust != 0) { nf_close(s.rust); s = {}; } }
    void Discard(uint64_t token) noexcept
    {
        for (auto &s : slots_) if (s.rust != 0 && s.token == token) { nf_close(s.rust); s = {}; return; }
    }
    void Run(Command &c) noexcept
    {
        try {
            if (c.op == Op::Open) {
                for (auto &s : slots_) if (s.rust == 0) {
                    c.token = NextToken();
                    if (!c.token) { c.error = "Handle space exhausted"; return; }
                    c.result = "nf-" + std::to_string(c.token); // Allocate before acquiring ownership.
                    const uint64_t raw = c.argument.size()
                        ? nf_open_with_proxy_key(c.input.c_str(), c.argument.data(), c.argument.size())
                        : nf_open(c.input.c_str());
                    if (raw == 0) { c.error = "Connector open failed"; return; }
                    s = {c.token, raw};
                    return;
                }
                c.error = "Too many open connectors";
                return;
            }
            for (auto &s : slots_) if (s.rust != 0 && s.token == c.token) {
                if (c.op == Op::Close) { nf_close(s.rust); s = {}; return; }
                if (IsPrivileged(c.op)) { RunPrivileged(s.rust, c); return; }
                if (c.op != Op::Call && c.op != Op::Native) { c.error = "Invalid native operation"; return; }
                using RustString = std::unique_ptr<char, decltype(&nf_free)>;
                RustString reply(c.op == Op::Native ? nf_call_native(s.rust, c.input.c_str()) :
                                                     nf_call(s.rust, c.input.c_str()), &nf_free);
                if (!reply) { c.error = "Connector returned no response"; return; }
                size_t n = 0;
                while (n <= kMaxReply && reply.get()[n] != '\0') ++n;
                if (n > kMaxReply) { c.error = "Connector reply exceeds limit"; return; }
                c.result.assign(reply.get(), n);
                return;
            }
            c.error = "Unknown or closed connector handle";
        } catch (...) { c.error = "Connector operation failed"; }
    }
};
} // namespace nfhost
