package dev.narrafork.connector

import android.Manifest
import android.app.Activity
import android.app.Instrumentation
import android.app.Notification
import android.app.NotificationManager
import android.app.job.JobInfo
import android.app.job.JobScheduler
import android.content.ComponentName
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.UUID

/** Run on a fresh, unlocked emulator: am instrument -w -r -e suite nativeSync -e expectedApi 28 ... */
class NativeSyncInstrumentation : Instrumentation() {
    private var arguments = Bundle()
    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        this.arguments = arguments?.let(::Bundle) ?: Bundle()
        start()
    }
    override fun onStart() { super.onStart(); NativeSyncCheck(this).runStandalone(arguments) }
}

internal class NativeSyncCheck(private val runner: Instrumentation) {
    private val app get() = runner.targetContext
    fun runStandalone(arguments: Bundle) {
        val expected = arguments.getString("expectedApi")?.toIntOrNull() ?: -1
        val result = runCatching {
            val store = File(app.noBackupFilesDir, "connector")
            check(!store.exists() || store.list()?.isEmpty() == true) { "fresh emulator app data required" }
            val a = runner.startActivitySync(requireNotNull(app.packageManager.getLaunchIntentForPackage(app.packageName)))
            try { exercise(a, expected) } finally { runner.runOnMainSync { a.finish() } }
        }
        val failure = result.exceptionOrNull()
        runner.finish(if (failure == null) Activity.RESULT_OK else Activity.RESULT_CANCELED, Bundle().apply {
            putString("stream", if (failure == null) "\nNF_NATIVE_SYNC_OK api=$expected\n"
                else "\nNF_NATIVE_SYNC_FAILED ${failure.javaClass.simpleName}: ${failure.message}\n")
        })
    }

    fun runOnFreshActivity(a: Activity) = exercise(a, 28)

    private fun exercise(a: Activity, expected: Int) {
        check(expected in setOf(28, 34, 36) && Build.VERSION.SDK_INT == expected)
        check(app.packageName == "dev.narrafork.connector.debug" && !a.isFinishing)
        val info = app.packageManager.getServiceInfo(ComponentName(app, NativeSyncJob::class.java), 0)
        check(!info.exported && info.permission == "android.permission.BIND_JOB_SERVICE" && info.processName == app.applicationInfo.processName)
        val nm = requireNotNull(app.getSystemService(NotificationManager::class.java))
        val scheduler = requireNotNull(app.getSystemService(JobScheduler::class.java))
        val notices = HostNotifications(app)
        val id = UUID.randomUUID().toString().replace("-", "")
        val server = Server("1".repeat(32), "Fixture", "https://fixture.invalid/", "2".repeat(32), true, 7, "fixture", null)
        val item = JSONObject().put("kind", "waiting").put("detail", "permission").put("actionId", id)
            .put("canDecide", true).put("requestLabel", "Read #${id.take(8)}").put("sound", false)
        try {
            check(NativeSyncJob.schedule(app, true))
            val job = requireNotNull(scheduler.getPendingJob(NativeSyncJob.JOB_ID))
            check(job.isPersisted && job.isPeriodic && job.networkType == JobInfo.NETWORK_TYPE_ANY)
            check(job.service == ComponentName(app, NativeSyncJob::class.java))
            check(nm.activeNotifications.none { it.notification.flags and Notification.FLAG_FOREGROUND_SERVICE != 0 })
            notices.ensureChannel()
            if (Build.VERSION.SDK_INT >= 33 && app.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                check(!notices.allowed() && !notices.post(server, item))
                return
            }
            check(notices.post(server, item))
            fun note() = nm.activeNotifications.singleOrNull { it.tag == id }?.notification
            await { note() != null }
            val n = requireNotNull(note())
            check(n.visibility == Notification.VISIBILITY_SECRET && n.contentIntent != null && n.deleteIntent != null)
            check(n.flags and (Notification.FLAG_FOREGROUND_SERVICE or Notification.FLAG_ONGOING_EVENT) == 0)
            check(n.actions.size == 2 && n.actions.map { it.actionIntent }.distinct().size == 2)
            check(n.actions.all { it.actionIntent.creatorPackage == app.packageName &&
                (Build.VERSION.SDK_INT < 31 || it.actionIntent.isImmutable && it.isAuthenticationRequired) })
            notices.deliver(server, JSONObject().put("withdrawnActionIds", JSONArray().put(id)))
            await { note() == null }
            check(!notices.recordOpen(NoticeId.APPROVE + id) && notices.takePendingAction() == null)
        } finally {
            notices.cancel(id)
            check(NativeSyncJob.schedule(app, false) && scheduler.getPendingJob(NativeSyncJob.JOB_ID) == null)
        }
    }

    private fun await(condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 8_000L
        do { if (condition()) return; SystemClock.sleep(40) } while (SystemClock.elapsedRealtime() < deadline)
        error("inbox notification state did not settle")
    }
}
