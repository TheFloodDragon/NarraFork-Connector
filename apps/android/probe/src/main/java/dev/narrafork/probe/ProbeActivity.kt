package dev.narrafork.probe

import android.app.Activity
import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import android.view.View
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.webkit.ProfileStore
import androidx.webkit.WebViewFeature
import org.json.JSONArray
import org.json.JSONObject
import kotlin.coroutines.Continuation
import kotlin.coroutines.EmptyCoroutineContext
import kotlin.coroutines.startCoroutine

class ProbeActivity : Activity() {
    private lateinit var journal: ProbeJournal
    private lateinit var stage: FrameLayout
    private lateinit var status: TextView
    private lateinit var action: Button
    private var engine: ProbeEngine? = null
    private var running = false
    private var note = ""

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val pad = (18 * resources.displayMetrics.density).toInt()
        val layout = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(pad, pad, pad, pad) }
        layout.setOnApplyWindowInsetsListener { v, insets ->
            v.setPadding(pad + insets.systemWindowInsetLeft, pad + insets.systemWindowInsetTop,
                pad + insets.systemWindowInsetRight, pad + insets.systemWindowInsetBottom); insets
        }
        layout.addView(TextView(this).apply { text = "WebView 分区取证"; textSize = 24f; setTextColor(Color.rgb(24, 54, 56)) })
        status = TextView(this).apply { textSize = 15f; setTextIsSelectable(true); setLineSpacing(3f, 1f); setPadding(0, pad, 0, pad) }
        layout.addView(ScrollView(this).apply { addView(status) }, LinearLayout.LayoutParams(-1, 0, 1f))
        action = Button(this).apply { setOnClickListener { dispatch(null, null) } }; layout.addView(action)
        stage = FrameLayout(this).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS }
        layout.addView(stage, LinearLayout.LayoutParams(1, 1)); setContentView(layout)
        journal = ProbeJournal(this, ::render)
        // A killed Activity must not convert an unfinished, uncheckpointed phase into a success.
        if (journal.state in listOf("preparing", "reading-cold", "logging-out")) journal.fail("interrupted-before-checkpoint")
        render()
        if (savedInstanceState == null) handle(intent)
    }
    override fun onNewIntent(intent: Intent) { super.onNewIntent(intent); setIntent(intent); handle(intent) }
    private fun handle(intent: Intent?) {
        val cmd = intent?.getStringExtra("phase") ?: return
        if (cmd in listOf("prepare", "cold", "logout")) dispatch(cmd, intent.getStringExtra("run"))
    }
    private fun render() {
        val state = journal.state
        val rows = journal.data.optJSONArray("rows")
        val hint = when (state) {
            "await-cold" -> "请强制停止此探针，然后重新打开以读回原分区。"
            "await-logout" -> "请再次强制停止此探针，重新打开以验证仅退出 A。"
            "unsupported" -> "当前 WebView provider 不支持 MULTI_PROFILE。"
            "complete" -> "localStorage 已实测；其他存储项分别列于证据。"
            "failed" -> "未通过：${journal.data.optString("reason")}"
            "idle" -> "尚无本机取证记录。"
            "unreadable" -> "原有证据无法读取。"
            else -> "正在取证。"
        }
        status.text = buildString {
            append(hint).append('\n').append(note)
            journal.data.optJSONObject("provider")?.let { append("\n").append(it.optString("package")).append(' ').append(it.optString("version")) }
            if (rows != null) for (i in 0 until rows.length()) {
                val r = rows.getJSONObject(i); append("\n").append(r.getString("step")).append(": ")
                    .append(r.getJSONObject("observed").getString("localStorage"))
            }
        }
        action.isEnabled = !running
        action.text = when (state) { "await-cold" -> "冷启读回"; "await-logout" -> "退出 A 并复验"; else -> "开始新取证" }
    }
    private fun dispatch(requested: String?, requestedRun: String?) {
        if (running) return
        val cmd = requested ?: when (journal.state) { "await-cold" -> "cold"; "await-logout" -> "logout"; else -> "prepare" }
        val id = requestedRun ?: if (cmd == "prepare") newRun() else journal.run
        if (!Regex("[a-f0-9]{32}").matches(id)) return
        val previous = if (cmd == "cold") "prepare" else "cold"
        if (cmd != "prepare") {
            if (journal.run != id || journal.state != (if (cmd == "cold") "await-cold" else "await-logout")) {
                note = "阶段或取证编号不匹配。"; render(); return
            }
            val old = journal.data.getJSONObject("processes").getJSONObject(previous)
            if (old.getString("token") == probeProcessNonce) {
                note = "仍是原应用进程，不能作为跨进程证据。"; render(); return
            }
        } else if (journal.run == id || journal.state in listOf("await-cold", "await-logout")) {
            note = "等待中的取证必须先完成；未覆写其检查点。"; render(); return
        }
        running = true; note = ""
        val work: suspend () -> Unit = {
            if (cmd == "prepare") {
                journal.initialise(id); journal.provider()
            }
            if (!feature(WebViewFeature.MULTI_PROFILE)) throw ProbeStop("multi-profile-unavailable")
            // There is no WebView, navigation, or default-profile fallback before this gate.
            journal.phase(cmd, when (cmd) { "prepare" -> "preparing"; "cold" -> "reading-cold"; else -> "logging-out" })
            val e = ProbeEngine(this, stage, id) { fail(it) }; engine = e
            when (cmd) { "prepare" -> prepare(e); "cold" -> cold(e); "logout" -> logout(e) }
        }
        work.startCoroutine(object : Continuation<Unit> {
            override val context = EmptyCoroutineContext
            override fun resumeWith(result: Result<Unit>) {
                val ex = result.exceptionOrNull()
                if (ex != null) fail((ex as? ProbeStop)?.code ?: "host-${ex.javaClass.simpleName}")
                else { running = false; engine?.stop(); engine = null; render() }
            }
        })
    }
    private fun fail(reason: String) {
        if (!running) return
        running = false; engine?.stop(); engine = null
        journal.fail(reason, reason == "multi-profile-unavailable"); render()
    }
    private suspend fun checkRow(e: ProbeEngine, phase: String, name: String, p: Pane, op: String, expected: String) {
        val actual = e.measure(p, op); journal.row(phase, name, p, op, expected, actual)
        if (actual.getString("localStorage") != expected) throw ProbeStop("localStorage-$name")
    }
    private suspend fun prepare(e: ProbeEngine) {
        // Fixed synthetic profiles only. No system/default Profile or other package can be touched.
        val store = ProfileStore.getInstance()
        for (p in PROFILES.filter { it in store.allProfileNames }) if (!store.deleteProfile(p)) throw ProbeStop("old-fixture-not-deleted")
        val a = e.open("A-1", "a", PROFILES[0]); val b = e.open("B-1", "b", PROFILES[1])
        val steps = JSONArray(assets.open("probe/steps.json").bufferedReader().use { it.readText() })
        for (i in 0 until steps.length()) {
            val row = steps.getJSONArray(i); val target = when (row.getString(1)) { "A" -> a; "B" -> b; else -> error("bad mount") }
            checkRow(e, "prepare", row.getString(0), target, row.getString(2), row.getString(3))
        }
        val a2 = e.open("A-2", "a", PROFILES[0]); val b2 = e.open("B-2", "b", PROFILES[1])
        checkRow(e, "prepare", "same-profile-second-a", a2, "read", "A"); checkRow(e, "prepare", "same-profile-second-b", b2, "read", "B")
        val closed = e.closeAll()
        journal.event("last-window-destroyed", JSONObject().put("views", JSONArray(closed)).put("remaining", e.liveCount))
        val ar = e.open("A-reopen", "a", PROFILES[0]); val br = e.open("B-reopen", "b", PROFILES[1])
        checkRow(e, "prepare", "last-window-reopen-a", ar, "read", "A"); checkRow(e, "prepare", "last-window-reopen-b", br, "read", "B")
        val x = e.open("control-A", "a", PROFILES[2]); val y = e.open("control-B", "b", PROFILES[2])
        checkRow(e, "prepare", "shared-a-baseline", x, "read", "empty"); checkRow(e, "prepare", "shared-b-baseline", y, "read", "empty")
        checkRow(e, "prepare", "shared-a-write", x, "write-a", "A"); checkRow(e, "prepare", "shared-b-sees-a", y, "read", "A")
        checkRow(e, "prepare", "shared-b-write", y, "write-b", "B"); checkRow(e, "prepare", "shared-a-sees-b", x, "read", "B")
        val exits = e.terminateRenderers(); journal.event("renderers-terminated", exits)
        val gone = exits.getJSONObject("gone")
        if (gone.keys().asSequence().any { gone.getJSONObject(it).getBoolean("didCrash") }) throw ProbeStop("renderer-crashed")
        journal.setState("await-cold")
    }
    private suspend fun cold(e: ProbeEngine) {
        val names = ProfileStore.getInstance().allProfileNames
        if (!names.containsAll(PROFILES.take(2))) throw ProbeStop("missing-profile-on-cold-start")
        val a = e.open("A-cold", "a", PROFILES[0]); val b = e.open("B-cold", "b", PROFILES[1])
        checkRow(e, "cold", "cold-original-a", a, "read", "A"); checkRow(e, "cold", "cold-original-b", b, "read", "B")
        e.closeAll(); journal.setState("await-logout")
    }
    private suspend fun logout(e: ProbeEngine) {
        val store = ProfileStore.getInstance()
        if (!store.allProfileNames.containsAll(PROFILES.take(2))) throw ProbeStop("missing-profile-before-logout")
        val deleted = store.deleteProfile(PROFILES[0]); val names = store.allProfileNames
        journal.event("explicit-logout", JSONObject().put("profile", PROFILES[0]).put("deleted", deleted)
            .put("absentBeforeRecreation", PROFILES[0] !in names).put("bStillListed", PROFILES[1] in names))
        if (!deleted || PROFILES[0] in names || PROFILES[1] !in names) throw ProbeStop("profile-delete-mismatch")
        val b = e.open("B-after-logout", "b", PROFILES[1]); val a = e.open("A-after-logout", "a", PROFILES[0])
        checkRow(e, "logout", "logout-original-b", b, "read", "B"); checkRow(e, "logout", "logout-fresh-a", a, "read", "empty")
        checkRow(e, "logout", "logout-recheck-b", b, "read", "B")
        e.closeAll(); journal.complete()
    }
    override fun onDestroy() {
        if (running) fail("activity-destroyed-before-checkpoint")
        engine?.stop(); super.onDestroy()
    }
}
