"""Android-only source contracts supplement JVM and API28/API34 notification sandbox tests."""
from pathlib import Path
import re
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "apps/android/app/src/main/java/dev/narrafork/connector"
ANDROID_NS = "{http://schemas.android.com/apk/res/android}"


def function(source, name):
    match = re.search(rf"^    (?:private |internal )?fun {name}\b.*?(?=^    (?:private |internal )?fun |\Z)",
                      source, re.MULTILINE | re.DOTALL)
    if not match:
        raise AssertionError(f"Missing Android function {name}")
    return match.group(0)


class AndroidNotificationContractTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.host = (SOURCE / "HostNotifications.kt").read_text(encoding="utf-8")
        cls.main = (SOURCE / "MainActivity.kt").read_text(encoding="utf-8")
        cls.settings = (SOURCE / "NativeSettings.kt").read_text(encoding="utf-8")
        cls.catalog = (SOURCE / "SettingsCatalog.kt").read_text(encoding="utf-8")
        cls.model = (SOURCE / "HostModel.kt").read_text(encoding="utf-8")
        cls.core = (SOURCE / "CoreClient.kt").read_text(encoding="utf-8")

    def test_both_editions_share_the_same_native_host_and_private_components(self):
        for edition in ("app", "embedded"):
            manifest = ROOT / f"apps/android/{edition}/src/main/AndroidManifest.xml"
            app = ET.parse(manifest).getroot().find("application")
            components = {row.get(ANDROID_NS + "name"): row for row in app}
            for name in (".NotificationOpenActivity", ".NotificationDismissReceiver"):
                self.assertEqual(components[name].get(ANDROID_NS + "exported"), "false")
                self.assertEqual(list(components[name]), [], "Private activations must have no external filters")
            self.assertEqual(components[".NotificationOpenActivity"].get(ANDROID_NS + "noHistory"), "true")
            permissions = {row.get(ANDROID_NS + "name") for row in ET.parse(manifest).getroot().findall("uses-permission")}
            self.assertIn("android.permission.POST_NOTIFICATIONS", permissions)
        embedded = (ROOT / "apps/android/embedded/build.gradle.kts").read_text(encoding="utf-8")
        self.assertIn('java.setSrcDirs(listOf("../app/src/main/java", "src/main/java"))', embedded)
        self.assertIn('exclude("**/SystemBrowserEdition.kt")', embedded)

    def test_login_is_an_explicit_read_only_projection_not_web_or_saved_identity_inference(self):
        self.assertIn('Server.parse(a.getJSONObject(it), loginSnapshot = true)', self.main)
        self.assertIn('loginState: String = "unavailable"', self.model)
        self.assertIn('if (loginSnapshot) LoginStatus.snapshotState(o) else "unavailable"', self.model)
        for state in ("locked", "cleanup", "disconnected", "offline", "checking", "verified", "unverified",
                      "webUnknown", "signedOut", "mfa", "expired", "unavailable", "mismatch"):
            self.assertIn(f'"{state}"', self.model)
        row = function(self.main, "serverRow")
        for call in ("LoginStatus.state(s, locked(), online)", "LoginStatus.label(loginState, s.user, chinese)",
                     "LoginStatus.source(s.loginMode, chinese)", "LoginStatus.checkedAt(s.verifiedAt, chinese)"):
            self.assertIn(call.replace(" ", ""), row.replace(" ", ""))
        for guessed in ("in verified", "evaluateJavascript", "s.user != null", "isLoggedIn"):
            self.assertNotIn(guessed, row)
        self.assertIn('next.user != old.user || next.loginState != "verified"', function(self.main, "reload"))

    def test_notification_capability_preserves_system_scheduled_background_without_enabling_it(self):
        self.assertIn("nativeMessageNotifications = true", self.catalog)
        self.assertIn("nativeMessageBackground = true", self.catalog)
        self.assertIn('sendChanged(sentFacts, "device", deviceFacts())', function(self.main, "facts"))
        facts = function(self.main, "deviceFacts")
        self.assertIn("locked(), online, backgroundEligible(), notifications)", facts)
        self.assertNotIn('"eligible" to true', facts)
        self.assertIn('val payload = deviceFacts()', function(self.main, "nativeBrowserClaim"))
        self.assertIn("Android schedules and may pause background sync", function(self.main, "notificationState"))
        self.assertIn("sync.tick(foreground, owner)", function(self.main, "serviceActions"))
        self.assertIn('if (!server && item.key in setOf("quickOutline", "quickPlan")) return false', self.catalog)
        for key in ("systemNotifications", "notifyServer", "notifyOutline", "notifyPlan", "notifyWaiting", "notifyChat", "sound", "quickOutline", "quickPlan"):
            self.assertIn(f'"{key}"', self.catalog)
        service = (SOURCE / "NativeSyncJob.kt").read_text(encoding="utf-8")
        self.assertNotIn("service.decide", service)
        self.assertIn("service.actions", service)
        self.assertFalse((SOURCE / "WebTaskService.kt").exists())

    def test_permission_is_only_requested_from_explicit_settings_after_confirmed_enable(self):
        write = function(self.settings, "write")
        self.assertIn('confirmed && current() && server == null && attempted.opt("systemNotifications") == true', write)
        self.assertIn("a.notifications.requestPermission(a)", write)
        permission = function(self.settings, "notificationPermission")
        self.assertIn("Settings.ACTION_APP_NOTIFICATION_SETTINGS", permission)
        self.assertIn("Permission alone does not enable categories, background sync or web rendering", permission)
        self.assertNotIn("requestPermission", function(self.host, "post"))
        self.assertNotIn("requestPermission", self.main.split("override fun onCreate", 1)[1].split("internal fun configureWebNetwork", 1)[0])
        self.assertIn("requestCode!=HostNotifications.PERMISSION_REQUEST", self.main.replace(" ", ""))

    def test_every_quick_enable_path_including_draft_and_reset_requires_disclosure(self):
        write = function(self.settings, "write")
        self.assertIn("NotificationPolicy.consentKeys(model.rows, patch)", write)
        self.assertIn("consent.isNotEmpty() && !quickConsent", write)
        self.assertIn("系统通知会显示最小摘要", write)
        self.assertIn("会直接提交决定，不再弹窗确认", write)
        self.assertIn("write(model, patch, quickConsent = true)", write)
        self.assertLess(write.index("NotificationPolicy.consentKeys"), write.index('cmd("policy.set"'))
        self.assertIn("NotificationPolicy.editable(key, model.rows)", function(self.settings, "validPatch"))
        self.assertIn("if (current() && !saving) acceptState()", write)
        self.assertIn('row.has', self.settings)

    def test_three_intent_kinds_are_separate_immutable_one_shot_and_private(self):
        for method, prefix, component in (("pending", "OPEN", "NotificationOpenActivity"),
                                          ("decideIntent", "DECIDE", "NotificationOpenActivity"),
                                          ("dismissIntent", "DISMISS", "NotificationDismissReceiver")):
            body = function(self.host, method)
            self.assertIn(f"Intent(app, {component}::class.java)", body)
            self.assertIn(f"NoticeId.{prefix} + id", body)
            self.assertIn("PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_ONE_SHOT", body)
            for unsafe in ("FLAG_UPDATE_CURRENT", "FLAG_MUTABLE", "putExtra", "setData"):
                self.assertNotIn(unsafe, body)
        self.assertIn("action.setAuthenticationRequired(true)", function(self.host, "post"))
        self.assertIn(".setVisibility(Notification.VISIBILITY_SECRET)", function(self.host, "post"))
        self.assertIn("setAllowGeneratedReplies(false)", function(self.host, "post"))

    def test_private_decision_is_consumed_before_submit_and_has_no_retry_or_route(self):
        claim = function(self.host, "recordDecision")
        self.assertIn("!permissionGranted() || !unlocked() || spent.contains(id)", claim)
        self.assertLess(claim.index("spent.edit().putString"), claim.index("cancel(decision.noticeId)"))
        self.assertLess(claim.index("cancel(decision.noticeId)"), claim.index("decisions.addLast"))
        self.assertIn("decisions.removeFirst()", function(self.host, "takePendingDecision"))
        self.assertIn('cmd("service.decide", "serverId" to serverId, "authEpoch" to epoch, "actionId" to actionId)', self.host)
        decision = function(self.main, "decideNotice")
        self.assertEqual(decision.count("core.nativeRequest(decision.request()"), 1)
        for check in ("decision.fresh(SystemClock.elapsedRealtime())", "NotificationPolicy.quickAllowed(decision.detail, rows)",
                      '"scope" to "global"', '"scope" to "server"', "s.epoch == decision.epoch", "NoticeDecision.status(reply)"):
            self.assertIn(check, decision)
        for unsafe in ("postDelayed", "restore(", "authenticate(", "approvePlan", "confirmOutline", "executeDraft"):
            self.assertNotIn(unsafe, decision)
        self.assertIn('trusted && op in setOf("service.notice", "service.decision", "service.decide")', self.core)
        self.assertIn('if (maySubmit != null && !maySubmit()) return failure("decisionCancelled")', self.core)
        self.assertIn("queue.lease", self.core)

    def test_body_and_dismissal_never_decide_or_mark_remote_read(self):
        self.assertNotIn("recordDecision", function(self.host, "recordOpen"))
        self.assertNotIn("service.decide", function(self.host, "recordOpen"))
        dismiss = self.host.split("class NotificationDismissReceiver", 1)[1]
        self.assertIn("HostNotifications(context).dismiss(id)", dismiss)
        for unsafe in ("nativeRequest", "service.decide", "inbox.dismiss", "inbox.view", "markRead"):
            self.assertNotIn(unsafe, dismiss)
        pages = (SOURCE / "NativePages.kt").read_text(encoding="utf-8")
        view = function(pages, "viewAction")
        self.assertIn('resolved.optString("targetKind") == "outline"', view)
        self.assertIn('a.navigate("inbox", s.id)', view)
        self.assertNotIn("service.decide", view)
        self.assertNotIn("a.open(s)", view)

    def test_withdrawal_invalidates_pending_posts_and_preserves_identity_and_inbox(self):
        self.assertIn("version != expectedVersion", function(self.host, "post"))
        self.assertIn('!index.getBoolean(ENABLED, false)', function(self.host, "post"))
        self.assertIn("if (!enabled) withdrawAll()", function(self.host, "setEnabled"))
        cancel = function(self.host, "cancel")
        self.assertIn("removeCard(actionId)", cancel)
        self.assertIn("removeQuick(actionId)", cancel)
        removal = function(self.host, "removeCard")
        self.assertIn("pending(id, prefix, PendingIntent.FLAG_NO_CREATE)?.cancel()", removal)
        self.assertIn("NoticeId.APPROVE, NoticeId.DENY, NoticeId.DISMISS", removal)
        self.assertIn("decideIntent(id, PendingIntent.FLAG_NO_CREATE)?.cancel()", function(self.host, "removeQuick"))
        for method in ("withdrawAll", "withdrawServer"):
            body = function(self.host, method)
            self.assertIn("version++", body)
            for unsafe in ("retired.edit", "logout", "inbox.", "service.decide"):
                self.assertNotIn(unsafe, body)
        self.assertIn("notifications.withdrawAll()", function(self.main, "protectionReset"))
        self.assertIn("notifications.withdrawAll()", function(self.main, "facts"))

    def test_tests_cover_both_editions_apis_and_terminal_outcomes_without_claiming_device_evidence(self):
        runner = (ROOT / "apps/android/tests/check-host.py").read_text(encoding="utf-8")
        self.assertIn("choices=('standard', 'embedded')", runner)
        self.assertIn("sources = [p for p in sources if p.name != 'SystemBrowserEdition.kt']", runner)
        sandbox = (ROOT / "apps/android/tests/HostNotificationsSandbox.kt").read_text(encoding="utf-8")
        self.assertIn("sdk = [28, 34]", sandbox)
        for case in ("fullOpaqueTagsAndIndependentPrivateImmutableOneShotHandles", "oneShotDecisionIsConsumedBeforeHandoffAndNeverReissuedForAnUnknownResult",
                     "deviceSwitchWithdrawsAllThreeHandlesAndRejectsStaleQueuedPosts", "serverWithdrawalAndIdentityRetirementNeverAffectAnotherServer",
                     "locksPermissionsAndForegroundLossFailClosedWithoutRequestingPermission", "expiredHandoffsAreReportedButNeverKeptForAutomaticSubmission"):
            self.assertIn(f"@Test fun {case}()", sandbox)
        unit = (ROOT / "apps/android/app/src/test/java/dev/narrafork/connector/HostNotificationContractTest.kt").read_text(encoding="utf-8")
        self.assertIn('"success", "changed", "denied", "gone", "unknown", "unavailable"', unit)
        self.assertIn("Pure wire/presentation checks", unit)
        self.assertIn("Process death never schedules a retry", self.host)


if __name__ == "__main__":
    unittest.main()
