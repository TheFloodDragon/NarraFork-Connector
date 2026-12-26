package dev.narrafork.connector;

import android.app.AlertDialog;
import android.app.Dialog;
import android.content.Context;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.Canvas;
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
import android.widget.Button;
import android.widget.HorizontalScrollView;
import android.widget.ListView;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;
import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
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
@org.robolectric.annotation.ConscryptMode(org.robolectric.annotation.ConscryptMode.Mode.OFF) // No TLS in this offline fixture.
@Config(sdk=28, manifest=Config.NONE, qualifiers="en-rUS-w390dp-h850dp-mdpi", shadows={
        Core.class, Features.class, Profiles.class, Route.class, NavigationSpy.class})
public class WebContinuityTest {
    private ActivityController<MainActivity> controller;
    private MainActivity activity;
    private boolean background, destroyed;

    @Before public void launch() {
        reset();
        Context app=connectedDevice();
        launchActivity(new Intent(app,MainActivity.class));
    }
    static Context connectedDevice() {
        Context app=RuntimeEnvironment.getApplication();
        Shadows.shadowOf(app.getSystemService(android.os.UserManager.class)).setUserUnlocked(true);
        ConnectivityManager cm=app.getSystemService(ConnectivityManager.class);
        ShadowConnectivityManager net=Shadows.shadowOf(cm);
        NetworkInfo info=ShadowNetworkInfo.newInstance(NetworkInfo.DetailedState.CONNECTED, ConnectivityManager.TYPE_WIFI, 0, true, true);
        net.setActiveNetworkInfo(info);
        Network network=cm.getActiveNetwork(); assertNotNull("sandbox has no active network identity", network);
        NetworkCapabilities caps=ShadowNetworkCapabilities.newInstance();
        Shadows.shadowOf(caps).addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET);
        net.setNetworkCapabilities(network,caps);
        return app;
    }
    private void launchActivity(Intent intent) {
        controller=Robolectric.buildActivity(MainActivity.class,intent);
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
    private static View findDescription(View v,String description) {
        return find(v, child->description.equals(child.getContentDescription()==null?"":child.getContentDescription().toString()));
    }
    private static String buttonDescriptions(View view) {
        StringBuilder values=new StringBuilder();
        if(view instanceof Button && view.getContentDescription()!=null)values.append(view.getContentDescription()).append(" | ");
        if(view instanceof ViewGroup) {ViewGroup group=(ViewGroup)view;for(int i=0;i<group.getChildCount();i++)values.append(buttonDescriptions(group.getChildAt(i)));}
        return values.toString();
    }
    private Bitmap draw(View view) {
        int width=Math.max(1,activity.getResources().getDisplayMetrics().widthPixels);
        int height=Math.max(1,activity.getResources().getDisplayMetrics().heightPixels);
        view.measure(View.MeasureSpec.makeMeasureSpec(width,View.MeasureSpec.EXACTLY),
                View.MeasureSpec.makeMeasureSpec(height,View.MeasureSpec.EXACTLY));
        view.layout(0,0,width,height);
        Bitmap image=Bitmap.createBitmap(width,height,Bitmap.Config.ARGB_8888);
        view.draw(new Canvas(image));return image;
    }
    private static void noHorizontalOverflow(View parent) {
        if(!(parent instanceof ViewGroup))return;
        ViewGroup group=(ViewGroup)parent;
        for(int i=0;i<group.getChildCount();i++) {
            View child=group.getChildAt(i);
            if(!(parent instanceof ScrollView) && !(parent instanceof HorizontalScrollView))
                assertTrue("child extends beyond its parent: "+child.getClass().getSimpleName()+" "+child.getLeft()+".."+child.getRight()+" / "+parent.getWidth(),
                        child.getLeft()>=0 && child.getRight()<=parent.getWidth());
            noHorizontalOverflow(child);
        }
    }
    private void applyConfiguration(Configuration configuration) {
        activity.getResources().updateConfiguration(configuration,activity.getResources().getDisplayMetrics());
        activity.onConfigurationChanged(configuration);idle();
    }
    private AlertDialog showOverview() {
        View count=find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                (v.getContentDescription().toString().contains("overview") || v.getContentDescription().toString().contains("总览")));
        click(count,"accessible tab count");
        AlertDialog dialog=(AlertDialog)ShadowDialog.getLatestDialog();assertTrue(dialog.isShowing());return dialog;
    }
    private View dialogRoot(AlertDialog dialog) { return dialog.getWindow().getDecorView(); }
    private void loadFirstTab() throws Exception {
        begin(false);releaseOpen();idle();assertEquals(1,loads.size());
        WebView web=loads.get(0);
        Shadows.shadowOf(web).getWebChromeClient().onProgressChanged(web,100);
        Shadows.shadowOf(web).getWebViewClient().onPageFinished(web,URL);idle();
    }
    private Server addSecondServer() throws Exception {
        Server server=Server.Companion.parse(record2(), false);activity.getServers$main().put(ID2,server);return server;
    }
    private void openNewTabFromOverview(String expectedDescription) throws Exception {
        AlertDialog dialog=showOverview();
        View plus=findDescription(dialogRoot(dialog),expectedDescription);
        int previousOpens=opens;
        click(plus,"new tab control");assertEquals(previousOpens+1,opens);releaseOpen();idle();
    }
    private void openBesideSecondServer() throws Exception {
        click(findDescription(root(),"Open a new tab beside"),"tablet new tab beside");
        AlertDialog chooser=(AlertDialog)ShadowDialog.getLatestDialog();ListView choices=chooser.getListView();boolean opened=false;
        for(int i=0;i<choices.getCount();i++) if(choices.getItemAtPosition(i).toString().startsWith(NAME2+"\n")) {
            assertTrue(choices.performItemClick(choices.getChildAt(i-choices.getFirstVisiblePosition()),i,choices.getItemIdAtPosition(i)));
            idle();opened=true;break;
        }
        assertTrue("second server offered for a visible side tab",opened);releaseOpen();idle();
    }
    private static Method registryMethod(Object target,String name,int arguments) throws Exception {
        for(Method method:target.getClass().getDeclaredMethods())
            if((method.getName().equals(name)||method.getName().startsWith(name+"$"))&&method.getParameterCount()==arguments) {
                method.setAccessible(true);return method;
            }
        throw new NoSuchMethodException(name);
    }
    private static Object callRegistry(Object target,String name,Object...arguments) throws Exception {
        return registryMethod(target,name,arguments.length).invoke(target,arguments);
    }
    private static Object pageProperty(Object target,String name) throws Exception {
        for(Method method:target.getClass().getDeclaredMethods())
            if(method.getParameterCount()==0 && (method.getName().equals("get"+name) || method.getName().startsWith("get"+name+"$"))) {
                method.setAccessible(true);return method.invoke(target);
            }
        java.lang.reflect.Field field=target.getClass().getDeclaredField(name);field.setAccessible(true);return field.get(target);
    }
    @SuppressWarnings({"unchecked","rawtypes"}) private static Object tabState(String value) throws Exception {
        Class<?> type=Class.forName("dev.narrafork.connector.PageTabState");return Enum.valueOf((Class)type,value);
    }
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
        assertEquals("request the core grant before creating a web view",1,opens);
        assertNotNull(pendingOpen);assertTrue(loads.isEmpty());assertNoServiceRequests();
    }
    private static void assertNoServiceRequests() {
        android.app.Application app=RuntimeEnvironment.getApplication();
        assertNull(Shadows.shadowOf(app).getNextStartedService());
        assertEquals(0,app.getSystemService(android.app.NotificationManager.class).getActiveNotifications().length);
    }
    private void leave() {
        controller.windowFocusChanged(false).userLeaving().pause().stop();background=true;idle();
        assertFalse(activity.getReady$main()); assertFalse(activity.getCanRequestWeb$main());
        assertNoServiceRequests();
        assertFalse(devices.get(devices.size()-1).optBoolean("foreground",true));
    }
    private void resume() { controller.restart().start().resume().postResume().visible().windowFocusChanged(true);background=false;idle(); }
    private int liveDialogs(){int count=0;for(android.app.Dialog d:ShadowDialog.getShownDialogs())if(d.isShowing())count++;return count;}

    private void assertNoHiddenUi(WebView web) {
        if(background && "web".equals(activity.getScreen$main())) assertSame(web,find(root(),v->v==web));
        else assertFalse(web.isAttachedToWindow());
        assertFalse(web.isFocusable());assertEquals(Boolean.TRUE,audioMuted.get(web));
        assertEquals(View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS,web.getImportantForAccessibility());
        assertNull(web.onCreateInputConnection(new EditorInfo()));assertFalse(web.performAccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK,null));
        String toastBefore=ShadowToast.getTextOfLatestToast();assertEquals(0,liveDialogs());
        WebChromeClient chrome=Shadows.shadowOf(web).getWebChromeClient();assertNotNull(chrome);
        // Simulate renderer UI callbacks, not a loaded document, IPC or real HTTP response.
        JsResult result=new JsResult(r->{});
        org.robolectric.shadows.ShadowJsResult js=org.robolectric.shadow.api.Shadow.extract(result);
        assertFalse(js.wasCancelled());assertTrue(chrome.onJsAlert(web,URL,"fixture",result));assertTrue(js.wasCancelled());
        assertFalse(chrome.onCreateWindow(web,false,true,Message.obtain()));
        AtomicInteger files=new AtomicInteger();assertTrue(chrome.onShowFileChooser(web,uris->{assertNull(uris);files.incrementAndGet();},new WebChromeClient.FileChooserParams(){
            public int getMode(){return MODE_OPEN;} public String[] getAcceptTypes(){return new String[]{"text/plain"};}
            public boolean isCaptureEnabled(){return false;} public CharSequence getTitle(){return "fixture";}
            public String getFilenameHint(){return null;} public android.content.Intent createIntent(){return new android.content.Intent(android.content.Intent.ACTION_GET_CONTENT);}
        }));assertEquals(1,files.get());
        assertEquals("hidden page callback showed a Toast",toastBefore,ShadowToast.getTextOfLatestToast());assertEquals(0,liveDialogs());
        assertNull(Shadows.shadowOf(activity.getApplication()).peekNextStartedActivity());
    }
    private void assertNoBackgroundViewOrLaunch(){assertNull(find(root(),v->v instanceof WebView));assertNull(Shadows.shadowOf(activity.getApplication()).peekNextStartedActivity());}
    private void assertShown(WebView web) {
        assertEquals("web",activity.getScreen$main());assertSame(web,find(root(),v->v instanceof WebView));
        assertTrue(web.isAttachedToWindow());assertFalse(Shadows.shadowOf(web).wasDestroyCalled());
    }
    private static void assertSingleNavigation(WebView web) {
        assertEquals(List.of(web),loads);assertEquals(List.of(false),loadWhileBackground);assertEquals(1,opens);
        assertEquals(PROFILE,profiles.get(web).getName());assertEquals(0,Shadows.shadowOf(web).getReloadInvocations());
    }
    private void showPreloadedSite() {
        assertEquals("home",activity.getScreen$main());assertEquals(1,loads.size());
        WebView web=loads.get(0);assertNull(web.getParent());
        assertEquals("mute before the first navigation",List.of(true),loadWhileMuted);
        assertEquals(Boolean.TRUE,audioMuted.get(web));assertNoHiddenUi(web);assertNoServiceRequests();
        button("Open preloaded site");assertShown(web);
        assertEquals("unmute at first presentation",Boolean.FALSE,audioMuted.get(web));assertSingleNavigation(web);
    }
    private void setBackgroundMode(String mode) {
        backgroundMode=mode;activity.policyChanged$main(false,activity.getPolicyGeneration$main());idle();
    }

    private View entry(String label) {
        return find(root(),v->v.isClickable() && v.getContentDescription()!=null &&
                v.getContentDescription().toString().startsWith(label+", "));
    }
    private void coldLaunchWithLayout(int epoch) {
        controller.pause().stop().destroy();idle();reset();
        Context app=RuntimeEnvironment.getApplication();
        // Robolectric reuses the sandbox process. Reset only the cold-start marker, not eligibility.
        WebStartupGate gate=org.robolectric.util.ReflectionHelpers.getStaticField(MainActivity.class,"startup");
        org.robolectric.util.ReflectionHelpers.setField(gate,"created",false);
        restoreLayout=true;
        app.getSharedPreferences("pane-layout-v1",Context.MODE_PRIVATE).edit().putString("layout",
                "{\"version\":1,\"panes\":[{\"id\":\""+ID+"\",\"epoch\":"+epoch+"}]}").apply();
        launchActivity(new Intent(app,MainActivity.class).setAction(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER));
    }
    @Test public void missingTrustedMessageFeatureKeepsNativeManagerAvailable() {
        click(findDescription(root(),"Local manager"),"local workbench");
        Dialog prompt=ShadowDialog.getLatestDialog();
        assertTrue(prompt instanceof AlertDialog && prompt.isShowing());
        assertNull(find(prompt.getWindow().getDecorView(),v->v instanceof WebView));
        prompt.dismiss();idle();
        assertEquals("home",activity.getScreen$main());
        assertNotNull(findDescription(root(),"Add server"));
        click(findDescription(root(),"Global settings"),"native fallback settings");
        assertEquals("settings",activity.getScreen$main());
    }
    @Test public void localMessagesAreFlatBoundedAndUnambiguous() {
        MobileManagerContract contract=MobileManagerContract.INSTANCE;
        String prefix="{\"id\":\"1\",\"command\":\"connector\",\"request\":";
        assertNotNull(contract.parse(prefix+"{\"op\":\"list\"}}"));
        for(String malformed:new String[]{prefix+"{\"op\":\"list\",\"op\":\"remove\"}}",prefix+"{\"op\":\"list\"}}{}",
            prefix+"{\"op\":\"list\"},\"id\":\"2\"}",prefix+"{\"op\":\"list\"},\"other\":null}",prefix+"{\"op\":\""+"x".repeat(16384)+"\"}}"}) {
            assertNull(contract.parse(malformed));
        }
        assertNotNull(contract.validate(contract.parse(prefix+"{\"op\":\"add\",\"url\":{}}}").getRequest()));
    }

    private void restartWorkspace(boolean enabled, boolean second) {
        controller.pause().stop().destroy();idle();reset();
        WebStartupGate gate=org.robolectric.util.ReflectionHelpers.getStaticField(MainActivity.class,"startup");
        org.robolectric.util.ReflectionHelpers.setField(gate,"created",false);
        restoreLayout=enabled;includeSecond=second;
        Context app=RuntimeEnvironment.getApplication();
        launchActivity(new Intent(app,MainActivity.class).setAction(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER));
    }
    private String workspace() {
        return activity.getSharedPreferences("pane-layout-v1",Context.MODE_PRIVATE).getString("layout",null);
    }
    private void enableLayout() {
        restoreLayout=true;activity.policyChanged$main(false,activity.getPolicyGeneration$main());idle();
    }
    private boolean link(WebView view,String url,boolean gesture,boolean redirect) {
        return Shadows.shadowOf(view).getWebViewClient().shouldOverrideUrlLoading(view,new android.webkit.WebResourceRequest(){
            public android.net.Uri getUrl(){return android.net.Uri.parse(url);}
            public boolean isForMainFrame(){return true;}
            public boolean isRedirect(){return redirect;}
            public boolean hasGesture(){return gesture;}
            public String getMethod(){return "GET";}
            public java.util.Map<String,String> getRequestHeaders(){return java.util.Collections.emptyMap();}
        });
    }
    private void commit(WebView view,String url) {
        Shadows.shadowOf(view).getWebViewClient().onPageCommitVisible(view,url);idle();
    }
    @Test public void rootBackParksAndOpeningAgainCreatesAnIndependentTab() throws Exception {
        loadFirstTab(); WebView first=loads.get(0); String tab=activity.getSelectedTabId$main();
        activity.onBackPressed();idle();assertEquals("home",activity.getScreen$main());
        assertFalse(Shadows.shadowOf(first).wasDestroyCalled());assertNoHiddenUi(first);
        button("Open site");releaseOpen();idle();WebView second=loads.get(1);
        assertNotEquals(tab,activity.getSelectedTabId$main());assertNotSame(first,second);
        assertEquals(profiles.get(first).getName(),profiles.get(second).getName());
        click(findDescription(root(),NAME+", Opened"),"parked tab");assertShown(first);
        assertEquals(tab,activity.getSelectedTabId$main());assertEquals(2,loads.size());
        assertFalse(Shadows.shadowOf(second).wasDestroyCalled());
    }
    @Test public void coldStartRestoresOrderAndFocusButNeverTheClosedSiblingOrPrivateRoute() throws Exception {
        enableLayout();addSecondServer();loadFirstTab();WebView first=loads.get(0);String a=activity.getSelectedTabId$main();
        commit(first,URL);
        String target=URL2+"narrators/run?view=details#message";
        assertTrue(link(first,target,true,false));assertEquals(ID2,pendingOpenRecord.getString("id"));
        releaseOpen();idle();String b=activity.getSelectedTabId$main();assertShown(loads.get(1));
        assertEquals(List.of(URL,target),locations);assertEquals(PROFILE2,profiles.get(loads.get(1)).getName());
        openNewTabFromOverview("New tab on "+NAME2);String closed=activity.getSelectedTabId$main();
        assertTrue(workspace().contains(closed));
        Object tasks=pageProperty(activity,"pageTasks");assertTrue((Boolean)callRegistry(tasks,"closeTab",closed));idle();
        callRegistry(tasks,"activate",a,false);idle();assertShown(first);
        String saved=workspace();assertTrue(saved.contains(a));assertTrue(saved.contains(b));assertFalse(saved.contains(closed));
        assertFalse(saved.contains("narrators"));assertFalse(saved.contains("https:"));
        restartWorkspace(true,true);releaseOpen();idle();releaseOpen();idle();
        assertEquals(List.of(URL,URL2),locations);assertShown(loads.get(0));assertEquals(a,activity.getSelectedTabId$main());
        assertFalse(operations.contains("open"));assertEquals(2,opens);
        click(findDescription(root(),"Servers and sources"),"home");
        restartWorkspace(true,true);releaseOpen();idle();releaseOpen();idle();
        assertEquals("home",activity.getScreen$main());assertEquals(2,loads.size());
        for(WebView page:loads) assertFalse(page.isAttachedToWindow());
        restartWorkspace(false,true);assertEquals(0,opens);assertNull(workspace());
    }
    @Test public void settingsAndUnrelatedRegistryChangesKeepLivePagesWhileNestedChangesRevokeTheirParent() throws Exception {
        loadFirstTab();WebView first=loads.get(0);activity.onBackPressed();idle();
        click(findDescription(root(),"Global settings"),"settings");activity.onBackPressed();idle();
        includeSecond=true;leave();resume();assertFalse(Shadows.shadowOf(first).wasDestroyCalled());
        click(findDescription(root(),"Open site, "+NAME2),"new server");releaseOpen();idle();WebView second=loads.get(1);
        assertShown(second);assertEquals(PROFILE2,profiles.get(second).getName());
        includeNested=true;leave();resume();assertShown(second);
        assertTrue(Shadows.shadowOf(first).wasDestroyCalled());assertEquals(2,loads.size());
        includeNested=false;leave();resume();assertShown(second);assertEquals(2,opens);
    }
    @Test public void linksRequireExplicitGestureAndChooseRegisteredProfilesOrExternalBrowser() throws Exception {
        addSecondServer();loadFirstTab();WebView first=loads.get(0);commit(first,URL);
        assertTrue(link(first,URL2+"page",false,false));assertTrue(link(first,URL2+"page",true,true));
        assertTrue(link(first,URL2+"api/download?ticket=x",true,false));assertNull(pendingOpen);
        assertFalse(link(first,URL+"#same",true,false));assertFalse(link(first,URL+"login",true,false));
        assertFalse(link(first,URL+"route",false,false));assertEquals(0,liveDialogs());
        assertTrue(link(first,"http://outside.invalid/help",true,false));confirm();
        Intent browser=Shadows.shadowOf(activity.getApplication()).getNextStartedActivity();
        assertNotNull(browser);assertEquals(Intent.ACTION_VIEW,browser.getAction());assertTrue(browser.hasCategory(Intent.CATEGORY_BROWSABLE));
        assertEquals("http://outside.invalid/help",browser.getDataString());assertNull(browser.getExtras());
        assertTrue(link(first,URL+"narrators/session",true,false));releaseOpen();idle();
        assertEquals(List.of(URL,URL+"narrators/session"),locations);assertShown(loads.get(1));
        assertEquals(PROFILE,profiles.get(loads.get(1)).getName());assertFalse(Shadows.shadowOf(first).wasDestroyCalled());
    }
    @org.robolectric.annotation.SQLiteMode(org.robolectric.annotation.SQLiteMode.Mode.LEGACY)
    @Test public void ledgerCancelsOnlyTheChosenTransferAndClearsOnlyFinishedRows() throws Exception {
        // Robolectric 4.13 bundles sqlite4java only for x86 Linux hosts, not Linux arm64.
        String arch=System.getProperty("os.arch","");
        if (System.getProperty("os.name","").startsWith("Linux") && (arch.equals("aarch64") || arch.equals("arm64"))) {
            System.out.println("SKIP SQLite ledger: Robolectric 4.13 does not bundle a Linux arm64 SQLite runtime");
            org.junit.Assume.assumeTrue("SQLite native library unavailable on Linux arm64",false);
        }
        DownloadCenter center=DownloadCenter.INSTANCE;
        FileScope a=new FileScope(ID,7L,PROFILE,URL,3L), b=new FileScope(ID2,7L,PROFILE2,URL2,4L);
        DownloadTaskRef first=center.begin$main(a,"first.bin"), second=center.begin$main(b,"second.md");
        assertNotNull(first);assertNotNull(second);assertNotEquals(first.getId(),second.getId());
        assertTrue(center.update$main(first,"receiving",9L,30L,true,null,null,false));
        assertFalse(center.update$main(new DownloadTaskRef(first.getId(),first.getOwner(),b),"receiving",20L,null,false,null,null,false));
        assertTrue(center.cancel$main(first.getId()));center.clearFinished$main();
        assertEquals(2,center.items$main().size());
        DownloadLedgerEntry row=center.items$main().stream().filter(r->r.getId().equals(first.getId())).findFirst().get();
        assertEquals("canceling",row.getStatus());assertEquals(9L,row.getReceived());assertEquals(Long.valueOf(30),row.getTotal());
        assertFalse(row.publicJson().toString().contains(PROFILE));assertFalse(row.publicJson().getBoolean("canReveal"));
        assertFalse(center.update$main(first,"receiving",11L,null,false,null,null,false));
        assertTrue(center.update$main(first,"canceled",null,null,false,null,null,false));center.clearFinished$main();
        assertEquals(1,center.items$main().size());assertEquals(second.getId(),center.items$main().get(0).getId());
        assertTrue(center.update$main(second,"receiving",30L,null,false,null,null,false));
        assertTrue(center.update$main(second,"checking",30L,null,false,null,null,false));
        assertTrue(center.update$main(second,"completed",30L,null,false,null,null,false));
        assertFalse(center.update$main(second,"receiving",31L,null,false,null,null,false));
        center.clearFinished$main();assertTrue(center.items$main().isEmpty());
    }
    @Config(shadows={ManagerLoader.class})
    @Test public void trustedManagerIsTheDefaultAndRejectsOtherFramesAndStaleDocuments() throws Exception {
        managerBridge=true;leave();resume();
        assertNotNull(manager);assertNotNull(receiver);
        assertSame(manager,find(root(),v->v instanceof WebView));assertTrue(profiles.isEmpty());assertTrue(loads.isEmpty());
        WebView local=manager;androidx.webkit.WebViewCompat.WebMessageListener listener=receiver;
        android.net.Uri origin=android.net.Uri.parse("https://appassets.androidplatform.net");
        androidx.webkit.WebMessageCompat msg=new androidx.webkit.WebMessageCompat("{\"id\":\"1\",\"command\":\"connector\",\"request\":{\"op\":\"open\",\"serverId\":\""+ID+"\",\"mode\":\"tab\"}}");
        listener.onPostMessage(local,msg,android.net.Uri.parse(URL),true,null);
        listener.onPostMessage(local,msg,origin,false,null);idle();assertNull(pendingOpen);
        listener.onPostMessage(local,msg,origin,true,null);
        Shadows.shadowOf(Looper.getMainLooper()).idleFor(510,java.util.concurrent.TimeUnit.MILLISECONDS);
        assertNotNull(pendingOpen);releaseOpen();idle();assertShown(loads.get(0));
        assertTrue(Shadows.shadowOf(local).wasDestroyCalled());assertNull(receiver);
        listener.onPostMessage(local,msg,origin,true,null);idle();assertNull(pendingOpen);
        activity.onBackPressed();idle();assertNotNull(manager);assertNotSame(local,manager);assertEquals(1,opens);
        assertFalse(Shadows.shadowOf(loads.get(0)).wasDestroyCalled());
    }
    @Test public void coldLayoutRestoresExistingWebBindingOnlyOnce() throws Exception {
        coldLaunchWithLayout(7);
        assertEquals(1,opens);assertTrue(operations.contains("openExistingWeb"));assertFalse(operations.contains("open"));
        releaseOpen();idle();assertShown(loads.get(0));
        click(findDescription(root(),"Servers and sources"),"return to Connections");
        leave();resume();assertEquals("home",activity.getScreen$main());assertEquals(1,opens);
    }
    @Test public void coldLayoutCannotChooseWebSignInWhenTheCoreDeclines() throws Exception {
        coldLaunchWithLayout(7);
        assertNotNull(pendingOpen);
        pendingOpen.invoke(new org.json.JSONObject().put("ok",false).put("error","webModeNotSelected"));
        pendingOpen=null;idle();
        assertEquals("home",activity.getScreen$main());assertEquals(1,opens);assertTrue(loads.isEmpty());
        assertFalse(operations.contains("open"));assertNoServiceRequests();
    }
    @Test public void coldLayoutSkipsStaleEpoch() {
        coldLaunchWithLayout(6);
        assertEquals("home",activity.getScreen$main());assertEquals(0,opens);assertTrue(loads.isEmpty());
    }
    @Test @Config(sdk=28, manifest=Config.NONE, qualifiers="en-rUS-w840dp-h1050dp-mdpi", shadows={
            Core.class, Features.class, Profiles.class, Route.class, NavigationSpy.class})
    public void reducingPaneLimitRetainsTheCurrentServer() throws Exception {
        addSecondServer();loadFirstTab();openBesideSecondServer();
        paneLimit=1;activity.policyChanged$main(false,activity.getPolicyGeneration$main());idle();
        assertShown(loads.get(1));assertEquals(ID2,activity.getCurrent$main());assertEquals(2,loads.size());
    }
    @Test public void offlineSettingsSurviveHomeWithoutResettingTheRoute() {
        click(findDescription(root(),"Global settings"),"global settings");
        click(entry("Appearance"),"appearance");
        ConnectivityManager cm=activity.getSystemService(ConnectivityManager.class);
        Shadows.shadowOf(cm).setNetworkCapabilities(cm.getActiveNetwork(),ShadowNetworkCapabilities.newInstance());idle();
        leave();resume();
        assertEquals("settingsCategory",activity.getScreen$main());
        assertNotNull(findDescription(root(),"Theme"));
    }
    @Test public void ordinaryHomeDoesNotReplaceThePageWithAHiddenNotice() throws Exception {
        loadFirstTab();WebView first=loads.get(0);
        openNewTabFromOverview("New tab on "+NAME);WebView active=loads.get(1);
        String selection=activity.getSelectedTabId$main();
        for(int visit=0;visit<2;visit++) {
            leave();
            assertNull(find(root(),v->v instanceof TextView && "Site hidden.".contentEquals(((TextView)v).getText())));
            assertNoHiddenUi(active);
            assertEquals(0, activity.getWindow().getAttributes().flags & android.view.WindowManager.LayoutParams.FLAG_SECURE);
            deferList=deferNetwork=true;
            if(visit==1)controller.newIntent(Intent.makeMainActivity(activity.getComponentName()));
            resume();assertShown(active);assertFalse(active.isFocusable());
            releaseList();idle();assertShown(active);assertFalse(active.isFocusable());
            releaseNetwork();idle();assertShown(active);assertEquals(selection,activity.getSelectedTabId$main());
            assertFalse(first.isAttachedToWindow());assertEquals(List.of(first,active),loads);assertEquals(2,opens);
            assertEquals(0,Shadows.shadowOf(active).getReloadInvocations());
        }
    }
    @Test public void losingOneRendererWhileAwayRecoversTheOtherLiveTab() throws Exception {
        loadFirstTab();WebView first=loads.get(0);String original=activity.getSelectedTabId$main();
        openNewTabFromOverview("New tab on "+NAME);WebView active=loads.get(1);
        leave();
        assertTrue(Shadows.shadowOf(active).getWebViewClient().onRenderProcessGone(active,new android.webkit.RenderProcessGoneDetail(){
            @Override public boolean didCrash(){return false;}
            @Override public int rendererPriorityAtExit(){return WebView.RENDERER_PRIORITY_WAIVED;}
        }));
        idle();assertTrue(Shadows.shadowOf(active).wasDestroyCalled());assertNoBackgroundViewOrLaunch();
        resume();assertShown(first);assertEquals(original,activity.getSelectedTabId$main());assertEquals(2,opens);
        assertEquals(List.of(first,active),loads);assertEquals(0,Shadows.shadowOf(first).getReloadInvocations());
    }
    @Test public void phonePopupGetsANewTabAndBackRestoresItsOpener() throws Exception {
        loadFirstTab(); WebView parent=loads.get(0); String id=activity.getSelectedTabId$main();
        Shadows.shadowOf(parent).getWebViewClient().onPageCommitVisible(parent,URL);idle();
        WebChromeClient chrome=Shadows.shadowOf(parent).getWebChromeClient();
        WebView.WebViewTransport tx=parent.new WebViewTransport();
        Message result=Message.obtain(new android.os.Handler(Looper.getMainLooper()),1,tx);
        assertFalse(chrome.onCreateWindow(parent,false,false,result));
        assertTrue(chrome.onCreateWindow(parent,false,true,result));idle();
        WebView child=tx.getWebView();assertNotNull(child);assertShown(child);
        assertNotEquals(id,activity.getSelectedTabId$main());assertEquals(PROFILE,profiles.get(child).getName());
        assertFalse(Shadows.shadowOf(parent).wasDestroyCalled());assertTrue(audioMuted.get(parent));
        activity.close((SitePane)callRegistry(pageProperty(activity,"pageTasks"),"tabPane",activity.getSelectedTabId$main()));idle();
        assertShown(parent);assertEquals(id,activity.getSelectedTabId$main());assertSingleNavigation(parent);
        assertTrue(Shadows.shadowOf(child).wasDestroyCalled());
    }
    @Test public void disconnectedServerHasADirectSiteAction() throws Exception {
        menuItem("Disconnect");assertFalse(selected);
        button("Open site");assertTrue(selected);assertEquals(1,opens);
        releaseOpen();idle();assertShown(loads.get(0));assertSingleNavigation(loads.get(0));
    }
    @Test public void duplicateLauncherAboveTheBrowserDoesNotReplaceTheLiveManager() throws Exception {
        loadFirstTab();WebView web=loads.get(0);leave();
        int commands=operations.size();
        ActivityController<MainActivity> duplicate=Robolectric.buildActivity(MainActivity.class,
                Intent.makeMainActivity(activity.getComponentName()));
        MainActivity extra=duplicate.get();
        Shadows.shadowOf(extra).setIsTaskRoot(false);
        duplicate.create();assertEquals(activity.getTaskId(),extra.getTaskId());
        assertTrue(extra.isFinishing());duplicate.destroy();idle();
        assertEquals("duplicate launcher opened a second core",commands,operations.size());
        resume();assertShown(web);assertSingleNavigation(web);
    }
    @Test public void connectOnlyDoesNotChooseWebsiteSignIn() {
        menuItem("Disconnect");button("Connect only");
        assertTrue(selected);assertEquals(0,opens);assertTrue(loads.isEmpty());
        assertNotNull(findDescription(root(),"Open site, "+NAME));
    }
    @Test public void connectionResponseAfterLeavingHomeCannotOpenASite() throws Exception {
        menuItem("Disconnect");deferList=true;button("Open site");
        assertNotNull(pendingList);assertEquals(0,opens);
        click(findDescription(root(),"Global settings"),"leave the server list");
        releaseList();idle();assertEquals("settings",activity.getScreen$main());
        assertNoBackgroundViewOrLaunch();assertEquals(0,opens);
    }
    @Test public void losingConnectivityStillRevokesTheSiteAndFileAccess() throws Exception {
        loadFirstTab();WebView first=loads.get(0);
        ConnectivityManager cm=activity.getSystemService(ConnectivityManager.class);
        Shadows.shadowOf(cm).setNetworkCapabilities(cm.getActiveNetwork(),ShadowNetworkCapabilities.newInstance());idle();
        leave();resume();assertNoBackgroundViewOrLaunch();
        assertTrue(Shadows.shadowOf(first).wasDestroyCalled());assertEquals("home",activity.getScreen$main());
        assertSingleNavigation(first);
    }
    private void checkPhoneActions(int width,float fontScale,boolean dark,boolean chinese) throws Exception {
        menuItem("Disconnect");
        Configuration config=new Configuration(activity.getResources().getConfiguration());
        config.fontScale=fontScale;
        activity.getUi$main().setLanguage(chinese?"zh":"en");
        activity.getUi$main().setTheme(dark?"dark":"light");
        applyConfiguration(config);
        assertEquals(width,draw(root()).getWidth());noHorizontalOverflow(root());
        String open=chinese?"打开网页":"Open site";
        Button primary=root().findViewWithTag(ID);
        assertNotNull(primary);assertEquals(open,primary.getText().toString());assertTrue(primary.isShown());
        assertEquals(open+", "+NAME,primary.getContentDescription().toString());
        assertTrue(primary.getHeight()>=48 && primary.getWidth()>=100);
        android.graphics.Rect visible=new android.graphics.Rect();assertTrue(primary.getGlobalVisibleRect(visible));
        assertEquals(primary.getWidth(),visible.width());assertEquals(primary.getHeight(),visible.height());
        View secondary=find(root(),v->v instanceof Button && (chinese?"仅连接":"Connect only").contentEquals(((Button)v).getText()));
        assertNotNull(secondary);assertTrue(secondary.isEnabled() && secondary.getHeight()>=48);
        if(width<360 || fontScale>1.15f)assertTrue(secondary.getTop()>=primary.getBottom());
        else assertTrue(secondary.getLeft()>=primary.getRight());
        click(primary,"direct web action");assertEquals(1,opens);releaseOpen();idle();
        assertShown(loads.get(0));draw(root());noHorizontalOverflow(root());
        View actions=findDescription(root(),chinese?"网页操作":"Page actions");
        assertNotNull(actions);assertTrue(actions.getWidth()>=48 && actions.getHeight()>=48);
        AlertDialog overview=showOverview();draw(dialogRoot(overview));noHorizontalOverflow(dialogRoot(overview));
        assertNotNull(findDescription(dialogRoot(overview),(chinese?"关闭标签 ":"Close tab ")+NAME));
        overview.dismiss();assertSingleNavigation(loads.get(0));
    }
    @Test @Config(qualifiers="en-rUS-w320dp-h640dp-mdpi")
    public void narrowDarkChinesePhoneShowsBothActionsAtLargeScale() throws Exception { checkPhoneActions(320,1.65f,true,true); }
    @Test @Config(qualifiers="en-rUS-w360dp-h720dp-mdpi")
    public void lightPhoneFitsBothActionsSideBySide() throws Exception { checkPhoneActions(360,1f,false,false); }
    @Test @Config(qualifiers="en-rUS-w393dp-h810dp-mdpi")
    public void englishLargeTextUsesSeparateActionRows() throws Exception { checkPhoneActions(393,1.5f,false,false); }
    @Test @Config(qualifiers="en-rUS-w640dp-h360dp-land-mdpi")
    public void landscapePhoneKeepsRoomForTheWebView() throws Exception {
        loadFirstTab();draw(root());noHorizontalOverflow(root());
        // ShadowWebView has no layout provider. Measure the actual content slot with the same
        // LayoutParams on a framework View so LinearLayout distributes the remaining height.
        WebView pane=loads.get(0);assertShown(pane);
        ViewGroup parent=(ViewGroup)pane.getParent();int index=parent.indexOfChild(pane);
        View slot=new View(activity);ViewGroup.LayoutParams params=pane.getLayoutParams();
        parent.removeViewAt(index);
        try {
            parent.addView(slot,index,params);draw(root());
            assertTrue("landscape content height="+slot.getHeight(),slot.getHeight()>=200);
            assertEquals(640,slot.getWidth());
        } finally {parent.removeView(slot);parent.addView(pane,index,params);}
        assertNotNull(findDescription(root(),"Page actions"));
    }
    @Test public void settingsKeepTheCurrentCategoryAcrossHomeAndRespectTheBackStack() {
        click(findDescription(root(),"Global settings"),"global settings");
        click(entry("Appearance"),"appearance");
        assertNotNull(findDescription(root(),"Theme"));assertNotNull(findDescription(root(),"Interface language"));
        leave();resume();assertEquals("settingsCategory",activity.getScreen$main());
        assertNotNull(findDescription(root(),"Theme"));assertNull(entry("System notification permission"));
        activity.onBackPressed();idle();assertEquals("settings",activity.getScreen$main());
        click(entry("Notifications and sound"),"notifications");
        assertNotNull(entry("System notification permission"));assertNull(findDescription(root(),"Quiet hours start"));
        activity.onBackPressed();idle();click(entry("Connections and proxy"),"connections");
        click(entry("Configure proxy"),"proxy form");
        assertEquals("network",activity.getScreen$main());
        View save=find(root(),v->v instanceof Button && "Save for next app start".contentEquals(((Button)v).getText()));
        assertNotNull(save); assertTrue("loaded network form",activity.getPages$main().canResumeNetwork());
        leave(); assertSame(save,find(root(),v->v==save));
        resume(); assertEquals("network",activity.getScreen$main());
        assertSame(save,find(root(),v->v==save));
        activity.onBackPressed();idle();assertNotNull(entry("Configure proxy"));
        activity.onBackPressed();idle();assertNotNull(entry("Appearance"));
        activity.onBackPressed();idle();assertEquals("home",activity.getScreen$main());
    }
    @Test public void settingSearchReopensTheRightRowWithoutWritingOnNavigation() {
        click(findDescription(root(),"Global settings"),"global settings");
        android.widget.EditText search=(android.widget.EditText)find(root(),v->v instanceof android.widget.EditText);
        search.setText("Theme");idle();click(entry("Theme"),"theme search result");
        assertNotNull(findDescription(root(),"Theme"));
        activity.onBackPressed();idle();
        assertEquals("Theme",((android.widget.EditText)find(root(),v->v instanceof android.widget.EditText)).getText().toString());
        assertNull(entry("Notifications and sound"));assertFalse(operations.contains("policy.set"));
    }
    @Test public void defaultOffWaitsForForegroundRevalidationAndReattachesSameWebView() throws Exception {
        begin(false);leave();releaseOpen();idle();
        assertTrue("a grant delivered behind Home must not navigate",loads.isEmpty());assertTrue(profiles.isEmpty());
        assertNoBackgroundViewOrLaunch();

        deferList=deferNetwork=true;
        resume();assertNotNull(pendingList);assertTrue(loads.isEmpty());assertNoBackgroundViewOrLaunch();
        releaseList();idle();assertNotNull(pendingNetwork);assertTrue(loads.isEmpty());assertNoBackgroundViewOrLaunch();
        releaseNetwork();idle();assertEquals(1,loads.size());WebView web=loads.get(0);assertShown(web);

        leave();assertTrue(renderingPaused.contains(web));assertNoHiddenUi(web);
        resume();assertShown(web);assertFalse(renderingPaused.contains(web));
        assertSingleNavigation(web);assertNoServiceRequests();
    }
    @Test public void confirmedPreloadIsMutedAndWaitsForExplicitPresentation() throws Exception {
        setBackgroundMode("current");begin(true);releaseOpen();idle();showPreloadedSite();assertNoServiceRequests();
    }
    @Test public void automaticPreloadIsSilentEvenWithAllMode() throws Exception {
        setBackgroundMode("all");preloadEnabled=true;activity.policyChanged$main(true,activity.getPolicyGeneration$main());idle();
        assertEquals(1,opens);assertTrue(operations.contains("openExistingWeb"));assertNoServiceRequests();
        releaseOpen();idle();showPreloadedSite();assertNoServiceRequests();
    }
    @Test public void currentModeWithoutNotificationPermissionKeepsOnlyTheSelectedDocumentRunning() throws Exception {
        Shadows.shadowOf(activity.getSystemService(android.app.NotificationManager.class)).setNotificationsEnabled(false);
        setBackgroundMode("current");loadFirstTab();WebView first=loads.get(0);
        openNewTabFromOverview("New tab on "+NAME);WebView second=loads.get(1);
        leave();assertTrue(renderingPaused.contains(first));assertFalse(renderingPaused.contains(second));
        assertNoHiddenUi(second);assertNoServiceRequests();
        assertFalse(devices.get(devices.size()-1).getBoolean("notificationPermission"));
        assertTrue(devices.get(devices.size()-1).getBoolean("eligible"));
        resume();assertShown(second);assertEquals(2,opens);
    }
    @Test public void disablingBackgroundPolicyParksWithoutDestroyingPage() throws Exception {
        setBackgroundMode("current");loadFirstTab();WebView web=loads.get(0);
        leave();assertFalse(renderingPaused.contains(web));resume();setBackgroundMode("off");
        leave();assertTrue(renderingPaused.contains(web));assertNoServiceRequests();
        resume();assertShown(web);assertSingleNavigation(web);
    }
    @Test public void allModeKeepsBothPagesSilentAndLockRevokesBoth() throws Exception {
        setBackgroundMode("all");loadFirstTab();
        openNewTabFromOverview("New tab on "+NAME);assertEquals(2,loads.size());
        leave();assertTrue(renderingPaused.isEmpty());assertNoServiceRequests();
        for(WebView web:loads)assertEquals(Boolean.TRUE,audioMuted.get(web));
        activity.sendBroadcast(new Intent(Intent.ACTION_SCREEN_OFF));idle();
        for(WebView web:loads)assertTrue(Shadows.shadowOf(web).wasDestroyCalled());
        assertFalse(devices.get(devices.size()-1).getBoolean("eligible"));
        resume();assertEquals("home",activity.getScreen$main());assertNoBackgroundViewOrLaunch();
        assertEquals(2,loads.size());assertEquals(2,opens);
    }
    private void tapPermissionCard(boolean approve, boolean enabled) throws Exception {
        nativeAccount = true; allowApprove = enabled;
        // Install the opted-in account before posting. Switching identities on return
        // deliberately withdraws the previous account's pending notification.
        leave();resume();
        Server server = activity.getServers$main().get(ID);
        assertEquals("verified",server.getLoginState());
        HostNotifications host = activity.getNotifications$main();
        leave();
        org.json.JSONObject item = new org.json.JSONObject().put("actionId",ID2).put("kind","waiting")
            .put("detail","permission").put("requestLabel","Read #11234567").put("canDecide",true);
        assertTrue(host.post$main(server,item));
        android.app.Notification card = activity.getSystemService(android.app.NotificationManager.class)
            .getActiveNotifications()[0].getNotification();
        String action = Shadows.shadowOf(card.actions[approve?0:1].actionIntent).getSavedIntent().getAction();
        assertTrue(host.recordOpen$main(action));
        assertFalse(host.recordOpen$main(action));
        controller.newIntent(Intent.makeMainActivity(activity.getComponentName()));
        resume();
    }
    @Test public void buttonRestoresExactNativeAccountAndSubmitsOnlyOneDecision() throws Exception {
        tapPermissionCard(false,true);
        assertEquals(1,decisions.size());
        org.json.JSONObject command = decisions.get(0);
        assertEquals(5,command.length());
        assertEquals("deny",command.getString("verb")); assertEquals(ID2,command.getString("actionId"));
        assertEquals(ID,command.getString("serverId"));assertEquals(7L,command.getLong("authEpoch"));
        assertTrue(operations.indexOf("service.status")<operations.indexOf("service.decision"));
        controller.newIntent(Intent.makeMainActivity(activity.getComponentName()).putExtra("verb","approve")
                .putExtra("actionId",ID2));idle();
        assertEquals(1,decisions.size());assertFalse(operations.contains("inbox.view"));
    }
    @Test public void approveIsAlsoSingleUseAndNeverAnAlwaysAllowRule() throws Exception {
        tapPermissionCard(true,true);
        assertEquals(1,decisions.size());assertEquals("approve",decisions.get(0).getString("verb"));
        assertEquals(5,decisions.get(0).length());
        leave();resume();assertEquals(1,decisions.size());
    }
    @Test public void disabledServerOverrideFallsBackToInboxWithoutSending() throws Exception {
        tapPermissionCard(true,false);
        assertEquals("inbox",activity.getScreen$main());assertEquals(ID,activity.getCurrent$main());
        assertTrue(decisions.isEmpty());assertTrue(operations.contains("inbox.list"));
    }
    @Test public void lockScreenRevokesRetainedWebView() throws Exception {
        loadFirstTab();WebView web=loads.get(0);leave();
        activity.sendBroadcast(new Intent(Intent.ACTION_SCREEN_OFF));idle();
        assertTrue(Shadows.shadowOf(web).wasDestroyCalled());
        assertNotEquals(0,activity.getWindow().getAttributes().flags & android.view.WindowManager.LayoutParams.FLAG_SECURE);
        resume();assertEquals("home",activity.getScreen$main());assertNoBackgroundViewOrLaunch();assertSingleNavigation(web);
    }
    @Test public void disconnectInvalidatesAnAlreadyRequestedGrant() throws Exception {
        begin(false);menuItem("Disconnect");assertEquals(1,disconnects);
        leave();releaseOpen();idle();resume();assertTrue(loads.isEmpty());assertTrue(profiles.isEmpty());assertNoBackgroundViewOrLaunch();
    }
    @Test public void signOutInvalidatesAnAlreadyRequestedGrant() throws Exception {
        begin(false);menuItem("Sign out");confirm();assertEquals(1,logouts);
        leave();releaseOpen();idle();resume();assertTrue(loads.isEmpty());assertTrue(profiles.isEmpty());assertNoBackgroundViewOrLaunch();
    }
    @Test public void destroyedActivityRejectsLateCoreGrant() throws Exception {
        begin(false);leave();controller.destroy();destroyed=true;assertTrue(activity.isDestroyed());
        releaseOpen();idle();assertTrue(loads.isEmpty());assertTrue(profiles.isEmpty());
        assertNull(Shadows.shadowOf(activity.getApplication()).peekNextStartedActivity());
    }
    @Test public void unavailableProfileProviderStopsBeforeStorageOrNavigation(){
        multi=false;button("Open site");String toastBefore=ShadowToast.getTextOfLatestToast();leave();resume();
        assertEquals(0,opens);assertTrue(profiles.isEmpty());assertTrue(loads.isEmpty());assertNoBackgroundViewOrLaunch();assertNoServiceRequests();
        assertEquals("unavailable provider showed a Toast behind Home",toastBefore,ShadowToast.getTextOfLatestToast());
        assertEquals("home",activity.getScreen$main());
    }
    @Test public void pageRegistryCountsPendingAndPreloadReservationsAndIgnoresStaleTabCallbacks() throws Exception {
        Class<?> type=Class.forName("dev.narrafork.connector.PageRegistry");
        Constructor<?> constructor=type.getDeclaredConstructor();constructor.setAccessible(true);Object registry=constructor.newInstance();
        Object opened=tabState("OPENED"),preload=tabState("PRELOAD"),error=tabState("ERROR");
        Set<String> ids=new HashSet<>();String first=null;
        for(int i=0;i<8;i++) {
            Object tab=callRegistry(registry,"reserve",ID,NAME,(i%2==0)?opened:preload);
            assertNotNull("pending/preload tab reservation",tab);
            String id=(String)pageProperty(tab,"id");assertTrue(id.matches("[0-9a-f]{32}"));assertTrue(ids.add(id));
            if(i==0)first=id;
        }
        assertNull("ninth live tab exceeds the explicit cap",callRegistry(registry,"reserve",ID,NAME,opened));
        java.lang.reflect.Field entries=type.getDeclaredField("entries");entries.setAccessible(true);
        assertEquals(8,((java.util.Map<?,?>)entries.get(registry)).size());
        assertNotNull(callRegistry(registry,"close",first));
        Object replacement=callRegistry(registry,"reserve",ID,NAME,opened);
        String replacementId=(String)pageProperty(replacement,"id");assertTrue(ids.add(replacementId));
        assertFalse("late callback for the closed tab must be rejected",(Boolean)callRegistry(registry,"update",first,error,99));
        assertNull("late close cannot remove another tab",callRegistry(registry,"close",first));
        assertSame(replacement,callRegistry(registry,"get",replacementId));
        assertEquals(opened,pageProperty(replacement,"state"));
        assertEquals(8,type.getField("MAX_LIVE_TABS").getInt(null));
        assertEquals(1,type.getField("MAX_VISIBLE_MOBILE").getInt(null));
        assertEquals(2,type.getField("MAX_VISIBLE_TABLET").getInt(null));
    }
    @Test public void phoneSmallTabCountOverviewAndNativeDrawingAreAccessible() throws Exception {
        loadFirstTab();
        Button count=(Button)find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                v.getContentDescription().toString().contains("overview"));
        assertNotNull(count);assertEquals("1",count.getText().toString());assertTrue(count.getMinimumWidth()>=48);
        assertTrue(count.getContentDescription().toString().contains("1"));
        Bitmap pageShot=draw(root());assertEquals(activity.getResources().getDisplayMetrics().widthPixels,pageShot.getWidth());
        AlertDialog overview=showOverview();View overviewRoot=dialogRoot(overview);
        assertNotNull(find(overviewRoot,v->v instanceof TextView && NAME.equals(((TextView)v).getText().toString())));
        assertNotNull(find(overviewRoot,v->v instanceof TextView && ((TextView)v).getText().toString().contains("Current") &&
                ((TextView)v).getText().toString().contains("Opened")));
        assertNull("overview must not expose page URL",find(overviewRoot,v->v instanceof TextView && URL.equals(((TextView)v).getText().toString())));
        assertNotNull("each row has its own close action",findDescription(overviewRoot,"Close tab "+NAME));
        assertTrue(draw(overviewRoot).getHeight()>0);
    }
    @Test public void progressUpdatesOnlyTheActiveTabAndOverviewUsesGenericLoadingState() throws Exception {
        loadFirstTab();WebView web=loads.get(0);View oldShell=((ViewGroup)root()).getChildAt(0);
        Shadows.shadowOf(web).getWebViewClient().onPageStarted(web,URL,null);
        Shadows.shadowOf(web).getWebChromeClient().onProgressChanged(web,37);idle();
        assertSame("progress tick must not rebuild the activity",oldShell,((ViewGroup)root()).getChildAt(0));
        ProgressBar progress=(ProgressBar)find(root(),v->v instanceof ProgressBar);
        assertNotNull(progress);assertEquals(37,progress.getProgress());assertEquals(View.VISIBLE,progress.getVisibility());
        AlertDialog overview=showOverview();View overviewRoot=dialogRoot(overview);
        assertNotNull(find(overviewRoot,v->v instanceof TextView && ((TextView)v).getText().toString().contains("Loading")));
        assertNull(find(overviewRoot,v->v instanceof TextView && ((TextView)v).getText().toString().contains("site.invalid")));
        Shadows.shadowOf(web).getWebChromeClient().onProgressChanged(web,52);
        assertSame(oldShell,((ViewGroup)root()).getChildAt(0));assertEquals(52,progress.getProgress());
        overview.dismiss();Shadows.shadowOf(web).getWebViewClient().onPageFinished(web,URL);idle();
        assertSame(oldShell,((ViewGroup)root()).getChildAt(0));assertEquals(View.GONE,progress.getVisibility());
    }
    @Test public void largePhoneFontScaleKeepsOverviewActionsWithinTheScreen() throws Exception {
        loadFirstTab();Configuration large=new Configuration(activity.getResources().getConfiguration());large.fontScale=1.75f;
        applyConfiguration(large);assertTrue(activity.getResources().getConfiguration().fontScale>=1.7f);
        draw(root());AlertDialog overview=showOverview();View overviewRoot=dialogRoot(overview);Bitmap shot=draw(overviewRoot);
        assertTrue(shot.getWidth()>0);noHorizontalOverflow(overviewRoot);
        assertNotNull(findDescription(overviewRoot,"Close tab "+NAME));
    }
    @Test @Config(sdk=28, manifest=Config.NONE, qualifiers="en-rUS-w840dp-h1050dp-mdpi", shadows={
            Core.class, Features.class, Profiles.class, Route.class, NavigationSpy.class})
    public void narrowingSplitViewKeepsTheActiveDocumentAndItsServer() throws Exception {
        addSecondServer();loadFirstTab();openBesideSecondServer();
        WebView left=loads.get(0), right=loads.get(1);
        String selected=activity.getSelectedTabId$main();
        assertTrue(left.isAttachedToWindow() && right.isAttachedToWindow());
        assertEquals(ID2,activity.getCurrent$main());
        Configuration phone=new Configuration(activity.getResources().getConfiguration());
        phone.screenWidthDp=390;phone.smallestScreenWidthDp=390;applyConfiguration(phone);
        assertShown(right);
        assertFalse(left.isAttachedToWindow());assertFalse(Shadows.shadowOf(left).wasDestroyCalled());
        assertEquals(selected,activity.getSelectedTabId$main());assertEquals(ID2,activity.getCurrent$main());
        assertEquals(2,loads.size());
    }
    @Test @Config(sdk=28, manifest=Config.NONE, qualifiers="en-rUS-w840dp-h1050dp-mdpi", shadows={
            Core.class, Features.class, Profiles.class, Route.class, NavigationSpy.class})
    public void tabletShowsScrollableSelectedTabsAndPreloadStatus() throws Exception {
        Server second=addSecondServer();loadFirstTab();Configuration tablet=new Configuration(activity.getResources().getConfiguration());
        assertTrue("tablet qualifier supplies a wide layout",tablet.screenWidthDp>=720);
        assertTrue(activity.getCanRequestWeb$main());
        activity.preload$main(second);assertNoServiceRequests();
        assertNotNull("preload must request its server grant; ops="+operations,pendingOpen);releaseOpen();idle();
        Shadows.shadowOf(loads.get(1)).getWebChromeClient().onProgressChanged(loads.get(1),54);
        AlertDialog overview=showOverview();View overviewRoot=dialogRoot(overview);
        assertNotNull(find(overviewRoot,v->v instanceof TextView && ((TextView)v).getText().toString().contains("Preloaded")));
        overview.dismiss();
        openNewTabFromOverview("New tab on "+NAME2);
        openNewTabFromOverview("New tab on "+NAME2);
        int navigations=loads.size();
        WebView left=loads.get(0);
        click(find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                v.getContentDescription().toString().startsWith(NAME+",")),"switch to original tab");
        assertShown(left);
        click(find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                v.getContentDescription().toString().startsWith(NAME2+",")),"switch to another loaded tab");
        assertEquals(PROFILE2,profiles.get(find(root(),v->v instanceof WebView)).getName());
        View original=find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                v.getContentDescription().toString().startsWith(NAME+","));
        assertNotNull("original tab absent after B selection: "+buttonDescriptions(root()),original);click(original,"return to original tab");
        assertShown(left);assertEquals("A to B to A reuses existing WebViews",navigations,loads.size());
        openBesideSecondServer();assertEquals(5,loads.size());
        assertTrue(left.isAttachedToWindow());assertTrue(loads.get(4).isAttachedToWindow());
        openNewTabFromOverview("New tab on "+NAME2);
        openNewTabFromOverview("New tab on "+NAME2);
        openNewTabFromOverview("New tab on "+NAME2);
        assertEquals(8,loads.size());
        Configuration phone=new Configuration(activity.getResources().getConfiguration());phone.screenWidthDp=390;phone.smallestScreenWidthDp=390;
        applyConfiguration(phone);assertEquals("web",activity.getScreen$main());
        Button count=(Button)find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                v.getContentDescription().toString().contains("overview"));
        assertNotNull(count);assertEquals("8",count.getText().toString());assertEquals(8,loads.size());
        applyConfiguration(tablet);Bitmap shot=draw(root());assertTrue(shot.getWidth()>0);
        HorizontalScrollView strip=(HorizontalScrollView)find(root(),v->v instanceof HorizontalScrollView);
        assertNotNull(strip);assertTrue("tablet tab row must scroll horizontally: row="+strip.getChildAt(0).getWidth()+
                " viewport="+strip.getWidth()+" tabs="+((ViewGroup)strip.getChildAt(0)).getChildCount(),
                strip.getChildAt(0).getWidth()>strip.getWidth());
        Button selected=(Button)find(strip,v->v instanceof Button && v.isSelected());assertNotNull("active tab has clear selection",selected);
        assertEquals(8,((ViewGroup)find(strip,v->v instanceof Button).getParent()).getChildCount());
        assertNoServiceRequests();
    }
    @Test @Config(sdk=28, manifest=Config.NONE, qualifiers="en-rUS-w840dp-h1050dp-mdpi", shadows={
            Core.class, Features.class, Profiles.class, Route.class, NavigationSpy.class})
    public void toolbarFollowsTouchedPaneWithoutRebuildingEitherDocument() throws Exception {
        addSecondServer();loadFirstTab();openBesideSecondServer();
        WebView left=loads.get(0), right=loads.get(1);
        View shell=((ViewGroup)root()).getChildAt(0);draw(root());
        android.view.MotionEvent down=android.view.MotionEvent.obtain(1,1,android.view.MotionEvent.ACTION_DOWN,5,5,0);
        try { left.dispatchTouchEvent(down); } finally { down.recycle(); }
        idle();assertEquals(ID,activity.getCurrent$main());
        View actions=findDescription(root(),"Page actions");
        click(actions,"top page menu");
        AlertDialog menu=(AlertDialog)ShadowDialog.getLatestDialog();
        ListView list=menu.getListView();
        for(int i=0;i<list.getCount();i++) if("Reload site".equals(list.getItemAtPosition(i).toString())) {
            assertTrue(list.performItemClick(list.getChildAt(i-list.getFirstVisiblePosition()),i,list.getItemIdAtPosition(i)));
            idle();break;
        }
        assertEquals(1,Shadows.shadowOf(left).getReloadInvocations());
        assertEquals(0,Shadows.shadowOf(right).getReloadInvocations());
        assertSame(shell,((ViewGroup)root()).getChildAt(0));
        assertNotNull(find((View)actions.getParent(),v->v instanceof TextView && NAME.contentEquals(((TextView)v).getText())));
        applyConfiguration(new Configuration(activity.getResources().getConfiguration()));
        assertEquals(ID,activity.getCurrent$main());assertEquals(2,loads.size());
    }
    @Test public void lostRendererInHiddenTabIsDiscardedWithoutClosingTheVisibleOne() throws Exception {
        loadFirstTab();WebView hidden=loads.get(0);
        openNewTabFromOverview("New tab on "+NAME);WebView active=loads.get(1);
        assertShown(active);assertFalse(hidden.isAttachedToWindow());
        String selection=activity.getSelectedTabId$main();
        WebViewClient client=Shadows.shadowOf(hidden).getWebViewClient();
        assertTrue(client.onRenderProcessGone(hidden,new android.webkit.RenderProcessGoneDetail() {
            @Override public boolean didCrash(){return false;}
            @Override public int rendererPriorityAtExit(){return WebView.RENDERER_PRIORITY_WAIVED;}
        }));
        idle();assertTrue("lost renderer was retained for reattachment",Shadows.shadowOf(hidden).wasDestroyCalled());
        assertShown(active);assertEquals(selection,activity.getSelectedTabId$main());
        Button count=(Button)find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                v.getContentDescription().toString().contains("overview"));
        assertNotNull(count);assertEquals("1",count.getText().toString());assertEquals(2,loads.size());
    }
    @Test public void closedWebViewCallbacksCannotChangeTheReplacementTab() throws Exception {
        loadFirstTab();WebView old=loads.get(0);WebChromeClient staleChrome=Shadows.shadowOf(old).getWebChromeClient();
        WebViewClient staleClient=Shadows.shadowOf(old).getWebViewClient();AlertDialog overview=showOverview();
        click(findDescription(dialogRoot(overview),"Close tab "+NAME),"close first tab");confirm();assertEquals("home",activity.getScreen$main());
        assertTrue(Shadows.shadowOf(old).wasDestroyCalled());
        button("Open site");assertEquals(2,opens);releaseOpen();idle();WebView current=loads.get(1);assertNotSame(old,current);
        assertShown(current);assertNoServiceRequests();
        Shadows.shadowOf(current).getWebChromeClient().onProgressChanged(current,33);idle();
        View shell=((ViewGroup)root()).getChildAt(0);ProgressBar progress=(ProgressBar)find(root(),v->v instanceof ProgressBar);
        assertNotNull(progress);assertEquals(33,progress.getProgress());
        staleChrome.onProgressChanged(old,99);staleClient.onPageFinished(old,URL);idle();
        assertSame(shell,((ViewGroup)root()).getChildAt(0));assertEquals("stale callback left new tab progress untouched",33,progress.getProgress());
        AlertDialog currentOverview=showOverview();assertNotNull(find(dialogRoot(currentOverview),v->v instanceof TextView &&
                ((TextView)v).getText().toString().contains("Loading")));
    }
}
