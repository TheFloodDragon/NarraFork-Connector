package dev.narrafork.connector;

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
import java.util.IdentityHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.Executor;
import kotlin.Unit;
import kotlin.jvm.functions.Function1;
import org.json.JSONArray;
import org.json.JSONObject;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.annotation.RealObject;
import org.robolectric.shadows.ShadowWebView;
import static org.junit.Assert.*;

/** Only external boundaries: native core and AndroidX WebKit provider. */
public final class ContinuityFakes {
    static final String ID = "0123456789abcdef0123456789abcdef", PROFILE = "abcdef0123456789abcdef0123456789";
    static final String URL = "https://site.invalid/work/", NAME = "Continuity fixture";
    static final String ID2 = "1123456789abcdef0123456789abcdef", PROFILE2 = "bbcdef0123456789abcdef0123456789";
    static final String URL2 = "https://other.invalid/work/", NAME2 = "Second fixture";
    static boolean multi, selected, deferList, deferNetwork, preloadEnabled;
    static String backgroundMode;
    static boolean nativeAccount, allowApprove;
    static final List<JSONObject> decisions = new ArrayList<>();
    static Function1<JSONObject, Unit> pendingOpen, pendingList, pendingNetwork;
    static JSONObject pendingOpenRecord;
    static int opens, disconnects, logouts;
    static final List<JSONObject> devices = new ArrayList<>();
    static final List<WebView> loads = new ArrayList<>();
    static final List<Boolean> loadWhileBackground = new ArrayList<>(), loadWhileMuted = new ArrayList<>();
    static final Map<WebView, Profile> profiles = new IdentityHashMap<>();
    static final Map<WebView, Boolean> audioMuted = new IdentityHashMap<>();
    static final Set<WebView> renderingPaused = Collections.newSetFromMap(new IdentityHashMap<>());
    static boolean restoreLayout;
    static boolean includeSecond, includeNested, managerBridge;
    static WebView manager;
    static WebViewCompat.WebMessageListener receiver;
    static final String MANAGER = "https://appassets.androidplatform.net/assets/ui/index.html";
    static final List<String> locations = new ArrayList<>();
    static int paneLimit;
    static final List<String> operations = new ArrayList<>();

