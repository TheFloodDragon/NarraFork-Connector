package dev.narrafork.connector;

import android.app.Activity;
import android.content.Context;
import android.webkit.CookieManager;
import android.webkit.ServiceWorkerClient;
import android.webkit.ServiceWorkerController;
import android.webkit.ServiceWorkerWebSettings;
import android.webkit.WebView;
import androidx.webkit.Profile;
import androidx.webkit.ProxyConfig;
import androidx.webkit.ProxyController;
import androidx.webkit.WebViewCompat;
import androidx.webkit.WebViewFeature;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.IdentityHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.Executor;
import kotlin.Unit;
import kotlin.jvm.functions.Function0;
import kotlin.jvm.functions.Function1;
import org.json.JSONArray;
import org.json.JSONObject;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.annotation.RealObject;
import org.robolectric.shadows.ShadowWebView;
import static org.junit.Assert.*;

/** Only external boundaries: native core, FGS callbacks and AndroidX WebKit provider. */
public final class ContinuityFakes {
    static final String ID = "0123456789abcdef0123456789abcdef", PROFILE = "abcdef0123456789abcdef0123456789";
    static final String URL = "https://site.invalid/work/", NAME = "Continuity fixture";
    static final String ID2 = "1123456789abcdef0123456789abcdef", PROFILE2 = "bbcdef0123456789abcdef0123456789";
    static final String URL2 = "https://other.invalid/work/", NAME2 = "Second fixture";
    static boolean multi, selected, deferList, deferNetwork, preloadEnabled;
    static String backgroundMode;
    static Function1<JSONObject, Unit> pendingOpen, pendingList, pendingNetwork;
    static JSONObject pendingOpenRecord;
    static Function0<Unit> ready, stopped, denied, userClose;
    static final Set<String> requestedTokens = new HashSet<>(), grantedTokens = new HashSet<>();
    static int begins, opens, disconnects, logouts;
    static final List<Boolean> renderingRequestsWithAttachedPage = new ArrayList<>();
    static final List<WebView> loads = new ArrayList<>();
    static final List<Boolean> loadWhileBackground = new ArrayList<>(), loadWhileMuted = new ArrayList<>();
    static final Map<WebView, Profile> profiles = new IdentityHashMap<>();
    static final Map<WebView, Boolean> audioMuted = new IdentityHashMap<>();
    static final Set<WebView> renderingPaused = Collections.newSetFromMap(new IdentityHashMap<>());
    static boolean restoreLayout;
    static int paneLimit;
    static final List<String> operations = new ArrayList<>();

