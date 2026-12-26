import groovy.json.JsonSlurper
import java.nio.file.Files
import java.nio.file.LinkOption
import org.gradle.api.tasks.Sync

// Both APK variants and the HAP ship the same reviewed management document, not the UI test tree.
val uiSource = rootProject.projectDir.resolve("../ui")
val assetManifest = rootProject.file("../harmony/scripts/ui-assets.json")
val manifest = JsonSlurper().parse(assetManifest) as Map<*, *>
check(manifest["source"] == "apps/ui" && manifest["schemaVersion"] == 1)
val approved = (manifest["files"] as List<*>).map { it as String }
val assetPath = Regex("(?:index\\.html|[a-z0-9-]+\\.(?:js|css)|icons/[a-z0-9-]+\\.svg)")
check(approved.all(assetPath::matches) && approved.distinct().size == approved.size &&
    approved.containsAll(listOf("index.html", "mobile-host.js", "model.js", "workbench.js")))
val managerOutput = layout.buildDirectory.dir("generated/assets/localManager")
tasks.register<Sync>("stageLocalManagerAssets") {
    inputs.file(assetManifest)
    inputs.files(approved.map { uiSource.resolve(it) })
    from(uiSource) {
        include(approved)
        includeEmptyDirs = false
        into("ui")
    }
    into(managerOutput)
    doFirst {
        check(listOf(uiSource, uiSource.resolve("icons")).all { Files.isDirectory(it.toPath(), LinkOption.NOFOLLOW_LINKS) })
        for (name in approved) {
            val file = uiSource.resolve(name)
            check(Files.isRegularFile(file.toPath(), LinkOption.NOFOLLOW_LINKS) && file.length() > 0) {
                "Missing or linked local manager asset: $name"
            }
        }
    }
}
