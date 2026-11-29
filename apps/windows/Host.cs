using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Reflection;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Win32;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

namespace NarraFork.Connector.M0 {
    internal static class Program {
        [STAThread] private static int Main(string[] args) {
            // Chromium's CacheStorage keys create deep directories, including on a default .NET Framework install.
            AppContext.SetSwitch("Switch.System.IO.UseLegacyPathHandling", false);
            AppContext.SetSwitch("Switch.System.IO.BlockLongPaths", false);
            string report = null, phase = "single", runId = Guid.NewGuid().ToString("N");
            if (args.Length != 0) {
                if ((args.Length != 2 && args.Length != 4) || args[0] != "--self-test" || !Path.IsPathRooted(args[1]) ||
                    !String.Equals(Path.GetExtension(args[1]), ".json", StringComparison.OrdinalIgnoreCase)) return 2;
                report = Path.GetFullPath(args[1]);
                if (!Directory.Exists(Path.GetDirectoryName(report)) || File.Exists(report)) return 2;
                if (args.Length == 4) {
#if EMPTY
                    return 2;
#else
                    Guid id;
                    if ((args[2] != "seed" && args[2] != "cold" && args[2] != "verify") ||
                        !Guid.TryParseExact(args[3], "N", out id) || id.ToString("N") != args[3]) return 2;
                    phase = args[2]; runId = args[3];
#endif
                }
            }
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            using (var host = new Host(report, phase, runId)) {
                Application.Run(host);
                return host.Passed ? 0 : 1;
            }
        }
    }

    internal sealed class Slot {
        internal string Name, Folder;
        internal WebView2 View;
        internal CoreWebView2 Core;
        internal CoreWebView2Environment Env;
        internal uint Pid;
        internal Form Window;
        internal TaskCompletionSource<CoreWebView2BrowserProcessExitKind> Exited =
            new TaskCompletionSource<CoreWebView2BrowserProcessExitKind>(TaskCreationOptions.RunContinuationsAsynchronously);
    }

    internal sealed class Host : Form {
        internal const string Origin = "https://m0.connector.invalid";
        internal static readonly JavaScriptSerializer Json = new JavaScriptSerializer();
        private readonly string reportPath;
        internal readonly string Phase, RunId;
        private FileStream runLock;
        private string ownerText;
        private Slot mirror;
        private readonly Panel[] panes = new Panel[Experiment.PaneCount];
        private readonly Slot[] slots = new Slot[Experiment.PaneCount];
        private readonly Label status = new Label();
        private readonly List<object> checks = new List<object>(), environments = new List<object>(), exits = new List<object>(), captures = new List<object>();
        private readonly Dictionary<string, object> record = new Dictionary<string, object>();
        private string root, stage = "startup";
        private bool tested, experimentDone, closing, allowClose, closeRequested, owned, canDelete = true;
        private int documents, scripts, deniedResources, deniedNavigations, processFailures;
        internal bool Passed { get; private set; }