    static void reset() {
        restoreLayout = false; paneLimit = 2;
        includeSecond = includeNested = managerBridge = false;
        manager = null; receiver = null; locations.clear();
        multi = selected = true; deferList = deferNetwork = preloadEnabled = false; backgroundMode = null;
        pendingOpen = pendingList = pendingNetwork = null; pendingOpenRecord = null;
        opens = disconnects = logouts = 0;
        devices.clear(); decisions.clear(); nativeAccount = allowApprove = false;
        loads.clear(); loadWhileBackground.clear(); loadWhileMuted.clear(); profiles.clear(); audioMuted.clear();
        renderingPaused.clear(); operations.clear();
    }
    static JSONObject record() throws Exception { return record(ID, PROFILE, NAME, URL); }
    static JSONObject record2() throws Exception { return record(ID2, PROFILE2, NAME2, URL2); }
    static JSONObject record(String id, String profile, String name, String url) throws Exception {
        return new JSONObject().put("id", id).put("profile", profile).put("name", name).put("url", url)
                .put("authEpoch", 7).put("selected", selected).put("userId", nativeAccount ? "fixture-user" : JSONObject.NULL).put("cleanup", JSONObject.NULL)
                .put("loginMode", nativeAccount ? "native" : "web")
                .put("loginState", !selected ? "disconnected" : nativeAccount ? "verified" : "webUnknown")
                .put("verifiedAt", nativeAccount ? 1700000000000L : JSONObject.NULL);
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
        list.invoke(ok(records()));
    }
    private static JSONArray records() throws Exception {
        JSONArray values = new JSONArray().put(record());
        if (includeSecond) values.put(record2());
        if (includeNested) values.put(record("3123456789abcdef0123456789abcdef", "cbcdef0123456789abcdef0123456789", "Nested", URL+"child/"));
        return values;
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
        settings.put("systemNotifications", new JSONObject().put("value", nativeAccount));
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
        @Implementation protected void request(JSONObject req, Function1<JSONObject,Unit> done) throws Exception {
            assertNotEquals("service.decision",req.getString("op"));
            respond(req, done);
        }
        @Implementation protected void nativeRequest(JSONObject req, kotlin.jvm.functions.Function0<Boolean> maySubmit,
                Function1<JSONObject,Unit> done) throws Exception {
            if (maySubmit != null && !maySubmit.invoke()) {
                done.invoke(new JSONObject().put("ok",false).put("error","decisionCancelled"));
            } else respond(req, done);
        }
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
                    else done.invoke(ok(records())); return;
                case "network.get":
                    if (deferNetwork) { assertNull(pendingNetwork); pendingNetwork = done; }
                    else done.invoke(networkReply()); return;
                case "policy.get":
                    if (nativeAccount && "server".equals(req.optString("scope"))) {
                        assertEquals(ID,req.getString("serverId"));
                        done.invoke(ok(new JSONObject().put("serverId",ID).put("settings",new JSONObject()
                            .put("allowApprove", new JSONObject().put("value",allowApprove)))));
                    } else done.invoke(policyReply());
                    return;
                case "service.status":
                    assertTrue(nativeAccount);
                    done.invoke(ok(new JSONObject().put("verified",true).put("authEpoch",7))); return;
                case "service.actions":
                    assertTrue(nativeAccount); done.invoke(ok(new JSONObject())); return;
                case "service.decision":
                    assertTrue(nativeAccount && allowApprove);
                    decisions.add(req); done.invoke(ok(new JSONObject().put("status","success").put("retry",false))); return;
                case "inbox.list":
                    assertTrue(nativeAccount); done.invoke(ok(new JSONObject().put("items",new JSONArray()).put("locked",false))); return;
                case "connect": assertEquals(ID,req.getString("serverId")); selected = true; done.invoke(ok(record())); return;
                case "disconnect": disconnects++; selected = false; done.invoke(ok(new JSONObject())); return;
                case "logout": logouts++; selected = false; done.invoke(ok(new JSONObject())); return;
                case "device.update": devices.add(req); done.invoke(ok(new JSONObject())); return;
                case "device.scope": case "device.revoke": done.invoke(ok(new JSONObject())); return;
                default: throw new AssertionError("Unexpected core command: " + op);
            }
        }
    }
    @Implements(value=WebViewFeature.class, isInAndroidSdk=false)
    public static class Features {
        @Implementation protected static boolean isFeatureSupported(String key) {
            return WebViewFeature.PROXY_OVERRIDE.equals(key) || WebViewFeature.MUTE_AUDIO.equals(key) ||
                    (managerBridge && WebViewFeature.WEB_MESSAGE_LISTENER.equals(key)) || (multi && WebViewFeature.MULTI_PROFILE.equals(key));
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
    // The offline WebKit jar has no AndroidX Core Pair. Verify registration but do not
    // resolve or claim to load APK assets in the framework-only bridge test.
    @Implements(value=androidx.webkit.WebViewAssetLoader.Builder.class, isInAndroidSdk=false)
    public static class ManagerLoader {
        @RealObject androidx.webkit.WebViewAssetLoader.Builder builder;
        @Implementation protected androidx.webkit.WebViewAssetLoader.Builder addPathHandler(String path,
                androidx.webkit.WebViewAssetLoader.PathHandler handler) {
            assertEquals("/assets/",path);
            assertTrue(handler instanceof androidx.webkit.WebViewAssetLoader.AssetsPathHandler);
            return builder;
        }
    }
    @Implements(value=WebViewCompat.class, isInAndroidSdk=false)
    public static class Profiles {
        @Implementation protected static void addWebMessageListener(WebView view, String name, Set<String> origins,
                WebViewCompat.WebMessageListener listener) {
            assertTrue(managerBridge); assertEquals("NFMobileTransport", name);
            assertEquals(Set.of("https://appassets.androidplatform.net"), origins);
            assertFalse(profiles.containsKey(view)); manager = view; receiver = listener;
        }
        @Implementation protected static void removeWebMessageListener(WebView view, String name) {
            if (view == manager) { manager = null; receiver = null; }
        }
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
        @Implementation protected static boolean isAudioMuted(WebView view) {
            return Boolean.TRUE.equals(audioMuted.get(view));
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
            if (MANAGER.equals(url)) {
                assertSame(manager, web); assertNotNull(receiver); super.loadUrl(url, headers); return;
            }
            assertTrue(url, url.startsWith(URL) || url.startsWith(URL2));
            locations.add(url);
            Profile profile = profiles.get(web);
            assertNotNull("navigation without an isolated profile", profile);
            assertEquals(url.startsWith(URL) ? PROFILE : PROFILE2, profile.getName());
            MainActivity activity = (MainActivity)web.getContext();
            assertTrue("navigation without a validated WebView route", activity.getWebNetworkReady$main());
            loads.add(web); loadWhileBackground.add(!activity.getReady$main());
            loadWhileMuted.add(Boolean.TRUE.equals(audioMuted.get(web)));
            super.loadUrl(url, headers);
        }
    }
}
