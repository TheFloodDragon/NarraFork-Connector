#include <jni.h>
#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include "nf_connector.h"
#include "nf_services.h"

#define JNI_NAME(n) Java_dev_narrafork_connector_CoreBindings_##n
#define MAX_RESPONSE (32u * 1024u * 1024u)

typedef struct { uint8_t *ptr; size_t len; } Buffer;

static void wipe(void *ptr, size_t len) {
    volatile uint8_t *p = ptr;
    while (len--) *p++ = 0;
}

static void drop(Buffer *b) {
    if (b->ptr) { wipe(b->ptr, b->len + 1); free(b->ptr); b->ptr = NULL; }
}

static void fail(JNIEnv *env, const char *reason) {
    if ((*env)->ExceptionCheck(env)) return;
    jclass cls = (*env)->FindClass(env, "java/lang/IllegalStateException");
    if (cls) { (*env)->ThrowNew(env, cls, reason); (*env)->DeleteLocalRef(env, cls); }
}

// No modified UTF-8 or borrowed Java pointers; failed partial copies are also wiped.
static int take(JNIEnv *env, jbyteArray array, size_t limit, int c_string, Buffer *out) {
    if (!array) { fail(env, "missingInput"); return 0; }
    jsize n = (*env)->GetArrayLength(env, array);
    if ((size_t)n > limit) { fail(env, "inputTooLarge"); return 0; }
    out->len = (size_t)n;
    out->ptr = malloc(out->len + 1);
    if (!out->ptr) { fail(env, "nativeMemoryUnavailable"); return 0; }
    if (n) (*env)->GetByteArrayRegion(env, array, 0, n, (jbyte *)out->ptr);
    if ((*env)->ExceptionCheck(env)) return 0;
    out->ptr[n] = 0;
    if (c_string && memchr(out->ptr, 0, out->len)) { fail(env, "embeddedNul"); return 0; }
    return 1;
}

static jbyteArray to_java(JNIEnv *env, const void *p, size_t len) {
    if (len > INT_MAX) { fail(env, "outputTooLarge"); return NULL; }
    jbyteArray out = (*env)->NewByteArray(env, (jsize)len);
    if (out && len) (*env)->SetByteArrayRegion(env, out, 0, (jsize)len, (const jbyte *)p);
    return (*env)->ExceptionCheck(env) ? NULL : out;
}

JNIEXPORT jlong JNICALL JNI_NAME(open)(JNIEnv *env, jobject self, jbyteArray directory, jbyteArray proxy_key) {
    (void)self;
    Buffer b = {0}, key = {0}; uint64_t handle = 0;
    if (take(env, directory, 4096, 1, &b) &&
        (!proxy_key || (take(env, proxy_key, 32, 0, &key) && key.len == 32))) {
        handle = nf_open_with_proxy_key((const char *)b.ptr, key.ptr, key.len);
    }
    drop(&key);
    drop(&b);
    return (jlong)handle;
}

static jbyteArray call(JNIEnv *env, jlong h, jbyteArray json, int trusted) {
    Buffer b = {0}; char *reply = NULL; jbyteArray out = NULL;
    if (take(env, json, 32768, 1, &b)) {
        reply = trusted ? nf_call_native((uint64_t)h, (const char *)b.ptr)
                        : nf_call((uint64_t)h, (const char *)b.ptr);
        if (!reply) fail(env, "coreReturnedNull");
        else {
            size_t len = strnlen(reply, MAX_RESPONSE + 1);
            if (len > MAX_RESPONSE) fail(env, "responseTooLarge");
            else out = to_java(env, reply, len);
            nf_free(reply);  // Even if Java array allocation or copying threw.
        }
    }
    drop(&b);
    return out;
}

JNIEXPORT jbyteArray JNICALL JNI_NAME(request)(JNIEnv *env, jobject self, jlong h, jbyteArray json) {
    (void)self; return call(env, h, json, 0);
}

JNIEXPORT jbyteArray JNICALL JNI_NAME(nativeRequest)(JNIEnv *env, jobject self, jlong h, jbyteArray json) {
    (void)self; return call(env, h, json, 1);
}

JNIEXPORT void JNICALL JNI_NAME(close)(JNIEnv *env, jobject self, jlong h) {
    (void)env; (void)self; nf_close((uint64_t)h);
}

JNIEXPORT jbyteArray JNICALL JNI_NAME(copyProxyCredentials)(JNIEnv *env, jobject self, jlong h) {
    (void)self;
    uint8_t bytes[511] = {0};
    int32_t len = nf_proxy_credentials((uint64_t)h, bytes, sizeof bytes);
    jbyteArray out = len > 0 && (size_t)len <= sizeof bytes ? to_java(env, bytes, (size_t)len) : NULL;
    wipe(bytes, sizeof bytes);
    return out;
}

