package dev.narrafork.connector

import android.content.Context
import java.io.File
import org.json.JSONObject

/** Complete, controlled replacement of user.js, written before Gecko touches this profile. */
internal object EmbeddedGeckoPreferences {
    fun expected(launch: EmbeddedLaunch): Map<String, Any> {
        val proxy = launch.proxy
        val http = proxy.mode == "http"
        val socks = proxy.mode == "socks5"
        return linkedMapOf(
            "narrafork.embedded.profile" to launch.server.profile,
            "narrafork.embedded.launch" to launch.nonce,
            // Release Gecko otherwise _exit(0)s before nativeRun returns and Delegate.onShutdown.
            "toolkit.shutdown.fastShutdownStage" to 0,
            "network.proxy.type" to if (proxy.mode == "direct") 0 else 1,
            "network.proxy.http" to if (http) requireNotNull(proxy.host) else "",
            "network.proxy.http_port" to if (http) requireNotNull(proxy.port) else 0,
            "network.proxy.ssl" to if (http) requireNotNull(proxy.host) else "",
            "network.proxy.ssl_port" to if (http) requireNotNull(proxy.port) else 0,
            "network.proxy.socks" to if (socks) requireNotNull(proxy.host) else "",
            "network.proxy.socks_port" to if (socks) requireNotNull(proxy.port) else 0,
            "network.proxy.socks_version" to 5,
            "network.proxy.socks5_remote_dns" to true,
            "network.proxy.socks_remote_dns" to true,
            "network.proxy.ftp" to "",
            "network.proxy.ftp_port" to 0,
            "network.proxy.gopher" to "",
            "network.proxy.gopher_port" to 0,
            "network.proxy.autoconfig_url" to "",
            "network.proxy.share_proxy_settings" to false,
            "network.proxy.no_proxies_on" to "",
            "network.proxy.allow_hijacking_localhost" to true,
            "network.proxy.allow_bypass" to false,
            "network.proxy.failover_direct" to false,
            "network.proxy.system_wpad" to false,
            "network.proxy.system_wpad.allowed" to false,
            "network.trr.mode" to 5,
            "network.trr.uri" to "",
            "network.trr.custom_uri" to "",
            "network.trr.bootstrapAddress" to "",
            "network.dns.disablePrefetch" to true,
            "network.dns.disablePrefetchFromHTTPS" to true,
            "network.prefetch-next" to false,
            "network.predictor.enabled" to false,
            "network.http.speculative-parallel-limit" to 0,
            "browser.urlbar.speculativeConnect.enabled" to false,
            "network.http.http3.enable" to false,
            "network.http.http3.enable_0rtt" to false,
            "network.webtransport.enabled" to false,
            // A hidden first load has no user gesture. Never enable autoplay or Web Audio for warming.
            "media.autoplay.default" to 5, // BLOCKED_ALL
            "media.autoplay.blocking_policy" to 0, // Sticky user activation also gates Web Audio.
            "media.peerconnection.enabled" to false,
            "media.navigator.enabled" to false,
            "dom.push.enabled" to false,
            "network.captive-portal-service.enabled" to false,
            "network.connectivity-service.enabled" to false,
            "network.trr.confirmationNS" to "skip",
            "browser.newtabpage.activity-stream.feeds.telemetry" to false,
            "datareporting.healthreport.uploadEnabled" to false,
            "datareporting.policy.dataSubmissionEnabled" to false,
            "toolkit.telemetry.enabled" to false,
            "toolkit.telemetry.unified" to false,
            // Short-lived browser processes must not start Glean during Gecko teardown.
            "telemetry.fog.init_on_shutdown" to false,
            "app.normandy.enabled" to false,
            "app.shield.optoutstudies.enabled" to false,
            "extensions.update.enabled" to false,
            // Default protected Mozilla domains would hide ordinary page requests from webRequest.
            "extensions.webextensions.restrictedDomains" to "",
            "privacy.resistFingerprinting.block_mozAddonManager" to true,
            "browser.cache.disk.enable" to true,
            "browser.safebrowsing.downloads.remote.enabled" to false,
            "security.enterprise_roots.enabled" to true,
            "devtools.debugger.remote-enabled" to false,
            "consoleservice.logcat" to false,
            "devtools.console.stdout.chrome" to false,
            "geckoview.console.enabled" to false,
            "geckoview.logging" to "Fatal",
        )
    }

    fun write(context: Context, launch: EmbeddedLaunch, prefs: Map<String, Any>) {
        check(EmbeddedBrowserProcess.lease != null)
        val profile = EmbeddedProfiles.profile(context, launch.server.profile)
        require(profile.isDirectory || profile.mkdirs())
        require(profile.canonicalFile == File(context.noBackupFilesDir.canonicalFile,
            "embedded-profiles/${launch.server.profile}"))
        val config = EmbeddedProfiles.config(context, launch.server.profile)
        val userJs = prefs.entries.joinToString("\n", postfix = "\n") {
            "user_pref(${JSONObject.quote(it.key)}, ${scalar(it.value)});"
        }
        // prefs.js is Gecko-owned. Overwrite every owned proxy key in user.js, including empty
        // values for previous modes; no private YAML is passed to Gecko's value-logging DebugConfig.
        EmbeddedProfiles.atomicWrite(File(profile, "user.js"), userJs)
        // Remove configurations left by older builds while holding the runtime's global lease.
        require(config.parentFile.canonicalFile == File(context.noBackupFilesDir.canonicalFile, "embedded-config"))
        listOf(config, File(config.path + ".bak"), File(config.path + ".new")).forEach {
            java.nio.file.Files.deleteIfExists(it.toPath())
        }
    }

    private fun scalar(value: Any): String = when (value) {
        is String -> JSONObject.quote(value)
        is Boolean, is Int -> value.toString()
        else -> throw IllegalArgumentException("Unsupported preference type")
    }
}
