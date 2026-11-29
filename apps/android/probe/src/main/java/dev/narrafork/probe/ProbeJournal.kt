package dev.narrafork.probe

import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Process
import android.util.AtomicFile
import androidx.webkit.WebViewCompat
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.UUID

internal fun newRun(): String = UUID.randomUUID().toString().replace("-", "")
internal val probeProcessNonce = newRun()  // A new Activity in the same VM cannot change this.
internal fun processEvidence() = JSONObject().put("token", probeProcessNonce).put("pid", Process.myPid())
    .put("startedElapsedMs", Process.getStartElapsedRealtime())

internal class ProbeJournal(private val context: Context, private val changed: () -> Unit) {
    private val file = AtomicFile(File(context.filesDir, "m0-evidence.json"))
    var data: JSONObject = try { file.openRead().bufferedReader().use { JSONObject(it.readText()) } }
        catch (_: java.io.FileNotFoundException) { JSONObject() }
        catch (_: Exception) { JSONObject().put("state", "unreadable") }
        private set
    val state: String get() = data.optString("state", "idle")
    val run: String get() = data.optString("run")

    fun initialise(id: String) {
        val device = JSONObject().put("model", "${Build.MANUFACTURER} ${Build.MODEL}").put("sdk", Build.VERSION.SDK_INT)
            .put("release", Build.VERSION.RELEASE).put("abis", JSONArray(Build.SUPPORTED_ABIS.toList()))
        @Suppress("DEPRECATION")
        val gms = try { context.packageManager.getPackageInfo("com.google.android.gms", 0); "present" }
            catch (_: PackageManager.NameNotFoundException) { "absent" }
        device.put("gms", gms)
        data = JSONObject().put("schema", 1).put("run", id).put("state", "preparing").put("startedUtcMs", System.currentTimeMillis())
            .put("device", device).put("apkVersion", "0.1.0-m0").put("webKitLibrary", "1.18.0")
            .put("origin", ORIGIN).put("rows", JSONArray()).put("events", JSONArray()).put("processes", JSONObject())
            .put("scope", "synthetic WebView storage only; not an authenticated session").put("localStorageVerdict", "pending")
        save()
    }
    fun provider() {
        val p = WebViewCompat.getCurrentWebViewPackage(context)
        data.put("provider", if (p == null) JSONObject.NULL else JSONObject().put("package", p.packageName).put("version", p.versionName))
        save()
    }
    fun phase(name: String, state: String) {
        data.getJSONObject("processes").put(name, processEvidence()); setState(state)
    }
    fun setState(state: String) { data.put("state", state); save() }
    fun event(name: String, details: JSONObject = JSONObject()) {
        data.getJSONArray("events").put(details.put("event", name).put("atUtcMs", System.currentTimeMillis())); save()
    }
    fun row(phase: String, name: String, pane: Pane, op: String, expected: String, actual: JSONObject) {
        val rows = data.getJSONArray("rows")
        val row = JSONObject().put("phase", phase).put("step", name).put("view", pane.id).put("url", pane.url)
            .put("profile", pane.profile).put("operation", op).put("expected", expected).put("observed", actual)
        if (name == "shared-b-sees-a" || name == "shared-a-sees-b") {
            row.put("intentionallyShared", true).put("isolationWouldReject", actual.getString("localStorage") == expected)
        }
        rows.put(row); save()
    }
    fun complete() {
        val matrix = JSONObject()
        val rows = data.getJSONArray("rows")
        for (store in STORES) {
            val failures = JSONArray()
            for (i in 0 until rows.length()) {
                val r = rows.getJSONObject(i)
                if (r.getJSONObject("observed").getString(store) != r.getString("expected")) failures.put(r.getString("step"))
            }
            matrix.put(store, JSONObject().put("matchedAll", failures.length() == 0).put("nonmatchingSteps", failures))
        }
        val all = STORES.all { matrix.getJSONObject(it).getBoolean("matchedAll") }
        data.put("stores", matrix).put("localStorageVerdict", "pass").put("allStoresMatched", all); setState("complete")
    }
    fun fail(code: String, unsupported: Boolean = false) {
        data.put("reason", code).put("localStorageVerdict", if (unsupported) "unavailable" else "not-passed")
        setState(if (unsupported) "unsupported" else "failed")
    }
    private fun save() {
        val out = file.startWrite()
        try { out.write(data.toString(2).toByteArray(Charsets.UTF_8)); file.finishWrite(out) }
        catch (e: Exception) { file.failWrite(out); throw e }
        changed()
    }
}
