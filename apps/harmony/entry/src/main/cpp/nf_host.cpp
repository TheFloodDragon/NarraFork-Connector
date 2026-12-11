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
constexpr size_t kMaxJobs = 64, kMaxQueuedBytes = 8 * 1024 * 1024;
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
    std::thread worker;
    std::mutex mutex;
    std::condition_variable changed;
    Queue todo, done;
    bool stop = false, exited = false; // Protected by mutex.
    bool closing = false; // Loop-thread only, as are these counters.
    size_t outstanding = 0, bytes = 0;
    Core core; // Worker-thread only.
    ~Host() { todo.Clear(); done.Clear(); }
};

void Work(Host *h) noexcept
{
    for (;;) {
        Job *job;
        {
            std::unique_lock<std::mutex> lk(h->mutex);
            h->changed.wait(lk, [&] { return h->stop || h->todo.first; });
            if (h->stop) break;
            job = h->todo.Pop();
        }
        if (job->discard) { h->core.Discard(job->token); delete job; continue; }
        h->core.Run(*job);
        job->argument.Clear();
        job->password.Clear();
        if (job->error) job->session.Clear();
        {
            std::lock_guard<std::mutex> lk(h->mutex);
            if (!h->stop) { h->done.Push(job); job = nullptr; }
        }
        delete job; // A call that completed during shutdown cannot publish a session.
        uv_async_send(&h->wake); // Valid until this thread exits and is joined.
    }
    h->core.CloseAll(); // Includes handles opened just before teardown; never block the JS loop on Rust.
    { std::lock_guard<std::mutex> lk(h->mutex); h->exited = true; }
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
void Enqueue(Host *h, Job *j) noexcept
{
    { std::lock_guard<std::mutex> lk(h->mutex); h->todo.Push(j); }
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
    if (!IsPrivileged(j.op)) return napi_create_string_utf8(env, j.result.data(), j.result.size(), value);
    if (j.op != Op::Session) return napi_create_int32(env, j.code, value);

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
        exited = h->exited;
        std::swap(ready, h->done);
    }
    if (h->closing) {
        ready.Clear(); // JS environment is leaving: no JS calls or late completions.
        if (exited) {
            if (h->worker.joinable()) h->worker.join();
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
        napi_value value = nullptr, privateCopy = nullptr;
        bool delivered = false;
        if (!j->error) {
            const auto status = MakeResult(h->env, *j, &value, privateCopy);
            delivered = status == napi_ok && napi_resolve_deferred(h->env, j->promise, value) == napi_ok;
        }
        if (!delivered) {
            if (privateCopy) WipeUndelivered(h->env, privateCopy, static_cast<size_t>(j->code));
            Reject(h->env, j->promise, j->error ? j->error : "Cannot deliver native result");
            if (j->op == Op::Open && !j->error) { j->discard = true; Enqueue(h, j.release()); }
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
    if (!h->worker.joinable()) { uv_close(reinterpret_cast<uv_handle_t *>(&h->wake), FreeHost); return; }
    Queue cancelled, completed;
    {
        std::lock_guard<std::mutex> lk(h->mutex);
        h->stop = true;
        std::swap(cancelled, h->todo);
        std::swap(completed, h->done);
    }
    h->changed.notify_one();
    cancelled.Clear();
    completed.Clear();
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
        napi_get_arraybuffer_info(env, buffer, &base, &capacity) != napi_ok || !base ||
        offset > capacity || n > capacity - offset) return false;
    dest.Allocate(n);
    std::memcpy(dest.data(), static_cast<const uint8_t *>(base) + offset, n);
    return true;
}
template<Op op> bool ReadPrivileged(napi_env env, napi_value *argv, size_t argc, Job &j)
{
    bool consent = false;
    double epoch;
    if (napi_get_value_bool(env, argv[argc - 1], &consent) != napi_ok || !consent ||
        napi_get_value_double(env, argv[2], &epoch) != napi_ok ||
        !(epoch >= 1 && epoch <= kMaxEpoch && std::trunc(epoch) == epoch) ||
        !GetString(env, argv[1], kIdBytes, j.input) || j.input.size() != kIdBytes ||
        !std::all_of(j.input.begin(), j.input.end(), [](char c) {
            return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
        })) return false;
    j.epoch = static_cast<uint64_t>(epoch);
    if constexpr (op == Op::Auth) {
        return CopyBytes(env, argv[3], 1, kMaxUser, j.argument) &&
               CopyBytes(env, argv[4], 1, kMaxPassword, j.password);
    } else if constexpr (op == Op::Mfa) {
        double method;
        if (napi_get_value_double(env, argv[3], &method) != napi_ok || !(method == 1 || method == 2)) return false;
        j.method = static_cast<uint8_t>(method);
        return CopyBytes(env, argv[4], 1, kMaxCode, j.argument);
    } else if constexpr (op == Op::Restore) {
        return CopyBytes(env, argv[3], 1, kSessionBytes, j.argument);
    } else if constexpr (op == Op::CacheKey) {
        return CopyBytes(env, argv[3], kKeyBytes, kKeyBytes, j.argument);
    } else {
        static_assert(op == Op::Session);
        return true;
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
        constexpr size_t expected = op == Op::Auth || op == Op::Mfa ? 6 : op == Op::Restore || op == Op::CacheKey ? 5 :
                                    op == Op::Session ? 4 : (call || op == Op::Open) ? 2 : 1;
        size_t argc = expected + 1; // Leave room to detect unexpected trailing arguments.
        napi_value argv[expected + 1]{};
        void *data = nullptr;
        if (napi_get_cb_info(env, info, &argc, argv, nullptr, &data) != napi_ok || !data ||
            (argc != expected && !(op == Op::Open && argc == 1))) {
            Reject(env, promise, "Invalid connector arguments"); return result;
        }
        auto *h = static_cast<Host *>(data);
        if (h->closing || h->outstanding >= kMaxJobs) { Reject(env, promise, "Connector unavailable or busy"); return result; }
        auto j = std::make_unique<Job>();
        j->op = op; j->promise = promise;
        if constexpr (op == Op::Open) {
            if (!GetString(env, argv[0], kMaxDir, j->input) || j->input.front() != '/') {
                Reject(env, promise, "Expected absolute app-private directory"); return result;
            }
            if (argc == 2 && !CopyBytes(env, argv[1], kKeyBytes, kKeyBytes, j->argument)) {
                Reject(env, promise, "Invalid proxy settings key"); return result;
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
            }
        }
        j->charge = j->input.size() + j->argument.size() + j->password.size() + (op == Op::Session ? kSessionBytes : 0);
        if (j->charge > kMaxQueuedBytes - h->bytes) { Reject(env, promise, "Connector queue full"); return result; }
        if (!h->outstanding++) uv_ref(reinterpret_cast<uv_handle_t *>(&h->wake));
        h->bytes += j->charge;
        Enqueue(h, j.release());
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
                napi_property_descriptor props[]{
                    {"open", nullptr, Submit<Op::Open>, nullptr, nullptr, nullptr, napi_default, h},
                    {"call", nullptr, Submit<Op::Call>, nullptr, nullptr, nullptr, napi_default, h},
                    {"callNative", nullptr, Submit<Op::Native>, nullptr, nullptr, nullptr, napi_default, h},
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
