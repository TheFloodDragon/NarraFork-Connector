package dev.narrafork.connector;

import android.app.AlertDialog;
import android.content.Context;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkInfo;
import android.os.Looper;
import android.os.Message;
import android.view.View;
import android.view.ViewGroup;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.inputmethod.EditorInfo;
import android.webkit.JsResult;
import android.webkit.WebChromeClient;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.ListView;
import android.widget.TextView;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.Predicate;
import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowConnectivityManager;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.shadows.ShadowNetworkCapabilities;
import org.robolectric.shadows.ShadowNetworkInfo;
import org.robolectric.shadows.ShadowToast;
import static dev.narrafork.connector.ContinuityFakes.*;
import static org.junit.Assert.*;

/** Tests ordinary Kotlin activity/manager/pane with Robolectric's offline framework WebView, not an engine load. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk=28, manifest=Config.NONE, qualifiers="en-rUS-w390dp-h850dp-mdpi", shadows={
        Core.class, ServiceLease.class, Features.class, Profiles.class, Route.class, NavigationSpy.class})
public class WebContinuityTest {
    private ActivityController<MainActivity> controller;
    private MainActivity activity;
    private boolean background, destroyed;

    @Before public void launch() {
        reset();
        Context app=RuntimeEnvironment.getApplication();
        ConnectivityManager cm=app.getSystemService(ConnectivityManager.class);
        ShadowConnectivityManager net=Shadows.shadowOf(cm);
        NetworkInfo info=ShadowNetworkInfo.newInstance(NetworkInfo.DetailedState.CONNECTED, ConnectivityManager.TYPE_WIFI, 0, true, true);
        net.setActiveNetworkInfo(info);
        Network network=cm.getActiveNetwork(); assertNotNull("sandbox has no active network identity", network);
        NetworkCapabilities caps=ShadowNetworkCapabilities.newInstance();
        Shadows.shadowOf(caps).addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET);
        net.setNetworkCapabilities(network,caps);
        controller=Robolectric.buildActivity(MainActivity.class);
        activity=controller.get(); activity.setTheme(android.R.style.Theme_Material_Light_NoActionBar);
        controller.setup().windowFocusChanged(true); idle();
        assertTrue("fixture did not establish the foreground route: "+operations,activity.getCanRequestWeb$main());
        assertTrue("fake WebKit proxy provider not ready",activity.getWebNetworkReady$main());
    }
    @After public void close() {
        if(controller!=null && !destroyed) { if(!background) controller.pause().stop(); controller.destroy(); }
    }
    private static void idle() { Shadows.shadowOf(Looper.getMainLooper()).idle(); }
    private static View find(View v, Predicate<View> match) {
        if(match.test(v)) return v;
        if(v instanceof ViewGroup) { ViewGroup g=(ViewGroup)v; for(int i=0;i<g.getChildCount();i++){View found=find(g.getChildAt(i),match);if(found!=null)return found;} }
        return null;
    }
    private View root() { return activity.findViewById(android.R.id.content); }
    private static void click(View v,String what) { assertNotNull(what,v);assertTrue(what,v.isEnabled() && v.performClick());idle(); }
    private void button(String text) { click(find(root(), v->v instanceof TextView && text.contentEquals(((TextView)v).getText()) && v.isClickable()), text); }
    private void menuItem(String text) {
        click(find(root(),v->("Manage "+NAME).contentEquals(v.getContentDescription()==null?"":v.getContentDescription())),"server actions");
        AlertDialog menu=(AlertDialog)ShadowDialog.getLatestDialog();assertTrue(menu.isShowing());ListView choices=menu.getListView();
        for(int i=0;i<choices.getCount();i++) if(text.equals(choices.getItemAtPosition(i).toString())) {
            assertTrue(choices.performItemClick(choices.getChildAt(i-choices.getFirstVisiblePosition()),i,choices.getItemIdAtPosition(i)));idle();return;
        }
        fail("Missing server action: "+text);
    }
    private void confirm() {
        AlertDialog dialog=(AlertDialog)ShadowDialog.getLatestDialog(); assertTrue(dialog.isShowing());
        click(dialog.getButton(AlertDialog.BUTTON_POSITIVE),"confirm selected action");
    }
    private void begin(boolean preload) {
        if(preload){menuItem("Preload site");confirm();}else button("Open site");
        assertEquals(1,begins);assertNotNull(ready);assertEquals(0,opens);assertEquals(0,loads.size());
    }
    private void leave() {
        controller.windowFocusChanged(false).userLeaving().pause().stop();background=true;idle();
        assertFalse(activity.getReady$main()); assertFalse(activity.getCanRequestWeb$main());
        assertNull("WebView attached while behind Home",find(root(),v->v instanceof WebView));
    }
    private void resume() { controller.restart().start().resume().postResume().visible().windowFocusChanged(true);background=false;idle(); }
    private void deliverReady() { assertNotNull(ready);ready.invoke();idle(); }
    private void deliverStop() { assertNotNull(stopped);stopped.invoke();idle(); }
    private int liveDialogs(){int count=0;for(android.app.Dialog d:ShadowDialog.getShownDialogs())if(d.isShowing())count++;return count;}

    private void assertNoBackgroundUi(WebView web) {
        assertFalse(activity.getReady$main());assertEquals("home",activity.getScreen$main());
        assertNull(web.getParent());assertFalse(web.isAttachedToWindow());assertFalse(web.isFocusable());
        assertEquals(View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS,web.getImportantForAccessibility());
        assertNull(web.onCreateInputConnection(new EditorInfo()));assertFalse(web.performAccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK,null));
        int before=ShadowToast.shownToastCount();int dialogs=ShadowDialog.getShownDialogs().size();assertEquals(0,liveDialogs());
        WebViewClient client=Shadows.shadowOf(web).getWebViewClient();WebChromeClient chrome=Shadows.shadowOf(web).getWebChromeClient();
        assertNotNull(client);assertNotNull(chrome);
        // Simulate renderer notifications, not a loaded document, IPC or real HTTP response.
        client.onPageStarted(web,URL,null);client.onPageCommitVisible(web,URL);
        JsResult result=new JsResult(r->{});
        org.robolectric.shadows.ShadowJsResult js=org.robolectric.shadow.api.Shadow.extract(result);
        assertFalse(js.wasCancelled());assertTrue(chrome.onJsAlert(web,URL,"fixture",result));assertTrue(js.wasCancelled());
        assertFalse(chrome.onCreateWindow(web,false,true,Message.obtain()));
        AtomicInteger files=new AtomicInteger();assertTrue(chrome.onShowFileChooser(web,uris->{assertNull(uris);files.incrementAndGet();},new WebChromeClient.FileChooserParams(){
            public int getMode(){return MODE_OPEN;} public String[] getAcceptTypes(){return new String[]{"text/plain"};}
            public boolean isCaptureEnabled(){return false;} public CharSequence getTitle(){return "fixture";}
            public String getFilenameHint(){return null;} public android.content.Intent createIntent(){return new android.content.Intent(android.content.Intent.ACTION_GET_CONTENT);}
        }));assertEquals(1,files.get());
        assertEquals(before,ShadowToast.shownToastCount());assertEquals(dialogs,ShadowDialog.getShownDialogs().size());
        assertNull(Shadows.shadowOf(activity.getApplication()).peekNextStartedActivity());assertNull(find(root(),v->v instanceof WebView));
    }
    private void roundTrip(boolean preload) throws Exception {
        begin(preload);leave();deliverReady();assertEquals(1,opens);assertTrue(loads.isEmpty());
        releaseOpen();idle();assertEquals(1,loads.size());WebView web=loads.get(0);
        assertEquals(List.of(true),loadWhileBackground);assertEquals(PROFILE,profiles.get(web).getName());assertNoBackgroundUi(web);
        deferList=true;resume();assertNotNull(pendingList);assertNull(web.getParent());
        releaseList();idle();if(preload){assertEquals("home",activity.getScreen$main());assertNull(web.getParent());button("Open preloaded site");}
        assertEquals("web",activity.getScreen$main());assertSame(web,find(root(),v->v instanceof WebView));assertTrue(web.isAttachedToWindow());
        leave();assertNoBackgroundViewOrLaunch();resume();assertSame(web,find(root(),v->v instanceof WebView));
        assertEquals(1,loads.size());assertEquals(1,opens);assertEquals(1,begins);assertEquals(0,Shadows.shadowOf(web).getReloadInvocations());
        leave();deliverStop();assertTrue(Shadows.shadowOf(web).wasDestroyCalled());deliverReady();resume();
        assertEquals("home",activity.getScreen$main());assertNoBackgroundViewOrLaunch();assertEquals(1,loads.size());assertEquals(1,opens);
        System.out.println((preload?"preload":"open")+": background lease+grant, loadUrl=1, initial attachment=none, identity retained across two returns, stop destroys, no second navigation");
    }
    private void assertNoBackgroundViewOrLaunch(){assertNull(find(root(),v->v instanceof WebView));assertNull(Shadows.shadowOf(activity.getApplication()).peekNextStartedActivity());}
    @Test public void delayedOpenLoadsHiddenThenReattachesSameWebView() throws Exception { roundTrip(false); }
    @Test public void confirmedPreloadWaitsForExplicitPresentation() throws Exception { roundTrip(true); }
    @Test public void stoppedBeforeGrantCannotResurrectDocument() throws Exception {
        begin(false);deliverReady();assertEquals(1,opens);leave();deliverStop();releaseOpen();deliverReady();resume();
        assertTrue(loads.isEmpty());assertTrue(profiles.isEmpty());assertEquals("home",activity.getScreen$main());assertNoBackgroundViewOrLaunch();
    }
    @Test public void signOutInvalidatesAnAlreadyRequestedGrant() throws Exception {
        begin(false);deliverReady();assertNotNull(pendingOpen);menuItem("Sign out");confirm();assertEquals(1,logouts);
        leave();releaseOpen();deliverReady();resume();assertTrue(loads.isEmpty());assertTrue(profiles.isEmpty());assertNoBackgroundViewOrLaunch();
    }
    @Test public void destroyedActivityRejectsLateCoreGrant() throws Exception {
        begin(false);deliverReady();leave();controller.destroy();destroyed=true;assertTrue(activity.isDestroyed());
        releaseOpen();deliverReady();assertTrue(loads.isEmpty());assertTrue(profiles.isEmpty());
        assertNull(Shadows.shadowOf(activity.getApplication()).peekNextStartedActivity());
    }
    @Test public void unavailableProfileProviderStopsBeforeStorageOrNavigation(){
        multi=false;begin(false);leave();int toasts=ShadowToast.shownToastCount();deliverReady();resume();
        assertEquals(0,opens);assertTrue(profiles.isEmpty());assertTrue(loads.isEmpty());assertNoBackgroundViewOrLaunch();
        assertEquals(toasts,ShadowToast.shownToastCount());assertEquals("home",activity.getScreen$main());
    }
    @Test public void readyWithoutALiveServiceGrantCannotNavigate() {
        begin(false); leave(); requestedToken = null; deliverReady(); resume();
        assertNull(grantedToken); assertEquals(0,opens); assertTrue(profiles.isEmpty()); assertTrue(loads.isEmpty());
        assertNoBackgroundViewOrLaunch();
    }
}
