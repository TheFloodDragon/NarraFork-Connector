package dev.narrafork.connector;

import android.app.Activity;
import android.content.Context;
import android.net.Uri;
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
    static boolean multi, selected, deferList;
    static Function1<JSONObject, Unit> pendingOpen, pendingList;
    static JSONObject pendingOpenRecord;
    static Function0<Unit> ready, stopped;
    static String requestedToken, grantedToken;
    static final Set<String> requestedTokens = new HashSet<>(), grantedTokens = new HashSet<>();
    static int begins, opens, logouts;
    static final List<WebView> loads = new ArrayList<>();
    static final List<Boolean> loadWhileBackground = new ArrayList<>();
    static final Map<WebView, Profile> profiles = new IdentityHashMap<>();
    static final List<String> operations = new ArrayList<>();

    static void reset() {
        multi = selected = true; deferList = false; pendingOpen = pendingList = null; pendingOpenRecord = null;
        ready = stopped = null; requestedToken = grantedToken = null; begins = opens = logouts = 0;
        requestedTokens.clear(); grantedTokens.clear();
        loads.clear(); loadWhileBackground.clear(); profiles.clear(); operations.clear();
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
                    JSONObject direct = new JSONObject().put("mode", "direct");
                    done.invoke(ok(new JSONObject().put("proxy", direct).put("activeProxy", direct).put("restartRequired", false))); return;
                case "policy.get": done.invoke(ok(new JSONObject().put("settings", new JSONObject()))); return;
                case "logout": logouts++; selected = false; done.invoke(ok(new JSONObject())); return;
                case "device.scope": case "device.update": case "device.revoke": done.invoke(ok(new JSONObject())); return;
                default: throw new AssertionError("Unexpected core command: " + op);
            }
        }
    }
    @Implements(value=WebTaskService.Companion.class, isInAndroidSdk=false)
    public static class ServiceLease {
        @Implementation protected void begin(Activity a, String token, Function0<Unit> onReady, Function0<Unit> onStopped, Function0<Unit> onDenied) {
            assertTrue("FGS registration was not made from foreground", ((MainActivity)a).getReady$main());
            begins++; requestedToken = token; requestedTokens.add(token);
            ready = () -> { if (requestedTokens.remove(token)) { grantedTokens.add(token); grantedToken = token; } return onReady.invoke(); };
            stopped = () -> { clear(token); return onStopped.invoke(); };
        }
        private static void clear(String token) {
            requestedTokens.remove(token); grantedTokens.remove(token);
            if (token.equals(requestedToken)) requestedToken = null;
            if (token.equals(grantedToken)) grantedToken = grantedTokens.stream().findFirst().orElse(null);
        }
        @Implementation protected boolean holdsGrant(String token) { return grantedTokens.contains(token); }
        @Implementation protected boolean isLive(String token) { return grantedTokens.contains(token); }
        // Retain the callbacks so tests can deliberately deliver one after revocation.
        @Implementation protected void end(Context context, String token) { clear(token); }
    }
    @Implements(value=WebViewFeature.class, isInAndroidSdk=false)
    public static class Features {
        @Implementation protected static boolean isFeatureSupported(String key) {
            return WebViewFeature.PROXY_OVERRIDE.equals(key) || (multi && WebViewFeature.MULTI_PROFILE.equals(key));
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
        @Implementation @Override protected void loadUrl(String url, Map<String,String> headers) {
            assertTrue(URL.equals(url) || URL2.equals(url)); assertTrue(profiles.containsKey(web));
            loads.add(web); loadWhileBackground.add(!((MainActivity)web.getContext()).getReady$main());
            super.loadUrl(url, headers);
        }
    }
}
