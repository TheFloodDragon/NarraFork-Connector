package dev.narrafork.connector

import android.Manifest
import android.app.Activity
import android.app.KeyguardManager
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Looper
import android.os.SystemClock
import java.time.Duration
import android.os.UserManager
import org.junit.Assert.*
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.ConscryptMode
import org.robolectric.annotation.LooperMode

/** Real Android notification/PendingIntent shadows; no JNI, server, credentials or delivery claim. */
@RunWith(RobolectricTestRunner::class)
@Config(manifest = Config.NONE, sdk = [28, 34], qualifiers = "en")
@LooperMode(LooperMode.Mode.PAUSED)
@ConscryptMode(ConscryptMode.Mode.OFF) // No TLS is exercised; the reviewed cache has no Linux arm64 Conscrypt JNI.
class HostNotificationsSandbox {
    private val serverA = "0".repeat(32)
    private val serverB = "1".repeat(32)
    private val noticeA = "2".repeat(32)
    private val noticeB = "3".repeat(32)
    private val quickA = "4".repeat(32)
    private val quickB = "5".repeat(32)
    private lateinit var app: Context
    private lateinit var manager: NotificationManager
    private lateinit var host: HostNotifications
    private val outline get() = NoticeContent("outline", true, NoticeQuick(quickA, "confirmOutline", "合成摘要：调整 2 步"))
    private val plan get() = NoticeContent("plan", false, NoticeQuick(quickB, "executeDraft", "Synthetic summary: adjust two steps"))
    private fun note(id: String = noticeA) = shadowOf(manager).getNotification(id, 1)
    private fun post(id: String = noticeA, server: String = serverA, epoch: Long = 7, content: NoticeContent = outline,
                     sound: Boolean = false, version: Long = host.deliveryVersion) = host.post(server, id, sound, epoch, content, version)

    @Before fun setup() {
        app = RuntimeEnvironment.getApplication()
        shadowOf(RuntimeEnvironment.getApplication()).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        shadowOf(app.getSystemService(UserManager::class.java)).setUserUnlocked(true)
        shadowOf(app.getSystemService(KeyguardManager::class.java)).apply { setIsDeviceLocked(false); setKeyguardLocked(false) }
        manager = app.getSystemService(NotificationManager::class.java)
        shadowOf(manager).setNotificationsEnabled(true)
        host = HostNotifications(app)
        host.withdrawAll()
        for (name in listOf("nf.host.notifications.v1", "nf.host.notification-retirements.v1", "nf.host.notification-decisions.v1"))
            app.getSharedPreferences(name, Context.MODE_PRIVATE).edit().clear().commit()
        assertTrue(host.setEnabled(true)); host.setPostingAllowed(true)
    }

    @Test fun fullOpaqueTagsAndIndependentPrivateImmutableOneShotHandles() {
        assertTrue(post()); assertTrue(post(noticeB, serverB, content = plan))
        val a = note(); val b = note(noticeB)
        assertNotNull(a); assertNotNull(b); assertEquals(2, shadowOf(manager).size())
        assertEquals(Notification.VISIBILITY_SECRET, a.visibility)
        assertEquals("大纲变更待处理\n合成摘要：调整 2 步", a.extras.getCharSequence(Notification.EXTRA_TEXT).toString())
        assertEquals("同意变更", a.actions.single().title.toString())
        assertEquals("Execute draft", b.actions.single().title.toString())
        assertNotEquals(a.contentIntent, a.actions.single().actionIntent)
        assertNotEquals(a.deleteIntent, a.actions.single().actionIntent)
        assertNotEquals(a.actions.single().actionIntent, b.actions.single().actionIntent)
        for (pending in listOf(a.contentIntent, a.deleteIntent, a.actions.single().actionIntent, b.actions.single().actionIntent)) {
            val shadow = shadowOf(pending)
            assertTrue(shadow.isImmutable)
            assertTrue(shadow.flags and PendingIntent.FLAG_ONE_SHOT != 0)
            val target = shadow.savedIntent
            assertNull(target.data); assertNull(target.extras)
            assertEquals(app.packageName, target.component!!.packageName)
            assertFalse(target.action!!.contains("摘要")); assertFalse(target.action!!.contains(serverA))
        }
        assertEquals(NotificationOpenActivity::class.java.name, shadowOf(a.actions.single().actionIntent).savedIntent.component!!.className)
        assertEquals(NotificationDismissReceiver::class.java.name, shadowOf(a.deleteIntent).savedIntent.component!!.className)
        if (Build.VERSION.SDK_INT >= 31) assertTrue(a.actions.single().isAuthenticationRequired)
        val index = app.getSharedPreferences("nf.host.notifications.v1", Context.MODE_PRIVATE)
        assertFalse(index.all.values.joinToString().contains("合成摘要"))
    }