    static void reset() {
        restoreLayout = false; paneLimit = 2;
        multi = selected = true; deferList = deferNetwork = preloadEnabled = false; backgroundMode = null;
        pendingOpen = pendingList = pendingNetwork = null; pendingOpenRecord = null;
        ready = stopped = denied = userClose = null; begins = opens = disconnects = logouts = 0;
        requestedTokens.clear(); grantedTokens.clear(); renderingRequestsWithAttachedPage.clear();
        loads.clear(); loadWhileBackground.clear(); loadWhileMuted.clear(); profiles.clear(); audioMuted.clear();
        renderingPaused.clear(); operations.clear();
    }
    static JSONObject record() throws Exception { return record(ID, PROFILE, NAME, URL); }
    static JSONObject record2() throws Exception { return record(ID2, PROFILE2, NAME2, URL2); }
    static JSONObject record(String id, String profile, String name, String url) throws Exception {
        return new JSONObject().put("id", id).put("profile", profile).put("name", name).put("url", url)
                .put("authEpoch", 7).put("selected", selected).put("userId", JSONObject.NULL).put("cleanup", JSONObject.NULL);
    }
    static JSONObject ok(Object value) throws Exception { return new JSONObject().put("ok", true).put("data", value); }
    static void releaseOpen() throws Exception {
        assertNotNull("no pending core grant", pendingOpen);
        Function1<JSONObject,Unit> grant = pendingOpen; pendingOpen = null;
        JSONObject reply = pendingOpenRecord; pendingOpenRecord = null; grant.invoke(ok(reply));
    }
    static void releaseList() throws Exception {
        assertNotNull("resume should be waiting for list revalidation", pendingList);
        Function1<JSONObject,Unit> list = pendingList; pendingList = null; deferList = false;
        list.invoke(ok(new JSONArray().put(record())));
    }
    static void releaseNetwork() throws Exception {
        assertNotNull("resume should be waiting for network revalidation", pendingNetwork);
        Function1<JSONObject,Unit> network = pendingNetwork; pendingNetwork = null; deferNetwork = false;
        network.invoke(networkReply());
    }
    private static JSONObject networkReply() throws Exception {
        JSONObject direct = new JSONObject().put("mode", "direct");
        return ok(new JSONObject().put("proxy", direct).put("activeProxy", direct).put("restartRequired", false));
    }
    private static JSONObject policyReply() throws Exception {
        JSONObject settings = new JSONObject();
        if (backgroundMode != null) settings.put("backgroundWebRendering", new JSONObject().put("value", backgroundMode));
        if (preloadEnabled) settings.put("preloadWebPage", new JSONObject().put("value", true));
        settings.put("restoreLayout", new JSONObject().put("value", restoreLayout));
        settings.put("maxPanes", new JSONObject().put("value", paneLimit));
        for (String key : List.of("theme", "language")) {
            settings.put(key, new JSONObject().put("type", "choice").put("scope", "globalOnly")
                    .put("override", JSONObject.NULL).put("parentValue", "system").put("source", "builtin")
                    .put("value", "system").put("choices", new JSONArray().put("system").put(key.equals("theme") ? "dark" : "en")));
        }
        return ok(new JSONObject().put("scope", "global").put("serverId", JSONObject.NULL)
                .put("revision", 1).put("settings", settings));
    }
    @Implements(value=CoreClient.class, isInAndroidSdk=false)
    public static class Core {
        @Implementation protected void __constructor__(Context c) {}
        @Implementation protected void close() {}
        @Implementation protected void request(JSONObject req, Function1<JSONObject,Unit> done) throws Exception { respond(req, done); }
        @Implementation protected void nativeRequest(JSONObject req, Function1<JSONObject,Unit> done) throws Exception { respond(req, done); }
        private void respond(JSONObject req, Function1<JSONObject,Unit> done) throws Exception {
            String op = req.getString("op"); operations.add(op);
            switch(op) {
                case "open": case "openExistingWeb":
                    String id = req.getString("serverId");
                    assertTrue(ID.equals(id) || ID2.equals(id)); assertEquals(7, req.getLong("authEpoch"));
                    assertNull("overlapping core grants", pendingOpen); opens++; pendingOpen = done;
                    pendingOpenRecord = ID.equals(id) ? record() : record2(); return;
                case "list":
                    if (deferList) { assertNull(pendingList); pendingList = done; }
                    else done.invoke(ok(new JSONArray().put(record()))); return;
                case "network.get":
                    if (deferNetwork) { assertNull(pendingNetwork); pendingNetwork = done; }
                    else done.invoke(networkReply()); return;
                case "policy.get": done.invoke(policyReply()); return;
                case "connect": assertEquals(ID,req.getString("serverId")); selected = true; done.invoke(ok(record())); return;
                case "disconnect": disconnects++; selected = false; done.invoke(ok(new JSONObject())); return;
                case "logout": logouts++; selected = false; done.invoke(ok(new JSONObject())); return;
                case "device.scope": case "device.update": case "device.revoke": done.invoke(ok(new JSONObject())); return;
                default: throw new AssertionError("Unexpected core command: " + op);
            }
        }
    }
    @Implements(value=WebTaskService.Companion.class, isInAndroidSdk=false)
    public static class ServiceLease {
        @Implementation protected void begin(Activity a, String token, Function0<Unit> onReady, Function0<Unit> onStopped, Function0<Unit> onDenied) {
            register(a, token, onReady, onStopped, onDenied, null);
        }
        @Implementation protected void beginForRendering(Activity a, String token, Function0<Unit> onReady,
                Function0<Unit> onStopped, Function0<Unit> onDenied, Function0<Unit> onUserClose) {
            renderingRequestsWithAttachedPage.add(loads.stream().anyMatch(WebView::isAttachedToWindow));
            register(a, token, onReady, onStopped, onDenied, onUserClose);
        }
        private static void register(Activity a, String token, Function0<Unit> onReady, Function0<Unit> onStopped,
                Function0<Unit> onDenied, Function0<Unit> onUserClose) {
            assertTrue("FGS registration was not made from foreground", ((MainActivity)a).getReady$main());
            begins++; assertTrue(requestedTokens.add(token));
            ready = () -> { if (requestedTokens.remove(token)) grantedTokens.add(token); return onReady.invoke(); };
            stopped = () -> { clear(token); return onStopped.invoke(); };
            denied = () -> { clear(token); return onDenied.invoke(); };
            userClose = onUserClose == null ? null : () -> { clear(token); return onUserClose.invoke(); };
        }
        private static void clear(String token) {
            requestedTokens.remove(token); grantedTokens.remove(token);
        }
        @Implementation protected boolean holdsGrant(String token) { return grantedTokens.contains(token); }
        @Implementation protected boolean isLive(String token) { return grantedTokens.contains(token); }
        // Retain the callbacks so tests can deliberately deliver one after revocation.
        @Implementation protected void end(Context context, String token) { clear(token); }
    }
    @Implements(value=WebViewFeature.class, isInAndroidSdk=false)
    public static class Features {
        @Implementation protected static boolean isFeatureSupported(String key) {
            return WebViewFeature.PROXY_OVERRIDE.equals(key) || WebViewFeature.MUTE_AUDIO.equals(key) ||
                    (multi && WebViewFeature.MULTI_PROFILE.equals(key));
        }
    }
    @Implements(value=ProxyController.class, isInAndroidSdk=false)
    public static class Route {
        @Implementation protected static ProxyController getInstance() {
            return new ProxyController() {
                public void setProxyOverride(ProxyConfig c, Executor e, Runnable ready) { e.execute(ready); }
                public void clearProxyOverride(Executor e, Runnable ready) { throw new AssertionError("Unexpected OS proxy fallback"); }
            };
        }
    }
    @Implements(value=WebViewCompat.class, isInAndroidSdk=false)
    public static class Profiles {
        @Implementation protected static void setProfile(WebView view, String name) {
            assertTrue(multi); assertTrue(PROFILE.equals(name) || PROFILE2.equals(name) || name.matches("nf_share_[0-9a-f]{32}"));
            assertFalse(profiles.containsKey(view));
            ServiceWorkerController workers = new Workers();
            Profile profile = (Profile) Proxy.newProxyInstance(Profile.class.getClassLoader(), new Class<?>[]{Profile.class}, (p,m,args)-> {
                switch (m.getName()) {
                    case "getName": return name;
                    case "getServiceWorkerController": return workers;
                    case "getCookieManager": return CookieManager.getInstance();
                    default: throw new AssertionError("Unsupported WebKit fixture call: " + m.getName());
                }
            });
            profiles.put(view, profile);
        }
        @Implementation protected static Profile getProfile(WebView view) {
            Profile profile = profiles.get(view); assertNotNull("anonymous WebView partition", profile); return profile;
        }
        @Implementation protected static void setAudioMuted(WebView view, boolean muted) {
            audioMuted.put(view, muted);
        }
    }
    private static class Workers extends ServiceWorkerController {
        private final ServiceWorkerWebSettings settings = new ServiceWorkerWebSettings() {
            boolean content, file, block; int cache;
            public boolean getAllowContentAccess() { return content; } public void setAllowContentAccess(boolean b) { content=b; }
            public boolean getAllowFileAccess() { return file; } public void setAllowFileAccess(boolean b) { file=b; }
            public boolean getBlockNetworkLoads() { return block; } public void setBlockNetworkLoads(boolean b) { block=b; }
            public int getCacheMode() { return cache; } public void setCacheMode(int m) { cache=m; }
        };
        public ServiceWorkerWebSettings getServiceWorkerWebSettings() { return settings; }
        public void setServiceWorkerClient(ServiceWorkerClient client) {}
    }
    /** Record actual production loadUrl invocations. ShadowWebView does not perform I/O or run Chromium. */
    @Implements(WebView.class)
    public static class NavigationSpy extends ShadowWebView {
        @RealObject WebView web;
        @Implementation public void onPause() { renderingPaused.add(web); }
        @Implementation public void onResume() { renderingPaused.remove(web); }
        @Implementation @Override protected void loadUrl(String url, Map<String,String> headers) {
            assertTrue(URL.equals(url) || URL2.equals(url));
            Profile profile = profiles.get(web);
            assertNotNull("navigation without an isolated profile", profile);
            assertEquals(URL.equals(url) ? PROFILE : PROFILE2, profile.getName());
            MainActivity activity = (MainActivity)web.getContext();
            assertTrue("navigation without a validated WebView route", activity.getWebNetworkReady$main());
            loads.add(web); loadWhileBackground.add(!activity.getReady$main());
            loadWhileMuted.add(Boolean.TRUE.equals(audioMuted.get(web)));
            super.loadUrl(url, headers);
        }
    }
}
