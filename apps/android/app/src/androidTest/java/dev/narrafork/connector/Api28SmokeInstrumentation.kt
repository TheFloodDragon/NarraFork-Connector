package dev.narrafork.connector

import android.app.Activity
import android.app.Instrumentation
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Looper
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import android.widget.TextView
import androidx.webkit.WebViewFeature
import java.io.File
import java.nio.file.Files
import org.json.JSONObject

/**
 * Runs against the installed application and its real shared libraries on API 28.
 * Keep all checks in the test APK; never package a copy of CoreBindings or native fixtures.
 *
 * Use a dedicated, unlocked emulator with fresh target-app data. The runner refuses an existing
 * connection store so MainActivity cannot restore real accounts. Repeated runs require the harness
 * to clear that dedicated installation first; this test deletes only its own temporary directory.
 *
 * adb shell am instrument -w -r -e expectedAbi x86_64 \
 * <test-package>/dev.narrafork.connector.Api28SmokeInstrumentation Success requires both
 * NF_API28_SMOKE_OK and INSTRUMENTATION_CODE: -1. A missing MULTI_PROFILE capability is tested
 * through the real unavailable-capability UI, never replaced or skipped. Original-page isolation,
 * account authentication and remote requests are outside this smoke test.
 */
class Api28SmokeInstrumentation : Instrumentation() {
    private var arguments = Bundle()
    private var currentStep = "runner.start"
    private var passed = 0
    private var failure: Failure? = null
    private var handle = 0L
    private var temporaryDirectory: File? = null
    private var activity: Activity? = null
    private var profileCapability = "not_checked"
    private var serviceChecked = false
    private var homeKind = "not_checked"

    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        this.arguments = arguments?.let(::Bundle) ?: Bundle()
        start() // Instrumentation owns the worker thread that calls onStart.
    }

    override fun onStart() {
        super.onStart()
        if (arguments.getString("suite") == "nativeSync") {
            NativeSyncCheck(this).runStandalone(arguments)
            return
        }
        try {
            exerciseApplication()
        } catch (error: Throwable) {
            recordFailure(error)
        } finally {
            cleanup("activity.finish") {
                activity?.let { launched ->
                    onMain { if (!launched.isFinishing) launched.finish() }
                    waitForIdleSync()
                    await(5_000, "activity_not_destroyed") { onMain { launched.isDestroyed } }
                    activity = null
                }
            }
            cleanup("core.final_close") { closeCore() }
            cleanup("storage.remove_test_directory") {
                temporaryDirectory?.let { directory ->
                    requireSmoke(
                        directory.canonicalFile.parentFile ==
                            targetContext.cacheDir.canonicalFile &&
                            directory.name.startsWith(TEMP_PREFIX),
                        "unsafe_test_directory",
                    )
                    requireSmoke(
                        directory.deleteRecursively() && !directory.exists(),
                        "cleanup_failed",
                    )
                    temporaryDirectory = null
                }
            }
        }

        val failed = failure
        val result =
            Bundle().apply {
                putInt("nf_passed_steps", passed)
                putInt("nf_api", Build.VERSION.SDK_INT)
                putString("nf_target_package", targetContext.packageName)
                putString("nf_multi_profile", profileCapability)
                putString("nf_manager", homeKind)
                putString("nf_original_page_isolation", "not_tested")
                if (failed == null) {
                    if (serviceChecked) putString("nf_native_sync", "passed")
                    putString("stream", "\nNF_API28_SMOKE_OK steps=$passed\n")
                } else {
                    putString("nf_failed_step", failed.step)
                    putString("nf_failure", failureCode(failed.error))
                    putString("stream", "\n${failureText(failed)}\n")
                }
            }
        finish(if (failed == null) Activity.RESULT_OK else Activity.RESULT_CANCELED, result)
    }

    private fun exerciseApplication() {
        step("runtime.worker_thread") {
            requireSmoke(Looper.myLooper() != Looper.getMainLooper(), "runner_on_main_thread")
        }
        step("runtime.api_28") {
            requireSmoke(Build.VERSION.SDK_INT == 28, "expected_api_28")
        }
        val expectedAbi = arguments.getString("expectedAbi") ?: "x86_64"
        step("runtime.expected_abi") {
            requireSmoke(
                expectedAbi in setOf("x86_64", "arm64-v8a", "armeabi-v7a"),
                "invalid_expected_abi",
            )
            requireSmoke(Build.SUPPORTED_ABIS.contains(expectedAbi), "expected_abi_unavailable")
        }
        step("storage.fresh_target_required") {
            val store = File(targetContext.noBackupFilesDir, "connector")
            requireSmoke(
                !store.exists() || store.list()?.isEmpty() == true,
                "fresh_target_data_required",
            )
        }
        step("jni.load.connector_app") { System.loadLibrary("connector_app") }
        step("jni.load.nf_connector_jni") { System.loadLibrary("nf_connector_jni") }
        step("tls.platform_verifier") {
            requireSmoke(
                CoreBindings.initVerifier(targetContext.applicationContext),
                "verifier_initialization_failed",
            )
        }
        val directory =
            step("storage.create_test_directory") {
                Files.createTempDirectory(targetContext.cacheDir.toPath(), TEMP_PREFIX)
                    .toFile()
                    .also {
                        temporaryDirectory = it
                        requireSmoke(it.isAbsolute && it.isDirectory, "invalid_test_directory")
                        requireSmoke(
                            it.canonicalFile.parentFile == targetContext.cacheDir.canonicalFile,
                            "test_directory_not_private",
                        )
                    }
            }
        step("core.open") { openCore(directory) }
        step("core.list.empty") {
            requireSmoke(request("list").getJSONArray("data").length() == 0, "new_store_not_empty")
        }
        step("core.native_architecture") {
            val expectedArchitecture =
                when (expectedAbi) {
                    "arm64-v8a" -> "aarch64"
                    "armeabi-v7a" -> "arm"
                    else -> "x86_64"
                }
            val diagnostics = request("diagnostics.export").getJSONObject("data")
            requireSmoke(diagnostics.getString("platform") == "android", "native_platform_mismatch")
            requireSmoke(
                diagnostics.getString("architecture") == expectedArchitecture,
                "native_architecture_mismatch",
            )
        }
        step("core.network.defaults") {
            val network = request("network.get").getJSONObject("data")
            requireDirectProxy(network.getJSONObject("proxy"))
            requireDirectProxy(network.getJSONObject("activeProxy"))
            requireSmoke(!network.getBoolean("restartRequired"), "new_store_requires_restart")
        }
        step("core.attachment_stream") { runAttachmentSmoke(targetContext) }
        val server =
            step("core.add.http_server") {
                request("add", JSONObject().put("name", SERVER_NAME).put("url", SERVER_URL))
                    .getJSONObject("data")
                    .also {
                        requireSmoke(
                            it.getString("name") == SERVER_NAME &&
                                it.getString("url") == SERVER_URL,
                            "server_fields_mismatch",
                        )
                        requireSmoke(
                            it.getString("id").isNotEmpty() && it.getString("profile").isNotEmpty(),
                            "server_identity_missing",
                        )
                        requireSmoke(
                            !it.getBoolean("selected") && it.isNull("userId"),
                            "server_must_remain_unauthenticated",
                        )
                        requireSmoke(it.getLong("authEpoch") > 0, "invalid_server_epoch")
                    }
            }
        step("core.network.save") {
            val proxy = JSONObject().put("mode", "http").put("host", "127.0.0.1").put("port", 9)
            val network =
                request("network.set", JSONObject().put("proxy", proxy)).getJSONObject("data")
            requireSavedProxy(network.getJSONObject("proxy"))
            requireDirectProxy(network.getJSONObject("activeProxy"))
            requireSmoke(network.getBoolean("restartRequired"), "saved_proxy_not_pending")
        }
        step("core.close_before_reopen") { closeCore() }
        step("core.reopen") { openCore(directory) }
        step("core.list.persisted") {
            val rows = request("list").getJSONArray("data")
            requireSmoke(rows.length() == 1, "persisted_server_count_mismatch")
            val restored = rows.getJSONObject(0)
            for (key in
                listOf(
                    "id",
                    "name",
                    "url",
                    "profile",
                    "selected",
                    "authEpoch",
                    "userId",
                    "cleanup",
                )) {
                requireSmoke(
                    restored.has(key) && restored.get(key) == server.get(key),
                    "persisted_server_field_mismatch",
                )
            }
        }
        step("core.network.persisted") {
            val network = request("network.get").getJSONObject("data")
            requireSavedProxy(network.getJSONObject("proxy"))
            requireSavedProxy(network.getJSONObject("activeProxy"))
            requireSmoke(!network.getBoolean("restartRequired"), "reopened_proxy_still_pending")
        }
        step("core.native.device_state") {
            val state = request("device.state", native = true).getJSONObject("data")
            val device = state.getJSONObject("device")
            requireSmoke(device.getBoolean("locked"), "fresh_device_not_locked")
            requireSmoke(
                !device.getBoolean("online") && !device.getBoolean("foreground"),
                "fresh_device_not_offline",
            )
            requireSmoke(state.optJSONObject("servers") != null, "device_server_state_missing")
        }
        step("core.close_after_checks") { closeCore() }
        step("activity.launch") {
            val intent =
                Intent(Intent.ACTION_MAIN)
                    .setClassName(targetContext.packageName, MAIN_ACTIVITY)
                    .addCategory(Intent.CATEGORY_LAUNCHER)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
            val launched = startActivitySync(intent)
            activity = launched
            requireSmoke(launched != null, "activity_not_returned")
            requireSmoke(
                launched.componentName.className == MAIN_ACTIVITY,
                "wrong_activity_launched",
            )
            waitForIdleSync()
        }
        val launched = activity ?: throw SmokeFailure("activity_missing")
        step("activity.home_rendered") {
            // Exercise the packaged workbench if the trusted bridge loaded, then
            // continue the API28 form regression through its explicit native route.
            var switched = false
            var nativeHomeReady = false
            await(20_000, "home_render_timeout") {
                if (!switched) switched = openNativeManager()
                nativeHomeReady = homeState(launched).ready
                nativeHomeReady || switched
            }
            if (switched) await(10_000, "native_home_not_rendered") { homeState(launched).ready }
            else requireSmoke(nativeHomeReady, "native_home_not_rendered")
            homeKind = if (switched) "shared_to_native" else "native_fallback"
        }
        step("activity.capability_ui") {
            val supported = onMain {
                runCatching { WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE) }
                    .getOrDefault(false)
            }
            profileCapability =
                if (supported) "reported_supported_not_exercised" else "unavailable_ui_verified"
            if (!supported) {
                requireSmoke(
                    homeState(launched).capabilityMessage,
                    "missing_unavailable_capability_message",
                )
            }
        }
        step("activity.remains_alive") {
            val deadline = SystemClock.uptimeMillis() + 1_000
            do {
                requireSmoke(homeState(launched).ready, "home_disappeared")
                SystemClock.sleep(50)
            } while (SystemClock.uptimeMillis() < deadline)
            waitForIdleSync()
            requireSmoke(homeState(launched).ready, "home_not_alive_after_idle")
        }
        step("downloads.sqlite_lifecycle") {
            // This runs on the instrumentation worker against Android SQLite, never a real
            // endpoint or SAF tree. Do not touch an installation with any existing history.
            val center = DownloadCenter
            requireSmoke(center.items().isEmpty(), "fresh_download_ledger_required")
            val one = FileScope("a".repeat(32), 1, "1".repeat(32), "https://a.invalid/", 3)
            val two = FileScope("b".repeat(32), 2, "2".repeat(32), "https://b.invalid/", 4)
            val first = requireNotNull(center.begin(one, "fixture-one.pdf"))
            val second = requireNotNull(center.begin(two, "fixture-two.md"))
            requireSmoke(center.update(first, "receiving", 7, 16, setTotal = true), "download_progress_missing")
            requireSmoke(!center.update(first.copy(scope = two), "receiving", 14), "download_scope_changed")
            requireSmoke(center.cancel(first.id), "download_cancel_missing")
            val canceling = center.items().single { it.id == first.id }
            requireSmoke(canceling.status == "canceling" && canceling.received == 7L && canceling.total == 16L,
                "download_cancel_wrong_task")
            requireSmoke(center.update(first, "canceled"), "download_cancel_unsettled")
            center.clearFinished()
            requireSmoke(center.items().single().id == second.id, "download_clear_removed_active")
            requireSmoke(center.update(second, "receiving", 9) && center.update(second, "checking") &&
                center.update(second, "completed"), "download_completion_missing")
            requireSmoke(!center.items().single().publicJson().getBoolean("canReveal"), "download_reveal_without_grant")
            center.clearFinished()
            requireSmoke(center.items().isEmpty(), "download_clear_missing")
        }
        step("activity.native_sync") { NativeSyncCheck(this).runOnFreshActivity(launched) }
        serviceChecked = true
        checkSettingsNavigation(launched)
        step("activity.android9_back") {
            sendKeyDownUpSync(android.view.KeyEvent.KEYCODE_BACK)
            await(5_000, "legacy_back_not_handled") {
                onMain { !launched.hasWindowFocus() && launched.window.decorView.windowVisibility != View.VISIBLE }
            }
            requireSmoke(onMain { !launched.isFinishing && !launched.isDestroyed }, "back_terminated_workspace")
        }
    }

    private fun openNativeManager(): Boolean {
        val root = uiAutomation.rootInActiveWindow ?: return false
        if (root.packageName?.toString() != targetContext.packageName) return false
        for (label in listOf("原生管理", "Native manager")) {
            for (node in root.findAccessibilityNodeInfosByText(label)) {
                if (node.text?.toString() != label && node.contentDescription?.toString() != label) continue
                var button: android.view.accessibility.AccessibilityNodeInfo? = node
                while (button != null && !button.isClickable) button = button.parent
                if (button != null && button.isVisibleToUser && button.isEnabled &&
                    button.performAction(android.view.accessibility.AccessibilityNodeInfo.ACTION_CLICK)) return true
            }
        }
        return false
    }
    private fun checkSettingsNavigation(launched: Activity) {
        // Exercise the same accessible rows as a user. Never call Activity navigation directly.
        fun control(vararg labels: String, click: Boolean = false): Boolean = onMain {
            fun match(view: View): View? {
                if (!view.isShown) return null
                if (view.isClickable && view.isEnabled) {
                    val name = view.contentDescription?.toString().orEmpty()
                    if (labels.any { name == it || name.startsWith("$it, ") || (view as? TextView)?.text?.toString() == it }) return view
                }
                if (view is ViewGroup) for (i in 0 until view.childCount) match(view.getChildAt(i))?.let { return it }
                return null
            }
            val view = match(launched.window.decorView) ?: return@onMain false
            if (!click) true else {
                view.requestRectangleOnScreen(android.graphics.Rect(0, 0, view.width, view.height), true)
                view.performAccessibilityAction(android.view.accessibility.AccessibilityNodeInfo.ACTION_CLICK, null)
            }
        }
        fun directory() = control("外观", "Appearance") &&
            control("通知与声音", "Notifications and sound") && control("连接与代理", "Connections and proxy")
        fun back() = sendKeyDownUpSync(android.view.KeyEvent.KEYCODE_BACK)
        step("settings.open_index") {
            requireSmoke(control("全局设置", "Global settings", click = true), "settings_button_missing")
            await(10_000, "settings_index_not_rendered", ::directory)
            requireSmoke(!control("界面主题", "Theme"), "index_shows_unfiltered_fields")
        }
        step("settings.open_appearance") {
            requireSmoke(control("外观", "Appearance", click = true), "appearance_missing")
            await(10_000, "appearance_not_rendered") { control("界面主题", "Theme") && control("界面语言", "Interface language") }
            requireSmoke(!control("系统通知权限", "System notification permission"), "wrong_category_fields")
        }
        step("settings.back_to_index") {
            back()
            await(10_000, "category_back_lost_index", ::directory)
        }
        step("settings.open_notifications") {
            requireSmoke(control("通知与声音", "Notifications and sound", click = true), "notifications_category_missing")
            await(10_000, "notification_permission_missing") { control("系统通知权限", "System notification permission") }
            requireSmoke(!control("界面主题", "Theme"), "notifications_category_shows_appearance")
            requireSmoke(
                !control("勿扰开始时间", "Quiet hours start", "勿扰结束时间", "Quiet hours end"),
                "retired_quiet_hours_visible",
            )
            back()
            await(10_000, "notifications_back_lost_index", ::directory)
        }
        step("settings.open_network") {
            requireSmoke(control("连接与代理", "Connections and proxy", click = true), "network_category_missing")
            await(10_000, "network_category_not_rendered") { control("配置代理", "Configure proxy") }
            requireSmoke(control("配置代理", "Configure proxy", click = true), "network_entry_missing")
            await(10_000, "network_form_missing") { control("保存，重启应用生效", "Save for next app start") }
            back()
            await(10_000, "network_back_lost_category") { control("配置代理", "Configure proxy") }
            back()
            await(10_000, "network_back_lost_index", ::directory)
        }
        step("settings.back_to_connections") {
            back()
            await(10_000, "settings_back_lost_home") { homeState(launched).ready }
        }
    }
    private fun openCore(directory: File) {
        requireSmoke(handle == 0L, "core_already_open")
        handle = CoreBindings.open(directory.absolutePath.toByteArray(Charsets.UTF_8))
        requireSmoke(handle != 0L, "core_open_failed")
    }

    private fun closeCore() {
        if (handle != 0L) {
            CoreBindings.close(handle)
            handle = 0L
        }
    }

    private fun request(
        op: String,
        fields: JSONObject = JSONObject(),
        native: Boolean = false,
    ): JSONObject {
        requireSmoke(handle != 0L, "request_without_handle")
        val bytes = fields.put("op", op).toString().toByteArray(Charsets.UTF_8)
        val raw =
            if (native) CoreBindings.nativeRequest(handle, bytes)
            else CoreBindings.request(handle, bytes)
        val reply = JSONObject(String(raw, Charsets.UTF_8))
        // Never emit response bodies, persisted identities, or endpoints to instrumentation output.
        requireSmoke(reply.opt("ok") == true && reply.has("data"), "core_request_failed")
        return reply
    }

    private fun requireDirectProxy(proxy: JSONObject) {
        requireSmoke(
            proxy.length() == 1 && proxy.getString("mode") == "direct",
            "direct_proxy_mismatch",
        )
    }

    private fun requireSavedProxy(proxy: JSONObject) {
        requireSmoke(
            proxy.length() == 3 &&
                proxy.getString("mode") == "http" &&
                proxy.getString("host") == "127.0.0.1" &&
                proxy.getInt("port") == 9,
            "saved_proxy_mismatch",
        )
    }

    private fun homeState(launched: Activity): HomeState = onMain {
        requireSmoke(!launched.isFinishing && !launched.isDestroyed, "activity_stopped_early")
        val decor = launched.window.decorView
        val texts = mutableSetOf<String>()
        fun collect(view: View) {
            if (!view.isShown) return
            if (view is TextView) texts.add(view.text.toString())
            if (view is ViewGroup)
                for (index in 0 until view.childCount) collect(view.getChildAt(index))
        }
        collect(decor)
        requireSmoke(
            "Local storage is unavailable. No server records were changed." !in texts &&
                "本机连接库不可用，未读取或更改服务器记录。" !in texts,
            "main_activity_core_unavailable",
        )
        HomeState(
            ready =
                decor.isAttachedToWindow &&
                    decor.isShown &&
                    decor.width > 0 &&
                    decor.height > 0 &&
                    "NarraFork Connector" in texts &&
                    ("Connections" in texts || "服务器" in texts) &&
                    ("No servers yet." in texts || "尚未添加服务器。" in texts) &&
                    ("Add server" in texts || "添加服务器" in texts),
            capabilityMessage =
                "This WebView cannot isolate persistent site storage. Original pages are disabled." in
                    texts || "当前 WebView 不支持独立持久分区，不能打开原页。" in texts,
        )
    }

    private fun <T> onMain(action: () -> T): T {
        var result: Result<T>? = null
        runOnMainSync { result = runCatching(action) }
        return result!!.getOrThrow()
    }

    private fun await(timeoutMs: Long, failureCode: String, condition: () -> Boolean) {
        val deadline = SystemClock.uptimeMillis() + timeoutMs
        do {
            if (condition()) return
            SystemClock.sleep(50)
        } while (SystemClock.uptimeMillis() < deadline)
        throw SmokeFailure(failureCode)
    }

    private fun <T> step(name: String, action: () -> T): T {
        currentStep = name
        sendStatus(1, status(name, "RUN"))
        val result = action()
        passed += 1
        sendStatus(0, status(name, "PASS"))
        return result
    }

    private fun cleanup(name: String, action: () -> Unit) {
        try {
            step(name, action)
        } catch (error: Throwable) {
            recordFailure(error)
        }
    }

    private fun recordFailure(error: Throwable) {
        val failed = Failure(currentStep, error)
        if (failure == null) failure = failed
        sendStatus(
            -2,
            status(currentStep, "FAIL").apply { putString("stream", "\n${failureText(failed)}\n") },
        )
    }

    private fun status(name: String, outcome: String) =
        Bundle().apply {
            putString("class", this@Api28SmokeInstrumentation.javaClass.name)
            putString("test", name)
            putString("nf_result", outcome)
            putString("stream", "\nNF_API28_SMOKE_$outcome $name\n")
        }

    private fun failureCode(error: Throwable): String =
        if (error is SmokeFailure) error.message ?: "assertion_failed" else "unexpected_exception"

    private fun failureText(failed: Failure): String = buildString {
        append(
            "NF_API28_SMOKE_FAILED step=${failed.step} code=${failureCode(failed.error)} exception=${failed.error.javaClass.name}"
        )
        // Stack frames are useful for linkage failures; exception messages/causes may contain data.
        failed.error.stackTrace.take(24).forEach { append("\n  at $it") }
    }

    private fun requireSmoke(condition: Boolean, code: String) {
        if (!condition) throw SmokeFailure(code)
    }

    private class SmokeFailure(code: String) : AssertionError(code)

    private data class Failure(val step: String, val error: Throwable)

    private data class HomeState(val ready: Boolean, val capabilityMessage: Boolean)

    private companion object {
        const val MAIN_ACTIVITY = "dev.narrafork.connector.MainActivity"
        const val TEMP_PREFIX = "nf-api28-smoke-"
        const val SERVER_NAME = "API28 local smoke 测试"
        const val SERVER_URL = "http://127.0.0.1:9/api28-smoke/"
    }
}