    @Test fun oneShotDecisionIsConsumedBeforeHandoffAndNeverReissuedForAnUnknownResult() {
        assertTrue(post())
        val pending = note().actions.single().actionIntent
        pending.send(app, 0, Intent().setAction("attacker-route").putExtra("serverId", serverB))
        val intent = shadowOf(RuntimeEnvironment.getApplication()).nextStartedActivity
        assertEquals(NoticeId.DECIDE + quickA, intent.action)
        assertNull(intent.getStringExtra("serverId"))
        assertTrue(host.recordDecision(intent.action))
        assertFalse(host.recordDecision(intent.action))
        assertThrows(PendingIntent.CanceledException::class.java) { pending.send() }
        val decision = host.takePendingDecision()!!
        assertEquals(serverA, decision.serverId); assertEquals(7L, decision.epoch)
        assertEquals(noticeA, decision.noticeId); assertEquals(quickA, decision.actionId)
        assertNull(host.takePendingDecision()); assertNull(host.takePendingAction())
        assertNull(note())
        assertTrue(post())
        assertTrue(note().actions == null || note().actions.isEmpty())
        assertFalse(note().extras.getCharSequence(Notification.EXTRA_TEXT).toString().contains("合成摘要"))
    }

    @Test fun openingTheBodyOrDismissingNeverCreatesADecision() {
        assertTrue(post())
        val button = note().actions.single().actionIntent
        assertTrue(host.recordOpen(NoticeId.OPEN + noticeA))
        assertNull(host.takePendingDecision())
        val view = requireNotNull(host.takePendingAction())
        assertEquals(noticeA, view.id)
        assertNull(view.verb)
        assertNull(host.takePendingAction()); assertNull(note())
        assertTrue(shadowOf(button).isCanceled)
        assertFalse(host.recordDecision(NoticeId.DECIDE + quickA))
        assertTrue(app.getSharedPreferences("nf.host.notification-decisions.v1", Context.MODE_PRIVATE).all.isEmpty())
        assertTrue(post())
        assertTrue(host.cancel(noticeA)); assertNull(host.takePendingDecision()); assertNull(host.takePendingAction())
        assertFalse(host.recordDecision(NoticeId.DECIDE + quickA))
    }

    @Test fun deviceSwitchWithdrawsAllThreeHandlesAndRejectsStaleQueuedPosts() {
        assertTrue(post())
        val a = note(); val version = host.deliveryVersion
        assertTrue(host.setEnabled(false)); assertNull(note())
        for (pending in listOf(a.contentIntent, a.deleteIntent, a.actions.single().actionIntent)) assertTrue(shadowOf(pending).isCanceled)
        assertFalse(host.recordDecision(NoticeId.DECIDE + quickA)); assertFalse(post())
        val reopened = HostNotifications(app).apply { setPostingAllowed(true) }
        assertFalse(reopened.post(serverA, noticeA, false, 7, outline))
        assertTrue(host.setEnabled(true))
        assertFalse(post(version = version))
        assertTrue(post()) // Turning off did not retire the server identity or destroy its inbox.
    }