JNIEXPORT jint JNICALL JNI_NAME(authenticate)(JNIEnv *env, jobject self, jlong h, jbyteArray server,
        jlong epoch, jbyteArray user, jbyteArray pass, jboolean consent) {
    (void)self;
    Buffer id = {0}, u = {0}, p = {0}; jint rc = -1;
    if (epoch > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id) && take(env, user, NF_USERNAME_MAX_BYTES, 0, &u)
        && take(env, pass, NF_PASSWORD_MAX_BYTES, 0, &p)) {
        rc = nf_authenticate((uint64_t)h, id.ptr, id.len, (uint64_t)epoch,
                             u.ptr, u.len, p.ptr, p.len, consent == JNI_TRUE);
    }
    drop(&p); drop(&u); drop(&id); return rc;
}

/* Capture before the Kotlin executor can enqueue any secret operation. */
JNIEXPORT jlong JNICALL JNI_NAME(authFence)(JNIEnv *env, jobject self, jlong h, jbyteArray server, jlong epoch) {
    (void)self; Buffer id = {0}; uint64_t fence = 0;
    if (h > 0 && epoch > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id))
        fence = nf_auth_fence((uint64_t)h, id.ptr, id.len, (uint64_t)epoch);
    drop(&id); return fence <= UINT64_C(9007199254740991) ? (jlong)fence : 0;
}

JNIEXPORT jint JNICALL JNI_NAME(authenticateGuarded)(JNIEnv *env, jobject self, jlong h, jbyteArray server,
        jlong epoch, jlong fence, jbyteArray user, jbyteArray pass, jboolean consent) {
    (void)self; Buffer id = {0}, u = {0}, p = {0}; jint rc = -1;
    if (h > 0 && epoch > 0 && fence > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id)
        && take(env, user, NF_USERNAME_MAX_BYTES, 0, &u) && take(env, pass, NF_PASSWORD_MAX_BYTES, 0, &p)) {
        rc = nf_authenticate_guarded((uint64_t)h, id.ptr, id.len, (uint64_t)epoch, (uint64_t)fence,
            u.ptr, u.len, p.ptr, p.len, consent == JNI_TRUE);
    }
    drop(&p); drop(&u); drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(restoreGuarded)(JNIEnv *env, jobject self, jlong h, jbyteArray server,
        jlong epoch, jlong fence, jbyteArray token, jboolean consent) {
    (void)self; Buffer id = {0}, secret = {0}; jint rc = -1;
    if (h > 0 && epoch > 0 && fence > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id)
        && take(env, token, NF_SESSION_BUFFER_BYTES, 0, &secret)) {
        rc = nf_restore_guarded((uint64_t)h, id.ptr, id.len, (uint64_t)epoch, (uint64_t)fence,
            secret.ptr, secret.len, consent == JNI_TRUE);
    }
    drop(&secret); drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(webviewSessionGuarded)(JNIEnv *env, jobject self, jlong h, jbyteArray server,
        jlong epoch, jlong fence, jbyteArray profile, jbyteArray mount, jbyteArray token, jboolean consent) {
    (void)self; Buffer id = {0}, partition = {0}, root = {0}, secret = {0}; jint rc = -1;
    if (h > 0 && epoch > 0 && fence > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id)
        && take(env, profile, NF_SERVER_ID_BYTES, 0, &partition) && take(env, mount, 8192, 0, &root)
        && take(env, token, NF_SESSION_BUFFER_BYTES, 0, &secret)) {
        rc = nf_webview_session_guarded((uint64_t)h, id.ptr, id.len, (uint64_t)epoch, (uint64_t)fence,
            partition.ptr, partition.len, root.ptr, root.len, secret.ptr, secret.len, consent == JNI_TRUE);
    }
    drop(&secret); drop(&root); drop(&partition); drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(mfa)(JNIEnv *env, jobject self, jlong h, jbyteArray server, jlong epoch,
        jint method, jbyteArray code, jboolean consent) {
    (void)self; Buffer id = {0}, c = {0}; jint rc = -1;
    if (epoch > 0 && method >= 0 && method <= UINT8_MAX && take(env, server, NF_SERVER_ID_BYTES, 0, &id)
        && take(env, code, NF_CODE_MAX_BYTES, 0, &c))
        rc = nf_mfa((uint64_t)h, id.ptr, id.len, (uint64_t)epoch, (uint8_t)method,
                    c.ptr, c.len, consent == JNI_TRUE);
    drop(&c); drop(&id); return rc;
}

static jint secret_call(JNIEnv *env, jlong h, jbyteArray server, jlong epoch, jbyteArray input,
                        jboolean consent, int key) {
    Buffer id = {0}, secret = {0}; jint rc = -1;
    if (epoch > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id) &&
        take(env, input, key ? NF_CACHE_KEY_BYTES : NF_SESSION_BUFFER_BYTES, 0, &secret)) {
        if (key) rc = nf_cache_key((uint64_t)h, id.ptr, id.len, (uint64_t)epoch, secret.ptr, secret.len, consent == JNI_TRUE);
        else rc = nf_restore((uint64_t)h, id.ptr, id.len, (uint64_t)epoch, secret.ptr, secret.len, consent == JNI_TRUE);
    }
    drop(&secret); drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(restore)(JNIEnv *env, jobject self, jlong h, jbyteArray id, jlong e,
        jbyteArray token, jboolean consent) {
    (void)self; return secret_call(env, h, id, e, token, consent, 0);
}

