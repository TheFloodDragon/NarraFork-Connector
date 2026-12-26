#pragma once

#include "nf_connector.h"
#include <array>
#include <atomic>
#include <cerrno>
#include <charconv>
#include <cstdint>
#include <cstring>
#include <fcntl.h>
#include <limits>
#include <memory>
#include <mutex>
#include <string>
#include <sys/stat.h>
#include <unistd.h>

namespace nfhost {
constexpr size_t kMaxRequest = 32 * 1024;
constexpr size_t kMaxReply = 8 * 1024 * 1024;
constexpr size_t kMaxDir = 4096;
// Mirrors the privileged ABI in connector-app/src/secrets.rs and download_ffi.rs.
constexpr size_t kIdBytes = 32, kMaxUser = 128, kMaxPassword = 4096, kMaxCode = 128;
constexpr size_t kSessionBytes = 16384, kKeyBytes = 32, kMaxTarget = 8192, kMaxNarrator = 128;
constexpr uint64_t kMaxEpoch = (uint64_t{1} << 53) - 1;
constexpr uint64_t kMaxDownloadBytes = uint64_t{1} << 30;
enum class Op {
    Open, Call, Native, Close, SecureFile, CreateDownloadStage, Auth, Mfa, Restore, CacheKey, Session,
    StartupRestore, StartupAuth, CredentialsSaved, CancelAuth,
    DownloadStart, ExportMethods, ExportDownload, ReaderShareDownload,
    DownloadStatus, DownloadCancel, DownloadRelease, DownloadCommit
};
constexpr bool IsStartup(Op op) noexcept {
    return op == Op::StartupRestore || op == Op::StartupAuth;
}
constexpr bool IsPrivileged(Op op) noexcept {
    return op == Op::Auth || op == Op::Mfa || op == Op::Restore || op == Op::CacheKey || op == Op::Session ||
           IsStartup(op) || op == Op::CredentialsSaved || op == Op::CancelAuth;
}
constexpr bool IsRevocable(Op op) noexcept { return IsPrivileged(op) && op != Op::CancelAuth; }
constexpr bool IsDownloadStart(Op op) noexcept {
    return op == Op::DownloadStart || op == Op::ExportDownload || op == Op::ReaderShareDownload;
}
constexpr bool IsDownloadControl(Op op) noexcept {
    return op == Op::DownloadCancel || op == Op::DownloadRelease || op == Op::DownloadCommit;
}
constexpr bool IsDownload(Op op) noexcept {
    return IsDownloadStart(op) || op == Op::ExportMethods || op == Op::DownloadStatus || IsDownloadControl(op);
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

// Admission owns a duplicate, never the caller's numeric FD across the asynchronous queue.
class StagingFd {
    int fd_ = -1;
public:
    StagingFd() = default;
    StagingFd(const StagingFd &) = delete;
    StagingFd &operator=(const StagingFd &) = delete;
    ~StagingFd() { Clear(); }
    void Clear() noexcept {
        const int old = fd_;
        fd_ = -1;
        if (old >= 0) (void)::close(old); // Do not retry close and risk closing a reused descriptor.
    }
    void Take(int fd) noexcept { Clear(); fd_ = fd; }
    int Release() noexcept { const int out = fd_; fd_ = -1; return out; }
    bool Duplicate(int fd) noexcept {
        Clear();
        do { fd_ = ::fcntl(fd, F_DUPFD_CLOEXEC, 0); } while (fd_ < 0 && errno == EINTR);
        return fd_ >= 0;
    }
    bool IsPrivateStaging() const noexcept {
        struct stat info{};
        const int flags = ::fcntl(fd_, F_GETFL);
        return ::fstat(fd_, &info) == 0 && S_ISREG(info.st_mode) && info.st_size == 0 && info.st_nlink == 0 &&
               info.st_uid == ::geteuid() && (info.st_mode & 0077) == 0 && flags >= 0 &&
               (flags & O_ACCMODE) != O_RDONLY;
    }
    int get() const noexcept { return fd_; }
};

struct Command {
    Op op{};
    uint64_t token = 0, epoch = 0, attempt = 0, fence = 0, download = 0, limit = 0, share = 0;
    uint8_t method = 0, selection = 0, hasUsername = 0, hasPassword = 0;
    int32_t code = 0;
    // Privileged input/profile/narrator contain only public scope IDs. A download target lives in argument.
    std::string input, profile, narrator, result;
    SecretBytes argument, password, sealing, session;
    StagingFd staging;
    const char *error = nullptr; // Static diagnostics only, never echo input or Rust output.
    std::atomic<bool> revoked{false};
    bool ApplyRevocation() noexcept {
        if (!IsRevocable(op) || !revoked.load(std::memory_order_acquire)) return false;
        code = -2;
        if (op == Op::Session) { session.Clear(); error = "Session unavailable"; }
        return true;
    }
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
inline uint64_t ParseTypedToken(const std::string &s, const char *prefix) noexcept
{
    if (s.size() < 4 || s.size() > 23 || s.compare(0, 3, prefix) != 0 || s[3] == '0') return 0;
    uint64_t token = 0;
    const auto end = s.data() + s.size();
    const auto parsed = std::from_chars(s.data() + 3, end, token);
    return parsed.ec == std::errc{} && parsed.ptr == end ? token : 0;
}
inline uint64_t ParseToken(const std::string &s) noexcept { return ParseTypedToken(s, "nf-"); }
inline uint64_t ParseDownloadToken(const std::string &s) noexcept { return ParseTypedToken(s, "dj-"); }

// Network/secret work is serialized; only local fence capture, pure revocation and shutdown may overlap.
// Never hold this table lock across a Rust call. Rust resolves each opaque handle to a scoped Arc.
class Core {
    struct Slot { uint64_t token = 0, rust = 0; };
    std::array<Slot, 16> slots_{};
    std::mutex slotsMutex_;
    bool closing_ = false;
    uint64_t Lookup(uint64_t token) noexcept {
        std::lock_guard<std::mutex> guard(slotsMutex_);
        for (const auto &slot : slots_) if (slot.token == token) return slot.rust;
        return 0;
    }
    void Open(Command &c) {
        size_t index = slots_.size();
        {
            std::lock_guard<std::mutex> guard(slotsMutex_);
            if (closing_) { c.error = "Connector unavailable"; return; }
            for (size_t i = 0; i < slots_.size(); ++i) if (!slots_[i].rust) { index = i; break; }
        }
        if (index == slots_.size()) { c.error = "Too many open connectors"; return; }
        c.token = NextToken();
        if (!c.token) { c.error = "Handle space exhausted"; return; }
        c.result = "nf-" + std::to_string(c.token); // Allocate before acquiring ownership.
        const uint64_t raw = c.argument.size()
            ? nf_open_with_proxy_key(c.input.c_str(), c.argument.data(), c.argument.size()) : nf_open(c.input.c_str());
        if (!raw) { c.error = "Connector open failed"; return; }
        {
            std::lock_guard<std::mutex> guard(slotsMutex_);
            if (!closing_) { slots_[index] = {c.token, raw}; return; }
        }
        nf_close(raw); // Shutdown won while nf_open was in flight; never publish/resurrect it.
        c.error = "Connector unavailable";
    }

    static int32_t SecureFile(int fd) noexcept {
        struct stat info{};
        const auto eligible = [&] {
            return ::fstat(fd, &info) == 0 && S_ISREG(info.st_mode) && info.st_size == 0 &&
                   info.st_nlink == 1 && info.st_uid == ::geteuid();
        };
        // The trusted host creates an empty file in its private random directory before this call.
        // Do not follow a path, truncate/read/write content, or chmod a multiply linked/shared file.
        if (!eligible() || ::fchmod(fd, 0600) != 0 || !eligible() || (info.st_mode & 07777) != 0600) return -1;
        return 0;
    }
    static void CreateDownloadStage(Command &c) noexcept {
        StagingFd directory;
        directory.Take(::open(c.input.c_str(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC));
        struct stat info{};
        const auto privateDirectory = [&] {
            return ::fstat(directory.get(), &info) == 0 && S_ISDIR(info.st_mode) && info.st_uid == ::geteuid();
        };
        if (directory.get() < 0 || !privateDirectory() || ::fchmod(directory.get(), 0700) != 0 ||
            !privateDirectory() || (info.st_mode & 07777) != 0700) {
            c.error = "Private staging unavailable";
            return;
        }
        // The native caller made a fresh random directory in its private cache; never accept a page path.
        constexpr const char *name = "stage";
        c.staging.Take(::openat(directory.get(), name, O_CREAT | O_EXCL | O_RDWR | O_NOFOLLOW | O_CLOEXEC, 0600));
        if (c.staging.get() < 0) { c.error = "Private staging unavailable"; return; }
        const bool secured = SecureFile(c.staging.get()) == 0;
        const bool unlinked = ::unlinkat(directory.get(), name, 0) == 0;
        if (!secured || !unlinked || !c.staging.IsPrivateStaging()) {
            c.error = "Private staging unavailable";
            return;
        }
        c.code = c.staging.get(); // Owned until JS successfully accepts this descriptor.
    }
    static void CopyReply(char *raw, Command &c) {
        using RustString = std::unique_ptr<char, decltype(&nf_free)>;
        RustString reply(raw, &nf_free);
        if (!reply) { c.error = "Connector returned no response"; return; }
        size_t n = 0;
        while (n <= kMaxReply && reply.get()[n] != '\0') ++n;
        if (n > kMaxReply) { c.error = "Connector reply exceeds limit"; return; }
        c.result.assign(reply.get(), n);
    }
    static void RunPrivileged(uint64_t rust, Command &c) {
    if (c.ApplyRevocation()) return;
        const auto *id = reinterpret_cast<const uint8_t *>(c.input.data());
        const auto idLen = c.input.size();
        // Interactive calls accepted only a primitive true. Startup uses the core's one-shot grant instead.
        constexpr uint8_t consent = 1;
        auto *arg = c.argument.data();
        const auto n = c.argument.size();
        switch (c.op) {
        case Op::Auth:
            c.code = c.fence ? nf_authenticate_guarded(rust, id, idLen, c.epoch, c.fence,
                                                     arg, n, c.password.data(), c.password.size(), consent) : -2;
            break;
        case Op::Mfa: c.code = nf_mfa(rust, id, idLen, c.epoch, c.method, arg, n, consent); break;
        case Op::Restore:
            c.code = c.fence ? nf_restore_guarded(rust, id, idLen, c.epoch, c.fence, arg, n, consent) : -2;
            break;
        case Op::CacheKey: c.code = nf_cache_key(rust, id, idLen, c.epoch, arg, n, consent); break;
        case Op::StartupRestore:
            c.code = nf_startup_restore(rust, id, idLen, c.epoch, c.attempt, arg, n);
            break;
        case Op::StartupAuth:
            c.code = nf_startup_authenticate(rust, id, idLen, c.epoch, c.attempt,
                                            arg, n, c.password.data(), c.password.size());
            break;
        case Op::CredentialsSaved:
            c.code = nf_credentials_saved(rust, id, idLen, c.epoch, c.hasUsername, c.hasPassword, consent);
            break;
        case Op::CancelAuth: c.code = nf_cancel_auth(rust, id, idLen, c.epoch); break;
        case Op::Session:
            c.session.Allocate(kSessionBytes);
            c.code = nf_session_copy(rust, id, idLen, c.epoch, c.session.data(), kSessionBytes, consent);
            if (c.code <= 0 || static_cast<size_t>(c.code) > kSessionBytes) c.error = "Session unavailable";
            return;
        default: c.error = "Invalid native operation"; return;
        }
        const int32_t max = c.op == Op::StartupRestore ? 3 :
            (c.op == Op::CredentialsSaved || c.op == Op::CancelAuth) ? 0 : 2;
        if (c.code < -8 || c.code > max) c.error = "Invalid native status";
    }
    static void RunDownload(uint64_t rust, Command &c) {
        const auto *id = reinterpret_cast<const uint8_t *>(c.input.data());
        const auto *profile = reinterpret_cast<const uint8_t *>(c.profile.data());
        if (c.op == Op::ExportMethods) {
            CopyReply(nf_export_methods(rust, id, c.input.size(), c.epoch, profile, c.profile.size(), 1), c);
            return;
        }
        if (IsDownloadStart(c.op)) {
            switch (c.op) {
            case Op::DownloadStart:
                c.download = nf_download_start(rust, id, c.input.size(), c.epoch, profile, c.profile.size(),
                                               c.argument.data(), c.argument.size(), c.staging.get(), c.limit, 1);
                break;
            case Op::ExportDownload:
                c.download = nf_export_download(rust, id, c.input.size(), c.epoch, profile, c.profile.size(),
                                                c.selection, c.method, c.password.data(), c.password.size(),
                                                c.argument.data(), c.argument.size(), c.sealing.data(), c.sealing.size(),
                                                c.staging.get(), c.limit, 1);
                break;
            case Op::ReaderShareDownload:
                c.download = nf_reader_share_download(rust, id, c.input.size(), c.epoch, profile, c.profile.size(),
                    reinterpret_cast<const uint8_t *>(c.narrator.data()), c.narrator.size(), c.share,
                    c.staging.get(), c.limit, 1);
                break;
            default: break;
            }
            if (!c.download) { c.error = "Download unavailable"; return; }
            try {
                // This is a core job ID, never a pointer or a JS number. Operations always resolve its owner first.
                c.result = "dj-" + std::to_string(c.download);
            } catch (...) {
                (void)nf_download_cancel(rust, c.download);
                (void)nf_download_release(rust, c.download);
                c.download = 0;
                throw;
            }
            return;
        }
        if (c.op == Op::DownloadStatus) { CopyReply(nf_download_status(rust, c.download), c); return; }
        switch (c.op) {
        case Op::DownloadCancel: c.code = nf_download_cancel(rust, c.download); break;
        case Op::DownloadRelease: c.code = nf_download_release(rust, c.download); break;
        case Op::DownloadCommit: c.code = nf_download_commit(rust, c.download); break;
        default: c.error = "Invalid download operation"; return;
        }
        if (c.code != 0 && c.code != -1) c.error = "Invalid download status";
    }
public:
    Core() = default;
    Core(const Core &) = delete;
    Core &operator=(const Core &) = delete;
    void CaptureFence(Command &c) noexcept {
        const auto rust = Lookup(c.token);
        if (!rust) { c.error = "Unknown or closed connector handle"; return; }
        c.fence = nf_auth_fence(rust, reinterpret_cast<const uint8_t *>(c.input.data()), c.input.size(), c.epoch);
        if (c.fence > kMaxEpoch) c.error = "Invalid native fence";
        // Zero fails closed as stale without dispatching any credential operation.
    }
    void CloseAll() noexcept {
        std::array<uint64_t, 16> closing{};
        {
            std::lock_guard<std::mutex> guard(slotsMutex_);
            closing_ = true;
            for (size_t i = 0; i < slots_.size(); ++i) { closing[i] = slots_[i].rust; slots_[i] = {}; }
        }
        for (const auto rust : closing) if (rust) nf_close(rust);
    }
    bool Discard(uint64_t token) noexcept {
        uint64_t rust = 0;
        {
            std::lock_guard<std::mutex> guard(slotsMutex_);
            for (auto &slot : slots_) if (slot.token == token) { rust = slot.rust; slot = {}; break; }
        }
        if (rust) nf_close(rust);
        return rust != 0;
    }
    void DiscardDownload(uint64_t token, uint64_t job) noexcept {
        if (const auto rust = Lookup(token)) {
            (void)nf_download_cancel(rust, job);
            (void)nf_download_release(rust, job);
        }
    }
    void Run(Command &c) noexcept {
        try {
            if (c.op == Op::SecureFile) { c.code = SecureFile(c.staging.get()); return; }
            if (c.op == Op::CreateDownloadStage) { CreateDownloadStage(c); return; }
            if (c.op == Op::Open) { Open(c); return; }
            if (c.op == Op::Close) {
                if (!Discard(c.token)) c.error = "Unknown or closed connector handle";
                return;
            }
            const auto rust = Lookup(c.token);
            if (!rust) { c.error = "Unknown or closed connector handle"; return; }
            if (IsPrivileged(c.op)) { RunPrivileged(rust, c); c.ApplyRevocation(); return; }
            if (IsDownload(c.op)) { RunDownload(rust, c); return; }
            if (c.op != Op::Call && c.op != Op::Native) { c.error = "Invalid native operation"; return; }
            CopyReply(c.op == Op::Native ? nf_call_native(rust, c.input.c_str()) : nf_call(rust, c.input.c_str()), c);
        } catch (...) { c.error = "Connector operation failed"; }
    }
};
} // namespace nfhost
