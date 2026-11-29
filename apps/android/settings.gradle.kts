pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        exclusiveContent {
            forRepository {
                maven {
                    name = "ReviewedRustls"
                    url = uri(rootDir.resolve(".gradle/nfVerifier/maven"))
                    metadataSources { mavenPom() }
                }
            }
            filter { includeModule("org.rustls", "rustls-platform-verifier") }
        }
        google()
        mavenCentral()
    }
}

rootProject.name = "narrafork-android-probe"
include(":app", ":probe")
