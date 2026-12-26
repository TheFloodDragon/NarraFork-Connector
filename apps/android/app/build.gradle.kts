import java.nio.file.Files
import java.nio.file.LinkOption
import java.util.concurrent.atomic.AtomicBoolean
import java.util.Properties

plugins { id("com.android.application") version "9.5.3" }

apply(from = rootProject.file("app/local-manager-assets.gradle.kts"))
tasks.named("preBuild") { dependsOn("stageLocalManagerAssets") }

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

// Never let Android Studio or a CI default silently sign a production build.
check(properties.keys.none { it.startsWith("android.injected.signing.") }) {
    "Injected signing is disabled; sign the unsigned release separately with your release key"
}

android {
    namespace = "dev.narrafork.connector"
    compileSdk = 36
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
        testInstrumentationRunner = "dev.narrafork.connector.Api28SmokeInstrumentation"
        ndk { abiFilters += packagedAbis }
        externalNativeBuild { cmake { arguments += "-DNF_CARGO_OFFLINE=${if (cargoOffline) "ON" else "OFF"}" } }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    // AGP supplies the Kotlin compiler and derives its JVM target from compileOptions.
    externalNativeBuild { cmake { path = file("src/main/cpp/CMakeLists.txt"); version = "3.22.1" } }
    packaging { jniLibs.useLegacyPackaging = false }
    sourceSets.getByName("main") {
        java.setSrcDirs(listOf("src/main/java/dev/narrafork/connector"))
        assets.setSrcDirs(listOf(layout.buildDirectory.dir("generated/assets/localManager"))) // No probe fixtures.
        jniLibs.setSrcDirs(emptyList<String>()) // Only linked CMake targets; no dropped-in binaries.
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

abstract class PackageNotices : DefaultTask() {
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
    if (variant.buildType == "release" || notices.isPresent) {
        val source = notices.orNull?.let { file(it).resolve("THIRD-PARTY-NOTICES.txt") }
        val stage = tasks.register<PackageNotices>("stage${variant.name.replaceFirstChar { it.uppercase() }}Notices") {
            if (source != null) notice.fileValue(source)
        }
        variant.sources.assets?.addGeneratedSourceDirectory(stage, PackageNotices::output)
    }
}

// Gradle cannot infer Cargo inputs from the imported CMake runtime. A changed Rust source,
// embedded asset, migration, toolchain or lock must invalidate the outer native build too.
tasks.configureEach {
    if (name.startsWith("buildCMake") || name.startsWith("externalNativeBuild")) {
        inputs.files(rustInputs).withPathSensitivity(PathSensitivity.RELATIVE)
    }
}

val verifierTool = rootProject.file("prepare-verifier.py")
val verifierRepo = rootProject.file(".gradle/nfVerifier/maven")
val suppliedVerifier = providers.gradleProperty("nfVerifierAar").orNull?.let { file(it) }
val verifierCache = gradle.gradleUserHomeDir.resolve("caches/nf-android-verifier")
val python = providers.gradleProperty("nfPython").orElse(if (System.getProperty("os.name").startsWith("Windows")) "python" else "python3")
val verifierReady = AtomicBoolean(false)
// An inventory query resolves a Configuration directly, before a packaging task could run.
// Materialize the reviewed module on first use only; :probe never needs Cargo or the AAR.
configurations.configureEach {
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
    implementation("androidx.webkit:webkit:1.18.0")
    implementation("org.rustls:rustls-platform-verifier:0.2.0")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20260814") // Real JSON parsing in local JVM regressions, not Android stubs.
}
