package dev.narrafork.connector;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.os.Looper;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import kotlin.Unit;
import kotlin.jvm.functions.Function0;
import kotlin.jvm.functions.Function1;
import kotlin.jvm.functions.Function2;
import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.util.ReflectionHelpers;
import static dev.narrafork.connector.ContinuityFakes.*;
import static org.junit.Assert.*;

/** Actual bundled MainActivity, task table and launch codec. No Binder service, Gecko runtime or network. */
@RunWith(RobolectricTestRunner.class)
@org.robolectric.annotation.ConscryptMode(org.robolectric.annotation.ConscryptMode.Mode.OFF)
@Config(sdk=28,manifest=Config.NONE,qualifiers="en-rUS-w390dp-h850dp-mdpi",shadows={
        Core.class,Features.class,BundledManagerTest.ProcessBoundary.class})
public class BundledManagerTest {
    private static final String CHILD="7".repeat(32);
    private static final Map<String,Grant> grants=new LinkedHashMap<>();
    private static final Map<String,Function1<Boolean,Unit>> listeners=new LinkedHashMap<>();
    private static final List<String> displays=new ArrayList<>();
    private static class Grant {
        String profile;
        List<String> tabs;
        String target;
        Function1<String,Unit> registered;
        Function2<List<String>,String,Unit> publish;
    }
    @Implements(value=BrowserEdition.class,isInAndroidSdk=false)
    public static class ProcessBoundary {
        @Implementation protected Function0<Unit> observeTask(Context context,String token,Function1<Boolean,Unit> listener) {
            listeners.put(token,listener);
            return ()->{listeners.remove(token);return Unit.INSTANCE;};
        }
        @Implementation protected void beginPage(Activity activity,String token,WebBackgroundMode mode,boolean warm,
                Function0<Unit> ready,Function0<Unit> ended,Function0<Unit> denied,String profile,
                Function1<String,Unit> registered,Function2<List<String>,String,Unit> publish) {
            assertFalse(grants.values().stream().anyMatch(g->profile.equals(g.profile)));
            assertTrue(grants.size()<2);
            Grant g=new Grant();g.profile=profile;g.registered=registered;g.publish=publish;
            grants.put(token,g);ready.invoke();
        }
        @Implementation protected boolean holdsPageGrant(String token) { return grants.containsKey(token); }
        @Implementation protected void updatePage(String token, WebBackgroundMode mode, boolean warm) {}
        @Implementation protected boolean updateMounts(Activity activity,String token,List<Server> servers) { return grants.containsKey(token); }
        @Implementation protected boolean stage(Activity activity,Server server,List<Server> servers,HostProxy proxy,
                String token,String target,List<String> restore,String selected) {
            Grant grant=grants.get(token);assertNotNull(grant);assertEquals(grant.profile,server.getProfile());
            EmbeddedLaunch launch=EmbeddedLaunch.Companion.create(server,servers,proxy,"system","en",token,target,restore,selected);
            EmbeddedLaunch decoded=EmbeddedLaunch.Companion.decode(launch.encode());
            assertEquals(restore,decoded.getRestoreTabs());assertEquals(selected,decoded.getSelectedTab());
            assertEquals(target,decoded.getTarget());assertEquals(launch.digest(),decoded.digest());
            grant.tabs=new ArrayList<>(decoded.getRestoreTabs());grant.target=target;
            listeners.get(token).invoke(true);return true;
        }
        @Implementation protected boolean present(Activity activity,String token,boolean newTab,String target,String tab) {
            Grant g=grants.get(token);assertNotNull(g);
            if(newTab){
                assertNull(tab);tab=g.tabs.contains(CHILD)?"8".repeat(32):CHILD;
                g.tabs.add(tab);g.publish.invoke(List.copyOf(g.tabs),tab);
            }
            assertTrue(g.tabs.contains(tab));displays.add(tab);return true;
        }
        @Implementation protected boolean closeTab(Activity activity,String token,String tab) {
            Grant g=grants.get(token);assertTrue(g.tabs.size()>1);assertTrue(g.tabs.remove(tab));
            g.publish.invoke(List.copyOf(g.tabs),g.tabs.get(0));return true;
        }
        @Implementation protected void stopTask(Context context,String token) { grants.remove(token); }
        @Implementation protected void requestClose(Context context,String profile) {}
    }
    private ActivityController<MainActivity> controller;
    private MainActivity activity;
    private WebPageTasks tasks;
    private void idle(){Shadows.shadowOf(Looper.getMainLooper()).idle();}
    @Before public void launch() {
        reset();grants.clear();listeners.clear();displays.clear();includeSecond=true;restoreLayout=true;
        Context app=WebContinuityTest.connectedDevice();
        WebStartupGate gate=ReflectionHelpers.getStaticField(MainActivity.class,"startup");
        ReflectionHelpers.setField(gate,"created",false);
        controller=Robolectric.buildActivity(MainActivity.class,new Intent(app,MainActivity.class)
                .setAction(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER));
        activity=controller.get();activity.setTheme(android.R.style.Theme_Material_Light_NoActionBar);
        controller.setup().windowFocusChanged(true);idle();tasks=ReflectionHelpers.getField(activity,"pageTasks");
        assertTrue(activity.getCanPresentWeb$main());assertEquals(2,BrowserEdition.MAX_SERVERS);
    }
    @After public void close() {
        if(controller!=null) {controller.pause().stop().destroy();controller=null;idle();}
        assertTrue(grants.isEmpty());assertTrue(listeners.isEmpty());
    }
    private String open(String id) throws Exception {
        activity.open$main(activity.getServers$main().get(id),false,false,()->Unit.INSTANCE);
        if(pendingOpen!=null) releaseOpen();idle();return activity.getSelectedTabId$main();
    }
    private List<String> tabs(){return tasks.openedTabs().stream().map(PageTab::getId).toList();}
    private Grant grant(String profile){return grants.values().stream().filter(g->profile.equals(g.profile)).findFirst().get();}
    @Test public void realSlotLocksAndScopedCleanupLeaveTheOtherProfileIntact() throws Exception {
        EmbeddedProfiles storage=EmbeddedProfiles.INSTANCE;
        String tokenA="1".repeat(32),tokenB="2".repeat(32),other="3".repeat(32);
        assertEquals(Integer.valueOf(0),storage.assignSlot(activity,PROFILE,tokenA));
        assertNull(storage.assignSlot(activity,PROFILE,other));
        assertNull(storage.assignSlot(activity,PROFILE2,tokenA));
        assertEquals(Integer.valueOf(1),storage.assignSlot(activity,PROFILE2,tokenB));
        assertFalse(storage.hasAvailableSlot(activity));
        java.io.File a=storage.profile(activity,PROFILE),b=storage.profile(activity,PROFILE2);
        assertTrue(a.mkdirs());assertTrue(b.mkdirs());
        java.io.File marker=new java.io.File(b,"fixture-marker");assertTrue(marker.createNewFile());
        try (EmbeddedProfileLease lease=storage.tryLease(activity,1)) {
            assertNotNull(lease);assertNull(storage.tryLease(activity,1));
            assertNull(storage.clear(activity,PROFILE2,tokenB));
            assertTrue(storage.cancelPending(activity,PROFILE,tokenA));
            assertEquals(Boolean.TRUE,storage.clear(activity,PROFILE,tokenA));
            assertFalse(a.exists());assertTrue(marker.isFile());
            assertEquals(Integer.valueOf(1),storage.assignSlot(activity,PROFILE2,tokenB));
            assertTrue(storage.hasAvailableSlot(activity));
            assertNull(storage.assignSlot(activity,PROFILE2,other));
        }
        assertTrue(storage.cancelPending(activity,PROFILE2,tokenB));
        assertEquals(Boolean.TRUE,storage.clear(activity,PROFILE2,tokenB));
        assertFalse(b.exists());assertTrue(storage.idle(activity));
    }
    @Test public void isolatedGrantsKeepSiblingsAndRejectLateSnapshots() throws Exception {
        String a=open(ID);Grant first=grant(PROFILE);tasks.managerReturned(false);
        String b=open(ID2);Grant second=grant(PROFILE2);tasks.managerReturned(false);
        assertNotEquals(a,b);assertEquals(CHILD,open(ID));tasks.managerReturned(false);
        assertEquals(List.of(a,b,CHILD),tabs());assertEquals(2,opens);assertEquals(2,grants.size());
        assertTrue(tasks.closeTab(a));assertEquals(List.of(b,CHILD),tabs());assertSame(first,grant(PROFILE));
        tasks.activate(b,false);assertEquals(b,activity.getSelectedTabId$main());assertSame(second,grant(PROFILE2));
        tasks.revoke(ID);first.publish.invoke(List.of(a,CHILD),a);idle();
        assertEquals(List.of(b),tabs());assertSame(second,grant(PROFILE2));assertEquals(1,grants.size());
        assertFalse(tasks.closeTab(a));assertTrue(loads.isEmpty());
    }
    @Test public void restoreInterleavedTabsOncePerServerAndPersistSingleClose() throws Exception {
        String a=open(ID);tasks.managerReturned(false);String b=open(ID2);tasks.managerReturned(false);
        assertEquals(CHILD,open(ID));assertEquals(List.of(a,b,CHILD),tabs());
        close();launch();releaseOpen();idle();releaseOpen();idle();
        assertEquals(2,opens);assertFalse(operations.contains("open"));assertEquals(List.of(a,b,CHILD),tabs());
        assertEquals(List.of(a,CHILD),grant(PROFILE).tabs);assertEquals(List.of(b),grant(PROFILE2).tabs);
        assertEquals(List.of(CHILD),displays);tasks.managerReturned(false);
        String added=open(ID);assertEquals("8".repeat(32),added);
        assertEquals(List.of(a,b,CHILD,added),tabs());assertEquals(2,grants.size());assertEquals(2,opens);
        tasks.managerReturned(false);assertTrue(tasks.closeTab(added));assertTrue(tasks.closeTab(CHILD));
        close();launch();releaseOpen();idle();releaseOpen();idle();
        assertEquals(List.of(a,b),tabs());assertTrue(displays.isEmpty());
    }
    @Test public void anEmptyOrdinarySnapshotRetiresOnlyItsServerAndCannotRestoreTheClosedPage() throws Exception {
        String a=open(ID);Grant first=grant(PROFILE);tasks.managerReturned(false);
        String b=open(ID2);Grant second=grant(PROFILE2);tasks.managerReturned(false);
        first.publish.invoke(List.of(),null);idle();
        assertEquals(List.of(b),tabs());assertSame(second,grant(PROFILE2));
        String layout=activity.getSharedPreferences("pane-layout-v1",Context.MODE_PRIVATE).getString("layout","");
        assertFalse(layout.contains(a));assertTrue(layout.contains(b));
        first.publish.invoke(List.of(a),a);idle();assertEquals(List.of(b),tabs());
        close();launch();releaseOpen();idle();
        assertEquals(1,opens);assertEquals(List.of(b),tabs());assertTrue(grants.values().stream().allMatch(g->PROFILE2.equals(g.profile)));
    }
    @Test public void anExplicitNewTabIsNotSwallowedByAnUnpresentedWarmPage() throws Exception {
        activity.preload$main(activity.getServers$main().get(ID));releaseOpen();idle();
        Grant warmed=grant(PROFILE);String original=warmed.tabs.get(0);
        assertTrue(displays.isEmpty());assertTrue(tasks.openedTabs().isEmpty());
        activity.open$main(activity.getServers$main().get(ID),false,true,()->Unit.INSTANCE);idle();
        assertEquals(List.of(original,CHILD),tabs());assertEquals(List.of(CHILD),displays);
        assertEquals(1,opens);assertSame(warmed,grant(PROFILE));
    }
    @Test public void revokedSourceCannotCompleteALateHandoff() throws Exception {
        open(ID);Grant first=grant(PROFILE);
        controller.windowFocusChanged(false).pause().stop();idle();
        first.registered.invoke(URL2+"narrators/session");tasks.revoke(ID);
        controller.restart().start().resume().postResume().visible().windowFocusChanged(true);idle();
        assertNull(pendingOpen);assertEquals(1,opens);assertTrue(grants.isEmpty());
    }
    @Test public void registeredHandoffWaitsForManagerAndDoesNotPersistRoutes() throws Exception {
        open(ID);Grant first=grant(PROFILE);
        controller.windowFocusChanged(false).pause().stop();idle();
        first.registered.invoke(URL2+"narrators/session");assertNull(pendingOpen);
        controller.restart().start().resume().postResume().visible().windowFocusChanged(true);idle();
        assertNotNull(pendingOpen);releaseOpen();idle();assertEquals(URL2+"narrators/session",grant(PROFILE2).target);
        assertSame(first,grant(PROFILE));assertEquals(2,tabs().size());
        String layout=activity.getSharedPreferences("pane-layout-v1",Context.MODE_PRIVATE).getString("layout","");
        assertFalse(layout.contains("narrators"));assertFalse(layout.contains("https://"));
    }
}