        internal Host(string path, string phase, string runId) {
            reportPath = path; Phase = phase; RunId = runId;
            Text = Experiment.WindowTitle;
            StartPosition = FormStartPosition.CenterScreen;
            ClientSize = new Size(Experiment.PaneCount == 1 ? 580 : 900, 410);
            MinimumSize = new Size(Experiment.PaneCount == 1 ? 360 : 560, 310);
            AutoScaleMode = AutoScaleMode.Dpi;
            Font = SystemFonts.MessageBoxFont;
            var layout = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = panes.Length, RowCount = 3,
                Padding = new Padding(6), BackColor = Color.FromArgb(241, 244, 246) };
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 32));
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 36));
            for (int i = 0; i < panes.Length; i++) {
                layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100.0f / panes.Length));
                var label = new Label { Text = panes.Length == 1 ? "本地窗格" : (i == 0 ? "分区 A" : "分区 B"),
                    TextAlign = ContentAlignment.MiddleLeft, Dock = DockStyle.Fill, AutoEllipsis = true, Padding = new Padding(6, 0, 0, 0) };
                layout.Controls.Add(label, i, 0);
                panes[i] = new Panel { Dock = DockStyle.Fill, BackColor = Color.White, AccessibleName = label.Text };
                layout.Controls.Add(panes[i], i, 1);
            }
            status.Dock = DockStyle.Fill; status.TextAlign = ContentAlignment.MiddleLeft; status.AutoEllipsis = true;
            status.Padding = new Padding(5, 0, 0, 0); status.Text = "正在创建本地测试分区…";
            layout.Controls.Add(status, 0, 2); layout.SetColumnSpan(status, panes.Length); Controls.Add(layout);
            Shown += async delegate { await Start(); };
            FormClosing += async delegate(object sender, FormClosingEventArgs e) {
                if (allowClose) return;
                e.Cancel = true; closeRequested = true;
                if (experimentDone && !closing) await Finish();
            };
        }

        private async Task Start() {
            record["schemaVersion"] = 2; record["variant"] = Experiment.Variant; record["phase"] = Phase; record["runId"] = RunId;
            using (var self = Process.GetCurrentProcess()) { record["hostProcessId"] = self.Id; record["hostStartUtc"] = self.StartTime.ToUniversalTime().ToString("o"); }
            record["startedUtc"] = DateTime.UtcNow.ToString("o"); record["origin"] = Origin;
            record["checks"] = checks; record["environments"] = environments; record["browserExits"] = exits; record["captures"] = captures;
            try {
                var principal = new WindowsPrincipal(WindowsIdentity.GetCurrent());
                record["machine"] = new { os = Os("ProductName"), build = Os("CurrentBuildNumber"), revision = Os("UBR"),
                    cpu = Registry.GetValue(@"HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString", null),
                    processArchitecture = Environment.Is64BitProcess ? "x64" : "x86", clr = Environment.Version.ToString(),
                    frameworkRelease = Registry.GetValue(@"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full", "Release", null),
                    elevated = principal.IsInRole(WindowsBuiltInRole.Administrator), interactive = SystemInformation.UserInteractive,
                    remoteSession = SystemInformation.TerminalServerSession };
                record["executableSha256"] = Hash(Application.ExecutablePath);
                record["visibleNativeForm"] = IsHandleCreated && Visible;
                record["sdkAssembly"] = typeof(CoreWebView2Environment).Assembly.GetName().Version.ToString();
                Stage("profile-override-preflight", "核对临时分区…");
                RejectEnvironmentOverrides();
                PrepareOwnedRun();
                CoreWebView2Environment.SetLoaderDllFolderPath(AppDomain.CurrentDomain.BaseDirectory);
                await Experiment.Run(this);
                Check("native-window-and-synthetic-document", IsHandleCreated && Visible && documents >= Experiment.PaneCount && processFailures == 0,
                    new { nativeWindowVisible = Visible, documents, processFailures });
                if (reportPath != null) await CaptureViews();
                tested = true; status.Text = Experiment.PassedLabel;
            } catch (Exception ex) { Fail(ex); }
            experimentDone = true;
            if (reportPath != null || closeRequested) await Finish();
        }

        // Prefix only paths we constructed and anchored; WebView2 still receives ordinary absolute paths.
        private static string Extended(string path) {
            if (path.StartsWith(@"\\?\", StringComparison.Ordinal)) return path;
            if (path.StartsWith(@"\\", StringComparison.Ordinal)) return @"\\?\UNC\" + path.Substring(2);
            return @"\\?\" + path;
        }
        private static void RejectLinks(string dir) {
            if ((File.GetAttributes(dir) & FileAttributes.ReparsePoint) != 0) throw new IOException("Reparse point in test tree.");
            foreach (var entry in Directory.EnumerateFileSystemEntries(dir)) {
                var flags = File.GetAttributes(entry);
                if ((flags & FileAttributes.ReparsePoint) != 0) throw new IOException("Reparse point in test tree.");
                if ((flags & FileAttributes.Directory) != 0) RejectLinks(entry);
            }
        }
        private static void WriteExclusive(string path, string text) {
            using (var stream = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                using (var writer = new StreamWriter(stream, new UTF8Encoding(false))) writer.Write(text);
        }
        private void PrepareOwnedRun() {
            var temp = Path.GetFullPath(Path.GetTempPath());
            for (var dir = new DirectoryInfo(temp); dir != null; dir = dir.Parent)
                if ((dir.Attributes & FileAttributes.ReparsePoint) != 0) throw new IOException("Temporary path contains a reparse point.");
            root = Path.Combine(temp, "NarraFork-Connector-M0-" + RunId);
            var fresh = Phase == "single" || Phase == "seed";
            ownerText = "nf-synthetic-webview-m0/v2:" + RunId + ":" + Hash(Application.ExecutablePath);
            if (fresh) {
                if (File.Exists(root) || Directory.Exists(root)) throw new IOException("Test directory already exists.");
                Directory.CreateDirectory(root);
            } else if (!Directory.Exists(root)) throw new IOException("Previous test profile unavailable.");
            RejectLinks(Extended(root));
            runLock = new FileStream(Path.Combine(root, "m0-lock"), fresh ? FileMode.CreateNew : FileMode.Open, FileAccess.ReadWrite, FileShare.None);
            var owner = Path.Combine(root, "m0-owner");
            if (fresh) WriteExclusive(owner, ownerText);
            else {
                if (File.ReadAllText(owner) != ownerText) throw new IOException("Not this executable's dedicated test folder.");
                var previous = Phase == "cold" ? "seed" : "cold";
                if (File.ReadAllText(Path.Combine(root, "completed-" + previous)) != ownerText) throw new IOException("Previous phase was not verified.");
            }
            WriteExclusive(Path.Combine(root, "started-" + Phase), ownerText); owned = true;
        }
        private static object Os(string name) { return Registry.GetValue(@"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion", name, null); }
        internal static string Hash(string path) {
            using (var input = File.OpenRead(path)) using (var sha = SHA256.Create())
                return BitConverter.ToString(sha.ComputeHash(input)).Replace("-", "").ToLowerInvariant();
        }
        private static void RejectEnvironmentOverrides() {
            foreach (DictionaryEntry pair in Environment.GetEnvironmentVariables())
                if (((string)pair.Key).StartsWith("WEBVIEW2_", StringComparison.OrdinalIgnoreCase) && !String.IsNullOrEmpty((string)pair.Value))
                    throw new InvalidOperationException("An external WebView2 environment override is present; no profile was opened.");
            // Reject even an unrelated app's policy in these keys rather than open any policy-selected data folder.
            foreach (var hive in new[] { RegistryHive.CurrentUser, RegistryHive.LocalMachine })
                foreach (var view in new[] { RegistryView.Registry32, RegistryView.Registry64 })
                    using (var reg = RegistryKey.OpenBaseKey(hive, view))
                        foreach (var name in new[] { "UserDataFolder", "AdditionalBrowserArguments", "BrowserExecutableFolder", "ReleaseChannelPreference", "ChannelSearchKind", "ReleaseChannels" })
                            using (var key = reg.OpenSubKey(@"SOFTWARE\Policies\Microsoft\Edge\WebView2\" + name))
                                if (key != null && key.ValueCount != 0) throw new InvalidOperationException("WebView2 override policy present: " + name + "; no profile was opened.");
        }
        internal void Stage(string id, string label) {
            stage = id; status.Text = label;
            if (closeRequested) throw new OperationCanceledException("Window closed before the experiment completed.");
        }
        internal void Check(string id, bool passed, object actual) {
            checks.Add(new { id, passed, actual });
            if (!passed) throw new InvalidOperationException("Assertion failed: " + id);
        }
        private void Fail(Exception ex) {
            tested = false;
            string message = ex.GetBaseException().Message.Replace(Path.GetTempPath(), "%TEMP%\\");
            var home = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
            if (!String.IsNullOrEmpty(home)) message = message.Replace(home, "%USERPROFILE%");
            if (!record.ContainsKey("error")) record["error"] = new { stage, type = ex.GetBaseException().GetType().Name, message };
            status.Text = "未通过：" + message;
        }
        internal static async Task<T> Within<T>(Task<T> task, string operation, int ms) {
            if (await Task.WhenAny(task, Task.Delay(ms)) != task) throw new TimeoutException(operation + " timed out.");
            return await task;
        }
        internal static async Task Within(Task task, string operation, int ms) {
            if (await Task.WhenAny(task, Task.Delay(ms)) != task) throw new TimeoutException(operation + " timed out.");
            await task;
        }
        internal async Task<Slot> Open(int index, string name) {
            Stage("open-" + name, "正在加载分区 " + name + "…");
            if (slots[index] != null || (name != "A" && name != "B")) throw new InvalidOperationException("Invalid internal slot.");
            var slot = new Slot { Name = name, Folder = Path.Combine(root, "partition-" + name) }; slots[index] = slot;
            var options = new CoreWebView2EnvironmentOptions { ExclusiveUserDataFolderAccess = true, ReleaseChannels = CoreWebView2ReleaseChannels.Stable,
                AllowSingleSignOnUsingOSPrimaryAccount = false };
            var env = await Within(CoreWebView2Environment.CreateAsync(null, slot.Folder, options), "CreateAsync " + name, 30000);
            slot.Env = env;
            env.BrowserProcessExited += delegate(object s, CoreWebView2BrowserProcessExitedEventArgs e) { slot.Exited.TrySetResult(e.BrowserProcessExitKind); };
            if (!String.Equals(Path.GetFullPath(env.UserDataFolder), slot.Folder, StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException("Runtime selected a different profile root; initialization stopped.");
            await AttachView(slot, panes[index]); return slot;
        }
        internal async Task<Slot> OpenMirror(Slot source) {
            if (mirror != null || source != slots[0] || source.Name != "A") throw new IOException("Invalid shared-window control.");
            mirror = new Slot { Name = source.Name, Folder = source.Folder, Env = source.Env, Exited = source.Exited,
                Window = new Form { Text = "本地分区 A：第二个测试窗", ClientSize = new Size(460, 340), ShowInTaskbar = false } };
            mirror.Window.Show(this); await AttachView(mirror, mirror.Window);
            Check("two-native-a-windows-share-profile", mirror.Window.Visible && mirror.Window.IsHandleCreated && !Object.ReferenceEquals(source.View, mirror.View) &&
                source.View.Handle != mirror.View.Handle && mirror.Pid == source.Pid && mirror.Core.Profile.ProfilePath == source.Core.Profile.ProfilePath,
                new { separateNativeWindows = true, sameRuntimeProcess = mirror.Pid == source.Pid, sameProfile = mirror.Core.Profile.ProfilePath == source.Core.Profile.ProfilePath });
            return mirror;
        }
        private async Task AttachView(Slot slot, Control parent) {
            var env = slot.Env; var name = slot.Name;
            slot.View = new WebView2 { Dock = DockStyle.Fill };
            parent.Controls.Add(slot.View);
            await Within(slot.View.EnsureCoreWebView2Async(env), "EnsureCoreWebView2Async " + name, 30000);
            var core = slot.Core = slot.View.CoreWebView2; slot.Pid = core.BrowserProcessId;
            var profile = Path.GetFullPath(core.Profile.ProfilePath);
            if (!profile.StartsWith(slot.Folder + Path.DirectorySeparatorChar, StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException("Runtime profile is outside the experimental folder.");
            environments.Add(new { slot = name, userDataFolder = Path.GetFileName(env.UserDataFolder),
                profileRelativeToRun = profile.Substring(root.Length + 1).Replace('\\', '/'), browserProcessId = slot.Pid,
                runtime = env.BrowserVersionString, controllerHandleCreated = slot.View.IsHandleCreated });
            slot.View.AllowExternalDrop = false;
            var st = core.Settings;
            st.AreDevToolsEnabled = false; st.AreHostObjectsAllowed = false; st.IsWebMessageEnabled = false;
            st.AreDefaultScriptDialogsEnabled = false; st.AreDefaultContextMenusEnabled = false; st.AreBrowserAcceleratorKeysEnabled = false;
            core.Profile.IsPasswordAutosaveEnabled = false; core.Profile.IsGeneralAutofillEnabled = false;
            core.NavigationStarting += delegate(object s, CoreWebView2NavigationStartingEventArgs e) {
                if (!Experiment.IsDocument(e.Uri)) { e.Cancel = true; deniedNavigations++; }
            };
            core.FrameNavigationStarting += delegate(object s, CoreWebView2NavigationStartingEventArgs e) { e.Cancel = true; deniedNavigations++; };
            core.NewWindowRequested += delegate(object s, CoreWebView2NewWindowRequestedEventArgs e) { e.Handled = true; };
            core.LaunchingExternalUriScheme += delegate(object s, CoreWebView2LaunchingExternalUriSchemeEventArgs e) { e.Cancel = true; };
            core.PermissionRequested += delegate(object s, CoreWebView2PermissionRequestedEventArgs e) { e.State = CoreWebView2PermissionState.Deny; };
            core.DownloadStarting += delegate(object s, CoreWebView2DownloadStartingEventArgs e) { e.Cancel = true; };
            core.ProcessFailed += delegate { processFailures++; };
            core.AddWebResourceRequestedFilter("*", CoreWebView2WebResourceContext.All, CoreWebView2WebResourceRequestSourceKinds.All);
            core.WebResourceRequested += delegate(object s, CoreWebView2WebResourceRequestedEventArgs e) {
                string type = "text/plain; charset=utf-8";
                var bytes = e.Request.Method == "GET" ? Experiment.Resource(e.Request.Uri, out type) : null;
                bool ok = bytes != null;
                if (!ok) deniedResources++; else if (Experiment.IsDocument(e.Request.Uri)) documents++; else scripts++;
                const string policy = "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; worker-src 'self'; frame-src 'none'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'; object-src 'none'";
                var headers = "Content-Type: " + type + "\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: " + policy;
                e.Response = env.CreateWebResourceResponse(new MemoryStream(bytes ?? new byte[0], false), ok ? 200 : 403, ok ? "OK" : "Forbidden", headers);
            };
        }
        internal async Task Navigate(Slot slot, string url) {
            Stage("navigate-" + slot.Name, "分区 " + slot.Name + "：" + url);
            if (!Experiment.IsDocument(url)) throw new InvalidOperationException("Unexpected fixture URL.");
            ulong? id = null;
            var done = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
            EventHandler<CoreWebView2NavigationStartingEventArgs> starting = delegate(object s, CoreWebView2NavigationStartingEventArgs e) {
                if (e.Uri == url && !e.IsRedirected) id = e.NavigationId;
            };
            EventHandler<CoreWebView2NavigationCompletedEventArgs> complete = delegate(object s, CoreWebView2NavigationCompletedEventArgs e) {
                if (id != e.NavigationId) return;
                if (!e.IsSuccess) done.TrySetException(new IOException("Fixture navigation failed: " + e.WebErrorStatus));
                else done.TrySetResult(true);
            };
            slot.Core.NavigationStarting += starting; slot.Core.NavigationCompleted += complete;
            try {
                slot.Core.Navigate(url); await Within(done.Task, "Navigate " + slot.Name, 15000);
                if (slot.Core.Source != url) throw new IOException("Unexpected top-level source after navigation.");
            } finally { slot.Core.NavigationStarting -= starting; slot.Core.NavigationCompleted -= complete; }
        }
        private static void DisposeWindow(Slot slot) {
            if (slot.View != null) { if (slot.View.Parent != null) slot.View.Parent.Controls.Remove(slot.View); slot.View.Dispose(); }
            if (slot.Window != null) slot.Window.Dispose();
        }
        internal void CloseFirstOfPair(Slot slot) {
            if (slot != slots[0] || mirror == null || mirror.Env != slot.Env) throw new IOException("Not the shared-window control.");
            slots[0] = null; DisposeWindow(slot);
        }
        internal async Task CloseLastMirror() {
            if (slots[0] != null || mirror == null) throw new IOException("Not the last A window.");
            var last = mirror; mirror = null; await CloseLastView(last);
        }
        private async Task CloseLastView(Slot slot) {
            var observed = new List<Process>();
            try {
                if (slot.Core == null) throw new IOException("Unconfirmed WebView initialization; retaining the test tree.");
                bool sawBrowser = false;
                foreach (var info in slot.Env.GetProcessInfos()) {
                    Process p = null;
                    try {
                        p = Process.GetProcessById(info.ProcessId);
                        // Hold a kernel handle to this specific process, not a numeric PID that Windows could recycle.
                        if (p.Handle == IntPtr.Zero) throw new IOException("Cannot retain process handle.");
                        observed.Add(p); if ((uint)info.ProcessId == slot.Pid) sawBrowser = true; p = null;
                    } catch (ArgumentException) { /* A renderer already exited between snapshot and OpenProcess. */ }
                    catch (InvalidOperationException) { /* Process was already gone. */ }
                    finally { if (p != null) p.Dispose(); }
                }
                if (!sawBrowser) throw new IOException("Missing the browser process in its live environment.");
                DisposeWindow(slot);
                var exit = await Within(slot.Exited.Task, "BrowserProcessExited " + slot.Name, 25000);
                bool gone = await Task.Run(delegate {
                    var clock = Stopwatch.StartNew();
                    foreach (var p in observed) if (!p.WaitForExit(Math.Max(0, 20000 - (int)clock.ElapsedMilliseconds))) return false;
                    return true;
                });
                exits.Add(new { slot = slot.Name, browserProcessId = slot.Pid, kind = exit.ToString(), observedProcessCount = observed.Count, allObservedExited = gone });
                if (!gone || exit != CoreWebView2BrowserProcessExitKind.Normal) throw new IOException("Unconfirmed normal WebView shutdown: " + slot.Name);
            } catch { canDelete = false; throw; }
            finally { foreach (var p in observed) p.Dispose(); if (slot.View != null && !slot.View.IsDisposed) DisposeWindow(slot); }
        }
        internal async Task CloseSlots() {
            // A failure during the two-window experiment must still dispose both users of A before waiting on it.
            if (mirror != null && slots[0] != null) CloseFirstOfPair(slots[0]);
            if (mirror != null) await CloseLastMirror();
            for (int i = 0; i < slots.Length; i++) {
                var slot = slots[i]; if (slot == null) continue;
                slots[i] = null; await CloseLastView(slot);
            }
        }
        private async Task CaptureViews() {
            foreach (var slot in slots) {
                if (slot == null || slot.Core == null) throw new IOException("Missing live view for capture.");
                string name = Experiment.Variant + "-" + slot.Name + ".png";
                string path = Path.Combine(Path.GetDirectoryName(reportPath), name);
                using (var fs = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                    await Within(slot.Core.CapturePreviewAsync(CoreWebView2CapturePreviewImageFormat.Png, fs), "CapturePreviewAsync", 10000);
                captures.Add(new { file = name, bytes = new FileInfo(path).Length, sha256 = Hash(path) });
            }
        }
        private static long RemoveOwnedTree(string dir) {
            if ((File.GetAttributes(dir) & FileAttributes.ReparsePoint) != 0) throw new IOException("Refusing to traverse a reparse point.");
            long size = 0;
            foreach (var entry in Directory.EnumerateFileSystemEntries(dir)) {
                var attr = File.GetAttributes(entry);
                if ((attr & FileAttributes.ReparsePoint) != 0) throw new IOException("Refusing to traverse a reparse point.");
                if ((attr & FileAttributes.Directory) != 0) size += RemoveOwnedTree(entry);
                else { size += new FileInfo(entry).Length; File.Delete(entry); }
            }
            Directory.Delete(dir, false); return size;
        }
        private async Task Finish() {
            if (closing) return; closing = true;
            try { await CloseSlots(); } catch (Exception ex) { Fail(ex); }
            bool cleaned = false, retained = false;
            if (owned && canDelete && tested && (Phase == "seed" || Phase == "cold")) try {
                WriteExclusive(Path.Combine(root, "completed-" + Phase), ownerText); retained = true;
            } catch (Exception ex) { Fail(ex); }
            if (runLock != null) runLock.Dispose();
            if (owned && canDelete && (Phase == "single" || (Phase == "verify" && tested))) try {
                if (File.ReadAllText(Path.Combine(root, "m0-owner")) != ownerText) throw new IOException("Test ownership changed.");
                record["profileLogicalBytesAfterShutdown"] = RemoveOwnedTree(Extended(root)); cleaned = true;
            } catch (Exception ex) { Fail(ex); }
            if (owned && !cleaned && !retained) {
                record["retainedTemporaryFolder"] = Path.GetFileName(root);
                Fail(new IOException("Test directory was not advanced or safely removed."));
            }
            record["profilesRemoved"] = cleaned; record["profilesRetainedForNextPhase"] = retained;
            record["resources"] = new { documents, scripts, deniedResources, deniedNavigations, processFailures };
            Passed = tested && (cleaned || retained);
            record["result"] = Passed ? "pass" : "fail"; record["finishedUtc"] = DateTime.UtcNow.ToString("o");
            if (reportPath != null) try {
                using (var fs = new FileStream(reportPath, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                    using (var writer = new StreamWriter(fs, new UTF8Encoding(false))) writer.WriteLine(Json.Serialize(record));
            } catch { Passed = false; }
            allowClose = true; Close();
        }
    }
}
