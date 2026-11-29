using System;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using System.Threading.Tasks;

namespace NarraFork.Connector.M0 {
    internal static class Experiment {
        internal const string Variant = "probe";
        internal const int PaneCount = 2;
        internal const string WindowTitle = "NarraFork 连接器：Windows 同源分区验证";
        internal const string PassedLabel = "隔离验证通过：两个分区在相同地址保留各自的标记。";
        private const string MountA = Host.Origin + "/a/", MountB = Host.Origin + "/b/", Shared = Host.Origin + "/shared/";
        private static readonly byte[] Html = Embedded("m0.html"), Js = Embedded("m0.js");
        private static byte[] Embedded(string name) {
            using (var file = Assembly.GetExecutingAssembly().GetManifestResourceStream(name))
                using (var ms = new MemoryStream()) { if (file == null) throw new IOException("Missing fixture: " + name); file.CopyTo(ms); return ms.ToArray(); }
        }
        internal static bool IsDocument(string url) { return url == MountA || url == MountB || url == Shared; }
        internal static byte[] Resource(string url, out string type) {
            if (url == Host.Origin + "/fixture.js") { type = "application/javascript; charset=utf-8"; return Js; }
            type = "text/html; charset=utf-8"; return IsDocument(url) ? Html : null;
        }
        internal static async Task Run(Host host) {
            if (Html.Length == 0 || Js.Length == 0) throw new IOException("Empty fixture.");
            var a = await host.Open(0, "A"); var b = await host.Open(1, "B");
            host.Check("two-live-user-data-folders", !String.Equals(a.Folder, b.Folder, StringComparison.OrdinalIgnoreCase) && a.Pid != 0 && b.Pid != 0 && a.Pid != b.Pid,
                new { left = Path.GetFileName(a.Folder), right = Path.GetFileName(b.Folder), leftBrowser = a.Pid, rightBrowser = b.Pid });
            var markerA = "m0-a-" + Guid.NewGuid().ToString("N"); var markerB = "m0-b-" + Guid.NewGuid().ToString("N");
            await host.Navigate(a, MountA); await host.Navigate(b, MountB);
            await Sample(host, "a-fresh", a, MountA, "read", null);
            await Sample(host, "b-fresh", b, MountB, "read", null);
            await Sample(host, "a-write", a, MountA, "write", markerA);
            await Sample(host, "b-cannot-read-a", b, MountB, "read", null);
            // Positive control: mount names alone do not isolate state. A and B now load the exact same URL.
            await host.Navigate(a, MountB);
            await Sample(host, "a-cross-mount-control", a, MountB, "read", markerA);
            await Sample(host, "b-same-url-still-empty", b, MountB, "read", null);
            await Sample(host, "b-write", b, MountB, "write", markerB);
            await Sample(host, "a-after-b-write", a, MountB, "read", markerA);
            await Sample(host, "b-after-b-write", b, MountB, "read", markerB);
            host.Stage("close-and-reopen", "关闭两个浏览器进程，再以原分区复读…");
            await host.CloseSlots();
            a = await host.Open(0, "A"); b = await host.Open(1, "B");
            await host.Navigate(a, Shared); await host.Navigate(b, Shared);
            await Sample(host, "a-after-browser-restart", a, Shared, "read", markerA);
            await Sample(host, "b-after-browser-restart", b, Shared, "read", markerB);
            await Sample(host, "a-clear", a, Shared, "clear", null);
            await Sample(host, "b-after-a-clear", b, Shared, "read", markerB);
            await Sample(host, "a-restored", a, Shared, "write", markerA);
            await Sample(host, "b-final", b, Shared, "read", markerB);
        }
        private static async Task Sample(Host host, string id, Slot slot, string url, string op, string expected) {
            host.Stage(id, "分区 " + slot.Name + "：读取 Cookie、localStorage 和 IndexedDB…");
            if (slot.Core.Source != url || !IsDocument(url)) throw new IOException("Unexpected document before read.");
            string ticket = Guid.NewGuid().ToString("N"), arg = op == "write" ? Host.Json.Serialize(expected) : "null";
            string begin = "window.m0 && window.m0.begin(" + Host.Json.Serialize(ticket) + "," + Host.Json.Serialize(op) + "," + arg + ")";
            if (await Host.Within(slot.Core.ExecuteScriptAsync(begin), "Start storage operation", 10000) != "true")
                throw new IOException("Fixture operation was not started.");
            var result = await Host.Within(WaitForResult(slot, ticket), "Read three stores for " + id, 12000);
            var values = result["values"] as Dictionary<string, object>;
            bool identity = (string)result["href"] == url && (string)result["origin"] == Host.Origin && (bool)result["topLevel"] &&
                (bool)result["secureContext"] && slot.Core.Source == url;
            bool same = values != null && values.Count == 3;
            foreach (string key in new[] { "cookie", "localStorage", "indexedDB" }) {
                object value = null; same = same && values.TryGetValue(key, out value) && Object.Equals(value, expected);
            }
            host.Check(id, identity && same, new { slot = slot.Name, operation = op, expected, document = result });
        }
        private static async Task<Dictionary<string, object>> WaitForResult(Slot slot, string ticket) {
            var read = "window.m0.result(" + Host.Json.Serialize(ticket) + ")";
            for (int i = 0; i < 100; i++) {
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
