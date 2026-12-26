// Linked only by the host Node-API test, never by the HAP target. Synthetic data; no network.
#include "nf_connector.h"
#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <limits>
#include <memory>
#include <mutex>
#include <string>
#include <sys/stat.h>
#include <thread>
#include <unistd.h>
#include <unordered_map>
#include <unordered_set>
namespace {
std::atomic<uint64_t> next{1ULL << 60}, nextDownload{std::numeric_limits<uint64_t>::max()};
std::atomic<int> live{0}, retained{0}, downloadJobs{0};
std::atomic<unsigned> privilegedCalls{0}, downloadCalls{0}, proofCalls{0}, fenceCaptures{0};
std::mutex registryMutex;
std::unordered_set<uint64_t> owners, downloadOwners;
struct Auth {
    std::mutex mutex;
    std::condition_variable changed;
    std::atomic<bool> closed{false};
    const std::thread::id worker = std::this_thread::get_id();
    uint64_t fence = 1;
    std::unordered_set<uint64_t> fallback;
    int race = 0;
    std::string marker;
};
std::unordered_map<uint64_t, std::shared_ptr<Auth>> authOwners;
constexpr char fixtureId[] = "0123456789abcdef0123456789abcdef";
constexpr char fixtureProfile[] = "fedcba9876543210fedcba9876543210";
constexpr char fixtureTarget[] = "https://fixture.invalid/nf/api/shares/file?token=synthetic-download-capability";
constexpr char fixturePayload[] = "synthetic-staged-by-core\n";
constexpr uint64_t maxEpoch = (uint64_t{1} << 53) - 1;
std::shared_ptr<Auth> auth(uint64_t h) {
    std::lock_guard<std::mutex> guard(registryMutex);
    const auto found = authOwners.find(h);
    return found == authOwners.end() ? nullptr : found->second;
}
bool parameters(const uint8_t *id, size_t idLen, uint64_t epoch, uint8_t consent) {
    return id && idLen == sizeof(fixtureId) - 1 && !std::memcmp(id, fixtureId, idLen) &&
           epoch >= 1 && epoch <= maxEpoch && consent == 1;
}
bool scope(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch, uint8_t consent) {
    ++privilegedCalls;
    const auto state = auth(h);
    return state && !state->closed && state->worker == std::this_thread::get_id() && parameters(id, idLen, epoch, consent);
}
bool bytes(const uint8_t *p, size_t n, size_t min, size_t max, uint8_t seed) {
    if (!p || n < min || n > max) return false;
    for (size_t i = 0; i < n; ++i) if (p[i] != static_cast<uint8_t>(seed + i)) return false;
    return true;
}
bool separate(const uint8_t *a, size_t an, const uint8_t *b, size_t bn) {
    const auto x = reinterpret_cast<uintptr_t>(a), y = reinterpret_cast<uintptr_t>(b);
    return !an || !bn || x + an <= y || y + bn <= x;
}
char *reply(const std::string &s) {
    auto *p = static_cast<char *>(std::malloc(s.size() + 1));
    if (p) { std::memcpy(p, s.c_str(), s.size() + 1); ++retained; }
    return p;
}
struct Download {
    uint64_t owner = 0, epoch = 0;
    int fd = -1;
    size_t size = 0;
    std::string state;
    std::mutex mutex;
    Download() { ++downloadJobs; }
    ~Download() { if (fd >= 0) (void)::close(fd); --downloadJobs; }
};
std::unordered_map<uint64_t, std::shared_ptr<Download>> downloads;
bool downloadScope(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
                   const uint8_t *profile, size_t profileLen, uint8_t consent) {
    ++downloadCalls;
    std::lock_guard<std::mutex> guard(registryMutex);
    return downloadOwners.count(h) && id && idLen == sizeof(fixtureId) - 1 && !std::memcmp(id, fixtureId, idLen) &&
           epoch >= 1 && epoch <= maxEpoch && profile && profileLen == sizeof(fixtureProfile) - 1 &&
           !std::memcmp(profile, fixtureProfile, profileLen) && consent == 1;
}
uint64_t startDownload(uint64_t h, uint64_t epoch, int32_t fd, uint64_t limit) {
    struct stat info{};
    const int descriptorFlags = ::fcntl(fd, F_GETFD), flags = ::fcntl(fd, F_GETFL);
    if (!limit || limit > (uint64_t{1} << 30) || fd < 0 || descriptorFlags < 0 || !(descriptorFlags & FD_CLOEXEC) ||
        flags < 0 || (flags & O_ACCMODE) == O_RDONLY || ::fstat(fd, &info) != 0 || !S_ISREG(info.st_mode) ||
        info.st_size != 0 || info.st_nlink != 0 || info.st_uid != ::geteuid() || (info.st_mode & 0077)) return 0;
    if (epoch == 1) return 0;
    auto job = std::make_shared<Download>();
    job->owner = h; job->epoch = epoch; job->state = epoch == 6 ? "receiving" : "ready";
    job->fd = ::fcntl(fd, F_DUPFD_CLOEXEC, 0); // A second independent ownership, just like the Rust ABI.
    if (job->fd < 0) return 0;
    job->size = std::min<uint64_t>(sizeof(fixturePayload) - 1, limit);
    if (::pwrite(job->fd, fixturePayload, job->size, 0) != static_cast<ssize_t>(job->size)) return 0;
    const auto id = nextDownload.fetch_sub(1);
    std::lock_guard<std::mutex> guard(registryMutex);
    if (!downloadOwners.count(h)) return 0; // Concurrent shutdown cannot resurrect a completed start.
    downloads.emplace(id, std::move(job));
    return id;
    }
    std::shared_ptr<Download> download(uint64_t h, uint64_t id) {
    std::lock_guard<std::mutex> guard(registryMutex);
    const auto found = downloads.find(id);
    return found != downloads.end() && found->second->owner == h ? found->second : nullptr;
    }
int32_t malformedAction(const Download &job) {
    return job.epoch == 4 ? 1 : job.epoch == 5 ? -2 : 0;
}
bool raceWait(const std::shared_ptr<Auth> &state, uint64_t generation, const std::string &marker) {
    const int fd = ::open(marker.c_str(), O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    if (fd < 0) return false;
    const bool marked = ::write(fd, "1", 1) == 1;
    (void)::close(fd);
    if (!marked) return false;
    std::unique_lock<std::mutex> guard(state->mutex);
    return state->changed.wait_for(guard, std::chrono::seconds(5), [&] {
        return state->closed || state->fence != generation;
    });
}
template<class Call> int32_t guarded(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
                                   uint64_t expected, uint8_t consent, Call call) {
    if (!scope(h, id, idLen, epoch, consent)) return -2;
    const auto state = auth(h);
    if (!state) return -2;
    int race;
    std::string marker;
    {
        std::lock_guard<std::mutex> guard(state->mutex);
        race = state->race; marker = state->marker; state->race = 0;
    }
    if (race == 1 && !raceWait(state, expected, marker)) return -3; // Called but not yet admitted to the core.
    uint64_t generation;
    {
        std::lock_guard<std::mutex> guard(state->mutex);
        if (state->closed || !expected || state->fence != expected) return -2;
        generation = ++state->fence;
    }
    const int32_t result = call();
    if (race == 2 && !raceWait(state, generation, marker)) return -3; // Proof is ready; binding must still be fenced.
    std::lock_guard<std::mutex> guard(state->mutex);
    return !state->closed && state->fence == generation ? result : -2;
}
}
extern "C" uint64_t nf_open(const char *dir) {
    if (!std::strcmp(dir, "/invalid") || !std::strcmp(dir, "/key-fixture")) return 0;
    ++live;
    const uint64_t h = next++;
    std::lock_guard<std::mutex> guard(registryMutex);
    owners.insert(h);
    if (!std::strcmp(dir, "/auth-fixture")) authOwners.emplace(h, std::make_shared<Auth>());
    if (!std::strcmp(dir, "/download-fixture")) downloadOwners.insert(h);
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
    if (!std::strcmp(s, "download-calls")) return reply(std::to_string(downloadCalls.load()));
    if (!std::strcmp(s, "download-jobs")) return reply(std::to_string(downloadJobs.load()));
    if (!std::strcmp(s, "proof-calls")) return reply(std::to_string(proofCalls.load()));
    if (!std::strcmp(s, "fence-captures")) return reply(std::to_string(fenceCaptures.load()));
    constexpr char entry[] = "race-entry:", bind[] = "race-bind:";
    const int race = !std::strncmp(s, entry, sizeof(entry) - 1) ? 1 :
                     !std::strncmp(s, bind, sizeof(bind) - 1) ? 2 : 0;
    if (race) {
        const auto state = auth(h);
        if (!state) return reply("unavailable");
        std::lock_guard<std::mutex> guard(state->mutex);
        state->race = race;
        state->marker.assign(s + (race == 1 ? sizeof(entry) - 1 : sizeof(bind) - 1));
        return reply("armed");
    }
    constexpr char mark[] = "mark:";
    if (!std::strncmp(s, mark, sizeof(mark) - 1)) {
        const int fd = ::open(s + sizeof(mark) - 1, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
        if (fd < 0) return reply("unavailable");
        (void)::write(fd, "1", 1); (void)::close(fd);
        return reply("marked");
    }
    return reply(std::string("call:") + s);
}
extern "C" char *nf_call_native(uint64_t h, const char *s) { if (!h) std::abort(); return reply(std::string("native:") + s); }
extern "C" void nf_free(char *s) { if (--retained < 0) std::abort(); std::free(s); }
extern "C" void nf_close(uint64_t h) {
    std::shared_ptr<Auth> state;
    {
        std::lock_guard<std::mutex> guard(registryMutex);
        if (!owners.erase(h)) return;
        if (--live < 0) std::abort();
        const auto found = authOwners.find(h);
        if (found != authOwners.end()) { state = found->second; authOwners.erase(found); }
        for (auto it = downloads.begin(); it != downloads.end();) {
            if (it->second->owner == h) it = downloads.erase(it); else ++it;
        }
        downloadOwners.erase(h);
    }
    if (state) {
        { std::lock_guard<std::mutex> guard(state->mutex); state->closed = true; ++state->fence; state->fallback.clear(); }
        state->changed.notify_all();
    }
}

extern "C" int32_t nf_authenticate(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    const uint8_t *user, size_t userLen, const uint8_t *pass, size_t passLen, uint8_t consent) {
    if (!scope(h, id, idLen, epoch, consent)) return -2;
    if (!bytes(user, userLen, 1, 128, 0xfe) || !bytes(pass, passLen, 1, 4096, 0xf1)) return -1;
    if (!separate(user, userLen, pass, passLen)) return -1;
    ++proofCalls;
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
    ++proofCalls;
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
extern "C" int32_t nf_startup_restore(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    uint64_t attempt, const uint8_t *token, size_t n) {
    if (!scope(h, id, idLen, epoch, 1)) return -2;
    if (!attempt || attempt > maxEpoch || (n ? !bytes(token, n, 1, 16384, 0xf3) : token != nullptr)) return -1;
    if (epoch == maxEpoch) {
        if (!n) {
            const auto state = auth(h);
            if (!state) return -2;
            std::lock_guard<std::mutex> guard(state->mutex);
            if (state->closed) return -2;
            state->fallback.insert(attempt); return 3;
        }
        return 0;
    }
    if (epoch <= 12) return static_cast<int32_t>(epoch) - 9;
    return epoch == 13 ? 4 : -9;
}
extern "C" int32_t nf_startup_authenticate(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    uint64_t attempt, const uint8_t *user, size_t userLen, const uint8_t *pass, size_t passLen) {
    if (!scope(h, id, idLen, epoch, 1)) return -2;
    if (!attempt || attempt > maxEpoch || !bytes(user, userLen, 1, 128, 0xfe) ||
        !bytes(pass, passLen, 1, 4096, 0xf1) || !separate(user, userLen, pass, passLen)) return -1;
    const auto state = auth(h);
    if (!state) return -2;
    { std::lock_guard<std::mutex> guard(state->mutex); if (state->closed || !state->fallback.erase(attempt)) return -2; }
    if (attempt == maxEpoch) return 0;
    if (attempt <= 11) return static_cast<int32_t>(attempt) - 9;
    return attempt == 12 ? 3 : -9;
}
extern "C" int32_t nf_credentials_saved(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    uint8_t user, uint8_t pass, uint8_t consent) {
    if (!scope(h, id, idLen, epoch, consent)) return -2;
    if (user > 1 || pass > 1 || user != pass) return -1;
    if (epoch == maxEpoch) return 0;
    if (epoch <= 9) return static_cast<int32_t>(epoch) - 9;
    return epoch == 10 ? 1 : -9;
}
extern "C" int32_t nf_cancel_auth(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch) {
    ++privilegedCalls;
    const auto state = auth(h);
    if (!state || state->closed || !parameters(id, idLen, epoch, 1)) return -2;
    { std::lock_guard<std::mutex> guard(state->mutex); ++state->fence; state->fallback.clear(); }
    state->changed.notify_all();
    if (epoch == maxEpoch) return 0;
    if (epoch <= 9) return static_cast<int32_t>(epoch) - 9;
    return epoch == 10 ? 1 : -9;
}
extern "C" uint64_t nf_auth_fence(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch) {
    ++fenceCaptures;
    const auto state = auth(h);
    if (!state || state->closed || !parameters(id, idLen, epoch, 1)) return 0;
    if (state->worker == std::this_thread::get_id()) std::abort(); // Must be captured at N-API admission, not the worker.
    if (epoch == 100) return 0;
    if (epoch == 101) return maxEpoch + 1;
    std::lock_guard<std::mutex> guard(state->mutex);
    return state->fence;
}
extern "C" int32_t nf_authenticate_guarded(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    uint64_t expected, const uint8_t *user, size_t userLen, const uint8_t *pass, size_t passLen, uint8_t consent) {
    return guarded(h, id, idLen, epoch, expected, consent, [&] {
        return nf_authenticate(h, id, idLen, epoch, user, userLen, pass, passLen, consent);
    });
}
extern "C" int32_t nf_restore_guarded(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    uint64_t expected, const uint8_t *token, size_t n, uint8_t consent) {
    return guarded(h, id, idLen, epoch, expected, consent, [&] { return nf_restore(h, id, idLen, epoch, token, n, consent); });
}

extern "C" uint64_t nf_download_start(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    const uint8_t *profile, size_t profileLen, const uint8_t *target, size_t targetLen,
    int32_t fd, uint64_t limit, uint8_t consent) {
    if (!downloadScope(h, id, idLen, epoch, profile, profileLen, consent) || !target ||
        targetLen != sizeof(fixtureTarget) - 1 || std::memcmp(target, fixtureTarget, targetLen)) return 0;
    return startDownload(h, epoch, fd, limit);
}
extern "C" char *nf_download_status(uint64_t h, uint64_t id) {
    ++downloadCalls;
    const auto job = download(h, id);
    if (!job) return reply("{\"ok\":false,\"error\":\"unknownDownload\"}");
    std::lock_guard<std::mutex> guard(job->mutex);
    if (job->epoch == 2) return nullptr;
    if (job->epoch == 3) return reply(std::string(8 * 1024 * 1024 + 1, 'x'));
    return reply("{\"ok\":true,\"data\":{\"id\":" + std::to_string(id) + ",\"serverId\":\"" + fixtureId +
        "\",\"authEpoch\":" + std::to_string(job->epoch) + ",\"profile\":\"" + fixtureProfile +
        "\",\"state\":\"" + job->state + "\",\"filename\":\"download.bin\",\"received\":" + std::to_string(job->size) +
        ",\"total\":" + std::to_string(job->size) + ",\"errorCode\":" +
        (job->state == "cancelled" ? "\"downloadCancelled\"" : "null") + "}}");
}
extern "C" int32_t nf_download_cancel(uint64_t h, uint64_t id) {
    ++downloadCalls;
    const auto job = download(h, id);
    if (!job) return -1;
    std::lock_guard<std::mutex> guard(job->mutex);
    if (const auto malformed = malformedAction(*job)) return malformed;
    if (job->state != "completed") job->state = "cancelled";
    return 0;
}
extern "C" int32_t nf_download_release(uint64_t h, uint64_t id) {
    ++downloadCalls;
    const auto job = download(h, id);
    if (!job) return -1;
    if (const auto malformed = malformedAction(*job)) return malformed;
    std::lock_guard<std::mutex> guard(registryMutex);
    downloads.erase(id);
    return 0;
}
extern "C" int32_t nf_download_commit(uint64_t h, uint64_t id) {
    ++downloadCalls;
    const auto job = download(h, id);
    if (!job) return -1;
    std::lock_guard<std::mutex> guard(job->mutex);
    if (const auto malformed = malformedAction(*job)) return malformed;
    if (job->state != "ready") return -1;
    job->state = "completed";
    return 0;
}
extern "C" char *nf_export_methods(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    const uint8_t *profile, size_t profileLen, uint8_t consent) {
    if (!downloadScope(h, id, idLen, epoch, profile, profileLen, consent))
        return reply("{\"ok\":false,\"error\":\"exportScopeExpired\"}");
    if (epoch == 2) return nullptr;
    if (epoch == 3) return reply(std::string(8 * 1024 * 1024 + 1, 'x'));
    return reply("{\"ok\":true,\"data\":{\"totp\":true,\"backupCode\":true,\"passkey\":false}}");
}
extern "C" uint64_t nf_export_download(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    const uint8_t *profile, size_t profileLen, uint8_t selection, uint8_t method,
    const uint8_t *pass, size_t passLen, const uint8_t *code, size_t codeLen,
    const uint8_t *phrase, size_t phraseLen, int32_t fd, uint64_t limit, uint8_t consent) {
    if (!downloadScope(h, id, idLen, epoch, profile, profileLen, consent) || !selection || selection > 7) return 0;
    if (selection & 4) {
        if ((method != 1 && method != 2) || !bytes(pass, passLen, 1, 4096, 0xf1) ||
            !bytes(code, codeLen, 1, 128, 0xf2) || !bytes(phrase, phraseLen, 1, 4096, 0xf5) ||
            !separate(pass, passLen, code, codeLen) || !separate(pass, passLen, phrase, phraseLen) ||
            !separate(code, codeLen, phrase, phraseLen)) return 0;
    } else if (method || passLen || codeLen || phraseLen || pass || code || phrase) return 0;
    return startDownload(h, epoch, fd, limit);
}
extern "C" uint64_t nf_reader_share_download(uint64_t h, const uint8_t *id, size_t idLen, uint64_t epoch,
    const uint8_t *profile, size_t profileLen, const uint8_t *narrator, size_t narratorLen,
    uint64_t share, int32_t fd, uint64_t limit, uint8_t consent) {
    constexpr char expected[] = "narrator-fixture";
    if (!downloadScope(h, id, idLen, epoch, profile, profileLen, consent) || !narrator ||
        narratorLen != sizeof(expected) - 1 || std::memcmp(narrator, expected, narratorLen) || share != maxEpoch) return 0;
    return startDownload(h, epoch, fd, limit);
}
