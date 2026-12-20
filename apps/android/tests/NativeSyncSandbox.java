package dev.narrafork.connector;

import android.Manifest;
import android.app.KeyguardManager;
import android.app.Notification;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.job.JobInfo;
import android.app.job.JobScheduler;
import android.content.Context;
import android.os.Build;
import android.os.PowerManager;
import android.os.SystemClock;
import android.os.UserManager;
import java.time.Duration;
import java.util.List;
import org.json.JSONArray;
import org.json.JSONObject;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.LooperMode;
import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

/** Uses Android's actual JobInfo, channel, notification and PendingIntent classes, with local
 * sandbox system services. This is not evidence of network traffic or OEM scheduling. */
@RunWith(RobolectricTestRunner.class)
@Config(manifest = Config.NONE, sdk = {28, 34}, qualifiers = "en")
@LooperMode(LooperMode.Mode.PAUSED)
@org.robolectric.annotation.ConscryptMode(org.robolectric.annotation.ConscryptMode.Mode.OFF) // No TLS in this offline fixture.
public class NativeSyncSandbox {
    static final String ID = "0123456789abcdef0123456789abcdef";
    static final String OTHER = "fedcba9876543210fedcba9876543210";
    static final Server SERVER = new Server(OTHER, "Fixture", "https://fixture.invalid/", ID, true, 7L, "private-user", null, false);
    Context app;
    NotificationManager manager;
    HostNotifications host;

    @Before public void create() {
        app = RuntimeEnvironment.getApplication();
        shadowOf(RuntimeEnvironment.getApplication()).grantPermissions(Manifest.permission.POST_NOTIFICATIONS, Manifest.permission.RECEIVE_BOOT_COMPLETED);
        shadowOf(app.getSystemService(UserManager.class)).setUserUnlocked(true);
        shadowOf(app.getSystemService(PowerManager.class)).setIsInteractive(true);
        shadowOf(app.getSystemService(KeyguardManager.class)).setIsDeviceLocked(false);
        manager = app.getSystemService(NotificationManager.class);
        shadowOf(manager).setNotificationsEnabled(true);
        host = new HostNotifications(app);
        host.ensureChannel();
        assertTrue(host.allowed());
    }

    JSONObject item(String detail) throws Exception {
        String kind = List.of("done", "chat", "review").contains(detail) ? detail : "waiting";
        return new JSONObject().put("actionId", ID).put("kind", kind).put("detail", detail)
                .put("sound", false).put("canDecide", true).put("requestLabel", "Read #01234567")
                .put("body", "private-content");
    }
    Notification card() {
        assertEquals(1, manager.getActiveNotifications().length);
        Notification n = manager.getActiveNotifications()[0].getNotification();
        assertEquals(Notification.VISIBILITY_SECRET, n.visibility);
        assertEquals(0, n.flags & (Notification.FLAG_FOREGROUND_SERVICE | Notification.FLAG_ONGOING_EVENT));
        assertNotNull(n.contentIntent); assertNotNull(n.deleteIntent);
        assertFalse(n.extras.toString().contains("private-user"));
        assertFalse(n.extras.toString().contains("private-content"));
        assertNull(manager.getNotificationChannel(n.getChannelId()).getSound());
        return n;
    }

