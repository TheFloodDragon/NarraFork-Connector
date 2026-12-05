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
        if (providers.gradleProperty("nfEmbedded").orNull == "true") {
            exclusiveContent {
                forRepository {
                    maven {
                        name = "MozillaRelease"
                        url = uri("https://maven.mozilla.org/maven2")
                        mavenContent { releasesOnly() }
                    }
                }
                filter { includeGroup("org.mozilla.geckoview") }
            }
        }
        google()
        mavenCentral()
    }
}

rootProject.name = "narrafork-android-probe"
include(":app", ":probe")
if (providers.gradleProperty("nfEmbedded").orNull == "true") include(":embedded")
