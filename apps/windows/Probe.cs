using System;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading.Tasks;
using Microsoft.Web.WebView2.Core;

namespace NarraFork.Connector.M0 {
    internal static class Experiment {
        internal const string Variant = "probe";
        internal const int PaneCount = 2;
        internal const string WindowTitle = "NarraFork 连接器：Windows 同源分区验证";
        internal const string PassedLabel = "本地存储验证通过。";
        private const string MountA = Host.Origin + "/a/", MountB = Host.Origin + "/b/", Shared = Host.Origin + "/shared/";
        private static readonly byte[] Html = Embedded("m0.html"), Js = Embedded("m0.js");
        private static readonly byte[] Worker = Encoding.ASCII.GetBytes("self.addEventListener('install',function(e){e.waitUntil(self.skipWaiting());});");
        private static readonly Regex WorkerUrl = new Regex("^" + Regex.Escape(Host.Origin) + @"/worker\.js\?marker=m0-[ab]-[0-9a-f]{32}\z");
        private static byte[] Embedded(string name) {
            using (var file = Assembly.GetExecutingAssembly().GetManifestResourceStream(name))
                using (var ms = new MemoryStream()) { if (file == null) throw new IOException("Missing fixture: " + name); file.CopyTo(ms); return ms.ToArray(); }
        }
        internal static bool IsDocument(string url) { return url == MountA || url == MountB || url == Shared; }
        internal static byte[] Resource(string url, out string type) {
            type = "application/javascript; charset=utf-8";
            if (url == Host.Origin + "/fixture.js") return Js;
            if (WorkerUrl.IsMatch(url)) return Worker;
            type = "text/html; charset=utf-8"; return IsDocument(url) ? Html : null;
        }
        internal static async Task Run(Host host) {
            if (Html.Length == 0 || Js.Length == 0) throw new IOException("Empty fixture.");
            string markerA = "m0-a-" + host.RunId, markerB = "m0-b-" + host.RunId;
            var a = await host.Open(0, "A"); var b = await host.Open(1, "B");
            host.Check("two-live-user-data-folders", !String.Equals(a.Folder, b.Folder, StringComparison.OrdinalIgnoreCase) && a.Pid != 0 && b.Pid != 0 && a.Pid != b.Pid,
                new { left = Path.GetFileName(a.Folder), right = Path.GetFileName(b.Folder), leftBrowser = a.Pid, rightBrowser = b.Pid });
            if (host.Phase == "seed" || host.Phase == "single") {
                await host.Navigate(a, MountA); await host.Navigate(b, MountB);
                await Sample(host, "a-fresh", a, MountA, "read", null);
                await Sample(host, "b-fresh", b, MountB, "read", null);
                await Sample(host, "a-write", a, MountA, "write", markerA);
                await Sample(host, "b-cannot-read-a", b, MountB, "read", null);
                var second = await host.OpenMirror(a);
                await host.Navigate(second, MountB);
                await Sample(host, "second-a-window-shares-at-b-mount", second, MountB, "read", markerA);
                await Sample(host, "b-at-identical-url-still-empty", b, MountB, "read", null);
                await Sample(host, "b-write", b, MountB, "write", markerB);
                await Sample(host, "a-after-b-write", a, MountA, "read", markerA);
                host.CloseFirstOfPair(a);
                await Sample(host, "only-a-window-still-shares", second, MountB, "read", markerA);
                await host.CloseLastMirror();
                await Sample(host, "b-live-with-no-a-windows", b, MountB, "read", markerB);
                a = await host.Open(0, "A"); await host.Navigate(a, Shared);
                await Sample(host, "a-after-last-window-closed", a, Shared, "read", markerA);
                if (host.Phase == "seed") return;
            }
            if (host.Phase == "cold" || host.Phase == "single") {
                await host.Navigate(a, Shared); await host.Navigate(b, Shared);
                string start = host.Phase == "cold" ? "cold-" : "same-host-";
                await Sample(host, start + "a-before-any-write", a, Shared, "read", markerA);
                await Sample(host, start + "b-before-any-write", b, Shared, "read", markerB);
                await Clear(host, a);
                await Sample(host, "a-explicitly-cleared", a, Shared, "read", null);
                await Sample(host, "b-after-a-clear", b, Shared, "read", markerB);
                if (host.Phase == "cold") return;
            }
            await host.Navigate(a, Shared); await host.Navigate(b, Shared);
            await Sample(host, "a-clear-remains", a, Shared, "read", null);
            await Sample(host, "b-marker-remains", b, Shared, "read", markerB);
            await Sample(host, "a-reseed-for-reciprocal-control", a, Shared, "write", markerA);
            await Clear(host, b);
            await Sample(host, "b-explicitly-cleared", b, Shared, "read", null);
            await Sample(host, "a-after-b-clear", a, Shared, "read", markerA);
            await host.CloseSlots();
            a = await host.Open(0, "A"); b = await host.Open(1, "B");
            await host.Navigate(a, Shared); await host.Navigate(b, Shared);
            await Sample(host, "b-clear-remains-after-last-close", b, Shared, "read", null);
            await Sample(host, "a-marker-remains-after-b-close", a, Shared, "read", markerA);
        }
        private static async Task Clear(Host host, Slot slot) {
            host.Stage("clear-profile-" + slot.Name, "显式清理测试分区 " + slot.Name + "…");
            await Host.Within(slot.Core.Profile.ClearBrowsingDataAsync(CoreWebView2BrowsingDataKinds.AllProfile), "Clear assigned profile", 30000);
            await host.Navigate(slot, Shared);
        }
        private static async Task Sample(Host host, string id, Slot slot, string url, string op, string expected) {
            host.Stage(id, "分区 " + slot.Name + "：读取本地存储…");
            if (slot.Core.Source != url || !IsDocument(url)) throw new IOException("Unexpected document before read.");
            string ticket = Guid.NewGuid().ToString("N"), arg = op == "write" ? Host.Json.Serialize(expected) : "null";
            string begin = "window.m0 && window.m0.begin(" + Host.Json.Serialize(ticket) + "," + Host.Json.Serialize(op) + "," + arg + ")";
            if (await Host.Within(slot.Core.ExecuteScriptAsync(begin), "Start storage operation", 10000) != "true") throw new IOException("Fixture operation was not started.");
            var result = await Host.Within(WaitForResult(slot, ticket), "Read fixture stores", 15000);
            var values = result["values"] as Dictionary<string, object>;
            bool identity = (string)result["href"] == url && (string)result["origin"] == Host.Origin && (bool)result["topLevel"] && (bool)result["secureContext"] && slot.Core.Source == url;
            bool same = values != null && values.Count == 4;
            foreach (string key in new[] { "cookie", "localStorage", "indexedDB", "cacheStorage" }) {
                object value; if (values == null || !values.TryGetValue(key, out value) || !Object.Equals(value, expected)) same = false;
            }
            // SW is reported independently, including failed positive controls; it cannot turn an empty read into proof.
            host.Check(id, identity && same, new { slot = slot.Name, operation = op, expected, document = result });
        }
        private static async Task<Dictionary<string, object>> WaitForResult(Slot slot, string ticket) {
            var read = "window.m0.result(" + Host.Json.Serialize(ticket) + ")";
            for (int i = 0; i < 180; i++) {
                var raw = await Host.Within(slot.Core.ExecuteScriptAsync(read), "Read fixture reply", 6000);
                if (!String.IsNullOrEmpty(raw) && raw != "null") {
                    var reply = Host.Json.Deserialize<Dictionary<string, object>>(raw);
                    if ((string)reply["id"] != ticket || !(bool)reply["done"]) throw new IOException("Mismatched fixture operation.");
                    if (reply["error"] != null) throw new IOException("Storage API: " + (string)reply["error"]);
                    return (Dictionary<string, object>)reply["result"];
                }
                await Task.Delay(45);
            }
            throw new TimeoutException("Fixture did not complete the storage operation.");
        }
    }
}