    // Stub only the JNI/vault boundaries for this lifecycle check, never the job, host or OS cards.
    @org.robolectric.annotation.Implements(value=CoreClient.class, isInAndroidSdk=false)
    public static class TestCore {
        static final java.util.List<String> calls = new java.util.ArrayList<>();
        static boolean verified;
        static int polls;
        @org.robolectric.annotation.Implementation protected void __constructor__(Context c) {}
        @org.robolectric.annotation.Implementation protected void close() { calls.add("close"); }
        @org.robolectric.annotation.Implementation protected void restore(String id, long epoch, byte[] token, boolean consent,
                kotlin.jvm.functions.Function1<Integer, kotlin.Unit> done) {
            assertTrue(consent); assertEquals(OTHER, id); assertEquals(7L, epoch);
            assertArrayEquals(new byte[] {9}, token); java.util.Arrays.fill(token, (byte)0);
            calls.add("restore"); verified=true; done.invoke(0);
        }
        @org.robolectric.annotation.Implementation protected void nativeRequest(JSONObject cmd,
                kotlin.jvm.functions.Function1<JSONObject, kotlin.Unit> done) throws Exception { request(cmd, done); }
        @org.robolectric.annotation.Implementation protected void request(JSONObject cmd,
                kotlin.jvm.functions.Function1<JSONObject, kotlin.Unit> done) throws Exception {
            String op=cmd.getString("op"); calls.add(op); Object data=new JSONObject();
            switch (op) {
                case "device.update":
                    assertFalse(cmd.getBoolean("foreground")); assertFalse(cmd.getBoolean("locked"));
                    assertTrue(cmd.getBoolean("online")); assertTrue(cmd.getBoolean("eligible")); break;
                case "list":
                    data=new JSONArray().put(new JSONObject().put("id", OTHER).put("url", SERVER.getUrl())
                        .put("name", "Fixture").put("authEpoch", 7).put("selected", true).put("profile", ID).put("userId", "fixture")); break;
                case "device.scope":
                    assertTrue(cmd.getBoolean("selected")); assertEquals(0,cmd.getInt("visiblePanes"));
                    assertFalse(cmd.has("verified")); break;
                case "policy.get":
                    assertEquals("server",cmd.getString("scope"));
                    JSONObject yes=new JSONObject().put("value",true);
                    data=new JSONObject().put("serverId", OTHER).put("settings",new JSONObject().put("background",yes)
                        .put("status",yes).put("cacheMessages",yes)); break;
                case "service.status": data=new JSONObject().put("verified", verified).put("authEpoch",7); break;
                case "service.actions":
                    assertTrue(verified); assertEquals(7,cmd.getInt("authEpoch")); assertEquals(OTHER,cmd.getString("serverId"));
                    data=++polls==1 ? new JSONObject().put("notifications",new JSONArray().put(new JSONObject()
                        .put("kind","done").put("detail","done").put("actionId",ID)))
                        : new JSONObject().put("withdrawnActionIds",new JSONArray().put(ID)); break;
                default: throw new AssertionError("unexpected job operation: "+op);
            }
            done.invoke(new JSONObject().put("ok",true).put("data",data));
        }
    }
    @org.robolectric.annotation.Implements(value=PlatformSecrets.class, isInAndroidSdk=false)
    public static class TestVault {
        @org.robolectric.annotation.Implementation protected void __constructor__(Context c) {}
        @org.robolectric.annotation.Implementation protected byte[] loadSession(String id, long epoch) {
            assertEquals(OTHER,id); assertEquals(7,epoch); return new byte[] {9};
        }
        @org.robolectric.annotation.Implementation protected byte[] cacheKey(String id, long epoch) {
            throw new AssertionError("status-only job mounted a message cache");
        }
    }
    private void flushNotifications() throws Exception {
        HostNotificationsKt.getNoticeIo().submit(() -> {}).get(5, java.util.concurrent.TimeUnit.SECONDS);
        shadowOf(android.os.Looper.getMainLooper()).idle();
    }
    @Test @Config(shadows={TestCore.class, TestVault.class})
    public void coldWindowChecksFactsAndRestoresThenDrainsAndWithdrawsUntilStopped() throws Exception {
        TestCore.calls.clear(); TestCore.verified=false; TestCore.polls=0;
        android.net.ConnectivityManager cm=app.getSystemService(android.net.ConnectivityManager.class);
        shadowOf(cm).setActiveNetworkInfo(org.robolectric.shadows.ShadowNetworkInfo.newInstance(
                android.net.NetworkInfo.DetailedState.CONNECTED,android.net.ConnectivityManager.TYPE_WIFI,0,true,true));
        android.net.NetworkCapabilities caps=org.robolectric.shadows.ShadowNetworkCapabilities.newInstance();
        shadowOf(caps).addCapability(android.net.NetworkCapabilities.NET_CAPABILITY_INTERNET);
        shadowOf(cm).setNetworkCapabilities(cm.getActiveNetwork(),caps);
        android.app.job.JobParameters params=org.robolectric.shadow.api.Shadow.newInstanceOf(android.app.job.JobParameters.class);
        org.robolectric.util.ReflectionHelpers.setField(params,"jobId",NativeSyncJob.JOB_ID);
        org.robolectric.android.controller.ServiceController<NativeSyncJob> controller=org.robolectric.Robolectric.buildService(NativeSyncJob.class).create();
        try {
            NativeSyncJob job=controller.get();
            assertTrue(job.onStartJob(params));
            flushNotifications(); flushNotifications();
            assertEquals(List.of("device.update","list","device.scope","policy.get"),TestCore.calls.subList(0,4));
            assertTrue(TestCore.calls.indexOf("restore") < TestCore.calls.indexOf("service.actions"));
            assertEquals(1,TestCore.polls); assertNotNull(card());
            shadowOf(android.os.Looper.getMainLooper()).idleFor(Duration.ofSeconds(5));
            flushNotifications(); assertEquals(2, TestCore.polls);
            assertEquals(0,manager.getActiveNotifications().length);
            assertFalse(job.onStopJob(params)); assertEquals("close",TestCore.calls.get(TestCore.calls.size()-1));
            shadowOf(android.os.Looper.getMainLooper()).idleFor(Duration.ofMinutes(1));
            assertEquals(2,TestCore.polls);
            assertFalse(shadowOf(job).getIsJobFinished()); // Android already stopped this window.
        } finally { controller.destroy(); }
    }

