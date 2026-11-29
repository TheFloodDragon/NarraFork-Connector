using System;
using System.Collections.Generic;
using System.Text;
using System.Threading.Tasks;

namespace NarraFork.Connector.M0 {
    internal static class Experiment {
        internal const string Variant = "empty";
        internal const int PaneCount = 1;
        internal const string WindowTitle = "NarraFork 连接器：Windows 空壳";
        internal const string PassedLabel = "空壳已加载：一个系统 WebView2 窗格。";
        private const string Page = Host.Origin + "/empty/";
        internal static bool IsDocument(string url) { return url == Page; }
        internal static byte[] Resource(string url, out string type) {
            type = "text/html; charset=utf-8";
            return url == Page ? Encoding.UTF8.GetBytes("<!doctype html><html lang=zh-CN><meta charset=utf-8><title>M0 empty</title><link rel=icon href='data:,'><body><p>本地空白窗格</p></body></html>") : null;
        }
        internal static async Task Run(Host host) {
            var slot = await host.Open(0, "A");
            await host.Navigate(slot, Page);
            var observed = await slot.Core.ExecuteScriptAsync("({title:document.title,href:location.href,top:window.top===window})");
            var page = Host.Json.Deserialize<Dictionary<string, object>>(observed);
            var ok = page != null && (string)page["title"] == "M0 empty" && (string)page["href"] == Page && (bool)page["top"];
            host.Check("empty-document-in-native-view", ok, page);
        }
    }
}
