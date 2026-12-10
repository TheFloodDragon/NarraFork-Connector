package dev.narrafork.connector;

import android.app.AlertDialog;
import android.content.Context;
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
        begin(false);deliverReady();releaseOpen();idle();assertEquals(1,loads.size());
        WebView web=loads.get(0);
        Shadows.shadowOf(web).getWebChromeClient().onProgressChanged(web,100);
        Shadows.shadowOf(web).getWebViewClient().onPageFinished(web,URL);idle();
    }
    private Server addSecondServer() throws Exception {
        Server server=Server.Companion.parse(record2());activity.getServers$main().put(ID2,server);return server;
    }
    private void openNewTabFromOverview(String expectedDescription) throws Exception {
        AlertDialog dialog=showOverview();
        View plus=findDescription(dialogRoot(dialog),expectedDescription);
        click(plus,"new tab control");assertNotNull(ready);deliverReady();assertNotNull(pendingOpen);releaseOpen();idle();
    }
    private void openBesideSecondServer() throws Exception {
        click(findDescription(root(),"Open a new tab beside"),"tablet new tab beside");
        AlertDialog chooser=(AlertDialog)ShadowDialog.getLatestDialog();ListView choices=chooser.getListView();boolean opened=false;
        for(int i=0;i<choices.getCount();i++) if(choices.getItemAtPosition(i).toString().startsWith(NAME2+"\n")) {
            assertTrue(choices.performItemClick(choices.getChildAt(i-choices.getFirstVisiblePosition()),i,choices.getItemIdAtPosition(i)));
            idle();opened=true;break;
        }
        assertTrue("second server offered for a visible side tab",opened);deliverReady();releaseOpen();idle();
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
        String toastBefore=ShadowToast.getTextOfLatestToast();assertEquals(0,liveDialogs());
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
        assertEquals("background page callback showed a Toast",toastBefore,ShadowToast.getTextOfLatestToast());assertEquals(0,liveDialogs());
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
        multi=false;begin(false);leave();String toastBefore=ShadowToast.getTextOfLatestToast();deliverReady();resume();
        assertEquals(0,opens);assertTrue(profiles.isEmpty());assertTrue(loads.isEmpty());assertNoBackgroundViewOrLaunch();
        assertEquals("unavailable provider showed a Toast",toastBefore,ShadowToast.getTextOfLatestToast());
        assertEquals("home",activity.getScreen$main());
    }
    @Test public void readyWithoutALiveServiceGrantCannotNavigate() {
        begin(false); leave(); requestedToken = null; requestedTokens.clear(); deliverReady(); resume();
        assertNull(grantedToken); assertEquals(0,opens); assertTrue(profiles.isEmpty()); assertTrue(loads.isEmpty());
        assertNoBackgroundViewOrLaunch();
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
            Core.class, ServiceLease.class, Features.class, Profiles.class, Route.class, NavigationSpy.class})
    public void tabletShowsScrollableSelectedTabsAndPreloadStatus() throws Exception {
        Server second=addSecondServer();loadFirstTab();Configuration tablet=new Configuration(activity.getResources().getConfiguration());
        assertTrue("tablet qualifier supplies a wide layout",tablet.screenWidthDp>=720);
        assertTrue(activity.getCanRequestWeb$main());int beginsBefore=begins;
        activity.preload$main(second);assertEquals("preload reserves an FGS lease",beginsBefore+1,begins);
        deliverReady();assertNotNull("preload must request its server grant; ops="+operations,pendingOpen);releaseOpen();idle();
        Shadows.shadowOf(loads.get(1)).getWebChromeClient().onProgressChanged(loads.get(1),54);
        AlertDialog overview=showOverview();View overviewRoot=dialogRoot(overview);
        assertNotNull(find(overviewRoot,v->v instanceof TextView && ((TextView)v).getText().toString().contains("Preloaded")));
        overview.dismiss();
        openNewTabFromOverview("New tab on "+NAME2);
        openNewTabFromOverview("New tab on "+NAME2);
        int navigations=loads.size();
        click(find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                v.getContentDescription().toString().startsWith(NAME+",")),"switch to original tab");
        click(find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                v.getContentDescription().toString().startsWith(NAME2+",")),"switch to another loaded tab");
        View original=find(root(),v->v instanceof Button && v.getContentDescription()!=null &&
                v.getContentDescription().toString().startsWith(NAME+","));
        assertNotNull("original tab absent after B selection: "+buttonDescriptions(root()),original);click(original,"return to original tab");
        assertEquals("A to B to A reuses existing WebViews",navigations,loads.size());
        openBesideSecondServer();assertEquals(5,loads.size());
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
    }
    @Test public void closedWebViewCallbacksCannotChangeTheReplacementTab() throws Exception {
        loadFirstTab();WebView old=loads.get(0);WebChromeClient staleChrome=Shadows.shadowOf(old).getWebChromeClient();
        WebViewClient staleClient=Shadows.shadowOf(old).getWebViewClient();AlertDialog overview=showOverview();
        click(findDescription(dialogRoot(overview),"Close tab "+NAME),"close first tab");confirm();assertEquals("home",activity.getScreen$main());
        button("Open site");assertEquals(2,begins);deliverReady();releaseOpen();idle();WebView current=loads.get(1);assertNotSame(old,current);
        Shadows.shadowOf(current).getWebChromeClient().onProgressChanged(current,33);idle();
        View shell=((ViewGroup)root()).getChildAt(0);ProgressBar progress=(ProgressBar)find(root(),v->v instanceof ProgressBar);
        assertNotNull(progress);assertEquals(33,progress.getProgress());
        staleChrome.onProgressChanged(old,99);staleClient.onPageFinished(old,URL);idle();
        assertSame(shell,((ViewGroup)root()).getChildAt(0));assertEquals("stale callback left new tab progress untouched",33,progress.getProgress());
        AlertDialog currentOverview=showOverview();assertNotNull(find(dialogRoot(currentOverview),v->v instanceof TextView &&
                ((TextView)v).getText().toString().contains("Loading")));
    }
}