    @Test public void scheduledNativeWindowIsPersistedConstrainedAndIndependentOfNotifications() {
        shadowOf(manager).setNotificationsEnabled(false);
        assertFalse(host.allowed());
        assertTrue(NativeSyncJob.Companion.schedule(app, true));
        JobScheduler scheduler = app.getSystemService(JobScheduler.class);
        JobInfo job = scheduler.getPendingJob(NativeSyncJob.JOB_ID);
        assertEquals(NativeSyncJob.class.getName(), job.getService().getClassName());
        assertTrue(job.isPeriodic()); assertTrue(job.isPersisted());
        assertEquals(JobInfo.NETWORK_TYPE_ANY, job.getNetworkType());
        assertTrue(NativeSyncJob.Companion.schedule(app, true));
        assertEquals(1, scheduler.getAllPendingJobs().size());
        assertTrue(NativeSyncJob.Companion.schedule(app, false));
        assertNull(scheduler.getPendingJob(NativeSyncJob.JOB_ID));
        assertEquals(0, manager.getActiveNotifications().length);
        assertTrue(NativeSyncJobKt.syncEligible(app, false, true, false, true));
        assertFalse(NativeSyncJobKt.syncEligible(app, false, true, true, true));
        assertFalse(NativeSyncJobKt.syncEligible(app, true, false, false, false));
    }

    @Test public void nonPermissionEventsNeverInheritApprovalButtons() throws Exception {
        for(String detail : List.of("done", "question", "plan", "outline", "chat", "review")) {
            assertTrue(host.post$main(SERVER, item(detail)));
            Notification n = card();
            assertTrue(n.actions == null || n.actions.length == 0);
            assertTrue(host.dismiss$main(ID));
            assertNull(host.takePendingAction$main());
        }
        assertTrue(host.post$main(SERVER, item("permission").put("requestLabel", "Bash #bad")));
        Notification invalid = card();
        assertTrue(invalid.actions == null || invalid.actions.length == 0);
    }

    @Test public void buttonsAreSingleUseAndMutuallyExclusive() throws Exception {
        assertTrue(host.post$main(SERVER, item("permission")));
        Notification n = card();
        assertTrue(n.extras.getString(Notification.EXTRA_TEXT).contains("Read #01234567"));
        assertEquals(2, n.actions.length);
        assertNotEquals(n.actions[0].actionIntent, n.actions[1].actionIntent);
        for (Notification.Action action : n.actions) {
            PendingIntent p = action.actionIntent;
            assertTrue(shadowOf(p).isActivity());
            assertEquals(NotificationOpenActivity.class.getName(), shadowOf(p).getSavedIntent().getComponent().getClassName());
            assertNull(shadowOf(p).getSavedIntent().getExtras());
            assertEquals(PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_ONE_SHOT,
                shadowOf(p).getFlags() & (PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_ONE_SHOT));
            if (Build.VERSION.SDK_INT >= 31) assertTrue(action.isAuthenticationRequired());
        }
        assertFalse(host.post$main(SERVER, item("permission")));
        assertTrue(host.recordOpen$main(shadowOf(n.actions[0].actionIntent).getSavedIntent().getAction()));
        assertFalse(host.recordOpen$main(NoticeId.DENY + ID));
        assertFalse(host.recordOpen$main(NoticeId.OPEN + ID));
        assertFalse(host.dismiss$main(ID));
        NoticeOpen choice = host.takePendingAction$main();
        assertEquals("approve", choice.getVerb()); assertTrue(choice.canDecide(SERVER, SystemClock.elapsedRealtime()));
        assertNull(host.takePendingAction$main());
        assertEquals(0, manager.getActiveNotifications().length);
    }

    @Test public void withdrawnLockedExpiredAndColdButtonsCannotDecide() throws Exception {
        assertTrue(host.post$main(SERVER, item("permission")));
        shadowOf(app.getSystemService(KeyguardManager.class)).setIsDeviceLocked(true);
        assertFalse(host.recordOpen$main(NoticeId.APPROVE + ID));
        shadowOf(app.getSystemService(KeyguardManager.class)).setIsDeviceLocked(false);
        host.deliver$main(SERVER, new JSONObject().put("withdrawnActionIds", new JSONArray().put(ID))
                .put("notifications", new JSONArray().put(item("permission"))));
        assertEquals(0, manager.getActiveNotifications().length);
        assertFalse(host.recordOpen$main(NoticeId.APPROVE + ID));
        assertTrue(host.post$main(SERVER, item("permission")));
        org.robolectric.shadows.ShadowSystemClock.advanceBy(Duration.ofMinutes(6));
        assertTrue(host.recordOpen$main(NoticeId.DENY + ID));
        assertTrue(host.takePendingAction$main().getExpiredButton());
        assertTrue(host.post$main(SERVER, item("permission")));
        assertTrue(host.recordOpen$main(NoticeId.DENY + ID));
        host.revokeChoices$main();
        assertTrue(host.takePendingAction$main().getExpiredButton());
        assertTrue(host.cancelServer(OTHER, 7L));
        assertFalse(host.post$main(SERVER, item("permission")));
    }
}
