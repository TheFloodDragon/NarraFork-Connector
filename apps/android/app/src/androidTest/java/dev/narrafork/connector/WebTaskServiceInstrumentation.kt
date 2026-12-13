package dev.narrafork.connector

import android.Manifest
import android.app.Activity
import android.app.Instrumentation
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ComponentName
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Bundle
import android.os.Looper
import android.os.SystemClock
import java.io.File
import java.util.UUID
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/** Use the registered runner even if AGP omitted the secondary instrumentation declaration:
 * adb shell am instrument -w -r -e suite webTaskService -e expectedApi 36 \
 *   dev.narrafork.connector.debug.test/dev.narrafork.connector.Api28SmokeInstrumentation
 * Use a fresh unlocked AVD, expectedApi 28, 34 or 36 and notification permission on API 33+.
 */
class WebTaskServiceInstrumentation : Instrumentation() {
    private var arguments = Bundle()

    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        this.arguments = arguments?.let(::Bundle) ?: Bundle()
        start()
    }

    override fun onStart() {
        super.onStart()
        WebTaskServiceCheck(this).runStandalone(arguments)
    }
}

internal class WebTaskServiceCheck(private val runner: Instrumentation) {
    private val tokens = mutableListOf<String>()

    fun runStandalone(arguments: Bundle) {
        val expected = arguments.getString("expectedApi")?.toIntOrNull() ?: -1
        val app = runner.targetContext
        val result = runCatching {
            val store = File(app.noBackupFilesDir, "connector")
            check(!store.exists() || store.list()?.isEmpty() == true) { "fresh emulator app data required" }
            verifyEnvironment(expected)
            val a = runner.startActivitySync(requireNotNull(app.packageManager.getLaunchIntentForPackage(app.packageName)))
            try { exercise(a) } finally { onMain { a.finish() } }
        }
        val failure = result.exceptionOrNull()
        runner.finish(if (failure == null) Activity.RESULT_OK else Activity.RESULT_CANCELED, Bundle().apply {
            putString("stream", if (failure == null) "\nNF_WEB_TASK_SERVICE_OK api=$expected\n"
                else "\nNF_WEB_TASK_SERVICE_FAILED ${failure.javaClass.simpleName}: ${failure.message}\n")
        })
    }

    private fun verifyEnvironment(expected: Int) {
        val app = runner.targetContext
        check(expected in setOf(28, 34, 36) && Build.VERSION.SDK_INT == expected) { "unexpected runtime API" }
        check(app.packageName == "dev.narrafork.connector.debug") { "debug target required" }
        check(Build.VERSION.SDK_INT < 33 || app.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED) { "grant the debug app's notification permission first" }
        val info = app.packageManager.getServiceInfo(ComponentName(app, WebTaskService::class.java), 0)
        check(!info.exported && info.processName == app.applicationInfo.processName) { "wrong service process/export" }
        if (Build.VERSION.SDK_INT >= 34) check(info.foregroundServiceType == ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
    }

    // The main smoke runner has already checked the fresh store before launching this Activity.
    fun runOnFreshActivity(a: Activity) {
        verifyEnvironment(28)
        exercise(a)
    }

    private fun exercise(a: Activity) {
        try { checkService(a) } finally {
            onMain { tokens.forEach { WebTaskService.end(runner.targetContext, it) } }
        }
    }

    private fun checkService(a: Activity) {
        val app = runner.targetContext
        runner.waitForIdleSync()
        await("visible activity") { onMain { a.hasWindowFocus() } }
        fun launch(): Pair<String, LinkedBlockingQueue<String>> {
            val token = UUID.randomUUID().toString().replace("-", "")
            val events = LinkedBlockingQueue<String>()
            tokens += token
            fun event(name: String) { events.add(if (Looper.myLooper() == Looper.getMainLooper()) name else "wrong_thread") }
            onMain { WebTaskService.begin(a, token, { event("ready") }, { event("stopped") }, { event("denied") }) }
            check(events.poll(12, TimeUnit.SECONDS) == "ready") { "service was not ready" }
            return token to events
        }
        val manager = requireNotNull(app.getSystemService(NotificationManager::class.java))
        fun note() = manager.activeNotifications.singleOrNull { it.notification.channelId == "nf.web.tasks.v1" }?.notification
        fun action(note: Notification): PendingIntent {
            check(note.flags and Notification.FLAG_FOREGROUND_SERVICE != 0 && note.contentIntent == null && note.fullScreenIntent == null)
            check(note.visibility == Notification.VISIBILITY_SECRET && note.actions.size == 1)
            val pi = note.actions.single().actionIntent
            check(pi.creatorPackage == app.packageName && (Build.VERSION.SDK_INT < 31 || pi.isImmutable))
            return pi
        }
        val (first, stoppedFirst) = launch()
        await("first foreground notification") { note() != null }
        val stale = action(requireNotNull(note()))
        val (second, stoppedSecond) = launch()
        await("updated foreground notification") { note()?.let { action(it) != stale } == true }
        val both = action(requireNotNull(note()))
        try { stale.send() } catch (_: PendingIntent.CanceledException) { }
        check(onMain { WebTaskService.isLive(first) && WebTaskService.isLive(second) })
        onMain { WebTaskService.end(a, first) }
        check(stoppedFirst.poll(5, TimeUnit.SECONDS) == "stopped" && stoppedSecond.peek() == null)
        // Notification updates traverse system_server. Wait for the exact, last-page snapshot.
        await("last page notification") { note()?.let { action(it) != both } == true }
        action(requireNotNull(note())).send()
        check(stoppedSecond.poll(5, TimeUnit.SECONDS) == "stopped") { "notification action did not stop the page" }
        check(onMain { !WebTaskService.isLive(second) && !WebTaskService.hasLiveTask() })
        await("notification removal") { note() == null }
    }

    private fun await(label: String, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 8_000L
        do { if (condition()) return; SystemClock.sleep(40) } while (SystemClock.elapsedRealtime() < deadline)
        error("timed out: $label")
    }

    private fun <T> onMain(action: () -> T): T {
        var result: Result<T>? = null
        runner.runOnMainSync { result = runCatching(action) }
        return requireNotNull(result).getOrThrow()
    }
}