    @Test fun serverWithdrawalAndIdentityRetirementNeverAffectAnotherServer() {
        assertTrue(post()); assertTrue(post(noticeB, serverB, content = plan))
        assertTrue(host.withdrawServer(serverA))
        assertNull(note()); assertNotNull(note(noticeB)); assertFalse(host.recordDecision(NoticeId.DECIDE + quickA))
        assertTrue(post())
        assertTrue(host.cancelServer(serverA, 7))
        assertNull(note()); assertNotNull(note(noticeB))
        assertFalse(post(epoch = 6)); assertFalse(post(epoch = 7)); assertTrue(post(epoch = 8))
        assertTrue(host.recordDecision(NoticeId.DECIDE + quickB))
        assertEquals(serverB, host.takePendingDecision()!!.serverId)
    }

    @Test fun locksPermissionsAndForegroundLossFailClosedWithoutRequestingPermission() {
        val keyguard = shadowOf(app.getSystemService(KeyguardManager::class.java))
        keyguard.setIsDeviceLocked(true); assertFalse(post())
        keyguard.setIsDeviceLocked(false); keyguard.setKeyguardLocked(true); assertFalse(post())
        keyguard.setKeyguardLocked(false)
        shadowOf(app.getSystemService(UserManager::class.java)).setUserUnlocked(false); assertFalse(post())
        shadowOf(app.getSystemService(UserManager::class.java)).setUserUnlocked(true)
        shadowOf(manager).setNotificationsEnabled(false); assertFalse(host.permissionGranted()); assertFalse(post())
        shadowOf(manager).setNotificationsEnabled(true)
        if (Build.VERSION.SDK_INT >= 33) {
            shadowOf(RuntimeEnvironment.getApplication()).denyPermissions(Manifest.permission.POST_NOTIFICATIONS)
            assertFalse(post()); assertFalse(host.permissionGranted())
            val activity = Robolectric.buildActivity(Activity::class.java).setup()
            host.requestPermission(activity.get()) // Only an explicit settings gesture can request this.
            activity.pause().stop().destroy()
            shadowOf(RuntimeEnvironment.getApplication()).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        }
        host.setPostingAllowed(false); assertFalse(post()); host.setPostingAllowed(true)
        assertTrue(post()); keyguard.setIsDeviceLocked(true)
        assertFalse(host.recordDecision(NoticeId.DECIDE + quickA)); assertFalse(host.recordOpen(NoticeId.OPEN + noticeA))
        assertTrue(host.withdrawAll()); assertNull(note()); assertNull(host.takePendingDecision())
    }

    @Test fun expiredHandoffsAreReportedButNeverKeptForAutomaticSubmission() {
        assertTrue(post())
        assertTrue(host.recordDecision(NoticeId.DECIDE + quickA))
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(12))
        val expired = host.takePendingDecision()!!
        assertFalse(expired.fresh(SystemClock.elapsedRealtime()))
        assertNull(host.takePendingDecision())
        assertFalse(host.recordDecision(NoticeId.DECIDE + quickA))
    }

    @Test fun repeatedPostsAndFixedSilentResultsDoNotRestoreAnApprovalButton() {
        assertTrue(post(sound = true)); assertEquals("nf.inbox.approvals.v1", note().channelId)
        assertTrue(post(sound = true)); assertEquals(1, shadowOf(manager).size())
        assertTrue(host.recordDecision(NoticeId.DECIDE + quickA)); val decision = host.takePendingDecision()!!
        assertTrue(post(content = NoticeContent("result", false, result = NoticeDecision.result("unknown", false))))
        val result = note()
        assertEquals("nf.inbox.silent.v1", result.channelId)
        assertNull(manager.getNotificationChannel(result.channelId).sound)
        assertFalse(manager.getNotificationChannel(result.channelId).shouldVibrate())
        assertTrue(result.actions == null || result.actions.isEmpty())
        assertTrue(result.extras.getCharSequence(Notification.EXTRA_TEXT).toString().contains("No retry"))
        assertFalse(host.recordDecision(NoticeId.DECIDE + decision.actionId)); assertNull(host.takePendingDecision())
    }
}
