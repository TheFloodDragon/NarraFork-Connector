import com.android.build.api.variant.FilterConfiguration
import groovy.json.JsonSlurper
import java.nio.file.Files
import java.nio.file.LinkOption
import java.util.Properties
import java.util.concurrent.atomic.AtomicBoolean
import org.gradle.process.ExecOperations
import javax.inject.Inject

// AGP 9.5 defaults to KGP 2.2.10. GeckoView's official Kotlin metadata is 2.4.21;
// keep its supported compiler/plugin pair local to this opt-in module.
buildscript {
    repositories { mavenCentral() }
    dependencies { classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.4.21") }
}
plugins { id("com.android.application") version "9.5.3" }

apply(from = rootProject.file("app/local-manager-assets.gradle.kts"))

val rustWorkspace = rootProject.projectDir.resolve("../..").canonicalFile
val cargoOffline = gradle.startParameter.isOffline || providers.gradleProperty("nfCargoOffline").orNull == "true"
val pinnedNdk = "30.0.16248370"
val explicitNdk = providers.gradleProperty("nfNdkPath").orNull
val notices = providers.gradleProperty("nfNoticesDir")
val appId = providers.gradleProperty("nfApplicationId").get()
val appVersionCode = providers.gradleProperty("nfVersionCode").get().toInt()
val appVersionName = providers.gradleProperty("nfVersionName").get()
val supportedAbis = setOf("armeabi-v7a", "arm64-v8a", "x86_64")
val packagedAbis = providers.gradleProperty("nfAbis").orElse("armeabi-v7a,arm64-v8a,x86_64")
    .get().split(',')
check(packagedAbis.isNotEmpty() && packagedAbis.distinct().size == packagedAbis.size &&
    packagedAbis.all { it in supportedAbis }) { "nfAbis must name supported, unique Android ABIs" }
val rustInputs = files(rustWorkspace.resolve("Cargo.toml"), rustWorkspace.resolve("Cargo.lock"),
    rustWorkspace.resolve("rust-toolchain.toml"), fileTree(rustWorkspace.resolve("crates")) {
        exclude("**/target/**")
    })
val engineLockFile = layout.projectDirectory.file("engine-lock.json")
val engineLock = JsonSlurper().parse(engineLockFile.asFile) as Map<*, *>
val engineCoordinate = engineLock["coordinate"] as String
val engineLibraries = engineLock["nativeLibraries"] as List<*>
val python = providers.gradleProperty("nfPython")
    .orElse(if (System.getProperty("os.name").startsWith("Windows")) "python" else "python3")

check(properties.keys.none { it.startsWith("android.injected.signing.") }) {
    "Injected signing is disabled; sign the unsigned release separately with your release key"
}

android {
    // Shared host sources refer to this R namespace; the installed identity is independent.
    namespace = "dev.narrafork.connector"
    compileSdk { version = release(37) { minorApiLevel = 2 } }
    buildToolsVersion = "36.0.0"
    if (explicitNdk == null) ndkVersion = pinnedNdk else {
        val directory = file(explicitNdk)
        val revision = Properties().apply { directory.resolve("source.properties").inputStream().use { load(it) } }
        check(revision.getProperty("Pkg.Revision") == pinnedNdk) { "nfNdkPath must contain NDK $pinnedNdk" }
        ndkPath = directory.absolutePath
    }
    defaultConfig {
        applicationId = appId
        minSdk = 26
        targetSdk = 36
        versionCode = appVersionCode
        versionName = appVersionName
        testInstrumentationRunner = "dev.narrafork.connector.EmbeddedSmokeInstrumentation"
        externalNativeBuild {
            cmake {
                arguments += "-DNF_CARGO_OFFLINE=${if (cargoOffline) "ON" else "OFF"}"
                abiFilters += packagedAbis
            }
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    // Resolving ROOT inside this shared CMake file keeps Cargo and JNI inputs identical.
    externalNativeBuild { cmake { path = file("../app/src/main/cpp/CMakeLists.txt"); version = "3.22.1" } }
    splits {
        abi {
            isEnable = true
            reset()
            include(*packagedAbis.toTypedArray())
            isUniversalApk = false
        }
    }
    packaging {
        jniLibs {
            useLegacyPackaging = false
            // Keep Mozilla's reviewed ELF bytes, including its own page alignment.
            keepDebugSymbols += engineLibraries.map { "**/$it" }
        }
    }
    sourceSets.getByName("main") {
        java.setSrcDirs(listOf("../app/src/main/java", "src/main/java"))
        kotlin.directories += listOf("../app/src/main/java", "src/main/java")
        // AGP 9.5's public directory interface omits filters; its source sets still
        // implement Gradle's PatternFilterable. Filter both the IDE/lint model and compiler.
        (java as org.gradle.api.tasks.util.PatternFilterable).exclude("**/SystemBrowserEdition.kt")
        (kotlin as org.gradle.api.tasks.util.PatternFilterable).exclude("**/SystemBrowserEdition.kt")
        // Both editions use the same launcher name and icon; only engine resources are local.
        res.setSrcDirs(listOf("../app/src/main/res", "src/main/res"))
        assets.setSrcDirs(listOf("src/main/assets", layout.buildDirectory.dir("generated/assets/localManager")))
        jniLibs.setSrcDirs(emptyList<String>())
    }
    buildTypes {
        debug { applicationIdSuffix = ".debug" }
        release {
            isDebuggable = false
            isMinifyEnabled = true
            isShrinkResources = true
            signingConfig = null
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
}

// AndroidSourceDirectorySet no longer exposes excludes in AGP 9.5; filter Kotlin inputs.
tasks.withType<org.jetbrains.kotlin.gradle.tasks.KotlinCompile>().configureEach {
    exclude("**/SystemBrowserEdition.kt")
}

abstract class VerifyBundledEngine : DefaultTask() {
    @get:InputFile @get:PathSensitive(PathSensitivity.NONE)
    abstract val archive: RegularFileProperty
    @get:InputFile @get:PathSensitive(PathSensitivity.NONE)
    abstract val lockFile: RegularFileProperty
    @get:InputFile @get:PathSensitive(PathSensitivity.NONE)
    abstract val checker: RegularFileProperty
    @get:Input abstract val pythonExecutable: Property<String>
    @get:Inject abstract val execOperations: ExecOperations

    @TaskAction fun verify() {
        execOperations.exec {
            commandLine(pythonExecutable.get(), checker.get().asFile, "--engine-aar", archive.get().asFile,
                "--lock", lockFile.get().asFile)
        }.assertNormalExitValue()
    }
}

// A separate, non-transitive configuration checks the original AAR before any APK build.
val reviewedEngineArchive = configurations.create("reviewedEngineArchive") {
    isCanBeConsumed = false
    isCanBeResolved = true
    isTransitive = false
}
val verifyBundledEngine = tasks.register<VerifyBundledEngine>("verifyBundledEngine") {
    group = "verification"
    description = "Verify the complete official GeckoView AAR against engine-lock.json"
    archive.fileProvider(providers.provider { reviewedEngineArchive.singleFile })
    lockFile.set(engineLockFile)
    checker.set(layout.projectDirectory.file("verify-package.py"))
    pythonExecutable.set(python)
}
tasks.named("preBuild") { dependsOn(verifyBundledEngine, "stageLocalManagerAssets") }

abstract class StageEngineNotices : DefaultTask() {
    @get:InputFile @get:PathSensitive(PathSensitivity.NONE)
    abstract val lockFile: RegularFileProperty
    @get:InputDirectory @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val licenseTexts: DirectoryProperty
    @get:OutputDirectory abstract val output: DirectoryProperty

    @TaskAction fun stage() {
        val root = output.get().asFile
        root.deleteRecursively()
        val licenses = root.resolve("licenses").apply { mkdirs() }
        lockFile.get().asFile.copyTo(licenses.resolve("engine-lock.json"))
        licenseTexts.get().asFile.listFiles { file -> file.extension == "txt" }!!.forEach { source ->
            check(Files.isRegularFile(source.toPath(), LinkOption.NOFOLLOW_LINKS) && source.length() > 0)
            source.copyTo(licenses.resolve(source.name))
        }
    }
}

abstract class PackageEmbeddedNotices : DefaultTask() {
    @get:InputFile @get:Optional @get:PathSensitive(PathSensitivity.NONE)
    abstract val notice: RegularFileProperty
    @get:OutputDirectory abstract val output: DirectoryProperty

    @TaskAction fun packageText() {
        val source = notice.orNull?.asFile ?: throw GradleException("Release requires -PnfNoticesDir=<directory with THIRD-PARTY-NOTICES.txt>")
        check(Files.isRegularFile(source.toPath(), LinkOption.NOFOLLOW_LINKS) && source.length() > 0) { "Missing/empty notice or symlink: $source" }
        val root = output.get().asFile
        root.deleteRecursively()
        val target = root.resolve("licenses/THIRD-PARTY-NOTICES.txt")
        target.parentFile.mkdirs()
        source.copyTo(target)
    }
}

androidComponents.onVariants { variant ->
    val title = variant.name.replaceFirstChar { it.uppercase() }
    variant.outputs.forEach { output ->
        val abi = output.filters.single { it.filterType == FilterConfiguration.FilterType.ABI }.identifier
        val label = mapOf("armeabi-v7a" to "armv7", "arm64-v8a" to "arm64", "x86_64" to "x86_64").getValue(abi)
        val signing = if (variant.buildType == "release") "-unsigned" else ""
        output.outputFileName.set("NarraFork-Baseline-$appVersionName-$label-${variant.name}$signing.apk")
    }
    val engineNotices = tasks.register<StageEngineNotices>("stage${title}EngineNotices") {
        lockFile.set(engineLockFile)
        licenseTexts.set(layout.projectDirectory.dir("src/main/res/raw"))
        output.set(layout.buildDirectory.dir("generated/assets/${variant.name}/engineNotices"))
    }
    variant.sources.assets?.addGeneratedSourceDirectory(engineNotices, StageEngineNotices::output)
    if (variant.buildType == "release" || notices.isPresent) {
        val source = notices.orNull?.let { file(it).resolve("THIRD-PARTY-NOTICES.txt") }
        val stage = tasks.register<PackageEmbeddedNotices>("stage${title}Notices") {
            if (source != null) notice.fileValue(source)
            output.set(layout.buildDirectory.dir("generated/assets/${variant.name}/thirdPartyNotices"))
        }
        variant.sources.assets?.addGeneratedSourceDirectory(stage, PackageEmbeddedNotices::output)
    }
}

// Cargo changes must invalidate the outer native build as well as Cargo's own cache.
tasks.configureEach {
    if (name.startsWith("buildCMake") || name.startsWith("externalNativeBuild")) {
        inputs.files(rustInputs).withPathSensitivity(PathSensitivity.RELATIVE)
    }
}

val verifierTool = rootProject.file("prepare-verifier.py")
val verifierRepo = rootProject.file(".gradle/nfVerifier/maven")
val suppliedVerifier = providers.gradleProperty("nfVerifierAar").orNull?.let { file(it) }
val verifierCache = gradle.gradleUserHomeDir.resolve("caches/nf-android-verifier")
val verifierReady = AtomicBoolean(false)
configurations.configureEach {
    resolutionStrategy {
        failOnDynamicVersions()
        failOnChangingVersions()
        // Keep the engine at the reviewed release even if another dependency requests it.
        force(engineCoordinate)
    }
    val runtimeOrCompile = this
    incoming.beforeResolve {
        if (runtimeOrCompile.allDependencies.any { it.group == "org.rustls" && it.name == "rustls-platform-verifier" }) {
            synchronized(verifierReady) {
                if (!verifierReady.get()) {
                    providers.exec {
                        commandLine(python.get(), verifierTool, "--root", rustWorkspace, "--output", verifierRepo, "--cache", verifierCache)
                        if (cargoOffline) args("--offline")
                        if (suppliedVerifier != null) args("--input", suppliedVerifier)
                    }.result.get().assertNormalExitValue()
                    verifierReady.set(true)
                }
            }
        }
    }
}

dependencies {
    implementation(engineCoordinate) // Keep Mozilla's complete official transitive dependency graph.
    add(reviewedEngineArchive.name, "$engineCoordinate@aar")
    implementation("androidx.webkit:webkit:1.18.0") // Shared host capability checks still compile against this API.
    implementation("androidx.annotation:annotation-experimental:1.6.0") // Runtime sources directly use @OptIn.
    implementation("org.rustls:rustls-platform-verifier:0.2.0")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20260814")
}