JNIEXPORT jint JNICALL JNI_NAME(webviewSession)(JNIEnv *env, jobject self, jlong h, jbyteArray server,
        jlong epoch, jbyteArray profile, jbyteArray mount, jbyteArray token, jboolean consent) {
    (void)self;
    Buffer id = {0}, partition = {0}, root = {0}, secret = {0}; jint rc = -1;
    if (epoch > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id)
        && take(env, profile, NF_SERVER_ID_BYTES, 0, &partition)
        && take(env, mount, 8192, 0, &root)
        && take(env, token, NF_SESSION_BUFFER_BYTES, 0, &secret)) {
        rc = nf_webview_session((uint64_t)h, id.ptr, id.len, (uint64_t)epoch,
            partition.ptr, partition.len, root.ptr, root.len, secret.ptr, secret.len, consent == JNI_TRUE);
    }
    drop(&secret); drop(&root); drop(&partition); drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(startupRestore)(JNIEnv *env, jobject self, jlong h, jbyteArray server,
        jlong epoch, jlong attempt, jbyteArray token) {
    (void)self;
    Buffer id = {0}, secret = {0}; jint rc = -1;
    if (epoch > 0 && attempt > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id)
        && take(env, token, NF_SESSION_BUFFER_BYTES, 0, &secret)) {
        rc = nf_startup_restore((uint64_t)h, id.ptr, id.len, (uint64_t)epoch, (uint64_t)attempt,
            secret.ptr, secret.len);
    }
    drop(&secret); drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(startupAuthenticate)(JNIEnv *env, jobject self, jlong h, jbyteArray server,
        jlong epoch, jlong attempt, jbyteArray username, jbyteArray password) {
    (void)self;
    Buffer id = {0}, user = {0}, pass = {0}; jint rc = -1;
    if (epoch > 0 && attempt > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id)
        && take(env, username, NF_USERNAME_MAX_BYTES, 0, &user)
        && take(env, password, NF_PASSWORD_MAX_BYTES, 0, &pass)) {
        rc = nf_startup_authenticate((uint64_t)h, id.ptr, id.len, (uint64_t)epoch, (uint64_t)attempt,
            user.ptr, user.len, pass.ptr, pass.len);
    }
    drop(&pass); drop(&user); drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(credentialsSaved)(JNIEnv *env, jobject self, jlong h, jbyteArray server,
        jlong epoch, jboolean has_username, jboolean has_password, jboolean consent) {
    (void)self;
    Buffer id = {0}; jint rc = -1;
    if (epoch > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id)) {
        rc = nf_credentials_saved((uint64_t)h, id.ptr, id.len, (uint64_t)epoch,
            has_username == JNI_TRUE, has_password == JNI_TRUE, consent == JNI_TRUE);
    }
    drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(cancelAuth)(JNIEnv *env, jobject self, jlong h, jbyteArray server, jlong epoch) {
    (void)self;
    Buffer id = {0}; jint rc = -1;
    if (epoch > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id))
        rc = nf_cancel_auth((uint64_t)h, id.ptr, id.len, (uint64_t)epoch);
    drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(retireWebSession)(JNIEnv *env, jobject self, jlong h, jbyteArray server,
        jlong epoch, jbyteArray fingerprint) {
    (void)self; Buffer id = {0}, digest = {0}; jint rc = -1;
    if (h > 0 && epoch > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id)
        && take(env, fingerprint, 32, 0, &digest) && digest.len == 32) {
        rc = nf_retire_web_session((uint64_t)h, id.ptr, id.len, (uint64_t)epoch, digest.ptr, digest.len);
    }
    drop(&digest); drop(&id); return rc;
}

JNIEXPORT jint JNICALL JNI_NAME(cacheKey)(JNIEnv *env, jobject self, jlong h, jbyteArray id, jlong e,
        jbyteArray key, jboolean consent) {
    (void)self; return secret_call(env, h, id, e, key, consent, 1);
}

JNIEXPORT jbyteArray JNICALL JNI_NAME(copySession)(JNIEnv *env, jobject self, jlong h,
        jbyteArray server, jlong epoch, jboolean consent) {
    (void)self; Buffer id = {0}; jbyteArray out = NULL;
    if (epoch > 0 && take(env, server, NF_SERVER_ID_BYTES, 0, &id)) {
        uint8_t token[NF_SESSION_BUFFER_BYTES] = {0};
        int32_t n = nf_session_copy((uint64_t)h, id.ptr, id.len, (uint64_t)epoch,
                                    token, sizeof(token), consent == JNI_TRUE);
        if (n > 0 && (size_t)n <= sizeof(token)) out = to_java(env, token, (size_t)n);
        wipe(token, sizeof(token));
    }
    drop(&id); return out;
}
