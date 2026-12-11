package dev.narrafork.connector;

import android.Manifest;
import android.app.Activity;
import android.app.Notification;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.Looper;
import android.os.PowerManager;
import android.os.UserManager;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import kotlin.Unit;
import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.LooperMode;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.android.controller.ServiceController;
import org.robolectric.shadows.ShadowService;
import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

// Stand-in only for the engine boundary: no JNI, WebView, fake service, or mock notification.
class BrowserEdition {
    static final boolean bundled = false;
    static final List<String> closed = new ArrayList<>();
    static boolean canStartTask(Context context, String token) { return true; }
    static void ownerStopped(Context context, String token) { closed.add(token); }
}

@RunWith(RobolectricTestRunner.class)
@Config(manifest = Config.NONE, sdk = {28, 34}, qualifiers = "en")
@LooperMode(LooperMode.Mode.PAUSED)
public class WebTaskServiceSandbox {
    static final String A = "0123456789abcdef0123456789abcdef";
    static final String B = "fedcba9876543210fedcba9876543210";
    final List<String> events = new ArrayList<>();
    ActivityController<Activity> activity;
    ServiceController<WebTaskService> service;
    int startId;

    @Before public void setup() {
        BrowserEdition.closed.clear();
        Activity a = (activity = Robolectric.buildActivity(Activity.class).setup()).get();
        shadowOf(RuntimeEnvironment.getApplication()).grantPermissions(Manifest.permission.POST_NOTIFICATIONS,
                a.getPackageName() + ".permission.STOP_WEB_TASK");
        shadowOf(a.getSystemService(UserManager.class)).setUserUnlocked(true);
        shadowOf(a.getSystemService(PowerManager.class)).setIsScreenOn(true);
        a.setContentView(new android.widget.FrameLayout(a));
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(32));
        assertTrue("fixture window must be attached", a.getWindow().getDecorView().isAttachedToWindow());
        assertEquals("fixture window must be visible", android.view.View.VISIBLE, a.getWindow().getDecorView().getWindowVisibility());
        assertTrue("fixture notifications should be enabled", a.getSystemService(NotificationManager.class).areNotificationsEnabled());
        service = Robolectric.buildService(WebTaskService.class).create();
    }
    @After public void cleanup() {
        if (service != null) service.destroy();
        idle();
        activity.pause().stop().destroy();
    }
    static void idle() { shadowOf(Looper.getMainLooper()).idle(); }
    Unit event(String name) {
        assertSame(Looper.getMainLooper(), Looper.myLooper()); events.add(name); return Unit.INSTANCE;
    }
    void begin(String token) {
        WebTaskService.Companion.begin(activity.get(), token, () -> event("ready:" + token),
                () -> event("stop:" + token), () -> event("deny:" + token));
    }
    Intent takeStart() { return shadowOf(RuntimeEnvironment.getApplication()).getNextStartedService(); }
    void deliver(Intent start) {
        assertNotNull("no startForegroundService from visible activity: " + events, start);
        assertEquals(WebTaskService.class.getName(), start.getComponent().getClassName());
        assertEquals(Service.START_NOT_STICKY, service.get().onStartCommand(start, 0, ++startId));
        idle();
    }
    ShadowService foreground() { return shadowOf((Service)service.get()); }
    Notification notice() {
        Notification note = foreground().getLastForegroundNotification();
        assertNotNull(note); assertTrue(foreground().isLastForegroundNotificationAttached());
        assertNull(note.contentIntent); assertNull(note.fullScreenIntent); assertEquals(1, note.actions.length);
        assertEquals(Notification.VISIBILITY_SECRET, note.visibility);
        assertEquals("Web page tasks are running", note.extras.getCharSequence(Notification.EXTRA_TEXT).toString());
        assertEquals("Close all current pages", note.actions[0].title.toString());
        assertNotNull(activity.get().getSystemService(NotificationManager.class).getNotificationChannel(note.getChannelId()));
        if (Build.VERSION.SDK_INT >= 34) {
            assertEquals(ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE, service.get().getForegroundServiceType());
        }
        return note;
    }
    boolean live(String token) { return WebTaskService.Companion.isLive(token); }

    @Test public void visibleDispatchThenHomeDoesNotCancelTheHandshake() throws Exception {
        begin(A); Intent start = takeStart(); assertTrue(events.isEmpty());
        activity.pause().stop();
        deliver(start);
        assertEquals(List.of("ready:" + A), events); assertTrue(live(A));
        notice().actions[0].actionIntent.send(); idle();
        assertEquals(List.of("ready:" + A, "stop:" + A), events);
        assertEquals(List.of(A), BrowserEdition.closed); assertFalse(live(A));
        assertEquals(startId, foreground().getStopSelfResultId());
        activity.restart().start().resume().visible();
        assertNull(takeStart());
    }

    @Test public void oldActionAndEndCannotStopANewerGeneration() throws Exception {
        begin(A); deliver(takeStart()); PendingIntent stale = notice().actions[0].actionIntent;
        begin(B); deliver(takeStart()); assertTrue(live(A)); assertTrue(live(B));
        assertTrue(shadowOf(stale).isCanceled());
        try { stale.send(); } catch (PendingIntent.CanceledException expected) { }
        idle(); assertTrue(live(A)); assertTrue(live(B));
        WebTaskService.Companion.end(activity.get(), A); idle();
        assertFalse(live(A)); assertTrue(live(B)); assertFalse(foreground().isStoppedBySelf());
        WebTaskService.Companion.end(activity.get(), A);
        assertTrue(live(B)); notice().actions[0].actionIntent.send(); idle();
        assertFalse(live(B)); assertEquals(List.of(A, B), BrowserEdition.closed);
        assertEquals(startId, foreground().getStopSelfResultId()); assertNull(takeStart());
    }

    @Test public void cancelBeforeDeliveryNeverGrants() {
        begin(A); Intent start = takeStart(); WebTaskService.Companion.end(activity.get(), A);
        deliver(start); assertFalse(live(A)); assertEquals(List.of("stop:" + A), events);
        assertFalse(WebTaskService.Companion.hasLiveTask()); assertNull(takeStart());
    }

    @Test public void lateDeliveryNeverGrants() {
        begin(A); Intent start = takeStart(); shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(12));
        deliver(start); assertFalse(live(A)); assertEquals(List.of("deny:" + A), events);
        assertFalse(WebTaskService.Companion.hasLiveTask()); assertNull(takeStart());
    }

    @Test public void screenOffBetweenDispatchAndDeliveryClosesWithoutGrant() {
        begin(A); Intent start = takeStart();
        shadowOf(activity.get().getSystemService(PowerManager.class)).setIsScreenOn(false);
        deliver(start); assertFalse(live(A)); assertEquals(List.of("stop:" + A), events);
        assertEquals(List.of(A), BrowserEdition.closed); assertNull(takeStart());
    }

    @Test public void lockedAtStartAndDisabledNotificationsDoNotLaunch() {
        PowerManager power = activity.get().getSystemService(PowerManager.class);
        shadowOf(power).setIsScreenOn(false); begin(A); assertNull(takeStart());
        assertEquals(List.of("stop:" + A), events); assertEquals(List.of(A), BrowserEdition.closed);
        shadowOf(power).setIsScreenOn(true);
        shadowOf(activity.get().getSystemService(NotificationManager.class)).setNotificationsEnabled(false);
        begin(B); assertNull(takeStart()); assertFalse(live(B)); assertEquals(List.of("stop:" + A, "deny:" + B), events);
    }

    @Test public void notificationBlockWhileRunningRevokesQuietPage() {
        begin(A); deliver(takeStart()); assertTrue(WebTaskService.Companion.holdsGrant(A));
        shadowOf(activity.get().getSystemService(NotificationManager.class)).setNotificationsEnabled(false);
        if (Build.VERSION.SDK_INT >= 29) activity.get().sendBroadcast(new Intent(NotificationManager.ACTION_APP_BLOCK_STATE_CHANGED));
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(1100));
        assertEquals(List.of("ready:" + A, "stop:" + A), events); assertFalse(live(A));
        assertFalse(WebTaskService.Companion.holdsGrant(A)); assertEquals(List.of(A), BrowserEdition.closed);
    }

    @Test public void renderingLeaseLossIsNotAnExplicitUserClose() throws Exception {
        WebTaskService.Companion.beginForRendering(activity.get(), A, () -> event("ready:" + A),
                () -> event("stop:" + A), () -> event("deny:" + A), () -> event("close:" + A));
        deliver(takeStart());
        NotificationManager manager = activity.get().getSystemService(NotificationManager.class);
        shadowOf(manager).setNotificationsEnabled(false);
        if (Build.VERSION.SDK_INT >= 29) activity.get().sendBroadcast(new Intent(NotificationManager.ACTION_APP_BLOCK_STATE_CHANGED));
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(1100));
        assertFalse(live(A));
        assertEquals(List.of("ready:" + A, "stop:" + A), events);

        shadowOf(manager).setNotificationsEnabled(true);
        WebTaskService.Companion.beginForRendering(activity.get(), B, () -> event("ready:" + B),
                () -> event("stop:" + B), () -> event("deny:" + B), () -> event("close:" + B));
        deliver(takeStart());
        notice().actions[0].actionIntent.send(); idle();
        assertFalse(live(B));
        assertEquals(List.of("ready:" + A, "stop:" + A, "ready:" + B, "close:" + B), events);
    }
    @Test public void redeliveryFromDeadServiceNeverReopensPage() {
        begin(A); Intent retry = takeStart(); assertNotNull(retry);
        assertEquals(Service.START_NOT_STICKY, service.get().onStartCommand(retry, Service.START_FLAG_RETRY, ++startId));
        idle(); assertEquals(List.of("stop:" + A), events); assertFalse(live(A));
        assertEquals(List.of(A), BrowserEdition.closed); assertNull(takeStart());
    }

    @Test public void destructionRevokesAndDoesNotRelaunch() {
        begin(A); deliver(takeStart()); assertTrue(live(A));
        service.destroy(); service = null; idle();
        assertEquals(List.of("ready:" + A, "stop:" + A), events); assertFalse(live(A));
        assertEquals(List.of(A), BrowserEdition.closed); assertNull(takeStart());
    }
}
