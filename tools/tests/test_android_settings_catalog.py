"""Check Android's inventory, selective resets and scoped read-only search contracts without an SDK."""
from pathlib import Path
import re
from textwrap import dedent
import unittest


ROOT = Path(__file__).resolve().parents[2]
RUST = ROOT / "crates/policy/src/settings.rs"
ANDROID = ROOT / "apps/android/app/src/main/java/dev/narrafork/connector/SettingsCatalog.kt"
NATIVE = ROOT / "apps/android/app/src/main/java/dev/narrafork/connector/NativeSettings.kt"
JVM_TEST = ROOT / "apps/android/app/src/test/java/dev/narrafork/connector/SettingsCatalogTest.kt"
ACTIVITY = ROOT / "apps/android/app/src/main/java/dev/narrafork/connector/MainActivity.kt"
PAGES = ROOT / "apps/android/app/src/main/java/dev/narrafork/connector/NativePages.kt"
UI = ROOT / "apps/android/app/src/main/java/dev/narrafork/connector/NativeUi.kt"
STANDARD_EDITION = ROOT / "apps/android/app/src/main/java/dev/narrafork/connector/SystemBrowserEdition.kt"
BUNDLED_EDITION = ROOT / "apps/android/embedded/src/main/java/dev/narrafork/connector/BundledBrowserEdition.kt"
CORE = ROOT / "crates/policy/src/lib.rs"
BACKGROUND_ONLY = {"background", "status", "messages", "chat", "review"}
ALERTS_ONLY = {"systemNotifications", "notifyServer", "notifyOutline", "notifyPlan", "notifyDone", "notifyWaiting", "notifyChat", "quickOutline", "quickPlan", "sound", "allowApprove"}
FOREGROUND_CONDITIONS = {"pauseAll", "unmeteredOnly", "chargingOnly", "respectPowerSaving"}
AUTOMATIC_TRACKING = {"autoFollowActive", "autoFollowUnread", "hotLimit", "activityLimit"}
AVAILABLE_DEVICE = {
    "restoreSelected", "pauseAll", "unmeteredOnly", "chargingOnly", "respectPowerSaving",
    "theme", "language", "reduceMotion", "restoreLayout", "maxPanes", "shortcutMode", "privateBudgetMiB",
    "preloadWebPage", "backgroundWebRendering", "systemNotifications",
}
AVAILABLE_SHARED = {
    "background", "autoFollowActive", "autoFollowUnread", "status", "messages", "chat", "review", "notifyDone", "notifyWaiting", "notifyChat", "sound", "allowApprove", "cacheMessages",
    "messageBudgetMiB", "retentionDays", "offlineLeaseMinutes", "hotLimit", "activityLimit",
    "notifyServer", "notifyOutline", "notifyPlan", "quickOutline", "quickPlan",
}
# Shared across platforms, but retired from presentation only; Rust still reads historical overrides.
RETIRED = {
    "git", "tasks", "prefetch", "gitLimit", "gitIntervalSeconds", "taskIntervalSeconds", "publicBudgetMiB", "accelerate",
    "notifyReview", "quietEnabled", "quietStart", "quietEnd",
}
# These Rust policies describe desktop windows, hotkeys, and shell audio controls.
WINDOWS_ONLY = {
    "keepRunningOnClose", "askOnClose", "openMode", "keySave", "keySearch", "keyNextTab",
    "keyPrevTab", "keyCloseTab", "keyDownloads", "soundMasterMuted", "soundMasterVolume",
    "soundVolumeDone", "soundVolumeWaiting", "soundVolumeChat", "soundVolumeReview",
    "soundVolumeError", "soundVolumeDownload", "soundToneDone", "soundToneWaiting",
    "soundToneChat", "soundToneReview", "soundToneError", "soundToneDownload",
}


def kotlin_function(source, name):
    """A source-contract slice, not a replacement for executing the JVM regressions."""
    match = re.search(rf"^    (?:private )?fun {name}\b.*?(?=^    (?:private )?fun |\Z)", source, re.MULTILINE | re.DOTALL)
    if match is None:
        raise AssertionError(f"Kotlin function {name} not found")
    return match.group(0)


