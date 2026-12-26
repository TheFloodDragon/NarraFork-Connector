#include "core_dispatch.h"
#ifdef NF_HOST_NODE_TEST
#include <node_api.h>
#else
#include <napi/native_api.h>
#endif
#include <uv.h>
#include <algorithm>
#include <cmath>
#include <condition_variable>
#include <mutex>
#include <thread>

namespace {
using namespace nfhost;
constexpr size_t kMaxJobs = 64, kMaxRevocations = 32, kMaxQueuedBytes = 8 * 1024 * 1024;
struct Job : Command {
    napi_deferred promise = nullptr; // Only the JS loop dereferences this.
    size_t charge = 0; // Fixed at admission, even after the worker erases the secret inputs.
    bool discard = false;
    Job *next = nullptr;
};
struct Queue {
    Job *first = nullptr, *last = nullptr;
    void Push(Job *j) noexcept { j->next = nullptr; if (last) last->next = j; else first = j; last = j; }
    Job *Pop() noexcept {
        Job *j = first;
        if (j) { first = j->next; j->next = nullptr; if (!first) last = nullptr; }
        return j;
    }
    void Clear() noexcept { while (Job *j = Pop()) delete j; }
};
struct Host {
    napi_env env{};
    uv_async_t wake{};
    napi_async_cleanup_hook_handle cleanup{};
    std::thread worker, revoker;
    std::mutex mutex;
    std::condition_variable changed, revocationChanged;
    Queue todo, revocations, done;
    Job *active = nullptr; // Borrowed only under mutex; scope fields are immutable after admission.
    size_t revoking = 0;
    bool stop = false, exited = false, revokerExited = false; // Protected by mutex.
    bool closing = false; // Loop-thread only, as are these counters.
    size_t outstanding = 0, controls = 0, bytes = 0;
    Core core; // Its handle table supports short synchronized snapshots, never locked across IO.
    ~Host() { todo.Clear(); revocations.Clear(); done.Clear(); }
};

void Work(Host *h) noexcept
{
    for (;;) {
        Job *job;
        {
            std::unique_lock<std::mutex> lk(h->mutex);
            h->changed.wait(lk, [&] { return h->stop || (h->todo.first && h->revoking == 0); });
            if (h->stop) break;
            job = h->todo.Pop();
            if (IsRevocable(job->op)) h->active = job;
        }
        if (job->discard) {
            if (IsDownloadStart(job->op)) h->core.DiscardDownload(job->token, job->download);
            else h->core.Discard(job->token);
            delete job;
            continue;
        }
        h->core.Run(*job);
        job->argument.Clear();
        job->password.Clear();
        job->sealing.Clear();
        if (job->op != Op::CreateDownloadStage) job->staging.Clear(); // Otherwise JS must first accept the owned FD.
        if (job->error) job->session.Clear();
        {
            std::lock_guard<std::mutex> lk(h->mutex);
            h->active = nullptr;
            if (!h->stop) { h->done.Push(job); job = nullptr; }
        }
        delete job; // A call that completed during shutdown cannot publish a session.
        uv_async_send(&h->wake); // Valid until both threads exit and are joined.
    }
    h->core.CloseAll();
    { std::lock_guard<std::mutex> lk(h->mutex); h->exited = true; }
    uv_async_send(&h->wake);
}
void Revoke(Host *h) noexcept
{
    for (;;) {
        Job *job;
        {
            std::unique_lock<std::mutex> lk(h->mutex);
            h->revocationChanged.wait(lk, [&] { return h->stop || h->revocations.first; });
            if (h->stop) break;
            job = h->revocations.Pop();
        }
        h->core.Run(*job); // Only CancelAuth; no secrets, grant or network request on this lane.
        {
            std::lock_guard<std::mutex> lk(h->mutex);
            --h->revoking;
            if (!h->stop && job->promise) { h->done.Push(job); job = nullptr; }
        }
        delete job;
        h->changed.notify_all();
        uv_async_send(&h->wake);
    }
    // Do not wait behind an in-flight login to close its Engine/fence. Rust's handle table owns Arcs.
    h->core.CloseAll();
    { std::lock_guard<std::mutex> lk(h->mutex); h->revokerExited = true; }
    uv_async_send(&h->wake);
}

void Reject(napi_env env, napi_deferred promise, const char *message) noexcept
{
    napi_value reason = nullptr, text = nullptr;
    bool pending = false;
    if (napi_is_exception_pending(env, &pending) == napi_ok && pending)
        (void)napi_get_and_clear_last_exception(env, &reason);
    if (!reason && napi_create_string_utf8(env, message, NAPI_AUTO_LENGTH, &text) == napi_ok)
        (void)napi_create_error(env, nullptr, text, &reason);
    if (!reason && napi_get_undefined(env, &reason) != napi_ok) return;
    (void)napi_reject_deferred(env, promise, reason);
}
void Invalidate(Host *h, const Job &request, bool all) noexcept
{
    const auto invalidate = [&](Job *job) {
        if (job && IsRevocable(job->op) && job->token == request.token &&
            (all || (job->epoch == request.epoch && job->input == request.input)))
            job->revoked.store(true, std::memory_order_release);
    };
    for (auto *job = h->todo.first; job; job = job->next) invalidate(job);
    for (auto *job = h->done.first; job; job = job->next) invalidate(job);
    invalidate(h->active);
}
void Enqueue(Host *h, Job *j, Job *closeRevoke = nullptr) noexcept
{
    bool narrow = false;
    {
        std::lock_guard<std::mutex> lk(h->mutex);
        if (j->op == Op::CancelAuth) {
            Invalidate(h, *j, false);
            h->revocations.Push(j); ++h->revoking; narrow = true;
        } else {
            if (j->op == Op::Close) {
                Invalidate(h, *j, true);
                if (closeRevoke && h->active && h->active->token == j->token) {
                    closeRevoke->token = j->token; closeRevoke->epoch = h->active->epoch;
                    closeRevoke->input.assign(h->active->input); // Capacity was reserved before admission.
                    h->revocations.Push(closeRevoke); ++h->revoking; narrow = true;
                    closeRevoke = nullptr;
                }
            }
            h->todo.Push(j);
        }
    }
    delete closeRevoke;
    if (narrow) h->revocationChanged.notify_one();
    h->changed.notify_one();
}
void FreeHost(uv_handle_t *handle) noexcept
{
    auto *h = static_cast<Host *>(handle->data);
    const auto hook = h->cleanup;
    delete h;
    if (hook) (void)napi_remove_async_cleanup_hook(hook);
}
napi_status MakeResult(napi_env env, Job &j, napi_value *value, napi_value &privateCopy) noexcept
{
    if (j.op == Op::Close) return napi_get_undefined(env, value);
    if (j.op == Op::SecureFile || j.op == Op::CreateDownloadStage || IsDownloadControl(j.op) ||
        (IsPrivileged(j.op) && j.op != Op::Session))
        return napi_create_int32(env, j.code, value);
    if (j.op != Op::Session) return napi_create_string_utf8(env, j.result.data(), j.result.size(), value);

    const auto n = static_cast<size_t>(j.code);
    if (j.code <= 0 || n > kSessionBytes || n > j.session.size()) return napi_generic_failure;
    napi_value buffer = nullptr;
    void *out = nullptr;
    size_t capacity = 0;
    if (napi_create_arraybuffer(env, n, &out, &buffer) != napi_ok || !out ||
        napi_create_typedarray(env, napi_uint8_array, n, buffer, 0, value) != napi_ok ||
        napi_get_arraybuffer_info(env, buffer, &out, &capacity) != napi_ok || !out || capacity != n) {
        return napi_generic_failure;
    }
    std::memcpy(out, j.session.data(), n); // Fresh JS-owned storage, never an external buffer.
    j.session.Clear();
    privateCopy = buffer;
    return napi_ok;
}
void WipeUndelivered(napi_env env, napi_value buffer, size_t expected) noexcept
{
    bool pending = false;
    napi_value ignored = nullptr;
    if (napi_is_exception_pending(env, &pending) == napi_ok && pending)
        (void)napi_get_and_clear_last_exception(env, &ignored);
    // Never reuse a pointer held across a promise settlement; the backing may have been detached.
    void *out = nullptr;
    size_t capacity = 0;
    if (napi_get_arraybuffer_info(env, buffer, &out, &capacity) == napi_ok && out && capacity == expected)
        Wipe(out, capacity);
}
void Ready(uv_async_t *async) noexcept
{
    auto *h = static_cast<Host *>(async->data);
    Queue ready;
    bool exited;
    {
        std::lock_guard<std::mutex> lk(h->mutex);
        exited = h->exited && h->revokerExited;
        std::swap(ready, h->done);
    }
    if (h->closing) {
        ready.Clear(); // JS environment is leaving: no JS calls or late completions.
        if (exited) {
            if (h->worker.joinable()) h->worker.join();
            if (h->revoker.joinable()) h->revoker.join();
            uv_close(reinterpret_cast<uv_handle_t *>(async), FreeHost);
        }
        return;
    }
    if (!ready.first) return;
    napi_handle_scope scope = nullptr;
    if (napi_open_handle_scope(h->env, &scope) != napi_ok) {
        // No JS calls are valid without a scope. Retry on the JS loop, or let cleanup drain the jobs.
        std::lock_guard<std::mutex> lk(h->mutex);
        ready.last->next = h->done.first;
        if (!h->done.last) h->done.last = ready.last;
        h->done.first = ready.first;
        uv_async_send(async);
        return;
    }
    while (std::unique_ptr<Job> j{ready.Pop()}) {
        --h->outstanding;
        h->bytes -= j->charge;
        if (j->op == Op::CancelAuth) --h->controls;
        j->ApplyRevocation();
        napi_value value = nullptr, privateCopy = nullptr;
        bool delivered = false;
        if (!j->error) {
            const auto status = MakeResult(h->env, *j, &value, privateCopy);
            delivered = status == napi_ok && napi_resolve_deferred(h->env, j->promise, value) == napi_ok;
        }
        if (delivered && j->op == Op::CreateDownloadStage) (void)j->staging.Release();
        if (!delivered) {
            if (privateCopy) WipeUndelivered(h->env, privateCopy, static_cast<size_t>(j->code));
            Reject(h->env, j->promise, j->error ? j->error : "Cannot deliver native result");
            if ((j->op == Op::Open || IsDownloadStart(j->op)) && !j->error) {
                j->discard = true;
                Enqueue(h, j.release()); // Do not strand an acquired handle/job when JS cannot accept it.
            }
        }
    }
    (void)napi_close_handle_scope(h->env, scope);
    if (!h->outstanding) uv_unref(reinterpret_cast<uv_handle_t *>(async));
}
void Shutdown(napi_async_cleanup_hook_handle hook, void *data) noexcept
{
    auto *h = static_cast<Host *>(data);
    h->cleanup = hook;
    h->closing = true;
    uv_ref(reinterpret_cast<uv_handle_t *>(&h->wake));
    if (!h->worker.joinable() && !h->revoker.joinable()) {
        uv_close(reinterpret_cast<uv_handle_t *>(&h->wake), FreeHost); return;
    }
    Queue cancelled, revoked, completed;
    {
        std::lock_guard<std::mutex> lk(h->mutex);
        h->stop = true;
        if (!h->worker.joinable()) h->exited = true;
        if (!h->revoker.joinable()) h->revokerExited = true;
        if (h->active) h->active->revoked.store(true, std::memory_order_release);
        std::swap(cancelled, h->todo);
        std::swap(revoked, h->revocations);
        std::swap(completed, h->done);
    }
    h->changed.notify_one(); h->revocationChanged.notify_one();
    cancelled.Clear(); revoked.Clear(); completed.Clear();
}

bool GetString(napi_env env, napi_value value, size_t limit, std::string &out)
{
    napi_valuetype type;
    size_t n, copied;
    if (napi_typeof(env, value, &type) != napi_ok || type != napi_string ||
        napi_get_value_string_utf8(env, value, nullptr, 0, &n) != napi_ok || !n || n > limit) return false;
    out.resize(n + 1);
    if (napi_get_value_string_utf8(env, value, out.data(), out.size(), &copied) != napi_ok || copied != n) return false;
    out.resize(n);
    return out.find('\0') == std::string::npos;
}
bool CopyBytes(napi_env env, napi_value value, size_t min, size_t max, SecretBytes &dest)
{
    napi_typedarray_type kind;
    napi_value buffer = nullptr;
    size_t n, offset, capacity;
    bool typed = false, plain = false, detached = true;
    void *base = nullptr;
    if (napi_is_typedarray(env, value, &typed) != napi_ok || !typed ||
        napi_get_typedarray_info(env, value, &kind, &n, nullptr, &buffer, &offset) != napi_ok ||
        kind != napi_uint8_array || n < min || n > max || !buffer ||
        napi_is_arraybuffer(env, buffer, &plain) != napi_ok || !plain) return false;
#ifndef NF_HOST_NODE_TEST
    // Ark also recognizes Sendable typed arrays/ArrayBuffers; never race another thread's writes.
    bool sendable = true;
    if (napi_is_sendable(env, value, &sendable) != napi_ok || sendable ||
        napi_is_sendable(env, buffer, &sendable) != napi_ok || sendable) return false;
#endif
    if (napi_is_detached_arraybuffer(env, buffer, &detached) != napi_ok || detached ||
        napi_get_arraybuffer_info(env, buffer, &base, &capacity) != napi_ok ||
        offset > capacity || n > capacity - offset) return false;
    if (n == 0) {
        // Missing-session inputs use a zero-capacity array, never an empty slice over existing vault bytes.
        if (capacity != 0 || offset != 0) return false;
        dest.Clear();
        return true; // Empty ArrayBuffers may have a null base; do not call memcpy with it.
    }
    if (!base) return false;
    dest.Allocate(n);
    std::memcpy(dest.data(), static_cast<const uint8_t *>(base) + offset, n);
    return true;
}
bool ReadInteger(napi_env env, napi_value value, uint64_t min, uint64_t max, uint64_t &out) noexcept
{
    double n;
    if (napi_get_value_double(env, value, &n) != napi_ok ||
        !(n >= static_cast<double>(min) && n <= static_cast<double>(max) && std::trunc(n) == n)) return false;
    out = static_cast<uint64_t>(n);
    return true;
}
bool ReadId(napi_env env, napi_value value, std::string &out)
{
    return GetString(env, value, kIdBytes, out) && out.size() == kIdBytes &&
           std::all_of(out.begin(), out.end(), [](char c) {
               return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
           });
}
bool ReadScope(napi_env env, napi_value *argv, Job &j)
{
    return ReadInteger(env, argv[2], 1, kMaxEpoch, j.epoch) && ReadId(env, argv[1], j.input);
}
template<Op op> bool ReadPrivileged(napi_env env, napi_value *argv, size_t argc, Job &j)
{
    if (!ReadScope(env, argv, j)) return false;
    if constexpr (IsStartup(op)) {
        // No synthetic consent flag: the shared core consumes this exact startup attempt once.
        if (!ReadInteger(env, argv[3], 1, kMaxEpoch, j.attempt)) return false;
    } else if constexpr (op != Op::CancelAuth) {
        bool consent = false;
        if (napi_get_value_bool(env, argv[argc - 1], &consent) != napi_ok || !consent) return false;
    }
    if constexpr (op == Op::Auth || op == Op::StartupAuth) {
        constexpr size_t user = op == Op::StartupAuth ? 4 : 3;
        return CopyBytes(env, argv[user], 1, kMaxUser, j.argument) &&
               CopyBytes(env, argv[user + 1], 1, kMaxPassword, j.password);
    } else if constexpr (op == Op::Mfa) {
        double method;
        if (napi_get_value_double(env, argv[3], &method) != napi_ok || !(method == 1 || method == 2)) return false;
        j.method = static_cast<uint8_t>(method);
        return CopyBytes(env, argv[4], 1, kMaxCode, j.argument);
    } else if constexpr (op == Op::Restore || op == Op::StartupRestore) {
        constexpr bool startup = op == Op::StartupRestore;
        return CopyBytes(env, argv[startup ? 4 : 3], startup ? 0 : 1, kSessionBytes, j.argument);
    } else if constexpr (op == Op::CacheKey) {
        return CopyBytes(env, argv[3], kKeyBytes, kKeyBytes, j.argument);
    } else if constexpr (op == Op::CredentialsSaved) {
        bool user = false, pass = false;
        if (napi_get_value_bool(env, argv[3], &user) != napi_ok ||
            napi_get_value_bool(env, argv[4], &pass) != napi_ok || user != pass) return false;
        j.hasUsername = user ? 1 : 0;
        j.hasPassword = pass ? 1 : 0;
        return true;
    } else {
        static_assert(op == Op::Session || op == Op::CancelAuth);
        return true;
    }
}
bool CanonicalDirectory(const std::string &path) noexcept
{
    if (path.size() < 2 || path.front() != '/' || path.back() == '/') return false;
    for (size_t start = 1; start < path.size();) {
        const auto slash = path.find('/', start);
        const size_t end = slash == std::string::npos ? path.size() : slash;
        const auto n = end - start;
        if (!n || (n == 1 && path[start] == '.') || (n == 2 && path[start] == '.' && path[start + 1] == '.'))
            return false;
        start = end + 1;
    }
    return true;
}
template<Op op> bool ReadDownload(napi_env env, napi_value *argv, Job &j)
{
    if constexpr (IsDownloadStart(op) || op == Op::ExportMethods) {
        constexpr size_t consentIndex = op == Op::ExportDownload ? 11 : op == Op::ReaderShareDownload ? 8 :
                                        op == Op::DownloadStart ? 7 : 4;
        bool consent = false;
        if (!ReadScope(env, argv, j) || !ReadId(env, argv[3], j.profile) ||
            napi_get_value_bool(env, argv[consentIndex], &consent) != napi_ok || !consent) return false;
        if constexpr (op == Op::ExportMethods) {
            return true;
        } else {
            constexpr size_t fdIndex = op == Op::ExportDownload ? 9 : op == Op::ReaderShareDownload ? 6 : 5;
            uint64_t fd;
            if (!ReadInteger(env, argv[fdIndex], 0, std::numeric_limits<int32_t>::max(), fd) ||
                !ReadInteger(env, argv[fdIndex + 1], 1, kMaxDownloadBytes, j.limit)) return false;
            if constexpr (op == Op::DownloadStart) {
                if (!CopyBytes(env, argv[4], 1, kMaxTarget, j.argument)) return false;
            } else if constexpr (op == Op::ExportDownload) {
                uint64_t selection, method;
                if (!ReadInteger(env, argv[4], 1, 7, selection) || !ReadInteger(env, argv[5], 0, 2, method)) return false;
                const bool providers = (selection & 4) != 0;
                if (providers != (method != 0) ||
                    !CopyBytes(env, argv[6], providers ? 1 : 0, providers ? kMaxPassword : 0, j.password) ||
                    !CopyBytes(env, argv[7], providers ? 1 : 0, providers ? kMaxCode : 0, j.argument) ||
                    !CopyBytes(env, argv[8], providers ? 1 : 0, providers ? kMaxPassword : 0, j.sealing)) return false;
                j.selection = static_cast<uint8_t>(selection);
                j.method = static_cast<uint8_t>(method);
            } else {
                static_assert(op == Op::ReaderShareDownload);
                if (!GetString(env, argv[4], kMaxNarrator, j.narrator) ||
                    !ReadInteger(env, argv[5], 1, kMaxEpoch, j.share)) return false;
            }
            return j.staging.Duplicate(static_cast<int>(fd)) && j.staging.IsPrivateStaging();
        }
    } else {
        std::string token;
        return GetString(env, argv[1], 23, token) && (j.download = ParseDownloadToken(token)) != 0;
    }
}
template<Op op> napi_value Submit(napi_env env, napi_callback_info info) noexcept
{
    napi_deferred promise;
    napi_value result;
    if (napi_create_promise(env, &promise, &result) != napi_ok) {
        (void)napi_throw_error(env, nullptr, "Cannot create native promise"); return nullptr;
    }
    try {
        constexpr bool call = op == Op::Call || op == Op::Native;
        constexpr size_t expected = op == Op::ExportDownload ? 12 : op == Op::ReaderShareDownload ? 9 :
            op == Op::DownloadStart ? 8 :
            (op == Op::Auth || op == Op::Mfa || op == Op::StartupAuth || op == Op::CredentialsSaved) ? 6 :
            (op == Op::Restore || op == Op::CacheKey || op == Op::StartupRestore || op == Op::ExportMethods) ? 5 :
            op == Op::Session ? 4 : op == Op::CancelAuth ? 3 :
            (call || op == Op::Open || op == Op::DownloadStatus || IsDownloadControl(op)) ? 2 : 1;
        size_t argc = expected + 1; // Leave room to detect unexpected trailing arguments.
        napi_value argv[expected + 1]{};
        void *data = nullptr;
        if (napi_get_cb_info(env, info, &argc, argv, nullptr, &data) != napi_ok || !data ||
            (argc != expected && !(op == Op::Open && argc == 1))) {
            Reject(env, promise, "Invalid connector arguments"); return result;
        }
        auto *h = static_cast<Host *>(data);
        if (h->closing || (op == Op::CancelAuth ? h->controls >= kMaxRevocations :
                          h->outstanding - h->controls >= kMaxJobs)) {
            Reject(env, promise, "Connector unavailable or busy"); return result;
        }
        auto j = std::make_unique<Job>();
        j->op = op; j->promise = promise;
        if constexpr (op == Op::Open || op == Op::CreateDownloadStage) {
            if (!GetString(env, argv[0], kMaxDir, j->input) || j->input.front() != '/') {
                Reject(env, promise, "Expected absolute app-private directory"); return result;
            }
            if constexpr (op == Op::CreateDownloadStage) {
                if (!CanonicalDirectory(j->input)) {
                    Reject(env, promise, "Invalid private staging directory"); return result;
                }
            } else if (argc == 2 && !CopyBytes(env, argv[1], kKeyBytes, kKeyBytes, j->argument)) {
                Reject(env, promise, "Invalid proxy settings key"); return result;
            }
        } else if constexpr (op == Op::SecureFile) {
            uint64_t fd;
            if (!ReadInteger(env, argv[0], 0, std::numeric_limits<int32_t>::max(), fd) ||
                !j->staging.Duplicate(static_cast<int>(fd))) {
                Reject(env, promise, "Invalid private file descriptor"); return result;
            }
        } else {
            std::string key;
            if (!GetString(env, argv[0], 23, key) || !(j->token = ParseToken(key))) {
                Reject(env, promise, "Invalid connector handle"); return result;
            }
            if constexpr (call) {
                if (!GetString(env, argv[1], kMaxRequest, j->input)) {
                    Reject(env, promise, "Invalid connector request"); return result;
                }
            } else if constexpr (IsPrivileged(op)) {
                if (!ReadPrivileged<op>(env, argv, argc, *j)) {
                    Reject(env, promise, "Invalid privileged arguments"); return result;
                }
            } else if constexpr (IsDownload(op)) {
                if (!ReadDownload<op>(env, argv, *j)) {
                    Reject(env, promise, "Invalid download arguments"); return result;
                }
            }
        }
        j->charge = j->input.size() + j->profile.size() + j->narrator.size() + j->argument.size() +
                    j->password.size() + j->sealing.size() + (op == Op::Session ? kSessionBytes : 0);
        if (j->charge > kMaxQueuedBytes - h->bytes) { Reject(env, promise, "Connector queue full"); return result; }
        if constexpr (op == Op::Auth || op == Op::Restore) {
            // Capture locally before the command enters the asynchronous queue; never refresh in the worker.
            h->core.CaptureFence(*j);
            if (j->error) { Reject(env, promise, j->error); return result; }
        }
        std::unique_ptr<Job> closeRevoke;
        if constexpr (op == Op::Close) {
            closeRevoke = std::make_unique<Job>(); closeRevoke->op = Op::CancelAuth;
            closeRevoke->input.reserve(kIdBytes);
        }
        if constexpr (op == Op::CancelAuth) ++h->controls;
        if (!h->outstanding++) uv_ref(reinterpret_cast<uv_handle_t *>(&h->wake));
        h->bytes += j->charge;
        Enqueue(h, j.release(), closeRevoke.release());
    } catch (...) { Reject(env, promise, "Cannot enqueue native operation"); }
    return result;
}

napi_value Init(napi_env env, napi_value exports) noexcept
{
    try {
        auto owner = std::make_unique<Host>();
        Host *h = owner.get();
        uv_loop_t *loop = nullptr;
        if (napi_get_uv_event_loop(env, &loop) == napi_ok && loop && uv_async_init(loop, &h->wake, Ready) == 0) {
            h->env = env; h->wake.data = h;
            uv_unref(reinterpret_cast<uv_handle_t *>(&h->wake));
            owner.release(); // The loop's close callback now owns h.
            napi_async_cleanup_hook_handle hook = nullptr;
            if (napi_add_async_cleanup_hook(env, Shutdown, h, &hook) == napi_ok) {
                h->worker = std::thread(Work, h);
                h->revoker = std::thread(Revoke, h);
                napi_property_descriptor props[]{
                    {"open", nullptr, Submit<Op::Open>, nullptr, nullptr, nullptr, napi_default, h},
                    {"call", nullptr, Submit<Op::Call>, nullptr, nullptr, nullptr, napi_default, h},
                    {"callNative", nullptr, Submit<Op::Native>, nullptr, nullptr, nullptr, napi_default, h},
                    {"secureFile", nullptr, Submit<Op::SecureFile>, nullptr, nullptr, nullptr, napi_default, h},
                    {"createDownloadStage", nullptr, Submit<Op::CreateDownloadStage>, nullptr, nullptr, nullptr, napi_default, h},
                    {"exportMethods", nullptr, Submit<Op::ExportMethods>, nullptr, nullptr, nullptr, napi_default, h},
                    {"exportDownload", nullptr, Submit<Op::ExportDownload>, nullptr, nullptr, nullptr, napi_default, h},
                    {"readerShareDownload", nullptr, Submit<Op::ReaderShareDownload>, nullptr, nullptr, nullptr, napi_default, h},
                    {"downloadStart", nullptr, Submit<Op::DownloadStart>, nullptr, nullptr, nullptr, napi_default, h},
                    {"downloadStatus", nullptr, Submit<Op::DownloadStatus>, nullptr, nullptr, nullptr, napi_default, h},
                    {"downloadCancel", nullptr, Submit<Op::DownloadCancel>, nullptr, nullptr, nullptr, napi_default, h},
                    {"downloadRelease", nullptr, Submit<Op::DownloadRelease>, nullptr, nullptr, nullptr, napi_default, h},
                    {"downloadCommit", nullptr, Submit<Op::DownloadCommit>, nullptr, nullptr, nullptr, napi_default, h},
                    {"startupRestore", nullptr, Submit<Op::StartupRestore>, nullptr, nullptr, nullptr, napi_default, h},
                    {"startupAuth", nullptr, Submit<Op::StartupAuth>, nullptr, nullptr, nullptr, napi_default, h},
                    {"credentialsSaved", nullptr, Submit<Op::CredentialsSaved>, nullptr, nullptr, nullptr, napi_default, h},
                    {"cancelAuth", nullptr, Submit<Op::CancelAuth>, nullptr, nullptr, nullptr, napi_default, h},
                    {"auth", nullptr, Submit<Op::Auth>, nullptr, nullptr, nullptr, napi_default, h},
                    {"mfa", nullptr, Submit<Op::Mfa>, nullptr, nullptr, nullptr, napi_default, h},
                    {"restore", nullptr, Submit<Op::Restore>, nullptr, nullptr, nullptr, napi_default, h},
                    {"cacheKey", nullptr, Submit<Op::CacheKey>, nullptr, nullptr, nullptr, napi_default, h},
                    {"session", nullptr, Submit<Op::Session>, nullptr, nullptr, nullptr, napi_default, h},
                    {"close", nullptr, Submit<Op::Close>, nullptr, nullptr, nullptr, napi_default, h},
                };
                if (napi_define_properties(env, exports, sizeof(props) / sizeof(props[0]), props) == napi_ok) return exports;
            } else { uv_close(reinterpret_cast<uv_handle_t *>(&h->wake), FreeHost); }
        }
    } catch (...) { /* The registered cleanup hook also covers thread-construction failure. */ }
    (void)napi_throw_error(env, nullptr, "Cannot initialize connector host");
    return nullptr;
}
} // namespace
#ifdef NF_HOST_NODE_TEST
NAPI_MODULE(nf_host, Init)
#else
static napi_module module{1, 0, nullptr, Init, "nf_host", nullptr, {nullptr, nullptr, nullptr, nullptr}};
extern "C" __attribute__((constructor)) void RegisterNfHost() { napi_module_register(&module); }
#endif