class AndroidSettingsCatalogTest(unittest.TestCase):
    def test_each_rust_policy_has_one_android_home_with_the_same_scope(self):
        rust = RUST.read_text(encoding="utf-8")
        table = re.search(r"^const DEFS\b.*?=\s*&\[(.*?)^\];", rust, re.MULTILINE | re.DOTALL)
        self.assertIsNotNone(table, "Rust policy definition table not found")
        definitions = dedent(table.group(1))
        constructors = re.findall(r"^(\w+)", definitions, re.MULTILINE)
        entries = re.findall(r'^([a-z]+)\s*\(\s*"(\w+)"', definitions, re.MULTILINE)
        self.assertTrue(entries)
        self.assertEqual(constructors, [kind for kind, _ in entries], "Unrecognised Rust definition")
        self.assertLessEqual(set(constructors), {"global", "both", "cap"})
        self.assertEqual(len(entries), len({key for _, key in entries}), "Duplicate Rust policy key")

        android = ANDROID.read_text(encoding="utf-8")
        rows = re.findall(r'^\s*(device|shared)\s*\(\s*"(\w+)"', android, re.MULTILINE)
        scoped = {key: ("device" if kind == "global" else "shared") for kind, key in entries}
        android_keys = {key for _, key in rows}
        self.assertEqual(len(android_keys), 38, "Every implemented preference has one Android entry; quick decisions are server-only")
        rust_keys = set(scoped)
        self.assertEqual(rust_keys - android_keys, WINDOWS_ONLY | RETIRED, "Classify every hidden or retired policy explicitly")
        self.assertEqual(android_keys - rust_keys, set(), "Android references an undefined Rust policy")
        self.assertCountEqual(rows, [(scoped[key], key) for key in android_keys])
        self.assertEqual({key for kind, key in rows if kind == "device"}, AVAILABLE_DEVICE)
        self.assertEqual({key for kind, key in rows if kind == "shared"}, AVAILABLE_SHARED)
        classifications = (AVAILABLE_DEVICE, AVAILABLE_SHARED, WINDOWS_ONLY, RETIRED)
        self.assertEqual(rust_keys, set().union(*classifications), "Every Rust key must be classified")
        self.assertEqual(sum(map(len, classifications)), len(rust_keys), "A key has more than one classification")
        self.assertEqual(len(RETIRED), 12)

    def test_every_shared_policy_has_an_explicit_harmony_presentation_or_compatibility_class(self):
        rust = RUST.read_text(encoding="utf-8")
        table = re.search(r"^const DEFS\b.*?=\s*&\[(.*?)^\];", rust, re.MULTILINE | re.DOTALL).group(1)
        keys = set(re.findall(r'\b(?:global|both|cap)\s*\(\s*"(\w+)"', table))
        self.assertEqual(len(keys), 73)
        harmony = (ROOT / 'apps/harmony/entry/src/main/ets/pages/PreferencePanel.ets').read_text(encoding="utf-8")
        notification_available = {'systemNotifications', 'notifyServer', 'notifyOutline', 'notifyPlan', 'notifyWaiting', 'notifyChat', 'sound'}
        available = {'theme', 'language', 'restoreSelected', 'pauseAll', 'unmeteredOnly', 'privateBudgetMiB',
'autoFollowActive', 'autoFollowUnread', 'cacheMessages', 'messageBudgetMiB', 'retentionDays', 'offlineLeaseMinutes', 'hotLimit', 'activityLimit'} | notification_available
        retired_audio = {'soundVolumeDone', 'soundToneDone', 'soundVolumeReview', 'soundToneReview'}
        retired = RETIRED | retired_audio
        compatibility = {'chargingOnly'}
        unavailable = (WINDOWS_ONLY - retired_audio) | BACKGROUND_ONLY | (ALERTS_ONLY - notification_available) | {
            'respectPowerSaving', 'reduceMotion', 'restoreLayout', 'preloadWebPage', 'backgroundWebRendering', 'maxPanes', 'shortcutMode'}
        classifications = (available, retired, compatibility, unavailable)
        self.assertEqual(set().union(*classifications), keys)
        self.assertEqual(sum(map(len, classifications)), len(keys))
        options = re.findall(r"new Option\('([^']+)'", harmony)
        self.assertEqual(set(options), available)
        self.assertEqual(len(options), len(available))
        self.assertIn('private legacyCharging(', harmony)
        self.assertIn('private recoverCharging()', harmony)
        self.assertIn("core.patchSettings('',revision,{chargingOnly:null})", harmony)
        advanced_body = re.search(r"private advanced\(key: string\): boolean\s*\{[^}]*?return \[(.*?)\]\.includes\(key\);", harmony, re.DOTALL)
        self.assertIsNotNone(advanced_body)
        self.assertIn('settings[key]?.advanced', harmony)
        advanced = set(re.findall(r"'([^']+)'", advanced_body.group(1)))
        self.assertEqual(advanced, {'pauseAll', 'unmeteredOnly', 'hotLimit', 'activityLimit', 'privateBudgetMiB', 'messageBudgetMiB', 'retentionDays'})
        self.assertEqual(available - advanced, {'theme', 'language', 'restoreSelected', 'autoFollowActive', 'autoFollowUnread', 'cacheMessages', 'offlineLeaseMinutes'} | notification_available)
        self.assertNotIn('policy.reset', harmony)
        self.assertNotIn('rebuild', harmony)

    def test_retired_keys_have_no_android_entry_or_dead_label_but_remain_in_core(self):
        android = ANDROID.read_text(encoding="utf-8")
        native = NATIVE.read_text(encoding="utf-8")
        rust = RUST.read_text(encoding="utf-8")
        for key in RETIRED:
            with self.subTest(key=key):
                self.assertNotIn(f'"{key}"', android)
                self.assertNotIn(f'"{key}"', native)
                self.assertRegex(rust, rf'\b(?:global|both|cap)\s*\(\s*"{key}"')
        self.assertNotIn('SettingsGroup.ACCOUNT', android)
        self.assertNotIn('SettingsGroup.WEB_LOADING', android)
        self.assertIn('server && group == SettingsGroup.STORAGE', android)

    def test_only_the_unimplemented_rebuild_action_is_removed(self):
        native = NATIVE.read_text(encoding="utf-8")
        for dead in ('assets.rebuild', '重建公共索引', 'Rebuild public index', 'rebuild the index'):
            self.assertNotIn(dead, native)
        for action in ('assets.usage', 'assets.clear', 'reader.clear', '忘记保存的账号与密码', 'a.auth.forgetCredentials(s)',
                       'notificationPermission()', 'service.streaming', 'legacyStreaming(p, server)', 'BrowserEdition.showInfo(a)'):
            self.assertIn(action, native)
        for key in ('preloadWebPage', 'backgroundWebRendering', 'shortcutMode'):
            self.assertIn(f'"{key}"', ANDROID.read_text(encoding="utf-8"))

    def test_reset_validates_the_core_inventory_before_filtering_visible_overrides(self):
        reset = kotlin_function(ANDROID.read_text(encoding="utf-8"), 'resetKeys')
        checks = (
            'if (raw == null) return null',
            'raw.opt(it) as? String ?: return null',
            'overrides.any { it.isBlank() }',
            'overrides.size != overrides.distinct().size',
            'val stored = overrides.toSet()',
            'rows.optJSONObject(key) ?: return null',
            '!row.has("override") || (key in stored) != !row.isNull("override")',
            'byKey.values.filter { supported(it, server, capabilities) }',
            'overrides.any { it in supportedKeys && it !in rowKeys }',
        )
        for check in checks:
            self.assertIn(check, reset)
            self.assertLess(reset.index(check), reset.index('val visible ='))
        self.assertIn('SettingsGroup.values().flatMap { keys(it, server, rows, capabilities) }.toSet()', reset)
        self.assertIn('return overrides.filter { it in visible && editable(rows.getJSONObject(it)) }', reset)
        self.assertNotIn('overrides.all', reset, "Hidden overrides must not trap the visible ones")

    def test_reset_reuses_the_existing_scope_and_editing_permission_checks(self):
        native = NATIVE.read_text(encoding="utf-8")
        reset = kotlin_function(native, 'resetKeys')
        self.assertIn('if (!permitted(model.data)) return null', reset)
        self.assertIn('SettingsCatalog.resetKeys(server != null, model.rows, model.data.optJSONArray("resetKeys"), capabilities) { row ->', reset)
        self.assertIn('editable(model, row)', reset)
        self.assertIn('NotificationPolicy.editable(it, model.rows)', reset)
        edit = kotlin_function(native, 'editable')
        for check in ('!permitted(model.data)', '!permitted(row)', '!row.has("override")', 'row.isNull("parentValue")',
                      'row.optString("scope") !in setOf("globalOnly", "both")',
                      'row.optString("scope") != "both" || row.optBoolean("globalOnly")',
                      '(source == scope) != !row.isNull("override")'):
            self.assertIn(check, edit)
        permitted = kotlin_function(native, 'permitted')
        self.assertIn('!o.has("editable") || o.opt("editable") == true', permitted)
        self.assertIn('!o.has("readOnly") || o.opt("readOnly") == false', permitted)
        self.assertNotIn('optBoolean', permitted, "Malformed permission flags must fail closed")

    def test_confirmed_reset_sends_only_listed_null_patches_with_the_same_revision(self):
        native = NATIVE.read_text(encoding="utf-8")
        reset = kotlin_function(native, 'renderResetControl')
        write = kotlin_function(native, 'write')
        self.assertIn('keys.joinToString(t("、", ", "), transform = ::label)', reset)
        self.assertIn('snapshot === model && resetKeys(model) == keys', reset)
        self.assertIn('write(model, JSONObject().apply { keys.forEach { put(it, JSONObject.NULL) } })', reset)
        self.assertIn('isEnabled = !keys.isNullOrEmpty()', reset)
        self.assertIn('private fun write(model: Snapshot, patch: JSONObject, quickConsent: Boolean = false)', write)
        self.assertIn('cmd("policy.set", "scope" to scope', write)
        self.assertIn('"expectedRevision" to expected, "patch" to attempted', write)
        self.assertNotIn('policy.reset', native)
        self.assertNotIn('write(model, null)', native)
        for action in ('assets.clear', 'reader.clear', 'serverAction('):
            self.assertNotIn(action, reset + write)
        self.assertIn('No cleanup is requested.', reset)
        self.assertIn('restored cache quotas and retention still apply.', reset)
        self.assertIn('a.policyChanged(enablePreload, pass)', write)

    def test_false_is_an_override_but_null_is_inheritance_and_the_patch_uses_json_null(self):
        android = ANDROID.read_text(encoding="utf-8")
        native = NATIVE.read_text(encoding="utf-8")
        reset = kotlin_function(android, 'resetKeys')
        self.assertIn('!row.isNull("override")', reset)
        self.assertNotIn('optBoolean("override")', reset)
        format_value = kotlin_function(android, 'format')
        self.assertLess(format_value.index('value == null || value === JSONObject.NULL'), format_value.index('value is Boolean'))
        self.assertIn('if (value) t("开启", "On") else t("关闭", "Off")', format_value)
        self.assertIn('JSONObject().put(key, value ?: JSONObject.NULL)', kotlin_function(native, 'change'))
        self.assertIn('keys.forEach { put(it, JSONObject.NULL) }', kotlin_function(native, 'renderResetControl'))

    def test_jvm_regressions_have_the_same_inventory_and_historical_override_cases(self):
        jvm = JVM_TEST.read_text(encoding="utf-8")
        for name, expected in (('device', AVAILABLE_DEVICE), ('shared', AVAILABLE_SHARED), ('retired', RETIRED)):
            inventory = re.search(rf'private val {name} = listOf\((.*?)^    \)', jvm, re.MULTILINE | re.DOTALL)
            self.assertIsNotNone(inventory, f'Missing JVM inventory: {name}')
            keys = re.findall(r'"(\w+)"', inventory.group(1))
            self.assertEqual(set(keys), expected)
            self.assertEqual(len(keys), len(expected), f'Duplicate JVM key: {name}')
        for case in ('retiredAndUnknownPoliciesHaveNoEntryOrDeadLabel',
                     'resetKeepsRetiredUnknownAndReadOnlyOverridesWithoutMutatingTheSnapshot',
                     'resetDoesNotPromoteDevicePoliciesOrBypassTheSuppliedEditingGate',
                     'resetRejectsMalformedPermissionFlagsRatherThanCoercingStrings',
                     'resetStrictlyValidatesEveryReturnedOverrideIncludingHiddenRows',
                     'resetRejectsMalformedKeyInventoriesBeforeInvokingTheEditingGate',
                     'resetDistinguishesExplicitFalseAndZeroFromNullInheritance',
                     'resetWithOnlyOpaqueOrRetiredOverridesRemainsANoop'):
            self.assertIn(f'@Test fun {case}()', jvm)
        self.assertIn('"background", overrideRow(false)', jvm)
        self.assertIn('"notifyChat", overrideRow(null)', jvm)
        self.assertIn('"messageBudgetMiB", overrideRow(0)', jvm)
        self.assertIn('"unknownReturnedKey"', jvm)
        self.assertIn('"unknownOpaqueKey"', jvm)

    def test_android_capabilities_use_edition_and_real_width_not_policy_or_eligibility(self):
        android = ANDROID.read_text(encoding="utf-8")
        activity = ACTIVITY.read_text(encoding="utf-8")
        factory = re.search(r'fun android\(.*?^        \)', android, re.MULTILINE | re.DOTALL)
        self.assertIsNotNone(factory)
        for fact in ('nativeMessageBackground = true', 'nativeMessageNotifications = true',
                     'keyboardShortcuts = false', 'restoreLayout = true',
                     'parallelPanes = !bundledBrowser && wideLayout'):
            self.assertIn(fact, factory.group(0))
        for guessed in ('JSONObject', 'optBoolean', 'policy', 'eligible', 'server'):
            self.assertNotIn(guessed, factory.group(0))
        self.assertIn('internal val settingsCapabilities', activity)
        self.assertIn('SettingsCapabilities.android(bundledBrowser = BrowserEdition.bundled, wideLayout = wide)', activity)
        self.assertIn('resources.configuration.screenWidthDp >= 720', activity)
        self.assertIn('const val bundled = false', STANDARD_EDITION.read_text(encoding="utf-8"))
        self.assertIn('const val bundled = true', BUNDLED_EDITION.read_text(encoding="utf-8"))
        self.assertIn('sendChanged(sentFacts, "device", deviceFacts())', kotlin_function(activity, 'facts'))
        facts = kotlin_function(activity, 'deviceFacts')
        self.assertIn('nativeBrowserForeground.key(android.os.SystemClock.elapsedRealtime())', facts)
        self.assertIn('key != null && browserScopeCurrent(key)', facts)
        self.assertIn('syncFacts(this, foreground || browserVisible, locked(), online, backgroundEligible(), notifications)', facts)
        self.assertIn('syncEligible(this, foreground, NativeSyncJob.inWindow, locked(), online && hasNetwork())',
                      kotlin_function(activity, 'backgroundEligible'))
        scheduler = (ACTIVITY.parent / 'NativeSyncJob.kt').read_text(encoding='utf-8')
        self.assertIn('"eligible" to eligible', scheduler)
        self.assertIn('if (locked || !online) return false', scheduler)
        self.assertIn('isBackgroundRestricted', scheduler)
        self.assertNotIn('settingsCapabilities', facts, "Presentation must not change actual device eligibility")

    def test_all_settings_paths_share_the_same_capability_filter(self):
        android = ANDROID.read_text(encoding="utf-8")
        native = NATIVE.read_text(encoding="utf-8")
        self.assertIn('private val capabilities get() = a.settingsCapabilities', native)
        calls = re.findall(r'SettingsCatalog\.(keys|groups|matches|resetKeys|searchRows|detailSelection)\(([^\n]+)', native)
        self.assertEqual({name for name, _ in calls}, {'keys', 'groups', 'matches', 'resetKeys', 'searchRows', 'detailSelection'})
        for name, args in calls:
            self.assertIn('capabilities', args, name)
        supported = kotlin_function(android, 'supported')
        self.assertIn('if (server && item.deviceOnly) return false', supported)
        cases = {capability: set(re.findall(r'"(\w+)"', keys)) for keys, capability in
                 re.findall(r'^            (.+?) -> capabilities\.(\w+)', supported, re.MULTILINE)}
        self.assertEqual(cases, {
            'nativeMessageBackground': BACKGROUND_ONLY,
            'nativeMessageNotifications': ALERTS_ONLY,
            'keyboardShortcuts': {'shortcutMode'},
            'restoreLayout': {'restoreLayout'},
            'parallelPanes': {'maxPanes'},
        })
        self.assertFalse((FOREGROUND_CONDITIONS | AUTOMATIC_TRACKING) & set().union(*cases.values()))
        self.assertIn('if (!supported(item, server, capabilities)) return@mapNotNull null', kotlin_function(android, 'keys'))
        matches = kotlin_function(android, 'matches')
        self.assertIn('if (group !in groups(server, rows, capabilities)) return false', matches)
        self.assertIn('visibleKeys = keys(group, server, rows, capabilities)', matches)
        self.assertIn('visibleKeys.any { matchesKey(it, term) }', matches)
        for check in ('row.has("supported")', 'groupFor(item.key, row)', 'row.has("advanced")'):
            self.assertIn(check, kotlin_function(android, 'keys'))
        self.assertIn('keys(group, server, rows, capabilities).isNotEmpty()', kotlin_function(android, 'groups'))
        self.assertIn('byKey.values.filter { supported(it, server, capabilities) }', kotlin_function(android, 'resetKeys'))

    def test_frontend_conditions_keep_real_restrictions_and_manual_reading_is_separate(self):
        android = ANDROID.read_text(encoding="utf-8")
        native = NATIVE.read_text(encoding="utf-8")
        blocked = kotlin_function(android, 'blockedReasons')
        for code in ('backgroundOff', 'ineligible', 'gitLimitZero', 'accelerationOff', 'publicBudgetZero',
                     'notificationPermissionDenied', 'quietHours'):
            self.assertIn(f'"{code}"', blocked)
        self.assertIn('!capabilities.nativeMessageBackground && code in backgroundOnly', blocked)
        self.assertIn('code in alertsOnly', blocked)
        self.assertNotIn('!capabilities.nativeMessageNotifications && code in alertsOnly', blocked)
        reasons = kotlin_function(native, 'reasons')
        self.assertIn('SettingsCatalog.blockedReasons(raw, capabilities)', reasons)
        for code in ('notSelected', 'pausedAll', 'locked', 'offline', 'metered', 'notCharging',
                     'powerSaving', 'identityUnverified', 'globalCeiling'):
            self.assertIn(f'"{code}"', reasons)
        for code in ('backgroundOff', 'ineligible', 'notificationPermissionDenied'):
            self.assertIn(f'"{code}"', reasons)
        self.assertNotIn('"quietHours"', reasons)
        self.assertIn('本机已暂停所有服务器的自动跟踪', reasons)
        self.assertIn('不阻断手动阅读', native)
        self.assertIn('not manual reading.', native)
        for key in FOREGROUND_CONDITIONS:
            self.assertRegex(android, rf'device\("{key}", "[^"]*自动跟踪')
        core = CORE.read_text(encoding="utf-8")
        foreground = re.search(r'pub fn foreground_narrator_work\(.*?^    \}', core, re.MULTILINE | re.DOTALL)
        self.assertIsNotNone(foreground)
        for key in FOREGROUND_CONDITIONS:
            self.assertIn(f'self.cfg.b("", "{key}")', foreground.group(0))
        self.assertNotIn('eligible', foreground.group(0))
        self.assertNotIn('"background"', foreground.group(0))

    def test_workspace_controls_have_actual_pane_semantics_and_web_defaults_stay_off(self):
        android = ANDROID.read_text(encoding="utf-8")
        activity = ACTIVITY.read_text(encoding="utf-8")
        rust = RUST.read_text(encoding="utf-8")
        self.assertIn('device("maxPanes", "同时可见的并排窗格上限", "Maximum simultaneously visible side-by-side panes"', android)
        self.assertIn('Display.PANES -> count("个窗格", "pane")', android)
        for stale in ('同时打开的窗口上限', 'Maximum live panes', '工作区与快捷键', 'Workspace and shortcuts'):
            self.assertNotIn(stale, android)
        self.assertIn('if (wide) minOf(maxPanes, PageRegistry.MAX_VISIBLE_TABLET)', activity)
        restore = kotlin_function(activity, 'maybeRestoreLayout')
        self.assertIn('savedLayout() ?: return', restore)
        self.assertIn('if (BrowserEdition.bundled) saved.tabs.groupBy { it.server.id }', restore)
        self.assertIn('present = false, existingOnly = true', restore)
        self.assertIn('if (!BrowserEdition.bundled && visiblePaneLimit > 1', restore)
        self.assertIn('global("preloadWebPage", Bool(false))', rust)
        self.assertRegex(rust, r'global\(\s*"backgroundWebRendering",\s*Choice\("off", &\["off", "current", "all"\]\)')
        self.assertIn('device("preloadWebPage"', android)
        self.assertIn('device("backgroundWebRendering"', android)

    def test_global_notifications_serve_native_events_and_legacy_actions_stay_reachable(self):
        android = ANDROID.read_text(encoding="utf-8")
        native = NATIVE.read_text(encoding="utf-8")
        self.assertIn('!server && group == SettingsGroup.NOTIFICATIONS && capabilities.nativeMessageNotifications', kotlin_function(android, 'groups'))
        actions = kotlin_function(native, 'categoryActions')
        self.assertIn('s == null && category == SettingsGroup.NOTIFICATIONS', actions)
        self.assertIn('a.notifications.permissionGranted()', actions)
        self.assertNotIn('网页后台任务', actions)
        permission = kotlin_function(native, 'notificationPermission')
        self.assertIn('通知内直接同意需另行授权', permission)
        self.assertIn('android.Manifest.permission.POST_NOTIFICATIONS', permission)
        self.assertNotIn('WebTaskService', permission)
        self.assertIn('a.notifications.requestPermission(a)', permission)
        self.assertIn('Settings.ACTION_APP_NOTIFICATION_SETTINGS', permission)
        self.assertIn('if (category == SettingsGroup.SYNC && server != null) legacyStreaming(p, server)', native)
        for action in ('assets.usage', 'assets.clear', 'reader.clear', 'a.auth.forgetCredentials(s)', 'BrowserEdition.showInfo(a)'):
            self.assertIn(action, native)

    def test_old_category_routes_can_return_safely_even_when_now_hidden(self):
        native = NATIVE.read_text(encoding="utf-8")
        activity = ACTIVITY.read_text(encoding="utf-8")
        pages = PAGES.read_text(encoding="utf-8")
        self.assertIn('SettingsGroup.fromKey(categoryKey)', native)
        android = ANDROID.read_text(encoding="utf-8")
        self.assertIn('"webLoading" -> WORKSPACE', android)
        self.assertIn('"account" -> STORAGE', android)
        self.assertIn('else -> values().firstOrNull { it.key == key }', android)
        self.assertIn('if (categoryKey != null && group == null)', native)
        details = kotlin_function(native, 'details')
        self.assertIn('val action = categoryActions(p, category)', details)
        self.assertIn('if (keys.isEmpty())', details)
        self.assertIn('if (!action) p.addView(ui.note', details)
        self.assertIn('screen == "settingsCategory") navigate("settings", current)', kotlin_function(activity, 'back'))
        self.assertIn('settingsView?.close()', pages)
        self.assertIn('token == stamp && currentBody === box', pages)

    def test_seven_categories_preserve_merged_policy_inventory_and_actions(self):
        android = ANDROID.read_text(encoding="utf-8")
        entries = re.findall(r'^    [A-Z_]+\("(\w+)", "([^"]+)"', android, re.MULTILINE)
        self.assertEqual(entries, [
            ('appearance', '外观'), ('connection', '连接与代理'), ('workspace', '窗口与网页'),
            ('sync', '同步与跟踪'), ('notifications', '通知与声音'), ('storage', '隐私与存储'), ('about', '关于与维护'),
        ])
        workspace = re.search(r'SettingsGroup.WORKSPACE to listOf\((.*?)^        \),', android, re.MULTILINE | re.DOTALL).group(1)
        self.assertCountEqual(re.findall(r'device\("(\w+)"', workspace),
                              ['restoreLayout', 'maxPanes', 'shortcutMode', 'preloadWebPage', 'backgroundWebRendering'])
        actions = kotlin_function(NATIVE.read_text(encoding="utf-8"), 'categoryActions')
        storage = actions[actions.index('s != null && category == SettingsGroup.STORAGE'):]
        for action in ('storage(s)', 'a.auth.forgetCredentials(s)', 'if (current())'):
            self.assertIn(action, storage)
        for old in ('SettingsGroup.ACCOUNT', 'SettingsGroup.WEB_LOADING'):
            self.assertNotIn(old, NATIVE.read_text(encoding="utf-8"))

    def test_forget_credentials_clears_both_vault_records_before_reporting_success(self):
        auth = kotlin_function(NATIVE.with_name('NativeAuth.kt').read_text(encoding='utf-8'), 'forgetCredentials')
        vault = kotlin_function(NATIVE.with_name('PlatformSecrets.kt').read_text(encoding='utf-8'), 'forgetCredentials')
        self.assertIn('sameAccountScope(s, a.servers[s.id])', auth)
        self.assertIn('a.secrets.forgetCredentials(s.id, s.epoch)', auth)
        self.assertIn('if (!deleted) done(false, false)', auth)
        self.assertIn('else a.core.credentialsSaved(s.id, s.epoch, false, false, true)', auth)
        for field in ('SecretKind.CREDENTIALS', 'SecretKind.PASSWORD', '.remove(pair).remove(legacy)',
                      'CREDENTIAL_REVISION, revision + 1', '.putLong(FORGOT', '.commit()'):
            self.assertIn(field, vault)
        self.assertNotIn('SecretKind.SESSION', vault)

    def test_advanced_search_uses_supported_keys_and_inputs_are_view_local(self):
        android = ANDROID.read_text(encoding="utf-8")
        native = NATIVE.read_text(encoding="utf-8")
        inventory = re.search(r'private val advancedKeys = setOf\((.*?)^    \)', android, re.MULTILINE | re.DOTALL).group(1)
        self.assertCountEqual(re.findall(r'"(\w+)"', inventory), [
            'restoreLayout', 'maxPanes', 'pauseAll', 'unmeteredOnly', 'chargingOnly', 'respectPowerSaving',
            'hotLimit', 'activityLimit', 'privateBudgetMiB', 'messageBudgetMiB', 'retentionDays',
        ])
        selection = kotlin_function(android, 'detailSelection')
        self.assertIn('keys(group, server, rows, capabilities).filter', selection)
        self.assertIn('expanded || (query.isNotBlank() && advanced.isNotEmpty())', selection)
        details = kotlin_function(native, 'details')
        for check in ('SettingsCatalog.detailSelection(category, query, advancedExpanded, server != null, actual.rows, capabilities)',
                      'var advancedExpanded = pageState.advanced', 'advancedExpanded = !selection.expanded',
                      'if (selection.expanded) selection.advanced.forEach', 'search.addTextChangedListener',
                      'isSaveEnabled = false', 'IME_FLAG_NO_PERSONALIZED_LEARNING', 'if (!current()) return'):
            self.assertIn(check, details)
        directory = kotlin_function(native, 'directory')
        self.assertIn('isSaveEnabled = false', directory)
        self.assertIn('IME_FLAG_NO_PERSONALIZED_LEARNING', directory)
        for source in (details, directory):
            for persisted in ('a.secrets', 'putString', 'getSharedPreferences', 'settingsDuringRecreation'):
                self.assertNotIn(persisted, source)

    def test_mobile_budget_explanation_is_coupled_without_changing_policy_values(self):
        android = ANDROID.read_text(encoding="utf-8")
        native = NATIVE.read_text(encoding="utf-8")
        budgets = kotlin_function(android, 'trackingLimits')
        for check in ('as? Number', 'toLongOrNull()', 'takeIf { it >= 0 }',
                      'value("hotLimit") ?: return null', 'value("activityLimit") ?: return null',
                      'minOf(hot, 6L) to minOf(maxOf(activity, hot), 16L)'):
            self.assertIn(check, budgets)
        self.assertNotIn('.put(', budgets)
        details = kotlin_function(native, 'details')
        for check in ('正文 6 个会话，总量 16 个', '总量至少包含正文预算', '策略值不是实际容量，也不是预分配',
                      'updateTracking(model)', '缓存配额是限定上限，不会预分配空间'):
            self.assertIn(check, details)
        self.assertIn('val range = bounds(row) ?: return', kotlin_function(native, 'edit'))
        jvm = JVM_TEST.read_text(encoding="utf-8")
        for case in ('sevenCategoriesAndLegacyAliasesHaveOneCanonicalHome',
                     'commonAndAdvancedSectionsPartitionEverySupportedAndroidKey',
                     'detailSearchAutomaticallyExpandsOnlyMatchingSupportedAdvancedKeys',
                     'foregroundBudgetsUseSixAndSixteenCeilingsAndTotalIncludesBodyPolicyBudget'):
            self.assertIn(f'@Test fun {case}()', jvm)

    def test_instant_controls_keep_global_boolean_and_server_choice_inheritance_separate(self):
        native = NATIVE.read_text(encoding="utf-8")
        instant = kotlin_function(native, 'instantRow')
        for check in ('type != "boolean" && type != "choice"', 'type == "boolean" && server == null',
                      'val toggle = Switch(ui.controlContext)', 'isChecked = currentValue', 'setOnCheckedChangeListener',
                      'enabled != currentValue', 'change(actual, key, enabled)', 'Restore built-in default',
                      'change(it, key, null)', 'val values: List<Any?> = listOf(null)', 'Use built-in value:',
                      'Inherit device value:', 'val initial = values.indexOf(local)', 'if (initial < 0) return false',
                      'setSelection(initial, false)', 'SettingsCatalog.selectionChanged', 'selection.selectedItemPosition',
                      'val actual = rowSnapshot(p, key) ?: return', 'change(actual, key, values[position])'):
            self.assertIn(check, instant)
        self.assertLess(instant.index('isChecked = currentValue'), instant.index('setOnCheckedChangeListener'))
        self.assertLess(instant.index('setSelection(initial, false)'), instant.index('selection.onItemSelectedListener'))
        setting = kotlin_function(native, 'renderSettingRow')
        self.assertIn('if (instantRow(p, model, key, row, summary)) return', setting)
        self.assertIn('rowSnapshot(p, key)?.let { edit(it, key, it.rows.getJSONObject(key)) }', setting)
        self.assertIn('if (editable(model, row) && NotificationPolicy.editable(key, model.rows))', setting)
        self.assertNotIn('network.set', instant)
        self.assertNotIn('service.streaming', instant)

    def test_initial_callbacks_and_pending_writes_do_not_replay_edits(self):
        native = NATIVE.read_text(encoding="utf-8")
        android = ANDROID.read_text(encoding="utf-8")
        for check in ('initialPosition in 0 until optionCount', 'position in 0 until optionCount',
                      'position == selectedPosition && position != initialPosition'):
            self.assertIn(check, android)
        self.assertIn('controls.forEach { it.isEnabled = false }', kotlin_function(native, 'write'))
        self.assertIn('controls.clear()', kotlin_function(native, 'close'))
        self.assertIn('controls.clear()', kotlin_function(native, 'show'))
        self.assertIn('expectedRevision', kotlin_function(native, 'write'))
        self.assertIn('if (!current() || snapshot !== model || saving || !validPatch(model, patch))', kotlin_function(native, 'write'))
        for case in ('spinnerSetupRepeatedAndSupersededCallbacksAreNotEdits', 'explicitBooleanCopyAndInheritanceRemainDistinctSelections'):
            self.assertIn(f'@Test fun {case}()', JVM_TEST.read_text(encoding="utf-8"))

    def test_jvm_covers_the_actual_android_edition_width_scope_search_and_reset_matrix(self):
        jvm = JVM_TEST.read_text(encoding="utf-8")
        self.assertIn('for (bundled in listOf(false, true)) for (wide in listOf(false, true))', jvm)
        self.assertIn('SettingsCapabilities.android(bundledBrowser = bundled, wideLayout = wide)', jvm)
        for name in ('androidCapabilitiesExposeNativeSyncAndAlertsButNeverKeyboardShortcuts',
                     'androidEditionWidthAndScopeFilterOnlyUnsupportedPolicies',
                     'androidForegroundConditionsAndLimitsStayVisibleWithoutBackgroundEligibility',
                     'androidServerScopeAndEditingPermissionsRemainIndependentOfCapabilities',
                     'androidSearchCannotRevealHiddenPoliciesOrEmptyCategories',
                     'androidBlockedReasonsKeepActualForegroundRestrictionsAndUnknownSafetySignals',
                     'androidResetSkipsHiddenHistoricalAndReadOnlyOverridesWithoutMutatingThem',
                     'androidResetOnlyHiddenKeysDoNotRequireRowsButMissingVisibleKeysFailClosed',
                     'androidResetStillRejectsMalformedReturnedHiddenRowsAndInventory'):
            self.assertIn(f'@Test fun {name}()', jvm)
        self.assertIn('for (server in listOf(false, true))', jvm)
        self.assertIn('assertEquals(if (!bundled && wide) 35 else 34', jvm)
        self.assertIn('assertTrue("restoreLayout" in catalogKeys(SettingsGroup.WORKSPACE', jvm)
        self.assertIn('assertEquals(23, visible(true, rows, capabilities).size)', jvm)



    def test_android_proxy_credentials_are_explicitly_wiped_when_leaving_or_replacing_the_view(self):
        pages = (NATIVE.parent / 'NativePages.kt').read_text(encoding="utf-8")
        for name in ('invalidate', 'settings', 'network'):
            self.assertIn('clearNetworkCredentials?.invoke(); clearNetworkCredentials = null', kotlin_function(pages, name))
        network = kotlin_function(pages, 'network')
        self.assertIn('clearNetworkCredentials = ::clearCredentialInputs', network)
        self.assertIn('username.text.clear()', network)
        self.assertIn('password.text.clear()', network)
        self.assertGreaterEqual(network.count('isSaveEnabled = false'), 3)
        self.assertIn('if (token != stamp || !a.ready) return@saveReply', network)
        self.assertNotIn('policyDrafts', network)

    def test_retained_android_rows_resolve_the_current_snapshot_without_reusing_detached_controls(self):
        native = NATIVE.read_text(encoding="utf-8")
        resolver = kotlin_function(native, 'rowSnapshot')
        self.assertIn('!current() || saving || rowViews[key]?.view !== holder', resolver)
        self.assertIn('val actual = snapshot ?: return null', resolver)
        self.assertIn('actual.takeIf { it.rows.has(key) }', resolver)
        instant = kotlin_function(native, 'instantRow')
        setting = kotlin_function(native, 'renderSettingRow')
        self.assertNotIn('snapshot === model', instant + setting)
        self.assertIn('val actual = rowSnapshot(p, key) ?: return', instant)
        self.assertIn('change(actual, key, values[position])', instant)
        self.assertIn('rowSnapshot(p, key)?.let { edit(it, key, it.rows.getJSONObject(key)) }', setting)
        self.assertIn('rowSnapshot(holder, key)?.let', kotlin_function(native, 'settingRow'))

    def test_android_confirmation_and_error_readback_keep_host_application_separate_from_the_current_view(self):
        native = NATIVE.read_text(encoding="utf-8")
        write = kotlin_function(native, 'write')
        self.assertIn('val core = a.core; val pass = a.policyGeneration; val expected = model.revision', write)
        self.assertIn('saved.revision > expected && SettingsCatalog.patchMatches(saved.rows, attempted)', write)
        self.assertIn('core.request(cmd("policy.get", "scope" to scope, "serverId" to server?.id))', write)
        self.assertIn('latest == null || latest.revision < expected', write)
        self.assertIn('if (next != null) {', write)
        self.assertIn('a.notificationPolicyChanged(server, next.rows)', write)
        self.assertIn('a.policyChanged(enablePreload, pass)', write)
        self.assertIn('viewState.listener?.invoke()', write)
        self.assertNotIn('a.render(', write)
        self.assertIn('rowViews.toMap()', kotlin_function(native, 'acceptState'))
        self.assertIn('updateTracking(actual)', kotlin_function(native, 'acceptState'))

    def test_directory_row_search_uses_the_current_supported_index_and_only_navigates(self):
        android = ANDROID.read_text(encoding="utf-8")
        native = NATIVE.read_text(encoding="utf-8")
        search = kotlin_function(android, 'searchRows')
        for check in ('query.trim().lowercase(Locale.ROOT)', 'groups(server, rows, capabilities).flatMap',
                      'keys(group, server, rows, capabilities).mapNotNull', 'matchesKey(key, term)',
                      'isAdvanced(key, row)', 'SearchRow(group, key, advanced)'):
            self.assertIn(check, search)
        for forbidden in ('override', '.opt("value")', '.put(', 'editable('):
            self.assertNotIn(forbidden, search)
        directory = kotlin_function(native, 'directory')
        for check in ('SettingsCatalog.searchRows(value, server != null, rows, capabilities)',
                      'val actual = snapshot ?: return@entry',
                      'hit !in SettingsCatalog.searchRows(pageState.query, server != null, actual.rows, capabilities)',
                      'rememberTarget(focus); viewState.locate(hit)', 'a.openSettingsCategory(hit.group.key)',
                      '定位设置项（不会修改）', 'trackFocus(entry, focus)'):
            self.assertIn(check, directory)
        for forbidden in ('change(', 'write(', 'edit(', 'performClick', 'callOnClick'):
            self.assertNotIn(forbidden, directory)
        for name in ('rowSearchBuildsAStableAvailableFieldAndCategoryIndex',
                     'rowSearchFindsSupportedBasicAdvancedAndCategoryMatches',
                     'rowSearchCannotRevealUnsupportedMissingOrOutOfScopePolicies'):
            self.assertIn(f'@Test fun {name}()', JVM_TEST.read_text(encoding="utf-8"))

    def test_scope_binding_excludes_route_generation_but_covers_lifecycle_and_complete_identity(self):
        pages = PAGES.read_text(encoding="utf-8")
        binding = kotlin_function(pages, 'settingsScope')
        for check in ('a.policyGeneration', '.put("server", a.current)', '.put("profile", s?.profile)',
                      '.put("epoch", s?.epoch)', '.put("user", s?.user)', '.put("url", s?.url)',
                      '.put("selected", s?.selected)', '.put("cleanup", s?.cleanup)'):
            self.assertIn(check, binding)
        for forbidden in ('a.generation', 'categoryKey', '"category"', '"view"'):
            self.assertNotIn(forbidden, binding)
        settings = kotlin_function(pages, 'settings')
        self.assertIn('settingsBinding != binding || settingsCore !== a.core', settings)
        self.assertIn('settingsState.clear(); settingsState = NativeSettings.ViewState()', settings)
        self.assertIn('settingsCore = a.core', settings)
        self.assertNotIn('.put("view"', settings)
        self.assertNotIn('.put("category"', settings)
        clear = kotlin_function(pages, 'discardChangedSettingsScope')
        for check in ('!a.ready', 'settingsCore !== a.core',
                      'settingsBinding != settingsScope(a.current?.let(a.servers::get))',
                      'settingsState.clear()', 'settingsBinding = null; settingsCore = null'):
            self.assertIn(check, clear)
        self.assertIn('timer.post { discardChangedSettingsScope() }', kotlin_function(pages, 'invalidate'))
        # The delayed check compares the live binding; it does not unconditionally wipe a newly saved same-scope state.
        self.assertNotIn('timer.post { settingsState.clear()', pages)
        current = kotlin_function(NATIVE.read_text(encoding="utf-8"), 'current')
        for check in ('a.generation != generation', 'a.current != server?.id', '!attached()',
                      'now.profile == s.profile', 'now.epoch == s.epoch', 'now.user == s.user',
                      'now.url == s.url', 'now.selected == s.selected', 'now.cleanup == null'):
            self.assertIn(check, current)

    def test_scope_transactions_are_shared_but_presentation_is_per_canonical_page_and_explicitly_erased(self):
        native = NATIVE.read_text(encoding="utf-8")
        state = native[native.index('internal class ViewState {'):native.index('private data class RowView')]
        for check in ('internal class PageState', 'var query = ""', 'var advanced = false',
                      'var focusTarget: String? = null', 'var focusControl = -1', 'var scrollY = 0',
                      'var selectionStart = 0', 'var selectionEnd = 0', 'var locateKey: String? = null',
                      'pages.getOrPut(group?.key.orEmpty())', 'pages.values.forEach { it.clear() }; pages.clear()',
                      'drafts = JSONObject(); latest = null; listener = null'):
            self.assertIn(check, state)
        for field in ('pending', 'status', 'drafts', 'latest', 'listener', 'focusKey'):
            self.assertEqual(1, len(re.findall(rf'\bvar {field}\b', state)), field)
        self.assertIn('private val pageState = viewState.page(group)', native)
        for name in ('directory', 'details'):
            body = kotlin_function(native, name)
            self.assertIn('search.setText(pageState.query); filter(pageState.query)', body)
            for forbidden in ('a.secrets', 'putString', 'getSharedPreferences', 'settingsDuringRecreation'):
                self.assertNotIn(forbidden, body)
        jvm = JVM_TEST.read_text(encoding="utf-8")
        for name in ('directoryAndCategoryRoundTripRetainsIndependentPresentationContext',
                     'rowLocationChangesOnlyItsPageAndKeepsTheSingleScopeTransaction',
                     'scopeClearErasesEveryPageAndSensitiveScopedState'):
            self.assertIn(f'@Test fun {name}()', jvm)

    def test_focus_and_scroll_restoration_is_guarded_and_never_invokes_an_editing_control(self):
        native = NATIVE.read_text(encoding="utf-8")
        focus = kotlin_function(native, 'focusRow')
        for check in ('val row = rowViews[key] ?: return false', 'rowSnapshot(row.view, key) ?: return false',
                      'SettingsCatalog.keys(category, server != null, actual.rows, capabilities)',
                      'row.controls.getOrNull(control) ?: row.view', 'target.requestFocus()'):
            self.assertIn(check, focus)
        restore = kotlin_function(native, 'restorePresentation')
        for check in ('if (!contentReady) return', 'ViewTreeObserver.OnGlobalLayoutListener', 'if (!current()) return',
                      'focusRow(rowKey', 'search.setSelection(', 'scrollView?.scrollTo(0, savedScroll)',
                      'requestRectangleOnScreen(Rect(0, 0, it.width, it.height), true)',
                      'box.viewTreeObserver.addOnGlobalLayoutListener(layout)'):
            self.assertIn(check, restore)
        for body in (focus, restore):
            for forbidden in ('change(', 'write(', 'edit(', 'performClick', 'callOnClick', 'smoothScrollTo'):
                self.assertNotIn(forbidden, body)
        close = kotlin_function(native, 'close')
        for check in ('rememberPresentation()', 'removePresentationLayout()',
                      'setOnScrollChangeListener(null as View.OnScrollChangeListener?)',
                      'viewState.listener === receiveResult'):
            self.assertIn(check, close)
        row = kotlin_function(native, 'settingRow')
        self.assertIn('rowViews[key]?.view === holder', row)
        self.assertIn('!restoringPresentation', row)
        self.assertNotIn('holder.post', row)

    def test_view_restoration_keeps_pending_cas_readback_drafts_and_proxy_erasure_separate(self):
        native = NATIVE.read_text(encoding="utf-8")
        write = kotlin_function(native, 'write')
        for check in ('saving || !validPatch(model, patch)', 'val core = a.core; val pass = a.policyGeneration',
                      '"expectedRevision" to expected', 'viewState.drafts.put(key, attempted.opt(key))',
                      'viewState.listener?.invoke()', 'SettingsCatalog.patchMatches(saved.rows, attempted)'):
            self.assertIn(check, write)
        self.assertNotIn('a.generation', write, 'Navigation cannot discard the single-scope write result')
        details = kotlin_function(native, 'details')
        self.assertIn('controls.forEach { it.isEnabled = !saving }', details)
        accept = kotlin_function(native, 'acceptState')
        for check in ('if (!current()) return', 'rememberPresentation()', 'refreshDirectory?.invoke()',
                      'rowViews.toMap()', 'restorePresentation()'):
            self.assertIn(check, accept)
        show = kotlin_function(native, 'show')
        self.assertIn('if (model != null) viewState.latest = model.data', show)
        self.assertIn('restorePresentation()', show)
        self.assertIn('contentReady = false', show)
        self.assertIn('contentReady = true', show)
        self.assertLess(show.index('directory(content, model)'), show.index('contentReady = true'))
        self.assertIn('if (it.hasFocus()) { pageState.focusTarget = "search"', kotlin_function(native, 'rememberPresentation'))
        pages = PAGES.read_text(encoding="utf-8")
        for name in ('invalidate', 'settings', 'network'):
            self.assertIn('clearNetworkCredentials?.invoke(); clearNetworkCredentials = null', kotlin_function(pages, name))

    def test_android_settings_motion_is_short_visible_only_and_respects_all_reduced_motion_gates(self):
        ui = UI.read_text(encoding="utf-8")
        gate = kotlin_function(ANDROID.read_text(encoding="utf-8"), 'motionAllowed')
        self.assertIn('(userAction || confirmedSaved) && !reducedMotion && systemAnimations', gate)
        motion = kotlin_function(ui, 'settingsMotion')
        for check in ('finishSettingsMotion(view)', '!current() || !view.isAttachedToWindow || !view.isShown',
                      'runCatching { ValueAnimator.areAnimatorsEnabled() }.getOrDefault(false)',
                      'reduceMotion || reduceMotionNow', 'view.alpha = 0.94f', 'view.translationY = dp(4).toFloat()',
                      'setDuration(150L)', '.alpha(1f).translationY(0f)'):
            self.assertIn(check, motion)
        for forbidden in ('visibility', 'importantForAccessibility', 'requestFocus', 'LayoutTransition',
                          'startAnimation', 'alpha = 0f', 'performClick'):
            self.assertNotIn(forbidden, motion)
        finish = kotlin_function(ui, 'finishSettingsMotion')
        for check in ('view.animate().cancel()', 'withStartAction(null).withEndAction(null).setListener(null)',
                      'view.alpha = 1f; view.translationY = 0f'):
            self.assertIn(check, finish)
        self.assertIn('@Test fun settingsMotionGateRejectsRefreshFailureAndEveryDisabledAnimationCombination()',
                      JVM_TEST.read_text(encoding="utf-8"))

    def test_android_navigation_motion_requires_same_scope_explicit_route_change_and_a_valid_current_read(self):
        pages = PAGES.read_text(encoding="utf-8")
        settings = kotlin_function(pages, 'settings')
        for check in ('val sameScope = settingsBinding == binding && settingsCore === a.core',
                      'sameScope && settingsVisit >= 0 && settingsVisit != a.generation && settingsRoute != route',
                      'settingsRoute = route; settingsVisit = a.generation',
                      'NativeSettings(a, box, s, categoryKey, settingsState, navigationMotion)'):
            self.assertIn(check, settings)
        self.assertNotIn('a.generation', kotlin_function(pages, 'settingsScope'))
        self.assertIn('settingsRoute = null; settingsVisit = -1L', kotlin_function(pages, 'discardChangedSettingsScope'))
        native = NATIVE.read_text(encoding="utf-8")
        show = kotlin_function(native, 'show')
        for check in ('stopMotion(); observedSavedSequence = viewState.savedSequence',
                      'pendingNavigationMotion = navigationRequested && read != null', 'navigationRequested = false'):
            self.assertIn(check, show)
        self.assertNotIn('ui.settingsMotion(', show)
        restore = kotlin_function(native, 'restorePresentation')
        self.assertLess(restore.index('if (!current()) return'), restore.index('playMotion()'))
        self.assertLess(restore.index('presentationReady = true'), restore.index('playMotion()'))
        self.assertIn('stopMotion()', kotlin_function(native, 'close'))
        self.assertIn('motionTargets.forEach(ui::finishSettingsMotion)', kotlin_function(native, 'stopMotion'))

    def test_android_saved_motion_is_once_per_confirmed_saved_result_and_new_reduced_motion_precedes_host_refresh(self):
        native = NATIVE.read_text(encoding="utf-8")
        write = kotlin_function(native, 'write')
        self.assertIn('if (confirmed && status == "saved") viewState.savedSequence++', write)
        self.assertEqual(1, native.count('viewState.savedSequence++'))
        self.assertNotIn('ui.settingsMotion(', write)
        self.assertIn('private var observedSavedSequence = viewState.savedSequence', native)
        accept = kotlin_function(native, 'acceptState')
        for check in ('viewState.savedSequence != observedSavedSequence',
                      'observedSavedSequence = viewState.savedSequence',
                      'if (freshSaved && viewState.status == "saved") pendingSavedMotion = true',
                      'else if (viewState.status != "saved") stopMotion()'):
            self.assertIn(check, accept)
        play = kotlin_function(native, 'playMotion')
        for check in ('pendingSavedMotion && viewState.status == "saved"',
                      'pendingNavigationMotion = false; pendingSavedMotion = false; expansionMotionTarget = null',
                      '!navigating && expansion == null && searchInput?.hasFocus() == true',
                      'val target = if (navigating || saved) box else expansion ?: return',
                      'server == null && snapshot?.rows?.optJSONObject("reduceMotion")?.opt("value") == true',
                      'reduceMotionNow = reduceNow, current = ::current'):
            self.assertIn(check, play)
        self.assertIn('reduceMotion || reduceMotionNow', kotlin_function(UI.read_text(encoding="utf-8"), 'settingsMotion'))

    def test_android_search_cancels_motion_and_only_explicit_expand_animates_the_remaining_visible_list(self):
        native = NATIVE.read_text(encoding="utf-8")
        for name in ('directory', 'details'):
            body = kotlin_function(native, name)
            watcher = re.search(r'override fun onTextChanged\b(.*?)override fun afterTextChanged', body, re.DOTALL)
            self.assertIsNotNone(watcher)
            self.assertIn('if (!current()) return', watcher.group(1))
            self.assertIn('stopMotion(); filter(', watcher.group(1))
            self.assertIn('removePresentationLayout(); restoringPresentation = false', watcher.group(1))
            self.assertIn('pageState.focusTarget = "search"; pageState.focusControl = -1', watcher.group(1))
            for forbidden in ('settingsMotion(', 'playMotion(', 'expansionMotionTarget =', 'pendingSavedMotion = true',
                              'saving =', 'viewState.drafts =', 'viewState.latest =', 'policy.set'):
                self.assertNotIn(forbidden, watcher.group(1))
        details = kotlin_function(native, 'details')
        self.assertIn('if (!current()) return@button', details)
        self.assertIn('stopMotion(); rememberPresentation(); restoringPresentation = true; rememberTarget("advanced")', details)
        self.assertIn('filter(search.text.toString()); expansionMotionTarget = list; restorePresentation()', details)
        self.assertEqual(1, native.count('expansionMotionTarget = list'))
        self.assertNotIn('ui.settingsMotion(', details)
        restore = kotlin_function(native, 'restorePresentation')
        self.assertLess(restore.index('requestRectangleOnScreen'), restore.index('playMotion()'))

if __name__ == "__main__":
    unittest.main()
